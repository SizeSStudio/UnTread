//! `ut-interop-tests`: cross-stack Rust <-> TS wire parity, SQLite in-place compatibility, and TLA+ invariants (`P-R3`).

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
