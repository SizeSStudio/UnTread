//! Single wrapper boundary for all `longbridge/nsh` components (12 §5.3).
//!
//! Business views (`workbench`) only import from `crate::ui`, never `nsh_base` directly.

pub mod composer;
pub mod controls;
pub mod diff;
pub mod dock;
pub mod markdown;
pub mod probe;
pub mod tray;

use nsh_base::theme;
use nsh_core::prelude::*;

/// Returns the app's root theme surface background token.
pub fn surface_bg() -> AdaptiveColor {
    theme().background
}

/// Returns the app's card surface background token.
pub fn card_bg() -> AdaptiveColor {
    theme().card
}

/// Returns the app's primary foreground text color token.
pub fn fg() -> AdaptiveColor {
    theme().foreground
}

/// Returns the app's muted foreground text color token.
pub fn muted_fg() -> AdaptiveColor {
    theme().muted_foreground
}

/// Returns the app's border color token.
pub fn border_color() -> AdaptiveColor {
    theme().border
}

/// Returns the app's corner radius token.
pub fn radius() -> Points {
    theme().radius
}
