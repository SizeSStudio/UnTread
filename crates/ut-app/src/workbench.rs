//! Desktop workbench view for S0 probe P1 (12 §5.1).
//!
//! Only calls `crate::ui` wrappers and `ut_client::workbench` state — never `nsh_base` directly.

use std::time::Duration;

use nsh_core::prelude::*;
use ut_client::workbench::{
    DEMO_STREAM_CHUNKS, DiffViewMode, MessageRole, ProjectRecord, ThreadMessage, ThreadRecord,
    WorkbenchState,
};

use crate::ui::{
    self,
    composer::{ComposerCallbacks, chat_composer},
    controls::{action_button, pick_directory_async, pill_badge, sidebar_row},
    diff::code_diff_view,
    dock::{PANEL_DIFF, PANEL_SIDEBAR, PANEL_THREAD, initial_workbench_layout, workspace_dock},
    markdown::streaming_markdown_view,
    probe::{attach_probe_hooks, note_first_layout, should_auto_stream},
    tray::install_tray,
};

/// Reactive workbench store handle (`Copy` so closures capture it freely).
#[derive(Clone, Copy)]
struct WorkbenchStore {
    owner: Owner,
    state: Signal<WorkbenchState>,
    stream_task: Stored<Option<Spawned<()>>>,
    streaming_active: Signal<bool>,
}

impl WorkbenchStore {
    fn new() -> Self {
        Self {
            owner: Owner::current(),
            state: signal(WorkbenchState::demo()),
            stream_task: stored(None),
            streaming_active: signal(false),
        }
    }

    fn start_demo_stream(self) {
        if let Some(old) = self.stream_task.replace(None) {
            old.cancel();
        }
        let thread_id = self.state.with_untracked(|wb| wb.active_thread_id.clone());
        let mut msg_id = None;
        self.state.update(|wb| {
            msg_id = wb.start_agent_stream(&thread_id);
        });
        let Some(message_id) = msg_id else {
            return;
        };
        self.streaming_active.set(true);

        let task = self.owner.run(|| {
            spawn(async move {
                for chunk in DEMO_STREAM_CHUNKS {
                    self.state.update(|wb| {
                        wb.append_stream_chunk(&thread_id, message_id, chunk);
                    });
                    timer(Duration::from_millis(35)).await;
                }
                self.state.update(|wb| {
                    wb.finish_agent_stream(&thread_id, message_id);
                });
                self.streaming_active.set(false);
            })
        });
        let _ = self.stream_task.replace(Some(task));
    }

    fn select_project(self, project_id: &str) {
        let id = project_id.to_owned();
        self.state.update(|wb| wb.select_project(&id));
    }

    fn select_thread(self, thread_id: &str) {
        let id = thread_id.to_owned();
        self.state.update(|wb| wb.select_thread(&id));
    }

    fn pick_active_project_directory(self) {
        let project_id = self.state.with_untracked(|wb| wb.active_project_id.clone());
        self.owner.run(|| {
            pick_directory_async("选择项目工作区目录", move |dir| {
                self.state.update(|wb| {
                    wb.set_project_directory(&project_id, dir);
                });
            });
        });
    }

    fn toggle_diff_mode(self) {
        self.state.update(WorkbenchState::toggle_diff_mode);
    }

    fn submit_composer(self) {
        self.state.update(|wb| {
            let _ = wb.submit_composer();
        });
    }
}

