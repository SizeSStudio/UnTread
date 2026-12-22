#!/usr/bin/env python3
"""Macro relationship graph synthesizer for UnTread KB (`ut-kb.sqlite`).

Reads `$UT_HOME/ut-kb.sqlite` strictly read-only, plus optional overlays:
  - `$UT_HOME/config/project-tiers.yaml`
  - `$UT_HOME/config/macro-relations.yaml`
  - `$UT_HOME/briefs/projects/*.json` and `$UT_HOME/briefs/*.json`

Synthesizes the frozen v1 contract at `$UT_HOME/briefs/macro-graph.json`:
  - `projectGraph` (layers: strategy | platform | delivery | ecosystem)
  - `peopleGraph`  (circles: executive | internal | external | life)

Modes:
  - `--deterministic-only`: 0-token pure graph & evidence aggregation (<1s).
  - Default enhanced mode: also runs bounded evidence packs through `l3-runner.py`
    with strict `evidence_artifact` existence & verbatim quote grounding checks
    (hallucinated / ungrounded edges are unconditionally rejected).
  - `--apply-to-db`: writes verified high-confidence newly discovered macro edges
    back into `ut-kb.sqlite` strictly via the official `ut kb relation set` CLI.
  - `--dry-run`: never writes files or mutates DB; prints JSON/summary to stdout.
"""

from __future__ import annotations

import argparse
from collections import Counter, defaultdict
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import sys
from typing import Any

EPOCH_MS_THRESHOLD = 100_000_000_000
MAX_EVIDENCE_QUOTE_CHARS = 200
MIN_INTERACTS_WEIGHT = 2.6
MAX_INTERACTS_PER_PERSON = 3

PROJECT_LAYERS: list[dict[str, Any]] = [
    {"id": "strategy", "label": "战略母本与规划"},
    {"id": "platform", "label": "平台底座与共性能力"},
    {"id": "delivery", "label": "港口 / 空港 / 客户交付"},
    {"id": "ecosystem", "label": "生态合作与专项"},
]

PEOPLE_CIRCLES: list[dict[str, Any]] = [
    {"id": "executive", "label": "最高层 / 决策层", "private": False},
    {"id": "internal", "label": "内部产研与横向协同", "private": False},
    {"id": "external", "label": "关键客户与外部伙伴", "private": False},
    {"id": "life", "label": "个人与生活圈", "private": True},
]

REL_LABELS: dict[str, str] = {
    "reports_to": "汇报给",
    "manages": "管理",
    "collaborates_with": "深度协作",
    "aligned_with": "立场一致",
    "escalates_to": "升级汇报",
    "advises": "顾问/参谋",
    "client_contact_of": "客户对接",
    "family_of": "家人/亲密关系",
    "evolves_from": "演进自",
    "shares_resource_with": "共享资源",
    "constrains": "约束",
    "feeds_into": "反哺/输入",
    "mirrors": "镜像对照",
    "belongs_to": "隶属于",
    "owns_workstream": "下辖工作流",
    "owns_project": "负责项目",
    "depends_on": "依赖于",
    "blocks": "阻塞",
    "affects": "影响",
    "conflicts_with": "冲突",
    "competes_with": "竞争",
    "mitigates": "缓解",
    "partner_of": "合作方",
    "client_of": "客户方",
    "interacts_with": "核心协作",
    "delivers": "交付",
}

PROJECT_EDGE_RELS: frozenset[str] = frozenset(
    {
        "belongs_to",
        "owns_workstream",
        "owns_project",
        "evolves_from",
        "depends_on",
        "feeds_into",
        "delivers",
        "blocks",
        "constrains",
        "conflicts_with",
        "competes_with",
        "affects",
        "shares_resource_with",
        "mirrors",
        "mitigates",
        "partner_of",
        "interacts_with",
    }
)

PERSON_SEMANTIC_RELS: frozenset[str] = frozenset(
    {
        "reports_to",
        "manages",
        "collaborates_with",
        "aligned_with",
        "escalates_to",
        "advises",
        "client_contact_of",
        "family_of",
        "conflicts_with",
        "partner_of",
        "competes_with",
    }
)

PERSON_EDGE_RELS: frozenset[str] = PERSON_SEMANTIC_RELS | frozenset({"interacts_with"})

LLM_ALLOWED_PROJECT_RELS: frozenset[str] = frozenset(
    {
        "evolves_from",
        "shares_resource_with",
        "constrains",
        "feeds_into",
        "mirrors",
        "belongs_to",
        "depends_on",
        "blocks",
        "affects",
        "conflicts_with",
        "competes_with",
        "mitigates",
    }
)

LLM_ALLOWED_PERSON_RELS: frozenset[str] = frozenset(
    {
        "reports_to",
        "manages",
        "collaborates_with",
        "aligned_with",
        "escalates_to",
        "advises",
        "client_contact_of",
        "conflicts_with",
        "partner_of",
    }
)

GENERIC_STOP_ALIASES: frozenset[str] = frozenset(
    {
        "fms",
        "ecs",
        "tos",
        "wms",
        "mes",
        "erp",
        "api",
        "sdk",
        "llm",
        "agent",
        "platform",
        "system",
        "server",
        "backend",
        "frontend",
        "database",
        "infra",
        "devops",
        "security",
        "compliance",
        "project",
        "test",
        "demo",
        "core",
        "main",
        "work",
        "20",
    }
)

NON_PERSON_HINTS: tuple[str, ...] = (
    "bot",
    "robot",
    "noreply",
    "no-reply",
    "daemon",
    "mailer",
    "notification",
    "system",
    "admin",
    "support",
    "机器人",
    "系统通知",
    "所有人",
    "全体成员",
    "委员会",
    "管理团队",
    "项目组",
    "项目日报",
    "公众号",
)

EXECUTIVE_HINTS: tuple[str, ...] = (
    "ceo",
    "cto",
    "coo",
    "cfo",
    "cpo",
    "svp",
    "vp",
    "president",
    "chairman",
    "founder",
    "partner",
    "总裁",
    "副总裁",
    "董事长",
    "创始人",
    "联席",
    "总经理",
    "一号位",
    "合伙人",
    "高管",
    "决策层",
)

EXTERNAL_HINTS: tuple[str, ...] = (
    "client",
    "customer",
    "external",
    "vendor",
    "supplier",
    "partner",
    "客户",
    "甲方",
    "外部",
    "供应商",
    "伙伴",
    "港务",
    "机场集团",
)

STRATEGY_LAYER_HINTS: tuple[str, ...] = (
    "vision",
    "strategy",
    "kickoff",
    "roadmap",
    "planning",
    "okr",
    "战略",
    "愿景",
    "规划",
    "开年",
    "蓝图",
    "年度目标",
)

PLATFORM_LAYER_HINTS: tuple[str, ...] = (
    "platform",
    "core",
    "compute",
    "embody",
    "workbench",
    "compliance",
    "cra",
    "fault",
    "untread",
    "v2",
    "fms",
    "sdk",
    "agent",
    "平台",
    "底座",
    "算力",
    "具身",
    "工作台",
    "合规",
    "安全",
    "故障",
    "架构",
    "知识库",
    "共性",
)

ECOSYSTEM_LAYER_HINTS: tuple[str, ...] = (
    "mou",
    "cooperation",
    "workshop",
    "alliance",
    "partner",
    "ecosystem",
    "生态",
    "合作",
    "联盟",
    "签约",
    "联合",
    "研讨",
)

DELIVERY_LAYER_HINTS: tuple[str, ...] = (
    "port",
    "terminal",
    "airport",
    "cargo",
    "harbor",
    "dock",
    "fleet",
    "delivery",
    "site",
    "港口",
    "码头",
    "空港",
    "机场",
    "货运",
    "牵引车",
    "无人驾驶",
    "试运行",
    "现场交付",
)

CONFIDENCE_RANK: dict[str, int] = {
    "curated": 4,
    "confirmed": 3,
    "observed": 2,
    "inferred": 1,
}


def _log(level: str, event: str, message: str, **extra: Any) -> None:
    payload: dict[str, Any] = {
        "level": level,
        "plugin": "synthesize-macro-graph",
        "event": event,
        "message": message,
    }
    if extra:
        payload.update(extra)
    sys.stderr.write(json.dumps(payload, ensure_ascii=False, sort_keys=True) + "\n")
    sys.stderr.flush()


def normalize_epoch_secs(ts: int | float | None) -> int:
    if not ts:
        return 0
    val = int(ts)
    return val // 1000 if val > EPOCH_MS_THRESHOLD else val


def utc_now_iso() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")


def is_private_domain(domain: str | None) -> bool:
    d = (domain or "").strip().lower()
    return d in {"study:personal", "self"} or d.startswith(("personal:", "study:"))


def is_generic_summary(summary: str | None) -> bool:
    s = (summary or "").strip()
    if not s:
        return True
    return s.startswith("协作者（") or s in {"协作者", "企业邮箱域名自动识别组织"}


def project_edge_category(rel: str) -> str:
    r = rel.strip().lower()
    if r in {"belongs_to", "owns_workstream", "owns_project", "evolves_from"}:
        return "hierarchy"
    if r in {"depends_on", "feeds_into", "delivers"}:
        return "dependency"
    if r in {"blocks", "constrains", "conflicts_with", "competes_with", "affects"}:
        return "tension"
    return "synergy"


def person_edge_category(rel: str) -> str:
    r = rel.strip().lower()
    if r in {"reports_to", "manages", "escalates_to"}:
        return "hierarchy"
    if r in {"conflicts_with", "competes_with", "blocks"}:
        return "tension"
    if r in {"client_contact_of", "client_of", "partner_of"}:
        return "external"
    if r == "family_of":
        return "life"
    return "synergy"


def rel_label(rel: str) -> str:
    return REL_LABELS.get(rel.strip().lower(), rel.strip())


# ---------------------------------------------------------------------------
# Stdlib-only YAML subset parser (covers project-tiers.yaml & macro-relations.yaml)
# ---------------------------------------------------------------------------


