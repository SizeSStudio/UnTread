//! Incremental synchronization into the native `ut-kb` SQLite store.
//!
//! Used by both `ut kb ingest` and the hub's background sync task. Every operation is idempotent:
//! - `migration-capture.sqlite` and `ut.db` are opened strictly read-only (`PRAGMA query_only=ON`);
//!   `migration-capture.sqlite` stays strictly append-only and is never mutated.
//! - Watermarks (`last_capture_rowid`, `last_project_event_rowid`, `last_sync_at`) are persisted
//!   atomically in `<home>/kb-ingest-state.json`.

use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::Timestamp;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use ut_kb::ingest::{IngestError, IngestMount, IngestRecord, IngestReport};
use ut_kb::model::Sensitivity;
use ut_kb::parity::ParityReport;
use ut_kb::store::{Store as KbStore, StoreError as KbStoreError};

use crate::config::project::ProjectFile;

fn fold_path(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    s.nfc()
        .collect::<String>()
        .to_lowercase()
        .replace('ſ', "s")
        .nfc()
        .collect()
}

fn is_private_memory_path(rel_path: &str) -> bool {
    let folded = fold_path(rel_path);
    let p = folded.trim_start_matches("./");
    let under = |dir: &str| p == dir || p.starts_with(&format!("{dir}/"));
    if p == "voice.md"
        || under("self")
        || under("studies")
        || under("body")
        || under("private/body")
    {
        return true;
    }
    p.split('/').any(|seg| {
        seg == "self.yaml"
            || seg == "self.yml"
            || seg.starts_with("timeline")
            || seg.starts_with("birth")
    })
}

fn is_birth_profile_path(rel_path: &str) -> bool {
    let p = fold_path(rel_path);
    matches!(
        p.as_str(),
        "self.yaml" | "self.yml" | "self/profile.yaml" | "self/profile.yml"
    ) || p.split('/').any(|seg| seg.starts_with("birth"))
}

const STATE_FILE_NAME: &str = "kb-ingest-state.json";
const CAPTURE_DB_NAME: &str = "migration-capture.sqlite";
const HUB_DB_NAME: &str = "ut.db";
const READ_BUSY_TIMEOUT: Duration = Duration::from_millis(5_000);

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error("kb store: {0}")]
    KbStore(#[from] KbStoreError),
    #[error("kb ingest: {0}")]
    KbIngest(#[from] IngestError),
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Invalid(String),
}

/// Durable cursor state stored atomically in `<home>/kb-ingest-state.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct IngestState {
    #[serde(default)]
    pub last_capture_rowid: i64,
    #[serde(default)]
    pub last_project_event_rowid: i64,
    #[serde(default)]
    pub last_sync_at: Option<String>,
}

/// Summary for a single ingested project directory mount.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ProjectDirIngest {
    pub slug: String,
    pub source_id: String,
    pub domain: String,
    pub path: String,
    pub report: IngestReport,
}

/// Aggregate result of [`ingest_configured_projects`].
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ProjectsIngestSummary {
    pub projects_scanned: u64,
    pub dirs_ingested: u64,
    pub dirs_skipped_missing: u64,
    pub totals: IngestReport,
    #[serde(default)]
    pub mounts: Vec<ProjectDirIngest>,
}

/// Aggregate result of [`drain_capture_into_kb`].
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct CaptureDrainReport {
    pub drained: u64,
    pub added: u64,
    pub updated: u64,
    pub unchanged: u64,
    pub private_self: u64,
    pub chunks_written: u64,
    pub cursor_before: i64,
    pub cursor_after: i64,
}

/// Aggregate result of [`sync_project_events_into_kb`].
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct EventsSyncReport {
    pub synced: u64,
    pub added: u64,
    pub updated: u64,
    pub unchanged: u64,
    pub chunks_written: u64,
    pub cursor_before: i64,
    pub cursor_after: i64,
}

/// Path to the durable watermark file inside `UT_HOME`.
pub fn state_path(home: &Path) -> PathBuf {
    home.join(STATE_FILE_NAME)
}

/// Reads `<home>/kb-ingest-state.json`, returning defaults when absent.
pub fn load_state(home: &Path) -> Result<IngestState, SyncError> {
    let path = state_path(home);
    match std::fs::read(&path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(IngestState::default()),
        Err(err) => Err(err.into()),
    }
}

/// Atomically writes `<home>/kb-ingest-state.json` via a unique temp file + `sync_all` + rename.
pub fn save_state(home: &Path, state: &IngestState) -> Result<(), SyncError> {
    let path = state_path(home);
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{STATE_FILE_NAME}.{}.{:08x}.tmp",
        std::process::id(),
        fastrand::u32(..)
    ));
    let bytes = serde_json::to_vec_pretty(state)?;
    let write_res = (|| -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(&bytes)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, &path)?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

/// Re-reads the latest on-disk state and applies a monotonic update so concurrent capture/event
/// sync passes never clobber each other's cursors.
fn commit_state_update(
    home: &Path,
    update: impl FnOnce(&mut IngestState),
) -> Result<IngestState, SyncError> {
    let mut state = load_state(home).unwrap_or_default();
    update(&mut state);
    state.last_sync_at = Some(now_rfc3339());
    save_state(home, &state)?;
    Ok(state)
}

/// Derives a stable, collision-resistant slug `mount_id` from a directory's canonical path.
pub fn derive_mount_id(dir: &Path) -> String {
    let canonical = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let canonical_str = canonical.to_string_lossy();
    let hash = hex::encode(Sha256::digest(canonical_str.as_bytes()));
    let short_hash = &hash[..8];
    let base = canonical
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "dir".into());
    let slug = sanitize_slug_segment(&base, "dir");
    format!("mount:{slug}-{short_hash}")
}

/// Ingests a local directory mount incrementally into `kb_db`.
pub fn ingest_directory(
    kb_db: &Path,
    dir: &Path,
    domain: &str,
    mount_id: Option<&str>,
) -> Result<IngestReport, SyncError> {
    let domain = if domain.trim().is_empty() {
        "work:local"
    } else {
        domain.trim()
    };
    let resolved_dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let source_id = mount_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| derive_mount_id(&resolved_dir));
    let sensitivity = if is_private_domain(domain) {
        Sensitivity::PrivateSelf
    } else {
        Sensitivity::Standard
    };
    let store = open_or_create_kb(kb_db)?;
    let mount = IngestMount::new(source_id, resolved_dir)
        .with_domain(domain)
        .with_sensitivity(sensitivity);
    Ok(ut_kb::ingest::ingest_mount(&store, &mount)?)
}

