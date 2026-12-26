#!/usr/bin/env python3
"""Unit tests for deploy/v030/plugins/l3-runner.py."""

from __future__ import annotations

import importlib.util
import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

PLUGIN_PATH = Path(__file__).resolve().parent.parent / "l3-runner.py"


def load_module():
    spec = importlib.util.spec_from_file_location("l3_runner", PLUGIN_PATH)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def make_fake_bin(directory: Path, name: str, body: str) -> Path:
    script = directory / name
    script.write_text(f"#!/usr/bin/env python3\n{body}\n", encoding="utf-8")
    script.chmod(script.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return script


class TestL3Runner(unittest.TestCase):
    def setUp(self) -> None:
        self.mod = load_module()

    def test_extract_json_object_strips_markdown_fences_and_prose(self) -> None:
        raw = (
            "Here is the extracted ontology:\n"
            "```json\n"
            '{"pack_key": "pack:demo", "entities": [], "relations": [], "merges": []}\n'
            "```\nDone."
        )
        parsed = self.mod.extract_json_object(raw)
        self.assertEqual(parsed["pack_key"], "pack:demo")
        self.assertEqual(parsed["entities"], [])

    def test_extract_json_object_handles_raw_and_embedded_braces(self) -> None:
        raw = 'Leading note {not json} followed by {"entities": [{"id": "ent:deliverable:x"}], "relations": []}'
        parsed = self.mod.extract_json_object(raw)
        self.assertEqual(parsed["entities"][0]["id"], "ent:deliverable:x")

    def test_extract_json_object_rejects_empty_or_non_object(self) -> None:
        with self.assertRaises(ValueError):
            self.mod.extract_json_object("   ")
        with self.assertRaises(ValueError):
            self.mod.extract_json_object("[1, 2, 3]")
        with self.assertRaises(ValueError):
            self.mod.extract_json_object("no json here at all")

    def test_claude_backend_cli_end_to_end(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            args_log = tmp_path / "args.json"
            fake_claude = make_fake_bin(
                tmp_path,
                "fake-claude",
                f"""
import json, sys
Path = __import__('pathlib').Path
prompt = sys.stdin.read()
Path({str(args_log)!r}).write_text(json.dumps({{"argv": sys.argv[1:], "prompt": prompt}}))
print("```json")
print(json.dumps({{"entities": [{{"id": "ent:deliverable:cr1", "kind": "deliverable", "name": "CR1", "evidence_artifact": "art:1", "evidence_quote": "CR1 passed"}}], "relations": [], "merges": []}}))
print("```")
""",
            )
            env = {
                **os.environ,
                "UT_KB_L3_BACKEND": "claude",
                "UT_KB_L3_CLAUDE_BIN": str(fake_claude),
                "UT_KB_L3_MODEL": "sonnet",
                "UT_KB_L3_PACK_KEY": "pack:ent:proj:demo",
            }
            proc = subprocess.run(
                [sys.executable, str(PLUGIN_PATH)],
                input="Extract ontology from art:1: CR1 passed",
                text=True,
                capture_output=True,
                env=env,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            out = json.loads(proc.stdout)
            self.assertEqual(out["pack_key"], "pack:ent:proj:demo")
            self.assertEqual(out["entities"][0]["id"], "ent:deliverable:cr1")

            recorded = json.loads(args_log.read_text())
            self.assertIn("-p", recorded["argv"])
            self.assertIn("--output-format", recorded["argv"])
            self.assertIn("text", recorded["argv"])
            self.assertIn("--tools", recorded["argv"])
            self.assertIn("", recorded["argv"])
            self.assertIn("--no-session-persistence", recorded["argv"])
            self.assertIn("--model", recorded["argv"])
            self.assertIn("sonnet", recorded["argv"])
            self.assertIn("CR1 passed", recorded["prompt"])

    def test_codex_backend_cli_end_to_end(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            fake_codex = make_fake_bin(
                tmp_path,
                "fake-codex",
                """
import json, sys
from pathlib import Path
prompt = sys.stdin.read()
assert "exec" in sys.argv[1:]
out_idx = sys.argv.index("-o") + 1
out_path = Path(sys.argv[out_idx])
out_path.write_text(json.dumps({
    "pack_key": "pack:codex-test",
    "entities": [],
    "relations": [{"src": "ent:a", "dst": "ent:b", "rel": "blocks", "evidence_artifact": "art:1", "evidence_quote": "blocked"}],
    "merges": []
}))
""",
            )
            env = {
                **os.environ,
                "UT_KB_L3_BACKEND": "codex",
                "UT_KB_L3_CODEX_BIN": str(fake_codex),
            }
            proc = subprocess.run(
                [sys.executable, str(PLUGIN_PATH)],
                input="Extract ontology from art:1: blocked",
                text=True,
                capture_output=True,
                env=env,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            out = json.loads(proc.stdout)
            self.assertEqual(out["pack_key"], "pack:codex-test")
            self.assertEqual(len(out["relations"]), 1)

    def test_nonzero_backend_exit_reports_stderr_and_never_swallows(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            failing_claude = make_fake_bin(
                tmp_path,
                "fail-claude",
                "import sys; print('auth token expired', file=sys.stderr); sys.exit(42)",
            )
            env = {
                **os.environ,
                "UT_KB_L3_BACKEND": "claude",
                "UT_KB_L3_CLAUDE_BIN": str(failing_claude),
            }
            proc = subprocess.run(
                [sys.executable, str(PLUGIN_PATH)],
                input="prompt",
                text=True,
                capture_output=True,
                env=env,
                check=False,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertEqual(proc.stdout.strip(), "")
            self.assertIn("42", proc.stderr)
            self.assertIn("auth token expired", proc.stderr)

    def test_select_backend_auto_prefers_claude_then_codex(self) -> None:
        # Hermetic: a real ~/.pi/agent/models.json on the dev machine would make auto pick magpie.
        no_magpie = mock.patch.object(self.mod, "_magpie_configured", return_value=False)
        no_magpie.start()
        self.addCleanup(no_magpie.stop)
        with mock.patch.object(
            self.mod, "resolve_binary", side_effect=lambda name: "/usr/bin/claude" if name == "claude" else None
        ):
            self.assertEqual(self.mod.select_backend("auto"), ("claude", "/usr/bin/claude"))

        with mock.patch.object(
            self.mod, "resolve_binary", side_effect=lambda name: "/usr/bin/codex" if name == "codex" else None
        ):
            self.assertEqual(self.mod.select_backend("auto"), ("codex", "/usr/bin/codex"))

        with mock.patch.object(self.mod, "resolve_binary", return_value=None):
            with self.assertRaises(RuntimeError):
                self.mod.select_backend("auto")

    def test_select_backend_defaults_to_magpie_and_auto_prefers_it_when_configured(self) -> None:
        with mock.patch.dict(os.environ, {"MAGPIE_API_KEY": "test-key", "UT_KB_L3_BACKEND": ""}):
            backend, target = self.mod.select_backend()
            self.assertEqual(backend, "magpie")
            self.assertTrue(target.startswith("http://127.0.0.1:"))
            self.assertEqual(self.mod.select_backend("auto")[0], "magpie")
        with mock.patch.object(self.mod, "MODELS_JSON_PATH", Path("/nonexistent/models.json")):
            with mock.patch.dict(os.environ, {"MAGPIE_API_KEY": ""}):
                with self.assertRaises(RuntimeError):
                    self.mod._load_magpie_api_key(Path("/nonexistent/models.json"))


if __name__ == "__main__":
    unittest.main()
