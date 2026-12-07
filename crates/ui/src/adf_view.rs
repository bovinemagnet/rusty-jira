//! Safe GPUI renderer for Atlassian Document Format (ADF) render models
//! (PRD §7.3, ADR-005, and Workspace UI Design Spec §2.1).

use crate::tokens::{Palette, code_text_color};
use gpui::{
    AnyElement, Div, FontWeight, IntoElement, ParentElement, SharedString, Styled, div, px,
};
use rusty_jira_adf::{AdfDocument, RenderBlock, RenderInline};

/// Renders an optional raw ADF JSON value into GPUI elements, preserving unknown nodes
/// via dashed placeholders (`Unsupported block: {node type}` / `not shown, preserved unchanged on save`).
/// `mono` is the theme's monospace family, for code blocks and inline code.
pub fn render_adf_value(
    value: Option<&serde_json::Value>,
    pal: &Palette,
    mono: &SharedString,
) -> AnyElement {
    let Some(raw) = value else {
        return div()
            .text_size(px(13.0))
            .text_color(pal.text_muted)
            .child("No description provided.")
            .into_any_element();
    };

    match AdfDocument::from_value(raw.clone()) {
        Ok(doc) => {
            let blocks = doc.to_render_blocks();
            if blocks.is_empty() {
                return div()
                    .text_size(px(13.0))
                    .text_color(pal.text_muted)
                    .child("Empty document.")
                    .into_any_element();
            }
            let mut container = div().flex().flex_col().gap_2();
            for block in &blocks {
                container = container.child(render_block(block, pal, mono));
            }
            container.into_any_element()
        }
        Err(_) => render_unsupported_placeholder("raw_payload", pal),
    }
}

fn render_unsupported_placeholder(node_type: &str, pal: &Palette) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .py_2()
        .rounded(px(8.0))
        .bg(pal.bg_raised)
        .border_1()
        .border_dashed()
        .border_color(pal.border_control)
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(pal.text_secondary)
                .child(format!("Unsupported block: {node_type}")),
        )
        .child(
            div()
                .text_size(px(11.5))
                .text_color(pal.text_muted)
                .child("not shown, preserved unchanged on save"),
        )
        .into_any_element()
}

/// The label of the item at `idx` in an ordered list numbered from `start`. Counted in
/// `u64` so a list starting near `u32::MAX` keeps counting up; saturates rather than wraps.
fn ordered_list_label(start: u32, idx: usize) -> String {
    let idx = u64::try_from(idx).unwrap_or(u64::MAX);
    format!("{}.", u64::from(start).saturating_add(idx))
}

fn render_block(block: &RenderBlock, pal: &Palette, mono: &SharedString) -> AnyElement {
    match block {
        RenderBlock::Paragraph(inlines) => render_inlines(inlines, false, pal, mono),
        RenderBlock::Heading { level, inlines } => {
            let mut el = div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(pal.text_strong)
                .mt_1();
            el = match level {
                1 => el.text_size(px(17.0)),
                2 => el.text_size(px(15.0)),
                _ => el.text_size(px(13.5)),
            };
            el.child(render_inlines(inlines, true, pal, mono))
                .into_any_element()
        }
        RenderBlock::CodeBlock { language, code } => {
            let lang_label = language
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("code");
            div()
                .flex()
                .flex_col()
                .gap_1()
                .p_3()
                .rounded(px(8.0))
                .bg(pal.bg_tab_bar)
                .border_1()
                .border_color(pal.border)
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.text_caption)
                        .child(lang_label.to_uppercase()),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_family(mono.clone())
                        .text_color(pal.text_secondary)
                        .child(code.clone()),
                )
                .into_any_element()
        }
        RenderBlock::Blockquote(children) => {
            let mut col = div()
                .flex()
                .flex_col()
                .gap_1()
                .pl_3()
                .border_l_2()
                .border_color(pal.accent);
            for c in children {
                col = col.child(render_block(c, pal, mono));
            }
            col.into_any_element()
        }
        RenderBlock::BulletList(items) => {
            let mut col = div().flex().flex_col().gap_1().pl_2();
            for item in items {
                let mut item_col = div().flex().flex_col().gap_1().flex_1();
                for blk in item {
                    item_col = item_col.child(render_block(blk, pal, mono));
                }
                col = col.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .items_start()
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(pal.text_muted)
                                .child("•"),
                        )
                        .child(item_col),
                );
            }
            col.into_any_element()
        }
        RenderBlock::OrderedList { start, items } => {
            let mut col = div().flex().flex_col().gap_1().pl_2();
            for (idx, item) in items.iter().enumerate() {
                let num = ordered_list_label(*start, idx);
                let mut item_col = div().flex().flex_col().gap_1().flex_1();
                for blk in item {
                    item_col = item_col.child(render_block(blk, pal, mono));
                }
                col = col.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .items_start()
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(pal.text_muted)
                                .child(num),
                        )
                        .child(item_col),
                );
            }
            col.into_any_element()
        }
        RenderBlock::Table { rows } => {
            let mut table = div()
                .flex()
                .flex_col()
                .rounded(px(8.0))
                .border_1()
                .border_color(pal.border)
                .overflow_hidden();
            for row in rows {
                let mut r_el = div()
                    .flex()
                    .flex_row()
                    .border_b_1()
                    .border_color(pal.border);
                for cell in &row.cells {
                    let mut c_el = div()
                        .flex_1()
                        .px_2()
                        .py_1()
                        .border_r_1()
                        .border_color(pal.border);
                    if cell.is_header {
                        c_el = c_el.bg(pal.bg_raised).font_weight(FontWeight::SEMIBOLD);
                    }
                    for blk in &cell.blocks {
                        c_el = c_el.child(render_block(blk, pal, mono));
                    }
                    r_el = r_el.child(c_el);
                }
                table = table.child(r_el);
            }
            table.into_any_element()
        }
        RenderBlock::Rule => div().h(px(1.0)).w_full().bg(pal.border).into_any_element(),
        RenderBlock::Panel {
            panel_type,
            children,
        } => {
            let mut panel = div()
                .flex()
                .flex_col()
                .gap_1()
                .p_3()
                .rounded(px(8.0))
                .bg(pal.bg_raised)
                .border_l_2()
                .border_color(pal.info)
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.info_text)
                        .child(panel_type.to_uppercase()),
                );
            for child in children {
                panel = panel.child(render_block(child, pal, mono));
            }
            panel.into_any_element()
        }
        RenderBlock::Placeholder { node_type, .. } => {
            render_unsupported_placeholder(node_type, pal)
        }
    }
}