/// Reads active projects from `<home>/ut.db` (read-only) and ingests each existing configured
/// directory into `kb_db`. Missing directories are counted and skipped gracefully.
pub fn ingest_configured_projects(
    home: &Path,
    kb_db: &Path,
) -> Result<ProjectsIngestSummary, SyncError> {
    let ut_db = home.join(HUB_DB_NAME);
    if !ut_db.is_file() {
        return Ok(ProjectsIngestSummary::default());
    }
    let conn = open_readonly(&ut_db)?;
    if !table_exists(&conn, "projects")? {
        return Ok(ProjectsIngestSummary::default());
    }
    let mut stmt = conn.prepare(
        "SELECT slug, root_path, config_json FROM projects WHERE archived_at IS NULL ORDER BY slug",
    )?;
    let projects = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);
    drop(conn);

    let mut summary = ProjectsIngestSummary {
        projects_scanned: projects.len() as u64,
        ..Default::default()
    };
    let mut store: Option<KbStore> = None;

    for (slug, root_path, config_json) in projects {
        let dirs = resolve_project_dirs(&root_path, config_json.as_deref());
        let domain = format!("work:project:{slug}");
        for (idx, dir) in dirs.into_iter().enumerate() {
            let missing = !dir.is_dir();
            let kb = match store.as_ref() {
                Some(kb) => kb,
                None => {
                    store = Some(open_or_create_kb(kb_db)?);
                    store.as_ref().expect("just initialized")
                }
            };
            let canonical = std::fs::canonicalize(&dir).unwrap_or(dir);
            let source_id = format!("project:{slug}:{idx}");
            let mount = IngestMount::new(source_id.clone(), &canonical)
                .with_domain(domain.clone())
                .with_entity_id(format!("ent:proj:{slug}"));
            let report = ut_kb::ingest::ingest_mount(kb, &mount)?;
            // An absent mount is still a failed observation. Keep its last good index and mark it stale.
            if missing {
                summary.dirs_skipped_missing += 1;
                continue;
            }
            add_report(&mut summary.totals, &report);
            summary.dirs_ingested += 1;
            summary.mounts.push(ProjectDirIngest {
                slug: slug.clone(),
                source_id,
                domain: domain.clone(),
                path: canonical.display().to_string(),
                report,
            });
        }
    }

    Ok(summary)
}

/// Drains un-ingested rows (`rowid > last_capture_rowid`) from `<home>/migration-capture.sqlite`
/// into `kb_db` without mutating or deleting any rows in the append-only capture database.
pub fn drain_capture_into_kb(home: &Path, kb_db: &Path) -> Result<CaptureDrainReport, SyncError> {
    let state = load_state(home)?;
    let cursor_before = state.last_capture_rowid;
    let mut report = CaptureDrainReport {
        cursor_before,
        cursor_after: cursor_before,
        ..Default::default()
    };

    let capture_path = home.join(CAPTURE_DB_NAME);
    if !capture_path.is_file() {
        return Ok(report);
    }

    let conn = open_readonly(&capture_path)?;
    if !table_exists(&conn, "captures")? {
        return Ok(report);
    }
    let mut stmt = conn.prepare(
        "SELECT rowid, capture_id, source_identity, source_kind, source_node, observed_at, payload_json
         FROM captures
         WHERE rowid > ?1
         ORDER BY rowid ASC",
    )?;
    let rows = stmt
        .query_map([cursor_before], |row| {
            Ok(CaptureRow {
                rowid: row.get(0)?,
                capture_id: row.get(1)?,
                source_identity: row.get(2)?,
                source_kind: row.get(3)?,
                source_node: row.get(4)?,
                observed_at: row.get(5)?,
                payload_json: row.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);
    drop(conn);

    if rows.is_empty() {
        return Ok(report);
    }

    let run_projects = load_run_project_lookup(home);
    let store = open_or_create_kb(kb_db)?;
    let mut highest_rowid = cursor_before;
    for row in &rows {
        let (record, is_private) = build_capture_record(row, &run_projects);
        let single = ut_kb::ingest::ingest_record(&store, &record)?;
        report.drained += 1;
        report.added += single.added;
        report.updated += single.updated;
        report.unchanged += single.unchanged;
        report.chunks_written += single.chunks_written;
        if is_private {
            report.private_self += 1;
        }
        if row.rowid > highest_rowid {
            highest_rowid = row.rowid;
        }
    }

    let saved = commit_state_update(home, |disk| {
        disk.last_capture_rowid = disk.last_capture_rowid.max(highest_rowid);
    })?;
    report.cursor_after = saved.last_capture_rowid;
    Ok(report)
}

/// Counts rows in `<home>/migration-capture.sqlite` with `rowid > state.last_capture_rowid`.
pub fn count_pending_capture(home: &Path) -> u64 {
    let capture_path = home.join(CAPTURE_DB_NAME);
    if !capture_path.is_file() {
        return 0;
    }
    let last_rowid = load_state(home).map_or(0, |s| s.last_capture_rowid);
    let Ok(conn) = open_readonly(&capture_path) else {
        return 0;
    };
    if !table_exists(&conn, "captures").unwrap_or(false) {
        return 0;
    }
    conn.query_row(
        "SELECT count(*) FROM captures WHERE rowid > ?1",
        [last_rowid],
        |row| row.get::<_, i64>(0),
    )
    .ok()
    .map_or(0, |n| n.max(0) as u64)
}

/// Reads newly inserted rows from `<home>/ut.db`'s `project_events` (`rowid > last_project_event_rowid`)
/// read-only and ingests them as event-backed records in `kb_db`.
pub fn sync_project_events_into_kb(
    home: &Path,
    kb_db: &Path,
) -> Result<EventsSyncReport, SyncError> {
    let state = load_state(home)?;
    let cursor_before = state.last_project_event_rowid;
    let mut report = EventsSyncReport {
        cursor_before,
        cursor_after: cursor_before,
        ..Default::default()
    };

    let ut_db = home.join(HUB_DB_NAME);
    if !ut_db.is_file() {
        return Ok(report);
    }

    let conn = open_readonly(&ut_db)?;
    if !table_exists(&conn, "project_events")? {
        return Ok(report);
    }
    let has_projects = table_exists(&conn, "projects")?;
    let rows = query_project_events(&conn, cursor_before, has_projects)?;
    drop(conn);

    if rows.is_empty() {
        return Ok(report);
    }

    let store = open_or_create_kb(kb_db)?;
    let mut highest_rowid = cursor_before;
    for row in &rows {
        let record = build_project_event_record(row);
        let single = ut_kb::ingest::ingest_record(&store, &record)?;
        report.synced += 1;
        report.added += single.added;
        report.updated += single.updated;
        report.unchanged += single.unchanged;
        report.chunks_written += single.chunks_written;
        if row.rowid > highest_rowid {
            highest_rowid = row.rowid;
        }
    }

    let saved = commit_state_update(home, |disk| {
        disk.last_project_event_rowid = disk.last_project_event_rowid.max(highest_rowid);
    })?;
    report.cursor_after = saved.last_project_event_rowid;
    Ok(report)
}

const ONTOLOGY_SKELETON_FP_KEY: &str = "ontology_skeleton_fp";
const ONTOLOGY_SKELETON_FP_VERSION: &str = "v2";

fn compute_ontology_fingerprint(conn: &Connection) -> rusqlite::Result<(i64, i64, String)> {
    let (art_cnt, art_mtime_sum, ent_cnt, ovr_cnt, ovr_max_ts): (i64, i64, i64, i64, String) = conn
        .query_row(
            "SELECT
                (SELECT COUNT(*) FROM artifacts),
                COALESCE((SELECT SUM(mtime) FROM artifacts), 0),
                (SELECT COUNT(*) FROM entities),
                (SELECT COUNT(*) FROM human_overrides),
                COALESCE((SELECT MAX(updated_at) FROM human_overrides), '')",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
    let fp = format!(
        "{ONTOLOGY_SKELETON_FP_VERSION}:{art_cnt}:{art_mtime_sum}:{ent_cnt}:{ovr_cnt}:{ovr_max_ts}"
    );
    Ok((art_cnt, ent_cnt, fp))
}

/// Incrementally materializes the L2 ontology skeleton in `kb_db` whenever artifacts,
/// entities, or `human_overrides` have changed since the last build.
///
/// The fast path opens SQLite strictly read-only and returns `Ok(None)` without taking a
/// write lock when the fingerprint matches. Legacy TS databases or unknown future schemas
/// are skipped safely without mutation.
pub fn sync_ontology_skeleton_if_needed(
    kb_db: &Path,
) -> Result<Option<ut_kb::OntologyReport>, SyncError> {
    if !kb_db.is_file() {
        return Ok(None);
    }

    let needs_build = {
        let pool = ut_kb::store::ReadPool::open(kb_db)?;
        let conn = pool.connection()?;
        let native_version: Option<String> = conn
            .query_row(
                "SELECT value FROM meta WHERE key='schema_version'
                 AND EXISTS(SELECT 1 FROM pragma_table_info('artifacts') WHERE name='lifecycle')
                 AND EXISTS(SELECT 1 FROM pragma_table_info('chunks') WHERE name='ordinal')",
                [],
                |r| r.get(0),
            )
            .ok();
        match native_version.as_deref() {
            Some("1" | "2" | "3" | "4" | "5") => {}
            _ => return Ok(None),
        }

        let (art_cnt, ent_cnt, fp) = compute_ontology_fingerprint(&conn)?;
        if art_cnt == 0 && ent_cnt == 0 {
            return Ok(None);
        }
        let stored_fp: String = conn.query_row(
            "SELECT COALESCE((SELECT value FROM meta WHERE key = ?1), '')",
            [ONTOLOGY_SKELETON_FP_KEY],
            |r| r.get(0),
        )?;
        stored_fp != fp
    };

    if !needs_build {
        return Ok(None);
    }

    let store = KbStore::open(kb_db)?;
    let report = ut_kb::materialize_skeleton(&store)?;
    store.transaction(|tx| {
        // Recompute after materialization because skeleton extraction may create new entities.
        let (_, _, post_fp) = compute_ontology_fingerprint(tx)?;
        tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)",
            rusqlite::params![ONTOLOGY_SKELETON_FP_KEY, post_fp],
        )?;
        Ok(())
    })?;
    Ok(Some(report))
}

/// Human-readable formatting for `ut kb parity`, including local vault verification metrics.
pub fn format_parity_text(report: &ParityReport) -> String {
    let diffs = if report.zero_hit_differences.is_empty() {
        "none".to_owned()
    } else {
        report.zero_hit_differences.join(", ")
    };
    format!(
        "counts_match       {} (legacy e={} a={} c={} ev={} cl={} | native e={} a={} c={} ev={} cl={})\n\
         lifecycle_match    {}\n\
         vault_hashes_match {} (vault_blobs_verified_local={} vault_blobs_missing_local={})\n\
         private_self_zero  {}\n\
         zero_hit_diffs     {}\npositive_probes {} misses {}",
        report.counts_match,
        report.legacy.entities,
        report.legacy.artifacts,
        report.legacy.chunks,
        report.legacy.events,
        report.legacy.claims,
        report.native.entities,
        report.native.artifacts,
        report.native.chunks,
        report.native.events,
        report.native.claims,
        report.lifecycle_match,
        report.vault_hashes_match,
        report.vault_blobs_verified_local,
        report.vault_blobs_missing_local,
        report.private_self_work_only_zero,
        diffs,
        report.positive_probes,
        report.positive_misses,
    )
}

#[derive(Debug)]
struct CaptureRow {
    rowid: i64,
    capture_id: String,
    source_identity: String,
    source_kind: String,
    source_node: String,
    observed_at: i64,
    payload_json: String,
}

#[derive(Debug)]
struct ProjectEventRow {
    rowid: i64,
    id: String,
    project_id: Option<String>,
    project_slug: Option<String>,
    category: String,
    title: String,
    summary: String,
    source: String,
    quote: Option<String>,
    occurred_at: i64,
}

fn open_or_create_kb(kb_db: &Path) -> Result<KbStore, SyncError> {
    match KbStore::open(kb_db) {
        Ok(store) => Ok(store),
        Err(KbStoreError::Missing(_)) => Ok(KbStore::create(kb_db)?),
        Err(err) => Err(err.into()),
    }
}

fn open_readonly(path: &Path) -> Result<Connection, rusqlite::Error> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(READ_BUSY_TIMEOUT)?;
    conn.execute_batch("PRAGMA query_only = ON;")?;
    Ok(conn)
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool, rusqlite::Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |row| row.get(0),
    )
}

