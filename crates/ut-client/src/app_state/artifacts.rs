//! `产物与文件` in the `活页`: the files a thread produced or mentioned, a browser over the project's
//! bound directory, and a preview of whichever file the owner picks.
//!
//! Only this machine's disk is read: a project directory that lives on another node is reported as
//! such rather than listed. Reads are bounded (directory listings capped, text previews truncated at
//! [`PREVIEW_TEXT_LIMIT`], HTML at the existing 2 MiB limit), paths with `..` are refused, and browsing
//! never climbs above the root it started from.

use std::collections::BTreeSet;
use std::io::Read as _;
use std::path::{Component as PathComponent, Path, PathBuf};

use super::{DesktopAppState, DesktopRoute, InspectorState, ThreadArtifactTab, ToastTone};
use super::{has_html_extension, read_local_html_preview};
use crate::platform;

/// Text-like previews stop here (the rest is cut, with a notice).
pub const PREVIEW_TEXT_LIMIT: u64 = 256 * 1024;
/// An SVG is drawn only when it fits whole within this.
const SVG_LIMIT: u64 = 1024 * 1024;
/// Rows a single directory listing shows.
const LIST_LIMIT: usize = 2_000;
/// Build output, VCS, and agent harness internals: big, noisy, never what the owner is looking for.
const NOISY_DIRS: [&str; 6] = [
    ".git",
    "target",
    "node_modules",
    ".next",
    "dist",
    ".system_generated",
];
/// Extensions the thread scan treats as file path mentions (used both for clickable links in chat
/// and for scanning thread artifacts).
const ARTIFACT_EXTS: [&str; 28] = [
    "html", "htm", "md", "markdown", "png", "jpg", "jpeg", "webp", "gif", "svg", "pdf", "docx",
    "xlsx", "pptx", "json", "yaml", "yml", "toml", "rs", "ts", "tsx", "js", "css", "txt", "sh",
    "sql", "py", "csv",
];

fn is_noisy_path(path: &Path) -> bool {
    path.components().any(|c| match c {
        PathComponent::Normal(s) => s.to_str().is_some_and(|name| NOISY_DIRS.contains(&name)),
        _ => false,
    })
}

fn is_code_filename(name_lower: &str) -> bool {
    matches!(
        name_lower,
        "makefile"
            | "gnumakefile"
            | "dockerfile"
            | "justfile"
            | "procfile"
            | "rakefile"
            | "gemfile"
            | "podfile"
            | "vagrantfile"
            | "cmakelists.txt"
            | ".gitignore"
            | ".gitattributes"
            | ".gitmodules"
            | ".dockerignore"
            | ".editorconfig"
            | ".npmrc"
            | ".nvmrc"
            | ".yarnrc"
            | ".prettierrc"
            | ".eslintrc"
            | ".env"
    ) || name_lower.starts_with(".env.")
        || name_lower.starts_with(".eslintrc.")
        || name_lower.starts_with(".prettierrc.")
}

/// How a file previews.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Html,
    Markdown,
    Image,
    Svg,
    Code,
    Text,
    Other,
}

impl FileKind {
    pub fn of(path: &Path) -> Self {
        let name_lower = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if is_code_filename(&name_lower) {
            return Self::Code;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        match ext.as_str() {
            "html" | "htm" => Self::Html,
            "md" | "markdown" => Self::Markdown,
            "png" | "jpg" | "jpeg" | "webp" | "gif" => Self::Image,
            "svg" => Self::Svg,
            "rs" | "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" | "css" | "scss"
            | "sass" | "less" | "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat" | "cmd" | "sql"
            | "py" | "pyi" | "go" | "swift" | "kt" | "kts" | "java" | "c" | "h" | "cc" | "cpp"
            | "cxx" | "hpp" | "hh" | "cs" | "rb" | "php" | "lua" | "zig" | "vue" | "svelte"
            | "astro" | "dart" | "r" | "m" | "mm" | "pl" | "ex" | "exs" | "erl" | "hs" | "ml"
            | "scala" | "clj" | "groovy" | "gradle" | "cmake" | "mk" | "nix" | "tf" | "tfvars"
            | "proto" | "graphql" | "gql" | "wasm" | "wat" | "json" | "jsonc" | "jsonl"
            | "yaml" | "yml" | "toml" | "xml" | "plist" | "lock" | "ini" | "cfg" | "conf"
            | "env" | "properties" => Self::Code,
            "txt" | "log" | "csv" | "tsv" | "" => Self::Text,
            _ => Self::Other,
        }
    }

    pub const fn is_code(self) -> bool {
        matches!(self, Self::Code)
    }

    /// Short badge for a row.
    pub fn badge(self) -> &'static str {
        match self {
            Self::Html => "HTML",
            Self::Markdown => "MD",
            Self::Image | Self::Svg => "图片",
            Self::Code => "代码",
            Self::Text => "文本",
            Self::Other => "文件",
        }
    }
}

/// One row of a listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub kind: FileKind,
}

impl FileEntry {
    fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        Some(Self {
            path: path.to_string_lossy().into_owned(),
            name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string_lossy().into_owned()),
            is_dir: meta.is_dir(),
            size: meta.is_file().then_some(meta.len()),
            kind: FileKind::of(path),
        })
    }
}

/// HTML preview width: fit the `活页`, a desktop page, or a phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HtmlViewport {
    #[default]
    Fit,
    Desktop,
    Mobile,
}

impl HtmlViewport {
    /// Fixed width (pt) of the page, `None` = fill the `活页`.
    pub const fn width(self) -> Option<f32> {
        match self {
            Self::Fit => None,
            Self::Desktop => Some(1280.0),
            Self::Mobile => Some(390.0),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Fit => "自适应",
            Self::Desktop => "1280px",
            Self::Mobile => "390px",
        }
    }
}

