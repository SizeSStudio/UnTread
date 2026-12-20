//! Native `<WebView>` wrapper for the right-hand `活页` HTML artifact preview (12 §5.1, §5.3, D26, Issue #483).
//!
//! Local HTML files are served over a process-local, token-isolated loopback HTTP/1.1 static server
//! (`http://127.0.0.1:<ephemeral_port>/s/<128bit_token>/<rel_path>`) instead of a custom URL scheme
//! so macOS WKWebView (and Linux/Windows WebViews) treat the page as a real trustworthy origin:
//! - `<script type="module">`, relative `fetch()`, `localStorage`, external CDNs, `#hash`, and `?query`
//!   all work identically to a desktop browser.
//! - Large single-file HTML reports (3–64 MiB with embedded base64 images/data) stream directly from
//!   disk in 64 KiB chunks with zero multi-megabyte heap copies.
//! - Cross-directory relative assets (`../assets/...`, `../shared.css`) resolve cleanly inside the
//!   resolved project/bundle jail root while hard-blocking escapes above the jail, symlinks outside
//!   the jail, and dotfiles/secrets (`.git`, `.env`, `.ssh`, `secrets.env`, `ut.db`).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read as _, Seek as _, SeekFrom, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nsh_base::theme;
use nsh_core::prelude::*;

/// Hard ceiling (64 MiB) per asset served over the local HTML preview server.
const MAX_ARTIFACT_ASSET_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum depth walked upward when detecting a project root marker (`.git`, `ut-project.yaml`, etc.).
const MAX_PROJECT_MARKER_DEPTH: usize = 6;

/// Maximum `../` parent climb depth permitted for standalone HTML bundles outside a project root.
const MAX_STANDALONE_PARENT_DEPTH: usize = 3;

/// Per-connection read/write timeout so idle sockets never linger.
const SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(5);

struct RootRegistry {
    by_token: HashMap<String, PathBuf>,
    by_root: HashMap<PathBuf, String>,
}

impl RootRegistry {
    fn new() -> Self {
        Self {
            by_token: HashMap::new(),
            by_root: HashMap::new(),
        }
    }
}

static ARTIFACT_ROOTS: LazyLock<RwLock<RootRegistry>> =
    LazyLock::new(|| RwLock::new(RootRegistry::new()));

static TOKEN_COUNTER: AtomicU64 = AtomicU64::new(1);

struct LocalHtmlServer {
    port: u16,
}

static LOCAL_HTML_SERVER: LazyLock<Result<LocalHtmlServer, String>> =
    LazyLock::new(start_local_html_server);

fn start_local_html_server() -> Result<LocalHtmlServer, String> {
    let listener =
        TcpListener::bind("127.0.0.1:0").map_err(|e| format!("无法启动本机 HTML 预览服务：{e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("无法获取本机预览端口：{e}"))?
        .port();
    std::thread::Builder::new()
        .name("ut-local-html-server".to_owned())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let _ = handle_http_connection(stream);
                });
            }
        })
        .map_err(|e| format!("无法启动预览监听线程：{e}"))?;
    Ok(LocalHtmlServer { port })
}

fn generate_random_token() -> String {
    let mut bytes = [0u8; 16];
    let got_os_entropy = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok();
    if !got_os_entropy {
        // Portable fallback (e.g. Windows): mix RandomState + clock + pid + counter.
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};
        let mut h1 = RandomState::new().build_hasher();
        let mut h2 = RandomState::new().build_hasher();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        h1.write_u128(nanos);
        h1.write_u64(seq);
        h1.write_u32(pid);
        h2.write_u64(seq.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        h2.write_u128(nanos.rotate_left(17));
        bytes[..8].copy_from_slice(&h1.finish().to_be_bytes());
        bytes[8..].copy_from_slice(&h2.finish().to_be_bytes());
    }
    let mut out = String::with_capacity(32);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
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

/// Strips `file://` / `file://localhost` and splits `(local_abs_path, optional_query_and_hash)`.
fn parse_local_html_input(raw: &str) -> Option<(String, Option<String>)> {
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
        let split_at = match (body.find('?'), body.find('#')) {
            (Some(q), Some(h)) => Some(q.min(h)),
            (Some(q), None) => Some(q),
            (None, Some(h)) => Some(h),
            (None, None) => None,
        };
        let (path_part, suffix) = match split_at {
            Some(idx) => (&body[..idx], Some(body[idx..].to_owned())),
            None => (body, None),
        };
        let decoded = percent_decode_utf8(path_part)?;
        return Some((decoded, suffix));
    }
    if let Some((head, frag)) = trimmed.split_once('#') {
        let suffix = format!("#{frag}");
        return Some((head.to_owned(), Some(suffix)));
    }
    Some((trimmed.to_owned(), None))
}

