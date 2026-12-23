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
DEFAULT_MAX_PEOPLE = 22
DEFAULT_MAX_PROJECT_EDGES = 26
MIN_INTERNAL_INTERACTS_WEIGHT = 2.8
MIN_EXTERNAL_INTERACTS_WEIGHT = 1.3
MAX_INTERACTS_PER_PERSON = 2

PUBLIC_EMAIL_DOMAINS: frozenset[str] = frozenset(
    {
        "gmail.com",
        "googlemail.com",
        "qq.com",
        "foxmail.com",
        "163.com",
        "126.com",
        "sina.com",
        "sohu.com",
        "outlook.com",
        "hotmail.com",
        "live.com",
        "icloud.com",
        "me.com",
        "yahoo.com",
        "proton.me",
        "protonmail.com",
        "example.com",
        "example.org",
    }
)

EMAIL_DOMAIN_RE = re.compile(r"@([a-z0-9][a-z0-9.-]+\.[a-z]{2,})", re.IGNORECASE)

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
    "isd",
    "机器人",
    "系统通知",
    "所有人",
    "全体成员",
    "委员会",
    "管理团队",
    "项目组",
    "项目日报",
    "公众号",
    "用户39",
)

MERCHANT_OR_SERVICE_HINTS: tuple[str, ...] = (
    "店",
    "蛋糕",
    "手作",
    "铺",
    "馆",
    "客服",
    "助手",
    "咨询",
    "快递",
    "物业",
    "面包",
    "奶茶",
    "咖啡",
    "超市",
    "银行",
    "官方",
    "通知",
    "机器人",
    "bot",
    "瑞幸",
    "福利官",
    "幸运官",
    "首席",
    "门店",
    "分店",
    "旗舰店",
    "商城",
    "外卖",
    "代购",
    "甜品",
    "烘焙",
    "美甲",
    "理发",
    "美容",
    "诊所",
    "药房",
    "酒店",
    "民宿",
    "餐厅",
    "饭店",
    "营业厅",
    "售后",
    "预约",
    "鲜花",
    "订阅",
    "服务号",
    "公众号",
    "团购",
    "中介",
    "房产",
    "装修",
    "洗车",
    "4s",
    "维修",
    "芭菲",
    "联名",
    "成品号",
    "海马体",
    "小海马",
    "照相馆",
    "摄影",
    "心理顾问",
    "课程顾问",
    "招生顾问",
    "留学顾问",
    "置业顾问",
    "美容顾问",
    "健康顾问",
    "招生",
)

WEAK_PROJECT_LINK_ROLES: frozenset[str] = frozenset(
    {
        "cc",
        "bcc",
        "recipient",
        "mail_cc",
        "mail_recipient",
        "抄送",
    }
)

WEAK_PROJECT_QUOTE_RE = re.compile(r"^(?:cc|bcc|recipient|抄送)\s*[·:：\-]", re.IGNORECASE)

HR_PERSON_RE = re.compile(r"(?:(?<![a-z])hr(?:bp)?(?![a-z])|人力资源)", re.IGNORECASE)

HR_FORBIDDEN_PROJECT_HINTS: tuple[str, ...] = (
    "cra",
    "compliance",
    "reewell",
    "fms",
    "ecs",
    "agv",
    "igv",
    "aiv",
    "itv",
    "港口",
    "码头",
    "机场",
    "空港",
    "交付",
    "质保",
    "试运行",
    "poc",
    "eurogate",
    "busan",
    "dpw",
    "igct",
    "pof",
    "rizhao",
    "evergreen",
    "haikou",
    "meilan",
    "aa-aet",
    "dnata",
    "安全与合规",
)

HR_ALLOWED_PROJECT_HINTS: tuple[str, ...] = (
    "kickoff-2027",
    "2027 产研项目规划",
    "2027",
    "招聘",
    "recruit",
    "hiring",
    "组织",
    "reorg",
    "org-upgrade",
    "org-planning",
    "hc",
    "绩效",
    "人才",
    "年度规划",
    "hr",
)

NEGATED_CLAUSE_RE = re.compile(r"(?:不承担|非狭义|不涉及|并不|非外部门|与[^，。；；）)]*无关)[^；。，,）)]*")
PACK_KEY_ENTITY_RE = re.compile(r"^pack:(ent:(?:proj|project|program|workstream):[a-z0-9._-]+)", re.IGNORECASE)

DAILY_REPORT_HINTS: tuple[str, ...] = (
    "日报",
    "周报",
    "日度",
    "晨报",
    "晚报",
    "daily report",
    "weekly report",
    "at_checkpoint",
    "自动化日度分析",
    "项目例会纪要",
)

EXECUTIVE_ASCII_RE = re.compile(
    r"\b(?:ceo|cto|coo|cfo|cpo|svp|vp|president|chairman|founder|co-founder)\b",
    re.IGNORECASE,
)

EXECUTIVE_CJK_HINTS: tuple[str, ...] = (
    "总裁",
    "副总裁",
    "董事长",
    "创始人",
    "联席",
    "总经理",
    "一号位",
    "合伙人",
    "高管",
)

EXECUTIVE_EXCLUDE_HINTS: tuple[str, ...] = (
    "assistant",
    "secretary",
    "助理",
    "秘书",
    "实习",
    "intern",
)

EXTERNAL_HINTS: tuple[str, ...] = (
    "client",
    "customer",
    "external",
    "vendor",
    "supplier",
    "partner",
    "contractor",
    "consultant",
    "audit",
    "gmbh",
    "kgaa",
    "port authority",
    "hutchison",
    "tüv",
    "tuv",
    "安永",
    "和记",
    "和黄",
    "客户侧",
    "客户方",
    "客户对接",
    "甲方",
    "外部",
    "供应商",
    "伙伴",
    "港务",
    "机场集团",
    "机管局",
    "hkaa",
    "airport authority",
)

EXTERNAL_ASCII_RE = re.compile(r"\b(?:ey|tuv|tüv|eurogate|dpw|psa|gplc|tld|dnata|kaleris|neom|hit)\b", re.IGNORECASE)

STRATEGY_LAYER_HINTS: tuple[str, ...] = (
    "vision",
    "kickoff",
    "roadmap",
    "okr",
    "战略母本",
    "五年战略",
    "产研项目规划",
    "年度规划",
    "战略规划",
    "总纲",
)

STRATEGY_EXCLUDE_HINTS: tuple[str, ...] = (
    "mou",
    "战略合作",
    "合作项目",
    "愿景片",
    "workshop",
)

ECOSYSTEM_LAYER_HINTS: tuple[str, ...] = (
    "mou",
    "cooperation",
    "workshop",
    "alliance",
    "ecosystem",
    "战略合作",
    "合作项目",
    "需求合作",
    "方案合作",
    "生态合作",
    "生态联盟",
    "愿景片",
    "粮库",
)

PLATFORM_LAYER_HINTS: tuple[str, ...] = (
    "platform",
    "core",
    "compute",
    "embody",
    "workbench",
    "untread",
    "compliance-cra",
    "fault-and-ao",
    "prj-0",
    "底座",
    "算力",
    "网关",
    "具身架构",
    "工作台",
    "调度平台",
    "应急与维护",
    "安全与合规",
    "知识库",
    "infra",
    "middleware",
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
    "agv",
    "igv",
    "aiv",
    "itv",
    "armg",
    "交付",
    "招标",
    "试运行",
    "现网运营",
    "港口",
    "码头",
    "空港",
    "机场",
    "货运",
    "牵引车",
    "无人驾驶",
    "七柜",
    "评估",
)

ACTION_ROLE_HINTS: tuple[str, ...] = (
    "被指派",
    "被协调",
    "需补充",
    "需要",
    "参与202",
    "参加202",
    "负责跟进",
    "已同步",
    "正在",
    "拟定",
    "拟邀",
    "出席",
    "收口负责人之一",
    "待确认",
    "待补充",
    "已确认",
    "已提交",
    "已回复",
    "确认 ",
    "并补充",
    "attending ",
    "focused on ",
    "attendee",
    "day 1",
    "day 2",
)