fn sidebar_panel(store: WorkbenchStore) -> AnyElement {
    let projects = computed(move || store.state.with(|wb| wb.projects.clone()));
    let active_threads = computed(move || {
        store.state.with(|wb| {
            wb.threads_for_active_project()
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let active_dir = computed(move || {
        store.state.with(|wb| {
            wb.active_project()
                .and_then(|p| p.directory.clone())
                .unwrap_or_else(|| "未绑定本地目录".to_owned())
        })
    });

    view()
        .flex_1()
        .bg(ui::card_bg)
        .p_3()
        .gap_3()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text("UnTread · 项目")
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::fg),
                )
                .child(pill_badge(
                    move || format!("等你 {}", store.state.with(WorkbenchState::total_waiting)),
                    true,
                )),
        )
        .child(view().gap_1().child(each(
            projects,
            |p: &ProjectRecord| p.id.clone(),
            move |proj, _| {
                let id = proj.get_untracked().id;
                let id_for_sel = id.clone();
                let id_for_press = id.clone();
                let test_id = format!("project-{id}");
                sidebar_row(
                    &test_id,
                    move || proj.with(|p| SharedString::from(p.name.clone())),
                    move || {
                        proj.with(|p| {
                            SharedString::from(format!("{} · 等你 {}", p.summary, p.waiting_items))
                        })
                    },
                    move || store.state.with(|wb| wb.active_project_id == id_for_sel),
                    move || store.select_project(&id_for_press),
                )
            },
        )))
        .child(
            view()
                .p_2()
                .gap_2()
                .rounded(ui::radius)
                .border_1()
                .border_color(ui::border_color)
                .bg(ui::surface_bg)
                .child(
                    text("工作区目录（rfd）")
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ui::muted_fg),
                )
                .child(
                    text(move || SharedString::from(active_dir.get()))
                        .test_id("project-dir-label")
                        .text_xs()
                        .number_of_lines(2)
                        .text_color(ui::fg),
                )
                .child(action_button(
                    "pick-dir-btn",
                    "选择目录…",
                    false,
                    || false,
                    move || store.pick_active_project_directory(),
                )),
        )
        .child(
            text("当前项目线程")
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ui::muted_fg),
        )
        .child(scroll().flex_1().child(view().gap_1().child(each(
            active_threads,
            |t: &ThreadRecord| t.id.clone(),
            move |thread, _| {
                let id = thread.get_untracked().id;
                let id_for_sel = id.clone();
                let id_for_press = id.clone();
                let test_id = format!("thread-{id}");
                sidebar_row(
                    &test_id,
                    move || thread.with(|t| SharedString::from(t.title.clone())),
                    move || thread.with(|t| SharedString::from(t.agent_label.clone())),
                    move || store.state.with(|wb| wb.active_thread_id == id_for_sel),
                    move || store.select_thread(&id_for_press),
                )
            },
        ))))
        .into_element()
}

fn message_card(msg: ReadSignal<ThreadMessage>) -> impl IntoElement {
    let is_user = move || msg.with(|m| m.role == MessageRole::User);
    let role_label = move || {
        if is_user() {
            "我"
        } else if msg.with(|m| m.streaming) {
            "Agent（流式输出中…）"
        } else {
            "Agent"
        }
    };
    let attachments = computed(move || msg.with(|m| m.attachments.clone()));

    view()
        .p_3()
        .gap_2()
        .rounded(ui::radius)
        .border_1()
        .border_color(ui::border_color)
        .bg(move || {
            if is_user() {
                ui::card_bg()
            } else {
                ui::surface_bg()
            }
        })
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text(role_label)
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::muted_fg),
                )
                .child(when(
                    move || msg.with(|m| m.streaming),
                    || pill_badge("Streaming", true),
                )),
        )
        .child(when(
            move || attachments.with(|a| !a.is_empty()),
            move || {
                view().flex_row().flex_wrap().gap_1().child(each(
                    attachments,
                    |a| a.id,
                    |a, _| {
                        pill_badge(
                            move || SharedString::from(a.with(|x| x.chip_label())),
                            false,
                        )
                    },
                ))
            },
        ))
        .child(streaming_markdown_view(
            move || msg.with(|m| m.markdown.clone()),
            move || msg.with(|m| m.streaming),
        ))
}