fn is_blocked_segment(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == ".git"
        || lower == ".env"
        || lower.starts_with(".env.")
        || matches!(
            lower.as_str(),
            ".ssh"
                | ".gnupg"
                | ".aws"
                | ".npmrc"
                | ".netrc"
                | ".ds_store"
                | "secrets.env"
                | "ut.db"
                | "ut.db-wal"
                | "ut.db-shm"
                | "sbot.db"
                | "id_rsa"
                | "id_ed25519"
        )
}

fn is_broad_system_or_home_root(dir: &Path) -> bool {
    let canon = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if canon.parent().is_none() {
        return true;
    }
    if let Some(s) = canon.to_str()
        && matches!(
            s,
            "/" | "/Users"
                | "/home"
                | "/tmp"
                | "/private"
                | "/private/tmp"
                | "/var"
                | "/private/var"
                | "/private/var/folders"
                | "/etc"
                | "/private/etc"
                | "/Applications"
                | "/Library"
                | "/System"
                | "/Volumes"
        )
    {
        return true;
    }
    if let Ok(temp) = std::fs::canonicalize(std::env::temp_dir())
        && (canon == temp || temp.starts_with(&canon))
    {
        return true;
    }
    if let Some(home) = std::env::var_os("HOME")
        .map(PathBuf::from)
        .and_then(|p| std::fs::canonicalize(p).ok())
    {
        if canon == home || home.starts_with(&canon) {
            return true;
        }
        for top in [
            "Downloads",
            "Desktop",
            "Documents",
            "Library",
            "Pictures",
            "Movies",
            "Music",
            ".config",
            ".local",
        ] {
            if canon == home.join(top) {
                return true;
            }
        }
    }
    false
}

fn has_project_marker(dir: &Path) -> bool {
    [
        ".git",
        "ut-project.yaml",
        "package.json",
        "Cargo.toml",
        "pyproject.toml",
        "go.mod",
        "vite.config.ts",
        "vite.config.js",
        "mkdocs.yml",
    ]
    .iter()
    .any(|m| dir.join(m).exists())
}

/// Estimates how many `../` levels the HTML file itself references (clamped to `0..=3`) by scanning
/// its leading 256 KiB. This keeps standalone single-file HTML tightly jailed to its own parent
/// directory while automatically allowing `../assets/` or `../shared.css` in multi-directory reports.
fn detect_parent_ref_depth(html_path: &Path) -> usize {
    let Ok(file) = std::fs::File::open(html_path) else {
        return 0;
    };
    let mut buf = Vec::new();
    if file.take(256 * 1024).read_to_end(&mut buf).is_err() {
        return 0;
    }
    let text = String::from_utf8_lossy(&buf);
    let mut max_depth = 0usize;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 3 <= bytes.len() {
        if &bytes[i..i + 3] == b"../" {
            let mut depth = 0usize;
            let mut j = i;
            while j + 3 <= bytes.len() && &bytes[j..j + 3] == b"../" {
                depth += 1;
                j += 3;
            }
            if depth > max_depth {
                max_depth = depth;
            }
            i = j;
        } else {
            i += 1;
        }
    }
    max_depth.min(MAX_STANDALONE_PARENT_DEPTH)
}

