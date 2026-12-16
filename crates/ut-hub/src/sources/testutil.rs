//! Fixtures shared by the source tests (fictional projects only).

use std::path::Path;

use rusqlite::params;
use tempfile::TempDir;

use super::HubDb;
use crate::store::{Store, StoreError, StoreOptions};

/// A fresh `ut.db` with two active projects (`pj_harbor` = Harbor Roster, alias `PRJ-9001`, root
/// `<dir>/harbor` which exists; `pj_dock` = Dock Board, root missing) and one archived one.
pub(crate) async fn hub_with_projects() -> (TempDir, HubDb) {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
    let harbor = dir.path().join("harbor");
    std::fs::create_dir_all(&harbor).unwrap();
    let harbor = harbor.display().to_string();
    let dock = dir.path().join("dock").display().to_string();
    store
        .write(move |tx| {
            let mut st = tx.prepare(
                "INSERT INTO projects(id, slug, name, root_path, config_json, created_at, updated_at, archived_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1, 1, ?6)",
            )?;
            st.execute(params![
                "pj_harbor",
                "harbor-roster",
                "Harbor Roster",
                harbor,
                r#"{"version":1,"name":"Harbor Roster","aliases":["PRJ-9001"],"sources":[{"kind":"github","id":"gh","repo":"example-org/harbor-roster"}]}"#,
                Option::<i64>::None
            ])?;
            st.execute(params![
                "pj_dock",
                "dock-board",
                "Dock Board",
                dock,
                r#"{"version":1,"name":"Dock Board","sources":[{"kind":"gitlab","id":"gl","host":"git.example.test","project":"harbor/dock-board"}]}"#,
                Option::<i64>::None
            ])?;
            st.execute(params![
                "pj_old",
                "old-yard",
                "Old Yard",
                "/nonexistent/old",
                Option::<String>::None,
                Some(5_i64)
            ])?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    (dir, HubDb::Store(store))
}

pub(crate) fn kb_count(kb_db: &Path, table: &str) -> i64 {
    let c = rusqlite::Connection::open(kb_db).unwrap();
    c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

/// Writes an executable shell script (a fake CLI or plugin) and returns its path.
#[cfg(unix)]
pub(crate) fn script(dir: &Path, name: &str, body: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let p = dir.join(name);
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p.display().to_string()
}
