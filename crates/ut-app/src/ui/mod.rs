//! Single wrapper boundary for all `longbridge/nsh` components (12 §5.3).
//!
//! Business views (`workbench`, `views/*`) only import from `crate::ui`, never `nsh_base`
//! or `web_view_html` directly.

pub mod composer;
pub mod controls;
pub mod diff;
pub mod dock;
pub mod markdown;
pub mod probe;
pub mod tray;
pub mod webview;

use nsh_base::theme;
use nsh_core::prelude::*;

/// Returns the app's root theme surface background token (Light `#FFFFFF` / Dark `#171717`).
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

/// Restrained emerald semantic color for online nodes and actively running threads.
pub fn status_online_color() -> AdaptiveColor {
    AdaptiveColor::rgb(0x3D9A66, 0x5DB585)
}

/// Restrained amber semantic color for items needing user decision, pending review, or processing.
pub fn status_pending_color() -> AdaptiveColor {
    AdaptiveColor::rgb(0xC27A1E, 0xDDA057)
}

/// Restrained red semantic color for blocked states, errors, and destructive actions.
pub fn status_danger_color() -> AdaptiveColor {
    AdaptiveColor::rgb(0xCC4B3C, 0xE8705F)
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
