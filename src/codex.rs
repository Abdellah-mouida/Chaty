use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, mpsc, oneshot};

use crate::domain::{
    AgentActivityState, ApprovalChoice, ApprovalKind, AuthStatus, Conversation, ConversationSource,
    Message, MessageRole, ModelInfo, PendingApproval, PlanStepRaw, RateLimitCategory,
    RateLimitInfo, RateLimitWindowInfo, TodoStatus, UsageLimitNotice,
};
use crate::errors::{ChatyError, Result};
use crate::security::redact_secrets;

#[derive(Debug, Clone)]
pub struct InitializeResult {
    pub codex_home: String,
    pub platform_family: String,
    pub platform_os: String,
    pub user_agent: String,
}

#[derive(Debug, Clone)]
pub enum LoginStartResult {
    Browser {
        login_id: String,
        auth_url: String,
    },
    DeviceCode {
        login_id: String,
        verification_url: String,
        user_code: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerRuntimeStatus {
    pub name: String,
    pub auth_status: String,
    pub runtime_status: Option<String>,
    pub http_url: Option<String>,
    pub http_origin: Option<String>,
    pub tools: Vec<McpToolEntry>,
    pub resources: Vec<McpResourceEntry>,
    pub resource_templates: Vec<String>,
    pub tools_error: Option<String>,
    pub server_capabilities: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolEntry {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpResourceEntry {
    pub name: String,
    pub uri: String,
    pub description: Option<String>,
    pub mime_type: Option<String>,
}

#[derive(Debug, Clone)]
pub enum CodexEvent {
    TurnStarted {
        thread_id: String,
        turn_id: String,
    },
    AgentMessageDelta {
        thread_id: String,
        turn_id: String,
        item_id: String,
        delta: String,
    },
    ReasoningDelta {
        thread_id: String,
        turn_id: String,
        item_id: String,
        delta: String,
    },
    ItemStarted {
        thread_id: String,
        turn_id: String,
        item: Value,
    },
    ItemCompleted {
        thread_id: String,
        turn_id: String,
        item: Value,
    },
    McpToolProgress {
        thread_id: String,
        turn_id: String,
        item_id: String,
        message: String,
    },
    TurnCompleted {
        thread_id: String,
        turn_id: String,
        status: String,
        error_message: Option<String>,
        error_code: Option<String>,
    },
    AccountUpdated {
        status: AuthStatus,
    },
    LoginCompleted {
        login_id: Option<String>,
        success: bool,
        error: Option<String>,
    },
    RateLimitsUpdated {
        rate_limits: RateLimitInfo,
    },
    McpStatusUpdated {
        server_name: String,
        status: String,
        failure_reason: Option<String>,
    },
    McpOAuthCompleted {
        name: String,
        success: bool,
        error: Option<String>,
    },
    ThreadNameUpdated {
        thread_id: String,
        title: Option<String>,
    },
    ThreadTokenUsageUpdated {
        thread_id: String,
        turn_id: String,
        last_total_tokens: i64,
        last_input_tokens: i64,
        last_output_tokens: i64,
        last_cached_input_tokens: i64,
        last_reasoning_tokens: i64,
        total_tokens: i64,
        model_context_window: Option<i64>,
    },
    ContextCompacted {
        thread_id: String,
        turn_id: String,
    },
    TurnPlanUpdated {
        thread_id: String,
        turn_id: String,
        explanation: Option<String>,
        steps: Vec<PlanStepRaw>,
    },
    CommandOutputDelta {
        thread_id: String,
        turn_id: String,
        item_id: String,
        delta: String,
    },
    FileChangeDelta {
        thread_id: String,
        turn_id: String,
        item_id: String,
    },
    ApprovalRequest(PendingApproval),
    Warning(String),
    Error {
        message: String,
        will_retry: bool,
        usage_limit: Option<UsageLimitNotice>,
    },
    Disconnected(String),
}

pub fn find_codex_executable() -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("codex");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for rel in [
            ".local/bin/codex",
            ".cargo/bin/codex",
            ".npm-global/bin/codex",
        ] {
            let p = home.join(rel);
            if p.is_file() {
                return Some(p);
            }
        }
        let nvm_dir = home.join(".nvm/versions/node");
        if let Ok(entries) = std::fs::read_dir(nvm_dir) {
            for entry in entries.flatten() {
                let p = entry.path().join("bin/codex");
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    for sys in ["/usr/local/bin/codex", "/usr/bin/codex"] {
        let p = PathBuf::from(sys);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

pub fn detect_codex_version(bin: &Path) -> Result<String> {
    let out = std::process::Command::new(bin)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            ChatyError::RuntimeUnavailable(format!("Failed running codex --version: {e}"))
        })?;
    if !out.status.success() {
        return Err(ChatyError::RuntimeUnavailable(
            "codex --version exited unsuccessfully".into(),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

type PendingMap =
    Arc<Mutex<HashMap<i64, oneshot::Sender<std::result::Result<Value, (i64, String)>>>>>;

#[derive(Debug)]
pub struct CodexClient {
    child: Mutex<Option<Child>>,
    child_pid: Option<u32>,
    writer_tx: mpsc::Sender<String>,
    next_id: AtomicI64,
    pending: PendingMap,
}

impl CodexClient {
    pub async fn spawn_official(
        codex_bin: &Path,
        extra_config_overrides: &[String],
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<CodexEvent>)> {
        Self::spawn_official_with_home(codex_bin, None, extra_config_overrides).await
    }

    pub async fn spawn_official_with_home(
        codex_bin: &Path,
        codex_home_override: Option<&Path>,
        extra_config_overrides: &[String],
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<CodexEvent>)> {
        let mut args = vec![
            "app-server".to_string(),
            "--listen".to_string(),
            "stdio://".to_string(),
        ];
        for ov in extra_config_overrides {
            args.push("-c".to_string());
            args.push(ov.clone());
        }
        Self::spawn_command_with_home(codex_bin, &args, codex_home_override).await
    }

    /// Spawns a stdio JSON-RPC server process (official codex or mock server in tests).
    pub async fn spawn_command(
        program: &Path,
        args: &[String],
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<CodexEvent>)> {
        Self::spawn_command_with_home(program, args, None).await
    }

    pub async fn spawn_command_with_home(
        program: &Path,
        args: &[String],
        codex_home_override: Option<&Path>,
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<CodexEvent>)> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        #[cfg(unix)]
        cmd.process_group(0);

        if let Some(home) = codex_home_override {
            cmd.env("CODEX_HOME", home);
        }

        // Enforce account-only billing model: never inherit OPENAI_API_KEY into the primary runtime.
        cmd.env_remove("OPENAI_API_KEY");

        let mut child = cmd.spawn().map_err(|e| {
            ChatyError::RuntimeUnavailable(format!("Failed to spawn {}: {e}", program.display()))
        })?;
        let child_pid = child.id();

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| ChatyError::RuntimeUnavailable("Missing child stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ChatyError::RuntimeUnavailable("Missing child stdout".into()))?;
        let stderr = child.stderr.take();

        let (writer_tx, mut writer_rx) = mpsc::channel::<String>(256);
        let (event_tx, event_rx) = mpsc::unbounded_channel::<CodexEvent>();
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));

        tokio::spawn(async move {
            let mut stdin = stdin;
            while let Some(line) = writer_rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                if stdin.write_all(b"\n").await.is_err() {
                    break;
                }
                if stdin.flush().await.is_err() {
                    break;
                }
            }
        });

        if let Some(stderr) = stderr {
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let safe = redact_secrets(&line);
                    tracing::debug!(target: "chaty::codex_stderr", "{safe}");
                }
            });
        }

        let pending_reader = Arc::clone(&pending);
        let event_tx_reader = event_tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let val: Value = match serde_json::from_str(trimmed) {
                    Ok(v) => v,
                    Err(e) => {
                        tracing::warn!(
                            "Malformed JSONL from App Server: {} ({e})",
                            redact_secrets(trimmed)
                        );
                        continue;
                    }
                };

                let has_method = val.get("method").and_then(|m| m.as_str()).is_some();
                let has_id = val.get("id").is_some();

                if !has_method && has_id {
                    if let Some(id_num) = val.get("id").and_then(|v| v.as_i64()) {
                        let tx = pending_reader.lock().await.remove(&id_num);
                        if let Some(tx) = tx {
                            if let Some(err) = val.get("error") {
                                let code = err.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
                                let msg = err
                                    .get("message")
                                    .and_then(|m| m.as_str())
                                    .unwrap_or("Unknown JSON-RPC error")
                                    .to_string();
                                let _ = tx.send(Err((code, msg)));
                            } else {
                                let res = val.get("result").cloned().unwrap_or(Value::Null);
                                let _ = tx.send(Ok(res));
                            }
                        }
                    }
                } else if has_method && has_id {
                    if let Some(req) = parse_server_request(&val) {
                        let _ = event_tx_reader.send(CodexEvent::ApprovalRequest(req));
                    }
                } else if has_method {
                    for ev in parse_server_notification(&val) {
                        let _ = event_tx_reader.send(ev);
                    }
                }
            }

            // Fail any inflight requests on disconnect
            let mut guard = pending_reader.lock().await;
            for (_, tx) in guard.drain() {
                let _ = tx.send(Err((-32000, "Codex App Server disconnected".into())));
            }
            let _ = event_tx_reader.send(CodexEvent::Disconnected(
                "Codex App Server process exited".into(),
            ));
        });

        let client = Arc::new(Self {
            child: Mutex::new(Some(child)),
            child_pid,
            writer_tx,
            next_id: AtomicI64::new(1),
            pending,
        });

        Ok((client, event_rx))
    }

