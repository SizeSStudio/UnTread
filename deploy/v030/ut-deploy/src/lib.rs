//! `ut-deploy`: put a signed prebuilt release on the VPS and keep the hub up (12 §7.2 G1).
//!
//! Fetch `SHA256SUMS` + `SHA256SUMS.sig` → verify with the compiled-in key → fetch `VERSION` and this arch's
//! binaries, each checked against the signed sums → `releases/<tag>/` → stop hub, snapshot `ut.db`, switch `current`
//! atomically, start hub → no `hub up` from that run within 15 s → restore the snapshot, switch back, record
//! `ROLLBACK_FROM`. Release format: `deploy/v030/RELEASE.md`; server layout and units: `deploy/v030/README.md`.

pub mod deploy;
mod error;
mod exec;
pub mod key;
pub mod release;
pub mod service;
pub mod source;

pub use error::{Error, Result};
