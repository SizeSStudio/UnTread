-- ut.db 首版表结构（v0.30，user_version = 1）。说明见 schema.md。
-- 空库起步（D12），不兼容旧 sbot.db。之后只做加法：加表、加列、加索引，每次 user_version 加一。
--
-- 开库时由 ut-hub 设置（不写进这里，因为 WAL 等是连接级 / 库级设置）：
--   PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000;
--   PRAGMA foreign_keys = OFF;   -- 关系由代码维护，见 schema.md「约定」
--   读连接另设 PRAGMA query_only = ON（G2）。
-- 约定：时间是毫秒整数；布尔是 0/1；枚举写在注释里不写 CHECK（例外：守底线的几条 CHECK，见 outbox、client_ops）；`_json` 列存 JSON 文本；
--       `_ref` 列存 `blob:<sha256>`；内部 ID（oc_ / ou_ / om_）只在 `_ref` 结尾的列里出现。

PRAGMA user_version = 1;

-- ============================================================ 0 基础

-- 主自己的小状态（任务序号、init 是否做过）。
CREATE TABLE kv (
  key        TEXT PRIMARY KEY,
  value_json TEXT NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;

-- 事件流的序号来源：只记「谁变了」，内容发送时现取（§触6.4）。保留 7 天。
CREATE TABLE change_log (
  seq    INTEGER PRIMARY KEY AUTOINCREMENT,
  ts     INTEGER NOT NULL,
  entity TEXT NOT NULL,      -- EntityKind：thread|run|input|item|approval|outbox|task|project|seat|device|node|waiting|progress|review
  ref    TEXT NOT NULL,      -- 实体 id
  op     TEXT NOT NULL       -- upsert|delete
) STRICT;
CREATE INDEX change_log_ts ON change_log(ts);

-- 写操作幂等：同设备同 client_op_id 重试拿到同一个结果；request_hash 不同回 client_op_reused。
-- 节点写入复用这张表，device_id = 节点，client_op_id = `<lane>:<attempt>:<seq>`。保留 30 天。
-- 明文回执不落库（底线 2）：PairInvite 的结果只存 `invite_already_issued`，重试时让我重新生成；
-- CHECK 兜底，主用紧凑 JSON 写，带明文链接的 `invite` 结果写不进来。
CREATE TABLE client_ops (
  device_id    TEXT NOT NULL,
  client_op_id TEXT NOT NULL,
  request_hash TEXT NOT NULL,
  result_json  TEXT NOT NULL CHECK (instr(result_json, '"kind":"invite"') = 0),
  seq          INTEGER NOT NULL,
  ts           INTEGER NOT NULL,
  PRIMARY KEY (device_id, client_op_id)
) STRICT;

-- ============================================================ 1 lane、run、时间线

-- 一条 lane = 一条线程（主对话、我开的线程、任务、动作输出、飞书镜像）。线程状态由 runs/inputs/approvals 算，不存。
CREATE TABLE lanes (
  id                  TEXT PRIMARY KEY,     -- console:main | th_<ms36><4hex> | task:<task_id> | act:<id> | feishu:dm:owner | feishu:chat:<n>
  kind                TEXT NOT NULL,        -- ThreadKind：main|general|task|action|feishu
  domain              TEXT NOT NULL,        -- work|personal（主对话 personal）
  title               TEXT,
  project_id          TEXT,
  role                TEXT NOT NULL,        -- RoleName
  agent_override_json TEXT,                 -- 我当场换的 agent，只对这条生效
  workdir_json        TEXT,                 -- WorkdirView
  task_id             TEXT,
  pinned              INTEGER NOT NULL DEFAULT 0,
  archived            INTEGER NOT NULL DEFAULT 0,
  created_by_device   TEXT,
  created_at          INTEGER NOT NULL,
  last_item_at        INTEGER
) STRICT;
CREATE INDEX lanes_project ON lanes(project_id, last_item_at);

-- lane 上每开一次 agent session 一行：attempt 单调，旧 attempt 晚到丢弃；原 session 不删，切回还能续接。
CREATE TABLE lane_sessions (
  lane         TEXT NOT NULL,
  attempt      INTEGER NOT NULL,
  epoch        INTEGER,                     -- 席位 lane 才有
  node_id      TEXT NOT NULL,
  agent_json   TEXT NOT NULL,
  slot         TEXT NOT NULL,               -- primary|fallback
  session_ref  TEXT,                        -- agent 返回的 session id，续接用
  opened_at    INTEGER NOT NULL,
  closed_at    INTEGER,
  close_reason TEXT,                        -- released|handoff|voided|failed|cancelled
  PRIMARY KEY (lane, attempt)
) STRICT;

-- 收件箱：先落库再 ack（§底1.2）。(source, source_msg_id) 去重。
CREATE TABLE inputs (
  id                INTEGER PRIMARY KEY AUTOINCREMENT,
  lane              TEXT NOT NULL,
  kind              TEXT NOT NULL,          -- user|timer|task_done|approval|outbox|review|patrol|system|feishu
  source            TEXT NOT NULL,          -- console|feishu|timer|task|outbox|…
  source_msg_id     TEXT NOT NULL,          -- 客户端 `<device>:<client_op_id>`；定时 `<timer_id>:<due_at>`
  origin_kind       TEXT NOT NULL,          -- owner|job|system|other
  origin_label      TEXT NOT NULL,
  device_id         TEXT,
  payload_json      TEXT NOT NULL,          -- 正文、附件 blob、turn 上下文
  status            TEXT NOT NULL,          -- received|processing|done|failed|dropped|withdrawn|interrupted
  run_id            TEXT,
  interject_applied INTEGER,                -- NULL 没试；0 = 下一轮带上；1 = 插进了
  not_before        INTEGER,                -- 等上游恢复时，这之前不取（§底4.3）
  ts                INTEGER NOT NULL,
  UNIQUE (source, source_msg_id)
) STRICT;
CREATE INDEX inputs_pending ON inputs(lane, status, ts);

-- 一个 run = lane 上跑的一轮。部分唯一索引在库里守住「一条 lane 同时一个 run」（DispatcherInbox）。
CREATE TABLE runs (
  id                TEXT PRIMARY KEY,       -- r_<ms36>_<6hex>
  lane              TEXT NOT NULL,
  attempt           INTEGER NOT NULL,
  epoch             INTEGER,
  origin_kind       TEXT NOT NULL,          -- 按 run 定，插话不升级（12 §3.2）
  origin_label      TEXT NOT NULL,
  role              TEXT NOT NULL,
  agent_json        TEXT NOT NULL,
  node_id           TEXT,
  roles_snapshot_id TEXT,
  status            TEXT NOT NULL,          -- RunStatus：starting|running|done|failed|stopped|interrupted|fenced
  side_effects      INTEGER NOT NULL DEFAULT 0,  -- 进发件箱、提审批、开任务时加一；重启时 >0 不自动重跑
  last_event_seq    INTEGER NOT NULL DEFAULT 0,  -- 节点事件 run 内 seq，<= 它的丢弃
  stop_reason       TEXT,
  snapshot_ref      TEXT,                   -- TurnEnded.snapshot：refs/ut/snap/<lane>/<epoch>/<n>（只在节点本地）
  snapshot_commit   TEXT,
  head_json         TEXT,                   -- TurnEnded.head（HeadState）：交接拼「没推的改动」、复核取 head 用
  started_at        INTEGER NOT NULL,
  ended_at          INTEGER
) STRICT;
CREATE UNIQUE INDEX runs_one_active ON runs(lane) WHERE status IN ('starting', 'running');
CREATE INDEX runs_lane ON runs(lane, started_at);

-- 时间线里库里别处没有的东西：一段回复、一次工具调用、计划、通知。进表前打码。
CREATE TABLE run_items (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  lane        TEXT NOT NULL,
  run_id      TEXT,
  node_item   TEXT,                         -- agent 侧的 item id
  kind        TEXT NOT NULL,                -- ItemKind：assistant|thought|tool|plan|notice
  status      TEXT NOT NULL,                -- streaming|done|failed|cancelled
  ts          INTEGER NOT NULL,
  ended_at    INTEGER,
  author_json TEXT,                         -- AgentSpec，「这段是谁干的」
  text        TEXT,                         -- 超过 16 KB 只留前 2 KB，全文进 body_ref
  truncated   INTEGER NOT NULL DEFAULT 0,
  body_ref    TEXT,
  tool_json   TEXT,                         -- ToolCallView（diff 只存统计，全文 body_ref）
  UNIQUE (run_id, node_item)
) STRICT;
CREATE INDEX run_items_lane ON run_items(lane, id);

-- ============================================================ 2 消息与事件

-- 从渠道读到的消息（飞书、邮件、issue 评论）。我的数据，进 FTS；切换时从飞书重读（D12）。
CREATE TABLE messages (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  surface       TEXT NOT NULL,              -- feishu|email|github|gitlab
  chat_ref      TEXT NOT NULL,              -- 群 / 私聊 / 邮件标签 / 仓库
  thread_ref    TEXT,
  msg_ref       TEXT NOT NULL,
  sender_ref    TEXT NOT NULL,
  sender_kind   TEXT NOT NULL,              -- owner|known|other|bot
  ts            INTEGER NOT NULL,
  text          TEXT NOT NULL,
  media_json    TEXT,
  raw_ref       TEXT,
  triage_status TEXT NOT NULL DEFAULT 'pending',  -- pending|done|skipped
  event_id      INTEGER,
  UNIQUE (surface, msg_ref)
) STRICT;
CREATE INDEX messages_chat ON messages(surface, chat_ref, ts);

CREATE VIRTUAL TABLE messages_fts USING fts5(
  text, content = 'messages', content_rowid = 'id', tokenize = 'trigram'
);
CREATE TRIGGER messages_fts_ai AFTER INSERT ON messages BEGIN
  INSERT INTO messages_fts(rowid, text) VALUES (NEW.id, NEW.text);
END;
CREATE TRIGGER messages_fts_ad AFTER DELETE ON messages BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, text) VALUES ('delete', OLD.id, OLD.text);
END;
CREATE TRIGGER messages_fts_au AFTER UPDATE OF text ON messages BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, text) VALUES ('delete', OLD.id, OLD.text);
  INSERT INTO messages_fts(rowid, text) VALUES (NEW.id, NEW.text);
END;

