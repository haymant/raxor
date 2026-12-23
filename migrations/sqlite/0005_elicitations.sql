-- Durable elicitation gates (ACP elicitation/create -> Option list /
-- Question flow). REST answer is authoritative before AG-UI resume,
-- exactly like approvals.
CREATE TABLE IF NOT EXISTS elicitations (
    id TEXT PRIMARY KEY,
    conversation_id TEXT,
    session_id TEXT,
    run_id TEXT,
    message TEXT,
    mode TEXT,
    schema_json TEXT,
    status TEXT NOT NULL DEFAULT 'pending',
    action TEXT,
    answer_json TEXT,
    created_at TEXT NOT NULL,
    answered_at TEXT
);
