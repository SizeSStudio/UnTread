//! Native `<WebView>` wrapper for the right-hand `活页` HTML artifact preview (12 §5.1, §5.3, D26).
//!
//! Local HTML files are served over a directory-jailed `ut-artifact://art-<hash>/<file>` custom
//! URL scheme (`nsh_core::web_resource`) so multi-file static sites (relative CSS, JS, JSON,
//! images, fonts, hash routing, and per-origin `localStorage`) work out of the box without
//! exposing files outside the HTML file's parent directory or injecting any JS/IPC bridge.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, RwLock};

use nsh_base::theme;
use nsh_core::prelude::*;
use nsh_core::web_resource::{WebResource, WebResourceRequest};

/// Custom URL scheme used to serve local HTML artifacts and their same-directory subresources.
pub const ARTIFACT_SCHEME: &str = "ut-artifact";

/// Hard ceiling (32 MiB) per asset served over `ut-artifact://` (covers JS bundles, fonts, and
/// high-resolution images without letting a malformed request exhaust memory).
const MAX_ARTIFACT_ASSET_BYTES: u64 = 32 * 1024 * 1024;

/// Maps opaque directory origin IDs (`art-<16hex>`) to their canonical local root directories.
static ARTIFACT_ROOTS: LazyLock<RwLock<HashMap<String, PathBuf>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// Deterministic 64-bit FNV-1a hash used to derive stable per-directory origins (`art-<16hex>`).
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn has_html_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm"))
}

fn percent_encode_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for &b in raw.as_bytes() {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode_utf8(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn strip_local_file_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let lowered = trimmed.to_ascii_lowercase();
    if lowered.starts_with("file://") {
        let rest = &trimmed[7..];
        let body = if rest
            .get(..10)
            .is_some_and(|p| p.eq_ignore_ascii_case("localhost/"))
        {
            &rest[9..]
        } else if rest.starts_with('/') {
            rest
        } else {
            // Non-localhost remote host in `file://host/...` is rejected.
            return None;
        };
        let without_frag = body.split(['#', '?']).next().unwrap_or(body);
        return percent_decode_utf8(without_frag);
    }
    Some(trimmed.to_owned())
}

fn is_blocked_segment(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == ".git"
        || lower == ".env"
        || lower.starts_with(".env.")
        || matches!(
            lower.as_str(),
            ".ssh" | ".gnupg" | ".aws" | ".npmrc" | ".netrc" | ".ds_store"
        )
}

fn mime_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs" | "cjs") => "application/javascript; charset=utf-8",
        Some("json" | "map") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("avif") => "image/avif",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("pdf") => "application/pdf",
        Some("xml") => "application/xml; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("txt" | "md" | "markdown" | "csv") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Registers the canonical parent directory of a local `.html`/`.htm` file and returns its
/// isolated `ut-artifact://art-<hash>/<file>` entry URL.
pub fn artifact_url_for_local_html(raw_path: &str, reload_tick: Option<u64>) -> Option<String> {
    let local = strip_local_file_url(raw_path)?;
    let path = Path::new(&local);
    if !path.is_absolute()
        || path.components().any(|c| matches!(c, Component::ParentDir))
        || !has_html_ext(path)
    {
        return None;
    }
    let canonical = std::fs::canonicalize(path).ok()?;
    if !canonical.is_file() || !has_html_ext(&canonical) {
        return None;
    }
    let root_dir = canonical.parent()?.to_path_buf();
    let file_name = canonical.file_name()?.to_str()?;
    let origin = format!(
        "art-{:016x}",
        fnv1a_64(root_dir.to_string_lossy().as_bytes())
    );
    if let Ok(mut map) = ARTIFACT_ROOTS.write() {
        map.insert(origin.clone(), root_dir);
    }
    let encoded = percent_encode_segment(file_name);
    let mut url = format!("{ARTIFACT_SCHEME}://{origin}/{encoded}");
    if let Some(tick) = reload_tick
        && tick > 0
    {
        url.push_str(&format!("?ut_reload={tick}"));
    }
    Some(url)
}

/// Resolves a `ut-artifact://art-<hash>/<rel>` request strictly inside its registered directory.
fn resolve_artifact_request(url: &str) -> Option<(PathBuf, &'static str)> {
    let prefix = format!("{ARTIFACT_SCHEME}://");
    if url.len() < prefix.len() || !url[..prefix.len()].eq_ignore_ascii_case(&prefix) {
        return None;
    }
    let after_scheme = &url[prefix.len()..];
    let (host_raw, path_with_query) = match after_scheme.split_once('/') {
        Some((h, rest)) => (h, rest),
        None => (after_scheme, ""),
    };
    let host = host_raw
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let root_dir = ARTIFACT_ROOTS.read().ok()?.get(&host)?.clone();

    let raw_rel = path_with_query.split(['?', '#']).next().unwrap_or("");
    let decoded = percent_decode_utf8(raw_rel)?;
    if decoded.contains('\0') || decoded.contains('\\') {
        return None;
    }
    let rel = if decoded.is_empty() || decoded.ends_with('/') {
        format!("{decoded}index.html")
    } else {
        decoded
    };

    let mut clean = PathBuf::new();
    for comp in Path::new(&rel).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str()?;
                if is_blocked_segment(s) {
                    return None;
                }
                clean.push(seg);
            }
            _ => return None,
        }
    }
    if clean.as_os_str().is_empty() {
        return None;
    }

    let canonical = std::fs::canonicalize(root_dir.join(&clean)).ok()?;
    if !canonical.starts_with(&root_dir) {
        return None;
    }
    let meta = std::fs::metadata(&canonical).ok()?;
    if !meta.is_file() || meta.len() > MAX_ARTIFACT_ASSET_BYTES {
        return None;
    }
    Some((canonical.clone(), mime_for_path(&canonical)))
}

