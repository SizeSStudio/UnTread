//! `agent-home` memory git repository (`gix`) and §4.3 single-source-of-truth managed rules.

pub mod anchors;
pub mod dream;
pub mod repo;
pub mod rules;

#[cfg(test)]
mod tests;

pub use repo::{
    CommitSummary, MemoryError, MemoryListItem, MemoryPage, MemoryRepo, MemorySearchHit,
    MemoryVisibility, SelfProfileDoc, WriteGuard, WritePageResult,
};
pub use rules::{
    LONG_TERM_RULES_PATH, MANAGED_END_MARKER, MANAGED_START_PREFIX, MAX_RULES_BYTES, RulesError,
    build_managed_rules, render_managed_block,
};