    pub async fn request(&self, method: &str, params: Option<Value>) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let payload = match params {
            Some(p) => json!({ "id": id, "method": method, "params": p }),
            None => json!({ "id": id, "method": method }),
        };
        let encoded = serde_json::to_string(&payload)
            .map_err(|e| ChatyError::Protocol(format!("Failed encoding {method}: {e}")))?;

        if self.writer_tx.send(encoded).await.is_err() {
            self.pending.lock().await.remove(&id);
            return Err(ChatyError::ConnectionInterrupted(
                "Failed writing request to Codex App Server".into(),
            ));
        }

        let res = tokio::time::timeout(Duration::from_secs(45), rx)
            .await
            .map_err(|_| {
                ChatyError::ConnectionInterrupted(format!("Timed out waiting for {method}"))
            })?
            .map_err(|_| {
                ChatyError::ConnectionInterrupted(format!("Channel closed during {method}"))
            })?;

        match res {
            Ok(v) => Ok(v),
            Err((code, msg)) => Err(classify_rpc_error(code, &msg)),
        }
    }

    pub async fn notify(&self, method: &str, params: Option<Value>) -> Result<()> {
        let payload = match params {
            Some(p) => json!({ "method": method, "params": p }),
            None => json!({ "method": method }),
        };
        let encoded = serde_json::to_string(&payload).map_err(|e| {
            ChatyError::Protocol(format!("Failed encoding notification {method}: {e}"))
        })?;
        self.writer_tx.send(encoded).await.map_err(|_| {
            ChatyError::ConnectionInterrupted("Failed writing notification to App Server".into())
        })
    }

    pub async fn respond_json(&self, rpc_id: Value, result: Value) -> Result<()> {
        let payload = json!({ "id": rpc_id, "result": result });
        let encoded = serde_json::to_string(&payload)
            .map_err(|e| ChatyError::Protocol(format!("Failed encoding response: {e}")))?;
        self.writer_tx.send(encoded).await.map_err(|_| {
            ChatyError::ConnectionInterrupted("Failed writing approval response".into())
        })
    }

    pub async fn initialize(&self) -> Result<InitializeResult> {
        let params = json!({
            "clientInfo": {
                "name": "chaty",
                "title": "Chaty",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "capabilities": {
                "experimentalApi": true,
            }
        });
        let res = self.request("initialize", Some(params)).await?;
        self.notify("initialized", Some(json!({}))).await?;

        Ok(InitializeResult {
            codex_home: res
                .get("codexHome")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            platform_family: res
                .get("platformFamily")
                .and_then(|v| v.as_str())
                .unwrap_or("unix")
                .to_string(),
            platform_os: res
                .get("platformOs")
                .and_then(|v| v.as_str())
                .unwrap_or("linux")
                .to_string(),
            user_agent: res
                .get("userAgent")
                .and_then(|v| v.as_str())
                .unwrap_or("codex-app-server")
                .to_string(),
        })
    }

    pub async fn account_read(&self, refresh_token: bool) -> Result<AuthStatus> {
        let res = self
            .request(
                "account/read",
                Some(json!({ "refreshToken": refresh_token })),
            )
            .await?;
        Ok(parse_account_status(res.get("account")))
    }

    pub async fn account_login_chatgpt(&self) -> Result<LoginStartResult> {
        let res = self
            .request(
                "account/login/start",
                Some(json!({
                    "type": "chatgpt",
                    "appBrand": "chatgpt",
                    "useHostedLoginSuccessPage": true
                })),
            )
            .await?;
        let login_id = res
            .get("loginId")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ChatyError::Protocol("Missing loginId in login/start response".into()))?
            .to_string();
        let auth_url = res
            .get("authUrl")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ChatyError::Protocol("Missing authUrl in login/start response".into()))?
            .to_string();
        Ok(LoginStartResult::Browser { login_id, auth_url })
    }

    pub async fn account_login_device_code(&self) -> Result<LoginStartResult> {
        let res = self
            .request(
                "account/login/start",
                Some(json!({ "type": "chatgptDeviceCode" })),
            )
            .await?;
        let login_id = res
            .get("loginId")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ChatyError::Protocol("Missing loginId".into()))?
            .to_string();
        let verification_url = res
            .get("verificationUrl")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ChatyError::Protocol("Missing verificationUrl".into()))?
            .to_string();
        let user_code = res
            .get("userCode")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ChatyError::Protocol("Missing userCode".into()))?
            .to_string();
        Ok(LoginStartResult::DeviceCode {
            login_id,
            verification_url,
            user_code,
        })
    }

    pub async fn account_login_cancel(&self, login_id: &str) -> Result<()> {
        self.request("account/login/cancel", Some(json!({ "loginId": login_id })))
            .await?;
        Ok(())
    }

    pub async fn account_logout(&self) -> Result<()> {
        self.request("account/logout", None).await?;
        Ok(())
    }

    pub async fn rate_limits_read(&self) -> Result<Option<RateLimitInfo>> {
        let res = self.request("account/rateLimits/read", None).await?;
        Ok(parse_rate_limit_response(&res))
    }

    pub async fn model_list(&self) -> Result<Vec<ModelInfo>> {
        let mut cursor: Option<String> = None;
        let mut models = Vec::new();
        for _ in 0..20 {
            let mut params = serde_json::Map::new();
            params.insert("includeHidden".into(), Value::Bool(false));
            if let Some(c) = &cursor {
                params.insert("cursor".into(), Value::String(c.clone()));
            }
            let res = self
                .request("model/list", Some(Value::Object(params)))
                .await?;
            if let Some(arr) = res.get("data").and_then(|d| d.as_array()) {
                for item in arr {
                    let id = item
                        .get("id")
                        .or_else(|| item.get("model"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let model = item
                        .get("model")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&id)
                        .to_string();
                    if model.is_empty() {
                        continue;
                    }
                    let display_name = item
                        .get("displayName")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&model)
                        .to_string();
                    let description = item
                        .get("description")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let hidden = item
                        .get("hidden")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let is_default = item
                        .get("isDefault")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let default_reasoning_effort = item
                        .get("defaultReasoningEffort")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    let supported_reasoning_efforts = item
                        .get("supportedReasoningEfforts")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|o| {
                                    o.get("reasoningEffort")
                                        .or_else(|| o.get("effort"))
                                        .and_then(|s| s.as_str())
                                        .or_else(|| o.as_str())
                                        .map(|s| s.to_string())
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let input_modalities = item
                        .get("inputModalities")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                                .collect()
                        })
                        .unwrap_or_else(|| vec!["text".to_string()]);
                    let context_window = item
                        .get("contextWindow")
                        .or_else(|| item.get("maxContextTokens"))
                        .or_else(|| item.get("modelContextWindow"))
                        .and_then(|v| v.as_i64());

                    models.push(ModelInfo {
                        id,
                        model,
                        display_name,
                        description,
                        provider: "openai-chatgpt".to_string(),
                        hidden,
                        is_default,
                        default_reasoning_effort,
                        supported_reasoning_efforts,
                        input_modalities,
                        context_window,
                    });
                }
            }
            cursor = res
                .get("nextCursor")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            if cursor.is_none() {
                break;
            }
        }
        Ok(models)
    }

    pub async fn thread_start(
        &self,
        model: Option<&str>,
        cwd: &str,
        approval_policy: &str,
        sandbox: &str,
    ) -> Result<Conversation> {
        let mut params = serde_json::Map::new();
        if let Some(m) = model {
            params.insert("model".into(), Value::String(m.to_string()));
        }
        params.insert("cwd".into(), Value::String(cwd.to_string()));
        params.insert(
            "approvalPolicy".into(),
            Value::String(approval_policy.to_string()),
        );
        params.insert("sandbox".into(), Value::String(sandbox.to_string()));
        params.insert("serviceName".into(), Value::String("chaty".into()));
        params.insert("ephemeral".into(), Value::Bool(false));

        let res = self
            .request("thread/start", Some(Value::Object(params)))
            .await?;
        let thread = res
            .get("thread")
            .ok_or_else(|| ChatyError::Protocol("Missing thread in thread/start".into()))?;
        let mut conv = parse_thread_summary(thread)?;
        if conv.model.is_none() {
            conv.model = res
                .get("model")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
        }
        Ok(conv)
    }

    pub async fn thread_resume(
        &self,
        thread_id: &str,
        model: Option<&str>,
        approval_policy: &str,
        sandbox: &str,
    ) -> Result<(Conversation, Vec<Message>)> {
        let mut params = serde_json::Map::new();
        params.insert("threadId".into(), Value::String(thread_id.to_string()));
        if let Some(m) = model {
            params.insert("model".into(), Value::String(m.to_string()));
        }
        params.insert(
            "approvalPolicy".into(),
            Value::String(approval_policy.to_string()),
        );
        params.insert("sandbox".into(), Value::String(sandbox.to_string()));

        let res = self
            .request("thread/resume", Some(Value::Object(params)))
            .await?;
        let thread = res
            .get("thread")
            .ok_or_else(|| ChatyError::Protocol("Missing thread in thread/resume".into()))?;
        let conv = parse_thread_summary(thread)?;
        let msgs = parse_thread_messages(thread, &conv.id);
        Ok((conv, msgs))
    }

    pub async fn thread_list(
        &self,
        archived: bool,
        search_term: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Conversation>> {
        let mut params = serde_json::Map::new();
        params.insert("archived".into(), Value::Bool(archived));
        params.insert("limit".into(), json!(limit));
        if let Some(term) = search_term {
            params.insert("searchTerm".into(), Value::String(term.to_string()));
        }
        let res = self
            .request("thread/list", Some(Value::Object(params)))
            .await?;
        let mut out = Vec::new();
        if let Some(arr) = res.get("data").and_then(|d| d.as_array()) {
            for t in arr {
                if let Ok(conv) = parse_thread_summary(t) {
                    out.push(conv);
                }
            }
        }
        Ok(out)
    }

    pub async fn thread_read(
        &self,
        thread_id: &str,
        include_turns: bool,
    ) -> Result<(Conversation, Vec<Message>)> {
        let res = self
            .request(
                "thread/read",
                Some(json!({ "threadId": thread_id, "includeTurns": include_turns })),
            )
            .await?;
        let thread = res
            .get("thread")
            .ok_or_else(|| ChatyError::Protocol("Missing thread in thread/read".into()))?;
        let conv = parse_thread_summary(thread)?;
        let msgs = parse_thread_messages(thread, &conv.id);
        Ok((conv, msgs))
    }

    pub async fn thread_name_set(&self, thread_id: &str, name: &str) -> Result<()> {
        self.request(
            "thread/name/set",
            Some(json!({ "threadId": thread_id, "name": name })),
        )
        .await?;
        Ok(())
    }

    pub async fn thread_archive(&self, thread_id: &str) -> Result<()> {
        self.request("thread/archive", Some(json!({ "threadId": thread_id })))
            .await?;
        Ok(())
    }

    pub async fn thread_unarchive(&self, thread_id: &str) -> Result<()> {
        self.request("thread/unarchive", Some(json!({ "threadId": thread_id })))
            .await?;
        Ok(())
    }

    pub async fn thread_delete(&self, thread_id: &str) -> Result<()> {
        self.request("thread/delete", Some(json!({ "threadId": thread_id })))
            .await?;
        Ok(())
    }

    pub async fn thread_compact_start(&self, thread_id: &str) -> Result<()> {
        self.request(
            "thread/compact/start",
            Some(json!({ "threadId": thread_id })),
        )
        .await?;
        Ok(())
    }

    pub async fn thread_start_ephemeral(
        &self,
        model: Option<&str>,
        cwd: &str,
    ) -> Result<Conversation> {
        let mut params = serde_json::Map::new();
        if let Some(m) = model {
            params.insert("model".into(), Value::String(m.to_string()));
        }
        params.insert("cwd".into(), Value::String(cwd.to_string()));
        params.insert("approvalPolicy".into(), Value::String("never".into()));
        params.insert("sandbox".into(), Value::String("read-only".into()));
        params.insert("serviceName".into(), Value::String("chaty-namer".into()));
        params.insert("ephemeral".into(), Value::Bool(true));

        let res = self
            .request("thread/start", Some(Value::Object(params)))
            .await?;
        let thread = res
            .get("thread")
            .ok_or_else(|| ChatyError::Protocol("Missing thread in thread/start".into()))?;
        parse_thread_summary(thread)
    }

    pub async fn thread_inject_message(
        &self,
        thread_id: &str,
        role: &str,
        text: &str,
    ) -> Result<()> {
        let item = json!({
            "type": "message",
            "role": role,
            "content": [{ "type": "input_text", "text": text }]
        });
        self.request(
            "thread/inject_items",
            Some(json!({ "threadId": thread_id, "items": [item] })),
        )
        .await?;
        Ok(())
    }

    pub async fn turn_start(
        &self,
        thread_id: &str,
        text: &str,
        model: Option<&str>,
        approval_policy: Option<&str>,
    ) -> Result<String> {
        let mut params = serde_json::Map::new();
        params.insert("threadId".into(), Value::String(thread_id.to_string()));
        params.insert(
            "input".into(),
            json!([{ "type": "text", "text": text, "text_elements": [] }]),
        );
        if let Some(m) = model {
            params.insert("model".into(), Value::String(m.to_string()));
        }
        if let Some(p) = approval_policy {
            params.insert("approvalPolicy".into(), Value::String(p.to_string()));
        }
        let res = self
            .request("turn/start", Some(Value::Object(params)))
            .await?;
        let turn_id = res
            .get("turn")
            .and_then(|t| t.get("id"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        Ok(turn_id)
    }

    pub async fn turn_interrupt(&self, thread_id: &str, turn_id: &str) -> Result<()> {
        self.request(
            "turn/interrupt",
            Some(json!({ "threadId": thread_id, "turnId": turn_id })),
        )
        .await?;
        Ok(())
    }

    pub async fn respond_approval(
        &self,
        rpc_id: Value,
        kind: &ApprovalKind,
        choice: ApprovalChoice,
    ) -> Result<()> {
        let payload = match kind {
            ApprovalKind::CommandExecution { .. } | ApprovalKind::FileChange { .. } => {
                let decision = match choice {
                    ApprovalChoice::AcceptOnce => "accept",
                    ApprovalChoice::AcceptForSession => "acceptForSession",
                    ApprovalChoice::Decline => "decline",
                };
                json!({ "decision": decision })
            }
            ApprovalKind::Permissions { .. } => {
                let scope = match choice {
                    ApprovalChoice::AcceptForSession => "session",
                    _ => "turn",
                };
                let perms = match choice {
                    ApprovalChoice::Decline => json!({}),
                    _ => json!({ "network": { "enabled": true } }),
                };
                json!({ "permissions": perms, "scope": scope })
            }
            ApprovalKind::McpElicitation { .. } => {
                let action = match choice {
                    ApprovalChoice::AcceptOnce | ApprovalChoice::AcceptForSession => "accept",
                    ApprovalChoice::Decline => "decline",
                };
                json!({ "action": action, "content": Value::Null })
            }
            ApprovalKind::UserInput { .. } => {
                json!({ "answers": {} })
            }
        };
        self.respond_json(rpc_id, payload).await
    }

    pub async fn mcp_server_status_list(&self) -> Result<Vec<McpServerRuntimeStatus>> {
        let mut cursor: Option<String> = None;
        let mut out = Vec::new();
        for _ in 0..20 {
            let mut params = serde_json::Map::new();
            params.insert("detail".into(), Value::String("full".into()));
            if let Some(c) = &cursor {
                params.insert("cursor".into(), Value::String(c.clone()));
            }
            let res = self
                .request("mcpServerStatus/list", Some(Value::Object(params)))
                .await?;
            if let Some(arr) = res.get("data").and_then(|d| d.as_array()) {
                for item in arr {
                    out.push(parse_mcp_server_status(item));
                }
            }
            cursor = res
                .get("nextCursor")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            if cursor.is_none() {
                break;
            }
        }
        Ok(out)
    }

    pub async fn mcp_oauth_login(&self, server_name: &str) -> Result<(String, Option<String>)> {
        let res = self
            .request(
                "mcpServer/oauth/login",
                Some(json!({ "name": server_name })),
            )
            .await?;
        let auth_url = res
            .get("authorizationUrl")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ChatyError::Protocol("Missing authorizationUrl".into()))?
            .to_string();
        let login_id = res
            .get("loginId")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        Ok((auth_url, login_id))
    }

    pub async fn mcp_resource_read(&self, server: &str, uri: &str) -> Result<Vec<Value>> {
        let res = self
            .request(
                "mcpServer/resource/read",
                Some(json!({ "server": server, "uri": uri })),
            )
            .await?;
        Ok(res
            .get("contents")
            .and_then(|c| c.as_array())
            .cloned()
            .unwrap_or_default())
    }

    pub async fn mcp_tool_call(
        &self,
        server: &str,
        thread_id: &str,
        tool: &str,
        arguments: Option<Value>,
    ) -> Result<Value> {
        let mut params = serde_json::Map::new();
        params.insert("server".into(), Value::String(server.to_string()));
        params.insert("threadId".into(), Value::String(thread_id.to_string()));
        params.insert("tool".into(), Value::String(tool.to_string()));
        if let Some(args) = arguments {
            params.insert("arguments".into(), args);
        }
        self.request("mcpServer/tool/call", Some(Value::Object(params)))
            .await
    }

    pub async fn mcp_reload(&self) -> Result<()> {
        self.request("config/mcpServer/reload", None).await?;
        Ok(())
    }

    pub async fn config_read(&self) -> Result<Value> {
        self.request("config/read", Some(json!({ "includeLayers": false })))
            .await
    }

    pub async fn config_value_write(&self, key_path: &str, value: Value) -> Result<()> {
        self.request(
            "config/value/write",
            Some(json!({
                "keyPath": key_path,
                "mergeStrategy": "upsert",
                "value": value,
            })),
        )
        .await?;
        Ok(())
    }

    pub fn child_pid(&self) -> Option<u32> {
        self.child_pid
    }

    /// Sends SIGTERM then SIGKILL to the entire child process group on Unix so no shell
    /// or MCP child processes remain orphaned when cancelling or shutting down.
    pub async fn terminate_process_group(&self) {
        #[cfg(unix)]
        if let Some(pid) = self.child_pid {
            let pgid = format!("-{pid}");
            let _ = std::process::Command::new("kill")
                .args(["-TERM", &pgid])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            tokio::time::sleep(Duration::from_millis(120)).await;
            let _ = std::process::Command::new("kill")
                .args(["-KILL", &pgid])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let mut guard = self.child.lock().await;
        if let Some(mut child) = guard.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }

    pub async fn shutdown(&self) {
        self.terminate_process_group().await;
    }
}

fn classify_rpc_error(_code: i64, msg: &str) -> ChatyError {
    let lower = msg.to_lowercase();
    if lower.contains("usage limit") || lower.contains("rate limit") || lower.contains("quota") {
        ChatyError::UsageLimitReached(msg.to_string())
    } else if lower.contains("unauthorized") || lower.contains("auth") || lower.contains("login") {
        ChatyError::AuthExpired(msg.to_string())
    } else if lower.contains("model") && lower.contains("not found") {
        ChatyError::ModelUnavailable(msg.to_string())
    } else {
        ChatyError::Protocol(msg.to_string())
    }
}

fn parse_account_status(account: Option<&Value>) -> AuthStatus {
    let Some(acc) = account else {
        return AuthStatus::Unauthenticated;
    };
    if acc.is_null() {
        return AuthStatus::Unauthenticated;
    }
    match acc.get("type").and_then(|v| v.as_str()).unwrap_or("") {
        "chatgpt" => AuthStatus::Authenticated {
            email: acc
                .get("email")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            plan_type: acc
                .get("planType")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            workspace_name: acc
                .get("workspaceName")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
        },
        "apiKey" => AuthStatus::ApiKeyBlocked,
        _ => AuthStatus::Unauthenticated,
    }
}

/// Parses Codex App Server v2 `account/updated` notification payload:
/// `{ "authMode": "chatgpt" | "apikey" | ..., "planType": "plus" | ..., "reason": ... }`,
/// while also supporting legacy `{ "account": { ... } }` payloads.
pub fn parse_account_updated_notification(params: &Value) -> AuthStatus {
    if let Some(acc) = params.get("account").filter(|a| !a.is_null()) {
        return parse_account_status(Some(acc));
    }
    match params.get("authMode").and_then(|v| v.as_str()) {
        Some("chatgpt") => AuthStatus::Authenticated {
            email: None,
            plan_type: params
                .get("planType")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            workspace_name: None,
        },
        Some("apikey") => AuthStatus::ApiKeyBlocked,
        _ => AuthStatus::Unauthenticated,
    }
}

fn parse_rate_limit_window(v: &Value) -> RateLimitWindowInfo {
    RateLimitWindowInfo {
        used_percent: v.get("usedPercent").and_then(|x| x.as_f64()).unwrap_or(0.0),
        window_duration_mins: v.get("windowDurationMins").and_then(|x| x.as_i64()),
        resets_at: v.get("resetsAt").and_then(|x| x.as_i64()),
    }
}

pub fn parse_rate_limit_response(res: &Value) -> Option<RateLimitInfo> {
    let mut info = res.get("rateLimits").map(parse_rate_limit_snapshot)?;
    info.ordinary_usage_allowed = res.get("ordinaryUsageAllowed").and_then(|v| v.as_bool());
    info.last_refreshed_at = Some(chrono::Utc::now().timestamp());
    if let Some(map) = res.get("rateLimitsByLimitId").and_then(|v| v.as_object()) {
        let mut categories = Vec::new();
        for (id, val) in map {
            let snap = parse_rate_limit_snapshot(val);
            categories.push(RateLimitCategory {
                id: id.clone(),
                name: snap.limit_name.clone(),
                model_slug: snap.normal_model_slug.clone(),
                rate_limit_reached_type: snap.rate_limit_reached_type.clone(),
                primary: snap.primary.clone(),
                secondary: snap.secondary.clone(),
            });
        }
        categories.sort_by(|a, b| a.id.cmp(&b.id));
        info.categories = categories;
    }
    Some(info)
}

fn parse_rate_limit_snapshot(v: &Value) -> RateLimitInfo {
    let credits = v.get("credits").filter(|c| !c.is_null());
    let has_credits = credits
        .and_then(|c| c.get("hasCredits"))
        .and_then(|b| b.as_bool())
        .unwrap_or(false);
    let unlimited_credits = credits
        .and_then(|c| c.get("unlimited"))
        .and_then(|b| b.as_bool())
        .unwrap_or(false);
    let credits_balance = credits
        .and_then(|c| c.get("balance"))
        .and_then(|b| b.as_str())
        .map(|s| s.to_string());

    RateLimitInfo {
        limit_id: v
            .get("limitId")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string()),
        limit_name: v
            .get("limitName")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string()),
        plan_type: v
            .get("planType")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string()),
        normal_model_slug: v
            .get("normalModelSlug")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string()),
        rate_limit_reached_type: v
            .get("rateLimitReachedType")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string()),
        spend_control_reached: v.get("spendControlReached").and_then(|x| x.as_bool()),
        has_credits,
        unlimited_credits,
        credits_balance,
        primary: v
            .get("primary")
            .filter(|p| !p.is_null())
            .map(parse_rate_limit_window),
        secondary: v
            .get("secondary")
            .filter(|p| !p.is_null())
            .map(parse_rate_limit_window),
        ordinary_usage_allowed: None,
        last_refreshed_at: Some(chrono::Utc::now().timestamp()),
        categories: Vec::new(),
    }
}

