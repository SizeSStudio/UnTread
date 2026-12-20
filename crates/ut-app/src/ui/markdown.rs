//! Streaming Chinese Markdown renderer wrapped over `nsh_base::text_view` (12 §5.3).
//!
//! Splits completed top-level Markdown blocks from the active tail so completed blocks stay
//! untouched while only the trailing block is healed (`ut_client::markdown_stream`) and re-parsed.

use nsh_base::{
    MarkdownOptions, TextViewLinkPressEvent, TextViewPart, TextViewParts, text_view, theme,
};
use nsh_core::{element::StyleRefinement, prelude::*};
use ut_client::markdown_stream::{
    MdSegment, heal_streaming_markdown, split_fenced_code, split_stable_and_tail,
};

use super::controls::quiet_button;
use crate::store::AppStore;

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
        .part(P::Heading1, heading(22.0, 30.0))
        .part(P::Heading2, heading(18.0, 26.0))
        .part(P::Heading3, heading(16.0, 23.0))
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
    base_file: Option<impl Fn() -> Option<String> + Copy + 'static>,
) -> impl IntoElement {
    let store = use_context::<AppStore>();
    text_view()
        .markdown(markdown)
        .options(move || MarkdownOptions {
            streaming: streaming(),
            ..MarkdownOptions::default()
        })
        .selectable(true)
        .code_block_scrollbar(false)
        .on_link_press(move |event: &TextViewLinkPressEvent| {
            if let Some(store) = store {
                let base = base_file.and_then(|f| f());
                store.open_markdown_link(event.url.to_string(), base);
            }
        })
        .gap_2()
        .text_size(px(15.5))
        .line_height(px(24.0))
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
    streaming_markdown_view_with_base(raw_md, streaming, || None)
}

/// Like [`streaming_markdown_view`], resolving relative Markdown links against `base_file` (used
/// when previewing a local `.md` document in `活页 · 产物与文件`).
pub fn streaming_markdown_view_with_base(
    raw_md: impl Fn() -> String + Copy + 'static,
    streaming: impl Fn() -> bool + Copy + 'static,
    base_file: impl Fn() -> Option<String> + Copy + 'static,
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
            move || single_text_view(move || Some(stable_prefix.get()), || false, Some(base_file)),
        ))
        .child(when(
            move || !active_tail.with(|s| s.is_empty()),
            move || single_text_view(move || Some(active_tail.get()), streaming, Some(base_file)),
        ))
}

fn segment_key(i: usize, seg: &MdSegment) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    seg.hash(&mut h);
    format!("{i}:{:x}", h.finish())
}

/// One fenced block: a quiet strip with its language and `复制`, then the block as written.
fn code_block(
    test_key: &str,
    i: usize,
    lang: String,
    code: String,
    block: String,
    on_copy: impl Fn(String) + Copy + 'static,
) -> impl IntoElement {
    let label = if lang.is_empty() {
        "代码".to_owned()
    } else {
        lang
    };
    let block = SharedString::from(block);
    view()
        .test_id(&format!("code-block-{test_key}-{i}"))
        .gap_0p5()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .px_2()
                .h(px(26.0))
                .rounded(px(6.0))
                .bg(move || theme().muted)
                .child(
                    text(label)
                        .text_xs()
                        .font_family("ui-monospace")
                        .text_color(move || theme().muted_foreground),
                )
                .child(quiet_button(
                    &format!("code-copy-{test_key}-{i}"),
                    "复制",
                    || false,
                    || false,
                    move || on_copy(code.clone()),
                )),
        )
        .child(single_text_view(
            move || Some(block.clone()),
            || false,
            None::<fn() -> Option<String>>,
        ))
}

/// [`streaming_markdown_view`] whose settled fenced code blocks get a language strip with a
/// one-click `复制` (`code-copy-<key>-<n>`); the still-streaming tail renders as before.
pub fn markdown_with_code_copy(
    test_key: String,
    raw_md: impl Fn() -> String + Copy + 'static,
    streaming: impl Fn() -> bool + Copy + 'static,
    on_copy: impl Fn(String) + Copy + 'static,
) -> impl IntoElement {
    provide_context(chat_parts());

    let segments = computed(move || {
        let raw = raw_md();
        let settled = if streaming() {
            split_stable_and_tail(&raw).0.to_owned()
        } else {
            raw
        };
        split_fenced_code(&heal_streaming_markdown(&settled))
            .into_iter()
            .enumerate()
            .collect::<Vec<_>>()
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
        .child(each(
            segments,
            |(i, seg): &(usize, MdSegment)| segment_key(*i, seg),
            move |pair, _| {
                let (i, seg) = pair.get_untracked();
                match seg {
                    MdSegment::Prose(md) => {
                        let md = SharedString::from(md);
                        single_text_view(
                            move || Some(md.clone()),
                            || false,
                            None::<fn() -> Option<String>>,
                        )
                        .into_element()
                    }
                    MdSegment::Code { lang, code, block } => {
                        code_block(&test_key, i, lang, code, block, on_copy).into_element()
                    }
                }
            },
        ))
        .child(when(
            move || !active_tail.with(|s| s.is_empty()),
            move || {
                single_text_view(
                    move || Some(active_tail.get()),
                    streaming,
                    None::<fn() -> Option<String>>,
                )
            },
        ))
}
