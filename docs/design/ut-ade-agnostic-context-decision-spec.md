# UnTread（`ut`）ADE 无关化 Personal Context + 决策进步系统架构规范（v2 终稿）

> 状态：**v2.1 终稿（已完成 EGM 5 路独立对抗冷审 + Item 56 全量可配置化补强）** · 日期：2026-12-26 · 分支：`SizeSStudio/egm-design-audit-convergence`
> 适用范围：`SStudioBot`（`crates/ut-kb`、`crates/ut-hub`）及外部确定性管道（`feishu-orca-bridge`、`export-work-only-kb.py`、极薄 ADE 派单适配）。
> 公共仓库合规声明：本文档遵循 `CLAUDE.md` 公开仓库底线与 `scripts/leak-guard.sh` 门禁，不含任何真实飞书 ID、内网 IP、邮箱、密钥或个人实体数据；实例私有隐私策略统一外置至 `$UT_HOME/scope-policy.json`（`0600` 本地文件，严禁入库）。

---

## 0. 一句话结论与现网实查基线（Zero-Assumption Grounding）

**核心架构决策**：把 `ut` 升级为 **ADE 无关、物理只读的无头 Personal Context + 决策进步内核**（今天插 Orca，未来零改造插拔 Alma/herdr、Claude Code、Codex），并借此将现网“五 Bot 邮件总线”精简为 **3 层极简架构（`ut` 无头底座 → 确定性 Python/`launchd` + 本地 `qwen4-35b` 管道 → 单向可插拔 ADE 壳）**。

> **相对 v1 的 5 处关键结构性修正（源自 EGM 5 路冷审）**：
> 1. **保 `ut-kb.sqlite` Schema v5 零破坏 + 决策真源纯文本化**：放弃升级主库至 v6，改为纯文本 append-only `ledger.jsonl` 作权威真源 + 独立旁路派生索引 `$UT_HOME/ut-decisions.sqlite`（随时可重建），彻底消除旧版 `ut` 与 `win-office` 热备拒开库及回滚丢数风险。
> 2. **坚守 `ut kb mcp` 100% OS 级物理只读**：`ut_record_decision` 永不打开 SQLite 写锁，仅向 `$UT_HOME/decisions/inbox.ndjson` 原子追加 `trust=agent_proposed` 提案，由单写者 `ut kb decision sync`（随 `ut sources sync` 串行）校验落盘，根除 WAL 写锁雪崩与间接 Prompt Injection 持久投毒。
> 3. **`work_only` 物理分库 + 内核全量收口**：`work_only` MCP 优先挂载物理重建后的脱敏镜像库（从 OS 文件描述符层封死泄露），同时将 Rust 内核全部 6 处隐藏硬编码 `LIKE 'work:%'` 统一收口到参数化 `ScopeFilter` + 必选 `0600` `$UT_HOME/scope-policy.json`（Fail-Closed）。
> 4. **校准拆权（0 幻觉污染）+ 三通道防洪泛**：Rust `ut` 严格 0-LLM；`qwen4-35b` 仅压缩 3 条事实对照推 0-LLM 审批卡由 Owner 2 秒点击定性，不越权写 `hit/miss` 权威教训；`bridge.py` 非 `@Bot` 群聊接入 `qwen_triage`，超时/突发 Fail-Open 进有界折叠缓冲，绝不打爆 `中书令` Home Chat。
> 5. **ADE 适配器反转瘦身**：砍掉泄漏 Orca 私有模型的 4 方法 Protocol，收敛为 ~35 行单向推送钩子 `ade_dispatch.py`；Windows 备机保持独立自包含；钦天监 08:00 排盘并入 `daily-brief-runner.py`；鸿胪寺拆解后置于 Step 2 稳跑且补齐 `draft_store` 附件/多轮改稿状态机后再切。

### 0.1 现网代码与运行态实查事实（2026-12-26 只读快照）

| 维度 | 现网真实事实（代码与数据库核验） | 暴露的架构根因 |
|---|---|---|
| **`ut` 底座** | Wave 3C 已剥离全部 exec/daemon/client crates；`crates/ut-kb` 为 Schema v5（`11,234` artifacts / `84,037` chunks / `8,629` entities / `43,680` relations / `5,932` events / `478` claims）；`crates/ut-hub/src/kb/mcp_stdio.rs` 提供 13 个 `rmcp` stdio 纯只读工具与 `KbScope`（`owner`/`non_sensitive`/`work_only`）收敛门禁。 | 底座已很薄，但决策与回验分散在 `events(kind='decision')`（71 条）、`silijian-notes/*.md`（`kb-record-note.py`）与 `personal/context/outlooks/active-revisits.jsonl`（2 条）三处，既无统一召回，也无防幻觉回验闭环。 |
| **隐私隔离双轨缺口（实码核实）** | Rust 侧在 **7 处**分别硬编码 `domain LIKE 'work:%'`（`policy.rs:103`、`search.rs:256,280`、`ontology.rs:2784,2876`、`router.rs:84,297-325`、`timeline.rs:265,332,448`）。实库中 `work:personal-dev`（2,383 条）、`work:untread`（576 条）、`work:session_turn`（242 条）、`work:project:untread`（191 条）为 `standard`/`public_work` 均可穿透 `WorkOnly`；而 `kb-record-note.py` 写的精确 `domain='work'` 反被漏掉。`export-work-only-kb.py` 另维护一套更严的企业黑白名单 + 空白库重建 + 二进制哨兵扫描。 | 隐私规则双轨分裂且 Rust 侧散落硬编码；必须把单一规则源 `$UT_HOME/scope-policy.json` 下沉至统一 `ScopeFilter`，并在生产 `work_only` MCP 叠加物理分库兜底。 |
| **多 Bot 邮件总线“传话筒税”** | `orchestration.db` 实查：`bot_requests` 共 **835** 条（**227** 条仍悬空在 `open_bot_requests`），`messages` 共 **1,273** 条（`810` handoff / `299` status）。流向：`external -> 司礼监` **468** 次（56.0%）、`司礼监 -> 中书令` **156** 次、`中书令 -> 鸿胪寺` **48** 次、`external -> 鸿胪寺` **36** 次、`中书令 <-> 司礼监` 查背景 **30** 次、`钦天监 <-> 中书令` **12** 次。约 **89%** 属跨 Bot 中转（单司礼监链路占 **74.7%**）。 | 现网 `qwen_triage.py` 已零成本滤掉 **316** 条噪音（113 DROP + 203 ARCHIVE_ONLY），`draft_store.py` + `bridge.py` 已 0-LLM 1–2s 放行审批，`daily-brief-runner.py` 已单次 `qwen4-35b` 产出早午晚报；但 `bridge.py` 的 Bot 群日常消息仍绕过 `qwen_triage` 全灌给司礼监，形成最大传话税。 |
| **ADE 耦合与现网隐藏依赖** | `bridge.py` 与 `source-router.py` 仅重复实现了 `find_existing_chat_id` + `dispatch_to_orca`（调 `orca bot chats` / `orca orchestration send`）；`daily-brief-runner.py:1210-1228` 硬派 `weekly-sync -> bot:钦天监` 且按日写 `calibration-log.jsonl`；`ticket_ledger.py:50-127` 与 `boss_board.py:42-47` 引用了四司会话/UUID；`win-office-standby/bridge_standby.py` 为 Windows 独立单文件。 | 路由派单耦合极窄，用 ~35 行单向钩子即可消重并解耦；其余观测脚本与 Windows 备机边界清晰，不强行塞进统一抽象。 |

---

## 1. 第一性原理与非目标红线