/// What a preview shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewBody {
    Html(String),
    Markdown {
        text: String,
        truncated: bool,
    },
    /// Drawn from its path.
    Image,
    Svg(String),
    Text {
        text: String,
        truncated: bool,
    },
    Unsupported,
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePreview {
    pub path: String,
    /// Optional `?query` / `#fragment` preserved for HTML preview links (Issue #483).
    pub url_suffix: Option<String>,
    pub name: String,
    pub kind: FileKind,
    pub size: u64,
    pub body: PreviewBody,
}

/// The browser's place: which root, which directory under it, the name filter, and the open preview.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArtifactBrowser {
    pub root: Option<String>,
    pub dir: Option<String>,
    pub filter: String,
    pub entries: Vec<FileEntry>,
    pub list_error: Option<String>,
    pub preview: Option<FilePreview>,
    pub html_viewport: HtmlViewport,
    /// Code and config files are hidden by default in `活页 · 产物与文件` so deliverables stay prominent.
    pub show_code_files: bool,
    /// Bumped by `刷新` so the HTML view reloads.
    pub reload_tick: u64,
}

/// A path the browser may touch: absolute, no `..`, no URL or network share.
fn safe_path(raw: &str) -> Result<PathBuf, String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return Err("路径为空或含控制字符".to_owned());
    }
    if platform::has_url_scheme(raw) || platform::is_rejected_unc_path(raw) {
        return Err("只浏览本机文件，不打开 URL 或网络共享路径".to_owned());
    }
    let p = Path::new(raw);
    if !p.is_absolute() {
        return Err(format!("不是绝对路径：{raw}"));
    }
    if p.components()
        .any(|c| matches!(c, PathComponent::ParentDir))
    {
        return Err("路径含 ..，已拒绝".to_owned());
    }
    Ok(p.to_path_buf())
}

/// Lists `dir`: directories first, then files, by name; noisy build / VCS directories skipped.
pub fn list_dir(dir: &Path) -> Result<Vec<FileEntry>, String> {
    let read = std::fs::read_dir(dir).map_err(|e| format!("无法读取目录：{e}"))?;
    let mut out: Vec<FileEntry> = read
        .filter_map(Result::ok)
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name != ".DS_Store" && !NOISY_DIRS.contains(&name.as_ref())
        })
        .filter_map(|e| FileEntry::of(&e.path()))
        .collect();
    out.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out.truncate(LIST_LIMIT);
    Ok(out)
}

fn read_capped(path: &Path, limit: u64) -> Result<(String, bool), String> {
    let file = std::fs::File::open(path).map_err(|e| format!("无法打开文件：{e}"))?;
    let mut buf = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("读取失败：{e}"))?;
    let truncated = buf.len() as u64 > limit;
    buf.truncate(limit as usize);
    Ok((String::from_utf8_lossy(&buf).into_owned(), truncated))
}

/// Extracts `?query` and/or `#fragment` from a `file://` URL or HTML path (e.g. `report.html#ch2`).
pub(super) fn extract_url_suffix(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let from_file_url = trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("file://"));
    let body = if from_file_url {
        &trimmed[7..]
    } else {
        trimmed
    };
    let q_idx = if from_file_url { body.find('?') } else { None };
    let h_idx = body.find('#');
    let start = match (q_idx, h_idx) {
        (Some(q), Some(h)) => Some(q.min(h)),
        (Some(q), None) => Some(q),
        (None, Some(h)) => Some(h),
        (None, None) => None,
    }?;
    let suffix = &body[start..];
    (!suffix.is_empty()).then(|| suffix.to_owned())
}