fn parse_thread_summary(t: &Value) -> Result<Conversation> {
    let id = t
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ChatyError::Protocol("Thread missing id".into()))?
        .to_string();
    let title = t
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            t.get("preview")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or("New conversation")
        .lines()
        .next()
        .unwrap_or("New conversation")
        .chars()
        .take(80)
        .collect::<String>();

    let created_at = t
        .get("createdAt")
        .and_then(|v| v.as_i64())
        .unwrap_or_else(|| chrono::Utc::now().timestamp());
    let updated_at = t
        .get("updatedAt")
        .and_then(|v| v.as_i64())
        .unwrap_or(created_at);
    let model = t
        .get("model")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let provider = t
        .get("modelProvider")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    Ok(Conversation {
        id,
        source: ConversationSource::Native,
        title,
        title_manual: false,
        auto_named: false,
        model,
        provider,
        archived: false,
        bookmarked: false,
        continued_from_id: None,
        import_batch_id: None,
        created_at,
        updated_at,
        metadata_json: None,
    })
}

fn parse_thread_messages(thread: &Value, conv_id: &str) -> Vec<Message> {
    let mut out = Vec::new();
    let mut seq = 0i64;
    let Some(turns) = thread.get("turns").and_then(|t| t.as_array()) else {
        return out;
    };

    for turn in turns {
        let turn_ts = turn
            .get("startedAt")
            .and_then(|v| v.as_i64())
            .unwrap_or_else(|| chrono::Utc::now().timestamp());
        let Some(items) = turn.get("items").and_then(|i| i.as_array()) else {
            continue;
        };
        for item in items {
            if let Some(msg) = parse_thread_item_to_message(item, conv_id, seq, turn_ts) {
                out.push(msg);
                seq += 1;
            }
        }
    }
    out
}