### 1.1 硬约束（First Principles）
1. **个人长期资产脱离 ADE 存续**：Context、人物/项目本体、决策账本与校准历史属于个人本地资产（`ut-kb.sqlite` + 纯文本 Vault），绝不绑死在 Orca 或任何单一 Agent 框架的内部数据库里。
2. **隐私隔离靠物理与内核兜底，不靠 Prompt 约束**：`owner_full` 与 `work_only` 通过“物理脱敏分库 + 内核参数化 `ScopeFilter` + 导出器二进制哨兵”三道防线实现零泄露；任何公开仓库提交严格 0 实例数据。
3. **读写分离与能力裁剪**：`ut kb mcp` 永久维持 OS 级 `SQLITE_OPEN_READ_ONLY`；写入走单向受控信箱与单写者串行落盘，高风险外部输入与权威记忆在信任层级上硬隔离。
4. **LLM 只花在不可确定性判断处，胶水复用既有稳跑轮子**：复用现网已验证的 `ut-kb`、`qwen_triage.py`、`draft_store.py`、`duty-policy.json`、`daily-brief-runner.py`、`export-work-only-kb.py`、`win_office_sync.py`，不重造重型平台，每步带独立开关、48h 灰度量化指标与 30 秒无损回滚。

### 1.2 非目标红线（Explicit Non-Goals）
`ut` 内核**永久不做**：
- **不碰聊天壳 / 前端 UI / 桌面端 / Web 控制台**（交由外部 ADE 承接）；
- **不碰 Agent 进程托管 / ACP 调度 / 模型网关 / LLM 网络调用**（Rust `ut` 严格 0-LLM、0 模型 API 依赖）；
- **不复刻多 Bot 邮件总线**（能一次 `ut_context_pack` 解决的绝不发两封 Bot 间邮件）；
- **不硬编码任何企业/个人实例数据进 `SStudioBot` 公开仓**；
- **不做重型向量数据库或无门禁自由写库**。

---

## 2. 统一隐私 Scope 门禁下沉（物理分库 + 单源策略 + 6 处全收口）

### 2.1 三级 Scope 精确语义与防穿透架构

| Scope（兼容拼写） | `ut-kb` 枚举 | 物理数据源与能力边界 | 典型调用方 |
|---|---|---|---|
| `owner_full` / `owner` | `AccessScope::Owner` | 只读挂载主库 `ut-kb.sqlite` + `ut-decisions.sqlite`；仅在显式传 `--allow-decision-inbox` 时暴露 `ut_record_decision`（且只写 `inbox.ndjson`，不碰 SQLite 写锁）。 | `中书令`（唯一工作主控）、`贴心小秘`、Owner 本地 IDE/CLI |
| `non_sensitive` | `AccessScope::NonSensitive` | 只读挂载主库并过滤 `private_self`、`personal:*`、`study:*`、`self`；物理隐藏 `ut_record_decision`。 | Owner 非敏感局部工具 |
| `work_only` | `AccessScope::WorkOnly` | **防线 1（生产首选 · 物理分库）**：直接只读挂载物理重建后的 `$UT_HOME/exports/win-office-work-kb/ut-kb-work-only.sqlite`（+ `ut-decisions-work-only.sqlite`），启动强校验 `meta.export_scope == 'work_only'` 与 `meta.policy_sha256`。<br>**防线 2（内核纵深防御）**：即使直连主库（如本地单测/审计），亦强制加载 `$UT_HOME/scope-policy.json` 并走统一参数化 `ScopeFilter`。<br>**物理隐藏 `ut_record_decision`**，100% OS 只读。 | 鸿胪寺无状态拟稿子调用、`win-office` 热备副手、任何企业受限会话 |

> 同步兼容：`crates/ut-kb/src/policy.rs` (`parse_scope`)、`crates/ut-hub/src/kb/bridge.rs` (`KbScope::parse`) 与 `crates/ut-hub/src/kb/mcp_stdio.rs` (`parse_kb_scope`) 三处统一接受 `"owner"` 与 `"owner_full"`。

### 2.2 单一策略真源 `$UT_HOME/scope-policy.json`（Fail-Closed 强契约）

```json
{
  "version": 1,
  "work_only": {
    "banned_domains": ["work:personal-dev", "work:session_turn", "work:project:<private-side-project>"],
    "banned_kinds": ["wechat_group", "wechat_intel", "wechat_article"],
    "banned_mount_prefixes": ["silijian:private", "repo:<private-repo>"],
    "banned_entity_ids": ["ent:proj:<private-side-project>"],
    "banned_entity_prefixes": ["ent:person:life:"],
    "banned_id_substrings": ["wechat", "feishu_dm", "local_session", "private_notes", "session_turn"],
    "banned_uri_substrings": ["/personal/", "silijian-notes/private"],
    "offline_export_sentinels": ["private_self", "silijian-notes/private", "source:wechat", "ent:person:life:"]
  }
}
```

**硬门禁规则（消除所有静默降级与 SQL 漏洞）**：
1. **必选且 `0600` Fail-Closed**：在 `WorkOnly` 模式下（除非目标 DB 明确带 `meta.export_scope == 'work_only'` 且通过离线导出器校验），`$UT_HOME/scope-policy.json` **必须存在**、在 Unix 下强校验 `mode & 0o077 == 0` 且非符号链接（复用 `crates/ut-hub/src/boot/private_file.rs` 范式）、使用 `#[serde(deny_unknown_fields)]` 解析；缺失、越权或非法 JSON 直接拒绝启动（严禁静默退回宽松内置规则）。
2. **参数化 `ScopeFilter` 覆盖全部 7 处位置**：在 `crates/ut-kb/src/policy.rs` 新增 `ScopePolicy::sql_filter(table, alias)` 返回参数化 `(sql_fragment, Vec<rusqlite::types::Value>)`：
   - 精确黑名单（`banned_domains`、`banned_entity_ids`）用参数绑定 `NOT IN (?, ...)`；
   - 前缀黑名单（`banned_mount_prefixes`、`banned_entity_prefixes`）用走索引的范围条件 `NOT (col >= ? AND col < ?)`（末字符 +1 上界）；
   - 修复精确 `domain = 'work'`：`WorkOnly` 域名条件统一为 `(alias.domain = 'work' OR alias.domain LIKE 'work:%') AND alias.sensitivity IN ('standard', 'public_work')`；
   - 强制剔除内置高敏 `kind`（`feishu_dm`/`local_session`/`wechat_*`/`session_turn`/`session_digest`/`patrol`）与 `mount_id` 前缀（`source:wechat`/`source:feishu_dm`/`source:local_session`/`sessions:`/`capture:`/`personal-`）；
   - **全部 7 处强制复用**，删除所有散落手写 `LIKE 'work:%'`：`policy.rs:103`、`search.rs:256` (`entity_scope_sql`) & `:280` (`scope_sql`)、`ontology.rs:2784` & `:2876` (`art_scope`)、`router.rs:84` (`source_state`) & `:297-325` (`kb_browse` target 解析)、`timeline.rs:265,332,448`。
3. **在线 vs 离线哨兵职责清晰分离**：
   - 在线 SQL 查询**不跑全表 `NOT LIKE` 文本哨兵**（保证 P95 < 150ms）；但在 `ut_context_pack` 组装完成后的最终 JSON 出口（仅 ≤6KB），执行 1 次 O(n) 内存哨兵熔断校验（<0.2ms），命中则剥离该条并在日志记 `sentinel_redacted`；
   - 离线 `export-work-only-kb.py` 直接读取同一份 `$UT_HOME/scope-policy.json`（将其写入导出库 `meta.policy_sha256`），继续执行“空白重建 SQLite + `VACUUM` + 全文件原始二进制哨兵扫描 `--self-test`”，且同步导出 `work` 决策侧库 `ut-decisions-work-only.sqlite`。

### 2.3 运行时可配置化 Schema（`$UT_HOME/ut-runtime-config.json`，Item 56 拍板）

