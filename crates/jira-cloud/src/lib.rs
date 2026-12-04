//! Jira Cloud REST API v3 client (PRD Section 7, ADR-002 & ADR-003).
//!
//! Security & Resilience guarantees:
//! - Validates base URL (`https://` required except `http://127.0.0.1` / `localhost` for tests).
//! - Disables automatic cross-origin redirects so Authorization headers can NEVER leak.
//! - Uses relative paths under `/rest/api/3` (supporting both site URLs for personal tokens
//!   and `https://api.atlassian.com/ex/jira/{cloudId}/rest/api/3` for OAuth 3LO).
//! - Uses enhanced cursor-based `POST /search/jql` with opaque `nextPageToken`.
//! - Caps in-flight concurrency via Semaphore.
//! - Retries ONLY safe idempotent reads on 429/5xx honoring `Retry-After` with jitter;
//!   NEVER blindly retries ambiguous mutations (PUT/POST edits, transitions, comments).

pub mod dto;

use async_trait::async_trait;
use base64::Engine;
use dto::*;
use rand::Rng;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue, RETRY_AFTER};
use reqwest::{Client, Method, StatusCode};
use rusty_jira_credentials::SecretToken;
use rusty_jira_domain::*;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tracing::{debug, warn};
use url::Url;

#[derive(Clone)]
pub enum JiraAuth {
    PersonalBasic { email: String, token: SecretToken },
    OAuthBearer { access_token: SecretToken },
}

impl std::fmt::Debug for JiraAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PersonalBasic { email, .. } => f
                .debug_struct("PersonalBasic")
                .field("email", email)
                .field("token", &"[REDACTED]")
                .finish(),
            Self::OAuthBearer { .. } => f
                .debug_struct("OAuthBearer")
                .field("access_token", &"[REDACTED]")
                .finish(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct JiraCloudConfig {
    pub site_id: SiteId,
    /// Authenticated REST base ending at `/rest/api/3` (auto-normalized).
    pub rest_base_url: Url,
    pub max_concurrency: usize,
    pub max_read_retries: u32,
    pub request_timeout: Duration,
}

impl JiraCloudConfig {
    /// Builds a validated config for a Jira Cloud site (e.g., `https://acme.atlassian.net`).
    pub fn for_site(site_id: SiteId, raw_site_url: &str) -> Result<Self, JiraError> {
        let mut parsed = Url::parse(raw_site_url.trim())
            .map_err(|e| JiraError::InvalidConfiguration(format!("invalid site URL: {e}")))?;

        let is_loopback = matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "::1"));
        if parsed.scheme() != "https" && !(parsed.scheme() == "http" && is_loopback) {
            return Err(JiraError::InvalidConfiguration(
                "Jira site URL must use HTTPS".to_owned(),
            ));
        }

        let trimmed_path = parsed.path().trim_end_matches('/');
        let api_path = if trimmed_path.ends_with("/rest/api/3") {
            trimmed_path.to_owned()
        } else {
            format!("{trimmed_path}/rest/api/3")
        };
        parsed.set_path(&api_path);
        parsed.set_query(None);
        parsed.set_fragment(None);

        Ok(Self {
            site_id,
            rest_base_url: parsed,
            max_concurrency: 6,
            max_read_retries: 3,
            request_timeout: Duration::from_secs(20),
        })
    }

    /// Builds a validated config for OAuth 2.0 (3LO) Atlassian Cloud API gateway.
    pub fn for_oauth_cloud_id(site_id: SiteId, cloud_id: &str) -> Result<Self, JiraError> {
        let clean_id = cloud_id.trim();
        if clean_id.is_empty()
            || !clean_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return Err(JiraError::InvalidConfiguration(
                "invalid Atlassian cloudId".to_owned(),
            ));
        }
        Self::for_site(
            site_id,
            &format!("https://api.atlassian.com/ex/jira/{clean_id}/rest/api/3"),
        )
    }
}

pub struct JiraCloudClient {
    config: JiraCloudConfig,
    auth: JiraAuth,
    http: Client,
    semaphore: Arc<Semaphore>,
}