-- 每个源读到哪：断线恢复后从这里补拉（§6）。
CREATE TABLE source_cursors (
  surface      TEXT NOT NULL,
  chat_ref     TEXT NOT NULL,
  last_ts      INTEGER NOT NULL,
  last_msg_ref TEXT,
  updated_at   INTEGER NOT NULL,
  PRIMARY KEY (surface, chat_ref)
) STRICT;

-- 内部 ID → 显示名缓存。给我看的文字一律先解析成群名、人名（§6 验收 2）。可整张重建。
CREATE TABLE names (
  kind       TEXT NOT NULL,                 -- chat|person|account
  ref        TEXT NOT NULL,
  display    TEXT NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (kind, ref)
) STRICT;
CREATE INDEX names_display ON names(kind, display);

-- 事件账本：分拣出的「我会去追的事」（§读2）。闲聊不立。
CREATE TABLE events (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  source      TEXT NOT NULL,                -- feishu|email|github|gitlab|owner
  ref         TEXT NOT NULL,                -- 源里的定位，去重用
  chat_ref    TEXT,
  actor_ref   TEXT,
  kind        TEXT NOT NULL,                -- ask|decision|commitment|progress|risk|deadline|info
  level       TEXT NOT NULL,                -- fyi|watch|reply|decide
  summary     TEXT NOT NULL,                -- 只写确实发生的，用显示名
  link        TEXT,
  domain      TEXT NOT NULL,
  project_id  TEXT,
  state       TEXT NOT NULL,                -- open|seen|done|dropped
  done_at     INTEGER,
  done_by     TEXT,                         -- replied|approved|rejected|owner|owner@<surface>
  msg_ids_json TEXT NOT NULL DEFAULT '[]',
  created_at  INTEGER NOT NULL,
  UNIQUE (source, ref)
) STRICT;
CREATE INDEX events_open ON events(state, level, created_at);

-- ============================================================ 3 项目

-- 项目 = 一个工作区。存 ut-project.yaml 的解析结果：文件在节点（Mac）上，主（VPS）读不到原文件。
CREATE TABLE projects (
  id           TEXT PRIMARY KEY,            -- pj_<ms36><4hex>
  slug         TEXT NOT NULL UNIQUE,
  name         TEXT NOT NULL,
  node_id      TEXT,                        -- 目录在哪台节点
  root_path    TEXT NOT NULL,
  config_path  TEXT,                        -- 没有 ut-project.yaml 时为空
  config_hash  TEXT,
  config_json  TEXT,                        -- ProjectFile
  config_error TEXT,
  default_role TEXT NOT NULL DEFAULT 'main',
  created_at   INTEGER NOT NULL,
  updated_at   INTEGER NOT NULL,
  archived_at  INTEGER
) STRICT;

-- 文件里写的显示名 → 内部 ID 的绑定。重名时我选过一次就记住，这个选择查不回来。
CREATE TABLE project_bindings (
  project_id  TEXT NOT NULL,
  kind        TEXT NOT NULL,                -- chat|person|account
  display     TEXT NOT NULL,
  ref         TEXT NOT NULL,
  resolved_at INTEGER NOT NULL,
  PRIMARY KEY (project_id, kind, display)
) STRICT;

-- 巡检：每次一行，最近一条 ok 的 page_md 就是状态页；保留旧页用来算「差异」。
-- 保留 30 天，但每个项目最新一条 ok 不删（巡检停了状态页也还在，Q11）。
CREATE TABLE patrols (
  id                INTEGER PRIMARY KEY AUTOINCREMENT,
  project_id        TEXT NOT NULL,
  status            TEXT NOT NULL,          -- running|ok|failed|skipped
  run_id            TEXT,
  agent_json        TEXT,
  sources_read_json TEXT NOT NULL DEFAULT '[]',  -- SourceRead[]：这次读了哪些源（§6 验收 4）
  page_md           TEXT,
  summary           TEXT,
  error             TEXT,
  started_at        INTEGER NOT NULL,
  ended_at          INTEGER
) STRICT;
CREATE INDEX patrols_project ON patrols(project_id, started_at);

-- ============================================================ 4 发件箱与审批

-- 所有外发先成草稿（12 §3.3、§5.1）。发出的必须等于批准时锁住的哈希；一个审批最多发一次。
CREATE TABLE outbox (
  id               TEXT PRIMARY KEY,        -- ob_<ms36><4hex>
  project_id       TEXT,
  origin_lane      TEXT NOT NULL,
  origin_run       TEXT,
  origin_kind      TEXT NOT NULL,           -- owner|job|system|other
  origin_label     TEXT NOT NULL,
  outbound_id      TEXT,                    -- ut-project.yaml 里的渠道 id
  channel          TEXT NOT NULL,           -- ChannelKind
  target_ref       TEXT NOT NULL,           -- 内部 ID，不出主
  target_display   TEXT NOT NULL,
  identity         TEXT NOT NULL,           -- owner|bot
  confirm_required INTEGER NOT NULL,        -- identity = owner 时恒为 1（底线 1）
  body             TEXT NOT NULL,
  meta_json        TEXT NOT NULL DEFAULT '{}',  -- OutboxMeta：主题、抄送、回复哪条
  draft_version    INTEGER NOT NULL DEFAULT 1,  -- OutboxEdit 原地加一；旧版在 outbox_revisions
  content_hash     TEXT NOT NULL,           -- sha256(policy::outbox_preimage(identity, channel, target_ref, meta, body))
  approved_hash    TEXT,                    -- 批准时锁住；发送前校验 = content_hash；改稿清空
  approval_id      TEXT UNIQUE,
  status           TEXT NOT NULL,           -- OutboxStatus：queued_unsent|approved|rejected|sending|sent|failed|awaiting_auth|expired|unknown|invalidated
  preflight_json   TEXT,                    -- Preflight，只对其中 content_hash 那一版有效
  attempts         INTEGER NOT NULL DEFAULT 0,   -- 发送失败计数；等授权不算
  auth_waits       INTEGER NOT NULL DEFAULT 0,   -- 等授权次数，「等你」单独计
  idem_key         TEXT NOT NULL UNIQUE,    -- 渠道侧幂等键，补发沿用
  send_by          INTEGER,
  next_try_at      INTEGER,
  sent_ref         TEXT,
  error_json       TEXT,                    -- DeliveryError
  created_at       INTEGER NOT NULL,
  updated_at       INTEGER NOT NULL,
  sent_at          INTEGER,
  -- 底线 1：以我名义的一律要确认；要确认的，进了「批准及之后」的状态就必须有审批且哈希一致。
  CHECK (identity <> 'owner' OR confirm_required = 1),
  CHECK (confirm_required = 0
         OR status NOT IN ('approved', 'sending', 'sent', 'failed', 'awaiting_auth', 'unknown')
         OR (approval_id IS NOT NULL AND approved_hash = content_hash))
) STRICT;
CREATE INDEX outbox_status ON outbox(status, next_try_at);
CREATE INDEX outbox_project ON outbox(project_id, status);

-- 草稿每一版：谁改的、改成什么。发出内容的审计。
CREATE TABLE outbox_revisions (
  outbox_id     TEXT NOT NULL,
  draft_version INTEGER NOT NULL,
  body          TEXT NOT NULL,
  content_hash  TEXT NOT NULL,
  by_kind       TEXT NOT NULL,              -- agent|patrol|owner
  by_ref        TEXT,                       -- run_id 或 device_id
  ts            INTEGER NOT NULL,
  PRIMARY KEY (outbox_id, draft_version)
) STRICT;

-- 等我答的卡：外发确认、看一眼、问我、计划、复核结论。只认我答（node 角色答不了）。
CREATE TABLE approvals (
  id                TEXT PRIMARY KEY,       -- ap_<ms36><4hex>
  kind              TEXT NOT NULL,          -- ApprovalKind：send|glance|ask|plan|review
  status            TEXT NOT NULL,          -- pending|approved|rejected|expired|superseded|invalidated|voided
  origin_lane       TEXT NOT NULL,
  run_id            TEXT,
  task_id           TEXT,
  outbox_id         TEXT,
  review_id         TEXT,
  request_id        TEXT,                   -- agent 的 permission / ask 请求 id，答案回同一个 session
  attempt           INTEGER,                -- 发起时的 session attempt；session 换了卡作废（forwarded 的除外）
  forwarded         INTEGER NOT NULL DEFAULT 0,  -- 1 = 席位切走后仍可答，答案作为新输入进新 session（seat-state-machine.md §5）
  draft_version     INTEGER NOT NULL DEFAULT 1,  -- 绑定外发改稿时原地加一
  title             TEXT NOT NULL,
  detail            TEXT NOT NULL,          -- 完整不截断；超过 16 KB 进 detail_ref
  detail_ref        TEXT,
  options_json      TEXT NOT NULL,          -- ApprovalOption[]
  decision_json     TEXT,                   -- Decision
  decided_by_device TEXT,
  decided_via       TEXT,                   -- desktop|android|feishu
  decided_at        INTEGER,
  expires_at        INTEGER,
  superseded_by     TEXT,
  trigger_msg_ref   TEXT,                   -- 我在这之后亲自回过就作废
  card_msg_ref      TEXT,                   -- 飞书卡片消息；断线恢复后重推未决的卡
  created_at        INTEGER NOT NULL
) STRICT;
CREATE INDEX approvals_pending ON approvals(status, created_at);

-- 每次点击 / 回答一行：按渠道事件键去重，部分唯一索引保证一张卡只生效一次（ApprovalOutbox）。
CREATE TABLE approval_actions (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  approval_id   TEXT NOT NULL,
  ts            INTEGER NOT NULL,
  surface       TEXT NOT NULL,              -- desktop|android|feishu
  actor_ref     TEXT NOT NULL,              -- device_id 或飞书 operator（校验等于 owner）
  event_key     TEXT NOT NULL UNIQUE,       -- 飞书 event_id / `<device>:<client_op_id>`
  action        TEXT NOT NULL,              -- approve|reject|choose|reply|ack|edit
  draft_version INTEGER NOT NULL,
  applied       INTEGER NOT NULL,           -- 0 = 版本过期 / 已决定 / 非 owner，记下但不生效
  note          TEXT
) STRICT;
CREATE UNIQUE INDEX approval_actions_once ON approval_actions(approval_id)
  WHERE applied = 1 AND action IN ('approve', 'reject', 'choose', 'reply', 'ack');

