//! `change_log` → `Durable` events. The log only says which entity changed; the view is read when the
//! event is sent, so several changes to one entity in a batch collapse into its latest state.

use std::collections::HashMap;

use rusqlite::Connection;
use ut_protocol::api::stream::{Change, Durable};
use ut_protocol::api::types::{DeviceId, Seq};
use ut_protocol::api::views::{EntityKind, EntityView};

use super::views::{self, NodeLive};
use crate::config::roles::RoleTable;
use crate::lane::wire_parse;

/// Rows read per batch while replaying.
pub(crate) const BATCH: i64 = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChangeRow {
    pub seq: Seq,
    pub ts: i64,
    pub entity: String,
    pub id: String,
    pub op: String,
}

/// `kv` key holding the newest `seq` a prune removed: the replay watermark.
const FLOOR_KEY: &str = "change_log_floor";

/// The replay watermark: a cursor below it has lost rows behind it → `Reset`. It is the larger of the
/// recorded prune floor and `MIN(seq) - 1`, so a prune that forgot to record it still can't slip a gap
/// through.
pub(crate) fn replay_floor(c: &Connection) -> rusqlite::Result<Seq> {
    use rusqlite::OptionalExtension as _;
    let recorded: Option<Seq> = c
        .query_row(
            "SELECT CAST(value_json AS INTEGER) FROM kv WHERE key = ?1",
            [FLOOR_KEY],
            |r| r.get(0),
        )
        .optional()?;
    let oldest: Option<Seq> = c.query_row("SELECT MIN(seq) FROM change_log", [], |r| r.get(0))?;
    Ok(recorded
        .unwrap_or(0)
        .max(oldest.map(|o| o - 1).unwrap_or(0)))
}

/// Drops log rows older than `before_ts` and raises the watermark in the same transaction. The retention
/// job (7 days, schema) calls this; until it is wired, nothing prunes.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn prune_before(c: &Connection, before_ts: i64, now: i64) -> rusqlite::Result<usize> {
    let cut: Option<Seq> = c.query_row(
        "SELECT MAX(seq) FROM change_log WHERE ts < ?1",
        [before_ts],
        |r| r.get(0),
    )?;
    let Some(cut) = cut else {
        return Ok(0);
    };
    let n = c.execute("DELETE FROM change_log WHERE seq <= ?1", [cut])?;
    c.execute(
        "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value_json = MAX(CAST(value_json AS INTEGER), excluded.value_json),
                                        updated_at = excluded.updated_at",
        rusqlite::params![FLOOR_KEY, cut.to_string(), now],
    )?;
    Ok(n)
}

/// One replay step after `from`, bounded by `upto` and `limit` rows: the coalesced rows to send and the
/// cursor to continue from (a short batch reached `upto`; a full one continues from its last row).
pub(crate) fn next_batch(
    c: &Connection,
    from: Seq,
    upto: Seq,
    limit: i64,
) -> rusqlite::Result<(Vec<ChangeRow>, Seq)> {
    let rows = changes(c, from, upto, limit)?;
    let full = rows.len() as i64 == limit;
    let next = match rows.last() {
        Some(r) if full => r.seq,
        _ => upto,
    };
    Ok((coalesce(rows), next))
}

pub(crate) fn changes(
    c: &Connection,
    after: Seq,
    upto: Seq,
    limit: i64,
) -> rusqlite::Result<Vec<ChangeRow>> {
    c.prepare_cached(
        "SELECT seq, ts, entity, ref, op FROM change_log WHERE seq > ?1 AND seq <= ?2
         ORDER BY seq LIMIT ?3",
    )?
    .query_map(rusqlite::params![after, upto, limit], |r| {
        Ok(ChangeRow {
            seq: r.get(0)?,
            ts: r.get(1)?,
            entity: r.get(2)?,
            id: r.get(3)?,
            op: r.get(4)?,
        })
    })?
    .collect()
}