pub fn parse_thread_item_to_message(
    item: &Value,
    conv_id: &str,
    seq: i64,
    ts: i64,
) -> Option<Message> {
    let kind = item.get("type").and_then(|v| v.as_str())?;
    let id = item
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("item")
        .to_string();

    match kind {
        "userMessage" => {
            let mut text_parts = Vec::new();
            if let Some(content) = item.get("content").and_then(|c| c.as_array()) {
                for part in content {
                    if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                        text_parts.push(t.to_string());
                    }
                }
            }
            let text = text_parts.join("\n");
            Some(Message {
                id,
                conversation_id: conv_id.to_string(),
                seq,
                role: MessageRole::User,
                content: text.clone(),
                raw_markdown: text,
                model: None,
                tool_name: None,
                tool_server: None,
                tool_status: None,
                mcp_app_uri: None,
                created_at: ts,
            })
        }
        "agentMessage" => {
            let text = item
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            Some(Message {
                id,
                conversation_id: conv_id.to_string(),
                seq,
                role: MessageRole::Assistant,
                content: text.clone(),
                raw_markdown: text,
                model: None,
                tool_name: None,
                tool_server: None,
                tool_status: None,
                mcp_app_uri: None,
                created_at: ts,
            })
        }
        "mcpToolCall" => {
            let server = item
                .get("server")
                .and_then(|v| v.as_str())
                .unwrap_or("mcp")
                .to_string();
            let tool = item
                .get("tool")
                .and_then(|v| v.as_str())
                .unwrap_or("tool")
                .to_string();
            let status = item
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("completed")
                .to_string();
            let mcp_app_uri = item
                .get("mcpAppResourceUri")
                .and_then(|v| v.as_str())
                .or_else(|| {
                    item.get("mcpAppUi")
                        .and_then(|u| u.get("resourceUri"))
                        .and_then(|v| v.as_str())
                })
                .map(|s| s.to_string());
            let mut summary = format!("MCP `{server}`.`{tool}` ({status})");
            if let Some(err) = item.get("error").filter(|e| !e.is_null()) {
                let err_msg = err
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("Tool call error");
                summary.push_str(&format!("\nError: {err_msg}"));
            } else if let Some(res) = item.get("result").filter(|r| !r.is_null())
                && let Some(arr) = res.get("content").and_then(|c| c.as_array())
            {
                for part in arr.iter().take(4) {
                    if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                        let preview: String = t.chars().take(600).collect();
                        summary.push_str(&format!("\n{preview}"));
                    }
                }
            }
            if let Some(uri) = &mcp_app_uri {
                summary.push_str(&format!("\nUI Resource: {uri}"));
            }
            Some(Message {
                id,
                conversation_id: conv_id.to_string(),
                seq,
                role: MessageRole::Tool,
                content: summary.clone(),
                raw_markdown: summary,
                model: None,
                tool_name: Some(tool),
                tool_server: Some(server),
                tool_status: Some(status),
                mcp_app_uri,
                created_at: ts,
            })
        }
        _ => None,
    }
}