fn query_project_events(
    conn: &Connection,
    cursor_before: i64,
    has_projects: bool,
) -> Result<Vec<ProjectEventRow>, rusqlite::Error> {
    // External source projections already have a governed KB event. Copying them back detaches overrides.
    if has_projects {
        let mut stmt = conn.prepare(
            "SELECT pe.rowid, pe.id, pe.project_id, p.slug, pe.category, pe.title, pe.summary, pe.source, pe.quote, pe.occurred_at
             FROM project_events pe
             LEFT JOIN projects p ON p.id = pe.project_id
             WHERE pe.rowid > ?1 AND pe.id NOT GLOB 'pe_src_*'
             ORDER BY pe.rowid ASC",
        )?;
        stmt.query_map([cursor_before], |row| {
            Ok(ProjectEventRow {
                rowid: row.get(0)?,
                id: row.get(1)?,
                project_id: row.get(2)?,
                project_slug: row.get(3)?,
                category: row.get(4)?,
                title: row.get(5)?,
                summary: row.get(6)?,
                source: row.get(7)?,
                quote: row.get(8)?,
                occurred_at: row.get(9)?,
            })
        })?
        .collect()
    } else {
        let mut stmt = conn.prepare(
            "SELECT rowid, id, project_id, category, title, summary, source, quote, occurred_at
             FROM project_events
             WHERE rowid > ?1 AND id NOT GLOB 'pe_src_*'
             ORDER BY rowid ASC",
        )?;
        stmt.query_map([cursor_before], |row| {
            Ok(ProjectEventRow {
                rowid: row.get(0)?,
                id: row.get(1)?,
                project_id: row.get(2)?,
                project_slug: None,
                category: row.get(3)?,
                title: row.get(4)?,
                summary: row.get(5)?,
                source: row.get(6)?,
                quote: row.get(7)?,
                occurred_at: row.get(8)?,
            })
        })?
        .collect()
    }
}

