PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    applied_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS conversations (
    id TEXT PRIMARY KEY,
    source TEXT NOT NULL CHECK (source IN ('native', 'imported')),
    title TEXT NOT NULL,
    model TEXT,
    provider TEXT,
    archived INTEGER NOT NULL DEFAULT 0,
    bookmarked INTEGER NOT NULL DEFAULT 0,
    continued_from_id TEXT REFERENCES conversations(id) ON DELETE SET NULL,
    import_batch_id TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    metadata_json TEXT
);

CREATE INDEX IF NOT EXISTS idx_conversations_source_updated
    ON conversations(source, archived, updated_at DESC);

CREATE TABLE IF NOT EXISTS messages (
    id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('user', 'assistant', 'system', 'tool')),
    content TEXT NOT NULL,
    raw_markdown TEXT NOT NULL,
    model TEXT,
    tool_name TEXT,
    tool_server TEXT,
    tool_status TEXT,
    mcp_app_uri TEXT,
    created_at INTEGER NOT NULL,
    UNIQUE(conversation_id, seq)
);

CREATE INDEX IF NOT EXISTS idx_messages_conversation_seq
    ON messages(conversation_id, seq ASC);

CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
    conversation_id UNINDEXED,
    message_id UNINDEXED,
    title,
    content,
    tokenize = 'unicode61'
);

CREATE TABLE IF NOT EXISTS import_batches (
    id TEXT PRIMARY KEY,
    archive_name TEXT NOT NULL,
    archive_sha256 TEXT,
    conversation_count INTEGER NOT NULL,
    message_count INTEGER NOT NULL,
    imported_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS mcp_audit_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    server_name TEXT NOT NULL,
    tool_name TEXT NOT NULL,
    decision TEXT NOT NULL CHECK (decision IN ('approved', 'approved_session', 'denied', 'failed')),
    summary TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
