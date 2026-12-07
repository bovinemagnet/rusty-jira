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
//! 4. Safe edits map edited plain text back onto the existing blocks
//!    (`replace_plain_text_lossless`) or append paragraphs, preserving every untouched node,
//!    mark and attribute; edits that cannot be mapped without loss are refused.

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

    #[error(
        "This edit cannot be saved without rewriting the description's structure ({reason}); change lines in place or add text at the end, or open in Jira browser to edit"
    )]
    UnmappableEdit { reason: String },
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
                .map(|para| plain_paragraph(&para.split('\n').collect::<Vec<_>>()))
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

    /// Applies an edit made to the [`AdfDocument::extract_plain_text`] projection of this
    /// document without rewriting anything the edit did not touch (ADR-005).
    ///
    /// The extracted text separates top-level blocks with a single `\n`, the same character a
    /// hard break produces, so the edit is mapped back onto the existing blocks by line position:
    ///
    /// - Whitespace at the start and end of `new_text` is ignored, as extraction trims it.
    /// - Unchanged text is a no-op: the JSON stays byte-for-byte identical.
    /// - Text added after the existing text is appended as new paragraphs, as
    ///   [`AdfDocument::append_paragraph`] does.
    /// - With the same number of lines, every block keeps its lines and only blocks whose lines
    ///   changed are rewritten. A changed block must be a plain paragraph (text and hard breaks
    ///   without marks or attributes) that rebuilding from its old lines reproduces exactly, so
    ///   only its text changes.
    ///
    /// Anything else (removed or inserted lines, a changed block that is not a plain paragraph,
    /// or a document whose extracted lines cannot be attributed to its blocks) is refused with
    /// [`AdfError::UnsupportedNodesForFullEdit`] or [`AdfError::UnmappableEdit`] and the
    /// document is left untouched. The document is never rebuilt from the text.
    pub fn replace_plain_text_lossless(&mut self, new_text: &str) -> Result<(), AdfError> {
        // The extracted text is trimmed, so trim the edit the same way: whitespace at the edges
        // can neither be shown nor be attributed to a block.
        let new_text = new_text.trim();
        let old_text = self.extract_plain_text();
        if new_text == old_text {
            return Ok(());
        }
        if old_text.is_empty() {
            return self.append_paragraph(new_text.trim_matches('\n'));
        }
        if let Some(added) = new_text
            .strip_prefix(old_text.as_str())
            .and_then(|rest| rest.strip_prefix('\n'))
        {
            return self.append_paragraph(added.trim_matches('\n'));
        }

        let blocks: Vec<Value> = self
            .raw
            .get("content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let block_lines: Vec<Vec<String>> = blocks.iter().map(top_level_block_lines).collect();
        let old_lines: Vec<&str> = block_lines.iter().flatten().map(String::as_str).collect();
        let new_lines: Vec<&str> = new_text.split('\n').collect();
        if old_lines.join("\n") != old_text {
            return Err(
                self.structural_refusal("its existing lines cannot be matched to its paragraphs")
            );
        }
        if new_lines.len() != old_lines.len() {
            return Err(self.structural_refusal("lines were removed or inserted"));
        }

        let mut updated = blocks.clone();
        let mut start = 0;
        for (idx, block) in blocks.iter().enumerate() {
            let range = start..start + block_lines[idx].len();
            start = range.end;
            let old = &old_lines[range.clone()];
            let edited = &new_lines[range];
            if edited == old {
                continue;
            }
            let mut unsupported = Vec::new();
            collect_unsupported_nodes(block, &mut unsupported);
            if !unsupported.is_empty() {
                unsupported.sort();
                unsupported.dedup();
                return Err(AdfError::UnsupportedNodesForFullEdit { nodes: unsupported });
            }
            if *block != plain_paragraph(old) {
                return Err(AdfError::UnmappableEdit {
                    reason: format!(
                        "block {} has structure that its text does not show",
                        idx + 1
                    ),
                });
            }
            updated[idx] = plain_paragraph(edited);
        }

        if let Some(obj) = self.raw.as_object_mut() {
            obj.insert("content".to_owned(), Value::Array(updated));
        }
        Ok(())
    }

    /// Refusal for an edit whose line structure cannot be mapped onto the existing blocks: a
    /// document with unsupported content reports it, as a full rewrite would lose it.
    fn structural_refusal(&self, reason: &str) -> AdfError {
        let nodes = self.unsupported_editable_nodes();
        if nodes.is_empty() {
            AdfError::UnmappableEdit {
                reason: reason.to_owned(),
            }
        } else {
            AdfError::UnsupportedNodesForFullEdit { nodes }
        }
    }

    /// Extracts clean plain text suitable for SQLite FTS5 indexing (separate from editing).
    pub fn extract_plain_text(&self) -> String {
        let mut buf = String::new();
        extract_text_node(&self.raw, &mut buf);
        buf.trim().to_owned()
    }

    /// The account IDs of the users mentioned anywhere in the document, in document order.
    pub fn mentioned_account_ids(&self) -> Vec<String> {
        fn walk(node: &Value, out: &mut Vec<String>) {
            if node.get("type").and_then(Value::as_str) == Some("mention")
                && let Some(id) = node
                    .get("attrs")
                    .and_then(|a| a.get("id"))
                    .and_then(Value::as_str)
            {
                out.push(id.to_owned());
            }
            if let Some(children) = node.get("content").and_then(Value::as_array) {
                for child in children {
                    walk(child, out);
                }
            }
        }
        let mut ids = Vec::new();
        walk(&self.raw, &mut ids);
        ids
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

/// Builds a plain paragraph whose lines are separated by hard breaks (empty lines add no text node).
fn plain_paragraph(lines: &[&str]) -> Value {
    let mut inline_nodes = Vec::new();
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
}

/// The lines a top-level block contributes to [`AdfDocument::extract_plain_text`]; a block
/// without text contributes none.
fn top_level_block_lines(block: &Value) -> Vec<String> {
    let mut buf = String::new();
    extract_text_node(block, &mut buf);
    let text = buf.strip_suffix('\n').unwrap_or(&buf);
    if text.is_empty() {
        Vec::new()
    } else {
        text.split('\n').map(ToOwned::to_owned).collect()
    }
}

/// Reports what a plain-text rewrite would lose: node types outside the plain-paragraph subset,
/// marks or attributes on paragraph, text and hard-break nodes (as `"<type>.marks"` and
/// `"<type>.attrs"`), children that are not objects (`"invalid"`) and content that is not an
/// array (`"<type>.content"`). The root's own keys are kept by every edit and are not reported.
fn collect_unsupported_nodes(node: &Value, out: &mut Vec<String>) {
    let Some(obj) = node.as_object() else {
        out.push("invalid".to_owned());
        return;
    };
    let node_type = obj.get("type").and_then(Value::as_str).unwrap_or("unknown");
    match node_type {
        "doc" => {}
        "paragraph" | "text" | "hardBreak" => {
            for key in ["marks", "attrs"] {
                let present = match obj.get(key) {
                    None | Some(Value::Null) => false,
                    Some(Value::Array(items)) => !items.is_empty(),
                    Some(Value::Object(fields)) => !fields.is_empty(),
                    Some(_) => true,
                };
                if present {
                    out.push(format!("{node_type}.{key}"));
                }
            }
        }
        other => out.push(other.to_owned()),
    }
    match obj.get("content") {
        None => {}
        Some(Value::Array(children)) => {
            for child in children {
                collect_unsupported_nodes(child, out);
            }
        }
        Some(_) => out.push(format!("{node_type}.content")),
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
                .map_or(1, |order| u32::try_from(order).unwrap_or(u32::MAX));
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

    /// Every user mentioned anywhere in a document, by account ID, nested in tables and lists
    /// too; a mention node without an ID is skipped.
    #[test]
    fn lists_the_account_ids_mentioned_in_a_document() {
        let raw = json!({
            "version": 1,
            "type": "doc",
            "content": [
                { "type": "paragraph", "content": [
                    { "type": "mention", "attrs": { "id": "acc-1", "text": "@Alice" } },
                    { "type": "text", "text": " and " },
                    { "type": "mention", "attrs": { "text": "@nobody" } }
                ]},
                { "type": "bulletList", "content": [{ "type": "listItem", "content": [
                    { "type": "paragraph", "content": [
                        { "type": "mention", "attrs": { "id": "acc-2", "text": "@Bo" } }
                    ]}
                ]}]}
            ]
        });
        let doc = AdfDocument::from_value(raw).expect("valid ADF");
        assert_eq!(doc.mentioned_account_ids(), vec!["acc-1", "acc-2"]);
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
        // Changing a line and adding lines in one edit cannot be mapped onto the existing
        // paragraphs (issue #10), so change the line in place, then append.
        doc.replace_plain_text_lossless("new").expect("replace");
        doc.replace_plain_text_lossless("new\n\nsecond")
            .expect("append");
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
    fn an_ordered_list_order_beyond_u32_saturates_rather_than_wrapping() {
        let doc = doc_with(json!([
            {"type": "orderedList", "attrs": {"order": u64::from(u32::MAX) + 5}, "content": []}
        ]));
        let blocks = doc.to_render_blocks();
        assert!(
            matches!(
                &blocks[0],
                RenderBlock::OrderedList {
                    start: u32::MAX,
                    ..
                }
            ),
            "{:?}",
            blocks[0]
        );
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

    pub(super) fn arb_json() -> impl Strategy<Value = Value> {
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

/// Paragraph-level plain-text edits (issue #10): untouched blocks must stay byte-for-byte
/// identical, and edits that cannot be mapped back without loss are refused.
#[cfg(test)]
mod plain_text_edit_tests {
    use super::*;
    use proptest::prelude::*;

    /// Synthetic multi-paragraph description: an aligned paragraph with a local id, a paragraph
    /// with a hard break, and a plain paragraph.
    fn multi_paragraph_raw() -> Value {
        json!({
            "version": 1,
            "type": "doc",
            "content": [
                {
                    "type": "paragraph",
                    "attrs": { "localId": "para-1" },
                    "marks": [{ "type": "alignment", "attrs": { "align": "center" } }],
                    "content": [{ "type": "text", "text": "Centred overview." }]
                },
                {
                    "type": "paragraph",
                    "content": [
                        { "type": "text", "text": "Line one" },
                        { "type": "hardBreak" },
                        { "type": "text", "text": "Line two" }
                    ]
                },
                {
                    "type": "paragraph",
                    "content": [{ "type": "text", "text": "Closing paragraph." }]
                }
            ]
        })
    }

    fn plain_paragraphs(texts: &[&str]) -> Value {
        let content: Vec<Value> = texts
            .iter()
            .map(|t| json!({"type": "paragraph", "content": [{"type": "text", "text": *t}]}))
            .collect();
        json!({"version": 1, "type": "doc", "content": content})
    }

    #[test]
    fn unchanged_text_leaves_multi_paragraph_description_byte_identical() {
        let raw = multi_paragraph_raw();
        let mut doc = AdfDocument::from_value(raw.clone()).expect("valid");
        let text = doc.extract_plain_text();
        assert_eq!(
            text,
            "Centred overview.\nLine one\nLine two\nClosing paragraph."
        );

        doc.replace_plain_text_lossless(&text).expect("no-op edit");

        assert_eq!(doc.as_value(), &raw);
    }

    #[test]
    fn editing_one_paragraph_rewrites_only_that_paragraph() {
        let raw = multi_paragraph_raw();
        let mut doc = AdfDocument::from_value(raw.clone()).expect("valid");

        doc.replace_plain_text_lossless("Centred overview.\nLine one\nLine two\nRevised closing.")
            .expect("in-place edit of a plain paragraph");

        let v = doc.as_value();
        assert_eq!(v["version"], raw["version"]);
        assert_eq!(
            v["content"][0], raw["content"][0],
            "aligned paragraph untouched"
        );
        assert_eq!(
            v["content"][1], raw["content"][1],
            "hard-break paragraph untouched"
        );
        assert_eq!(
            v["content"][2],
            json!({"type": "paragraph", "content": [{"type": "text", "text": "Revised closing."}]})
        );
        assert_eq!(v["content"].as_array().map(Vec::len), Some(3));
    }

    #[test]
    fn editing_a_line_inside_a_hard_break_paragraph_keeps_the_break() {
        let raw = multi_paragraph_raw();
        let mut doc = AdfDocument::from_value(raw.clone()).expect("valid");

        doc.replace_plain_text_lossless("Centred overview.\nLine one\nLine 2\nClosing paragraph.")
            .expect("in-place edit");

        let v = doc.as_value();
        assert_eq!(v["content"][0], raw["content"][0]);
        assert_eq!(
            v["content"][1]["content"],
            json!([
                {"type": "text", "text": "Line one"},
                {"type": "hardBreak"},
                {"type": "text", "text": "Line 2"}
            ])
        );
        assert_eq!(v["content"][2], raw["content"][2]);
    }

    #[test]
    fn changing_a_paragraph_with_block_marks_or_attrs_is_refused_untouched() {
        let raw = multi_paragraph_raw();
        let mut doc = AdfDocument::from_value(raw.clone()).expect("valid");

        let err = doc
            .replace_plain_text_lossless("Left overview.\nLine one\nLine two\nClosing paragraph.")
            .expect_err("block-level mark and attrs cannot be kept on rewritten text");

        assert!(
            matches!(&err, AdfError::UnsupportedNodesForFullEdit { nodes }
                if nodes.contains(&"paragraph.marks".to_owned())
                    && nodes.contains(&"paragraph.attrs".to_owned())),
            "{err:?}"
        );
        assert_eq!(doc.as_value(), &raw);
    }

    #[test]
    fn edit_that_changes_the_line_structure_is_refused_untouched() {
        let raw = plain_paragraphs(&["First", "Second", "Third"]);
        let mut doc = AdfDocument::from_value(raw.clone()).expect("valid");

        for edited in [
            "First\nThird",
            "First\nInserted\nSecond\nThird",
            "Rewritten",
        ] {
            let err = doc
                .replace_plain_text_lossless(edited)
                .expect_err("line structure change cannot be mapped onto paragraphs");
            assert!(
                matches!(err, AdfError::UnmappableEdit { .. }),
                "{edited:?}: {err:?}"
            );
            assert_eq!(doc.as_value(), &raw, "{edited:?}");
        }
    }

    #[test]
    fn appending_lines_adds_paragraphs_and_keeps_existing_ones() {
        let raw = plain_paragraphs(&["First", "Second"]);
        let mut doc = AdfDocument::from_value(raw.clone()).expect("valid");

        doc.replace_plain_text_lossless("First\nSecond\n\nAdded note\nwith a break")
            .expect("append at the end");

        let content = doc.as_value()["content"].as_array().expect("content");
        assert_eq!(content.len(), 3);
        assert_eq!(content[0], raw["content"][0]);
        assert_eq!(content[1], raw["content"][1]);
        assert_eq!(
            content[2],
            json!({"type": "paragraph", "content": [
                {"type": "text", "text": "Added note"},
                {"type": "hardBreak"},
                {"type": "text", "text": "with a break"}
            ]})
        );
    }

    #[test]
    fn paragraph_that_text_cannot_reproduce_is_refused_when_changed() {
        // A trailing hard break is invisible in the extracted text, so rewriting this paragraph
        // from its lines would silently drop it.
        let raw = json!({"version": 1, "type": "doc", "content": [
            {"type": "paragraph", "content": [
                {"type": "text", "text": "Trailing"},
                {"type": "hardBreak"}
            ]},
            {"type": "paragraph", "content": [{"type": "text", "text": "Next"}]}
        ]});
        let mut doc = AdfDocument::from_value(raw.clone()).expect("valid");
        assert_eq!(doc.extract_plain_text(), "Trailing\nNext");

        let err = doc
            .replace_plain_text_lossless("Changed\nNext")
            .expect_err("trailing hard break would be lost");
        assert!(matches!(err, AdfError::UnmappableEdit { .. }), "{err:?}");
        assert_eq!(doc.as_value(), &raw);
    }

    #[test]
    fn block_level_marks_attrs_and_non_object_children_are_unsupported() {
        let doc = AdfDocument::from_value(multi_paragraph_raw()).expect("valid");
        assert_eq!(
            doc.unsupported_editable_nodes(),
            vec!["paragraph.attrs", "paragraph.marks"]
        );
        assert!(!doc.is_plain_editable());

        let doc = AdfDocument::from_value(json!({"type": "doc", "content": [
            {"type": "paragraph", "content": [
                {"type": "hardBreak", "attrs": {"text": "\n"}},
                7
            ]},
            "loose"
        ]}))
        .expect("valid");
        assert_eq!(
            doc.unsupported_editable_nodes(),
            vec!["hardBreak.attrs", "invalid"]
        );
        assert!(!doc.is_plain_editable());

        let doc = AdfDocument::from_value(json!({"type": "doc", "content": [
            {"type": "paragraph", "content": "not an array"}
        ]}))
        .expect("valid");
        assert_eq!(doc.unsupported_editable_nodes(), vec!["paragraph.content"]);
        let doc =
            AdfDocument::from_value(json!({"type": "doc", "content": "oops"})).expect("valid");
        assert_eq!(doc.unsupported_editable_nodes(), vec!["doc.content"]);
    }

    #[test]
    fn edge_whitespace_and_trailing_newlines_are_trimmed_like_the_extracted_text() {
        let raw = plain_paragraphs(&["First", "Second", "Third"]);
        let mut doc = AdfDocument::from_value(raw.clone()).expect("valid");

        doc.replace_plain_text_lossless("First\nSecond\nThird \n\n")
            .expect("only edge whitespace added");
        assert_eq!(doc.as_value(), &raw);

        doc.replace_plain_text_lossless("First\nChanged  \n")
            .expect_err("still one line fewer");
        doc.replace_plain_text_lossless("First\nChanged\nThird\n")
            .expect("in-place edit with a trailing newline");
        let content = doc.as_value()["content"].as_array().expect("content");
        assert_eq!(content[0], raw["content"][0]);
        assert_eq!(content[1], plain_paragraphs(&["Changed"])["content"][0]);
        assert_eq!(content[2], raw["content"][2]);

        doc.replace_plain_text_lossless(" First\nChanged\nThird changed \n")
            .expect("in-place edit with edge whitespace");
        assert_eq!(
            doc.extract_plain_text(),
            "First\nChanged\nThird changed",
            "saved text stays editable in place"
        );
        assert_eq!(doc.as_value()["content"][0], raw["content"][0]);
    }

    #[test]
    fn plain_multi_paragraph_document_stays_plain_editable() {
        let doc = AdfDocument::from_value(plain_paragraphs(&["One", "Two"])).expect("valid");
        assert!(doc.is_plain_editable());
    }

    proptest! {
        #[test]
        fn saving_unchanged_extracted_text_never_changes_any_document(
            content in prop::collection::vec(super::fixture_and_robustness_tests::arb_json(), 0..5)
        ) {
            let raw = json!({"version": 1, "type": "doc", "content": content});
            let mut doc = AdfDocument::from_value(raw.clone()).expect("valid root");
            let text = doc.extract_plain_text();
            prop_assert!(doc.replace_plain_text_lossless(&text).is_ok());
            prop_assert_eq!(doc.as_value(), &raw);
        }
    }
}
