//! Scores triage outputs against a gold set (README Q10, 12 §2.3). Offline; reads two local files.
//!
//! ```text
//! cargo run -p ut-hub --example triage_eval -- <gold.jsonl> <candidate.jsonl>
//! ```
//!
//! Formats are documented in `crates/ut-hub/src/triage/eval.rs`. Prints the report as JSON and exits 1
//! when a Q10 threshold is not met. The 50-case gold set stays on the init machine (it is built from real
//! messages); running candidate agents over it goes through the `triage` role (`triage::eval::run_case`).

use ut_hub::triage::eval::{CandidateCase, GoldCase, parse_jsonl, score};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [gold, cand] = args.as_slice() else {
        eprintln!("usage: triage_eval <gold.jsonl> <candidate.jsonl>");
        std::process::exit(2);
    };
    let read = |p: &str| std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{p}: {e}"));
    let gold: Vec<GoldCase> = parse_jsonl(&read(gold)).unwrap_or_else(|e| panic!("gold: {e}"));
    let cands: Vec<CandidateCase> =
        parse_jsonl(&read(cand)).unwrap_or_else(|e| panic!("candidate: {e}"));
    let report = score(&gold, &cands);
    println!(
        "{}",
        serde_json::to_string_pretty(&report).unwrap_or_default()
    );
    if !report.pass {
        std::process::exit(1);
    }
}
