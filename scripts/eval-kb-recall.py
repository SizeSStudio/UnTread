#!/usr/bin/env python3
"""Evaluate read-only UnTread KB recall against a JSONL case set."""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
from pathlib import Path
import subprocess
import sys
from typing import Any


REPO_ROOT = Path(__file__).resolve().parents[1]
ALLOWED_SCOPES = {"owner", "owner_full", "non_sensitive", "work_only"}
COMMAND_ALIASES = {
    "context-pack": "context-pack",
    "context_pack": "context-pack",
    "decision-recall": "decision-recall",
    "decision_recall": "decision-recall",
    "decision recall": "decision-recall",
    "pending": "pending",
    "pending-replies": "pending",
    "pending_replies": "pending",
}
EXPECT_FIELDS = {"must_include", "must_exclude", "expect_empty_decisions", "max_noise"}
# Only returned content counts as recall. The pack also echoes the topic, which would satisfy any
# text matcher taken from the query.
PACK_RESULT_SECTIONS = (
    "entities", "claims", "related_decisions", "recent_facts", "timeline", "staffing_summary",
)
MATCHER_FIELDS = ("decision_key", "artifact_id", "entity_id", "text")


class CaseFileError(ValueError):
    """The case file cannot be used as an evaluation input."""


@dataclass(frozen=True)
class Matcher:
    field: str
    value: str

    def label(self) -> str:
        return f"{self.field}={self.value}"


@dataclass(frozen=True)
class EvaluationCase:
    case_id: str
    command: str
    query: str
    scope: str
    include: tuple[Matcher, ...]
    exclude: tuple[Matcher, ...]
    expect_empty_decisions: bool
    max_noise: int | None


def _inside_repo(path: Path) -> bool:
    try:
        path.relative_to(REPO_ROOT)
    except ValueError:
        return False
    return True


def validate_cases_path(path: Path) -> None:
    resolved = path.expanduser().resolve()
    if _inside_repo(resolved) and not resolved.name.endswith(".example.jsonl"):
        raise CaseFileError(
            "--cases inside the repository must use a filename ending in .example.jsonl"
        )
    if not resolved.is_file():
        raise CaseFileError(f"case file does not exist or is not a file: {path}")


def _normalise_matchers(raw: Any, field_name: str) -> tuple[Matcher, ...]:
    if raw is None:
        return ()
    if isinstance(raw, str):
        values: Any = [{"text": raw}]
    elif isinstance(raw, list):
        values = raw
    elif isinstance(raw, dict):
        values = []
        for key, value in raw.items():
            if isinstance(value, list):
                values.extend({key: item} for item in value)
            else:
                values.append({key: value})
    else:
        raise CaseFileError(f"{field_name} must be a string, object, or list")

    matchers: list[Matcher] = []
    for index, item in enumerate(values):
        if isinstance(item, str):
            item = {"text": item}
        if not isinstance(item, dict) or not item:
            raise CaseFileError(
                f"{field_name}[{index}] must contain at least one matcher field"
            )
        for field, value in item.items():
            if field == "text_substring":
                field = "text"
            if field not in MATCHER_FIELDS:
                allowed = ", ".join(MATCHER_FIELDS)
                raise CaseFileError(f"{field_name}[{index}] field must be one of {allowed}")
            if not isinstance(value, str) or not value:
                raise CaseFileError(f"{field_name}[{index}] value must be a non-empty string")
            matchers.append(Matcher(field, value))
    return tuple(matchers)


def _case_command(record: dict[str, Any]) -> str:
    raw = record.get("command", record.get("command_type"))
    if not isinstance(raw, str) or not raw.strip():
        raise CaseFileError("each case needs a non-empty command or command_type")
    command = COMMAND_ALIASES.get(raw.strip().lower())
    if command is None:
        allowed = ", ".join(sorted({"context-pack", "decision-recall", "pending"}))
        raise CaseFileError(f"unsupported command {raw!r}, expected one of {allowed}")
    return command


def _expected_record(record: dict[str, Any]) -> dict[str, Any]:
    if "expect" in record:
        expected = record["expect"]
    elif "expected" in record:
        expected = record["expected"]
    else:
        expected_keys = ("must_include", "must_exclude", "expect_empty_decisions", "max_noise")
        if not any(key in record for key in expected_keys):
            raise CaseFileError("each case needs an expect or expected object")
        expected = {
            key: record[key]
            for key in expected_keys
            if key in record
        }
    if not isinstance(expected, dict):
        raise CaseFileError("expect or expected must be an object")
    # A misspelt or empty expectation would otherwise pass without checking anything.
    unknown = sorted(set(expected) - EXPECT_FIELDS)
    if unknown:
        raise CaseFileError(f"unknown expectation field(s): {', '.join(unknown)}")
    return expected