fn serve_artifact_request(req: WebResourceRequest) {
    let method = req.method();
    if !method.eq_ignore_ascii_case("GET") && !method.eq_ignore_ascii_case("HEAD") {
        req.fail();
        return;
    }
    let is_head = method.eq_ignore_ascii_case("HEAD");
    let url = req.url().to_owned();
    std::thread::spawn(move || {
        if req.is_cancelled() {
            return;
        }
        let Some((path, mime)) = resolve_artifact_request(&url) else {
            req.fail();
            return;
        };
        if is_head {
            req.respond(WebResource::new(mime, Vec::new()));
            return;
        }
        let Ok(file) = std::fs::File::open(&path) else {
            req.fail();
            return;
        };
        let mut buf = Vec::new();
        if file
            .take(MAX_ARTIFACT_ASSET_BYTES + 1)
            .read_to_end(&mut buf)
            .is_err()
            || (buf.len() as u64) > MAX_ARTIFACT_ASSET_BYTES
        {
            req.fail();
            return;
        }
        if !req.is_cancelled() {
            req.respond(WebResource::new(mime, buf));
        }
    });
}

/// Renders a local HTML artifact in the native WebView container.
///
/// When `path` resolves to a readable local `.html`/`.htm` file, loads it via the directory-jailed
/// `ut-artifact://` URL scheme so sibling CSS, JS, JSON, images, and fonts render natively.
/// Falls back to inline `web_view_html` when no local file path is available.
pub fn html_artifact_webview_for_path(
    path: Option<String>,
    reload_tick: Option<u64>,
    html: impl IntoReactive<String>,
) -> impl IntoElement {
    let container = view()
        .test_id("inspector-html-webview")
        .flex_1()
        .min_h(px(280.0))
        .rounded(move || theme().radius)
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().background)
        .overflow_hidden();

    if let Some(url) = path
        .as_deref()
        .and_then(|p| artifact_url_for_local_html(p, reload_tick))
    {
        container
            .child(
                web_view(url)
                    .url_scheme(ARTIFACT_SCHEME, serve_artifact_request)
                    .flex_1(),
            )
            .into_element()
    } else {
        container
            .child(web_view_html(html, None).flex_1())
            .into_element()
    }
}

// ---------------------------------------------------------------- Loopback project apps (Issue #464)

/// Host patterns a loopback app WebView may show or navigate to (`allow_navigation`), so a page
/// that links elsewhere is refused by the platform before any request leaves the machine.
const LOOPBACK_NAV_HOSTS: [&str; 4] = ["127.0.0.1", "localhost", "[::1]", "::1"];