/// Resolves the tightest safe jail root directory containing `canonical_html`.
fn choose_html_jail_root(canonical_html: &Path, context_root: Option<&Path>) -> Option<PathBuf> {
    let parent = canonical_html.parent()?.to_path_buf();

    // 1. Explicit workspace / project root from the caller (e.g. `artifact_browser.root`).
    if let Some(hint) = context_root
        && let Ok(canon_hint) = std::fs::canonicalize(hint)
        && canon_hint.is_dir()
        && !is_broad_system_or_home_root(&canon_hint)
        && canonical_html.starts_with(&canon_hint)
    {
        return Some(canon_hint);
    }

    // 2. Nearest ancestor carrying a project marker (`.git`, `ut-project.yaml`, `package.json`, ...).
    let mut cur = parent.as_path();
    for _ in 0..=MAX_PROJECT_MARKER_DEPTH {
        if is_broad_system_or_home_root(cur) {
            break;
        }
        if has_project_marker(cur) {
            return Some(cur.to_path_buf());
        }
        let Some(next) = cur.parent() else {
            break;
        };
        cur = next;
    }

    // 3. Standalone bundle referencing `../`: climb only the detected depth while never reaching
    //    broad home/system/temp directories.
    let needed = detect_parent_ref_depth(canonical_html);
    if needed > 0 {
        let mut root = parent.clone();
        for _ in 0..needed {
            let Some(next) = root.parent() else {
                break;
            };
            if is_broad_system_or_home_root(next) {
                break;
            }
            root = next.to_path_buf();
        }
        return Some(root);
    }

    // 4. Standalone self-contained HTML: jail tightly to its parent directory.
    Some(parent)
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

fn register_root(root_dir: PathBuf) -> String {
    if let Ok(mut reg) = ARTIFACT_ROOTS.write() {
        if let Some(existing) = reg.by_root.get(&root_dir) {
            return existing.clone();
        }
        let token = generate_random_token();
        reg.by_token.insert(token.clone(), root_dir.clone());
        reg.by_root.insert(root_dir, token.clone());
        return token;
    }
    generate_random_token()
}

fn merge_query_and_fragment(suffix: Option<&str>, reload_tick: Option<u64>) -> String {
    let (raw_query, raw_frag) = match suffix.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => match s.split_once('#') {
            Some((before, frag)) => (
                before.strip_prefix('?').filter(|q| !q.is_empty()),
                Some(frag),
            ),
            None => (s.strip_prefix('?').filter(|q| !q.is_empty()), None),
        },
        None => (None, None),
    };
    let mut out = String::new();
    let reload = reload_tick
        .filter(|&t| t > 0)
        .map(|t| format!("ut_reload={t}"));
    match (raw_query, reload) {
        (Some(q), Some(r)) => out.push_str(&format!("?{q}&{r}")),
        (Some(q), None) => out.push_str(&format!("?{q}")),
        (None, Some(r)) => out.push_str(&format!("?{r}")),
        (None, None) => {}
    }
    if let Some(frag) = raw_frag {
        out.push('#');
        out.push_str(frag);
    }
    out
}