def _load_case(record: Any, line_number: int, seen_ids: set[str]) -> EvaluationCase:
    if not isinstance(record, dict):
        raise CaseFileError(f"line {line_number}: case must be a JSON object")
    case_id = record.get("id")
    if not isinstance(case_id, str) or not case_id.strip():
        raise CaseFileError(f"line {line_number}: id must be a non-empty string")
    case_id = case_id.strip()
    if case_id in seen_ids:
        raise CaseFileError(f"line {line_number}: duplicate case id {case_id!r}")
    seen_ids.add(case_id)

    query = record.get("query")
    if not isinstance(query, str):
        raise CaseFileError(f"case {case_id!r}: query must be a string")
    scope = record.get("scope")
    if not isinstance(scope, str) or scope not in ALLOWED_SCOPES:
        allowed = ", ".join(sorted(ALLOWED_SCOPES))
        raise CaseFileError(f"case {case_id!r}: scope must be one of {allowed}")

    expected = _expected_record(record)
    include = _normalise_matchers(expected.get("must_include"), "must_include")
    exclude = _normalise_matchers(expected.get("must_exclude"), "must_exclude")
    empty = expected.get("expect_empty_decisions", False)
    if not isinstance(empty, bool):
        raise CaseFileError(f"case {case_id!r}: expect_empty_decisions must be boolean")
    max_noise = expected.get("max_noise")
    if max_noise is not None:
        if isinstance(max_noise, bool) or not isinstance(max_noise, int) or max_noise < 0:
            raise CaseFileError(f"case {case_id!r}: max_noise must be a non-negative integer")

    command = _case_command(record)
    if not include and not exclude and not empty and max_noise is None:
        raise CaseFileError(f"case {case_id!r}: needs at least one expectation")
    if empty and command == "pending":
        raise CaseFileError(f"case {case_id!r}: expect_empty_decisions does not apply to pending")

    return EvaluationCase(
        case_id=case_id,
        command=command,
        query=query,
        scope=scope,
        include=include,
        exclude=exclude,
        expect_empty_decisions=empty,
        max_noise=max_noise,
    )


def load_cases(path: Path) -> list[EvaluationCase]:
    validate_cases_path(path)
    cases: list[EvaluationCase] = []
    seen_ids: set[str] = set()
    try:
        with path.open("r", encoding="utf-8") as handle:
            for line_number, line in enumerate(handle, 1):
                if not line.strip():
                    continue
                try:
                    record = json.loads(line)
                except json.JSONDecodeError as exc:
                    raise CaseFileError(f"line {line_number}: invalid JSON: {exc.msg}") from exc
                cases.append(_load_case(record, line_number, seen_ids))
    except OSError as exc:
        raise CaseFileError(f"cannot read case file: {exc}") from exc
    if not cases:
        raise CaseFileError("case file contains no cases")
    return cases


def command_args(case: EvaluationCase, ut_bin: str) -> list[str]:
    common = [ut_bin, "kb"]
    if case.command == "context-pack":
        return common + [
            "context-pack",
            "--topic",
            case.query,
            "--scope",
            case.scope,
            "--json",
        ]
    if case.command == "decision-recall":
        return common + [
            "decision",
            "recall",
            "--query",
            case.query,
            "--scope",
            case.scope,
            "--json",
        ]
    return common + ["pending", "--scope", case.scope, "--json"]


def _walk(value: Any, path: str = ""):
    if isinstance(value, dict):
        for key, child in value.items():
            child_path = f"{path}.{key}" if path else str(key)
            yield from _walk(child, child_path)
    elif isinstance(value, list):
        for index, child in enumerate(value):
            yield from _walk(child, f"{path}[{index}]")
    elif isinstance(value, str):
        yield path, value


def _matcher_hits(value: Any, matcher: Matcher) -> list[dict[str, str]]:
    hits: list[dict[str, str]] = []
    if matcher.field == "text":
        for path, text in _walk(value):
            if matcher.value in text:
                hits.append({"path": path, "value": text})
        return hits
    if isinstance(value, dict):
        for key, child in value.items():
            if key == matcher.field and isinstance(child, str) and child == matcher.value:
                hits.append({"path": key, "value": child})
            hits.extend(_matcher_hits(child, matcher))
    elif isinstance(value, list):
        for child in value:
            hits.extend(_matcher_hits(child, matcher))
    return hits


def _decision_items(command: str, payload: Any) -> list[Any]:
    if command == "decision-recall":
        return payload
    if command == "context-pack":
        return payload["related_decisions"]
    return payload["items"]