def _strip_yaml_comment(line: str) -> str:
    in_single = False
    in_double = False
    escaped = False
    for idx, ch in enumerate(line):
        if in_double:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_double = False
        elif in_single:
            if ch == "'":
                in_single = False
        else:
            if ch == '"':
                in_double = True
            elif ch == "'":
                in_single = True
            elif ch == "#" and (idx == 0 or line[idx - 1].isspace()):
                return line[:idx].rstrip()
    return line.rstrip()


def _parse_yaml_scalar(raw: str) -> Any:
    s = raw.strip()
    if not s or s in {"~", "null", "Null", "NULL"}:
        return None
    if s in {"true", "True", "TRUE"}:
        return True
    if s in {"false", "False", "FALSE"}:
        return False
    if (s.startswith('"') and s.endswith('"')) or (s.startswith("'") and s.endswith("'")):
        if s.startswith('"'):
            try:
                return json.loads(s)
            except json.JSONDecodeError:
                return s[1:-1]
        return s[1:-1].replace("''", "'")
    if s.startswith("[") and s.endswith("]"):
        inner = s[1:-1].strip()
        if not inner:
            return []
        try:
            return json.loads(s)
        except json.JSONDecodeError:
            return [_parse_yaml_scalar(part) for part in inner.split(",") if part.strip()]
    try:
        return int(s)
    except ValueError:
        pass
    try:
        return float(s)
    except ValueError:
        pass
    return s


def _split_yaml_kv(text: str) -> tuple[str, str] | None:
    """Splits `key: value` at the first unquoted colon followed by space or EOL."""
    in_single = False
    in_double = False
    escaped = False
    n = len(text)
    for idx, ch in enumerate(text):
        if in_double:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_double = False
        elif in_single:
            if ch == "'":
                in_single = False
        else:
            if ch == '"':
                in_double = True
            elif ch == "'":
                in_single = True
            elif ch == ":" and (idx + 1 == n or text[idx + 1].isspace()):
                key = text[:idx].strip().strip('"').strip("'")
                val = text[idx + 1 :].strip()
                return key, val
    return None


def parse_simple_yaml(raw_text: str) -> Any:
    """Parses a clean YAML subset (mappings, sequences, nested lists of dicts, scalars)."""
    stripped = raw_text.strip()
    if not stripped:
        return {}
    if stripped.startswith(("{", "[")):
        try:
            return json.loads(stripped)
        except json.JSONDecodeError:
            pass

    tokens: list[tuple[int, str]] = []
    for raw_ln in raw_text.splitlines():
        cleaned = _strip_yaml_comment(raw_ln)
        if not cleaned.strip():
            continue
        indent = len(cleaned) - len(cleaned.lstrip(" "))
        tokens.append((indent, cleaned.strip()))

    if not tokens:
        return {}

    def parse_block(idx: int, min_indent: int) -> tuple[Any, int]:
        if idx >= len(tokens):
            return {}, idx
        first_indent, first_text = tokens[idx]
        if first_text.startswith("- ") or first_text == "-":
            return parse_seq(idx, first_indent)
        return parse_map(idx, first_indent)

    def parse_seq(idx: int, seq_indent: int) -> tuple[list[Any], int]:
        items: list[Any] = []
        while idx < len(tokens):
            indent, text = tokens[idx]
            if indent < seq_indent:
                break
            if indent > seq_indent:
                break
            if not (text.startswith("- ") or text == "-"):
                break
            rest = text[2:].strip() if text.startswith("- ") else ""
            idx += 1
            if not rest:
                if idx < len(tokens) and tokens[idx][0] > seq_indent:
                    val, idx = parse_block(idx, tokens[idx][0])
                    items.append(val)
                else:
                    items.append(None)
                continue
            kv = _split_yaml_kv(rest)
            if kv is not None:
                k, v = kv
                obj: dict[str, Any] = {}
                item_indent = seq_indent + 2
                if v:
                    obj[k] = _parse_yaml_scalar(v)
                elif idx < len(tokens) and tokens[idx][0] > item_indent:
                    obj[k], idx = parse_block(idx, tokens[idx][0])
                elif idx < len(tokens) and tokens[idx][0] == item_indent and tokens[idx][1].startswith("- "):
                    obj[k], idx = parse_seq(idx, item_indent)
                else:
                    obj[k] = None
                while idx < len(tokens) and tokens[idx][0] >= item_indent:
                    if tokens[idx][0] > item_indent:
                        break
                    sub_kv = _split_yaml_kv(tokens[idx][1])
                    if sub_kv is None:
                        break
                    sk, sv = sub_kv
                    idx += 1
                    if sv:
                        obj[sk] = _parse_yaml_scalar(sv)
                    elif idx < len(tokens) and tokens[idx][0] > item_indent:
                        obj[sk], idx = parse_block(idx, tokens[idx][0])
                    elif idx < len(tokens) and tokens[idx][0] == item_indent and tokens[idx][1].startswith("- "):
                        obj[sk], idx = parse_seq(idx, item_indent)
                    else:
                        obj[sk] = None
                items.append(obj)
            else:
                items.append(_parse_yaml_scalar(rest))
        return items, idx

    def parse_map(idx: int, map_indent: int) -> tuple[dict[str, Any], int]:
        obj: dict[str, Any] = {}
        while idx < len(tokens):
            indent, text = tokens[idx]
            if indent < map_indent:
                break
            if indent > map_indent:
                break
            if text.startswith("- "):
                break
            kv = _split_yaml_kv(text)
            if kv is None:
                idx += 1
                continue
            k, v = kv
            idx += 1
            if v:
                obj[k] = _parse_yaml_scalar(v)
            elif idx < len(tokens) and tokens[idx][0] > map_indent:
                obj[k], idx = parse_block(idx, tokens[idx][0])
            elif idx < len(tokens) and tokens[idx][0] == map_indent and tokens[idx][1].startswith("- "):
                obj[k], idx = parse_seq(idx, map_indent)
            else:
                obj[k] = None
        return obj, idx

    result, _ = parse_block(0, tokens[0][0])
    return result


def load_yaml_file(path: Path) -> dict[str, Any]:
    if not path.is_file():
        return {}
    try:
        parsed = parse_simple_yaml(path.read_text(encoding="utf-8", errors="replace"))
        return parsed if isinstance(parsed, dict) else {}
    except Exception as exc:  # noqa: BLE001
        _log("warn", "yaml_parse_failed", f"failed to parse {path}: {exc}")
        return {}


# ---------------------------------------------------------------------------
# Quote grounding (mirrors Rust ut-kb verify_quote_grounding)
# ---------------------------------------------------------------------------


def _is_cjk(ch: str) -> bool:
    code = ord(ch)
    return (0x4E00 <= code <= 0x9FFF) or (0x3400 <= code <= 0x4DBF)


def _normalize_grounding(text: str) -> str:
    return "".join(ch.lower() for ch in text if ch.isalnum() or _is_cjk(ch))


def _grounding_tokens(norm: str) -> list[str]:
    out: list[str] = []
    i = 0
    n = len(norm)
    while i < n:
        if _is_cjk(norm[i]):
            if i + 1 < n and _is_cjk(norm[i + 1]):
                out.append(norm[i : i + 2])
            else:
                out.append(norm[i])
            i += 1
        else:
            start = i
            while i < n and not _is_cjk(norm[i]):
                i += 1
            word = norm[start:i]
            if len(word) >= 3:
                out.append(word)
    return out


def verify_quote_grounding(quote: str, artifact_text: str) -> bool:
    norm_q = _normalize_grounding(quote or "")
    if len(norm_q) < 4:
        return False
    norm_t = _normalize_grounding(artifact_text or "")
    if not norm_t:
        return False
    if norm_q in norm_t:
        return True
    tokens = _grounding_tokens(norm_q)
    if not tokens:
        return False
    hits = sum(1 for tok in tokens if tok in norm_t)
    return (hits / len(tokens)) >= 0.65


# ---------------------------------------------------------------------------
# Person name deduplication & classification helpers
# ---------------------------------------------------------------------------


def person_lookup_keys(raw: str) -> list[str]:
    trimmed = (raw or "").strip()
    if not trimmed:
        return []
    keys: list[str] = []

    def push(k: str) -> None:
        if len(k) >= 2 and k not in keys:
            keys.append(k)

    low = trimmed.lower()
    push(low)
    compact = "".join(ch for ch in low if ch.isalnum() or _is_cjk(ch))
    push(compact)
    tokens = [t for t in re.split(r"[\s,，.]+", low) if t]
    if len(tokens) == 2:
        push(f"{tokens[1]} {tokens[0]}")
        push(f"{tokens[1]}{tokens[0]}")
    m = re.search(r"[(（]([^)）]+)[)）]", trimmed)
    if m:
        base = trimmed[: m.start()].strip().lower()
        inner = m.group(1).strip().lower()
        push(base)
        if "@" not in inner:
            push(inner)
    return keys


def is_non_person_name(name: str) -> bool:
    s = (name or "").strip()
    if len(s) < 2 or len(s) > 48:
        return True
    low = s.lower()
    if any(h in low for h in NON_PERSON_HINTS):
        return True
    if s.endswith(("部", "组", "项目", "团队", "中心", "群", "通知", "公司")):
        return True
    return False


def classify_project_layer(
    entity_id: str,
    name: str,
    summary: str,
    stage: str,
    explicit_layer: str | None = None,
) -> str:
    if explicit_layer in {"strategy", "platform", "delivery", "ecosystem"}:
        return explicit_layer
    primary = f"{entity_id} {name}".lower()
    if any(k in primary for k in STRATEGY_LAYER_HINTS):
        return "strategy"
    if any(k in primary for k in ECOSYSTEM_LAYER_HINTS):
        return "ecosystem"
    if any(k in primary for k in DELIVERY_LAYER_HINTS):
        return "delivery"
    if any(k in primary for k in PLATFORM_LAYER_HINTS):
        return "platform"
    secondary = f"{summary} {stage}".lower()
    if any(k in secondary for k in STRATEGY_LAYER_HINTS):
        return "strategy"
    if any(k in secondary for k in ECOSYSTEM_LAYER_HINTS):
        return "ecosystem"
    if any(k in secondary for k in DELIVERY_LAYER_HINTS):
        return "delivery"
    if any(k in secondary for k in PLATFORM_LAYER_HINTS):
        return "platform"
    return "delivery"


