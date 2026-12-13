use std::fs;
use std::path::Path;

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};

use crate::domain::{
    AccountProfile, AuthFlowState, Conversation, ConversationSource, Message, MessageRole,
    PlanStepRaw, RateLimitInfo, SearchHit, TodoItem, TodoStatus,
};
use crate::errors::{ChatyError, Result};
use crate::security::ensure_secure_dir;

const MIGRATION_001: &str = include_str!("../migrations/001_init.sql");
const MIGRATION_002: &str = include_str!("../migrations/002_v030.sql");
const MIGRATION_003: &str = include_str!("../migrations/003_v040.sql");

pub struct Storage {
    conn: Connection,
}

impl Storage {
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            ensure_secure_dir(parent)?;
        }
        let conn = Connection::open(db_path)
            .map_err(|e| ChatyError::Storage(format!("Failed opening SQLite DB: {e}")))?;

        #[cfg(unix)]
        if db_path.exists() {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(db_path, fs::Permissions::from_mode(0o600));
        }

        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;",
        )
        .map_err(|e| ChatyError::Storage(format!("PRAGMA setup failed: {e}")))?;

        let mut storage = Self { conn };
        storage.run_migrations()?;
        storage.verify_integrity()?;
        Ok(storage)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()
            .map_err(|e| ChatyError::Storage(format!("In-memory SQLite failed: {e}")))?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")
            .map_err(|e| ChatyError::Storage(format!("PRAGMA setup failed: {e}")))?;
        let mut storage = Self { conn };
        storage.run_migrations()?;
        Ok(storage)
    }

    fn run_migrations(&mut self) -> Result<()> {
        let has_table: bool = self
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='schema_migrations')",
                [],
                |row| row.get(0),
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;

        let current_version: i64 = if has_table {
            self.conn
                .query_row(
                    "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
                    [],
                    |row| row.get(0),
                )
                .map_err(|e| ChatyError::Storage(e.to_string()))?
        } else {
            0
        };

        if current_version < 1 {
            let tx = self
                .conn
                .transaction()
                .map_err(|e| ChatyError::Storage(e.to_string()))?;
            tx.execute_batch(MIGRATION_001)
                .map_err(|e| ChatyError::Storage(format!("Migration 001 failed: {e}")))?;
            tx.execute(
                "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (1, ?1)",
                params![Utc::now().timestamp()],
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
            tx.commit()
                .map_err(|e| ChatyError::Storage(e.to_string()))?;
        }

        if current_version < 2 {
            let tx = self
                .conn
                .transaction()
                .map_err(|e| ChatyError::Storage(e.to_string()))?;
            // Guard against columns already existing in partially migrated DBs.
            let has_col: bool = tx
                .query_row(
                    "SELECT COUNT(*) > 0 FROM pragma_table_info('conversations') WHERE name='title_manual'",
                    [],
                    |row| row.get(0),
                )
                .unwrap_or(false);
            if !has_col {
                tx.execute_batch(MIGRATION_002)
                    .map_err(|e| ChatyError::Storage(format!("Migration 002 failed: {e}")))?;
            }
            tx.execute(
                "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (2, ?1)",
                params![Utc::now().timestamp()],
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
            tx.commit()
                .map_err(|e| ChatyError::Storage(e.to_string()))?;
        }

        if current_version < 3 {
            let tx = self
                .conn
                .transaction()
                .map_err(|e| ChatyError::Storage(e.to_string()))?;
            tx.execute_batch(MIGRATION_003)
                .map_err(|e| ChatyError::Storage(format!("Migration 003 failed: {e}")))?;
            tx.execute(
                "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (3, ?1)",
                params![Utc::now().timestamp()],
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
            tx.commit()
                .map_err(|e| ChatyError::Storage(e.to_string()))?;
        }

        Ok(())
    }

    pub fn verify_integrity(&self) -> Result<()> {
        let res: String = self
            .conn
            .query_row("PRAGMA quick_check", [], |row| row.get(0))
            .map_err(|e| ChatyError::Storage(format!("Integrity check failed: {e}")))?;
        if res != "ok" {
            return Err(ChatyError::Storage(format!(
                "Database integrity check returned: {res}"
            )));
        }
        Ok(())
    }

    pub fn backup_to(&self, dest: &Path) -> Result<()> {
        if let Some(parent) = dest.parent() {
            ensure_secure_dir(parent)?;
        }
        let mut dst = Connection::open(dest)
            .map_err(|e| ChatyError::Storage(format!("Backup destination error: {e}")))?;
        let backup = rusqlite::backup::Backup::new(&self.conn, &mut dst)
            .map_err(|e| ChatyError::Storage(format!("Backup init error: {e}")))?;
        backup
            .run_to_completion(128, std::time::Duration::from_millis(5), None)
            .map_err(|e| ChatyError::Storage(format!("Backup copy error: {e}")))?;
        Ok(())
    }

    pub fn upsert_conversation(&mut self, conv: &Conversation) -> Result<()> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        tx.execute(
            "INSERT INTO conversations (
                id, source, title, title_manual, auto_named, model, provider, archived, bookmarked,
                continued_from_id, import_batch_id, created_at, updated_at, metadata_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
             ON CONFLICT(id) DO UPDATE SET
                title = CASE
                    WHEN conversations.title_manual = 1 OR conversations.auto_named = 1
                        THEN conversations.title
                    ELSE excluded.title
                END,
                title_manual = MAX(conversations.title_manual, excluded.title_manual),
                auto_named = MAX(conversations.auto_named, excluded.auto_named),
                model = COALESCE(excluded.model, conversations.model),
                provider = COALESCE(excluded.provider, conversations.provider),
                archived = excluded.archived,
                updated_at = MAX(conversations.updated_at, excluded.updated_at),
                metadata_json = COALESCE(excluded.metadata_json, conversations.metadata_json)",
            params![
                conv.id,
                conv.source.as_str(),
                conv.title,
                conv.title_manual as i64,
                conv.auto_named as i64,
                conv.model,
                conv.provider,
                conv.archived as i64,
                conv.bookmarked as i64,
                conv.continued_from_id,
                conv.import_batch_id,
                conv.created_at,
                conv.updated_at,
                conv.metadata_json,
            ],
        )
        .map_err(|e| ChatyError::Storage(e.to_string()))?;
        tx.commit()
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn upsert_message(&mut self, msg: &Message, conv_title: &str) -> Result<()> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        tx.execute(
            "INSERT INTO messages (
                id, conversation_id, seq, role, content, raw_markdown, model,
                tool_name, tool_server, tool_status, mcp_app_uri, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(id) DO UPDATE SET
                content = excluded.content,
                raw_markdown = excluded.raw_markdown,
                tool_status = COALESCE(excluded.tool_status, messages.tool_status),
                mcp_app_uri = COALESCE(excluded.mcp_app_uri, messages.mcp_app_uri)",
            params![
                msg.id,
                msg.conversation_id,
                msg.seq,
                msg.role.as_str(),
                msg.content,
                msg.raw_markdown,
                msg.model,
                msg.tool_name,
                msg.tool_server,
                msg.tool_status,
                msg.mcp_app_uri,
                msg.created_at,
            ],
        )
        .map_err(|e| ChatyError::Storage(e.to_string()))?;

        tx.execute(
            "DELETE FROM messages_fts WHERE message_id = ?1",
            params![msg.id],
        )
        .map_err(|e| ChatyError::Storage(e.to_string()))?;
        tx.execute(
            "INSERT INTO messages_fts (conversation_id, message_id, title, content)
             VALUES (?1, ?2, ?3, ?4)",
            params![msg.conversation_id, msg.id, conv_title, msg.raw_markdown],
        )
        .map_err(|e| ChatyError::Storage(e.to_string()))?;

        tx.commit()
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn list_conversations(
        &self,
        source: Option<ConversationSource>,
        include_archived: bool,
        only_bookmarked: bool,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<Conversation>> {
        let mut sql = String::from(
            "SELECT id, source, title, title_manual, auto_named, model, provider, archived, bookmarked,
                    continued_from_id, import_batch_id, created_at, updated_at, metadata_json
             FROM conversations WHERE 1=1",
        );
        if source.is_some() {
            sql.push_str(" AND source = ?1");
        }
        if !include_archived {
            sql.push_str(" AND archived = 0");
        }
        if only_bookmarked {
            sql.push_str(" AND bookmarked = 1");
        }
        sql.push_str(" ORDER BY updated_at DESC LIMIT ?2 OFFSET ?3");

        // Use consistent parameter slots with SQLITE NULL-safe binding
        let src_val = source.map(|s| s.as_str().to_string());
        let query = if src_val.is_some() {
            sql
        } else {
            sql.replace("?2", "?1").replace("?3", "?2")
        };

        let mut stmt = self
            .conn
            .prepare(&query)
            .map_err(|e| ChatyError::Storage(e.to_string()))?;

        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<Conversation> {
            let src_s: String = row.get(1)?;
            Ok(Conversation {
                id: row.get(0)?,
                source: ConversationSource::parse(&src_s),
                title: row.get(2)?,
                title_manual: row.get::<_, i64>(3)? != 0,
                auto_named: row.get::<_, i64>(4)? != 0,
                model: row.get(5)?,
                provider: row.get(6)?,
                archived: row.get::<_, i64>(7)? != 0,
                bookmarked: row.get::<_, i64>(8)? != 0,
                continued_from_id: row.get(9)?,
                import_batch_id: row.get(10)?,
                created_at: row.get(11)?,
                updated_at: row.get(12)?,
                metadata_json: row.get(13)?,
            })
        };

        let rows = if let Some(src) = src_val {
            stmt.query_map(params![src, limit as i64, offset as i64], map_row)
        } else {
            stmt.query_map(params![limit as i64, offset as i64], map_row)
        }
        .map_err(|e| ChatyError::Storage(e.to_string()))?;

        let mut out = Vec::new();
        for item in rows {
            out.push(item.map_err(|e| ChatyError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn get_conversation(&self, id: &str) -> Result<Option<Conversation>> {
        self.conn
            .query_row(
                "SELECT id, source, title, title_manual, auto_named, model, provider, archived, bookmarked,
                        continued_from_id, import_batch_id, created_at, updated_at, metadata_json
                 FROM conversations WHERE id = ?1",
                params![id],
                |row| {
                    let src_s: String = row.get(1)?;
                    Ok(Conversation {
                        id: row.get(0)?,
                        source: ConversationSource::parse(&src_s),
                        title: row.get(2)?,
                        title_manual: row.get::<_, i64>(3)? != 0,
                        auto_named: row.get::<_, i64>(4)? != 0,
                        model: row.get(5)?,
                        provider: row.get(6)?,
                        archived: row.get::<_, i64>(7)? != 0,
                        bookmarked: row.get::<_, i64>(8)? != 0,
                        continued_from_id: row.get(9)?,
                        import_batch_id: row.get(10)?,
                        created_at: row.get(11)?,
                        updated_at: row.get(12)?,
                        metadata_json: row.get(13)?,
                    })
                },
            )
            .optional()
            .map_err(|e| ChatyError::Storage(e.to_string()))
    }

    pub fn get_messages(&self, conversation_id: &str) -> Result<Vec<Message>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, conversation_id, seq, role, content, raw_markdown, model,
                        tool_name, tool_server, tool_status, mcp_app_uri, created_at
                 FROM messages WHERE conversation_id = ?1 ORDER BY seq ASC",
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![conversation_id], |row| {
                let role_s: String = row.get(3)?;
                Ok(Message {
                    id: row.get(0)?,
                    conversation_id: row.get(1)?,
                    seq: row.get(2)?,
                    role: MessageRole::parse(&role_s),
                    content: row.get(4)?,
                    raw_markdown: row.get(5)?,
                    model: row.get(6)?,
                    tool_name: row.get(7)?,
                    tool_server: row.get(8)?,
                    tool_status: row.get(9)?,
                    mcp_app_uri: row.get(10)?,
                    created_at: row.get(11)?,
                })
            })
            .map_err(|e| ChatyError::Storage(e.to_string()))?;

        let mut out = Vec::new();
        for item in rows {
            out.push(item.map_err(|e| ChatyError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn toggle_bookmark(&mut self, conversation_id: &str) -> Result<bool> {
        self.conn
            .execute(
                "UPDATE conversations SET bookmarked = CASE WHEN bookmarked = 0 THEN 1 ELSE 0 END WHERE id = ?1",
                params![conversation_id],
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        let val: i64 = self
            .conn
            .query_row(
                "SELECT bookmarked FROM conversations WHERE id = ?1",
                params![conversation_id],
                |row| row.get(0),
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        Ok(val != 0)
    }

    pub fn set_archived(&mut self, conversation_id: &str, archived: bool) -> Result<()> {
        self.conn
            .execute(
                "UPDATE conversations SET archived = ?2 WHERE id = ?1",
                params![conversation_id, archived as i64],
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn rename_conversation(&mut self, conversation_id: &str, new_title: &str) -> Result<()> {
        self.rename_conversation_with_flags(conversation_id, new_title, true, false)
    }

    pub fn rename_conversation_with_flags(
        &mut self,
        conversation_id: &str,
        new_title: &str,
        title_manual: bool,
        auto_named: bool,
    ) -> Result<()> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        tx.execute(
            "UPDATE conversations
             SET title = ?2,
                 title_manual = CASE WHEN ?3 = 1 THEN 1 ELSE title_manual END,
                 auto_named = CASE WHEN ?4 = 1 THEN 1 ELSE auto_named END
             WHERE id = ?1",
            params![
                conversation_id,
                new_title,
                title_manual as i64,
                auto_named as i64
            ],
        )
        .map_err(|e| ChatyError::Storage(e.to_string()))?;
        tx.execute(
            "UPDATE messages_fts SET title = ?2 WHERE conversation_id = ?1",
            params![conversation_id, new_title],
        )
        .map_err(|e| ChatyError::Storage(e.to_string()))?;
        tx.commit()
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn delete_conversation(&mut self, conversation_id: &str) -> Result<()> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        tx.execute(
            "DELETE FROM messages_fts WHERE conversation_id = ?1",
            params![conversation_id],
        )
        .map_err(|e| ChatyError::Storage(e.to_string()))?;
        tx.execute(
            "DELETE FROM conversations WHERE id = ?1",
            params![conversation_id],
        )
        .map_err(|e| ChatyError::Storage(e.to_string()))?;
        tx.commit()
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        // Safe FTS5 phrase match wrapped in double quotes with escaped quotes.
        let fts_query = format!("\"{}\"", q.replace('"', "\"\""));
        let mut stmt = self
            .conn
            .prepare(
                "SELECT c.id, c.title, c.source, f.message_id,
                        snippet(messages_fts, 3, '[', ']', '...', 18), c.updated_at
                 FROM messages_fts f
                 JOIN conversations c ON c.id = f.conversation_id
                 WHERE messages_fts MATCH ?1
                 ORDER BY c.updated_at DESC
                 LIMIT ?2",
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;

        let rows = stmt
            .query_map(params![fts_query, limit as i64], |row| {
                let src: String = row.get(2)?;
                Ok(SearchHit {
                    conversation_id: row.get(0)?,
                    conversation_title: row.get(1)?,
                    source: ConversationSource::parse(&src),
                    message_id: row.get(3)?,
                    snippet: row.get(4)?,
                    updated_at: row.get(5)?,
                })
            })
            .map_err(|e| ChatyError::Storage(e.to_string()))?;

        let mut hits = Vec::new();
        for row in rows {
            hits.push(row.map_err(|e| ChatyError::Storage(e.to_string()))?);
        }
        Ok(hits)
    }

    pub fn record_import_batch(
        &mut self,
        id: &str,
        archive_name: &str,
        conv_count: usize,
        msg_count: usize,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO import_batches (id, archive_name, conversation_count, message_count, imported_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    id,
                    archive_name,
                    conv_count as i64,
                    msg_count as i64,
                    Utc::now().timestamp()
                ],
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn import_conversations_batch(
        &mut self,
        batch_id: &str,
        archive_name: &str,
        items: &[(Conversation, Vec<Message>)],
    ) -> Result<(usize, usize)> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| ChatyError::Storage(e.to_string()))?;

        let mut conv_count = 0usize;
        let mut msg_count = 0usize;

        for (conv, msgs) in items {
            tx.execute(
                "INSERT OR REPLACE INTO conversations (
                    id, source, title, title_manual, auto_named, model, provider, archived, bookmarked,
                    continued_from_id, import_batch_id, created_at, updated_at, metadata_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    conv.id,
                    conv.source.as_str(),
                    conv.title,
                    conv.title_manual as i64,
                    conv.auto_named as i64,
                    conv.model,
                    conv.provider,
                    conv.archived as i64,
                    conv.bookmarked as i64,
                    conv.continued_from_id,
                    Some(batch_id),
                    conv.created_at,
                    conv.updated_at,
                    conv.metadata_json,
                ],
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;

            tx.execute(
                "DELETE FROM messages_fts WHERE conversation_id = ?1",
                params![conv.id],
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;

            for msg in msgs {
                tx.execute(
                    "INSERT OR REPLACE INTO messages (
                        id, conversation_id, seq, role, content, raw_markdown, model,
                        tool_name, tool_server, tool_status, mcp_app_uri, created_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                    params![
                        msg.id,
                        msg.conversation_id,
                        msg.seq,
                        msg.role.as_str(),
                        msg.content,
                        msg.raw_markdown,
                        msg.model,
                        msg.tool_name,
                        msg.tool_server,
                        msg.tool_status,
                        msg.mcp_app_uri,
                        msg.created_at,
                    ],
                )
                .map_err(|e| ChatyError::Storage(e.to_string()))?;

                tx.execute(
                    "INSERT INTO messages_fts (conversation_id, message_id, title, content)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![conv.id, msg.id, conv.title, msg.raw_markdown],
                )
                .map_err(|e| ChatyError::Storage(e.to_string()))?;
                msg_count += 1;
            }
            conv_count += 1;
        }

        tx.execute(
            "INSERT INTO import_batches (id, archive_name, conversation_count, message_count, imported_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                batch_id,
                archive_name,
                conv_count as i64,
                msg_count as i64,
                Utc::now().timestamp()
            ],
        )
        .map_err(|e| ChatyError::Storage(e.to_string()))?;

        tx.commit()
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        Ok((conv_count, msg_count))
    }

    pub fn record_mcp_audit(
        &mut self,
        server_name: &str,
        tool_name: &str,
        decision: &str,
        summary: &str,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO mcp_audit_log (server_name, tool_name, decision, summary, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    server_name,
                    tool_name,
                    decision,
                    summary,
                    Utc::now().timestamp()
                ],
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn export_conversation_markdown(&self, conversation_id: &str) -> Result<String> {
        let conv = self
            .get_conversation(conversation_id)?
            .ok_or_else(|| ChatyError::Storage("Conversation not found".into()))?;
        let msgs = self.get_messages(conversation_id)?;
        let mut out = format!("# {}\n\n", conv.title);
        if let Some(model) = &conv.model {
            out.push_str(&format!("- Model: `{model}`\n"));
        }
        out.push_str(&format!("- Source: `{}`\n\n---\n\n", conv.source.as_str()));
        for msg in msgs {
            let label = match msg.role {
                MessageRole::User => "You",
                MessageRole::Assistant => "Agent",
                MessageRole::Tool => "Tool",
                MessageRole::System => "System",
            };
            out.push_str(&format!("## {label}\n\n{}\n\n", msg.raw_markdown));
        }
        Ok(out)
    }

    // --- Structured TODOs ---

    pub fn list_todos(&self, conversation_id: &str) -> Result<Vec<TodoItem>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, conversation_id, position, title, details, status, verified, created_at, updated_at
                 FROM todos
                 WHERE conversation_id = ?1
                 ORDER BY position ASC, created_at ASC",
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;

        let rows = stmt
            .query_map(params![conversation_id], |row| {
                let status_str: String = row.get(5)?;
                let verified_i: i64 = row.get(6)?;
                Ok(TodoItem {
                    id: row.get(0)?,
                    conversation_id: row.get(1)?,
                    position: row.get(2)?,
                    title: row.get(3)?,
                    details: row.get(4)?,
                    status: TodoStatus::parse_wire(&status_str),
                    verified: verified_i != 0,
                    created_at: row.get(7)?,
                    updated_at: row.get(8)?,
                })
            })
            .map_err(|e| ChatyError::Storage(e.to_string()))?;

        let mut items = Vec::new();
        for r in rows {
            items.push(r.map_err(|e| ChatyError::Storage(e.to_string()))?);
        }
        Ok(items)
    }

    pub fn upsert_todo_item(&mut self, item: &TodoItem) -> Result<()> {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO todos (
                    id, conversation_id, position, title, details, status, verified, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    item.id,
                    item.conversation_id,
                    item.position,
                    item.title,
                    item.details,
                    item.status.as_db_str(),
                    item.verified as i64,
                    item.created_at,
                    item.updated_at,
                ],
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn replace_todos_from_plan(
        &mut self,
        conversation_id: &str,
        steps: &[PlanStepRaw],
    ) -> Result<Vec<TodoItem>> {
        let now = Utc::now().timestamp();
        let tx = self
            .conn
            .transaction()
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        tx.execute(
            "DELETE FROM todos WHERE conversation_id = ?1",
            params![conversation_id],
        )
        .map_err(|e| ChatyError::Storage(e.to_string()))?;

        let mut out = Vec::with_capacity(steps.len());
        for (i, step) in steps.iter().enumerate() {
            let status = step.status;
            let verified = status == TodoStatus::Completed;
            let item = TodoItem {
                id: format!("todo-{conversation_id}-{i}"),
                conversation_id: conversation_id.to_string(),
                position: i as i64,
                title: step.step.trim().to_string(),
                details: None,
                status,
                verified,
                created_at: now,
                updated_at: now,
            };
            tx.execute(
                "INSERT INTO todos (
                    id, conversation_id, position, title, details, status, verified, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    item.id,
                    item.conversation_id,
                    item.position,
                    item.title,
                    item.details,
                    item.status.as_db_str(),
                    item.verified as i64,
                    item.created_at,
                    item.updated_at,
                ],
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
            out.push(item);
        }
        tx.commit()
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        Ok(out)
    }

    pub fn set_todo_status(&mut self, id: &str, status: TodoStatus, verified: bool) -> Result<()> {
        if status == TodoStatus::Completed && !verified {
            return Err(ChatyError::Security(
                "Cannot mark TODO item completed without verified completion evidence.".into(),
            ));
        }
        let now = Utc::now().timestamp();
        self.conn
            .execute(
                "UPDATE todos SET status = ?2, verified = ?3, updated_at = ?4 WHERE id = ?1",
                params![id, status.as_db_str(), verified as i64, now],
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        Ok(())
    }

    /// Retention policy: prunes wholly-completed TODO lists beyond the latest `keep_latest_lists`
    /// conversations, leaving any list with pending or in-progress tasks untouched.
    pub fn prune_old_completed_todos(&mut self, keep_latest_lists: usize) -> Result<usize> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT conversation_id, MAX(updated_at) as last_upd
                 FROM todos
                 GROUP BY conversation_id
                 HAVING SUM(CASE WHEN status IN ('pending', 'in_progress') THEN 1 ELSE 0 END) = 0
                 ORDER BY last_upd DESC",
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        let completed_convs: Vec<String> = stmt
            .query_map([], |row| row.get(0))
            .map_err(|e| ChatyError::Storage(e.to_string()))?
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);

        if completed_convs.len() <= keep_latest_lists {
            return Ok(0);
        }
        let mut deleted = 0usize;
        for cid in &completed_convs[keep_latest_lists..] {
            let n = self
                .conn
                .execute("DELETE FROM todos WHERE conversation_id = ?1", params![cid])
                .map_err(|e| ChatyError::Storage(e.to_string()))?;
            deleted += n;
        }
        Ok(deleted)
    }

    // --- Multi-Account Profiles (non-secret local metadata; credentials stay in isolated CODEX_HOME) ---

    pub fn ensure_default_account(&mut self, default_codex_home: &str) -> Result<AccountProfile> {
        let existing = self.list_accounts()?;
        if let Some(active) = existing.iter().find(|a| a.is_active).cloned() {
            return Ok(active);
        }
        if let Some(first) = existing.first().cloned() {
            self.set_active_account(&first.id)?;
            return Ok(AccountProfile {
                is_active: true,
                ..first
            });
        }
        let now = Utc::now().timestamp();
        let def = AccountProfile {
            id: "default".to_string(),
            label: "Primary Account".to_string(),
            codex_home: default_codex_home.to_string(),
            email: None,
            plan_type: None,
            workspace_name: None,
            auth_state: "Unauthenticated".to_string(),
            rate_limits: None,
            last_refreshed_at: None,
            is_active: true,
            created_at: now,
            updated_at: now,
        };
        self.upsert_account(&def)?;
        Ok(def)
    }

    pub fn list_accounts(&self) -> Result<Vec<AccountProfile>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, label, codex_home, email, plan_type, workspace_name, auth_state,
                        quota_json, last_refreshed_at, is_active, created_at, updated_at
                 FROM accounts
                 ORDER BY is_active DESC, created_at ASC",
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;

        let rows = stmt
            .query_map([], |row| {
                let active_i: i64 = row.get(9)?;
                let rl_json: Option<String> = row.get(7)?;
                let rate_limits = rl_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<RateLimitInfo>(s).ok());
                Ok(AccountProfile {
                    id: row.get(0)?,
                    label: row.get(1)?,
                    codex_home: row.get(2)?,
                    email: row.get(3)?,
                    plan_type: row.get(4)?,
                    workspace_name: row.get(5)?,
                    auth_state: row.get(6)?,
                    rate_limits,
                    last_refreshed_at: row.get(8)?,
                    is_active: active_i != 0,
                    created_at: row.get(10)?,
                    updated_at: row.get(11)?,
                })
            })
            .map_err(|e| ChatyError::Storage(e.to_string()))?;

        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| ChatyError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn upsert_account(&mut self, acct: &AccountProfile) -> Result<()> {
        let rl_json = acct
            .rate_limits
            .as_ref()
            .and_then(|r| serde_json::to_string(r).ok());
        self.conn
            .execute(
                "INSERT OR REPLACE INTO accounts (
                    id, label, codex_home, email, plan_type, workspace_name, auth_state,
                    quota_json, last_refreshed_at, is_active, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    acct.id,
                    acct.label,
                    acct.codex_home,
                    acct.email,
                    acct.plan_type,
                    acct.workspace_name,
                    acct.auth_state,
                    rl_json,
                    acct.last_refreshed_at,
                    acct.is_active as i64,
                    acct.created_at,
                    acct.updated_at,
                ],
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn sync_active_account_state(
        &mut self,
        account_id: &str,
        auth: &AuthFlowState,
        rate_limits: Option<&RateLimitInfo>,
    ) -> Result<()> {
        let now = Utc::now().timestamp();
        let (email, plan_type, workspace_name, auth_state) = match auth {
            AuthFlowState::Authenticated {
                email,
                plan_type,
                workspace_name,
            } => (
                email.clone(),
                plan_type.clone(),
                workspace_name.clone(),
                "Authenticated".to_string(),
            ),
            other => (None, None, None, other.status_badge().to_string()),
        };
        let rl_json = rate_limits.and_then(|r| serde_json::to_string(r).ok());
        self.conn
            .execute(
                "UPDATE accounts
                 SET email = COALESCE(?2, email),
                     plan_type = COALESCE(?3, plan_type),
                     workspace_name = COALESCE(?4, workspace_name),
                     auth_state = ?5,
                     quota_json = COALESCE(?6, quota_json),
                     last_refreshed_at = ?7,
                     updated_at = ?7
                 WHERE id = ?1",
                params![
                    account_id,
                    email,
                    plan_type,
                    workspace_name,
                    auth_state,
                    rl_json,
                    now,
                ],
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn set_active_account(&mut self, account_id: &str) -> Result<()> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        let exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM accounts WHERE id = ?1)",
                params![account_id],
                |row| row.get(0),
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        if !exists {
            return Err(ChatyError::Storage(format!(
                "Account profile not found: {account_id}"
            )));
        }
        tx.execute("UPDATE accounts SET is_active = 0", [])
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        tx.execute(
            "UPDATE accounts SET is_active = 1, updated_at = ?2 WHERE id = ?1",
            params![account_id, Utc::now().timestamp()],
        )
        .map_err(|e| ChatyError::Storage(e.to_string()))?;
        tx.commit()
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn rename_account_label(&mut self, account_id: &str, new_label: &str) -> Result<()> {
        let clean = new_label.trim();
        if clean.is_empty() {
            return Err(ChatyError::Config("Account label cannot be empty.".into()));
        }
        self.conn
            .execute(
                "UPDATE accounts SET label = ?2, updated_at = ?3 WHERE id = ?1",
                params![account_id, clean, Utc::now().timestamp()],
            )
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn remove_account(&mut self, account_id: &str) -> Result<()> {
        let accounts = self.list_accounts()?;
        if accounts.len() <= 1 {
            return Err(ChatyError::Config(
                "Cannot remove the only remaining account profile.".into(),
            ));
        }
        self.conn
            .execute("DELETE FROM accounts WHERE id = ?1", params![account_id])
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        let remaining = self.list_accounts()?;
        if !remaining.iter().any(|a| a.is_active)
            && let Some(first) = remaining.first()
        {
            self.set_active_account(&first.id)?;
        }
        Ok(())
    }
}
