//! Turn attachments (`TurnInput.attachments`): blobs the hub streamed ahead of the command become
//! files the agent can open by path, plus ACP content blocks for the prompt.
//!
//! Files go to `<cache>/attachments/<lane>/<n>/`, one directory per managed session, removed when that
//! session goes away ([`AttachmentDir`]'s `Drop`). A per-session subdirectory, not a per-lane one: a
//! replacement session for the same lane is registered before the old one is dropped, and the old one
//! must not delete the new one's files.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use agent_client_protocol::v1::schema::{ContentBlock, ImageContent};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Text files up to this size are also inlined in the prompt so any agent sees them at once.
pub const INLINE_TEXT_MAX: usize = 24 * 1024;

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

/// What a blob turned out to be (by its first bytes, never by a name the sender chose).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Image,
    Pdf,
    Text,
    Binary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sniffed {
    pub kind: Kind,
    pub mime: &'static str,
    pub ext: &'static str,
}

/// Magic bytes first; otherwise valid UTF-8 (without NULs) is text, the rest is binary.
pub fn sniff(bytes: &[u8]) -> Sniffed {
    let s = |kind, mime, ext| Sniffed { kind, mime, ext };
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        s(Kind::Image, "image/png", "png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        s(Kind::Image, "image/jpeg", "jpg")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        s(Kind::Image, "image/webp", "webp")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        s(Kind::Image, "image/gif", "gif")
    } else if bytes.starts_with(b"%PDF-") {
        s(Kind::Pdf, "application/pdf", "pdf")
    } else if !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok() {
        s(Kind::Text, "text/plain", "txt")
    } else {
        s(Kind::Binary, "application/octet-stream", "bin")
    }
}

/// One attachment written to disk.
#[derive(Debug, Clone)]
pub struct Materialized {
    pub path: PathBuf,
    pub size: u64,
    pub sniffed: Sniffed,
    /// Kept for images (native block) and small text (inlined); empty otherwise.
    pub bytes: Vec<u8>,
}

/// Lane id → one safe path segment.
pub fn sanitize_lane(lane: &str) -> String {
    let s: String = lane
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let s = s.trim_matches('.').to_string();
    if s.is_empty() { "lane".into() } else { s }
}

/// A managed session's attachment directory; created on first use, removed on drop.
#[derive(Debug)]
pub struct AttachmentDir {
    lane_dir: PathBuf,
    dir: PathBuf,
    next: AtomicU64,
}

impl AttachmentDir {
    pub fn new(cache_dir: &Path, lane: &str) -> Self {
        let lane_dir = cache_dir.join("attachments").join(sanitize_lane(lane));
        let dir = lane_dir.join(NEXT_DIR.fetch_add(1, Ordering::Relaxed).to_string());
        Self {
            lane_dir,
            dir,
            next: AtomicU64::new(1),
        }
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }

    /// Writes each blob as `<n>-<short sha>.<ext>`; `n` keeps counting across turns of the session.
    pub fn materialize(&self, blobs: Vec<Vec<u8>>) -> std::io::Result<Vec<Materialized>> {
        if blobs.is_empty() {
            return Ok(Vec::new());
        }
        std::fs::create_dir_all(&self.dir)?;
        let mut out = Vec::with_capacity(blobs.len());
        for bytes in blobs {
            let sniffed = sniff(&bytes);
            let sha = hex(&Sha256::digest(&bytes));
            let n = self.next.fetch_add(1, Ordering::Relaxed);
            let path = self.dir.join(format!("{n}-{}.{}", &sha[..12], sniffed.ext));
            std::fs::write(&path, &bytes)?;
            let keep = match sniffed.kind {
                Kind::Image => true,
                Kind::Text => bytes.len() <= INLINE_TEXT_MAX,
                Kind::Pdf | Kind::Binary => false,
            };
            out.push(Materialized {
                path,
                size: bytes.len() as u64,
                sniffed,
                bytes: if keep { bytes } else { Vec::new() },
            });
        }
        Ok(out)
    }
}