遵循「不要写死，全部可调节可配置」原则，所有非隐私边界类策略与阈值统一外置到**可选**文件 `$UT_HOME/ut-runtime-config.json`（缺失时使用保守安全默认值；支持环境变量 `UT_RUNTIME_CONFIG` / `UT_DECISION_*` / `UT_CALIBRATION_*` / `UT_CONTEXT_PACK_*` 与 CLI flags 逐项覆盖；严格 `#[serde(deny_unknown_fields)]` 防拼写静默失效）：

```json
{
  "version": 1,
  "decisions": {
    "ledger_path": "decisions/ledger.jsonl",
    "db_path": "ut-decisions.sqlite",
    "inbox_path": "decisions/inbox.ndjson",
    "default_trust": "agent_proposed",
    "rate_limit_per_hour": 30
  },
  "calibration": {
    "mode": "owner_card",
    "auto_confidence_threshold": 0.85,
    "default_revisit_days": 7
  },
  "context_pack": {
    "default_token_budget": 1400,
    "half_life_days": 14.0,
    "section_weights": {
      "decisions": 0.25,
      "entities": 0.15,
      "briefs": 0.20,
      "chunks": 0.40
    },
    "max_decisions": 8
  }
}
```

**边界与隔离铁律**：
1. **严格物理分文件**：`$UT_HOME/scope-policy.json`（`0600` 强校验、Fail-Closed 隐私策略）与 `$UT_HOME/ut-runtime-config.json`（可选运行时调参）严禁合并，防止调整业务参数时误放宽隐私门禁；
2. **相对路径锚定 `$UT_HOME`**：`decisions.{ledger_path,db_path,inbox_path}` 为相对路径时自动解析至 `$UT_HOME/<rel>`，为绝对路径时直接使用（方便指向独立个人 Vault）；
3. **合法性硬校验**：`rate_limit_per_hour` ∈ `[1, 500]`、`calibration.mode` ∈ `{"owner_card","auto_llm","hybrid"}`、`auto_confidence_threshold` ∈ `[0.5, 1.0]`、`default_revisit_days` ∈ `[1, 365]`、`default_token_budget` ∈ `[400, 6000]`、`half_life_days` ∈ `[1.0, 365.0]`、`section_weights` 各分量 ≥ 0 且总和 > 0（自动归一化）、`max_decisions` ∈ `[1, 30]`；非法配置直接报错拒绝，绝不静默降级。

---

## 3. Personal Context + 决策进步闭环（4 步 · 读写分离 + 零幻觉校准）

### 3.1 架构分层：真源与派生索引解耦

```
[ADE-Independent 权威真源（纯文本，永不因 DB 回滚丢失）]
  ~/personal/context/decisions/ledger.jsonl          <-- 单一权威账本（append-only JSONL）
  $UT_HOME/decisions/inbox.ndjson                    <-- MCP 只读进程受控提案信箱（0600, O_APPEND）
          │
          ▼  单写者串行校验入库：ut kb decision sync（挂入 ut sources sync 尾步）
[派生只读索引（可随时 DROP 重建，耗时 <50ms）]
  $UT_HOME/ut-decisions.sqlite                       <-- 独立旁路库（主库 ut-kb.sqlite 保持 Schema v5！）
    ├── decisions         （状态机 + 信任分层 trust: owner_confirmed | agent_proposed）
    ├── decisions_fts     （标准普通 FTS5，rowid = decisions.id，零 contentless 损坏风险）
    └── decision_calibrations（append-only 事实回验与 Owner 定性记录）
```

**为什么这样设计（同时消解 4 个 Blocker）**：
- `ut-kb.sqlite` **保持 Schema v5 零变更**：旧版 `ut` 与 `win-office` 备机 100% 无感，Step 1 回滚只需删除旁路库 + 换回旧二进制，**零丢失任何 48h 新增 KB 数据或决策记录**；
- `ut kb mcp` **保持 100% OS 级只读**：永不与 `ut sources sync` / `ut kb ontology --l3` 抢 SQLite WAL 写锁；
- **防间接 Prompt Injection 投毒**：Agent 通过 `ut_record_decision` 写入的提案默认落 `trust='agent_proposed', status='proposed'`，绝不直接冒充权威决策，也不进入 `work_only`，须 Owner 在晚报/CLI/审批卡一键转正为 `owner_confirmed` 方进入高权召回。

### 3.2 `ut-decisions.sqlite` 最小 Schema（派生索引）

```sql
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);

CREATE TABLE IF NOT EXISTS decisions (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    decision_key      TEXT NOT NULL UNIQUE,         -- 幂等键："dec:YYYY-MM-DD:<sha8>" 或原 rev_*
    topic             TEXT NOT NULL,                -- <= 120 字
    domain            TEXT NOT NULL DEFAULT 'work',
    entity_id         TEXT,                         -- 可选绑定 ut-kb entities.id
    visibility        TEXT NOT NULL DEFAULT 'work'  CHECK (visibility IN ('work', 'private')),
    trust             TEXT NOT NULL DEFAULT 'agent_proposed'
                      CHECK (trust IN ('owner_confirmed', 'agent_proposed')),
    kind              TEXT NOT NULL DEFAULT 'decision'
                      CHECK (kind IN ('decision', 'commitment', 'counsel', 'forecast')),
    context_summary   TEXT NOT NULL DEFAULT '',     -- <= 600 字
    decision_text     TEXT NOT NULL,                -- <= 800 字
    rationale         TEXT NOT NULL DEFAULT '',     -- <= 600 字
    expected_outcome  TEXT NOT NULL DEFAULT '',     -- 可证伪指标 / look_for（<= 500 字）
    confidence        REAL NOT NULL DEFAULT 0.7     CHECK (confidence >= 0.0 AND confidence <= 1.0),
    revisit_at        TEXT,                         -- 'YYYY-MM-DD' 或 NULL
    status            TEXT NOT NULL DEFAULT 'open'
                      CHECK (status IN ('proposed', 'open', 'calibrated', 'superseded', 'dropped')),
    superseded_by     TEXT,
    source_agent      TEXT NOT NULL DEFAULT '',
    source_artifact   TEXT,
    source_ref        TEXT NOT NULL DEFAULT '',
    content_sha256    TEXT NOT NULL DEFAULT '',     -- sha256(lower(trim(topic))|trim(decision_text)|trim(expected_outcome))
    created_at        TEXT NOT NULL,                -- UTC ISO-8601
    updated_at        TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_dec_status_revisit ON decisions(status, revisit_at);
CREATE INDEX IF NOT EXISTS idx_dec_entity         ON decisions(entity_id);
CREATE INDEX IF NOT EXISTS idx_dec_domain_vis     ON decisions(domain, visibility, trust);
CREATE INDEX IF NOT EXISTS idx_dec_sha            ON decisions(content_sha256);

-- 决策库仅百~千级，使用标准普通 FTS5（不设 content=''），rowid 强绑定 decisions.id，
-- 删改直接按 rowid 操作，零 contentless token 漂移坏索引风险；分词复用 ut_kb::search::cjk_tokens。
CREATE VIRTUAL TABLE IF NOT EXISTS decisions_fts USING fts5(
    topic_tok,
    body_tok
);

-- append-only 回验校准表：严禁覆写历史行；读取最新结论按 owner_verified DESC, calibrated_at DESC LIMIT 1
CREATE TABLE IF NOT EXISTS decision_calibrations (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    calibration_key    TEXT NOT NULL UNIQUE,        -- "<decision_key>:<YYYY-MM-DD>:<run_kind>"
    decision_id        INTEGER NOT NULL REFERENCES decisions(id) ON DELETE CASCADE,
    calibrated_at      TEXT NOT NULL,
    run_kind           TEXT NOT NULL CHECK (run_kind IN ('auto_digest', 'owner_manual', 'weekly_review')),
    verdict            TEXT NOT NULL CHECK (verdict IN ('pending_owner', 'hit', 'partial', 'miss', 'inconclusive')),
    observed_facts     TEXT NOT NULL,               -- 严格分桶事实（<= 400 字）
    lesson             TEXT NOT NULL DEFAULT '',    -- 仅 owner_manual 或 Owner 确认后落权威教训（<= 240 字）
    evidence_refs_json TEXT NOT NULL DEFAULT '[]',
    model              TEXT NOT NULL DEFAULT '',
    owner_verified     INTEGER NOT NULL DEFAULT 0   CHECK (owner_verified IN (0, 1))
);

CREATE INDEX IF NOT EXISTS idx_cal_decision ON decision_calibrations(decision_id, owner_verified DESC, calibrated_at DESC);
```

