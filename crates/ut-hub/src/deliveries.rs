//! Delivery closure & version-report matching (`docs/tech/12-rust-migration.md` §4.4).
//!
//! "「修好了」以我设备为准":
//! - `ut-hub` (on boot), `ut-node` (on hello & `NodeFrame::Version`), and desktop/Android clients
//!   (on `ChannelHello` after auth) all report their running [`VersionReport`] into `version_reports`.
//! - Every pending row in `deliveries` stays visible in「等你 N」(`WaitingKind::NotInstalled`)
//!   until EVERY component listed in `components_json` has an active device whose latest reported
//!   version satisfies `min_build_seq` (or exact/prefix commit SHA when `min_build_seq` is absent).

use rusqlite::{Connection, params};
use ut_protocol::api::types::VersionReport;
use ut_protocol::api::views::EntityKind;

use crate::lane::wire_str;
use crate::store::{ChangeOp, WriteTx};

/// Synthetic `version_reports.device_id` used when `ut-hub` reports its own running build on boot.
pub const HUB_VERSION_DEVICE_ID: &str = "hub";

/// Records a running component's [`VersionReport`] into `version_reports`, emits a device update
/// for paired devices, and settles any pending `deliveries` whose required components are now met.
pub fn record_version_and_settle_in_tx(
    tx: &WriteTx<'_>,
    device_id: &str,
    v: &VersionReport,
) -> rusqlite::Result<usize> {
    let comp = wire_str(&v.component);
    tx.prepare_cached(
        "INSERT INTO version_reports(device_id, component, commit_sha, version, build_seq, target, built_at,
                                     externals_json, reported_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(device_id, component, commit_sha) DO UPDATE SET
           version = excluded.version, build_seq = excluded.build_seq, target = excluded.target,
           built_at = excluded.built_at, externals_json = excluded.externals_json,
           reported_at = excluded.reported_at",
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
        tx.now(),
    ])?;
    if device_id != HUB_VERSION_DEVICE_ID {
        tx.emit(EntityKind::Device, device_id, ChangeOp::Upsert)?;
    }
    settle_deliveries_in_tx(tx, device_id)
}

/// Inserts a new pending delivery row ("还没装上") and immediately checks whether active devices
/// already satisfy it. If still pending, emits `EntityKind::Waiting` (`delivery:{id}`) so clients
/// show it in「等你 N」at once.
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
    let settled = settle_deliveries_in_tx(tx, HUB_VERSION_DEVICE_ID)?;
    if settled == 0 {
        tx.emit(EntityKind::Waiting, &format!("delivery:{id}"), ChangeOp::Upsert)?;
    }
    Ok(id)
}

/// Evaluates all pending non-triage rows in `deliveries` against the latest `version_reports` of
/// every active (non-removed) device plus `"hub"`. Marks satisfied rows `installed` and deletes
/// their `delivery:{id}` waiting entry.
pub fn settle_deliveries_in_tx(
    tx: &WriteTx<'_>,
    trigger_device: &str,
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
            let dev = matched_device
                .as_deref()
                .unwrap_or(trigger_device);
            tx.prepare_cached(
                "UPDATE deliveries
                 SET status = 'installed', installed_device = ?2, installed_at = ?3
                 WHERE id = ?1 AND status = 'pending'",
            )?
            .execute(params![id, dev, now])?;
            tx.emit(EntityKind::Waiting, &format!("delivery:{id}"), ChangeOp::Delete)?;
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
/// active (non-removed) devices in `devices`.
fn latest_active_reports(conn: &Connection) -> rusqlite::Result<Vec<ActiveReport>> {
    let mut st = conn.prepare_cached(
        "SELECT v.device_id, v.component, v.commit_sha, v.build_seq
         FROM version_reports v
         WHERE (v.device_id = ?1
                OR EXISTS (SELECT 1 FROM devices d WHERE d.id = v.device_id AND d.removed_at IS NULL))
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

fn version_satisfies(
    delivery_commit: &str,
    min_build_seq: Option<i64>,
    reported_commit: &str,
    reported_build_seq: Option<i64>,
) -> bool {
    if let Some(min_seq) = min_build_seq {
        return reported_build_seq.is_some_and(|seq| seq >= min_seq);
    }
    commit_matches(delivery_commit, reported_commit)
}

fn commit_matches(expected: &str, reported: &str) -> bool {
    let a = expected.trim().to_ascii_lowercase();
    let b = reported.trim().to_ascii_lowercase();
    if a.is_empty()
        || b.is_empty()
        || matches!(a.as_str(), "dev" | "unknown" | "local" | "none" | "triage")
        || matches!(b.as_str(), "dev" | "unknown" | "local" | "none")
    {
        return false;
    }
    if a == b {
        return true;
    }
    let hex_like = |s: &str| s.len() >= 7 && s.bytes().all(|c| c.is_ascii_hexdigit());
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
    fn removed_device_and_rolled_back_device_cannot_falsely_settle_delivery() {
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
                // Revoked device reported new commit, active device upgraded then rolled back!
                let _ = record_version_and_settle_in_tx(
                    tx,
                    "dev_revoked",
                    &vreport(Component::Android, "deadbeef12345678", None),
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
                assert_eq!(st_a, "pending", "removed device must not satisfy delivery");
                assert_eq!(
                    st_d, "pending",
                    "rolled-back device must not satisfy delivery via older row"
                );
                Ok(())
            })
            .unwrap();
    }
}
