//! Floating glass composer (Direction A v8 `renderFloatingComposer`) over `nsh_base::input`
//! (never `RichEditor`, 12 §5.3): an auto-growing multiline field above a bottom bar whose left and
//! right slots the caller fills (attach, agent picker, thread actions / stop, send).
//!
//! The send key follows `UserPreferences.send_shortcut`: Enter sends (Shift+Enter inserts a
//! newline), or ⌘Enter / Ctrl+Enter sends and Enter inserts a newline. Either way CJK IME
//! `composing` blocks submit, and `⌘V` pasted screenshots / files arrive through `on_paste`.

use nsh_base::{input, theme};
use std::cell::RefCell;
use std::rc::Rc;

use nsh_core::{
    element::{Composition, PasteBehavior, PasteEvent, SubmitBehavior},
    platform::Os,
    prelude::*,
};
use ut_client::preferences::SendShortcut;
use ut_client::workbench::AttachmentMeta;

use super::controls::pill_badge;
use super::icons::{Icon, icon};
use super::tokens;

/// Callbacks wired by the workbench into [`chat_composer`].
#[derive(Clone, Copy)]
pub struct ComposerCallbacks<FChange, FCompose, FSubmit, FPaste, FRemove> {
    pub on_change: FChange,
    pub on_composition: FCompose,
    pub on_submit: FSubmit,
    pub on_paste_file: FPaste,
    pub on_remove_attachment: FRemove,
}

/// The focused composer field's submit (`⌘Enter` / `Ctrl+Enter`): one window-level binding
/// ([`submit_focused_field`]) reaches whichever field has the focus, so two mounted composers never
/// shadow each other's chord the way per-field bindings would (the newest binding wins).
struct FocusedSubmit {
    token: u64,
    submit: Rc<dyn Fn()>,
}

thread_local! {
    static FOCUSED_SUBMIT: RefCell<Option<FocusedSubmit>> = const { RefCell::new(None) };
    static NEXT_FIELD_TOKEN: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
}

/// Runs the focused composer field's submit; `false` when no composer field has the focus.
pub fn submit_focused_field() -> bool {
    let submit = FOCUSED_SUBMIT.with(|slot| slot.borrow().as_ref().map(|f| f.submit.clone()));
    match submit {
        Some(f) => {
            f();
            true
        }
        None => false,
    }
}

/// Minimum single-line text height for the multiline composer field.
const MIN_INPUT_HEIGHT: f32 = 22.0;
/// Lines the field grows to before it scrolls (desktop vs mobile).
const MAX_INPUT_HEIGHT_DESKTOP: f32 = 168.0;
const MAX_INPUT_HEIGHT_MOBILE: f32 = 104.0;

