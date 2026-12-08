//! `ut-hub-db`: in-place SQLite schema & Single-Writer + Read-Only Pool actor (`docs/tech/12-rust-migration.md` G3, G10).
//!
//! Embeds the exact frozen `hub/src/db/v1.sql`..`v9.sql` single-source-of-truth files directly via `include_str!`
//! so `scripts/check-migrations-frozen.sh` guards both TS and Rust builds simultaneously.

/// Target `PRAGMA user_version` for in-place `sbot.db` compatibility.
pub const TARGET_USER_VERSION: u32 = 9;

/// Supported wire protocol version from `ut-protocol`.
pub const WIRE_PROTOCOL_VERSION: u32 = ut_protocol::PROTOCOL_VERSION;

/// Single-source-of-truth frozen SQL migrations (`v1` through `v9`).
pub const FROZEN_MIGRATIONS: [(u32, &str); 9] = [
    (1, include_str!("../../../hub/src/db/v1.sql")),
    (2, include_str!("../../../hub/src/db/v2.sql")),
    (3, include_str!("../../../hub/src/db/v3.sql")),
    (4, include_str!("../../../hub/src/db/v4.sql")),
    (5, include_str!("../../../hub/src/db/v5.sql")),
    (6, include_str!("../../../hub/src/db/v6.sql")),
    (7, include_str!("../../../hub/src/db/v7.sql")),
    (8, include_str!("../../../hub/src/db/v8.sql")),
    (9, include_str!("../../../hub/src/db/v9.sql")),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_nine_frozen_migrations_are_embedded_in_order() {
        assert_eq!(FROZEN_MIGRATIONS.len() as u32, TARGET_USER_VERSION);
        for (idx, (ver, sql)) in FROZEN_MIGRATIONS.iter().enumerate() {
            assert_eq!(*ver, (idx as u32) + 1);
            assert!(!sql.trim().is_empty(), "migration v{ver}.sql must not be empty");
        }
        assert!(
            FROZEN_MIGRATIONS[0].1.contains("tokenize='trigram'"),
            "v1.sql must retain trigram FTS5 definitions for G3 compatibility"
        );
    }
}
