//! Safe GPUI renderer for Atlassian Document Format (ADF) render models
//! (PRD Section 7.3 & ADR-005).

use gpui::{
    AnyElement, App, FontWeight, IntoElement, ParentElement, SharedString, Styled, div, px,
};
use gpui_component::ActiveTheme;
use rusty_jira_adf::{AdfDocument, RenderBlock, RenderInline};

/// Renders an optional raw ADF JSON value into GPUI elements, preserving unknown nodes
/// via explicit placeholders and opening only sanitized links.
pub fn render_adf_value(value: Option<&serde_json::Value>, cx: &App) -> AnyElement {
    let Some(raw) = value else {
        return div()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child("No description provided.")
            .into_any_element();
    };

    match AdfDocument::from_value(raw.clone()) {
        Ok(doc) => {
            let blocks = doc.to_render_blocks();
            if blocks.is_empty() {
                return div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Empty document.")
                    .into_any_element();
            }
            let mut container = div().flex().flex_col().gap_2();
            for block in &blocks {
                container = container.child(render_block(block, cx));
            }
            container.into_any_element()
        }
        Err(_) => div()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child("Non-ADF description payload preserved verbatim (open in Jira to view).")
            .into_any_element(),
    }
}

fn render_block(block: &RenderBlock, cx: &App) -> AnyElement {
    let theme = cx.theme();
    match block {
        RenderBlock::Paragraph(inlines) => render_inlines(inlines, false, cx),
        RenderBlock::Heading { level, inlines } => {
            let mut el = div().font_weight(FontWeight::SEMIBOLD).mt_1();
            el = match level {
                1 => el.text_lg(),
                2 => el.text_base(),
                _ => el.text_sm(),
            };
            el.child(render_inlines(inlines, true, cx))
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
                .p_2()
                .rounded_md()
                .bg(theme.secondary)
                .border_1()
                .border_color(theme.border)
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(lang_label.to_owned()),
                )
                .child(
                    div()
                        .text_xs()
                        .font_family("monospace")
                        .text_color(theme.foreground)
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
                .border_color(theme.primary);
            for c in children {
                col = col.child(render_block(c, cx));
            }
            col.into_any_element()
        }
        RenderBlock::BulletList(items) => {
            let mut col = div().flex().flex_col().gap_1().pl_2();
            for item in items {
                let mut item_col = div().flex().flex_col().gap_1().flex_1();
                for blk in item {
                    item_col = item_col.child(render_block(blk, cx));
                }
                col = col.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .items_start()
                        .child(
                            div()
                                .text_sm()
                                .text_color(theme.muted_foreground)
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
                let num = format!("{}.", start + idx as u32);
                let mut item_col = div().flex().flex_col().gap_1().flex_1();
                for blk in item {
                    item_col = item_col.child(render_block(blk, cx));
                }
                col = col.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .items_start()
                        .child(
                            div()
                                .text_sm()
                                .text_color(theme.muted_foreground)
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
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .overflow_hidden();
            for row in rows {
                let mut r_el = div()
                    .flex()
                    .flex_row()
                    .border_b_1()
                    .border_color(theme.border);
                for cell in &row.cells {
                    let mut c_el = div().flex_1().p_1().border_r_1().border_color(theme.border);
                    if cell.is_header {
                        c_el = c_el.bg(theme.secondary).font_weight(FontWeight::SEMIBOLD);
                    }
                    for blk in &cell.blocks {
                        c_el = c_el.child(render_block(blk, cx));
                    }
                    r_el = r_el.child(c_el);
                }
                table = table.child(r_el);
            }
            table.into_any_element()
        }
        RenderBlock::Rule => div()
            .h(px(1.0))
            .w_full()
            .bg(theme.border)
            .into_any_element(),
        RenderBlock::Panel {
            panel_type,
            children,
        } => {
            let mut panel = div()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .rounded_md()
                .bg(theme.secondary)
                .border_l_2()
                .border_color(theme.info)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child(panel_type.to_uppercase()),
                );
            for child in children {
                panel = panel.child(render_block(child, cx));
            }
            panel.into_any_element()
        }
        RenderBlock::Placeholder { node_type, summary } => div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .p_2()
            .rounded_md()
            .bg(theme.secondary)
            .border_1()
            .border_color(theme.warning)
            .child(
                div()
                    .px_1()
                    .rounded_sm()
                    .bg(theme.warning)
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.background)
                    .child(format!("ADF:{node_type}")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(summary.clone()),
            )
            .into_any_element(),
    }
}

fn render_inlines(inlines: &[RenderInline], heading: bool, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let mut row = div().flex().flex_row().flex_wrap().items_center().gap_1();
    if !heading {
        row = row.text_sm();
    }

    for inline in inlines {
        match inline {
            RenderInline::Text {
                text,
                bold,
                italic,
                code,
                link,
                ..
            } => {
                let mut span = div().child(SharedString::from(text.clone()));
                if *bold {
                    span = span.font_weight(FontWeight::BOLD);
                }
                if *italic {
                    span = span.italic();
                }
                if *code {
                    span = span
                        .px_1()
                        .rounded_sm()
                        .bg(theme.secondary)
                        .font_family("monospace")
                        .text_xs();
                }
                if let Some(href) = link {
                    span = span
                        .text_color(theme.link)
                        .underline()
                        .child(format!(" ({href})"));
                }
                row = row.child(span);
            }
            RenderInline::Mention { display, .. } => {
                row = row.child(
                    div()
                        .px_1()
                        .rounded_sm()
                        .bg(theme.secondary)
                        .text_xs()
                        .text_color(theme.primary)
                        .font_weight(FontWeight::MEDIUM)
                        .child(display.clone()),
                );
            }
            RenderInline::InlineCard { label, .. } => {
                row = row.child(
                    div()
                        .px_1()
                        .rounded_sm()
                        .border_1()
                        .border_color(theme.border)
                        .text_xs()
                        .text_color(theme.link)
                        .child(label.clone()),
                );
            }
            RenderInline::Emoji { short_name } => {
                row = row.child(div().text_sm().child(short_name.clone()));
            }
            RenderInline::HardBreak => {
                row = row.child(div().w_full().h(px(2.0)));
            }
            RenderInline::UnsupportedInline { node_type } => {
                row = row.child(
                    div()
                        .px_1()
                        .rounded_sm()
                        .bg(theme.secondary)
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!("[{node_type}]")),
                );
            }
        }
    }

    row.into_any_element()
}