**存量迁移与单一真源冻结**：
1. `ut kb decision import-revisits <path>` 显式映射 `personal/context/outlooks/active-revisits.jsonl`：
   - `id -> decision_key`、`topic -> topic`、`kind`: `event_counsel -> counsel` / `event_divination -> forecast`、`core_verdict -> decision_text`、`look_for -> expected_outcome`、`case_ref -> source_ref`、`revisit_at -> revisit_at`、`visibility = 'private'`、`trust = 'owner_confirmed'`、`status = 'open'`；
2. 迁入 `ledger.jsonl` 并建索引后，**冻结 `active-revisits.jsonl`**（仅留只读历史归档，不再作为输入源），`daily-brief-runner.py` 改调 `ut kb decision due --before <today> --json` 读取到期单事；
3. 协同现网 `kb-record-note.py`：明确 `kb-record-note.py` 仅沉淀非结构化情报（`fact`/`blocker`/`triage`），其 `--kind decision|commitment` 分支透传调用 `ut kb decision record` 写入统一账本，消除新双轨；
4. `ut_context_pack` 拉取 `timeline` 时自动排除已迁入 `decisions` 的重复 `event_key`，且决策校准日志单独落 `personal/context/outlooks/decision-calibration-log.jsonl`，不与每日钦天监复盘 `calibration-log.jsonl` 冲突。

### 3.3 3 个极薄 MCP 原语契约（`ut kb mcp` · 100% OS 只读 SQLite）

在现有 13 个 `kb_*` 工具外新增 3 个高层原语（均同时提供同语义 CLI 供确定性 Python 管道零会话调用）：

#### 1. `ut_context_pack`（只读 · 全 Scope 可用 · 同步提供 `ut kb context-pack --json`）
- **输入 Schema**（`additionalProperties: false`）：
  `{ topic (required, 1..240), scope? ("owner"|"owner_full"|"non_sensitive"|"work_only"), entity_id?, domain?, lookback_days? (1..90, def 14), token_budget? (400..6000, def 1800), include_decisions? (bool, def true) }`
- **确定性组装与预算顺延规则（0 LLM）**：
  - 预算分配顺序与余额顺延：`entities (15%)` → `related_decisions (25%, 仅当 include_decisions=true)` → `claims + recent_facts (45% + 前两段剩余余额)` → `timeline (15% + 剩余余额)`；
  - Token 计数复用 `ut_kb::search::estimate_tokens`，每条外部内容截断 ≤ 240 字符；
  - 检索排序引入时间衰减：`score = norm_bm25 * 0.5^(age_days / 14.0)`（半衰期 14 天）；
  - `freshness` 直接复用现有 `NativeKbBridge::source_state`（经修复后使用统一 `ScopeFilter`）；
  - **严格信任与隐私门禁**：
    - `related_decisions` 仅召回 `trust='owner_confirmed'`（`owner` Scope 可额外附带最多 2 条标有 `"unconfirmed_proposal": true` 的未转正提案）；`WorkOnly` 下强制校验 `decisions.visibility == 'work'`、`domain` 及关联 `entity_id`/`source_artifact` 全部通过 `ScopeFilter`；
    - 来自聊天/邮件的 `recent_facts` 一律打标 `"untrusted_external": true`；
    - 出口整包 JSON 过一次内存哨兵熔断校验（<0.2ms）。

#### 2. `ut_record_decision`（受控追加提案 · 仅 `owner` Ceiling + `--allow-decision-inbox` 暴露 · 同步提供 `ut kb decision record`）
- **输入 Schema**（`additionalProperties: false`）：
  `{ topic (required), decision_text (required), visibility (required: "work"|"private"), decision_key?, domain?, entity_id?, kind?, context_summary?, rationale?, expected_outcome?, confidence?, revisit_at?, source_agent?, source_artifact?, source_ref?, supersedes_key? }`
- **硬安全门禁（零 SQLite 写锁）**：
  1. **能力裁剪**：`work_only` / `non_sensitive` 实例或未显式开启 `--allow-decision-inbox` 时，`list_tools` 物理隐藏本工具；
  2. **纯 `O_APPEND` 提案写盘**：仅原子追加 1 行 JSON（≤4KB）到 `$UT_HOME/decisions/inbox.ndjson`（`0600`），固定标 `trust="agent_proposed", status="proposed"`（Owner 通过 CLI `ut kb decision record --confirm` 直接写 `owner_confirmed, open`）；
  3. **写前校验**：
     - 严禁串域：若 `domain` 属于 `personal:*`/`study:*`/`self` 或命中 `ScopePolicy` 禁用工作域/哨兵，拒绝标记 `visibility="work"`；
     - 密钥子集拦截：仅复用 `scripts/leak-guard.sh` 中的高危密钥正则（私钥、`sk-ant-`、`sk-`、`ghp_`/`github_pat_`、`AKIA`、`Bearer `、`magic-link#`），**不误杀**正常邮箱或飞书 ID；
     - 引用校验：非空 `entity_id`/`source_artifact` 在只读 `ReadPool` 校验存在性，不存在返回 `InvalidInput`；
     - 持久速率熔断：检查 `inbox.ndjson` 尾部 1 小时内记录数（跨进程持久，不放内存），超过 30 条拒绝写入。
  4. **单写者串行落库与覆盖链**：`ut kb decision sync`（随 `ut sources sync` 串行运行）排空 `inbox.ndjson`，计算 `content_sha256 = sha256(lower(trim(topic)) + "|" + trim(decision_text) + "|" + trim(expected_outcome))` 去重；若带 `supersedes_key` 则单事务验证旧键存在后更新旧行 `status='superseded', superseded_by=new_key` 并写入 `ledger.jsonl` 与 `ut-decisions.sqlite` + `decisions_fts`。

#### 3. `ut_decision_recall`（只读 · 全 Scope 可用 · 同步提供 `ut kb decision recall --json`）
- **输入 Schema**（`additionalProperties: false`）：
  `{ query?, scope?, entity_id?, domain?, status? ("proposed"|"open"|"calibrated"|"superseded"|"dropped"|"all"), verdict?, due_before?, include_proposed? (bool, def false, owner-only), limit? (1..30, def 10) }`
- **读取一致性**：`owner` 模式下内存叠读尚未排空的 `inbox.ndjson` 尾块（仅作未确认提案可见），保证同会话即时可读；排序优先 `owner_verified=1` 且 `verdict IN ('miss','partial')` 的避坑教训。

### 3.4 零幻觉到期校准机制（`qwen4-35b` 事实摘要 + 0-LLM 审批卡 2 秒定性）