pub(crate) fn resolve_project_dirs(root_path: &str, config_json: Option<&str>) -> Vec<PathBuf> {
    let root = PathBuf::from(root_path);
    let parsed: Option<ProjectFile> = config_json.and_then(|raw| serde_json::from_str(raw).ok());
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    if let Some(file) = parsed
        && !file.dirs.is_empty()
    {
        for spec in &file.dirs {
            let trimmed = spec.path.trim();
            if trimmed.is_empty() {
                continue;
            }
            let resolved = if trimmed == "." || trimmed == "./" {
                root.clone()
            } else {
                let candidate = Path::new(trimmed);
                if candidate.is_absolute() {
                    candidate.to_path_buf()
                } else {
                    root.join(candidate)
                }
            };
            let dedup_key = std::fs::canonicalize(&resolved).unwrap_or_else(|_| resolved.clone());
            if seen.insert(dedup_key) {
                dirs.push(resolved);
            }
        }
    }
    if dirs.is_empty() {
        dirs.push(root);
    }
    dirs
}

fn add_report(total: &mut IngestReport, part: &IngestReport) {
    total.scanned += part.scanned;
    total.added += part.added;
    total.updated += part.updated;
    total.unchanged += part.unchanged;
    total.retired += part.retired;
    total.chunks_written += part.chunks_written;
    total.errors += part.errors;
}

#[derive(Debug, Default)]
struct RunProjectLookup {
    /// `run_id -> project_slug`
    by_run_id: std::collections::HashMap<String, String>,
    /// `project_id -> project_slug`
    by_project_id: std::collections::HashMap<String, String>,
}

impl RunProjectLookup {
    fn slug_for_capture<'a>(
        &'a self,
        row: &CaptureRow,
        payload: Option<&'a Value>,
    ) -> Option<&'a str> {
        if let Some(Value::Object(map)) = payload {
            if let Some(slug) = map
                .get("project_slug")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(slug);
            }
            if let Some(pid) = map
                .get("project_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && let Some(slug) = self.by_project_id.get(pid)
            {
                return Some(slug.as_str());
            }
            if let Some(run_id) = map
                .get("run_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && let Some(slug) = self.by_run_id.get(run_id)
            {
                return Some(slug.as_str());
            }
        }
        if let Some(run_id) = row.source_identity.trim().strip_prefix("run:")
            && let Some(slug) = self.by_run_id.get(run_id.trim())
        {
            return Some(slug.as_str());
        }
        None
    }
}

/// Best-effort read-only lookup from `<home>/ut.db` mapping `run_id` and `project_id` to
/// `projects.slug` so work captures (`session_turn`, `patrol`) attach `entity_id = ent:proj:<slug>`.
fn load_run_project_lookup(home: &Path) -> RunProjectLookup {
    let ut_db = home.join(HUB_DB_NAME);
    let Ok(conn) = open_readonly(&ut_db) else {
        return RunProjectLookup::default();
    };
    if !table_exists(&conn, "projects").unwrap_or(false) {
        return RunProjectLookup::default();
    }
    let mut lookup = RunProjectLookup::default();
    if let Ok(mut stmt) = conn.prepare("SELECT id, slug FROM projects WHERE slug != ''")
        && let Ok(rows) =
            stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
    {
        for (pid, slug) in rows.flatten() {
            lookup.by_project_id.insert(pid, slug);
        }
    }
    if table_exists(&conn, "runs").unwrap_or(false) && table_exists(&conn, "lanes").unwrap_or(false)
    {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT r.id, p.slug
             FROM runs r
             JOIN lanes l ON l.id = r.lane
             JOIN projects p ON p.id = l.project_id
             WHERE p.slug != ''",
        ) && let Ok(rows) =
            stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        {
            for (rid, slug) in rows.flatten() {
                lookup.by_run_id.insert(rid, slug);
            }
        }
        // Patrol runs use `lane = 'patrol:<project_id>'` even when no `lanes` row exists.
        if let Ok(mut stmt) = conn.prepare("SELECT id, lane FROM runs WHERE lane LIKE 'patrol:%'")
            && let Ok(rows) =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        {
            for (rid, lane) in rows.flatten() {
                if !lookup.by_run_id.contains_key(&rid)
                    && let Some(pid) = lane.strip_prefix("patrol:")
                    && let Some(slug) = lookup.by_project_id.get(pid.trim())
                {
                    lookup.by_run_id.insert(rid, slug.clone());
                }
            }
        }
    }
    lookup
}

fn build_capture_record(row: &CaptureRow, run_projects: &RunProjectLookup) -> (IngestRecord, bool) {
    let parsed: Option<Value> = serde_json::from_str(&row.payload_json).ok();
    let is_private = is_private_self_capture(row, parsed.as_ref());
    let kind_slug = sanitize_slug_segment(&row.source_kind, "capture");
    let source_id = format!("capture:{kind_slug}");
    let record_id = if row.capture_id.trim().is_empty() {
        format!("seq:{}", row.rowid)
    } else {
        row.capture_id.trim().to_owned()
    };
    let project_slug = (!is_private)
        .then(|| run_projects.slug_for_capture(row, parsed.as_ref()))
        .flatten();
    let (domain, entity_id, sensitivity) = if is_private {
        ("self".to_owned(), None, Sensitivity::PrivateSelf)
    } else if let Some(slug) = project_slug {
        (
            format!("work:project:{slug}"),
            Some(format!("ent:proj:{slug}")),
            Sensitivity::Standard,
        )
    } else {
        (format!("work:{kind_slug}"), None, Sensitivity::Standard)
    };
    let title = capture_title(row, parsed.as_ref());
    let body = capture_body(row, parsed.as_ref(), &title);
    let kind = if row.source_kind.trim().is_empty() {
        "capture"
    } else {
        row.source_kind.trim()
    };
    let mut record = IngestRecord::new(source_id, record_id, title, body)
        .with_domain(domain)
        .with_sensitivity(sensitivity)
        .with_kind(kind);
    if let Some(eid) = entity_id {
        record = record.with_entity_id(eid);
    }
    record.observed_at = Some(format_timestamp_iso(row.observed_at));
    (record, is_private)
}

fn build_project_event_record(row: &ProjectEventRow) -> IngestRecord {
    let (domain, entity_id) = match (
        row.project_slug
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        row.project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        (Some(slug), _) => (
            format!("work:project:{slug}"),
            Some(format!("ent:proj:{slug}")),
        ),
        (None, Some(pid)) => {
            let seg = sanitize_slug_segment(pid.strip_prefix("proj_").unwrap_or(pid), "unknown");
            (
                format!("work:project:{seg}"),
                Some(format!("ent:proj:{seg}")),
            )
        }
        (None, None) => ("work:inbox".to_owned(), None),
    };
    let title = first_non_empty(&[row.title.as_str(), row.summary.as_str()])
        .map(|s| first_line_trimmed(s, 140))
        .unwrap_or_else(|| format!("project event {}", row.id));
    let mut parts = Vec::new();
    let title_trimmed = row.title.trim();
    let summary_trimmed = row.summary.trim();
    if !title_trimmed.is_empty() {
        parts.push(title_trimmed.to_owned());
    }
    if !summary_trimmed.is_empty() && summary_trimmed != title_trimmed {
        parts.push(summary_trimmed.to_owned());
    }
    if let Some(quote) = row
        .quote
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("> {quote}"));
    }
    let meta = format!(
        "category: {} | source: {}",
        row.category.trim(),
        row.source.trim()
    );
    parts.push(meta);
    let body = if parts.is_empty() {
        title.clone()
    } else {
        parts.join("\n\n")
    };
    let category = if row.category.trim().is_empty() {
        "other"
    } else {
        row.category.trim()
    };
    let mut record = IngestRecord::new("hub:project_events", &row.id, title, body)
        .with_domain(domain)
        .with_sensitivity(Sensitivity::Standard)
        .with_kind("project_event")
        .as_event(category, format_timestamp_iso(row.occurred_at));
    if let Some(eid) = entity_id {
        record = record.with_entity_id(eid);
    }
    record
}

