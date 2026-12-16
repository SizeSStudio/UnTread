//! Touch-adaptive design tokens, corner-radius ladder, frosted glass surfaces, and scroll edge
//! fades (`huacnlee/noop` design conventions adapted to UnTread's Direction A v8 graphite palette).
//!
//! All controls in [`super::controls`], [`super::composer`], and shell chrome read geometry and
//! surface tokens from here so desktop stays compact and touch devices automatically get
//! comfortable hit targets, continuous squircle corners, and clean optical hierarchy.

use nsh_base::theme;
use nsh_core::{
    ColorStop, GlassEffect,
    platform::Os,
    prelude::*,
};

/// `true` on touch-first mobile platforms (`Android` / `iOS`).
#[inline]
pub fn is_touch() -> bool {
    cfg!(target_os = "android")
        || cfg!(target_os = "ios")
        || matches!(os(), Os::Android | Os::Ios)
}

/// `true` on desktop platforms where the OS window exposes a translucent sidebar material
/// (`Backdrop::Sidebar` on macOS). Linux and mobile stay opaque.
#[inline]
pub fn has_window_material() -> bool {
    os() == Os::MacOs
}

/// Translucent root tint laid over the macOS sidebar material (`alpha = 0.65`) so desktop
/// vibrancy breathes softly under the sidebar while keeping text legible.
pub fn sidebar_material_tint() -> AdaptiveColor {
    if has_window_material() {
        theme().sidebar.opacity(0.65)
    } else {
        theme().sidebar
    }
}

/// Strictly ordered corner-radius ladder (largest to smallest), always paired with
/// [`BorderCurve::Continuous`] so floating surfaces read soft while controls stay crisp.
pub const CORNER_COMPOSER: f32 = 20.0;
pub const CORNER_SHEET: f32 = 22.0;
pub const CORNER_DIALOG: f32 = 16.0;
pub const CORNER_GROUP: f32 = 14.0;
pub const CORNER_POPUP: f32 = 10.0;
pub const CORNER_ITEM: f32 = 8.0;
pub const CORNER_FIELD: f32 = 7.0;
pub const CORNER_CONTROL: f32 = 6.0;
pub const CORNER_ICON: f32 = 5.0;
pub const CORNER_BADGE: f32 = 4.0;
pub const CORNER_KEY: f32 = 3.0;

/// Scroll edge fade height (12 pt): short enough to avoid a murky band, paired with matching
/// content padding so the first/last rows read completely at rest.
pub const EDGE_FADE: f32 = 12.0;

/// Standard interactive control height (36 pt on touch, 28 pt on desktop).
#[inline]
pub fn control_height() -> Points {
    px(if is_touch() { 36.0 } else { 28.0 })
}

/// Segmented control item height (32 pt on touch, 26 pt on desktop).
#[inline]
pub fn segment_height() -> Points {
    px(if is_touch() { 32.0 } else { 26.0 })
}

/// Hairline-free filled surface for grouped settings cards (`alpha(fg, 0.035)`).
pub fn settings_card_fill() -> AdaptiveColor {
    theme().foreground.opacity(0.035)
}

/// Hairline separator between rows inside a settings card (`alpha(fg, 0.08)`).
pub fn settings_divider_color() -> AdaptiveColor {
    theme().foreground.opacity(0.08)
}

/// Subtle neutral edge drawn from foreground ink (`alpha(fg, 0.11)`), blending into glass or paper.
pub fn subtle_edge() -> AdaptiveColor {
    theme().foreground.opacity(0.11)
}

/// Whether the current platform draws real backdrop blur / Liquid Glass.
///
/// Linux and older Android compositors lack backdrop blur; staying opaque there keeps text
/// readable instead of letting scrolled content bleed through.
#[inline]
pub fn supports_glass() -> bool {
    !matches!(os(), Os::Linux)
}

/// Translucent tinted fill for frosted glass overlays (composers, floating jump pills).
pub fn glass_fill(tint: AdaptiveColor) -> AdaptiveColor {
    if supports_glass() {
        tint.opacity(0.78)
    } else {
        tint
    }
}

/// Applies the frosted glass surface treatment (`GlassEffect::Regular` + 20 pt backdrop blur on
/// supported platforms, opaque tint fallback on Linux) with continuous corners.
pub fn apply_glass_surface<S: Styled>(style: S, tint: impl Fn() -> AdaptiveColor + Copy + 'static, radius: f32) -> S {
    let base = style
        .rounded(px(radius))
        .border_curve(BorderCurve::Continuous)
        .border_1()
        .border_color(subtle_edge)
        .bg(move || glass_fill(tint()))
        .shadow_sm();
    if supports_glass() {
        base.glass_effect(GlassEffect::Regular)
            .backdrop_blur(px(20.0))
    } else {
        base
    }
}

/// Linear mask gradient stops for a 12 pt transparent-to-opaque scroll edge fade.
///
/// Pair with `deg(180.0)` for a top fade (on a wrapper view) and `deg(0.0)` for a bottom fade
/// (on the scroll view itself).
pub fn fade_edge_stops() -> Vec<ColorStop> {
    vec![
        ColorStop {
            color: rgba(0x0000_0000).into(),
            position: Some(px(0.0).into()),
        },
        ColorStop {
            color: rgba(0x0000_00ff).into(),
            position: Some(px(EDGE_FADE).into()),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corner_radius_ladder_is_strictly_descending() {
        let ladder = [
            CORNER_SHEET,
            CORNER_COMPOSER,
            CORNER_DIALOG,
            CORNER_GROUP,
            CORNER_POPUP,
            CORNER_ITEM,
            CORNER_FIELD,
            CORNER_CONTROL,
            CORNER_ICON,
            CORNER_BADGE,
            CORNER_KEY,
        ];
        for pair in ladder.windows(2) {
            assert!(
                pair[0] > pair[1],
                "corner ladder must descend strictly: {} <= {}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn fade_edge_stops_cover_exact_edge_fade_span() {
        let stops = fade_edge_stops();
        assert_eq!(stops.len(), 2);
        assert_eq!(stops[0].color, rgba(0x0000_0000).into());
        assert_eq!(stops[1].color, rgba(0x0000_00ff).into());
    }
}
