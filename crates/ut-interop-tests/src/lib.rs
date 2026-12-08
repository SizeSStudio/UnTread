//! `ut-interop-tests`: in-place data compatibility (`sbot.db` v9, `kb.db`, Pi JSONL) and TLA+ invariants (`P-R3`).
//! No Rust <-> TS wire parity: R7 replaces every end at once (`docs/tech/12-rust-migration.md` §0.1).

#[cfg(test)]
mod tests {
    #[test]
    fn protocol_relay_and_db_versions_align() {
        assert_eq!(
            ut_relay::supported_protocol_version(),
            ut_protocol::PROTOCOL_VERSION
        );
        assert_eq!(ut_hub_db::TARGET_USER_VERSION, 9);
        assert_eq!(ut_kb::ingest::BUILTIN_ONLINE_SOURCES.len(), 4);
    }
}