LOW_SIGNAL_EXACT_ROLES: frozenset[str] = frozenset(
    {
        "host",
        "guest",
        "attendee",
        "participant",
        "member",
        "speaker",
        "recipient",
        "sender",
        "organizer",
        "reviewer",
    }
)

DIRTY_PROJECT_NAMES: frozenset[str] = frozenset(
    {
        "404",
        "500",
        "403",
        "400",
        "200",
        "test",
        "demo",
        "tmp",
        "temp",
        "unknown",
        "none",
        "null",
        "undefined",
        "misc",
        "default",
    }
)

EXTERNAL_SUMMARY_CUES: tuple[str, ...] = (
    "tüv",
    "tuv",
    "安永",
    "客户侧",
    "客户方",
    "外部顾问",
    "客户对接",
    "外部联系人",
    "客户项目",
    "港务局",
    "港务集团",
    "gmbh",
    "kgaa",
    "hutchison",
    "和记",
    "和黄",
    "eurogate",
    "chi cargo",
    "kaleris",
)

PROJECT_LINK_REL_PRIORITY: dict[str, int] = {
    "owns_project": 4,
    "owns_workstream": 4,
    "brief_key_person": 3,
    "role_in": 2,
    "participates_in": 1,
    "collaborates_on": 1,
}

PROJECT_REL_PRIORITY: dict[str, int] = {
    "blocks": 7,
    "constrains": 6,
    "conflicts_with": 5,
    "competes_with": 5,
    "shares_resource_with": 5,
    "depends_on": 4,
    "belongs_to": 4,
    "owns_workstream": 4,
    "owns_project": 4,
    "evolves_from": 4,
    "feeds_into": 4,
    "affects": 3,
    "delivers": 3,
    "mitigates": 2,
    "mirrors": 2,
    "partner_of": 1,
    "interacts_with": 1,
}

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


def person_lookup_keys(raw: str, *, for_merge: bool = False) -> list[str]:
    trimmed = (raw or "").strip()
    if not trimmed:
        return []
    keys: list[str] = []

    def is_safe_merge_key(k: str) -> bool:
        if not for_merge:
            return len(k) >= 2
        if "@" in k:
            return True
        cjk_cnt = sum(1 for ch in k if _is_cjk(ch))
        if cjk_cnt >= 2:
            return True
        # Require multi-token ASCII name (e.g. "joseph collins", "alexander mueller") so shared
        # single Western first names ("joseph", "alex", "dan") never merge distinct people.
        ascii_words = [w for w in re.split(r"[\s,，._-]+", k) if w]
        return len(ascii_words) >= 2 and sum(len(w) for w in ascii_words) >= 5

    def push(k: str) -> None:
        if len(k) >= 2 and is_safe_merge_key(k) and k not in keys:
            keys.append(k)

    low = trimmed.lower()
    push(low)
    if not for_merge:
        compact = "".join(ch for ch in low if ch.isalnum() or _is_cjk(ch))
        push(compact)
    elif sum(1 for ch in low if _is_cjk(ch)) >= 2:
        cjk_only = "".join(ch for ch in low if _is_cjk(ch))
        push(cjk_only)
    tokens = [t for t in re.split(r"[\s,，.]+", low) if t]
    if len(tokens) == 2:
        push(f"{tokens[1]} {tokens[0]}")
        if not for_merge:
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
    if any(h in low for h in MERCHANT_OR_SERVICE_HINTS):
        return True
    if re.fullmatch(r"用户\d+", s):
        return True
    if s.endswith(("部", "组", "项目", "团队", "中心", "群", "通知", "公司")):
        return True
    return False


def is_merchant_or_service_contact(name: str, sample_text: str = "") -> bool:
    """Returns True for shops, bakeries, promo bots, customer-service accounts, and non-human DMs."""
    s = (name or "").strip()
    if not s or len(s) > 48:
        return True
    low = s.lower()
    if any(h in low for h in MERCHANT_OR_SERVICE_HINTS):
        return True
    if any(h in low for h in NON_PERSON_HINTS):
        return True
    if "/" in s and any(k in low for k in ("咨询", "客服", "店", "售", "预约")):
        return True
    if re.search(r"[（(][^）)]*店[）)]", s):
        return True
    if sample_text:
        st_low = sample_text.lower()
        # Promotional mini-program / points-mall / mass-broadcast DMs without real human conversation
        if any(
            k in st_low
            for k in (
                "积分商城",
                "好运市集",
                "立即兑换",
                "满五唯一",
                "笋盘",
                "海马体照相馆",
                "视频号直播",
                "限时优惠",
                "畅拍专场",
                "心理学硕士",
                "在职硕士",
                "学信网可查",
                "放生法会",
                "阿弥陀佛",
                "师兄冬至吉祥",
            )
        ):
            return True
        if "[小程序]" in st_low and any(k in st_low for k in ("联名", "上新", "下单", "领券", "优惠", "商城", "周边", "限时")):
            return True
    return False


def is_hr_person(role: str, org: str = "") -> bool:
    return bool(HR_PERSON_RE.search(f"{role or ''} {org or ''}"))


def is_hr_allowed_project(proj_eid: str | None, proj_name: str) -> bool:
    hay = f"{proj_eid or ''} {proj_name or ''}".lower()
    if any(h in hay for h in HR_FORBIDDEN_PROJECT_HINTS):
        return False
    return any(h in hay for h in HR_ALLOWED_PROJECT_HINTS)


def is_weak_project_link(rel_row: dict[str, Any], artifact_meta: dict[str, dict[str, Any]]) -> bool:
    """Excludes cc/recipient/抄送 observed weak edges and daily-report participates_in noise."""
    conf = (rel_row.get("confidence") or "observed").strip().lower()
    if conf == "curated":
        return False
    rel = (rel_row.get("rel") or "").strip().lower()
    meta = rel_row.get("meta") or {}
    meta_role = str(meta.get("role") or "").strip().lower()
    ev_quote = (rel_row.get("evidence_quote") or "").strip()
    if meta_role in WEAK_PROJECT_LINK_ROLES or "抄送" in meta_role:
        return True
    if WEAK_PROJECT_QUOTE_RE.match(ev_quote):
        return True
    if rel in {"participates_in", "collaborates_on"} and conf == "observed":
        ev_id = rel_row.get("evidence_artifact")
        ev_title = artifact_meta.get(ev_id, {}).get("title", "") if ev_id else ""
        if is_daily_report_evidence(ev_quote, ev_title):
            return True
    return False


def _strip_negated_clauses(text: str) -> str:
    return NEGATED_CLAUSE_RE.sub("", text or "")


def _term_matches_text(text_low: str, term: str) -> bool:
    t = (term or "").strip().lower()
    if not t:
        return False
    if t.isascii():
        if len(t) < 3 or t in GENERIC_STOP_ALIASES:
            return False
        return bool(re.search(rf"(?<![a-z0-9]){re.escape(t)}(?![a-z0-9])", text_low))
    return len(t) >= 2 and t in text_low


def is_daily_report_evidence(quote: str, title: str = "") -> bool:
    hay = f"{quote or ''} {title or ''}".lower()
    return any(h in hay for h in DAILY_REPORT_HINTS)


def is_low_signal_summary(summary: str | None) -> bool:
    s = (summary or "").strip()
    if is_generic_summary(s):
        return True
    if s.startswith(("参与202", "参加202")):
        return True
    return False


def is_action_sentence_role(text: str | None) -> bool:
    """Rejects meeting action-item sentences (e.g. '被指派...', '需补充...', long prose) as job titles."""
    s = (text or "").strip()
    if not s:
        return True
    low = s.lower()
    if low in LOW_SIGNAL_EXACT_ROLES:
        return True
    if any(cue in low for cue in ACTION_ROLE_HINTS):
        return True
    if len(s) > 22 and any(p in s for p in ("，", ",", "。", "；", ";", "、")):
        return True
    if len(s) > 34:
        return True
    return False


