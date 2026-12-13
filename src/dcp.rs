use std::collections::HashSet;

use chrono::Utc;

use crate::config::{DcpConfig, DcpStrategy};
use crate::domain::{ContextUsageState, DcpCompressionRecord, Message, MessageRole};

#[derive(Debug, Clone)]
pub struct LocalPruneResult {
    pub messages: Vec<Message>,
    pub pruned_count: usize,
    pub chars_before: usize,
    pub chars_after: usize,
    pub est_tokens_saved: Option<i64>,
    pub strategy_used: DcpStrategy,
    pub should_call_server_compact: bool,
}

#[derive(Debug, Clone, Default)]
pub struct DcpEngine {
    pub history: Vec<DcpCompressionRecord>,
    pub total_tokens_saved_est: i64,
    pub total_events: usize,
}

impl DcpEngine {
    pub fn should_auto_trigger(&self, cfg: &DcpConfig, usage: &ContextUsageState) -> bool {
        if !cfg.enabled || !cfg.auto_compress || usage.used_tokens <= 0 {
            return false;
        }
        let cap_u64 = usage.max_context_tokens.and_then(|v| u64::try_from(v).ok());
        let (eff_max, _eff_min) = cfg.effective_thresholds(cap_u64);
        (usage.used_tokens as u64) >= eff_max
    }

    /// Runs safe local DCP pruning on message copies without touching user messages,
    /// system instructions, or the most recent `turn_protection` turns.
    ///
    /// Note on Codex App Server protocol: Codex owns its remote/process thread prompt buffer;
    /// local pruning cleans redundant/failed tool outputs in Chaty's local history & continuation
    /// context, while `thread/compact/start` handles authoritative server-side compaction.
    pub fn analyze_and_prune(
        &self,
        cfg: &DcpConfig,
        messages: &[Message],
        usage: &ContextUsageState,
    ) -> LocalPruneResult {
        let chars_before: usize = messages.iter().map(|m| m.content.chars().count()).sum();
        let protected_from_idx = compute_protected_start_index(messages, cfg.turn_protection);

        let mut out = messages.to_vec();
        let mut pruned_count = 0usize;

        let do_dedup = matches!(
            cfg.strategy,
            DcpStrategy::Balanced | DcpStrategy::DeduplicateTools
        );
        let do_purge_err = matches!(
            cfg.strategy,
            DcpStrategy::Balanced | DcpStrategy::PurgeErrors
        );

        let mut seen_tools: HashSet<(String, String, String)> = HashSet::new();

        // Walk newest-to-oldest for deduplication so the latest tool output of each signature is kept.
        for idx in (0..protected_from_idx).rev() {
            let msg = &mut out[idx];
            if msg.role != MessageRole::Tool {
                continue;
            }
            if is_already_pruned(&msg.content) {
                continue;
            }

            let is_error_tool = msg.tool_status.as_deref().is_some_and(|s| {
                s.eq_ignore_ascii_case("failed") || s.eq_ignore_ascii_case("error")
            }) || msg.content.contains("\nError:");

            if do_purge_err && is_error_tool && msg.content.chars().count() > 140 {
                let server = msg.tool_server.as_deref().unwrap_or("mcp");
                let tool = msg.tool_name.as_deref().unwrap_or("tool");
                let replacement = format!(
                    "[DCP purged stale tool error output from `{server}`.`{tool}` to save context]"
                );
                msg.content = replacement.clone();
                msg.raw_markdown = replacement;
                pruned_count += 1;
                continue;
            }

            if do_dedup {
                let sig = (
                    msg.tool_server.clone().unwrap_or_default(),
                    msg.tool_name.clone().unwrap_or_default(),
                    msg.content.chars().take(180).collect::<String>(),
                );
                if !seen_tools.insert(sig) && msg.content.chars().count() > 140 {
                    let server = msg.tool_server.as_deref().unwrap_or("mcp");
                    let tool = msg.tool_name.as_deref().unwrap_or("tool");
                    let replacement =
                        format!("[DCP pruned redundant duplicate output from `{server}`.`{tool}`]");
                    msg.content = replacement.clone();
                    msg.raw_markdown = replacement;
                    pruned_count += 1;
                }
            }
        }

        let chars_after: usize = out.iter().map(|m| m.content.chars().count()).sum();
        let saved_chars = chars_before.saturating_sub(chars_after);
        let est_tokens_saved = if saved_chars >= 4 {
            Some((saved_chars / 4) as i64)
        } else {
            None
        };

        let cap_u64 = usage.max_context_tokens.and_then(|v| u64::try_from(v).ok());
        let (_, eff_min) = cfg.effective_thresholds(cap_u64);
        let est_after_tokens = est_tokens_saved
            .map(|s| (usage.used_tokens - s).max(0))
            .unwrap_or(usage.used_tokens);
        let should_call_server_compact = matches!(
            cfg.strategy,
            DcpStrategy::CodexCompaction | DcpStrategy::Balanced
        ) && (est_after_tokens as u64 > eff_min
            || pruned_count == 0);

        LocalPruneResult {
            messages: out,
            pruned_count,
            chars_before,
            chars_after,
            est_tokens_saved,
            strategy_used: cfg.strategy,
            should_call_server_compact,
        }
    }

    pub fn record_event(
        &mut self,
        strategy: &str,
        context_before: i64,
        context_after: Option<i64>,
        pruned_messages: usize,
        server_compacted: bool,
        note: impl Into<String>,
    ) -> DcpCompressionRecord {
        let tokens_saved = context_after
            .map(|after| (context_before - after).max(0))
            .filter(|&s| s > 0);
        if let Some(saved) = tokens_saved {
            self.total_tokens_saved_est += saved;
        }
        self.total_events += 1;
        let rec = DcpCompressionRecord {
            timestamp: Utc::now().timestamp(),
            strategy: strategy.to_string(),
            context_before,
            context_after,
            tokens_saved,
            pruned_messages,
            server_compacted,
            note: note.into(),
        };
        self.history.push(rec.clone());
        if self.history.len() > 50 {
            let drain = self.history.len() - 50;
            self.history.drain(0..drain);
        }
        rec
    }
}

fn compute_protected_start_index(messages: &[Message], turn_protection: usize) -> usize {
    if turn_protection == 0 || messages.is_empty() {
        return messages.len();
    }
    let mut user_turns_seen = 0usize;
    for (idx, msg) in messages.iter().enumerate().rev() {
        if msg.role == MessageRole::User {
            user_turns_seen += 1;
            if user_turns_seen >= turn_protection {
                return idx;
            }
        }
    }
    0
}

fn is_already_pruned(content: &str) -> bool {
    content.starts_with("[DCP pruned") || content.starts_with("[DCP purged")
}
