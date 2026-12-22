#!/usr/bin/env python3
"""WeChat intelligence & life-notes de-watering distiller for UnTread KB.

Reads recent `plugin:wechat-local:%` canonical artifacts from `$UT_HOME/ut-kb.sqlite`
(strictly read-only) and produces the frozen v1 digest at `$UT_HOME/briefs/wechat-digest.json`:
  - `kennyWatch`  : executive watch group signals (default: "集体好奇心")
  - `workGroups`  : work WeChat group rollups + action items
  - `intelDigest` : high-noise industry/AI groups distilled into topics & deduplicated links
  - `articles`    : official account articles (de-spammed, tagged, summarized)
  - `lifeNotes`   : private life reminders & recent DMs (`private: true`)

Modes:
  - `--deterministic-only` (default when `--llm` is not passed): 0-token pure rule
    deduplication, link extraction, and bucketing (<1s).
  - `--llm`: optionally refines high-noise intel groups and long articles through
    `$UT_HOME/plugins/l3-runner.py` while keeping verbatim `artifactId` and verified URLs.
  - `--dry-run`: never writes output file; prints summary/JSON to stdout.
"""

from __future__ import annotations

import argparse
from collections import defaultdict
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
from typing import Any

EPOCH_MS_THRESHOLD = 100_000_000_000
DEFAULT_LOOKBACK_DAYS = 7
DEFAULT_WATCH_GROUP = "集体好奇心"

URL_RE = re.compile(r"https?://[^\s<>\"'\]）】》)]+")
MSG_LINE_RE = re.compile(r"^-\s*`(\d{2}:\d{2})`\s*·\s*\*\*([^*]+)\*\*:\s*(.+)$")
SHARE_LINE_RE = re.compile(r"^-\s*`(\d{2}:\d{2})`\s*·\s*([^:：]+)[:：]\s*(.+)$")
TITLE_GROUP_RE = re.compile(r"^\[([^\]]+)\]\s*(.*)$")
ARTICLE_TITLE_RE = re.compile(r"^\[公众号·([^\]]+)\]\s*(.+)$")
MSG_COUNT_RE = re.compile(r"\((\d{4}-\d{2}-\d{2}),\s*(\d+)条\)")

NOISE_TEXT_EXACT: frozenset[str] = frozenset(
    {
        "收到",
        "好的",
        "好",
        "好嘞",
        "好哒",
        "嗯",
        "嗯嗯",
        "哦",
        "ok",
        "okay",
        "okk",
        "666",
        "哈哈",
        "哈哈哈",
        "哈哈哈哈",
        "谢谢",
        "感谢",
        "辛苦了",
        "赞",
        "+1",
        "1",
        "👍",
        "👌",
        "[表情]",
        "[动画表情]",
        "[图片]",
        "[语音]",
        "[视频]",
        "[富媒体消息]",
        "[拍一拍]",
        "[撤回了一条消息]",
    }
)

ACTION_CUES: tuple[str, ...] = (
    "确认",
    "安排",
    "评审",
    "合同",
    "采购",
    "报价",
    "对接",
    "发一下",
    "同步",
    "推进",
    "跟进",
    "明天",
    "下周",
    "截止",
    "deadline",
    "todo",
    "待办",
    "测试",
    "方案",
    "麻烦",
    "请",
    "交付",
    "上线",
    "签约",
    "排期",
)

REMINDER_CUES: tuple[str, ...] = (
    "明天",
    "后天",
    "周末",
    "周六",
    "周日",
    "下周",
    "今晚",
    "预约",
    "记得",
    "别忘",
    "提醒",
    "快递",
    "发货",
    "取件",
    "机票",
    "航班",
    "酒店",
    "车票",
    "体检",
    "医院",
    "聚餐",
    "晚饭",
    "午饭",
    "蛋糕",
    "生日",
    "缴费",
    "账单",
    "出发",
    "接送",
    "门票",
    "预定",
    "预订",
)

PROMO_SPAM_CUES: tuple[str, ...] = (
    "满减",
    "领券",
    "券包",
    "大促",
    "团购",
    "早鸟",
    "截单",
    "限时特惠",
    "满赠",
    "买一送一",
    "鲜花订阅",
    "折起",
    "优惠券",
    "福利来袭",
    "抽奖",
    "免费领",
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
)

ARTICLE_TAG_RULES: list[tuple[str, tuple[str, ...]]] = [
    ("AI/Agent", ("agent", "llm", "ai", "claude", "gpt", "gemini", "openai", "模型", "智能体", "大模型", "提示词", "mcp", "coding")),
    ("具身/机器人", ("具身", "机器人", "自动驾驶", "无人驾驶", "robot", "embodied", "vla", "牵引车")),
    ("港口/物流", ("港口", "码头", "物流", "供应链", "空港", "货运", "集装箱", "海运", "航运", "port", "terminal")),
    ("产品/工程", ("架构", "开源", "rust", "python", "系统设计", "工程", "研发", "代码", "github", "产品")),
    ("商业/战略", ("战略", "商业", "融资", "出海", "估值", "财报", "增长", "市场", "组织", "管理")),
    ("合规/安全", ("合规", "安全", "法案", "政策", "欧盟", "cra", "隐私", "监管", "标准")),
]


