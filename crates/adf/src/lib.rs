//! Lossless Atlassian Document Format (ADF) parser, renderer projection,
//! plain-text extractor, and safe editor (PRD Section 7.3 & ADR-005).
//!
//! Design guarantees:
//! 1. `AdfDocument` retains the complete original JSON tree including unknown
//!    nodes, extensions, media nodes, custom marks, and attributes.
//! 2. Rendering projects the document into `Vec<RenderBlock>` with explicit
//!    placeholders for unsupported nodes and sanitized links (`https://`, `http://`,
//!    `mailto:` only — `javascript:`, `data:`, `file:` rejected).
//! 3. Plain-text extraction is strictly read-only and never round-trips through Markdown.
//! 4. Safe edits either check `is_losslessly_editable()` before replacing text or
//!    mutate/append supported nodes while preserving untouched unknown nodes.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use thiserror::Error;
use url::Url;

#[derive(Debug, Error)]
pub enum AdfError {
    #[error("Invalid ADF JSON: {0}")]
    InvalidJson(String),

    #[error("Root ADF node must be an object with type='doc'")]
    InvalidRoot,

    #[error(
        "Document contains unsupported ADF nodes ({nodes:?}); open in Jira browser to edit without data loss"
    )]
    UnsupportedNodesForFullEdit { nodes: Vec<String> },
}

/// Lossless wrapper around an ADF JSON document (`{"type": "doc", "version": 1, "content": [...]}`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AdfDocument {
    raw: Value,
}

impl AdfDocument {
    /// Parses a JSON value as an ADF document, preserving all fields and unknown nodes verbatim.
    pub fn from_value(value: Value) -> Result<Self, AdfError> {
        let obj = value.as_object().ok_or(AdfError::InvalidRoot)?;
        if obj.get("type").and_then(Value::as_str) != Some("doc") {
            return Err(AdfError::InvalidRoot);
        }
        Ok(Self { raw: value })
    }

    pub fn from_json_str(input: &str) -> Result<Self, AdfError> {
        let val: Value =
            serde_json::from_str(input).map_err(|e| AdfError::InvalidJson(e.to_string()))?;
        Self::from_value(val)
    }

    /// Creates a minimal valid ADF document from plain text (split by blank lines into paragraphs).
    pub fn from_plain_text(text: &str) -> Self {
        let paragraphs: Vec<Value> = if text.trim().is_empty() {
            Vec::new()
        } else {
            text.split("\n\n")
                .map(|para| {
                    let mut inline_nodes = Vec::new();
                    let lines: Vec<&str> = para.split('\n').collect();
                    for (idx, line) in lines.iter().enumerate() {
                        if !line.is_empty() {
                            inline_nodes.push(json!({
                                "type": "text",
                                "text": *line,
                            }));
                        }
                        if idx + 1 < lines.len() {
                            inline_nodes.push(json!({ "type": "hardBreak" }));
                        }
                    }
                    json!({
                        "type": "paragraph",
                        "content": inline_nodes,
                    })
                })
                .collect()
        };

        Self {
            raw: json!({
                "version": 1,
                "type": "doc",
                "content": paragraphs,
            }),
        }
    }

    /// Returns a reference to the exact underlying JSON value.
    pub fn as_value(&self) -> &Value {
        &self.raw
    }

    /// Consumes the document and returns the lossless JSON value.
    pub fn into_value(self) -> Value {
        self.raw
    }

    /// Lists any node types present in this document that are outside the MVP editable subset.
    pub fn unsupported_editable_nodes(&self) -> Vec<String> {
        let mut unsupported = Vec::new();
        collect_unsupported_nodes(&self.raw, &mut unsupported);
        unsupported.sort();
        unsupported.dedup();
        unsupported
    }

    /// True if every node in the document is in the plain-paragraph editable subset,
    /// meaning replacing text will not discard any rich/unknown ADF structures.
    pub fn is_plain_editable(&self) -> bool {
        self.unsupported_editable_nodes().is_empty()
    }

    /// Appends a new paragraph without modifying or discarding any existing nodes
    /// (including unknown extensions, media, tables, or custom attributes).
    pub fn append_paragraph(&mut self, text: &str) -> Result<(), AdfError> {
        let content = self
            .raw
            .as_object_mut()
            .ok_or(AdfError::InvalidRoot)?
            .entry("content")
            .or_insert_with(|| Value::Array(Vec::new()));

        let arr = content.as_array_mut().ok_or(AdfError::InvalidRoot)?;
        let new_para = Self::from_plain_text(text);
        if let Some(new_nodes) = new_para.raw.get("content").and_then(Value::as_array) {
            for node in new_nodes {
                arr.push(node.clone());
            }
        }
        Ok(())
    }

    /// Replaces the document text ONLY if the existing document contains no unsupported
    /// nodes that would be silently lost. Otherwise returns `UnsupportedNodesForFullEdit`.
    pub fn replace_plain_text_lossless(&mut self, new_text: &str) -> Result<(), AdfError> {
        let unsupported = self.unsupported_editable_nodes();
        if !unsupported.is_empty() {
            return Err(AdfError::UnsupportedNodesForFullEdit { nodes: unsupported });
        }
        let replacement = Self::from_plain_text(new_text);
        if let Some(obj) = self.raw.as_object_mut()
            && let Some(new_content) = replacement.raw.get("content")
        {
            obj.insert("content".to_owned(), new_content.clone());
        }
        Ok(())
    }