/// Registers the resolved jail root for a local `.html`/`.htm` file and returns its loopback HTTP
/// URL (`http://127.0.0.1:<port>/s/<token>/<rel_path>[?query][#hash]`).
pub fn local_html_url_for_path(
    raw_path: &str,
    url_suffix: Option<&str>,
    context_root: Option<&str>,
    reload_tick: Option<u64>,
) -> Result<String, String> {
    let server = LOCAL_HTML_SERVER.as_ref().map_err(Clone::clone)?;
    let (local, parsed_suffix) = parse_local_html_input(raw_path)
        .ok_or_else(|| "HTML 路径格式非法或包含不安全字符".to_owned())?;
    let path = Path::new(&local);
    if !path.is_absolute()
        || path.components().any(|c| matches!(c, Component::ParentDir))
        || !has_html_ext(path)
    {
        return Err("仅允许预览本地绝对路径 .html / .htm 文件".to_owned());
    }
    let canonical =
        std::fs::canonicalize(path).map_err(|e| format!("无法访问本地 HTML 文件：{e}"))?;
    if !canonical.is_file() || !has_html_ext(&canonical) {
        return Err("目标不是有效的 .html / .htm 常规文件".to_owned());
    }
    let ctx_path = context_root
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Path::new);
    let root_dir = choose_html_jail_root(&canonical, ctx_path)
        .ok_or_else(|| "无法确定 HTML 所在根目录".to_owned())?;
    let rel = canonical
        .strip_prefix(&root_dir)
        .map_err(|_| "HTML 文件不在安全根目录范围内".to_owned())?;
    let mut encoded_rel = String::new();
    for comp in rel.components() {
        let Component::Normal(seg) = comp else {
            return Err("HTML 相对路径非法".to_owned());
        };
        let s = seg
            .to_str()
            .ok_or_else(|| "HTML 文件名含非法 UTF-8".to_owned())?;
        if is_blocked_segment(s) {
            return Err("已拒绝访问敏感路径".to_owned());
        }
        if !encoded_rel.is_empty() {
            encoded_rel.push('/');
        }
        encoded_rel.push_str(&percent_encode_segment(s));
    }
    let token = register_root(root_dir);
    let effective_suffix = url_suffix
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(parsed_suffix.as_deref());
    let tail = merge_query_and_fragment(effective_suffix, reload_tick);
    Ok(format!(
        "http://127.0.0.1:{}/s/{token}/{encoded_rel}{tail}",
        server.port
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResolveError {
    NotFound,
    Forbidden,
    TooLarge,
}

/// Resolves `/s/<token>/<rel>` strictly inside the token's registered jail root, normalizing `..`
/// lexically within the jail and refusing any escape, symlink exit, or sensitive dotfile.
fn resolve_http_path(request_target: &str) -> Result<(PathBuf, &'static str, u64), ResolveError> {
    let path_only = request_target.split(['?', '#']).next().unwrap_or("");
    let rest = path_only
        .strip_prefix("/s/")
        .ok_or(ResolveError::NotFound)?;
    let (token, raw_rel) = match rest.split_once('/') {
        Some((t, r)) => (t, r),
        None => (rest, ""),
    };
    if token.is_empty() {
        return Err(ResolveError::Forbidden);
    }
    let root_dir = ARTIFACT_ROOTS
        .read()
        .ok()
        .and_then(|reg| reg.by_token.get(token).cloned())
        .ok_or(ResolveError::Forbidden)?;

    let decoded = percent_decode_utf8(raw_rel).ok_or(ResolveError::Forbidden)?;
    if decoded.contains('\0') || decoded.contains('\\') {
        return Err(ResolveError::Forbidden);
    }
    let rel = if decoded.is_empty() || decoded.ends_with('/') {
        format!("{decoded}index.html")
    } else {
        decoded
    };

    // Lexical normalization INSIDE the jail: `sub/../assets/x.png` -> `assets/x.png`, while any
    // `..` that tries to climb above the jail root is immediately rejected with 403 Forbidden.
    let mut stack: Vec<String> = Vec::new();
    for seg in rel.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if stack.pop().is_none() {
                return Err(ResolveError::Forbidden);
            }
            continue;
        }
        if is_blocked_segment(seg) {
            return Err(ResolveError::Forbidden);
        }
        stack.push(seg.to_owned());
    }
    if stack.is_empty() {
        stack.push("index.html".to_owned());
    }

    let mut candidate = root_dir.clone();
    for seg in &stack {
        candidate.push(seg);
    }
    let canonical = std::fs::canonicalize(&candidate).map_err(|_| ResolveError::NotFound)?;
    if !canonical.starts_with(&root_dir) {
        return Err(ResolveError::Forbidden);
    }
    // Check canonicalized relative segments as well (catches symlinks pointing to `.env` inside jail).
    if let Ok(canon_rel) = canonical.strip_prefix(&root_dir) {
        for comp in canon_rel.components() {
            if let Component::Normal(s) = comp
                && s.to_str().is_some_and(is_blocked_segment)
            {
                return Err(ResolveError::Forbidden);
            }
        }
    }
    let meta = std::fs::metadata(&canonical).map_err(|_| ResolveError::NotFound)?;
    if !meta.is_file() {
        return Err(ResolveError::NotFound);
    }
    if meta.len() > MAX_ARTIFACT_ASSET_BYTES {
        return Err(ResolveError::TooLarge);
    }
    Ok((canonical.clone(), mime_for_path(&canonical), meta.len()))
}