-- ============================================================ 5 任务、席位、交接、复核

-- 任务 = 一条 lane（task:<id>）+ 节点上的 session。角色、agent、工作目录在 lanes；
-- attempt、节点在 lane_sessions（最新一行），这里不重复存（TaskLifecycle）。
CREATE TABLE tasks (
  id           TEXT PRIMARY KEY,            -- t<n>（kv task.seq）
  lane         TEXT NOT NULL UNIQUE,
  origin_lane  TEXT,
  goal         TEXT NOT NULL,
  status       TEXT NOT NULL,               -- TaskStatus：queued|running|waiting|waiting_node|needs_you|done|failed|cancelled
  review_id    TEXT,                        -- 本任务是复核任务时指向 reviews
  result_json  TEXT,                        -- submit_report 的结论、改动、验证、未完成
  created_at   INTEGER NOT NULL,
  started_at   INTEGER,
  ended_at     INTEGER
) STRICT;
CREATE INDEX tasks_status ON tasks(status, created_at);

-- 「这段是谁干的」：每段执行的 agent、机器、base..head（12 §4.2）。席位 lane 和任务 lane 都记。
-- 也是每条 lane 的交接点：因交接开始的段记 handoff_id、交接文本、接手时没推的改动和只在 Mac 的文件。
CREATE TABLE exec_segments (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  lane        TEXT NOT NULL,
  attempt     INTEGER NOT NULL,
  epoch       INTEGER,
  slot        TEXT NOT NULL,                -- primary|fallback
  agent_json  TEXT NOT NULL,
  node_id     TEXT NOT NULL,
  repo        TEXT,
  branch      TEXT,
  base_commit TEXT,
  head_commit TEXT,
  handoff_id  TEXT,                         -- 因哪次交接开始
  handoff_text_ref TEXT,                    -- 交接全文 blob（代码按预算拼，不让模型总结）
  unpushed_json    TEXT NOT NULL DEFAULT '[]',  -- 接手时 Mac 上没推的改动（HeadState[]）
  local_only_json  TEXT NOT NULL DEFAULT '[]',  -- 只在 Mac 本机的文件，界面标「等 Mac」
  started_at  INTEGER NOT NULL,
  ended_at    INTEGER
) STRICT;
CREATE INDEX exec_segments_lane ON exec_segments(lane, started_at);
CREATE INDEX exec_segments_handoff ON exec_segments(handoff_id);

-- 主 agent 席位，一行（role = 'main'）。只有主的写线程改它；epoch 只增不减（seat-state-machine.md）。
CREATE TABLE seat (
  role                   TEXT PRIMARY KEY,  -- main
  epoch                  INTEGER NOT NULL,
  phase                  TEXT NOT NULL,     -- vacant|active|draining|blocked
  blocked_on_json        TEXT NOT NULL DEFAULT '[]',  -- SeatWait[]：blocked 时等什么（preferred_node|primary_agent）
  holder_node            TEXT,
  slot                   TEXT NOT NULL,     -- primary|fallback
  agent_json             TEXT NOT NULL,
  since                  INTEGER NOT NULL,
  target_node            TEXT,              -- draining 时要切去哪
  target_slot            TEXT,
  target_reason          TEXT,
  preferred_online_since INTEGER,           -- 首选节点这次连续在线起点；断一次清空，主重启也清空（切回防抖）
  return_stable_ms       INTEGER NOT NULL DEFAULT 120000,  -- 切回所需连续在线时长；退避翻倍，封顶 900000
  preferred_losses_json  TEXT NOT NULL DEFAULT '[]',       -- 首选节点近 30 分钟因 E1 丢席位的时刻（退避判据）
  primary_down_since     INTEGER,           -- agy 连续不可用起点（10 分钟规则，重启不丢）
  fallback_handoff_id    TEXT,              -- 当前兜底期从哪次交接开始（进入 slot = fallback 的那次，含 T1 直入）；回到 primary 时按它建复核后清空
  last_handoff_id        TEXT,
  updated_at             INTEGER NOT NULL
) STRICT;

-- 每次 epoch 加一一行，与 epoch 变更同事务写入。
CREATE TABLE seat_handoffs (
  id           TEXT PRIMARY KEY,            -- ho_<ms36><4hex>
  from_epoch   INTEGER NOT NULL,
  to_epoch     INTEGER NOT NULL UNIQUE,
  reason       TEXT NOT NULL,               -- holder_lost|preferred_back|primary_down|primary_back|vacant_filled|owner
  from_node    TEXT,
  to_node      TEXT,
  from_slot    TEXT NOT NULL,
  to_slot      TEXT NOT NULL,
  stale_json   TEXT NOT NULL DEFAULT '[]',  -- 旧持有方交回的 StaleReport[]，只作参考
  created_at   INTEGER NOT NULL,
  completed_at INTEGER                      -- 新持有方全部 lane 开好 session
) STRICT;

-- 兜底结束后的复核：一个兜底期、一条 lane、一个仓库一条，唯一约束防重复（TaskLifecycle）。
-- 两条席位 lane 在同一个仓库的不同分支上干过活，各复核各的 base..head。
CREATE TABLE reviews (
  id          TEXT PRIMARY KEY,             -- rv_<ms36><4hex>
  handoff_id  TEXT NOT NULL,                -- 进入兜底那次交接（seat.fallback_handoff_id）
  lane        TEXT NOT NULL,
  repo        TEXT NOT NULL,
  branch      TEXT,
  base_commit TEXT NOT NULL,
  head_commit TEXT NOT NULL,
  status      TEXT NOT NULL,                -- pending|running|paused|done|cancelled
  verdict     TEXT,                         -- ok|issues
  findings    TEXT,
  task_id     TEXT,
  approval_id TEXT,                         -- 结论卡
  created_at  INTEGER NOT NULL,
  finished_at INTEGER,
  UNIQUE (handoff_id, lane, repo)
) STRICT;

-- 每台节点上每个 agent 的健康：会话监工判没容量、额度、登录失效、封号；恢复只认探针（12 §4.2）。
-- 按 (节点, agent) 记：登录失效只是这台机器上的事（README Q2）；封号是账号级，写进该 agent 的每一行。
-- 探针跑在装了这个 agent、在线、seat_rank 最小的节点上。错误指纹熔断计数只在内存（重启清零无妨）。
CREATE TABLE agent_health (
  node_id       TEXT NOT NULL,
  agent         TEXT NOT NULL,
  state         TEXT NOT NULL,              -- ok|degraded|unavailable
  class         TEXT,                       -- ErrorClass
  since         INTEGER NOT NULL,
  retry_at      INTEGER,                    -- 额度类上游报的恢复时间
  probe_paused  INTEGER NOT NULL DEFAULT 0, -- 1 = 封号后停探针，等我在卡上确认再探
  last_probe_at INTEGER,
  last_probe_ok INTEGER,
  updated_at    INTEGER NOT NULL,
  PRIMARY KEY (node_id, agent)
) STRICT;