/// Reads `raw` for the preview pane, within the limits above.
pub fn read_preview(raw: &str) -> FilePreview {
    let suffix = extract_url_suffix(raw);
    let normalized = if raw
        .trim()
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("file://"))
        || suffix.is_some()
    {
        normalize_file_target(raw).unwrap_or_else(|| raw.trim().to_owned())
    } else {
        raw.trim().to_owned()
    };
    let path = PathBuf::from(&normalized);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| normalized.clone());
    let kind = FileKind::of(&path);
    let mut preview = FilePreview {
        path: normalized.clone(),
        url_suffix: (kind == FileKind::Html).then_some(suffix).flatten(),
        name,
        kind,
        size: 0,
        body: PreviewBody::Unsupported,
    };
    let path = match safe_path(&normalized) {
        Ok(p) => p,
        Err(e) => {
            preview.body = PreviewBody::Error(e);
            return preview;
        }
    };
    let meta = match std::fs::metadata(&path) {
        Ok(m) if m.is_file() => m,
        Ok(_) => {
            preview.body = PreviewBody::Error("不是常规文件".to_owned());
            return preview;
        }
        Err(e) => {
            preview.body = PreviewBody::Error(format!("文件不存在或无法访问：{e}"));
            return preview;
        }
    };
    preview.size = meta.len();
    preview.body = match kind {
        FileKind::Html if has_html_extension(&path) => match read_local_html_preview(&normalized) {
            Ok(html) => PreviewBody::Html(html),
            Err(e) => PreviewBody::Error(e),
        },
        FileKind::Html => PreviewBody::Unsupported,
        FileKind::Image => PreviewBody::Image,
        FileKind::Svg if meta.len() <= SVG_LIMIT => match read_capped(&path, SVG_LIMIT) {
            Ok((text, _)) => PreviewBody::Svg(text),
            Err(e) => PreviewBody::Error(e),
        },
        FileKind::Markdown => match read_capped(&path, PREVIEW_TEXT_LIMIT) {
            Ok((text, truncated)) => PreviewBody::Markdown { text, truncated },
            Err(e) => PreviewBody::Error(e),
        },
        FileKind::Code | FileKind::Text | FileKind::Svg => {
            match read_capped(&path, PREVIEW_TEXT_LIMIT) {
                Ok((text, truncated)) => PreviewBody::Text { text, truncated },
                Err(e) => PreviewBody::Error(e),
            }
        }
        FileKind::Other => PreviewBody::Unsupported,
    };
    preview
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decodes `%XX` UTF-8 escapes in a file URI or Markdown link path (`%20`, Chinese filenames).
fn percent_decode(raw: &str) -> String {
    if !raw.contains('%') {
        return raw.to_owned();
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Strips a `file://` / `file://localhost` prefix, `#L10-L20` / `#anchor` fragment, `:line[:col]`
/// suffix, and `%XX` escapes into a local path candidate. Rejects remote hosts, non-file URL
/// schemes, control characters, UNC shares, and `..` traversal.
pub fn normalize_file_target(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    if s.is_empty() || s.chars().any(char::is_control) {
        return None;
    }
    let from_file_url = if let Some(rest) = s
        .strip_prefix("file://localhost/")
        .or_else(|| s.strip_prefix("file://LOCALHOST/"))
    {
        s = rest;
        true
    } else if let Some(rest) = s.strip_prefix("file:///") {
        s = rest;
        true
    } else if let Some(rest) = s.strip_prefix("file://") {
        // `file://host/path` (non-empty host other than localhost) is a remote share — reject.
        if !rest.starts_with('/') {
            return None;
        }
        s = rest;
        true
    } else {
        false
    };

    if !from_file_url && (platform::has_url_scheme(s) || platform::is_rejected_unc_path(s)) {
        return None;
    }

    // Strip `#L10-L20` / `#section` fragment (and `?query` on file:// URIs).
    if let Some((head, _)) = s.split_once('#') {
        s = head;
    }
    if from_file_url && let Some((head, _)) = s.split_once('?') {
        s = head;
    }

    let decoded = if from_file_url || s.contains('%') {
        percent_decode(s)
    } else {
        s.to_owned()
    };

    // Re-attach the leading `/` stripped from `file:///` unless it is a Windows drive (`C:/...`).
    let mut path_str = if from_file_url {
        let bytes = decoded.as_bytes();
        let win_drive = bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'/' || bytes[2] == b'\\');
        if win_drive || decoded.starts_with('/') {
            decoded
        } else {
            format!("/{decoded}")
        }
    } else {
        decoded
    };

    // Strip `:12` / `:12:3` line/column suffixes.
    while let Some((head, tail)) = path_str.rsplit_once(':') {
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            path_str = head.to_owned();
        } else {
            break;
        }
    }

    let trimmed = path_str.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_control)
        || platform::is_rejected_unc_path(trimmed)
        || Path::new(trimmed)
            .components()
            .any(|c| matches!(c, PathComponent::ParentDir))
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn push_artifact_candidate(raw: &str, out: &mut Vec<String>) {
    let cleaned = raw.trim().trim_end_matches(['.', ',', ':', '!', '?', '*']);
    let Some(norm) = normalize_file_target(cleaned) else {
        return;
    };
    let Some((_, ext)) = norm.rsplit_once('.') else {
        return;
    };
    if norm.len() < 3
        || norm.contains("://")
        || !ARTIFACT_EXTS.contains(&ext.to_ascii_lowercase().as_str())
    {
        return;
    }
    if !out.iter().any(|x| x == &norm) {
        out.push(norm);
    }
}

/// Extracts Markdown link destinations `[label](dest)` so paths containing spaces, `#L10-L20`, or
/// `%XX` escapes survive token splitting.
fn extract_markdown_link_targets(text: &str, out: &mut Vec<String>) {
    let mut rest = text;
    while let Some(open) = rest.find("](") {
        rest = &rest[open + 2..];
        let (dest, after) = if let Some(inner) = rest.strip_prefix('<') {
            let Some(end) = inner.find('>') else {
                continue;
            };
            (&inner[..end], &inner[end + 1..])
        } else {
            let Some(end) = rest.find(')') else {
                continue;
            };
            let slice = &rest[..end];
            // Strip optional `"title"` suffix when separated by whitespace before a quote.
            let dest = slice
                .split_once(" \"")
                .or_else(|| slice.split_once(" '"))
                .map_or(slice, |(d, _)| d);
            (dest, &rest[end + 1..])
        };
        if !dest.contains('\n') {
            push_artifact_candidate(dest, out);
        }
        rest = after;
    }
}

/// Path-looking tokens in free text that end in an artifact extension (`report.html`,
/// `` `src/a.rs:12` ``, `file:///tmp/x.png`, `[W50.md](file:///tmp/W50.md#L1-L5)`); line/fragment
/// suffixes and trailing punctuation dropped.
pub fn extract_path_mentions(text: &str) -> Vec<String> {
    const SEPARATORS: &[char] = &[
        '`', '"', '\'', '(', ')', '[', ']', '{', '}', '<', '>', ',', ';', '|', '，', '。', '；',
        '：', '、', '（', '）', '「', '」', '【', '】', '《', '》', '“', '”', '‘', '’',
    ];
    let mut out: Vec<String> = Vec::new();
    extract_markdown_link_targets(text, &mut out);
    for token in text.split(|c: char| c.is_whitespace() || SEPARATORS.contains(&c)) {
        push_artifact_candidate(token, &mut out);
    }
    out
}

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
enum CachedEntryKind {
    Missing,
    File,
    Dir,
}