fn parse_mcp_server_status(item: &Value) -> McpServerRuntimeStatus {
    let name = item
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let auth_status = item
        .get("authStatus")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let runtime_status = item
        .get("runtimeStatus")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let http_url = item
        .get("httpUrl")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let http_origin = item
        .get("httpOrigin")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let tools_error = item
        .get("toolsError")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let server_capabilities = item.get("serverCapabilities").cloned();

    let mut tools = Vec::new();
    if let Some(obj) = item.get("tools").and_then(|t| t.as_object()) {
        for (k, v) in obj {
            tools.push(McpToolEntry {
                name: v
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or(k)
                    .to_string(),
                description: v
                    .get("description")
                    .and_then(|d| d.as_str())
                    .map(|s| s.to_string()),
                input_schema: v.get("inputSchema").cloned(),
            });
        }
    }

    let mut resources = Vec::new();
    if let Some(arr) = item.get("resources").and_then(|r| r.as_array()) {
        for r in arr {
            resources.push(McpResourceEntry {
                name: r
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("resource")
                    .to_string(),
                uri: r
                    .get("uri")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                description: r
                    .get("description")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                mime_type: r
                    .get("mimeType")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
            });
        }
    }

    let resource_templates = item
        .get("resourceTemplates")
        .and_then(|r| r.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    t.get("uriTemplate")
                        .or_else(|| t.get("name"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                })
                .collect()
        })
        .unwrap_or_default();

    McpServerRuntimeStatus {
        name,
        auth_status,
        runtime_status,
        http_url,
        http_origin,
        tools,
        resources,
        resource_templates,
        tools_error,
        server_capabilities,
    }
}