def load_project_briefs(home: Path) -> dict[str, dict[str, Any]]:
    """Loads project briefs from `$UT_HOME/briefs/projects/*.json` and `$UT_HOME/briefs/*.json`."""
    briefs: dict[str, dict[str, Any]] = {}
    dirs = [home / "briefs" / "projects", home / "briefs"]
    skip_names = {"macro-graph.json", "wechat-digest.json"}
    for bdir in dirs:
        if not bdir.is_dir():
            continue
        for path in sorted(bdir.glob("*.json")):
            if path.name in skip_names:
                continue
            try:
                data = json.loads(path.read_text(encoding="utf-8", errors="replace"))
            except Exception:  # noqa: BLE001
                continue
            if not isinstance(data, dict):
                continue
            eid = str(data.get("entityId") or "").strip()
            slug = str(data.get("slug") or path.stem).strip()
            if not eid and slug:
                eid = f"ent:proj:{slug}"
            if eid and eid not in briefs:
                briefs[eid] = data
    return briefs


def parse_meta_json(raw: str | None) -> dict[str, Any]:
    if not raw:
        return {}
    try:
        parsed = json.loads(raw)
        return parsed if isinstance(parsed, dict) else {}
    except json.JSONDecodeError:
        return {}


def is_relation_private(rel: str, meta: dict[str, Any], src_domain: str, dst_domain: str) -> bool:
    if rel.strip().lower() == "family_of":
        return True
    vis = str(meta.get("visibility") or "").strip().lower()
    if vis == "private_self" or bool(meta.get("private")):
        return True
    if is_private_domain(src_domain) or is_private_domain(dst_domain):
        return True
    return False


def follow_merge(merges: dict[str, str], eid: str) -> str:
    cur = eid
    for _ in range(8):
        nxt = merges.get(cur)
        if not nxt or nxt == cur:
            break
        cur = nxt
    return cur


# ---------------------------------------------------------------------------
# Read-only SQLite data loader
# ---------------------------------------------------------------------------


def open_kb_readonly(kb_db: Path) -> sqlite3.Connection:
    if not kb_db.is_file():
        raise FileNotFoundError(f"KB database not found: {kb_db}")
    conn = sqlite3.connect(f"file:{kb_db}?mode=ro", uri=True)
    conn.row_factory = sqlite3.Row
    conn.execute("PRAGMA query_only = ON;")
    return conn


def load_kb_snapshot(conn: sqlite3.Connection) -> dict[str, Any]:
    merges: dict[str, str] = {}
    has_merges = conn.execute(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='entity_merges')"
    ).fetchone()[0]
    if has_merges:
        for r in conn.execute("SELECT alias_id, canonical_id FROM entity_merges"):
            merges[r["alias_id"]] = r["canonical_id"]

    entity_overrides: dict[str, dict[str, str]] = {}
    rel_overrides: dict[str, str] = {}
    noise_artifacts: set[str] = set()
    has_overrides = conn.execute(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='human_overrides')"
    ).fetchone()[0]
    if has_overrides:
        for r in conn.execute(
            "SELECT target_key, target_kind, verdict, note FROM human_overrides ORDER BY updated_at DESC"
        ):
            tk = str(r["target_key"] or "")
            kind = str(r["target_kind"] or "").lower()
            verdict = str(r["verdict"] or "").lower()
            note = str(r["note"] or "").strip()
            if kind == "entity":
                eid = tk[len("entity:") :] if tk.startswith("entity:") else tk
                if eid not in entity_overrides:
                    entity_overrides[eid] = {"verdict": verdict, "note": note}
            elif tk.startswith("rel:"):
                if tk not in rel_overrides:
                    rel_overrides[tk] = verdict
            elif verdict == "noise" and kind in {"artifact", "doc"}:
                aid = tk
                for prefix in ("doc:", "artifact:"):
                    if aid.startswith(prefix):
                        aid = aid[len(prefix) :]
                noise_artifacts.add(aid)

    entities: dict[str, dict[str, Any]] = {}
    for r in conn.execute(
        "SELECT id, kind, domain, name, summary, aliases_json, updated_at FROM entities"
    ):
        eid = r["id"]
        ov = entity_overrides.get(eid)
        if ov and ov["verdict"] == "noise":
            continue
        aliases_raw = r["aliases_json"] or "[]"
        try:
            aliases = json.loads(aliases_raw)
            if not isinstance(aliases, list):
                aliases = []
        except json.JSONDecodeError:
            aliases = []
        eff_summary = ov["note"] if (ov and ov["note"]) else (r["summary"] or "")
        entities[eid] = {
            "id": eid,
            "kind": r["kind"],
            "domain": r["domain"],
            "name": r["name"],
            "summary": eff_summary,
            "aliases": [str(a).strip() for a in aliases if str(a).strip()],
            "updated_at": r["updated_at"] or "",
        }

    artifact_meta: dict[str, dict[str, Any]] = {}
    artifact_count_by_entity: Counter[str] = Counter()
    artifact_count_by_proj_slug: Counter[str] = Counter()
    for r in conn.execute(
        """SELECT id, kind, domain, entity_id, title, summary, mtime, sensitivity
           FROM artifacts
           WHERE lifecycle = 'canonical'"""
    ):
        aid = r["id"]
        if aid in noise_artifacts:
            continue
        dom = r["domain"] or ""
        sens = r["sensitivity"] or "standard"
        eid = r["entity_id"]
        artifact_meta[aid] = {
            "id": aid,
            "kind": r["kind"],
            "domain": dom,
            "entity_id": eid,
            "title": r["title"] or "",
            "summary": r["summary"] or "",
            "mtime": normalize_epoch_secs(r["mtime"]),
            "sensitivity": sens,
        }
        if sens != "private_self" and not is_private_domain(dom):
            if eid:
                artifact_count_by_entity[follow_merge(merges, eid)] += 1
            if dom.startswith("work:project:"):
                slug = dom[len("work:project:") :].strip()
                if slug:
                    artifact_count_by_proj_slug[f"ent:proj:{slug}"] += 1

    relations: list[dict[str, Any]] = []
    for r in conn.execute(
        """SELECT src, dst, rel, weight, confidence, evidence_artifact, evidence_quote, meta_json, first_seen, last_seen
           FROM relations"""
    ):
        src = follow_merge(merges, r["src"])
        dst = follow_merge(merges, r["dst"])
        rel = (r["rel"] or "").strip().lower()
        if not src or not dst or src == dst:
            continue
        ov_key = f"rel:{src}|{rel}|{dst}"
        if rel_overrides.get(ov_key) == "noise":
            continue
        conf = (r["confidence"] or "observed").strip().lower()
        if conf != "curated" and rel_overrides.get(ov_key) == "confirm":
            conf = "confirmed"
        meta = parse_meta_json(r["meta_json"])
        relations.append(
            {
                "src": src,
                "dst": dst,
                "rel": rel,
                "weight": float(r["weight"] or 1.0),
                "confidence": conf,
                "evidence_artifact": r["evidence_artifact"] or None,
                "evidence_quote": (r["evidence_quote"] or "").strip(),
                "meta": meta,
                "first_seen": r["first_seen"] or "",
                "last_seen": r["last_seen"] or "",
            }
        )

    return {
        "merges": merges,
        "entities": entities,
        "artifact_meta": artifact_meta,
        "artifact_count_by_entity": artifact_count_by_entity,
        "artifact_count_by_proj_slug": artifact_count_by_proj_slug,
        "relations": relations,
        "noise_artifacts": noise_artifacts,
    }


def fetch_artifact_full_text(conn: sqlite3.Connection, artifact_id: str) -> str | None:
    row = conn.execute(
        """SELECT kind, domain, sensitivity, title, summary
           FROM artifacts
           WHERE id = ? AND lifecycle = 'canonical'""",
        (artifact_id,),
    ).fetchone()
    if row is None:
        return None
    if row["sensitivity"] == "private_self" or row["kind"] in {"feishu_dm", "wechat_dm"}:
        return None
    if is_private_domain(row["domain"]):
        return None
    parts = [row["title"] or "", row["summary"] or ""]
    for ch in conn.execute(
        "SELECT heading, raw_text FROM chunks WHERE artifact_id = ? ORDER BY ordinal ASC",
        (artifact_id,),
    ):
        if ch["heading"]:
            parts.append(ch["heading"])
        if ch["raw_text"]:
            parts.append(ch["raw_text"])
    return "\n".join(parts)


# ---------------------------------------------------------------------------
# Project Graph Synthesis
# ---------------------------------------------------------------------------


