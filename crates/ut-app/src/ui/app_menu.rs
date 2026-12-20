//! Native desktop application menu bar over `nsh_core::element::desktop::set_application_menu`
//! (`huacnlee/noop/app/app-menu.ts` pattern, `docs/tech/12-rust-migration.md` §5.1).
//!
//! Reactive to sidebar visibility, waiting count, and appearance preference; safe no-op on
//! non-desktop platforms (Android/iOS).

use nsh_core::{
    desktop::MenuRole,
    element::desktop::{MenuItem, set_application_menu},
    prelude::*,
};
use ut_client::app_state::SettingsSection;
use ut_client::local_updater::LocalUpdatePhase;
use ut_client::preferences::ThemeMode;

use crate::store::AppStore;

/// Reactive snapshot of menu-bar state so the menu builder stays pure and unit-testable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AppMenuState {
    pub sidebar_collapsed: bool,
    pub inspector_open: bool,
    pub terminal_open: bool,
    pub waiting_count: usize,
    pub theme_mode: ThemeMode,
    pub local_update_available: bool,
    pub local_update_phase: Option<LocalUpdatePhase>,
}

/// Builds the full macOS/desktop application menu tree for the given [`AppMenuState`].
pub(crate) fn build_app_menu(state: AppMenuState, store: AppStore) -> Vec<MenuItem> {
    let sidebar_label = if state.sidebar_collapsed {
        "展开侧边栏"
    } else {
        "收起侧边栏"
    };
    let inspector_label = if state.inspector_open {
        "收起活页"
    } else {
        "打开活页"
    };
    let terminal_label = if state.terminal_open {
        "收起终端抽屉"
    } else {
        "打开终端抽屉"
    };
    let waiting_label = if state.waiting_count > 0 {
        format!("等你 ({})", state.waiting_count)
    } else {
        "等你".to_owned()
    };

    let update_menu_item = match (state.local_update_available, state.local_update_phase) {
        (true, Some(LocalUpdatePhase::Ready)) => MenuItem::new("重启以更新 UnTread")
            .on_select(move || store.apply_local_update(false, false)),
        (true, Some(LocalUpdatePhase::Available)) => {
            MenuItem::new("更新 UnTread（基于 main）").on_select(move || store.sync_local_updates())
        }
        (
            true,
            Some(
                LocalUpdatePhase::Building
                | LocalUpdatePhase::Checking
                | LocalUpdatePhase::Applying,
            ),
        ) => MenuItem::new("正在更新 UnTread…")
            .on_select(move || store.open_settings(SettingsSection::Diagnostics)),
        (true, _) => {
            MenuItem::new("检查 main 更新…").on_select(move || store.check_local_updates())
        }
        (false, _) => MenuItem::new("版本与诊断…")
            .on_select(move || store.open_settings(SettingsSection::Diagnostics)),
    };

    vec![
        MenuItem::submenu(
            "UnTread",
            [
                MenuItem::role(MenuRole::About).label("关于 UnTread"),
                update_menu_item,
                MenuItem::separator(),
                MenuItem::new("设置…")
                    .shortcut("mod+,")
                    .on_select(move || store.toggle_settings()),
                MenuItem::separator(),
                MenuItem::role(MenuRole::Hide).label("隐藏 UnTread"),
                MenuItem::role(MenuRole::HideOthers).label("隐藏其他"),
                MenuItem::role(MenuRole::ShowAll).label("全部显示"),
                MenuItem::separator(),
                MenuItem::role(MenuRole::Quit).label("退出 UnTread"),
            ],
        ),
        MenuItem::submenu(
            "编辑",
            [
                MenuItem::role(MenuRole::Undo).label("撤销"),
                MenuItem::role(MenuRole::Redo).label("重做"),
                MenuItem::separator(),
                MenuItem::role(MenuRole::Cut).label("剪切"),
                MenuItem::role(MenuRole::Copy).label("拷贝"),
                MenuItem::role(MenuRole::Paste).label("粘贴"),
                MenuItem::role(MenuRole::SelectAll).label("全选"),
                MenuItem::separator(),
                MenuItem::new("查找当前对话…")
                    .shortcut("mod+f")
                    .on_select(move || store.open_transcript_find()),
            ],
        ),
        MenuItem::submenu(
            "显示",
            [
                MenuItem::new(sidebar_label)
                    .shortcut("mod+b")
                    .on_select(move || store.toggle_sidebar()),
                MenuItem::new(inspector_label)
                    .shortcut("mod+\\")
                    .on_select(move || store.toggle_inspector_shortcut()),
                MenuItem::new(terminal_label)
                    .shortcut("mod+j")
                    .on_select(move || store.toggle_terminal()),
                MenuItem::new("快捷键速查…")
                    .shortcut("mod+/")
                    .on_select(move || store.toggle_shortcuts_sheet()),
                MenuItem::separator(),
                MenuItem::submenu(
                    "外观",
                    [
                        MenuItem::new("跟随系统")
                            .checked(state.theme_mode == ThemeMode::System)
                            .on_select(move || store.set_theme_mode(ThemeMode::System)),
                        MenuItem::new("浅色")
                            .checked(state.theme_mode == ThemeMode::Light)
                            .on_select(move || store.set_theme_mode(ThemeMode::Light)),
                        MenuItem::new("深色")
                            .checked(state.theme_mode == ThemeMode::Dark)
                            .on_select(move || store.set_theme_mode(ThemeMode::Dark)),
                        MenuItem::separator(),
                        MenuItem::new("切换浅色 / 深色").on_select(move || store.toggle_theme()),
                    ],
                ),
                MenuItem::separator(),
                MenuItem::role(MenuRole::ToggleFullScreen),
            ],
        ),
        MenuItem::submenu(
            "前往",
            [
                MenuItem::new("今日").on_select(move || store.open_today()),
                MenuItem::new("主对话").on_select(move || store.open_main_chat()),
                MenuItem::new(waiting_label).on_select(move || store.open_waiting()),
                MenuItem::new("看板").on_select(move || store.open_board()),
                MenuItem::new("五环").on_select(move || store.open_five_rings()),
                MenuItem::new("知识库").on_select(move || store.open_knowledge()),
                MenuItem::separator(),
                MenuItem::new("命令面板…")
                    .shortcut("mod+k")
                    .on_select(move || store.toggle_command_palette()),
                MenuItem::new("3 秒随手记")
                    .shortcut("mod+shift+n")
                    .on_select(move || store.open_quick_note()),
            ],
        ),
        MenuItem::submenu(
            "窗口",
            [
                MenuItem::role(MenuRole::Minimize).label("最小化"),
                MenuItem::role(MenuRole::Zoom).label("缩放"),
                MenuItem::separator(),
                MenuItem::role(MenuRole::Close).label("关闭"),
            ],
        ),
    ]
}