def _result_items(command: str, payload: Any) -> list[Any]:
    """Every returned item, across all sections of a context pack."""
    if command != "context-pack":
        return _decision_items(command, payload)
    items: list[Any] = []
    for section in PACK_RESULT_SECTIONS:
        value = payload.get(section)
        if section == "entities" and isinstance(value, list):
            # Pack entities carry their key as `id`; expose it to the entity_id matcher.
            items.extend(
                {**item, "entity_id": item["id"]} if isinstance(item, dict) and "id" in item else item
                for item in value
            )
        elif isinstance(value, list):
            items.extend(value)
        elif value:
            items.append(value)
    return items


def _validate_payload(command: str, payload: Any) -> str | None:
    if command == "decision-recall" and not isinstance(payload, list):
        return "decision recall JSON must be an array"
    if command == "context-pack":
        if not isinstance(payload, dict):
            return "context-pack JSON must be an object"
        # staffing_summary is omitted when absent; a pack missing any other section is truncated.
        for section in PACK_RESULT_SECTIONS:
            if section != "staffing_summary" and not isinstance(payload.get(section), list):
                return f"context-pack JSON must contain a {section} array"
    if command == "pending":
        if not isinstance(payload, dict):
            return "pending JSON must be an object"
        if not isinstance(payload.get("items"), list):
            return "pending JSON must contain an items array"
    return None


def _noise_count(items: list[Any], include: tuple[Matcher, ...]) -> int:
    return sum(1 for item in items if not any(_matcher_hits(item, matcher) for matcher in include))


def _evaluate_payload(case: EvaluationCase, payload: Any) -> dict[str, Any]:
    items = _decision_items(case.command, payload)
    returned = _result_items(case.command, payload)
    reasons: list[str] = []
    include_hits = [_matcher_hits(returned, matcher) for matcher in case.include]
    exclude_hits = [_matcher_hits(returned, matcher) for matcher in case.exclude]
    missing_count = sum(not hits for hits in include_hits)
    false_items = sum(
        1 for item in returned if any(_matcher_hits(item, matcher) for matcher in case.exclude)
    )
    noise_count = _noise_count(items, case.include)

    if missing_count:
        reasons.append(f"missing {missing_count} required match(es)")
    if false_items:
        reasons.append(f"matched {false_items} excluded result(s)")
    decision_count = len(items) if case.command != "pending" else 0
    if case.expect_empty_decisions and decision_count:
        reasons.append(f"expected empty decisions, got {decision_count}")
    if case.max_noise is not None and noise_count > case.max_noise:
        reasons.append(f"noise {noise_count} exceeds max_noise {case.max_noise}")

    result: dict[str, Any] = {
        "id": case.case_id,
        "status": "fail" if reasons else "pass",
        "reason": "; ".join(reasons) if reasons else "all expectations met",
        "false_recall_count": false_items,
        "noise_count": noise_count,
    }
    if case.include or case.exclude:
        result["match_summary"] = {
            "must_include": [bool(hits) for hits in include_hits],
            "must_exclude": [bool(hits) for hits in exclude_hits],
        }
    return result


def _error_result(case: EvaluationCase, reason: str, detail: str | None = None) -> dict[str, Any]:
    result: dict[str, Any] = {
        "id": case.case_id,
        "status": "error",
        "reason": reason,
        "false_recall_count": 0,
        "noise_count": 0,
    }
    if detail:
        result["detail"] = detail
    return result


def _invoke(
    case: EvaluationCase, ut_bin: str, timeout: float
) -> tuple[str, dict[str, Any], Any | None]:
    argv = command_args(case, ut_bin)
    try:
        completed = subprocess.run(
            argv,
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )
    except FileNotFoundError:
        return "error", _error_result(case, "ut binary was not found"), None
    except subprocess.TimeoutExpired:
        return "error", _error_result(case, f"ut timed out after {timeout:g}s"), None
    if completed.returncode != 0:
        return (
            "error",
            _error_result(case, f"ut exited with status {completed.returncode}", completed.stderr.strip()),
            None,
        )
    try:
        payload = json.loads(completed.stdout)
    except json.JSONDecodeError:
        return "error", _error_result(case, "ut returned invalid JSON", completed.stdout.strip()), None
    shape_error = _validate_payload(case.command, payload)
    if shape_error:
        return "error", _error_result(case, shape_error), payload
    return "ok", _evaluate_payload(case, payload), payload