fn parse_byte_range(header: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = header.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start_s, end_s) = spec.split_once('-')?;
    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = start_s.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if end_s.is_empty() {
        total - 1
    } else {
        end_s.parse::<u64>().ok()?.min(total - 1)
    };
    (start <= end).then_some((start, end))
}

fn write_status_response(stream: &mut TcpStream, status: &str, body: &str) -> std::io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes())
}

fn handle_http_connection(mut stream: TcpStream) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(SOCKET_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_IO_TIMEOUT));
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line)? == 0 {
        return Ok(());
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    if method.is_empty() || target.is_empty() {
        return write_status_response(&mut stream, "400 Bad Request", "Bad Request");
    }

    let mut range_header: Option<String> = None;
    for _ in 0..64 {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("Range")
        {
            range_header = Some(v.trim().to_owned());
        }
    }

    if method.eq_ignore_ascii_case("OPTIONS") {
        return stream.write_all(
            b"HTTP/1.1 204 No Content\r\n\
              Access-Control-Allow-Origin: *\r\n\
              Access-Control-Allow-Methods: GET, HEAD, OPTIONS\r\n\
              Access-Control-Allow-Headers: *\r\n\
              Connection: close\r\n\r\n",
        );
    }

    let is_head = method.eq_ignore_ascii_case("HEAD");
    if !is_head && !method.eq_ignore_ascii_case("GET") {
        return write_status_response(&mut stream, "405 Method Not Allowed", "Method Not Allowed");
    }

    let (path, mime, total_len) = match resolve_http_path(target) {
        Ok(ok) => ok,
        Err(ResolveError::NotFound) => {
            return write_status_response(&mut stream, "404 Not Found", "Not Found");
        }
        Err(ResolveError::Forbidden) => {
            return write_status_response(&mut stream, "403 Forbidden", "Forbidden");
        }
        Err(ResolveError::TooLarge) => {
            return write_status_response(
                &mut stream,
                "413 Payload Too Large",
                "Asset exceeds 64 MiB limit",
            );
        }
    };

    let range = range_header
        .as_deref()
        .and_then(|h| parse_byte_range(h, total_len));
    let (status_line, start, content_len, content_range_hdr) = match range {
        Some((s, e)) => (
            "206 Partial Content",
            s,
            e - s + 1,
            format!("Content-Range: bytes {s}-{e}/{total_len}\r\n"),
        ),
        None => ("200 OK", 0, total_len, String::new()),
    };

    let headers = format!(
        "HTTP/1.1 {status_line}\r\n\
         Content-Type: {mime}\r\n\
         Content-Length: {content_len}\r\n\
         {content_range_hdr}\
         Accept-Ranges: bytes\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\r\n"
    );
    stream.write_all(headers.as_bytes())?;
    if is_head {
        return Ok(());
    }

    let mut file = std::fs::File::open(&path)?;
    if start > 0 {
        file.seek(SeekFrom::Start(start))?;
    }
    let mut limited = file.take(content_len);
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = limited.read(&mut buf)?;
        if n == 0 {
            break;
        }
        stream.write_all(&buf[..n])?;
    }
    Ok(())
}

