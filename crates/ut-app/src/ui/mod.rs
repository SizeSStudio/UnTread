//! Single wrapper boundary for all `longbridge/nsh` components (12 §5.3).
//!
//! Business views (`workbench`, `views/*`) only import from `crate::ui`, never `nsh_base`
//! or `web_view_html` directly.

pub mod app_menu;
pub mod composer;
pub mod controls;
pub mod ctl;
pub mod diff;
pub mod dock;
pub mod icons;
pub mod markdown;
pub mod notify;
pub mod probe;
pub mod tokens;
pub mod tray;
pub mod webview;

use nsh_base::theme;
use nsh_core::prelude::*;

/// Returns the app's root theme surface background token (Light `#FFFFFF` / Dark `#171717`).
///
/// Direction A v8 palette: paper canvas `#FAF9F7` (sidebar / cards), white folio `#FFFFFF`,
/// graphite ink `#18181B`, stone `#71717A`, hairline `#E4E4E7`; amber and sage are the only hues.
pub fn surface_bg() -> AdaptiveColor {
    theme().background
}

/// Returns the quiet neutral sidebar surface token (Light `#F7F7F7` / Dark `#141414`).
pub fn sidebar_bg() -> AdaptiveColor {
    theme().sidebar
}

/// Returns the app's card surface background token (Light `#F7F7F8` / Dark `#1C1C1E`).
pub fn card_bg() -> AdaptiveColor {
    theme().card
}

/// Returns the muted surface background token (Light `#F3F3F4` / Dark `#262629`).
pub fn muted_bg() -> AdaptiveColor {
    theme().muted
}

/// Returns the subtle hover/active accent background token.
pub fn accent_bg() -> AdaptiveColor {
    theme().accent
}

/// Returns the primary inverse background token (Light `#171717` / Dark `#EDEDED`).
pub fn primary_bg() -> AdaptiveColor {
    theme().primary
}

/// Returns the text color drawn on `primary_bg`.
pub fn primary_fg() -> AdaptiveColor {
    theme().primary_foreground
}

/// Returns the app's primary foreground text color token.
pub fn fg() -> AdaptiveColor {
    theme().foreground
}

/// Returns the app's muted foreground text color token.
pub fn muted_fg() -> AdaptiveColor {
    theme().muted_foreground
}

/// Returns the app's hairline border color token.
pub fn border_color() -> AdaptiveColor {
    theme().border
}

/// Returns the app's corner radius token.
pub fn radius() -> Points {
    theme().radius
}

/// Sage semantic color: healthy projects, progress, online nodes, running threads.
pub fn status_online_color() -> AdaptiveColor {
    AdaptiveColor::rgb(0x15803D, 0x4ADE80)
}

/// Amber semantic color: pending outbox, blockers, items waiting on the user.
pub fn status_pending_color() -> AdaptiveColor {
    AdaptiveColor::rgb(0xD97706, 0xF59E0B)
}

/// Restrained red semantic color for blocked states, errors, and destructive actions.
pub fn status_danger_color() -> AdaptiveColor {
    AdaptiveColor::rgb(0xCC4B3C, 0xE8705F)
}

/// Cobalt blue semantic color for unread replies and newly completed turns waiting to be read.
pub fn status_unread_color() -> AdaptiveColor {
    AdaptiveColor::rgb(0x2563EB, 0x60A5FA)
}

/// Soft background tint matching `status_online_color`.
pub fn status_online_soft() -> AdaptiveColor {
    status_online_color().opacity(0.11)
}

/// Soft background tint matching `status_pending_color`.
pub fn status_pending_soft() -> AdaptiveColor {
    status_pending_color().opacity(0.11)
}

/// Soft background tint matching `status_danger_color`.
pub fn status_danger_soft() -> AdaptiveColor {
    status_danger_color().opacity(0.10)
}

/// Soft background tint matching `status_unread_color`.
pub fn status_unread_soft() -> AdaptiveColor {
    status_unread_color().opacity(0.13)
}

/// Dot / accent color of a timeline event category (amber blockers, sage progress, ink decisions).
pub fn event_category_color(
    category: ut_protocol::api::views::ProjectEventCategory,
) -> AdaptiveColor {
    use ut_protocol::api::views::ProjectEventCategory as C;
    match category {
        C::Blocker | C::Outbox => status_pending_color(),
        C::Progress | C::Milestone => status_online_color(),
        C::Decision => fg(),
        C::Patrol | C::Note | C::External | C::Other => muted_fg(),
    }
}

/// Subtle translucent backdrop for modal overlays (`⌘K` command palette).
pub fn backdrop_color() -> AdaptiveColor {
    AdaptiveColor::rgb(0x000000, 0x000000).opacity(0.28)
}

/// Applies the explicit Light / Dark appearance to the running `nsh` surface.
pub fn apply_color_scheme(dark: bool) {
    set_color_scheme(if dark {
        Appearance::Dark
    } else {
        Appearance::Light
    });
    // The native window frame (titlebar) follows too, not only the content.
    crate::ffi::sync_native_appearance(Some(dark));
}

/// Applies a saved [`ThemeMode`](ut_client::preferences::ThemeMode): `System` hands the surface
/// and native window frame back to the OS appearance, `Light` / `Dark` pin both.
pub fn apply_theme_mode(mode: ut_client::preferences::ThemeMode) {
    use ut_client::preferences::ThemeMode;
    match mode {
        ThemeMode::System => {
            set_color_scheme(Appearance::System);
            crate::ffi::sync_native_appearance(None);
        }
        ThemeMode::Light => apply_color_scheme(false),
        ThemeMode::Dark => apply_color_scheme(true),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn theme_json_parses_cleanly_with_zero_ignored_tokens() {
        let (_theme, ignored) =
            nsh_base::Theme::from_json_lenient(include_str!("../../theme.json"))
                .expect("theme.json must parse");
        assert!(
            ignored.is_empty(),
            "theme.json contains ignored tokens: {ignored:?}"
        );
    }
}
