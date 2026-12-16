//! `产物与文件`, the `活页`'s default tab: what the thread produced or mentioned, the project's local
//! directory (breadcrumb, `↑ 上一级`, name filter), and a preview of the picked file (HTML in the
//! native `<WebView>` at fit / 1280 / 390 px, Markdown rendered, images drawn, code and text in
//! monospace). Reads and limits live in `ut_client::app_state::artifacts`.

use nsh_base::button;
use nsh_core::{ResizeMode, element::ImageSrc, prelude::*};
use ut_client::app_state::{
    DesktopAppState, FileEntry, FileKind, FilePreview, HtmlViewport, PreviewBody,
};

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{
        action_button, chip_button, empty_state, icon_button, pill_badge, quiet_button,
        quiet_button_with_tooltip, section_label, text_field,
    },
    icons::{Icon, icon},
    markdown::streaming_markdown_view_with_base,
    webview::html_artifact_webview_for_path,
};

fn human_size(bytes: u64) -> String {
    match bytes {
        b if b < 1024 => format!("{b} B"),
        b if b < 1024 * 1024 => format!("{:.1} KB", b as f64 / 1024.0),
        b => format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)),
    }
}

/// One file or directory row: icon, name, type badge, size. Rows are keyed by position and path,
/// so a row's test id (`…-<n>`) always names its place in the list as shown.
fn entry_row(test_id: String, entry: FileEntry, on_press: impl Fn() + 'static) -> impl IntoElement {
    let is_dir = entry.is_dir;
    let meta = if is_dir {
        "目录".to_owned()
    } else {
        entry.size.map(human_size).unwrap_or_default()
    };
    button()
        .test_id(&test_id)
        .on_press(on_press)
        .w(relative(1.0))
        .flex_row()
        .items_center()
        .gap_2()
        .px_2()
        .py_1p5()
        .rounded(ui::radius)
        .hover(|s| s.bg(ui::accent_bg))
        .active(|s| s.opacity(0.8))
        .child(icon(
            if is_dir { Icon::Folder } else { Icon::Panel },
            13.0,
            ui::muted_fg,
        ))
        .child(
            text(entry.name.clone())
                .flex_1()
                .min_w(px(0.0))
                .number_of_lines(1)
                .text_sm()
                .text_color(ui::fg),
        )
        .child(when(
            move || !is_dir,
            move || pill_badge(entry.kind.badge(), false),
        ))
        .child(text(meta).text_xs().text_color(ui::muted_fg))
}

/// `@` on a file row: the file becomes a chip in the visible composer.
fn mention_button(test_id: String, store: AppStore, path: String) -> impl IntoElement {
    quiet_button_with_tooltip(
        &test_id,
        "@",
        "引用到输入框",
        || false,
        move || store.read(|app| app.is_unpaired()),
        move || store.mention_file(path.clone()),
    )
}