def build_project_graph(
    conn: sqlite3.Connection,
    snap: dict[str, Any],
    tiers_cfg: dict[str, Any],
    macro_cfg: dict[str, Any],
    briefs: dict[str, dict[str, Any]],
) -> tuple[dict[str, Any], dict[str, dict[str, Any]]]:
    merges = snap["merges"]
    entities = snap["entities"]
    artifact_meta = snap["artifact_meta"]
    art_by_ent = snap["artifact_count_by_entity"]
    art_by_slug = snap["artifact_count_by_proj_slug"]

    raw_tiers = tiers_cfg.get("tiers") if isinstance(tiers_cfg.get("tiers"), dict) else {}
    selected_tiers: dict[str, str] = {}
    for raw_eid, tier_val in raw_tiers.items():
        tier = str(tier_val or "").strip().upper()
        if tier not in {"P0", "P1"}:
            continue
        eid = follow_merge(merges, str(raw_eid).strip())
        if eid in entities or eid in briefs:
            selected_tiers[eid] = tier

    # Fallback when project-tiers.yaml is absent: pick top 30 active work projects.
    if not selected_tiers:
        candidates = [
            (
                max(art_by_ent.get(eid, 0), art_by_slug.get(eid, 0)),
                eid,
            )
            for eid, ent in entities.items()
            if ent["kind"] in {"project", "program"} and not is_private_domain(ent["domain"])
        ]
        candidates.sort(key=lambda x: (-x[0], x[1]))
        for idx, (_, eid) in enumerate(candidates[:30]):
            selected_tiers[eid] = "P0" if idx < 12 else "P1"

    # Optional explicit layer hints from macro-relations.yaml (`project_layers` map).
    explicit_layers = (
        macro_cfg.get("project_layers") if isinstance(macro_cfg.get("project_layers"), dict) else {}
    )

    project_nodes_map: dict[str, dict[str, Any]] = {}
    for eid, tier in selected_tiers.items():
        ent = entities.get(eid)
        brief = briefs.get(eid, {})
        name = (
            str(brief.get("projectName") or "").strip()
            or (ent["name"] if ent else eid.rsplit(":", 1)[-1])
        )
        status_level = str(brief.get("statusLevel") or "").strip()
        status_label = str(brief.get("statusLabel") or "").strip()
        if status_level and status_label:
            status = f"{status_level} · {status_label}"
        else:
            status = status_label or status_level or "active"
        stage = str(brief.get("stage") or "").strip()
        one_liner = (
            str(brief.get("oneLiner") or "").strip()
            or (ent["summary"].strip() if ent else "")
        )
        art_count = max(art_by_ent.get(eid, 0), art_by_slug.get(eid, 0))
        layer = classify_project_layer(
            eid,
            name,
            one_liner,
            stage,
            explicit_layers.get(eid),
        )
        project_nodes_map[eid] = {
            "id": eid,
            "name": name,
            "tier": tier,
            "layer": layer,
            "status": status,
            "stage": stage,
            "oneLiner": one_liner[:260],
            "artifactCount": int(art_count),
        }

    layer_order = {item["id"]: i for i, item in enumerate(PROJECT_LAYERS)}
    tier_order = {"P0": 0, "P1": 1}
    nodes = sorted(
        project_nodes_map.values(),
        key=lambda n: (
            tier_order.get(n["tier"], 9),
            layer_order.get(n["layer"], 9),
            -n["artifactCount"],
            n["name"],
        ),
    )
    proj_ids = set(project_nodes_map.keys())

    # Collect edges keyed by (src, dst, rel) so higher-confidence/curated always wins.
    edge_map: dict[tuple[str, str, str], dict[str, Any]] = {}

    def record_edge(
        src: str,
        dst: str,
        rel: str,
        weight: float,
        confidence: str,
        summary: str,
        ev_art: str | None,
        ev_quote: str,
    ) -> None:
        if src == dst or src not in proj_ids or dst not in proj_ids:
            return
        if rel not in PROJECT_EDGE_RELS:
            return
        ev_id = (ev_art or "").strip() or None
        ev_title = ""
        if ev_id:
            am = artifact_meta.get(ev_id)
            if am is None or am["sensitivity"] == "private_self" or is_private_domain(am["domain"]):
                if confidence != "curated":
                    return
                ev_id = None
            else:
                ev_title = am["title"]
        elif confidence != "curated":
            # Non-curated project edges must bind to a real artifact.
            return

        key = (src, dst, rel)
        cand = {
            "src": src,
            "dst": dst,
            "rel": rel,
            "relLabel": rel_label(rel),
            "category": project_edge_category(rel),
            "weight": round(float(weight), 2),
            "confidence": confidence,
            "summary": (summary or ev_quote or f"{project_nodes_map[src]['name']} {rel_label(rel)} {project_nodes_map[dst]['name']}")[:240],
            "evidenceArtifactId": ev_id,
            "evidenceTitle": ev_title,
            "evidenceQuote": (ev_quote or "")[:MAX_EVIDENCE_QUOTE_CHARS],
        }
        prev = edge_map.get(key)
        if prev is None or (
            CONFIDENCE_RANK.get(confidence, 0),
            cand["weight"],
        ) > (
            CONFIDENCE_RANK.get(prev["confidence"], 0),
            prev["weight"],
        ):
            edge_map[key] = cand

    # 1. Curated relations directly from macro-relations.yaml (even if not yet applied to DB).
    for item in macro_cfg.get("relations") or []:
        if not isinstance(item, dict):
            continue
        src = follow_merge(merges, str(item.get("src") or "").strip())
        dst = follow_merge(merges, str(item.get("dst") or "").strip())
        rel = str(item.get("rel") or "").strip().lower()
        if src in proj_ids and dst in proj_ids and rel in PROJECT_EDGE_RELS:
            record_edge(
                src,
                dst,
                rel,
                float(item.get("weight") or 1.0),
                "curated",
                str(item.get("note") or "").strip(),
                str(item.get("evidence_artifact") or "").strip() or None,
                str(item.get("evidence_quote") or "").strip(),
            )

    # 2. Direct relations in SQLite between P0+P1 projects.
    for r in snap["relations"]:
        src, dst, rel = r["src"], r["dst"], r["rel"]
        if src in proj_ids and dst in proj_ids and rel in PROJECT_EDGE_RELS:
            if is_relation_private(
                rel,
                r["meta"],
                entities.get(src, {}).get("domain", ""),
                entities.get(dst, {}).get("domain", ""),
            ):
                continue
            note = str(r["meta"].get("note") or "").strip()
            record_edge(
                src,
                dst,
                rel,
                r["weight"],
                r["confidence"],
                note or r["evidence_quote"],
                r["evidence_artifact"],
                r["evidence_quote"],
            )

    # 3. Evidence-backed 2-hop structural bridges (shared tension / deliverable / repo / workstream).
    # Maps intermediate entity -> list of (proj_id, rel, ev_art, ev_quote, weight).
    bridge_links: dict[str, list[tuple[str, str, str, str, float]]] = defaultdict(list)
    for r in snap["relations"]:
        ev_art = r["evidence_artifact"]
        if not ev_art or ev_art not in artifact_meta:
            continue
        am = artifact_meta[ev_art]
        if am["sensitivity"] == "private_self" or is_private_domain(am["domain"]):
            continue
        src, dst, rel = r["src"], r["dst"], r["rel"]
        if src in proj_ids and dst not in proj_ids:
            mid = entities.get(dst)
            if mid and mid["kind"] in {"tension", "deliverable", "repo", "workstream"}:
                bridge_links[dst].append((src, rel, ev_art, r["evidence_quote"], r["weight"]))
        elif dst in proj_ids and src not in proj_ids:
            mid = entities.get(src)
            if mid and mid["kind"] in {"tension", "deliverable", "repo", "workstream"}:
                bridge_links[src].append((dst, rel, ev_art, r["evidence_quote"], r["weight"]))

    direct_pairs = {(min(a, b), max(a, b)) for a, b, _ in edge_map}
    for mid_id, links in bridge_links.items():
        mid_ent = entities.get(mid_id)
        if not mid_ent:
            continue
        # Group by unique project IDs connected to this intermediate entity.
        by_proj: dict[str, tuple[str, str, str, float]] = {}
        for pid, rel, ev_art, ev_quote, w in links:
            if pid not in by_proj or w > by_proj[pid][3]:
                by_proj[pid] = (rel, ev_art, ev_quote, w)
        # Skip hub intermediates linked to >6 projects (too generic).
        if not (2 <= len(by_proj) <= 6):
            continue
        p_list = sorted(by_proj.keys())
        for i in range(len(p_list)):
            for j in range(i + 1, len(p_list)):
                pa, pb = p_list[i], p_list[j]
                if (pa, pb) in direct_pairs:
                    continue
                _, ev_a, quote_a, _ = by_proj[pa]
                rel_inferred = "constrains" if mid_ent["kind"] == "tension" else "shares_resource_with"
                summary = f"共同关联{mid_ent['kind']}「{mid_ent['name']}」"
                quote = quote_a or f"{mid_ent['name']} ({artifact_meta[ev_a]['title']})"
                record_edge(pa, pb, rel_inferred, 0.72, "inferred", summary, ev_a, quote)
                direct_pairs.add((pa, pb))

    # 4. Cross-project evidence scan on canonical work artifacts (strictly grounded verbatim quote).
    # Build distinctive alias lookup for P0+P1 projects (length >= 4, non-generic).
    proj_terms: dict[str, list[str]] = {}
    for pid, node in project_nodes_map.items():
        terms: list[str] = []
        ent = entities.get(pid)
        raw_cands = [node["name"]] + (ent["aliases"] if ent else [])
        slug = pid.rsplit(":", 1)[-1]
        if len(slug) >= 4 and slug not in GENERIC_STOP_ALIASES:
            raw_cands.append(slug)
        seen_t: set[str] = set()
        for t in raw_cands:
            c = t.strip()
            cl = c.lower()
            if len(c) < 3 or cl in GENERIC_STOP_ALIASES or cl in seen_t:
                continue
            # Require >= 4 ASCII chars or >= 2 CJK chars so short acronyms don't false-match.
            has_cjk = any(_is_cjk(ch) for ch in c)
            if (not has_cjk and len(c) < 4) or (has_cjk and len(c) < 3):
                continue
            seen_t.add(cl)
            terms.append(c)
        proj_terms[pid] = terms

    # Scan recent high-signal canonical work artifacts attributed to one P0/P1 project for explicit
    # mentions of another P0/P1 project.
    cross_hits: dict[tuple[str, str], tuple[str, str, str, str]] = {}
    rows = conn.execute(
        """SELECT a.id, a.entity_id, a.domain, a.title, c.raw_text
           FROM artifacts a
           JOIN chunks c ON c.artifact_id = a.id AND c.ordinal = 0
           WHERE a.lifecycle = 'canonical'
             AND a.sensitivity != 'private_self'
             AND a.kind IN ('feishu_mail', 'feishu_doc', 'feishu_wiki', 'project_event', 'feishu_chat', 'markdown')
             AND a.domain LIKE 'work:%'
           ORDER BY a.mtime DESC
           LIMIT 450"""
    ).fetchall()
    for r in rows:
        aid = r["id"]
        if aid in snap["noise_artifacts"]:
            continue
        src_eid = r["entity_id"]
        if not src_eid and str(r["domain"] or "").startswith("work:project:"):
            src_eid = "ent:proj:" + str(r["domain"])[len("work:project:") :]
        if not src_eid:
            continue
        src_eid = follow_merge(merges, src_eid)
        if src_eid not in proj_ids:
            continue
        body = f"{r['title'] or ''}\n{r['raw_text'] or ''}"
        body_low = body.lower()
        for dst_eid, terms in proj_terms.items():
            if dst_eid == src_eid:
                continue
            pair = (min(src_eid, dst_eid), max(src_eid, dst_eid))
            if pair in direct_pairs or (src_eid, dst_eid) in cross_hits:
                continue
            matched_term = next((t for t in terms if t.lower() in body_low), None)
            if not matched_term:
                continue
            # Extract verbatim sentence snippet around the match.
            idx = body_low.find(matched_term.lower())
            start = max(0, idx - 35)
            end = min(len(body), idx + len(matched_term) + 65)
            snippet = " ".join(body[start:end].split())
            if len(snippet) < 8:
                continue
            # Infer directional relation strictly from local cue words.
            if any(w in snippet for w in ("阻塞", "卡住", "制约", "约束", "合规", "准入", "block", "constrain")):
                inferred_rel = "constrains"
            elif any(w in snippet for w in ("依赖", "前置", "depend", "prerequisite")):
                inferred_rel = "depends_on"
            elif any(w in snippet for w in ("反哺", "复用", "沉淀", "输入", "底座", "演进", "feed", "evolve")):
                inferred_rel = "feeds_into"
            else:
                inferred_rel = "shares_resource_with"
            cross_hits[(src_eid, dst_eid)] = (inferred_rel, aid, snippet, r["title"] or "")

    for (src_eid, dst_eid), (inferred_rel, aid, snippet, title) in cross_hits.items():
        pair = (min(src_eid, dst_eid), max(src_eid, dst_eid))
        if pair in direct_pairs:
            continue
        summary = f"文档《{title[:48]}》跨项目提及 {project_nodes_map[dst_eid]['name']}"
        record_edge(src_eid, dst_eid, inferred_rel, 0.68, "inferred", summary, aid, snippet)
        direct_pairs.add(pair)

    edges = sorted(
        edge_map.values(),
        key=lambda e: (-CONFIDENCE_RANK.get(e["confidence"], 0), -e["weight"], e["src"], e["dst"]),
    )
    return (
        {
            "layers": PROJECT_LAYERS,
            "nodes": nodes,
            "edges": edges,
        },
        project_nodes_map,
    )