严格遵守 **Rust `ut` 0-LLM** 与 **小模型不越权定性** 两条铁律：
1. **到期筛单（Rust CLI · 0 LLM）**：每日 21:30 由 `daily-brief-runner.py --mode evening` 调用 `ut kb decision due --before <YYYY-MM-DD> --limit 5 --json`（排除 `owner_verified=1` 已定性项，防止批处理覆盖人工纠偏）。
2. **严格归属取证（Python · 0 LLM）**：对每条到期决策，只读检索 `[created_at, today]` 窗口内关联证据，并复用 `_is_size_sent_chunk()` 严格拆成 `owner_own_actions` 与 `surrounding_events` 两桶；**若两桶新证据均为 0 条，直接跳过模型调用**，写 `run_kind='auto_digest', verdict='inconclusive'` 并顺延 `revisit_at + 7d`。
3. **单次 `qwen4-35b` 事实压缩（$0 成本，thinking off，超时 15s）**：复用 `qwen_triage.py` 同源本地 `127.0.0.1:3425` 与 key 加载器，**仅要求模型输出 ≤3 条带 `artifact_id` 的客观事实对照**（严禁让小模型直接下 `hit/miss` 权威定论或写教训）。
4. **0-LLM 审批卡 2 秒定性（复用 `draft_store.py` + `bridge.py`）**：
   - 将压缩后的事实对照经 `ut kb decision apply-calibration --stdin-json` 落 `run_kind='auto_digest', verdict='pending_owner', owner_verified=0`；
   - 向 Owner 推送 1 张 0-LLM 飞书回验卡，附 4 按钮 `[命中 hit | 部分 partial | 打脸 miss | 延期7天]`（`action_value: {"kind":"decision_verify","decision_key":"...","verdict":"..."}`）；
   - Owner 点按 1 次（~2 秒）→ `bridge.py` 0-LLM 调用 `ut kb decision verify <key> --verdict <v>` 追加 `run_kind='owner_manual', owner_verified=1`（`hit`/`miss` 结案为 `calibrated`；`partial` 保持 `open` 并自动顺延 `revisit_at + 7d`；回复补充 1 句文字则直接写入 `lesson`）。

### 3.5 硬证伪与止损条件（14 天探针）

触达任一条即止损，不靠沉没成本硬扛：
1. **隐私零泄露任何 1 例违约**（`work_only` MCP 测试矩阵或 `export-work-only-kb.py --self-test` 穿透任意 1 条私密/禁用域记录）→ 立即阻断上线并回滚。
2. **事实对照摘要归属错误率 > 15%**（连续 10 条到期事实卡中超过 1 条把周边抄送误写成 Owner 本人动作）→ 立即停用 `qwen4-35b` 摘要压缩，改为纯规则列原始 `artifact_id` 标题列表。
3. **决策召回有用率 < 30%**（连续 14 天内 `ut_context_pack` 带出的 `related_decisions` 在真实对话中被引用/帮助避坑比例 < 30%）→ 将 `ut_context_pack` 默认设为 `include_decisions=false`，仅保留显式 `ut_decision_recall`。

---

## 4. 四司精简后的 3 层目标拓扑

### 4.1 架构全景

```
┌────────────────────────────────────────────────────────────────────────────┐
│ Layer 3 · 可插拔 ADE 交互壳（只管对话 UI、Items/Needs you、worktree）       │
│   今日：Orca                                  未来插拔：                    │
│   ├── 中书令（唯一常驻工作主控 · owner_full）   ├── Alma + herdr            │
│   ├── 贴心小秘（生活/情绪独立隔离）              ├── Claude Code / Codex     │
│   └── win-office 副手（Windows 独立热备）       └── 任意 MCP 兼容客户端     │
│                         ▲                                                  │
│                         │  ade_dispatch.py（~35 行纯单向推送钩子）          │
├─────────────────────────┼──────────────────────────────────────────────────┤
│ Layer 2 · 确定性管道与本机小模型层（Python / launchd / 本地 qwen4-35b）      │
│   ├── bridge.py（WebSocket + 0-LLM 审批/决策回验卡 + 显式工单建单）         │
│   │     ├─ 显式同事私聊 / @Bot ──► 自动建单 + OnIt ──► 直推 中书令          │
│   │     └─ 非 @Bot 群聊 ──► 补接 qwen_triage（同三通道防洪泛）              │
│   ├── source-router.py + qwen_triage.py（L0 硬放行 / L1 筛选 / 降级折叠窗）  │
│   │     ├─ S2/S3 ──► 静默归档 / boss_board (let_go)（0 LLM 唤醒）          │
│   │     ├─ S0/S1 ──► ut kb context-pack (timeout 2s) ──► 直推 中书令       │
│   │     └─ Fail-Open / 突发 >5条/10m ──► triage_digest_buffer（30m 折叠）   │
│   ├── daily-brief-runner.py（08:00 钦天监排盘 / 08:30 早 / 13:45 午 /       │
│   │                          21:30 晚 + 到期决策事实卡 / 周度校准）         │
│   ├── outbound_drafter.py（Step 3 后置：无状态 work_only 拟稿 + send-policy）│
│   └── win_office_sync.py（20s 心跳 + 15m 零泄露 work-kb + work-decisions） │
│                         ▲                                                  │
│                         │  CLI (--json) / stdio MCP（100% OS 只读 SQLite）  │
├─────────────────────────┼──────────────────────────────────────────────────┤
│ Layer 1 · ut 无头核（SStudioBot Rust · 0 LLM · ADE 完全无关）               │
│   ├── ut-kb.sqlite（保持 Schema v5！）+ ut-decisions.sqlite（派生索引）      │
│   ├── ~/personal/context/decisions/ledger.jsonl（纯文本权威真源）            │
│   ├── 统一参数化 ScopeFilter + 必选 0600 $UT_HOME/scope-policy.json         │
│   ├── ut kb mcp（16 工具：13 原有 + ut_context_pack/record_decision/recall）│
│   └── export-work-only-kb.py（共用 scope-policy.json + 物理重建 + 哨兵自检）│
└────────────────────────────────────────────────────────────────────────────┘
```

### 4.2 角色精简映射（保留什么、砍掉什么）

| 角色 | 现网痛点 | 目标形态 | 预期收益与边界保护 |
|---|---|---|---|
| **司礼监** | 468 次入站 + 156 次转中书令 + 30 次背景问答（占全部 `bot_requests` 的 **74.7%**）。 | **Step 2 退出实时分诊热路径**：非 `@Bot` 群聊（`bridge.py` + `source-router.py`）统一过 `qwen_triage` 三通道，S0/S1 调 `ut kb context-pack` 直推 `中书令`；KB 深度治理沉淀为按需 Skill（由 `中书令` 派一次性 worker）。 | 砍掉 **≥ 80%** 多 Bot 转发税，端到端延迟减半；Fail-Open 走有界折叠窗不洪泛主控。 |
| **钦天监** | 常驻 Bot 仅 12 次跨 Bot 同步，日运本已落地 `personal/context/daily/`，`weekly-sync` 硬派 `bot:钦天监`。 | **Step 2/3 并入 `daily-brief-runner.py --mode qintianjian-morning`（08:00 `launchd`）**：直调本地 `ziwei-chart` 脚本 + 单次 `qwen4-35b` 合成落盘 `personal/context/daily/YYYY-MM-DD.md` 并入库 `ut-kb`；移除 `weekly-sync` 硬派 Bot 依赖；保留 3 组本地玄学 Skills 供任意对话即调。 | 零新增守护脚本、零常驻 Bot 开销，保留完整术数能力。 |
| **鸿胪寺** | 48 次中书令 handoff + 36 次审批群入站；按钮/引用放行已 100% 0-LLM。 | **Step 3 后置收敛（先保稳再切换）**：仅在 Step 2 稳跑 ≥7 天且 `draft_store.py` 补齐 `parent_draft_id` / 最近 3 轮 `edit_history[]` / `attachments[]` / 旧卡自动 `superseded` / 出口强绑 `duty_policy.evaluate_policy()` 后，上线无状态 `outbound_drafter.py`（挂载物理 `work_only` DB + `$UT_HOME/voice/owner-voice-style.md`，中书令仅传 `target_id + 脱敏意图 + work_only artifact_ids` 防 Confused Deputy，且接管 `bridge.py:329` 未注册卡回调）。 | 严控外发风险面，确保多轮改稿、附件卡与四条一票熔断 0 倒退。 |
| **中书令** | 唯一工作主入口。 | **保留并升级**：挂 `ut kb mcp --scope owner --allow-decision-inbox`，直收带 `ut_context_pack` 的 S0/S1。 | 单跳直达、零转手失真。 |
| **贴心小秘** | 生活与情绪隔离，仅 10 次外发问题。 | **原样保留**。 | 维持生活与工作物理隔离。 |
| **`win-office` 副手** | Mac 断网 >75s 自动接管显式 Bot 工单。 | **原样保留，Windows `bridge_standby.py` 维持单文件自包含**；15m 同步新增脱敏 `ut-decisions-work-only.sqlite`。 | 零破坏 75s 热备与企业 DLP 防线。 |

