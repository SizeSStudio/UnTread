//! `ut-hub`: UnTread knowledge-base library, multi-source collectors, standalone read-only MCP
//! stdio server, and the `ut` CLI built on `ut-kb`.

pub mod boot;
pub mod chart;
pub mod config;
pub mod home;
pub mod internal_id;
pub mod kb;
pub mod redact;
pub mod sources;
pub mod store;

/// Version banner for the `ut` binary.
pub fn print_bootstrap_banner(bin_name: &str) {
    println!(
        "{bin_name} v{} (schema v{})",
        env!("CARGO_PKG_VERSION"),
        store::SCHEMA_VERSION,
    );
}
