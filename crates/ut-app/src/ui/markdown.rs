//! Streaming Chinese Markdown renderer wrapped over `nsh_base::text_view` (12 §5.3).
//!
//! Splits completed top-level Markdown blocks from the active tail so completed blocks stay
//! untouched while only the trailing block is healed (`ut_client::markdown_stream`) and re-parsed.

use nsh_base::{MarkdownOptions, TextViewPart, TextViewParts, text_view, theme};
use nsh_core::{element::StyleRefinement, prelude::*};
use ut_client::markdown_stream::{heal_streaming_markdown, split_stable_and_tail};

fn chat_parts() -> TextViewParts {
    use TextViewPart as P;
    let heading = |size: f32, line: f32| {
        move |s: StyleRefinement| {
            s.text_size(px(size))
                .line_height(px(line))
                .font_weight(FontWeight::SEMIBOLD)
        }
    };
    TextViewParts::new()
        .part(P::Heading1, heading(19.0, 26.0))
        .part(P::Heading2, heading(16.0, 22.0))
        .part(P::Heading3, heading(15.0, 21.0))
        .part(P::Code, |s| {
            s.bg(move || theme().muted)
                .px_1()
                .rounded_sm()
                .text_color(move || theme().foreground)
        })
        .part(P::CodeBlock, |s| {
            s.bg(move || theme().muted)
                .border_1()
                .border_color(move || theme().border)
                .rounded_md()
                .p_3()
        })
}

fn single_text_view(
    markdown: impl Fn() -> Option<SharedString> + 'static,
    streaming: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    text_view()
        .markdown(markdown)
        .options(move || MarkdownOptions {
            streaming: streaming(),
            ..MarkdownOptions::default()
        })
        .selectable(true)
        .code_block_scrollbar(false)
        .gap_2()
        .text_size(px(14.0))
        .line_height(px(21.0))
        .text_color(move || theme().foreground)
}

/// Renders a completed or actively streaming Chinese Markdown message.
///
/// While streaming, `split_stable_and_tail` freezes completed prefix blocks in one `TextView`
/// and runs `heal_streaming_markdown` only on the trailing active block in a second `TextView`,
/// preventing full-message re-parse flicker.
pub fn streaming_markdown_view(
    raw_md: impl Fn() -> String + Copy + 'static,
    streaming: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    provide_context(chat_parts());

    let stable_prefix = computed(move || {
        let raw = raw_md();
        if !streaming() {
            return SharedString::from(heal_streaming_markdown(&raw));
        }
        let (stable, _) = split_stable_and_tail(&raw);
        if stable.is_empty() {
            SharedString::default()
        } else {
            SharedString::from(heal_streaming_markdown(stable))
        }
    });

    let active_tail = computed(move || {
        if !streaming() {
            return SharedString::default();
        }
        let raw = raw_md();
        let (_, tail) = split_stable_and_tail(&raw);
        if tail.is_empty() {
            SharedString::default()
        } else {
            SharedString::from(heal_streaming_markdown(tail))
        }
    });

    view()
        .gap_2()
        .child(when(
            move || !stable_prefix.with(|s| s.is_empty()),
            move || single_text_view(move || Some(stable_prefix.get()), || false),
        ))
        .child(when(
            move || !active_tail.with(|s| s.is_empty()),
            move || single_text_view(move || Some(active_tail.get()), streaming),
        ))
}