/// Installs the reactive desktop application menu on the current workbench owner.
pub(crate) fn install_app_menu(store: AppStore) {
    let state = computed(move || {
        store.read(|app| {
            let running = app.running_desktop_commit();
            AppMenuState {
                sidebar_collapsed: app.sidebar_collapsed,
                inspector_open: app.inspector.is_some(),
                terminal_open: app.terminal_open,
                waiting_count: app.waiting_count(),
                theme_mode: app.preferences.theme_mode,
                local_update_available: app.local_update_available,
                local_update_phase: app
                    .local_update
                    .as_ref()
                    .map(|s| s.effective_phase(running)),
            }
        })
    });

    effect(move || {
        set_application_menu(build_app_menu(state.get(), store));
    });

    cleanup(|| set_application_menu(None));
}

#[cfg(test)]
mod tests {
    use nsh_engine::{EngineConfig, Points, Root, Size};
    use nsh_testing::Headless;

    use super::*;

    #[component]
    fn MenuProbeApp() -> impl IntoElement {
        let store =
            AppStore::from_state(ut_client::app_state::DesktopAppState::new_connected_demo());
        install_app_menu(store);
        view().test_id("menu-probe-root").child(text("ok"))
    }

    #[test]
    fn application_menu_installs_cleanly_in_headless_mode() -> Result<(), String> {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(800.0), Points(600.0)),
            ..EngineConfig::new(Root::of::<MenuProbeApp>())
        })
        .expect("menu probe headless start");
        app.wait_for("id:menu-probe-root")?;
        Ok(())
    }
}
