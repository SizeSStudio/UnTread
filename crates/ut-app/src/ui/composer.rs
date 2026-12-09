//! Multiline chat composer wrapped over `nsh_base::input` (never `RichEditor`, 12 §5.3).
//!
//! Handles Enter-to-submit (Shift+Enter inserts newline), CJK IME `composing` protection,
//! and `⌘V` pasted screenshot/file capture via `on_paste`.

use nsh_base::{input, theme};
use nsh_core::{
    element::{Composition, PasteBehavior, PasteEvent, SubmitBehavior},
    prelude::*,
};
use ut_client::workbench::AttachmentMeta;

use super::controls::{action_button, pill_badge};

/// Callbacks wired by the workbench into [`chat_composer`].
#[derive(Clone, Copy)]
pub struct ComposerCallbacks<FChange, FCompose, FSubmit, FPaste, FRemove> {
    pub on_change: FChange,
    pub on_composition: FCompose,
    pub on_submit: FSubmit,
    pub on_paste_file: FPaste,
    pub on_remove_attachment: FRemove,
}

/// Multiline composer bar with attachment chips, IME indicator, and submit button.
pub fn chat_composer<FChange, FCompose, FSubmit, FPaste, FRemove>(
    draft: impl Fn() -> String + Copy + 'static,
    composing: impl Fn() -> bool + Copy + 'static,
    input_disabled: impl Fn() -> bool + Copy + 'static,
    can_submit: impl Fn() -> bool + Copy + 'static,
    attachments: impl Fn() -> Vec<AttachmentMeta> + Copy + 'static,
    cb: ComposerCallbacks<FChange, FCompose, FSubmit, FPaste, FRemove>,
) -> impl IntoElement
where
    FChange: Fn(&str) + Copy + 'static,
    FCompose: Fn(bool, &str) + Copy + 'static,
    FSubmit: Fn() + Copy + 'static,
    FPaste: Fn(String, String, u64, Vec<u8>) + Copy + 'static,
    FRemove: Fn(u64) + Copy + 'static,
{
    let input_height = signal(44.0_f32);
    let attachments_memo = computed(attachments);

    view()
        .gap_2()
        .p_3()
        .border_t_1()
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .child(when(
            move || attachments_memo.with(|list| !list.is_empty()),
            move || {
                view().flex_row().flex_wrap().gap_2().child(each(
                    attachments_memo,
                    |att: &AttachmentMeta| att.id,
                    move |att, _idx| {
                        let id = att.get_untracked().id;
                        view()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(move || theme().border)
                            .bg(move || theme().muted)
                            .child(
                                text(move || att.with(AttachmentMeta::chip_label))
                                    .text_xs()
                                    .text_color(move || theme().foreground),
                            )
                            .child(
                                text("×")
                                    .text_xs()
                                    .px_1()
                                    .role(AccessibilityRole::Button)
                                    .label("移除附件")
                                    .on_press(move || (cb.on_remove_attachment)(id)),
                            )
                    },
                ))
            },
        ))
        .child(
            view()
                .flex_row()
                .items_end()
                .gap_2()
                .child(
                    input()
                        .test_id("composer-input")
                        .disabled(input_disabled)
                        .multiline(true)
                        .submit_behavior(SubmitBehavior::Submit)
                        .paste_behavior(PasteBehavior::Insert)
                        .value(draft)
                        .placeholder("发消息（Enter 发送 · Shift+Enter 换行 · ⌘V 粘贴截图）")
                        .placeholder_color(|| color(theme().muted_foreground))
                        .caret_color(|| color(theme().primary))
                        .on_change(move |val: &str| (cb.on_change)(val))
                        .on_composition_change(move |comp: &Composition| {
                            (cb.on_composition)(comp.composing, &comp.text);
                        })
                        .on_submit(move |_: &str| {
                            // Double guard: AppKit checks `hasMarkedText()`, and we also refuse
                            // to submit while `composing` is true.
                            if !composing() {
                                (cb.on_submit)();
                            }
                        })
                        .on_paste(move |event: &PasteEvent| {
                            for file in &event.files {
                                let name = if file.name.is_empty() {
                                    "screenshot.png".to_owned()
                                } else {
                                    file.name.clone()
                                };
                                let mime = if file.mime.is_empty() {
                                    "image/png".to_owned()
                                } else {
                                    file.mime.clone()
                                };
                                (cb.on_paste_file)(name, mime, file.len, file.data.clone());
                            }
                            for uri in &event.uris {
                                let name = uri
                                    .rsplit('/')
                                    .next()
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or("pasted-file")
                                    .to_owned();
                                (cb.on_paste_file)(
                                    name,
                                    "application/octet-stream".to_owned(),
                                    0,
                                    Vec::new(),
                                );
                            }
                        })
                        .on_content_size_change(move |size: &Size<Points>| {
                            input_height.set(size.height.0.clamp(38.0, 120.0));
                        })
                        .flex_1()
                        .min_w(px(0.0))
                        .h(move || px(input_height.get() + 12.0))
                        .px_3()
                        .py_2()
                        .text_base()
                        .line_height(px(23.0))
                        .rounded(move || theme().radius)
                        .border_1()
                        .border_color(move || theme().input)
                        .bg(move || theme().background)
                        .text_color(move || theme().foreground)
                        .focus(|s| s.border_color(move || theme().ring)),
                )
                .child(action_button(
                    "composer-send",
                    "发送",
                    true,
                    move || !can_submit(),
                    cb.on_submit,
                )),
        )
        .child(when(composing, || {
            view()
                .flex_row()
                .justify_end()
                .child(pill_badge("IME 组合中", true))
        }))
}
