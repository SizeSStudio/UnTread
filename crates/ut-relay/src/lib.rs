//! `ut-relay`: end-to-end encrypted Noise NK ciphertext relay (`docs/tech/06-relay.md`, `12-rust-migration.md`).
//!
//! Never holds keys, never buffers plaintext, and imports only `ut-protocol`.

/// Default loopback listening port matching `relay.yaml` baseline.
pub const DEFAULT_RELAY_PORT: u16 = 7840;

/// Wire protocol version served by this relay build.
pub const fn supported_protocol_version() -> u32 {
    ut_protocol::PROTOCOL_VERSION
}
