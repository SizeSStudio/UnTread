#!/usr/bin/env python3
"""Reusable local L3 semantic ontology runner adapter for `ut kb ontology --l3 --l3-cmd`.

Reads the L3 extraction prompt from stdin, invokes the configured backend (defaults to local
Magpie OpenAI-compatible `magpie-us/westwell/qwen4-35b` with thinking disabled; supports
optional `claude` or `codex` CLI backends), strips any markdown JSON fences, validates that the
output is a single JSON object, and writes clean JSON to stdout.

Environment variables:
  UT_KB_L3_BACKEND       Backend selector: `magpie` (default), `claude`, `codex`, or `auto`.
  UT_KB_L3_MODEL         Optional model name/alias passed to the selected backend.
  UT_KB_L3_MAGPIE_URL    Magpie chat completions endpoint (default: http://127.0.0.1:3425/v1/chat/completions).
  UT_KB_L3_MAGPIE_MODEL  Magpie model id (default: magpie-us/westwell/qwen4-35b).
  MAGPIE_API_KEY         Optional override; otherwise loaded from ~/.pi/agent/models.json (providers.magpie.apiKey).
  UT_KB_L3_TIMEOUT_SECS  Subprocess/HTTP timeout in seconds (default: 150).
  UT_KB_L3_CLAUDE_BIN    Path or executable name for Claude Code CLI (default: `claude`).
  UT_KB_L3_CODEX_BIN     Path or executable name for Codex CLI (default: `codex`).
  UT_KB_L3_PACK_KEY      Injected by `ut kb ontology --l3`; used as fallback if model omits it.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

DEFAULT_TIMEOUT_SECS = 150
DEFAULT_BACKEND = "magpie"
DEFAULT_MAGPIE_URL = "http://127.0.0.1:3425/v1/chat/completions"
DEFAULT_MAGPIE_MODEL = "magpie-us/westwell/qwen4-35b"
DEFAULT_MAGPIE_MAX_TOKENS = 8192
MODELS_JSON_PATH = Path.home() / ".pi" / "agent" / "models.json"
MAX_ERR_SNIPPET = 500

SYSTEM_PROMPT = (
    "You are a strict semantic ontology extraction engine. "
    "Return ONLY a single valid JSON object matching the exact schema requested in the user "
    "prompt, with verifiable verbatim evidence_quote substrings copied from the provided "
    "artifacts. Do not output markdown fences, explanations, or prose outside the JSON object."
)

FENCE_RE = re.compile(r"```(?:json|JSON)?\s*(.*?)```", re.DOTALL)


def resolve_binary(name_or_path: str) -> str | None:
    """Returns a resolved executable path if `name_or_path` exists and is executable."""
    candidate = name_or_path.strip()
    if not candidate:
        return None
    if os.path.sep in candidate:
        path = Path(candidate)
        if path.is_file() and os.access(path, os.X_OK):
            return str(path)
        return None
    return shutil.which(candidate)


def _load_magpie_api_key(models_path: Path = MODELS_JSON_PATH) -> str:
    env_key = os.environ.get("MAGPIE_API_KEY", "").strip()
    if env_key:
        return env_key
    if not models_path.is_file():
        raise RuntimeError(f"magpie apiKey not found: MAGPIE_API_KEY unset and {models_path} missing")
    data = json.loads(models_path.read_text(encoding="utf-8"))
    key = str(((data.get("providers") or {}).get("magpie") or {}).get("apiKey") or "").strip()
    if not key:
        raise RuntimeError(f"magpie apiKey missing under providers.magpie.apiKey in {models_path}")
    return key


def _magpie_configured() -> bool:
    try:
        return bool(_load_magpie_api_key())
    except Exception:
        return False


def select_backend(
    backend_pref: str | None = None,
    claude_bin: str | None = None,
    codex_bin: str | None = None,
) -> tuple[str, str]:
    """Resolves `(backend_name, target)` or raises RuntimeError."""
    pref = (backend_pref or os.environ.get("UT_KB_L3_BACKEND") or DEFAULT_BACKEND).strip().lower()
    magpie_url = (os.environ.get("UT_KB_L3_MAGPIE_URL") or DEFAULT_MAGPIE_URL).strip()
    claude_name = claude_bin or os.environ.get("UT_KB_L3_CLAUDE_BIN") or "claude"
    codex_name = codex_bin or os.environ.get("UT_KB_L3_CODEX_BIN") or "codex"

    if pref == "magpie":
        _load_magpie_api_key()
        return "magpie", magpie_url

    if pref == "claude":
        resolved = resolve_binary(claude_name)
        if not resolved:
            raise RuntimeError(
                f"UT_KB_L3_BACKEND=claude requested, but `{claude_name}` was not found on PATH"
            )
        return "claude", resolved

    if pref == "codex":
        resolved = resolve_binary(codex_name)
        if not resolved:
            raise RuntimeError(
                f"UT_KB_L3_BACKEND=codex requested, but `{codex_name}` was not found on PATH"
            )
        return "codex", resolved

    if pref in ("auto", ""):
        if _magpie_configured():
            return "magpie", magpie_url
        resolved_claude = resolve_binary(claude_name)
        if resolved_claude:
            return "claude", resolved_claude
        resolved_codex = resolve_binary(codex_name)
        if resolved_codex:
            return "codex", resolved_codex
        raise RuntimeError(
            "no supported L3 backend found (checked magpie apiKey, "
            f"`{claude_name}`, and `{codex_name}`)"
        )

    raise RuntimeError(
        f"unsupported UT_KB_L3_BACKEND={pref!r} (expected `magpie`, `auto`, `claude`, or `codex`)"
    )


def extract_json_object(raw: str) -> dict[str, Any]:
    """Extracts and validates a single JSON object from raw LLM output."""
    text = raw.strip()
    if not text:
        raise ValueError("backend returned empty output")

    candidates: list[str] = [text]
    for match in FENCE_RE.finditer(text):
        inner = match.group(1).strip()
        if inner:
            candidates.append(inner)

    for cand in candidates:
        try:
            parsed = json.loads(cand)
            if isinstance(parsed, dict):
                return parsed
        except json.JSONDecodeError:
            pass

    decoder = json.JSONDecoder()
    for cand in candidates:
        pos = 0
        while True:
            idx = cand.find("{", pos)
            if idx < 0:
                break
            try:
                parsed, _ = decoder.raw_decode(cand, idx)
                if isinstance(parsed, dict):
                    return parsed
            except json.JSONDecodeError:
                pass
            pos = idx + 1

    snippet = text[:MAX_ERR_SNIPPET].replace("\n", " ")
    raise ValueError(f"backend output did not contain a valid JSON object: {snippet!r}")


def _clean_env() -> dict[str, str]:
    env = dict(os.environ)
    # Prevent nested-session refusal when invoked inside an existing Claude Code session.
    env.pop("CLAUDECODE", None)
    return env


def _snippet(text: str) -> str:
    compact = " ".join(text.split())
    if len(compact) <= MAX_ERR_SNIPPET:
        return compact
    return compact[:MAX_ERR_SNIPPET] + "..."


def run_magpie(
    endpoint: str,
    prompt: str,
    model: str | None,
    timeout_secs: int,
) -> str:
    api_key = _load_magpie_api_key()
    selected_model = (
        model
        or os.environ.get("UT_KB_L3_MAGPIE_MODEL", "").strip()
        or DEFAULT_MAGPIE_MODEL
    )
    payload = {
        "model": selected_model,
        "messages": [
            {"role": "system", "content": SYSTEM_PROMPT},
            {"role": "user", "content": prompt},
        ],
        "temperature": 0.0,
        "max_tokens": DEFAULT_MAGPIE_MAX_TOKENS,
        "chat_template_kwargs": {"enable_thinking": False},
        "response_format": {"type": "json_object"},
    }
    req = urllib.request.Request(
        endpoint,
        data=json.dumps(payload, ensure_ascii=False).encode("utf-8"),
        headers={
            "Authorization": f"Bearer {api_key}",
            "Content-Type": "application/json",
        },
        method="POST",
    )
    host = (urllib.parse.urlparse(endpoint).hostname or "").lower()
    opener = (
        urllib.request.build_opener(urllib.request.ProxyHandler({}))
        if host in {"127.0.0.1", "localhost", "::1"}
        else urllib.request.build_opener()
    )
    try:
        with opener.open(req, timeout=timeout_secs) as resp:
            raw_body = resp.read().decode("utf-8", errors="replace")
    except urllib.error.HTTPError as exc:
        detail = _snippet(exc.read().decode("utf-8", errors="replace"))
        raise RuntimeError(f"magpie HTTP {exc.code}: {detail}") from exc
    except (TimeoutError, urllib.error.URLError) as exc:
        if isinstance(exc, TimeoutError) or isinstance(getattr(exc, "reason", None), TimeoutError):
            raise RuntimeError(f"magpie backend timed out after {timeout_secs}s") from exc
        raise RuntimeError(f"magpie request failed: {exc}") from exc

    body = json.loads(raw_body)
    content = (((body.get("choices") or [{}])[0].get("message") or {}).get("content")) or ""
    if not isinstance(content, str) or not content.strip():
        raise RuntimeError("magpie returned empty message content")
    return content


def run_claude(
    binary: str,
    prompt: str,
    model: str | None,
    timeout_secs: int,
) -> str:
    cmd = [
        binary,
        "-p",
        "--output-format",
        "text",
        "--tools",
        "",
        "--no-session-persistence",
        "--system-prompt",
        SYSTEM_PROMPT,
    ]
    if model:
        cmd.extend(["--model", model])

    try:
        proc = subprocess.run(
            cmd,
            input=prompt,
            text=True,
            capture_output=True,
            timeout=timeout_secs,
            env=_clean_env(),
            check=False,
        )
    except subprocess.TimeoutExpired as exc:
        raise RuntimeError(f"claude backend timed out after {timeout_secs}s") from exc
    except OSError as exc:
        raise RuntimeError(f"failed to execute claude binary `{binary}`: {exc}") from exc

    if proc.returncode != 0:
        detail = _snippet(proc.stderr or proc.stdout)
        raise RuntimeError(
            f"claude exited with code {proc.returncode}" + (f": {detail}" if detail else "")
        )
    return proc.stdout


def run_codex(
    binary: str,
    prompt: str,
    model: str | None,
    timeout_secs: int,
) -> str:
    combined_prompt = f"{SYSTEM_PROMPT}\n\n{prompt}"
    with tempfile.TemporaryDirectory(prefix="ut-l3-codex-") as tmpdir:
        out_file = Path(tmpdir) / "last-message.txt"
        cmd = [
            binary,
            "exec",
            "--skip-git-repo-check",
            "--sandbox",
            "read-only",
            "--ephemeral",
            "-o",
            str(out_file),
        ]
        if model:
            cmd.extend(["-m", model])
        cmd.append("-")

        try:
            proc = subprocess.run(
                cmd,
                input=combined_prompt,
                text=True,
                capture_output=True,
                timeout=timeout_secs,
                env=_clean_env(),
                check=False,
            )
        except subprocess.TimeoutExpired as exc:
            raise RuntimeError(f"codex backend timed out after {timeout_secs}s") from exc
        except OSError as exc:
            raise RuntimeError(f"failed to execute codex binary `{binary}`: {exc}") from exc

        if proc.returncode != 0:
            detail = _snippet(proc.stderr or proc.stdout)
            raise RuntimeError(
                f"codex exited with code {proc.returncode}" + (f": {detail}" if detail else "")
            )
        if out_file.is_file():
            content = out_file.read_text(encoding="utf-8", errors="replace").strip()
            if content:
                return content
        return proc.stdout


def run_prompt(prompt: str) -> dict[str, Any]:
    if not prompt.strip():
        raise ValueError("stdin prompt is empty")

    raw_timeout = os.environ.get("UT_KB_L3_TIMEOUT_SECS", "").strip()
    if raw_timeout:
        try:
            timeout_secs = max(1, int(raw_timeout))
        except ValueError as exc:
            raise ValueError(
                f"UT_KB_L3_TIMEOUT_SECS must be a positive integer (got {raw_timeout!r})"
            ) from exc
    else:
        timeout_secs = DEFAULT_TIMEOUT_SECS

    model = os.environ.get("UT_KB_L3_MODEL", "").strip() or None
    backend, target = select_backend()
    if backend == "magpie":
        raw = run_magpie(target, prompt, model, timeout_secs)
    elif backend == "claude":
        raw = run_claude(target, prompt, model, timeout_secs)
    else:
        raw = run_codex(target, prompt, model, timeout_secs)

    obj = extract_json_object(raw)
    pack_key = os.environ.get("UT_KB_L3_PACK_KEY", "").strip()
    if pack_key and not obj.get("pack_key"):
        obj["pack_key"] = pack_key
    return obj


def main() -> int:
    try:
        prompt = sys.stdin.read()
        result = run_prompt(prompt)
    except Exception as exc:  # noqa: BLE001
        print(f"l3-runner: {exc}", file=sys.stderr)
        return 1
    sys.stdout.write(json.dumps(result, ensure_ascii=False))
    sys.stdout.write("\n")
    sys.stdout.flush()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
