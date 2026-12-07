-- v9 (KB 1.0 Wave 1-C): Ephemeral 7-day incremental push caches for KB docs & Wiki entities.
-- NO cl_* SQLite triggers: WITHOUT ROWID tables have no rowid, and cleanupDaily must not emit spurious
-- client delete events. Emitted strictly via explicit db.emit("kb_doc", id) / db.emit("wiki_entity", id).
CREATE TABLE kb_doc_signals(
  id TEXT PRIMARY KEY,
  entity_id TEXT,
  domain TEXT NOT NULL,
  title TEXT NOT NULL,
  doc_class TEXT NOT NULL,
  lifecycle_status TEXT NOT NULL,
  doc_family_id TEXT NOT NULL,
  inbox_state TEXT NOT NULL DEFAULT 'none',
  vault_status TEXT NOT NULL DEFAULT 'none',
  version_label TEXT NOT NULL DEFAULT '',
  version_count INTEGER NOT NULL DEFAULT 1,
  mtime INTEGER NOT NULL DEFAULT 0,
  ts INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX kb_doc_signals_ts ON kb_doc_signals(ts);

CREATE TABLE wiki_entity_signals(
  id TEXT PRIMARY KEY,
  path TEXT NOT NULL,
  title TEXT NOT NULL,
  visibility TEXT NOT NULL,
  compiled_at TEXT,
  dirty INTEGER NOT NULL DEFAULT 0,
  commit_sha TEXT,
  ts INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX wiki_entity_signals_ts ON wiki_entity_signals(ts);
