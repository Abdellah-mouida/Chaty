use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::errors::{ChatyError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionLevel {
    Deny,
    #[default]
    AskEveryTime,
    AllowForSession,
    AllowForWorkspace,
}

impl PermissionLevel {
    pub const ALL: &'static [Self] = &[
        Self::Deny,
        Self::AskEveryTime,
        Self::AllowForSession,
        Self::AllowForWorkspace,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Deny => "Deny",
            Self::AskEveryTime => "Ask Every Time",
            Self::AllowForSession => "Allow Session",
            Self::AllowForWorkspace => "Allow Workspace",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Deny => Self::AskEveryTime,
            Self::AskEveryTime => Self::AllowForSession,
            Self::AllowForSession => Self::AllowForWorkspace,
            Self::AllowForWorkspace => Self::Deny,
        }
    }

    pub fn next_persistent(self) -> Self {
        match self {
            Self::Deny => Self::AskEveryTime,
            Self::AskEveryTime => Self::AllowForWorkspace,
            Self::AllowForSession | Self::AllowForWorkspace => Self::Deny,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExecutionModePreference {
    #[default]
    Auto,
    Answer,
    Workspace,
    Command,
}

impl ExecutionModePreference {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (Intent-Aware)",
            Self::Answer => "Answer Only",
            Self::Workspace => "Workspace Agent",
            Self::Command => "Command Mode",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::Answer,
            Self::Answer => Self::Workspace,
            Self::Workspace => Self::Command,
            Self::Command => Self::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExecutionMode {
    Answer,
    Workspace,
    Command,
    Approval,
}

impl ExecutionMode {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Answer => "ANSWER",
            Self::Workspace => "WORKSPACE",
            Self::Command => "COMMAND",
            Self::Approval => "APPROVAL",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspacePermissions {
    pub read_files: PermissionLevel,
    pub create_files: PermissionLevel,
    pub write_files: PermissionLevel,
    pub modify_files: PermissionLevel,
    pub execute_commands: PermissionLevel,
    pub external_paths: PermissionLevel,
    pub mcp_tools: PermissionLevel,
    pub execution_mode: ExecutionModePreference,
}

impl Default for WorkspacePermissions {
    fn default() -> Self {
        Self {
            // Safe defaults: read inside workspace allowed; writes disabled; commands require approval; external denied.
            read_files: PermissionLevel::AllowForWorkspace,
            create_files: PermissionLevel::Deny,
            write_files: PermissionLevel::Deny,
            modify_files: PermissionLevel::Deny,
            execute_commands: PermissionLevel::AskEveryTime,
            external_paths: PermissionLevel::Deny,
            mcp_tools: PermissionLevel::AskEveryTime,
            execution_mode: ExecutionModePreference::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkspaceAction {
    ReadFile,
    CreateFile,
    WriteFile,
    ModifyFile,
    ExecuteCommand,
    ExternalPath,
    McpTool,
}

impl WorkspaceAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::ReadFile => "Read workspace files",
            Self::CreateFile => "Create files/directories",
            Self::WriteFile => "Write files",
            Self::ModifyFile => "Modify existing files",
            Self::ExecuteCommand => "Execute commands",
            Self::ExternalPath => "Access external paths",
            Self::McpTool => "Execute MCP tools",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthzDecision {
    Allow,
    RequireApproval { reason: String },
    Deny { reason: String },
}

#[derive(Debug, Clone)]
pub struct TurnIntent {
    pub mode: ExecutionMode,
    pub reason: &'static str,
    pub include_workspace_context: bool,
}

#[derive(Debug, Clone)]
pub struct WorkspaceManager {
    pub root: PathBuf,
    pub name: String,
    pub git_branch: Option<String>,
    pub session_grants: HashSet<WorkspaceAction>,
    protected_roots: Vec<PathBuf>,
}

impl WorkspaceManager {
    pub fn detect_startup() -> Self {
        let raw = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self::from_path(&raw)
    }

    pub fn from_path(path: &Path) -> Self {
        let root = fs::canonicalize(path).unwrap_or_else(|_| normalize_lexical(path));
        let name = root
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("workspace")
            .to_string();
        let git_branch = read_git_branch(&root);
        let protected_roots = default_protected_roots();
        Self {
            root,
            name,
            git_branch,
            session_grants: HashSet::new(),
            protected_roots,
        }
    }

    pub fn set_workspace(&mut self, path: &Path) -> Result<()> {
        if !path.exists() {
            return Err(ChatyError::Security(format!(
                "Workspace directory does not exist: {}",
                path.display()
            )));
        }
        if !path.is_dir() {
            return Err(ChatyError::Security(format!(
                "Workspace path is not a directory: {}",
                path.display()
            )));
        }
        let canonical = fs::canonicalize(path)
            .map_err(|e| ChatyError::Security(format!("Cannot resolve workspace: {e}")))?;
        self.root = canonical;
        self.name = self
            .root
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("workspace")
            .to_string();
        self.git_branch = read_git_branch(&self.root);
        self.session_grants.clear();
        Ok(())
    }

    pub fn with_protected_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.protected_roots = roots;
        self
    }

    pub fn grant_for_session(&mut self, action: WorkspaceAction) {
        self.session_grants.insert(action);
    }

    pub fn is_inside_workspace(&self, candidate: &Path) -> bool {
        let resolved = resolve_with_existing_ancestor(candidate, &self.root);
        resolved.starts_with(&self.root)
    }

    pub fn is_protected_config_path(&self, candidate: &Path) -> bool {
        let resolved = resolve_with_existing_ancestor(candidate, &self.root);
        self.protected_roots.iter().any(|r| {
            let r_norm = fs::canonicalize(r).unwrap_or_else(|_| normalize_lexical(r));
            resolved.starts_with(&r_norm)
        })
    }

    pub fn authorize(
        &self,
        perms: &WorkspacePermissions,
        action: WorkspaceAction,
        target_path: Option<&Path>,
        command: Option<&str>,
    ) -> AuthzDecision {
        // Prevent the agent from ever modifying Chaty's own configuration, permissions, or DB.
        if let Some(p) = target_path
            && matches!(
                action,
                WorkspaceAction::CreateFile
                    | WorkspaceAction::WriteFile
                    | WorkspaceAction::ModifyFile
                    | WorkspaceAction::ExecuteCommand
            )
            && self.is_protected_config_path(p)
        {
            return AuthzDecision::Deny {
                reason:
                    "Blocked attempt to modify protected Chaty configuration or data directory."
                        .into(),
            };
        }

        if let Some(cmd) = command {
            let lower = cmd.to_lowercase();
            if lower.contains(".config/chaty") || lower.contains(".local/share/chaty") {
                return AuthzDecision::Deny {
                    reason:
                        "Blocked command referencing protected Chaty configuration or database."
                            .into(),
                };
            }
        }

        // Check external path gate first when a target path leaves the active workspace.
        if let Some(p) = target_path
            && !self.is_inside_workspace(p)
        {
            let ext_level =
                self.effective_level(perms.external_paths, WorkspaceAction::ExternalPath);
            match ext_level {
                PermissionLevel::Deny => {
                    return AuthzDecision::Deny {
                        reason: format!(
                            "External path access denied outside workspace '{}': {}",
                            self.root.display(),
                            p.display()
                        ),
                    };
                }
                PermissionLevel::AskEveryTime => {
                    return AuthzDecision::RequireApproval {
                        reason: format!(
                            "Target '{}' is outside active workspace '{}'.",
                            p.display(),
                            self.root.display()
                        ),
                    };
                }
                PermissionLevel::AllowForSession | PermissionLevel::AllowForWorkspace => {}
            }
        }

        let configured = match action {
            WorkspaceAction::ReadFile => perms.read_files,
            WorkspaceAction::CreateFile => perms.create_files,
            WorkspaceAction::WriteFile => perms.write_files,
            WorkspaceAction::ModifyFile => perms.modify_files,
            WorkspaceAction::ExecuteCommand => perms.execute_commands,
            WorkspaceAction::ExternalPath => perms.external_paths,
            WorkspaceAction::McpTool => perms.mcp_tools,
        };

        match self.effective_level(configured, action) {
            PermissionLevel::Deny => AuthzDecision::Deny {
                reason: format!("{} is set to Deny in Agent Permissions.", action.label()),
            },
            PermissionLevel::AskEveryTime => AuthzDecision::RequireApproval {
                reason: format!("{} requires explicit user approval.", action.label()),
            },
            PermissionLevel::AllowForSession | PermissionLevel::AllowForWorkspace => {
                AuthzDecision::Allow
            }
        }
    }

    fn effective_level(
        &self,
        configured: PermissionLevel,
        action: WorkspaceAction,
    ) -> PermissionLevel {
        if configured == PermissionLevel::AskEveryTime && self.session_grants.contains(&action) {
            PermissionLevel::AllowForSession
        } else {
            configured
        }
    }

    /// Maps Chaty's workspace permission policy to Codex App Server `approvalPolicy` and `sandbox`.
    pub fn codex_runtime_policy(
        &self,
        perms: &WorkspacePermissions,
        mode: ExecutionMode,
    ) -> (&'static str, &'static str) {
        if mode == ExecutionMode::Answer {
            return ("untrusted", "read-only");
        }
        let any_write_enabled = !matches!(
            (perms.create_files, perms.write_files, perms.modify_files),
            (
                PermissionLevel::Deny,
                PermissionLevel::Deny,
                PermissionLevel::Deny
            )
        );
        let sandbox = if any_write_enabled {
            "workspace-write"
        } else {
            "read-only"
        };
        let approval_policy =
            if any_write_enabled || perms.execute_commands != PermissionLevel::Deny {
                "on-request"
            } else {
                "untrusted"
            };
        (approval_policy, sandbox)
    }

    pub fn build_workspace_system_note(&self, perms: &WorkspacePermissions) -> String {
        let branch = self
            .git_branch
            .as_deref()
            .map(|b| format!(" (git: {b})"))
            .unwrap_or_default();
        format!(
            "[Active Workspace]\nName: {}{}\nDirectory: {}\nPermissions: read={}, create={}, write={}, modify={}, commands={}, external_paths={}, mcp={}",
            self.name,
            branch,
            self.root.display(),
            perms.read_files.label(),
            perms.create_files.label(),
            perms.write_files.label(),
            perms.modify_files.label(),
            perms.execute_commands.label(),
            perms.external_paths.label(),
            perms.mcp_tools.label(),
        )
    }
}

pub fn classify_turn_intent(prompt: &str, perms: &WorkspacePermissions) -> TurnIntent {
    match perms.execution_mode {
        ExecutionModePreference::Answer => {
            return TurnIntent {
                mode: ExecutionMode::Answer,
                reason: "Execution mode locked to Answer Only",
                include_workspace_context: false,
            };
        }
        ExecutionModePreference::Workspace => {
            return TurnIntent {
                mode: ExecutionMode::Workspace,
                reason: "Execution mode set to Workspace Agent",
                include_workspace_context: true,
            };
        }
        ExecutionModePreference::Command => {
            return TurnIntent {
                mode: ExecutionMode::Command,
                reason: "Execution mode set to Command Mode",
                include_workspace_context: true,
            };
        }
        ExecutionModePreference::Auto => {}
    }

    let trimmed = prompt.trim();
    let lower = trimmed.to_lowercase();

    // Pure conversational question prefixes that rarely imply editing/executing unless workspace files are referenced.
    let pure_question = lower.starts_with("explain ")
        || lower.starts_with("what is ")
        || lower.starts_with("what are ")
        || lower.starts_with("why does ")
        || lower.starts_with("compare ")
        || lower.starts_with("difference between ")
        || lower.starts_with("how does ")
        || lower.starts_with("tell me about ")
        || lower.starts_with("define ");

    let mentions_workspace_artifacts = lower.contains("cargo ")
        || lower.contains("pytest")
        || lower.contains("npm ")
        || lower.contains("git ")
        || lower.contains(".rs")
        || lower.contains(".ts")
        || lower.contains(".py")
        || lower.contains(".toml")
        || lower.contains("this project")
        || lower.contains("this repo")
        || lower.contains("this codebase")
        || lower.contains("current directory")
        || lower.contains("workspace");

    let command_verbs = [
        "run tests",
        "run cargo",
        "execute ",
        "run command",
        "build the project",
        "check compilation",
        "run clippy",
    ];
    if command_verbs.iter().any(|k| lower.contains(k)) {
        return TurnIntent {
            mode: ExecutionMode::Command,
            reason: "Detected command/test execution request",
            include_workspace_context: true,
        };
    }

    let workspace_verbs = [
        "create a ",
        "create file",
        "fix the bug",
        "fix bug",
        "refactor ",
        "modify ",
        "edit ",
        "update ",
        "add a feature",
        "implement ",
        "inspect the ",
        "read the file",
        "search the codebase",
        "list files",
    ];
    if (!pure_question && workspace_verbs.iter().any(|k| lower.contains(k)))
        || mentions_workspace_artifacts
    {
        return TurnIntent {
            mode: ExecutionMode::Workspace,
            reason: "Detected project/workspace task",
            include_workspace_context: true,
        };
    }

    TurnIntent {
        mode: ExecutionMode::Answer,
        reason: "Conversational query",
        include_workspace_context: false,
    }
}

fn default_protected_roots() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        out.push(home.join(".config").join("chaty"));
        out.push(home.join(".local").join("share").join("chaty"));
    }
    out
}

fn read_git_branch(root: &Path) -> Option<String> {
    let head_path = root.join(".git").join("HEAD");
    let raw = fs::read_to_string(head_path).ok()?;
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("ref: refs/heads/") {
        Some(rest.to_string())
    } else if trimmed.len() >= 7 {
        Some(trimmed[..7].to_string())
    } else {
        None
    }
}

fn resolve_with_existing_ancestor(candidate: &Path, workspace_root: &Path) -> PathBuf {
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        workspace_root.join(candidate)
    };
    if let Ok(canon) = fs::canonicalize(&joined) {
        return canon;
    }
    let normalized = normalize_lexical(&joined);
    // Walk ancestors until one exists so symlink parents are still resolved.
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = normalized.as_path();
    while let Some(name) = cur.file_name() {
        if let Some(parent) = cur.parent() {
            if parent.exists() {
                let base = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
                let mut rebuilt = base;
                rebuilt.push(name);
                for s in suffix.iter().rev() {
                    rebuilt.push(s);
                }
                return normalize_lexical(&rebuilt);
            }
            suffix.push(name.to_os_string());
            cur = parent;
        } else {
            break;
        }
    }
    normalized
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
