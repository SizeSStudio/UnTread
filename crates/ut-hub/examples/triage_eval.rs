//! Scores triage model answers against a gold set (README Q10, 12 §2.3). Offline; reads two local files.
//!
//! ```text
//! cargo run -p ut-hub --example triage_eval -- <gold.jsonl> <answers.jsonl>
//! ```
//!
//! Formats are documented in `crates/ut-hub/src/triage/eval.rs`. Every answer goes through the production
//! validator, floor and closing rule (`triage::eval::run_answer`, the same path as `run_case`) before it
//! is scored; a failed call takes the give-up path. Prints the report as JSON and exits 1 when a Q10
//! threshold is not met. The 50-case gold set stays on the init machine (it is built from real messages).

use ut_hub::triage::eval::{AnswerCase, GoldCase, candidates_from_answers, parse_jsonl, score};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [gold, answers] = args.as_slice() else {
        eprintln!("usage: triage_eval <gold.jsonl> <answers.jsonl>");
        std::process::exit(2);
    };
    let read = |p: &str| std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{p}: {e}"));
    let gold: Vec<GoldCase> = parse_jsonl(&read(gold)).unwrap_or_else(|e| panic!("gold: {e}"));
    let answers: Vec<AnswerCase> =
        parse_jsonl(&read(answers)).unwrap_or_else(|e| panic!("answers: {e}"));
    let cands = candidates_from_answers(&gold, &answers).unwrap_or_else(|e| panic!("run: {e}"));
    let report = score(&gold, &cands);
    println!(
        "{}",
        serde_json::to_string_pretty(&report).unwrap_or_default()
    );
    if !report.pass {
        std::process::exit(1);
    }
}
