//! Jira Cloud REST API v3 client (PRD Section 7, ADR-002 & ADR-003).
//!
//! Security & Resilience guarantees:
//! - Validates base URL: `https://` is required. Plain `http://` to a loopback address is
//!   accepted only by this crate's own tests and, in debug builds, by tests that enable the
//!   `test-loopback-http` feature; never in a release build.
//! - Disables automatic cross-origin redirects so Authorization headers can NEVER leak.
//! - Uses relative paths under `/rest/api/3` (supporting both site URLs for personal tokens
//!   and `https://api.atlassian.com/ex/jira/{cloudId}/rest/api/3` for OAuth 3LO).
//! - Uses enhanced cursor-based `POST /search/jql` with opaque `nextPageToken`.
//! - Caps in-flight concurrency via Semaphore.
//! - Retries ONLY safe idempotent reads on 429/5xx honoring `Retry-After` with jitter;
//!   NEVER blindly retries ambiguous mutations (PUT/POST edits, transitions, comments).

pub mod dto;
mod rate_limits;
mod status;

use async_trait::async_trait;
use base64::Engine;
use dto::*;
use rand::Rng;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue, RETRY_AFTER};
use reqwest::{Client, Method, StatusCode};
use rusty_jira_credentials::{SecretToken, redact_sensitive_text};
use rusty_jira_domain::*;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use status::StatusTracker;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Semaphore, watch};
use tracing::{debug, warn};
use url::Url;
use zeroize::Zeroizing;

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

/// The `Authorization` value for `auth`. Each buffer that holds the credential is sized
/// before it is filled, so none is reallocated and leaves a copy behind, and each is wiped
/// when dropped. The `HeaderValue` built from it is a copy the HTTP client owns; it is marked
/// sensitive but not wiped.
fn authorization_value(auth: &JiraAuth) -> Result<Zeroizing<Vec<u8>>, JiraError> {
    let too_long = || JiraError::InvalidConfiguration("credentials are too long".into());
    match auth {
        JiraAuth::PersonalBasic { email, token } => {
            let secret = token.expose().as_bytes();
            let mut raw = Zeroizing::new(Vec::with_capacity(email.len() + 1 + secret.len()));
            raw.extend_from_slice(email.as_bytes());
            raw.push(b':');
            raw.extend_from_slice(secret);

            const PREFIX: &[u8] = b"Basic ";
            let encoded_len = base64::encoded_len(raw.len(), true).ok_or_else(too_long)?;
            let mut value = Zeroizing::new(vec![0u8; PREFIX.len() + encoded_len]);
            value[..PREFIX.len()].copy_from_slice(PREFIX);
            base64::engine::general_purpose::STANDARD
                .encode_slice(raw.as_slice(), &mut value[PREFIX.len()..])
                .map_err(|_| too_long())?;
            Ok(value)
        }
        JiraAuth::OAuthBearer { access_token } => {
            const PREFIX: &[u8] = b"Bearer ";
            let secret = access_token.expose().as_bytes();
            let mut value = Zeroizing::new(Vec::with_capacity(PREFIX.len() + secret.len()));
            value.extend_from_slice(PREFIX);
            value.extend_from_slice(secret);
            Ok(value)
        }
    }
}

/// Upper bound on pages fetched for one offset-paginated collection (changelog,
/// assignable users), so a misbehaving server cannot keep the client looping.
const MAX_COLLECTION_PAGES: usize = 20;
/// Page size requested for the changelog (advanced by items actually received).
const COLLECTION_PAGE_SIZE: u32 = 100;
/// The newest changelog entries a bulk fetch gives for each issue, as documented.
const BULK_CHANGELOG_LIMIT: usize = 40;
/// The newest comments read for an issue whose bulk fetch may lack some. How many a bulk fetch
/// gives is not documented; it has been 20 and 100, and one version gave the oldest and
/// counted no others (JRACLOUD-95179), so as many as this are not taken for all there are.
const RECENT_COMMENTS: u32 = 20;
/// Page size for assignable-user search: the documented default. The window advances
/// by the requested size, so it must not exceed what Jira honours.
const ASSIGNABLE_USERS_PAGE_SIZE: u32 = 50;

/// Page size for a project's boards: the documented default.
const BOARDS_PAGE_SIZE: u32 = 50;
/// The boards resource of Jira Software's Agile API. See [`JiraCloudClient::endpoint`].
const AGILE_BOARDS: &str = "agile/1.0/board";

fn map_issue_activity(dto: IssueActivityDto) -> IssueActivity {
    let mut history_complete = false;
    let mut history = Vec::new();
    if let Some(changelog) = dto.changelog {
        let received = changelog.histories.len();
        // An entry without a readable time cannot be placed among the changes since a time.
        history.extend(changelog.histories.into_iter().filter_map(|entry| {
            let created_at = parse_jira_datetime(entry.created.as_deref()?)?;
            Some(map_history_entry(entry, created_at))
        }));
        history_complete = history.len() < BULK_CHANGELOG_LIMIT
            && history.len() == received
            && changelog.total == Some(received as u64);
    }
    let comments = dto.fields.comment.map(|page| {
        let received = page.comments.len();
        let complete = received < RECENT_COMMENTS as usize && page.total as usize == received;
        (page.comments, complete)
    });
    let (comments, comments_complete) = comments.unwrap_or_default();
    IssueActivity {
        updated_at: dto
            .fields
            .updated
            .as_deref()
            .and_then(parse_jira_datetime)
            .unwrap_or(UNKNOWN_TIME),
        history,
        history_complete,
        comments: comments
            .into_iter()
            .map(|comment| map_comment_dto(&dto.id, comment))
            .collect(),
        comments_complete,
        issue: IssueId::new(dto.id),
    }
}

/// Production Atlassian API gateway used for OAuth 2.0 (3LO) requests.
pub const ATLASSIAN_API_GATEWAY: &str = "https://api.atlassian.com";

/// Validated client configuration. Its fields are private, so every config comes from
/// [`Self::for_site`] or [`Self::for_oauth_cloud_id`], which check the URL:
///
/// ```compile_fail
/// use rusty_jira_domain::SiteId;
/// use rusty_jira_jira_cloud::JiraCloudConfig;
/// let mut cfg = JiraCloudConfig::for_site(SiteId::new("s"), "https://acme.example.net").unwrap();
/// cfg.rest_base_url = url::Url::parse("http://acme.example.net").unwrap();
/// ```
#[derive(Debug, Clone)]
pub struct JiraCloudConfig {
    site_id: SiteId,
    /// Authenticated REST base ending at `/rest/api/3` (auto-normalized).
    rest_base_url: Url,
    max_concurrency: usize,
    max_read_retries: u32,
    request_timeout: Duration,
}

/// Whether plain `http://` to a loopback address is accepted, so tests can talk to a local
/// mock server. True in this crate's own tests, and in debug builds with the
/// `test-loopback-http` feature, which only other crates' `[dev-dependencies]` enable.
/// Requiring `debug_assertions` keeps it off in a release build even if feature unification
/// (for example `cargo build --release --workspace --all-features`) turns the feature on.
const LOOPBACK_HTTP_ALLOWED: bool =
    cfg!(test) || (cfg!(feature = "test-loopback-http") && cfg!(debug_assertions));

/// Refuses any scheme but `https`, except plain `http` to a loopback host when
/// `allow_loopback_http` is set.
fn require_https(url: &Url, allow_loopback_http: bool) -> Result<(), JiraError> {
    // Match on the parsed host: `host_str()` renders IPv6 as "[::1]", never "::1".
    let is_loopback = match url.host() {
        Some(url::Host::Domain(domain)) => domain == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    let loopback_http = allow_loopback_http && url.scheme() == "http" && is_loopback;
    if url.scheme() == "https" || loopback_http {
        Ok(())
    } else {
        Err(JiraError::InvalidConfiguration(
            "Jira site URL must use HTTPS".to_owned(),
        ))
    }
}

impl JiraCloudConfig {
    /// Builds a validated config for a Jira Cloud site (e.g., `https://acme.atlassian.net`).
    pub fn for_site(site_id: SiteId, raw_site_url: &str) -> Result<Self, JiraError> {
        let mut parsed = Url::parse(raw_site_url.trim())
            .map_err(|e| JiraError::InvalidConfiguration(format!("invalid site URL: {e}")))?;

        require_https(&parsed, LOOPBACK_HTTP_ALLOWED)?;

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
        Self::for_oauth_cloud_id_at(site_id, ATLASSIAN_API_GATEWAY, cloud_id)
    }

    /// Like [`Self::for_oauth_cloud_id`] but against an explicit API gateway origin.
    /// Production code passes [`ATLASSIAN_API_GATEWAY`]; tests pass a local mock server.
    pub fn for_oauth_cloud_id_at(
        site_id: SiteId,
        gateway_base: &str,
        cloud_id: &str,
    ) -> Result<Self, JiraError> {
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
        let base = gateway_base.trim().trim_end_matches('/');
        Self::for_site(site_id, &format!("{base}/ex/jira/{clean_id}/rest/api/3"))
    }

    /// Replaces the per-request timeout (20 seconds by default).
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }
}

pub struct JiraCloudClient {
    config: JiraCloudConfig,
    auth: JiraAuth,
    http: Client,
    semaphore: Arc<Semaphore>,
    status: StatusTracker,
}

impl JiraCloudClient {
    pub fn new(config: JiraCloudConfig, auth: JiraAuth) -> Result<Self, JiraError> {
        // Strict redirect policy: never automatically follow redirects so credentials
        // are never forwarded to an untrusted host (PRD Section 12).
        let http = Client::builder()
            .timeout(config.request_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("rusty-jira/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| {
                JiraError::Internal(format!("build HTTP client: {}", transport_failure(e)))
            })?;

        let concurrency = config.max_concurrency.max(1);
        Ok(Self {
            config,
            auth,
            http,
            semaphore: Arc::new(Semaphore::new(concurrency)),
            status: StatusTracker::new(concurrency),
        })
    }

    /// The address of `relative_path` under the REST v3 base, or beside it for a path of Jira
    /// Software's Agile API, `agile/1.0/…`, which has no v3 counterpart.
    fn endpoint(&self, relative_path: &str) -> String {
        let base = self.config.rest_base_url.as_str().trim_end_matches('/');
        let rel = relative_path.trim_start_matches('/');
        let base = if rel.starts_with("agile/") {
            base.trim_end_matches("/api/3")
        } else {
            base
        };
        format!("{base}/{rel}")
    }

