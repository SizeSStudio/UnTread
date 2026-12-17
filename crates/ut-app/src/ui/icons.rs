//! Direction A v8 line icons (`app.js` `ico()`: 16-unit grid, 1.4 stroke, round caps) and the E3
//! mark, drawn natively by `nsh_core::svg`. Every stroke and fill is `currentColor`, which the
//! element's text color sets, so one markup follows Light and Dark.

use nsh_core::{element::ImageSrc, prelude::*};

/// The line icons of the v8 prototype the workbench uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Sun,
    Moon,
    Search,
    Today,
    Chat,
    Panel,
    Refresh,
    Plus,
    Send,
    Stop,
    Play,
    Clip,
    Close,
    ChevronRight,
    ChevronDown,
    UpDown,
    More,
    Folder,
    Arrow,
    Pulse,
    Board,
    Rings,
    Chart,
    Terminal,
    Pin,
}

impl Icon {
    pub const ALL: [Self; 25] = [
        Self::Sun,
        Self::Moon,
        Self::Search,
        Self::Today,
        Self::Chat,
        Self::Panel,
        Self::Refresh,
        Self::Plus,
        Self::Send,
        Self::Stop,
        Self::Play,
        Self::Clip,
        Self::Close,
        Self::ChevronRight,
        Self::ChevronDown,
        Self::UpDown,
        Self::More,
        Self::Folder,
        Self::Arrow,
        Self::Pulse,
        Self::Board,
        Self::Rings,
        Self::Chart,
        Self::Terminal,
        Self::Pin,
    ];

    /// The icon's shapes, copied from the prototype's `ICON_PATHS`.
    const fn body(self) -> &'static str {
        match self {
            Self::Sun => {
                r#"<circle cx="8" cy="8" r="2.75"/><path d="M8 1.75v1.5M8 12.75v1.5M1.75 8h1.5M12.75 8h1.5M3.6 3.6l1.05 1.05M11.35 11.35l1.05 1.05M3.6 12.4l1.05-1.05M11.35 4.65l1.05-1.05"/>"#
            }
            Self::Moon => {
                r#"<path d="M12.75 9.6A5.25 5.25 0 0 1 6.4 3.25a5.25 5.25 0 1 0 6.35 6.35Z"/>"#
            }
            Self::Search => r#"<circle cx="7.25" cy="7.25" r="4.5"/><path d="m10.5 10.5 3 3"/>"#,
            Self::Today => r#"<circle cx="8" cy="8" r="5.25"/><path d="M8 5.25V8l1.75 1.25"/>"#,
            Self::Chat => {
                r#"<path d="M3 4.5c0-.7.55-1.25 1.25-1.25h7.5c.7 0 1.25.55 1.25 1.25v5.25c0 .7-.55 1.25-1.25 1.25H7.25L4.5 13.25V11h-.25C3.55 11 3 10.45 3 9.75Z"/>"#
            }
            Self::Panel => {
                r#"<rect x="2.25" y="3" width="11.5" height="10" rx="2"/><path d="M9.5 3v10"/>"#
            }
            Self::Refresh => {
                r#"<path d="M12.75 8a4.75 4.75 0 1 1-1.4-3.36"/><path d="M12.75 2.75v2.5h-2.5"/>"#
            }
            Self::Plus => r#"<path d="M8 3.5v9M3.5 8h9"/>"#,
            Self::Send => r#"<path d="M8 12.75V3.5M4 7.25 8 3.25l4 4"/>"#,
            Self::Stop => {
                r#"<rect x="4.5" y="4.5" width="7" height="7" rx="1.5" fill="currentColor" stroke="none"/>"#
            }
            Self::Play => r#"<path d="M5.5 4.25v7.5L11.5 8Z"/>"#,
            Self::Clip => {
                r#"<path d="m12.6 7.6-4.95 4.95a2.75 2.75 0 0 1-3.9-3.9L8.8 3.6a1.85 1.85 0 0 1 2.6 2.6l-4.9 4.95a.9.9 0 0 1-1.3-1.3L9.6 5.4"/>"#
            }
            Self::Close => r#"<path d="m4.5 4.5 7 7M11.5 4.5l-7 7"/>"#,
            Self::ChevronRight => r#"<path d="m6 4 4 4-4 4"/>"#,
            Self::ChevronDown => r#"<path d="m4 6 4 4 4-4"/>"#,
            Self::UpDown => r#"<path d="m5.5 6 2.5-2.5L10.5 6M5.5 10l2.5 2.5 2.5-2.5"/>"#,
            Self::More => {
                r#"<circle cx="3.75" cy="8" r=".9" fill="currentColor"/><circle cx="8" cy="8" r=".9" fill="currentColor"/><circle cx="12.25" cy="8" r=".9" fill="currentColor"/>"#
            }
            Self::Folder => {
                r#"<path d="M2.5 4.75c0-.7.55-1.25 1.25-1.25H6.5l1.5 1.5h4.25c.7 0 1.25.55 1.25 1.25v5c0 .7-.55 1.25-1.25 1.25h-8.5c-.7 0-1.25-.55-1.25-1.25Z"/>"#
            }
            Self::Arrow => r#"<path d="M3.5 8h9M9 4.5 12.5 8 9 11.5"/>"#,
            Self::Pulse => r#"<path d="M2 8.25h2.5l1.5-3.5 2.5 6.75 1.5-3.25H14"/>"#,
            Self::Board => {
                r#"<rect x="2.25" y="2.75" width="11.5" height="10.5" rx="1.75"/><path d="M6 2.75v10.5M10 2.75v10.5"/>"#
            }
            Self::Rings => {
                r#"<circle cx="8" cy="8" r="5.5"/><circle cx="8" cy="8" r="2.25"/><path d="M8 2.5v3.25M13.2 6.3l-3.1 1M11.2 12.4l-1.9-2.6M4.8 12.4l1.9-2.6M2.8 6.3l3.1 1"/>"#
            }
            Self::Chart => {
                r#"<rect x="2.5" y="2.5" width="11" height="11" rx="1.75"/><path d="M2.5 8h11M8 2.5v11"/><circle cx="8" cy="8" r="2"/>"#
            }
            Self::Terminal => {
                r#"<rect x="2.25" y="2.75" width="11.5" height="10.5" rx="1.75"/><path d="m4.75 6.25 2.25 1.75-2.25 1.75M8.25 10h3"/>"#
            }
            Self::Pin => {
                r#"<path d="M9.5 2.75 13.25 6.5l-1.5 1.5-1.15-.35-2.35 2.35.35 1.9L7.5 13 5.25 10.75 2.75 13.25M5.25 10.75 3 8.5l1.1-1.1 1.9.35 2.35-2.35-.35-1.15Z"/>"#
            }
        }
    }
}