const STAT_CACHE_TTL: Duration = Duration::from_secs(2);
const STAT_CACHE_MAX_ENTRIES: usize = 2_048;

fn stat_cache() -> &'static Mutex<HashMap<PathBuf, (Instant, CachedEntryKind)>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Instant, CachedEntryKind)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Clears the bounded local-path stat cache (called after tool completions, lane switches, or
/// manual workspace refreshes so newly created files resolve immediately).
pub(super) fn invalidate_artifact_stat_cache() {
    if let Ok(mut map) = stat_cache().lock() {
        map.clear();
    }
}

fn cached_entry_kind(path: &Path) -> CachedEntryKind {
    // Keep unit tests deterministic when creating/removing temp paths under the same name.
    if cfg!(test) {
        return if path.is_dir() {
            CachedEntryKind::Dir
        } else if path.is_file() {
            CachedEntryKind::File
        } else {
            CachedEntryKind::Missing
        };
    }
    let now = Instant::now();
    if let Ok(map) = stat_cache().lock()
        && let Some((ts, kind)) = map.get(path)
        && now.saturating_duration_since(*ts) <= STAT_CACHE_TTL
    {
        return *kind;
    }
    let kind = match std::fs::metadata(path) {
        Ok(m) if m.is_dir() => CachedEntryKind::Dir,
        Ok(m) if m.is_file() => CachedEntryKind::File,
        _ => CachedEntryKind::Missing,
    };
    if let Ok(mut map) = stat_cache().lock() {
        if map.len() >= STAT_CACHE_MAX_ENTRIES {
            map.clear();
        }
        map.insert(path.to_path_buf(), (now, kind));
    }
    kind
}

/// Resolves `raw` against `bases` to an existing local filesystem entry (file or directory).
/// Handles `file://` URLs, `#L10-L20` fragments, `%XX` escapes, `~/…`, and relative paths.
/// `..` is never followed.
fn resolve_local_entry(raw: &str, bases: &[PathBuf]) -> Option<(PathBuf, CachedEntryKind)> {
    let norm = normalize_file_target(raw)?;
    let p = Path::new(&norm);
    if p.is_absolute() {
        let kind = cached_entry_kind(p);
        return (!matches!(kind, CachedEntryKind::Missing)).then(|| (p.to_path_buf(), kind));
    }
    if let Some(rest) = norm.strip_prefix("~/") {
        let home = std::env::var_os("HOME").map(PathBuf::from)?;
        let full = home.join(rest);
        let kind = cached_entry_kind(&full);
        return (!matches!(kind, CachedEntryKind::Missing)).then_some((full, kind));
    }
    for b in bases {
        let f = b.join(p);
        let kind = cached_entry_kind(&f);
        if !matches!(kind, CachedEntryKind::Missing) {
            return Some((f, kind));
        }
    }
    None
}

/// `raw` as an existing local file: absolute as is, `~/…` under home, else under the first `bases`
/// entry that has it. `..` is never followed.
pub fn resolve_mention(raw: &str, bases: &[PathBuf]) -> Option<PathBuf> {
    resolve_local_entry(raw, bases)
        .filter(|(_, kind)| matches!(kind, CachedEntryKind::File))
        .map(|(p, _)| p)
}

impl DesktopAppState {
    /// Local directories the active context is bound to: the active project's (or the active thread's
    /// project's) dirs and the thread's workdir, those that exist on this machine.
    pub(crate) fn artifact_bases(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        let project = self.active_project().or_else(|| {
            self.active_thread()
                .and_then(|t| t.project_id.as_ref())
                .and_then(|id| self.session.store.projects.get(id))
        });
        let mut push = |raw: &str| {
            if let Ok(p) = safe_path(raw)
                && matches!(cached_entry_kind(&p), CachedEntryKind::Dir)
                && !out.contains(&p)
            {
                out.push(p);
            }
        };
        if let Some(p) = project {
            for d in &p.dirs {
                push(&d.path);
            }
        }
        if let Some(w) = self.active_thread().and_then(|t| t.workdir.as_ref()) {
            push(&w.path);
        }
        out
    }

