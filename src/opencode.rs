use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::domain::{Conversation, ConversationSource, Message, MessageRole};
use crate::errors::{ChatyError, Result};

#[derive(Debug, Clone)]
pub struct OpenCodeSession {
    pub id: String,
    pub project_id: String,
    pub project_worktree: Option<String>,
    pub title: String,
    pub directory: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub model: Option<String>,
}

pub fn candidate_db_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        let p = PathBuf::from(xdg).join("opencode/opencode.db");
        out.push(p);
    }
    if let Ok(home) = std::env::var("HOME") {
        out.push(PathBuf::from(home).join(".local/share/opencode/opencode.db"));
    }
    out.sort();
    out.dedup();
    out
}

fn open_readonly(path: &Path) -> Result<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| {
        ChatyError::Storage(format!(
            "Failed opening OpenCode DB {}: {e}",
            path.display()
        ))
    })
}

fn has_table(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |r| r.get::<_, i64>(0),
    )
    .unwrap_or(0)
        > 0
}

pub fn discover_sessions_for_workspace(workspace_root: &Path) -> Result<Vec<OpenCodeSession>> {
    let mut all = Vec::new();
    for db in candidate_db_paths() {
        if db.exists() {
            all.extend(discover_sessions_from_db(&db, workspace_root)?);
        }
    }
    all.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
    all.dedup_by(|a, b| a.id == b.id);
    Ok(all)
}

pub fn discover_sessions_from_db(db: &Path, workspace_root: &Path) -> Result<Vec<OpenCodeSession>> {
    let ws = fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let ws_str = ws.to_string_lossy().to_string();
    let mut sessions = Vec::new();
    let conn = match open_readonly(db) {
        Ok(c) => c,
        Err(_) => return Ok(Vec::new()),
    };
    if !has_table(&conn, "session") || !has_table(&conn, "project") {
        return Ok(Vec::new());
    }
    let mut stmt = match conn.prepare(
        "SELECT s.id, s.project_id, s.title, s.directory, s.time_created, s.time_updated,
                    COALESCE(s.model, ''), COALESCE(p.worktree, '')
             FROM session s
             LEFT JOIN project p ON p.id = s.project_id
             WHERE s.time_archived IS NULL
             ORDER BY s.time_updated DESC
             LIMIT 500",
    ) {
        Ok(s) => s,
        Err(_) => return Ok(Vec::new()),
    };
    let rows = match stmt.query_map([], |row| {
        Ok(OpenCodeSession {
            id: row.get(0)?,
            project_id: row.get(1)?,
            title: row.get(2)?,
            directory: row.get(3)?,
            created_at: row.get::<_, i64>(4)? / 1000,
            updated_at: row.get::<_, i64>(5)? / 1000,
            model: {
                let m: String = row.get(6)?;
                if m.trim().is_empty() { None } else { Some(m) }
            },
            project_worktree: {
                let w: String = row.get(7)?;
                if w.trim().is_empty() { None } else { Some(w) }
            },
        })
    }) {
        Ok(r) => r,
        Err(_) => return Ok(Vec::new()),
    };
    for row in rows.flatten() {
        let dir =
            fs::canonicalize(&row.directory).unwrap_or_else(|_| PathBuf::from(&row.directory));
        let dir_str = dir.to_string_lossy().to_string();
        let wt_match = row
            .project_worktree
            .as_ref()
            .map(|w| {
                fs::canonicalize(w)
                    .unwrap_or_else(|_| PathBuf::from(w))
                    .to_string_lossy()
                    .as_ref()
                    == ws_str.as_str()
            })
            .unwrap_or(false);
        if dir_str == ws_str || wt_match || dir_str.starts_with(&(ws_str.clone() + "/")) {
            sessions.push(row);
        }
    }

    Ok(sessions)
}