def extract_clean_role_from_summary(summary: str | None) -> str:
    """Extracts a concise identity/title from the lead clause of a profile summary while rejecting action sentences."""
    s = (summary or "").strip()
    if not s or is_low_signal_summary(s):
        return ""
    # Reject summaries that begin with action/event/decision verbs outright.
    if any(s.lower().startswith(p) for p in ("被指派", "需补充", "需要", "参与202", "参加202", "负责跟进", "确认", "已同步", "正在", "拟定", "面向")):
        return ""
    # Split off trailing prose clauses (Chinese comma/period/semicolon or English ' attending ' / ' focused on ').
    lead = re.split(r"[，。；;]|(?:\s+(?:attending|focused on|responsible for)\b)", s, maxsplit=1, flags=re.IGNORECASE)[0].strip()
    lead = re.sub(r"^(?:西井目前的|公司目前的|目前的)\s*", "", lead).strip()
    if not lead or is_action_sentence_role(lead):
        return ""
    return lead[:32]


def is_dirty_project_name(name: str | None) -> bool:
    """Filters HTTP status codes, bare digits, and meaningless short placeholder project names."""
    s = (name or "").strip()
    if not s:
        return True
    low = s.lower()
    if low in DIRTY_PROJECT_NAMES:
        return True
    if re.fullmatch(r"\d{1,4}", s):
        return True
    if len(s) <= 2 and not any(_is_cjk(c) for c in s):
        return True
    return False


def normalize_project_key(name: str) -> str:
    """Whitespace-stripped case-folded key to dedupe project names differing only by spaces."""
    return re.sub(r"[\s·\-_/()（）]+", "", (name or "").strip().lower())


def extract_email_domains(texts: list[str]) -> set[str]:
    domains: set[str] = set()
    for t in texts:
        for m in EMAIL_DOMAIN_RE.finditer(t or ""):
            dom = m.group(1).strip().lower()
            if dom and dom not in PUBLIC_EMAIL_DOMAINS:
                domains.add(dom)
    return domains