fn parse_server_request(val: &Value) -> Option<PendingApproval> {
    let rpc_id = val.get("id")?.clone();
    let method = val.get("method")?.as_str()?;
    let params = val.get("params").cloned().unwrap_or(Value::Null);
    let thread_id = params
        .get("threadId")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let turn_id = params
        .get("turnId")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let item_id = params
        .get("itemId")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let kind = match method {
        "item/commandExecution/requestApproval" | "execCommandApproval" => {
            ApprovalKind::CommandExecution {
                command: params
                    .get("command")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                cwd: params
                    .get("cwd")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                reason: params
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
            }
        }
        "item/fileChange/requestApproval" | "applyPatchApproval" => ApprovalKind::FileChange {
            reason: params
                .get("reason")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            grant_root: params
                .get("grantRoot")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
        },
        "item/permissions/requestApproval" => ApprovalKind::Permissions {
            reason: params
                .get("reason")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            details: serde_json::to_string_pretty(
                params.get("permissions").unwrap_or(&Value::Null),
            )
            .unwrap_or_default(),
        },
        "mcpServer/elicitation/request" => ApprovalKind::McpElicitation {
            server_name: params
                .get("serverName")
                .and_then(|v| v.as_str())
                .unwrap_or("mcp")
                .to_string(),
            message: params
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("MCP server requested input or confirmation.")
                .to_string(),
            mode: params
                .get("mode")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
        },
        "item/tool/requestUserInput" => ApprovalKind::UserInput {
            questions_summary: params
                .get("questions")
                .map(|q| q.to_string())
                .unwrap_or_else(|| "Tool requested user input".into()),
        },
        _ => return None,
    };

    Some(PendingApproval {
        rpc_id,
        thread_id,
        turn_id,
        item_id,
        kind,
    })
}