/// Full `<svg>` document of `icon` (the prototype's `ico()` wrapper).
pub fn icon_markup(icon: Icon) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round">{}</svg>"#,
        icon.body()
    )
}

/// The E3 mark (three arcs in a rounded square), `currentColor` throughout.
pub const LOGO_MARKUP: &str = include_str!("logo-e3.svg");

/// A `size`-point icon drawn in `color`.
pub fn icon(icon: Icon, size: f32, color: impl IntoReactive<AdaptiveColor>) -> impl IntoElement {
    svg(ImageSrc::svg_markup(&icon_markup(icon)))
        .size(px(size))
        .flex_shrink_0()
        .text_color(color)
}

/// The UnTread mark, `size` points square, in ink.
pub fn logo(size: f32) -> impl IntoElement {
    svg(ImageSrc::svg_markup(LOGO_MARKUP))
        .test_id("brand-logo")
        .size(px(size))
        .flex_shrink_0()
        .text_color(super::fg)
}

#[cfg(test)]
mod tests {
    use super::{Icon, LOGO_MARKUP, icon_markup};

    /// Every `<tag …>` opened is closed, in order (self-closing ones count as both).
    fn tags_balance(markup: &str) -> bool {
        let mut stack: Vec<String> = Vec::new();
        let mut rest = markup;
        while let Some(start) = rest.find('<') {
            let Some(end) = rest[start..].find('>') else {
                return false;
            };
            let tag = &rest[start + 1..start + end];
            rest = &rest[start + end + 1..];
            if let Some(name) = tag.strip_prefix('/') {
                if stack.pop().as_deref() != Some(name.trim()) {
                    return false;
                }
            } else if !tag.ends_with('/') {
                let name = tag.split_whitespace().next().unwrap_or_default();
                stack.push(name.to_owned());
            }
        }
        stack.is_empty()
    }

    fn path_data(markup: &str) -> Vec<&str> {
        markup
            .split(" d=\"")
            .skip(1)
            .filter_map(|s| s.split('"').next())
            .collect()
    }

    #[test]
    fn icons_are_valid_currentcolor_svg_documents() {
        for icon in Icon::ALL {
            let m = icon_markup(icon);
            assert!(
                m.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""),
                "{icon:?}"
            );
            assert!(m.ends_with("</svg>"), "{icon:?}");
            assert!(m.contains("viewBox=\"0 0 16 16\""), "{icon:?}");
            assert!(m.contains("stroke-width=\"1.4\""), "{icon:?}");
            assert!(tags_balance(&m), "{icon:?}: {m}");
            // Theme-adaptive: never a literal color, only `currentColor`.
            assert!(!m.contains('#'), "{icon:?} hardcodes a color");
            for d in path_data(&m) {
                assert!(
                    !nsh_core::canvas::parse_svg_path(d).is_empty(),
                    "{icon:?} path `{d}` does not parse"
                );
            }
        }
    }

    #[test]
    fn logo_mark_is_a_valid_theme_adaptive_svg() {
        let m = LOGO_MARKUP.trim();
        assert!(m.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""));
        assert!(m.ends_with("</svg>"));
        assert!(tags_balance(m));
        assert!(!m.contains('#'), "the mark follows the text color");
        let paths = path_data(m);
        assert_eq!(paths.len(), 3, "guard, base and main arcs");
        for d in paths {
            assert!(!nsh_core::canvas::parse_svg_path(d).is_empty());
        }
    }
}
