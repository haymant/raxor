CREATE TABLE IF NOT EXISTS rsi_knowledge_utility (
  entry_id TEXT PRIMARY KEY,
  model_scope TEXT NOT NULL DEFAULT '',
  fired INTEGER NOT NULL DEFAULT 0,
  held_out INTEGER NOT NULL DEFAULT 0,
  helped INTEGER NOT NULL DEFAULT 0,
  not_helped INTEGER NOT NULL DEFAULT 0,
  archived INTEGER NOT NULL DEFAULT 0,
  last_fired_at TEXT,
  updated_at TEXT NOT NULL
);
