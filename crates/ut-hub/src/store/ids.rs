//! Prefixed ids (schema.md「id」): `<prefix>_<ms36><4hex>`, time-sortable within a prefix, opaque on the wire.

use super::now_ms;

/// Base-36 of a millisecond timestamp (8 chars until year 2059, so ids sort lexically by time).
pub fn ms36(ms: i64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut n = ms.max(0) as u64;
    if n == 0 {
        return "0".into();
    }
    let mut out = Vec::with_capacity(9);
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// Suffix source: a per-process counter from a random start. Ids made in the same millisecond (a
/// handoff and its segments, reviews and cards, all in one transaction) then differ unless 65 536 are
/// made in one millisecond; random draws collided once in a few thousand handoffs (seat proptest), and a
/// colliding `rv_` id would be dropped by `INSERT OR IGNORE`.
static SUFFIX: std::sync::LazyLock<std::sync::atomic::AtomicU16> =
    std::sync::LazyLock::new(|| std::sync::atomic::AtomicU16::new(fastrand::u16(..)));

/// `ob_…`, `ap_…`, `pj_…`, `th_…`, `ho_…`, `rv_…`.
pub fn new_id(prefix: &str) -> String {
    let n = SUFFIX.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{prefix}_{}{n:04x}", ms36(now_ms()))
}

/// `r_<ms36>_<6hex>` (runs are hot; the wider suffix keeps same-millisecond runs on many lanes apart).
pub fn new_run_id() -> String {
    format!("r_{}_{:06x}", ms36(now_ms()), fastrand::u32(..0x0100_0000))
}

/// Next task id `t<n>` from `kv task.seq` (schema.md `tasks`), in the caller's write transaction so two
/// writers never take the same number.
pub fn next_task_id(tx: &super::WriteTx<'_>) -> rusqlite::Result<String> {
    let n: i64 = tx.query_row(
        "INSERT INTO kv(key, value_json, updated_at) VALUES ('task.seq', '1', ?1)
         ON CONFLICT(key) DO UPDATE SET value_json = CAST(CAST(value_json AS INTEGER) + 1 AS TEXT),
                                        updated_at = excluded.updated_at
         RETURNING CAST(value_json AS INTEGER)",
        [tx.now()],
        |r| r.get(0),
    )?;
    Ok(format!("t{n}"))
}

/// Thread lane id `th_<ms36><4hex>`.
pub fn new_thread_lane() -> String {
    new_id("th")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_made_together_never_collide() {
        let ids: std::collections::HashSet<String> = (0..10_000).map(|_| new_id("ho")).collect();
        assert_eq!(ids.len(), 10_000);
    }

    #[test]
    fn ms36_is_fixed_width_and_sortable_for_current_era() {
        let a = ms36(1_765_000_000_000);
        let b = ms36(1_765_000_000_001);
        assert_eq!(a.len(), 8);
        assert!(a < b);
        assert_eq!(ms36(0), "0");
    }

    #[test]
    fn id_shapes() {
        let ob = new_id("ob");
        assert!(ob.starts_with("ob_") && ob.len() == 3 + 8 + 4, "{ob}");
        let r = new_run_id();
        assert!(r.starts_with("r_") && r.len() == 2 + 8 + 1 + 6, "{r}");
    }
}
