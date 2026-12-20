//! Delivery closure & version-report matching (`docs/tech/12-rust-migration.md` §4.4).
//!
//! "「修好了」以我设备为准":
//! - `ut-hub` (on boot), `ut-node` (on hello & `NodeFrame::Version`), and desktop/Android clients
//!   (on `ChannelHello` after auth) all report their running [`VersionReport`] into `version_reports`.
//! - Component identity is ALWAYS derived authoritatively from the authenticated device row
//!   (`"hub"` only for `HUB_VERSION_DEVICE_ID`; `"node"` for `role='node'`; `"android"`/`"desktop"`
//!   from `devices.platform` for `role='client'`), never trusted blindly from peer payload.
//! - Every pending row in `deliveries` stays visible in「等你 N」(`WaitingKind::NotInstalled`)
//!   until EVERY component listed in `components_json` has an active device whose latest reported
//!   version satisfies `min_build_seq` (falling back to commit SHA equality/prefix when either side
//!   is a local build without `build_seq`, per `schema.sql` §deliveries).

use rusqlite::{Connection, OptionalExtension as _, params};
use ut_protocol::api::types::VersionReport;
use ut_protocol::api::views::EntityKind;

use crate::store::{ChangeOp, WriteTx};

/// Synthetic `version_reports.device_id` used when `ut-hub` reports its own running build on boot.
pub const HUB_VERSION_DEVICE_ID: &str = "hub";