    /// Extracts clean plain text suitable for SQLite FTS5 indexing (separate from editing).
    pub fn extract_plain_text(&self) -> String {
        let mut buf = String::new();
        extract_text_node(&self.raw, &mut buf);
        buf.trim().to_owned()
    }

    /// Projects the ADF JSON into a safe rendering model for GPUI UI components.
    pub fn to_render_blocks(&self) -> Vec<RenderBlock> {
        let Some(content) = self.raw.get("content").and_then(Value::as_array) else {
            return Vec::new();
        };
        content.iter().map(project_block).collect()
    }
}

/// Safe inline span for GPUI rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RenderInline {
    Text {
        text: String,
        bold: bool,
        italic: bool,
        code: bool,
        strike: bool,
        underline: bool,
        link: Option<String>,
    },
    Mention {
        display: String,
        account_id: Option<String>,
    },
    InlineCard {
        url: Option<String>,
        label: String,
    },
    Emoji {
        short_name: String,
    },
    HardBreak,
    UnsupportedInline {
        node_type: String,
    },
}

/// Safe block node for GPUI rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RenderBlock {
    Paragraph(Vec<RenderInline>),
    Heading {
        level: u8,
        inlines: Vec<RenderInline>,
    },
    CodeBlock {
        language: Option<String>,
        code: String,
    },
    Blockquote(Vec<RenderBlock>),
    BulletList(Vec<Vec<RenderBlock>>),
    OrderedList {
        start: u32,
        items: Vec<Vec<RenderBlock>>,
    },
    Table {
        rows: Vec<TableRow>,
    },
    Rule,
    Panel {
        panel_type: String,
        children: Vec<RenderBlock>,
    },
    Placeholder {
        node_type: String,
        summary: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableRow {
    pub cells: Vec<TableCell>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableCell {
    pub is_header: bool,
    pub blocks: Vec<RenderBlock>,
}

/// Sanitizes URLs rendered from untrusted Jira ADF content (PRD Section 12).
/// Allows only `https`, `http`, and `mailto` schemes; blocks `javascript:`, `data:`, `file:`, etc.
pub fn sanitize_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    match parsed.scheme() {
        "https" | "http" | "mailto" => Some(parsed.to_string()),
        _ => None,
    }
}

fn collect_unsupported_nodes(node: &Value, out: &mut Vec<String>) {
    let Some(obj) = node.as_object() else {
        return;
    };
    let node_type = obj.get("type").and_then(Value::as_str).unwrap_or("unknown");
    let editable_basic = matches!(node_type, "doc" | "paragraph" | "text" | "hardBreak");
    if !editable_basic {
        out.push(node_type.to_owned());
    }
    if node_type == "text"
        && let Some(marks) = obj.get("marks").and_then(Value::as_array)
        && !marks.is_empty()
    {
        out.push("text.marks".to_owned());
    }
    if let Some(children) = obj.get("content").and_then(Value::as_array) {
        for child in children {
            collect_unsupported_nodes(child, out);
        }
    }
}

fn extract_text_node(node: &Value, out: &mut String) {
    let Some(obj) = node.as_object() else {
        return;
    };
    let node_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
    match node_type {
        "text" => {
            if let Some(t) = obj.get("text").and_then(Value::as_str) {
                out.push_str(t);
            }
        }
        "hardBreak" => out.push('\n'),
        "mention" => {
            if let Some(t) = obj
                .get("attrs")
                .and_then(|a| a.get("text"))
                .and_then(Value::as_str)
            {
                out.push_str(t);
            }
        }
        "inlineCard" | "blockCard" => {
            if let Some(url) = obj
                .get("attrs")
                .and_then(|a| a.get("url"))
                .and_then(Value::as_str)
            {
                out.push_str(url);
                out.push(' ');
            }
        }
        "emoji" => {
            if let Some(text) = obj
                .get("attrs")
                .and_then(|a| a.get("text").or_else(|| a.get("shortName")))
                .and_then(Value::as_str)
            {
                out.push_str(text);
            }
        }
        _ => {
            if let Some(children) = obj.get("content").and_then(Value::as_array) {
                for child in children {
                    extract_text_node(child, out);
                }
            }
            if matches!(
                node_type,
                "paragraph"
                    | "heading"
                    | "codeBlock"
                    | "listItem"
                    | "blockquote"
                    | "tableRow"
                    | "panel"
            ) {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            } else if matches!(node_type, "tableCell" | "tableHeader") {
                out.push('\t');
            }
        }
    }
}

fn project_block(node: &Value) -> RenderBlock {
    let Some(obj) = node.as_object() else {
        return RenderBlock::Placeholder {
            node_type: "invalid".to_owned(),
            summary: "Unrecognized ADF node".to_owned(),
        };
    };
    let node_type = obj.get("type").and_then(Value::as_str).unwrap_or("unknown");
    let children = obj
        .get("content")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    match node_type {
        "paragraph" => RenderBlock::Paragraph(children.iter().map(project_inline).collect()),
        "heading" => {
            let level = obj
                .get("attrs")
                .and_then(|a| a.get("level"))
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .clamp(1, 6) as u8;
            RenderBlock::Heading {
                level,
                inlines: children.iter().map(project_inline).collect(),
            }
        }
        "codeBlock" => {
            let language = obj
                .get("attrs")
                .and_then(|a| a.get("language"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let mut code = String::new();
            for child in &children {
                extract_text_node(child, &mut code);
            }
            RenderBlock::CodeBlock { language, code }
        }
        "blockquote" => RenderBlock::Blockquote(children.iter().map(project_block).collect()),
        "bulletList" => {
            let items = children.iter().map(project_list_item).collect();
            RenderBlock::BulletList(items)
        }
        "orderedList" => {
            let start = obj
                .get("attrs")
                .and_then(|a| a.get("order"))
                .and_then(Value::as_u64)
                .unwrap_or(1) as u32;
            let items = children.iter().map(project_list_item).collect();
            RenderBlock::OrderedList { start, items }
        }
        "table" => {
            let rows = children
                .iter()
                .filter_map(|row| {
                    let row_obj = row.as_object()?;
                    let cells = row_obj
                        .get("content")
                        .and_then(Value::as_array)?
                        .iter()
                        .map(|cell| {
                            let is_header =
                                cell.get("type").and_then(Value::as_str) == Some("tableHeader");
                            let blocks = cell
                                .get("content")
                                .and_then(Value::as_array)
                                .map(|c| c.iter().map(project_block).collect())
                                .unwrap_or_default();
                            TableCell { is_header, blocks }
                        })
                        .collect();
                    Some(TableRow { cells })
                })
                .collect();
            RenderBlock::Table { rows }
        }
        "rule" => RenderBlock::Rule,
        "panel" => {
            let panel_type = obj
                .get("attrs")
                .and_then(|a| a.get("panelType"))
                .and_then(Value::as_str)
                .unwrap_or("info")
                .to_owned();
            RenderBlock::Panel {
                panel_type,
                children: children.iter().map(project_block).collect(),
            }
        }
        other => {
            let summary = summarize_unsupported(other, obj);
            RenderBlock::Placeholder {
                node_type: other.to_owned(),
                summary,
            }
        }
    }
}

fn project_list_item(item: &Value) -> Vec<RenderBlock> {
    item.get("content")
        .and_then(Value::as_array)
        .map(|c| c.iter().map(project_block).collect())
        .unwrap_or_default()
}

fn project_inline(node: &Value) -> RenderInline {
    let Some(obj) = node.as_object() else {
        return RenderInline::UnsupportedInline {
            node_type: "invalid".to_owned(),
        };
    };
    let node_type = obj.get("type").and_then(Value::as_str).unwrap_or("unknown");

    match node_type {
        "text" => {
            let text = obj
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let mut bold = false;
            let mut italic = false;
            let mut code = false;
            let mut strike = false;
            let mut underline = false;
            let mut link = None;

            if let Some(marks) = obj.get("marks").and_then(Value::as_array) {
                for mark in marks {
                    match mark.get("type").and_then(Value::as_str) {
                        Some("strong") => bold = true,
                        Some("em") => italic = true,
                        Some("code") => code = true,
                        Some("strike") => strike = true,
                        Some("underline") => underline = true,
                        Some("link") => {
                            if let Some(href) = mark
                                .get("attrs")
                                .and_then(|a| a.get("href"))
                                .and_then(Value::as_str)
                            {
                                link = sanitize_url(href);
                            }
                        }
                        _ => {}
                    }
                }
            }

            RenderInline::Text {
                text,
                bold,
                italic,
                code,
                strike,
                underline,
                link,
            }
        }
        "hardBreak" => RenderInline::HardBreak,
        "mention" => {
            let display = obj
                .get("attrs")
                .and_then(|a| a.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("@user")
                .to_owned();
            let account_id = obj
                .get("attrs")
                .and_then(|a| a.get("id"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            RenderInline::Mention {
                display,
                account_id,
            }
        }
        "inlineCard" => {
            let raw_url = obj
                .get("attrs")
                .and_then(|a| a.get("url"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let url = sanitize_url(raw_url);
            let label = url
                .clone()
                .unwrap_or_else(|| "[blocked link card]".to_owned());
            RenderInline::InlineCard { url, label }
        }
        "emoji" => {
            let short_name = obj
                .get("attrs")
                .and_then(|a| a.get("text").or_else(|| a.get("shortName")))
                .and_then(Value::as_str)
                .unwrap_or(":emoji:")
                .to_owned();
            RenderInline::Emoji { short_name }
        }
        other => RenderInline::UnsupportedInline {
            node_type: other.to_owned(),
        },
    }
}

fn summarize_unsupported(node_type: &str, obj: &Map<String, Value>) -> String {
    match node_type {
        "mediaSingle" | "mediaGroup" | "media" => {
            "Attachment / media node (preserved losslessly; open in Jira to view)".to_owned()
        }
        "extension" | "bodiedExtension" | "inlineExtension" => {
            let key = obj
                .get("attrs")
                .and_then(|a| a.get("extensionKey"))
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            format!("Jira extension '{key}' (preserved losslessly; open in Jira to interact)")
        }
        _ => format!("Unsupported ADF node '{node_type}' (preserved losslessly)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn lossless_roundtrip_preserves_unknown_extension_and_media() {
        let raw = json!({
            "version": 1,
            "type": "doc",
            "content": [
                {
                    "type": "heading",
                    "attrs": { "level": 2 },
                    "content": [{ "type": "text", "text": "Architecture Decision" }]
                },
                {
                    "type": "mediaSingle",
                    "attrs": { "layout": "center" },
                    "content": [{
                        "type": "media",
                        "attrs": { "id": "abc-123", "type": "file", "collection": "jira-1" }
                    }]
                },
                {
                    "type": "extension",
                    "attrs": {
                        "extensionType": "com.atlassian.confluence.macro.core",
                        "extensionKey": "toc",
                        "parameters": { "maxLevel": 3 }
                    }
                }
            ]
        });

        let mut doc = AdfDocument::from_value(raw.clone()).expect("valid doc");
        assert!(!doc.is_plain_editable());
        assert!(doc.replace_plain_text_lossless("overwrite").is_err());

        // Original JSON untouched after failed plain replace
        assert_eq!(doc.as_value(), &raw);

        // Appending a paragraph preserves mediaSingle and extension verbatim
        doc.append_paragraph("Follow-up note").expect("append ok");
        let content = doc.as_value()["content"].as_array().expect("content array");
        assert_eq!(content.len(), 4);
        assert_eq!(content[1], raw["content"][1]);
        assert_eq!(content[2], raw["content"][2]);

        // Rendering emits explicit placeholders for unsupported nodes
        let blocks = doc.to_render_blocks();
        assert!(
            matches!(blocks[1], RenderBlock::Placeholder { ref node_type, .. } if node_type == "mediaSingle")
        );
        assert!(
            matches!(blocks[2], RenderBlock::Placeholder { ref node_type, .. } if node_type == "extension")
        );
    }

    #[test]
    fn sanitizes_malicious_links() {
        let raw = json!({
            "version": 1,
            "type": "doc",
            "content": [{
                "type": "paragraph",
                "content": [
                    {
                        "type": "text",
                        "text": "Evil",
                        "marks": [{ "type": "link", "attrs": { "href": "javascript:alert(1)" } }]
                    },
                    {
                        "type": "text",
                        "text": "Good",
                        "marks": [{ "type": "link", "attrs": { "href": "https://example.atlassian.net/browse/ARCH-1" } }]
                    }
                ]
            }]
        });

        let doc = AdfDocument::from_value(raw).expect("valid");
        let blocks = doc.to_render_blocks();
        let RenderBlock::Paragraph(inlines) = &blocks[0] else {
            panic!("expected paragraph");
        };
        assert!(matches!(&inlines[0], RenderInline::Text { link: None, .. }));
        assert!(
            matches!(&inlines[1], RenderInline::Text { link: Some(u), .. } if u.starts_with("https://"))
        );
    }

    #[test]
    fn extracts_plain_text_for_fts_including_mentions_and_tables() {
        let raw = json!({
            "version": 1,
            "type": "doc",
            "content": [
                {
                    "type": "paragraph",
                    "content": [
                        { "type": "mention", "attrs": { "id": "acc-1", "text": "@Alice" } },
                        { "type": "text", "text": " investigated NullPointerException in com.example.Service" }
                    ]
                },
                {
                    "type": "codeBlock",
                    "attrs": { "language": "rust" },
                    "content": [{ "type": "text", "text": "fn main() {}" }]
                }
            ]
        });

        let doc = AdfDocument::from_value(raw).expect("valid");
        let text = doc.extract_plain_text();
        assert!(text.contains("@Alice"));
        assert!(text.contains("NullPointerException"));
        assert!(text.contains("com.example.Service"));
        assert!(text.contains("fn main() {}"));
    }

    proptest! {
        #[test]
        fn plain_text_adf_roundtrip_is_stable(s in "[a-zA-Z0-9 .,_:/-]{0,120}") {
            let doc = AdfDocument::from_plain_text(&s);
            prop_assert!(doc.is_plain_editable());
            let json_str = serde_json::to_string(&doc).expect("serialize");
            let parsed = AdfDocument::from_json_str(&json_str).expect("deserialize");
            prop_assert_eq!(doc, parsed);
        }
    }
}

#[cfg(test)]
mod fixture_and_robustness_tests {
    use super::*;
    use proptest::prelude::*;

    const RICH_FIXTURE: &str = include_str!("../../../fixtures/adf/rich_architecture_ticket.json");

    fn fixture() -> (Value, AdfDocument) {
        let raw: Value = serde_json::from_str(RICH_FIXTURE).expect("fixture is valid JSON");
        let doc = AdfDocument::from_json_str(RICH_FIXTURE).expect("fixture is valid ADF");
        (raw, doc)
    }

    fn doc_with(content: Value) -> AdfDocument {
        AdfDocument::from_value(json!({"version": 1, "type": "doc", "content": content}))
            .expect("valid root")
    }

    #[test]
    fn fixture_round_trips_through_serde_without_any_change() {
        let (raw, doc) = fixture();
        assert_eq!(doc.as_value(), &raw);
        let serialised = serde_json::to_string(&doc).expect("serialise");
        let reparsed: Value = serde_json::from_str(&serialised).expect("reparse");
        assert_eq!(reparsed, raw);
        assert_eq!(doc.into_value(), raw);
    }

    #[test]
    fn fixture_reports_rich_nodes_and_marks_as_not_plain_editable() {
        let (_, doc) = fixture();
        let unsupported = doc.unsupported_editable_nodes();
        for expected in [
            "bulletList",
            "codeBlock",
            "heading",
            "listItem",
            "media",
            "mediaSingle",
            "mention",
            "table",
            "tableCell",
            "tableHeader",
            "tableRow",
            "text.marks",
        ] {
            assert!(
                unsupported.iter().any(|n| n == expected),
                "missing {expected} in {unsupported:?}"
            );
        }
        let mut sorted = unsupported.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted, unsupported, "list is sorted and de-duplicated");
        assert!(!doc.is_plain_editable());
    }

    #[test]
    fn fixture_rejects_lossy_plain_replace_and_stays_untouched() {
        let (raw, mut doc) = fixture();
        let err = doc
            .replace_plain_text_lossless("overwrite everything")
            .expect_err("rich document must not be flattened");
        assert!(
            matches!(err, AdfError::UnsupportedNodesForFullEdit { ref nodes } if nodes.contains(&"mediaSingle".to_owned()))
        );
        assert_eq!(doc.as_value(), &raw);
    }

    #[test]
    fn fixture_append_preserves_every_existing_node_and_attribute() {
        let (raw, mut doc) = fixture();
        doc.append_paragraph("Reviewed in architecture forum")
            .expect("append");
        let original = raw["content"].as_array().expect("content");
        let updated = doc.as_value()["content"].as_array().expect("content");
        assert_eq!(updated.len(), original.len() + 1);
        assert_eq!(&updated[..original.len()], original.as_slice());
        assert_eq!(doc.as_value()["version"], raw["version"]);

        // Spot-check attributes that must survive verbatim.
        let v = doc.as_value();
        assert_eq!(
            v["content"][1]["content"][1]["marks"][0]["attrs"]["href"],
            "https://example.atlassian.net/wiki/RFC-042"
        );
        assert_eq!(v["content"][1]["content"][3]["attrs"]["id"], "557058:alice");
        assert_eq!(v["content"][3]["attrs"]["language"], "sql");
        let media = &v["content"][5]["content"][0]["attrs"];
        assert_eq!(media["id"], "diagram-uuid-1");
        assert_eq!(media["collection"], "jira-arch");

        let appended = updated.last().expect("appended");
        assert_eq!(
            appended,
            &json!({"type": "paragraph", "content": [{"type": "text", "text": "Reviewed in architecture forum"}]})
        );
    }

    #[test]
    fn fixture_renders_supported_blocks_and_placeholder_for_media() {
        let (_, doc) = fixture();
        let blocks = doc.to_render_blocks();
        assert_eq!(blocks.len(), 6);
        assert!(matches!(blocks[0], RenderBlock::Heading { level: 2, .. }));

        let RenderBlock::Paragraph(inlines) = &blocks[1] else {
            panic!("expected paragraph, got {:?}", blocks[1]);
        };
        assert!(inlines.iter().any(|i| matches!(i,
            RenderInline::Text { text, link: Some(url), .. }
                if text == "RFC-042" && url == "https://example.atlassian.net/wiki/RFC-042")));
        assert!(inlines.iter().any(|i| matches!(i,
            RenderInline::Mention { display, account_id: Some(id) }
                if display == "@Alice Chen" && id == "557058:alice")));

        assert!(matches!(&blocks[2], RenderBlock::BulletList(items) if items.len() == 2));
        assert!(matches!(&blocks[3],
            RenderBlock::CodeBlock { language: Some(lang), code }
                if lang == "sql" && code.contains("SKIP LOCKED")));

        let RenderBlock::Table { rows } = &blocks[4] else {
            panic!("expected table, got {:?}", blocks[4]);
        };
        assert_eq!(rows.len(), 2);
        assert!(rows[0].cells.iter().all(|c| c.is_header));
        assert!(rows[1].cells.iter().all(|c| !c.is_header));

        assert!(matches!(&blocks[5],
            RenderBlock::Placeholder { node_type, summary }
                if node_type == "mediaSingle" && summary.contains("preserved losslessly")));
    }

    #[test]
    fn fixture_plain_text_extraction_covers_all_text_bearing_nodes() {
        let (_, doc) = fixture();
        let text = doc.extract_plain_text();
        for needle in [
            "Event-Driven Integration Proposal",
            "RFC-042",
            "@Alice Chen",
            "Zero lost outbox events during failover",
            "com.example.EventConsumer",
            "SKIP LOCKED",
            "Component",
            "Relay Worker",
            "p99 < 250ms",
        ] {
            assert!(text.contains(needle), "missing {needle:?} in {text:?}");
        }
        // Link targets and media identifiers are attributes, not searchable text.
        assert!(!text.contains("wiki/RFC-042"));
        assert!(!text.contains("diagram-uuid-1"));
        assert_eq!(text, text.trim());
    }

    #[test]
    fn root_validation_rejects_non_documents() {
        for bad in [
            json!(null),
            json!([]),
            json!("doc"),
            json!({}),
            json!({"type": "paragraph"}),
            json!({"type": 1}),
            json!({"type": "DOC"}),
        ] {
            assert!(
                matches!(
                    AdfDocument::from_value(bad.clone()),
                    Err(AdfError::InvalidRoot)
                ),
                "{bad} must be rejected"
            );
        }
        assert!(matches!(
            AdfDocument::from_json_str("{not json"),
            Err(AdfError::InvalidJson(_))
        ));
        assert!(matches!(
            AdfDocument::from_json_str(""),
            Err(AdfError::InvalidJson(_))
        ));
    }

    #[test]
    fn root_without_content_is_accepted_and_renders_nothing() {
        let mut doc = AdfDocument::from_value(json!({"type": "doc"})).expect("valid root");
        assert!(doc.to_render_blocks().is_empty());
        assert_eq!(doc.extract_plain_text(), "");
        assert!(doc.is_plain_editable());
        doc.replace_plain_text_lossless("First line")
            .expect("replace");
        assert_eq!(doc.extract_plain_text(), "First line");
    }

    #[test]
    fn plain_replace_keeps_root_attributes() {
        let mut doc = AdfDocument::from_value(json!({
            "version": 1,
            "type": "doc",
            "x-custom": {"keep": true},
            "content": [{"type": "paragraph", "content": [{"type": "text", "text": "old"}]}]
        }))
        .expect("valid");
        assert!(doc.is_plain_editable());
        doc.replace_plain_text_lossless("new\n\nsecond")
            .expect("replace");
        assert_eq!(doc.as_value()["x-custom"], json!({"keep": true}));
        assert_eq!(doc.as_value()["version"], 1);
        assert_eq!(doc.extract_plain_text(), "new\nsecond");
    }

    #[test]
    fn marked_text_blocks_plain_replace() {
        let mut doc = doc_with(json!([{"type": "paragraph", "content": [
            {"type": "text", "text": "bold", "marks": [{"type": "strong"}]}
        ]}]));
        assert_eq!(doc.unsupported_editable_nodes(), vec!["text.marks"]);
        assert!(doc.replace_plain_text_lossless("x").is_err());
    }

    #[test]
    fn append_to_document_with_non_array_content_fails_without_mutation() {
        let raw = json!({"type": "doc", "content": "oops"});
        let mut doc = AdfDocument::from_value(raw.clone()).expect("valid root");
        assert!(matches!(
            doc.append_paragraph("note"),
            Err(AdfError::InvalidRoot)
        ));
        assert_eq!(doc.as_value(), &raw);
    }

    #[test]
    fn append_creates_content_when_missing() {
        let mut doc = AdfDocument::from_value(json!({"type": "doc"})).expect("valid");
        doc.append_paragraph("hello").expect("append");
        assert_eq!(doc.extract_plain_text(), "hello");
    }

    #[test]
    fn from_plain_text_splits_paragraphs_and_hard_breaks() {
        let doc = AdfDocument::from_plain_text("line one\nline two\n\nsecond para");
        let content = doc.as_value()["content"].as_array().expect("content");
        assert_eq!(content.len(), 2);
        assert_eq!(
            content[0]["content"],
            json!([
                {"type": "text", "text": "line one"},
                {"type": "hardBreak"},
                {"type": "text", "text": "line two"}
            ])
        );
        assert!(doc.is_plain_editable());
        assert_eq!(doc.extract_plain_text(), "line one\nline two\nsecond para");

        let blank = AdfDocument::from_plain_text("  \n\n \t");
        assert_eq!(blank.as_value()["content"], json!([]));
        assert_eq!(blank.extract_plain_text(), "");
    }

    #[test]
    fn malformed_nodes_render_as_placeholders_without_panicking() {
        let doc = doc_with(json!([
            42,
            null,
            "loose string",
            {"no_type": true},
            {"type": "paragraph", "content": [7, {"type": "status", "attrs": {"text": "DONE"}}]},
            {"type": "paragraph", "content": "not an array"},
            {"type": "heading", "attrs": {"level": 0}},
            {"type": "heading", "attrs": {"level": 99}},
            {"type": "heading", "attrs": {"level": "two"}},
            {"type": "table", "content": [5, {"type": "tableRow"}]},
            {"type": "bulletList", "content": [{"type": "listItem", "content": 3}]}
        ]));
        let blocks = doc.to_render_blocks();
        assert_eq!(blocks.len(), 11);
        assert!(
            matches!(&blocks[0], RenderBlock::Placeholder { node_type, .. } if node_type == "invalid")
        );
        assert!(
            matches!(&blocks[1], RenderBlock::Placeholder { node_type, .. } if node_type == "invalid")
        );
        assert!(
            matches!(&blocks[2], RenderBlock::Placeholder { node_type, .. } if node_type == "invalid")
        );
        assert!(
            matches!(&blocks[3], RenderBlock::Placeholder { node_type, .. } if node_type == "unknown")
        );
        let RenderBlock::Paragraph(inlines) = &blocks[4] else {
            panic!("expected paragraph");
        };
        assert_eq!(
            inlines,
            &vec![
                RenderInline::UnsupportedInline {
                    node_type: "invalid".into()
                },
                RenderInline::UnsupportedInline {
                    node_type: "status".into()
                },
            ]
        );
        assert_eq!(blocks[5], RenderBlock::Paragraph(Vec::new()));
        assert!(matches!(blocks[6], RenderBlock::Heading { level: 1, .. }));
        assert!(matches!(blocks[7], RenderBlock::Heading { level: 6, .. }));
        assert!(matches!(blocks[8], RenderBlock::Heading { level: 1, .. }));
        assert_eq!(blocks[9], RenderBlock::Table { rows: Vec::new() });
        assert_eq!(blocks[10], RenderBlock::BulletList(vec![Vec::new()]));

        // Extraction and edit-safety inspection tolerate the same input.
        let _ = doc.extract_plain_text();
        assert!(!doc.is_plain_editable());
    }

    #[test]
    fn extension_and_unknown_block_placeholders_describe_the_node() {
        let doc = doc_with(json!([
            {"type": "bodiedExtension", "attrs": {"extensionKey": "roadmap"}},
            {"type": "extension"},
            {"type": "decisionList", "content": []},
            {"type": "mediaGroup", "content": []}
        ]));
        let summaries: Vec<String> = doc
            .to_render_blocks()
            .into_iter()
            .map(|b| match b {
                RenderBlock::Placeholder { summary, .. } => summary,
                other => panic!("expected placeholder, got {other:?}"),
            })
            .collect();
        assert!(summaries[0].contains("'roadmap'"));
        assert!(summaries[1].contains("'unknown'"));
        assert!(summaries[2].contains("'decisionList'"));
        assert!(summaries[3].starts_with("Attachment / media node"));
    }

    #[test]
    fn inline_nodes_fall_back_safely_when_attributes_are_missing() {
        let doc = doc_with(json!([{"type": "paragraph", "content": [
            {"type": "mention"},
            {"type": "emoji", "attrs": {"shortName": ":tada:"}},
            {"type": "emoji", "attrs": {"text": "🎉", "shortName": ":tada:"}},
            {"type": "emoji"},
            {"type": "inlineCard", "attrs": {"url": "javascript:alert(1)"}},
            {"type": "inlineCard"},
            {"type": "inlineCard", "attrs": {"url": "https://example.atlassian.net/browse/ARCH-1"}},
            {"type": "text"},
            {"type": "hardBreak"}
        ]}]));
        let RenderBlock::Paragraph(inlines) = &doc.to_render_blocks()[0] else {
            panic!("expected paragraph");
        };
        assert_eq!(
            inlines[0],
            RenderInline::Mention {
                display: "@user".into(),
                account_id: None
            }
        );
        assert_eq!(
            inlines[1],
            RenderInline::Emoji {
                short_name: ":tada:".into()
            }
        );
        assert_eq!(
            inlines[2],
            RenderInline::Emoji {
                short_name: "🎉".into()
            }
        );
        assert_eq!(
            inlines[3],
            RenderInline::Emoji {
                short_name: ":emoji:".into()
            }
        );
        assert_eq!(
            inlines[4],
            RenderInline::InlineCard {
                url: None,
                label: "[blocked link card]".into()
            }
        );
        assert!(matches!(
            &inlines[5],
            RenderInline::InlineCard { url: None, .. }
        ));
        assert!(
            matches!(&inlines[6], RenderInline::InlineCard { url: Some(u), .. } if u.starts_with("https://"))
        );
        assert!(matches!(&inlines[7], RenderInline::Text { text, .. } if text.is_empty()));
        assert_eq!(inlines[8], RenderInline::HardBreak);
    }

    #[test]
    fn text_marks_project_to_formatting_flags_and_ignore_unknown_marks() {
        let doc = doc_with(json!([{"type": "paragraph", "content": [
            {"type": "text", "text": "styled", "marks": [
                {"type": "strong"}, {"type": "em"}, {"type": "code"},
                {"type": "strike"}, {"type": "underline"},
                {"type": "textColor", "attrs": {"color": "#ff0000"}},
                {"type": "link", "attrs": {"href": "mailto:team@example.com"}}
            ]},
            {"type": "text", "text": "nohref", "marks": [{"type": "link"}]}
        ]}]));
        let RenderBlock::Paragraph(inlines) = &doc.to_render_blocks()[0] else {
            panic!("expected paragraph");
        };
        assert_eq!(
            inlines[0],
            RenderInline::Text {
                text: "styled".into(),
                bold: true,
                italic: true,
                code: true,
                strike: true,
                underline: true,
                link: Some("mailto:team@example.com".into()),
            }
        );
        assert!(matches!(&inlines[1], RenderInline::Text { link: None, .. }));
    }

    #[test]
    fn ordered_list_start_and_panel_type_default_sensibly() {
        let doc = doc_with(json!([
            {"type": "orderedList", "attrs": {"order": 4}, "content": [
                {"type": "listItem", "content": [{"type": "paragraph", "content": [{"type": "text", "text": "four"}]}]}
            ]},
            {"type": "orderedList", "content": []},
            {"type": "panel", "content": [{"type": "rule"}]},
            {"type": "panel", "attrs": {"panelType": "warning"}, "content": []},
            {"type": "blockquote", "content": [{"type": "paragraph", "content": []}]}
        ]));
        let blocks = doc.to_render_blocks();
        assert!(
            matches!(&blocks[0], RenderBlock::OrderedList { start: 4, items } if items.len() == 1)
        );
        assert!(
            matches!(&blocks[1], RenderBlock::OrderedList { start: 1, items } if items.is_empty())
        );
        assert_eq!(
            blocks[2],
            RenderBlock::Panel {
                panel_type: "info".into(),
                children: vec![RenderBlock::Rule]
            }
        );
        assert!(
            matches!(&blocks[3], RenderBlock::Panel { panel_type, .. } if panel_type == "warning")
        );
        assert_eq!(
            blocks[4],
            RenderBlock::Blockquote(vec![RenderBlock::Paragraph(Vec::new())])
        );
    }

    #[test]
    fn extraction_includes_card_urls_and_emoji_but_not_unknown_attrs() {
        let doc = doc_with(json!([
            {"type": "paragraph", "content": [
                {"type": "text", "text": "See"},
                {"type": "hardBreak"},
                {"type": "inlineCard", "attrs": {"url": "https://example.atlassian.net/browse/ARCH-9"}},
                {"type": "emoji", "attrs": {"shortName": ":rocket:"}}
            ]},
            {"type": "blockCard", "attrs": {"url": "https://example.com/spec"}},
            {"type": "extension", "attrs": {"extensionKey": "secret-macro", "parameters": {"token": "x"}}}
        ]));
        let text = doc.extract_plain_text();
        assert!(text.starts_with("See\n"));
        assert!(text.contains("https://example.atlassian.net/browse/ARCH-9"));
        assert!(text.contains(":rocket:"));
        assert!(text.contains("https://example.com/spec"));
        assert!(!text.contains("secret-macro"));
    }

    #[test]
    fn sanitize_url_allows_only_web_and_mail_schemes() {
        assert_eq!(
            sanitize_url("  https://example.com/a?b=1  ").as_deref(),
            Some("https://example.com/a?b=1")
        );
        assert!(sanitize_url("http://example.com").is_some());
        assert!(sanitize_url("mailto:someone@example.com").is_some());
        assert!(sanitize_url("HTTPS://EXAMPLE.COM").is_some());
        for bad in [
            "",
            "   ",
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            " javascript:alert(1)",
            "data:text/html;base64,PHNjcmlwdD4=",
            "file:///etc/passwd",
            "vbscript:msgbox",
            "ftp://example.com/file",
            "/relative/path",
            "//example.com/protocol-relative",
            "example.com",
        ] {
            assert_eq!(sanitize_url(bad), None, "{bad:?} must be blocked");
        }
    }

    #[test]
    fn transparent_deserialise_of_non_doc_root_does_not_panic() {
        // `Deserialize` is transparent and so does not run the root check performed by
        // `from_value`; every operation must still be panic-free on such values.
        let mut doc: AdfDocument = serde_json::from_str("[1, 2, 3]").expect("deserialise");
        assert!(doc.to_render_blocks().is_empty());
        assert_eq!(doc.extract_plain_text(), "");
        let _ = doc.unsupported_editable_nodes();
        assert!(doc.append_paragraph("x").is_err());
        let _ = doc.replace_plain_text_lossless("x");
    }

    fn arb_json() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::Bool),
            any::<i64>().prop_map(|n| json!(n)),
            "[a-zA-Z]{0,8}".prop_map(Value::String),
            prop::sample::select(vec![
                "doc",
                "paragraph",
                "text",
                "heading",
                "table",
                "tableRow",
                "tableCell",
                "tableHeader",
                "bulletList",
                "orderedList",
                "listItem",
                "codeBlock",
                "panel",
                "mention",
                "emoji",
                "inlineCard",
                "hardBreak",
                "mediaSingle",
                "extension",
                "blockquote",
                "rule",
            ])
            .prop_map(|s| Value::String(s.to_owned())),
        ];
        leaf.prop_recursive(5, 64, 6, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..6).prop_map(Value::Array),
                prop::collection::btree_map(
                    prop::sample::select(vec![
                        "type",
                        "content",
                        "attrs",
                        "text",
                        "marks",
                        "level",
                        "order",
                        "url",
                        "href",
                        "shortName",
                        "language",
                        "panelType",
                        "extensionKey",
                    ])
                    .prop_map(str::to_owned),
                    inner,
                    0..6
                )
                .prop_map(|m| Value::Object(m.into_iter().collect())),
            ]
        })
    }

    proptest! {
        #[test]
        fn arbitrary_content_never_panics(content in arb_json()) {
            let mut doc = doc_with(content);
            let original = doc.as_value().clone();
            let _ = doc.to_render_blocks();
            let _ = doc.extract_plain_text();
            let _ = doc.unsupported_editable_nodes();
            if doc.replace_plain_text_lossless("replacement").is_err() {
                prop_assert_eq!(doc.as_value(), &original);
            }
        }

        #[test]
        fn append_never_alters_existing_nodes(content in prop::collection::vec(arb_json(), 0..5), text in "[a-z ]{0,20}") {
            let mut doc = doc_with(Value::Array(content.clone()));
            doc.append_paragraph(&text).expect("array content accepts appends");
            let updated = doc.as_value()["content"].as_array().expect("content").clone();
            prop_assert_eq!(&updated[..content.len()], content.as_slice());
        }
    }
}
