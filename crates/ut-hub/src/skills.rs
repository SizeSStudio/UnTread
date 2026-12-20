//! Local skills and MCP servers, read-only, for `Query::SkillsList`.
//!
//! Skills are `<dir>/SKILL.md` one level under each skills root: the project's `.agents/skills` and
//! `.claude/skills`, then the user's `~/.agents/skills`, `~/.claude/skills`,
//! `~/.gemini/antigravity/skills` and `~/.codex/skills`. A name found in several places is listed once,
//! from the first of those (project wins). MCP servers come from the same agents' config files; only
//! the name, the transport and whether it is on leave this module: never a command line, URL, header,
//! environment value or token.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde_json::Value;
use ut_protocol::api::views::{
    BrowserMcpEntryView, BrowserMcpStatusView, McpServerSummary, SkillEntry, SkillsListReply,
};

/// macOS TCC-protected directories under `$HOME` whose symlinks must not be followed by a
/// background `launchd` service unless explicitly opted in (`UT_ALLOW_TCC_SKILLS=1`), because
/// `stat()`/`open()` on them can trigger repeated macOS permission prompts or hang in `__open()`.
const MACOS_TCC_DIRS: &[&str] = &[
    "Documents",
    "Desktop",
    "Downloads",
    "Pictures",
    "Movies",
    "Music",
    "Library/Mobile Documents",
];

fn allow_tcc_skills() -> bool {
    std::env::var("UT_ALLOW_TCC_SKILLS")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"))
}

/// Checks whether a symlink target resolves inside a macOS TCC-protected user folder without
/// touching the filesystem target (no `stat`/`open`/`canonicalize` syscall).
pub(crate) fn is_tcc_protected_target(target: &Path, home: Option<&Path>) -> bool {
    let Some(home) = home else {
        return false;
    };
    let Ok(rel) = target.strip_prefix(home) else {
        return false;
    };
    MACOS_TCC_DIRS.iter().any(|dir| rel.starts_with(dir))
}