    /// Directories the browser can open here, `(label, path)`: the context's own, else (on `主对话`)
    /// every project's local directory as a quick jump.
    pub fn artifact_roots(&self) -> Vec<(String, String)> {
        let own = self.artifact_bases();
        if !own.is_empty() {
            return own
                .into_iter()
                .map(|p| {
                    let label = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| p.to_string_lossy().into_owned());
                    (label, p.to_string_lossy().into_owned())
                })
                .collect();
        }
        let mut out = Vec::new();
        for p in self.session.store.projects_sorted() {
            for d in &p.dirs {
                if let Ok(path) = safe_path(&d.path)
                    && path.is_dir()
                    && !out.iter().any(|(_, x): &(String, String)| x == &d.path)
                {
                    out.push((p.name.clone(), d.path.clone()));
                }
            }
        }
        out
    }

    /// Bound directories of the active context that are not on this machine (on a node elsewhere).
    pub fn remote_artifact_dirs(&self) -> Vec<String> {
        let project = self.active_project().or_else(|| {
            self.active_thread()
                .and_then(|t| t.project_id.as_ref())
                .and_then(|id| self.session.store.projects.get(id))
        });
        project
            .map(|p| {
                p.dirs
                    .iter()
                    .filter(|d| !Path::new(&d.path).is_dir())
                    .map(|d| d.path.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// All non-noisy local files the active thread produced or mentioned, newest mention first.
    fn lane_artifacts_all(&self) -> Vec<FileEntry> {
        if !matches!(
            self.route,
            DesktopRoute::MainChat
                | DesktopRoute::Project {
                    mode: super::ProjectMode::Thread,
                    ..
                }
        ) {
            return Vec::new();
        }
        let bases = self.artifact_bases();
        let mut raw: Vec<String> = Vec::new();
        for item in self
            .session
            .store
            .items_for_lane(&self.active_lane)
            .iter()
            .rev()
        {
            if let Some(tool) = &item.tool {
                raw.extend(tool.locations.iter().map(|l| l.path.clone()));
                if let Some(d) = &tool.diff {
                    raw.extend(d.files.iter().map(|f| f.path.clone()));
                }
                for s in [&tool.input_summary, &tool.output_summary]
                    .into_iter()
                    .flatten()
                {
                    raw.extend(extract_path_mentions(s));
                }
            }
            if let Some(text) = &item.text {
                raw.extend(extract_path_mentions(text));
            }
        }
        let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
        raw.iter()
            .filter_map(|r| resolve_mention(r, &bases))
            .filter(|p| !is_noisy_path(p))
            .filter(|p| seen.insert(p.clone()))
            .filter_map(|p| FileEntry::of(&p))
            .filter(|e| !e.is_dir)
            .collect()
    }

    /// Files the active thread produced or mentioned (tool locations and diffs, tool summaries,
    /// message text) that exist on this machine, newest mention first. Code files are hidden by
    /// default unless `artifact_browser.show_code_files` is enabled.
    pub fn lane_artifacts(&self) -> Vec<FileEntry> {
        let show_code = self.artifact_browser.show_code_files;
        self.lane_artifacts_all()
            .into_iter()
            .filter(|e| show_code || !e.kind.is_code())
            .collect()
    }

    /// Count of code files currently filtered out of `lane_artifacts()`.
    pub fn hidden_lane_code_count(&self) -> usize {
        if self.artifact_browser.show_code_files {
            return 0;
        }
        self.lane_artifacts_all()
            .into_iter()
            .filter(|e| e.kind.is_code())
            .count()
    }

    /// Opens `产物与文件` in the `活页`, at the context's first directory unless one is already open.
    pub fn open_files_inspector(&mut self) {
        self.inspector = Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Files));
        let roots = self.artifact_roots();
        let still_valid = self
            .artifact_browser
            .root
            .as_ref()
            .is_some_and(|r| roots.iter().any(|(_, p)| p == r) || Path::new(r).is_dir());
        if !still_valid {
            self.artifact_browser = super::ArtifactBrowser {
                html_viewport: self.artifact_browser.html_viewport,
                show_code_files: self.artifact_browser.show_code_files,
                ..Default::default()
            };
            if let Some((_, first)) = roots.first() {
                self.browse_root(first.clone());
            }
        }
    }

    /// Browses `root` from its top.
    pub fn browse_root(&mut self, root: String) {
        self.artifact_browser.root = Some(root.clone());
        self.artifact_browser.filter.clear();
        self.browse_dir(root);
    }

    /// Lists `dir` (which must be the root or under it).
    pub fn browse_dir(&mut self, dir: String) {
        let Some(root) = self.artifact_browser.root.clone() else {
            return;
        };
        let (Ok(dir_path), Ok(root_path)) = (safe_path(&dir), safe_path(&root)) else {
            self.artifact_browser.list_error = Some("路径非法，已拒绝".to_owned());
            return;
        };
        if !dir_path.starts_with(&root_path) {
            self.artifact_browser.list_error = Some("只能浏览项目目录以内".to_owned());
            return;
        }
        self.artifact_browser.preview = None;
        match list_dir(&dir_path) {
            Ok(entries) => {
                self.artifact_browser.entries = entries;
                self.artifact_browser.list_error = None;
            }
            Err(e) => {
                self.artifact_browser.entries.clear();
                self.artifact_browser.list_error = Some(e);
            }
        }
        self.artifact_browser.dir = Some(dir);
    }

    /// `↑ 上一级`, never above the root.
    pub fn browse_up(&mut self) {
        let (Some(root), Some(dir)) = (
            self.artifact_browser.root.clone(),
            self.artifact_browser.dir.clone(),
        ) else {
            return;
        };
        if dir == root {
            return;
        }
        if let Some(parent) = Path::new(&dir).parent() {
            let parent = parent.to_string_lossy().into_owned();
            if Path::new(&parent).starts_with(&root) {
                self.browse_dir(parent);
            }
        }
    }

    /// Re-reads the current directory (files the agent just wrote).
    pub fn refresh_file_listing(&mut self) {
        if let Some(dir) = self.artifact_browser.dir.clone() {
            self.browse_dir(dir);
        }
    }

    /// Browses the directory holding `file` (a thread artifact outside the project directory).
    pub fn browse_containing_dir(&mut self, file: &str) {
        if let Some(parent) = Path::new(file).parent() {
            self.browse_root(parent.to_string_lossy().into_owned());
        }
    }

    pub fn set_file_filter(&mut self, filter: String) {
        self.artifact_browser.filter = filter;
    }

    pub fn set_show_code_files(&mut self, show: bool) {
        self.artifact_browser.show_code_files = show;
    }

    pub fn toggle_show_code_files(&mut self) {
        self.artifact_browser.show_code_files = !self.artifact_browser.show_code_files;
    }

    /// The current directory's entries matching the name filter. Code files are hidden by default
    /// when no search query is typed unless `show_code_files` is enabled; typing a filter query
    /// searches across all files so specific source files remain reachable.
    pub fn visible_file_entries(&self) -> Vec<FileEntry> {
        let f = self.artifact_browser.filter.trim().to_lowercase();
        let show_code = self.artifact_browser.show_code_files || !f.is_empty();
        self.artifact_browser
            .entries
            .iter()
            .filter(|e| {
                (show_code || e.is_dir || !e.kind.is_code())
                    && (f.is_empty() || e.name.to_lowercase().contains(&f))
            })
            .cloned()
            .collect()
    }

    /// Count of code files currently filtered out of `visible_file_entries()`.
    pub fn hidden_dir_code_count(&self) -> usize {
        if self.artifact_browser.show_code_files || !self.artifact_browser.filter.trim().is_empty()
        {
            return 0;
        }
        self.artifact_browser
            .entries
            .iter()
            .filter(|e| !e.is_dir && e.kind.is_code())
            .count()
    }

    /// Breadcrumbs from the root to the current directory: `(label, path)`.
    pub fn file_breadcrumbs(&self) -> Vec<(String, String)> {
        let (Some(root), Some(dir)) = (
            self.artifact_browser.root.as_ref(),
            self.artifact_browser.dir.as_ref(),
        ) else {
            return Vec::new();
        };
        let root_path = Path::new(root);
        let label = root_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| root.clone());
        let mut out = vec![(label, root.clone())];
        if let Ok(rest) = Path::new(dir).strip_prefix(root_path) {
            let mut acc = root_path.to_path_buf();
            for part in rest.components() {
                acc.push(part);
                out.push((
                    part.as_os_str().to_string_lossy().into_owned(),
                    acc.to_string_lossy().into_owned(),
                ));
            }
        }
        out
    }

    /// Opens `path` in the preview pane (the `产物与文件` tab).
    pub fn open_file_preview(&mut self, path: String) {
        self.inspector = Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Files));
        let preview = read_preview(&path);
        if let super::PreviewBody::Error(e) = &preview.body {
            self.push_toast(e.clone(), ToastTone::Danger);
        }
        self.artifact_browser.preview = Some(preview);
        self.artifact_browser.reload_tick += 1;
    }

    /// Handles a clicked Markdown link (`file://…`, local path, relative path against `base_file`
    /// or the context's directories, or external `http`/`https`/`mailto` URL).
    pub fn open_markdown_link(
        &mut self,
        raw: &str,
        base_file: Option<&str>,
        spawn_os_process: bool,
    ) -> bool {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return false;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("mailto:")
        {
            if !platform::can_open_in_os_browser(trimmed) {
                self.push_toast(
                    format!("不允许打开不安全的链接：{trimmed}"),
                    ToastTone::Danger,
                );
                return false;
            }
            if spawn_os_process && let Err(err) = platform::open_in_os_browser(trimmed) {
                self.push_toast(err.to_string(), ToastTone::Danger);
                return false;
            }
            return true;
        }

        let mut bases = Vec::new();
        if let Some(base) = base_file
            && let Some(parent) = Path::new(base).parent()
            && parent.is_dir()
        {
            bases.push(parent.to_path_buf());
        }
        for b in self.artifact_bases() {
            if !bases.contains(&b) {
                bases.push(b);
            }
        }

        if let Some((resolved, kind)) = resolve_local_entry(trimmed, &bases) {
            let abs = resolved.to_string_lossy().into_owned();
            if matches!(kind, CachedEntryKind::Dir) {
                self.open_files_inspector();
                self.browse_root(abs);
            } else {
                let target = if has_html_extension(&resolved)
                    && let Some(suffix) = extract_url_suffix(trimmed)
                {
                    format!("{abs}{suffix}")
                } else {
                    abs
                };
                self.open_file_preview(target);
            }
            return true;
        }

        if !lower.starts_with("file://") && platform::has_url_scheme(trimmed) {
            self.push_toast(format!("不支持打开此类链接：{trimmed}"), ToastTone::Danger);
        } else {
            self.push_toast(format!("本机找不到文件：{trimmed}"), ToastTone::Danger);
        }
        false
    }

    /// `← 返回列表`.
    pub fn close_file_preview(&mut self) {
        self.artifact_browser.preview = None;
    }

    /// `刷新`: reads the previewed file again (and reloads the page).
    pub fn reload_file_preview(&mut self) {
        if let Some(path) = self
            .artifact_browser
            .preview
            .as_ref()
            .map(|p| p.path.clone())
        {
            self.artifact_browser.preview = Some(read_preview(&path));
            self.artifact_browser.reload_tick += 1;
        }
    }

    pub fn set_html_viewport(&mut self, viewport: HtmlViewport) {
        self.artifact_browser.html_viewport = viewport;
    }

    /// `在 Finder 中显示`: selects the file in the OS file manager.
    pub fn reveal_in_file_manager(&mut self, path: &str, spawn_os_process: bool) -> bool {
        let target = match safe_path(path) {
            Ok(p) if p.exists() => p,
            Ok(_) => {
                self.push_toast(format!("文件不存在：{path}"), ToastTone::Danger);
                return false;
            }
            Err(e) => {
                self.push_toast(e, ToastTone::Danger);
                return false;
            }
        };
        if spawn_os_process && let Err(err) = platform::reveal_in_file_manager(&target) {
            self.push_toast(err.to_string(), ToastTone::Danger);
            return false;
        }
        self.push_toast(
            format!("已在文件管理器中显示：{}", target.display()),
            ToastTone::Positive,
        );
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn mentions_pick_paths_with_artifact_extensions() {
        let text = "写好了 `reports/audit.html`，另见 /tmp/x/out.png、src/main.rs:42 和 \
                    file:///var/a.md。不是：v1.2 版本, example.com, notes.";
        let found = extract_path_mentions(text);
        assert_eq!(
            found,
            [
                "reports/audit.html",
                "/tmp/x/out.png",
                "src/main.rs",
                "/var/a.md"
            ]
        );
    }

    #[test]
    fn listing_puts_dirs_first_and_skips_noisy_dirs() {
        let dir = TempDir::new().unwrap();
        for d in ["b-dir", "target", "node_modules", ".git", "a-dir"] {
            std::fs::create_dir(dir.path().join(d)).unwrap();
        }
        std::fs::write(dir.path().join("Z.md"), "# z").unwrap();
        std::fs::write(dir.path().join("index.html"), "<p>x</p>").unwrap();
        let names: Vec<_> = list_dir(dir.path())
            .unwrap()
            .into_iter()
            .map(|e| (e.name, e.is_dir))
            .collect();
        assert_eq!(
            names,
            [
                ("a-dir".to_owned(), true),
                ("b-dir".to_owned(), true),
                ("index.html".to_owned(), false),
                ("Z.md".to_owned(), false),
            ]
        );
    }

    #[test]
    fn previews_read_by_kind_within_limits() {
        let dir = TempDir::new().unwrap();
        let md = dir.path().join("readme.md");
        std::fs::write(&md, "# 标题\n正文").unwrap();
        let p = read_preview(&md.to_string_lossy());
        assert_eq!(p.kind, FileKind::Markdown);
        assert!(
            matches!(p.body, PreviewBody::Markdown { ref text, truncated: false } if text.starts_with("# 标题"))
        );

        let big = dir.path().join("big.rs");
        std::fs::write(&big, "x".repeat(PREVIEW_TEXT_LIMIT as usize + 10)).unwrap();
        let p = read_preview(&big.to_string_lossy());
        assert!(
            matches!(p.body, PreviewBody::Text { ref text, truncated: true } if text.len() == PREVIEW_TEXT_LIMIT as usize)
        );

        let html = dir.path().join("page.html");
        std::fs::write(&html, "<h1>hi</h1>").unwrap();
        assert!(matches!(
            read_preview(&html.to_string_lossy()).body,
            PreviewBody::Html(_)
        ));

        let png = dir.path().join("shot.png");
        std::fs::write(&png, [0u8; 8]).unwrap();
        assert_eq!(
            read_preview(&png.to_string_lossy()).body,
            PreviewBody::Image
        );

        // Relative paths, `..` and missing files are refused.
        assert!(matches!(
            read_preview("rel/x.md").body,
            PreviewBody::Error(_)
        ));
        let climb = format!("{}/../x.md", dir.path().display());
        assert!(matches!(read_preview(&climb).body, PreviewBody::Error(_)));
        let missing = dir.path().join("nope.md");
        assert!(matches!(
            read_preview(&missing.to_string_lossy()).body,
            PreviewBody::Error(_)
        ));
    }

    #[test]
    fn mentions_resolve_against_bases_and_never_climb() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("out")).unwrap();
        std::fs::write(dir.path().join("out/r.html"), "x").unwrap();
        let bases = vec![dir.path().to_path_buf()];
        assert_eq!(
            resolve_mention("out/r.html", &bases),
            Some(dir.path().join("out/r.html"))
        );
        assert_eq!(resolve_mention("../out/r.html", &bases), None);
        assert_eq!(resolve_mention("out/missing.html", &bases), None);
    }

    #[test]
    fn browser_stays_inside_its_root_and_filters_by_name() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/a.md"), "a").unwrap();
        std::fs::write(dir.path().join("report.html"), "<p/>").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "n").unwrap();
        let mut app = DesktopAppState::new_connected_demo();
        let root = dir.path().to_string_lossy().into_owned();
        app.browse_root(root.clone());
        assert_eq!(app.visible_file_entries().len(), 3);
        app.set_file_filter("REP".into());
        let names: Vec<_> = app
            .visible_file_entries()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, ["report.html"]);
        app.set_file_filter(String::new());

        let sub = dir.path().join("sub").to_string_lossy().into_owned();
        app.browse_dir(sub.clone());
        assert_eq!(app.visible_file_entries()[0].name, "a.md");
        let crumbs: Vec<_> = app.file_breadcrumbs().into_iter().map(|(l, _)| l).collect();
        assert_eq!(crumbs.last().map(String::as_str), Some("sub"));
        app.browse_up();
        assert_eq!(app.artifact_browser.dir.as_deref(), Some(root.as_str()));
        app.browse_up();
        assert_eq!(
            app.artifact_browser.dir.as_deref(),
            Some(root.as_str()),
            "not above the root"
        );
        // Outside the root is refused.
        app.browse_dir("/".into());
        assert_eq!(app.artifact_browser.dir.as_deref(), Some(root.as_str()));
        assert!(app.artifact_browser.list_error.is_some());

        app.open_file_preview(
            dir.path()
                .join("report.html")
                .to_string_lossy()
                .into_owned(),
        );
        assert!(matches!(
            app.artifact_browser.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Html(_))
        ));
        app.close_file_preview();
        assert!(app.artifact_browser.preview.is_none());
    }

    #[test]
    fn markdown_links_strip_fragments_percent_decode_and_open_in_inspector() {
        let dir = TempDir::new().unwrap();
        let md = dir.path().join("W50 周报.md");
        let html = dir.path().join("summary.html");
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let linked = sub.join("detail.md");
        std::fs::write(&md, "# 周报\n[detail](sub/detail.md#L1-L2)").unwrap();
        std::fs::write(&html, "<h1>OK</h1>").unwrap();
        std::fs::write(&linked, "## 细项").unwrap();

        let encoded_md = format!(
            "file://{}/W50%20%E5%91%A8%E6%8A%A5.md#L10-L20",
            dir.path().display()
        );
        let msg = format!(
            "请看 [W50 周报]({encoded_md}) 和 [报告](file://{}/summary.html#top)",
            dir.path().display()
        );
        let mentions = extract_path_mentions(&msg);
        assert!(mentions.contains(&md.to_string_lossy().into_owned()));
        assert!(mentions.contains(&html.to_string_lossy().into_owned()));

        let mut app = DesktopAppState::new_connected_demo();
        // Clicking a file:// URL with percent-encoding and #L10-L20 opens Markdown in 活页.
        assert!(app.open_markdown_link(&encoded_md, None, false));
        assert_eq!(
            app.inspector,
            Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Files))
        );
        assert!(matches!(
            app.artifact_browser.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Markdown { text, .. }) if text.contains("# 周报")
        ));

        // Clicking a relative link inside the previewed Markdown resolves against base_file.
        assert!(app.open_markdown_link("sub/detail.md#L1-L2", Some(&md.to_string_lossy()), false,));
        assert!(matches!(
            app.artifact_browser.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Markdown { text, .. }) if text.contains("## 细项")
        ));

        // Clicking an HTML file:// link opens HTML in 活页 and bumps reload_tick.
        let tick_before = app.artifact_browser.reload_tick;
        let html_uri = format!("file://{}", html.display());
        assert!(app.open_markdown_link(&html_uri, None, false));
        assert!(app.artifact_browser.reload_tick > tick_before);
        assert!(matches!(
            app.artifact_browser.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Html(h)) if h.contains("<h1>OK</h1>")
        ));

        // External https link validates cleanly without spawning in tests.
        assert!(app.open_markdown_link("https://example.com/docs", None, false));
        // Unsafe scheme and `..` traversal are rejected.
        assert!(!app.open_markdown_link("javascript:alert(1)", None, false));
        assert!(!app.open_markdown_link("../secret.env", Some(&md.to_string_lossy()), false));
        // In-doc anchor is ignored quietly.
        assert!(!app.open_markdown_link("#section-1", None, false));
    }

    #[test]
    fn code_files_and_internal_paths_are_filtered_by_default_with_opt_in_toggle() {
        let dir = TempDir::new().unwrap();
        let sub = dir.path().join("docs");
        let sys_gen = dir.path().join(".system_generated/steps/1");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&sys_gen).unwrap();

        let report = dir.path().join("report.html");
        let notes = dir.path().join("notes.md");
        let deck = dir.path().join("brief.pdf");
        let main_rs = dir.path().join("main.rs");
        let cargo_toml = dir.path().join("Cargo.toml");
        let cargo_lock = dir.path().join("Cargo.lock");
        let makefile = dir.path().join("Makefile");
        let gitignore = dir.path().join(".gitignore");
        let sys_out = sys_gen.join("output.txt");

        for f in [
            &report,
            &notes,
            &deck,
            &main_rs,
            &cargo_toml,
            &cargo_lock,
            &makefile,
            &gitignore,
            &sys_out,
        ] {
            std::fs::write(f, "x").unwrap();
        }

        // FileKind classifies code/config/build files as Code, deliverables as non-Code.
        assert!(FileKind::of(&main_rs).is_code());
        assert!(FileKind::of(&cargo_toml).is_code());
        assert!(FileKind::of(&cargo_lock).is_code());
        assert!(FileKind::of(&makefile).is_code());
        assert!(FileKind::of(&gitignore).is_code());
        assert!(!FileKind::of(&report).is_code());
        assert!(!FileKind::of(&notes).is_code());
        assert!(!FileKind::of(&deck).is_code());

        let mut app = DesktopAppState::new_connected_demo();
        let root = dir.path().to_string_lossy().into_owned();
        app.browse_root(root);

        // Directory browser hides code files by default while keeping dirs and non-code files.
        let default_names: Vec<_> = app
            .visible_file_entries()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(
            default_names,
            ["docs", "brief.pdf", "notes.md", "report.html"]
        );
        assert_eq!(app.hidden_dir_code_count(), 5);

        // Typing a search query still finds matching code files.
        app.set_file_filter("main".into());
        let search_names: Vec<_> = app
            .visible_file_entries()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(search_names, ["main.rs"]);
        assert_eq!(app.hidden_dir_code_count(), 0);
        app.set_file_filter(String::new());

        // Toggling show_code_files reveals code files in the directory listing.
        app.toggle_show_code_files();
        assert!(app.artifact_browser.show_code_files);
        assert_eq!(app.hidden_dir_code_count(), 0);
        assert!(
            app.visible_file_entries()
                .iter()
                .any(|e| e.name == "main.rs")
        );
        app.toggle_show_code_files();
        assert!(!app.artifact_browser.show_code_files);

        // Mentioned thread artifacts hide code files and `.system_generated` dumps by default,
        // while keeping HTML/MD/PDF deliverables.
        app.open_main_chat();
        app.set_composer_draft(format!(
            "产物：{}、{}、{}；源码：{}、{}；内部：{}",
            report.display(),
            notes.display(),
            deck.display(),
            main_rs.display(),
            cargo_toml.display(),
            sys_out.display(),
        ));
        assert!(app.submit_composer());
        let lane_default: Vec<_> = app.lane_artifacts().into_iter().map(|e| e.name).collect();
        assert_eq!(lane_default, ["report.html", "notes.md", "brief.pdf"]);
        assert_eq!(app.hidden_lane_code_count(), 2);

        // Toggling show_code_files reveals code mentions in lane_artifacts, still skipping `.system_generated`.
        app.toggle_show_code_files();
        let lane_all: Vec<_> = app.lane_artifacts().into_iter().map(|e| e.name).collect();
        assert_eq!(
            lane_all,
            [
                "report.html",
                "notes.md",
                "brief.pdf",
                "main.rs",
                "Cargo.toml"
            ]
        );
        assert_eq!(app.hidden_lane_code_count(), 0);
    }
}
