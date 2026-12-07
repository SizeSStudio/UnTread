-- v8 (#307, PD-08 M1): 轻量 Project 容器模型，以及 threads / tasks 归属 project_id。
-- 严禁批量灌入存量 matters（matters 继续留在「办事」收件箱）。Every table is STRICT.

CREATE TABLE projects(
  id TEXT PRIMARY KEY,               -- prj_<id>
  name TEXT NOT NULL,
  domain TEXT NOT NULL DEFAULT 'work', -- work|personal（§读5.1：personal 严禁绑飞书群或暴露给共享/他人会话）
  workspace_path TEXT,
  node_id TEXT,
  default_executor TEXT,
  feishu_chat_ids_json TEXT NOT NULL DEFAULT '[]',
  sort_order INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL DEFAULT 'active', -- active|archived
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
CREATE INDEX idx_projects_status_sort ON projects(status, sort_order, updated_at);

ALTER TABLE threads ADD COLUMN project_id TEXT;
CREATE INDEX idx_threads_project_id ON threads(project_id);

ALTER TABLE tasks ADD COLUMN project_id TEXT;
CREATE INDEX idx_tasks_project_id ON tasks(project_id);