/// Borderless auto-growing multiline field shared by the thread and dossier composers.
#[allow(clippy::too_many_arguments)]
pub fn multiline_field<V, P, D, FChange, FCompose, FSubmit, FPaste>(
    test_id: &str,
    placeholder: P,
    value: V,
    disabled: D,
    input_ref: ElementRef,
    on_change: FChange,
    on_composition: FCompose,
    on_submit: FSubmit,
    on_paste: FPaste,
) -> impl IntoElement + use<V, P, D, FChange, FCompose, FSubmit, FPaste>
where
    V: Fn() -> String + 'static,
    P: Fn() -> String + 'static,
    D: Fn() -> bool + 'static,
    FChange: Fn(&str) + 'static,
    FCompose: Fn(bool, &str) + 'static,
    FSubmit: Fn() + 'static,
    FPaste: Fn(&PasteEvent) + 'static,
{
    let is_mobile = cfg!(target_os = "android") || os() == Os::Android;
    let max_h = if is_mobile {
        MAX_INPUT_HEIGHT_MOBILE
    } else {
        MAX_INPUT_HEIGHT_DESKTOP
    };
    let pad_v = if is_mobile { 4.0 } else { 6.0 };
    let height = signal(MIN_INPUT_HEIGHT);
    // Our own guard too: `on_submit` can land before the IME's `composing=false`.
    let composing = signal(false);
    let value = std::rc::Rc::new(value);
    let value_for_input = value.clone();
    let is_empty = computed(move || value().is_empty());
    let disabled = Rc::new(disabled);
    let disabled_for_input = disabled.clone();
    let disabled_for_chord = disabled.clone();
    let on_submit = Rc::new(on_submit);
    let on_submit_chord = on_submit.clone();
    // The device preference, when the app shell provides its store (tests mounting the bare
    // composer keep Enter-to-send).
    let store = use_context::<crate::store::AppStore>();
    let cmd_enter = computed(move || {
        store.is_some_and(|s| {
            s.read(|app| {
                app.preferences.send_shortcut == SendShortcut::CmdEnter
                    && app.assist_submit_label().is_none()
            })
        })
    });
    let token = NEXT_FIELD_TOKEN.with(|n| {
        let t = n.get();
        n.set(t.wrapping_add(1));
        t
    });
    let release_focus = move || {
        FOCUSED_SUBMIT.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.as_ref().is_some_and(|f| f.token == token) {
                *slot = None;
                if let Some(s) = store {
                    s.composer_focused.set(false);
                }
            }
        });
    };
    cleanup(release_focus);

    input()
        .test_id(test_id)
        .element_ref(&input_ref)
        .disabled(move || disabled_for_input())
        .multiline(true)
        .submit_behavior(move || {
            if cmd_enter.get() {
                SubmitBehavior::Newline
            } else {
                SubmitBehavior::Submit
            }
        })
        .on_focus(move || {
            let submit = on_submit_chord.clone();
            let is_disabled = disabled_for_chord.clone();
            let submit: Rc<dyn Fn()> = Rc::new(move || {
                if !composing.get_untracked() && !is_disabled() {
                    submit();
                }
            });
            FOCUSED_SUBMIT.with(|slot| *slot.borrow_mut() = Some(FocusedSubmit { token, submit }));
            if let Some(s) = store {
                s.composer_focused.set(true);
            }
        })
        .on_blur(release_focus)
        .paste_behavior(PasteBehavior::Insert)
        .value(move || value_for_input())
        .placeholder(placeholder)
        .placeholder_color(|| color(theme().muted_foreground))
        .caret_color(|| color(theme().primary))
        .on_change(move |val: &str| {
            if val.is_empty() {
                height.set(MIN_INPUT_HEIGHT);
            }
            on_change(val);
        })
        .on_composition_change(move |comp: &Composition| {
            composing.set(comp.composing);
            on_composition(comp.composing, &comp.text);
        })
        .on_submit(move |_: &str| {
            if !composing.get_untracked() {
                on_submit();
            }
        })
        .on_paste(move |event: &PasteEvent| on_paste(event))
        .on_content_size_change(move |size: &Size<Points>| {
            height.set(size.height.0.clamp(MIN_INPUT_HEIGHT, max_h));
        })
        .w_full()
        .min_w(px(0.0))
        .h(move || {
            let h = if is_empty.get() {
                MIN_INPUT_HEIGHT
            } else {
                height.get().clamp(MIN_INPUT_HEIGHT, max_h)
            };
            px(h + pad_v)
        })
        .px_0p5()
        .style_when(is_mobile, |s| s.py_0p5())
        .style_when(!is_mobile, |s| s.py_1())
        .text_sm()
        .line_height(px(MIN_INPUT_HEIGHT))
        // Borderless inside the frosted glass capsule: transparent so the capsule's blur shows cleanly.
        .bg(rgba(0x0000_0000))
        .text_color(move || theme().foreground)
}

/// The frosted glass capsule both composers share: optional chips row, the field, the bottom bar.
pub fn glass_capsule(
    test_id: &str,
    chips: impl IntoElement,
    field: impl IntoElement,
    left_bar: impl IntoElement,
    right_bar: impl IntoElement,
) -> impl IntoElement {
    let is_mobile = tokens::is_touch();
    tokens::apply_glass_surface(
        view()
            .test_id(test_id)
            .w_full()
            .max_w(px(800.0))
            .gap_1()
            .style_when(is_mobile, |s| s.px_3().pt_2().pb_1p5())
            .style_when(!is_mobile, |s| s.px_3p5().pt_2().pb_1p5()),
        || theme().card,
        tokens::CORNER_COMPOSER,
    )
    .child(chips)
    .child(field)
    .child(
        view()
            .test_id(&format!("{test_id}-bar"))
            .flex_row()
            .items_center()
            .justify_between()
            .gap_1p5()
            .min_h(px(if is_mobile { 32.0 } else { 28.0 }))
            .child(
                view()
                    .flex_row()
                    .flex_1()
                    .items_center()
                    .gap_1()
                    .min_w(px(0.0))
                    .child(left_bar),
            )
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .flex_shrink_0()
                    .child(right_bar),
            ),
    )
}

/// A clipboard URI is not permission to read a path. Only attach complete byte payloads.
fn forward_paste(
    event: &PasteEvent,
    on_paste_file: impl Fn(String, String, u64, Vec<u8>),
) -> usize {
    let mut skipped = event.uris.len() + event.too_large.len();
    for file in &event.files {
        let size = file.data.len() as u64;
        if size == 0 || (file.len != 0 && file.len != size) {
            skipped += 1;
            continue;
        }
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
        on_paste_file(name, mime, size, file.data.clone());
    }
    skipped
}