fn parse_server_notification(val: &Value) -> Vec<CodexEvent> {
    let Some(method) = val.get("method").and_then(|v| v.as_str()) else {
        return Vec::new();
    };
    let params = val.get("params").unwrap_or(&Value::Null);

    match method {
        "turn/started" => {
            let thread_id = params
                .get("threadId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let turn_id = params
                .get("turn")
                .and_then(|t| t.get("id"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            vec![CodexEvent::TurnStarted { thread_id, turn_id }]
        }
        "item/agentMessage/delta" => vec![CodexEvent::AgentMessageDelta {
            thread_id: str_field(params, "threadId"),
            turn_id: str_field(params, "turnId"),
            item_id: str_field(params, "itemId"),
            delta: str_field(params, "delta"),
        }],
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
            vec![CodexEvent::ReasoningDelta {
                thread_id: str_field(params, "threadId"),
                turn_id: str_field(params, "turnId"),
                item_id: str_field(params, "itemId"),
                delta: str_field(params, "delta"),
            }]
        }
        "item/started" => {
            if let Some(item) = params.get("item").cloned() {
                vec![CodexEvent::ItemStarted {
                    thread_id: str_field(params, "threadId"),
                    turn_id: str_field(params, "turnId"),
                    item,
                }]
            } else {
                vec![]
            }
        }
        "item/completed" => {
            if let Some(item) = params.get("item").cloned() {
                let kind = item
                    .get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let thread_id = str_field(params, "threadId");
                let turn_id = str_field(params, "turnId");
                let mut out = vec![CodexEvent::ItemCompleted {
                    thread_id: thread_id.clone(),
                    turn_id: turn_id.clone(),
                    item,
                }];
                if kind == "contextCompaction" {
                    out.push(CodexEvent::ContextCompacted { thread_id, turn_id });
                }
                out
            } else {
                vec![]
            }
        }
        "item/mcpToolCall/progress" => vec![CodexEvent::McpToolProgress {
            thread_id: str_field(params, "threadId"),
            turn_id: str_field(params, "turnId"),
            item_id: str_field(params, "itemId"),
            message: str_field(params, "message"),
        }],
        "item/commandExecution/outputDelta" => vec![CodexEvent::CommandOutputDelta {
            thread_id: str_field(params, "threadId"),
            turn_id: str_field(params, "turnId"),
            item_id: str_field(params, "itemId"),
            delta: str_field(params, "delta"),
        }],
        "item/fileChange/outputDelta" => vec![CodexEvent::FileChangeDelta {
            thread_id: str_field(params, "threadId"),
            turn_id: str_field(params, "turnId"),
            item_id: str_field(params, "itemId"),
        }],
        "turn/plan/updated" => {
            let steps = params
                .get("plan")
                .and_then(|p| p.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|s| {
                            let step = s.get("step")?.as_str()?.trim().to_string();
                            if step.is_empty() {
                                return None;
                            }
                            let status = s
                                .get("status")
                                .and_then(|v| v.as_str())
                                .map(TodoStatus::parse_wire)
                                .unwrap_or(TodoStatus::Pending);
                            Some(PlanStepRaw { step, status })
                        })
                        .collect()
                })
                .unwrap_or_default();
            vec![CodexEvent::TurnPlanUpdated {
                thread_id: str_field(params, "threadId"),
                turn_id: str_field(params, "turnId"),
                explanation: params
                    .get("explanation")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                steps,
            }]
        }
        "turn/completed" => {
            let thread_id = str_field(params, "threadId");
            let turn = params.get("turn").unwrap_or(&Value::Null);
            let turn_id = str_field(turn, "id");
            let status = str_field(turn, "status");
            let error = turn.get("error").filter(|e| !e.is_null());
            let error_message = error
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .map(|s| s.to_string());
            let error_code = error.and_then(|e| e.get("codexErrorInfo")).and_then(|c| {
                c.as_str()
                    .map(|s| s.to_string())
                    .or_else(|| Some(c.to_string()))
            });
            vec![CodexEvent::TurnCompleted {
                thread_id,
                turn_id,
                status,
                error_message,
                error_code,
            }]
        }
        "account/updated" => vec![CodexEvent::AccountUpdated {
            status: parse_account_updated_notification(params),
        }],
        "account/login/completed" => vec![CodexEvent::LoginCompleted {
            login_id: params
                .get("loginId")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            success: params
                .get("success")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            error: params
                .get("error")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
        }],
        "account/rateLimits/updated" => {
            if let Some(rl) = params.get("rateLimits") {
                vec![CodexEvent::RateLimitsUpdated {
                    rate_limits: parse_rate_limit_snapshot(rl),
                }]
            } else {
                vec![]
            }
        }
        "mcpServer/startupStatus/updated" => vec![CodexEvent::McpStatusUpdated {
            server_name: str_field(params, "serverName"),
            status: str_field(params, "status"),
            failure_reason: params
                .get("failureReason")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
        }],
        "mcpServer/oauthLogin/completed" => vec![CodexEvent::McpOAuthCompleted {
            name: str_field(params, "name"),
            success: params
                .get("success")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            error: params
                .get("error")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
        }],
        "thread/name/updated" => vec![CodexEvent::ThreadNameUpdated {
            thread_id: str_field(params, "threadId"),
            title: params
                .get("threadName")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
        }],
        "thread/tokenUsage/updated" => {
            let tu = params.get("tokenUsage").unwrap_or(&Value::Null);
            let last = tu.get("last").unwrap_or(&Value::Null);
            let total = tu.get("total").unwrap_or(&Value::Null);
            vec![CodexEvent::ThreadTokenUsageUpdated {
                thread_id: str_field(params, "threadId"),
                turn_id: str_field(params, "turnId"),
                last_total_tokens: last
                    .get("totalTokens")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0),
                last_input_tokens: last
                    .get("inputTokens")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0),
                last_output_tokens: last
                    .get("outputTokens")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0),
                last_cached_input_tokens: last
                    .get("cachedInputTokens")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0),
                last_reasoning_tokens: last
                    .get("reasoningOutputTokens")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0),
                total_tokens: total
                    .get("totalTokens")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0),
                model_context_window: tu.get("modelContextWindow").and_then(|v| v.as_i64()),
            }]
        }
        "thread/compacted" => vec![CodexEvent::ContextCompacted {
            thread_id: str_field(params, "threadId"),
            turn_id: str_field(params, "turnId"),
        }],
        "warning" | "configWarning" => {
            let msg = params
                .get("message")
                .or_else(|| params.get("summary"))
                .and_then(|v| v.as_str())
                .unwrap_or("Runtime warning")
                .to_string();
            vec![CodexEvent::Warning(msg)]
        }
        "error" => {
            let will_retry = params
                .get("willRetry")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let err = params.get("error").unwrap_or(params);
            let message = err
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("Runtime error")
                .to_string();
            let code = err
                .get("codexErrorInfo")
                .and_then(|c| c.as_str())
                .unwrap_or("");
            let usage_limit = if matches!(
                code,
                "usageLimitExceeded" | "rateLimitExceeded" | "sessionBudgetExceeded"
            ) || message.to_lowercase().contains("usage limit")
            {
                Some(UsageLimitNotice {
                    model: String::new(),
                    message: message.clone(),
                    reset_at: None,
                    rate_limit_type: if code.is_empty() {
                        None
                    } else {
                        Some(code.to_string())
                    },
                })
            } else {
                None
            };
            vec![CodexEvent::Error {
                message,
                will_retry,
                usage_limit,
            }]
        }
        _ => vec![],
    }
}