/// The list side: thread artifacts, then the directory browser.
fn files_list(store: AppStore) -> impl IntoElement {
    let artifacts = computed(move || {
        store.read(|app| {
            app.lane_artifacts()
                .into_iter()
                .enumerate()
                .collect::<Vec<_>>()
        })
    });
    let roots = computed(move || store.read(|app| app.artifact_roots()));
    let remote = computed(move || store.read(|app| app.remote_artifact_dirs()));
    let entries = computed(move || {
        store.read(|app| {
            app.visible_file_entries()
                .into_iter()
                .enumerate()
                .collect::<Vec<_>>()
        })
    });
    let crumbs = computed(move || store.read(|app| app.file_breadcrumbs()));
    let has_root = computed(move || store.read(|app| app.artifact_browser.root.is_some()));
    let changed = computed(move || store.read(|app| app.active_lane_changed_files()));
    let at_root =
        computed(move || store.read(|app| app.artifact_browser.root == app.artifact_browser.dir));
    let show_code = computed(move || store.read(|app| app.artifact_browser.show_code_files));
    let hidden_lane_code = computed(move || store.read(DesktopAppState::hidden_lane_code_count));
    let hidden_dir_code = computed(move || store.read(DesktopAppState::hidden_dir_code_count));
    let hidden_code_total = computed(move || hidden_lane_code.get() + hidden_dir_code.get());

    scroll().flex_1().child(
        view()
            .p_4()
            .gap_3()
            // A thread that changed files points at its Diff.
            .child(when(
                move || changed.get() > 0,
                move || {
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .rounded(ui::radius)
                        .bg(ui::muted_bg)
                        .child(
                            text(move || {
                                SharedString::from(format!("本线程改了 {} 个文件", changed.get()))
                            })
                            .text_xs()
                            .text_color(ui::muted_fg),
                        )
                        .child(quiet_button(
                            "files-open-diff-btn",
                            "查看 Diff",
                            || false,
                            || false,
                            move || store.open_diff_inspector(None),
                        ))
                },
            ))
            // Code-file filter indicator & toggle (only shown when code files exist or toggle is on).
            .child(when(
                move || hidden_code_total.get() > 0 || show_code.get(),
                move || {
                    view()
                        .test_id("files-code-filter-bar")
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2p5()
                        .py_1p5()
                        .rounded(ui::radius)
                        .bg(ui::muted_bg)
                        .child(
                            text(move || {
                                SharedString::from(if show_code.get() {
                                    "已显示代码类文件".to_owned()
                                } else {
                                    format!("已过滤 {} 个代码类文件", hidden_code_total.get())
                                })
                            })
                            .text_xs()
                            .text_color(ui::muted_fg),
                        )
                        .child(quiet_button(
                            "files-toggle-code-btn",
                            move || {
                                SharedString::from(if show_code.get() {
                                    "隐藏代码"
                                } else {
                                    "显示代码"
                                })
                            },
                            move || show_code.get(),
                            || false,
                            move || store.toggle_show_code_files(),
                        ))
                },
            ))
            // 1. This thread's artifacts and mentioned files.
            .child(when(
                move || artifacts.with(|a| !a.is_empty()),
                move || {
                    view()
                        .test_id("files-lane-artifacts")
                        .gap_1()
                        .child(section_label("本线程产物与提及文件"))
                        .child(each(
                            artifacts,
                            |(i, e): &(usize, FileEntry)| format!("{i}:{}", e.path),
                            move |pair, _| {
                                let (i, entry) = pair.get_untracked();
                                let path = entry.path.clone();
                                let entry_path = entry.path.clone();
                                let open = path.clone();
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap_1()
                                    .child(view().flex_1().min_w(px(0.0)).child(entry_row(
                                        format!("files-artifact-{i}"),
                                        entry,
                                        move || store.open_file_preview(open.clone()),
                                    )))
                                    .child(mention_button(
                                        format!("file-mention-artifact-{i}"),
                                        store,
                                        entry_path.clone(),
                                    ))
                                    .child(icon_button(
                                        &format!("files-artifact-dir-{i}"),
                                        Icon::Folder,
                                        "浏览所在目录",
                                        || false,
                                        || false,
                                        move || store.browse_containing_dir(path.clone()),
                                    ))
                            },
                        ))
                },
            ))
            // 2. Directory browser.
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(section_label("工作区文件"))
                    .child(quiet_button(
                        "files-pick-local-btn",
                        "打开本机文件…",
                        || false,
                        || false,
                        move || store.pick_and_preview_file(),
                    )),
            )
            // Quick jumps between this context's (or every project's) local directories.
            .child(when(
                move || roots.with(|r| r.len() > 1 || (r.len() == 1 && !has_root.get())),
                move || {
                    view().flex_row().flex_wrap().gap_1p5().child(each(
                        roots,
                        |(_, p): &(String, String)| p.clone(),
                        move |root, idx| {
                            let (label, path) = root.get_untracked();
                            chip_button(
                                &format!("files-root-{}", idx.get_untracked()),
                                label,
                                || false,
                                move || store.browse_root(path.clone()),
                            )
                        },
                    ))
                },
            ))
            .child(when(
                move || !has_root.get(),
                move || {
                    view()
                        .gap_1p5()
                        .child(empty_state("本机没有绑定这个上下文的目录"))
                        .child(when(
                            move || remote.with(|r| !r.is_empty()),
                            move || {
                                text(move || {
                                    SharedString::from(format!(
                                        "项目目录在其他节点上（{}），本机无法直接浏览",
                                        remote.with(|r| r.join("、"))
                                    ))
                                })
                                .test_id("files-remote-note")
                                .text_xs()
                                .text_color(ui::muted_fg)
                            },
                        ))
                },
            ))
            .child(when(
                move || has_root.get(),
                move || {
                    view()
                        .gap_2()
                        // Breadcrumb + up + refresh
                        .child(
                            view()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap_0p5()
                                .child(each(
                                    crumbs,
                                    |(_, p): &(String, String)| p.clone(),
                                    move |crumb, idx| {
                                        let (label, path) = crumb.get_untracked();
                                        let i = idx.get_untracked();
                                        view()
                                            .flex_row()
                                            .items_center()
                                            .child(when(
                                                move || i > 0,
                                                || text("/").text_xs().text_color(ui::muted_fg),
                                            ))
                                            .child(quiet_button(
                                                &format!("files-crumb-{i}"),
                                                label,
                                                || false,
                                                || false,
                                                move || store.browse_dir(path.clone()),
                                            ))
                                    },
                                ))
                                .child(view().flex_1())
                                .child(quiet_button(
                                    "files-up-btn",
                                    "↑ 上一级",
                                    || false,
                                    move || at_root.get(),
                                    move || store.browse_up(),
                                ))
                                .child(icon_button(
                                    "files-refresh-btn",
                                    Icon::Pulse,
                                    "刷新列表",
                                    || false,
                                    || false,
                                    move || store.refresh_file_listing(),
                                )),
                        )
                        .child(text_field(
                            "files-filter-input",
                            "按文件名筛选…",
                            false,
                            move || store.read(|app| app.artifact_browser.filter.clone()),
                            move |v: &str| store.set_file_filter(v.to_owned()),
                        ))
                        .child(when(
                            move || store.read(|app| app.artifact_browser.list_error.is_some()),
                            move || {
                                text(move || {
                                    store.read(|app| {
                                        SharedString::from(
                                            app.artifact_browser
                                                .list_error
                                                .clone()
                                                .unwrap_or_default(),
                                        )
                                    })
                                })
                                .test_id("files-list-error")
                                .text_xs()
                                .text_color(ui::status_danger_color)
                            },
                        ))
                        .child(when(
                            move || entries.with(Vec::is_empty),
                            move || {
                                empty_state(if hidden_dir_code.get() > 0 {
                                    "这个目录只有代码类文件（当前已过滤）"
                                } else {
                                    "这个目录是空的（或没有匹配的文件）"
                                })
                            },
                        ))
                        .child(view().gap_0p5().child(each(
                            entries,
                            |(i, e): &(usize, FileEntry)| format!("{i}:{}", e.path),
                            move |pair, _| {
                                let (i, e) = pair.get_untracked();
                                let path = e.path.clone();
                                let mention_path = e.path.clone();
                                let is_dir = e.is_dir;
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap_1()
                                    .child(view().flex_1().min_w(px(0.0)).child(entry_row(
                                        format!("files-entry-{i}"),
                                        e,
                                        move || {
                                            if is_dir {
                                                store.browse_dir(path.clone());
                                            } else {
                                                store.open_file_preview(path.clone());
                                            }
                                        },
                                    )))
                                    .child(when(
                                        move || !is_dir,
                                        move || {
                                            mention_button(
                                                format!("file-mention-{i}"),
                                                store,
                                                mention_path.clone(),
                                            )
                                        },
                                    ))
                            },
                        )))
                },
            )),
    )
}