-- 用量：自动重试也计入（12 §4.1）。只告警不拦。保留 1 年。
CREATE TABLE usage (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  ts            INTEGER NOT NULL,
  run_id        TEXT,
  lane          TEXT,
  agent_json    TEXT NOT NULL,
  input_tokens  INTEGER,
  output_tokens INTEGER,
  cost_usd      REAL,
  retry         INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX usage_ts ON usage(ts);

-- ============================================================ 6 设备与版本

-- 配对过的设备（客户端和节点）。只存公钥。节点的同时数、席位优先级是我设的，查不回来。
CREATE TABLE devices (
  id             TEXT PRIMARY KEY,          -- 公钥 hash
  public_key     TEXT NOT NULL UNIQUE,
  name           TEXT NOT NULL,             -- 自称
  platform       TEXT NOT NULL,
  role           TEXT NOT NULL,             -- client|node
  seat_rank      INTEGER,                   -- 节点：小的优先接席位；NULL = 不接
  max_parallel   INTEGER,                   -- 节点：NULL = 不限
  probes_json    TEXT,                      -- 节点最近一次报的 AgentProbe[]，离线时照旧显示
  push_token_ref TEXT,
  created_at     INTEGER NOT NULL,
  last_seen      INTEGER,
  last_ip_masked TEXT,
  removed_at     INTEGER,
  removed_by     TEXT
) STRICT;

-- 配对邀请。设备配上后的角色以这里的 role 为准，PairRequest 不带 role（防提权）。
CREATE TABLE device_invites (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  secret_hash TEXT NOT NULL UNIQUE,         -- 只存哈希
  role        TEXT NOT NULL,                -- client|node
  created_by  TEXT NOT NULL,
  created_at  INTEGER NOT NULL,
  expires_at  INTEGER NOT NULL,             -- 10 分钟
  used_at     INTEGER,
  used_by     TEXT
) STRICT;

CREATE TABLE device_audit (
  id        INTEGER PRIMARY KEY AUTOINCREMENT,
  ts        INTEGER NOT NULL,
  device_id TEXT,
  action    TEXT NOT NULL,                  -- paired|renamed|removed|new_ip|auth_failed
  actor     TEXT NOT NULL,
  ip_masked TEXT,
  detail    TEXT
) STRICT;

-- 设备上报的版本（12 §4.4）。每个 (设备, 组件, commit) 一行，最新的就是现在装的。
CREATE TABLE version_reports (
  device_id      TEXT NOT NULL,
  component      TEXT NOT NULL,             -- hub|node|desktop|android|relay
  commit_sha     TEXT NOT NULL,
  version        TEXT NOT NULL,
  build_seq      INTEGER,                   -- CI 给 main 构建发的单调序号；本机构建为空
  target         TEXT,
  built_at       INTEGER,
  externals_json TEXT NOT NULL DEFAULT '[]',
  reported_at    INTEGER NOT NULL,
  PRIMARY KEY (device_id, component, commit_sha)
) STRICT;
CREATE INDEX version_reports_latest ON version_reports(device_id, component, reported_at);

-- 一个修复要等我正在用的设备报出包含它的版本才算交付；之前留在「等你」里标「还没装上」。
-- 「包含」按构建序号判：修复合进 main 后第一个构建的序号记进 min_build_seq，设备报的 build_seq >= 它即装上。
-- 这样 VPS 上的主不用 git 也能判；只有本机构建（build_seq 为空）时才退回按 commit 相等。
CREATE TABLE deliveries (
  id               INTEGER PRIMARY KEY AUTOINCREMENT,
  commit_sha       TEXT NOT NULL,
  min_build_seq    INTEGER,                 -- 含这个提交的第一个 CI 构建序号；CI 回报前为空
  title            TEXT NOT NULL,
  lane             TEXT,
  task_id          TEXT,
  components_json  TEXT NOT NULL,           -- 要装到哪些组件上
  status           TEXT NOT NULL,           -- pending|installed|dropped
  installed_device TEXT,
  installed_at     INTEGER,
  created_at       INTEGER NOT NULL
) STRICT;
CREATE INDEX deliveries_pending ON deliveries(status);

-- ============================================================ 7 角色、进度、桥令牌

-- 每次加载 roles.yaml 一份快照；run 记用的是哪份。实例配置不进仓库，历史只在这里。
CREATE TABLE roles_snapshots (
  id          TEXT PRIMARY KEY,             -- 哈希前 12 位
  hash        TEXT NOT NULL UNIQUE,
  yaml        TEXT NOT NULL,
  parsed_json TEXT NOT NULL,                -- RolesFile
  source      TEXT NOT NULL,                -- file|init_eval|owner
  errors_json TEXT NOT NULL DEFAULT '[]',
  loaded_at   INTEGER NOT NULL
) STRICT;

-- 进度记录（12 §4.7）：目标、已完成、下一步、约束。每次更新加一版，旧版留着防 agent 改丢目标。
CREATE TABLE progress (
  lane        TEXT NOT NULL,
  version     INTEGER NOT NULL,
  goal        TEXT NOT NULL,
  done        TEXT NOT NULL,
  next        TEXT NOT NULL,
  constraints TEXT NOT NULL,
  run_id      TEXT,
  updated_at  INTEGER NOT NULL,
  PRIMARY KEY (lane, version)
) STRICT;

-- 桥令牌（12 §3.2）：只存 sha256。一个 run 一张：绑定 lane、run、来源、self_scope、epoch / attempt；
-- 新 run 换发（NodeCmd::Prompt.bridge），插话沿用；run 结束或 epoch 变了一并吊销。
CREATE TABLE bridge_tokens (
  token_hash    TEXT PRIMARY KEY,
  lane          TEXT NOT NULL,
  run_id        TEXT NOT NULL,
  origin_kind   TEXT NOT NULL,              -- owner|job|system|other
  venue         TEXT NOT NULL,              -- client|dm|group|workbench（policy::Venue）
  self_scope    TEXT NOT NULL,              -- full|item|none：签发时按 policy::self_scope(来源, 场所) 算死
  epoch         INTEGER,
  attempt       INTEGER NOT NULL,
  node_id       TEXT NOT NULL,
  issued_at     INTEGER NOT NULL,
  expires_at    INTEGER NOT NULL,
  revoked_at    INTEGER,
  revoke_reason TEXT                        -- run_ended|epoch_changed|device_removed|expired
) STRICT;
CREATE INDEX bridge_tokens_run ON bridge_tokens(run_id);

-- ============================================================ 8 记忆与 self/

-- agent-home（记忆 git）的检索索引。原文在 git 里，这里可整张重建；visibility 决定谁搜得到。
CREATE TABLE memory_docs (
  path       TEXT PRIMARY KEY,
  visibility TEXT NOT NULL,                 -- owner|personal|work（owner = self/、命盘、身体）
  title      TEXT,
  commit_sha TEXT NOT NULL,
  bytes      INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;

-- trigram 检索；少于 3 字的中文查询回退对 body 的参数化 LIKE（G2）。
CREATE VIRTUAL TABLE memory_fts USING fts5(
  path UNINDEXED, title, body, tokenize = 'trigram'
);

-- self/ 每次访问一行：谁、哪个 run、什么来源、拿到整份 / 条目 / 被拒。查不回来，只追加。
CREATE TABLE self_access (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  ts          INTEGER NOT NULL,
  run_id      TEXT,
  lane        TEXT,
  origin_kind TEXT NOT NULL,
  tool        TEXT NOT NULL,
  target      TEXT NOT NULL,                -- self/ 下的路径或条目键
  grant       TEXT NOT NULL,                -- full|item|denied
  reason      TEXT
) STRICT;
CREATE INDEX self_access_ts ON self_access(ts);

-- ============================================================ 9 定时

-- 主是唯一调度器（§底4.1）：定时任务、follow-up、巡检、探针、重试、空闲释放都在这张表。
-- 定义在 jobs.yaml / ut-project.yaml，这里只存运行状态。
CREATE TABLE timers (
  id            TEXT PRIMARY KEY,           -- job:<name> | patrol:<project> | probe:<agent> | fu_<…> | …
  kind          TEXT NOT NULL,              -- schedule|followup|patrol|probe|retry|release|outbox
  lane          TEXT,
  project_id    TEXT,
  cron          TEXT,
  every_ms      INTEGER,
  due_at        INTEGER NOT NULL,
  payload_json  TEXT NOT NULL DEFAULT '{}',
  status        TEXT NOT NULL,              -- active|paused|done
  created_by    TEXT NOT NULL,
  last_fired_at INTEGER,
  last_result   TEXT                        -- ok|missed|skipped|catchup|gave_up
) STRICT;
CREATE INDEX timers_due ON timers(status, due_at);

-- ============================================================ 10 change_log 触发器
-- 写入点分散或写得频的表用触发器，和业务写入同事务；其余由唯一的写入模块显式 emit（schema.md）。

CREATE TRIGGER cl_lanes_i AFTER INSERT ON lanes BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'thread', NEW.id, 'upsert'); END;
CREATE TRIGGER cl_lanes_u AFTER UPDATE OF kind, domain, title, project_id, role, agent_override_json, workdir_json, task_id, pinned, archived ON lanes BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'thread', NEW.id, 'upsert'); END;
CREATE TRIGGER cl_lanes_d AFTER DELETE ON lanes BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'thread', OLD.id, 'delete'); END;

CREATE TRIGGER cl_inputs_i AFTER INSERT ON inputs BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'input', NEW.id, 'upsert'); END;
CREATE TRIGGER cl_inputs_u AFTER UPDATE OF status, run_id, interject_applied ON inputs BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'input', NEW.id, 'upsert'); END;

CREATE TRIGGER cl_runs_i AFTER INSERT ON runs BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'run', NEW.id, 'upsert'); END;
CREATE TRIGGER cl_runs_u AFTER UPDATE OF status, stop_reason, ended_at ON runs BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'run', NEW.id, 'upsert'); END;

CREATE TRIGGER cl_items_i AFTER INSERT ON run_items BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'item', NEW.id, 'upsert'); END;
CREATE TRIGGER cl_items_u AFTER UPDATE OF status, ended_at, text, tool_json ON run_items BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'item', NEW.id, 'upsert'); END;

CREATE TRIGGER cl_approvals_i AFTER INSERT ON approvals BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'approval', NEW.id, 'upsert'); END;
CREATE TRIGGER cl_approvals_u AFTER UPDATE ON approvals BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'approval', NEW.id, 'upsert'); END;

CREATE TRIGGER cl_outbox_i AFTER INSERT ON outbox BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'outbox', NEW.id, 'upsert'); END;
CREATE TRIGGER cl_outbox_u AFTER UPDATE OF status, body, draft_version, preflight_json, approval_id, error_json, sent_at ON outbox BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'outbox', NEW.id, 'upsert'); END;

CREATE TRIGGER cl_tasks_i AFTER INSERT ON tasks BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'task', NEW.id, 'upsert'); END;
CREATE TRIGGER cl_tasks_u AFTER UPDATE ON tasks BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'task', NEW.id, 'upsert'); END;

CREATE TRIGGER cl_seat_u AFTER UPDATE ON seat BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'seat', NEW.role, 'upsert'); END;

CREATE TRIGGER cl_reviews_i AFTER INSERT ON reviews BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'review', NEW.id, 'upsert'); END;
CREATE TRIGGER cl_reviews_u AFTER UPDATE ON reviews BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'review', NEW.id, 'upsert'); END;

CREATE TRIGGER cl_progress_i AFTER INSERT ON progress BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'progress', NEW.lane, 'upsert'); END;

-- ============================================================ 迁移（只追加；`-- @migration <n>` 开一段，user_version 加一）
-- 开库时按标记切段：首个标记之前是版本 1，之后每段把 user_version 从 n-1 带到 n。

-- @migration 2：调度器每一轮只看 received 的输入，部分索引让它不随历史行数变慢（#361 评审第 8 条）；
-- 一次性定时投递失败后退避重试要记次数（第 9 条）。
PRAGMA user_version = 2;
CREATE INDEX inputs_received ON inputs(lane, id) WHERE status = 'received';
ALTER TABLE timers ADD COLUMN failures INTEGER NOT NULL DEFAULT 0;  -- 连续投递失败次数；成功清零
ALTER TABLE timers ADD COLUMN retry_at INTEGER;  -- 一次性定时失败后的下次重试；NULL = 按 due_at。last_result 另加 retrying

-- @migration 3：发件箱守底线（#364 评审）。outbox 的第二条 CHECK 在 approved_hash 或 approval_id 为 NULL 时
-- 比较结果是 NULL，CHECK 视为通过，拦不住「没批就进了 approved」。不改 CHECK（要重建表），加触发器：
-- ① 状态只许 OutboxStatus 的十个值；② 白名单：要确认的行除 queued_unsent/rejected/expired/invalidated
--   之外的状态一律要锁——approved_hash = content_hash，approval_id 指向本行、kind = send、status = approved、
--   版本 = 本行版本的审批，且这一版上有生效的 approve 点击（新加的状态默认也要锁）；
-- ③ identity/channel/target_ref/target_display/meta_json 落库后不改，confirm_required 只升不降；
--   body/content_hash 只能经改稿路径变（清锁、回 queued_unsent、版本 +1）。
-- NULL 用 IS NULL / IS NOT 显式拦，不能写成 NOT (… = …)。
-- content_hash 从这一版起用 policy::outbox_preimage_v2（多锁卡上显示的目标名，schema.md「外发」）。
-- retries：手动重试次数，进 lane 事件的去重键，重试后再失败线程还能收到事件。
PRAGMA user_version = 3;
ALTER TABLE outbox ADD COLUMN retries INTEGER NOT NULL DEFAULT 0;
CREATE TRIGGER outbox_status_i BEFORE INSERT ON outbox
WHEN NEW.status NOT IN ('queued_unsent', 'approved', 'rejected', 'sending', 'sent', 'failed',
                        'awaiting_auth', 'expired', 'unknown', 'invalidated')