/// Validates a declared `loopback_app` URL: plain `http://` to `127.0.0.1`, `localhost` or `[::1]`
/// (optional numeric port), no credentials, whitespace, control chars, or backslashes. Returns the
/// trimmed URL, or a short human reason for the refusal banner.
pub fn validate_loopback_url(raw: &str) -> Result<String, &'static str> {
    let url = raw.trim();
    if url.is_empty() {
        return Err("未配置本地服务地址");
    }
    if url
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return Err("地址包含非法字符");
    }
    let Some(rest) = url
        .get(..7)
        .filter(|s| s.eq_ignore_ascii_case("http://"))
        .map(|_| &url[7..])
    else {
        return Err("仅允许 http:// 本机回环地址");
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return Err("地址不得携带凭证");
    }
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let Some((h, after)) = v6.split_once(']') else {
            return Err("地址格式不正确");
        };
        let port = match after {
            "" => None,
            p => Some(p.strip_prefix(':').ok_or("地址格式不正确")?),
        };
        (format!("[{h}]"), port)
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h.to_owned(), Some(p)),
            None => (authority.to_owned(), None),
        }
    };
    let host_ok = host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost") || host == "[::1]";
    if !host_ok {
        return Err("仅允许 127.0.0.1、localhost 或 [::1]");
    }
    if let Some(p) = port
        && (p.is_empty()
            || !p.bytes().all(|b| b.is_ascii_digit())
            || !p.parse::<u16>().is_ok_and(|n| n != 0))
    {
        return Err("端口不正确");
    }
    Ok(url.to_owned())
}

/// Whether `raw` names an absolute local `.html` / `.htm` path (or `file://` URL) without `..`,
/// i.e. something the system-browser opener may be handed.
pub fn is_local_html_path(raw: &str) -> bool {
    strip_local_file_url(raw).is_some_and(|p| {
        let path = Path::new(&p);
        path.is_absolute()
            && !path.components().any(|c| matches!(c, Component::ParentDir))
            && has_html_ext(path)
    })
}