fn resolve_symlink_lexically(link_path: &Path, raw_target: PathBuf) -> PathBuf {
    let base = if raw_target.is_absolute() {
        raw_target
    } else {
        link_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(raw_target)
    };
    let mut normalized = PathBuf::new();
    for comp in base.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn should_skip_tcc_symlink(entry_path: &Path, home: Option<&Path>) -> bool {
    if !cfg!(target_os = "macos") || allow_tcc_skills() {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(entry_path) else {
        return false;
    };
    if !meta.file_type().is_symlink() {
        return false;
    }
    let Ok(raw_target) = std::fs::read_link(entry_path) else {
        return false;
    };
    let resolved = resolve_symlink_lexically(entry_path, raw_target);
    if is_tcc_protected_target(&resolved, home) {
        static WARNED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
        let set = WARNED.get_or_init(|| Mutex::new(HashSet::new()));
        if let Ok(mut guard) = set.lock()
            && guard.insert(entry_path.to_path_buf())
        {
            tracing::warn!(
                symlink = %entry_path.display(),
                "skipping skill symlink pointing into a macOS TCC-protected folder (set UT_ALLOW_TCC_SKILLS=1 to opt in)"
            );
        }
        return true;
    }
    false
}

/// At most this many skills are listed.
pub const MAX_SKILLS: usize = 256;
/// Only the head of each `SKILL.md` is read (frontmatter and first paragraph live there).
const HEAD_BYTES: u64 = 16 * 1024;
/// Agent config files larger than this are skipped rather than parsed.
const CONFIG_MAX_BYTES: u64 = 4 * 1024 * 1024;
const DESCRIPTION_MAX_CHARS: usize = 300;

/// `(source, root)` in priority order.
fn roots(
    home: Option<&Path>,
    project: Option<&Path>,
) -> Vec<(&'static str, &'static str, PathBuf)> {
    let mut out = Vec::new();
    if let Some(p) = project {
        out.push(("project", "project", p.join(".agents/skills")));
        out.push(("project", "project", p.join(".claude/skills")));
    }
    if let Some(h) = home {
        out.push(("global", "agents", h.join(".agents/skills")));
        out.push(("global", "claude", h.join(".claude/skills")));
        out.push((
            "global",
            "antigravity",
            h.join(".gemini/antigravity/skills"),
        ));
        out.push(("global", "codex", h.join(".codex/skills")));
    }
    out
}

/// Skills and MCP servers visible from `home` and the project at `project` (either may be absent or
/// missing on disk: nothing is listed for it).
pub fn discover(home: Option<&Path>, project: Option<&Path>) -> SkillsListReply {
    let mut skills: Vec<SkillEntry> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    'roots: for (scope, source, root) in roots(home, project) {
        let Ok(rd) = std::fs::read_dir(&root) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = rd
            .filter_map(Result::ok)
            .map(|e| e.path())
            // Skip macOS TCC-protected symlink targets before calling `is_dir()` (`stat`).
            .filter(|p| !should_skip_tcc_symlink(p, home))
            // Follows safe symlinked skill dirs (common for shared skill packs), one level only.
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            if skills.len() >= MAX_SKILLS {
                break 'roots;
            }
            let file = dir.join("SKILL.md");
            let Some(head) = read_head(&file) else {
                continue;
            };
            let fallback = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let (name, description) = parse_skill(&head, &fallback);
            if name.is_empty() || !seen.insert(name.to_lowercase()) {
                continue;
            }
            skills.push(SkillEntry {
                name,
                description,
                scope: scope.into(),
                path: dir.display().to_string(),
                source: Some(source.into()),
            });
        }
    }
    skills.sort_by(|a, b| {
        (a.scope != "project")
            .cmp(&(b.scope != "project"))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    SkillsListReply {
        skills,
        mcp_servers: mcp_servers(home, project),
    }
}

fn read_head(path: &Path) -> Option<String> {
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    f.take(HEAD_BYTES).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn unquote(v: &str) -> String {
    let v = v.trim();
    let stripped = v
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')));
    stripped.unwrap_or(v).trim().to_owned()
}

fn clip(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= DESCRIPTION_MAX_CHARS {
        s
    } else {
        let mut t: String = s.chars().take(DESCRIPTION_MAX_CHARS).collect();
        t.push('…');
        t
    }
}

/// `name` / `description` from YAML frontmatter (`key: value`, quoted, or a `>` / `|` block); else the
/// directory name and the first heading or paragraph.
pub fn parse_skill(text: &str, fallback_name: &str) -> (String, String) {
    let mut name = String::new();
    let mut description = String::new();
    let mut body = text;
    if let Some(rest) = text.strip_prefix("---") {
        let rest = rest.trim_start_matches(['\r', '\n']);
        if let Some(end) = rest.find("\n---") {
            let front = &rest[..end];
            body = &rest[end + 4..];
            let lines: Vec<&str> = front.lines().collect();
            let mut i = 0;
            while i < lines.len() {
                let line = lines[i];
                let indented = line.starts_with(' ') || line.starts_with('\t');
                if let (false, Some((k, v))) = (indented, line.split_once(':')) {
                    let key = k.trim();
                    let v = v.trim();
                    let value = if matches!(v, ">" | "|" | ">-" | "|-" | "") {
                        let mut block = Vec::new();
                        while i + 1 < lines.len()
                            && (lines[i + 1].starts_with(' ') || lines[i + 1].starts_with('\t'))
                        {
                            i += 1;
                            block.push(lines[i].trim());
                        }
                        block.join(" ")
                    } else {
                        unquote(v)
                    };
                    match key {
                        "name" if name.is_empty() => name = value,
                        "description" if description.is_empty() => description = value,
                        _ => {}
                    }
                }
                i += 1;
            }
        }
    }
    if description.is_empty() || name.is_empty() {
        let mut heading = None;
        let mut para = None;
        for line in body.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if let Some(h) = line.strip_prefix('#') {
                heading.get_or_insert_with(|| h.trim_start_matches('#').trim().to_owned());
            } else if para.is_none() {
                para = Some(line.to_owned());
                break;
            }
        }
        if name.is_empty() {
            name = fallback_name.to_owned();
        }
        if description.is_empty() {
            description = para.or(heading).unwrap_or_default();
        }
    }
    (name.trim().to_owned(), clip(&description))
}

// ---------------------------------------------------------------- MCP servers

fn read_json(path: &Path) -> Option<Value> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > CONFIG_MAX_BYTES {
        return None;
    }
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Transport of one `mcpServers` entry, from its shape only.
fn transport_of(v: &Value) -> String {
    if let Some(t) = v
        .get("type")
        .or_else(|| v.get("transport"))
        .and_then(Value::as_str)
    {
        return match t {
            "stdio" | "http" | "sse" | "streamable-http" | "streamable_http" => t.replace('_', "-"),
            _ => "other".into(),
        };
    }
    if v.get("command").is_some() {
        "stdio".into()
    } else if v.get("httpUrl").is_some() {
        "http".into()
    } else if v.get("url").or_else(|| v.get("serverUrl")).is_some() {
        "sse".into()
    } else {
        "other".into()
    }
}

fn from_mcp_json(v: &Value, out: &mut Vec<McpServerSummary>, seen: &mut HashSet<String>) {
    let Some(map) = v.get("mcpServers").and_then(Value::as_object) else {
        return;
    };
    // Sort keys explicitly so order does not depend on workspace serde_json/preserve_order unification.
    let mut entries: Vec<(&String, &Value)> = map.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    for (name, entry) in entries {
        if !seen.insert(name.to_lowercase()) {
            continue;
        }
        let enabled = !(entry.get("disabled").and_then(Value::as_bool) == Some(true)
            || entry.get("enabled").and_then(Value::as_bool) == Some(false));
        out.push(McpServerSummary {
            name: name.chars().take(80).collect(),
            transport: transport_of(entry),
            enabled,
        });
    }
}

/// `[mcp_servers.<name>]` tables of a Codex `config.toml`: names and transport only, by line.
fn from_codex_toml(text: &str, out: &mut Vec<McpServerSummary>, seen: &mut HashSet<String>) {
    let mut current: Option<(String, String, bool)> = None;
    let mut flush = |c: Option<(String, String, bool)>, out: &mut Vec<McpServerSummary>| {
        if let Some((name, transport, enabled)) = c
            && seen.insert(name.to_lowercase())
        {
            out.push(McpServerSummary {
                name,
                transport,
                enabled,
            });
        }
    };
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            flush(current.take(), out);
            let header = line.trim_matches(['[', ']']);
            if let Some(name) = header.strip_prefix("mcp_servers.")
                && !name.contains('.')
            {
                current = Some((unquote(name), "other".into(), true));
            }
            continue;
        }
        if let Some((_, transport, enabled)) = current.as_mut() {
            let key = line.split('=').next().unwrap_or("").trim();
            match key {
                "command" => *transport = "stdio".into(),
                "url" => *transport = "http".into(),
                "enabled" => *enabled = !line.contains("false"),
                _ => {}
            }
        }
    }
    flush(current.take(), out);
}