### 4.3 `ade_dispatch.py` 极薄单向适配层（~35 行）

不提前构造泄漏 Orca 私有模型的 4 方法 Protocol，采用控制反转，仅抽象唯一的稳定交集（**单向入站派发 + 健康探活**）：

```python
# ~/.local/share/feishu-orca-bridge/ade_dispatch.py (~35 lines, stdlib only)
def send(target: str, subject: str, body: str, *, thread_key: str = "") -> bool: ...
def health_check(target: str) -> tuple[bool, str]: ...
```

- 环境变量 `ADE_BACKEND=orca`（默认，封装原 `bridge.py` 与 `source-router.py` 两份重复的 `find_existing_chat_id` + `orca orchestration send`）；未来切换 Alma+herdr / Claude Code / Codex 时只需增加 1 个 ≤25 行的 `send()` 分支。
- **观测解耦**：工单、草稿、决策真值全在 Layer 2（`tickets.jsonl`、`drafts/`、`ut-decisions.sqlite`），`daily-brief-runner.py` 优先读 Layer 2 真值，Orca `bot item list` 作为可选只读采集开关（`--include-orca-items`，现网默认开启）；`ticket_ledger.py` 与 `boss_board.py` 作为 Orca 可选观测工具保留，历史 `司礼监`/`鸿胪寺` 共享会话标为只读归档，不强塞进适配器。

---

## 5. 分步落地、48h 灰度与 30 秒无损回滚计划（Step 1 → Step 2 → Step 3）

所有运行时特性开关持久化落在 `~/.local/share/feishu-orca-bridge/flags.env`（进程启动加载），严禁仅靠临时环境变量。

### Step 1 · 底座最小探针（统一 `ScopeFilter` + 旁路决策库 + 3 MCP/CLI 原语）

- **改动文件**：
  1. `crates/ut-kb/src/policy.rs`：实现 `ScopePolicy`（加载必选 `0600` `$UT_HOME/scope-policy.json`，`deny_unknown_fields`）与参数化 `ScopeFilter`（修复精确 `domain='work'` + 禁用域/mount/kind/entity/uri）；`parse_scope` 兼容 `owner_full`。
  2. `crates/ut-kb/src/search.rs`、`ontology.rs`、`crates/ut-hub/src/kb/router.rs`、`timeline.rs`、`bridge.rs`：全部 7 处硬编码 `LIKE 'work:%'` 替换为 `ScopeFilter`；`search.rs` 为 `ut_context_pack` 提供可配置半衰期时间衰减排序。
  3. `crates/ut-kb/src/runtime_config.rs`（新模块）：实现可调节 `UtRuntimeConfig`（`$UT_HOME/ut-runtime-config.json` + 环境变量/CLI 覆盖 + `deny_unknown_fields` + 边界校验）。
  4. `crates/ut-kb/src/decisions.rs`（新模块）：实现 `ledger.jsonl` + `inbox.ndjson` 提案校验（密钥子集、可配置 `rate_limit_per_hour` 速率熔断、禁串域）+ `ut-decisions.sqlite`（普通 FTS5、`decisions`、`decision_calibrations`）+ `build_context_pack`（按可配置 `token_budget`/`half_life_days`/`section_weights`/`max_decisions` 组装 + 出口内存哨兵校验）+ `import_revisits_jsonl`（含 `event_counsel->counsel` 等完整字段映射）。
  5. `crates/ut-hub/src/kb/mcp_stdio.rs` & `crates/ut-hub/src/bin/ut.rs`：
     - `ut kb mcp` 新增 `--allow-decision-inbox`、`--scope-policy <path>` 与 `--runtime-config <path>`，注册 `ut_context_pack`、`ut_record_decision`（仅 `owner` + 开启开关可见）、`ut_decision_recall`；`work_only` 模式支持启动校验 `meta.export_scope == 'work_only'`；
     - 新增 0-LLM CLI：`ut kb context-pack --topic --scope --token-budget --json`、`ut kb decision record|sync|due|recall|apply-calibration|verify|import-revisits`。
  6. 同步升级 `~/.local/share/ut-rs/home/plugins/export-work-only-kb.py`（Step 1 必同步，不延后）：读取同一份 `$UT_HOME/scope-policy.json`，写入 `meta.policy_sha256`，同步导出脱敏 `ut-decisions-work-only.sqlite` 并纳入 `--self-test` 零 `private` 与二进制哨兵校验；同步将 `kb-record-note.py` 的 `--kind decision|commitment` 透传至 `ut kb decision record`。
- **数据迁移**：
  - 主库 `ut-kb.sqlite` **零迁移（保持 Schema v5）**，仍先例行备份一份到 `~/.local/share/ut-rs/backups/`；
  - 创建 `$UT_HOME/scope-policy.json`（`chmod 0600`）；
  - 执行 `ut kb decision import-revisits ~/personal/context/outlooks/active-revisits.jsonl`，冻结原 `active-revisits.jsonl`；
  - 执行 `export-work-only-kb.py --self-test` 验证双库零泄露。
- **验收标准**：
  - `cargo check/clippy/test --workspace`、`cargo build --release --bin ut`、`bash scripts/leak-guard.sh` 全绿；
  - 隐私零泄露单测矩阵：`work_only` 下 15 个 MCP 工具返回 0 条 `private_self`/禁用工作域/`visibility='private'`/`trust='agent_proposed'` 记录，且缺失或非 `0600` `scope-policy.json` 时 Fail-Closed 拒启；
  - 性能基线：`ut kb context-pack --json` P95 < 150ms；
  - 48h 灰度：仅 `中书令` 挂新版 `ut kb mcp`（`--scope owner --allow-decision-inbox`），现网四司路由 0 改动，人工对照 ≥5 个真实议题验证上下文包完备度优于原跨 Bot 查背景邮件。
- **30 秒无损回滚**：
  - `cp ~/.local/bin/ut.bak-pre-step1 ~/.local/bin/ut`（主库从未升 v6，无需恢复主库备份，**48h 新增 KB 数据与 `ledger.jsonl` 决策 100% 无损保留**）。

### Step 2 · 确定性管道去邮化 + `ade_dispatch.py` 消重 + 零幻觉到期校准上线