/// Derives the authoritative component name for `device_id` from the database (`devices.role` and
/// `devices.platform`), refusing removed or unknown devices so a peer cannot spoof another role or
/// inject version reports after revocation.
fn authoritative_component(
    conn: &Connection,
    device_id: &str,
) -> rusqlite::Result<Option<&'static str>> {
    if device_id == HUB_VERSION_DEVICE_ID {
        return Ok(Some("hub"));
    }
    let row: Option<(String, String)> = conn
        .prepare_cached("SELECT role, platform FROM devices WHERE id = ?1 AND removed_at IS NULL")?
        .query_row([device_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((role, platform)) = row else {
        return Ok(None);
    };
    let comp = match role.as_str() {
        "node" => "node",
        "client" => {
            if platform.trim().eq_ignore_ascii_case("android") {
                "android"
            } else {
                "desktop"
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(comp))
}

/// Records a running component's [`VersionReport`] into `version_reports`, emits a device update
/// for paired devices, and settles any pending `deliveries` whose required components are now met.
///
/// Uses `INSERT OR REPLACE` with a strictly monotonic `reported_at` per `(device_id, component)`
/// so rolling back to an already-seen commit (`A -> B -> A`) allocates a fresh `rowid` and higher
/// timestamp and immediately demotes `B`.
pub fn record_version_and_settle_in_tx(
    tx: &WriteTx<'_>,
    device_id: &str,
    v: &VersionReport,
) -> rusqlite::Result<usize> {
    let Some(comp) = authoritative_component(tx, device_id)? else {
        // Device was removed or does not exist: never insert a report or emit events for it.
        return Ok(0);
    };
    let prev_max: Option<i64> = tx
        .prepare_cached(
            "SELECT MAX(reported_at) FROM version_reports
             WHERE device_id = ?1 AND component = ?2",
        )?
        .query_row(params![device_id, comp], |r| r.get(0))?;
    let reported_at = prev_max.map_or(tx.now(), |m| tx.now().max(m.saturating_add(1)));

    tx.prepare_cached(
        "INSERT OR REPLACE INTO version_reports(
             device_id, component, commit_sha, version, build_seq, target, built_at,
             externals_json, reported_at
         )
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )?
    .execute(params![
        device_id,
        comp,
        v.commit,
        v.version,
        v.build_seq.map(|b| b as i64),
        v.target,
        v.built_at,
        serde_json::to_string(&v.externals).unwrap_or_else(|_| "[]".into()),
        reported_at,
    ])?;
    if device_id != HUB_VERSION_DEVICE_ID {
        tx.emit(EntityKind::Device, device_id, ChangeOp::Upsert)?;
    }
    settle_deliveries_in_tx(tx, device_id)
}

/// Inserts a new pending delivery row ("还没装上") and immediately checks whether active devices
/// already satisfy it. Rejects empty `components`. Emits `EntityKind::Waiting` (`delivery:{id}`)
/// `Upsert` iff the newly inserted row itself remains `'pending'` (never suppressed by other rows
/// settling, and never followed by a spurious `Delete` when immediately satisfied).
#[allow(clippy::too_many_arguments)]
pub fn record_delivery_in_tx(
    tx: &WriteTx<'_>,
    commit_sha: &str,
    min_build_seq: Option<u64>,
    title: &str,
    components: &[&str],
    lane: Option<&str>,
    task_id: Option<&str>,
) -> rusqlite::Result<i64> {
    let comp_vec: Vec<String> = components
        .iter()
        .map(|c| c.trim().to_ascii_lowercase())
        .filter(|c| !c.is_empty())
        .collect();
    if comp_vec.is_empty() {
        return Err(rusqlite::Error::InvalidParameterName(
            "delivery components must not be empty".to_owned(),
        ));
    }
    let comp_json = serde_json::to_string(&comp_vec).unwrap_or_else(|_| "[]".into());
    tx.prepare_cached(
        "INSERT INTO deliveries(commit_sha, min_build_seq, title, lane, task_id, components_json, status, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7)",
    )?
    .execute(params![
        commit_sha.trim(),
        min_build_seq.map(|b| b as i64),
        title.trim(),
        lane,
        task_id,
        comp_json,
        tx.now(),
    ])?;
    let id = tx.last_insert_rowid();
    let _ = settle_deliveries_in_tx_inner(tx, HUB_VERSION_DEVICE_ID, Some(id))?;
    let own_status: String = tx
        .prepare_cached("SELECT status FROM deliveries WHERE id = ?1")?
        .query_row([id], |r| r.get(0))?;
    if own_status == "pending" {
        tx.emit(
            EntityKind::Waiting,
            &format!("delivery:{id}"),
            ChangeOp::Upsert,
        )?;
    }
    Ok(id)
}

/// Evaluates all pending non-triage rows in `deliveries` against the latest `version_reports` of
/// every active (non-removed) device plus `"hub"`. Marks satisfied rows `installed` and deletes
/// their `delivery:{id}` waiting entry.
pub fn settle_deliveries_in_tx(tx: &WriteTx<'_>, trigger_device: &str) -> rusqlite::Result<usize> {
    settle_deliveries_in_tx_inner(tx, trigger_device, None)
}

fn settle_deliveries_in_tx_inner(
    tx: &WriteTx<'_>,
    trigger_device: &str,
    skip_delete_emit_id: Option<i64>,
) -> rusqlite::Result<usize> {
    let pending: Vec<(i64, String, Option<i64>, String)> = {
        let mut st = tx.prepare_cached(
            "SELECT id, commit_sha, min_build_seq, components_json
             FROM deliveries
             WHERE status = 'pending' AND COALESCE(commit_sha, '') <> 'triage'",
        )?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    if pending.is_empty() {
        return Ok(0);
    }

    let latest = latest_active_reports(tx)?;
    let now = tx.now();
    let mut settled = 0usize;

    for (id, commit_sha, min_build_seq, components_json) in pending {
        let components: Vec<String> = serde_json::from_str::<Vec<String>>(&components_json)
            .unwrap_or_default()
            .into_iter()
            .map(|c| c.trim().to_ascii_lowercase())
            .filter(|c| !c.is_empty())
            .collect();
        if components.is_empty() {
            continue;
        }
        let mut matched_device: Option<String> = None;
        let all_satisfied = components.iter().all(|comp| {
            let matching = latest.iter().find(|r| {
                r.component == *comp
                    && version_satisfies(&commit_sha, min_build_seq, &r.commit_sha, r.build_seq)
            });
            if let Some(m) = matching {
                if m.device_id == trigger_device || matched_device.is_none() {
                    matched_device = Some(m.device_id.clone());
                }
                true
            } else {
                false
            }
        });
        if all_satisfied {
            let dev = matched_device.as_deref().unwrap_or(trigger_device);
            tx.prepare_cached(
                "UPDATE deliveries
                 SET status = 'installed', installed_device = ?2, installed_at = ?3
                 WHERE id = ?1 AND status = 'pending'",
            )?
            .execute(params![id, dev, now])?;
            if skip_delete_emit_id != Some(id) {
                tx.emit(
                    EntityKind::Waiting,
                    &format!("delivery:{id}"),
                    ChangeOp::Delete,
                )?;
            }
            settled += 1;
        }
    }
    Ok(settled)
}

#[derive(Debug)]
struct ActiveReport {
    device_id: String,
    component: String,
    commit_sha: String,
    build_seq: Option<i64>,
}

/// Returns the newest `version_reports` row per `(device_id, component)` across `"hub"` and all
/// active (non-removed) devices whose `role`/`platform` matches `component`.
fn latest_active_reports(conn: &Connection) -> rusqlite::Result<Vec<ActiveReport>> {
    let mut st = conn.prepare_cached(
        "SELECT v.device_id, v.component, v.commit_sha, v.build_seq
         FROM version_reports v
         WHERE (
             (v.device_id = ?1 AND LOWER(v.component) = 'hub')
             OR EXISTS (
                 SELECT 1 FROM devices d
                 WHERE d.id = v.device_id
                   AND d.removed_at IS NULL
                   AND (
                       (d.role = 'node' AND LOWER(v.component) = 'node')
                       OR (d.role = 'client' AND LOWER(d.platform) = 'android' AND LOWER(v.component) = 'android')
                       OR (d.role = 'client' AND LOWER(d.platform) <> 'android' AND LOWER(v.component) = 'desktop')
                   )
             )
         )
         AND v.rowid = (
             SELECT w.rowid FROM version_reports w
             WHERE w.device_id = v.device_id AND w.component = v.component
             ORDER BY w.reported_at DESC, w.rowid DESC
             LIMIT 1
         )",
    )?;
    let rows = st.query_map([HUB_VERSION_DEVICE_ID], |r| {
        Ok(ActiveReport {
            device_id: r.get(0)?,
            component: r.get::<_, String>(1)?.to_ascii_lowercase(),
            commit_sha: r.get(2)?,
            build_seq: r.get(3)?,
        })
    })?;
    rows.collect()
}

/// Matches a reported build against a delivery requirement (`docs/tech/v030/schema.sql:559`):
/// compare `build_seq >= min_build_seq` when both carry CI sequence numbers; fall back to git
/// commit SHA equality/prefix when either side is a local build (`build_seq` absent).
fn version_satisfies(
    delivery_commit: &str,
    min_build_seq: Option<i64>,
    reported_commit: &str,
    reported_build_seq: Option<i64>,
) -> bool {
    match (min_build_seq, reported_build_seq) {
        (Some(min_seq), Some(seq)) => seq >= min_seq,
        _ => commit_matches(delivery_commit, reported_commit),
    }
}

/// Strict hex-only git commit match (7..=64 ASCII hex chars, rejecting placeholder strings such as
/// `"dev-local"` / `"head"` and rejecting all-zero null OIDs).
fn commit_matches(expected: &str, reported: &str) -> bool {
    let a = expected.trim().to_ascii_lowercase();
    let b = reported.trim().to_ascii_lowercase();
    let hex_like = |s: &str| {
        (7..=64).contains(&s.len())
            && s.bytes().all(|c| c.is_ascii_hexdigit())
            && !s.bytes().all(|c| c == b'0')
    };
    hex_like(&a) && hex_like(&b) && (a.starts_with(&b) || b.starts_with(&a))
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use ut_protocol::api::types::Component;

    use super::*;
    use crate::api::views::waiting;
    use crate::store::{Store, StoreOptions};

    fn vreport(component: Component, commit: &str, build_seq: Option<u64>) -> VersionReport {
        VersionReport {
            component,
            commit: commit.to_owned(),
            version: "0.30.0".to_owned(),
            build_seq,
            target: Some("aarch64-apple-darwin".to_owned()),
            built_at: Some(1_765_000_000_000),
            externals: Vec::new(),
        }
    }

    #[test]
    fn multi_component_delivery_settles_only_when_every_required_component_upgrades() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();

        let delivery_id = store
            .write_blocking(|tx| -> Result<i64, crate::store::StoreError> {
                tx.execute(
                    "INSERT INTO devices(id, public_key, name, platform, role, created_at)
                     VALUES ('dev_mac', 'pk_mac', 'Owner Mac', 'macos', 'client', ?1)",
                    [tx.now()],
                )?;
                let id = record_delivery_in_tx(
                    tx,
                    "a1b2c3d4e5f60718",
                    Some(42),
                    "修复发件箱预检并同步桌面端",
                    &["hub", "desktop"],
                    None,
                    None,
                )?;
                Ok(id)
            })
            .unwrap();

        // Pending delivery appears in `waiting` as `delivery:{id}` ("还没装上").
        let w0 = store
            .read_blocking(|c| waiting(c).map_err(crate::store::StoreError::from))
            .unwrap();
        assert!(w0.iter().any(|w| w.id == format!("delivery:{delivery_id}")));

        // Hub upgrades to build_seq 42, desktop still on 41 -> remains pending!
        store
            .write_blocking(|tx| -> Result<(), crate::store::StoreError> {
                let s1 = record_version_and_settle_in_tx(
                    tx,
                    HUB_VERSION_DEVICE_ID,
                    &vreport(Component::Hub, "a1b2c3d4e5f60718", Some(42)),
                )?;
                assert_eq!(s1, 0);
                let s2 = record_version_and_settle_in_tx(
                    tx,
                    "dev_mac",
                    &vreport(Component::Desktop, "0000000111111111", Some(41)),
                )?;
                assert_eq!(s2, 0);
                Ok(())
            })
            .unwrap();
        let w1 = store
            .read_blocking(|c| waiting(c).map_err(crate::store::StoreError::from))
            .unwrap();
        assert!(w1.iter().any(|w| w.id == format!("delivery:{delivery_id}")));

        // Desktop upgrades to build_seq 45 (>= 42) -> delivery settles immediately & vanishes from waiting!
        store
            .write_blocking(move |tx| -> Result<(), crate::store::StoreError> {
                let settled = record_version_and_settle_in_tx(
                    tx,
                    "dev_mac",
                    &vreport(Component::Desktop, "ffffffff00000001", Some(45)),
                )?;
                assert_eq!(settled, 1);
                let (st, dev): (String, Option<String>) = tx.query_row(
                    "SELECT status, installed_device FROM deliveries WHERE id = ?1",
                    [delivery_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                assert_eq!(st, "installed");
                assert_eq!(dev.as_deref(), Some("dev_mac"));
                Ok(())
            })
            .unwrap();
        let w2 = store
            .read_blocking(|c| waiting(c).map_err(crate::store::StoreError::from))
            .unwrap();
        assert!(!w2.iter().any(|w| w.id == format!("delivery:{delivery_id}")));
    }

    #[test]
    fn true_a_b_a_rollback_removed_device_and_component_spoofing_cannot_falsely_settle() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();

        store
            .write_blocking(|tx| -> Result<(), crate::store::StoreError> {
                tx.execute(
                    "INSERT INTO devices(id, public_key, name, platform, role, created_at, removed_at)
                     VALUES ('dev_revoked', 'pk_rev', 'Old Phone', 'android', 'client', ?1, ?1)",
                    [tx.now()],
                )?;
                tx.execute(
                    "INSERT INTO devices(id, public_key, name, platform, role, created_at)
                     VALUES ('dev_active', 'pk_act', 'Active Mac', 'macos', 'client', ?1)",
                    [tx.now()],
                )?;
                // 1. Revoked device report is completely ignored (never inserted).
                assert_eq!(
                    record_version_and_settle_in_tx(
                        tx,
                        "dev_revoked",
                        &vreport(Component::Android, "deadbeef12345678", None),
                    )?,
                    0
                );
                let rev_rows: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM version_reports WHERE device_id = 'dev_revoked'",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(rev_rows, 0, "removed device must not write version_reports");

                // 2. Client attempting to spoof Component::Hub is clamped to 'desktop' and cannot settle 'hub'.
                let _ = record_version_and_settle_in_tx(
                    tx,
                    "dev_active",
                    &vreport(Component::Hub, "cafebabe99999999", Some(99)),
                )?;
                let d_hub = record_delivery_in_tx(
                    tx,
                    "cafebabe99999999",
                    Some(99),
                    "Hub fix",
                    &["hub"],
                    None,
                    None,
                )?;
                let st_hub: String = tx.query_row(
                    "SELECT status FROM deliveries WHERE id = ?1",
                    [d_hub],
                    |r| r.get(0),
                )?;
                assert_eq!(st_hub, "pending", "client cannot spoof hub component");

                // 3. True A -> B -> A rollback inside the SAME tx (tied tx.now()):
                //    11111111 -> deadbeef -> 11111111 must demote deadbeef!
                let _ = record_version_and_settle_in_tx(
                    tx,
                    "dev_active",
                    &vreport(Component::Desktop, "1111111122222222", None),
                )?;
                let _ = record_version_and_settle_in_tx(
                    tx,
                    "dev_active",
                    &vreport(Component::Desktop, "deadbeef12345678", None),
                )?;
                let _ = record_version_and_settle_in_tx(
                    tx,
                    "dev_active",
                    &vreport(Component::Desktop, "1111111122222222", None),
                )?;

                let d_android = record_delivery_in_tx(
                    tx,
                    "deadbeef",
                    None,
                    "Android fix",
                    &["android"],
                    None,
                    None,
                )?;
                let d_desktop = record_delivery_in_tx(
                    tx,
                    "deadbeef",
                    None,
                    "Desktop fix",
                    &["desktop"],
                    None,
                    None,
                )?;
                let st_a: String = tx.query_row(
                    "SELECT status FROM deliveries WHERE id = ?1",
                    [d_android],
                    |r| r.get(0),
                )?;
                let st_d: String = tx.query_row(
                    "SELECT status FROM deliveries WHERE id = ?1",
                    [d_desktop],
                    |r| r.get(0),
                )?;
                assert_eq!(st_a, "pending", "revoked device must not settle delivery");
                assert_eq!(st_d, "pending", "A -> B -> A rollback must demote B even with tied tx.now()");
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn local_build_commit_fallback_empty_components_and_independent_waiting_emits() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();

        // Placeholder and all-zero commits never match.
        assert!(!commit_matches("dev-local", "dev-local"));
        assert!(!commit_matches("0000000000000000", "0000000000000000"));
        assert!(!commit_matches("head", "head"));
        assert!(commit_matches("a1b2c3d4e5f6", "a1b2c3d"));

        store
            .write_blocking(|tx| -> Result<(), crate::store::StoreError> {
                // Empty components are rejected.
                assert!(
                    record_delivery_in_tx(tx, "a1b2c3d4e5f6", None, "bad", &[], None, None)
                        .is_err()
                );

                // Local hub build (`build_seq: None`) matching `commit_sha` satisfies a delivery
                // that carries `min_build_seq: Some(42)` (schema.sql:559).
                let d_local = record_delivery_in_tx(
                    tx,
                    "a1b2c3d4e5f6",
                    Some(42),
                    "local build fix",
                    &["hub"],
                    None,
                    None,
                )?;
                let settled = record_version_and_settle_in_tx(
                    tx,
                    HUB_VERSION_DEVICE_ID,
                    &vreport(Component::Hub, "a1b2c3d4e5f67890", None),
                )?;
                assert_eq!(settled, 1, "local build commit match must settle delivery");
                let st: String = tx.query_row(
                    "SELECT status FROM deliveries WHERE id = ?1",
                    [d_local],
                    |r| r.get(0),
                )?;
                assert_eq!(st, "installed");

                // Inserting an already-satisfied delivery does NOT emit Waiting Upsert or Delete.
                let seq_before: i64 = tx.query_row(
                    "SELECT COALESCE(MAX(seq), 0) FROM change_log",
                    [],
                    |r| r.get(0),
                )?;
                let d_already = record_delivery_in_tx(
                    tx,
                    "a1b2c3d4e5f6",
                    Some(42),
                    "already installed",
                    &["hub"],
                    None,
                    None,
                )?;
                let already_events: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM change_log WHERE seq > ?1 AND ref = ?2",
                    params![seq_before, format!("delivery:{d_already}")],
                    |r| r.get(0),
                )?;
                assert_eq!(
                    already_events, 0,
                    "immediately satisfied delivery must not emit spurious Upsert/Delete"
                );

                // Inserting a new pending delivery D2 while an older pending delivery D1 settles
                // MUST still emit `Upsert` for D2!
                tx.execute(
                    "INSERT INTO deliveries(commit_sha, min_build_seq, title, components_json, status, created_at)
                     VALUES ('a1b2c3d4e5f6', 42, 'stale pending d1', '[\"hub\"]', 'pending', ?1)",
                    [tx.now()],
                )?;
                let d1 = tx.last_insert_rowid();
                let seq_mid: i64 = tx.query_row(
                    "SELECT COALESCE(MAX(seq), 0) FROM change_log",
                    [],
                    |r| r.get(0),
                )?;
                let d2 = record_delivery_in_tx(
                    tx,
                    "ffffffff11111111",
                    Some(999),
                    "future pending d2",
                    &["hub"],
                    None,
                    None,
                )?;
                let d1_del: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM change_log WHERE seq > ?1 AND ref = ?2 AND op = 'delete'",
                    params![seq_mid, format!("delivery:{d1}")],
                    |r| r.get(0),
                )?;
                let d2_up: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM change_log WHERE seq > ?1 AND ref = ?2 AND op = 'upsert'",
                    params![seq_mid, format!("delivery:{d2}")],
                    |r| r.get(0),
                )?;
                assert_eq!(d1_del, 1);
                assert_eq!(d2_up, 1, "D2 must still emit Upsert even when D1 settled in same pass");
                Ok(())
            })
            .unwrap();
    }
}