/// The hub's own `untread` server first, then what the project and the user's agents configure.
fn mcp_servers(home: Option<&Path>, project: Option<&Path>) -> Vec<McpServerSummary> {
    let mut out = vec![McpServerSummary {
        name: "untread".into(),
        transport: "bridge".into(),
        enabled: true,
    }];
    let mut seen: HashSet<String> = HashSet::from(["untread".to_owned()]);
    if let Some(p) = project
        && let Some(v) = read_json(&p.join(".mcp.json"))
    {
        from_mcp_json(&v, &mut out, &mut seen);
    }
    if let Some(h) = home {
        for f in [
            ".claude.json",
            ".gemini/settings.json",
            ".gemini/antigravity/mcp_config.json",
        ] {
            if let Some(v) = read_json(&h.join(f)) {
                from_mcp_json(&v, &mut out, &mut seen);
            }
        }
        let codex = h.join(".codex/config.toml");
        if std::fs::metadata(&codex).is_ok_and(|m| m.len() <= CONFIG_MAX_BYTES)
            && let Ok(text) = std::fs::read_to_string(&codex)
        {
            from_codex_toml(&text, &mut out, &mut seen);
        }
    }
    out
}

fn is_browser_mcp_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("browser")
        || lower.contains("playwright")
        || lower.contains("puppeteer")
        || lower.contains("chrome")
        || lower == "ego"
        || lower.starts_with("ego-")
        || lower.starts_with("ego_")
        || lower == "cua"
        || lower.starts_with("cua-")
        || lower.starts_with("cua_")
}

fn binary_on_path(bin: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return true;
        }
    }
    false
}