def classify_project_layer(
    entity_id: str,
    name: str,
    summary: str,
    stage: str,
    explicit_layer: str | None = None,
) -> str:
    """Classifies a project into strategy | platform | delivery | ecosystem.

    Uses entity ID and display name as primary truth so incidental mentions of
    compliance/safety/partners in a site's oneLiner never misplace delivery sites.
    """
    if explicit_layer in {"strategy", "platform", "delivery", "ecosystem"}:
        return explicit_layer
    primary = f"{entity_id} {name}".lower()
    # 1. Strategic master plans / annual planning (exclude MOU & promo vision films).
    if any(k in primary for k in STRATEGY_LAYER_HINTS) and not any(
        ex in primary for ex in STRATEGY_EXCLUDE_HINTS
    ):
        return "strategy"
    # 2. Ecosystem partnerships / MOUs / workshops / exploratory alliances.
    if any(k in primary for k in ECOSYSTEM_LAYER_HINTS) and not any(
        d in primary for d in ("agv", "igv", "aiv", "交付", "招标", "试运行", "现网运营", "牵引车")
    ):
        return "ecosystem"
    # 3. Cross-site reusable platforms & internal tools (exclude customer delivery sites).
    if any(k in primary for k in PLATFORM_LAYER_HINTS) and not any(
        d in primary for d in DELIVERY_LAYER_HINTS
    ):
        return "platform"
    # 4. Delivery sites (all ports, airports, customer deployments & tenders).
    if any(k in primary for k in DELIVERY_LAYER_HINTS):
        return "delivery"
    # 5. Secondary check only when ID+name gave zero signal (e.g. opaque numeric/hash IDs).
    secondary = f"{stage}".lower()
    if any(k in secondary for k in ("预算", "母本评审", "战略评审")):
        return "strategy"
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
    max_project_edges: int = DEFAULT_MAX_PROJECT_EDGES,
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

    # Deduplicate by unordered pair so each project pair carries at most ONE primary edge
    # (curated > blocks/constrains/shares_resource_with > depends_on/belongs_to/evolves_from/feeds_into > weak synergy).
    def edge_rank_key(e: dict[str, Any]) -> tuple[int, int, float, str, str]:
        return (
            CONFIDENCE_RANK.get(e["confidence"], 0),
            PROJECT_REL_PRIORITY.get(e["rel"], 0),
            float(e["weight"]),
            e["src"],
            e["dst"],
        )

    best_by_pair: dict[tuple[str, str], dict[str, Any]] = {}
    for e in edge_map.values():
        pair = (min(e["src"], e["dst"]), max(e["src"], e["dst"]))
        prev = best_by_pair.get(pair)
        if prev is None or edge_rank_key(e) > edge_rank_key(prev):
            best_by_pair[pair] = e

    # Select crisp, zero-hairball backbone up to `max_project_edges` (default 26):
    # 1. Always preserve all curated edges.
    # 2. Pass 1 (zero-island coverage): connect every isolated project using its single strongest edge.
    # 3. Pass 2 (high-signal hard edges): fill up to cap with non-weak edges (rel priority >= 4),
    #    capping per-node non-curated degree so hubs don't explode into starbursts.
    curated_selected: list[dict[str, Any]] = []
    remaining_candidates: list[dict[str, Any]] = []
    for e in best_by_pair.values():
        if e["confidence"] == "curated":
            curated_selected.append(e)
        else:
            remaining_candidates.append(e)

    selected_pairs: set[tuple[str, str]] = {
        (min(e["src"], e["dst"]), max(e["src"], e["dst"])) for e in curated_selected
    }
    selected: list[dict[str, Any]] = list(curated_selected)
    deg: Counter[str] = Counter()
    inferred_deg: Counter[str] = Counter()
    for e in curated_selected:
        deg[e["src"]] += 1
        deg[e["dst"]] += 1

    edge_cap = max(len(curated_selected), int(max_project_edges))

    # Pass 1: give every currently isolated project its single best evidence-backed edge.
    isolated_nodes = [n["id"] for n in nodes if deg[n["id"]] == 0]
    for pid in isolated_nodes:
        if deg[pid] > 0:
            continue
        touching = [
            e
            for e in remaining_candidates
            if (min(e["src"], e["dst"]), max(e["src"], e["dst"])) not in selected_pairs
            and (e["src"] == pid or e["dst"] == pid)
        ]
        if not touching:
            continue
        touching.sort(
            key=lambda e: (
                1 if PROJECT_REL_PRIORITY.get(e["rel"], 0) >= 4 else 0,
                1 if e["rel"] != "interacts_with" else 0,
                PROJECT_REL_PRIORITY.get(e["rel"], 0),
                CONFIDENCE_RANK.get(e["confidence"], 0),
                e["weight"],
                -deg[e["dst"] if e["src"] == pid else e["src"]],
            ),
            reverse=True,
        )
        best = touching[0]
        pair = (min(best["src"], best["dst"]), max(best["src"], best["dst"]))
        selected_pairs.add(pair)
        selected.append(best)
        deg[best["src"]] += 1
        deg[best["dst"]] += 1
        inferred_deg[best["src"]] += 1
        inferred_deg[best["dst"]] += 1

    # Pass 2: fill remaining budget up to `edge_cap` with highest-priority hard relations only.
    remaining_candidates.sort(
        key=lambda e: (
            PROJECT_REL_PRIORITY.get(e["rel"], 0),
            CONFIDENCE_RANK.get(e["confidence"], 0),
            e["weight"],
            -(deg[e["src"]] + deg[e["dst"]]),
        ),
        reverse=True,
    )
    for e in remaining_candidates:
        if len(selected) >= edge_cap:
            break
        pair = (min(e["src"], e["dst"]), max(e["src"], e["dst"]))
        if pair in selected_pairs:
            continue
        prio = PROJECT_REL_PRIORITY.get(e["rel"], 0)
        # Drop weak inferred synergy / interacts_with / low-weight affects outside Pass 1.
        if prio < 4:
            continue
        if inferred_deg[e["src"]] >= 2 or inferred_deg[e["dst"]] >= 2:
            continue
        selected_pairs.add(pair)
        selected.append(e)
        deg[e["src"]] += 1
        deg[e["dst"]] += 1
        inferred_deg[e["src"]] += 1
        inferred_deg[e["dst"]] += 1

    edges = sorted(
        selected,
        key=lambda e: (
            -CONFIDENCE_RANK.get(e["confidence"], 0),
            -PROJECT_REL_PRIORITY.get(e["rel"], 0),
            -e["weight"],
            e["src"],
            e["dst"],
        ),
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
    max_people: int = DEFAULT_MAX_PEOPLE,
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
        eid: {**ent, "aliases": list(ent["aliases"])}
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
            0 if not is_low_signal_summary(person_entities[pid]["summary"]) else 1,
            0 if extract_email_domains([person_entities[pid]["name"], *person_entities[pid]["aliases"]]) else 1,
            -person_raw_degree[pid],
            -len(person_entities[pid]["name"]),
            pid,
        ),
    )
    key_to_canon: dict[str, str] = {}
    dedupe_map: dict[str, str] = {}
    for pid in ordered_people:
        ent = person_entities[pid]
        all_keys: list[str] = []
        for nm in [ent["name"], *ent["aliases"]]:
            all_keys.extend(person_lookup_keys(nm, for_merge=True))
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
        if canon != pid:
            # Fold aliases and non-generic summary from merged duplicate into canonical person.
            canon_ent = person_entities[canon]
            existing_aliases = set(canon_ent["aliases"]) | {canon_ent["name"]}
            for a in [ent["name"], *ent["aliases"]]:
                if a and a not in existing_aliases:
                    canon_ent["aliases"].append(a)
                    existing_aliases.add(a)
            if is_low_signal_summary(canon_ent["summary"]) and not is_low_signal_summary(ent["summary"]):
                canon_ent["summary"] = ent["summary"]
            person_raw_degree[canon] += person_raw_degree[pid]
        for k in all_keys:
            key_to_canon.setdefault(k, canon)

    def resolve_person(raw_id: str) -> str:
        eid = follow_merge(merges, raw_id)
        return dedupe_map.get(eid, eid)

    # Aggregate orgs, scored projects (ranked by tier/rel/weight/recency, NEVER alphabetical!),
    # roles, evidence artifacts, and recent activity per canonical person.
    person_orgs: dict[str, list[tuple[float, str]]] = defaultdict(list)
    person_weak_internal_orgs: set[str] = set()
    # pid -> norm_proj_key -> dict(name, tier_prio, is_strategy, rel_prio, weight, art_count, last_seen)
    person_project_links: dict[str, dict[str, dict[str, Any]]] = defaultdict(dict)
    person_roles: dict[str, list[tuple[int, str]]] = defaultdict(list)
    person_evidence: dict[str, str] = {}
    person_recent: Counter[str] = Counter()
    person_semantic_deg: Counter[str] = Counter()
    person_curated_endpoints: set[str] = set()
    person_has_life_edge: set[str] = set()
    person_has_external_edge: set[str] = set()

    def record_person_project(
        pid: str,
        proj_name: str,
        *,
        proj_eid: str | None = None,
        entity_kind: str = "project",
        rel: str = "participates_in",
        weight: float = 0.7,
        last_seen: str = "",
    ) -> None:
        clean_name = (proj_name or "").strip()
        if is_dirty_project_name(clean_name):
            return
        norm_key = normalize_project_key(clean_name)
        if not norm_key:
            return
        pnode = project_nodes_map.get(proj_eid) if proj_eid else None
        if pnode is not None:
            clean_name = pnode["name"]
            norm_key = normalize_project_key(clean_name)
            tier_prio = 3 if pnode["tier"] == "P0" else 2
            is_strategy = 1 if pnode["layer"] == "strategy" else 0
            art_cnt = int(pnode["artifactCount"])
        else:
            tier_prio = 1 if entity_kind in {"project", "program"} else 0
            is_strategy = 0
            art_cnt = int(snap["artifact_count_by_entity"].get(proj_eid or "", 0))
        rel_prio = PROJECT_LINK_REL_PRIORITY.get(rel, 1)
        cand = {
            "eid": proj_eid or "",
            "name": clean_name,
            "tier_prio": tier_prio,
            "is_strategy": is_strategy,
            "rel_prio": rel_prio,
            "weight": float(weight),
            "art_count": art_cnt,
            "last_seen": last_seen or "",
        }
        prev = person_project_links[pid].get(norm_key)
        if prev is None:
            person_project_links[pid][norm_key] = cand
        else:
            # Keep highest-priority tier/rel/weight/recency; prefer P0/P1 canonical display name.
            if cand["tier_prio"] > prev["tier_prio"]:
                prev["name"] = cand["name"]
                if cand["eid"]:
                    prev["eid"] = cand["eid"]
            elif not prev.get("eid") and cand["eid"]:
                prev["eid"] = cand["eid"]
            prev["tier_prio"] = max(prev["tier_prio"], cand["tier_prio"])
            prev["is_strategy"] = max(prev["is_strategy"], cand["is_strategy"])
            prev["rel_prio"] = max(prev["rel_prio"], cand["rel_prio"])
            prev["weight"] = max(prev["weight"], cand["weight"])
            prev["art_count"] = max(prev["art_count"], cand["art_count"])
            if cand["last_seen"] > prev["last_seen"]:
                prev["last_seen"] = cand["last_seen"]

    def ranked_person_projects(pid: str, *, is_executive: bool = False, limit: int = 6) -> list[str]:
        items = list(person_project_links[pid].values())
        items.sort(
            key=lambda it: (
                it["tier_prio"],
                it["is_strategy"] if is_executive else 0,
                it["rel_prio"],
                it["weight"],
                it["last_seen"],
                it["art_count"],
            ),
            reverse=True,
        )
        return [it["name"] for it in items[:limit]]

    # Collect keyPeople mentions from project briefs as strong salience & role signals.
    name_to_pid: dict[str, str] = {}
    for pid in set(dedupe_map.values()):
        ent = person_entities[pid]
        for nm in [ent["name"], *ent["aliases"]]:
            for k in person_lookup_keys(nm):
                name_to_pid.setdefault(k, pid)

    person_brief_hits: Counter[str] = Counter()
    person_role_in_hits: Counter[str] = Counter()
    person_non_daily_interacts: Counter[str] = Counter()
    person_pack_projects: dict[str, set[str]] = defaultdict(set)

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
                record_person_project(
                    pid,
                    proj_name,
                    proj_eid=proj_eid,
                    rel="brief_key_person",
                    weight=1.0,
                    last_seen="9999-12-31",
                )
                person_recent[pid] += 2
                person_brief_hits[pid] += 1
                if kp_role and not is_action_sentence_role(kp_role):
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
            pk = str(r["meta"].get("pack_key") or "").strip()
            pk_m = PACK_KEY_ENTITY_RE.match(pk)
            if pk_m:
                pk_eid = follow_merge(merges, pk_m.group(1))
                if pk_eid in entities and entities[pk_eid]["kind"] in {"project", "program", "workstream"}:
                    person_pack_projects[src].add(pk_eid)
            target = entities.get(dst)
            if not target:
                continue
            if target["kind"] == "org":
                if rel in {"belongs_to", "role_in"}:
                    person_orgs[src].append((r["weight"], target["name"]))
                elif rel == "participates_in":
                    # Weak org participation (e.g. external consultant participating in owner company).
                    person_weak_internal_orgs.add(src)
                elif rel == "interacts_with" and (
                    any(h in target["name"].lower() for h in EXTERNAL_HINTS)
                    or bool(EXTERNAL_ASCII_RE.search(target["name"]))
                ):
                    person_orgs[src].append((r["weight"] * 0.5, target["name"]))
            elif rel in {"owns_project", "owns_workstream", "role_in", "participates_in", "collaborates_on"}:
                if is_weak_project_link(r, artifact_meta):
                    continue
                if dst in proj_ids:
                    record_person_project(
                        src,
                        project_nodes_map[dst]["name"],
                        proj_eid=dst,
                        entity_kind=target["kind"],
                        rel=rel,
                        weight=r["weight"],
                        last_seen=r.get("last_seen") or "",
                    )
                    person_recent[src] += 2
                elif target["kind"] in {"project", "program", "workstream"}:
                    record_person_project(
                        src,
                        target["name"],
                        proj_eid=dst,
                        entity_kind=target["kind"],
                        rel=rel,
                        weight=r["weight"],
                        last_seen=r.get("last_seen") or "",
                    )
                    person_recent[src] += 1
                role_txt = str(r["meta"].get("role") or "").strip()
                if (
                    role_txt
                    and role_txt not in {"sender", "recipient", "cc", "chat_speaker", "doc_owner", "doc_editor"}
                    and not is_action_sentence_role(role_txt)
                ):
                    prio = 3 if rel == "role_in" else 1
                    person_roles[src].append((prio, role_txt))
                if rel == "role_in":
                    person_role_in_hits[src] += 1
                if r["evidence_artifact"] and src not in person_evidence:
                    person_evidence[src] = r["evidence_artifact"]
            elif rel in {"client_of", "partner_of"}:
                person_has_external_edge.add(src)

    # Track semantic, curated, and non-daily-report interaction stats.
    for e in raw_person_edges:
        src, dst, rel = e["src"], e["dst"], e["rel"]
        if e["confidence"] == "curated":
            person_curated_endpoints.add(src)
            person_curated_endpoints.add(dst)
        if rel in PERSON_SEMANTIC_RELS:
            person_semantic_deg[src] += 1
            person_semantic_deg[dst] += 1
        elif rel == "interacts_with":
            ev_id = e.get("evidence_artifact")
            ev_title = artifact_meta.get(ev_id, {}).get("title", "") if ev_id else ""
            if not is_daily_report_evidence(e.get("evidence_quote") or "", ev_title):
                person_non_daily_interacts[src] += 1
                person_non_daily_interacts[dst] += 1
        if rel == "family_of" or bool(e["meta"].get("private")) or str(e["meta"].get("visibility") or "").lower() == "private_self":
            if src != "ent:person:owner":
                person_has_life_edge.add(src)
            if dst != "ent:person:owner":
                person_has_life_edge.add(dst)
        if rel in {"client_contact_of", "partner_of"}:
            if dst != "ent:person:owner":
                person_has_external_edge.add(dst)

    # Dynamically extract owner's internal corporate email domains & org stems
    # (never hardcoding company names or email domains in source code).
    owner_ent = person_entities.get("ent:person:owner")
    owner_corp_domains: set[str] = (
        extract_email_domains([owner_ent["name"], *owner_ent["aliases"]]) if owner_ent else set()
    )
    owner_org_names = {org_name.lower() for _, org_name in person_orgs.get("ent:person:owner", [])}
    owner_org_stems: set[str] = set()
    for nm in owner_org_names:
        owner_org_stems.add(nm)
        for tok in re.split(r"[\s·/()（）._-]+", nm):
            tok = tok.strip()
            if (any(_is_cjk(c) for c in tok) and len(tok) >= 2) or (len(tok) >= 4):
                owner_org_stems.add(tok)
    for dom in owner_corp_domains:
        head = dom.split(".", 1)[0].split("-", 1)[0]
        if len(head) >= 4:
            owner_org_stems.add(head)

    def org_is_internal(org_name: str) -> bool:
        ol = (org_name or "").strip().lower()
        if not ol:
            return False
        if any(st in ol or ol in st for st in owner_org_stems if len(st) >= 2):
            return True
        if any(h in ol for h in ("研发", "产研", "研究院", "团队", "事业部", "技术中心", "pmo", "untread", "reewell")):
            return True
        return False

    def org_is_external(org_name: str) -> bool:
        ol = (org_name or "").strip().lower()
        if not ol or ol in {"个人生活圈", "生活圈"}:
            return False
        if org_is_internal(ol):
            return False
        if "." in ol and not ol.startswith(".") and ol not in PUBLIC_EMAIL_DOMAINS:
            return True
        return any(h in ol for h in EXTERNAL_HINTS) or bool(EXTERNAL_ASCII_RE.search(ol))

    def classify_person_identity(pid: str) -> tuple[bool, bool, str, str]:
        """Returns `(is_private, is_verified_external, primary_org, primary_email_domain)`."""
        ent = person_entities[pid]
        prof = curated_profiles.get(pid, {})
        is_priv = (
            is_private_domain(ent["domain"])
            or bool(prof.get("private"))
            or str(prof.get("visibility") or "").strip().lower() == "private_self"
            or str(prof.get("circle") or "").strip().lower() == "life"
            or pid in person_has_life_edge
        )
        explicit_circle = str(prof.get("circle") or "").strip().lower()
        curated_org = str(prof.get("org") or "").strip()
        all_orgs = [o for _, o in sorted(person_orgs[pid], key=lambda x: -x[0])]
        email_domains = extract_email_domains([ent["name"], ent["summary"], *ent["aliases"]])
        has_internal_email = bool(email_domains & owner_corp_domains)
        ext_domains = email_domains - owner_corp_domains
        has_internal_org = any(org_is_internal(o) for o in ([curated_org] if curated_org else []) + all_orgs)
        has_external_org = any(org_is_external(o) for o in ([curated_org] if curated_org else []) + all_orgs)
        summary_low = (ent["summary"] or "").lower()
        ext_summary = any(h in summary_low for h in EXTERNAL_SUMMARY_CUES) or bool(
            re.search(r"\bey\b", summary_low)
        )

        # Pick best display org.
        primary_org = curated_org
        if not primary_org:
            # Prefer a human-readable org name over a raw email domain when both exist.
            readable_orgs = [o for o in all_orgs if "." not in o]
            primary_org = readable_orgs[0] if readable_orgs else (all_orgs[0] if all_orgs else "")
        if not primary_org and ext_domains:
            primary_org = sorted(ext_domains)[0]
        if not primary_org and ext_summary:
            if "tüv" in summary_low or "tuv" in summary_low:
                primary_org = "TÜV"
            elif "安永" in summary_low or re.search(r"\bey\b", summary_low):
                primary_org = "EY (安永)"
        if not primary_org and is_priv:
            primary_org = "个人生活圈"

        primary_dom = sorted(ext_domains)[0] if ext_domains else ""
        if explicit_circle == "external":
            is_ext = True
        elif explicit_circle in {"executive", "internal", "life"} or is_priv or pid == "ent:person:owner":
            is_ext = False
        elif has_internal_email or (has_internal_org and not ext_domains):
            is_ext = False
        elif ext_domains or has_external_org or ext_summary:
            is_ext = True
        elif pid in person_weak_internal_orgs:
            is_ext = False
        else:
            is_ext = bool(pid in person_has_external_edge)
        return is_priv, is_ext, primary_org, primary_dom

    # Add top active human personal WeChat DM contacts as life-circle candidates (strictly excluding shops/bots/colleagues).
    life_dm_nodes: list[dict[str, Any]] = []
    dm_rows = conn.execute(
        """SELECT a.id, a.title, a.summary, a.mtime,
                  (SELECT substr(c.raw_text, 1, 600) FROM chunks c WHERE c.artifact_id=a.id ORDER BY c.ordinal LIMIT 1) AS snippet
           FROM artifacts a
           WHERE a.id LIKE 'plugin:wechat-local:wechat_dm:%'
             AND a.lifecycle = 'canonical'
           ORDER BY a.mtime DESC
           LIMIT 100"""
    ).fetchall()
    dm_by_contact: dict[str, dict[str, Any]] = {}
    for r in dm_rows:
        m = re.match(r"^\[([^\]]+)\]", r["title"] or "")
        if not m:
            continue
        contact = m.group(1).strip()
        sample_txt = f"{r['summary'] or ''} {r['snippet'] or ''}"
        if not contact or is_merchant_or_service_contact(contact, sample_txt):
            continue
        # Skip work colleagues whose WeChat nickname includes owner's company stem or matches a work person.
        cl = contact.lower()
        if any(st in cl for st in owner_org_stems if len(st) >= 2):
            continue
        # Allow 1-char CJK intimate nicknames (e.g. family pet names) while rejecting 1-char ASCII noise.
        if len(contact) == 1 and not _is_cjk(contact):
            continue
        if any(k in name_to_pid for k in person_lookup_keys(contact)):
            continue
        rec = dm_by_contact.setdefault(
            contact,
            {
                "contact": contact,
                "count": 0,
                "latest_art": r["id"],
                "latest_mtime": normalize_epoch_secs(r["mtime"]),
            },
        )
        rec["count"] += 1
    for dm in sorted(dm_by_contact.values(), key=lambda x: (-x["count"], -x["latest_mtime"]))[:3]:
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

    # Pre-classify every canonical person into executive | internal | external | life
    # so we can apply clean circle quotas and drop daily-report passersby.
    person_meta: dict[str, dict[str, Any]] = {}
    for pid in set(dedupe_map.values()):
        ent = person_entities[pid]
        prof = curated_profiles.get(pid, {})
        is_priv, is_ext, org, ext_dom = classify_person_identity(pid)
        curated_role = str(prof.get("role") or "").strip()
        summary = str(prof.get("summary") or ent["summary"] or "").strip()

        explicit_circle = str(prof.get("circle") or "").strip().lower()
        if explicit_circle in {"executive", "internal", "external", "life"}:
            circle = explicit_circle
        elif is_priv:
            circle = "life"
        elif is_ext:
            circle = "external"
        elif (
            pid == "ent:person:owner"
            or (
                (
                    bool(EXECUTIVE_ASCII_RE.search(f"{curated_role} {summary}"))
                    or any(h in f"{curated_role} {summary}" for h in EXECUTIVE_CJK_HINTS)
                )
                and not any(ex in f"{curated_role} {summary}".lower() for ex in EXECUTIVE_EXCLUDE_HINTS)
            )
        ):
            circle = "executive"
        else:
            circle = "internal"
        if circle == "life":
            is_priv = True

        top_projects = ranked_person_projects(pid, is_executive=(circle == "executive"), limit=6)
        clean_roles = sorted(
            ((prio, rtxt) for prio, rtxt in person_roles[pid] if not is_action_sentence_role(rtxt)),
            key=lambda x: -x[0],
        )
        # Format gate on role: reject action-item sentences ('被指派...', '需补充...', >22 chars with punctuation)
        # while cleanly extracting concise titles from lead clauses (e.g. 'EUROGATE 核心项目对接人（Alex）').
        summary_role = extract_clean_role_from_summary(summary)
        if curated_role:
            role = curated_role
        elif summary_role:
            role = summary_role
        elif clean_roles:
            role = clean_roles[0][1][:32]
        elif is_priv:
            role = "生活圈联系人"
        elif is_ext:
            role = f"{org} 外部对接人" if org else "外部客户/顾问"
        elif top_projects:
            short_proj = top_projects[0].split("（")[0].split("(")[0].strip()[:16]
            role = f"核心协作者（{short_proj}）"
        else:
            role = "核心协作者"

        # Enforce HR-line project boundary: HR roles may only carry org/HC/recruiting/2027 planning projects,
        # never CRA / ReeWell / technical delivery sites.
        if is_hr_person(role, org):
            person_project_links[pid] = {
                k: v
                for k, v in person_project_links[pid].items()
                if is_hr_allowed_project(v.get("eid"), v["name"])
            }
            top_projects = ranked_person_projects(pid, is_executive=(circle == "executive"), limit=6)

        is_curated = pid in curated_profiles or pid in person_curated_endpoints
        has_real_role = bool(curated_role) or bool(summary_role) or bool(clean_roles)
        p0_proj_cnt = sum(1 for it in person_project_links[pid].values() if it["tier_prio"] >= 3)
        # Salience prioritizes curated, semantic edges, brief keyPeople, non-daily-report interactions,
        # and P0/P1 project participation (deprioritizing raw daily-report spam).
        salience = (
            (1000 if pid == "ent:person:owner" else 0)
            + (400 if is_curated else 0)
            + person_semantic_deg[pid] * 50
            + person_brief_hits[pid] * 35
            + person_non_daily_interacts[pid] * 25
            + person_role_in_hits[pid] * 18
            + p0_proj_cnt * 18
            + len(top_projects) * 10
            + (20 if has_real_role else 0)
            + min(person_recent[pid], 20) * 2
        )
        person_meta[pid] = {
            "pid": pid,
            "circle": circle,
            "is_priv": is_priv,
            "is_ext": is_ext,
            "is_curated": is_curated,
            "has_real_role": has_real_role,
            "role": role,
            "org": org,
            "ext_dom": ext_dom,
            "projects": top_projects,
            "stance": str(prof.get("stance") or "").strip(),
            "salience": salience,
            "name": str(prof.get("name") or ent["name"]),
        }

    # Grounded project backfill for verified (curated) core people:
    # Strictly requires real entities existing in `entities` table; never invents projects.
    # 1) Build distinctive match terms for P0/P1 projects in `project_nodes_map` (existing in `entities`).
    p01_match_terms: list[tuple[str, int, list[str]]] = []
    for proj_eid, pnode in project_nodes_map.items():
        if proj_eid not in entities:
            continue
        ent_p = entities[proj_eid]
        terms: list[str] = []
        raw_t = [pnode["name"], ent_p["name"], *ent_p["aliases"]]
        # Add distinctive product lead token (e.g. 'ReeWell' for `ent:proj:reewell-v2`) when unique to slug.
        lead_tok = re.split(r"[\s（(·/&]+", pnode["name"].strip())[0]
        if lead_tok and len(lead_tok) >= 4 and lead_tok.isascii():
            raw_t.append(lead_tok)
        # Exclude owner corporate org stems (e.g. company name) from standalone project match terms
        # so an employee summary like "<Company> 首席工程师" never false-matches an unrelated "<Company> IPO ..." workstream.
        seen_t: set[str] = set()
        for t in raw_t:
            c = t.strip()
            cl = c.lower()
            if not c or cl in seen_t or cl in GENERIC_STOP_ALIASES or cl in owner_org_stems:
                continue
            if c.isascii() and len(c) < 3:
                continue
            if not c.isascii() and len(c) < 3:
                continue
            seen_t.add(cl)
            terms.append(c)
        p01_match_terms.append((proj_eid, 3 if pnode["tier"] == "P0" else 2, terms))
    p01_match_terms.sort(key=lambda x: (-x[1], x[0]))

    # 2) Build secondary match catalog over non-P0/P1 real project/program/workstream entities in `entities`.
    secondary_proj_catalog: list[tuple[str, str, str, list[str]]] = []
    kind_rank = {"project": 3, "program": 2, "workstream": 1}
    for ent_id, ent_obj in entities.items():
        if ent_id in project_nodes_map:
            continue
        if ent_obj["kind"] not in kind_rank or is_private_domain(ent_obj["domain"]):
            continue
        ename = (ent_obj["name"] or "").strip()
        if is_dirty_project_name(ename):
            continue
        terms = []
        seen_t = set()
        # Use entity name, short lead stem (e.g. "香港菜鸟" from "香港菜鸟 E-Hub 项目"), aliases, and clean slug.
        cands = [ename, *ent_obj["aliases"]]
        m_lead = re.match(r"^([\u4e00-\u9fff]{3,8})(?:\s|[A-Za-z]|项目|工作流)", ename)
        if m_lead:
            lead_cjk = m_lead.group(1)
            if lead_cjk.lower() not in owner_org_stems and not any(
                st in lead_cjk.lower() for st in owner_org_stems if len(st) >= 2
            ):
                cands.append(lead_cjk)
        slug = ent_id.rsplit(":", 1)[-1]
        if len(slug) >= 4 and slug.isascii() and slug.lower() not in GENERIC_STOP_ALIASES:
            cands.append(slug)
        for t in cands:
            c = t.strip()
            cl = c.lower()
            if not c or cl in seen_t or cl in GENERIC_STOP_ALIASES or cl in owner_org_stems:
                continue
            if c.isascii() and len(c) < 4:
                continue
            if not c.isascii() and len(c) < 3:
                continue
            seen_t.add(cl)
            terms.append(c)
        if terms:
            secondary_proj_catalog.append((ent_id, ent_obj["kind"], ename, terms))
    secondary_proj_catalog.sort(
        key=lambda x: (-kind_rank.get(x[1], 0), -snap["artifact_count_by_entity"].get(x[0], 0), len(x[2]), x[0])
    )

    # Index curated relation notes & verified peers per person.
    curated_notes_by_person: dict[str, list[str]] = defaultdict(list)
    verified_peers_by_person: dict[str, list[tuple[int, float, str]]] = defaultdict(list)
    for e in raw_person_edges:
        s_id, d_id = e["src"], e["dst"]
        note_txt = str((e.get("meta") or {}).get("note") or "").strip()
        ev_id = e.get("evidence_artifact")
        ev_title = artifact_meta.get(ev_id, {}).get("title", "") if ev_id else ""
        if e["confidence"] == "curated" and note_txt:
            curated_notes_by_person[s_id].append(note_txt)
            curated_notes_by_person[d_id].append(note_txt)
        if e["confidence"] == "curated" or (
            e["rel"] != "interacts_with"
            or not is_daily_report_evidence(e.get("evidence_quote") or "", ev_title)
        ):
            prio = 2 if e["confidence"] == "curated" else 1
            verified_peers_by_person[s_id].append((prio, float(e.get("weight") or 1.0), d_id))
            verified_peers_by_person[d_id].append((prio, float(e.get("weight") or 1.0), s_id))

    for pid, meta_p in person_meta.items():
        if not meta_p["is_curated"] or meta_p["circle"] == "life":
            continue
        hr_flag = is_hr_person(meta_p["role"], meta_p["org"])
        prof = curated_profiles.get(pid, {})
        ent = person_entities[pid]
        raw_texts = [
            str(prof.get("summary") or ""),
            str(prof.get("stance") or ""),
            str(ent.get("summary") or ""),
            *curated_notes_by_person.get(pid, []),
        ]
        pos_text = " ".join(_strip_negated_clauses(t) for t in raw_texts if t)
        pos_low = pos_text.lower()
        pos_compact = re.sub(r"\s+", "", pos_low)

        has_p01 = any(it["tier_prio"] >= 2 for it in person_project_links[pid].values())
        added = 0

        # Pass 1: Backfill explicit P0/P1 project entity mentions when person has no P0/P1 projects yet
        # (e.g. 李思慧 missing ReeWell 2.0, 张仲胤 missing CRA, 金李哲 missing 北京机场).
        if not has_p01 and pos_low:
            for proj_eid, _tp, terms in p01_match_terms:
                if added >= 2:
                    break
                pname = project_nodes_map[proj_eid]["name"]
                if hr_flag and not is_hr_allowed_project(proj_eid, pname):
                    continue
                if any(_term_matches_text(pos_low, t) or (not t.isascii() and t.lower() in pos_compact) for t in terms):
                    record_person_project(
                        pid,
                        pname,
                        proj_eid=proj_eid,
                        entity_kind=entities[proj_eid]["kind"],
                        rel="role_in",
                        weight=0.85,
                    )
                    added += 1

        # Pass 2: If curated person STILL has 0 projects, match real DB project/program/workstream entities
        # from summary, pack_key evidence, or verified collaborators (max 1-2, strictly grounded in `entities`).
        if not person_project_links[pid]:
            # 2a. Explicit mention of real DB project/program/workstream entities in summary/stance/notes.
            if pos_low:
                for ent_id, ekind, ename, terms in secondary_proj_catalog:
                    if added >= 2:
                        break
                    if hr_flag and not is_hr_allowed_project(ent_id, ename):
                        continue
                    matched = any(
                        _term_matches_text(pos_low, t)
                        or (not t.isascii() and len(re.sub(r"\s+", "", t)) >= 3 and re.sub(r"\s+", "", t).lower() in pos_compact)
                        for t in terms
                    )
                    if not matched and not hr_flag:
                        # Match normalized CJK/ASCII phrase like "AI基建" against "Goal 4 · 完善公司内部 AI 基建".
                        ename_compact = re.sub(r"\s+", "", ename.lower())
                        for tok in re.findall(r"[a-z]{2,}[\u4e00-\u9fff]{2,}", pos_compact):
                            if len(tok) >= 4 and tok in ename_compact:
                                matched = True
                                break
                    if matched:
                        record_person_project(
                            pid,
                            ename,
                            proj_eid=ent_id,
                            entity_kind=ekind,
                            rel="role_in",
                            weight=0.75,
                        )
                        added += 1

            # 2b. Grounded `pack_key` entity from person's own DB relations (e.g. 赵艳霞 -> datai-reorg).
            if added < 2:
                for pk_eid in sorted(person_pack_projects.get(pid, set())):
                    if added >= 2:
                        break
                    ent_pk = entities.get(pk_eid)
                    if not ent_pk or is_dirty_project_name(ent_pk["name"]):
                        continue
                    if hr_flag and not is_hr_allowed_project(pk_eid, ent_pk["name"]):
                        continue
                    record_person_project(
                        pid,
                        ent_pk["name"],
                        proj_eid=pk_eid,
                        entity_kind=ent_pk["kind"],
                        rel="role_in",
                        weight=0.72,
                    )
                    added += 1

            # 2c. Verified collaborator inheritance for HR/planning roles when still empty (e.g. 吕笑雨 / 赵艳霞 -> kickoff-2027 / 数智研发中心招聘).
            if added < 2 and hr_flag:
                peers = sorted(verified_peers_by_person.get(pid, []), key=lambda x: (-x[0], -x[1], x[2]))
                # Also allow same-org HR peers (e.g. HRBP carrying 数智研发中心招聘).
                hr_peers = [
                    other_id
                    for other_id, other_m in person_meta.items()
                    if other_id != pid and other_m["is_curated"] and is_hr_person(other_m["role"], other_m["org"])
                ]
                ordered_peer_ids: list[str] = []
                for _, _, other_id in peers:
                    if other_id not in ordered_peer_ids:
                        ordered_peer_ids.append(other_id)
                for other_id in hr_peers:
                    if other_id not in ordered_peer_ids:
                        ordered_peer_ids.append(other_id)
                for other_id in ordered_peer_ids:
                    if added >= 2:
                        break
                    for plink in sorted(
                        person_project_links.get(other_id, {}).values(),
                        key=lambda it: (-it["tier_prio"], -it["weight"], it["name"]),
                    ):
                        if added >= 2:
                            break
                        peid = plink.get("eid") or ""
                        if not peid or peid not in entities:
                            continue
                        if not is_hr_allowed_project(peid, plink["name"]):
                            continue
                        norm_k = normalize_project_key(plink["name"])
                        if norm_k in person_project_links[pid]:
                            continue
                        record_person_project(
                            pid,
                            plink["name"],
                            proj_eid=peid,
                            entity_kind=entities[peid]["kind"],
                            rel="participates_in",
                            weight=0.7,
                        )
                        added += 1

        if added > 0:
            meta_p["projects"] = ranked_person_projects(
                pid, is_executive=(meta_p["circle"] == "executive"), limit=6
            )

    # Circle-quota selection (default target 20-24 high-value people):
    # - All curated executives + owner
    # - 4-6 verified external clients/consultants (diverse across external orgs)
    # - Curated life contacts or up to 2-3 verified human personal DM contacts
    # - Fill remaining slots (typically 10-12) with curated internal + top brief/lead internal collaborators
    target_cap = max(10, min(60, int(max_people)))
    picked_ids: list[str] = []
    picked_set: set[str] = set()

    def add_pick(pid: str) -> None:
        if pid not in picked_set and pid in person_meta:
            picked_ids.append(pid)
            picked_set.add(pid)

    # 1. Always include owner & all curated profiles / curated endpoints.
    if "ent:person:owner" in person_meta:
        add_pick("ent:person:owner")
    for pid in sorted(
        (p for p, m in person_meta.items() if m["is_curated"]),
        key=lambda p: (-person_meta[p]["salience"], person_meta[p]["name"]),
    ):
        add_pick(pid)

    # 2. Executives not yet picked (up to 5 total executives).
    exec_cands = sorted(
        (p for p, m in person_meta.items() if m["circle"] == "executive" and p not in picked_set),
        key=lambda p: (-person_meta[p]["salience"], person_meta[p]["name"]),
    )
    for pid in exec_cands:
        if sum(1 for p in picked_ids if person_meta[p]["circle"] == "executive") >= 5:
            break
        add_pick(pid)

    # 3. Verified external clients/consultants: reserve 5-6 slots with org diversity (max 2 per org first).
    # Prioritize external contacts tied to P0/P1 projects or carrying verified non-generic roles
    # (e.g., EUROGATE / EY / TÜV leads) over generic CC-only email threads.
    ext_target = min(6, max(5, target_cap // 3))
    ext_cands = sorted(
        (
            p
            for p, m in person_meta.items()
            if m["circle"] == "external"
            and p not in picked_set
            and not is_merchant_or_service_contact(m["name"])
            and (
                person_non_daily_interacts[p] > 0
                or person_role_in_hits[p] > 0
                or person_brief_hits[p] > 0
                or len(m["projects"]) > 0
                or person_raw_degree[p] >= 2
                or m["org"] in {"TÜV", "EY (安永)"}
            )
        ),
        key=lambda p: (
            -(1 if any(it["tier_prio"] >= 3 for it in person_project_links[p].values()) else 0),
            -(1 if len(person_meta[p]["projects"]) > 0 else 0),
            -(1 if person_meta[p]["has_real_role"] else 0),
            -person_meta[p]["salience"],
            -person_raw_degree[p],
            person_meta[p]["name"],
        ),
    )
    ext_org_counts: Counter[str] = Counter()
    for pid in ext_cands:
        if sum(1 for p in picked_ids if person_meta[p]["circle"] == "external") >= ext_target:
            break
        org_key = (person_meta[pid]["org"] or person_meta[pid]["ext_dom"] or pid).lower()
        if ext_org_counts[org_key] >= 2:
            continue
        add_pick(pid)
        ext_org_counts[org_key] += 1
    # Backfill external quota if org diversity left room.
    for pid in ext_cands:
        if sum(1 for p in picked_ids if person_meta[p]["circle"] == "external") >= ext_target:
            break
        add_pick(pid)

    # 4. Reserve room for verified human life contacts (up to 2 when no curated life entity exists).
    curated_life_cnt = sum(1 for p in picked_ids if person_meta[p]["circle"] == "life")
    life_dm_quota = min(len(life_dm_nodes), 2) if curated_life_cnt == 0 else 0

    # 5. Fill remaining slots with high-signal internal collaborators (skip daily-report passersby).
    internal_cands = sorted(
        (
            p
            for p, m in person_meta.items()
            if m["circle"] == "internal"
            and p not in picked_set
            and not is_merchant_or_service_contact(m["name"])
            and (
                person_brief_hits[p] > 0
                or person_semantic_deg[p] > 0
                or person_non_daily_interacts[p] > 0
                or (m["has_real_role"] and len(m["projects"]) > 0)
            )
        ),
        key=lambda p: (-person_meta[p]["salience"], -len(person_meta[p]["projects"]), person_meta[p]["name"]),
    )
    internal_cap = max(1, target_cap - life_dm_quota)
    for pid in internal_cands:
        if len(picked_ids) >= internal_cap:
            break
        add_pick(pid)

    people_nodes: list[dict[str, Any]] = []
    node_priv_map: dict[str, bool] = {}
    node_circle_map: dict[str, str] = {}
    for pid in picked_ids:
        m = person_meta[pid]
        ev_art = person_evidence.get(pid)
        if ev_art and (ev_art not in artifact_meta):
            ev_art = None
        node_priv_map[pid] = m["is_priv"]
        node_circle_map[pid] = m["circle"]
        people_nodes.append(
            {
                "id": pid,
                "name": m["name"],
                "role": m["role"],
                "org": m["org"],
                "circle": m["circle"],
                "stance": m["stance"],
                "projects": m["projects"],
                "recentCount": int(person_recent[pid]),
                "private": bool(m["is_priv"]),
                "evidenceArtifactId": ev_art,
            }
        )

    # Append verified human life DM contacts when room remains and no curated life contacts exist.
    if life_dm_quota > 0:
        for dm_node in life_dm_nodes[:life_dm_quota]:
            if dm_node["id"] not in picked_set:
                picked_set.add(dm_node["id"])
                node_priv_map[dm_node["id"]] = True
                node_circle_map[dm_node["id"]] = "life"
                people_nodes.append(dm_node)

    # Build denoised people edges:
    # 1. Keep all curated and semantic person-person edges between picked nodes.
    # 2. Drop ALL non-curated `interacts_with` edges backed by daily/weekly report emails.
    # 3. For verified external <-> internal/executive non-daily-report `interacts_with`, allow
    #    weight >= MIN_EXTERNAL_INTERACTS_WEIGHT and categorize as `external`.
    # 4. For internal <-> internal non-daily-report `interacts_with`, require curated/confirmed
    #    or weight >= MIN_INTERNAL_INTERACTS_WEIGHT, capped at MAX_INTERACTS_PER_PERSON.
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
        touches_ext = (
            node_circle_map.get(src) == "external" or node_circle_map.get(dst) == "external"
        )
        if rel == "family_of" or is_priv:
            cat = "life"
        elif rel == "interacts_with" and touches_ext:
            cat = "external"
        else:
            cat = person_edge_category(rel)
        return {
            "src": src,
            "dst": dst,
            "rel": rel,
            "relLabel": "客户协作" if (rel == "interacts_with" and touches_ext) else rel_label(rel),
            "category": cat,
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

    # Filter `interacts_with` aggressively: strip daily/weekly report co-occurrence noise!
    interacts_candidates.sort(
        key=lambda e: (-CONFIDENCE_RANK.get(e["confidence"], 0), -e["weight"], e["src"], e["dst"])
    )
    interacts_per_person: Counter[str] = Counter()
    for e in interacts_candidates:
        pair = (min(e["src"], e["dst"]), max(e["src"], e["dst"]))
        if pair in semantic_pairs:
            continue
        if e["confidence"] != "curated" and is_daily_report_evidence(
            e.get("evidenceQuote") or "", e.get("evidenceTitle") or ""
        ):
            continue
        touches_ext = (
            node_circle_map.get(e["src"]) == "external"
            or node_circle_map.get(e["dst"]) == "external"
        )
        min_w = MIN_EXTERNAL_INTERACTS_WEIGHT if touches_ext else MIN_INTERNAL_INTERACTS_WEIGHT
        is_strong = e["confidence"] in {"curated", "confirmed"} or e["weight"] >= min_w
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
    max_people: int = DEFAULT_MAX_PEOPLE,
    max_project_edges: int = DEFAULT_MAX_PROJECT_EDGES,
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
            conn, snap, tiers_cfg, macro_cfg, briefs, max_project_edges=max_project_edges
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
    parser.add_argument(
        "--max-people",
        type=int,
        default=DEFAULT_MAX_PEOPLE,
        help=f"Target people graph size (default: {DEFAULT_MAX_PEOPLE})",
    )
    parser.add_argument(
        "--max-project-edges",
        type=int,
        default=DEFAULT_MAX_PROJECT_EDGES,
        help=f"Maximum project graph edges (default: {DEFAULT_MAX_PROJECT_EDGES})",
    )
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
        max_project_edges=args.max_project_edges,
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