impl Drop for AttachmentDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
        // Only succeeds once the lane has no other session's directory left.
        let _ = std::fs::remove_dir(&self.lane_dir);
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `initialize` → `agentCapabilities.promptCapabilities.image`.
pub fn image_capable(init: &Value) -> bool {
    init.pointer("/agentCapabilities/promptCapabilities/image")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// The prompt text with one note per attachment (and small text files inlined), plus native ACP image
/// blocks when the agent takes them. Images it can't take are still there by path for its own tools.
pub fn build_prompt(
    text: &str,
    files: &[Materialized],
    images: bool,
) -> (String, Vec<ContentBlock>) {
    if files.is_empty() {
        return (text.to_string(), Vec::new());
    }
    let mut out = text.to_string();
    let mut blocks = Vec::new();
    for f in files {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        let path = f.path.display();
        match f.sniffed.kind {
            Kind::Image if images => {
                out.push_str(&format!("[附件图片: {path}]"));
                blocks.push(ContentBlock::Image(ImageContent::new(
                    B64.encode(&f.bytes),
                    f.sniffed.mime,
                )));
            }
            Kind::Image => out.push_str(&format!("[附件图片: {path} ({} bytes)]", f.size)),
            Kind::Text => {
                out.push_str(&format!("[附件文件: {path} ({} bytes)]", f.size));
                if !f.bytes.is_empty() {
                    let body = String::from_utf8_lossy(&f.bytes);
                    // A fence longer than any backtick run inside, so the file can't close it early.
                    let fence = "`".repeat(longest_backtick_run(&body).max(2) + 1);
                    out.push_str(&format!("\n{fence}attachment\n{body}"));
                    if !body.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push_str(&fence);
                }
            }
            Kind::Pdf | Kind::Binary => out.push_str(&format!(
                "[附件文件: {path} ({} bytes, {})]",
                f.size, f.sniffed.mime
            )),
        }
    }
    (out, blocks)
}

fn longest_backtick_run(s: &str) -> usize {
    let (mut best, mut cur) = (0, 0);
    for c in s.chars() {
        if c == '`' {
            cur += 1;
            best = best.max(cur);
        } else {
            cur = 0;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

    #[test]
    fn sniffs_by_magic_bytes() {
        assert_eq!(sniff(PNG).mime, "image/png");
        assert_eq!(sniff(b"\xff\xd8\xff\xe0rest").ext, "jpg");
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 ").mime, "image/webp");
        assert_eq!(sniff(b"GIF89a....").kind, Kind::Image);
        assert_eq!(sniff(b"%PDF-1.7\n").kind, Kind::Pdf);
        assert_eq!(sniff("你好 notes\n".as_bytes()).kind, Kind::Text);
        assert_eq!(sniff(b"\0\x01\x02\xff").kind, Kind::Binary);
    }

    #[test]
    fn lane_names_become_one_safe_segment() {
        assert_eq!(sanitize_lane("console:main"), "console_main");
        assert_eq!(sanitize_lane("../../etc"), "_.._etc");
        assert_eq!(sanitize_lane(".."), "lane");
    }

    #[test]
    fn materializes_builds_blocks_and_cleans_up() {
        let cache = tempfile::TempDir::new().unwrap();
        let dir = AttachmentDir::new(cache.path(), "th_demo");
        let files = dir
            .materialize(vec![PNG.to_vec(), b"line with ``` inside\n".to_vec()])
            .unwrap();
        assert_eq!(files.len(), 2);
        assert!(files[0].path.exists() && files[0].path.extension().unwrap() == "png");
        assert!(
            files[0]
                .path
                .starts_with(cache.path().join("attachments/th_demo"))
        );

        let (text, blocks) = build_prompt("look", &files, true);
        assert_eq!(blocks.len(), 1);
        assert!(matches!(&blocks[0], ContentBlock::Image(i) if i.mime_type == "image/png"));
        assert!(text.contains("[附件图片: "));
        assert!(text.contains("````attachment\nline with ``` inside\n````"));

        let (text, blocks) = build_prompt("look", &files, false);
        assert!(blocks.is_empty());
        assert!(text.contains(&format!("({} bytes)]", PNG.len())));

        let path = dir.path().to_path_buf();
        drop(dir);
        assert!(!path.exists());
        assert!(!cache.path().join("attachments/th_demo").exists());
    }

    #[test]
    fn large_text_and_pdf_are_referenced_by_path_only() {
        let cache = tempfile::TempDir::new().unwrap();
        let dir = AttachmentDir::new(cache.path(), "l");
        let big = "x".repeat(INLINE_TEXT_MAX + 1).into_bytes();
        let files = dir
            .materialize(vec![big, b"%PDF-1.4 body".to_vec()])
            .unwrap();
        let (text, _) = build_prompt("", &files, true);
        assert!(!text.contains("```"));
        assert!(text.contains("application/pdf)]"));
        assert!(image_capable(
            &serde_json::json!({"agentCapabilities": {"promptCapabilities": {"image": true}}})
        ));
        assert!(!image_capable(&serde_json::json!({})));
    }
}