# ---------------------------------------------------------------------------
# People Graph Synthesis
# ---------------------------------------------------------------------------


def build_people_graph(
    conn: sqlite3.Connection,
    snap: dict[str, Any],
    macro_cfg: dict[str, Any],
    project_nodes_map: dict[str, dict[str, Any]],
    briefs: dict[str, dict[str, Any]],
    max_people: int = 40,
) -> dict[str, Any]:
    merges = snap["merges"]
    entities = snap["entities"]
    artifact_meta = snap["artifact_meta"]
    proj_ids = set(project_nodes_map.keys())

    # Index curated profiles from macro-relations.yaml.
    curated_profiles: dict[str, dict[str, Any]] = {}
    for prof in macro_cfg.get("people_profiles") or []:
        if not isinstance(prof, dict):
            continue
        pid = follow_merge(merges, str(prof.get("id") or "").strip())
        if pid:
            curated_profiles[pid] = prof

    # Build in-memory bilingual dedupe map across person entities so Chinese/English doubles merge cleanly.
    person_entities = {
        eid: ent
        for eid, ent in entities.items()
        if ent["kind"] == "person" and (eid in curated_profiles or not is_non_person_name(ent["name"]))
    }
    # Ensure curated profiles not yet in DB are still represented.
    for pid, prof in curated_profiles.items():
        if pid not in person_entities:
            is_priv = bool(prof.get("private")) or str(prof.get("visibility") or "").lower() == "private_self" or str(prof.get("circle") or "").lower() == "life"
            person_entities[pid] = {
                "id": pid,
                "kind": "person",
                "domain": str(prof.get("domain") or ("personal:life" if is_priv else "work:main")),
                "name": str(prof.get("name") or pid.rsplit(":", 1)[-1]),
                "summary": str(prof.get("summary") or ""),
                "aliases": [str(a) for a in (prof.get("aliases") or []) if str(a).strip()],
                "updated_at": "",
            }

    # Count raw degree / curated priority to pick canonical winner when two person entities share lookup keys.
    person_raw_degree: Counter[str] = Counter()
    for r in snap["relations"]:
        if r["src"] in person_entities:
            person_raw_degree[r["src"]] += 1
        if r["dst"] in person_entities:
            person_raw_degree[r["dst"]] += 1

    ordered_people = sorted(
        person_entities.keys(),
        key=lambda pid: (
            0 if pid == "ent:person:owner" else 1,
            0 if pid in curated_profiles else 1,
            0 if not is_generic_summary(person_entities[pid]["summary"]) else 1,
            -person_raw_degree[pid],
            pid,
        ),
    )
    key_to_canon: dict[str, str] = {}
    dedupe_map: dict[str, str] = {}
    for pid in ordered_people:
        ent = person_entities[pid]
        all_keys: list[str] = []
        for nm in [ent["name"], *ent["aliases"]]:
            all_keys.extend(person_lookup_keys(nm))
        matched_canon = None
        for k in all_keys:
            if k in key_to_canon:
                cand = key_to_canon[k]
                # Never merge across private vs work boundary.
                if is_private_domain(person_entities[cand]["domain"]) == is_private_domain(ent["domain"]):
                    matched_canon = cand
                    break
        canon = matched_canon or pid
        dedupe_map[pid] = canon
        for k in all_keys:
            key_to_canon.setdefault(k, canon)

    def resolve_person(raw_id: str) -> str:
        eid = follow_merge(merges, raw_id)
        return dedupe_map.get(eid, eid)

    # Aggregate orgs, projects, roles, evidence artifacts, and recent activity per canonical person.
    person_orgs: dict[str, list[tuple[float, str]]] = defaultdict(list)
    person_projects: dict[str, set[str]] = defaultdict(set)
    person_roles: dict[str, list[tuple[int, str]]] = defaultdict(list)
    person_evidence: dict[str, str] = {}
    person_recent: Counter[str] = Counter()
    person_semantic_deg: Counter[str] = Counter()
    person_curated_endpoints: set[str] = set()
    person_has_life_edge: set[str] = set()
    person_has_external_edge: set[str] = set()

    # Collect keyPeople mentions from project briefs as strong salience & role signals.
    name_to_pid: dict[str, str] = {}
    for pid in set(dedupe_map.values()):
        ent = person_entities[pid]
        for nm in [ent["name"], *ent["aliases"]]:
            for k in person_lookup_keys(nm):
                name_to_pid.setdefault(k, pid)

    for proj_eid, brief in briefs.items():
        if proj_eid not in proj_ids:
            continue
        proj_name = project_nodes_map[proj_eid]["name"]
        for kp in brief.get("keyPeople") or []:
            if isinstance(kp, dict):
                raw_name = str(kp.get("name") or "").strip()
                kp_role = str(kp.get("role") or "").strip()
            else:
                raw_name = str(kp or "").strip()
                kp_role = ""
            if not raw_name:
                continue
            pid = next((name_to_pid[k] for k in person_lookup_keys(raw_name) if k in name_to_pid), None)
            if pid:
                person_projects[pid].add(proj_name)
                person_recent[pid] += 2
                if kp_role:
                    person_roles[pid].append((2, kp_role))

    # Collect relations involving people.
    raw_person_edges: list[dict[str, Any]] = []
    # Include curated relations from macro-relations.yaml directly too.
    for item in macro_cfg.get("relations") or []:
        if not isinstance(item, dict):
            continue
        src = resolve_person(str(item.get("src") or "").strip())
        dst = resolve_person(str(item.get("dst") or "").strip())
        rel = str(item.get("rel") or "").strip().lower()
        if src in person_entities and dst in person_entities and src != dst and rel in PERSON_EDGE_RELS:
            is_priv = bool(item.get("private")) or str(item.get("visibility") or "").lower() == "private_self" or rel == "family_of"
            raw_person_edges.append(
                {
                    "src": src,
                    "dst": dst,
                    "rel": rel,
                    "weight": float(item.get("weight") or 1.0),
                    "confidence": "curated",
                    "evidence_artifact": str(item.get("evidence_artifact") or "").strip() or None,
                    "evidence_quote": str(item.get("evidence_quote") or "").strip(),
                    "meta": {
                        "curated": True,
                        "note": str(item.get("note") or "").strip(),
                        "visibility": "private_self" if is_priv else "standard",
                        "private": is_priv,
                    },
                }
            )

    for r in snap["relations"]:
        src = resolve_person(r["src"])
        dst = resolve_person(r["dst"])
        rel = r["rel"]
        if src == dst:
            continue
        src_is_p = src in person_entities
        dst_is_p = dst in person_entities

        if src_is_p and dst_is_p and rel in PERSON_EDGE_RELS:
            raw_person_edges.append({**r, "src": src, "dst": dst})
            if r["evidence_artifact"] and src not in person_evidence:
                person_evidence[src] = r["evidence_artifact"]
            if r["evidence_artifact"] and dst not in person_evidence:
                person_evidence[dst] = r["evidence_artifact"]
            continue

        if src_is_p and not dst_is_p:
            target = entities.get(dst)
            if not target:
                continue
            if rel == "belongs_to" and target["kind"] == "org":
                person_orgs[src].append((r["weight"], target["name"]))
            elif rel in {"role_in", "participates_in", "collaborates_on"}:
                if dst in proj_ids:
                    person_projects[src].add(project_nodes_map[dst]["name"])
                    person_recent[src] += 2
                elif target["kind"] in {"project", "program", "workstream"}:
                    person_projects[src].add(target["name"])
                    person_recent[src] += 1
                role_txt = str(r["meta"].get("role") or "").strip()
                if role_txt and role_txt not in {"sender", "recipient", "cc", "chat_speaker", "doc_owner", "doc_editor"}:
                    prio = 3 if rel == "role_in" else 1
                    person_roles[src].append((prio, role_txt))
                if r["evidence_artifact"] and src not in person_evidence:
                    person_evidence[src] = r["evidence_artifact"]
            elif rel in {"client_of", "partner_of"}:
                person_has_external_edge.add(src)

    # Track semantic & curated person-person stats.
    for e in raw_person_edges:
        src, dst, rel = e["src"], e["dst"], e["rel"]
        if e["confidence"] == "curated":
            person_curated_endpoints.add(src)
            person_curated_endpoints.add(dst)
        if rel in PERSON_SEMANTIC_RELS:
            person_semantic_deg[src] += 1
            person_semantic_deg[dst] += 1
        if rel == "family_of" or bool(e["meta"].get("private")) or str(e["meta"].get("visibility") or "").lower() == "private_self":
            if src != "ent:person:owner":
                person_has_life_edge.add(src)
            if dst != "ent:person:owner":
                person_has_life_edge.add(dst)
        if rel in {"client_contact_of", "partner_of"}:
            if dst != "ent:person:owner":
                person_has_external_edge.add(dst)

    # Add top active personal WeChat DM contacts as life-circle candidates (clearly private=true).
    life_dm_nodes: list[dict[str, Any]] = []
    dm_rows = conn.execute(
        """SELECT id, title, mtime
           FROM artifacts
           WHERE id LIKE 'plugin:wechat-local:wechat_dm:%'
             AND lifecycle = 'canonical'
           ORDER BY mtime DESC
           LIMIT 80"""
    ).fetchall()
    dm_by_contact: dict[str, dict[str, Any]] = {}
    for r in dm_rows:
        m = re.match(r"^\[([^\]]+)\]", r["title"] or "")
        if not m:
            continue
        contact = m.group(1).strip()
        if not contact or is_non_person_name(contact):
            continue
        # Skip if already matched to a known work person entity.
        if any(k in name_to_pid for k in person_lookup_keys(contact)):
            continue
        rec = dm_by_contact.setdefault(
            contact, {"contact": contact, "count": 0, "latest_art": r["id"], "latest_mtime": normalize_epoch_secs(r["mtime"])}
        )
        rec["count"] += 1
    for dm in sorted(dm_by_contact.values(), key=lambda x: (-x["count"], -x["latest_mtime"]))[:4]:
        slug = re.sub(r"[^a-z0-9\u4e00-\u9fff]+", "-", dm["contact"].lower()).strip("-")[:24] or "contact"
        life_dm_nodes.append(
            {
                "id": f"ent:person:life:{slug}",
                "name": dm["contact"],
                "role": "个人生活联系人",
                "org": "生活圈",
                "circle": "life",
                "stance": "",
                "projects": [],
                "recentCount": dm["count"],
                "private": True,
                "evidenceArtifactId": dm["latest_art"],
            }
        )

    # Score canonical person entities and pick Top `max_people`.
    def person_score(pid: str) -> tuple[int, int, int, int, str]:
        is_owner = 1 if pid == "ent:person:owner" else 0
        is_curated = 1 if (pid in curated_profiles or pid in person_curated_endpoints) else 0
        sem = person_semantic_deg[pid]
        proj_cnt = len(person_projects[pid])
        rec = person_recent[pid]
        non_gen = 1 if not is_generic_summary(person_entities[pid]["summary"]) else 0
        total = is_owner * 1000 + is_curated * 400 + sem * 40 + proj_cnt * 12 + rec * 3 + non_gen * 10 + min(person_raw_degree[pid], 15)
        return (-is_owner, -is_curated, -total, -proj_cnt, person_entities[pid]["name"])

    canonical_ids = sorted(set(dedupe_map.values()), key=person_score)
    target_cap = max(10, min(80, max_people))
    life_reserve = min(len(life_dm_nodes), 3) if not person_has_life_edge else 0
    picked_ids = canonical_ids[: max(1, target_cap - life_reserve)]
    picked_set = set(picked_ids)

    # Ensure every curated profile and curated edge endpoint is included.
    for pid in list(curated_profiles.keys()) + list(person_curated_endpoints):
        if pid in person_entities and pid not in picked_set:
            picked_ids.append(pid)
            picked_set.add(pid)

    # Dynamically determine internal org names from ent:person:owner's `belongs_to` links
    # (avoids hardcoding any company-specific names in source code).
    owner_org_names = {org_name.lower() for _, org_name in person_orgs.get("ent:person:owner", [])}
    owner_org_stems = {
        nm.split(".", 1)[0] for nm in owner_org_names if "." in nm and len(nm.split(".", 1)[0]) >= 3
    } | owner_org_names

    def is_external_org(org_name: str) -> bool:
        ol = (org_name or "").strip().lower()
        if not ol or ol in {"个人生活圈", "生活圈"}:
            return False
        if any(st in ol or ol in st for st in owner_org_stems if len(st) >= 3):
            return False
        if any(h in ol for h in ("研发", "产研", "研究院", "团队", "事业部", "技术中心", "pmo")):
            return False
        # Corporate email domain or distinct external org entity.
        if "." in ol and not ol.startswith("."):
            return True
        return any(h in ol for h in EXTERNAL_HINTS)

    def infer_circle(pid: str, role: str, org: str, summary: str, is_priv: bool) -> str:
        prof = curated_profiles.get(pid, {})
        explicit = str(prof.get("circle") or "").strip().lower()
        if explicit in {"executive", "internal", "external", "life"}:
            return explicit
        if is_priv or pid in person_has_life_edge:
            return "life"
        hay = f"{role} {summary}".lower()
        if pid == "ent:person:owner" or any(h in hay for h in EXECUTIVE_HINTS):
            return "executive"
        org_hay = f"{role} {org} {summary}".lower()
        if pid in person_has_external_edge or is_external_org(org) or any(h in org_hay for h in EXTERNAL_HINTS):
            return "external"
        return "internal"

    people_nodes: list[dict[str, Any]] = []
    node_priv_map: dict[str, bool] = {}
    for pid in picked_ids:
        ent = person_entities[pid]
        prof = curated_profiles.get(pid, {})
        is_priv = (
            is_private_domain(ent["domain"])
            or bool(prof.get("private"))
            or str(prof.get("visibility") or "").strip().lower() == "private_self"
            or str(prof.get("circle") or "").strip().lower() == "life"
            or pid in person_has_life_edge
        )
        # Never expose generic boilerplate summary as role!
        curated_role = str(prof.get("role") or "").strip()
        summary = str(prof.get("summary") or ent["summary"] or "").strip()
        if curated_role:
            role = curated_role
        elif not is_generic_summary(summary):
            role = summary[:80]
        elif person_roles[pid]:
            person_roles[pid].sort(key=lambda x: -x[0])
            role = person_roles[pid][0][1][:80]
        elif is_priv:
            role = "生活圈联系人"
        elif pid in person_has_external_edge:
            role = "外部对接人"
        elif person_projects[pid]:
            role = f"核心协作者（{next(iter(sorted(person_projects[pid])))}）"
        else:
            role = "核心协作者"

        curated_org = str(prof.get("org") or "").strip()
        if curated_org:
            org = curated_org
        elif person_orgs[pid]:
            person_orgs[pid].sort(key=lambda x: -x[0])
            org = person_orgs[pid][0][1]
        elif is_priv:
            org = "个人生活圈"
        else:
            org = ""

        circle = infer_circle(pid, role, org, summary, is_priv)
        if circle == "life":
            is_priv = True
        stance = str(prof.get("stance") or "").strip()
        ev_art = person_evidence.get(pid)
        if ev_art and (ev_art not in artifact_meta):
            ev_art = None
        node_priv_map[pid] = is_priv
        people_nodes.append(
            {
                "id": pid,
                "name": str(prof.get("name") or ent["name"]),
                "role": role,
                "org": org,
                "circle": circle,
                "stance": stance,
                "projects": sorted(person_projects[pid])[:8],
                "recentCount": int(person_recent[pid]),
                "private": bool(is_priv),
                "evidenceArtifactId": ev_art,
            }
        )

    # Append life-circle DM contacts when room remains and no curated life contacts already exist.
    if life_reserve > 0:
        for dm_node in life_dm_nodes[:life_reserve]:
            if dm_node["id"] not in picked_set:
                picked_set.add(dm_node["id"])
                node_priv_map[dm_node["id"]] = True
                people_nodes.append(dm_node)

    # Build denoised people edges:
    # 1. Keep all semantic person-person edges between picked nodes.
    # 2. For `interacts_with`, drop low-weight co-occurrence noise; only retain curated/confirmed
    #    or high-weight edges (>= MIN_INTERACTS_WEIGHT), capped per person and omitted if a richer
    #    semantic edge already connects the pair.
    edge_map: dict[tuple[str, str, str], dict[str, Any]] = {}
    semantic_pairs: set[tuple[str, str]] = set()
    interacts_candidates: list[dict[str, Any]] = []

    def make_person_edge(raw: dict[str, Any]) -> dict[str, Any] | None:
        src, dst, rel = raw["src"], raw["dst"], raw["rel"]
        if src == dst or src not in picked_set or dst not in picked_set:
            return None
        conf = raw["confidence"]
        ev_id = raw.get("evidence_artifact")
        ev_title = ""
        if ev_id:
            am = artifact_meta.get(ev_id)
            if am is not None:
                ev_title = am["title"]
            elif conf != "curated":
                return None
            else:
                ev_id = None
        elif conf != "curated":
            return None

        src_dom = person_entities.get(src, {}).get("domain", "")
        dst_dom = person_entities.get(dst, {}).get("domain", "")
        is_priv = (
            is_relation_private(rel, raw.get("meta") or {}, src_dom, dst_dom)
            or node_priv_map.get(src, False)
            or node_priv_map.get(dst, False)
        )
        note = str((raw.get("meta") or {}).get("note") or "").strip()
        quote = str(raw.get("evidence_quote") or "").strip()
        return {
            "src": src,
            "dst": dst,
            "rel": rel,
            "relLabel": rel_label(rel),
            "category": "life" if (rel == "family_of" or is_priv) else person_edge_category(rel),
            "weight": round(float(raw.get("weight") or 1.0), 2),
            "confidence": conf,
            "summary": (note or quote or f"{rel_label(rel)}")[:240],
            "evidenceArtifactId": ev_id,
            "evidenceTitle": ev_title,
            "evidenceQuote": quote[:MAX_EVIDENCE_QUOTE_CHARS],
            "private": bool(is_priv),
        }

    for r in raw_person_edges:
        built = make_person_edge(r)
        if built is None:
            continue
        if built["rel"] == "interacts_with":
            interacts_candidates.append(built)
            continue
        key = (built["src"], built["dst"], built["rel"])
        prev = edge_map.get(key)
        if prev is None or (
            CONFIDENCE_RANK.get(built["confidence"], 0),
            built["weight"],
        ) > (
            CONFIDENCE_RANK.get(prev["confidence"], 0),
            prev["weight"],
        ):
            edge_map[key] = built
            semantic_pairs.add((min(built["src"], built["dst"]), max(built["src"], built["dst"])))

    # Filter `interacts_with` noise aggressively.
    interacts_candidates.sort(
        key=lambda e: (-CONFIDENCE_RANK.get(e["confidence"], 0), -e["weight"], e["src"], e["dst"])
    )
    interacts_per_person: Counter[str] = Counter()
    for e in interacts_candidates:
        pair = (min(e["src"], e["dst"]), max(e["src"], e["dst"]))
        if pair in semantic_pairs:
            continue
        is_strong = e["confidence"] in {"curated", "confirmed"} or e["weight"] >= MIN_INTERACTS_WEIGHT
        if not is_strong:
            continue
        if e["confidence"] != "curated" and (
            interacts_per_person[e["src"]] >= MAX_INTERACTS_PER_PERSON
            or interacts_per_person[e["dst"]] >= MAX_INTERACTS_PER_PERSON
        ):
            continue
        key = (e["src"], e["dst"], e["rel"])
        if key not in edge_map:
            edge_map[key] = e
            interacts_per_person[e["src"]] += 1
            interacts_per_person[e["dst"]] += 1

    circle_order = {c["id"]: i for i, c in enumerate(PEOPLE_CIRCLES)}
    people_nodes.sort(
        key=lambda n: (
            0 if n["id"] == "ent:person:owner" else 1,
            circle_order.get(n["circle"], 9),
            -len(n["projects"]),
            -n["recentCount"],
            n["name"],
        )
    )
    people_edges = sorted(
        edge_map.values(),
        key=lambda e: (-CONFIDENCE_RANK.get(e["confidence"], 0), -e["weight"], e["src"], e["dst"]),
    )
    return {
        "circles": PEOPLE_CIRCLES,
        "nodes": people_nodes,
        "edges": people_edges,
    }


