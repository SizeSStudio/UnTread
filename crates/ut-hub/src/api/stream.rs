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

/// Oldest retained `seq` (`None` = empty log). A cursor older than `oldest - 1` has a gap → `Reset`.
pub(crate) fn oldest_seq(c: &Connection) -> rusqlite::Result<Option<Seq>> {
    c.query_row("SELECT MIN(seq) FROM change_log", [], |r| r.get(0))
}

pub(crate) fn changes(c: &Connection, after: Seq, upto: Seq) -> rusqlite::Result<Vec<ChangeRow>> {
    c.prepare_cached(
        "SELECT seq, ts, entity, ref, op FROM change_log WHERE seq > ?1 AND seq <= ?2
         ORDER BY seq LIMIT ?3",
    )?
    .query_map(rusqlite::params![after, upto, BATCH], |r| {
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
    row: &ChangeRow,
) -> rusqlite::Result<Option<Durable>> {
    let Some(kind) = wire_parse::<EntityKind>(&row.entity) else {
        return Ok(None);
    };
    let view = if row.op == "delete" {
        None
    } else {
        view(c, roles, live, kind, &row.id)?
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
        EntityKind::Waiting => views::waiting(c)?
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
}