/// Renders a local HTML artifact in the native WebView container with load diagnostics.
///
/// When `path` resolves to a readable local `.html`/`.htm` file, loads it via the process-local
/// token-isolated loopback HTTP server (`http://127.0.0.1:<port>/s/<token>/<rel>`) so sibling and
/// cross-directory (`../`) CSS/JS/JSON/images/fonts, ES modules, relative `fetch()`, `localStorage`,
/// external CDNs, Chinese paths, `#hash`, and >2 MiB single-file reports all render natively.
/// Falls back to inline `web_view_html` only when no local file path is available (e.g. remote hub).
pub fn html_artifact_webview_for_path(
    path: Option<String>,
    url_suffix: Option<String>,
    context_root: Option<String>,
    reload_tick: Option<u64>,
    html: impl IntoReactive<String>,
) -> impl IntoElement {
    let load_error = signal(Option::<String>::None);
    let is_loading = signal(false);

    let container = view()
        .test_id("inspector-html-webview")
        .flex_1()
        .min_h(px(280.0))
        .rounded(move || theme().radius)
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().background)
        .overflow_hidden();

    let resolved = path.as_deref().map(|p| {
        local_html_url_for_path(
            p,
            url_suffix.as_deref(),
            context_root.as_deref(),
            reload_tick,
        )
    });
    match resolved {
        Some(Ok(url)) => container
            .child(when(
                move || load_error.with(Option::is_some),
                move || {
                    view()
                        .test_id("inspector-html-webview-error")
                        .px_3()
                        .py_2()
                        .border_b_1()
                        .border_color(move || theme().border)
                        .bg(crate::ui::status_danger_soft)
                        .child(
                            text(move || {
                                SharedString::from(format!(
                                    "WebView 加载异常：{}（可点右上角「系统浏览器打开」兜底）",
                                    load_error.get().unwrap_or_default()
                                ))
                            })
                            .text_xs()
                            .text_color(crate::ui::status_danger_color),
                        )
                },
            ))
            .child(when(
                move || is_loading.get() && load_error.with(Option::is_none),
                || {
                    view()
                        .px_3()
                        .py_1()
                        .border_b_1()
                        .border_color(move || theme().border)
                        .bg(move || theme().card)
                        .child(
                            text("正在加载页面资源…")
                                .text_xs()
                                .text_color(move || theme().muted_foreground),
                        )
                },
            ))
            .child(
                web_view(url)
                    .on_load_start(move |_: &nsh_core::element::WebNavigation| {
                        is_loading.set(true);
                        load_error.set(None);
                    })
                    .on_load(move |_: &nsh_core::element::WebNavigation| {
                        is_loading.set(false);
                    })
                    .on_error(move |err: &str| {
                        is_loading.set(false);
                        load_error.set(Some(err.to_owned()));
                    })
                    .flex_1(),
            )
            .into_element(),
        // Remote-hub `ProjectView` pages carry hub-fetched HTML bytes whose `resolved_path` lives
        // on the remote node rather than local disk; fall back cleanly to inline `web_view_html`.
        Some(Err(_)) | None => container
            .child(web_view_html(html, None).flex_1())
            .into_element(),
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
    parse_local_html_input(raw).is_some_and(|(p, _)| {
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

    fn http_get(url: &str) -> (String, Vec<u8>) {
        let rest = url.strip_prefix("http://").expect("http url");
        let (addr, path_and_frag) = rest.split_once('/').expect("slash");
        let path = format!("/{}", path_and_frag.split('#').next().unwrap_or(""));
        let mut stream = TcpStream::connect(addr).expect("connect loopback");
        let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).expect("write");
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).expect("read");
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("http headers");
        let headers = String::from_utf8_lossy(&raw[..split]).into_owned();
        let body = raw[split + 4..].to_vec();
        (headers, body)
    }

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
        let smuggled = format!("http://127.0.0.1:8000{}evil.test/", '@');
        assert!(validate_loopback_url(&smuggled).is_err());
        assert_eq!(
            validate_loopback_url(" http://localhost:3000/ ").unwrap(),
            "http://localhost:3000/"
        );
    }

    #[test]
    fn loopback_html_server_serves_large_html_parent_assets_esm_chinese_and_blocks_escapes() {
        let outer = tempfile::tempdir().expect("outer");
        let project = outer.path().join("aa-report");
        let pages = project.join("pages");
        let shared = project.join("shared");
        std::fs::create_dir_all(&pages).expect("mkdir pages");
        std::fs::create_dir_all(&shared).expect("mkdir shared");

        // 1. Multi-directory HTML referencing `../shared/theme.css` + `<script type="module" src="../shared/app.mjs">`.
        let index = pages.join("香港AA交付总览.html");
        std::fs::write(
            &index,
            r#"<!doctype html><link rel="stylesheet" href="../shared/theme.css"><script type="module" src="../shared/app.mjs"></script>"#,
        )
        .unwrap();
        std::fs::write(shared.join("theme.css"), "body { color: #111; }").unwrap();
        std::fs::write(shared.join("app.mjs"), "export const ok = true;").unwrap();
        std::fs::write(project.join(".env"), "SECRET=1").unwrap();
        std::fs::write(outer.path().join("outside.txt"), "nope").unwrap();

        let entry = local_html_url_for_path(
            &format!("file://{}?mode=dark#chapter-2", index.display()),
            None,
            None,
            Some(3),
        )
        .expect("entry url");
        assert!(entry.starts_with("http://127.0.0.1:"), "{entry}");
        assert!(
            entry.contains("?mode=dark&ut_reload=3#chapter-2"),
            "{entry}"
        );

        let (hdr, body) = http_get(&entry);
        assert!(hdr.starts_with("HTTP/1.1 200 OK"), "{hdr}");
        assert!(hdr.contains("text/html; charset=utf-8"), "{hdr}");
        assert!(String::from_utf8_lossy(&body).contains("../shared/app.mjs"));

        // Extract `http://127.0.0.1:<port>/s/<token>` base.
        let base_end = entry.find("/pages/").expect("/pages/ in url");
        let base = &entry[..base_end];

        // Cross-directory `../shared/theme.css` & `../shared/app.mjs` resolve inside `aa-report` jail!
        let (hdr_css, body_css) = http_get(&format!("{base}/pages/../shared/theme.css"));
        assert!(hdr_css.starts_with("HTTP/1.1 200 OK"), "{hdr_css}");
        assert!(hdr_css.contains("text/css; charset=utf-8"), "{hdr_css}");
        assert_eq!(body_css, b"body { color: #111; }");

        let (hdr_mjs, _) = http_get(&format!("{base}/pages/../shared/app.mjs"));
        assert!(hdr_mjs.starts_with("HTTP/1.1 200 OK"), "{hdr_mjs}");
        assert!(
            hdr_mjs.contains("application/javascript; charset=utf-8"),
            "{hdr_mjs}"
        );

        // Escapes above jail root, dotfiles, and unknown tokens are strictly refused (403).
        let (hdr_escape, _) = http_get(&format!("{base}/pages/../../outside.txt"));
        assert!(hdr_escape.starts_with("HTTP/1.1 403"), "{hdr_escape}");

        let (hdr_env, _) = http_get(&format!("{base}/.env"));
        assert!(hdr_env.starts_with("HTTP/1.1 403"), "{hdr_env}");

        let (hdr_bad_tok, _) = http_get(&format!(
            "{}/s/00000000000000000000000000000000/index.html",
            &base[..base.find("/s/").unwrap()]
        ));
        assert!(hdr_bad_tok.starts_with("HTTP/1.1 403"), "{hdr_bad_tok}");

        // 2. Large (>2 MiB, e.g. 3.5 MiB) single-file HTML streams cleanly with HTTP 200.
        let big = project.join("large_report.html");
        let mut big_payload = b"<!doctype html><html><body>".to_vec();
        big_payload.resize(3_500_000, b'A');
        big_payload.extend_from_slice(b"</body></html>");
        std::fs::write(&big, &big_payload).unwrap();
        let big_url = local_html_url_for_path(big.to_str().unwrap(), None, None, None).unwrap();
        let (hdr_big, body_big) = http_get(&big_url);
        assert!(hdr_big.starts_with("HTTP/1.1 200 OK"), "{hdr_big}");
        assert_eq!(body_big.len(), big_payload.len());

        // 3. Symlink escaping the jail root is blocked with 403.
        #[cfg(unix)]
        {
            let escape_link = project.join("escape.txt");
            std::os::unix::fs::symlink(outer.path().join("outside.txt"), &escape_link).unwrap();
            let (hdr_sym, _) = http_get(&format!("{base}/escape.txt"));
            assert!(hdr_sym.starts_with("HTTP/1.1 403"), "{hdr_sym}");
        }
    }
}