/// Thread composer: attachment chips (plus the caller's `extra_chips`, e.g. `@` mentions), the
/// auto-growing field, and the caller's bottom bar; `above` (popovers) sits right over the capsule.
#[allow(clippy::too_many_arguments)]
pub fn chat_composer<FChange, FCompose, FSubmit, FPaste, FRemove>(
    above: impl IntoElement,
    extra_chips: impl IntoElement,
    draft: impl Fn() -> String + Copy + 'static,
    composing: impl Fn() -> bool + Copy + 'static,
    input_disabled: impl Fn() -> bool + Copy + 'static,
    attachments: impl Fn() -> Vec<AttachmentMeta> + Copy + 'static,
    placeholder: impl Fn() -> String + 'static,
    input_ref: ElementRef,
    left_bar: impl IntoElement,
    right_bar: impl IntoElement,
    cb: ComposerCallbacks<FChange, FCompose, FSubmit, FPaste, FRemove>,
) -> impl IntoElement
where
    FChange: Fn(&str) + Copy + 'static,
    FCompose: Fn(bool, &str) + Copy + 'static,
    FSubmit: Fn() + Copy + 'static,
    FPaste: Fn(String, String, u64, Vec<u8>) + Copy + 'static,
    FRemove: Fn(u64) + Copy + 'static,
{
    let store = use_context::<crate::store::AppStore>();
    let attachments_memo = computed(attachments);

    let chips = view()
        .child(extra_chips)
        .child(when(
            move || attachments_memo.with(|list| !list.is_empty()),
            move || {
                view().flex_row().flex_wrap().gap_1p5().pb_1().child(each(
                    attachments_memo,
                    |att: &AttachmentMeta| att.id,
                    move |att, _idx| {
                        let id = att.get_untracked().id;
                        view()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .pl_2()
                            .pr_1()
                            .py_0p5()
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(move || theme().border)
                            .bg(move || theme().muted)
                            .child(
                                text(move || att.with(AttachmentMeta::chip_label))
                                    .test_id(&format!("composer-attachment-chip-{id}"))
                                    .text_xs()
                                    .text_color(move || theme().foreground),
                            )
                            .child(
                                view()
                                    .test_id(&format!("composer-attachment-remove-{id}"))
                                    .p_0p5()
                                    .role(AccessibilityRole::Button)
                                    .label("移除附件")
                                    .on_press(move || (cb.on_remove_attachment)(id))
                                    .child(icon(Icon::Close, 12.0, move || {
                                        theme().muted_foreground
                                    })),
                            )
                    },
                ))
            },
        ))
        .child(when(composing, || {
            view()
                .flex_row()
                .justify_end()
                .child(pill_badge("IME 组合中", true))
        }));

    let field = multiline_field(
        "composer-input",
        placeholder,
        draft,
        input_disabled,
        input_ref,
        move |val: &str| (cb.on_change)(val),
        move |c: bool, t: &str| (cb.on_composition)(c, t),
        move || {
            // AppKit also checks `hasMarkedText()`; the shared state is the second guard.
            if !composing() {
                (cb.on_submit)();
            }
        },
        move |event: &PasteEvent| {
            if input_disabled() {
                return;
            }
            let skipped = forward_paste(event, cb.on_paste_file);
            if skipped > 0
                && let Some(store) = store
            {
                store.mutate(|app| {
                    app.notice = Some(format!(
                        "剪贴板中有 {skipped} 项缺少完整文件内容，未添加。请用「添加文件」选择附件。"
                    ));
                });
            }
        },
    );

    let is_mobile = tokens::is_touch();
    view()
        .w_full()
        .items_center()
        .style_when(is_mobile, |s| s.px_3().pt_1().gap_1())
        .style_when(!is_mobile, |s| s.px_5().pt_1p5().pb_3().gap_1p5())
        .when(is_mobile, |v| {
            // Hug the soft keyboard tightly when open, else leave comfortable breathing room.
            v.pb(move || {
                if keyboard_height().0 > 0.0 {
                    px(6.0)
                } else {
                    px(10.0)
                }
            })
        })
        .child(above)
        .child(glass_capsule(
            "composer-capsule",
            chips,
            field,
            left_bar,
            right_bar,
        ))
}

#[cfg(test)]
mod paste_tests {
    use super::*;
    use nsh_core::PastedFile;

    #[test]
    fn only_complete_clipboard_files_become_attachments() {
        let mut event = PasteEvent::default();
        event.uris.push("file:///example/notes.txt".into());
        let mut missing = PastedFile::new("empty.png", "image/png", vec![]);
        missing.len = 42;
        event.too_large.push(missing.clone());
        event.files.push(missing);
        event
            .files
            .push(PastedFile::new("ok.png", "image/png", vec![1, 2]));
        let files = RefCell::new(Vec::new());
        let skipped = forward_paste(&event, |name, _, size, bytes| {
            files.borrow_mut().push((name, size, bytes));
        });
        assert_eq!(skipped, 3);
        assert_eq!(
            files.into_inner(),
            vec![("ok.png".to_owned(), 2, vec![1, 2])]
        );
    }
}