# ---------------------------------------------------------------------------
# Optional LLM Enhancement (strictly grounded via l3-runner.py)
# ---------------------------------------------------------------------------


def resolve_l3_runner(home: Path, override: str | None = None) -> Path | None:
    if override:
        p = Path(override)
        return p if p.is_file() else None
    for cand in [
        home / "plugins" / "l3-runner.py",
        Path(__file__).resolve().parent / "l3-runner.py",
    ]:
        if cand.is_file():
            return cand
    return None


def validate_llm_edge_proposals(
    conn: sqlite3.Connection,
    proposals: list[dict[str, Any]],
    *,
    allowed_node_ids: set[str],
    allowed_rels: frozenset[str],
) -> tuple[list[dict[str, Any]], int]:
    """Strictly validates LLM-proposed edges against real DB artifacts & verbatim quotes.

    Returns `(accepted_edges, rejected_count)`. Any edge with a missing/private artifact
    or ungrounded quote is unconditionally rejected.
    """
    accepted: list[dict[str, Any]] = []
    rejected = 0
    art_cache: dict[str, str | None] = {}
    title_cache: dict[str, str] = {}

    for item in proposals:
        if not isinstance(item, dict):
            rejected += 1
            continue
        src = str(item.get("src") or "").strip()
        dst = str(item.get("dst") or "").strip()
        rel = str(item.get("rel") or "").strip().lower()
        ev_art = str(item.get("evidence_artifact") or item.get("evidenceArtifactId") or "").strip()
        ev_quote = str(item.get("evidence_quote") or item.get("evidenceQuote") or "").strip()
        summary = str(item.get("summary") or item.get("note") or "").strip()
        if not src or not dst or src == dst or src not in allowed_node_ids or dst not in allowed_node_ids:
            rejected += 1
            continue
        if rel not in allowed_rels or rel == "family_of":
            rejected += 1
            continue
        if not ev_art or not ev_quote:
            rejected += 1
            continue
        if ev_art not in art_cache:
            art_cache[ev_art] = fetch_artifact_full_text(conn, ev_art)
            row = conn.execute("SELECT title FROM artifacts WHERE id = ?", (ev_art,)).fetchone()
            title_cache[ev_art] = str(row["title"]) if row else ""
        art_text = art_cache[ev_art]
        if not art_text or not verify_quote_grounding(ev_quote, art_text):
            rejected += 1
            continue
        accepted.append(
            {
                "src": src,
                "dst": dst,
                "rel": rel,
                "weight": min(0.95, max(0.5, float(item.get("weight") or 0.85))),
                "confidence": "inferred",
                "summary": (summary or ev_quote)[:240],
                "evidenceArtifactId": ev_art,
                "evidenceTitle": title_cache.get(ev_art, ""),
                "evidenceQuote": ev_quote[:MAX_EVIDENCE_QUOTE_CHARS],
            }
        )
    return accepted, rejected