/// Keeps the last row per entity, in seq order. Safe because views are read now, not at log time.
pub(crate) fn coalesce(rows: Vec<ChangeRow>) -> Vec<ChangeRow> {
    let mut last: HashMap<(String, String), usize> = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        last.insert((r.entity.clone(), r.id.clone()), i);
    }
    rows.into_iter()
        .enumerate()
        .filter(|(i, r)| last.get(&(r.entity.clone(), r.id.clone())) == Some(i))
        .map(|(_, r)| r)
        .collect()
}

/// `None` for entity kinds this build does not know (a newer writer); the cursor still advances.
pub(crate) fn durable(
    c: &Connection,
    roles: &RoleTable,
    live: &dyn Fn(&DeviceId) -> NodeLive,
    tz: &jiff::tz::TimeZone,
    row: &ChangeRow,
) -> rusqlite::Result<Option<Durable>> {
    let Some(kind) = wire_parse::<EntityKind>(&row.entity) else {
        return Ok(None);
    };
    let view = if row.op == "delete" {
        None
    } else {
        view(c, roles, live, tz, kind, &row.id)?
    };
    let change = match view {
        Some(data) => Change::Upsert {
            data: Box::new(data),
        },
        None => Change::Delete {
            entity: kind,
            id: row.id.clone(),
        },
    };
    Ok(Some(Durable {
        seq: row.seq,
        ts: row.ts,
        change,
    }))
}

