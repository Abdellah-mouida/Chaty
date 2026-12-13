#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlashCommandAction {
    NewChat,
    Sessions,
    SwitchConversation,
    RenameConversation,
    DeleteConversation,
    ArchiveConversation,
    Settings,
    Models,
    Accounts,
    Quota,
    Workspace,
    Context,
    Compact,
    DcpOpen,
    DcpRun,
    Todo,
    Cancel,
    Help,
}

#[derive(Debug, Clone, Copy)]
pub struct SlashCommand {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub icon: &'static str,
    pub shortcut: &'static str,
    pub description: &'static str,
    pub action: SlashCommandAction,
}

pub const SLASH_COMMANDS: &[SlashCommand] = &[
    SlashCommand {
        name: "/new",
        aliases: &["/n"],
        icon: "✦",
        shortcut: "Ctrl+N",
        description: "Create a new conversation",
        action: SlashCommandAction::NewChat,
    },
    SlashCommand {
        name: "/sessions",
        aliases: &["/history", "/list"],
        icon: "☰",
        shortcut: "Ctrl+P",
        description: "Open and search conversation sessions",
        action: SlashCommandAction::Sessions,
    },
    SlashCommand {
        name: "/switch",
        aliases: &["/open"],
        icon: "⇄",
        shortcut: "Ctrl+B",
        description: "Switch active conversation in sidebar",
        action: SlashCommandAction::SwitchConversation,
    },
    SlashCommand {
        name: "/rename",
        aliases: &["/title"],
        icon: "✎",
        shortcut: "",
        description: "Rename the current conversation",
        action: SlashCommandAction::RenameConversation,
    },
    SlashCommand {
        name: "/delete",
        aliases: &["/rm"],
        icon: "⌫",
        shortcut: "",
        description: "Delete current conversation (with confirmation)",
        action: SlashCommandAction::DeleteConversation,
    },
    SlashCommand {
        name: "/archive",
        aliases: &[],
        icon: "▣",
        shortcut: "",
        description: "Archive the current conversation",
        action: SlashCommandAction::ArchiveConversation,
    },
    SlashCommand {
        name: "/settings",
        aliases: &["/config"],
        icon: "⚙",
        shortcut: "Ctrl+,",
        description: "Open Chaty Settings",
        action: SlashCommandAction::Settings,
    },
    SlashCommand {
        name: "/models",
        aliases: &["/model"],
        icon: "◈",
        shortcut: "Ctrl+M",
        description: "Open model selection",
        action: SlashCommandAction::Models,
    },
    SlashCommand {
        name: "/accounts",
        aliases: &["/account"],
        icon: "◎",
        shortcut: "",
        description: "Open multi-account management dashboard",
        action: SlashCommandAction::Accounts,
    },
    SlashCommand {
        name: "/quota",
        aliases: &["/limits"],
        icon: "◔",
        shortcut: "",
        description: "Show and refresh account quota usage",
        action: SlashCommandAction::Quota,
    },
    SlashCommand {
        name: "/workspace",
        aliases: &["/ws", "/perms"],
        icon: "⌂",
        shortcut: "",
        description: "Show workspace directory and permissions",
        action: SlashCommandAction::Workspace,
    },
    SlashCommand {
        name: "/context",
        aliases: &["/ctx"],
        icon: "▤",
        shortcut: "",
        description: "Display current context-window usage",
        action: SlashCommandAction::Context,
    },
    SlashCommand {
        name: "/compact",
        aliases: &[],
        icon: "⇵",
        shortcut: "",
        description: "Trigger supported Codex context compaction",
        action: SlashCommandAction::Compact,
    },
    SlashCommand {
        name: "/dcp run",
        aliases: &["/prune"],
        icon: "✂",
        shortcut: "",
        description: "Run Dynamic Context Pruning and compaction",
        action: SlashCommandAction::DcpRun,
    },
    SlashCommand {
        name: "/dcp",
        aliases: &[],
        icon: "✂",
        shortcut: "",
        description: "Open DCP context management settings",
        action: SlashCommandAction::DcpOpen,
    },
    SlashCommand {
        name: "/todo",
        aliases: &["/todos", "/tasks"],
        icon: "☑",
        shortcut: "",
        description: "Inspect the current session TODO list",
        action: SlashCommandAction::Todo,
    },
    SlashCommand {
        name: "/cancel",
        aliases: &["/stop"],
        icon: "■",
        shortcut: "Esc",
        description: "Cancel active agent turn or process",
        action: SlashCommandAction::Cancel,
    },
    SlashCommand {
        name: "/help",
        aliases: &["/?"],
        icon: "?",
        shortcut: "F1",
        description: "Show keyboard shortcuts and slash commands",
        action: SlashCommandAction::Help,
    },
];

pub enum SlashCommandLookup {
    NotSlash,
    Matched {
        cmd: &'static SlashCommand,
        arg: String,
    },
    Unknown(String),
}

pub fn is_slash_prefix(input: &str) -> bool {
    let trimmed = input.trim_start();
    trimmed.starts_with('/') && !trimmed.contains('\n')
}

pub fn filter_slash_commands(input: &str) -> Vec<&'static SlashCommand> {
    if !is_slash_prefix(input) {
        return Vec::new();
    }
    let q = input.trim().to_lowercase();
    if q == "/" {
        return SLASH_COMMANDS.iter().collect();
    }
    SLASH_COMMANDS
        .iter()
        .filter(|c| {
            c.name.starts_with(&q)
                || c.name.contains(&q)
                || c.aliases.iter().any(|a| a.starts_with(&q))
                || c.description
                    .to_lowercase()
                    .contains(q.trim_start_matches('/'))
        })
        .collect()
}

pub fn resolve_slash_command(input: &str) -> SlashCommandLookup {
    let trimmed = input.trim();
    if !trimmed.starts_with('/') {
        return SlashCommandLookup::NotSlash;
    }
    let lower = trimmed.to_lowercase();
    // Match multi-word commands like `/dcp run` before single-word `/dcp`.
    for cmd in SLASH_COMMANDS {
        if lower == cmd.name || lower.starts_with(&format!("{} ", cmd.name)) {
            let arg = trimmed[cmd.name.len()..].trim().to_string();
            return SlashCommandLookup::Matched { cmd, arg };
        }
        for alias in cmd.aliases {
            if lower == *alias || lower.starts_with(&format!("{alias} ")) {
                let arg = trimmed[alias.len()..].trim().to_string();
                return SlashCommandLookup::Matched { cmd, arg };
            }
        }
    }
    let first_tok = trimmed.split_whitespace().next().unwrap_or(trimmed);
    SlashCommandLookup::Unknown(first_tok.to_string())
}

pub fn matching_slash_commands(query: &str) -> Vec<&'static SlashCommand> {
    let normalized = if query.trim_start().starts_with('/') {
        query.trim().to_string()
    } else {
        format!("/{}", query.trim())
    };
    filter_slash_commands(&normalized)
}