def run_llm_enhancement(
    conn: sqlite3.Connection,
    home: Path,
    project_graph: dict[str, Any],
    people_graph: dict[str, Any],
    *,
    l3_runner_override: str | None = None,
    max_packs: int = 2,
    timeout_secs: int = 120,
) -> dict[str, Any]:
    """Invokes `l3-runner.py` on bounded high-value work evidence packs and merges verified edges."""
    stats = {"packsRun": 0, "projectEdgesAdded": 0, "personEdgesAdded": 0, "rejectedUngrounded": 0}
    runner = resolve_l3_runner(home, l3_runner_override)
    if runner is None or max_packs <= 0:
        _log("info", "llm_skipped", "l3-runner.py not found or max_packs=0; keeping deterministic graph")
        return stats

    proj_nodes = project_graph["nodes"]
    proj_ids = {n["id"] for n in proj_nodes}
    work_people = [n for n in people_graph["nodes"] if not n.get("private")]
    work_people_ids = {n["id"] for n in work_people}

    # Fetch compact high-signal canonical work artifacts (most recent mails/docs/events).
    arts = conn.execute(
        """SELECT a.id, a.kind, a.entity_id, a.title, substr(c.raw_text, 1, 1200) AS snippet
           FROM artifacts a
           JOIN chunks c ON c.artifact_id = a.id AND c.ordinal = 0
           WHERE a.lifecycle = 'canonical'
             AND a.sensitivity != 'private_self'
             AND a.domain LIKE 'work:%'
             AND a.kind IN ('feishu_mail', 'feishu_doc', 'feishu_wiki', 'project_event')
           ORDER BY a.mtime DESC
           LIMIT 18"""
    ).fetchall()
    if not arts:
        return stats

    art_block = "\n".join(
        f"### ARTIFACT `{r['id']}` (kind={r['kind']}, entity={r['entity_id'] or 'none'}, title={r['title']})\n{r['snippet']}"
        for r in arts[:12]
    )

    packs: list[tuple[str, str]] = []
    if proj_nodes:
        proj_catalog = "\n".join(
            f"- `{n['id']}` [{n['tier']}/{n['layer']}] {n['name']}: {n['oneLiner'][:90]}"
            for n in proj_nodes[:35]
        )
        packs.append(
            (
                "projects",
                "Extract ONLY high-confidence cross-project semantic relations between the listed projects.\n"
                f"Allowed rels: {', '.join(sorted(LLM_ALLOWED_PROJECT_RELS))}.\n"
                "EVERY relation MUST cite an exact `evidence_artifact` ID from the Source Artifacts below "
                "and a VERBATIM 8-80 char `evidence_quote` copied from that artifact. Never invent edges.\n"
                'Return ONLY JSON: {"relations":[{"src":"ent:proj:...","dst":"ent:proj:...","rel":"...","summary":"...","evidence_artifact":"...","evidence_quote":"..."}]}\n\n'
                f"## Projects\n{proj_catalog}\n\n## Source Artifacts\n{art_block}\n",
            )
        )
    if work_people and max_packs >= 2:
        people_catalog = "\n".join(
            f"- `{n['id']}` [{n['circle']}] {n['name']} ({n['role'][:50]})"
            for n in work_people[:35]
        )
        packs.append(
            (
                "people",
                "Extract ONLY high-confidence work person-to-person semantic relations between the listed people.\n"
                f"Allowed rels: {', '.join(sorted(LLM_ALLOWED_PERSON_RELS))}.\n"
                "NEVER infer titles/reporting lines from a single casual message. EVERY relation MUST cite an exact "
                "`evidence_artifact` ID and VERBATIM `evidence_quote` from the Source Artifacts below.\n"
                'Return ONLY JSON: {"relations":[{"src":"ent:person:...","dst":"ent:person:...","rel":"...","summary":"...","evidence_artifact":"...","evidence_quote":"..."}]}\n\n'
                f"## People\n{people_catalog}\n\n## Source Artifacts\n{art_block}\n",
            )
        )

    existing_proj = {(e["src"], e["dst"], e["rel"]) for e in project_graph["edges"]}
    existing_ppl = {(e["src"], e["dst"], e["rel"]) for e in people_graph["edges"]}

    for kind, prompt in packs[:max_packs]:
        try:
            proc = subprocess.run(
                [sys.executable, str(runner)],
                input=prompt,
                text=True,
                capture_output=True,
                timeout=timeout_secs,
                check=False,
            )
        except Exception as exc:  # noqa: BLE001
            _log("warn", "llm_pack_failed", f"{kind} pack execution failed: {exc}")
            continue
        if proc.returncode != 0:
            _log("warn", "llm_pack_error", f"{kind} pack exited {proc.returncode}: {proc.stderr[:240]}")
            continue
        try:
            obj = json.loads(proc.stdout)
        except json.JSONDecodeError as exc:
            _log("warn", "llm_pack_json_invalid", f"{kind} pack invalid JSON: {exc}")
            continue
        stats["packsRun"] += 1
        raw_rels = obj.get("relations") if isinstance(obj, dict) else []
        if not isinstance(raw_rels, list):
            continue
        if kind == "projects":
            valid, rej = validate_llm_edge_proposals(
                conn, raw_rels, allowed_node_ids=proj_ids, allowed_rels=LLM_ALLOWED_PROJECT_RELS
            )
            stats["rejectedUngrounded"] += rej
            for e in valid:
                key = (e["src"], e["dst"], e["rel"])
                if key in existing_proj:
                    continue
                existing_proj.add(key)
                project_graph["edges"].append(
                    {
                        **e,
                        "relLabel": rel_label(e["rel"]),
                        "category": project_edge_category(e["rel"]),
                    }
                )
                stats["projectEdgesAdded"] += 1
        else:
            valid, rej = validate_llm_edge_proposals(
                conn, raw_rels, allowed_node_ids=work_people_ids, allowed_rels=LLM_ALLOWED_PERSON_RELS
            )
            stats["rejectedUngrounded"] += rej
            for e in valid:
                key = (e["src"], e["dst"], e["rel"])
                if key in existing_ppl:
                    continue
                existing_ppl.add(key)
                people_graph["edges"].append(
                    {
                        **e,
                        "relLabel": rel_label(e["rel"]),
                        "category": person_edge_category(e["rel"]),
                        "private": False,
                    }
                )
                stats["personEdgesAdded"] += 1

    return stats