impl JiraCloudClient {
    pub fn new(config: JiraCloudConfig, auth: JiraAuth) -> Result<Self, JiraError> {
        // Strict redirect policy: never automatically follow redirects so credentials
        // are never forwarded to an untrusted host (PRD Section 12).
        let http = Client::builder()
            .timeout(config.request_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("rusty-jira/0.1.0")
            .build()
            .map_err(|e| JiraError::Internal(format!("build HTTP client: {e}")))?;

        let concurrency = config.max_concurrency.max(1);
        Ok(Self {
            config,
            auth,
            http,
            semaphore: Arc::new(Semaphore::new(concurrency)),
        })
    }

    fn endpoint(&self, relative_path: &str) -> String {
        let base = self.config.rest_base_url.as_str().trim_end_matches('/');
        let rel = relative_path.trim_start_matches('/');
        format!("{base}/{rel}")
    }

    fn auth_header(&self) -> Result<HeaderValue, JiraError> {
        let value = match &self.auth {
            JiraAuth::PersonalBasic { email, token } => {
                let raw = format!("{email}:{}", token.expose());
                let encoded = base64::engine::general_purpose::STANDARD.encode(raw);
                format!("Basic {encoded}")
            }
            JiraAuth::OAuthBearer { access_token } => {
                format!("Bearer {}", access_token.expose())
            }
        };
        let mut hv = HeaderValue::from_str(&value).map_err(|_| {
            JiraError::InvalidConfiguration("invalid auth header characters".into())
        })?;
        hv.set_sensitive(true);
        Ok(hv)
    }

    /// Executes an idempotent read request with bounded concurrency, Retry-After support,
    /// and exponential backoff with jitter.
    async fn send_read<B, R>(
        &self,
        method: Method,
        relative_path: &str,
        query: &[(&str, String)],
        body: Option<&B>,
    ) -> Result<R, JiraError>
    where
        B: Serialize + ?Sized,
        R: DeserializeOwned,
    {
        let mut attempt = 0u32;
        loop {
            let result = self
                .send_once(method.clone(), relative_path, query, body, false)
                .await;
            match result {
                Ok(resp) => {
                    return resp.json::<R>().await.map_err(|e| JiraError::Transient {
                        status: None,
                        message: format!("failed to decode Jira response: {e}"),
                    });
                }
                Err(err) if err.is_retryable_read() && attempt < self.config.max_read_retries => {
                    attempt += 1;
                    let delay = compute_backoff(&err, attempt);
                    warn!(
                        attempt,
                        delay_ms = delay.as_millis() as u64,
                        path = relative_path,
                        "retrying safe Jira read"
                    );
                    tokio::time::sleep(delay).await;
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// Executes a non-idempotent or state-mutating request.
    /// NEVER blindly retries on timeout or ambiguous 5xx (PRD Section 7.5 & ADR-008).
    async fn send_mutation<B>(
        &self,
        method: Method,
        relative_path: &str,
        body: &B,
    ) -> Result<reqwest::Response, JiraError>
    where
        B: Serialize + ?Sized,
    {
        self.send_once(method, relative_path, &[], Some(body), true)
            .await
    }

    async fn send_once<B>(
        &self,
        method: Method,
        relative_path: &str,
        query: &[(&str, String)],
        body: Option<&B>,
        is_mutation: bool,
    ) -> Result<reqwest::Response, JiraError>
    where
        B: Serialize + ?Sized,
    {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| JiraError::Cancelled)?;

        let url = self.endpoint(relative_path);
        debug!(%method, path = relative_path, "dispatching Jira REST v3 request");

        let mut req = self
            .http
            .request(method, &url)
            .header(AUTHORIZATION, self.auth_header()?)
            .header(reqwest::header::ACCEPT, "application/json");

        if !query.is_empty() {
            req = req.query(query);
        }
        if let Some(b) = body {
            req = req.json(b);
        }

        let resp = req.send().await.map_err(|e| {
            if is_mutation && e.is_timeout() {
                JiraError::AmbiguousMutation(format!(
                    "request to {relative_path} timed out after delivery"
                ))
            } else {
                JiraError::Transient {
                    status: None,
                    message: e.to_string(),
                }
            }
        })?;

        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }

        if status.is_redirection() {
            return Err(JiraError::InvalidConfiguration(format!(
                "Jira endpoint redirected ({status}); refusing to forward credentials across redirects"
            )));
        }

        let headers = resp.headers().clone();
        let raw_body = resp.text().await.unwrap_or_default();
        Err(map_http_error(status, &headers, &raw_body, relative_path))
    }
}

#[async_trait]
impl JiraGateway for JiraCloudClient {
    async fn myself(&self) -> Result<UserIdentity, JiraError> {
        let dto: MyselfDto = self
            .send_read::<(), _>(Method::GET, "myself", &[], None)
            .await?;
        Ok(dto.into())
    }

    async fn projects(&self, page: PageRequest) -> Result<ProjectPage, JiraError> {
        let mut query = vec![
            ("startAt", page.start_at.to_string()),
            ("maxResults", page.max_results.to_string()),
        ];
        if let Some(q) = page.query.filter(|s| !s.trim().is_empty()) {
            query.push(("query", q));
        }
        let dto: ProjectSearchDto = self
            .send_read::<(), _>(Method::GET, "project/search", &query, None)
            .await?;
        Ok(ProjectPage {
            projects: dto.values.into_iter().map(Project::from).collect(),
            start_at: dto.start_at,
            total: dto.total,
            is_last: dto.is_last,
        })
    }

    async fn versions(&self, project_key: &ProjectKey) -> Result<Vec<ProjectVersion>, JiraError> {
        let path = format!(
            "project/{}/versions",
            url_encode_segment(project_key.as_str())
        );
        let dtos: Vec<ProjectVersionDto> = self
            .send_read::<(), _>(Method::GET, &path, &[], None)
            .await?;
        Ok(dtos
            .into_iter()
            .map(|d| d.into_domain(project_key))
            .collect())
    }

    async fn search(&self, query: IssueQuery) -> Result<IssuePage, JiraError> {
        let mut payload = Map::new();
        payload.insert("jql".into(), Value::String(query.jql));
        payload.insert("maxResults".into(), json!(query.max_results));
        if !query.fields.is_empty() {
            payload.insert("fields".into(), json!(query.fields));
        }
        if let Some(token) = query.next_page_token {
            payload.insert("nextPageToken".into(), Value::String(token));
        }
        if !query.reconcile_issues.is_empty() {
            let ids: Vec<String> = query.reconcile_issues.into_iter().map(|id| id.0).collect();
            payload.insert("reconcileIssues".into(), json!(ids));
        }

        let dto: SearchJqlResponseDto = self
            .send_read(
                Method::POST,
                "search/jql",
                &[],
                Some(&Value::Object(payload)),
            )
            .await?;
        let site_id = &self.config.site_id;
        let issues: Vec<Issue> = dto
            .issues
            .into_iter()
            .map(|i| map_issue_dto(site_id, i))
            .collect();
        let is_last = dto.is_last.unwrap_or_else(|| dto.next_page_token.is_none());

        Ok(IssuePage {
            issues,
            next_page_token: dto.next_page_token,
            is_last,
            total_approx: None,
            source: DataSource::LiveServer,
        })
    }

    async fn issue(&self, id_or_key: &str) -> Result<Issue, JiraError> {
        let path = format!("issue/{}", url_encode_segment(id_or_key));
        let dto: IssueDto = self
            .send_read::<(), _>(Method::GET, &path, &[], None)
            .await?;
        Ok(map_issue_dto(&self.config.site_id, dto))
    }

    async fn edit_meta(&self, id_or_key: &str) -> Result<EditMeta, JiraError> {
        let path = format!("issue/{}/editmeta", url_encode_segment(id_or_key));
        let dto: EditMetaDto = self
            .send_read::<(), _>(Method::GET, &path, &[], None)
            .await?;
        let fields = dto
            .fields
            .into_iter()
            .map(|(k, v)| (k.clone(), v.into_domain(k)))
            .collect();
        Ok(EditMeta { fields })
    }

    async fn update(&self, id_or_key: &str, patch: IssuePatch) -> Result<(), JiraError> {
        if patch.is_empty() {
            return Ok(());
        }

        let mut fields = Map::new();
        if let Some(summary) = patch.summary {
            fields.insert("summary".into(), Value::String(summary));
        }
        if let Some(desc) = patch.description_adf {
            fields.insert("description".into(), desc);
        }
        if let Some(priority) = patch.priority_name {
            fields.insert("priority".into(), json!({ "name": priority }));
        }
        if let Some(labels) = patch.labels {
            fields.insert("labels".into(), json!(labels));
        }
        for (k, v) in patch.custom_fields {
            fields.insert(k, v);
        }

        if !fields.is_empty() {
            let path = format!("issue/{}", url_encode_segment(id_or_key));
            let body = json!({ "fields": Value::Object(fields) });
            self.send_mutation(Method::PUT, &path, &body).await?;
        }

        if let Some(assignee_change) = patch.assignee_account_id {
            self.assign(id_or_key, assignee_change.as_ref()).await?;
        }

        Ok(())
    }

    async fn assign(
        &self,
        id_or_key: &str,
        account_id: Option<&UserAccountId>,
    ) -> Result<(), JiraError> {
        let path = format!("issue/{}/assignee", url_encode_segment(id_or_key));
        let body = json!({
            "accountId": account_id.map(|a| a.as_str())
        });
        self.send_mutation(Method::PUT, &path, &body).await?;
        Ok(())
    }

    async fn transitions(&self, id_or_key: &str) -> Result<Vec<Transition>, JiraError> {
        let path = format!("issue/{}/transitions", url_encode_segment(id_or_key));
        let query = [("expand", "transitions.fields".to_owned())];
        let dto: TransitionsResponseDto = self
            .send_read::<(), _>(Method::GET, &path, &query, None)
            .await?;
        Ok(dto
            .transitions
            .into_iter()
            .map(|t| Transition {
                id: TransitionId::new(t.id),
                name: t.name,
                to_status: map_status_dto(t.to),
                has_screen: t.has_screen,
                fields: t
                    .fields
                    .into_iter()
                    .map(|(k, v)| (k.clone(), v.into_domain(k)))
                    .collect(),
            })
            .collect())
    }

    async fn transition(
        &self,
        id_or_key: &str,
        request: TransitionRequest,
    ) -> Result<(), JiraError> {
        let path = format!("issue/{}/transitions", url_encode_segment(id_or_key));
        let mut body = Map::new();
        body.insert(
            "transition".into(),
            json!({ "id": request.transition_id.as_str() }),
        );
        if !request.fields.is_empty() {
            body.insert("fields".into(), json!(request.fields));
        }
        if let Some(comment_adf) = request.comment_adf {
            body.insert(
                "update".into(),
                json!({
                    "comment": [{ "add": { "body": comment_adf } }]
                }),
            );
        }
        self.send_mutation(Method::POST, &path, &Value::Object(body))
            .await?;
        Ok(())
    }

    async fn comments(&self, id_or_key: &str, page: PageRequest) -> Result<CommentPage, JiraError> {
        let path = format!("issue/{}/comment", url_encode_segment(id_or_key));
        let query = [
            ("startAt", page.start_at.to_string()),
            ("maxResults", page.max_results.to_string()),
        ];
        let dto: CommentsPageDto = self
            .send_read::<(), _>(Method::GET, &path, &query, None)
            .await?;
        let issue_id = IssueId::new(id_or_key);
        let fetched = dto.comments.len() as u32;
        let is_last = dto.start_at.saturating_add(fetched) >= dto.total || fetched == 0;
        Ok(CommentPage {
            comments: dto
                .comments
                .into_iter()
                .map(|c| map_comment_dto(&issue_id, c))
                .collect(),
            start_at: dto.start_at,
            total: dto.total,
            is_last,
        })
    }

    async fn add_comment(&self, id_or_key: &str, body_adf: Value) -> Result<Comment, JiraError> {
        let path = format!("issue/{}/comment", url_encode_segment(id_or_key));
        let payload = json!({ "body": body_adf });
        let resp = self.send_mutation(Method::POST, &path, &payload).await?;
        let dto: CommentDto = resp.json().await.map_err(|e| JiraError::Transient {
            status: None,
            message: format!("failed to parse created comment: {e}"),
        })?;
        Ok(map_comment_dto(&IssueId::new(id_or_key), dto))
    }

    async fn changelog(&self, id_or_key: &str) -> Result<Vec<HistoryEntry>, JiraError> {
        let path = format!("issue/{}/changelog", url_encode_segment(id_or_key));
        let dto: ChangelogPageDto = self
            .send_read::<(), _>(Method::GET, &path, &[], None)
            .await?;
        Ok(dto
            .values
            .into_iter()
            .map(|e| HistoryEntry {
                id: e.id,
                author: e.author.map(UserRef::from),
                created_at: e
                    .created
                    .as_deref()
                    .map(parse_jira_datetime)
                    .unwrap_or_else(chrono::Utc::now),
                items: e
                    .items
                    .into_iter()
                    .map(|i| HistoryItem {
                        field: i.field,
                        from_string: i.from_string,
                        to_string: i.to_string,
                    })
                    .collect(),
            })
            .collect())
    }

    async fn assignable_users(
        &self,
        project_key: &ProjectKey,
        query: Option<&str>,
    ) -> Result<Vec<UserRef>, JiraError> {
        let mut params = vec![("project", project_key.as_str().to_owned())];
        if let Some(q) = query.filter(|s| !s.trim().is_empty()) {
            params.push(("query", q.to_owned()));
        }
        let dtos: Vec<UserDto> = self
            .send_read::<(), _>(Method::GET, "user/assignable/search", &params, None)
            .await?;
        Ok(dtos.into_iter().map(UserRef::from).collect())
    }

    async fn parse_jql(&self, jql: &str) -> Result<JqlParseResult, JiraError> {
        let payload = json!({ "queries": [jql] });
        let dto: JqlParseResponseDto = self
            .send_read(Method::POST, "jql/parse", &[], Some(&payload))
            .await?;
        let errors = dto
            .queries
            .into_iter()
            .flat_map(|q| q.errors)
            .collect::<Vec<_>>();
        Ok(JqlParseResult {
            valid: errors.is_empty(),
            errors,
        })
    }

    async fn create_issue(&self, request: CreateIssueRequest) -> Result<Issue, JiraError> {
        let mut fields = Map::new();
        fields.insert(
            "project".into(),
            json!({ "key": request.project_key.as_str() }),
        );
        fields.insert(
            "issuetype".into(),
            json!({ "name": request.issue_type_name }),
        );
        fields.insert("summary".into(), Value::String(request.summary));
        if let Some(desc) = request.description_adf {
            fields.insert("description".into(), desc);
        }
        if let Some(prio) = request.priority_name {
            fields.insert("priority".into(), json!({ "name": prio }));
        }
        if !request.labels.is_empty() {
            fields.insert("labels".into(), json!(request.labels));
        }
        for (k, v) in request.fields {
            fields.insert(k, v);
        }

        let payload = json!({ "fields": Value::Object(fields) });
        let resp = self.send_mutation(Method::POST, "issue", &payload).await?;
        let created: Value = resp.json().await.map_err(|e| JiraError::Transient {
            status: None,
            message: format!("decode create issue response: {e}"),
        })?;
        let key = created
            .get("key")
            .and_then(Value::as_str)
            .ok_or_else(|| JiraError::Internal("create issue response missing key".into()))?;
        self.issue(key).await
    }
}

fn map_http_error(
    status: StatusCode,
    headers: &HeaderMap,
    raw_body: &str,
    path: &str,
) -> JiraError {
    let parsed = serde_json::from_str::<JiraErrorBodyDto>(raw_body).ok();
    let msg = parsed
        .as_ref()
        .map(|p| p.error_messages.join("; "))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
    let field_errors = parsed.map(|p| p.errors).unwrap_or_default();

    match status {
        StatusCode::BAD_REQUEST => JiraError::Validation {
            message: msg,
            field_errors,
        },
        StatusCode::UNAUTHORIZED => JiraError::Unauthorized(msg),
        StatusCode::FORBIDDEN => JiraError::Forbidden(msg),
        StatusCode::NOT_FOUND => JiraError::NotFound(format!("{path} ({msg})")),
        StatusCode::TOO_MANY_REQUESTS => {
            let retry_after_secs = headers
                .get(RETRY_AFTER)
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok());
            JiraError::RateLimited { retry_after_secs }
        }
        s if s.is_server_error() => JiraError::Transient {
            status: Some(s.as_u16()),
            message: msg,
        },
        s => JiraError::Transient {
            status: Some(s.as_u16()),
            message: msg,
        },
    }
}

fn compute_backoff(err: &JiraError, attempt: u32) -> Duration {
    if let JiraError::RateLimited {
        retry_after_secs: Some(secs),
    } = err
    {
        return Duration::from_secs((*secs).min(30));
    }
    let base_ms = 200u64.saturating_mul(1u64 << attempt.min(5));
    let jitter: u64 = rand::rng().random_range(0..=150);
    Duration::from_millis((base_ms + jitter).min(5_000))
}

fn url_encode_segment(segment: &str) -> String {
    segment
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c.to_string()
            } else {
                format!("%{:02X}", c as u32)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn test_client(uri: &str) -> JiraCloudClient {
        let cfg = JiraCloudConfig {
            max_read_retries: 2,
            ..JiraCloudConfig::for_site(SiteId::new("test-site"), uri).expect("valid cfg")
        };
        JiraCloudClient::new(
            cfg,
            JiraAuth::PersonalBasic {
                email: "dev@example.com".into(),
                token: SecretToken::new("secret-token"),
            },
        )
        .expect("client")
    }

    #[tokio::test]
    async fn enhanced_jql_search_uses_cursor_pagination() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": [{
                    "id": "10001",
                    "key": "ARCH-124",
                    "fields": {
                        "summary": "Design event integration",
                        "project": { "id": "100", "key": "ARCH" },
                        "status": { "id": "3", "name": "In Progress", "statusCategory": { "key": "indeterminate" } },
                        "issuetype": { "id": "10", "name": "Story", "subtask": false },
                        "customfield_10020": { "sprintName": "Sprint 42" }
                    }
                }],
                "nextPageToken": "opaque-token-2",
                "isLast": false
            })))
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        let page = client
            .search(IssueQuery::for_jql("project = ARCH"))
            .await
            .expect("search ok");
        assert_eq!(page.issues.len(), 1);
        assert_eq!(page.issues[0].key.as_str(), "ARCH-124");
        assert_eq!(page.next_page_token.as_deref(), Some("opaque-token-2"));
        assert!(!page.is_last);
        assert!(
            page.issues[0]
                .custom_fields
                .contains_key("customfield_10020")
        );
    }

    #[tokio::test]
    async fn retries_safe_read_on_429_honoring_retry_after() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "0"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "accountId": "557058:dev",
                "displayName": "Dev Engineer",
                "emailAddress": "dev@example.com",
                "active": true
            })))
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        let me = client.myself().await.expect("recovered after 429");
        assert_eq!(me.display_name, "Dev Engineer");
    }

    #[tokio::test]
    async fn refuses_cross_origin_redirect_to_protect_credentials() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(
                ResponseTemplate::new(302).insert_header("Location", "https://evil.example/steal"),
            )
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        let err = client.myself().await.expect_err("must reject redirect");
        assert!(matches!(err, JiraError::InvalidConfiguration(_)));
    }

    #[tokio::test]
    async fn maps_400_field_validation_errors_on_transition() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue/ARCH-124/transitions"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "errorMessages": ["Transition failed"],
                "errors": { "resolution": "Resolution is required" }
            })))
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        let err = client
            .transition(
                "ARCH-124",
                TransitionRequest {
                    transition_id: TransitionId::new("31"),
                    fields: BTreeMap::new(),
                    comment_adf: None,
                },
            )
            .await
            .expect_err("must fail with validation");
        match err {
            JiraError::Validation { field_errors, .. } => {
                assert_eq!(
                    field_errors.get("resolution").map(String::as_str),
                    Some("Resolution is required")
                );
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[tokio::test]
    async fn fetches_transitions_with_required_fields() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-124/transitions"))
            .and(query_param("expand", "transitions.fields"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "transitions": [{
                    "id": "31",
                    "name": "Done",
                    "hasScreen": true,
                    "to": { "id": "10002", "name": "Done", "statusCategory": { "key": "done" } },
                    "fields": {
                        "resolution": {
                            "name": "Resolution",
                            "required": true,
                            "schema": { "type": "resolution" },
                            "allowedValues": [{ "name": "Done" }, { "name": "Won't Do" }]
                        }
                    }
                }]
            })))
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        let transitions = client.transitions("ARCH-124").await.expect("ok");
        assert_eq!(transitions.len(), 1);
        assert_eq!(transitions[0].required_fields().len(), 1);
        assert_eq!(transitions[0].required_fields()[0].key, "resolution");
    }

    #[test]
    fn rejects_non_https_remote_site_urls() {
        assert!(JiraCloudConfig::for_site(SiteId::new("s"), "http://acme.atlassian.net").is_err());
        assert!(JiraCloudConfig::for_site(SiteId::new("s"), "https://acme.atlassian.net").is_ok());
        assert!(JiraCloudConfig::for_oauth_cloud_id(SiteId::new("s"), "abc-123").is_ok());
    }
}