    fn auth_header(&self) -> Result<HeaderValue, JiraError> {
        let invalid = || JiraError::InvalidConfiguration("invalid auth header characters".into());
        let value = authorization_value(&self.auth)?;
        let text = std::str::from_utf8(&value).map_err(|_| invalid())?;
        let mut hv = HeaderValue::from_str(text).map_err(|_| invalid())?;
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
            let last = attempt >= self.config.max_read_retries;
            let result = self
                .send_once(method.clone(), relative_path, query, body, false, last)
                .await;
            match result {
                // Neither a body cut short nor one that will not decode is retried: the same
                // request is likely to get the same answer. A body that will not decode is not
                // a network failure either: something answered, if not as Jira does (#145).
                Ok(Ok(bytes)) => {
                    return serde_json::from_slice::<R>(&bytes).map_err(|e| {
                        // JSON of an unexpected shape is a fault in this one answer.
                        if !e.is_data() {
                            self.status.not_jira();
                        }
                        JiraError::UnreadableResponse(decode_failure(&e))
                    });
                }
                Ok(Err(BodyError::TooLarge)) => return Err(response_too_large()),
                Ok(Err(BodyError::Transport(message))) => {
                    return Err(JiraError::Transient {
                        status: None,
                        message,
                    });
                }
                Err(err) if err.is_retryable_read() && attempt < self.config.max_read_retries => {
                    attempt += 1;
                    let Some(delay) = compute_backoff(&err, attempt) else {
                        return Err(err);
                    };
                    warn!(
                        attempt,
                        delay_ms = delay.as_millis() as u64,
                        path = relative_path,
                        "retrying safe Jira read"
                    );
                    self.status.retrying();
                    tokio::time::sleep(delay).await;
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// Executes a non-idempotent or state-mutating request.
    /// NEVER blindly retries on timeout or ambiguous 5xx (PRD Section 7.5 & ADR-008).
    ///
    /// `Ok` means Jira confirmed the change. The inner result is its answer, which may still
    /// have failed to arrive; callers that need it must treat that as ambiguous (#11).
    async fn send_mutation<B>(
        &self,
        method: Method,
        relative_path: &str,
        body: &B,
    ) -> Result<Result<Vec<u8>, BodyError>, JiraError>
    where
        B: Serialize + ?Sized,
    {
        self.send_once(method, relative_path, &[], Some(body), true, true)
            .await
    }

    /// Sends one request. `last` says that it will not be sent again if no answer arrives, or
    /// one that says to try later.
    async fn send_once<B>(
        &self,
        method: Method,
        relative_path: &str,
        query: &[(&str, String)],
        body: Option<&B>,
        is_mutation: bool,
        last: bool,
    ) -> Result<Result<Vec<u8>, BodyError>, JiraError>
    where
        B: Serialize + ?Sized,
    {
        let mut tracked = self.status.queue();
        // Held until the body has been read, so no more than `max_concurrency` responses are
        // ever downloading at once.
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

        tracked.sent();
        let resp = req.send().await.map_err(|e| {
            tracked.unanswered(last.then_some(ConnectionProblem::Unreachable));
            // A failure to build the request or to connect means nothing reached Jira.
            // Any later failure (timeout, reset, closed connection) may follow delivery.
            let never_sent = e.is_builder() || e.is_connect();
            // A handshake that fails while connecting (an untrusted certificate, or something
            // other than Jira answering) is not a network outage and repeating it will not help.
            // A TLS error after connecting is left to the rules below, as delivery is unknown.
            if e.is_connect()
                && let Some(reason) = tls_failure(&e)
            {
                tracked.unanswered(Some(ConnectionProblem::NotSecure));
                return JiraError::Tls(reason);
            }
            if is_mutation && !never_sent {
                let cause = if e.is_timeout() {
                    "timed out"
                } else {
                    "failed"
                };
                JiraError::AmbiguousMutation(format!(
                    "request to {relative_path} {cause} after it may have been delivered"
                ))
            } else {
                JiraError::Transient {
                    status: None,
                    message: transport_failure(e),
                }
            }
        })?;

        let status = resp.status();
        tracked.answered(status, resp.headers(), retry_after(resp.headers()), last);
        if status.is_success() {
            let body = read_capped(resp).await;
            if let Err(BodyError::Transport(_)) = body {
                // It is not asked for again, whichever attempt this was.
                tracked.unanswered(Some(ConnectionProblem::Unreachable));
            }
            return Ok(body);
        }

        if status.is_redirection() {
            return Err(JiraError::InvalidConfiguration(format!(
                "Jira endpoint redirected ({status}); refusing to forward credentials across redirects"
            )));
        }

        if is_mutation && status.is_server_error() {
            // A gateway or server error says nothing about whether Jira applied the
            // change before failing, so the caller must reconcile before retrying.
            return Err(JiraError::AmbiguousMutation(format!(
                "HTTP {} from {relative_path}",
                status.as_u16()
            )));
        }

        let headers = resp.headers().clone();
        let raw_body = read_error_body(resp).await;
        Err(map_http_error(status, &headers, &raw_body, relative_path))
    }

    /// Reports whether the caller holds each of the given permission `keys`
    /// (`GET /mypermissions`), in the order requested. A key missing from the
    /// response, or reported without `havePermission`, counts as not granted.
    ///
    /// No project or issue is given, so Jira answers in the global context: a project
    /// permission is reported as held "if the user has the project permission in any
    /// project". It may still be refused for particular projects or issues.
    ///
    /// Jira rejects an empty key list with 400, so no request is sent for one.
    pub async fn my_permissions(&self, keys: &[&str]) -> Result<Vec<(String, bool)>, JiraError> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let query = [("permissions", keys.join(","))];
        let dto: MyPermissionsDto = self
            .send_read::<(), _>(Method::GET, "mypermissions", &query, None)
            .await?;
        Ok(keys
            .iter()
            .map(|&key| {
                let granted = dto
                    .permissions
                    .get(key)
                    .and_then(|p| p.have_permission)
                    .unwrap_or(false);
                (key.to_owned(), granted)
            })
            .collect())
    }

    /// Counts the projects visible to the caller by fetching a single-project page of
    /// `GET /project/search`. Returns `None` when Jira reports no `total` and more
    /// pages remain, so the count is unknown.
    pub async fn visible_project_count(&self) -> Result<Option<u32>, JiraError> {
        let page = self
            .projects(PageRequest {
                max_results: 1,
                ..PageRequest::default()
            })
            .await?;
        let counted_to_end = page.is_last.then(|| {
            let listed = u32::try_from(page.projects.len()).unwrap_or(u32::MAX);
            page.start_at.saturating_add(listed)
        });
        Ok(page.total.or(counted_to_end))
    }
}

#[async_trait]
impl JiraGateway for JiraCloudClient {
    fn status(&self) -> Option<watch::Receiver<JiraStatus>> {
        Some(self.status.subscribe())
    }

    async fn myself(&self) -> Result<UserIdentity, JiraError> {
        let dto: MyselfDto = self
            .send_read::<(), _>(Method::GET, "myself", &[], None)
            .await?;
        dto.into_identity()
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
        let path = format!("project/{}/versions", path_segment(project_key.as_str())?);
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

    async fn issues_by_keys(&self, keys: &[IssueKey]) -> Result<KeyedIssues, JiraError> {
        // Jira refuses a bulk fetch without keys.
        if keys.is_empty() {
            return Ok(KeyedIssues::default());
        }
        let payload = json!({
            "issueIdsOrKeys": keys.iter().map(IssueKey::as_str).collect::<Vec<_>>(),
            // The fields a `key in (…)` search for an issue list asked for.
            "fields": IssueQuery::for_jql(String::new()).fields,
        });
        let dto: BulkFetchResponseDto = self
            .send_read(Method::POST, "issue/bulkfetch", &[], Some(&payload))
            .await?;
        let site_id = &self.config.site_id;
        Ok(KeyedIssues {
            issues: dto
                .issues
                .into_iter()
                .map(|i| map_issue_dto(site_id, i))
                .collect(),
            unanswered: dto.issue_errors.len(),
        })
    }

    async fn issue(&self, id_or_key: &str) -> Result<Issue, JiraError> {
        let path = format!("issue/{}", path_segment(id_or_key)?);
        let query = [("fields", issue_detail_fields_param())];
        let dto: IssueDto = self
            .send_read::<(), _>(Method::GET, &path, &query, None)
            .await?;
        Ok(map_issue_dto(&self.config.site_id, dto))
    }

    async fn edit_meta(&self, id_or_key: &str) -> Result<EditMeta, JiraError> {
        let path = format!("issue/{}/editmeta", path_segment(id_or_key)?);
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
        // A system field passed as a custom field would overwrite the typed value below.
        patch.check_custom_field_keys()?;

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

        if let Some(assignee_change) = patch.assignee_account_id {
            if fields.is_empty() {
                // The assign endpoint needs only the Assign Issues permission, so a change of
                // assignee alone still works for people who cannot edit the issue.
                return self.assign(id_or_key, assignee_change.as_ref()).await;
            }
            // Sent with the other fields so Jira applies the whole edit or none of it. Edit
            // issue takes `assignee` like any other field; `null` unassigns.
            let assignee = match assignee_change {
                Some(account_id) => json!({ "accountId": account_id.as_str() }),
                None => Value::Null,
            };
            fields.insert("assignee".into(), assignee);
        }

        let path = format!("issue/{}", path_segment(id_or_key)?);
        let body = json!({ "fields": Value::Object(fields) });
        // Jira confirmed the change; its answer is not needed.
        let _answer = self.send_mutation(Method::PUT, &path, &body).await?;
        Ok(())
    }

    async fn assign(
        &self,
        id_or_key: &str,
        account_id: Option<&UserAccountId>,
    ) -> Result<(), JiraError> {
        let path = format!("issue/{}/assignee", path_segment(id_or_key)?);
        let body = json!({
            "accountId": account_id.map(|a| a.as_str())
        });
        // Jira confirmed the change; its answer is not needed.
        let _answer = self.send_mutation(Method::PUT, &path, &body).await?;
        Ok(())
    }

    async fn transitions(&self, id_or_key: &str) -> Result<Vec<Transition>, JiraError> {
        let path = format!("issue/{}/transitions", path_segment(id_or_key)?);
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
        let path = format!("issue/{}/transitions", path_segment(id_or_key)?);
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
        // Jira confirmed the change; its answer is not needed.
        let _answer = self
            .send_mutation(Method::POST, &path, &Value::Object(body))
            .await?;
        Ok(())
    }

    async fn comments(&self, id_or_key: &str, page: PageRequest) -> Result<CommentPage, JiraError> {
        let path = format!("issue/{}/comment", path_segment(id_or_key)?);
        let query = [
            ("startAt", page.start_at.to_string()),
            ("maxResults", page.max_results.to_string()),
        ];
        let dto: CommentsPageDto = self
            .send_read::<(), _>(Method::GET, &path, &query, None)
            .await?;
        let fetched = dto.comments.len() as u32;
        let is_last = dto.start_at.saturating_add(fetched) >= dto.total || fetched == 0;
        Ok(CommentPage {
            comments: dto
                .comments
                .into_iter()
                .map(|c| map_comment_dto(id_or_key, c))
                .collect(),
            start_at: dto.start_at,
            total: dto.total,
            is_last,
        })
    }

    async fn add_comment(&self, id_or_key: &str, body_adf: Value) -> Result<Comment, JiraError> {
        let path = format!("issue/{}/comment", path_segment(id_or_key)?);
        let payload = json!({ "body": body_adf });
        let answer = self
            .send_mutation(Method::POST, &path, &payload)
            .await?
            .map_err(|e| unreadable_answer("the comment", e))?;
        let dto: CommentDto = serde_json::from_slice(&answer)
            .map_err(|e| unreadable_answer("the comment", decode_failure(&e)))?;
        Ok(map_comment_dto(id_or_key, dto))
    }

    async fn changelog(&self, id_or_key: &str) -> Result<IssueHistory, JiraError> {
        let path = format!("issue/{}/changelog", path_segment(id_or_key)?);
        // Offset pagination (`startAt`/`maxResults`/`isLast`), bounded by page count. Only a
        // page Jira marks last makes the history complete.
        let mut entries = Vec::new();
        let mut start_at: usize = 0;
        let mut complete = false;
        for _ in 0..MAX_COLLECTION_PAGES {
            let query = [
                ("startAt", start_at.to_string()),
                ("maxResults", COLLECTION_PAGE_SIZE.to_string()),
            ];
            let page: ChangelogPageDto = self
                .send_read::<(), _>(Method::GET, &path, &query, None)
                .await?;
            let received = page.values.len();
            entries.extend(page.values);
            // A missing `isLast` is treated as final rather than guessed at. An empty page
            // not marked last ends the read too, but proves nothing.
            let is_last = page.is_last.unwrap_or(true);
            if received == 0 || is_last {
                complete = is_last;
                break;
            }
            start_at += received;
        }
        let entries = entries
            .into_iter()
            .map(|e| {
                let created_at = e
                    .created
                    .as_deref()
                    .and_then(parse_jira_datetime)
                    .unwrap_or(UNKNOWN_TIME);
                map_history_entry(e, created_at)
            })
            .collect();
        Ok(IssueHistory { entries, complete })
    }

    async fn recent_changelog(&self, id_or_key: &str) -> Result<Vec<HistoryEntry>, JiraError> {
        let path = format!("issue/{}/changelog", path_segment(id_or_key)?);
        let query = |start_at: u64| {
            [
                ("startAt", start_at.to_string()),
                ("maxResults", COLLECTION_PAGE_SIZE.to_string()),
            ]
        };
        // Jira lists the oldest first, so when the first page is not the whole history the
        // newest entries are on the last page.
        let mut page: ChangelogPageDto = self
            .send_read::<(), _>(Method::GET, &path, &query(0), None)
            .await?;
        let received = page.values.len() as u64;
        if let Some(total) = page.total
            && total > received
            && page.is_last != Some(true)
        {
            let last = total.saturating_sub(u64::from(COLLECTION_PAGE_SIZE));
            page = self
                .send_read::<(), _>(Method::GET, &path, &query(last), None)
                .await?;
        }
        // An entry without a readable time cannot be placed among the changes since a check.
        Ok(page
            .values
            .into_iter()
            .filter_map(|e| {
                let created_at = parse_jira_datetime(e.created.as_deref()?)?;
                Some(map_history_entry(e, created_at))
            })
            .collect())
    }

    async fn recent_comments(&self, id_or_key: &str, max: u32) -> Result<Vec<Comment>, JiraError> {
        let path = format!("issue/{}/comment", path_segment(id_or_key)?);
        let query = [
            ("orderBy", "-created".to_owned()),
            ("maxResults", max.to_string()),
        ];
        let dto: CommentsPageDto = self
            .send_read::<(), _>(Method::GET, &path, &query, None)
            .await?;
        Ok(dto
            .comments
            .into_iter()
            .map(|c| map_comment_dto(id_or_key, c))
            .collect())
    }

    async fn recent_activity(&self, issues: &[IssueId]) -> Result<Vec<IssueActivity>, JiraError> {
        if issues.is_empty() {
            return Ok(Vec::new());
        }
        let payload = json!({
            "issueIdsOrKeys": issues.iter().map(IssueId::as_str).collect::<Vec<_>>(),
            "fields": ["updated", "comment"],
            "expand": ["changelog"],
        });
        let dto: IssueActivityResponseDto = self
            .send_read(Method::POST, "issue/bulkfetch", &[], Some(&payload))
            .await?;
        let mut activity = Vec::with_capacity(dto.issues.len());
        for issue in dto.issues {
            let mut read = map_issue_activity(issue);
            if !read.comments_complete {
                let id = read.issue.as_str();
                match self.recent_comments(id, RECENT_COMMENTS).await {
                    Ok(newest) => {
                        read.comments_complete = newest.len() < RECENT_COMMENTS as usize;
                        read.comments = newest;
                    }
                    // Those the bulk fetch gave may still show something.
                    Err(JiraError::Forbidden(_) | JiraError::NotFound(_)) => {}
                    Err(error) => return Err(error),
                }
            }
            activity.push(read);
        }
        Ok(activity)
    }

    async fn assignable_users(
        &self,
        project_key: &ProjectKey,
        query: Option<&str>,
    ) -> Result<Vec<UserRef>, JiraError> {
        // The endpoint returns a plain array and filters *after* fetching each window,
        // so a short page does not mean the end: advance by the requested page size and
        // stop on an empty page (or the page bound).
        let mut users: Vec<UserRef> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for page_index in 0..MAX_COLLECTION_PAGES {
            let start_at = page_index as u64 * u64::from(ASSIGNABLE_USERS_PAGE_SIZE);
            let mut params = vec![
                ("project", project_key.as_str().to_owned()),
                ("startAt", start_at.to_string()),
                ("maxResults", ASSIGNABLE_USERS_PAGE_SIZE.to_string()),
            ];
            if let Some(q) = query.filter(|s| !s.trim().is_empty()) {
                params.push(("query", q.to_owned()));
            }
            let records: Vec<Value> = self
                .send_read::<(), _>(Method::GET, "user/assignable/search", &params, None)
                .await?;
            // Paging follows what Jira returned, not what could be read from it.
            if records.is_empty() {
                break;
            }
            for user in read_user_records(records) {
                if seen.insert(user.account_id.clone()) {
                    users.push(user);
                }
            }
        }
        Ok(users)
    }

    async fn search_assignable_users(
        &self,
        project_key: &ProjectKey,
        query: Option<&str>,
    ) -> Result<Vec<UserRef>, JiraError> {
        let mut params = vec![
            ("project", project_key.as_str().to_owned()),
            ("startAt", "0".to_owned()),
            ("maxResults", ASSIGNABLE_USERS_PAGE_SIZE.to_string()),
        ];
        if let Some(q) = query.filter(|s| !s.trim().is_empty()) {
            params.push(("query", q.to_owned()));
        }
        let records: Vec<Value> = self
            .send_read::<(), _>(Method::GET, "user/assignable/search", &params, None)
            .await?;
        Ok(read_user_records(records))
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

    async fn create_issue_types(
        &self,
        project: &ProjectKey,
    ) -> Result<Vec<CreateIssueType>, JiraError> {
        let path = format!(
            "issue/createmeta/{}/issuetypes",
            path_segment(project.as_str())?
        );
        let mut types = Vec::new();
        let mut start = 0;
        for _ in 0..MAX_CREATE_META_PAGES {
            let page: CreateMetaTypesPageDto = self
                .send_read::<(), _>(Method::GET, &path, &create_meta_page(start), None)
                .await?;
            let total = page.total;
            let items: Vec<_> = page
                .issue_types
                .into_iter()
                .chain(page.create_meta_issue_type)
                .collect();
            start += items.len();
            if items.is_empty() {
                break;
            }
            types.extend(items.into_iter().filter_map(CreateMetaTypeDto::into_domain));
            if total.is_none_or(|t| start >= t as usize) {
                break;
            }
        }
        Ok(types)
    }

    async fn create_fields(
        &self,
        project: &ProjectKey,
        issue_type_id: &str,
    ) -> Result<Vec<FieldMeta>, JiraError> {
        let path = format!(
            "issue/createmeta/{}/issuetypes/{}",
            path_segment(project.as_str())?,
            path_segment(issue_type_id)?
        );
        let mut fields = Vec::new();
        let mut start = 0;
        for _ in 0..MAX_CREATE_META_PAGES {
            let page: CreateMetaFieldsPageDto = self
                .send_read::<(), _>(Method::GET, &path, &create_meta_page(start), None)
                .await?;
            let total = page.total;
            let items: Vec<_> = page.fields.into_iter().chain(page.results).collect();
            start += items.len();
            if items.is_empty() {
                break;
            }
            fields.extend(
                items
                    .into_iter()
                    .filter_map(CreateMetaFieldDto::into_domain),
            );
            if total.is_none_or(|t| start >= t as usize) {
                break;
            }
        }
        Ok(fields)
    }

    async fn can_create_issues(&self, project: &ProjectKey) -> Result<bool, JiraError> {
        let query = [
            ("projectKey", project.as_str().to_owned()),
            ("permissions", "CREATE_ISSUES".to_owned()),
        ];
        let dto: MyPermissionsDto = self
            .send_read::<(), _>(Method::GET, "mypermissions", &query, None)
            .await?;
        Ok(dto
            .permissions
            .get("CREATE_ISSUES")
            .and_then(|p| p.have_permission)
            .unwrap_or(false))
    }

    async fn link_types(&self) -> Result<Vec<IssueLinkType>, JiraError> {
        let dto: IssueLinkTypesDto = self
            .send_read::<(), _>(Method::GET, "issueLinkType", &[], None)
            .await
            .map_err(|e| match e {
                JiraError::NotFound(_) => JiraError::ClientError {
                    status: 404,
                    message: "issue linking is turned off on this site".into(),
                },
                other => other,
            })?;
        Ok(dto
            .issue_link_types
            .into_iter()
            .filter_map(IssueLinkTypeDto::into_domain)
            .collect())
    }

    async fn link_issues(&self, link: &NewIssueLink) -> Result<(), JiraError> {
        let (inward, outward) = link_request_sides(link);
        let body = json!({
            "type": { "id": link.link_type.id },
            "inwardIssue": { "key": inward.as_str() },
            "outwardIssue": { "key": outward.as_str() }
        });
        // Jira confirmed the link; its answer is empty.
        let _answer = self
            .send_mutation(Method::POST, "issueLink", &body)
            .await
            .map_err(|e| match e {
                JiraError::NotFound(_) => JiraError::ClientError {
                    status: 404,
                    message: format!(
                        "{} could not be linked to {}. Issue linking may be turned off, you may \
                         lack the Link Issues permission, or an issue or the link type may no \
                         longer exist",
                        link.issue_key, link.other_key
                    ),
                },
                other => other,
            })?;
        Ok(())
    }

    async fn can_link_issues(&self, project: &ProjectKey) -> Result<bool, JiraError> {
        let query = [
            ("projectKey", project.as_str().to_owned()),
            ("permissions", "LINK_ISSUES".to_owned()),
        ];
        let dto: MyPermissionsDto = self
            .send_read::<(), _>(Method::GET, "mypermissions", &query, None)
            .await?;
        Ok(dto
            .permissions
            .get("LINK_ISSUES")
            .and_then(|p| p.have_permission)
            .unwrap_or(false))
    }

    async fn boards(&self, project: &ProjectKey) -> Result<Vec<Board>, JiraError> {
        let mut boards = Vec::new();
        let mut start_at: u64 = 0;
        for _ in 0..MAX_COLLECTION_PAGES {
            let query = [
                ("projectKeyOrId", project.as_str().to_owned()),
                ("orderBy", "name".to_owned()),
                ("startAt", start_at.to_string()),
                ("maxResults", BOARDS_PAGE_SIZE.to_string()),
            ];
            let page: BoardsPageDto = self
                .send_read::<(), _>(Method::GET, AGILE_BOARDS, &query, None)
                .await?;
            let received = page.values.len() as u64;
            start_at += received;
            boards.extend(page.values.into_iter().filter_map(BoardDto::into_domain));
            // Jira may leave out either. Without both, the page is taken for the last.
            let is_last = page
                .is_last
                .unwrap_or_else(|| page.total.is_none_or(|total| start_at >= total));
            if received == 0 || is_last {
                break;
            }
        }
        Ok(boards)
    }

    async fn create_issue(&self, request: CreateIssueRequest) -> Result<Issue, JiraError> {
        // An extra field naming the project or summary would overwrite the one set below.
        request.check_own_field_keys()?;
        let mut fields = Map::new();
        fields.insert(
            "project".into(),
            json!({ "key": request.project_key.as_str() }),
        );
        // The metadata's id names the type unambiguously; the name is the fallback.
        let issue_type = match &request.issue_type_id {
            Some(id) => json!({ "id": id }),
            None => json!({ "name": request.issue_type_name }),
        };
        fields.insert("issuetype".into(), issue_type);
        if let Some(parent) = &request.parent_key {
            fields.insert("parent".into(), json!({ "key": parent.as_str() }));
        }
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

        let payload = json!({ "fields": Value::Object(fields.clone()) });
        let answer = self
            .send_mutation(Method::POST, "issue", &payload)
            .await?
            .map_err(|e| unreadable_answer("the new issue", e))?;
        let created: Value = serde_json::from_slice(&answer)
            .map_err(|e| unreadable_answer("the new issue", decode_failure(&e)))?;
        let key = created.get("key").and_then(Value::as_str).ok_or_else(|| {
            JiraError::AmbiguousMutation(
                "Jira accepted the new issue but did not return its key".into(),
            )
        })?;
        match self.issue(key).await {
            Ok(issue) => Ok(issue),
            Err(_) => {
                // The issue exists on Jira, so reporting an error would invite a
                // duplicate. Fall back to what was sent plus the returned id and key.
                warn!(
                    issue_key = key,
                    "created issue could not be re-read; returning the submitted fields"
                );
                let id = created
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                // A type sent by id still needs its name in the issue returned.
                fields.insert(
                    "issuetype".into(),
                    json!({ "id": request.issue_type_id, "name": request.issue_type_name }),
                );
                let dto = IssueDto {
                    id,
                    key: key.to_owned(),
                    fields: fields.into_iter().collect(),
                };
                Ok(map_issue_dto(&self.config.site_id, dto))
            }
        }
    }
}

/// The issues of a link request, `(inwardIssue, outwardIssue)`. Jira reads a link type's
/// outward wording from the request's `inwardIssue` to its `outwardIssue`, which it calls the
/// "from" issue: `{"inwardIssue": A, "outwardIssue": B}` of type Blocks makes "A blocks B".
/// See ADR-013: this follows the REST v3 specification's wording and has not been confirmed
/// on a live site, so it is kept here, in one place.
fn link_request_sides(link: &NewIssueLink) -> (&IssueKey, &IssueKey) {
    match link.direction {
        LinkDirection::Outward => (&link.issue_key, &link.other_key),
        LinkDirection::Inward => (&link.other_key, &link.issue_key),
    }
}

/// Largest response body read from Jira, counted after decompression.
///
/// The biggest pages the app asks for are issue searches and comment pages of up to 100
/// entries with full fields; sync's membership pages of up to 1,000 issues ask only for
/// ids, about 100 KiB. Jira caps a text field at 32,767 characters, which is about
/// 200 KiB as ADF JSON at worst, so even a pathological page is about 20 MiB; a typical one
/// is well under 1 MiB. 32 MiB leaves headroom while bounding memory to 32 MiB a request, and
/// to 32 MiB × `max_concurrency` (192 MiB at the default of 6) in all, since the permit is
/// held while the body is read.
///
/// A declared `Content-Length` over the limit is refused before reading. Compressed bytes
/// are decompressed as they arrive and never buffered, so a small gzip body that expands
/// past the limit is stopped at the limit, and the request timeout bounds how long any body
/// can take.
const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// Most of an error body read: enough for Jira's error JSON. The rest is ignored, so an
/// error answer is still classified by its status however large it is.
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

/// Why a successful answer's body could not be read in full.
#[derive(Debug)]
enum BodyError {
    /// Longer than [`MAX_RESPONSE_BYTES`]; reading stopped there.
    TooLarge,
    /// The connection failed part way through.
    Transport(String),
}

impl std::fmt::Display for BodyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge => write!(f, "it was larger than {MAX_RESPONSE_BYTES} bytes"),
            Self::Transport(message) => f.write_str(message),
        }
    }
}

fn response_too_large() -> JiraError {
    JiraError::ResponseTooLarge {
        limit_bytes: MAX_RESPONSE_BYTES as u64,
    }
}

/// Reads a successful answer's body, stopping as soon as it passes [`MAX_RESPONSE_BYTES`].
async fn read_capped(mut resp: reqwest::Response) -> Result<Vec<u8>, BodyError> {
    if resp
        .content_length()
        .is_some_and(|declared| declared > MAX_RESPONSE_BYTES as u64)
    {
        return Err(BodyError::TooLarge);
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| BodyError::Transport(transport_failure(e)))?
    {
        if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
            return Err(BodyError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Reads at most [`MAX_ERROR_BODY_BYTES`] of an error answer. A failure part way keeps what
/// arrived, as the status alone still classifies the error.
async fn read_error_body(mut resp: reqwest::Response) -> String {
    let mut body = Vec::new();
    while body.len() < MAX_ERROR_BODY_BYTES {
        let Ok(Some(chunk)) = resp.chunk().await else {
            break;
        };
        let room = MAX_ERROR_BODY_BYTES - body.len();
        body.extend_from_slice(&chunk[..chunk.len().min(room)]);
    }
    String::from_utf8_lossy(&body).into_owned()
}

/// Describes a JSON decoding failure by kind and position only: `serde_json`'s own text can
/// quote values from the body, which may be ticket content.
fn decode_failure(e: &serde_json::Error) -> String {
    let kind = match e.classify() {
        serde_json::error::Category::Io => "it could not be read",
        serde_json::error::Category::Syntax => "it is not valid JSON",
        serde_json::error::Category::Data => "it is not in the expected shape",
        serde_json::error::Category::Eof => "it ended early",
    };
    format!("{kind} (line {}, column {})", e.line(), e.column())
}

/// A write Jira confirmed whose answer could not be read. The change was made, so this is
/// ambiguous rather than a failure, and must not invite a resubmission (#11).
fn unreadable_answer(what: &str, reason: impl std::fmt::Display) -> JiraError {
    JiraError::AmbiguousMutation(format!(
        "Jira accepted {what} but its response could not be read: {reason}"
    ))
}

/// Maps assignable-user records, logging only how many could not be used: the records
/// themselves hold names and email addresses.
fn read_user_records(records: Vec<Value>) -> Vec<UserRef> {
    let (users, skipped) = map_user_records(records);
    if skipped > 0 {
        debug!(
            skipped,
            "skipped assignable users without a readable account id"
        );
    }
    users
}

/// Describes a `reqwest` failure without its request URL, which carries the site host,
/// issue keys and query parameters. Only the error's own text is kept; its source chain
/// is left out because connection errors can name the host too.
fn transport_failure(e: reqwest::Error) -> String {
    e.without_url().to_string()
}

/// Describes a TLS failure found anywhere in `err`'s cause chain, or `None` if there is none.
///
/// The transport wraps the rustls error in `io::Error`s, whose `source()` skips the wrapped
/// error, so those are opened with `get_ref()`. Only fixed phrases are returned: rustls's own
/// text can name the host the certificate was presented for.
fn tls_failure(err: &(dyn std::error::Error + 'static)) -> Option<String> {
    let mut current = Some(err);
    while let Some(e) = current {
        if let Some(tls) = e.downcast_ref::<rustls::Error>() {
            return Some(describe_tls_error(tls));
        }
        current = match e.downcast_ref::<std::io::Error>() {
            Some(io) => match io.get_ref() {
                Some(inner) => Some(inner as &(dyn std::error::Error + 'static)),
                None => std::error::Error::source(io),
            },
            None => e.source(),
        };
    }
    None
}

fn describe_tls_error(err: &rustls::Error) -> String {
    use rustls::CertificateError as C;
    let rustls::Error::InvalidCertificate(cert) = err else {
        return "the TLS handshake failed".to_owned();
    };
    let reason = match cert {
        C::Expired | C::ExpiredContext { .. } => "it has expired",
        C::NotValidYet | C::NotValidYetContext { .. } => "it is not valid yet",
        C::UnknownIssuer => "it is not signed by a trusted authority",
        C::NotValidForName | C::NotValidForNameContext { .. } => {
            "it does not match the site address"
        }
        C::Revoked => "it has been revoked",
        _ => "it is not valid",
    };
    format!("the site's certificate was not accepted: {reason}")
}

fn map_http_error(
    status: StatusCode,
    headers: &HeaderMap,
    raw_body: &str,
    path: &str,
) -> JiraError {
    // The body is untrusted text that is logged and shown, so any credential echoed in it
    // (for example by a proxy that repeats the request) is redacted.
    let parsed = serde_json::from_str::<JiraErrorBodyDto>(raw_body).ok();
    let msg = parsed
        .as_ref()
        .map(|p| redact_sensitive_text(&p.error_messages.join("; ")))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
    let field_errors = parsed
        .map(|p| {
            p.errors
                .into_iter()
                .map(|(field, error)| (field, redact_sensitive_text(&error)))
                .collect()
        })
        .unwrap_or_default();

    match status {
        StatusCode::BAD_REQUEST => JiraError::Validation {
            message: msg,
            field_errors,
        },
        StatusCode::UNAUTHORIZED => JiraError::Unauthorized(msg),
        StatusCode::FORBIDDEN => JiraError::Forbidden(msg),
        StatusCode::NOT_FOUND => JiraError::NotFound(format!("{path} ({msg})")),
        StatusCode::TOO_MANY_REQUESTS => JiraError::RateLimited {
            retry_after_secs: retry_after(headers),
        },
        // 408 (the server gave up waiting for the request) and 425 (it declined to process a
        // possibly replayed request) both say the request was not acted on, so a read may be
        // repeated. Every other 4xx is a refusal that repeating will not change.
        StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_EARLY => JiraError::Transient {
            status: Some(status.as_u16()),
            message: msg,
        },
        s if s.is_client_error() => JiraError::ClientError {
            status: s.as_u16(),
            message: msg,
        },
        s => JiraError::Transient {
            status: Some(s.as_u16()),
            message: msg,
        },
    }
}

/// How many seconds Jira said to wait, if it said.
fn retry_after(headers: &HeaderMap) -> Option<u64> {
    let said = headers.get(RETRY_AFTER)?.to_str().ok()?;
    parse_retry_after(said, chrono::Utc::now())
}

/// Parses `Retry-After` as delay-seconds or as an HTTP-date (RFC 7231 IMF-fixdate,
/// e.g. `Sun, 06 Nov 1994 08:49:37 GMT`), returning whole seconds from `now`.
/// Dates in the past yield zero; unparseable values yield `None`.
fn parse_retry_after(raw: &str, now: chrono::DateTime<chrono::Utc>) -> Option<u64> {
    let raw = raw.trim();
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(secs);
    }
    let at = chrono::DateTime::parse_from_rfc2822(raw).ok()?;
    let delta_ms = (at.with_timezone(&chrono::Utc) - now).num_milliseconds();
    // Round up so the client never retries before the server asked.
    Some(u64::try_from(delta_ms).map_or(0, |ms| ms.div_ceil(1000)))
}

/// Longest wait before retrying a read after `Retry-After`, jitter included.
///
/// Reads are retried while the user waits, up to `max_read_retries` times, so this bounds one
/// wait to 30 s and a whole read to about 90 s. Jira's rate limits usually ask for a few
/// seconds. A longer request is not waited for: the read fails at once with `RateLimited`,
/// carrying Jira's value, so a hostile or mistaken header cannot stall the app, and Jira is
/// never asked again sooner than it said.
const RETRY_AFTER_CEILING: Duration = Duration::from_secs(30);

/// Most random delay added to `Retry-After`, so clients told the same time do not all retry
/// at once. It is only ever added: a retry never comes before the time Jira gave.
const RETRY_AFTER_MAX_JITTER: Duration = Duration::from_millis(1_000);

/// The wait before retrying after `Retry-After: retry_after_secs`, given the random `jitter`,
/// or `None` when Jira asked for longer than [`RETRY_AFTER_CEILING`].
fn retry_after_delay(retry_after_secs: u64, jitter: Duration) -> Option<Duration> {
    let asked = Duration::from_secs(retry_after_secs);
    (asked <= RETRY_AFTER_CEILING).then(|| (asked + jitter).min(RETRY_AFTER_CEILING))
}

fn compute_backoff(err: &JiraError, attempt: u32) -> Option<Duration> {
    if let JiraError::RateLimited {
        retry_after_secs: Some(secs),
    } = err
    {
        let jitter = rand::rng().random_range(Duration::ZERO..=RETRY_AFTER_MAX_JITTER);
        return retry_after_delay(*secs, jitter);
    }
    let base_ms = 200u64.saturating_mul(1u64 << attempt.min(5));
    let jitter: u64 = rand::rng().random_range(0..=150);
    Some(Duration::from_millis((base_ms + jitter).min(5_000)))
}

/// The most pages of create metadata read for one project or issue type.
const MAX_CREATE_META_PAGES: usize = 20;

/// The paging query for create metadata, starting at item `start`.
fn create_meta_page(start: usize) -> [(&'static str, String); 2] {
    [
        ("startAt", start.to_string()),
        ("maxResults", "50".to_owned()),
    ]
}

/// Validates and percent-encodes a dynamic path segment (issue key/id, project key).
///
/// `.` and `..` are rejected outright: URL parsers normalise them (even when written
/// as `%2E%2E`), which would silently retarget the request at a parent resource.
fn path_segment(segment: &str) -> Result<String, JiraError> {
    if segment.is_empty() || segment == "." || segment == ".." {
        return Err(JiraError::Validation {
            message: format!("invalid identifier {segment:?} for a Jira URL path segment"),
            field_errors: Default::default(),
        });
    }
    Ok(url_encode_segment(segment))
}

fn url_encode_segment(segment: &str) -> String {
    // Percent-encode the UTF-8 bytes (RFC 3986), not the Unicode code point.
    segment
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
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

    #[tokio::test]
    async fn maps_transition_screen_fields_with_option_ids_and_schema_detail() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-124/transitions"))
            .and(query_param("expand", "transitions.fields"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "transitions": [{
                    "id": "41",
                    "name": "Close",
                    "hasScreen": true,
                    "to": { "id": "10002", "name": "Done", "statusCategory": { "key": "done" } },
                    "fields": {
                        "resolution": {
                            "name": "Resolution",
                            "required": true,
                            "schema": { "type": "resolution", "system": "resolution" },
                            "allowedValues": [
                                { "id": "10000", "name": "Done" },
                                { "id": "10001", "name": "Won't Do" }
                            ]
                        },
                        "customfield_10070": {
                            "name": "Release train",
                            "required": true,
                            "schema": {
                                "type": "option",
                                "custom": "com.atlassian.jira.plugin.system.customfieldtypes:select",
                                "customId": 10070
                            },
                            "allowedValues": [
                                { "id": "10300", "value": "Blue" },
                                { "value": "No id" }
                            ]
                        },
                        "environment": {
                            "name": "Environment",
                            "required": false,
                            "schema": { "type": "string", "system": "environment" }
                        },
                        "assignee": {
                            "name": "Assignee",
                            "required": true,
                            "schema": { "type": "user", "system": "assignee" }
                        }
                    }
                }]
            })))
            .mount(&server)
            .await;

        let transitions = test_client(&server.uri())
            .transitions("ARCH-124")
            .await
            .expect("ok");
        let fields = &transitions[0].fields;

        let resolution = &fields["resolution"];
        assert!(resolution.required);
        assert_eq!(resolution.schema_system.as_deref(), Some("resolution"));
        assert_eq!(
            resolution.allowed_options,
            vec![
                AllowedValue {
                    id: "10000".into(),
                    name: "Done".into()
                },
                AllowedValue {
                    id: "10001".into(),
                    name: "Won't Do".into()
                },
            ]
        );

        let custom = &fields["customfield_10070"];
        assert_eq!(custom.name, "Release train");
        assert_eq!(custom.schema_type.as_deref(), Some("option"));
        assert_eq!(
            custom.schema_custom.as_deref(),
            Some("com.atlassian.jira.plugin.system.customfieldtypes:select")
        );
        // A value without an id cannot be sent, so only the identified one is offered.
        assert_eq!(
            custom.allowed_options,
            vec![AllowedValue {
                id: "10300".into(),
                name: "Blue".into()
            }]
        );

        let environment = &fields["environment"];
        assert!(!environment.required);
        assert_eq!(environment.schema_type.as_deref(), Some("string"));
        assert_eq!(environment.schema_system.as_deref(), Some("environment"));

        let assignee = &fields["assignee"];
        assert!(assignee.required);
        assert_eq!(assignee.schema_type.as_deref(), Some("user"));
        assert!(assignee.allowed_options.is_empty());
    }

    #[tokio::test]
    async fn transition_sends_screen_field_values_by_id() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue/ARCH-124/transitions"))
            .and(body_json(json!({
                "transition": { "id": "41" },
                "fields": {
                    "resolution": { "id": "10000" },
                    "customfield_10070": { "id": "10300" }
                }
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        test_client(&server.uri())
            .transition(
                "ARCH-124",
                TransitionRequest {
                    transition_id: TransitionId::new("41"),
                    fields: BTreeMap::from([
                        ("resolution".into(), json!({ "id": "10000" })),
                        ("customfield_10070".into(), json!({ "id": "10300" })),
                    ]),
                    comment_adf: None,
                },
            )
            .await
            .expect("transition ok");
        server.verify().await;
    }

    #[test]
    fn rejects_non_https_remote_site_urls() {
        assert!(JiraCloudConfig::for_site(SiteId::new("s"), "http://acme.atlassian.net").is_err());
        assert!(JiraCloudConfig::for_site(SiteId::new("s"), "https://acme.atlassian.net").is_ok());
        assert!(JiraCloudConfig::for_oauth_cloud_id(SiteId::new("s"), "abc-123").is_ok());
    }

    // ---------------------------------------------------------------------
    // Helpers
    // ---------------------------------------------------------------------

    use std::time::Instant;
    use wiremock::matchers::{body_json, header, query_param_is_missing};

    pub(crate) fn client_with(
        uri: &str,
        tweak: impl FnOnce(&mut JiraCloudConfig),
    ) -> JiraCloudClient {
        let mut cfg = JiraCloudConfig::for_site(SiteId::new("test-site"), uri).expect("valid cfg");
        tweak(&mut cfg);
        JiraCloudClient::new(
            cfg,
            JiraAuth::PersonalBasic {
                email: "dev@example.com".into(),
                token: SecretToken::new("secret-token"),
            },
        )
        .expect("client")
    }

    fn issue_json(id: &str, key: &str, summary: &str) -> Value {
        json!({
            "id": id,
            "key": key,
            "fields": {
                "summary": summary,
                "project": { "id": "100", "key": "ARCH" },
                "status": { "id": "1", "name": "To Do", "statusCategory": { "key": "new" } },
                "issuetype": { "id": "10", "name": "Task", "subtask": false }
            }
        })
    }

    async fn request_count(server: &MockServer) -> usize {
        server.received_requests().await.unwrap_or_default().len()
    }

    async fn request_bodies(server: &MockServer) -> Vec<Value> {
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .map(|r| serde_json::from_slice::<Value>(&r.body).unwrap_or(Value::Null))
            .collect()
    }

    // ---------------------------------------------------------------------
    // Reading issues by key with the bulk fetch (#141)
    // ---------------------------------------------------------------------

    fn arch_keys(names: &[&str]) -> Vec<IssueKey> {
        names.iter().map(|name| IssueKey::new(*name)).collect()
    }

    /// One bulk fetch reads the keys, with the list fields; an issue Jira does not have or
    /// show is simply left out, as Jira leaves it out of the answer.
    #[tokio::test]
    async fn issues_by_keys_reads_what_jira_has_in_one_bulk_fetch() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue/bulkfetch"))
            .and(wiremock::matchers::body_partial_json(json!({
                "issueIdsOrKeys": ["ARCH-1", "ARCH-9", "ARCH-7"]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": [
                    issue_json("10001", "ARCH-1", "One"),
                    issue_json("10007", "ARCH-7", "Seven")
                ],
                "issueErrors": []
            })))
            .expect(1)
            .mount(&server)
            .await;

        let read = test_client(&server.uri())
            .issues_by_keys(&arch_keys(&["ARCH-1", "ARCH-9", "ARCH-7"]))
            .await
            .expect("read");

        let keys: Vec<&str> = read.issues.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(keys, vec!["ARCH-1", "ARCH-7"]);
        assert_eq!(read.issues[1].summary, "Seven");
        assert_eq!(read.unanswered, 0);
        let body = &request_bodies(&server).await[0];
        let fields: Vec<&str> = body["fields"]
            .as_array()
            .expect("fields listed")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(
            fields,
            IssueQuery::for_jql(String::new()).fields,
            "the fields an issue list shows"
        );
        server.verify().await;
    }

    /// An issue Jira could not return for another reason (`issueErrors`) is counted, so a key
    /// left out is not taken for one Jira no longer has.
    #[tokio::test]
    async fn issues_jira_could_not_return_are_counted_as_unanswered() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue/bulkfetch"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": [issue_json("10001", "ARCH-1", "One")],
                "issueErrors": [
                    { "id": "10009", "errorMessage": "Try again later" },
                    { "id": "10008" }
                ]
            })))
            .mount(&server)
            .await;

        let read = test_client(&server.uri())
            .issues_by_keys(&arch_keys(&["ARCH-1", "ARCH-9", "ARCH-8"]))
            .await
            .expect("read");

        assert_eq!(read.issues.len(), 1);
        assert_eq!(read.unanswered, 2);
    }