BEGIN SELECT RAISE(ABORT, 'outbox: unknown status'); END;
CREATE TRIGGER outbox_status_u BEFORE UPDATE OF status ON outbox
WHEN NEW.status NOT IN ('queued_unsent', 'approved', 'rejected', 'sending', 'sent', 'failed',
                        'awaiting_auth', 'expired', 'unknown', 'invalidated')
BEGIN SELECT RAISE(ABORT, 'outbox: unknown status'); END;
CREATE TRIGGER outbox_lock_i BEFORE INSERT ON outbox
WHEN NEW.confirm_required <> 0
 AND NEW.status NOT IN ('queued_unsent', 'rejected', 'expired', 'invalidated')
 AND (NEW.approval_id IS NULL OR NEW.approved_hash IS NULL
      OR NEW.approved_hash <> NEW.content_hash
      OR NOT EXISTS (SELECT 1 FROM approvals a
                     WHERE a.id = NEW.approval_id AND a.kind = 'send' AND a.outbox_id = NEW.id
                       AND a.status = 'approved' AND a.draft_version = NEW.draft_version)
      OR NOT EXISTS (SELECT 1 FROM approval_actions x
                     WHERE x.approval_id = NEW.approval_id AND x.applied = 1
                       AND x.action = 'approve' AND x.draft_version = NEW.draft_version))
BEGIN SELECT RAISE(ABORT, 'outbox: confirmed row needs an applied approval with matching hash'); END;
CREATE TRIGGER outbox_lock_u BEFORE UPDATE ON outbox
WHEN NEW.confirm_required <> 0
 AND NEW.status NOT IN ('queued_unsent', 'rejected', 'expired', 'invalidated')
 AND (NEW.approval_id IS NULL OR NEW.approved_hash IS NULL
      OR NEW.approved_hash <> NEW.content_hash
      OR NOT EXISTS (SELECT 1 FROM approvals a
                     WHERE a.id = NEW.approval_id AND a.kind = 'send' AND a.outbox_id = NEW.id
                       AND a.status = 'approved' AND a.draft_version = NEW.draft_version)
      OR NOT EXISTS (SELECT 1 FROM approval_actions x
                     WHERE x.approval_id = NEW.approval_id AND x.applied = 1
                       AND x.action = 'approve' AND x.draft_version = NEW.draft_version))
BEGIN SELECT RAISE(ABORT, 'outbox: confirmed row needs an applied approval with matching hash'); END;
CREATE TRIGGER outbox_fixed_u BEFORE UPDATE ON outbox
WHEN NEW.identity IS NOT OLD.identity OR NEW.channel IS NOT OLD.channel
  OR NEW.target_ref IS NOT OLD.target_ref OR NEW.target_display IS NOT OLD.target_display
  OR NEW.meta_json IS NOT OLD.meta_json OR NEW.confirm_required < OLD.confirm_required
BEGIN SELECT RAISE(ABORT, 'outbox: target, identity and confirmation are fixed once queued'); END;
CREATE TRIGGER outbox_body_u BEFORE UPDATE OF body, content_hash ON outbox
WHEN (NEW.body IS NOT OLD.body OR NEW.content_hash IS NOT OLD.content_hash)
 AND (NEW.approved_hash IS NOT NULL OR NEW.status <> 'queued_unsent'
      OR NEW.draft_version IS NOT OLD.draft_version + 1)
BEGIN SELECT RAISE(ABORT, 'outbox: text changes only through an edit (new version, lock cleared)'); END;

-- @migration 4：分拣认「回过」要用飞书的回复关系（#367 评审）。thread_ref 只放话题 id（omt_…，不是消息 id）；
-- 直接回复的那条和回复链的根分开存；被 @ 的人按 open_id 存，@ 匹配不再按显示名做子串查找；「@所有人」
-- 存保留值 `@_all`。events.reviewed_ref（第三轮）：本人回过的 reply/decide 事项不由代码直接关，交给下一批
-- 提示词由模型判断；模型判「还没了结」时记下它看过的那条本人回复，同一条回复不再重复问。
PRAGMA user_version = 4;
ALTER TABLE messages ADD COLUMN parent_ref TEXT;    -- 直接回复的那条（飞书 parent_id）
ALTER TABLE messages ADD COLUMN root_ref TEXT;      -- 回复链的根（飞书 root_id）
ALTER TABLE messages ADD COLUMN mention_refs TEXT;  -- 被 @ 的人，JSON 数组（open_id）
ALTER TABLE events ADD COLUMN reviewed_ref TEXT;  -- 模型最近一次判「还没了结」时看过的那条本人回复

-- @migration 5：D23 复核期间节点前后比对出的改动（只列出，不判失败）；D22 轻活带着原生工具跑的标记。
PRAGMA user_version = 5;
ALTER TABLE reviews ADD COLUMN changed_json TEXT NOT NULL DEFAULT '[]';  -- TurnEnded.changed_during_review
ALTER TABLE runs ADD COLUMN native_tools_open INTEGER NOT NULL DEFAULT 0;  -- 1 = agent 关不掉原生工具（agy、pi 跑轻活）
CREATE TRIGGER cl_runs_tools AFTER UPDATE OF native_tools_open ON runs BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'run', NEW.id, 'upsert'); END;

-- @migration 6：项目分组字段（桌面端高并发分组折叠，v0.30 S1）。
PRAGMA user_version = 6;
ALTER TABLE projects ADD COLUMN group_name TEXT;

-- @migration 7：Direction A v8 项目定义、项目事件时间线与结构化早报。
PRAGMA user_version = 7;
ALTER TABLE projects ADD COLUMN summary TEXT;
CREATE TABLE project_events (
  id           TEXT PRIMARY KEY,
  project_id   TEXT,
  category     TEXT NOT NULL,
  title        TEXT NOT NULL,
  summary      TEXT NOT NULL,
  source       TEXT NOT NULL,
  quote        TEXT,
  thread_id    TEXT,
  outbox_id    TEXT,
  occurred_at  INTEGER NOT NULL,
  created_at   INTEGER NOT NULL
) STRICT;
CREATE INDEX project_events_project_time ON project_events(project_id, occurred_at DESC);
CREATE INDEX project_events_time ON project_events(occurred_at DESC);
CREATE TABLE briefings (
  id                INTEGER PRIMARY KEY AUTOINCREMENT,
  date_label        TEXT NOT NULL,
  generated_at      INTEGER NOT NULL,
  verdict           TEXT NOT NULL,
  must_reply_count  INTEGER NOT NULL,
  source_label      TEXT NOT NULL,
  whisper           TEXT
) STRICT;
CREATE INDEX briefings_generated ON briefings(generated_at DESC);

-- @migration 8：线程上下文占用与 agent 斜杠命令（节点 `AgentEvent::Usage.used/size`、`Commands`，
-- 和 `Compact` 的回执），给工作台显示上下文条和 `/` 命令表。只记最新一份，不留历史。
PRAGMA user_version = 8;
ALTER TABLE lanes ADD COLUMN context_used INTEGER;           -- 上下文已用 token
ALTER TABLE lanes ADD COLUMN context_size INTEGER;           -- 上下文窗口上限
ALTER TABLE lanes ADD COLUMN available_commands_json TEXT;   -- JSON 数组：命令名（不带 /）
DROP TRIGGER cl_lanes_u;
CREATE TRIGGER cl_lanes_u AFTER UPDATE OF kind, domain, title, project_id, role, agent_override_json, workdir_json, task_id, pinned, archived, context_used, context_size, available_commands_json ON lanes BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'thread', NEW.id, 'upsert'); END;

-- @migration 9：未归项事件支持「不归项 / 忽略」收起（保留审计记录，从待归项队列隐去）。
PRAGMA user_version = 9;
ALTER TABLE project_events ADD COLUMN dismissed_at INTEGER;

-- @migration 10：项目时间线事件记录本地无损归档源文件路径与原始链接，支持在右侧活页一键查阅原文。
PRAGMA user_version = 10;
ALTER TABLE project_events ADD COLUMN source_path TEXT;
ALTER TABLE project_events ADD COLUMN source_url TEXT;

-- @migration 11：强时效邮件/合同预评审生命周期（截止时间、超时默认同意、线程归并、倒计时升级与建项提议）。
PRAGMA user_version = 11;
ALTER TABLE events ADD COLUMN due_at INTEGER;
ALTER TABLE events ADD COLUMN silent_consent INTEGER NOT NULL DEFAULT 0;
ALTER TABLE events ADD COLUMN thread_ref TEXT;
ALTER TABLE events ADD COLUMN meta_json TEXT;
CREATE INDEX events_due_open ON events(state, due_at) WHERE due_at IS NOT NULL;
CREATE INDEX events_thread ON events(source, thread_ref) WHERE thread_ref IS NOT NULL;

-- @migration 12：Wave 2 魂层核心持久化（分寸总闸门推队列、驳回指纹库、等待卡 3 档暂缓、夜间 dream_runs 审计与风格自学习 learned_items）。
PRAGMA user_version = 12;
ALTER TABLE approvals ADD COLUMN snoozed_until INTEGER;
ALTER TABLE approvals ADD COLUMN snooze_preset TEXT;