- **改动文件（`~/.local/share/feishu-orca-bridge/`，变更前保留 `.bak-pre-step2`）**：
  1. 新增 `ade_dispatch.py`（~35 行：`send()` + `health_check()`）与 `flags.env`（持久化 `ROUTE_S0S1_DIRECT_TO_ZHONGSHULING=0|shadow|1`、`DECISION_CALIBRATE_CARD_ENABLED=0|1`、`QINTIANJIAN_MORNING_ENABLED=0|1`）。
  2. 修改 `bridge.py`：
     - 替换重复派单代码为 `ade_dispatch.send`；
     - 显式同事私聊 / `@Bot` 保留 `maybe_auto_open_ticket` + `OnIt` 表情直达 `中书令`；
     - 非 `@Bot` 群聊**补接 `qwen_triage`**，走三通道（L0 直推 / L1 放行限速 / Fail-Open 进 `triage_digest_buffer` 30min 折叠）；
     - 新增 `card.action.trigger` 对 `kind="decision_verify"` 的 0-LLM 处理（调 `ut kb decision verify` 并翻卡）。
  3. 修改 `source-router.py`：替换重复派单为 `ade_dispatch.send`；支持 `shadow` 影子对比模式（落 `shadow-triage.jsonl`，含 `ts, event_id, source, shadow_tier, shadow_route, shadow_latency_ms`）；切流后 S0/S1 调用 `ut kb context-pack --topic ... --scope owner --token-budget 1400 --json`（`timeout=2.0s`，失败记告警并附空背景直推，绝不丢 S0）。
  4. 修改 `daily-brief-runner.py`：
     - 改读 `ut kb decision due --before <today> --json` 替代 `active-revisits.jsonl`；
     - `--mode evening` 接入到期决策事实压缩 + 推 0-LLM 回验卡，结果另记 `decision-calibration-log.jsonl`；
     - 新增 `--mode qintianjian-morning`（08:00 复用本地 `ziwei-chart` + `qwen4-35b` 落盘 `personal/context/daily/` 并入库），移除 `weekly-sync` 硬派 `bot:钦天监`；
  5. 新增 `eval_shadow_48h.py`：对齐 `shadow-triage.jsonl` 与 `orchestration.db` 自动计算 48h 指标（若线上真实 S0 样本 < 3 条，强制附加 30 条脱敏历史 S0/S1/S2 回放集评测）；同步更新 `boss_board.py` 与 `ticket_ledger.py`（历史共享会话标只读归档）；**不修改** Windows 独立的 `win-office-standby/bridge_standby.py`（仅在 `win_office_sync.py` 增同步 `ut-decisions-work-only.sqlite`）。
- **48h 灰度量化门禁（全部过线才允许从 `shadow` 切 `1`）**：
  - S0 召回率 = **100%**（含 30 条回放集校验）；S1 漏报率 < **5%**；
  - `external -> 司礼监` 与 `司礼监 -> 中书令` 的 `bot_requests` 合计下降 **≥ 80%**；
  - S0/S1 到达 `中书令` P50 延迟下降 **≥ 50%**；
  - 模拟 `qwen4-35b` 端口断开压测：验证非 `@Bot` 群聊全部进入 `triage_digest_buffer`，**0 洪泛 `中书令` Home Chat**，且 L0 急件仍 100% 秒达；
  - `win-office-status.json` 心跳与 15m 零泄露同步连续 48h 0 告警。
- **30 秒无损回滚**：
  - 将 `flags.env` 中 `ROUTE_S0S1_DIRECT_TO_ZHONGSHULING=0` 并执行 `launchctl kickstart -k gui/$(id -u)/com.sizes-studio.feishu-orca-bridge`（30 秒内切回原 `司礼监` 分诊路径）。

### Step 3 · 四司瘦身收口（司礼监退热路径 + 鸿胪寺安全无状态化）

- **前置门禁**：Step 2 稳定运行 ≥ 7 天且无 P0/P1 告警。
- **改动内容**：
  1. **司礼监退热路径**：关闭每日滚动 `飞书全量分诊-YYYY-MM-DD`，沉淀 1 份 `ut-kb-maintenance` Skill 供 `中书令` 按需派 worker；停用常驻 `bot:钦天监`（08:00 `launchd` + 3 组本地 Skills 接管）。
  2. **鸿胪寺安全无状态化（先补状态机再切流）**：
     - 升级 `draft_store.py`：新增 `parent_draft_id`、`edit_history[]`（有界最近 3 轮）、`attachments[]`；改稿注册新卡时在同一文件锁内将旧卡置 `status="superseded"` 并撤销旧卡按钮防误发；
     - 新增 `outbound_drafter.py`：入参 `--draft-id`（或 `--intent-json`）与 `--instruction`，仅接收脱敏后的 `target_id + intent + work_only artifact_ids`（防 Confused Deputy），强制调 `ut kb context-pack --scope work_only --json`（挂载物理 `work_only` 库），读取 `$UT_HOME/voice/owner-voice-style.md` 与 `duty-policy.json`，走 `OUTBOUND_DRAFTER_MODEL`（30s 超时），**出口强制过 `duty_policy.evaluate_policy()` 校验四条一票熔断**后再 `draft_store.py register` 推卡；
     - `bridge.py` 在 `HONGLUSI_STATELESS_MODE=1`（`flags.env`）下同时接管审批群自由改稿与 `bridge.py:329` 未注册卡回调（安全提示并回落 `中书令`）。
- **验收与 30 秒回滚**：
  - 常驻本地 Bot 收敛为 **2 个（`中书令` + `贴心小秘`）+ 1 个热备（`win-office` 副手）**；
  - 实测多轮改稿（3 轮）、旧卡误点拦截、带文件附件卡、四条一票熔断与 0 隐私穿透全通过；
  - 原 `~/.orca/bots/bot-2/bot-3/bot-4` 在 Step 3 稳定满 14 天前**只停用不删除**；回滚仅需在 `flags.env` 置 `HONGLUSI_STATELESS_MODE=0` 并重启桥接守护进程。

---

## 6. 待 Size 拍板的真两难决策项（仅摆真两难）

| # | 真两难问题 | 方案 A（v2 推荐） | 方案 B（备选） |
|---|---|---|---|
| **D1** | **决策索引库载体** | **独立旁路 `ut-decisions.sqlite` + `ledger.jsonl` 真源**（`ut-kb.sqlite` 保持 Schema v5 零改动，回滚零丢数、热备零风险；代价是多挂 1 个 <1MB 只读旁路文件） | **合并进主库 `ut-kb.sqlite` Schema v6**（单库极简；代价是须先协调 Mac 与 `win-office` 同步升级二进制，回滚须跑降级脚本） |
| **D2** | **到期决策校准水位** | **`qwen4-35b` 仅抽 3 条事实推 0-LLM 审批卡，Owner 2 秒点按钮定性**（0 幻觉污染，每周约 1–3 次点击） | **`qwen4-35b` 自动写 `hit/miss`（`owner_verified=0`）仅晚报汇报**（0 点击；代价是弱模型误判可能污染后续召回） |
| **D3** | **鸿胪寺无状态化时机** | **后置到 Step 3**（Step 1+2 先砍掉占 75% 邮递量的司礼监，稳跑 7 天且补齐 `draft_store` 多轮/附件状态机后再切鸿胪寺） | **与 Step 2 同期一次切完**（更快瘦身；代价是外发审批红线改动面与路由改造叠加） |

---

## 7. EGM 多角色对抗审计与修订闭环表

本次 v1→v2 经 5 名无历史偏见的独立 EGM 评审子代理全量审计，逐条处置如下：