    /// An answer without its list of issues is not taken for one saying Jira has none of them,
    /// which would let the issues asked for be taken for deleted.
    #[tokio::test]
    async fn a_bulk_fetch_answer_without_its_issues_fails() {
        for answer in [json!({}), json!({ "issues": null, "issueErrors": [] })] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/rest/api/3/issue/bulkfetch"))
                .respond_with(ResponseTemplate::new(200).set_body_json(answer.clone()))
                .mount(&server)
                .await;

            let read = test_client(&server.uri())
                .issues_by_keys(&arch_keys(&["ARCH-1"]))
                .await;

            assert!(read.is_err(), "{answer}: {read:?}");
        }
    }

    /// No keys need no request: Jira refuses a bulk fetch without any.
    #[tokio::test]
    async fn issues_by_no_keys_asks_nothing() {
        let server = MockServer::start().await;

        let read = test_client(&server.uri())
            .issues_by_keys(&[])
            .await
            .expect("read");

        assert_eq!(read, KeyedIssues::default());
        assert_eq!(request_count(&server).await, 0);
    }

    /// A refused sign-in or access, a rate limit and a server error are reported, not taken
    /// for issues Jira does not have; the read is retried as any read is.
    #[tokio::test]
    async fn a_failed_bulk_fetch_is_reported_not_taken_for_missing_issues() {
        // The status Jira answers, how many times it is asked, and the error expected.
        type Case = (u16, usize, fn(&JiraError) -> bool);
        let cases: [Case; 4] = [
            (401, 1, |e| matches!(e, JiraError::Unauthorized(_))),
            (403, 1, |e| matches!(e, JiraError::Forbidden(_))),
            (429, 3, |e| matches!(e, JiraError::RateLimited { .. })),
            (503, 3, |e| {
                matches!(
                    e,
                    JiraError::Transient {
                        status: Some(503),
                        ..
                    }
                )
            }),
        ];
        for (status, attempts, expected) in cases {
            let server = MockServer::start().await;
            let mut answer = ResponseTemplate::new(status);
            if status == 429 {
                answer = answer.insert_header("Retry-After", "0");
            }
            Mock::given(method("POST"))
                .and(path("/rest/api/3/issue/bulkfetch"))
                .respond_with(answer)
                .expect(attempts as u64)
                .mount(&server)
                .await;

            let result = test_client(&server.uri())
                .issues_by_keys(&arch_keys(&["ARCH-1"]))
                .await;

            let Err(error) = &result else {
                panic!("HTTP {status} should fail the read: {result:?}");
            };
            assert!(expected(error), "HTTP {status}: {error:?}");
            server.verify().await;
        }
    }

    // ---------------------------------------------------------------------
    // Enhanced JQL search pagination (ADR-002)
    // ---------------------------------------------------------------------

    #[tokio::test]
    async fn search_forwards_opaque_token_and_limits_requested_fields() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .and(wiremock::matchers::body_partial_json(
                json!({ "nextPageToken": "opaque/token==2" }),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": [issue_json("10002", "ARCH-2", "Second page")],
                "isLast": true
            })))
            .with_priority(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": [issue_json("10001", "ARCH-1", "First page")],
                "nextPageToken": "opaque/token==2",
                "isLast": false
            })))
            .with_priority(2)
            .expect(1)
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        let first = client
            .search(IssueQuery::for_jql("project = ARCH"))
            .await
            .expect("first page");
        assert_eq!(first.issues[0].key.as_str(), "ARCH-1");
        assert!(!first.is_last);
        assert_eq!(first.source, DataSource::LiveServer);

        let mut next = IssueQuery::for_jql("project = ARCH");
        next.next_page_token = first.next_page_token.clone();
        let second = client.search(next).await.expect("second page");
        assert_eq!(second.issues[0].key.as_str(), "ARCH-2");
        assert!(second.is_last);
        assert!(second.next_page_token.is_none());

        let bodies = request_bodies(&server).await;
        assert_eq!(bodies.len(), 2);
        let expected_fields = json!(IssueQuery::for_jql("x").fields);
        for body in &bodies {
            assert_eq!(body["jql"], "project = ARCH");
            assert_eq!(body["maxResults"], 50);
            assert_eq!(
                body["fields"], expected_fields,
                "only the needed fields are requested"
            );
        }
        assert!(bodies[0].get("nextPageToken").is_none());
        assert_eq!(bodies[1]["nextPageToken"], "opaque/token==2");
        server.verify().await;
    }

    #[tokio::test]
    async fn issue_requests_only_the_fields_the_mapping_reads() {
        let server = MockServer::start().await;
        let expected = "summary,description,project,status,issuetype,priority,assignee,\
reporter,labels,fixVersions,parent,duedate,created,updated,comment,issuelinks,*navigable";
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-1"))
            .and(query_param("fields", expected))
            .respond_with(ResponseTemplate::new(200).set_body_json(issue_json(
                "1",
                "ARCH-1",
                "Restricted",
            )))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-1"))
            .respond_with(ResponseTemplate::new(418))
            .mount(&server)
            .await;

        let issue = test_client(&server.uri())
            .issue("ARCH-1")
            .await
            .expect("fields restriction must be sent");
        assert_eq!(issue.summary, "Restricted");
        server.verify().await;
    }

    #[tokio::test]
    async fn search_infers_last_page_when_is_last_is_absent() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": [issue_json("10001", "ARCH-1", "Only page")]
            })))
            .mount(&server)
            .await;

        let page = test_client(&server.uri())
            .search(IssueQuery::for_jql("project = ARCH"))
            .await
            .expect("search ok");
        assert_eq!(page.issues.len(), 1);
        assert!(page.is_last);
        assert!(page.next_page_token.is_none());
    }

    #[tokio::test]
    async fn search_handles_empty_and_bare_responses() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&server)
            .await;

        let page = test_client(&server.uri())
            .search(IssueQuery::for_jql("project = EMPTY"))
            .await
            .expect("empty search ok");
        assert!(page.issues.is_empty());
        assert!(page.is_last);
        assert!(page.next_page_token.is_none());
    }

    #[tokio::test]
    async fn search_omits_fields_when_none_requested_and_sends_reconcile_ids() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "issues": [] })))
            .mount(&server)
            .await;

        let mut query = IssueQuery::for_jql("project = ARCH");
        query.fields.clear();
        query.max_results = 10;
        query.reconcile_issues = vec![IssueId::new("10001")];
        test_client(&server.uri())
            .search(query)
            .await
            .expect("search ok");

        let bodies = request_bodies(&server).await;
        assert!(bodies[0].get("fields").is_none());
        assert_eq!(bodies[0]["maxResults"], 10);
        assert_eq!(bodies[0]["reconcileIssues"], json!(["10001"]));
    }

    // ---------------------------------------------------------------------
    // Offset pagination for projects and comments
    // ---------------------------------------------------------------------

    /// Jira's `favourite` is the user's star in Jira, kept apart from the app's own favourite,
    /// which a listing never sets (#3).
    #[tokio::test]
    async fn a_project_starred_in_jira_is_marked_so() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/project/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [
                    { "id": "1", "key": "ARCH", "name": "Architecture", "favourite": true },
                    { "id": "2", "key": "OPS", "name": "Operations", "favourite": null },
                    { "id": "3", "key": "INT", "name": "Integration" }
                ],
                "isLast": true
            })))
            .mount(&server)
            .await;

        let page = test_client(&server.uri())
            .projects(PageRequest::default())
            .await
            .expect("projects ok");
        let marks: Vec<_> = page
            .projects
            .iter()
            .map(|p| (p.key.as_str(), p.starred_in_jira, p.is_favourite))
            .collect();
        assert_eq!(
            marks,
            vec![
                ("ARCH", true, false),
                ("OPS", false, false),
                ("INT", false, false)
            ]
        );
    }

    /// Answers `GET /rest/agile/1.0/board` for ARCH from `start_at` with `body`, once.
    async fn mock_board_page(server: &MockServer, start_at: &str, body: Value) {
        Mock::given(method("GET"))
            .and(path("/rest/agile/1.0/board"))
            .and(query_param("projectKeyOrId", "ARCH"))
            .and(query_param("orderBy", "name"))
            .and(query_param("startAt", start_at))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .expect(1)
            .mount(server)
            .await;
    }

    fn board(id: u64, name: &str) -> Board {
        Board {
            id,
            name: name.into(),
        }
    }

    #[tokio::test]
    async fn boards_are_read_from_the_agile_api_a_page_at_a_time() {
        let server = MockServer::start().await;
        mock_board_page(
            &server,
            "0",
            json!({
                "isLast": false, "maxResults": 2, "startAt": 0, "total": 3,
                "values": [
                    { "id": 84, "name": "Kanban", "type": "kanban", "self": "https://x" },
                    { "id": 92, "name": "Sprint", "type": "scrum" }
                ]
            }),
        )
        .await;
        mock_board_page(
            &server,
            "2",
            json!({ "isLast": true, "values": [{ "id": 7, "name": null }, { "name": "No id" }] }),
        )
        .await;

        let boards = test_client(&server.uri())
            .boards(&ProjectKey::new("ARCH"))
            .await
            .expect("boards");

        assert_eq!(
            boards,
            vec![
                board(84, "Kanban"),
                board(92, "Sprint"),
                board(7, "Board 7")
            ],
            "an unnamed board is named by its number, and one without a number left out"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn a_board_page_without_is_last_goes_by_its_total() {
        let server = MockServer::start().await;
        mock_board_page(
            &server,
            "0",
            json!({ "total": 2, "values": [{ "id": 1, "name": "A" }] }),
        )
        .await;
        mock_board_page(
            &server,
            "1",
            json!({ "values": [{ "id": 2, "name": "B" }] }),
        )
        .await;

        let boards = test_client(&server.uri())
            .boards(&ProjectKey::new("ARCH"))
            .await
            .expect("boards");

        assert_eq!(boards, vec![board(1, "A"), board(2, "B")]);
        server.verify().await;
    }

    #[tokio::test]
    async fn refused_boards_are_an_error_not_an_empty_list() {
        for (status, matches) in [
            (
                403,
                (|e| matches!(e, JiraError::Forbidden(_))) as fn(&JiraError) -> bool,
            ),
            (404, |e| matches!(e, JiraError::NotFound(_))),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/rest/agile/1.0/board"))
                .respond_with(ResponseTemplate::new(status))
                .expect(1)
                .mount(&server)
                .await;
            let error = test_client(&server.uri())
                .boards(&ProjectKey::new("ARCH"))
                .await
                .expect_err("refused");
            assert!(matches(&error), "{status}: {error:?}");
        }
    }

    #[test]
    fn the_agile_api_sits_beside_rest_v3_through_the_oauth_gateway_too() {
        let client = |config| {
            JiraCloudClient::new(
                config,
                JiraAuth::OAuthBearer {
                    access_token: SecretToken::new("secret-token"),
                },
            )
            .expect("client")
        };
        let site = JiraCloudConfig::for_site(SiteId::new("s"), "https://example.com/jira/");
        assert_eq!(
            client(site.expect("config")).endpoint("agile/1.0/board"),
            "https://example.com/jira/rest/agile/1.0/board"
        );
        let cloud = JiraCloudConfig::for_oauth_cloud_id(SiteId::new("s"), "abc-123");
        let cloud = client(cloud.expect("config"));
        assert_eq!(
            cloud.endpoint("agile/1.0/board"),
            "https://api.atlassian.com/ex/jira/abc-123/rest/agile/1.0/board"
        );
        assert_eq!(
            cloud.endpoint("myself"),
            "https://api.atlassian.com/ex/jira/abc-123/rest/api/3/myself"
        );
    }

    #[tokio::test]
    async fn projects_paginate_with_offsets_and_optional_query() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/project/search"))
            .and(query_param("startAt", "50"))
            .and(query_param("maxResults", "25"))
            .and(query_param_is_missing("query"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [{ "id": "1", "key": "ARCH", "name": "Architecture" }],
                "startAt": 50,
                "total": 51,
                "isLast": true
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/project/search"))
            .and(query_param("query", "arch"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [],
                "isLast": true
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        let page = client
            .projects(PageRequest {
                start_at: 50,
                max_results: 25,
                query: Some("   ".into()),
                ..Default::default()
            })
            .await
            .expect("projects ok");
        assert_eq!(page.start_at, 50);
        assert_eq!(page.total, Some(51));
        assert!(page.is_last);
        assert_eq!(page.projects[0].key.as_str(), "ARCH");
        assert!(!page.projects[0].is_favourite);

        let filtered = client
            .projects(PageRequest {
                query: Some("arch".into()),
                ..Default::default()
            })
            .await
            .expect("filtered ok");
        assert!(filtered.projects.is_empty());
        assert_eq!(filtered.total, None);
        server.verify().await;
    }

    #[tokio::test]
    async fn comments_page_reports_is_last_from_offsets() {
        let server = MockServer::start().await;
        let comment = |id: &str| {
            json!({
                "id": id,
                "author": { "accountId": "acc-1", "displayName": "Ada Example" },
                "body": { "version": 1, "type": "doc", "content": [] },
                "created": "2026-01-02T03:04:05.000+0000",
                "updated": "2026-01-02T03:04:05.000+0000"
            })
        };
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-1/comment"))
            .and(query_param("startAt", "0"))
            .and(query_param("maxResults", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "comments": [comment("1"), comment("2")],
                "startAt": 0, "total": 3, "maxResults": 2
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-1/comment"))
            .and(query_param("startAt", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "comments": [comment("3")],
                "startAt": 2, "total": 3, "maxResults": 2
            })))
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        let first = client
            .comments(
                "ARCH-1",
                PageRequest {
                    max_results: 2,
                    ..Default::default()
                },
            )
            .await
            .expect("first comments page");
        assert_eq!(first.comments.len(), 2);
        assert_eq!(first.total, 3);
        assert!(!first.is_last);
        assert_eq!(first.comments[0].author.display_name, "Ada Example");

        let second = client
            .comments(
                "ARCH-1",
                PageRequest {
                    start_at: 2,
                    max_results: 2,
                    ..Default::default()
                },
            )
            .await
            .expect("second comments page");
        assert_eq!(second.comments.len(), 1);
        assert!(second.is_last);
    }

    // ---------------------------------------------------------------------
    // Error mapping and retry policy
    // ---------------------------------------------------------------------

    #[test]
    fn credentials_echoed_in_a_jira_error_body_are_redacted() {
        let body = json!({
            "errorMessages": ["Rejected Authorization: Bearer\tsecret-access-token"],
            "errors": { "summary": "token=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ4In0.c2ln" }
        })
        .to_string();
        let error = map_http_error(StatusCode::BAD_REQUEST, &HeaderMap::new(), &body, "issue");
        let JiraError::Validation {
            message,
            field_errors,
        } = &error
        else {
            panic!("expected validation error, got {error:?}");
        };
        assert!(!message.contains("secret-access-token"), "{message:?}");
        assert!(
            message.starts_with("Rejected Authorization: "),
            "{message:?}"
        );
        assert!(
            !field_errors["summary"].contains("eyJzdWIiOiJ4In0"),
            "{field_errors:?}"
        );

        // Jira's own guidance about basic authentication is left readable.
        let guidance = "Basic authentication with passwords is deprecated.";
        let body = json!({ "errorMessages": [guidance] }).to_string();
        let error = map_http_error(StatusCode::UNAUTHORIZED, &HeaderMap::new(), &body, "myself");
        assert!(
            matches!(&error, JiraError::Unauthorized(msg) if msg == guidance),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn auth_permission_and_missing_errors_are_distinct_and_not_retried() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(401).set_body_json(json!({
                "errorMessages": ["Client must be authenticated"]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/SEC-1"))
            .respond_with(ResponseTemplate::new(403))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/GONE-1"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not json"))
            .expect(1)
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        match client.myself().await {
            Err(JiraError::Unauthorized(msg)) => assert_eq!(msg, "Client must be authenticated"),
            other => panic!("expected Unauthorized, got {other:?}"),
        }
        match client.issue("SEC-1").await {
            Err(JiraError::Forbidden(msg)) => assert_eq!(msg, "HTTP 403"),
            other => panic!("expected Forbidden, got {other:?}"),
        }
        match client.issue("GONE-1").await {
            Err(JiraError::NotFound(msg)) => assert!(msg.contains("issue/GONE-1")),
            other => panic!("expected NotFound, got {other:?}"),
        }
        server.verify().await;
    }

    #[tokio::test]
    async fn unexpected_client_errors_on_reads_are_sent_once_and_keep_their_message() {
        for status in [405u16, 409, 410, 413, 415, 422] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/rest/api/3/issue/ARCH-1"))
                .respond_with(ResponseTemplate::new(status).set_body_json(json!({
                    "errorMessages": ["The issue is in a state that refuses this"]
                })))
                .expect(1)
                .mount(&server)
                .await;

            let err = test_client(&server.uri())
                .issue("ARCH-1")
                .await
                .expect_err("refused");
            match &err {
                JiraError::ClientError {
                    status: got,
                    message,
                } => {
                    assert_eq!(*got, status);
                    assert_eq!(message, "The issue is in a state that refuses this");
                }
                other => panic!("HTTP {status}: expected ClientError, got {other:?}"),
            }
            assert!(!err.is_retryable_read(), "HTTP {status}");
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn bad_request_and_not_found_on_reads_are_sent_once() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "errorMessages": ["Error in the JQL Query"]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/GONE-1"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        let search = client.search(IssueQuery::for_jql("project = ")).await;
        assert!(
            matches!(&search, Err(JiraError::Validation { message, .. }) if message == "Error in the JQL Query"),
            "{search:?}"
        );
        let missing = client.issue("GONE-1").await;
        assert!(
            matches!(missing, Err(JiraError::NotFound(_))),
            "{missing:?}"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn request_timeout_and_too_early_on_reads_are_retried_as_transient() {
        for status in [408u16, 425] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/rest/api/3/issue/ARCH-1"))
                .respond_with(ResponseTemplate::new(status))
                .expect(3)
                .mount(&server)
                .await;

            let err = test_client(&server.uri())
                .issue("ARCH-1")
                .await
                .expect_err("still failing");
            assert!(
                matches!(err, JiraError::Transient { status: Some(s), .. } if s == status),
                "HTTP {status}: {err:?}"
            );
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn rate_limited_read_gives_up_after_bounded_retries() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "0"))
            .expect(3)
            .mount(&server)
            .await;

        let err = test_client(&server.uri())
            .myself()
            .await
            .expect_err("still rate limited");
        assert!(matches!(
            err,
            JiraError::RateLimited {
                retry_after_secs: Some(0)
            }
        ));
        server.verify().await;
    }

    #[tokio::test]
    async fn retry_after_header_delays_the_next_attempt() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "1"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "accountId": "acc-1",
                "displayName": "Ada Example"
            })))
            .mount(&server)
            .await;

        let started = Instant::now();
        let me = test_client(&server.uri())
            .myself()
            .await
            .expect("recovered");
        assert!(
            started.elapsed() >= Duration::from_secs(1),
            "Retry-After of 1s must be respected"
        );
        assert!(me.active, "missing `active` defaults to true");
    }

    #[tokio::test]
    async fn transient_server_errors_on_reads_are_retried_then_surface() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-1"))
            .respond_with(ResponseTemplate::new(503))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-2"))
            .respond_with(ResponseTemplate::new(502))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(issue_json(
                "2",
                "ARCH-2",
                "Recovered",
            )))
            .mount(&server)
            .await;

        let client = client_with(&server.uri(), |c| c.max_read_retries = 1);
        let err = client.issue("ARCH-1").await.expect_err("exhausted");
        assert!(matches!(
            err,
            JiraError::Transient {
                status: Some(503),
                ..
            }
        ));
        let recovered = client.issue("ARCH-2").await.expect("recovered after 502");
        assert_eq!(recovered.summary, "Recovered");
        server.verify().await;
    }

    /// A success whose body is not Jira's, such as a proxy's or a network sign-in page, is not
    /// taken for a network failure (#145): something did answer. It is not retried, and none
    /// of the body is repeated in the error.
    #[tokio::test]
    async fn undecodable_success_body_is_unreadable_and_not_retried() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>proxy</html>"))
            .expect(1)
            .mount(&server)
            .await;

        let err = test_client(&server.uri())
            .myself()
            .await
            .expect_err("bad body");
        assert!(matches!(err, JiraError::UnreadableResponse(_)), "{err:?}");
        assert!(!err.is_retryable_read(), "{err:?}");
        assert!(!err.to_string().contains("proxy"), "{err}");
        server.verify().await;
    }

    /// The signed-in account's name is read as leniently as any other user's (#145): a null,
    /// missing or blank name falls back to the email, then to a neutral label, instead of
    /// failing the sign-in. An avatar map of an unexpected shape is left out.
    #[tokio::test]
    async fn myself_without_a_usable_name_still_signs_in() {
        let cases = [
            (
                json!({ "accountId": "acc-1", "displayName": null, "emailAddress": "ada@example.com" }),
                "ada@example.com",
            ),
            (json!({ "accountId": "acc-2" }), UNNAMED_ACCOUNT),
            (
                json!({ "accountId": "acc-3", "displayName": "  ", "emailAddress": "" }),
                UNNAMED_ACCOUNT,
            ),
            (
                json!({ "accountId": "acc-4", "displayName": "Ada", "avatarUrls": { "48x48": null } }),
                "Ada",
            ),
        ];
        for (body, name) in cases {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/rest/api/3/myself"))
                .respond_with(ResponseTemplate::new(200).set_body_json(body.clone()))
                .mount(&server)
                .await;

            let me = test_client(&server.uri())
                .myself()
                .await
                .unwrap_or_else(|e| panic!("{body}: {e:?}"));
            assert_eq!(me.display_name, name, "{body}");
            assert_eq!(Some(me.account_id.as_str()), body["accountId"].as_str());
        }
    }

    /// Project and comment pages stay strict (#145): a record without its id fails the page
    /// instead of being skipped. A complete project listing or comment refresh evicts what it
    /// does not name, so a skipped record would be taken for a deleted one; a failed page
    /// leaves the pass incomplete and evicts nothing.
    #[tokio::test]
    async fn project_and_comment_pages_with_a_record_missing_its_id_fail_rather_than_skip() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/project/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [
                    { "id": "10001", "key": "ARCH", "name": "Architecture" },
                    { "name": "No key or id" }
                ],
                "isLast": true
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-1/comment"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "comments": [
                    { "id": "c1", "created": "2026-01-01T00:00:00.000+0000" },
                    { "created": "2026-01-02T00:00:00.000+0000" }
                ],
                "startAt": 0, "maxResults": 50, "total": 2
            })))
            .mount(&server)
            .await;
        let client = test_client(&server.uri());

        let projects = client.projects(PageRequest::default()).await;
        assert!(
            matches!(projects, Err(JiraError::UnreadableResponse(_))),
            "{projects:?}"
        );
        let comments = client.comments("ARCH-1", PageRequest::default()).await;
        assert!(
            matches!(comments, Err(JiraError::UnreadableResponse(_))),
            "{comments:?}"
        );
    }

    /// An answer that does not say which account is signed in cannot open a session: it is
    /// reported as such, not as a sign-in Jira rejected and not as a network failure (#145).
    #[tokio::test]
    async fn myself_without_an_account_id_is_a_clear_error() {
        for body in [
            json!({ "displayName": "Ada" }),
            json!({ "accountId": null, "displayName": "Ada" }),
            json!({ "accountId": " ", "displayName": "Ada" }),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/rest/api/3/myself"))
                .respond_with(ResponseTemplate::new(200).set_body_json(body.clone()))
                .mount(&server)
                .await;

            let err = test_client(&server.uri())
                .myself()
                .await
                .expect_err("no account id");
            assert!(!err.is_retryable_read(), "{body}: {err:?}");
            assert!(
                !matches!(err, JiraError::Unauthorized(_)),
                "{body}: {err:?}"
            );
            assert!(err.to_string().contains("account id"), "{body}: {err}");
        }
    }

    #[tokio::test]
    async fn mutations_are_never_retried_on_server_errors_or_rate_limits() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/rest/api/3/issue/ARCH-1"))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue/ARCH-1/transitions"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "0"))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue/ARCH-1/comment"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue"))
            .respond_with(ResponseTemplate::new(502))
            .expect(1)
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        let edit = client
            .update(
                "ARCH-1",
                IssuePatch {
                    summary: Some("New".into()),
                    ..Default::default()
                },
            )
            .await;
        assert!(matches!(edit, Err(JiraError::AmbiguousMutation(_))));

        let transition = client
            .transition(
                "ARCH-1",
                TransitionRequest {
                    transition_id: TransitionId::new("21"),
                    fields: BTreeMap::new(),
                    comment_adf: None,
                },
            )
            .await;
        assert!(matches!(transition, Err(JiraError::RateLimited { .. })));

        let comment = client.add_comment("ARCH-1", json!({"type": "doc"})).await;
        assert!(matches!(comment, Err(JiraError::AmbiguousMutation(_))));

        let created = client
            .create_issue(CreateIssueRequest {
                project_key: ProjectKey::new("ARCH"),
                issue_type_name: "Task".into(),
                issue_type_id: None,
                parent_key: None,
                summary: "Created".into(),
                description_adf: None,
                priority_name: None,
                labels: Vec::new(),
                fields: BTreeMap::new(),
            })
            .await;
        assert!(created.is_err());
        server.verify().await;
    }

    #[tokio::test]
    async fn mutation_timeout_is_ambiguous_and_sent_only_once() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/rest/api/3/issue/ARCH-1"))
            .respond_with(ResponseTemplate::new(204).set_delay(Duration::from_secs(2)))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue/ARCH-1/comment"))
            .respond_with(ResponseTemplate::new(201).set_delay(Duration::from_secs(2)))
            .expect(1)
            .mount(&server)
            .await;

        let client = client_with(&server.uri(), |c| {
            c.request_timeout = Duration::from_millis(200);
        });
        let edit = client
            .update(
                "ARCH-1",
                IssuePatch {
                    summary: Some("New".into()),
                    ..Default::default()
                },
            )
            .await;
        assert!(matches!(edit, Err(JiraError::AmbiguousMutation(_))));
        let comment = client.add_comment("ARCH-1", json!({"type": "doc"})).await;
        assert!(matches!(comment, Err(JiraError::AmbiguousMutation(_))));
        server.verify().await;
    }

    fn summary_patch() -> IssuePatch {
        IssuePatch {
            summary: Some("New".into()),
            ..Default::default()
        }
    }

    fn create_request() -> CreateIssueRequest {
        CreateIssueRequest {
            project_key: ProjectKey::new("ARCH"),
            issue_type_name: "Task".into(),
            issue_type_id: None,
            parent_key: None,
            summary: "Created".into(),
            description_adf: None,
            priority_name: None,
            labels: Vec::new(),
            fields: BTreeMap::new(),
        }
    }

    #[tokio::test]
    async fn gateway_errors_on_mutations_are_ambiguous_and_sent_only_once() {
        for status in [502u16, 503, 504] {
            let server = MockServer::start().await;
            Mock::given(method("PUT"))
                .and(path("/rest/api/3/issue/ARCH-1"))
                .respond_with(ResponseTemplate::new(status))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/rest/api/3/issue/ARCH-1/transitions"))
                .respond_with(ResponseTemplate::new(status))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/rest/api/3/issue/ARCH-1/comment"))
                .respond_with(ResponseTemplate::new(status))
                .expect(1)
                .mount(&server)
                .await;

            let client = test_client(&server.uri());
            let edit = client.update("ARCH-1", summary_patch()).await;
            assert!(
                matches!(edit, Err(JiraError::AmbiguousMutation(_))),
                "PUT {status}: {edit:?}"
            );
            let transition = client
                .transition(
                    "ARCH-1",
                    TransitionRequest {
                        transition_id: TransitionId::new("21"),
                        fields: BTreeMap::new(),
                        comment_adf: None,
                    },
                )
                .await;
            assert!(
                matches!(transition, Err(JiraError::AmbiguousMutation(_))),
                "transition {status}: {transition:?}"
            );
            let comment = client.add_comment("ARCH-1", json!({"type": "doc"})).await;
            assert!(
                matches!(comment, Err(JiraError::AmbiguousMutation(_))),
                "comment {status}: {comment:?}"
            );
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn undecodable_success_body_on_a_mutation_is_ambiguous() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue/ARCH-1/comment"))
            .respond_with(ResponseTemplate::new(201).set_body_string("<html>proxy</html>"))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue"))
            .respond_with(ResponseTemplate::new(201).set_body_string("<html>proxy</html>"))
            .expect(1)
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        let comment = client.add_comment("ARCH-1", json!({"type": "doc"})).await;
        assert!(
            matches!(comment, Err(JiraError::AmbiguousMutation(_))),
            "{comment:?}"
        );
        let created = client.create_issue(create_request()).await;
        assert!(
            matches!(created, Err(JiraError::AmbiguousMutation(_))),
            "{created:?}"
        );
        server.verify().await;
    }

    /// Starts a plain TCP listener that reads each request and closes the
    /// connection without answering, counting the connections it accepts.
    fn start_dropping_listener() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::Read;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = accepted.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                counter.fetch_add(1, Ordering::SeqCst);
                let mut seen = Vec::new();
                let mut buf = [0u8; 1024];
                while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => seen.extend_from_slice(&buf[..n]),
                    }
                }
                drop(stream);
            }
        });
        (format!("http://{addr}"), accepted)
    }

    #[tokio::test]
    async fn connection_dropped_after_a_mutation_is_sent_is_ambiguous_and_not_retried() {
        use std::sync::atomic::Ordering;

        let (uri, accepted) = start_dropping_listener();
        let client = test_client(&uri);
        let comment = client.add_comment("ARCH-1", json!({"type": "doc"})).await;
        assert!(
            matches!(comment, Err(JiraError::AmbiguousMutation(_))),
            "{comment:?}"
        );
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn refused_connection_on_a_mutation_is_not_ambiguous() {
        // Nothing listens on the port, so the request can never have reached Jira.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("free port")
            .port();
        let client = test_client(&format!("http://127.0.0.1:{port}"));
        let comment = client.add_comment("ARCH-1", json!({"type": "doc"})).await;
        assert!(
            matches!(comment, Err(JiraError::Transient { status: None, .. })),
            "{comment:?}"
        );
    }

    #[tokio::test]
    async fn transport_errors_do_not_name_the_request_url() {
        // Nothing listens on the port, so the request fails in the transport layer.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("free port")
            .port();
        let client = test_client(&format!("http://127.0.0.1:{port}"));
        let err = client
            .add_comment("SECRETKEY-77", json!({"type": "doc"}))
            .await
            .expect_err("nothing is listening");
        let message = err.to_string();
        for leaked in ["127.0.0.1", &port.to_string(), "http", "SECRETKEY-77"] {
            assert!(!message.contains(leaked), "{leaked} in {message:?}");
        }
    }

    /// Starts a plain TCP listener that answers every connection at once with a plaintext
    /// HTTP response, so a TLS client fails its handshake. Returns an `https://` origin for it
    /// and a count of the connections it accepted.
    pub(crate) fn start_plaintext_listener() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = accepted.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                counter.fetch_add(1, Ordering::SeqCst);
                // Read the client's greeting before answering and drain until it hangs up: a
                // socket closed with unread data is reset, and Windows then drops the reply
                // before the client reads it, so the client sees a reset, not a failed handshake.
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\ncontent-length: 0\r\n\r\n");
                while matches!(stream.read(&mut buf), Ok(n) if n > 0) {}
            }
        });
        (format!("https://{addr}"), accepted)
    }

    #[tokio::test]
    async fn tls_failure_on_a_read_is_not_retried_and_is_reported_distinctly() {
        use std::sync::atomic::Ordering;

        let (origin, accepted) = start_plaintext_listener();
        let err = test_client(&origin)
            .issue("ARCH-1")
            .await
            .expect_err("the handshake fails");
        let JiraError::Tls(message) = &err else {
            panic!("expected a TLS failure, got {err:?}");
        };
        assert!(!err.is_retryable_read());
        assert_eq!(accepted.load(Ordering::SeqCst), 1, "sent once");
        let port = origin.rsplit(':').next().unwrap_or_default();
        for leaked in ["127.0.0.1", port, "ARCH-1"] {
            assert!(!message.contains(leaked), "{leaked} in {message:?}");
        }
    }

    #[tokio::test]
    async fn tls_failure_on_a_mutation_is_not_ambiguous() {
        use std::sync::atomic::Ordering;

        // The handshake fails before any request bytes are written, so nothing reached Jira.
        let (origin, accepted) = start_plaintext_listener();
        let comment = test_client(&origin)
            .add_comment("ARCH-1", json!({"type": "doc"}))
            .await;
        assert!(matches!(comment, Err(JiraError::Tls(_))), "{comment:?}");
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn certificate_errors_are_recognised_inside_wrapped_io_errors() {
        use rustls::CertificateError;
        use std::io::{Error, ErrorKind};

        // The shape hyper-util and tokio-rustls give a handshake failure: io errors wrapping
        // the rustls error, whose `source()` skips the inner error.
        let wrapped = |e: rustls::Error| Error::other(Error::new(ErrorKind::InvalidData, e));
        let cases = [
            (CertificateError::UnknownIssuer, "trusted authority"),
            (CertificateError::Expired, "expired"),
            (CertificateError::NotValidForName, "site address"),
            (CertificateError::Revoked, "revoked"),
        ];
        for (cert, expected) in cases {
            let err = wrapped(rustls::Error::InvalidCertificate(cert));
            let message = tls_failure(&err).unwrap_or_default();
            assert!(message.contains("certificate"), "{message:?}");
            assert!(message.contains(expected), "{message:?}");
        }
        let handshake = wrapped(rustls::Error::HandshakeNotComplete);
        assert!(tls_failure(&handshake).is_some_and(|m| !m.contains("certificate")));

        let refused = Error::new(ErrorKind::ConnectionRefused, "refused");
        assert_eq!(tls_failure(&refused), None);
    }

    #[tokio::test]
    async fn create_issue_returns_the_created_key_when_the_refresh_fails() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue"))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(json!({ "id": "9", "key": "ARCH-9" })),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-9"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;

        let request = CreateIssueRequest {
            issue_type_name: "Bug".into(),
            issue_type_id: Some("10004".into()),
            parent_key: None,
            ..create_request()
        };
        let created = test_client(&server.uri())
            .create_issue(request)
            .await
            .expect("the issue was created even though it could not be re-read");
        assert_eq!(created.key.as_str(), "ARCH-9");
        assert_eq!(created.id.as_str(), "9");
        assert_eq!(created.summary, "Created");
        assert_eq!(created.project_key.as_str(), "ARCH");
        assert_eq!(created.issue_type.id, "10004");
        assert_eq!(
            created.issue_type.name, "Bug",
            "a type sent by id keeps its name"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn read_timeout_is_transient_and_retried() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(2)))
            .expect(2)
            .mount(&server)
            .await;

        let client = client_with(&server.uri(), |c| {
            c.request_timeout = Duration::from_millis(200);
            c.max_read_retries = 1;
        });
        let err = client.myself().await.expect_err("timed out");
        assert!(matches!(err, JiraError::Transient { status: None, .. }));
        server.verify().await;
    }

    #[test]
    fn backoff_honours_retry_after_up_to_the_ceiling_and_bounds_exponential_delay() {
        let rl = |secs| JiraError::RateLimited {
            retry_after_secs: Some(secs),
        };
        let seven = compute_backoff(&rl(7), 1).expect("within the ceiling");
        assert!(seven >= Duration::from_secs(7) && seven <= Duration::from_secs(8));
        assert_eq!(compute_backoff(&rl(600), 1), None, "beyond the ceiling");

        let transient = JiraError::Transient {
            status: Some(503),
            message: "x".into(),
        };
        let first = compute_backoff(&transient, 1).expect("delay");
        assert!(first >= Duration::from_millis(400) && first <= Duration::from_millis(550));
        for attempt in 1..=20 {
            let delay = compute_backoff(&transient, attempt).expect("delay");
            assert!(delay <= Duration::from_secs(5));
        }
        let no_header = compute_backoff(
            &JiraError::RateLimited {
                retry_after_secs: None,
            },
            2,
        )
        .expect("delay");
        assert!(no_header >= Duration::from_millis(800));
    }

    #[test]
    fn retry_after_http_date_is_honoured_relative_to_now_up_to_the_ceiling() {
        let rate_limited = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(RETRY_AFTER, HeaderValue::from_str(value).expect("header"));
            map_http_error(StatusCode::TOO_MANY_REQUESTS, &headers, "", "myself")
        };

        // A date in the past means "retry now".
        let past = rate_limited("Sun, 06 Nov 1994 08:49:37 GMT");
        assert!(matches!(
            past,
            JiraError::RateLimited {
                retry_after_secs: Some(0)
            }
        ));
        let now = compute_backoff(&past, 1).expect("retry now");
        assert!(now <= RETRY_AFTER_MAX_JITTER);

        // A far-future date is beyond the ceiling, so it is reported rather than waited for.
        let future = rate_limited("Wed, 01 Jan 2098 00:00:00 GMT");
        assert!(matches!(
            future,
            JiraError::RateLimited {
                retry_after_secs: Some(s)
            } if s > 30
        ));
        assert_eq!(compute_backoff(&future, 1), None);

        // Garbage is ignored rather than trusted.
        assert!(matches!(
            rate_limited("soon"),
            JiraError::RateLimited {
                retry_after_secs: None
            }
        ));
    }

    #[test]
    fn retry_after_http_date_is_converted_to_whole_seconds_from_now() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-04T10:00:00Z")
            .expect("now")
            .with_timezone(&chrono::Utc);
        assert_eq!(
            parse_retry_after("Fri, 04 Dec 2026 10:00:07 GMT", now),
            Some(7)
        );
        assert_eq!(parse_retry_after("12", now), Some(12));
        assert_eq!(
            parse_retry_after("Fri, 04 Dec 2026 09:59:00 GMT", now),
            Some(0)
        );
        assert_eq!(parse_retry_after("-5", now), None);
    }

    #[tokio::test]
    async fn concurrency_is_bounded_by_configured_limit() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "accountId": "acc-1", "displayName": "Ada" }))
                    .set_delay(Duration::from_millis(300)),
            )
            .mount(&server)
            .await;

        let client = client_with(&server.uri(), |c| c.max_concurrency = 1);
        let started = Instant::now();
        let (a, b) = tokio::join!(client.myself(), client.myself());
        assert!(a.is_ok() && b.is_ok());
        assert!(
            started.elapsed() >= Duration::from_millis(600),
            "requests must be serialised when max_concurrency = 1"
        );
    }

    // ---------------------------------------------------------------------
    // Response size and body reading (#67)
    // ---------------------------------------------------------------------

    /// A valid `/myself` answer preceded by `padding` bytes of JSON whitespace.
    fn padded_myself(padding: usize) -> Vec<u8> {
        let mut body = vec![b' '; padding];
        body.extend_from_slice(br#"{"accountId":"acc-1","displayName":"Ada"}"#);
        body
    }

    #[tokio::test]
    async fn body_over_the_limit_is_refused_and_not_retried() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(padded_myself(MAX_RESPONSE_BYTES + 1), "application/json"),
            )
            .mount(&server)
            .await;

        let err = test_client(&server.uri())
            .myself()
            .await
            .expect_err("over-size body must be refused");
        assert!(matches!(err, JiraError::ResponseTooLarge { .. }), "{err:?}");
        assert_eq!(request_count(&server).await, 1, "never retried");
    }

    #[tokio::test]
    async fn gzip_body_that_expands_past_the_limit_is_refused() {
        use std::io::Write;

        // About 40 KiB on the wire, but larger than the limit once decompressed.
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder
            .write_all(&padded_myself(MAX_RESPONSE_BYTES + 1024))
            .expect("compress");
        let compressed = encoder.finish().expect("finish");
        assert!(compressed.len() < 1024 * 1024);

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Content-Encoding", "gzip")
                    .set_body_raw(compressed, "application/json"),
            )
            .mount(&server)
            .await;

        let err = test_client(&server.uri())
            .myself()
            .await
            .expect_err("decompressed size counts against the limit");
        assert!(matches!(err, JiraError::ResponseTooLarge { .. }), "{err:?}");
        assert_eq!(request_count(&server).await, 1, "never retried");
    }

    /// Starts a plain TCP listener that answers every request with a chunked body of JSON
    /// whitespace that never ends.
    fn start_endless_body_listener() -> String {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                std::thread::spawn(move || {
                    let mut seen = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut buf) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => seen.extend_from_slice(&buf[..n]),
                        }
                    }
                    let head = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                                transfer-encoding: chunked\r\n\r\n";
                    if stream.write_all(head.as_bytes()).is_err() {
                        return;
                    }
                    let mut chunk = format!("{:x}\r\n", 64 * 1024).into_bytes();
                    chunk.extend(std::iter::repeat_n(b' ', 64 * 1024));
                    chunk.extend_from_slice(b"\r\n");
                    while stream.write_all(&chunk).is_ok() {}
                });
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn endless_body_is_cut_off_at_the_limit_rather_than_read_until_timeout() {
        let client = test_client(&start_endless_body_listener());
        let outcome = tokio::time::timeout(Duration::from_secs(10), client.myself())
            .await
            .expect("the read must stop at the size limit, well before the request timeout");
        assert!(
            matches!(outcome, Err(JiraError::ResponseTooLarge { .. })),
            "{outcome:?}"
        );
    }

    #[tokio::test]
    async fn undecodable_body_error_does_not_quote_the_body() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "accountId": "acc-1",
                "displayName": "Ada",
                "active": "PRIVATE-TICKET-TEXT"
            })))
            .mount(&server)
            .await;

        let err = test_client(&server.uri())
            .myself()
            .await
            .expect_err("wrong type");
        assert!(matches!(err, JiraError::UnreadableResponse(_)), "{err:?}");
        let message = err.to_string();
        assert!(!message.contains("PRIVATE-TICKET-TEXT"), "{message}");
    }

    #[tokio::test]
    async fn over_size_answer_to_an_accepted_comment_is_ambiguous() {
        let server = MockServer::start().await;
        let mut body = vec![b' '; MAX_RESPONSE_BYTES + 1];
        body.extend_from_slice(br#"{"id":"c1"}"#);
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue/ARCH-1/comment"))
            .respond_with(ResponseTemplate::new(201).set_body_raw(body, "application/json"))
            .expect(1)
            .mount(&server)
            .await;

        let comment = test_client(&server.uri())
            .add_comment("ARCH-1", json!({"type": "doc"}))
            .await;
        assert!(
            matches!(comment, Err(JiraError::AmbiguousMutation(_))),
            "{comment:?}"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn over_size_error_body_keeps_its_status_classification() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(
                ResponseTemplate::new(401)
                    .set_body_raw(vec![b' '; MAX_RESPONSE_BYTES + 1], "text/html"),
            )
            .expect(1)
            .mount(&server)
            .await;

        let err = test_client(&server.uri())
            .myself()
            .await
            .expect_err("unauthorised");
        assert!(matches!(err, JiraError::Unauthorized(_)), "{err:?}");
        server.verify().await;
    }

    /// Starts a plain TCP listener that answers each request on its own connection with a
    /// `/myself` body sent slowly in pieces. It records the most bodies it was sending at
    /// once: from the moment the headers go out until just before the last piece.
    fn start_slow_body_listener() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let in_flight = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let most_seen = most.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let in_flight = in_flight.clone();
                let most = most.clone();
                std::thread::spawn(move || {
                    let mut seen = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut buf) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => seen.extend_from_slice(&buf[..n]),
                        }
                    }
                    let body = padded_myself(300);
                    let head = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\nconnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.flush();
                    let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(now, Ordering::SeqCst);
                    let pieces: Vec<&[u8]> = body.chunks(100).collect();
                    let (last, first) = pieces.split_last().expect("pieces");
                    for piece in first {
                        let _ = stream.write_all(piece);
                        let _ = stream.flush();
                        std::thread::sleep(Duration::from_millis(80));
                    }
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    let _ = stream.write_all(last);
                });
            }
        });
        (format!("http://{addr}"), most_seen)
    }

    #[tokio::test]
    async fn no_more_than_max_concurrency_bodies_are_read_at_once() {
        use std::sync::atomic::Ordering;

        let (uri, most_in_flight) = start_slow_body_listener();
        let client = client_with(&uri, |c| c.max_concurrency = 2);
        let (a, b, c, d) = tokio::join!(
            client.myself(),
            client.myself(),
            client.myself(),
            client.myself()
        );
        for outcome in [a, b, c, d] {
            assert_eq!(outcome.expect("read").display_name, "Ada");
        }
        let most = most_in_flight.load(Ordering::SeqCst);
        assert!(most <= 2, "{most} bodies were being read at once");
    }

    // ---------------------------------------------------------------------
    // Retry-After jitter and ceiling (#67)
    // ---------------------------------------------------------------------

    #[test]
    fn retry_after_delay_adds_jitter_and_respects_the_ceiling() {
        let ms = Duration::from_millis;
        assert_eq!(retry_after_delay(7, ms(250)), Some(ms(7_250)));
        assert_eq!(retry_after_delay(0, ms(900)), Some(ms(900)));
        // The ceiling bounds the whole wait, jitter included.
        assert_eq!(retry_after_delay(29, ms(500)), Some(ms(29_500)));
        assert_eq!(retry_after_delay(29, ms(1_000)), Some(RETRY_AFTER_CEILING));
        assert_eq!(retry_after_delay(30, ms(500)), Some(RETRY_AFTER_CEILING));
        // A request to wait longer than the ceiling is not waited for at all, so a hostile
        // or mistaken header cannot stall the app, and Jira is never asked again early.
        assert_eq!(retry_after_delay(31, ms(0)), None);
        assert_eq!(retry_after_delay(u64::MAX, ms(0)), None);
    }

    #[test]
    fn retry_after_backoff_is_jittered_upwards_only() {
        let rate_limited = JiraError::RateLimited {
            retry_after_secs: Some(2),
        };
        let delays: Vec<Duration> = (0..50)
            .map(|_| compute_backoff(&rate_limited, 1).expect("within the ceiling"))
            .collect();
        for delay in &delays {
            assert!(
                *delay >= Duration::from_secs(2)
                    && *delay <= Duration::from_secs(2) + RETRY_AFTER_MAX_JITTER,
                "{delay:?}"
            );
        }
        assert!(
            delays.iter().any(|d| *d != delays[0]),
            "every delay was the same, so there is no jitter"
        );
    }

    #[tokio::test]
    async fn retry_after_beyond_the_ceiling_is_reported_without_waiting() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "3600"))
            .expect(1)
            .mount(&server)
            .await;

        let outcome =
            tokio::time::timeout(Duration::from_secs(5), test_client(&server.uri()).myself())
                .await
                .expect("must not wait for an over-long Retry-After");
        assert!(
            matches!(
                outcome,
                Err(JiraError::RateLimited {
                    retry_after_secs: Some(3600)
                })
            ),
            "{outcome:?}"
        );
        server.verify().await;
    }

    // ---------------------------------------------------------------------
    // Transitions, editmeta and edits
    // ---------------------------------------------------------------------

    #[tokio::test]
    async fn transition_posts_to_transitions_endpoint_with_fields_and_comment() {
        let server = MockServer::start().await;
        let comment_adf = json!({ "version": 1, "type": "doc", "content": [] });
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue/ARCH-1/transitions"))
            .and(body_json(json!({
                "transition": { "id": "31" },
                "fields": { "resolution": { "name": "Done" } },
                "update": { "comment": [{ "add": { "body": comment_adf.clone() } }] }
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        test_client(&server.uri())
            .transition(
                "ARCH-1",
                TransitionRequest {
                    transition_id: TransitionId::new("31"),
                    fields: BTreeMap::from([("resolution".into(), json!({ "name": "Done" }))]),
                    comment_adf: Some(comment_adf),
                },
            )
            .await
            .expect("transition ok");
        // Only the transitions endpoint was used; status was never PUT as a field.
        let requests = server.received_requests().await.unwrap_or_default();
        assert_eq!(requests.len(), 1);
        server.verify().await;
    }

    #[tokio::test]
    async fn edit_meta_maps_allowed_values_and_missing_metadata() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-1/editmeta"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "fields": {
                    "summary": { "name": "Summary", "required": true, "schema": { "type": "string" } },
                    "priority": {
                        "name": "Priority",
                        "allowedValues": [{ "name": "High" }, { "value": "Option A" }, { "id": "99" }]
                    },
                    "customfield_10050": { "futureAttribute": { "nested": true } }
                }
            })))
            .mount(&server)
            .await;

        let meta = test_client(&server.uri())
            .edit_meta("ARCH-1")
            .await
            .expect("editmeta ok");
        let summary = &meta.fields["summary"];
        assert!(summary.required);
        assert_eq!(summary.schema_type.as_deref(), Some("string"));
        assert_eq!(
            meta.fields["priority"].allowed_values,
            vec!["High".to_owned(), "Option A".to_owned()]
        );
        let custom = &meta.fields["customfield_10050"];
        assert_eq!(custom.name, "customfield_10050");
        assert!(!custom.required);
        assert!(custom.schema_type.is_none());
    }

    #[tokio::test]
    async fn update_sends_changed_fields_and_assignee_in_one_put() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/rest/api/3/issue/ARCH-1"))
            .and(body_json(json!({
                "fields": {
                    "summary": "Refined",
                    "priority": { "name": "High" },
                    "labels": ["backend"],
                    "customfield_10020": 5,
                    "assignee": { "accountId": "acc-7" }
                }
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/rest/api/3/issue/ARCH-1/assignee"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&server)
            .await;

        test_client(&server.uri())
            .update(
                "ARCH-1",
                IssuePatch {
                    summary: Some("Refined".into()),
                    priority_name: Some("High".into()),
                    labels: Some(vec!["backend".into()]),
                    assignee_account_id: Some(Some(UserAccountId::new("acc-7"))),
                    custom_fields: BTreeMap::from([("customfield_10020".into(), json!(5))]),
                    ..Default::default()
                },
            )
            .await
            .expect("update ok");
        server.verify().await;
    }

    #[tokio::test]
    async fn an_update_naming_a_system_field_as_a_custom_field_sends_nothing() {
        let server = MockServer::start().await;
        for endpoint in [
            "/rest/api/3/issue/ARCH-1",
            "/rest/api/3/issue/ARCH-1/assignee",
        ] {
            Mock::given(method("PUT"))
                .and(path(endpoint))
                .respond_with(ResponseTemplate::new(204))
                .expect(0)
                .mount(&server)
                .await;
        }
        let client = test_client(&server.uri());
        for patch in [
            // Would overwrite the typed summary in the request body.
            IssuePatch {
                summary: Some("Typed".into()),
                custom_fields: BTreeMap::from([("summary".into(), json!("Overwritten"))]),
                ..Default::default()
            },
            // Would change the assignee through the edit, not the assign endpoint.
            IssuePatch {
                custom_fields: BTreeMap::from([(
                    "assignee".into(),
                    json!({ "accountId": "acc-7" }),
                )]),
                ..Default::default()
            },
        ] {
            let result = client.update("ARCH-1", patch).await;
            assert!(
                matches!(result, Err(JiraError::Validation { .. })),
                "{result:?}"
            );
        }
        server.verify().await;
    }

    #[tokio::test]
    async fn unassigning_alongside_field_edits_sends_a_null_assignee_in_the_same_put() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/rest/api/3/issue/ARCH-1"))
            .and(body_json(json!({
                "fields": { "summary": "Refined", "assignee": null }
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        test_client(&server.uri())
            .update(
                "ARCH-1",
                IssuePatch {
                    summary: Some("Refined".into()),
                    assignee_account_id: Some(None),
                    ..Default::default()
                },
            )
            .await
            .expect("update ok");
        assert_eq!(
            request_count(&server).await,
            1,
            "one request, nothing split"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn refused_field_and_assignee_edit_applies_neither() {
        // One request means Jira applies the whole edit or none of it: a refusal can no
        // longer leave the fields saved and the assignee not, or the other way round.
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/rest/api/3/issue/ARCH-1"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "errorMessages": [],
                "errors": { "assignee": "User cannot be assigned issues." }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let err = test_client(&server.uri())
            .update(
                "ARCH-1",
                IssuePatch {
                    summary: Some("Refined".into()),
                    assignee_account_id: Some(Some(UserAccountId::new("acc-7"))),
                    ..Default::default()
                },
            )
            .await
            .expect_err("refused");
        assert!(matches!(err, JiraError::Validation { .. }), "{err:?}");
        assert_eq!(
            request_count(&server).await,
            1,
            "no second write was attempted"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn assignee_only_patch_uses_the_assign_endpoint() {
        // Jira's assign endpoint needs only the Assign Issues permission, so a change of
        // assignee alone keeps working for people who cannot edit the issue.
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/rest/api/3/issue/ARCH-1/assignee"))
            .and(body_json(json!({ "accountId": "acc-7" })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        test_client(&server.uri())
            .update(
                "ARCH-1",
                IssuePatch {
                    assignee_account_id: Some(Some(UserAccountId::new("acc-7"))),
                    ..Default::default()
                },
            )
            .await
            .expect("assign ok");
        assert_eq!(request_count(&server).await, 1);
        server.verify().await;
    }

    #[tokio::test]
    async fn unassign_sends_null_account_id_and_empty_patch_sends_nothing() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/rest/api/3/issue/ARCH-1/assignee"))
            .and(body_json(json!({ "accountId": null })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        client
            .update("ARCH-1", IssuePatch::default())
            .await
            .expect("empty patch ok");
        assert!(
            server
                .received_requests()
                .await
                .unwrap_or_default()
                .is_empty(),
            "an empty patch must not reach Jira"
        );
        client.assign("ARCH-1", None).await.expect("unassign ok");
        server.verify().await;
    }

    #[tokio::test]
    async fn create_issue_posts_then_fetches_authoritative_issue() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue"))
            .and(body_json(json!({
                "fields": {
                    "project": { "key": "ARCH" },
                    "issuetype": { "name": "Task" },
                    "summary": "Created"
                }
            })))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(json!({ "id": "9", "key": "ARCH-9" })),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-9"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(issue_json("9", "ARCH-9", "Created")),
            )
            .expect(1)
            .mount(&server)
            .await;

        let request = CreateIssueRequest {
            project_key: ProjectKey::new("ARCH"),
            issue_type_name: "Task".into(),
            issue_type_id: None,
            parent_key: None,
            summary: "Created".into(),
            description_adf: None,
            priority_name: None,
            labels: Vec::new(),
            fields: BTreeMap::new(),
        };
        let created = test_client(&server.uri())
            .create_issue(request)
            .await
            .expect("create ok");
        assert_eq!(created.key.as_str(), "ARCH-9");
        server.verify().await;
    }

    /// Create metadata is read a page at a time until Jira has listed every issue type and
    /// field, whichever name the page gives its list (#107).
    #[tokio::test]
    async fn create_metadata_reads_every_page_of_types_and_fields() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/createmeta/ARCH/issuetypes"))
            .and(query_param("startAt", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "startAt": 0, "maxResults": 2, "total": 3,
                "issueTypes": [
                    { "id": "10000", "name": "Epic", "subtask": false, "hierarchyLevel": 1 },
                    { "id": "10001", "name": "Story", "subtask": false, "hierarchyLevel": 0 }
                ]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/createmeta/ARCH/issuetypes"))
            .and(query_param("startAt", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "startAt": 2, "maxResults": 2, "total": 3,
                "createMetaIssueType": [
                    { "id": "10003", "name": "Sub-task", "subtask": true, "hierarchyLevel": -1 }
                ]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/createmeta/ARCH/issuetypes/10001"))
            .and(query_param("startAt", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "startAt": 0, "maxResults": 2, "total": 3,
                "fields": [
                    { "fieldId": "summary", "name": "Summary", "required": true,
                      "hasDefaultValue": false, "schema": { "type": "string", "system": "summary" } },
                    { "fieldId": "reporter", "name": "Reporter", "required": true,
                      "hasDefaultValue": true, "schema": { "type": "user", "system": "reporter" } }
                ]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/createmeta/ARCH/issuetypes/10001"))
            .and(query_param("startAt", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "startAt": 2, "maxResults": 2, "total": 3,
                "results": [
                    { "fieldId": "customfield_10020", "name": "Team", "required": true,
                      "schema": { "type": "option" },
                      "allowedValues": [{ "id": "1", "value": "Platform" }] }
                ]
            })))
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        let types = client
            .create_issue_types(&ProjectKey::new("ARCH"))
            .await
            .expect("issue types");
        let summary: Vec<_> = types
            .iter()
            .map(|t| (t.id.as_str(), t.name.as_str(), t.subtask, t.hierarchy_level))
            .collect();
        assert_eq!(
            summary,
            [
                ("10000", "Epic", false, Some(1)),
                ("10001", "Story", false, Some(0)),
                ("10003", "Sub-task", true, Some(-1))
            ]
        );

        let fields = client
            .create_fields(&ProjectKey::new("ARCH"), "10001")
            .await
            .expect("fields");
        let required: Vec<_> = fields
            .iter()
            .map(|f| (f.key.as_str(), f.required))
            .collect();
        assert_eq!(
            required,
            [
                ("summary", true),
                ("reporter", false),
                ("customfield_10020", true)
            ],
            "a required field Jira fills by default need not be filled in"
        );
        assert_eq!(fields[2].allowed_options[0].name, "Platform");
    }

    /// Whether issues can be created is asked of the project itself.
    #[tokio::test]
    async fn create_permission_is_asked_for_the_project() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/mypermissions"))
            .and(query_param("projectKey", "ARCH"))
            .and(query_param("permissions", "CREATE_ISSUES"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "permissions": { "CREATE_ISSUES": { "havePermission": false } }
            })))
            .expect(1)
            .mount(&server)
            .await;
        let allowed = test_client(&server.uri())
            .can_create_issues(&ProjectKey::new("ARCH"))
            .await
            .expect("permission");
        assert!(!allowed);
        server.verify().await;
    }

    fn blocks() -> IssueLinkType {
        IssueLinkType {
            id: "10000".into(),
            name: "Blocks".into(),
            inward: "is blocked by".into(),
            outward: "blocks".into(),
        }
    }

    /// The site's link types are listed; a 404 means issue linking is turned off.
    #[tokio::test]
    async fn link_types_are_listed_or_turned_off() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issueLinkType"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issueLinkTypes": [
                    { "id": "10000", "name": "Blocks", "inward": "is blocked by",
                      "outward": "blocks", "self": "https://example.invalid/x" },
                    { "id": "10003", "name": "Relates" }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let types = test_client(&server.uri())
            .link_types()
            .await
            .expect("link types");
        assert_eq!(types, vec![blocks()], "a type without wordings is left out");

        let off = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issueLinkType"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&off)
            .await;
        let result = test_client(&off.uri()).link_types().await;
        assert!(
            matches!(
                &result,
                Err(e @ JiraError::ClientError { status: 404, message })
                    if message.contains("linking is turned off")
                        && e.actionable_message().contains("linking is turned off")
            ),
            "{result:?}"
        );
        server.verify().await;
    }

    /// Jira reads a new link's type's outward wording from `inwardIssue` to `outwardIssue`
    /// (the "from" issue, which the spec calls outward). So "ARCH-1 blocks ARCH-2" names
    /// ARCH-1 as the inward issue, and "ARCH-1 is blocked by ARCH-2" names it as the outward
    /// one. The type goes by id. Jira's 201 has no body.
    #[tokio::test]
    async fn a_link_names_its_issues_as_jira_reads_them() {
        let server = MockServer::start().await;
        for (inward, outward) in [("ARCH-1", "ARCH-2"), ("ARCH-2", "ARCH-1")] {
            Mock::given(method("POST"))
                .and(path("/rest/api/3/issueLink"))
                .and(body_json(json!({
                    "type": { "id": "10000" },
                    "inwardIssue": { "key": inward },
                    "outwardIssue": { "key": outward }
                })))
                .respond_with(ResponseTemplate::new(201))
                .expect(1)
                .mount(&server)
                .await;
        }
        let client = test_client(&server.uri());
        for direction in [LinkDirection::Outward, LinkDirection::Inward] {
            client
                .link_issues(&NewIssueLink {
                    issue_key: IssueKey::new("ARCH-1"),
                    link_type: blocks(),
                    direction,
                    other_key: IssueKey::new("ARCH-2"),
                })
                .await
                .expect("linked");
        }
        server.verify().await;
    }

    /// Jira answers 404 for several reasons when linking, so the message names them all
    /// rather than saying an issue is missing.
    #[tokio::test]
    async fn a_refused_link_says_why_it_may_be() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issueLink"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let result = test_client(&server.uri())
            .link_issues(&NewIssueLink {
                issue_key: IssueKey::new("ARCH-1"),
                link_type: blocks(),
                direction: LinkDirection::Outward,
                other_key: IssueKey::new("ARCH-2"),
            })
            .await;
        let Err(JiraError::ClientError {
            status: 404,
            message: why,
        }) = result
        else {
            panic!("{result:?}");
        };
        assert!(
            why.contains("Link Issues") && why.contains("ARCH-2"),
            "{why}"
        );
    }

    /// Permission to link is asked for the project.
    #[tokio::test]
    async fn link_permission_is_asked_for_the_project() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/mypermissions"))
            .and(query_param("projectKey", "ARCH"))
            .and(query_param("permissions", "LINK_ISSUES"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "permissions": { "LINK_ISSUES": { "havePermission": true } }
            })))
            .expect(1)
            .mount(&server)
            .await;
        let allowed = test_client(&server.uri())
            .can_link_issues(&ProjectKey::new("ARCH"))
            .await
            .expect("permission");
        assert!(allowed);
        server.verify().await;
    }

    /// A new issue names its type by id when the metadata gave one.
    #[tokio::test]
    async fn create_issue_names_its_type_by_id_when_known() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue"))
            .and(body_json(json!({
                "fields": {
                    "project": { "key": "ARCH" },
                    "issuetype": { "id": "10001" },
                    "summary": "Created"
                }
            })))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(json!({ "id": "9", "key": "ARCH-9" })),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-9"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(issue_json("9", "ARCH-9", "Created")),
            )
            .mount(&server)
            .await;
        let request = CreateIssueRequest {
            issue_type_id: Some("10001".into()),
            parent_key: None,
            ..create_request()
        };
        test_client(&server.uri())
            .create_issue(request)
            .await
            .expect("create ok");
        server.verify().await;
    }

    /// A child issue names its parent by key, and keeps it even when the created issue
    /// cannot be read back, so it still sits under its parent.
    #[tokio::test]
    async fn a_child_issue_is_created_under_its_parent() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue"))
            .and(body_json(json!({
                "fields": {
                    "project": { "key": "ARCH" },
                    "issuetype": { "id": "10003" },
                    "parent": { "key": "ARCH-1" },
                    "summary": "Created"
                }
            })))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(json!({ "id": "9", "key": "ARCH-9" })),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-9"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let request = CreateIssueRequest {
            issue_type_id: Some("10003".into()),
            parent_key: Some(IssueKey::new("ARCH-1")),
            ..create_request()
        };
        let issue = test_client(&server.uri())
            .create_issue(request)
            .await
            .expect("create ok");
        assert_eq!(issue.parent_key, Some(IssueKey::new("ARCH-1")));
        server.verify().await;
    }

    /// `fields` cannot overwrite the fields a new issue carries itself, such as its summary
    /// or project, even when the client is called directly; nothing is sent.
    #[tokio::test]
    async fn create_issue_refuses_fields_that_overwrite_its_own() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue"))
            .respond_with(ResponseTemplate::new(201))
            .expect(0)
            .mount(&server)
            .await;
        let mut request = create_request();
        request
            .fields
            .insert("project".into(), json!({ "key": "OTHER" }));
        let result = test_client(&server.uri()).create_issue(request).await;
        assert!(
            matches!(&result, Err(JiraError::Validation { field_errors, .. }) if field_errors.contains_key("project")),
            "{result:?}"
        );
        server.verify().await;
    }

    /// A create that times out may still have been made, so it is ambiguous, and sent once.
    #[tokio::test]
    async fn a_create_that_times_out_is_ambiguous_and_sent_once() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue"))
            .respond_with(ResponseTemplate::new(201).set_delay(Duration::from_secs(2)))
            .expect(1)
            .mount(&server)
            .await;
        let client = client_with(&server.uri(), |c| {
            c.request_timeout = Duration::from_millis(200);
        });
        let result = client.create_issue(create_request()).await;
        assert!(
            matches!(result, Err(JiraError::AmbiguousMutation(_))),
            "{result:?}"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn create_issue_without_key_in_response_is_an_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": "9" })))
            .mount(&server)
            .await;

        let err = test_client(&server.uri())
            .create_issue(CreateIssueRequest {
                project_key: ProjectKey::new("ARCH"),
                issue_type_name: "Task".into(),
                issue_type_id: None,
                parent_key: None,
                summary: "Created".into(),
                description_adf: None,
                priority_name: None,
                labels: Vec::new(),
                fields: BTreeMap::new(),
            })
            .await
            .expect_err("missing key");
        // The issue was created, but which one is unknown: a blind retry duplicates it.
        assert!(matches!(err, JiraError::AmbiguousMutation(_)), "{err:?}");
    }

    #[tokio::test]
    async fn parse_jql_aggregates_errors_from_all_queries() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/jql/parse"))
            .and(body_json(json!({ "queries": ["project = "] })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "queries": [{ "errors": ["Expecting a value"] }, {}]
            })))
            .mount(&server)
            .await;

        let result = test_client(&server.uri())
            .parse_jql("project = ")
            .await
            .expect("parse ok");
        assert!(!result.valid);
        assert_eq!(result.errors, vec!["Expecting a value".to_owned()]);
    }

    #[tokio::test]
    async fn assignable_users_and_versions_pass_scope_and_parse_defensively() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/user/assignable/search"))
            .and(query_param("project", "ARCH"))
            .and(query_param("query", "ada"))
            .and(query_param("startAt", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
                "accountId": "acc-1",
                "displayName": "Ada Example",
                "avatarUrls": { "48x48": "https://example.invalid/a.png" }
            }])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/user/assignable/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/project/ARCH/versions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "id": "1", "name": "1.0", "releaseDate": "2026-03-01", "released": true },
                { "id": "2", "name": "2.0", "releaseDate": "not-a-date", "startDate": null }
            ])))
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        let users = client
            .assignable_users(&ProjectKey::new("ARCH"), Some("ada"))
            .await
            .expect("users ok");
        assert_eq!(users[0].account_id.as_str(), "acc-1");
        assert_eq!(
            users[0].avatar_url.as_deref(),
            Some("https://example.invalid/a.png")
        );

        let versions = client
            .versions(&ProjectKey::new("ARCH"))
            .await
            .expect("versions ok");
        assert_eq!(
            versions[0].release_date,
            chrono::NaiveDate::from_ymd_opt(2026, 3, 1)
        );
        assert!(versions[0].released);
        assert!(versions[1].release_date.is_none());
        assert!(!versions[1].archived);
    }

    fn changelog_entry(id: &str) -> Value {
        json!({
            "id": id,
            "author": { "accountId": "acc-1", "displayName": "Ada Example" },
            "created": "2026-01-02T03:04:05.000+0000",
            "items": [{ "field": "status", "fromString": "To Do", "toString": "Done" }]
        })
    }

    /// The newest changelog entries cost at most two requests: the first page, and when Jira
    /// holds more, the last page, so a long history is not read in full for a notification
    /// check. Entries without a time are dropped, as they cannot be placed.
    #[tokio::test]
    async fn recent_changelog_reads_the_newest_page_only() {
        let server = MockServer::start().await;
        let page = |ids: std::ops::Range<u32>| -> Vec<Value> {
            ids.map(|i| changelog_entry(&i.to_string())).collect()
        };
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/LONG-1/changelog"))
            .and(query_param("startAt", "0"))
            .and(query_param("maxResults", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": page(0..100),
                "startAt": 0, "maxResults": 100, "total": 250, "isLast": false
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/LONG-1/changelog"))
            .and(query_param("startAt", "150"))
            .and(query_param("maxResults", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": page(150..250),
                "startAt": 150, "maxResults": 100, "total": 250, "isLast": true
            })))
            .expect(1)
            .mount(&server)
            .await;
        let mut short = page(0..2);
        short.push(json!({ "id": "undated", "items": [] }));
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/SHORT-1/changelog"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": short,
                "startAt": 0, "maxResults": 100, "total": 3, "isLast": true
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        let long = client.recent_changelog("LONG-1").await.expect("long");
        assert_eq!(long.len(), 100);
        assert_eq!(long.first().map(|e| e.id.as_str()), Some("150"));
        assert_eq!(long.last().map(|e| e.id.as_str()), Some("249"));
        let short = client.recent_changelog("SHORT-1").await.expect("short");
        let ids: Vec<&str> = short.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["0", "1"]);
        server.verify().await;
    }

    /// The newest comments are asked for newest first, in one request.
    #[tokio::test]
    async fn recent_comments_asks_for_the_newest_first() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-1/comment"))
            .and(query_param("orderBy", "-created"))
            .and(query_param("maxResults", "20"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "comments": [{
                    "id": "9",
                    "author": { "accountId": "acc-2", "displayName": "Bo Example" },
                    "body": { "version": 1, "type": "doc", "content": [] },
                    "created": "2026-01-02T03:04:05.000+0000",
                    "updated": "2026-01-02T03:04:05.000+0000"
                }],
                "startAt": 0, "total": 40, "maxResults": 20
            })))
            .expect(1)
            .mount(&server)
            .await;
        let comments = test_client(&server.uri())
            .recent_comments("ARCH-1", 20)
            .await
            .expect("comments");
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].author.account_id.as_str(), "acc-2");
        server.verify().await;
    }

    fn at(time: &str) -> chrono::DateTime<chrono::Utc> {
        parse_jira_datetime(time).expect("a time")
    }

    fn comment_by(id: u32, by: &str) -> Value {
        json!({
            "id": id.to_string(),
            "author": { "accountId": by, "displayName": "Bo Example" },
            "body": { "version": 1, "type": "doc", "content": [] },
            "created": "2026-01-02T03:04:05.000+0000"
        })
    }

    /// Issue `id` as a bulk fetch returns it with its newest changes and comments.
    fn active_issue(id: &str, changes: u32, comments: u32, all_comments: u32) -> Value {
        let histories: Vec<Value> = (0..changes)
            .map(|i| changelog_entry(&i.to_string()))
            .collect();
        let shown: Vec<Value> = (0..comments).map(|i| comment_by(i, "bo")).collect();
        json!({
            "id": id,
            "key": format!("ARCH-{id}"),
            "fields": {
                "updated": "2026-01-05T00:00:00.000+0000",
                "comment": { "comments": shown, "total": all_comments, "startAt": 0 }
            },
            "changelog": {
                "histories": histories, "total": changes, "startAt": 0, "maxResults": 40
            }
        })
    }

    async fn mount_bulk_fetch(server: &MockServer, issues: &[Value]) {
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue/bulkfetch"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "issues": issues })))
            .mount(server)
            .await;
    }

    fn issue_ids(ids: &[&str]) -> Vec<IssueId> {
        ids.iter().map(|id| IssueId::new(*id)).collect()
    }

    /// One request answers for every issue asked about. An issue Jira leaves out is left out.
    #[tokio::test]
    async fn recent_activity_is_read_in_one_bulk_fetch() {
        let server = MockServer::start().await;
        let mut first = active_issue("1", 2, 1, 1);
        first["changelog"]["histories"][0]["items"][0]["fieldId"] = json!("status");
        mount_bulk_fetch(&server, &[first, active_issue("2", 0, 0, 0)]).await;

        let client = test_client(&server.uri());
        let read = client
            .recent_activity(&issue_ids(&["1", "2", "3"]))
            .await
            .expect("activity");

        let ids: Vec<&str> = read.iter().map(|a| a.issue.as_str()).collect();
        assert_eq!(ids, ["1", "2"]);
        assert_eq!(read[0].updated_at, at("2026-01-05T00:00:00Z"));
        assert_eq!(read[0].history.len(), 2);
        assert_eq!(read[0].history[0].created_at, at("2026-01-02T03:04:05Z"));
        let item = &read[0].history[0].items[0];
        assert_eq!(item.field_id.as_deref(), Some("status"));
        assert_eq!(read[0].comments[0].author.account_id.as_str(), "bo");
        for issue in &read {
            assert!(
                issue.history_complete && issue.comments_complete,
                "{issue:?}"
            );
        }
        let requests = server.received_requests().await.expect("recorded");
        assert_eq!(requests.len(), 1);
        let body: Value = serde_json::from_slice(&requests[0].body).expect("JSON");
        assert_eq!(
            body,
            json!({
                "issueIdsOrKeys": ["1", "2", "3"],
                "fields": ["updated", "comment"],
                "expand": ["changelog"]
            })
        );
        assert!(client.recent_activity(&[]).await.expect("none").is_empty());
        let requests = server.received_requests().await.expect("recorded");
        assert_eq!(requests.len(), 1, "nothing to ask about");
    }

    /// Jira cuts a changelog at 40 entries, and an issue's comments at a number it does not
    /// document, so a full or short page is not taken for all there is.
    #[tokio::test]
    async fn recent_activity_says_where_older_entries_may_be_missing() {
        let server = MockServer::start().await;
        let mut unreadable = active_issue("4", 2, 0, 0);
        unreadable["changelog"]["histories"][0]["created"] = json!("garbage");
        let mut without = active_issue("5", 0, 0, 0);
        without
            .as_object_mut()
            .expect("an issue")
            .remove("changelog");
        let mut more = active_issue("6", 2, 0, 0);
        more["changelog"]["total"] = json!(3);
        mount_bulk_fetch(
            &server,
            &[
                active_issue("1", 39, 0, 0),
                active_issue("2", 40, 0, 0),
                unreadable,
                without,
                more,
            ],
        )
        .await;
        let read = test_client(&server.uri())
            .recent_activity(&issue_ids(&["1", "2", "4", "5", "6"]))
            .await
            .expect("activity");
        let complete: Vec<_> = read
            .iter()
            .map(|a| (a.issue.as_str(), a.history.len(), a.history_complete))
            .collect();
        assert_eq!(
            complete,
            [
                ("1", 39, true),
                ("2", 40, false),
                ("4", 1, false),
                ("5", 0, false),
                ("6", 2, false)
            ]
        );
    }

    /// Where the bulk fetch may not hold an issue's newest comments, they are asked for.
    #[tokio::test]
    async fn recent_activity_asks_for_the_newest_comments_it_may_lack() {
        let server = MockServer::start().await;
        mount_bulk_fetch(
            &server,
            &[
                active_issue("1", 0, 19, 19),
                active_issue("2", 0, 20, 20),
                active_issue("3", 0, 5, 30),
                active_issue("4", 0, 5, 30),
            ],
        )
        .await;
        for (id, newest) in [("2", 20), ("3", 4)] {
            let comments: Vec<Value> = (0..newest).map(|i| comment_by(i, "cy")).collect();
            Mock::given(method("GET"))
                .and(path(format!("/rest/api/3/issue/{id}/comment")))
                .and(query_param("orderBy", "-created"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(json!({ "comments": comments })),
                )
                .expect(1)
                .mount(&server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/4/comment"))
            .respond_with(ResponseTemplate::new(403))
            .expect(1)
            .mount(&server)
            .await;

        let read = test_client(&server.uri())
            .recent_activity(&issue_ids(&["1", "2", "3", "4"]))
            .await
            .expect("activity");
        let comments: Vec<_> = read
            .iter()
            .map(|a| {
                let by = a.comments[0].author.account_id.as_str();
                (a.issue.as_str(), a.comments.len(), by, a.comments_complete)
            })
            .collect();
        assert_eq!(
            comments,
            [
                ("1", 19, "bo", true),
                ("2", 20, "cy", false),
                ("3", 4, "cy", true),
                // What it holds may still show an update, though not that there is none.
                ("4", 5, "bo", false)
            ]
        );
        server.verify().await;
    }

    /// A rate limit that outlasts the client's retries reaches the caller with Jira's
    /// `Retry-After`, so a notification check can back off.
    #[tokio::test]
    async fn recent_reads_report_a_rate_limit_with_its_retry_after() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "0"))
            .mount(&server)
            .await;
        let client = test_client(&server.uri());
        for err in [
            client
                .recent_changelog("ARCH-1")
                .await
                .expect_err("limited"),
            client
                .recent_comments("ARCH-1", 20)
                .await
                .expect_err("limited"),
        ] {
            assert!(matches!(
                err,
                JiraError::RateLimited {
                    retry_after_secs: Some(0)
                }
            ));
        }
    }

    #[tokio::test]
    async fn changelog_follows_offset_pages_until_is_last() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-1/changelog"))
            .and(query_param("startAt", "0"))
            .and(query_param("maxResults", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [changelog_entry("1"), changelog_entry("2")],
                "startAt": 0, "maxResults": 2, "total": 3, "isLast": false
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-1/changelog"))
            .and(query_param("startAt", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [changelog_entry("3")],
                "startAt": 2, "maxResults": 2, "total": 3, "isLast": true
            })))
            .expect(1)
            .mount(&server)
            .await;

        let history = test_client(&server.uri())
            .changelog("ARCH-1")
            .await
            .expect("changelog");
        let ids: Vec<&str> = history.entries.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(ids, vec!["1", "2", "3"]);
        server.verify().await;
    }

    #[tokio::test]
    async fn changelog_pagination_is_bounded_and_stops_on_empty_pages() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/LOOP-1/changelog"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [changelog_entry("x")],
                "isLast": false
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/EMPTY-1/changelog"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [],
                "isLast": false
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        let looping = client.changelog("LOOP-1").await.expect("bounded");
        assert_eq!(looping.entries.len(), MAX_COLLECTION_PAGES);
        assert!(
            client
                .changelog("EMPTY-1")
                .await
                .expect("empty")
                .entries
                .is_empty()
        );
        assert_eq!(request_count(&server).await, MAX_COLLECTION_PAGES + 1);
    }

    #[tokio::test]
    async fn changelog_says_whether_it_reached_the_last_page() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/DONE-1/changelog"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [changelog_entry("1")],
                "startAt": 0, "maxResults": 100, "total": 1, "isLast": true
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/LOOP-1/changelog"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [changelog_entry("x")],
                "isLast": false
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/EMPTY-1/changelog"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [],
                "isLast": false
            })))
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        assert!(client.changelog("DONE-1").await.expect("done").complete);
        let looping = client.changelog("LOOP-1").await.expect("bounded");
        assert!(!looping.complete, "the page bound cut it short");
        let empty = client.changelog("EMPTY-1").await.expect("empty");
        assert!(
            !empty.complete,
            "an empty page not marked last is no proof of the end"
        );
    }

    #[tokio::test]
    async fn assignable_users_page_past_short_pages_until_an_empty_page() {
        let server = MockServer::start().await;
        let user = |id: &str| json!({ "accountId": id, "displayName": id });
        // The endpoint filters after fetching, so a short page does not mean the end.
        Mock::given(method("GET"))
            .and(path("/rest/api/3/user/assignable/search"))
            .and(query_param("project", "ARCH"))
            .and(query_param("startAt", "0"))
            .and(query_param("maxResults", "50"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([user("acc-1")])))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/user/assignable/search"))
            .and(query_param("startAt", "50"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!([user("acc-2"), user("acc-1")])),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/user/assignable/search"))
            .and(query_param("startAt", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .expect(1)
            .mount(&server)
            .await;

        let users = test_client(&server.uri())
            .assignable_users(&ProjectKey::new("ARCH"), None)
            .await
            .expect("users");
        let ids: Vec<&str> = users.iter().map(|u| u.account_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["acc-1", "acc-2"],
            "pages are joined and de-duplicated"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn assignable_user_search_sends_the_query_and_reads_one_window() {
        let server = MockServer::start().await;
        let users: Vec<Value> = (0..50)
            .map(|n| json!({ "accountId": format!("acc-{n}"), "displayName": format!("Ada {n}") }))
            .collect();
        // A full window: the old prefetch would go on to read more.
        Mock::given(method("GET"))
            .and(path("/rest/api/3/user/assignable/search"))
            .and(query_param("project", "ARCH"))
            .and(query_param("query", "ada"))
            .and(query_param("startAt", "0"))
            .and(query_param("maxResults", "50"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!(users)))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/user/assignable/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!(users)))
            .with_priority(10)
            .mount(&server)
            .await;

        let found = test_client(&server.uri())
            .search_assignable_users(&ProjectKey::new("ARCH"), Some("ada"))
            .await
            .expect("users");
        assert_eq!(found.len(), 50);
        assert_eq!(
            request_count(&server).await,
            1,
            "one request, not every page"
        );
    }

    #[tokio::test]
    async fn assignable_user_pagination_is_bounded() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/user/assignable/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "accountId": "same", "displayName": "Same" }
            ])))
            .mount(&server)
            .await;

        let users = test_client(&server.uri())
            .assignable_users(&ProjectKey::new("ARCH"), None)
            .await
            .expect("bounded");
        assert_eq!(users.len(), 1);
        assert_eq!(request_count(&server).await, MAX_COLLECTION_PAGES);
    }

    // ---------------------------------------------------------------------
    // Defensive DTO mapping
    // ---------------------------------------------------------------------

    #[test]
    fn issue_mapping_tolerates_missing_null_and_unfamiliar_fields() {
        let dto: IssueDto = serde_json::from_value(json!({
            "id": "10001",
            "key": "ARCH-7",
            "fields": {
                "description": null,
                "priority": null,
                "assignee": null,
                "status": { "unexpected": "shape" },
                "labels": "not-an-array",
                "customfield_1": null,
                "customfield_2": { "value": "kept" },
                "someFutureField": [1, 2, 3]
            },
            "unexpectedTopLevel": true
        }))
        .expect("dto");
        let issue = map_issue_dto(&SiteId::new("s"), dto);
        assert_eq!(issue.summary, "");
        assert_eq!(issue.project_key.as_str(), "ARCH");
        assert_eq!(issue.status.category, StatusCategory::Unknown);
        assert_eq!(issue.issue_type.name, "Task");
        assert!(issue.priority.is_none());
        assert!(issue.description_adf.is_none());
        assert!(issue.assignee.is_none());
        assert!(issue.labels.is_empty());
        assert_eq!(issue.comment_count, 0);
        assert!(!issue.custom_fields.contains_key("customfield_1"));
        assert_eq!(issue.custom_fields["customfield_2"]["value"], "kept");
        assert!(!issue.custom_fields.contains_key("someFutureField"));

        let bare: IssueDto =
            serde_json::from_value(json!({ "id": "1", "key": "OPS-1" })).expect("bare dto");
        let bare_issue = map_issue_dto(&SiteId::new("s"), bare);
        assert_eq!(bare_issue.project_key.as_str(), "OPS");
        assert_eq!(bare_issue.updated_at, bare_issue.created_at);
    }

    #[test]
    fn issue_mapping_reads_the_issue_types_hierarchy_level() {
        let typed = |issuetype: serde_json::Value| {
            let dto: IssueDto = serde_json::from_value(json!({
                "id": "1",
                "key": "ARCH-1",
                "fields": { "issuetype": issuetype }
            }))
            .expect("dto");
            map_issue_dto(&SiteId::new("s"), dto).issue_type
        };

        let epica = typed(json!({
            "id": "10000", "name": "Épica", "subtask": false, "hierarchyLevel": 1
        }));
        assert_eq!(epica.name, "Épica");
        assert_eq!(epica.hierarchy_level, Some(1));
        assert!(epica.is_epic());

        let subtask = typed(json!({
            "id": "10003", "name": "Subtarea", "subtask": true, "hierarchyLevel": -1
        }));
        assert_eq!(subtask.hierarchy_level, Some(-1));

        // Missing, null, fractional or out-of-range levels are left unknown.
        for level in [json!(null), json!(1.5), json!("1"), json!(i64::MAX)] {
            let odd = typed(json!({ "id": "10000", "name": "Epic", "hierarchyLevel": level }));
            assert_eq!(odd.hierarchy_level, None, "{level}");
        }
        assert_eq!(
            typed(json!({ "id": "10000", "name": "Epic" })).hierarchy_level,
            None
        );
    }

    #[test]
    fn issue_mapping_reads_full_payload() {
        let dto: IssueDto = serde_json::from_value(json!({
            "id": "10001",
            "key": "ARCH-7",
            "fields": {
                "summary": "Full",
                "priority": { "id": "2", "name": "High", "iconUrl": "https://example.invalid/p.svg" },
                "assignee": { "accountId": "acc-1", "displayName": "Ada Example" },
                "labels": ["a", 5, "b"],
                "fixVersions": [{ "name": "1.0" }, { "id": "no-name" }],
                "parent": { "key": "ARCH-1" },
                "duedate": "2026-05-01",
                "created": "2026-01-02T03:04:05.000+0000",
                "updated": "2026-01-03T03:04:05.000+1000",
                "comment": { "total": 4 },
                "issuelinks": [
                    {
                        "id": "l1",
                        "type": { "id": "10000", "inward": "is blocked by", "outward": "blocks" },
                        "outwardIssue": { "key": "ARCH-8", "fields": { "summary": "Next", "status": { "name": "To Do" } } }
                    },
                    {
                        "id": "l2",
                        "type": { "inward": "is blocked by", "outward": "blocks" },
                        "inwardIssue": { "key": "ARCH-6" }
                    },
                    { "id": "l3", "type": {} }
                ]
            }
        }))
        .expect("dto");
        let issue = map_issue_dto(&SiteId::new("s"), dto);
        let priority = issue.priority.expect("priority");
        assert_eq!(priority.name, "High");
        assert_eq!(
            issue.assignee.map(|a| a.account_id),
            Some(UserAccountId::new("acc-1"))
        );
        assert_eq!(issue.labels, vec!["a".to_owned(), "b".to_owned()]);
        assert_eq!(issue.fix_versions, vec!["1.0".to_owned()]);
        assert_eq!(issue.parent_key, Some(IssueKey::new("ARCH-1")));
        assert_eq!(issue.comment_count, 4);
        assert_eq!(
            issue.updated_at.to_rfc3339(),
            "2026-01-02T17:04:05+00:00",
            "offsets without a colon are normalised to UTC"
        );
        assert_eq!(issue.links.len(), 2);
        assert_eq!(issue.links[0].relation, "blocks");
        assert_eq!(issue.links[0].target_key.as_str(), "ARCH-8");
        assert_eq!(issue.links[0].target_status.as_deref(), Some("To Do"));
        assert_eq!(issue.links[1].relation, "is blocked by");
        assert_eq!(issue.links[1].target_summary, "");
        assert_eq!(
            (
                issue.links[0].link_type_id.as_deref(),
                issue.links[0].direction
            ),
            (Some("10000"), Some(LinkDirection::Outward))
        );
        assert_eq!(
            (
                issue.links[1].link_type_id.as_deref(),
                issue.links[1].direction
            ),
            (None, Some(LinkDirection::Inward))
        );
    }

    #[tokio::test]
    async fn comments_take_their_issue_id_from_jira_not_from_the_requested_key() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-1/comment"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "comments": [
                    {
                        "id": "1",
                        "self": "https://example.atlassian.net/rest/api/3/issue/10010/comment/1"
                    },
                    { "id": "2" }
                ],
                "startAt": 0, "total": 2, "maxResults": 50
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue/ARCH-1/comment"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "id": "3",
                "self": "https://example.atlassian.net/rest/api/3/issue/10010/comment/3"
            })))
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        let page = client
            .comments("ARCH-1", PageRequest::default())
            .await
            .expect("comments");
        assert_eq!(page.comments[0].issue_id.as_str(), "10010");
        // Without Jira's link the id is unknown, and a key is never passed off as one.
        assert_eq!(page.comments[1].issue_id.as_str(), "");
        let added = client
            .add_comment("ARCH-1", json!({"type": "doc"}))
            .await
            .expect("added");
        assert_eq!(added.issue_id.as_str(), "10010");
    }

    #[test]
    fn comment_issue_id_is_read_only_from_a_numeric_issue_segment() {
        let id_from = |link: Option<&str>, requested: &str| {
            let dto: CommentDto =
                serde_json::from_value(json!({ "id": "c1", "self": link })).expect("dto");
            map_comment_dto(requested, dto).issue_id
        };
        let link = "https://example.atlassian.net/rest/api/3/issue/10010/comment/c1";
        assert_eq!(id_from(Some(link), "ARCH-1").as_str(), "10010");
        // A requested numeric id is the issue id; a key is not.
        assert_eq!(id_from(None, "10020").as_str(), "10020");
        assert_eq!(id_from(None, "ARCH-1").as_str(), "");
        let keyed = "https://example.atlassian.net/rest/api/3/issue/ARCH-1/comment/c1";
        assert_eq!(id_from(Some(keyed), "ARCH-1").as_str(), "");
        assert_eq!(id_from(Some("not a link"), "ARCH-1").as_str(), "");
    }

    /// A missing or unreadable created time is unknown rather than "now", and an unreadable
    /// updated time falls back to the created one, as a missing one does (#24).
    #[test]
    fn unreadable_times_are_unknown_not_now() {
        let issue = |fields: Value| {
            let dto: IssueDto =
                serde_json::from_value(json!({ "id": "1", "key": "ARCH-1", "fields": fields }))
                    .expect("dto");
            map_issue_dto(&SiteId::new("s"), dto)
        };
        let created = parse_jira_datetime("2026-12-04T10:15:30.000+0000").expect("time");

        let missing = issue(json!({}));
        assert_eq!(
            (missing.created_at, missing.updated_at),
            (UNKNOWN_TIME, UNKNOWN_TIME)
        );
        let garbage = issue(json!({ "created": "garbage", "updated": "garbage" }));
        assert_eq!(
            (garbage.created_at, garbage.updated_at),
            (UNKNOWN_TIME, UNKNOWN_TIME)
        );
        let bad_update = issue(json!({ "created": "2026-12-04T10:15:30.000+0000",
                                       "updated": "garbage" }));
        assert_eq!(
            (bad_update.created_at, bad_update.updated_at),
            (created, created)
        );

        let comment = |value: Value| {
            let dto: CommentDto = serde_json::from_value(value).expect("dto");
            map_comment_dto("10001", dto)
        };
        let missing = comment(json!({ "id": "c1" }));
        assert_eq!(
            (missing.created_at, missing.updated_at),
            (UNKNOWN_TIME, UNKNOWN_TIME)
        );
        let garbage = comment(json!({ "id": "c2", "created": "garbage", "updated": "garbage" }));
        assert_eq!(
            (garbage.created_at, garbage.updated_at),
            (UNKNOWN_TIME, UNKNOWN_TIME)
        );
        let bad_update = comment(
            json!({ "id": "c3", "created": "2026-12-04T10:15:30.000+0000",
                                         "updated": "garbage" }),
        );
        assert_eq!(
            (bad_update.created_at, bad_update.updated_at),
            (created, created)
        );
    }

    /// The full history keeps an entry whose time is unreadable, with the time unknown; the
    /// recent changes checked for notifications leave it out, as they do an entry with no
    /// time, since it cannot be placed among the changes since a check (#24).
    #[tokio::test]
    async fn history_entries_with_unreadable_times_are_unknown_or_left_out() {
        let server = MockServer::start().await;
        let body = json!({
            "isLast": true, "startAt": 0, "maxResults": 100, "total": 3,
            "values": [
                changelog_entry("dated"),
                { "id": "garbled", "created": "garbage", "items": [] },
                { "id": "undated", "items": [] }
            ]
        });
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-1/changelog"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        let client = test_client(&server.uri());

        let history = client.changelog("ARCH-1").await.expect("history");
        let times: Vec<(&str, bool)> = history
            .entries
            .iter()
            .map(|e| (e.id.as_str(), e.created_at == UNKNOWN_TIME))
            .collect();
        assert_eq!(
            times,
            vec![("dated", false), ("garbled", true), ("undated", true)]
        );

        let recent = client.recent_changelog("ARCH-1").await.expect("recent");
        let ids: Vec<&str> = recent.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["dated"]);
    }

    #[test]
    fn comment_without_author_or_body_maps_to_safe_placeholders() {
        let dto: CommentDto = serde_json::from_value(json!({ "id": "c1" })).expect("dto");
        let comment = map_comment_dto("10001", dto);
        assert_eq!(comment.author.display_name, "Unknown user");
        assert_eq!(comment.body_adf["type"], "doc");
        assert_eq!(comment.issue_id.as_str(), "10001");
    }

    #[test]
    fn users_with_null_or_missing_names_map_to_a_former_user_placeholder() {
        for record in [
            json!({ "accountId": "acc-9", "displayName": null }),
            json!({ "accountId": "acc-9" }),
            json!({ "accountId": "acc-9", "displayName": "" }),
            json!({ "accountId": "acc-9", "displayName": null, "avatarUrls": null,
                    "emailAddress": null }),
        ] {
            let user = serde_json::from_value::<UserDto>(record.clone())
                .ok()
                .and_then(UserDto::into_user_ref);
            let Some(user) = user else {
                panic!("{record} should map");
            };
            assert_eq!(user.account_id.as_str(), "acc-9");
            assert_eq!(user.display_name, "Former user");
        }
    }

    #[test]
    fn users_without_an_account_id_are_not_mapped() {
        for record in [
            json!({ "displayName": "No id" }),
            json!({ "accountId": null, "displayName": "No id" }),
            json!({ "accountId": "", "displayName": "No id" }),
        ] {
            let user = serde_json::from_value::<UserDto>(record.clone())
                .ok()
                .and_then(UserDto::into_user_ref);
            assert!(user.is_none(), "{record}");
        }
    }

    #[test]
    fn unfamiliar_user_fields_are_ignored() {
        let user = serde_json::from_value::<UserDto>(json!({
            "accountId": "acc-1",
            "displayName": "Ada Example",
            "accountType": "something-new",
            "timeZone": "Europe/London",
            "active": null
        }))
        .ok()
        .and_then(UserDto::into_user_ref);
        assert_eq!(user.map(|u| u.display_name), Some("Ada Example".to_owned()));
    }

    #[test]
    fn issue_assignee_with_a_null_name_is_kept_as_a_former_user() {
        let dto: IssueDto = serde_json::from_value(json!({
            "id": "1",
            "key": "ARCH-1",
            "fields": {
                "assignee": { "accountId": "acc-gone", "displayName": null },
                "reporter": { "displayName": "No account id" }
            }
        }))
        .expect("dto");
        let issue = map_issue_dto(&SiteId::new("s"), dto);
        let assignee = issue.assignee.expect("assignee kept");
        assert_eq!(assignee.account_id.as_str(), "acc-gone");
        assert_eq!(assignee.display_name, "Former user");
        assert!(issue.reporter.is_none());
    }

    #[test]
    fn explicit_nulls_decode_like_missing_defaults() {
        let meta: FieldMetaDto = serde_json::from_value(json!({
            "name": "Priority",
            "required": null,
            "allowedValues": null
        }))
        .expect("allowedValues: null decodes");
        assert!(meta.allowed_values.is_empty());
        assert!(!meta.required);

        let transitions: TransitionsResponseDto = serde_json::from_value(json!({
            "transitions": [{
                "id": "31",
                "name": "Done",
                "to": { "id": "3", "name": "Done" },
                "hasScreen": null,
                "fields": null
            }]
        }))
        .expect("fields: null decodes");
        assert!(transitions.transitions[0].fields.is_empty());

        assert!(
            serde_json::from_value::<TransitionsResponseDto>(json!({ "transitions": null }))
                .is_ok()
        );
        assert!(serde_json::from_value::<EditMetaDto>(json!({ "fields": null })).is_ok());
        let issue: IssueDto =
            serde_json::from_value(json!({ "id": "1", "key": "A-1", "fields": null }))
                .expect("issue fields: null decodes");
        assert!(issue.fields.is_empty());
        let comments: CommentsPageDto = serde_json::from_value(json!({
            "comments": null, "startAt": null, "total": null, "maxResults": null
        }))
        .expect("comment page nulls decode");
        assert!(comments.comments.is_empty());
        let changelog: ChangelogPageDto = serde_json::from_value(json!({
            "values": [{ "id": "1", "items": null }]
        }))
        .expect("changelog nulls decode");
        assert!(changelog.values[0].items.is_empty());
        let search: SearchJqlResponseDto =
            serde_json::from_value(json!({ "issues": null })).expect("search nulls decode");
        assert!(search.issues.is_empty());
        let projects: ProjectSearchDto = serde_json::from_value(json!({
            "values": null, "startAt": null, "isLast": null
        }))
        .expect("project page nulls decode");
        assert!(projects.values.is_empty());
        let errors: JiraErrorBodyDto =
            serde_json::from_value(json!({ "errorMessages": null, "errors": null }))
                .expect("error body nulls decode");
        assert!(errors.error_messages.is_empty());
        let me: MyselfDto = serde_json::from_value(json!({
            "accountId": "acc-1", "displayName": "Ada", "active": null
        }))
        .expect("myself nulls decode");
        assert!(
            me.active,
            "null `active` defaults to true like a missing one"
        );
    }

    #[test]
    fn issue_link_with_a_null_outward_issue_keeps_the_inward_link() {
        let dto: IssueDto = serde_json::from_value(json!({
            "id": "1",
            "key": "ARCH-1",
            "fields": {
                "issuelinks": [{
                    "id": "l1",
                    "type": { "inward": "is blocked by", "outward": "blocks" },
                    "outwardIssue": null,
                    "inwardIssue": { "key": "ARCH-6" }
                }]
            }
        }))
        .expect("dto");
        let issue = map_issue_dto(&SiteId::new("s"), dto);
        assert_eq!(issue.links.len(), 1, "{:?}", issue.links);
        assert_eq!(issue.links[0].relation, "is blocked by");
        assert_eq!(issue.links[0].target_key.as_str(), "ARCH-6");
    }

    #[tokio::test]
    async fn comment_page_with_unusual_authors_keeps_every_comment() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-1/comment"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "startAt": 0,
                "total": 3,
                "comments": [
                    { "id": "c1", "author": { "accountId": "acc-1", "displayName": "Ada" } },
                    { "id": "c2", "author": { "accountId": "acc-gone", "displayName": null } },
                    { "id": "c3", "author": { "accountId": 42, "displayName": ["odd"] } }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let page = test_client(&server.uri())
            .comments("ARCH-1", PageRequest::default())
            .await
            .expect("the page decodes");
        let names: Vec<_> = page
            .comments
            .iter()
            .map(|c| c.author.display_name.as_str())
            .collect();
        assert_eq!(names, ["Ada", "Former user", "Unknown user"]);
        assert!(page.is_last);
    }

    #[tokio::test]
    async fn changelog_page_with_unusual_authors_keeps_every_entry() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-1/changelog"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "isLast": true,
                "values": [
                    { "id": "h1", "author": { "accountId": "acc-gone", "displayName": null },
                      "items": [] },
                    { "id": "h2", "author": "not a user", "items": [] }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let history = test_client(&server.uri())
            .changelog("ARCH-1")
            .await
            .expect("the page decodes");
        assert_eq!(history.entries.len(), 2);
        assert_eq!(
            history.entries[0]
                .author
                .as_ref()
                .map(|a| a.display_name.as_str()),
            Some("Former user")
        );
        assert!(history.entries[1].author.is_none());
    }

    #[tokio::test]
    async fn assignable_user_pages_skip_records_that_cannot_be_mapped() {
        let server = MockServer::start().await;
        // The first page holds nothing usable; paging must still go on to the next one.
        Mock::given(method("GET"))
            .and(path("/rest/api/3/user/assignable/search"))
            .and(query_param("startAt", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                "not a user",
                { "displayName": "No account id" }
            ])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/user/assignable/search"))
            .and(query_param(
                "startAt",
                ASSIGNABLE_USERS_PAGE_SIZE.to_string().as_str(),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "accountId": "acc-1", "displayName": "Ada Example", "accountType": "new-kind" },
                { "accountId": 7 },
                { "accountId": "acc-gone", "displayName": null }
            ])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/user/assignable/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        let users = client
            .assignable_users(&ProjectKey::new("ARCH"), None)
            .await
            .expect("users ok");
        let ids: Vec<_> = users.iter().map(|u| u.account_id.as_str()).collect();
        assert_eq!(ids, ["acc-1", "acc-gone"]);
        assert_eq!(users[1].display_name, "Former user");

        let searched = client
            .search_assignable_users(&ProjectKey::new("ARCH"), None)
            .await
            .expect("search ok");
        assert!(searched.is_empty(), "{searched:?}");
    }

    #[test]
    fn parses_jira_datetime_variants() {
        let expected = "2026-12-04T10:15:30+00:00";
        assert_eq!(
            parse_jira_datetime("2026-12-04T10:15:30.000+0000").map(|t| t.to_rfc3339()),
            Some(expected.to_owned())
        );
        assert_eq!(
            parse_jira_datetime("2026-12-04T10:15:30Z").map(|t| t.to_rfc3339()),
            Some(expected.to_owned())
        );
        // An unreadable time is unknown, never "now" (#24).
        assert_eq!(parse_jira_datetime("garbage"), None);
        assert_eq!(parse_jira_datetime(""), None);
    }

    // ---------------------------------------------------------------------
    // Authentication, redirects and URL safety
    // ---------------------------------------------------------------------

    #[test]
    fn the_authorization_value_is_built_in_a_buffer_wiped_on_drop() {
        // Credentials of every length modulo 3, so each padding case is built in place.
        for token in ["tok", "toke", "token"] {
            let auth = JiraAuth::PersonalBasic {
                email: "dev@example.com".into(),
                token: SecretToken::new(token),
            };
            let expected = format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD
                    .encode(format!("dev@example.com:{token}"))
            );
            let value: zeroize::Zeroizing<Vec<u8>> =
                authorization_value(&auth).expect("authorization value");
            assert_eq!(value.as_slice(), expected.as_bytes());
        }
        let bearer = JiraAuth::OAuthBearer {
            access_token: SecretToken::new("oauth-access"),
        };
        let value = authorization_value(&bearer).expect("authorization value");
        assert_eq!(value.as_slice(), b"Bearer oauth-access");

        let header = test_client("https://example.atlassian.net")
            .auth_header()
            .expect("header");
        assert!(header.is_sensitive());
    }

    #[tokio::test]
    async fn sends_basic_auth_for_personal_tokens_and_bearer_for_oauth() {
        let server = MockServer::start().await;
        let basic =
            base64::engine::general_purpose::STANDARD.encode("dev@example.com:secret-token");
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .and(header("Authorization", format!("Basic {basic}").as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "accountId": "acc-basic", "displayName": "Basic"
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .and(header("Authorization", "Bearer oauth-access"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "accountId": "acc-oauth", "displayName": "OAuth"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let basic_me = test_client(&server.uri()).myself().await.expect("basic");
        assert_eq!(basic_me.account_id.as_str(), "acc-basic");

        let cfg = JiraCloudConfig::for_site(SiteId::new("s"), &server.uri()).expect("cfg");
        let oauth = JiraCloudClient::new(
            cfg,
            JiraAuth::OAuthBearer {
                access_token: SecretToken::new("oauth-access"),
            },
        )
        .expect("client");
        let oauth_me = oauth.myself().await.expect("oauth");
        assert_eq!(oauth_me.account_id.as_str(), "acc-oauth");
        server.verify().await;
    }

    /// The User-Agent names the client and follows the crate version, so a release cannot ship
    /// with a stale version string.
    #[tokio::test]
    async fn user_agent_carries_the_crate_version() {
        let server = MockServer::start().await;
        let user_agent = format!("rusty-jira/{}", env!("CARGO_PKG_VERSION"));
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .and(header("User-Agent", user_agent.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "accountId": "acc-ua", "displayName": "Agent"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let me = test_client(&server.uri()).myself().await.expect("myself");
        assert_eq!(me.account_id.as_str(), "acc-ua");
        server.verify().await;
    }

    #[tokio::test]
    async fn redirects_never_reach_another_origin_for_reads_or_writes() {
        let jira = MockServer::start().await;
        let other_origin = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(301).insert_header(
                "Location",
                format!("{}/rest/api/3/myself", other_origin.uri()).as_str(),
            ))
            .mount(&jira)
            .await;
        Mock::given(method("PUT"))
            .and(path("/rest/api/3/issue/ARCH-1"))
            .respond_with(ResponseTemplate::new(307).insert_header(
                "Location",
                format!("{}/rest/api/3/issue/ARCH-1", other_origin.uri()).as_str(),
            ))
            .mount(&jira)
            .await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&other_origin)
            .await;

        let client = test_client(&jira.uri());
        assert!(matches!(
            client.myself().await,
            Err(JiraError::InvalidConfiguration(_))
        ));
        let write = client
            .update(
                "ARCH-1",
                IssuePatch {
                    summary: Some("x".into()),
                    ..Default::default()
                },
            )
            .await;
        assert!(matches!(write, Err(JiraError::InvalidConfiguration(_))));
        other_origin.verify().await;
    }

    #[test]
    fn site_url_validation_requires_https_and_normalises_rest_base() {
        let base = |raw: &str| {
            JiraCloudConfig::for_site(SiteId::new("s"), raw).map(|c| c.rest_base_url.to_string())
        };
        assert_eq!(
            base("https://example.atlassian.net/").expect("ok"),
            "https://example.atlassian.net/rest/api/3"
        );
        assert_eq!(
            base("  https://example.atlassian.net/rest/api/3/?x=1#frag ").expect("ok"),
            "https://example.atlassian.net/rest/api/3"
        );
        assert!(base("http://127.0.0.1:8080").is_ok());
        assert!(base("http://localhost:8080").is_ok());
        for rejected in [
            "http://[::2]:8080",
            "http://127.0.0.1.example.com",
            "http://example.atlassian.net",
            "http://localhost.example.com",
            "ftp://example.atlassian.net",
            "example.atlassian.net",
            "",
        ] {
            assert!(
                matches!(base(rejected), Err(JiraError::InvalidConfiguration(_))),
                "{rejected:?} must be rejected"
            );
        }
    }

    #[test]
    fn without_the_test_allowance_plain_http_is_refused_even_for_loopback() {
        let check = |raw: &str, allow| {
            let url = Url::parse(raw).expect("parsable URL");
            require_https(&url, allow)
        };
        for loopback in [
            "http://127.0.0.1:8080",
            "http://localhost:8080",
            "http://[::1]:8080",
        ] {
            assert!(
                matches!(
                    check(loopback, false),
                    Err(JiraError::InvalidConfiguration(_))
                ),
                "{loopback:?} must be refused"
            );
            assert!(check(loopback, true).is_ok(), "{loopback:?} in tests");
        }
        assert!(check("http://example.atlassian.net", true).is_err());
        assert!(check("https://example.atlassian.net", false).is_ok());
    }

    #[test]
    fn ipv6_loopback_is_accepted_over_plain_http() {
        let cfg = JiraCloudConfig::for_site(SiteId::new("s"), "http://[::1]:8080")
            .expect("IPv6 loopback must be accepted like 127.0.0.1");
        assert_eq!(cfg.rest_base_url.as_str(), "http://[::1]:8080/rest/api/3");
    }

    #[test]
    fn oauth_gateway_origin_can_be_overridden_but_is_still_validated() {
        let cfg = JiraCloudConfig::for_oauth_cloud_id_at(
            SiteId::new("s"),
            "http://127.0.0.1:9999/",
            "abc-123",
        )
        .expect("loopback gateway for tests");
        assert_eq!(
            cfg.rest_base_url.as_str(),
            "http://127.0.0.1:9999/ex/jira/abc-123/rest/api/3"
        );
        assert!(
            JiraCloudConfig::for_oauth_cloud_id_at(
                SiteId::new("s"),
                "http://gateway.example.com",
                "abc-123"
            )
            .is_err(),
            "non-loopback gateways still require HTTPS"
        );
        assert_eq!(ATLASSIAN_API_GATEWAY, "https://api.atlassian.com");
    }

    #[test]
    fn oauth_cloud_id_is_validated_before_building_gateway_url() {
        let cfg = JiraCloudConfig::for_oauth_cloud_id(SiteId::new("s"), " abc-123 ").expect("ok");
        assert_eq!(
            cfg.rest_base_url.as_str(),
            "https://api.atlassian.com/ex/jira/abc-123/rest/api/3"
        );
        for rejected in [
            "", "   ", "../evil", "abc/def", "abc?x=1", "abc#frag", "a b",
        ] {
            assert!(
                JiraCloudConfig::for_oauth_cloud_id(SiteId::new("s"), rejected).is_err(),
                "{rejected:?} must be rejected"
            );
        }
    }

    #[test]
    fn auth_debug_output_never_contains_secrets() {
        let basic = JiraAuth::PersonalBasic {
            email: "dev@example.com".into(),
            token: SecretToken::new("ATATT3x-basic-secret"),
        };
        let bearer = JiraAuth::OAuthBearer {
            access_token: SecretToken::new("bearer-secret"),
        };
        let rendered = format!("{basic:?} {bearer:?}");
        assert!(!rendered.contains("basic-secret"));
        assert!(!rendered.contains("bearer-secret"));
        assert!(rendered.contains("[REDACTED]"));
    }

    #[test]
    fn url_segments_are_percent_encoded_as_utf8() {
        assert_eq!(url_encode_segment("ARCH-124"), "ARCH-124");
        assert_eq!(url_encode_segment("a b/c?d#e%"), "a%20b%2Fc%3Fd%23e%25");
        assert_eq!(url_encode_segment("é"), "%C3%A9");
        assert_eq!(url_encode_segment("日"), "%E6%97%A5");
    }

    #[tokio::test]
    async fn dot_segments_are_rejected_before_any_request_is_sent() {
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&server)
            .await;

        let client = test_client(&server.uri());
        for segment in [".", ".."] {
            let results = [
                client.issue(segment).await.map(|_| ()),
                client.edit_meta(segment).await.map(|_| ()),
                client.transitions(segment).await.map(|_| ()),
                client.changelog(segment).await.map(|_| ()),
                client.assign(segment, None).await,
                client.versions(&ProjectKey::new(segment)).await.map(|_| ()),
            ];
            for result in results {
                assert!(
                    matches!(result, Err(JiraError::Validation { .. })),
                    "{segment:?}: {result:?}"
                );
            }
        }
        assert_eq!(
            request_count(&server).await,
            0,
            "dot segments must never reach Jira (they would collapse the path)"
        );
        // Dots inside a longer segment remain valid.
        assert_eq!(url_encode_segment("a..b"), "a..b");
    }

    #[tokio::test]
    async fn dynamic_path_segments_cannot_escape_their_endpoint() {
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let _ = test_client(&server.uri())
            .issue("ARCH-1/../../myself?x=1")
            .await;
        let requests = server.received_requests().await.unwrap_or_default();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].url.path(),
            "/rest/api/3/issue/ARCH-1%2F..%2F..%2Fmyself%3Fx%3D1"
        );
        // Only the client's own `fields` parameter may appear; `?x=1` must not escape.
        let keys: Vec<String> = requests[0]
            .url
            .query_pairs()
            .map(|(k, _)| k.into_owned())
            .collect();
        assert_eq!(keys, vec!["fields".to_owned()]);
    }

    // ---------------------------------------------------------------------
    // Connection verification: permissions and visible projects
    // ---------------------------------------------------------------------

    #[tokio::test]
    async fn my_permissions_sends_keys_in_global_context_and_reads_grants_in_request_order() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/mypermissions"))
            .and(query_param(
                "permissions",
                "BROWSE_PROJECTS,EDIT_ISSUES,ADD_COMMENTS,ASSIGN_ISSUES",
            ))
            .and(query_param_is_missing("projectKey"))
            .and(query_param_is_missing("issueKey"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "permissions": {
                    "EDIT_ISSUES": {
                        "id": "12", "key": "EDIT_ISSUES", "name": "Edit Issues",
                        "type": "PROJECT", "havePermission": false
                    },
                    "BROWSE_PROJECTS": {
                        "id": "10", "key": "BROWSE_PROJECTS", "name": "Browse Projects",
                        "type": "PROJECT", "havePermission": true, "deprecatedKey": false
                    },
                    "ASSIGN_ISSUES": { "key": "ASSIGN_ISSUES" },
                    "UNREQUESTED": { "havePermission": true }
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let grants = test_client(&server.uri())
            .my_permissions(&[
                "BROWSE_PROJECTS",
                "EDIT_ISSUES",
                "ADD_COMMENTS",
                "ASSIGN_ISSUES",
            ])
            .await
            .expect("permissions");
        assert_eq!(
            grants,
            vec![
                ("BROWSE_PROJECTS".to_owned(), true),
                ("EDIT_ISSUES".to_owned(), false),
                // Absent from the response, or without `havePermission`: not granted.
                ("ADD_COMMENTS".to_owned(), false),
                ("ASSIGN_ISSUES".to_owned(), false),
            ]
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn my_permissions_tolerates_an_empty_body_and_skips_the_request_for_no_keys() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/mypermissions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        let client = test_client(&server.uri());

        let grants = client.my_permissions(&["EDIT_ISSUES"]).await.expect("ok");
        assert_eq!(grants, vec![("EDIT_ISSUES".to_owned(), false)]);
        // Jira rejects an empty `permissions` list with 400, so none is sent.
        assert!(client.my_permissions(&[]).await.expect("ok").is_empty());
        server.verify().await;
    }

    #[tokio::test]
    async fn my_permissions_maps_auth_failures_without_retrying() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/mypermissions"))
            .respond_with(ResponseTemplate::new(401).set_body_json(json!({
                "errorMessages": ["Client must be authenticated"]
            })))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/mypermissions"))
            .respond_with(ResponseTemplate::new(403))
            .expect(1)
            .mount(&server)
            .await;
        let client = test_client(&server.uri());

        assert!(matches!(
            client.my_permissions(&["BROWSE_PROJECTS"]).await,
            Err(JiraError::Unauthorized(_))
        ));
        assert!(matches!(
            client.my_permissions(&["BROWSE_PROJECTS"]).await,
            Err(JiraError::Forbidden(_))
        ));
        server.verify().await;
    }

    #[tokio::test]
    async fn visible_project_count_requests_one_project_and_reads_the_total() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/project/search"))
            .and(query_param("startAt", "0"))
            .and(query_param("maxResults", "1"))
            .and(query_param_is_missing("query"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [{ "id": "10001", "key": "ARCH", "name": "Architecture" }],
                "startAt": 0,
                "maxResults": 1,
                "total": 42,
                "isLast": false
            })))
            .expect(1)
            .mount(&server)
            .await;

        let count = test_client(&server.uri())
            .visible_project_count()
            .await
            .expect("count");
        assert_eq!(count, Some(42));
        server.verify().await;
    }

    #[tokio::test]
    async fn visible_project_count_without_total_is_known_only_on_the_last_page() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/project/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [{ "id": "10001", "key": "ARCH", "name": "Architecture" }],
                "isLast": true
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/project/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [{ "id": "10001", "key": "ARCH", "name": "Architecture" }],
                "isLast": false
            })))
            .mount(&server)
            .await;
        let client = test_client(&server.uri());

        assert_eq!(client.visible_project_count().await.expect("ok"), Some(1));
        assert_eq!(client.visible_project_count().await.expect("ok"), None);
    }
}
