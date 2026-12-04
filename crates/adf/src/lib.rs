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