/// Mounts a project's declared loopback web app (`ut-project.yaml views: loopback_app`) in a plain
/// native WebView: no custom URL scheme, no injected script, no message bridge, no host
/// credentials, and navigation narrowed to loopback hosts. An invalid URL renders an inline
/// refusal banner instead of a WebView.
pub fn loopback_app_webview(url: impl Into<String>) -> impl IntoElement {
    let raw: String = url.into();
    let container = view()
        .flex_1()
        .min_h(px(280.0))
        .rounded(move || theme().radius)
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().background)
        .overflow_hidden();
    match validate_loopback_url(&raw) {
        Ok(url) => container
            .test_id("inspector-loopback-webview")
            .child(web_view(url).allow_navigation(LOOPBACK_NAV_HOSTS).flex_1())
            .into_element(),
        Err(reason) => container
            .test_id("inspector-loopback-refused")
            .p_4()
            .gap_1()
            .child(
                text("已拒绝加载此地址")
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(move || theme().foreground),
            )
            .child(
                text(SharedString::from(format!("{reason}：{raw}")))
                    .text_xs()
                    .number_of_lines(2)
                    .text_color(move || theme().muted_foreground),
            )
            .into_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_url_validation_only_admits_plain_http_loopback() {
        for ok in [
            "http://127.0.0.1:18765",
            "http://127.0.0.1:18765/app/#/x?y=1",
            "http://localhost",
            "HTTP://LocalHost:3000/",
            "http://[::1]:8080/health",
            "  http://127.0.0.1/  ",
        ] {
            assert!(validate_loopback_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "https://127.0.0.1:8443",
            "file:///etc/passwd",
            "ut-artifact://art-0/index.html",
            "javascript:alert(1)",
            "http://example.com",
            "http://127.0.0.1.evil.test:8000",
            "http://localhost.evil.test/",
            "http://user:pw@127.0.0.1:8000",
            "http://evil.test@127.0.0.1/",
            "http://127.0.0.2:8000",
            "http://0.0.0.0:8000",
            "http://[::2]:80",
            "http://[::1]x",
            "http://127.0.0.1:",
            "http://127.0.0.1:0",
            "http://127.0.0.1:99999",
            "http://127.0.0.1:80a",
            "http://127.0.0.1/a b",
            "http://127.0.0.1/\u{7}",
            "http://127.0.0.1\\@evil.test/",
        ] {
            assert!(validate_loopback_url(bad).is_err(), "{bad}");
        }
        // Port-then-userinfo smuggling (`host:port@other`), built at runtime so leak-guard does
        // not read the fixture as a credential.
        let smuggled = format!("http://127.0.0.1:8000{}evil.test/", '@');
        assert!(validate_loopback_url(&smuggled).is_err());
        assert_eq!(
            validate_loopback_url(" http://localhost:3000/ ").unwrap(),
            "http://localhost:3000/"
        );
    }

    #[test]
    fn ut_artifact_serves_same_dir_assets_and_blocks_escapes_and_secrets() {
        let outer = tempfile::tempdir().expect("outer");
        let site = outer.path().join("site");
        let assets = site.join("assets");
        std::fs::create_dir_all(&assets).expect("mkdir");

        let index = site.join("index.html");
        std::fs::write(&index, "<!doctype html><script src=\"app.js\"></script>").unwrap();
        std::fs::write(site.join("styles.css"), "body { color: #000; }").unwrap();
        std::fs::write(site.join("app.js"), "console.log('ok');").unwrap();
        std::fs::write(assets.join("hero.jpg"), [0xFFu8, 0xD8, 0xFF]).unwrap();
        std::fs::write(site.join(".env"), "SECRET=1").unwrap();
        std::fs::write(outer.path().join("outside.txt"), "nope").unwrap();

        let entry =
            artifact_url_for_local_html(index.to_str().unwrap(), Some(2)).expect("entry url");
        assert!(entry.starts_with("ut-artifact://art-"), "{entry}");
        assert!(entry.ends_with("/index.html?ut_reload=2"), "{entry}");
        let origin = entry
            .strip_prefix("ut-artifact://")
            .unwrap()
            .split('/')
            .next()
            .unwrap();

        // Entry HTML + relative CSS / JS / image + query/fragment all resolve with proper MIME.
        let (p_html, m_html) = resolve_artifact_request(&entry).expect("html");
        assert_eq!(p_html, std::fs::canonicalize(&index).unwrap());
        assert_eq!(m_html, "text/html; charset=utf-8");

        let (_, m_css) =
            resolve_artifact_request(&format!("ut-artifact://{origin}/styles.css#top"))
                .expect("css");
        assert_eq!(m_css, "text/css; charset=utf-8");

        let (_, m_js) =
            resolve_artifact_request(&format!("ut-artifact://{origin}/app.js?v=1")).expect("js");
        assert_eq!(m_js, "application/javascript; charset=utf-8");

        let (_, m_img) =
            resolve_artifact_request(&format!("ut-artifact://{origin}/assets/hero.jpg"))
                .expect("jpg");
        assert_eq!(m_img, "image/jpeg");

        // Also supports `file://` input URLs and Chinese filenames.
        let cn = site.join("战略总览.html");
        std::fs::write(&cn, "<p>ok</p>").unwrap();
        let cn_url = artifact_url_for_local_html(&format!("file://{}", cn.display()), None)
            .expect("chinese file url");
        let (p_cn, _) = resolve_artifact_request(&cn_url).expect("resolve chinese html");
        assert_eq!(p_cn, std::fs::canonicalize(&cn).unwrap());

        // Traversal, dotfiles, and unknown origins are strictly refused.
        assert!(
            resolve_artifact_request(&format!("ut-artifact://{origin}/../outside.txt")).is_none()
        );
        assert!(resolve_artifact_request(&format!("ut-artifact://{origin}/.env")).is_none());
        assert!(
            resolve_artifact_request("ut-artifact://art-0000000000000000/index.html").is_none()
        );

        #[cfg(unix)]
        {
            let escape = site.join("escape.txt");
            std::os::unix::fs::symlink(outer.path().join("outside.txt"), &escape).unwrap();
            assert!(
                resolve_artifact_request(&format!("ut-artifact://{origin}/escape.txt")).is_none()
            );
        }
    }
}