fn is_private_domain(domain: &str) -> bool {
    let lower = domain.trim().to_ascii_lowercase();
    lower == "self"
        || lower.starts_with("self:")
        || lower.starts_with("self/")
        || lower == "personal"
        || lower.starts_with("personal:")
        || lower == "study:personal"
        || lower == "private_self"
}

fn is_private_self_capture(row: &CaptureRow, payload: Option<&Value>) -> bool {
    if looks_self_scope_token(&row.source_kind)
        || looks_self_scope_token(&row.source_identity)
        || looks_self_scope_token(&row.capture_id)
    {
        return true;
    }
    if looks_private_identity_path(&row.source_identity) {
        return true;
    }
    if contains_birth_content_marker(&row.payload_json) {
        return true;
    }
    if let Some(Value::Object(map)) = payload {
        for key in ["birth", "birth_info", "birth_chart", "natal", "bazi"] {
            if map.contains_key(key) {
                return true;
            }
        }
        for key in [
            "sensitivity",
            "domain",
            "scope",
            "self_scope",
            "kind",
            "category",
            "lane_domain",
        ] {
            if let Some(val) = map.get(key).and_then(Value::as_str)
                && looks_self_scope_token(val)
            {
                return true;
            }
        }
        if let Some(vis) = map.get("visibility").and_then(Value::as_str) {
            let v = vis.trim().to_ascii_lowercase();
            if matches!(
                v.as_str(),
                "owner" | "personal" | "private" | "private_self" | "self"
            ) {
                return true;
            }
        }
        for key in ["path", "file_path", "rel_path", "target", "root_path"] {
            if let Some(val) = map.get(key).and_then(Value::as_str)
                && (looks_self_scope_token(val)
                    || is_private_memory_path(val)
                    || is_birth_profile_path(val))
            {
                return true;
            }
        }
    }
    false
}

fn looks_self_scope_token(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if matches!(
        lower.as_str(),
        "self"
            | "personal"
            | "private"
            | "private_self"
            | "owner_only"
            | "study:personal"
            | "birth"
            | "birth_info"
            | "birth_chart"
            | "self_profile"
            | "self_note"
            | "self_memory"
    ) {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "self:",
        "self/",
        "self_",
        "self.",
        "personal:",
        "personal/",
        "personal_",
        "private_self",
        "study:personal",
        "birth_",
        "birth-",
        "birth:",
    ];
    if PREFIXES.iter().any(|prefix| lower.starts_with(prefix)) {
        return true;
    }
    const MARKERS: &[&str] = &[
        "/self/",
        ":self:",
        ":personal",
        "private_self",
        "study:personal",
        "birth_info",
        "birth_chart",
        "self.yaml",
        "self.yml",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
}

fn looks_private_identity_path(identity: &str) -> bool {
    let trimmed = identity.trim();
    let candidate = trimmed
        .strip_prefix("file:")
        .or_else(|| trimmed.strip_prefix("memory:"))
        .or_else(|| trimmed.strip_prefix("path:"))
        .or_else(|| trimmed.strip_prefix("self:"))
        .unwrap_or(trimmed);
    is_private_memory_path(candidate) || is_birth_profile_path(candidate)
}

fn contains_birth_content_marker(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    const MARKERS: &[&str] = &[
        "birth_info",
        "birth_date",
        "birth_chart",
        "birth_time",
        "natal_chart",
        "出生信息",
        "出生日期",
        "出生时间",
        "生辰",
        "命盘",
        "八字",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
}

fn capture_title(row: &CaptureRow, payload: Option<&Value>) -> String {
    if let Some(Value::Object(map)) = payload {
        for key in ["title", "name", "summary", "text", "note", "message"] {
            if let Some(s) = map
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return first_line_trimmed(s, 140);
            }
        }
    }
    if !row.source_kind.trim().is_empty() && !row.source_identity.trim().is_empty() {
        return format!(
            "{} ({})",
            row.source_kind.trim(),
            row.source_identity.trim()
        );
    }
    if !row.capture_id.trim().is_empty() {
        return row.capture_id.trim().to_owned();
    }
    format!("capture {}", row.rowid)
}

fn capture_body(row: &CaptureRow, payload: Option<&Value>, title: &str) -> String {
    let mut sections = Vec::new();
    if let Some(Value::Object(map)) = payload {
        for key in [
            "title", "summary", "text", "body", "content", "note", "message",
        ] {
            if let Some(s) = map
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && !sections.iter().any(|existing: &String| existing == s)
            {
                sections.push(s.to_owned());
            }
        }
        let mut extras = Vec::new();
        for (k, v) in map {
            if matches!(
                k.as_str(),
                "title" | "summary" | "text" | "body" | "content" | "note" | "message"
            ) {
                continue;
            }
            let rendered = match v {
                Value::Null => continue,
                Value::String(s) if s.trim().is_empty() => continue,
                Value::String(s) => s.trim().to_owned(),
                other => other.to_string(),
            };
            extras.push(format!("{k}: {rendered}"));
        }
        if !extras.is_empty() {
            sections.push(extras.join("\n"));
        }
    } else if !row.payload_json.trim().is_empty() {
        sections.push(row.payload_json.trim().to_owned());
    }
    sections.push(format!(
        "source_kind: {} | source_identity: {} | source_node: {}",
        row.source_kind.trim(),
        row.source_identity.trim(),
        row.source_node.trim()
    ));
    let joined = sections.join("\n\n");
    if joined.trim().is_empty() {
        title.to_owned()
    } else {
        joined
    }
}

fn sanitize_slug_segment(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if matches!(ch, '_' | '-') && !out.is_empty() && !out.ends_with('-') {
            out.push(ch);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(|c| c == '-' || c == '_');
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.chars().take(48).collect()
    }
}

fn first_non_empty<'a>(candidates: &[&'a str]) -> Option<&'a str> {
    candidates
        .iter()
        .copied()
        .map(str::trim)
        .find(|s| !s.is_empty())
}

fn first_line_trimmed(s: &str, max_chars: usize) -> String {
    s.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .chars()
        .take(max_chars)
        .collect()
}

fn now_rfc3339() -> String {
    let secs = Timestamp::now().as_second();
    Timestamp::from_second(secs)
        .map(|ts| ts.to_string())
        .unwrap_or_else(|_| Timestamp::now().to_string())
}

