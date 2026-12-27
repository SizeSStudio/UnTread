from __future__ import annotations

import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import textwrap
import unittest


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "eval-kb-recall.py"


FAKE_UT = """#!/usr/bin/env python3
import json
import os
import sys
import time

args = sys.argv[1:]
log_path = os.environ.get("FAKE_UT_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as handle:
        handle.write(json.dumps(args) + "\\n")

query = ""
if "--topic" in args:
    query = args[args.index("--topic") + 1]
elif "--query" in args:
    query = args[args.index("--query") + 1]

if query == "slow":
    time.sleep(4)
elif query == "nonzero":
    print("synthetic command failure", file=sys.stderr)
    raise SystemExit(7)
elif query == "bad-json":
    print("not json")
    raise SystemExit(0)
elif "context-pack" in args:
    print(json.dumps({
        "topic": query,
        "entities": [{"id": "ent:pack", "name": "Pack entity"}],
        "claims": [],
        "recent_facts": [{"artifact_id": "art:chat", "snippet": "idle banter"}],
        "related_decisions": [] if query == "empty" else [{
            "decision_key": "dec:alpha",
            "artifact_id": "art:alpha",
            "entity_id": "ent:alpha",
            "decision_text": "Use alpha rollout",
        }],
        "timeline": [],
        "completeness": {"status": "complete"},
    }))
elif "recall" in args:
    print(json.dumps([] if query == "empty" else [{
        "decision_key": "dec:alpha",
        "artifact_id": "art:alpha",
        "entity_id": "ent:alpha",
        "decision_text": "Use alpha rollout",
    }]))
elif "pending" in args:
    print(json.dumps({
        "scope": "owner",
        "items": [{"artifact_id": "art:pending", "conversation_title": "Synthetic thread"}],
    }))
else:
    print(json.dumps({}))
"""