def _add_verbose_fields(
    result: dict[str, Any], case: EvaluationCase, payload: Any | None, verbose: bool
) -> None:
    if not verbose:
        result.pop("match_summary", None)
        result.pop("detail", None)
        return
    result["query"] = case.query
    if payload is not None and result["status"] != "error":
        returned = _result_items(case.command, payload)
        result["matched"] = {
            "must_include": [
                {"matcher": matcher.label(), "hits": _matcher_hits(returned, matcher)}
                for matcher in case.include
            ],
            "must_exclude": [
                {"matcher": matcher.label(), "hits": _matcher_hits(returned, matcher)}
                for matcher in case.exclude
            ],
        }


def _load_baseline(path: Path) -> dict[str, str]:
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise CaseFileError(f"cannot read baseline JSON: {exc}") from exc
    rows = raw.get("cases") if isinstance(raw, dict) else raw
    if not isinstance(rows, list):
        raise CaseFileError("baseline JSON must contain a cases array")
    statuses: dict[str, str] = {}
    for row in rows:
        if isinstance(row, dict) and isinstance(row.get("id"), str) and isinstance(row.get("status"), str):
            statuses[row["id"]] = row["status"]
    return statuses


def _baseline_changes(results: list[dict[str, Any]], baseline: dict[str, str]) -> dict[str, list[str]]:
    improved: list[str] = []
    degraded: list[str] = []
    for result in results:
        case_id = result["id"]
        old = baseline.get(case_id)
        current = result["status"]
        if old is None:
            continue
        if current == "pass" and old != "pass":
            improved.append(case_id)
        elif current != "pass" and old == "pass":
            degraded.append(case_id)
    return {"improved": improved, "degraded": degraded}


def _summary(results: list[dict[str, Any]]) -> dict[str, Any]:
    passed = sum(result["status"] == "pass" for result in results)
    failed = sum(result["status"] == "fail" for result in results)
    errors = sum(result["status"] == "error" for result in results)
    scored = passed + failed
    return {
        "total": len(results),
        "passed": passed,
        "failed": failed,
        "errors": errors,
        "scored": scored,
        "hit_rate": round(passed / scored, 6) if scored else None,
        "false_recall_count": sum(result.get("false_recall_count", 0) for result in results),
    }


def _print_human(report: dict[str, Any], verbose: bool) -> None:
    for result in report["cases"]:
        line = f"{result['status'].upper()} {result['id']} - {result['reason']}"
        if verbose:
            if "query" in result:
                line += f" | query={result['query']}"
            if "matched" in result:
                line += f" | matched={json.dumps(result['matched'], ensure_ascii=False)}"
            if "detail" in result:
                line += f" | detail={result['detail']}"
        print(line)
    summary = report["summary"]
    rate = summary["hit_rate"]
    rate_text = "n/a" if rate is None else f"{rate:.1%}"
    print(
        "summary: "
        f"hit_rate={rate_text} ({summary['passed']}/{summary['scored']} scored), "
        f"false_recall_count={summary['false_recall_count']}, errors={summary['errors']}"
    )
    if "baseline" in report:
        changes = report["baseline"]
        print(f"improved: {', '.join(changes['improved']) or '-'}")
        print(f"degraded: {', '.join(changes['degraded']) or '-'}")


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Evaluate read-only UnTread KB recall from JSONL cases")
    parser.add_argument("--cases", required=True, type=Path, help="JSONL evaluation cases")
    parser.add_argument("--ut-bin", default="ut", help="ut executable, default: PATH lookup")
    parser.add_argument("--timeout", type=float, default=30.0, help="per-case timeout in seconds")
    parser.add_argument("--baseline", type=Path, help="previous --json report")
    parser.add_argument("--json", action="store_true", help="print a machine-readable report")
    parser.add_argument("--verbose", action="store_true", help="include queries and matched values")
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    if args.timeout <= 0:
        parser.error("--timeout must be greater than zero")
    try:
        cases = load_cases(args.cases)
        baseline = _load_baseline(args.baseline) if args.baseline else None
    except CaseFileError as exc:
        if args.json:
            print(json.dumps({"error": str(exc)}, ensure_ascii=False))
        else:
            print(f"error: {exc}", file=sys.stderr)
        return 2

    results: list[dict[str, Any]] = []
    for case in cases:
        _outcome, result, payload = _invoke(case, args.ut_bin, args.timeout)
        _add_verbose_fields(result, case, payload, args.verbose)
        results.append(result)

    report: dict[str, Any] = {"summary": _summary(results), "cases": results}
    if baseline is not None:
        report["baseline"] = _baseline_changes(results, baseline)
    if args.json:
        print(json.dumps(report, ensure_ascii=False, indent=2))
    else:
        _print_human(report, args.verbose)
    if report["summary"]["errors"]:
        return 2
    return 1 if report["summary"]["failed"] else 0


if __name__ == "__main__":
    raise SystemExit(main())