/// The preview side: back, name, reveal, then the file as its kind shows best.
fn file_preview(store: AppStore) -> impl IntoElement {
    let preview = computed(move || store.read(|app| app.artifact_browser.preview.clone()));
    let path = move || preview.with(|p| p.as_ref().map(|p| p.path.clone()).unwrap_or_default());
    let kind = computed(move || preview.with(|p| p.as_ref().map(|p| p.kind)));
    let body = computed(move || preview.with(|p| p.as_ref().map(|p| p.body.clone())));
    let viewport = computed(move || store.read(|app| app.artifact_browser.html_viewport));
    let copy_text = move || {
        body.with(|b| match b {
            Some(PreviewBody::Markdown { text, .. } | PreviewBody::Text { text, .. }) => {
                Some(text.clone())
            }
            Some(PreviewBody::Html(t) | PreviewBody::Svg(t)) => Some(t.clone()),
            _ => None,
        })
    };
    let is = move |k: FileKind| kind.get() == Some(k);

    view()
        .test_id("file-preview")
        .flex_1()
        .min_h(px(0.0))
        .p_4()
        .gap_2p5()
        // Header
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(quiet_button(
                    "file-preview-back",
                    "← 返回列表",
                    || false,
                    || false,
                    move || store.close_file_preview(),
                ))
                .child(
                    text(move || {
                        preview.with(|p| {
                            SharedString::from(
                                p.as_ref().map(|p| p.name.clone()).unwrap_or_default(),
                            )
                        })
                    })
                    .test_id("file-preview-name")
                    .flex_1()
                    .min_w(px(0.0))
                    .number_of_lines(1)
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ui::fg),
                )
                .child(quiet_button(
                    "file-preview-reveal",
                    "在 Finder 中显示",
                    || false,
                    || false,
                    move || store.reveal_in_file_manager(path()),
                )),
        )
        .child(
            text(move || {
                preview.with(|p| {
                    SharedString::from(
                        p.as_ref()
                            .map(|p: &FilePreview| format!("{} · {}", p.path, human_size(p.size)))
                            .unwrap_or_default(),
                    )
                })
            })
            .test_id("file-preview-path")
            .number_of_lines(1)
            .text_xs()
            .text_color(ui::muted_fg),
        )
        // Format controls
        .child(
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap_1()
                .child(when(
                    move || matches!(body.get(), Some(PreviewBody::Html(_))),
                    move || {
                        view()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .p(px(2.0))
                                    .gap(px(2.0))
                                    .rounded(ui::radius)
                                    .bg(ui::muted_bg)
                                    .child(viewport_button(
                                        store,
                                        viewport,
                                        HtmlViewport::Fit,
                                        "fit",
                                    ))
                                    .child(viewport_button(
                                        store,
                                        viewport,
                                        HtmlViewport::Desktop,
                                        "desktop",
                                    ))
                                    .child(viewport_button(
                                        store,
                                        viewport,
                                        HtmlViewport::Mobile,
                                        "mobile",
                                    )),
                            )
                            .child(quiet_button(
                                "file-preview-reload",
                                "刷新",
                                || false,
                                || false,
                                move || store.reload_file_preview(),
                            ))
                            .child(quiet_button(
                                "file-preview-browser",
                                "外部浏览器",
                                || false,
                                || false,
                                move || store.open_html_in_browser(path()),
                            ))
                    },
                ))
                .child(when(
                    move || copy_text().is_some() && !is(FileKind::Html),
                    move || {
                        action_button(
                            "file-preview-copy",
                            move || {
                                SharedString::from(if is(FileKind::Markdown) {
                                    "复制全文"
                                } else {
                                    "复制"
                                })
                            },
                            false,
                            || false,
                            move || {
                                if let Some(t) = copy_text() {
                                    // The write happens either way; whether the system took it does not matter here.
                                    drop(set_clipboard(t));
                                    store.notify_copied();
                                }
                            },
                        )
                    },
                )),
        )
        .child(when(
            move || {
                matches!(
                    body.get(),
                    Some(
                        PreviewBody::Text {
                            truncated: true,
                            ..
                        } | PreviewBody::Markdown {
                            truncated: true,
                            ..
                        }
                    )
                )
            },
            || {
                text("文件超过 256 KiB，只显示开头部分；完整内容请在 Finder 中打开")
                    .test_id("file-preview-truncated")
                    .text_xs()
                    .text_color(ui::status_pending_color)
            },
        ))
        // Bodies
        .child(when(
            move || matches!(body.get(), Some(PreviewBody::Html(_))),
            move || {
                // Keyed by `(path, suffix, reload_tick)` so switching HTML files, anchors, or pressing `刷新` reloads cleanly.
                let page = computed(move || {
                    let tick = store.read(|app| app.artifact_browser.reload_tick);
                    let suffix = store.read(|app| {
                        app.artifact_browser
                            .preview
                            .as_ref()
                            .and_then(|p| p.url_suffix.clone())
                    });
                    vec![(path(), suffix, tick)]
                });
                let fixed_width = computed(move || viewport.get().width());
                view()
                    .flex_1()
                    .min_h(px(420.0))
                    .child(when(
                        move || fixed_width.get().is_none(),
                        move || {
                            view().flex_1().w_full().min_h(px(420.0)).child(each(
                                page,
                                |(p, s, t): &(String, Option<String>, u64)| {
                                    format!("{p}{}#{t}", s.as_deref().unwrap_or(""))
                                },
                                move |entry, _| {
                                    let (file_path, suffix, tick) = entry.get_untracked();
                                    let ctx_root = store
                                        .read_untracked(|app| app.artifact_browser.root.clone());
                                    html_artifact_webview_for_path(
                                        Some(file_path),
                                        suffix,
                                        ctx_root,
                                        Some(tick),
                                        move || {
                                            body.with(|b| match b {
                                                Some(PreviewBody::Html(h)) => h.clone(),
                                                _ => String::new(),
                                            })
                                        },
                                    )
                                },
                            ))
                        },
                    ))
                    .child(when(
                        move || fixed_width.get().is_some(),
                        move || {
                            scroll().horizontal().flex_1().child(
                                view()
                                    .h_full()
                                    .min_h(px(420.0))
                                    .w(move || px(fixed_width.get().unwrap_or(1280.0)))
                                    .child(each(
                                        page,
                                        |(p, s, t): &(String, Option<String>, u64)| {
                                            format!("{p}{}#{t}", s.as_deref().unwrap_or(""))
                                        },
                                        move |entry, _| {
                                            let (file_path, suffix, tick) = entry.get_untracked();
                                            let ctx_root = store.read_untracked(|app| {
                                                app.artifact_browser.root.clone()
                                            });
                                            html_artifact_webview_for_path(
                                                Some(file_path),
                                                suffix,
                                                ctx_root,
                                                Some(tick),
                                                move || {
                                                    body.with(|b| match b {
                                                        Some(PreviewBody::Html(h)) => h.clone(),
                                                        _ => String::new(),
                                                    })
                                                },
                                            )
                                        },
                                    )),
                            )
                        },
                    ))
            },
        ))
        .child(when(
            move || matches!(body.get(), Some(PreviewBody::Markdown { .. })),
            move || {
                scroll()
                    .test_id("file-preview-markdown")
                    .flex_1()
                    .child(view().pr_2().child(streaming_markdown_view_with_base(
                        move || {
                            body.with(|b| match b {
                                Some(PreviewBody::Markdown { text, .. }) => text.clone(),
                                _ => String::new(),
                            })
                        },
                        || false,
                        move || preview.with(|p| p.as_ref().map(|p| p.path.clone())),
                    )))
            },
        ))
        .child(when(
            move || matches!(body.get(), Some(PreviewBody::Image)),
            move || {
                view()
                    .test_id("file-preview-image")
                    .flex_1()
                    .min_h(px(240.0))
                    .rounded(ui::radius)
                    .border_1()
                    .border_color(ui::border_color)
                    .bg(ui::muted_bg)
                    .overflow_hidden()
                    .child(
                        image(move || ImageSrc::from(path()))
                            .w_full()
                            .h_full()
                            .object_fit(ResizeMode::Contain),
                    )
            },
        ))
        .child(when(
            move || matches!(body.get(), Some(PreviewBody::Svg(_))),
            move || {
                view()
                    .test_id("file-preview-svg")
                    .flex_1()
                    .min_h(px(240.0))
                    .items_center()
                    .justify_center()
                    .rounded(ui::radius)
                    .border_1()
                    .border_color(ui::border_color)
                    .child(
                        svg(move || {
                            body.with(|b| match b {
                                Some(PreviewBody::Svg(m)) => ImageSrc::svg_markup(m),
                                _ => ImageSrc::from(""),
                            })
                        })
                        .w_full()
                        .h_full()
                        .object_fit(ResizeMode::Contain),
                    )
            },
        ))
        .child(when(
            move || matches!(body.get(), Some(PreviewBody::Text { .. })),
            move || {
                scroll()
                    .test_id("file-preview-code")
                    .flex_1()
                    .rounded(ui::radius)
                    .border_1()
                    .border_color(ui::border_color)
                    .bg(ui::card_bg)
                    .child(
                        text(move || {
                            body.with(|b| match b {
                                Some(PreviewBody::Text { text, .. }) => {
                                    SharedString::from(text.clone())
                                }
                                _ => SharedString::default(),
                            })
                        })
                        .p_3()
                        .font_family("ui-monospace")
                        .text_xs()
                        .line_height(px(18.0))
                        .text_color(ui::fg),
                    )
            },
        ))
        .child(when(
            move || matches!(body.get(), Some(PreviewBody::Unsupported)),
            || empty_state("暂不支持预览这种文件，可在 Finder 中打开"),
        ))
        .child(when(
            move || matches!(body.get(), Some(PreviewBody::Error(_))),
            move || {
                text(move || {
                    body.with(|b| match b {
                        Some(PreviewBody::Error(e)) => SharedString::from(e.clone()),
                        _ => SharedString::default(),
                    })
                })
                .test_id("file-preview-error")
                .text_sm()
                .text_color(ui::status_danger_color)
            },
        ))
}

fn viewport_button(
    store: AppStore,
    current: Memo<HtmlViewport>,
    v: HtmlViewport,
    key: &str,
) -> impl IntoElement {
    quiet_button(
        &format!("file-html-viewport-{key}"),
        v.label(),
        move || current.get() == v,
        || false,
        move || store.set_html_viewport(v),
    )
}

/// The `产物与文件` tab body.
pub(crate) fn files_tab_body(store: AppStore) -> impl IntoElement {
    let previewing = computed(move || store.read(|app| app.artifact_browser.preview.is_some()));
    view()
        .test_id("files-tab")
        .flex_1()
        .min_h(px(0.0))
        .child(when(move || !previewing.get(), move || files_list(store)))
        .child(when(move || previewing.get(), move || file_preview(store)))
}