pub fn count_session_messages(session_id: &str) -> usize {
    let Ok((db, real_id)) = resolve_session_db(session_id) else {
        return 0;
    };
    let Ok(conn) = open_readonly(&db) else {
        return 0;
    };
    if !has_table(&conn, "message") {
        return 0;
    }
    conn.query_row(
        "SELECT COUNT(*) FROM message WHERE session_id=?1",
        [&real_id],
        |row| row.get::<_, i64>(0),
    )
    .unwrap_or(0) as usize
}

pub fn load_session_messages(session_id: &str) -> Result<Vec<Message>> {
    let (db_path, real_id) = resolve_session_db(session_id)?;
    load_session_messages_from_db(&db_path, &real_id)
}

pub fn load_session_messages_from_db(db_path: &Path, session_id: &str) -> Result<Vec<Message>> {
    let real_id = session_id
        .strip_prefix("opencode:")
        .unwrap_or(session_id)
        .to_string();
    let conn = open_readonly(db_path)?;
    if !has_table(&conn, "message") || !has_table(&conn, "part") {
        return Ok(Vec::new());
    }
    let mut msg_stmt = conn
        .prepare(
            "SELECT id, time_created, data FROM message WHERE session_id=?1 ORDER BY time_created ASC, id ASC",
        )
        .map_err(|e| ChatyError::Storage(e.to_string()))?;
    let msg_rows = msg_stmt
        .query_map([&real_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)? / 1000,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(|e| ChatyError::Storage(e.to_string()))?;

    let mut out = Vec::new();
    let mut seq = 0i64;
    for row in msg_rows.flatten() {
        let (msg_id, created_at, data_raw) = row;
        let data: Value = serde_json::from_str(&data_raw).unwrap_or(Value::Null);
        let role = match data
            .get("role")
            .and_then(|v| v.as_str())
            .unwrap_or("assistant")
        {
            "user" => MessageRole::User,
            "assistant" => MessageRole::Assistant,
            "system" => MessageRole::System,
            "tool" => MessageRole::Tool,
            _ => MessageRole::Assistant,
        };
        let model = data
            .get("modelID")
            .and_then(|v| v.as_str())
            .or_else(|| {
                data.get("model")
                    .and_then(|m| m.get("modelID"))
                    .and_then(|v| v.as_str())
            })
            .map(|s| s.to_string());

        let mut part_stmt = conn
            .prepare("SELECT data FROM part WHERE message_id=?1 ORDER BY time_created ASC, id ASC")
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        let part_rows = part_stmt
            .query_map([&msg_id], |row| row.get::<_, String>(0))
            .map_err(|e| ChatyError::Storage(e.to_string()))?;
        let mut text_parts: Vec<String> = Vec::new();
        let mut tool_name: Option<String> = None;
        let mut tool_status: Option<String> = None;
        for p in part_rows.flatten() {
            let pv: Value = serde_json::from_str(&p).unwrap_or(Value::Null);
            let ptype = pv.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if pv.get("ignored").and_then(|v| v.as_bool()).unwrap_or(false) {
                continue;
            }
            match ptype {
                "text" => {
                    if let Some(t) = pv.get("text").and_then(|v| v.as_str())
                        && !t.trim().is_empty()
                    {
                        text_parts.push(t.to_string());
                    }
                }
                "tool" => {
                    let name = pv
                        .get("tool")
                        .and_then(|v| v.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let state = pv
                        .get("state")
                        .and_then(|s| s.get("status").and_then(|v| v.as_str()))
                        .or_else(|| pv.get("state").and_then(|v| v.as_str()))
                        .unwrap_or("unknown");
                    tool_name = Some(name.clone());
                    tool_status = Some(state.to_string());
                    let input = pv.get("input").cloned().unwrap_or(Value::Null);
                    let output = pv.get("output").cloned().unwrap_or(Value::Null);
                    let mut block = format!("[Tool:{name}] status={state}");
                    if !input.is_null() {
                        let short: String = redact_secrets(&input.to_string())
                            .chars()
                            .take(400)
                            .collect();
                        block.push_str(&format!("\ninput: {short}"));
                    }
                    if !output.is_null() {
                        let s = match &output {
                            Value::String(st) => st.clone(),
                            _ => output.to_string(),
                        };
                        let short: String = redact_secrets(&s).chars().take(800).collect();
                        block.push_str(&format!("\noutput: {short}"));
                    }
                    text_parts.push(block);
                }
                "reasoning" => {
                    if let Some(t) = pv.get("text").and_then(|v| v.as_str())
                        && !t.trim().is_empty()
                    {
                        let short: String = t.chars().take(400).collect();
                        text_parts.push(format!("[Reasoning] {short}"));
                    }
                }
                "step-start" | "step-finish" => {}
                _ => {
                    if let Some(t) = pv.get("text").and_then(|v| v.as_str())
                        && !t.trim().is_empty()
                    {
                        text_parts.push(t.to_string());
                    }
                }
            }
        }
        let content = text_parts.join("\n\n");
        if content.trim().is_empty() {
            continue;
        }
        seq += 1;
        out.push(Message {
            id: format!("opencode-msg:{msg_id}"),
            conversation_id: format!("opencode:{real_id}"),
            seq,
            role,
            content: content.clone(),
            raw_markdown: content,
            model,
            tool_name,
            tool_server: Some("OpenCode".to_string()),
            tool_status,
            mcp_app_uri: None,
            created_at,
        });
    }
    Ok(out)
}

fn resolve_session_db(session_id: &str) -> Result<(PathBuf, String)> {
    let real_id = session_id
        .strip_prefix("opencode:")
        .unwrap_or(session_id)
        .to_string();
    for db in candidate_db_paths() {
        if !db.exists() {
            continue;
        }
        let conn = match open_readonly(&db) {
            Ok(c) => c,
            Err(_) => continue,
        };
        if !has_table(&conn, "session") {
            continue;
        }
        let exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM session WHERE id=?1)",
                [&real_id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            > 0;
        if exists {
            return Ok((db, real_id));
        }
    }
    Err(ChatyError::Storage(format!(
        "OpenCode session not found: {real_id}"
    )))
}

fn redact_secrets(input: &str) -> String {
    let mut out = input.to_string();
    for pat in [
        "sk-ant-",
        "sk-proj-",
        "sk_live_",
        "ghp_",
        "github_pat_",
        "AKIA",
        "-----BEGIN",
    ] {
        if let Some(pos) = out.find(pat) {
            let tail = out[pos..].chars().take(32).collect::<String>();
            out = out.replace(&tail, "[REDACTED]");
        }
    }
    out
}

pub fn session_to_conversation(s: &OpenCodeSession, message_count: usize) -> Conversation {
    let mut meta = serde_json::json!({
        "source_kind": "opencode",
        "opencode_session_id": s.id,
        "opencode_project_id": s.project_id,
        "opencode_directory": s.directory,
        "opencode_project_worktree": s.project_worktree,
        "message_count": message_count,
        "read_only": true,
    });
    if meta
        .get("opencode_project_worktree")
        .is_some_and(|v| v.is_null())
        && let Some(obj) = meta.as_object_mut()
    {
        obj.remove("opencode_project_worktree");
    }
    Conversation {
        id: format!("opencode:{}", s.id),
        source: ConversationSource::Imported,
        title: if s.title.trim().is_empty() {
            format!("OpenCode {}", s.id.chars().take(10).collect::<String>())
        } else {
            s.title.clone()
        },
        title_manual: true,
        auto_named: false,
        model: s.model.clone(),
        provider: Some("opencode".to_string()),
        archived: false,
        bookmarked: false,
        continued_from_id: None,
        import_batch_id: None,
        created_at: s.created_at,
        updated_at: s.updated_at,
        metadata_json: Some(meta.to_string()),
    }
}