def _log(level: str, event: str, message: str, **extra: Any) -> None:
    payload: dict[str, Any] = {
        "level": level,
        "plugin": "synthesize-wechat-digest",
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


def epoch_to_iso(ts_secs: int) -> str:
    if ts_secs <= 0:
        return ""
    return (
        datetime.fromtimestamp(ts_secs, tz=timezone.utc)
        .isoformat(timespec="seconds")
        .replace("+00:00", "Z")
    )


def epoch_to_date(ts_secs: int) -> str:
    if ts_secs <= 0:
        return ""
    return datetime.fromtimestamp(ts_secs, tz=timezone.utc).strftime("%Y-%m-%d")


def utc_now_iso(now_secs: int | None = None) -> str:
    if now_secs is not None:
        return epoch_to_iso(now_secs)
    return datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")


def clip(text: str, max_chars: int) -> str:
    compact = " ".join((text or "").split())
    if len(compact) <= max_chars:
        return compact
    return compact[: max(0, max_chars - 1)].rstrip() + "…"


def is_noise_message(text: str) -> bool:
    s = (text or "").strip()
    if not s:
        return True
    low = s.lower().strip("。.!！?？~～ ")
    if low in NOISE_TEXT_EXACT:
        return True
    if re.fullmatch(r"\[[^\]]{1,12}\]", s):
        return True
    if len(low) <= 2 and not URL_RE.search(s):
        return True
    return False


def is_promo_article(title: str, account: str, summary: str) -> bool:
    hay = f"{title} {account} {summary}".lower()
    hits = sum(1 for cue in PROMO_SPAM_CUES if cue in hay)
    return hits >= 2 or any(k in title for k in ("领券", "券包", "大促", "团购", "满赠", "截单"))


def is_merchant_or_service_contact(contact: str, messages: list[dict[str, Any]] | None = None) -> bool:
    """Filters shops, promo accounts, customer service bots, and non-human service DMs."""
    s = (contact or "").strip()
    if not s or len(s) > 48:
        return True
    low = s.lower()
    if any(h in low for h in MERCHANT_OR_SERVICE_HINTS):
        return True
    if "/" in s and any(k in low for k in ("咨询", "客服", "店", "售", "预约")):
        return True
    if re.search(r"[（(][^）)]*店[）)]", s):
        return True
    if messages:
        joined = " ".join(str(m.get("text") or "") for m in messages).lower()
        if "[小程序]" in joined and any(
            k in joined for k in ("联名", "上新", "下单", "领券", "优惠", "商城", "周边", "限时")
        ):
            return True
    return False


def extract_urls(text: str) -> list[str]:
    out: list[str] = []
    seen: set[str] = set()
    for m in URL_RE.finditer(text or ""):
        u = m.group(0).rstrip(".,;!)）]】》")
        if u and u not in seen:
            seen.add(u)
            out.append(u)
    return out


def parse_chat_markdown(
    title: str, raw_text: str, mtime: int
) -> dict[str, Any]:
    """Parses a `wechat-local` day-aggregated Markdown chunk into structured metadata, shares, and messages."""
    group_name = ""
    date_str = epoch_to_date(mtime)
    msg_count = 0
    tier = ""

    tm = TITLE_GROUP_RE.match(title or "")
    if tm:
        group_name = tm.group(1).strip()
    cm = MSG_COUNT_RE.search(title or "")
    if cm:
        date_str = cm.group(1)
        msg_count = int(cm.group(2))

    shares: list[dict[str, str]] = []
    messages: list[dict[str, Any]] = []
    section = "header"

    for raw_ln in (raw_text or "").splitlines():
        ln = raw_ln.strip()
        if not ln:
            continue
        if ln.startswith("## 当日分享与附件"):
            section = "shares"
            continue
        if ln.startswith("## 对话实录"):
            section = "messages"
            continue
        if section == "header":
            if ln.startswith("- 会话："):
                group_name = ln[len("- 会话：") :].strip() or group_name
            elif ln.startswith("- 分层："):
                tier = ln[len("- 分层：") :].strip()
            elif ln.startswith("- 日期："):
                date_str = ln[len("- 日期：") :].strip() or date_str
            elif ln.startswith("- 消息数："):
                m = re.search(r"(\d+)", ln)
                if m:
                    msg_count = int(m.group(1))
        elif section == "shares":
            sm = SHARE_LINE_RE.match(ln)
            if sm:
                hhmm, sender, payload = sm.group(1), sm.group(2).strip(), sm.group(3).strip()
                urls = extract_urls(payload)
                label = re.sub(URL_RE, "", payload).strip(" ()[]·-")
                label = re.sub(r"^\[(链接|文件|视频号|小程序|文章)\]\s*", "", label).strip()
                shares.append(
                    {
                        "time": hhmm,
                        "sender": sender,
                        "title": clip(label or (urls[0] if urls else payload), 100),
                        "url": urls[0] if urls else "",
                        "raw": payload,
                    }
                )
        elif section == "messages":
            mm = MSG_LINE_RE.match(ln)
            if mm:
                hhmm, sender, body = mm.group(1), mm.group(2).strip(), mm.group(3).strip()
                urls = extract_urls(body)
                messages.append(
                    {
                        "time": hhmm,
                        "sender": sender,
                        "text": body,
                        "urls": urls,
                    }
                )

    if msg_count == 0:
        msg_count = len(messages)

    return {
        "groupName": group_name or "未知会话",
        "tier": tier,
        "date": date_str,
        "messageCount": msg_count,
        "shares": shares,
        "messages": messages,
    }


def parse_article_markdown(title: str, uri: str, summary: str, raw_text: str, mtime: int) -> dict[str, Any]:
    account = "公众号"
    clean_title = (title or "").strip()
    am = ARTICLE_TITLE_RE.match(clean_title)
    if am:
        account = am.group(1).strip()
        clean_title = am.group(2).strip()

    url = (uri or "").strip() if (uri or "").startswith(("http://", "https://")) else ""
    date_str = epoch_to_date(mtime)
    body_lines: list[str] = []
    in_frontmatter = False
    passed_hr = False

    for raw_ln in (raw_text or "").splitlines():
        ln = raw_ln.strip()
        if ln.startswith("- 公众号："):
            account = ln[len("- 公众号：") :].strip() or account
            continue
        if ln.startswith("- 发布时间："):
            val = ln[len("- 发布时间：") :].strip()
            if len(val) >= 10:
                date_str = val[:10]
            continue
        if ln.startswith("- 原文链接："):
            val = ln[len("- 原文链接：") :].strip()
            if val.startswith(("http://", "https://")):
                url = val
            continue
        if ln == "---":
            if not passed_hr:
                passed_hr = True
                continue
            in_frontmatter = not in_frontmatter
            continue
        if in_frontmatter:
            continue
        if ln.startswith(("title:", "author:", "date:", "source:", "url:", "# [公众号·", "- 分类：")):
            continue
        if ln and not ln.startswith("!["):
            body_lines.append(ln.lstrip("> #-*").strip())

    # Build clean oneLiner: prefer non-redundant digest/summary, else first substantive body sentences.
    one_liner = ""
    clean_sum = (summary or "").strip()
    if clean_sum and clean_sum != clean_title and not clean_sum.startswith("[公众号·"):
        one_liner = clip(clean_sum, 180)
    if not one_liner:
        substantive = [ln for ln in body_lines if len(ln) >= 12 and not ln.startswith("http")]
        if substantive:
            one_liner = clip(" ".join(substantive[:2]), 180)
        else:
            one_liner = clip(clean_title, 180)

    tag_hay = f"{clean_title} {account} {one_liner} {' '.join(body_lines[:6])}".lower()
    tags = [tag for tag, cues in ARTICLE_TAG_RULES if any(c in tag_hay for c in cues)]
    if not tags:
        tags = ["行业资讯"]

    return {
        "title": clean_title,
        "account": account,
        "date": date_str,
        "oneLiner": one_liner,
        "tags": tags[:4],
        "url": url,
        "bodyPreview": clip(" ".join(body_lines[:20]), 2200),
    }


def derive_topic_title(text: str, share_title: str = "") -> str:
    if share_title and not share_title.startswith("http"):
        return clip(share_title, 48)
    cleaned = re.sub(URL_RE, "", text or "")
    cleaned = re.sub(r"^\[(链接|文件|视频号|小程序|文章)\]\s*", "", cleaned)
    cleaned = cleaned.split(" / ")[0].strip(" :：-·")
    for sep in ("。", "！", "？", "\n", "；"):
        if sep in cleaned and cleaned.index(sep) >= 6:
            cleaned = cleaned[: cleaned.index(sep)]
            break
    return clip(cleaned or "群内讨论", 44)


# ---------------------------------------------------------------------------
# Bucket builders
# ---------------------------------------------------------------------------


def build_kenny_watch(
    watch_group: str,
    records: list[dict[str, Any]],
) -> dict[str, Any]:
    if not records:
        return {
            "groupName": watch_group,
            "latestAt": "",
            "summary": f"近窗口内「{watch_group}」暂无新记录。",
            "signals": [],
        }

    records.sort(key=lambda r: r["mtime"], reverse=True)
    latest_at = epoch_to_iso(records[0]["mtime"])
    signals: list[dict[str, Any]] = []
    seen_sigs: set[str] = set()

    for rec in records:
        parsed = rec["parsed"]
        date_str = parsed["date"]
        aid = rec["id"]
        # First prefer substantive messages with links or length >= 10.
        for msg in parsed["messages"]:
            text = msg["text"]
            if is_noise_message(text):
                continue
            url = msg["urls"][0] if msg["urls"] else ""
            # Match share title if URL matches one of day's shares.
            share_title = ""
            if url:
                for sh in parsed["shares"]:
                    if sh["url"] == url and sh["title"]:
                        share_title = sh["title"]
                        break
            topic = derive_topic_title(text, share_title)
            takeaway = clip(re.sub(URL_RE, "", text).strip() or share_title or text, 200)
            sig_key = f"{date_str}|{msg['sender']}|{url or takeaway[:40]}"
            if sig_key in seen_sigs:
                continue
            seen_sigs.add(sig_key)
            signals.append(
                {
                    "date": date_str,
                    "sender": msg["sender"],
                    "topic": topic,
                    "takeaway": takeaway,
                    "url": url,
                    "artifactId": aid,
                }
            )
        # Include any standalone shares not already covered by messages.
        for sh in parsed["shares"]:
            if not sh["url"] and not sh["title"]:
                continue
            if any(s["url"] and s["url"] == sh["url"] for s in signals):
                continue
            sig_key = f"{date_str}|{sh['sender']}|{sh['url'] or sh['title']}"
            if sig_key in seen_sigs:
                continue
            seen_sigs.add(sig_key)
            signals.append(
                {
                    "date": date_str,
                    "sender": sh["sender"],
                    "topic": clip(sh["title"], 48),
                    "takeaway": clip(sh["raw"], 200),
                    "url": sh["url"],
                    "artifactId": aid,
                }
            )

    signals = signals[:20]
    if signals:
        top_topics = "；".join(dict.fromkeys(s["topic"] for s in signals[:4]))
        summary = clip(f"共捕获 {len(signals)} 条动态，核心关注：{top_topics}", 220)
    else:
        summary = clip(records[0]["summary"] or f"「{watch_group}」近窗口共有 {len(records)} 天记录。", 220)

    return {
        "groupName": watch_group,
        "latestAt": latest_at,
        "summary": summary,
        "signals": signals,
    }


def build_work_groups(records: list[dict[str, Any]]) -> list[dict[str, Any]]:
    by_group: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for rec in records:
        by_group[rec["parsed"]["groupName"]].append(rec)

    out: list[dict[str, Any]] = []
    for gname, items in by_group.items():
        items.sort(key=lambda r: r["mtime"], reverse=True)
        latest = items[0]
        total_msgs = sum(r["parsed"]["messageCount"] for r in items)
        action_items: list[str] = []
        seen_actions: set[str] = set()
        highlights: list[str] = []

        for rec in items[:5]:
            for msg in reversed(rec["parsed"]["messages"]):
                txt = msg["text"]
                if is_noise_message(txt):
                    continue
                low = txt.lower()
                if any(cue in low for cue in ACTION_CUES) and len(txt) >= 8:
                    entry = clip(f"{msg['sender']} ({rec['parsed']['date']}): {txt}", 140)
                    key = entry[:48]
                    if key not in seen_actions:
                        seen_actions.add(key)
                        action_items.append(entry)
                elif len(txt) >= 14 and len(highlights) < 4:
                    highlights.append(clip(f"{msg['sender']}: {txt}", 90))

        if highlights:
            summary = clip(f"近 {len(items)} 天 {total_msgs} 条消息；焦点：{' | '.join(highlights[:3])}", 220)
        elif action_items:
            summary = clip(f"近 {len(items)} 天 {total_msgs} 条消息；待跟进：{' | '.join(action_items[:2])}", 220)
        else:
            summary = clip(latest["summary"] or f"近 {len(items)} 天共 {total_msgs} 条消息。", 220)

        out.append(
            {
                "groupName": gname,
                "latestAt": epoch_to_iso(latest["mtime"]),
                "summary": summary,
                "actionItems": action_items[:8],
                "artifactId": latest["id"],
            }
        )

    out.sort(key=lambda x: x["latestAt"], reverse=True)
    return out


def build_intel_digest(records: list[dict[str, Any]]) -> list[dict[str, Any]]:
    by_group: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for rec in records:
        by_group[rec["parsed"]["groupName"]].append(rec)

    out: list[dict[str, Any]] = []
    for gname, items in by_group.items():
        items.sort(key=lambda r: r["mtime"], reverse=True)
        total_msgs = sum(r["parsed"]["messageCount"] for r in items)
        topics: list[dict[str, Any]] = []
        seen_urls: set[str] = set()
        seen_titles: set[str] = set()

        # 1. Extract high-signal shared links/articles/files first (highest signal-to-noise ratio).
        for rec in items:
            aid = rec["id"]
            date_str = rec["parsed"]["date"]
            for sh in rec["parsed"]["shares"]:
                url = sh["url"]
                title = sh["title"]
                if url and url in seen_urls:
                    continue
                if not url and (not title or title in seen_titles):
                    continue
                if url:
                    seen_urls.add(url)
                if title:
                    seen_titles.add(title)
                links = [{"title": title or url, "url": url}] if url else []
                topics.append(
                    {
                        "title": clip(title or "群内分享", 56),
                        "takeaway": clip(f"[{date_str}] {sh['sender']} 分享：{sh['raw']}", 200),
                        "links": links,
                        "artifactId": aid,
                    }
                )
                if len(topics) >= 12:
                    break
            if len(topics) >= 12:
                break

        # 2. Extract high-information discussion messages (long substantive insights without water).
        if len(topics) < 10:
            scored_msgs: list[tuple[int, str, str, dict[str, Any]]] = []
            for rec in items:
                for msg in rec["parsed"]["messages"]:
                    txt = msg["text"]
                    if is_noise_message(txt) or len(txt) < 28:
                        continue
                    # Penalize pure URLs already captured above.
                    non_url = re.sub(URL_RE, "", txt).strip()
                    if len(non_url) < 20:
                        continue
                    score = len(non_url) + (30 if msg["urls"] else 0)
                    scored_msgs.append((score, rec["id"], rec["parsed"]["date"], msg))
            scored_msgs.sort(key=lambda x: -x[0])
            for _, aid, date_str, msg in scored_msgs:
                if len(topics) >= 10:
                    break
                title = derive_topic_title(msg["text"])
                if title in seen_titles:
                    continue
                if msg["urls"] and all(u in seen_urls for u in msg["urls"]):
                    continue
                seen_titles.add(title)
                fresh_urls = [u for u in msg["urls"] if u not in seen_urls][:2]
                for u in fresh_urls:
                    seen_urls.add(u)
                links = [{"title": title, "url": u} for u in fresh_urls]
                topics.append(
                    {
                        "title": title,
                        "takeaway": clip(f"[{date_str}] {msg['sender']}：{msg['text']}", 220),
                        "links": links,
                        "artifactId": aid,
                    }
                )

        # Fallback if a low-volume intel group only had short messages.
        if not topics and items:
            latest = items[0]
            topics.append(
                {
                    "title": clip(f"{gname} 动态", 48),
                    "takeaway": clip(latest["summary"] or f"共 {total_msgs} 条消息", 200),
                    "links": [],
                    "artifactId": latest["id"],
                }
            )

        out.append(
            {
                "groupName": gname,
                "messageCount": int(total_msgs),
                "topics": topics,
            }
        )

    out.sort(key=lambda x: -x["messageCount"])
    return out


def build_articles(records: list[dict[str, Any]]) -> list[dict[str, Any]]:
    seen_keys: set[str] = set()
    kept: list[tuple[bool, int, dict[str, Any]]] = []

    for rec in records:
        parsed = rec["article"]
        dedupe_key = parsed["url"] or f"{parsed['account']}|{parsed['title']}"
        if dedupe_key in seen_keys:
            continue
        seen_keys.add(dedupe_key)
        promo = is_promo_article(parsed["title"], parsed["account"], parsed["oneLiner"])
        item = {
            "title": parsed["title"],
            "account": parsed["account"],
            "date": parsed["date"],
            "oneLiner": parsed["oneLiner"],
            "tags": parsed["tags"],
            "url": parsed["url"],
            "artifactId": rec["id"],
        }
        kept.append((promo, rec["mtime"], item))

    non_promo = [entry for entry in kept if not entry[0]]
    chosen = non_promo if non_promo else kept
    chosen.sort(key=lambda x: -x[1])
    return [item for _, _, item in chosen[:35]]


def build_life_notes(
    life_group_records: list[dict[str, Any]],
    dm_records: list[dict[str, Any]],
) -> dict[str, Any]:
    reminders: list[dict[str, Any]] = []
    seen_rem: set[str] = set()

    # 1. Extract time-bound/actionable reminders from life groups & human DMs (exclude merchant/service DMs).
    human_dm_records = [
        rec
        for rec in dm_records
        if not is_merchant_or_service_contact(rec["parsed"]["groupName"], rec["parsed"]["messages"])
    ]
    for rec in sorted(life_group_records + human_dm_records, key=lambda r: r["mtime"], reverse=True):
        parsed = rec["parsed"]
        source = parsed["groupName"]
        date_str = parsed["date"]
        aid = rec["id"]
        matched_in_rec = False
        for msg in reversed(parsed["messages"]):
            txt = msg["text"]
            if is_noise_message(txt) or len(txt) < 6:
                continue
            if any(cue in txt for cue in REMINDER_CUES):
                summary = clip(f"{msg['sender']}：{txt}", 160)
                key = f"{source}|{date_str}|{summary[:36]}"
                if key not in seen_rem:
                    seen_rem.add(key)
                    reminders.append(
                        {
                            "source": source,
                            "date": date_str,
                            "summary": summary,
                            "artifactId": aid,
                        }
                    )
                    matched_in_rec = True
                    break
        # Also keep concise daily rollup for active life groups even if no explicit reminder keyword matched.
        if not matched_in_rec and rec["kind"] == "wechat_group" and len(reminders) < 20:
            substantive = [m for m in parsed["messages"] if not is_noise_message(m["text"])]
            if substantive:
                latest_msg = substantive[-1]
                summary = clip(
                    f"共 {parsed['messageCount']} 条 · {latest_msg['sender']}：{latest_msg['text']}",
                    160,
                )
                key = f"{source}|{date_str}"
                if key not in seen_rem:
                    seen_rem.add(key)
                    reminders.append(
                        {
                            "source": source,
                            "date": date_str,
                            "summary": summary,
                            "artifactId": aid,
                        }
                    )
        if len(reminders) >= 24:
            break

    # 2. Recent DMs grouped by contact (newest substantive exchange per human contact; drop merchants/service bots).
    dm_by_contact: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for rec in human_dm_records:
        dm_by_contact[rec["parsed"]["groupName"]].append(rec)

    recent_dms: list[dict[str, Any]] = []
    for contact, items in dm_by_contact.items():
        items.sort(key=lambda r: r["mtime"], reverse=True)
        latest = items[0]
        parsed = latest["parsed"]
        substantive = [m for m in parsed["messages"] if not is_noise_message(m["text"])]
        if substantive:
            preview = " / ".join(clip(f"{m['sender']}: {m['text']}", 70) for m in substantive[-2:])
        else:
            preview = latest["summary"] or f"{parsed['messageCount']} 条消息"
        recent_dms.append(
            {
                "contact": contact,
                "date": parsed["date"],
                "summary": clip(preview, 180),
                "artifactId": latest["id"],
                "_mtime": latest["mtime"],
            }
        )

    recent_dms.sort(key=lambda x: -x["_mtime"])
    for item in recent_dms:
        item.pop("_mtime", None)

    return {
        "private": True,
        "reminders": reminders[:24],
        "recentDms": recent_dms[:25],
    }


# ---------------------------------------------------------------------------
# Optional LLM De-watering (`--llm` via l3-runner.py)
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


def refine_with_llm(
    home: Path,
    intel_digest: list[dict[str, Any]],
    intel_records: list[dict[str, Any]],
    articles: list[dict[str, Any]],
    article_records: list[dict[str, Any]],
    *,
    l3_runner_override: str | None = None,
    timeout_secs: int = 120,
) -> dict[str, int]:
    """Refines high-noise intel groups & long articles via `l3-runner.py`, keeping real IDs/URLs."""
    stats = {"intelGroupsRefined": 0, "articlesRefined": 0}
    runner = resolve_l3_runner(home, l3_runner_override)
    if runner is None:
        _log("warn", "llm_runner_missing", "l3-runner.py not found; keeping deterministic digest")
        return stats

    intel_by_group: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for rec in intel_records:
        intel_by_group[rec["parsed"]["groupName"]].append(rec)

    for entry in intel_digest[:3]:
        gname = entry["groupName"]
        if entry["messageCount"] < 15:
            continue
        recs = sorted(intel_by_group.get(gname, []), key=lambda r: r["mtime"], reverse=True)[:3]
        if not recs:
            continue
        valid_aids = {r["id"] for r in recs}
        fallback_aid = recs[0]["id"]
        transcript_parts = []
        for r in recs:
            transcript_parts.append(f"### ARTIFACT `{r['id']}` ({r['parsed']['date']})\n{r['raw_text'][:4000]}")
        prompt = (
            f"You are distilling a high-noise Chinese tech/industry WeChat group `{gname}`.\n"
            "Strip all water/chatter/greetings/memes and extract 3-6 high-signal topics with real links.\n"
            "Each topic MUST cite an exact `artifactId` from the artifacts below and NEVER invent URLs.\n"
            'Return ONLY JSON: {"topics":[{"title":"...","takeaway":"...","links":[{"title":"...","url":"https://..."}],"artifactId":"..."}]}\n\n'
            + "\n\n".join(transcript_parts)
        )
        try:
            proc = subprocess.run(
                [sys.executable, str(runner)],
                input=prompt,
                text=True,
                capture_output=True,
                timeout=timeout_secs,
                check=False,
            )
            if proc.returncode != 0:
                continue
            obj = json.loads(proc.stdout)
            raw_topics = obj.get("topics") if isinstance(obj, dict) else None
            if not isinstance(raw_topics, list) or not raw_topics:
                continue
            refined_topics = []
            for t in raw_topics[:8]:
                if not isinstance(t, dict):
                    continue
                title = clip(str(t.get("title") or "").strip(), 60)
                takeaway = clip(str(t.get("takeaway") or "").strip(), 220)
                aid = str(t.get("artifactId") or "").strip()
                if aid not in valid_aids:
                    aid = fallback_aid
                links = []
                for lk in t.get("links") or []:
                    if isinstance(lk, dict):
                        u = str(lk.get("url") or "").strip()
                        if u.startswith(("http://", "https://")):
                            links.append({"title": clip(str(lk.get("title") or u), 80), "url": u})
                if title and takeaway:
                    refined_topics.append(
                        {"title": title, "takeaway": takeaway, "links": links, "artifactId": aid}
                    )
            if refined_topics:
                entry["topics"] = refined_topics
                stats["intelGroupsRefined"] += 1
        except Exception as exc:  # noqa: BLE001
            _log("warn", "llm_intel_failed", f"failed refining {gname}: {exc}")

    # Refine top long articles in a single batched call.
    art_by_id = {r["id"]: r for r in article_records}
    long_articles = [a for a in articles[:8] if len((art_by_id.get(a["artifactId"], {}).get("article", {}).get("bodyPreview") or "")) >= 300]
    if long_articles:
        blocks = []
        for a in long_articles:
            preview = art_by_id[a["artifactId"]]["article"]["bodyPreview"][:900]
            blocks.append(f"### `{a['artifactId']}` | {a['account']} | {a['title']}\n{preview}")
        prompt = (
            "Summarize each Chinese WeChat official account article into a crisp 1-sentence `oneLiner` (<=90 chars) and 2-3 concise `tags`.\n"
            'Return ONLY JSON: {"articles":[{"artifactId":"...","oneLiner":"...","tags":["..."]}]}\n\n'
            + "\n\n".join(blocks)
        )
        try:
            proc = subprocess.run(
                [sys.executable, str(runner)],
                input=prompt,
                text=True,
                capture_output=True,
                timeout=timeout_secs,
                check=False,
            )
            if proc.returncode == 0:
                obj = json.loads(proc.stdout)
                updates = {
                    str(it.get("artifactId") or ""): it
                    for it in (obj.get("articles") or [])
                    if isinstance(it, dict)
                }
                for a in long_articles:
                    upd = updates.get(a["artifactId"])
                    if not upd:
                        continue
                    ol = clip(str(upd.get("oneLiner") or "").strip(), 160)
                    if ol:
                        a["oneLiner"] = ol
                        stats["articlesRefined"] += 1
                    tags = [clip(str(t), 24) for t in (upd.get("tags") or []) if str(t).strip()]
                    if tags:
                        a["tags"] = tags[:4]
        except Exception as exc:  # noqa: BLE001
            _log("warn", "llm_articles_failed", f"failed refining articles: {exc}")

    return stats


# ---------------------------------------------------------------------------
# Main synthesis pipeline
# ---------------------------------------------------------------------------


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


def synthesize_digest(
    home: Path,
    kb_db: Path,
    *,
    lookback_days: int = DEFAULT_LOOKBACK_DAYS,
    watch_group: str = DEFAULT_WATCH_GROUP,
    use_llm: bool = False,
    l3_runner_override: str | None = None,
    now_epoch: int | None = None,
) -> dict[str, Any]:
    if not kb_db.is_file():
        raise FileNotFoundError(f"KB database not found: {kb_db}")

    now_secs = int(now_epoch) if now_epoch is not None else int(datetime.now(timezone.utc).timestamp())
    days = max(1, int(lookback_days))
    cutoff_secs = now_secs - days * 86_400

    conn = sqlite3.connect(f"file:{kb_db}?mode=ro", uri=True)
    conn.row_factory = sqlite3.Row
    conn.execute("PRAGMA query_only = ON;")
    try:
        rows = conn.execute(
            """SELECT a.id, a.kind, a.domain, a.sensitivity, a.title, a.summary, a.uri, a.mtime
               FROM artifacts a
               WHERE a.id LIKE 'plugin:wechat-local:%'
                 AND a.lifecycle = 'canonical'
               ORDER BY a.mtime DESC"""
        ).fetchall()

        watch_records: list[dict[str, Any]] = []
        work_records: list[dict[str, Any]] = []
        intel_records: list[dict[str, Any]] = []
        article_records: list[dict[str, Any]] = []
        life_group_records: list[dict[str, Any]] = []
        dm_records: list[dict[str, Any]] = []

        for r in rows:
            mtime_secs = normalize_epoch_secs(r["mtime"])
            if mtime_secs < cutoff_secs:
                continue
            chunk_rows = conn.execute(
                "SELECT raw_text FROM chunks WHERE artifact_id = ? ORDER BY ordinal ASC",
                (r["id"],),
            ).fetchall()
            raw_text = "\n".join(str(c["raw_text"] or "") for c in chunk_rows)

            rec: dict[str, Any] = {
                "id": r["id"],
                "kind": r["kind"],
                "domain": r["domain"] or "",
                "sensitivity": r["sensitivity"] or "private_self",
                "title": r["title"] or "",
                "summary": r["summary"] or "",
                "uri": r["uri"] or "",
                "mtime": mtime_secs,
                "raw_text": raw_text,
            }

            if rec["kind"] == "wechat_article":
                rec["article"] = parse_article_markdown(
                    rec["title"], rec["uri"], rec["summary"], raw_text, mtime_secs
                )
                article_records.append(rec)
                continue

            parsed = parse_chat_markdown(rec["title"], raw_text, mtime_secs)
            rec["parsed"] = parsed

            if rec["kind"] == "wechat_dm":
                dm_records.append(rec)
            elif watch_group and watch_group in parsed["groupName"]:
                watch_records.append(rec)
            elif rec["kind"] == "wechat_intel" or "intel" in rec["domain"].lower():
                intel_records.append(rec)
            elif rec["kind"] == "wechat_group" and rec["domain"].startswith("work:"):
                work_records.append(rec)
            else:
                life_group_records.append(rec)
    finally:
        conn.close()

    kenny_watch = build_kenny_watch(watch_group, watch_records)
    work_groups = build_work_groups(work_records)
    intel_digest = build_intel_digest(intel_records)
    articles = build_articles(article_records)
    life_notes = build_life_notes(life_group_records, dm_records)

    if use_llm:
        llm_stats = refine_with_llm(
            home,
            intel_digest,
            intel_records,
            articles,
            article_records,
            l3_runner_override=l3_runner_override,
        )
        _log("info", "llm_refine_done", "LLM distillation completed", **llm_stats)

    return {
        "version": 1,
        "generatedAt": utc_now_iso(now_secs),
        "lookbackDays": days,
        "kennyWatch": kenny_watch,
        "workGroups": work_groups,
        "intelDigest": intel_digest,
        "articles": articles,
        "lifeNotes": life_notes,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Distill recent `plugin:wechat-local:%` records into `$UT_HOME/briefs/wechat-digest.json`."
    )
    parser.add_argument(
        "--home",
        default=os.environ.get("UT_HOME") or str(Path.home() / ".local/share/ut-rs/home"),
        help="UT_HOME directory (default: $UT_HOME or ~/.local/share/ut-rs/home)",
    )
    parser.add_argument("--kb-db", default=None, help="Explicit path to ut-kb.sqlite")
    parser.add_argument(
        "--out",
        default=None,
        help="Output JSON path (default: $UT_HOME/briefs/wechat-digest.json)",
    )
    parser.add_argument(
        "--days",
        type=int,
        default=DEFAULT_LOOKBACK_DAYS,
        help=f"Lookback window in days (default: {DEFAULT_LOOKBACK_DAYS})",
    )
    parser.add_argument(
        "--watch-group",
        default=DEFAULT_WATCH_GROUP,
        help=f"Executive watch group name (default: {DEFAULT_WATCH_GROUP})",
    )
    parser.add_argument(
        "--deterministic-only",
        action="store_true",
        help="0-token pure rule deduplication, link extraction, and bucketing",
    )
    parser.add_argument(
        "--llm",
        action="store_true",
        help="Enable optional l3-runner.py LLM de-watering for high-noise intel groups and long articles",
    )
    parser.add_argument("--l3-runner", default=None, help="Optional explicit path to l3-runner.py")
    parser.add_argument("--dry-run", action="store_true", help="Do not write output file")
    parser.add_argument("--print-json", action="store_true", help="Print full JSON to stdout")
    parser.add_argument("--now-epoch", type=int, default=None, help="Optional Unix epoch seconds override")
    args = parser.parse_args(argv)

    home = Path(args.home).expanduser()
    kb_db = Path(args.kb_db).expanduser() if args.kb_db else (home / "ut-kb.sqlite")
    out_path = Path(args.out).expanduser() if args.out else (home / "briefs" / "wechat-digest.json")
    use_llm = bool(args.llm) and not bool(args.deterministic_only)

    result = synthesize_digest(
        home,
        kb_db,
        lookback_days=args.days,
        watch_group=args.watch_group,
        use_llm=use_llm,
        l3_runner_override=args.l3_runner,
        now_epoch=args.now_epoch,
    )

    summary = {
        "outPath": str(out_path),
        "dryRun": bool(args.dry_run),
        "lookbackDays": result["lookbackDays"],
        "counts": {
            "kennySignals": len(result["kennyWatch"]["signals"]),
            "workGroups": len(result["workGroups"]),
            "intelGroups": len(result["intelDigest"]),
            "intelTopics": sum(len(g["topics"]) for g in result["intelDigest"]),
            "articles": len(result["articles"]),
            "lifeReminders": len(result["lifeNotes"]["reminders"]),
            "recentDms": len(result["lifeNotes"]["recentDms"]),
        },
    }

    if not args.dry_run:
        atomic_write_json(out_path, result)

    if args.print_json:
        sys.stdout.write(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
    else:
        sys.stdout.write(json.dumps(summary, ensure_ascii=False, indent=2) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
