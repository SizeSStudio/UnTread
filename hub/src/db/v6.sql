-- v6 (v0.27): Multi-Agent War Rooms (work domain), Task DAG & Watch, In-App HTML Artifacts/Widgets,
-- Matter Kanban Board Stage, and KB Claim Governance Board. Every table is STRICT.

CREATE TABLE rooms(
  id TEXT PRIMARY KEY,               -- rm_<id>
  title TEXT NOT NULL,
  goal TEXT,
  matter_id INTEGER,
  repo TEXT,
  node_id TEXT,
  steward_id TEXT NOT NULL DEFAULT 'main',
  status TEXT NOT NULL DEFAULT 'active', -- active|archived
  wake_budget INTEGER NOT NULL DEFAULT 12,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
CREATE INDEX rooms_status_updated ON rooms(status, updated_at);
CREATE INDEX rooms_matter ON rooms(matter_id);

CREATE TABLE room_participants(
  room_id TEXT NOT NULL,
  agent_id TEXT NOT NULL,            -- main | specialist:<id> | node:<node_id>:<agent>
  kind TEXT NOT NULL,                -- main|specialist|node_agent
  label TEXT NOT NULL,
  node_id TEXT,
  agent_type TEXT,
  specialist_id TEXT,
  session_ref TEXT,
  last_seq INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL DEFAULT 'idle', -- idle|working|waiting|error
  joined_at INTEGER NOT NULL,
  PRIMARY KEY(room_id, agent_id)
) STRICT;
CREATE INDEX room_participants_status ON room_participants(room_id, status);

CREATE TABLE room_messages(
  id TEXT PRIMARY KEY,
  room_id TEXT NOT NULL,
  seq INTEGER NOT NULL,              -- 房间内单调递增序号（1, 2, ...）
  author_kind TEXT NOT NULL,         -- owner|agent|system
  author_id TEXT NOT NULL,
  author_label TEXT NOT NULL,
  kind TEXT NOT NULL DEFAULT 'message', -- message|mention|task_card|decision|steer
  text TEXT NOT NULL,
  mentions_json TEXT NOT NULL DEFAULT '[]',
  reply_to_id TEXT,
  task_id TEXT,
  status TEXT NOT NULL DEFAULT 'done', -- queued|working|done|error
  meta_json TEXT,
  ts INTEGER NOT NULL
) STRICT;
CREATE UNIQUE INDEX room_messages_room_seq ON room_messages(room_id, seq);
CREATE INDEX room_messages_room_ts ON room_messages(room_id, ts);
CREATE INDEX room_messages_task ON room_messages(task_id);

CREATE TABLE task_deps(
  task_id TEXT NOT NULL,
  depends_on_task_id TEXT NOT NULL,
  require_done INTEGER NOT NULL DEFAULT 1, -- 1 = 需 done，0 = 进 review/in_review 即可解锁
  created_at INTEGER NOT NULL,
  PRIMARY KEY(task_id, depends_on_task_id)
) STRICT;
CREATE INDEX task_deps_dep ON task_deps(depends_on_task_id);

CREATE TABLE artifacts(
  id TEXT PRIMARY KEY,               -- art_<id>
  kind TEXT NOT NULL,                -- site|widget|file
  name TEXT NOT NULL,
  title TEXT,
  version INTEGER NOT NULL DEFAULT 1,
  entry TEXT NOT NULL,               -- 入口相对路径，如 index.html
  blob_sha TEXT NOT NULL,            -- 入口内容 SHA-256（blobs/<sha>）
  size INTEGER NOT NULL DEFAULT 0,
  files_json TEXT,                   -- 多文件清单 JSON [{path, size, mime, blob_sha}]
  allow_network INTEGER NOT NULL DEFAULT 1, -- 默认 1（允许隔离 iframe 出网加载 CDN/图片/API），可按件切换为 0 离线沙箱
  thread_id TEXT,
  room_id TEXT,
  task_id TEXT,
  ts INTEGER NOT NULL
) STRICT;
CREATE INDEX artifacts_thread ON artifacts(thread_id, ts);
CREATE INDEX artifacts_room ON artifacts(room_id, ts);
CREATE INDEX artifacts_task ON artifacts(task_id, ts);
CREATE INDEX artifacts_name_ver ON artifacts(name, version);

CREATE TABLE kb_claim_governance(
  claim_id TEXT PRIMARY KEY,
  entity_id TEXT,
  stage TEXT NOT NULL DEFAULT 'active', -- inbox|active|disputed|verified|superseded|rejected|archived
  note TEXT,
  updated_by TEXT NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
CREATE INDEX kb_claim_gov_stage ON kb_claim_governance(stage, updated_at);
CREATE INDEX kb_claim_gov_entity ON kb_claim_governance(entity_id);

ALTER TABLE tasks ADD COLUMN parent_id TEXT;
ALTER TABLE tasks ADD COLUMN base_branch TEXT;
ALTER TABLE tasks ADD COLUMN room_id TEXT;
ALTER TABLE tasks ADD COLUMN review_state TEXT;
ALTER TABLE tasks ADD COLUMN watch_json TEXT;
CREATE INDEX tasks_parent ON tasks(parent_id);
CREATE INDEX tasks_room ON tasks(room_id);

ALTER TABLE matters ADD COLUMN board_stage TEXT;
CREATE INDEX matters_board_stage ON matters(board_stage, last_activity_at);