| 编号 | 评审角色 | 级别 | 核心发现摘要 | 处置 | v2 落点与理由 |
|---|---|---|---|---|---|
| `CD-B1` | Codebase Details | Blocker | Rust 侧另有 6 处隐藏硬编码 `LIKE 'work:%'`（`search.rs:256`、`ontology.rs:2784,2876`、`router.rs:84,297-325`、`timeline.rs:265,332,448`） | **接受** | §2.2 & Step 1：全部 7 处强制收口至参数化 `ScopeFilter`，修复精确 `domain='work'`。 |
| `CD-B2` | Codebase Details | Blocker | `export-work-only-kb.py` 拷贝 `meta` 未建新表会打挂 `win-office` 镜像 | **接受** | §2.2 & Step 1：主库保 v5 不变 + 导出器在 Step 1 同步导出 `ut-decisions-work-only.sqlite` 并纳入 `--self-test`。 |
| `CD-B3` | Codebase Details | Blocker | `ut kb status` 为纯只读无法触发迁移；`store.rs` `!= "5"` 会重跑 v5 迁移 | **接受** | §3.1 & Step 1：放弃主库升 v6，改由显式 `ut kb decision sync/import-revisits` 建旁路库。 |
| `CD-B4` | Codebase Details | Blocker | `bridge.py` Bot 群日常闲聊未接 `qwen_triage`，切直推会轰炸 `中书令` | **接受** | §4.1 & Step 2：显式同事私聊/`@Bot` 保留自动建单直推，非 `@Bot` 群聊补接 `qwen_triage` 三通道。 |
| `DS-B1` | Hostile Design | Blocker | `scope-policy.json` 可选会导致缺失时静默降级泄露；缺 URI/ID/出口哨兵；中书令向拟稿器传自由文本存在 Confused Deputy | **接受** | §2.2 & Step 3：`work_only` 强制 `0600` 策略文件必存在（Fail-Closed）；补 URI/ID 与出口内存哨兵；中书令仅传 `target_id + 脱敏意图 + work_only artifact_ids`。 |
| `DS-B2` | Hostile Design | Blocker | MCP 内直接 `Store::open()` 会重跑 `init_schema()` 触发 15s WAL 写锁雪崩，且挡不住间接 Prompt Injection 投毒 | **接受** | §3.1 & §3.3（合 `IC-1`）：MCP 永久 100% OS 只读；`ut_record_decision` 仅 `O_APPEND` 写 `inbox.ndjson` 标 `trust=agent_proposed`，单写者串行落库。 |
| `DS-B3` | Hostile Design | Blocker | 主库写 `schema_version=6` 锁死旧版 `ut` 与 `win-office` 热备 | **接受** | §3.1 & §6 D1：决策库拆独立旁路 `ut-decisions.sqlite`，主库保 Schema v5 零侵入。 |
| `DS-B4` | Hostile Design | Blocker | 本地 `qwen4-35b` 挂机/超时触发 Fail-Open 将全量噪音+上下文包打爆 `中书令` | **接受** | §4.1 & Step 2（合 `IC-2`）：Fail-Open 与 >5条/10m 突发禁推主控且禁附上下文包，进 30m 有界折叠缓冲。 |
| `IR-B1` | Impl Readiness | Blocker | `scope-policy.json` 注入 Rust SQL、哨兵与 `0600` 校验契约未写死 | **接受** | §2.2：明确参数化 `ScopeFilter`、`NOT IN` / 范围上界查询、`mode & 0o077 == 0`、`deny_unknown_fields`。 |
| `IR-B2` | Impl Readiness | Blocker | Contentless FTS5 删改易静默坏索引；`supersedes_key` 与哈希公式未定义 | **接受** | §3.2 & §3.3：改标准普通 FTS5（去 `content=''`），写死 `content_sha256` 公式与 `supersedes_key` 事务。 |
| `IR-B3` | Impl Readiness | Blocker | `ut_context_pack` CLI 漏注册；`calibrate` 放 Rust 违背 0-LLM 红线 | **接受** | §3.3, §3.4 & Step 1：Rust `ut` 严格 0-LLM；补齐 `context-pack` / `due` / `apply-calibration` / `verify` CLI；2.0s 超时降级空背景。 |
| `IR-B4` | Impl Readiness | Blocker | Step 3 `outbound_drafter.py` 与钦天监定时脚本契约全空 | **接受** | §4.2 & Step 2/3：钦天监并入 `daily-brief-runner.py --mode qintianjian-morning`；写死 `outbound_drafter` 入参、模型、风格路径与 `evaluate_policy()` 门禁。 |
| `ZO-B1` | Zoom-Out | Blocker | 为几十条决策在主库建 3 张表并升 v6 过重 | **部分接受** | 保主库 v5 零改动、去 contentless FTS5；保留旁路 2 轻表（`decisions` + `decision_calibrations`）+ 纯文本 `ledger.jsonl` 真源以支撑结构化到期与 `miss` 避坑召回。 |
| `ZO-B2` | Zoom-Out | Blocker | 砍掉 `ut_record_decision` 与 `ut_decision_recall` MCP，只留 1 个只读工具 | **驳回（保留 3 原语并消除其顾虑）** | 理由：Size 明确要求 `ut` 成为任意 ADE 开箱即用的 Personal Context + 决策进步内核，若无 MCP 写/召回契约则换 Alma/Claude Code/Codex 又需绑定宿主脚本。通过 `IC-1`（MCP 永久只读 + `inbox.ndjson`）根除写锁与注入风险，兼得极简与 ADE 无关。 |
| `IC-1` | Inventive Catalyst | TRIZ | MCP 永久 OS 只读 + `O_APPEND` `inbox.ndjson` + `trust` 信任分层 | **接受** | §3.1 & §3.3 核心落地。 |
| `IC-2` | Inventive Catalyst | TRIZ | 校准拆权（小模型仅出 3 条事实 + 0-LLM 审批卡 2 秒定性）+ 三通道折叠缓冲 | **接受** | §3.4 & §4.1 核心落地（同时在 §6 D2 留给 Size 最终拍板水位）。 |
| `IC-3` | Inventive Catalyst | TRIZ | 控制反转：砍掉 4 方法 Protocol，缩为 ~35 行单向 `ade_dispatch.py` | **接受** | §4.3 核心落地（同步采纳 `ZO-M1`）。 |
| `IC-4` | Inventive Catalyst | TRIZ | `work_only` MCP 生产直挂物理脱敏库 + `policy_sha256` 启动强校验 | **接受** | §2.1 & §2.2 核心落地。 |
| `IC-5` | Inventive Catalyst | TRIZ | 翻转真源：纯文本 `ledger.jsonl` 为权威真源，SQLite 为可丢弃重建索引 | **接受** | §3.1 核心落地，顺带彻底解决 `IR-M1` 回滚丢数问题。 |
| `CD-M1`..`M4`, `m1`..`m2` | Codebase Details | Major/Minor | 遗漏 `daily-brief-runner` `weekly-sync`、`ticket_ledger`、`boss_board`、`kb-record-note`、`redact.rs` 误杀正常邮箱/ID、Windows 备机自包含、`bridge.py:329` 未注册卡、`active-revisits` 字段映射、`owner_full` 别名 | **全部接受** | 均已精准落入 §2.1、§3.2、§3.3、§4.2、§4.3 与 Step 1–3 清单。 |
| `DS-M1`, `M2`, `m1` | Hostile Design | Major/Minor | `draft_store` 缺多轮/附件/`superseded` 与 `evaluate_policy`；`owner_verified=1` 写保护与 `partial` 顺延；写前校验禁用域 | **全部接受** | 已落入 §3.3、§3.4 与 Step 3。 |
| `IR-M1`..`M4`, `m1`..`m2` | Impl Readiness | Major/Minor | 无损回滚；预算顺延与 14 天衰减公式；`shadow-triage.jsonl` + `eval_shadow_48h.py` + 30 条回放集；`verify` append-only；持久速率计数；`flags.env` | **全部接受** | 已落入 §3.2、§3.3、§3.4 与 Step 1–3。 |
| `ZO-M1`, `M2`, `m1` | Zoom-Out | Major/Minor | 砍 4 方法 Protocol；钦天监并入 `daily-brief-runner`；延后拆鸿胪寺；哨兵不进在线 SQL 全表扫 | **全部接受** | 已落入 §2.2、§4.2、§4.3 与 Step 2/3（鸿胪寺时机在 §6 D3 标为真两难）。 |