fn thread_panel(store: WorkbenchStore) -> AnyElement {
    let messages = computed(move || {
        store.state.with(|wb| {
            wb.active_thread()
                .map(|t| t.messages.clone())
                .unwrap_or_default()
        })
    });

    let callbacks = ComposerCallbacks {
        on_change: move |text: &str| {
            let owned = text.to_owned();
            store.state.update(|wb| wb.composer.set_draft(owned));
        },
        on_composition: move |composing: bool, text: &str| {
            let owned = text.to_owned();
            store
                .state
                .update(|wb| wb.composer.set_composition(composing, owned));
        },
        on_submit: move || store.submit_composer(),
        on_paste_file: move |name: String, mime: String, size_bytes: u64| {
            store.state.update(|wb| {
                wb.composer.add_attachment(name, mime, size_bytes);
            });
        },
        on_remove_attachment: move |id: u64| {
            store.state.update(|wb| wb.composer.remove_attachment(id));
        },
    };

    view()
        .flex_1()
        .min_w(px(0.0))
        .bg(ui::surface_bg)
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .px_4()
                .py_2()
                .gap_2()
                .border_b_1()
                .border_color(ui::border_color)
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap_1()
                        .child(
                            text(move || {
                                store.state.with(|wb| {
                                    wb.active_thread()
                                        .map(|t| SharedString::from(t.title.clone()))
                                        .unwrap_or_else(|| SharedString::from("未选择线程"))
                                })
                            })
                            .test_id("active-thread-title")
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .number_of_lines(1)
                            .text_color(ui::fg),
                        )
                        .child(
                            text(move || {
                                store.state.with(|wb| {
                                    wb.active_thread()
                                        .map(|t| SharedString::from(t.agent_label.clone()))
                                        .unwrap_or_default()
                                })
                            })
                            .text_xs()
                            .text_color(ui::muted_fg),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .gap_2()
                        .child(action_button(
                            "demo-stream-btn",
                            move || {
                                if store.streaming_active.get() {
                                    "流式输出中…"
                                } else {
                                    "模拟流式回复"
                                }
                            },
                            false,
                            move || store.streaming_active.get(),
                            move || store.start_demo_stream(),
                        ))
                        .child(action_button(
                            "toggle-diff-btn",
                            move || match store.state.with(|wb| wb.diff_mode) {
                                DiffViewMode::Split => "切到 Unified Diff",
                                DiffViewMode::Unified => "切到 Split Diff",
                            },
                            false,
                            || false,
                            move || store.toggle_diff_mode(),
                        )),
                ),
        )
        .child(scroll().flex_1().child(view().p_4().gap_3().child(each(
            messages,
            |m: &ThreadMessage| m.id,
            |msg, _| message_card(msg),
        ))))
        .child(chat_composer(
            move || store.state.with(|wb| wb.composer.draft.clone()),
            move || store.state.with(|wb| wb.composer.composing),
            move || store.state.with(|wb| wb.composer.can_submit()),
            move || store.state.with(|wb| wb.composer.attachments.clone()),
            callbacks,
        ))
        .into_element()
}

fn diff_panel(store: WorkbenchStore) -> AnyElement {
    view()
        .flex_1()
        .min_w(px(0.0))
        .p_3()
        .gap_2()
        .bg(ui::surface_bg)
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text(move || {
                        store.state.with(|wb| {
                            wb.active_thread()
                                .map(|t| SharedString::from(t.diff.file_path.clone()))
                                .unwrap_or_default()
                        })
                    })
                    .test_id("diff-file-path")
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ui::fg),
                )
                .child(pill_badge(
                    move || match store.state.with(|wb| wb.diff_mode) {
                        DiffViewMode::Split => "Split",
                        DiffViewMode::Unified => "Unified",
                    },
                    false,
                )),
        )
        .child(code_diff_view(
            move || {
                store.state.with(|wb| {
                    wb.active_thread()
                        .map(|t| SharedString::from(t.diff.old_text.clone()))
                        .unwrap_or_default()
                })
            },
            move || {
                store.state.with(|wb| {
                    wb.active_thread()
                        .map(|t| SharedString::from(t.diff.new_text.clone()))
                        .unwrap_or_default()
                })
            },
            move || {
                store.state.with(|wb| {
                    wb.active_thread()
                        .map(|t| SharedString::from(t.diff.language.clone()))
                })
            },
            move || store.state.with(|wb| wb.diff_mode),
        ))
        .into_element()
}

/// Root workbench view mounted inside the desktop window.
pub(crate) fn workbench() -> impl IntoElement {
    let store = WorkbenchStore::new();
    let dock_layout = signal(initial_workbench_layout());

    install_tray(move || store.state.with(WorkbenchState::total_waiting));
    attach_probe_hooks();
    if should_auto_stream() {
        set_timeout(Duration::from_millis(80), move || store.start_demo_stream());
    }

    view()
        .flex_1()
        .bg(ui::surface_bg)
        .text_color(ui::fg)
        .on_layout(|_: &Bounds<Points>| note_first_layout())
        .child(workspace_dock(
            dock_layout,
            move |panel_id| match panel_id {
                PANEL_SIDEBAR => sidebar_panel(store),
                PANEL_THREAD => thread_panel(store),
                PANEL_DIFF => diff_panel(store),
                _ => view().flex_1().into_element(),
            },
        ))
}