class EvalKbRecallTests(unittest.TestCase):
    def write_fake_ut(self, directory: Path) -> Path:
        path = directory / "fake-ut"
        path.write_text(textwrap.dedent(FAKE_UT), encoding="utf-8")
        path.chmod(path.stat().st_mode | stat.S_IXUSR)
        return path

    def write_cases(self, directory: Path, rows: list[dict]) -> Path:
        path = directory / "cases.jsonl"
        with path.open("w", encoding="utf-8") as handle:
            for row in rows:
                handle.write(json.dumps(row, ensure_ascii=False) + "\n")
        return path

    def run_eval(self, cases: Path, fake_ut: Path, *extra: str, env: dict | None = None):
        command = [
            sys.executable,
            str(SCRIPT),
            "--cases",
            str(cases),
            "--ut-bin",
            str(fake_ut),
            *extra,
        ]
        process_env = os.environ.copy()
        process_env["PYTHONDONTWRITEBYTECODE"] = "1"
        if env:
            process_env.update(env)
        return subprocess.run(command, capture_output=True, text=True, env=process_env)

    def test_evaluates_all_read_only_commands_and_hides_values_by_default(self):
        with tempfile.TemporaryDirectory() as raw_dir:
            directory = Path(raw_dir)
            fake_ut = self.write_fake_ut(directory)
            log = directory / "calls.jsonl"
            cases = self.write_cases(
                directory,
                [
                    {
                        "id": "ctx",
                        "command": "context-pack",
                        "query": "synthetic topic",
                        "scope": "work_only",
                        "expect": {
                            "must_include": [
                                {"decision_key": "dec:alpha"},
                                {"artifact_id": "art:alpha"},
                                {"entity_id": "ent:alpha"},
                                {"text": "Use alpha"},
                            ],
                            "max_noise": 0,
                        },
                    },
                    {
                        "id": "recall-empty",
                        "command": "decision-recall",
                        "query": "empty",
                        "scope": "owner",
                        "expect": {"expect_empty_decisions": True},
                    },
                    {
                        "id": "pending-case",
                        "command": "pending",
                        "query": "pending annotation",
                        "scope": "owner",
                        "expect": {"must_include": [{"artifact_id": "art:pending"}]},
                    },
                ],
            )
            result = self.run_eval(cases, fake_ut, "--json", env={"FAKE_UT_LOG": str(log)})
            self.assertEqual(result.returncode, 0, result.stderr)
            report = json.loads(result.stdout)
            self.assertEqual(report["summary"]["passed"], 3)
            self.assertEqual(report["summary"]["hit_rate"], 1.0)
            self.assertNotIn("synthetic topic", result.stdout)
            self.assertNotIn("dec:alpha", result.stdout)

            calls = [json.loads(line) for line in log.read_text(encoding="utf-8").splitlines()]
            self.assertIn(
                ["kb", "context-pack", "--topic", "synthetic topic", "--scope", "work_only", "--json"],
                calls,
            )
            self.assertIn(
                ["kb", "decision", "recall", "--query", "empty", "--scope", "owner", "--json"],
                calls,
            )
            self.assertIn(["kb", "pending", "--scope", "owner", "--json"], calls)

    def test_failure_and_process_errors_are_separate_and_control_exit_code(self):
        with tempfile.TemporaryDirectory() as raw_dir:
            directory = Path(raw_dir)
            fake_ut = self.write_fake_ut(directory)
            cases = self.write_cases(
                directory,
                [
                    {
                        "id": "fail-case",
                        "command": "decision-recall",
                        "query": "alpha",
                        "scope": "owner",
                        "expect": {"must_include": [{"decision_key": "dec:missing"}]},
                    },
                    {
                        "id": "json-error",
                        "command": "decision-recall",
                        "query": "bad-json",
                        "scope": "owner",
                        "expect": {"max_noise": 9},
                    },
                    {
                        "id": "exit-error",
                        "command": "decision-recall",
                        "query": "nonzero",
                        "scope": "owner",
                        "expect": {"max_noise": 9},
                    },
                    {
                        "id": "timeout-error",
                        "command": "decision-recall",
                        "query": "slow",
                        "scope": "owner",
                        "expect": {"max_noise": 9},
                    },
                ],
            )
            result = self.run_eval(cases, fake_ut, "--json", "--timeout", "1")
            self.assertEqual(result.returncode, 2)
            report = json.loads(result.stdout)
            self.assertEqual(report["summary"]["failed"], 1)
            self.assertEqual(report["summary"]["errors"], 3)
            statuses = {row["id"]: row["status"] for row in report["cases"]}
            self.assertEqual(statuses["fail-case"], "fail")
            self.assertEqual(statuses["json-error"], "error")
            self.assertNotIn("dec:missing", result.stdout)
            self.assertNotIn("bad-json", result.stdout)

    def test_verbose_and_baseline_report_show_changes(self):
        with tempfile.TemporaryDirectory() as raw_dir:
            directory = Path(raw_dir)
            fake_ut = self.write_fake_ut(directory)
            cases = self.write_cases(
                directory,
                [
                    {
                        "id": "improve",
                        "command": "decision-recall",
                        "query": "alpha",
                        "scope": "owner",
                        "expect": {"must_include": [{"decision_key": "dec:alpha"}]},
                    },
                    {
                        "id": "degrade",
                        "command": "decision-recall",
                        "query": "alpha",
                        "scope": "owner",
                        "expect": {"must_exclude": [{"decision_key": "dec:alpha"}]},
                    },
                ],
            )
            baseline = directory / "baseline.json"
            baseline.write_text(
                json.dumps(
                    {
                        "cases": [
                            {"id": "improve", "status": "fail"},
                            {"id": "degrade", "status": "pass"},
                        ]
                    }
                ),
                encoding="utf-8",
            )
            first = self.run_eval(cases, fake_ut, "--json", "--baseline", str(baseline), "--verbose")
            self.assertEqual(first.returncode, 1, first.stderr)
            report = json.loads(first.stdout)
            self.assertEqual(report["baseline"]["improved"], ["improve"])
            self.assertEqual(report["baseline"]["degraded"], ["degrade"])
            self.assertIn("query", report["cases"][0])
            self.assertIn("dec:alpha", first.stdout)

    def run_single(self, expect: dict, query: str = "Beta", command: str = "context-pack"):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            row = {"id": "one", "command": command, "query": query, "scope": "owner", "expect": expect}
            return self.run_eval(self.write_cases(directory, [row]), self.write_fake_ut(directory))

    def test_pack_exclusions_cover_facts_and_topic_echo_is_not_a_hit(self):
        self.assertEqual(self.run_single({"must_exclude": ["idle banter"]}).returncode, 1)
        self.assertEqual(self.run_single({"must_include": ["Beta"]}).returncode, 1)
        self.assertEqual(self.run_single({"must_include": [{"entity_id": "ent:pack"}]}).returncode, 0)

    def test_expectations_that_check_nothing_are_rejected(self):
        self.assertEqual(self.run_single({}).returncode, 2)
        self.assertEqual(self.run_single({"must_inculde": ["x"]}).returncode, 2)
        self.assertEqual(
            self.run_single({"expect_empty_decisions": True}, command="pending").returncode, 2
        )

    def test_repository_cases_need_example_suffix(self):
        process = subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--cases",
                str(ROOT / "scripts" / "test" / "test_eval_kb_recall.py"),
            ],
            capture_output=True,
            text=True,
            env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"},
        )
        self.assertEqual(process.returncode, 2)
        self.assertIn(".example.jsonl", process.stderr)


if __name__ == "__main__":
    unittest.main()