# ---------------------------------------------------------------------------
# Optional DB writeback strictly via `ut kb relation set`
# ---------------------------------------------------------------------------


def apply_edges_to_db(
    kb_db: Path,
    project_edges: list[dict[str, Any]],
    person_edges: list[dict[str, Any]],
    *,
    ut_bin_override: str | None = None,
) -> dict[str, int]:
    ut_bin = ut_bin_override or shutil.which("ut") or str(Path.home() / ".local/bin/ut")
    if not Path(ut_bin).is_file() and not shutil.which(ut_bin):
        raise RuntimeError(f"ut CLI binary not found: {ut_bin}")

    applied = 0
    failed = 0
    candidates: list[tuple[dict[str, Any], bool]] = [
        (e, False)
        for e in project_edges
        if e["confidence"] != "curated" and e.get("evidenceArtifactId") and e["weight"] >= 0.7
    ] + [
        (e, bool(e.get("private")))
        for e in person_edges
        if e["confidence"] != "curated"
        and e["rel"] != "interacts_with"
        and e.get("evidenceArtifactId")
        and e["weight"] >= 0.7
    ]
    for e, is_priv in candidates:
        cmd = [
            ut_bin,
            "kb",
            "relation",
            "set",
            "--kb-db",
            str(kb_db),
            "--src",
            e["src"],
            "--rel",
            e["rel"],
            "--dst",
            e["dst"],
            "--weight",
            f"{e['weight']:.2f}",
            "--confidence",
            e["confidence"],
            "--evidence-artifact",
            str(e["evidenceArtifactId"]),
            "--evidence-quote",
            str(e.get("evidenceQuote") or ""),
            "--visibility",
            "private_self" if is_priv else "standard",
            "--note",
            str(e.get("summary") or ""),
        ]
        proc = subprocess.run(cmd, text=True, capture_output=True, check=False)
        if proc.returncode == 0:
            applied += 1
        else:
            failed += 1
            _log("warn", "apply_relation_failed", proc.stderr.strip()[:240])
    return {"applied": applied, "failed": failed}


def atomic_write_json(path: Path, payload: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.parent / f".{path.name}.tmp.{os.getpid()}"
    content = json.dumps(payload, ensure_ascii=False, indent=2) + "\n"
    fd = os.open(str(tmp), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(content)
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(str(tmp), str(path))
    finally:
        if tmp.exists():
            try:
                tmp.unlink()
            except OSError:
                pass


def synthesize(
    home: Path,
    kb_db: Path,
    *,
    deterministic_only: bool = False,
    max_people: int = 40,
    max_llm_packs: int = 2,
    l3_runner_override: str | None = None,
) -> dict[str, Any]:
    tiers_cfg = load_yaml_file(home / "config" / "project-tiers.yaml")
    macro_cfg = load_yaml_file(home / "config" / "macro-relations.yaml")
    briefs = load_project_briefs(home)

    conn = open_kb_readonly(kb_db)
    try:
        snap = load_kb_snapshot(conn)
        project_graph, project_nodes_map = build_project_graph(
            conn, snap, tiers_cfg, macro_cfg, briefs
        )
        people_graph = build_people_graph(
            conn, snap, macro_cfg, project_nodes_map, briefs, max_people=max_people
        )
        if not deterministic_only:
            llm_stats = run_llm_enhancement(
                conn,
                home,
                project_graph,
                people_graph,
                l3_runner_override=l3_runner_override,
                max_packs=max_llm_packs,
            )
            _log("info", "llm_enhancement_done", "LLM enhancement completed", **llm_stats)
    finally:
        conn.close()

    curated_edges = sum(
        1 for e in project_graph["edges"] if e.get("confidence") == "curated"
    ) + sum(1 for e in people_graph["edges"] if e.get("confidence") == "curated")

    return {
        "version": 1,
        "generatedAt": utc_now_iso(),
        "stats": {
            "projects": len(project_graph["nodes"]),
            "projectEdges": len(project_graph["edges"]),
            "people": len(people_graph["nodes"]),
            "personEdges": len(people_graph["edges"]),
            "curatedEdges": curated_edges,
        },
        "projectGraph": project_graph,
        "peopleGraph": people_graph,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Synthesize `$UT_HOME/briefs/macro-graph.json` from ut-kb.sqlite."
    )
    parser.add_argument(
        "--home",
        default=os.environ.get("UT_HOME") or str(Path.home() / ".local/share/ut-rs/home"),
        help="UT_HOME directory (default: $UT_HOME or ~/.local/share/ut-rs/home)",
    )
    parser.add_argument("--kb-db", default=None, help="Explicit path to ut-kb.sqlite")
    parser.add_argument("--out", default=None, help="Output JSON path (default: $UT_HOME/briefs/macro-graph.json)")
    parser.add_argument("--dry-run", action="store_true", help="Run without writing output or mutating DB")
    parser.add_argument(
        "--deterministic-only",
        action="store_true",
        help="0-token pure graph aggregation mode (skip l3-runner.py)",
    )
    parser.add_argument(
        "--apply-to-db",
        action="store_true",
        help="Write newly discovered high-confidence edges back via `ut kb relation set`",
    )
    parser.add_argument("--max-people", type=int, default=40, help="Target people graph size (default: 40)")
    parser.add_argument("--max-llm-packs", type=int, default=2, help="Max LLM enhancement packs (default: 2)")
    parser.add_argument("--l3-runner", default=None, help="Optional explicit path to l3-runner.py")
    parser.add_argument("--ut-bin", default=None, help="Optional explicit path to `ut` CLI binary")
    parser.add_argument("--print-json", action="store_true", help="Print full synthesized JSON to stdout")
    args = parser.parse_args(argv)

    home = Path(args.home).expanduser()
    kb_db = Path(args.kb_db).expanduser() if args.kb_db else (home / "ut-kb.sqlite")
    out_path = Path(args.out).expanduser() if args.out else (home / "briefs" / "macro-graph.json")

    result = synthesize(
        home,
        kb_db,
        deterministic_only=args.deterministic_only,
        max_people=args.max_people,
        max_llm_packs=args.max_llm_packs,
        l3_runner_override=args.l3_runner,
    )

    if args.dry_run:
        if args.print_json:
            sys.stdout.write(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
        else:
            sys.stdout.write(
                json.dumps(
                    {"dryRun": True, "outPath": str(out_path), "stats": result["stats"]},
                    ensure_ascii=False,
                    indent=2,
                )
                + "\n"
            )
        return 0

    atomic_write_json(out_path, result)
    apply_report = None
    if args.apply_to_db:
        apply_report = apply_edges_to_db(
            kb_db,
            result["projectGraph"]["edges"],
            result["peopleGraph"]["edges"],
            ut_bin_override=args.ut_bin,
        )

    summary = {"outPath": str(out_path), "stats": result["stats"]}
    if apply_report is not None:
        summary["applyToDb"] = apply_report
    if args.print_json:
        sys.stdout.write(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
    else:
        sys.stdout.write(json.dumps(summary, ensure_ascii=False, indent=2) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