pub fn classify_item_activity(item: &Value) -> AgentActivityState {
    let kind = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match kind {
        "reasoning" => AgentActivityState::Thinking,
        "plan" => AgentActivityState::Planning,
        "fileChange" => AgentActivityState::WritingFiles,
        "contextCompaction" => AgentActivityState::CompressingContext,
        "webSearch" => AgentActivityState::SearchingWorkspace,
        "commandExecution" => {
            let cmd = item
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_lowercase();
            if cmd.contains("cargo test")
                || cmd.contains("pytest")
                || cmd.contains("npm test")
                || cmd.contains("vitest")
                || cmd.contains("jest")
                || cmd.contains("go test")
            {
                AgentActivityState::RunningTests
            } else if cmd.starts_with("rg ")
                || cmd.starts_with("grep ")
                || cmd.starts_with("find ")
                || cmd.starts_with("fd ")
                || cmd.contains("ripgrep")
            {
                AgentActivityState::SearchingWorkspace
            } else if cmd.starts_with("cat ")
                || cmd.starts_with("head ")
                || cmd.starts_with("tail ")
                || cmd.starts_with("sed -n")
                || cmd.starts_with("ls ")
            {
                AgentActivityState::ReadingFiles
            } else {
                AgentActivityState::RunningCommand
            }
        }
        "mcpToolCall" | "dynamicToolCall" => AgentActivityState::RunningCommand,
        _ => AgentActivityState::Thinking,
    }
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}