fn view(
    c: &Connection,
    roles: &RoleTable,
    live: &dyn Fn(&DeviceId) -> NodeLive,
    tz: &jiff::tz::TimeZone,
    kind: EntityKind,
    id: &str,
) -> rusqlite::Result<Option<EntityView>> {
    Ok(match kind {
        EntityKind::Thread => views::thread(c, id)?.map(EntityView::Thread),
        EntityKind::Run => views::run(c, id)?.map(EntityView::Run),
        EntityKind::Input => views::input(c, id)?.map(EntityView::Input),
        EntityKind::Item => views::item(c, id)?.map(EntityView::Item),
        EntityKind::Approval => views::approval(c, id)?.map(EntityView::Approval),
        EntityKind::Outbox => views::outbox(c, id)?.map(EntityView::Outbox),
        EntityKind::Task => views::task(c, id, roles)?.map(EntityView::Task),
        EntityKind::Project => views::project(c, id)?.map(EntityView::Project),
        EntityKind::Seat => Some(EntityView::Seat(views::seat(c, roles, live)?)),
        EntityKind::Device => views::device(c, id)?.map(EntityView::Device),
        EntityKind::Node => views::node(c, id, live)?.map(EntityView::Node),
        EntityKind::Waiting => views::waiting_in_tz(c, tz)?
            .into_iter()
            .find(|w| w.id == id)
            .map(EntityView::Waiting),
        EntityKind::Progress => views::progress(c, id)?.map(EntityView::Progress),
        EntityKind::Review => views::review(c, id)?.map(EntityView::Review),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(seq: i64, entity: &str, id: &str) -> ChangeRow {
        ChangeRow {
            seq,
            ts: 0,
            entity: entity.into(),
            id: id.into(),
            op: "upsert".into(),
        }
    }

    #[test]
    fn coalesce_keeps_latest_per_entity_in_order() {
        let out = coalesce(vec![
            row(1, "run", "a"),
            row(2, "thread", "x"),
            row(3, "run", "a"),
            row(4, "input", "1"),
        ]);
        let seqs: Vec<_> = out.iter().map(|r| r.seq).collect();
        assert_eq!(seqs, vec![2, 3, 4]);
    }

    fn log_db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE kv (key TEXT PRIMARY KEY, value_json TEXT NOT NULL, updated_at INTEGER NOT NULL);
             CREATE TABLE change_log (seq INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL,
                                      entity TEXT NOT NULL, ref TEXT NOT NULL, op TEXT NOT NULL);",
        )
        .unwrap();
        c
    }

    fn append(c: &Connection, ts: i64, id: &str) -> Seq {
        c.execute(
            "INSERT INTO change_log(ts, entity, ref, op) VALUES (?1, 'run', ?2, 'upsert')",
            rusqlite::params![ts, id],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    fn top(c: &Connection) -> Seq {
        c.query_row("SELECT COALESCE(MAX(seq), 0) FROM change_log", [], |r| {
            r.get(0)
        })
        .unwrap()
    }

    #[test]
    fn prune_raises_the_watermark() {
        let c = log_db();
        for i in 0..5 {
            append(&c, i, "a");
        }
        assert_eq!(replay_floor(&c).unwrap(), 0);
        assert_eq!(prune_before(&c, 3, 99).unwrap(), 3);
        assert_eq!(replay_floor(&c).unwrap(), 3);
        // Even with every row gone, the watermark remembers what was cut.
        assert_eq!(prune_before(&c, 100, 99).unwrap(), 2);
        assert_eq!(replay_floor(&c).unwrap(), 5);
        // A later, smaller prune never lowers it.
        append(&c, 200, "b");
        assert_eq!(prune_before(&c, 0, 99).unwrap(), 0);
        assert_eq!(replay_floor(&c).unwrap(), 5);
    }

    #[test]
    fn replay_crosses_batches_without_gaps() {
        // More rows than one batch: every row comes back once, in order.
        let c = log_db();
        for i in 0..(BATCH * 2 + 37) {
            append(&c, 0, &format!("e{i}"));
        }
        let upto = top(&c);
        let (mut cursor, mut seen) = (0, Vec::new());
        while cursor < upto {
            let (rows, next) = next_batch(&c, cursor, upto, BATCH).unwrap();
            seen.extend(rows.into_iter().map(|r| r.seq));
            assert!(next > cursor);
            cursor = next;
        }
        assert_eq!(seen, (1..=upto).collect::<Vec<_>>());
    }

    #[derive(Debug, Clone)]
    enum Op {
        Append(u8),
        /// One replay step of the consumer.
        Step,
    }

    use proptest::prelude::*;

    proptest::proptest! {
        /// Independent model: each entity's latest seq, plus the consumer's cursor. Whatever the interleaving
        /// of writes and replay steps (and batch size), the consumer sees strictly increasing seqs (no
        /// duplicates, no reordering), and once caught up its last event per entity is that entity's latest
        /// change after the starting cursor (nothing lost).
        #[test]
        fn replay_is_complete_ordered_and_duplicate_free(
            pre in proptest::collection::vec(0u8..6, 0..30),
            ops in proptest::collection::vec(
                proptest::prop_oneof![(0u8..6).prop_map(Op::Append), proptest::strategy::Just(Op::Step)],
                0..80,
            ),
            limit in 1i64..8,
            start_frac in 0.0f64..=1.0,
        ) {
            let c = log_db();
            let mut latest: HashMap<String, Seq> = HashMap::new();
            for e in &pre {
                let id = format!("e{e}");
                let s = append(&c, 0, &id);
                latest.insert(id, s);
            }
            let start = (top(&c) as f64 * start_frac) as Seq;
            let mut want: HashMap<String, Seq> =
                latest.iter().filter(|(_, s)| **s > start).map(|(k, v)| (k.clone(), *v)).collect();
            let mut cursor = start;
            let mut got: Vec<(Seq, String)> = Vec::new();
            let step = |cursor: &mut Seq, got: &mut Vec<(Seq, String)>| {
                let upto = top(&c);
                if *cursor >= upto {
                    return;
                }
                let (rows, next) = next_batch(&c, *cursor, upto, limit).unwrap();
                got.extend(rows.into_iter().map(|r| (r.seq, r.id)));
                *cursor = next;
            };
            for op in ops {
                match op {
                    Op::Append(e) => {
                        let id = format!("e{e}");
                        let s = append(&c, 0, &id);
                        want.insert(id, s);
                    }
                    Op::Step => step(&mut cursor, &mut got),
                }
            }
            while cursor < top(&c) {
                step(&mut cursor, &mut got);
            }
            prop_assert!(got.windows(2).all(|w| w[0].0 < w[1].0), "not strictly increasing: {got:?}");
            prop_assert!(got.iter().all(|(s, _)| *s > start));
            let mut last: HashMap<String, Seq> = HashMap::new();
            for (s, id) in &got {
                last.insert(id.clone(), *s);
            }
            prop_assert_eq!(last, want);
        }
    }
}
