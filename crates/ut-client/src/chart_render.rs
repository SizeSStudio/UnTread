//! Pure-Rust SVG → PNG rasterizer backed by `resvg` (12 §9.1).
//!
//! Used by S3 chart views (and PNG export) so complex Chinese SVG diagrams (四柱八字 / 十二宫方盘)
//! render identically across desktop platforms with crisp HiDPI scaling.

use std::sync::{Arc, OnceLock};

use resvg::{tiny_skia, usvg};

static SYSTEM_FONTDB: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();

fn cached_fontdb() -> Arc<usvg::fontdb::Database> {
    Arc::clone(SYSTEM_FONTDB.get_or_init(|| {
        let mut db = usvg::fontdb::Database::new();
        db.load_system_fonts();
        Arc::new(db)
    }))
}

/// Rasterizes an SVG document to PNG bytes scaled to `target_width` (capped to 4096 px).
pub fn rasterize_svg_to_png(svg_markup: &str, target_width: u32) -> Result<Vec<u8>, String> {
    if svg_markup.trim().is_empty() {
        return Err("SVG 内容为空".into());
    }
    let opt = usvg::Options {
        fontdb: cached_fontdb(),
        ..usvg::Options::default()
    };
    let tree = usvg::Tree::from_str(svg_markup, &opt).map_err(|e| format!("SVG 解析失败：{e}"))?;
    let size = tree.size();
    let src_w = size.width().max(1.0);
    let src_h = size.height().max(1.0);

    let out_w = target_width.clamp(64, 4096);
    let scale = (out_w as f32) / src_w;
    let out_h = ((src_h * scale).round() as u32).clamp(64, 4096);

    let mut pixmap = tiny_skia::Pixmap::new(out_w, out_h)
        .ok_or_else(|| format!("无法分配 {out_w}x{out_h} 图像缓冲"))?;
    let transform = tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    pixmap
        .encode_png()
        .map_err(|e| format!("PNG 编码失败：{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterizes_minimal_svg_to_valid_png_signature() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100" viewBox="0 0 200 100"><rect x="4" y="4" width="192" height="92" rx="8" fill="#FAF9F7" stroke="#1F1E1C"/></svg>"##;
        let png = rasterize_svg_to_png(svg, 400).expect("resvg renders valid PNG");
        assert!(png.len() > 64);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn rejects_empty_svg() {
        assert!(rasterize_svg_to_png("   ", 200).is_err());
    }
}