CREATE TABLE dismissals (
  id              TEXT PRIMARY KEY,
  kind            TEXT NOT NULL,
  fingerprint     TEXT NOT NULL,
  reason          TEXT,
  dismissed_at    INTEGER NOT NULL,
  retried_once    INTEGER NOT NULL DEFAULT 0,
  permanent       INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX dismissals_kind_time ON dismissals(kind, dismissed_at DESC);
CREATE INDEX dismissals_kind_fp ON dismissals(kind, fingerprint);

CREATE TABLE push_queue (
  id              TEXT PRIMARY KEY,
  category        TEXT NOT NULL,
  entity_ref      TEXT,
  title           TEXT NOT NULL,
  body            TEXT NOT NULL,
  lane_id         TEXT,
  status          TEXT NOT NULL,
  enqueued_at     INTEGER NOT NULL,
  deliver_after   INTEGER,
  send_by         INTEGER,
  snooze_preset   TEXT,
  delivered_at    INTEGER,
  channels_json   TEXT
) STRICT;
CREATE INDEX push_queue_pending ON push_queue(status, deliver_after);
CREATE INDEX push_queue_time ON push_queue(enqueued_at DESC);

CREATE TABLE dream_runs (
  id                TEXT PRIMARY KEY,
  ts_ms             INTEGER NOT NULL,
  summary_line      TEXT NOT NULL,
  diff_json         TEXT NOT NULL,
  archive_paths_json TEXT NOT NULL DEFAULT '[]',
  commits_json      TEXT NOT NULL DEFAULT '[]',
  rolled_back_at    INTEGER,
  created_at        INTEGER NOT NULL
) STRICT;
CREATE INDEX dream_runs_time ON dream_runs(ts_ms DESC);

CREATE TABLE learned_items (
  id              TEXT PRIMARY KEY,
  kind            TEXT NOT NULL,
  domain          TEXT NOT NULL,
  recipient_key   TEXT,
  summary         TEXT NOT NULL,
  content         TEXT NOT NULL,
  provenance      TEXT NOT NULL,
  status          TEXT NOT NULL DEFAULT 'active',
  created_at      INTEGER NOT NULL,
  vetoed_at       INTEGER
) STRICT;
CREATE INDEX learned_items_domain_status ON learned_items(domain, status, created_at DESC);
CREATE INDEX learned_items_recipient ON learned_items(recipient_key, status, created_at DESC);

-- @migration 13：Wave 3 五环后三环与生活深化（单门解读账本 readings、独立互参账本 crosschecks、月/周/日前瞻 outlooks、个人复盘 personal_reviews、习气节律耗/养 self_items、谁先看见 noticings、随手记 life_notes、身体档案 body_entries；全部仅限本人会话，与工作区与 ut-kb 严格隔离）。
PRAGMA user_version = 13;

CREATE TABLE readings (
  id              TEXT PRIMARY KEY,
  ts              INTEGER NOT NULL,
  matter_id       TEXT,
  outlook_id      TEXT,
  source          TEXT NOT NULL,            -- lens|agent
  lens            TEXT NOT NULL,            -- liuyao|bazi|ziwei|mirror
  method          TEXT NOT NULL,            -- time|coins|numbers|chart|auto
  profile_version TEXT,
  question        TEXT NOT NULL,
  reading_ref     TEXT,
  claim           TEXT NOT NULL,
  revisit_at      INTEGER,
  look_for        TEXT NOT NULL DEFAULT '',
  frozen_hash     TEXT NOT NULL,
  status          TEXT NOT NULL DEFAULT 'frozen', -- frozen|revisited
  feeling         TEXT,                     -- resonant|neutral|not_yet
  owner_words     TEXT,
  evidence_refs   TEXT,
  revisited_at    INTEGER
) STRICT;
CREATE INDEX readings_time ON readings(ts DESC);
CREATE INDEX readings_lens_time ON readings(lens, ts DESC);

CREATE TRIGGER readings_freeze_core
BEFORE UPDATE ON readings
WHEN NEW.ts IS NOT OLD.ts
  OR NEW.matter_id IS NOT OLD.matter_id
  OR NEW.outlook_id IS NOT OLD.outlook_id
  OR NEW.source IS NOT OLD.source
  OR NEW.lens IS NOT OLD.lens
  OR NEW.method IS NOT OLD.method
  OR NEW.profile_version IS NOT OLD.profile_version
  OR NEW.question IS NOT OLD.question
  OR NEW.reading_ref IS NOT OLD.reading_ref
  OR NEW.claim IS NOT OLD.claim
  OR NEW.look_for IS NOT OLD.look_for
  OR NEW.frozen_hash IS NOT OLD.frozen_hash
BEGIN
  SELECT RAISE(ABORT, 'readings frozen core columns are immutable');
END;

CREATE TABLE crosschecks (
  id              TEXT PRIMARY KEY,
  ts              INTEGER NOT NULL,
  kind            TEXT NOT NULL,            -- matter|outlook|review|habit|relation|body|ad_hoc
  matter_id       TEXT,
  outlook_id      TEXT,
  person_id       TEXT,
  question        TEXT NOT NULL,
  prompt_version  TEXT NOT NULL DEFAULT 'v1',
  sources_json    TEXT NOT NULL DEFAULT '{}',
  reading_ids     TEXT NOT NULL DEFAULT '[]',
  agreements      TEXT NOT NULL DEFAULT '',
  divergences     TEXT NOT NULL DEFAULT '',
  blind_spots     TEXT NOT NULL DEFAULT '',
  suggestion      TEXT NOT NULL DEFAULT '',
  frozen_hash     TEXT NOT NULL,
  status          TEXT NOT NULL DEFAULT 'frozen', -- frozen|revisited
  feeling         TEXT,                     -- resonant|neutral|not_yet
  owner_words     TEXT,
  revisited_at    INTEGER
) STRICT;
CREATE INDEX crosschecks_time ON crosschecks(ts DESC);

CREATE TRIGGER crosschecks_freeze_core
BEFORE UPDATE ON crosschecks
WHEN NEW.ts IS NOT OLD.ts
  OR NEW.kind IS NOT OLD.kind
  OR NEW.matter_id IS NOT OLD.matter_id
  OR NEW.outlook_id IS NOT OLD.outlook_id
  OR NEW.person_id IS NOT OLD.person_id
  OR NEW.question IS NOT OLD.question
  OR NEW.prompt_version IS NOT OLD.prompt_version
  OR NEW.sources_json IS NOT OLD.sources_json
  OR NEW.reading_ids IS NOT OLD.reading_ids
  OR NEW.agreements IS NOT OLD.agreements
  OR NEW.divergences IS NOT OLD.divergences
  OR NEW.blind_spots IS NOT OLD.blind_spots
  OR NEW.suggestion IS NOT OLD.suggestion
  OR NEW.frozen_hash IS NOT OLD.frozen_hash
BEGIN
  SELECT RAISE(ABORT, 'crosschecks frozen core columns are immutable');
END;

CREATE TABLE outlooks (
  id              TEXT PRIMARY KEY,
  horizon         TEXT NOT NULL,            -- month|week|day
  period          TEXT NOT NULL,            -- 2026-12 | 2026-W50 | 2026-12-15
  lane            TEXT NOT NULL DEFAULT 'console:main',
  parent_id       TEXT,
  intention_words TEXT NOT NULL DEFAULT '',
  items_json      TEXT NOT NULL DEFAULT '[]',
  reading_ids     TEXT NOT NULL DEFAULT '[]',
  frozen_hash     TEXT NOT NULL,
  status          TEXT NOT NULL DEFAULT 'drafted', -- drafted|sent|discussed|revisited
  review_id       TEXT,
  created_at      INTEGER NOT NULL,
  revisited_at    INTEGER
) STRICT;
CREATE INDEX outlooks_horizon_period ON outlooks(horizon, period, created_at DESC);

CREATE TRIGGER outlooks_freeze_core
BEFORE UPDATE ON outlooks
WHEN NEW.horizon IS NOT OLD.horizon
  OR NEW.period IS NOT OLD.period
  OR NEW.lane IS NOT OLD.lane
  OR NEW.parent_id IS NOT OLD.parent_id
  OR NEW.intention_words IS NOT OLD.intention_words
  OR NEW.items_json IS NOT OLD.items_json
  OR NEW.reading_ids IS NOT OLD.reading_ids
  OR NEW.frozen_hash IS NOT OLD.frozen_hash
  OR NEW.created_at IS NOT OLD.created_at
BEGIN
  SELECT RAISE(ABORT, 'outlooks frozen core columns are immutable');
END;

-- 只追加回看表：readings / crosschecks / outlooks 条目均不覆盖历史回看，冻结正文与回看完全分离（§参1 / §觉2）。
CREATE TABLE life_revisits (
  id           TEXT PRIMARY KEY,
  target_kind  TEXT NOT NULL,               -- reading|crosscheck|outlook_item
  target_id    TEXT NOT NULL,
  item_index   INTEGER NOT NULL DEFAULT -1, -- -1=整条解读/互参；>=0=前瞻条目下标
  feeling      TEXT NOT NULL,               -- resonant|neutral|not_yet
  owner_words  TEXT NOT NULL,
  revisited_at INTEGER NOT NULL
) STRICT;
CREATE INDEX life_revisits_target
  ON life_revisits(target_kind, target_id, item_index, revisited_at, id);

CREATE TABLE personal_reviews (
  id                TEXT PRIMARY KEY,
  kind              TEXT NOT NULL,          -- matter|daily|weekly|monthly
  matter_id         TEXT,
  outlook_id        TEXT,
  period            TEXT NOT NULL,
  draft_facts       TEXT NOT NULL DEFAULT '',
  owner_reflection  TEXT,
  status            TEXT NOT NULL DEFAULT 'drafted', -- drafted|in_dialogue|done|not_discussed
  delivery          TEXT,                   -- sent|replied|not_sent
  deadline_at       INTEGER,
  started_at        INTEGER NOT NULL,
  ended_at          INTEGER
) STRICT;
CREATE INDEX personal_reviews_time ON personal_reviews(started_at DESC);
CREATE INDEX personal_reviews_open_deadline ON personal_reviews(status, deadline_at)
  WHERE deadline_at IS NOT NULL;

CREATE TABLE self_items (
  id                  TEXT PRIMARY KEY,
  kind                TEXT NOT NULL,        -- habit|rhythm
  polarity            TEXT NOT NULL DEFAULT 'neutral', -- drain|nourish|neutral
  title               TEXT NOT NULL,
  detail              TEXT NOT NULL DEFAULT '',
  status              TEXT NOT NULL DEFAULT 'candidate', -- candidate|confirmed|see_off|conflicted|faded|dropped
  evidence_runs_json  TEXT NOT NULL DEFAULT '[]',
  owner_words         TEXT,
  last_evidence_at    INTEGER NOT NULL,
  restored_at         INTEGER,
  created_at          INTEGER NOT NULL,
  updated_at          INTEGER NOT NULL
) STRICT;
CREATE INDEX self_items_status_kind ON self_items(status, kind, updated_at DESC);

CREATE TABLE noticings (
  id              TEXT PRIMARY KEY,
  ts              INTEGER NOT NULL,
  self_item_id    TEXT NOT NULL,
  kind            TEXT NOT NULL,            -- habit|rhythm
  first_by        TEXT NOT NULL,            -- owner|agent
  prompted        INTEGER NOT NULL DEFAULT 0,
  review_id       TEXT,
  matter_id       TEXT,
  owner_words     TEXT,
  ref_note        TEXT
) STRICT;
CREATE INDEX noticings_item_time ON noticings(self_item_id, ts DESC, id DESC);
CREATE INDEX noticings_time ON noticings(ts DESC, id DESC);

CREATE TABLE life_notes (
  id              TEXT PRIMARY KEY,
  ts              INTEGER NOT NULL,
  surface         TEXT NOT NULL DEFAULT 'desktop', -- desktop|android|feishu
  text            TEXT NOT NULL,
  domain          TEXT NOT NULL DEFAULT 'personal', -- personal|work
  matter_id       TEXT
) STRICT;
CREATE INDEX life_notes_time ON life_notes(ts DESC);

CREATE TABLE body_entries (
  id              TEXT PRIMARY KEY,
  ts              INTEGER NOT NULL,
  date            TEXT NOT NULL,            -- YYYY-MM-DD
  kind            TEXT NOT NULL,            -- daily_summary|checkup|symptom|note
  summary         TEXT NOT NULL,
  metrics_json    TEXT,
  source          TEXT NOT NULL DEFAULT 'owner_chat', -- owner_chat|upload|device_sync
  raw_ref         TEXT,
  confirmed       INTEGER NOT NULL DEFAULT 1,
  note            TEXT
) STRICT;
CREATE INDEX body_entries_date_time ON body_entries(date DESC, ts DESC);

-- @migration 14: owner correction review (12 §4.3, S28)
PRAGMA user_version = 14;

CREATE TABLE rule_reviews (
  day TEXT PRIMARY KEY,
  filtered INTEGER NOT NULL,
  reviewed_at INTEGER NOT NULL
) STRICT;

-- Only references and a grouping key, never a second copy of the conversation.
CREATE TABLE rule_sources (
  input_id INTEGER PRIMARY KEY,
  fingerprint TEXT NOT NULL
) STRICT;
CREATE INDEX rule_sources_key ON rule_sources(fingerprint, input_id);

CREATE TABLE rule_candidates (
  id TEXT PRIMARY KEY,
  fingerprint TEXT NOT NULL UNIQUE,
  day TEXT NOT NULL,
  first_input INTEGER NOT NULL,
  second_input INTEGER NOT NULL CHECK(second_input <> first_input),
  text TEXT NOT NULL,
  status TEXT NOT NULL CHECK(status IN ('pending','accepted','rejected','unanswered','undone')),
  decided_at INTEGER,
  rules_hash TEXT
) STRICT;
CREATE INDEX rule_cards ON rule_candidates(status, day);

-- Enqueue on completion, including turns which crossed local midnight.
CREATE TABLE rule_inbox (input_id INTEGER PRIMARY KEY) STRICT;
INSERT INTO rule_inbox SELECT id FROM inputs WHERE kind='user' AND origin_kind='owner'
  AND source IN ('console','feishu') AND status='done';
CREATE TRIGGER rule_input_done AFTER UPDATE OF status ON inputs
WHEN NEW.status='done' AND NEW.kind='user' AND NEW.origin_kind='owner'
  AND NEW.source IN ('console','feishu')
BEGIN
  INSERT OR IGNORE INTO rule_inbox VALUES (NEW.id);
END;

-- @migration 15: allow editing outbox feishu_card and mentions via OutboxEdit while keeping target, identity, reply_to and confirm fixed (Issue #483)
PRAGMA user_version = 15;
DROP TRIGGER IF EXISTS outbox_body_u;
CREATE TRIGGER outbox_body_u BEFORE UPDATE OF body, meta_json, content_hash ON outbox
WHEN (NEW.body IS NOT OLD.body OR NEW.meta_json IS NOT OLD.meta_json OR NEW.content_hash IS NOT OLD.content_hash)
 AND json_extract(NEW.meta_json, '$.reply_to') IS json_extract(OLD.meta_json, '$.reply_to')
 AND (NEW.approved_hash IS NOT NULL OR NEW.status <> 'queued_unsent'
      OR NEW.draft_version IS NOT OLD.draft_version + 1)
BEGIN SELECT RAISE(ABORT, 'outbox: text changes only through an edit (new version, lock cleared)'); END;

DROP TRIGGER IF EXISTS outbox_fixed_u;
CREATE TRIGGER outbox_fixed_u BEFORE UPDATE ON outbox
WHEN NEW.identity IS NOT OLD.identity OR NEW.channel IS NOT OLD.channel
  OR NEW.target_ref IS NOT OLD.target_ref OR NEW.target_display IS NOT OLD.target_display
  OR json_extract(NEW.meta_json, '$.reply_to') IS NOT json_extract(OLD.meta_json, '$.reply_to')
  OR NEW.confirm_required < OLD.confirm_required
BEGIN SELECT RAISE(ABORT, 'outbox: target, identity and confirmation are fixed once queued'); END;

-- @migration 16：项目置顶字段（置顶项目排在侧栏顶部，且在「仅看活跃」筛选下保持显示）。
PRAGMA user_version = 16;
ALTER TABLE projects ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0 CHECK (pinned IN (0, 1));

-- @migration 17：T3-style delegate lineage and aggregate child-task status.
-- Parent references are written only by a verified live run. Existing lanes and tasks retain their
-- ordinary semantics because the new columns are nullable/defaulted.
PRAGMA user_version = 17;
ALTER TABLE lanes ADD COLUMN parent_lane TEXT;
ALTER TABLE lanes ADD COLUMN parent_run TEXT;
ALTER TABLE lanes ADD COLUMN relationship TEXT NOT NULL DEFAULT 'none';
ALTER TABLE tasks ADD COLUMN parent_task TEXT;
CREATE INDEX lanes_parent ON lanes(parent_lane, created_at);
CREATE INDEX tasks_parent ON tasks(parent_task, created_at);

-- A projection, never a second lifecycle. The initial queued task is not evidence of a live input.
CREATE VIEW delegate_states AS
SELECT l.id AS lane, l.parent_lane,
       CASE
         WHEN EXISTS (SELECT 1 FROM approvals a WHERE a.origin_lane = l.id
                      AND a.kind IN ('ask','glance') AND a.status = 'pending') THEN 'waiting'
         WHEN EXISTS (SELECT 1 FROM runs r WHERE r.lane = l.id AND r.status IN ('starting','running')) THEN 'running'
         WHEN EXISTS (SELECT 1 FROM inputs i WHERE i.lane = l.id AND i.status = 'interrupted') THEN 'interrupted'
         WHEN EXISTS (SELECT 1 FROM inputs i WHERE i.lane = l.id AND i.status = 'received'
                      AND CASE WHEN json_valid(i.payload_json) THEN json_extract(i.payload_json, '$.passive') END IS NOT 1) THEN 'queued'
         WHEN t.status IN ('waiting_node','needs_you') THEN 'waiting'
         WHEN t.status = 'cancelled' THEN 'stopped'
         WHEN last.status IN ('done','failed','stopped','interrupted') THEN last.status
         WHEN last.status = 'fenced' THEN 'interrupted'
         ELSE 'idle'
       END AS state
FROM lanes l LEFT JOIN tasks t ON t.lane = l.id
LEFT JOIN runs last ON last.rowid = (SELECT r.rowid FROM runs r WHERE r.lane = l.id
                                     ORDER BY r.started_at DESC, r.rowid DESC LIMIT 1)
WHERE l.relationship = 'delegate';

-- Lifecycle remains owned by the existing inputs, runs, approvals, and tasks writers.
-- These triggers only invalidate the direct parent projection. They do not write task status,
-- last_item_at, unread state, or timeline rows.
CREATE TRIGGER delegate_inputs_i AFTER INSERT ON inputs
WHEN EXISTS (SELECT 1 FROM lanes WHERE id = NEW.lane AND relationship = 'delegate') BEGIN
  INSERT INTO change_log(ts, entity, ref, op)
    SELECT CAST(unixepoch('subsec') * 1000 AS INTEGER), 'thread', parent_lane, 'upsert'
    FROM lanes WHERE id = NEW.lane AND parent_lane IS NOT NULL;
END;
CREATE TRIGGER delegate_inputs_u AFTER UPDATE OF status ON inputs
WHEN EXISTS (SELECT 1 FROM lanes WHERE id = NEW.lane AND relationship = 'delegate') BEGIN
  INSERT INTO change_log(ts, entity, ref, op)
    SELECT CAST(unixepoch('subsec') * 1000 AS INTEGER), 'thread', parent_lane, 'upsert'
    FROM lanes WHERE id = NEW.lane AND parent_lane IS NOT NULL;
END;
CREATE TRIGGER delegate_runs_i AFTER INSERT ON runs
WHEN EXISTS (SELECT 1 FROM lanes WHERE id = NEW.lane AND relationship = 'delegate') BEGIN
  INSERT INTO change_log(ts, entity, ref, op)
    SELECT CAST(unixepoch('subsec') * 1000 AS INTEGER), 'thread', parent_lane, 'upsert'
    FROM lanes WHERE id = NEW.lane AND parent_lane IS NOT NULL;
END;
CREATE TRIGGER delegate_runs_u AFTER UPDATE OF status ON runs
WHEN EXISTS (SELECT 1 FROM lanes WHERE id = NEW.lane AND relationship = 'delegate') BEGIN
  INSERT INTO change_log(ts, entity, ref, op)
    SELECT CAST(unixepoch('subsec') * 1000 AS INTEGER), 'thread', parent_lane, 'upsert'
    FROM lanes WHERE id = NEW.lane AND parent_lane IS NOT NULL;
END;
CREATE TRIGGER delegate_approvals_i AFTER INSERT ON approvals
WHEN EXISTS (SELECT 1 FROM lanes WHERE id = NEW.origin_lane AND relationship = 'delegate') BEGIN
  INSERT INTO change_log(ts, entity, ref, op)
    SELECT CAST(unixepoch('subsec') * 1000 AS INTEGER), 'thread', parent_lane, 'upsert'
    FROM lanes WHERE id = NEW.origin_lane AND parent_lane IS NOT NULL;
END;
CREATE TRIGGER delegate_approvals_u AFTER UPDATE OF status ON approvals
WHEN EXISTS (SELECT 1 FROM lanes WHERE id = NEW.origin_lane AND relationship = 'delegate') BEGIN
  INSERT INTO change_log(ts, entity, ref, op)
    SELECT CAST(unixepoch('subsec') * 1000 AS INTEGER), 'thread', parent_lane, 'upsert'
    FROM lanes WHERE id = NEW.origin_lane AND parent_lane IS NOT NULL;
END;
CREATE TRIGGER delegate_tasks_u AFTER UPDATE OF status ON tasks
WHEN EXISTS (SELECT 1 FROM lanes WHERE id = NEW.lane AND relationship = 'delegate') BEGIN
  INSERT INTO change_log(ts, entity, ref, op)
    SELECT CAST(unixepoch('subsec') * 1000 AS INTEGER), 'thread', parent_lane, 'upsert'
    FROM lanes WHERE id = NEW.lane AND parent_lane IS NOT NULL;
END;

-- @migration 18：materialize the delegate projection into the existing task row for every reader.
PRAGMA user_version = 18;
DROP TRIGGER delegate_inputs_i;
DROP TRIGGER delegate_inputs_u;
DROP TRIGGER delegate_runs_i;
DROP TRIGGER delegate_runs_u;
DROP TRIGGER delegate_approvals_i;
DROP TRIGGER delegate_approvals_u;
DROP TRIGGER delegate_tasks_u;
DROP VIEW delegate_states;

-- A run's insertion order survives wall-clock corrections. Only cancellation is irreversible.
CREATE INDEX runs_by_lane ON runs(lane);
CREATE VIEW delegate_states AS
SELECT l.id AS lane, l.parent_lane, last.started_at, last.ended_at,
       CASE
         WHEN t.status = 'cancelled' THEN 'cancelled'
         WHEN EXISTS (SELECT 1 FROM approvals a WHERE a.origin_lane = l.id
                      AND a.kind IN ('ask','glance') AND a.status = 'pending') THEN 'waiting'
         WHEN last.status IN ('starting','running') THEN 'running'
         WHEN EXISTS (SELECT 1 FROM inputs i WHERE i.lane = l.id AND i.status = 'received'
                      AND CASE WHEN json_valid(i.payload_json) THEN json_extract(i.payload_json, '$.passive') END IS NOT 1) THEN 'queued'
         WHEN last.status IN ('done','failed','stopped','interrupted') THEN last.status
         WHEN last.status = 'fenced' THEN 'interrupted'
         WHEN EXISTS (SELECT 1 FROM inputs i WHERE i.lane = l.id AND i.status = 'failed') THEN 'failed'
         ELSE 'idle'
       END AS state
FROM lanes l JOIN tasks t ON t.id = l.task_id AND t.lane = l.id
LEFT JOIN runs last ON last.rowid = (SELECT r.rowid FROM runs r WHERE r.lane = l.id ORDER BY r.rowid DESC LIMIT 1)
WHERE l.relationship = 'delegate' AND t.review_id IS NULL;

-- Only source tables request projection. A task UPDATE emits events, never another projection.
CREATE TRIGGER delegate_refresh INSTEAD OF UPDATE ON delegate_states BEGIN
  UPDATE tasks SET
    status = CASE OLD.state WHEN 'stopped' THEN 'needs_you' WHEN 'interrupted' THEN 'needs_you'
                            WHEN 'idle' THEN 'needs_you' ELSE OLD.state END,
    started_at = COALESCE(started_at, OLD.started_at),
    ended_at = CASE WHEN OLD.state IN ('done','failed') THEN COALESCE(OLD.ended_at, ended_at,
                        CAST(unixepoch('subsec') * 1000 AS INTEGER)) END
  WHERE lane = OLD.lane AND status <> 'cancelled';
END;
CREATE TRIGGER delegate_tasks_u AFTER UPDATE OF status ON tasks
WHEN EXISTS (SELECT 1 FROM lanes WHERE id = NEW.lane AND relationship = 'delegate') BEGIN
  INSERT INTO change_log(ts, entity, ref, op)
    SELECT CAST(unixepoch('subsec') * 1000 AS INTEGER), 'thread', id, 'upsert'
    FROM lanes WHERE id = NEW.lane OR id = (SELECT parent_lane FROM lanes WHERE id = NEW.lane);
  INSERT INTO change_log(ts, entity, ref, op)
    SELECT CAST(unixepoch('subsec') * 1000 AS INTEGER), 'task', task_id, 'upsert'
    FROM lanes WHERE id = (SELECT parent_lane FROM lanes WHERE id = NEW.lane) AND task_id IS NOT NULL;
  INSERT INTO change_log(ts, entity, ref, op)
    SELECT CAST(unixepoch('subsec') * 1000 AS INTEGER), 'waiting', 'task:' || NEW.id,
           CASE WHEN NEW.status = 'needs_you' THEN 'upsert' ELSE 'delete' END
    WHERE OLD.status <> NEW.status AND 'needs_you' IN (OLD.status, NEW.status);
END;
-- Settle the inbox before a late stop/retry can requeue outstanding work. The input
-- triggers cannot write a cancelled task, including with recursive_triggers enabled.
CREATE TRIGGER delegate_cancel AFTER UPDATE OF status ON tasks
WHEN NEW.status = 'cancelled' AND NEW.review_id IS NULL AND EXISTS (
  SELECT 1 FROM lanes WHERE id = NEW.lane AND relationship = 'delegate'
) BEGIN
  INSERT INTO change_log(ts, entity, ref, op)
    SELECT DISTINCT CAST(unixepoch('subsec') * 1000 AS INTEGER), 'waiting', 'run:' || run_id, 'delete'
    FROM inputs WHERE lane = NEW.lane AND status = 'interrupted' AND run_id IS NOT NULL;
  UPDATE inputs SET status = 'dropped' WHERE lane = NEW.lane
    AND status IN ('received','interrupted','processing');
END;
CREATE TRIGGER delegate_inputs_i AFTER INSERT ON inputs
WHEN EXISTS (SELECT 1 FROM lanes WHERE id = NEW.lane AND relationship = 'delegate') BEGIN
  UPDATE delegate_states SET state = state WHERE lane = NEW.lane;
END;
CREATE TRIGGER delegate_inputs_u AFTER UPDATE OF status ON inputs
WHEN EXISTS (SELECT 1 FROM lanes WHERE id = NEW.lane AND relationship = 'delegate') BEGIN
  UPDATE delegate_states SET state = state WHERE lane = NEW.lane;
END;
CREATE TRIGGER delegate_runs_i AFTER INSERT ON runs
WHEN EXISTS (SELECT 1 FROM lanes WHERE id = NEW.lane AND relationship = 'delegate') BEGIN
  UPDATE delegate_states SET state = state WHERE lane = NEW.lane;
END;
CREATE TRIGGER delegate_runs_u AFTER UPDATE OF status ON runs
WHEN EXISTS (SELECT 1 FROM lanes WHERE id = NEW.lane AND relationship = 'delegate') BEGIN
  UPDATE delegate_states SET state = state WHERE lane = NEW.lane;
END;
CREATE TRIGGER delegate_approvals_i AFTER INSERT ON approvals
WHEN EXISTS (SELECT 1 FROM lanes WHERE id = NEW.origin_lane AND relationship = 'delegate') BEGIN
  UPDATE delegate_states SET state = state WHERE lane = NEW.origin_lane;
END;
CREATE TRIGGER delegate_approvals_u AFTER UPDATE OF status ON approvals
WHEN EXISTS (SELECT 1 FROM lanes WHERE id = NEW.origin_lane AND relationship = 'delegate') BEGIN
  UPDATE delegate_states SET state = state WHERE lane = NEW.origin_lane;
END;
-- Upgrade queued v17 requests before they can be claimed, without changing a live run's origin.
UPDATE inputs SET kind = 'system', origin_kind = 'system', origin_label = 'system@task'
WHERE source = 'mcp_delegate' AND status IN ('received','interrupted','processing');
UPDATE tasks SET status = 'cancelled' WHERE status = 'cancelled' AND lane IN
  (SELECT lane FROM delegate_states);
UPDATE delegate_states SET state = state;

-- @migration 19：Wave C 服务端权威待发队列（排序、暂停）与非破坏性检查点回退标记。
PRAGMA user_version = 19;
ALTER TABLE inputs ADD COLUMN sort_key INTEGER;
ALTER TABLE inputs ADD COLUMN rewound_at INTEGER;
ALTER TABLE run_items ADD COLUMN rewound_at INTEGER;
ALTER TABLE lanes ADD COLUMN queue_paused INTEGER NOT NULL DEFAULT 0;
DROP TRIGGER cl_lanes_u;
CREATE TRIGGER cl_lanes_u AFTER UPDATE OF kind, domain, title, project_id, role, agent_override_json, workdir_json, task_id, pinned, archived, context_used, context_size, available_commands_json, queue_paused ON lanes BEGIN
  INSERT INTO change_log(ts, entity, ref, op) VALUES (CAST(unixepoch('subsec') * 1000 AS INTEGER), 'thread', NEW.id, 'upsert'); END;

-- @migration 20：Wave D 记录会话实际工作目录（含 worktree 真实路径），供原生 CLI 逃生舱与外部会话导入。
PRAGMA user_version = 20;
ALTER TABLE lane_sessions ADD COLUMN resolved_cwd TEXT;

-- @migration 21：记录 ACP 配置请求是否被当前会话应用，区分等待确认与明确拒绝。
PRAGMA user_version = 21;
-- 同一次会话可跨多轮切换模型，旧记录没有节点回报时保留 NULL。
ALTER TABLE runs ADD COLUMN effective_agent_json TEXT;
ALTER TABLE runs ADD COLUMN config_status TEXT;

-- @migration 22：等待点回答投递状态。决定已落库后可在节点离线、Hub 重启或命令超时后继续投递。
PRAGMA user_version = 22;
ALTER TABLE approvals ADD COLUMN class TEXT;
ALTER TABLE approvals ADD COLUMN answer_delivery_status TEXT;
ALTER TABLE approvals ADD COLUMN answer_delivery_attempts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE approvals ADD COLUMN answer_delivery_error TEXT;
ALTER TABLE approvals ADD COLUMN answer_delivery_updated_at INTEGER;