/// Discovers browser MCP servers configured in agent profiles plus safe local browser automation
/// CLIs (`ego-browser`, `playwright-mcp`, `chrome-devtools-mcp`) without exposing commands/URLs/tokens.
pub fn discover_browser_mcp(home: Option<&Path>, project: Option<&Path>) -> BrowserMcpStatusView {
    let mut entries: Vec<BrowserMcpEntryView> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for srv in mcp_servers(home, project) {
        if srv.name.eq_ignore_ascii_case("untread") || !is_browser_mcp_name(&srv.name) {
            continue;
        }
        seen.insert(srv.name.to_ascii_lowercase());
        entries.push(BrowserMcpEntryView {
            name: srv.name,
            kind: "mcp".into(),
            transport: srv.transport,
            installed: true,
            enabled: srv.enabled,
            status_label: if srv.enabled {
                "已配置".into()
            } else {
                "已禁用".into()
            },
        });
    }

    for (bin, kind, transport, ready_label) in [
        (
            "ego-browser",
            "cli",
            "cli",
            "本机已安装（可由 Agent 直接调用）",
        ),
        (
            "playwright-mcp",
            "node_opt_in",
            "stdio",
            "本机已安装（节点默认关闭，可用 --browser-mcp-cmd 启用）",
        ),
        (
            "chrome-devtools-mcp",
            "node_opt_in",
            "stdio",
            "本机已安装（节点默认关闭，可用 --browser-mcp-cmd 启用）",
        ),
    ] {
        if seen.contains(bin) {
            continue;
        }
        let installed = binary_on_path(bin);
        let enabled = installed && kind == "cli";
        entries.push(BrowserMcpEntryView {
            name: bin.into(),
            kind: kind.into(),
            transport: transport.into(),
            installed,
            enabled,
            status_label: if installed {
                ready_label.into()
            } else {
                "未安装".into()
            },
        });
    }

    let ready_count = entries.iter().filter(|e| e.installed && e.enabled).count() as u32;
    BrowserMcpStatusView {
        ready_count,
        opt_in_note: "节点浏览器 MCP 注入遵循最小权限默认关闭；如需让执行节点注入额外 stdio 浏览器 MCP，启动节点时显式传入 --browser-mcp-cmd（只读巡检与轻量角色始终不注入）。".into(),
        entries,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn skill(root: &Path, dir: &str, body: &str) {
        let d = root.join(dir);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("SKILL.md"), body).unwrap();
    }

    #[test]
    fn frontmatter_quoted_block_and_fallbacks() {
        assert_eq!(
            parse_skill(
                "---\nname: \"deploy-check\"\ndescription: 'Runs the deploy checklist.'\n---\n# Deploy\n",
                "x"
            ),
            ("deploy-check".into(), "Runs the deploy checklist.".into())
        );
        assert_eq!(
            parse_skill(
                "---\nname: notes\ndescription: >\n  Keeps meeting\n  notes tidy.\nother: 1\n---\nbody",
                "x"
            ),
            ("notes".into(), "Keeps meeting notes tidy.".into())
        );
        assert_eq!(
            parse_skill("# Release helper\n\nCuts a release branch.\n", "release"),
            ("release".into(), "Cuts a release branch.".into())
        );
        assert_eq!(parse_skill("", "empty").0, "empty");
    }

    #[test]
    fn project_overrides_global_and_order_is_project_then_name() {
        let home = TempDir::new().unwrap();
        let proj = TempDir::new().unwrap();
        skill(
            &proj.path().join(".agents/skills"),
            "Review",
            "---\nname: review\ndescription: project review\n---\n",
        );
        skill(
            &home.path().join(".claude/skills"),
            "review",
            "---\nname: Review\ndescription: global review\n---\n",
        );
        skill(
            &home.path().join(".codex/skills"),
            "alpha",
            "---\nname: alpha\ndescription: from codex\n---\n",
        );
        skill(
            &home.path().join(".agents/skills"),
            "alpha",
            "---\nname: alpha\ndescription: from agents\n---\n",
        );
        skill(
            &home.path().join(".gemini/antigravity/skills"),
            "zeta",
            "---\nname: zeta\ndescription: z\n---\n",
        );
        // A directory without SKILL.md and a stray file are ignored.
        std::fs::create_dir_all(home.path().join(".claude/skills/not-a-skill")).unwrap();
        std::fs::write(home.path().join(".claude/skills/README.md"), "x").unwrap();

        let r = discover(Some(home.path()), Some(proj.path()));
        let names: Vec<(&str, &str, Option<&str>)> = r
            .skills
            .iter()
            .map(|s| (s.name.as_str(), s.scope.as_str(), s.source.as_deref()))
            .collect();
        assert_eq!(
            names,
            vec![
                ("review", "project", Some("project")),
                ("alpha", "global", Some("agents")),
                ("zeta", "global", Some("antigravity")),
            ]
        );
        assert_eq!(r.skills[0].description, "project review");
        assert_eq!(r.skills[1].description, "from agents");
    }

    #[test]
    fn missing_dirs_give_an_empty_list_with_the_builtin_server() {
        let r = discover(Some(Path::new("/nonexistent/ut-home")), None);
        assert!(r.skills.is_empty());
        assert_eq!(
            r.mcp_servers,
            vec![McpServerSummary {
                name: "untread".into(),
                transport: "bridge".into(),
                enabled: true
            }]
        );
        assert!(discover(None, None).skills.is_empty());
    }

    #[test]
    fn mcp_servers_never_carry_commands_urls_env_or_tokens() {
        let home = TempDir::new().unwrap();
        let proj = TempDir::new().unwrap();
        let canary = "sk-canary-0123456789abcdef";
        std::fs::write(
            home.path().join(".claude.json"),
            serde_json::json!({ "mcpServers": {
                "files": { "command": "/usr/bin/files-mcp", "args": ["--token", canary], "env": { "API_KEY": canary } },
                "remote": { "type": "http", "url": format!("https://user:{canary}@mcp.example.test/x"), "headers": { "Authorization": format!("Bearer {canary}") } },
                "off": { "command": "x", "disabled": true }
            }})
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            proj.path().join(".mcp.json"),
            serde_json::json!({ "mcpServers": { "files": { "command": "project-wins" } } })
                .to_string(),
        )
        .unwrap();
        std::fs::create_dir_all(home.path().join(".codex")).unwrap();
        std::fs::write(
            home.path().join(".codex/config.toml"),
            format!("model = \"x\"\n[mcp_servers.docs]\nurl = \"https://mcp.example.test\"\nbearer_token = \"{canary}\"\n[mcp_servers.docs.env]\nK = \"{canary}\"\n[mcp_servers.shell]\ncommand = \"sh\"\nenabled = false\n"),
        )
        .unwrap();

        let r = discover(Some(home.path()), Some(proj.path()));
        let wire = serde_json::to_string(&r).unwrap();
        assert!(!wire.contains(canary), "{wire}");
        assert!(
            !wire.contains("example.test") && !wire.contains("/usr/bin"),
            "{wire}"
        );
        let got: Vec<(&str, &str, bool)> = r
            .mcp_servers
            .iter()
            .map(|m| (m.name.as_str(), m.transport.as_str(), m.enabled))
            .collect();
        assert_eq!(
            got,
            vec![
                ("untread", "bridge", true),
                ("files", "stdio", true),
                ("off", "stdio", false),
                ("remote", "http", true),
                ("docs", "http", true),
                ("shell", "stdio", false),
            ]
        );
    }

    #[test]
    fn listing_is_capped() {
        let home = TempDir::new().unwrap();
        let root = home.path().join(".agents/skills");
        for i in 0..(MAX_SKILLS + 5) {
            skill(
                &root,
                &format!("s{i:03}"),
                &format!("---\nname: s{i:03}\n---\n"),
            );
        }
        assert_eq!(discover(Some(home.path()), None).skills.len(), MAX_SKILLS);
    }

    #[test]
    fn tcc_protected_target_detection_matches_macos_user_folders() {
        let home = Path::new("/Users/alice");
        assert!(is_tcc_protected_target(
            Path::new("/Users/alice/Documents/Personal/skills/foo"),
            Some(home)
        ));
        assert!(is_tcc_protected_target(
            Path::new("/Users/alice/Desktop/skill"),
            Some(home)
        ));
        assert!(is_tcc_protected_target(
            Path::new("/Users/alice/Library/Mobile Documents/com~apple~CloudDocs/skill"),
            Some(home)
        ));
        assert!(!is_tcc_protected_target(
            Path::new("/Users/alice/.agents/skills/local"),
            Some(home)
        ));
        assert!(!is_tcc_protected_target(
            Path::new("/Users/alice/Workspace/repo/.agents/skills/foo"),
            Some(home)
        ));
        let rel = resolve_symlink_lexically(
            Path::new("/Users/alice/.agents/skills/my-skill"),
            PathBuf::from("../../Documents/skills/my-skill"),
        );
        assert!(is_tcc_protected_target(&rel, Some(home)));
    }

    #[test]
    fn discover_browser_mcp_detects_configured_servers_without_leaking_secrets() {
        let home = TempDir::new().unwrap();
        let canary = "SECRET_BROWSER_TOKEN_DO_NOT_LEAK";
        std::fs::write(
            home.path().join(".claude.json"),
            serde_json::json!({
                "mcpServers": {
                    "playwright-browser": {
                        "command": "/usr/local/bin/playwright-mcp",
                        "args": ["--secret", canary],
                        "env": { "TOKEN": canary }
                    },
                    "unrelated-db": {
                        "command": "db-mcp"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        let status = discover_browser_mcp(Some(home.path()), None);
        let wire = serde_json::to_string(&status).unwrap();
        assert!(
            !wire.contains(canary),
            "secret leaked into browser MCP status: {wire}"
        );
        assert!(!wire.contains("/usr/local/bin/playwright-mcp"));
        assert!(
            status
                .entries
                .iter()
                .any(|e| e.name == "playwright-browser" && e.kind == "mcp" && e.enabled)
        );
        assert!(!status.entries.iter().any(|e| e.name == "unrelated-db"));
    }
}