/// A run of text styled by its marks, or `None` for any other inline.
fn text_span(inline: &RenderInline, pal: &Palette, mono: &SharedString) -> Option<Div> {
    let RenderInline::Text {
        text,
        bold,
        italic,
        code,
        strike,
        underline,
        link,
    } = inline
    else {
        return None;
    };
    let mut span = div().child(SharedString::from(text.clone()));
    if *bold {
        span = span.font_weight(FontWeight::BOLD);
    }
    if *italic {
        span = span.italic();
    }
    // Drawn as lines through and under the text, so neither mark rests on colour alone.
    if *strike {
        span = span.line_through();
    }
    if *underline {
        span = span.underline();
    }
    if *code {
        span = span
            .px(px(5.0))
            .py(px(1.0))
            .rounded(px(4.0))
            .bg(pal.bg_hover)
            .font_family(mono.clone())
            .text_size(px(12.0))
            .text_color(code_text_color(pal.dark));
    }
    if let Some(href) = link {
        span = span
            .text_color(pal.accent)
            .underline()
            .child(format!(" ({href})"));
    }
    Some(span)
}

fn render_inlines(
    inlines: &[RenderInline],
    heading: bool,
    pal: &Palette,
    mono: &SharedString,
) -> AnyElement {
    let mut row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_1()
        .text_color(pal.text_primary);
    if !heading {
        row = row.text_size(px(13.0));
    }

    for inline in inlines {
        match inline {
            RenderInline::Text { .. } => {
                if let Some(span) = text_span(inline, pal, mono) {
                    row = row.child(span);
                }
            }
            RenderInline::Mention { display, .. } => {
                row = row.child(
                    div()
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .bg(pal.info_bg)
                        .text_size(px(12.0))
                        .text_color(pal.info_text)
                        .font_weight(FontWeight::MEDIUM)
                        .child(display.clone()),
                );
            }
            RenderInline::InlineCard { label, .. } => {
                row = row.child(
                    div()
                        .px(px(6.0))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(pal.border_control)
                        .text_size(px(12.0))
                        .text_color(pal.accent)
                        .child(label.clone()),
                );
            }
            RenderInline::Emoji { short_name } => {
                row = row.child(div().text_size(px(12.0)).child(short_name.clone()));
            }
            RenderInline::HardBreak => {
                row = row.child(div().w_full().h(px(2.0)));
            }
            RenderInline::UnsupportedInline { node_type } => {
                row = row.child(
                    div()
                        .px(px(5.0))
                        .rounded(px(4.0))
                        .bg(pal.bg_raised)
                        .text_size(px(11.5))
                        .text_color(pal.text_muted)
                        .child(format!("[{node_type}]")),
                );
            }
        }
    }

    row.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marked(strike: bool, underline: bool) -> RenderInline {
        RenderInline::Text {
            text: "Retired endpoint".to_owned(),
            bold: false,
            italic: false,
            code: false,
            strike,
            underline,
            link: None,
        }
    }

    /// Whether the span for `inline` is drawn struck through and underlined.
    fn decorations(inline: &RenderInline) -> (bool, bool) {
        let mono = SharedString::from("Mono");
        let mut span = text_span(inline, &Palette::light(), &mono).unwrap();
        let style = span.text_style();
        (style.strikethrough.is_some(), style.underline.is_some())
    }

    #[test]
    fn strike_and_underline_marks_are_drawn_as_lines() {
        assert_eq!(decorations(&marked(true, true)), (true, true), "both marks");
        assert_eq!(
            decorations(&marked(true, false)),
            (true, false),
            "strike only"
        );
        assert_eq!(
            decorations(&marked(false, true)),
            (false, true),
            "underline only"
        );
        assert_eq!(
            decorations(&marked(false, false)),
            (false, false),
            "plain text"
        );
    }

    #[test]
    fn ordered_list_labels_count_up_from_the_start() {
        assert_eq!(ordered_list_label(1, 0), "1.");
        assert_eq!(ordered_list_label(4, 2), "6.");
    }

    #[test]
    fn an_ordered_list_starting_at_the_largest_order_numbers_on_without_overflow() {
        assert_eq!(ordered_list_label(u32::MAX, 0), "4294967295.");
        assert_eq!(ordered_list_label(u32::MAX, 1), "4294967296.");
        assert_eq!(
            ordered_list_label(u32::MAX, usize::MAX),
            format!("{}.", u64::MAX),
            "an impossible length saturates rather than wrapping"
        );
    }
}