fn format_timestamp_iso(ts: i64) -> String {
    if ts.abs() >= 1_000_000_000_000 {
        if let Ok(parsed) = Timestamp::from_millisecond(ts) {
            return parsed.to_string();
        }
    } else if ts > 0
        && let Ok(parsed) = Timestamp::from_second(ts)
    {
        return parsed.to_string();
    }
    now_rfc3339()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kb::CaptureQueue;
    use crate::store::{Store as HubStore, StoreError as HubStoreError, StoreOptions};
    use tempfile::TempDir;
    use ut_kb::model::AccessScope;
    use ut_kb::parity::ParityCounts;
    use ut_kb::search;
    use ut_kb::store::ReadPool;

    #[test]
    fn ingest_directory_lifecycle_and_search() {
        let dir = TempDir::new().unwrap();
        let kb_db = dir.path().join("ut-kb.sqlite");
        let docs = dir.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(docs.join("alpha.md"), "# 架构设计\n\n星港引擎方案初稿").unwrap();
        std::fs::write(docs.join("beta.md"), "# 临时笔记\n\n云帆校验清单").unwrap();

        // Initial ingest: added.
        let r1 = ingest_directory(&kb_db, &docs, "work:project:demo", None).unwrap();
        assert_eq!(r1.scanned, 2);
        assert_eq!(r1.added, 2);
        assert_eq!(r1.updated, 0);
        assert_eq!(r1.unchanged, 0);
        assert_eq!(r1.retired, 0);
        assert_eq!(r1.errors, 0);

        // Searchable immediately via native ut-kb search.
        let pool = ReadPool::open(&kb_db).unwrap();
        let hits = search::search(&pool, AccessScope::WorkOnly, "星港引擎", None, 10, 0).unwrap();
        assert!(!hits.hits.is_empty());

        // Idempotent re-run (even through a non-canonical equivalent path): unchanged.
        let r2 = ingest_directory(&kb_db, &docs.join("."), "work:project:demo", None).unwrap();
        assert_eq!(r2.scanned, 2);
        assert_eq!(r2.added, 0);
        assert_eq!(r2.updated, 0);
        assert_eq!(r2.unchanged, 2);
        assert_eq!(r2.retired, 0);

        // Modified file: updated.
        std::fs::write(
            docs.join("alpha.md"),
            "# 架构设计\n\n星港引擎方案已经升级到原生检索版本",
        )
        .unwrap();
        let r3 = ingest_directory(&kb_db, &docs, "work:project:demo", None).unwrap();
        assert_eq!(r3.updated, 1);
        assert_eq!(r3.unchanged, 1);
        assert_eq!(r3.added, 0);
        assert_eq!(r3.retired, 0);
        let updated_hits =
            search::search(&pool, AccessScope::WorkOnly, "原生检索版本", None, 10, 0).unwrap();
        assert!(!updated_hits.hits.is_empty());

        // Deleted file: retired and hidden from canonical search.
        std::fs::remove_file(docs.join("beta.md")).unwrap();
        let r4 = ingest_directory(&kb_db, &docs, "work:project:demo", None).unwrap();
        assert_eq!(r4.scanned, 1);
        assert_eq!(r4.unchanged, 1);
        assert_eq!(r4.retired, 1);
        let retired_hits =
            search::search(&pool, AccessScope::WorkOnly, "云帆校验清单", None, 10, 0).unwrap();
        assert!(retired_hits.hits.is_empty());
    }

    #[test]
    fn drain_capture_preserves_append_only_cursor_and_isolates_private_self() {
        let home = TempDir::new().unwrap();
        let kb_db = home.path().join("ut-kb.sqlite");
        KbStore::create(&kb_db).unwrap();

        let queue = CaptureQueue::from_home(home.path()).unwrap();
        queue
            .append_payload(
                "cap-work-1",
                "owner@desktop",
                "project_event",
                "hub",
                1_765_000_000_000,
                "v1",
                "rust-v030",
                r#"{"kind":"project_note","title":"发布评审结论","text":"周四灰度切流到原生知识库"}"#,
            )
            .unwrap();
        queue
            .append_payload(
                "cap-self-1",
                "self/profile.yaml",
                "self_note",
                "hub",
                1_765_000_001_000,
                "v1",
                "rust-v030",
                r#"{"domain":"self","title":"私密档案","text":"出生信息：极光城档案记录"}"#,
            )
            .unwrap();

        assert_eq!(count_pending_capture(home.path()), 2);

        // Snapshot all rows in migration-capture.sqlite before draining.
        let snapshot_before = read_all_capture_rows(&home.path().join(CAPTURE_DB_NAME));

        let d1 = drain_capture_into_kb(home.path(), &kb_db).unwrap();
        assert_eq!(d1.drained, 2);
        assert_eq!(d1.added, 2);
        assert_eq!(d1.private_self, 1);
        assert_eq!(d1.cursor_before, 0);
        assert_eq!(d1.cursor_after, 2);
        assert_eq!(count_pending_capture(home.path()), 0);

        // Append-only invariant: capture DB rows are 100% untouched (including imported_at IS NULL).
        let snapshot_after = read_all_capture_rows(&home.path().join(CAPTURE_DB_NAME));
        assert_eq!(snapshot_before, snapshot_after);

        // Watermark persisted to kb-ingest-state.json.
        let state = load_state(home.path()).unwrap();
        assert_eq!(state.last_capture_rowid, 2);
        assert!(state.last_sync_at.is_some());

        // Privacy guardrail: self-scoped capture is invisible to WorkOnly and NonSensitive,
        // while visible to Owner; work capture is visible to WorkOnly.
        let pool = ReadPool::open(&kb_db).unwrap();
        let work_hits =
            search::search(&pool, AccessScope::WorkOnly, "灰度切流", None, 10, 0).unwrap();
        assert_eq!(work_hits.hits.len(), 1);
        assert_eq!(work_hits.hits[0].domain, "work:project_event");

        let leaked_work =
            search::search(&pool, AccessScope::WorkOnly, "极光城档案", None, 10, 0).unwrap();
        assert!(leaked_work.hits.is_empty());
        let leaked_non_sensitive =
            search::search(&pool, AccessScope::NonSensitive, "极光城档案", None, 10, 0).unwrap();
        assert!(leaked_non_sensitive.hits.is_empty());
        let owner_hits =
            search::search(&pool, AccessScope::Owner, "极光城档案", None, 10, 0).unwrap();
        assert_eq!(owner_hits.hits.len(), 1);
        assert_eq!(owner_hits.hits[0].domain, "self");

        // Verify stored artifact sensitivity is explicitly private_self.
        let sensitivity: String = pool
            .with_connection(|conn| {
                Ok(conn.query_row(
                    "SELECT sensitivity FROM artifacts WHERE domain='self' LIMIT 1",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(sensitivity, "private_self");

        // Re-drain with no new rows is a no-op.
        let d2 = drain_capture_into_kb(home.path(), &kb_db).unwrap();
        assert_eq!(d2.drained, 0);
        assert_eq!(d2.cursor_before, 2);
        assert_eq!(d2.cursor_after, 2);

        // Appending one new capture row drains ONLY that new row.
        queue
            .append_payload(
                "cap-work-2",
                "run:r_demo",
                "patrol",
                "node-a",
                1_765_000_002_000,
                "v1",
                "rust-v030",
                r#"{"title":"巡检简报","text":"灯塔节点健康稳定"}"#,
            )
            .unwrap();
        assert_eq!(count_pending_capture(home.path()), 1);

        let d3 = drain_capture_into_kb(home.path(), &kb_db).unwrap();
        assert_eq!(d3.drained, 1);
        assert_eq!(d3.added, 1);
        assert_eq!(d3.cursor_before, 2);
        assert_eq!(d3.cursor_after, 3);
        assert_eq!(count_pending_capture(home.path()), 0);
        let new_hits =
            search::search(&pool, AccessScope::WorkOnly, "灯塔节点健康", None, 10, 0).unwrap();
        assert_eq!(new_hits.hits.len(), 1);
    }

    #[test]
    fn drain_capture_guards_birth_info_and_personal_payload_variants() {
        let home = TempDir::new().unwrap();
        let kb_db = home.path().join("ut-kb.sqlite");
        KbStore::create(&kb_db).unwrap();
        let queue = CaptureQueue::from_home(home.path()).unwrap();
        queue
            .append_payload(
                "cap-birth-json",
                "owner@desktop",
                "note",
                "hub",
                1_765_000_000_000,
                "v1",
                "rust-v030",
                r#"{"title":"档案","birth":{"year":1992,"city":"HarborCity"},"text":"星盘记录测试"}"#,
            )
            .unwrap();
        queue
            .append_payload(
                "cap-personal-kind",
                "owner@desktop",
                "personal",
                "hub",
                1_765_000_001_000,
                "v1",
                "rust-v030",
                r#"{"title":"个人随笔","text":"私人健康计划秘密"}"#,
            )
            .unwrap();
        queue
            .append_payload(
                "cap-self-path",
                "file:self.yaml",
                "file",
                "hub",
                1_765_000_002_000,
                "v1",
                "rust-v030",
                r#"{"title":"配置快照","text":"仅主人可见字段"}"#,
            )
            .unwrap();

        let drained = drain_capture_into_kb(home.path(), &kb_db).unwrap();
        assert_eq!(drained.drained, 3);
        assert_eq!(drained.private_self, 3);

        let pool = ReadPool::open(&kb_db).unwrap();
        for term in ["星盘记录测试", "私人健康计划", "仅主人可见"] {
            assert!(
                search::search(&pool, AccessScope::WorkOnly, term, None, 10, 0)
                    .unwrap()
                    .hits
                    .is_empty(),
                "WorkOnly must never see `{term}`"
            );
            assert!(
                !search::search(&pool, AccessScope::Owner, term, None, 10, 0)
                    .unwrap()
                    .hits
                    .is_empty(),
                "Owner should still find `{term}`"
            );
        }
    }

    #[test]
    fn sync_project_events_and_configured_projects_into_kb() {
        let home = TempDir::new().unwrap();
        let kb_db = home.path().join("ut-kb.sqlite");
        KbStore::create(&kb_db).unwrap();

        let proj_root = home.path().join("workspace").join("harbor");
        let docs_sibling = home.path().join("workspace").join("harbor-docs");
        std::fs::create_dir_all(&proj_root).unwrap();
        std::fs::create_dir_all(&docs_sibling).unwrap();
        std::fs::write(proj_root.join("README.md"), "# 港口项目\n\n核心调度说明").unwrap();
        std::fs::write(docs_sibling.join("guide.md"), "# 运维手册\n\n备份演练步骤").unwrap();

        let config_json = serde_json::json!({
            "version": 1,
            "name": "Harbor",
            "slug": "harbor-roster",
            "dirs": [
                { "path": ".", "kind": "repo" },
                { "path": "../harbor-docs", "kind": "docs" },
                { "path": "missing-sub", "kind": "other" }
            ]
        })
        .to_string();

        let hub_store = HubStore::open(home.path().join("ut.db"), StoreOptions::default()).unwrap();
        let proj_root_str = proj_root.to_string_lossy().into_owned();
        hub_store
            .write_blocking(move |tx| {
                tx.execute(
                    "INSERT INTO projects(id, slug, name, root_path, config_json, default_role, created_at, updated_at)
                     VALUES ('pj_1', 'harbor-roster', 'Harbor', ?1, ?2, 'main', 1000, 1000)",
                    rusqlite::params![proj_root_str, config_json],
                )?;
                tx.execute(
                    "INSERT INTO project_events(id, project_id, category, title, summary, source, quote, occurred_at, created_at)
                     VALUES ('pe_1', 'pj_1', 'decision', '确定周五发布窗口', '全部单元测试与回滚预案就绪', 'owner', '保持灰度节奏', 1765000000000, 1765000000000)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO project_events(id, project_id, category, title, summary, source, occurred_at, created_at)
                     VALUES ('pe_2', NULL, 'note', '收件箱杂项跟进', '整理跨项目公共依赖清单', 'owner', 1765000005000, 1765000005000)",
                    [],
                )?;
                Ok::<_, HubStoreError>(())
            })
            .unwrap();

        // 1. Ingest configured projects: ingests existing dirs and gracefully skips missing dir.
        let proj_summary = ingest_configured_projects(home.path(), &kb_db).unwrap();
        assert_eq!(proj_summary.projects_scanned, 1);
        assert_eq!(proj_summary.dirs_ingested, 2);
        assert_eq!(proj_summary.dirs_skipped_missing, 1);
        let status = crate::kb::NativeKbBridge::new(&kb_db).status(crate::kb::KbScope::WorkOnly);
        assert_eq!(
            status.provenance.stale_reason.as_deref(),
            Some("source_unhealthy")
        );
        assert_eq!(status.counts.documents, 2);
        assert_eq!(proj_summary.totals.errors, 0);
        assert_eq!(proj_summary.totals.added, 2);
        assert_eq!(proj_summary.mounts[0].source_id, "project:harbor-roster:0");
        assert_eq!(proj_summary.mounts[0].domain, "work:project:harbor-roster");
        assert_eq!(proj_summary.mounts[1].source_id, "project:harbor-roster:1");

        // 2. Sync project_events into KB.
        let ev1 = sync_project_events_into_kb(home.path(), &kb_db).unwrap();
        assert_eq!(ev1.synced, 2);
        assert_eq!(ev1.added, 2);
        assert_eq!(ev1.cursor_before, 0);
        assert_eq!(ev1.cursor_after, 2);

        // Searchable via native ut-kb search under WorkOnly!
        let pool = ReadPool::open(&kb_db).unwrap();
        let proj_ev_hits =
            search::search(&pool, AccessScope::WorkOnly, "周五发布窗口", None, 10, 0).unwrap();
        assert_eq!(proj_ev_hits.hits.len(), 1);
        assert_eq!(proj_ev_hits.hits[0].domain, "work:project:harbor-roster");

        let inbox_ev_hits =
            search::search(&pool, AccessScope::WorkOnly, "公共依赖清单", None, 10, 0).unwrap();
        assert_eq!(inbox_ev_hits.hits.len(), 1);
        assert_eq!(inbox_ev_hits.hits[0].domain, "work:inbox");

        // Events table also populated via `as_event` with project entity_id linked.
        let (event_count, linked_art_entity, linked_ev_entity): (i64, Option<String>, Option<String>) = pool
            .with_connection(|conn| {
                let cnt = conn.query_row(
                    "SELECT count(*) FROM events WHERE event_key LIKE 'hub:project_events:%'",
                    [],
                    |r| r.get(0),
                )?;
                let art_e = conn.query_row(
                    "SELECT entity_id FROM artifacts WHERE domain='work:project:harbor-roster' AND mount_id='hub:project_events' LIMIT 1",
                    [],
                    |r| r.get(0),
                )?;
                let ev_e = conn.query_row(
                    "SELECT entity_id FROM events WHERE event_key='hub:project_events:pe_1'",
                    [],
                    |r| r.get(0),
                )?;
                Ok((cnt, art_e, ev_e))
            })
            .unwrap();
        assert_eq!(event_count, 2);
        assert_eq!(linked_art_entity.as_deref(), Some("ent:proj:harbor-roster"));
        assert_eq!(linked_ev_entity.as_deref(), Some("ent:proj:harbor-roster"));

        // Capture session_turn linked through ut.db runs -> lanes -> projects populates entity_id,
        // while private_self captures remain isolated without project entity_id.
        hub_store
            .write_blocking(|tx| {
                tx.execute(
                    "INSERT INTO lanes(id, kind, domain, title, project_id, role, created_at)
                     VALUES ('th_harbor_1', 'general', 'work', 'Harbor thread', 'pj_1', 'main', 1000)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at)
                     VALUES ('r_harbor_turn', 'th_harbor_1', 1, 'owner', 'desktop', 'main', '{}', 'done', 1000)",
                    [],
                )?;
                Ok::<_, HubStoreError>(())
            })
            .unwrap();
        let queue = CaptureQueue::from_home(home.path()).unwrap();
        queue
            .append_payload(
                "session-turn:r_harbor_turn:1",
                "run:r_harbor_turn",
                "session_turn",
                "mac-1",
                1_765_000_020_000,
                "v1",
                "rust-v030",
                r#"{"run_id":"r_harbor_turn","event_seq":1,"event":"turn_ended"}"#,
            )
            .unwrap();
        let cap_rep = drain_capture_into_kb(home.path(), &kb_db).unwrap();
        assert_eq!(cap_rep.added, 1);
        let (cap_domain, cap_entity): (String, Option<String>) = pool
            .with_connection(|conn| {
                Ok(conn.query_row(
                    "SELECT domain, entity_id FROM artifacts WHERE mount_id='capture:session_turn' LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .unwrap();
        assert_eq!(cap_domain, "work:project:harbor-roster");
        assert_eq!(cap_entity.as_deref(), Some("ent:proj:harbor-roster"));

        // Re-run is a no-op.
        let ev2 = sync_project_events_into_kb(home.path(), &kb_db).unwrap();
        assert_eq!(ev2.synced, 0);
        assert_eq!(ev2.cursor_after, 2);

        // Appending a new event syncs only the new one.
        hub_store
            .write_blocking(|tx| {
                tx.execute(
                    "INSERT INTO project_events(id, project_id, category, title, summary, source, occurred_at, created_at)
                     VALUES ('pe_3', 'pj_1', 'progress', '性能压测通过', '峰值延迟保持稳定', 'owner', 1765000010000, 1765000010000)",
                    [],
                )?;
                Ok::<_, HubStoreError>(())
            })
            .unwrap();
        let ev3 = sync_project_events_into_kb(home.path(), &kb_db).unwrap();
        assert_eq!(ev3.synced, 1);
        assert_eq!(ev3.added, 1);
        assert_eq!(ev3.cursor_before, 2);
        assert_eq!(ev3.cursor_after, 3);
        let new_ev_hits =
            search::search(&pool, AccessScope::WorkOnly, "峰值延迟", None, 10, 0).unwrap();
        assert_eq!(new_ev_hits.hits.len(), 1);
    }

    #[test]
    fn parity_text_includes_local_verified_and_missing_vault_counts() {
        let report = ParityReport {
            legacy: ParityCounts {
                entities: 3,
                artifacts: 12,
                chunks: 40,
                events: 5,
                claims: 2,
            },
            native: ParityCounts {
                entities: 3,
                artifacts: 12,
                chunks: 40,
                events: 5,
                claims: 2,
            },
            counts_match: true,
            lifecycle_match: true,
            vault_hashes_match: true,
            vault_blobs_verified_local: 9,
            vault_blobs_missing_local: 3,
            private_self_work_only_zero: true,
            zero_hit_differences: vec![],
            positive_probes: 0,
            positive_misses: 0,
        };
        let rendered = format_parity_text(&report);
        assert!(
            rendered.contains(
                "vault_hashes_match true (vault_blobs_verified_local=9 vault_blobs_missing_local=3)"
            ),
            "unexpected parity output:\n{rendered}"
        );
        assert!(rendered.contains("counts_match       true"));
        assert!(rendered.contains("private_self_zero  true"));
    }

    #[test]
    fn ontology_skeleton_sync_is_idempotent_and_rebuilds_on_new_artifact() {
        let dir = TempDir::new().unwrap();
        let kb_db = dir.path().join("ut-kb.sqlite");
        assert!(sync_ontology_skeleton_if_needed(&kb_db).unwrap().is_none());

        let store = KbStore::create(&kb_db).unwrap();
        // Empty KB skips cleanly.
        assert!(sync_ontology_skeleton_if_needed(&kb_db).unwrap().is_none());

        let sender = ["alex", "acme-ops.io"].join("@");
        let recipient = ["sam", "acme-ops.io"].join("@");
        let mail_text =
            format!("# Mail\n- 发件人: Alex Lin <{sender}>\n- 收件人: Sam Chen <{recipient}>\n");
        store
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO artifacts(id, kind, category, domain, uri, title, summary, mtime, sensitivity, lifecycle)
                     VALUES ('art:mail:1', 'feishu_mail', 'online', 'work:acme', 'mail://1', '[飞书邮件] Alpha Rollout', 'from test', 1765000000, 'public_work', 'canonical')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO chunks(artifact_id, domain, entity_id, ordinal, heading, raw_text, est_tokens)
                     VALUES ('art:mail:1', 'work:acme', NULL, 0, 'Mail', ?1, 20)",
                    [&mail_text],
                )?;
                Ok(())
            })
            .unwrap();
        drop(store);

        let first = sync_ontology_skeleton_if_needed(&kb_db)
            .unwrap()
            .expect("first sync should materialize skeleton");
        assert!(first.belongs_to_edges >= 2);
        assert!(first.interacts_with_edges >= 1);

        // Second sync with unchanged fingerprint is a read-only no-op.
        assert!(sync_ontology_skeleton_if_needed(&kb_db).unwrap().is_none());

        // Adding a human override invalidates the fingerprint and triggers a rebuild.
        let store = KbStore::open(&kb_db).unwrap();
        store
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO human_overrides(target_key, target_kind, verdict, note, updated_at)
                     VALUES ('rel:test', 'relation', 'confirm', 'verified', '2026-12-16T00:00:00Z')",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        drop(store);
        assert!(sync_ontology_skeleton_if_needed(&kb_db).unwrap().is_some());
    }

    fn read_all_capture_rows(path: &Path) -> Vec<(i64, String, String, String, Option<i64>)> {
        let conn = open_readonly(path).unwrap();
        let mut stmt = conn
            .prepare("SELECT rowid, capture_id, source_kind, payload_json, imported_at FROM captures ORDER BY rowid")
            .unwrap();
        stmt.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
    }
}
