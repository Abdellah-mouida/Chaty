use chrono::{DateTime, Local};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};

use crate::config::AmoledAccent;
use crate::domain::{
    ApprovalKind, AuthFlowState, ConnectionState, ConversationSource, MessageRole,
};
use crate::markdown::render_markdown;
use crate::mcp::McpConnectionLabel;
use crate::theme::{EffectiveColorDepth, Theme};
use crate::ui::logo::{compact_logo_spans, logo_lines};
use crate::ui::state::{
    IntegrationsTab, MainFocus, Modal, Screen, SettingsCategory, SettingsToggle, SidebarFilter,
    UiState,
};

pub fn render_app(
    frame: &mut Frame,
    state: &mut UiState,
    theme: &Theme,
    color_depth: EffectiveColorDepth,
) {
    state.layout.clear();
    let area = frame.area();
    frame.render_widget(
        Block::default().style(Style::default().bg(theme.background).fg(theme.text_primary)),
        area,
    );

    match state.screen {
        Screen::Welcome => render_welcome(frame, area, state, theme),
        Screen::Main => render_main(frame, area, state, theme, color_depth),
        Screen::Integrations => render_integrations(frame, area, state, theme),
        Screen::Settings => render_settings(frame, area, state, theme),
        Screen::Help => render_help(frame, area, state, theme),
    }

    if let Some(modal) = state.modal.clone() {
        render_modal(frame, area, state, &modal, theme);
    }
}

fn render_welcome(frame: &mut Frame, area: Rect, state: &mut UiState, theme: &Theme) {
    let box_w = area.width.clamp(38, 76);
    let box_h = area.height.clamp(18, 28);
    let popup = centered_rect(box_w, box_h, area);

    let border_color = if state.auth.is_in_progress() {
        theme.border_active
    } else {
        theme.border
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(theme.surface).fg(theme.text_primary));
    frame.render_widget(block, popup);

    let inner = popup.inner(ratatui::layout::Margin {
        horizontal: 3,
        vertical: 1,
    });
    if inner.height < 6 || inner.width < 16 {
        return;
    }

    let logo = logo_lines(theme, inner.width, 6);
    let logo_h = logo.len() as u16;

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(logo_h),
            Constraint::Length(3), // subtitle
            Constraint::Min(6),    // auth body / steps
            Constraint::Length(2), // action buttons
        ])
        .split(inner);

    frame.render_widget(Paragraph::new(logo).alignment(Alignment::Center), chunks[0]);

    let subtitle = vec![
        Line::from(Span::styled(
            "Native Terminal AI Conversation Client",
            Style::default()
                .fg(theme.text_secondary)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            "ChatGPT account-backed · No API key fallback · Official Codex App Server",
            Style::default().fg(theme.text_muted),
        )),
    ];
    frame.render_widget(
        Paragraph::new(subtitle).alignment(Alignment::Center),
        chunks[1],
    );

    let spinner = state.anim.arc();
    let mut body_lines: Vec<Line<'static>> = Vec::new();
    let mut action_spans: Vec<Span<'static>> = Vec::new();

    match &state.auth {
        AuthFlowState::RefreshingSession => {
            body_lines.push(Line::default());
            body_lines.push(Line::from(vec![
                Span::styled(
                    format!("  {spinner} "),
                    Style::default()
                        .fg(theme.primary)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "Checking Codex App Server and ChatGPT account state...",
                    Style::default().fg(theme.text_primary),
                ),
            ]));
        }
        AuthFlowState::StartingLogin => {
            body_lines.push(Line::from(Span::styled(
                "  Connecting to ChatGPT",
                Style::default()
                    .fg(theme.primary)
                    .add_modifier(Modifier::BOLD),
            )));
            body_lines.push(Line::default());
            body_lines.push(Line::from(vec![
                Span::styled(
                    format!("  {spinner} "),
                    Style::default()
                        .fg(theme.primary)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "Initializing secure authentication...",
                    Style::default().fg(theme.text_primary),
                ),
            ]));
            body_lines.push(Line::from(Span::styled(
                "      Your browser will open shortly.",
                Style::default().fg(theme.text_secondary),
            )));

            let cancel_text = " [Esc] Cancel ";
            action_spans.push(Span::styled(
                cancel_text,
                Style::default()
                    .bg(theme.surface_elevated)
                    .fg(theme.text_secondary),
            ));
            state.layout.welcome_cancel_btn = Some(Rect {
                x: chunks[3].x,
                y: chunks[3].y,
                width: cancel_text.len() as u16,
                height: 1,
            });
        }
        AuthFlowState::WaitingForBrowser {
            browser_opened,
            browser_open_error,
            ..
        } => {
            body_lines.push(Line::from(Span::styled(
                "  CHATY / AUTHENTICATION",
                Style::default()
                    .fg(theme.text_muted)
                    .add_modifier(Modifier::BOLD),
            )));
            body_lines.push(Line::default());
            body_lines.push(Line::from(vec![
                Span::styled(
                    "  [✓] ",
                    Style::default()
                        .fg(theme.success)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "Authentication initialized",
                    Style::default().fg(theme.text_primary),
                ),
            ]));
            if *browser_opened {
                body_lines.push(Line::from(vec![
                    Span::styled(
                        "  [✓] ",
                        Style::default()
                            .fg(theme.success)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "Browser authorization opened",
                        Style::default().fg(theme.text_primary),
                    ),
                ]));
            } else {
                let err_msg = browser_open_error
                    .as_deref()
                    .unwrap_or("Automatic browser launch unavailable");
                body_lines.push(Line::from(vec![
                    Span::styled(
                        "  [!] ",
                        Style::default()
                            .fg(theme.warning)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("Browser not opened ({err_msg}) — press [c] to copy URL"),
                        Style::default().fg(theme.warning),
                    ),
                ]));
            }
            body_lines.push(Line::from(vec![
                Span::styled(
                    format!("  [{spinner}] "),
                    Style::default()
                        .fg(theme.primary)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "Waiting for browser authorization...",
                    Style::default()
                        .fg(theme.primary_hover)
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
            body_lines.push(Line::default());
            body_lines.push(Line::from(Span::styled(
                "  Complete sign-in in your browser. Chaty detects completion automatically.",
                Style::default().fg(theme.text_secondary),
            )));

            let copy_lbl = " [c] Copy Auth URL ";
            let cancel_lbl = " [Esc] Cancel ";
            state.layout.welcome_copy_url_btn = Some(Rect {
                x: chunks[3].x,
                y: chunks[3].y,
                width: copy_lbl.len() as u16,
                height: 1,
            });
            state.layout.welcome_cancel_btn = Some(Rect {
                x: chunks[3].x + copy_lbl.len() as u16 + 2,
                y: chunks[3].y,
                width: cancel_lbl.len() as u16,
                height: 1,
            });
            action_spans.push(Span::styled(
                copy_lbl,
                Style::default()
                    .bg(theme.accent_muted)
                    .fg(theme.primary_hover)
                    .add_modifier(Modifier::BOLD),
            ));
            action_spans.push(Span::raw("  "));
            action_spans.push(Span::styled(
                cancel_lbl,
                Style::default()
                    .bg(theme.surface_elevated)
                    .fg(theme.text_secondary),
            ));
        }
        AuthFlowState::WaitingForDeviceCode {
            verification_url,
            user_code,
            ..
        } => {
            body_lines.push(Line::from(Span::styled(
                "  CHATY / DEVICE CODE AUTHENTICATION",
                Style::default()
                    .fg(theme.text_muted)
                    .add_modifier(Modifier::BOLD),
            )));
            body_lines.push(Line::default());
            body_lines.push(Line::from(vec![
                Span::styled(
                    "  [✓] ",
                    Style::default()
                        .fg(theme.success)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("Open: {verification_url}"),
                    Style::default().fg(theme.text_primary),
                ),
            ]));
            body_lines.push(Line::from(vec![
                Span::styled(
                    "  [●] ",
                    Style::default()
                        .fg(theme.primary)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("One-time code: ", Style::default().fg(theme.text_secondary)),
                Span::styled(
                    user_code.clone(),
                    Style::default()
                        .fg(theme.success)
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
            body_lines.push(Line::from(vec![
                Span::styled(
                    format!("  [{spinner}] "),
                    Style::default()
                        .fg(theme.primary)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "Waiting for device authorization...",
                    Style::default().fg(theme.text_secondary),
                ),
            ]));

            let copy_lbl = " [c] Copy URL ";
            let cancel_lbl = " [Esc] Cancel ";
            state.layout.welcome_copy_url_btn = Some(Rect {
                x: chunks[3].x,
                y: chunks[3].y,
                width: copy_lbl.len() as u16,
                height: 1,
            });
            state.layout.welcome_cancel_btn = Some(Rect {
                x: chunks[3].x + copy_lbl.len() as u16 + 2,
                y: chunks[3].y,
                width: cancel_lbl.len() as u16,
                height: 1,
            });
            action_spans.push(Span::styled(
                copy_lbl,
                Style::default()
                    .bg(theme.accent_muted)
                    .fg(theme.primary_hover),
            ));
            action_spans.push(Span::raw("  "));
            action_spans.push(Span::styled(
                cancel_lbl,
                Style::default()
                    .bg(theme.surface_elevated)
                    .fg(theme.text_secondary),
            ));
        }
        AuthFlowState::VerifyingAuthentication => {
            body_lines.push(Line::from(vec![
                Span::styled(
                    "  [✓] ",
                    Style::default()
                        .fg(theme.success)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "Browser authorization completed",
                    Style::default().fg(theme.text_primary),
                ),
            ]));
            body_lines.push(Line::from(vec![
                Span::styled(
                    format!("  [{spinner}] "),
                    Style::default()
                        .fg(theme.primary)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "Verifying account state...",
                    Style::default().fg(theme.primary_hover),
                ),
            ]));
        }
        AuthFlowState::Authenticated { .. } => {
            body_lines.push(Line::from(vec![
                Span::styled(
                    "  [✓] ",
                    Style::default()
                        .fg(theme.success)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "Browser authorization completed",
                    Style::default().fg(theme.text_primary),
                ),
            ]));
            body_lines.push(Line::from(vec![
                Span::styled(
                    "  [✓] ",
                    Style::default()
                        .fg(theme.success)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("Account verified", Style::default().fg(theme.text_primary)),
            ]));
            body_lines.push(Line::from(vec![
                Span::styled(
                    "  [✓] ",
                    Style::default()
                        .fg(theme.success)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "Session ready — Welcome to Chaty",
                    Style::default().fg(theme.success),
                ),
            ]));
            body_lines.push(Line::from(vec![
                Span::styled(
                    format!("  [{spinner}] "),
                    Style::default().fg(theme.primary),
                ),
                Span::styled(
                    "Loading your available models...",
                    Style::default().fg(theme.text_secondary),
                ),
            ]));
        }
        AuthFlowState::Unauthenticated
        | AuthFlowState::ApiKeyBlocked
        | AuthFlowState::RuntimeUnavailable(_)
        | AuthFlowState::AuthenticationExpired(_)
        | AuthFlowState::AuthenticationError(_) => {
            match &state.auth {
                AuthFlowState::ApiKeyBlocked => {
                    body_lines.push(Line::from(Span::styled(
                        "  [!] API-key auth detected in Codex. Sign in with your ChatGPT account (no extra API charges).",
                        Style::default().fg(theme.warning),
                    )));
                    body_lines.push(Line::default());
                }
                AuthFlowState::RuntimeUnavailable(msg) => {
                    body_lines.push(Line::from(Span::styled(
                        format!("  [✕] Runtime unavailable: {msg}"),
                        Style::default().fg(theme.error),
                    )));
                    body_lines.push(Line::default());
                }
                AuthFlowState::AuthenticationExpired(msg)
                | AuthFlowState::AuthenticationError(msg) => {
                    body_lines.push(Line::from(Span::styled(
                        format!("  [✕] {msg}"),
                        Style::default().fg(theme.error),
                    )));
                    body_lines.push(Line::default());
                }
                AuthFlowState::Unauthenticated => {}
                _ => {}
            }

            if let Some(st) = &state.welcome_status {
                body_lines.push(Line::from(Span::styled(
                    format!("  {st}"),
                    Style::default().fg(theme.info),
                )));
                body_lines.push(Line::default());
            }

            body_lines.push(Line::from(Span::styled(
                "  Sign in with your ChatGPT account to enter Chaty:",
                Style::default().fg(theme.text_secondary),
            )));
            body_lines.push(Line::default());

            let b1 = " [Enter / 1] Sign in with ChatGPT (Browser) ";
            let b2 = " [2] Device Code (SSH / Headless) ";
            let b3 = " [Ctrl+Q] Quit ";

            let row_y = chunks[2].y + body_lines.len() as u16;
            if row_y < chunks[2].y + chunks[2].height {
                state.layout.welcome_browser_btn = Some(Rect {
                    x: chunks[2].x + 2,
                    y: row_y,
                    width: (b1.len() as u16).min(chunks[2].width.saturating_sub(2)),
                    height: 1,
                });
            }
            body_lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    b1,
                    Style::default()
                        .bg(theme.accent_muted)
                        .fg(theme.primary_hover)
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
            body_lines.push(Line::default());

            let row_y2 = chunks[2].y + body_lines.len() as u16;
            if row_y2 < chunks[2].y + chunks[2].height {
                state.layout.welcome_device_btn = Some(Rect {
                    x: chunks[2].x + 2,
                    y: row_y2,
                    width: (b2.len() as u16).min(chunks[2].width.saturating_sub(2)),
                    height: 1,
                });
            }
            body_lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    b2,
                    Style::default()
                        .bg(theme.surface_elevated)
                        .fg(theme.text_primary),
                ),
            ]));

            action_spans.push(Span::styled(b3, Style::default().fg(theme.text_muted)));
        }
    }

    frame.render_widget(
        Paragraph::new(body_lines).wrap(Wrap { trim: false }),
        chunks[2],
    );
    if !action_spans.is_empty() {
        frame.render_widget(Paragraph::new(Line::from(action_spans)), chunks[3]);
    } else if let Some(toast) = &state.toast {
        let color = if toast.is_error {
            theme.error
        } else {
            theme.success
        };
        frame.render_widget(
            Paragraph::new(Span::styled(
                toast.message.clone(),
                Style::default().fg(color),
            )),
            chunks[3],
        );
    }
}

fn render_main(
    frame: &mut Frame,
    area: Rect,
    state: &mut UiState,
    theme: &Theme,
    color_depth: EffectiveColorDepth,
) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2), // top bar + subtle divider
            Constraint::Min(8),    // body
            Constraint::Length(1), // footer
        ])
        .split(area);

    render_top_bar(frame, chunks[0], state, theme);

    let show_sidebar = state.sidebar_visible && chunks[1].width >= 82;
    let body_chunks = if show_sidebar {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(27), Constraint::Min(40)])
            .split(chunks[1])
    } else {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(40)])
            .split(chunks[1])
    };

    let chat_area = if show_sidebar {
        render_sidebar(frame, body_chunks[0], state, theme);
        body_chunks[1]
    } else {
        body_chunks[0]
    };

    let composer_lines = state.composer.lines.len().clamp(1, 5) as u16 + 2;
    let right_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(5), Constraint::Length(composer_lines)])
        .split(chat_area);

    render_chat_pane(frame, right_chunks[0], state, theme, color_depth);
    render_composer(frame, right_chunks[1], state, theme);
    render_footer(frame, chunks[2], state, theme);
}

fn render_top_bar(frame: &mut Frame, area: Rect, state: &mut UiState, theme: &Theme) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1)])
        .split(area);

    let mut left_spans = vec![Span::raw("  ")];
    left_spans.extend(compact_logo_spans(theme));

    if let Some(conv) = &state.active_conversation {
        if conv.source == ConversationSource::Imported {
            left_spans.push(Span::styled(
                "  [IMPORTED · READ-ONLY]",
                Style::default().fg(theme.warning),
            ));
        } else if conv.continued_from_id.is_some() {
            left_spans.push(Span::styled(
                "  [CONTINUED CONTEXT]",
                Style::default().fg(theme.info),
            ));
        }
    }

    let model_text = if state.anim.ops.loading_models {
        format!("{} Loading models...", state.anim.braille())
    } else if state.model_load_error.is_some() && state.models.is_empty() {
        "⚠ Models unavailable".to_string()
    } else {
        state.effective_model_display()
    };

    let auth_badge = state.auth.status_badge();
    let auth_who = state.auth.account_label();
    let auth_color = match &state.auth {
        AuthFlowState::Authenticated { .. } => theme.success,
        AuthFlowState::ApiKeyBlocked => theme.warning,
        _ if state.auth.is_in_progress() => theme.primary,
        _ => theme.error,
    };

    let (conn_label, conn_color) = if let Some(op_lbl) = state.anim.ops.active_label() {
        (
            format!("{} {}", state.anim.arc(), op_lbl.to_uppercase()),
            theme.primary,
        )
    } else {
        match &state.connection {
            ConnectionState::Connected { .. } => ("● ONLINE".to_string(), theme.success),
            ConnectionState::Starting => (format!("{} STARTING", state.anim.arc()), theme.warning),
            ConnectionState::Disconnected | ConnectionState::Error(_) => {
                ("✕ OFFLINE".to_string(), theme.error)
            }
        }
    };

    let model_chip = format!(" {model_text} ");
    let account_chip = format!(" {auth_badge}: {auth_who} ");
    let conn_chip = format!(" {conn_label} ");

    let left_len: usize = left_spans.iter().map(|s| s.content.chars().count()).sum();
    let right_len =
        model_chip.chars().count() + account_chip.chars().count() + conn_chip.chars().count() + 4;
    let pad = (rows[0].width as usize).saturating_sub(left_len + right_len);

    let model_x = rows[0].x + (left_len + pad) as u16;
    let conn_x = model_x + model_chip.chars().count() as u16 + 1;
    let acc_x = conn_x + conn_chip.chars().count() as u16 + 1;

    if rows[0].width > right_len as u16 {
        state.layout.top_bar_model = Some(Rect {
            x: model_x,
            y: rows[0].y,
            width: model_chip.chars().count() as u16,
            height: 1,
        });
        state.layout.top_bar_account = Some(Rect {
            x: acc_x,
            y: rows[0].y,
            width: account_chip.chars().count() as u16,
            height: 1,
        });
    }

    let mut spans = left_spans;
    spans.push(Span::raw(" ".repeat(pad)));
    spans.push(Span::styled(
        model_chip,
        Style::default().bg(theme.surface_elevated).fg(
            if state.model_load_error.is_some() && state.models.is_empty() {
                theme.warning
            } else {
                theme.text_primary
            },
        ),
    ));
    spans.push(Span::raw(" "));
    spans.push(Span::styled(
        conn_chip,
        Style::default().fg(conn_color).add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::raw(" "));
    spans.push(Span::styled(
        account_chip,
        Style::default().fg(auth_color).add_modifier(Modifier::BOLD),
    ));

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.surface)),
        rows[0],
    );
    frame.render_widget(
        Paragraph::new("─".repeat(rows[1].width as usize)).style(
            Style::default()
                .fg(theme.border_subtle)
                .bg(theme.background),
        ),
        rows[1],
    );
}

fn render_sidebar(frame: &mut Frame, area: Rect, state: &mut UiState, theme: &Theme) {
    let border_color = if state.focus == MainFocus::Sidebar {
        theme.border_active
    } else {
        theme.border_subtle
    };

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(area);

    let panel = cols[0];
    state.layout.sidebar_area = Some(panel);

    frame.render_widget(
        Block::default().style(Style::default().bg(theme.surface)),
        panel,
    );
    frame.render_widget(
        Paragraph::new("│\n".repeat(cols[1].height as usize))
            .style(Style::default().fg(border_color).bg(theme.background)),
        cols[1],
    );

    let inner = panel.inner(ratatui::layout::Margin {
        horizontal: 1,
        vertical: 1,
    });
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2), // New chat
            Constraint::Length(2), // Filter tabs
            Constraint::Min(4),    // List
            Constraint::Length(2), // Bottom links
        ])
        .split(inner);

    state.layout.sidebar_new_chat_btn = Some(Rect {
        x: sections[0].x,
        y: sections[0].y,
        width: sections[0].width,
        height: 1,
    });
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                "+ ",
                Style::default()
                    .fg(theme.primary)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "New chat",
                Style::default()
                    .fg(theme.text_primary)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("   Ctrl+N", Style::default().fg(theme.text_muted)),
        ]))
        .style(Style::default().bg(theme.surface_elevated)),
        Rect {
            x: sections[0].x,
            y: sections[0].y,
            width: sections[0].width,
            height: 1,
        },
    );

    let tabs_def = [
        (SidebarFilter::Recents, "Chat"),
        (SidebarFilter::Imported, "Imp"),
        (SidebarFilter::Bookmarks, "★"),
        (SidebarFilter::Archived, "Arc"),
    ];
    let mut tab_spans = Vec::new();
    let mut tx = sections[1].x;
    for (f, lbl) in tabs_def {
        let text = if state.sidebar_filter == f {
            format!("[{lbl}]")
        } else {
            format!(" {lbl} ")
        };
        let w = text.chars().count() as u16;
        state.layout.sidebar_tabs.push((
            f,
            Rect {
                x: tx,
                y: sections[1].y,
                width: w,
                height: 1,
            },
        ));
        tx += w;
        let style = if state.sidebar_filter == f {
            Style::default()
                .fg(theme.primary)
                .bg(theme.accent_muted)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text_muted)
        };
        tab_spans.push(Span::styled(text, style));
    }
    frame.render_widget(Paragraph::new(Line::from(tab_spans)), sections[1]);

    let filtered: Vec<(String, String, bool, ConversationSource)> = state
        .filtered_conversations()
        .into_iter()
        .take(sections[2].height as usize)
        .map(|c| (c.id.clone(), c.title.clone(), c.bookmarked, c.source))
        .collect();
    let items: Vec<ListItem> = if state.anim.ops.loading_history && filtered.is_empty() {
        vec![ListItem::new(Span::styled(
            format!("  {} Loading history...", state.anim.braille()),
            Style::default().fg(theme.primary),
        ))]
    } else if filtered.is_empty() {
        vec![ListItem::new(Span::styled(
            "  (no conversations)",
            Style::default().fg(theme.text_muted),
        ))]
    } else {
        filtered
            .iter()
            .enumerate()
            .map(|(idx, (id, title_full, bookmarked, source))| {
                state.layout.sidebar_items.push((
                    idx,
                    Rect {
                        x: sections[2].x,
                        y: sections[2].y + idx as u16,
                        width: sections[2].width,
                        height: 1,
                    },
                ));
                let is_active = state
                    .active_conversation
                    .as_ref()
                    .is_some_and(|a| a.id == *id);
                let is_sel = state.focus == MainFocus::Sidebar && idx == state.sidebar_selected;
                let prefix = if *bookmarked {
                    "★ "
                } else if *source == ConversationSource::Imported {
                    "⇄ "
                } else if is_active {
                    "▸ "
                } else {
                    "  "
                };
                let title: String = title_full.chars().take(19).collect();
                let style = if is_sel {
                    Style::default()
                        .bg(theme.selection_background)
                        .fg(theme.text_primary)
                        .add_modifier(Modifier::BOLD)
                } else if is_active {
                    Style::default()
                        .bg(theme.surface_active)
                        .fg(theme.primary)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.text_secondary)
                };
                ListItem::new(format!("{prefix}{title}")).style(style)
            })
            .collect()
    };

    frame.render_widget(List::new(items), sections[2]);

    // Bottom navigation links with exact mouse rects
    let mcp_lbl = "MCP";
    let set_lbl = "Settings";
    let help_lbl = "Help";
    let bx = sections[3].x;
    let by = sections[3].y;
    state.layout.sidebar_nav_integrations = Some(Rect {
        x: bx,
        y: by,
        width: mcp_lbl.len() as u16,
        height: 1,
    });
    state.layout.sidebar_nav_settings = Some(Rect {
        x: bx + mcp_lbl.len() as u16 + 3,
        y: by,
        width: set_lbl.len() as u16,
        height: 1,
    });
    state.layout.sidebar_nav_help = Some(Rect {
        x: bx + mcp_lbl.len() as u16 + 3 + set_lbl.len() as u16 + 3,
        y: by,
        width: help_lbl.len() as u16,
        height: 1,
    });

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(mcp_lbl, Style::default().fg(theme.info)),
            Span::styled(" · ", Style::default().fg(theme.text_muted)),
            Span::styled(set_lbl, Style::default().fg(theme.text_secondary)),
            Span::styled(" · ", Style::default().fg(theme.text_muted)),
            Span::styled(help_lbl, Style::default().fg(theme.text_muted)),
        ])),
        sections[3],
    );
}

#[derive(Debug, Clone, Copy)]
enum LineTag {
    CopyActions {
        msg_idx: usize,
        plain_end_col: u16,
        md_start_col: u16,
        md_end_col: u16,
    },
    CodeBlock {
        block_idx: usize,
    },
}

fn render_chat_pane(
    frame: &mut Frame,
    area: Rect,
    state: &mut UiState,
    theme: &Theme,
    color_depth: EffectiveColorDepth,
) {
    let inner = area.inner(ratatui::layout::Margin {
        horizontal: 2,
        vertical: 1,
    });

    let mut top_offset = 0u16;

    if let Some(notice) = &state.usage_limit_notice {
        let banner_area = Rect {
            x: inner.x,
            y: inner.y,
            width: inner.width,
            height: 4.min(inner.height),
        };
        let reset_info = notice
            .reset_at
            .and_then(|ts| DateTime::from_timestamp(ts, 0))
            .map(|dt| {
                let local: DateTime<Local> = dt.into();
                format!(" · Resets around {}", local.format("%Y-%m-%d %H:%M"))
            })
            .unwrap_or_default();
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme.warning))
            .style(Style::default().bg(theme.surface_elevated));
        let text = vec![
            Line::from(Span::styled(
                format!(
                    "Usage limit reached for model '{}'{}",
                    notice.model, reset_info
                ),
                Style::default()
                    .fg(theme.warning)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                format!(
                    "Account allowance exhausted ({}). Wait until reset; Chaty will not switch to paid API billing.",
                    notice.message
                ),
                Style::default().fg(theme.text_secondary),
            )),
        ];
        frame.render_widget(
            Paragraph::new(text).block(block).wrap(Wrap { trim: true }),
            banner_area,
        );
        top_offset += 5;
    } else if let Some(err) = &state.model_load_error {
        let banner_area = Rect {
            x: inner.x,
            y: inner.y,
            width: inner.width,
            height: 2.min(inner.height),
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    "⚠ Model catalogue error (session remains signed in): ",
                    Style::default()
                        .fg(theme.warning)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(err.clone(), Style::default().fg(theme.text_secondary)),
            ])),
            banner_area,
        );
        top_offset += 2;
    } else if state
        .active_conversation
        .as_ref()
        .is_some_and(|c| c.source == ConversationSource::Imported)
    {
        let banner_area = Rect {
            x: inner.x,
            y: inner.y,
            width: inner.width,
            height: 2.min(inner.height),
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    "Imported ChatGPT archive (read-only) · ",
                    Style::default().fg(theme.warning),
                ),
                Span::styled(
                    "Ctrl+K → Continue Imported Conversation",
                    Style::default().fg(theme.primary),
                ),
            ])),
            banner_area,
        );
        top_offset += 2;
    }

    let msg_area = Rect {
        x: inner.x,
        y: inner.y + top_offset,
        width: inner.width,
        height: inner.height.saturating_sub(top_offset),
    };
    state.layout.chat_area = Some(msg_area);
    if msg_area.height == 0 {
        return;
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut line_tags: Vec<Option<LineTag>> = Vec::new();
    let mut all_code_blocks = Vec::new();

    if state.messages.is_empty()
        && state.streaming_buffer.is_empty()
        && state.streaming_turn_id.is_none()
    {
        lines.push(Line::default());
        line_tags.push(None);
        lines.push(Line::from(Span::styled(
            "Start a conversation",
            Style::default()
                .fg(theme.text_primary)
                .add_modifier(Modifier::BOLD),
        )));
        line_tags.push(None);
        lines.push(Line::from(Span::styled(
            "Type below and press Enter to send, Shift+Enter for newline, or Ctrl+K for commands.",
            Style::default().fg(theme.text_muted),
        )));
        line_tags.push(None);
    } else {
        let max_w = msg_area.width.saturating_sub(2) as usize;
        for (idx, msg) in state.messages.iter().enumerate() {
            let is_focused =
                state.focus == MainFocus::Messages && state.focused_message_idx == Some(idx);

            let (role_lbl, role_color, role_bg) = match msg.role {
                MessageRole::User => ("You", theme.info, theme.user_message),
                MessageRole::Assistant => ("Assistant", theme.primary, theme.assistant_message),
                MessageRole::Tool => ("MCP Tool", theme.warning, theme.surface_elevated),
                MessageRole::System => ("System", theme.text_muted, theme.surface),
            };

            let mut header_spans = vec![Span::styled(
                format!(" {role_lbl}"),
                Style::default().fg(role_color).add_modifier(Modifier::BOLD),
            )];
            if let Some(m) = &msg.model {
                header_spans.push(Span::styled(
                    format!(" · {m}"),
                    Style::default().fg(theme.text_muted),
                ));
            }
            if is_focused {
                header_spans.push(Span::styled(
                    "   [y Copy | M Copy Markdown | c Copy code]",
                    Style::default().fg(theme.success),
                ));
            }
            lines.push(Line::from(header_spans).style(Style::default().bg(role_bg)));
            line_tags.push(None);

            let block_offset = all_code_blocks.len();
            let rendered = render_markdown(
                &msg.id,
                &msg.raw_markdown,
                theme,
                color_depth,
                max_w,
                if is_focused {
                    state.focused_code_block_idx
                } else {
                    None
                },
            );
            let mut seen_code_headers = 0usize;
            for mut l in rendered.lines {
                let first_text = l.spans.first().map(|s| s.content.as_ref()).unwrap_or("");
                let tag = if first_text.contains("[Copy code]") || first_text.starts_with("```") {
                    let b_idx = block_offset + seen_code_headers;
                    if b_idx < block_offset + rendered.code_blocks.len() {
                        seen_code_headers += 1;
                        Some(LineTag::CodeBlock { block_idx: b_idx })
                    } else {
                        None
                    }
                } else {
                    None
                };
                if is_focused {
                    l = l.style(Style::default().bg(theme.selection_background));
                } else {
                    l = l.style(Style::default().bg(role_bg));
                }
                lines.push(l);
                line_tags.push(tag);
            }
            all_code_blocks.extend(rendered.code_blocks);

            if msg.role == MessageRole::Assistant || msg.role == MessageRole::User {
                let plain_lbl = " [Copy] ";
                let sep_lbl = " · ";
                let md_lbl = " [Markdown] ";
                lines.push(
                    Line::from(vec![
                        Span::styled(
                            plain_lbl,
                            Style::default()
                                .fg(theme.primary_hover)
                                .bg(theme.surface_elevated),
                        ),
                        Span::styled(sep_lbl, Style::default().fg(theme.text_muted)),
                        Span::styled(
                            md_lbl,
                            Style::default()
                                .fg(theme.text_secondary)
                                .bg(theme.surface_elevated),
                        ),
                    ])
                    .style(Style::default().bg(role_bg)),
                );
                line_tags.push(Some(LineTag::CopyActions {
                    msg_idx: idx,
                    plain_end_col: plain_lbl.len() as u16,
                    md_start_col: (plain_lbl.len() + sep_lbl.len()) as u16,
                    md_end_col: (plain_lbl.len() + sep_lbl.len() + md_lbl.len()) as u16,
                }));
            }
            lines.push(Line::from(Span::styled(
                "─".repeat(max_w.min(56)),
                Style::default().fg(theme.border_subtle),
            )));
            line_tags.push(None);
        }

        if state.streaming_turn_id.is_some()
            || state.anim.ops.generating_response
            || state.anim.ops.sending_message
        {
            let spinner = state.anim.arc();
            let status_label =
                if state.anim.ops.sending_message && state.streaming_turn_id.is_none() {
                    format!("   {spinner} Sending")
                } else {
                    format!("   {spinner} Generating")
                };
            lines.push(Line::from(vec![
                Span::styled(
                    " Assistant",
                    Style::default()
                        .fg(theme.primary)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    status_label,
                    Style::default()
                        .fg(theme.primary_hover)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("  (Esc to stop)", Style::default().fg(theme.text_muted)),
            ]));
            line_tags.push(None);

            if !state.streaming_reasoning.is_empty() && state.streaming_buffer.is_empty() {
                lines.push(Line::from(Span::styled(
                    format!(
                        " Thinking: {}",
                        state.streaming_reasoning.lines().last().unwrap_or("")
                    ),
                    Style::default()
                        .fg(theme.text_muted)
                        .add_modifier(Modifier::ITALIC),
                )));
                line_tags.push(None);
            }
            let rendered = render_markdown(
                "streaming",
                &format!("{}▍", state.streaming_buffer),
                theme,
                color_depth,
                max_w,
                None,
            );
            for l in rendered.lines {
                lines.push(l);
                line_tags.push(None);
            }
        }
    }

    state.extracted_code_blocks = all_code_blocks;

    let total_lines = lines.len();
    let visible_h = msg_area.height as usize;
    let max_scroll = total_lines.saturating_sub(visible_h);
    if state.chat_scroll_from_bottom > max_scroll {
        state.chat_scroll_from_bottom = max_scroll;
    }
    let scroll_top = max_scroll.saturating_sub(state.chat_scroll_from_bottom);

    for (rel_y, tag_opt) in line_tags
        .iter()
        .skip(scroll_top)
        .take(visible_h)
        .enumerate()
    {
        if let Some(tag) = tag_opt {
            let y = msg_area.y + rel_y as u16;
            match *tag {
                LineTag::CopyActions {
                    msg_idx,
                    plain_end_col,
                    md_start_col,
                    md_end_col,
                } => {
                    state.layout.message_copy_plain.push((
                        msg_idx,
                        Rect {
                            x: msg_area.x,
                            y,
                            width: plain_end_col,
                            height: 1,
                        },
                    ));
                    state.layout.message_copy_md.push((
                        msg_idx,
                        Rect {
                            x: msg_area.x + md_start_col,
                            y,
                            width: md_end_col.saturating_sub(md_start_col),
                            height: 1,
                        },
                    ));
                }
                LineTag::CodeBlock { block_idx } => {
                    state.layout.code_block_copy.push((
                        block_idx,
                        Rect {
                            x: msg_area.x,
                            y,
                            width: msg_area.width,
                            height: 1,
                        },
                    ));
                }
            }
        }
    }

    frame.render_widget(
        Paragraph::new(lines)
            .scroll((scroll_top as u16, 0))
            .style(Style::default().bg(theme.background)),
        msg_area,
    );
}

fn render_composer(frame: &mut Frame, area: Rect, state: &mut UiState, theme: &Theme) {
    state.layout.composer_area = Some(area);
    let border_color = if state.focus == MainFocus::Composer {
        theme.border_active
    } else {
        theme.border
    };

    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(theme.surface));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let send_lbl = if state.anim.ops.sending_message || state.streaming_turn_id.is_some() {
        format!(" {} Sending ", state.anim.braille())
    } else {
        " Send ↵ ".to_string()
    };
    let send_w = send_lbl.chars().count() as u16;
    let show_send_btn = inner.width > send_w + 10;

    let padded = Rect {
        x: inner.x + 2,
        y: inner.y,
        width: inner
            .width
            .saturating_sub(if show_send_btn { send_w + 4 } else { 3 }),
        height: inner.height,
    };

    if show_send_btn && inner.height > 0 {
        let btn_rect = Rect {
            x: inner.x + inner.width.saturating_sub(send_w + 1),
            y: inner.y,
            width: send_w,
            height: 1,
        };
        state.layout.composer_send_btn = Some(btn_rect);
        let btn_style = if state.composer.is_empty() {
            Style::default()
                .bg(theme.surface_elevated)
                .fg(theme.text_muted)
        } else {
            Style::default()
                .bg(theme.accent_muted)
                .fg(theme.primary_hover)
                .add_modifier(Modifier::BOLD)
        };
        frame.render_widget(Paragraph::new(send_lbl).style(btn_style), btn_rect);
    }

    let mut lines: Vec<Line> = Vec::new();
    if state.composer.is_empty() {
        lines.push(Line::from(vec![
            Span::styled(
                "> ",
                Style::default()
                    .fg(theme.primary)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("Write a message...", Style::default().fg(theme.text_muted)),
        ]));
    } else {
        for (i, l) in state.composer.lines.iter().enumerate() {
            let prefix = if i == 0 { "> " } else { "  " };
            lines.push(Line::from(vec![
                Span::styled(prefix, Style::default().fg(theme.primary)),
                Span::styled(l.clone(), Style::default().fg(theme.text_primary)),
            ]));
        }
    }

    let visible_h = padded.height as usize;
    let scroll_y = state
        .composer
        .cursor_row
        .saturating_sub(visible_h.saturating_sub(1));
    frame.render_widget(Paragraph::new(lines).scroll((scroll_y as u16, 0)), padded);

    if state.focus == MainFocus::Composer && state.modal.is_none() {
        let cx = padded.x + 2 + state.composer.display_cursor_col() as u16;
        let cy = padded.y + (state.composer.cursor_row - scroll_y) as u16;
        if cx < padded.x + padded.width && cy < padded.y + padded.height {
            frame.set_cursor_position((cx, cy));
        }
    }
}

fn render_footer(frame: &mut Frame, area: Rect, state: &UiState, theme: &Theme) {
    if let Some(toast) = &state.toast {
        let color = if toast.is_error {
            theme.error
        } else {
            theme.success
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!("  {}", toast.message),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            )))
            .style(Style::default().bg(theme.surface)),
            area,
        );
        return;
    }

    let hint = match state.focus {
        MainFocus::Composer => {
            "  Ctrl+K Commands  Ctrl+P Search  Enter Send  Shift+Enter Newline  Tab Focus  Ctrl+B Sidebar"
        }
        MainFocus::Sidebar => {
            "  ↑/↓ or Click Open  b Bookmark  r Rename  a Archive  Tab Composer  Ctrl+K Commands"
        }
        MainFocus::Messages => {
            "  ↑/↓ Select Msg  y Copy  M Copy MD  c Copy Code  [/] Next Code  Tab Composer"
        }
    };

    frame.render_widget(
        Paragraph::new(hint).style(Style::default().bg(theme.surface).fg(theme.text_muted)),
        area,
    );
}

fn render_integrations(frame: &mut Frame, area: Rect, state: &mut UiState, theme: &Theme) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Integrations & MCP ")
        .border_style(Style::default().fg(theme.border))
        .style(Style::default().bg(theme.surface).fg(theme.text_primary));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(5),
            Constraint::Length(2),
        ])
        .split(inner);

    let mcp_lbl = if state.integrations_tab == IntegrationsTab::McpServers {
        "[MCP Servers]"
    } else {
        " MCP Servers "
    };
    let plug_lbl = if state.integrations_tab == IntegrationsTab::Plugins {
        "[Plugin Adapters]"
    } else {
        " Plugin Adapters "
    };

    state.layout.integrations_tabs.push((
        IntegrationsTab::McpServers,
        Rect {
            x: chunks[0].x + 1,
            y: chunks[0].y,
            width: mcp_lbl.len() as u16,
            height: 1,
        },
    ));
    state.layout.integrations_tabs.push((
        IntegrationsTab::Plugins,
        Rect {
            x: chunks[0].x + 1 + mcp_lbl.len() as u16 + 3,
            y: chunks[0].y,
            width: plug_lbl.len() as u16,
            height: 1,
        },
    ));

    let mcp_tab = if state.integrations_tab == IntegrationsTab::McpServers {
        Span::styled(
            mcp_lbl,
            Style::default()
                .fg(theme.primary)
                .bg(theme.accent_muted)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(mcp_lbl, Style::default().fg(theme.text_muted))
    };
    let plug_tab = if state.integrations_tab == IntegrationsTab::Plugins {
        Span::styled(
            plug_lbl,
            Style::default()
                .fg(theme.primary)
                .bg(theme.accent_muted)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(plug_lbl, Style::default().fg(theme.text_muted))
    };
    let mut header_spans = vec![
        Span::raw(" "),
        mcp_tab,
        Span::raw("   "),
        plug_tab,
        Span::styled(
            "   (Tab or click to switch)",
            Style::default().fg(theme.text_muted),
        ),
    ];
    if state.anim.ops.mcp_connecting || state.anim.ops.mcp_tool_running {
        header_spans.push(Span::styled(
            format!("   {} Working...", state.anim.arc()),
            Style::default().fg(theme.primary),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(header_spans)), chunks[0]);

    match state.integrations_tab {
        IntegrationsTab::McpServers => {
            let items: Vec<ListItem> = if state.mcp_servers.is_empty() {
                vec![ListItem::new(
                    "  No MCP servers configured. Press [a] to add a local stdio or remote HTTPS server.",
                )
                .style(Style::default().fg(theme.text_muted))]
            } else {
                state
                    .mcp_servers
                    .iter()
                    .enumerate()
                    .take(chunks[1].height as usize)
                    .map(|(i, s)| {
                        state.layout.integrations_items.push((
                            i,
                            Rect {
                                x: chunks[1].x,
                                y: chunks[1].y + i as u16,
                                width: chunks[1].width,
                                height: 1,
                            },
                        ));
                        let status_color = match s.status {
                            McpConnectionLabel::Connected => theme.success,
                            McpConnectionLabel::Starting => theme.info,
                            McpConnectionLabel::AuthRequired => theme.warning,
                            McpConnectionLabel::Failed => theme.error,
                            McpConnectionLabel::Disconnected | McpConnectionLabel::Disabled => {
                                theme.text_muted
                            }
                        };
                        let sel = i == state.integrations_selected;
                        let bg = if sel {
                            theme.selection_background
                        } else {
                            theme.surface
                        };
                        ListItem::new(Line::from(vec![
                            Span::styled(
                                format!("  {:<18}", s.name),
                                Style::default()
                                    .fg(theme.text_primary)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                format!("{:<22}", s.status.as_str()),
                                Style::default().fg(status_color),
                            ),
                            Span::styled(
                                format!("tools:{} res:{}  ", s.tools.len(), s.resources.len()),
                                Style::default().fg(theme.text_secondary),
                            ),
                            Span::styled(
                                s.transport_label.clone(),
                                Style::default().fg(theme.text_muted),
                            ),
                        ]))
                        .style(Style::default().bg(bg))
                    })
                    .collect()
            };
            frame.render_widget(List::new(items), chunks[1]);

            let back_lbl = " [Esc] Back ";
            state.layout.integrations_back_btn = Some(Rect {
                x: chunks[2].x + chunks[2].width.saturating_sub(back_lbl.len() as u16 + 1),
                y: chunks[2].y,
                width: back_lbl.len() as u16,
                height: 1,
            });
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        "  [a] Add MCP  [e] Toggle  [o] OAuth  [i] Inspect  [r] Reload  [d] Remove   ",
                        Style::default().fg(theme.text_muted),
                    ),
                    Span::styled(
                        back_lbl,
                        Style::default()
                            .bg(theme.surface_elevated)
                            .fg(theme.text_secondary),
                    ),
                ])),
                chunks[2],
            );
        }
        IntegrationsTab::Plugins => {
            let items: Vec<ListItem> = state
                .plugins
                .iter()
                .enumerate()
                .take(chunks[1].height as usize)
                .map(|(i, p)| {
                    state.layout.integrations_items.push((
                        i,
                        Rect {
                            x: chunks[1].x,
                            y: chunks[1].y + i as u16,
                            width: chunks[1].width,
                            height: 1,
                        },
                    ));
                    let sel = i == state.integrations_selected;
                    let bg = if sel {
                        theme.selection_background
                    } else {
                        theme.surface
                    };
                    let badge = if p.enabled {
                        ("[ACTIVE]", theme.success)
                    } else if p.installed {
                        ("[INSTALLED]", theme.info)
                    } else {
                        ("[AVAILABLE]", theme.text_muted)
                    };
                    let cost = p
                        .manifest
                        .third_party_cost_note
                        .as_deref()
                        .unwrap_or("No external subscription noted");
                    ListItem::new(Line::from(vec![
                        Span::styled(format!("  {:<12}", badge.0), Style::default().fg(badge.1)),
                        Span::styled(
                            format!("{:<26}", p.manifest.display_name),
                            Style::default()
                                .fg(theme.text_primary)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("{} · {}", p.manifest.description, cost),
                            Style::default().fg(theme.text_secondary),
                        ),
                    ]))
                    .style(Style::default().bg(bg))
                })
                .collect();
            frame.render_widget(List::new(items), chunks[1]);

            let back_lbl = " [Esc] Back ";
            state.layout.integrations_back_btn = Some(Rect {
                x: chunks[2].x + chunks[2].width.saturating_sub(back_lbl.len() as u16 + 1),
                y: chunks[2].y,
                width: back_lbl.len() as u16,
                height: 1,
            });
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        "  [Enter] Approve & Install/Toggle  [d] Uninstall   ",
                        Style::default().fg(theme.text_muted),
                    ),
                    Span::styled(
                        back_lbl,
                        Style::default()
                            .bg(theme.surface_elevated)
                            .fg(theme.text_secondary),
                    ),
                ])),
                chunks[2],
            );
        }
    }
}

fn render_settings(frame: &mut Frame, area: Rect, state: &mut UiState, theme: &Theme) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Settings ")
        .border_style(Style::default().fg(theme.border))
        .style(Style::default().bg(theme.surface).fg(theme.text_primary));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(22), Constraint::Min(30)])
        .split(inner);

    let cats: Vec<ListItem> = SettingsCategory::ALL
        .iter()
        .enumerate()
        .map(|(i, c)| {
            state.layout.settings_categories.push((
                *c,
                Rect {
                    x: cols[0].x,
                    y: cols[0].y + i as u16,
                    width: cols[0].width.saturating_sub(1),
                    height: 1,
                },
            ));
            let sel = *c == state.settings_category;
            ListItem::new(format!("  {}", c.label())).style(if sel {
                Style::default()
                    .bg(theme.selection_background)
                    .fg(theme.primary)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.text_secondary)
            })
        })
        .collect();
    frame.render_widget(
        List::new(cats).block(
            Block::default()
                .borders(Borders::RIGHT)
                .border_style(Style::default().fg(theme.border_subtle)),
        ),
        cols[0],
    );

    let detail_area = cols[1].inner(ratatui::layout::Margin {
        horizontal: 2,
        vertical: 1,
    });
    let mut lines = vec![
        Line::from(Span::styled(
            state.settings_category.label(),
            Style::default()
                .fg(theme.primary)
                .add_modifier(Modifier::BOLD),
        )),
        Line::default(),
    ];

    let push_btn = |toggles: &mut Vec<(SettingsToggle, Rect)>,
                    lines: &mut Vec<Line<'static>>,
                    toggle: SettingsToggle,
                    label: &str,
                    style: Style| {
        let row_y = detail_area.y + lines.len() as u16;
        if row_y < detail_area.y + detail_area.height {
            toggles.push((
                toggle,
                Rect {
                    x: detail_area.x,
                    y: row_y,
                    width: label.chars().count() as u16,
                    height: 1,
                },
            ));
        }
        lines.push(Line::from(Span::styled(label.to_string(), style)));
    };

    match state.settings_category {
        SettingsCategory::Account => {
            lines.push(Line::from(vec![
                Span::styled("Status: ", Style::default().fg(theme.text_secondary)),
                Span::styled(
                    format!(
                        "{} ({})",
                        state.auth.status_badge(),
                        state.auth.account_label()
                    ),
                    Style::default()
                        .fg(if state.auth.is_authenticated() {
                            theme.success
                        } else {
                            theme.warning
                        })
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
            lines.push(Line::from(Span::styled(
                "Billing model: ChatGPT Account Only (no API key fallback)",
                Style::default().fg(theme.text_muted),
            )));
            lines.push(Line::default());
            push_btn(
                &mut state.layout.settings_toggles,
                &mut lines,
                SettingsToggle::SignInBrowser,
                " [1] Sign in with ChatGPT (Browser) ",
                Style::default()
                    .bg(theme.accent_muted)
                    .fg(theme.primary_hover)
                    .add_modifier(Modifier::BOLD),
            );
            push_btn(
                &mut state.layout.settings_toggles,
                &mut lines,
                SettingsToggle::SignInDevice,
                " [2] Sign in with Device Code ",
                Style::default()
                    .bg(theme.surface_elevated)
                    .fg(theme.text_primary),
            );
            push_btn(
                &mut state.layout.settings_toggles,
                &mut lines,
                SettingsToggle::SignOut,
                " [l] Sign Out ",
                Style::default().bg(theme.surface_elevated).fg(theme.error),
            );
        }
        SettingsCategory::Models => {
            lines.push(Line::from(format!(
                "Current model: {}",
                state.effective_model_display()
            )));
            lines.push(Line::from(format!(
                "Discovered models: {}",
                state.models.len()
            )));
            if let Some(err) = &state.model_load_error {
                lines.push(Line::from(Span::styled(
                    format!("Model error: {err}"),
                    Style::default().fg(theme.warning),
                )));
            }
            lines.push(Line::default());
            push_btn(
                &mut state.layout.settings_toggles,
                &mut lines,
                SettingsToggle::OpenModels,
                " [Enter / Ctrl+M] Select Model ",
                Style::default()
                    .bg(theme.accent_muted)
                    .fg(theme.primary_hover)
                    .add_modifier(Modifier::BOLD),
            );
        }
        SettingsCategory::Appearance => {
            lines.push(Line::from(vec![
                Span::styled("Active theme: ", Style::default().fg(theme.text_secondary)),
                Span::styled(
                    state.config.theme.clone(),
                    Style::default()
                        .fg(theme.primary)
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
            lines.push(Line::default());
            lines.push(Line::from(Span::styled(
                "AMOLED Accent (Settings → Appearance → AMOLED Accent):",
                Style::default()
                    .fg(theme.text_primary)
                    .add_modifier(Modifier::BOLD),
            )));
            let swatch_y = detail_area.y + lines.len() as u16;
            let mut sx = detail_area.x;
            let mut swatch_spans = Vec::new();
            for (idx, acc) in AmoledAccent::ALL.iter().enumerate() {
                let (hex, _, _) = acc.tokens();
                let c = parse_swatch_color(hex);
                let active = state.config.appearance.amoled_accent == *acc;
                let pill = if active {
                    format!(" ▶ {} [{}] ", acc.label(), idx + 1)
                } else {
                    format!("   {} [{}] ", acc.label(), idx + 1)
                };
                let w = pill.chars().count() as u16;
                if swatch_y < detail_area.y + detail_area.height {
                    state.layout.settings_accent_swatches.push((
                        *acc,
                        Rect {
                            x: sx,
                            y: swatch_y,
                            width: w,
                            height: 1,
                        },
                    ));
                }
                sx += w + 1;
                swatch_spans.push(Span::styled(
                    pill,
                    Style::default()
                        .fg(c)
                        .bg(if active {
                            theme.surface_elevated
                        } else {
                            theme.surface
                        })
                        .add_modifier(if active {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ));
                swatch_spans.push(Span::raw(" "));
            }
            lines.push(Line::from(swatch_spans));
            lines.push(Line::default());
            push_btn(
                &mut state.layout.settings_toggles,
                &mut lines,
                SettingsToggle::OpenThemes,
                " [Enter / Ctrl+T] Change Theme ",
                Style::default()
                    .bg(theme.accent_muted)
                    .fg(theme.primary_hover),
            );
            let sb_lbl = format!(" [b] Sidebar visible: {} ", state.sidebar_visible);
            push_btn(
                &mut state.layout.settings_toggles,
                &mut lines,
                SettingsToggle::ToggleSidebar,
                &sb_lbl,
                Style::default()
                    .bg(theme.surface_elevated)
                    .fg(theme.text_primary),
            );
            let anim_lbl = format!(" [a] Animations: {} ", state.config.appearance.animations);
            push_btn(
                &mut state.layout.settings_toggles,
                &mut lines,
                SettingsToggle::ToggleAnimations,
                &anim_lbl,
                Style::default()
                    .bg(theme.surface_elevated)
                    .fg(theme.text_primary),
            );
            let mouse_lbl = format!(
                " [m] Mouse support: {} ",
                state.config.appearance.mouse_enabled
            );
            push_btn(
                &mut state.layout.settings_toggles,
                &mut lines,
                SettingsToggle::ToggleMouse,
                &mouse_lbl,
                Style::default()
                    .bg(theme.surface_elevated)
                    .fg(theme.text_primary),
            );
        }
        SettingsCategory::Conversations => {
            lines.push(Line::from(format!(
                "Stored conversations: {}",
                state.conversations.len()
            )));
            lines.push(Line::default());
            push_btn(
                &mut state.layout.settings_toggles,
                &mut lines,
                SettingsToggle::ImportArchive,
                " [i] Import Official ChatGPT ZIP Export ",
                Style::default()
                    .bg(theme.accent_muted)
                    .fg(theme.primary_hover),
            );
        }
        SettingsCategory::Clipboard => {
            lines.push(Line::from(format!(
                "Active provider: {}",
                state.clipboard_diag.active_provider
            )));
            lines.push(Line::from(format!(
                "Wayland (wl-copy): {} (display={})",
                state.clipboard_diag.wl_copy_found, state.clipboard_diag.wayland_display
            )));
            lines.push(Line::from(format!(
                "X11 (xclip/xsel): {}/{} (display={})",
                state.clipboard_diag.xclip_found,
                state.clipboard_diag.xsel_found,
                state.clipboard_diag.x11_display
            )));
            lines.push(Line::from(format!(
                "OSC52 fallback: {}",
                state.config.clipboard.osc52_fallback
            )));
        }
        SettingsCategory::Integrations => {
            lines.push(Line::from(format!(
                "MCP servers: {}",
                state.mcp_servers.len()
            )));
            lines.push(Line::from(format!(
                "Plugins active: {}",
                state.plugins.iter().filter(|p| p.enabled).count()
            )));
            lines.push(Line::default());
            push_btn(
                &mut state.layout.settings_toggles,
                &mut lines,
                SettingsToggle::OpenIntegrations,
                " [Enter] Open Integrations & MCP Manager ",
                Style::default()
                    .bg(theme.accent_muted)
                    .fg(theme.primary_hover),
            );
        }
        SettingsCategory::Security => {
            lines.push(Line::from(format!(
                "Approval policy: {}",
                state.config.security.approval_policy
            )));
            lines.push(Line::from(format!(
                "Sandbox mode: {}",
                state.config.security.sandbox_mode
            )));
            lines.push(Line::from(format!(
                "Max import ZIP MB: {}",
                state.config.security.max_import_archive_mb
            )));
            lines.push(Line::from(format!(
                "Diagnostic logging (redacted): {}",
                state.config.security.diagnostic_logging
            )));
        }
        SettingsCategory::General => {
            for l in logo_lines(theme, detail_area.width, 6) {
                lines.push(l);
            }
            lines.push(Line::default());
            lines.push(Line::from(format!(
                "Chaty version: {}",
                env!("CARGO_PKG_VERSION")
            )));
            lines.push(Line::from(
                "Primary runtime: Official OpenAI Codex App Server",
            ));
            lines.push(Line::from(
                "Config path: ~/.config/chaty/config.toml (0600)",
            ));
            lines.push(Line::from(
                "Database path: ~/.local/share/chaty/chaty.db (0600)",
            ));
        }
    }

    lines.push(Line::default());
    push_btn(
        &mut state.layout.settings_toggles,
        &mut lines,
        SettingsToggle::BackToMain,
        " [Esc] Back ",
        Style::default()
            .bg(theme.surface_elevated)
            .fg(theme.text_muted),
    );
    frame.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }),
        detail_area,
    );
}

fn render_help(frame: &mut Frame, area: Rect, state: &mut UiState, theme: &Theme) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Chaty Keyboard Shortcuts & Help ")
        .border_style(Style::default().fg(theme.border))
        .style(Style::default().bg(theme.surface).fg(theme.text_primary));
    let inner = block.inner(area).inner(ratatui::layout::Margin {
        horizontal: 3,
        vertical: 1,
    });
    frame.render_widget(block, area);

    let rows = [
        ("Ctrl+K", "Open Command Palette"),
        ("Ctrl+N", "New Conversation"),
        ("Ctrl+P", "Search Conversations (FTS)"),
        ("Ctrl+B", "Toggle Sidebar"),
        ("Ctrl+T", "Theme Selector"),
        ("Ctrl+M", "Model Selector"),
        ("Ctrl+,", "Settings (including AMOLED Accent)"),
        ("Ctrl+L", "Clear Composer"),
        ("Ctrl+Shift+C", "Copy Assistant Response (Markdown)"),
        ("y", "Copy Focused Response (Plain Text, Messages mode)"),
        ("c", "Copy Focused Code Block (Messages mode)"),
        ("Enter / Shift+Enter", "Send Message / Insert Newline"),
        ("PageUp / PageDown", "Scroll Conversation"),
        (
            "Mouse Click / Wheel",
            "Select Conversations, Copy Buttons, Scroll, Modals",
        ),
        ("Tab", "Cycle Focus: Composer → Sidebar → Messages"),
        ("Esc", "Close Modal / Interrupt Streaming / Back"),
        ("Ctrl+Q", "Quit Chaty"),
    ];

    let mut lines = vec![
        Line::from(Span::styled(
            "Keyboard & Mouse Controls",
            Style::default()
                .fg(theme.primary)
                .add_modifier(Modifier::BOLD),
        )),
        Line::default(),
    ];
    for (k, desc) in rows {
        lines.push(Line::from(vec![
            Span::styled(
                format!("  {k:<20}"),
                Style::default().fg(theme.info).add_modifier(Modifier::BOLD),
            ),
            Span::styled(desc, Style::default().fg(theme.text_primary)),
        ]));
    }
    lines.push(Line::default());
    let back_lbl = " [Esc] Back ";
    let row_y = inner.y + lines.len() as u16;
    if row_y < inner.y + inner.height {
        state.layout.help_back_btn = Some(Rect {
            x: inner.x,
            y: row_y,
            width: back_lbl.len() as u16,
            height: 1,
        });
    }
    lines.push(Line::from(Span::styled(
        back_lbl,
        Style::default()
            .bg(theme.surface_elevated)
            .fg(theme.text_secondary),
    )));

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_modal(frame: &mut Frame, area: Rect, state: &mut UiState, modal: &Modal, theme: &Theme) {
    match modal {
        Modal::CommandPalette { query, selected } => {
            let popup = centered_rect(area.width.min(66), area.height.min(20), area);
            state.layout.modal_area = Some(popup);
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .borders(Borders::ALL)
                .title(" Command Palette (Ctrl+K) ")
                .border_style(Style::default().fg(theme.border_active))
                .style(Style::default().bg(theme.surface_elevated));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(2), Constraint::Min(3)])
                .split(inner);
            frame.render_widget(
                Paragraph::new(format!(" > {query}"))
                    .style(Style::default().fg(theme.text_primary)),
                chunks[0],
            );
            let cmds = state.filtered_palette(query);
            let items: Vec<ListItem> = cmds
                .iter()
                .enumerate()
                .take(chunks[1].height as usize)
                .map(|(i, c)| {
                    state.layout.modal_items.push((
                        i,
                        Rect {
                            x: chunks[1].x,
                            y: chunks[1].y + i as u16,
                            width: chunks[1].width,
                            height: 1,
                        },
                    ));
                    let bg = if i == *selected {
                        theme.selection_background
                    } else {
                        theme.surface_elevated
                    };
                    ListItem::new(Line::from(vec![
                        Span::styled(
                            format!("  {:<44}", c.label),
                            Style::default().fg(theme.text_primary),
                        ),
                        Span::styled(c.shortcut, Style::default().fg(theme.text_muted)),
                    ]))
                    .style(Style::default().bg(bg))
                })
                .collect();
            frame.render_widget(List::new(items), chunks[1]);
        }
        Modal::ModelSelector { selected } => {
            let popup = centered_rect(area.width.min(70), area.height.min(18), area);
            state.layout.modal_area = Some(popup);
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .borders(Borders::ALL)
                .title(" Select Model (Account-Backed via Codex) ")
                .border_style(Style::default().fg(theme.border_active))
                .style(Style::default().bg(theme.surface_elevated));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let items: Vec<ListItem> = if state.models.is_empty() {
                vec![ListItem::new(
                    "  No models discovered yet. Ensure you are signed in.",
                )]
            } else {
                state
                    .models
                    .iter()
                    .enumerate()
                    .take(inner.height as usize)
                    .map(|(i, m)| {
                        state.layout.modal_items.push((
                            i,
                            Rect {
                                x: inner.x,
                                y: inner.y + i as u16,
                                width: inner.width,
                                height: 1,
                            },
                        ));
                        let cur = state.selected_model.as_deref() == Some(&m.model)
                            || (state.selected_model.is_none() && m.is_default);
                        let mark = if cur { "● " } else { "  " };
                        let bg = if i == *selected {
                            theme.selection_background
                        } else {
                            theme.surface_elevated
                        };
                        ListItem::new(format!(
                            "{mark}{} [{}] — {}",
                            m.display_name, m.model, m.description
                        ))
                        .style(Style::default().bg(bg).fg(theme.text_primary))
                    })
                    .collect()
            };
            frame.render_widget(List::new(items), inner);
        }
        Modal::ThemeSelector { selected } => {
            let popup = centered_rect(area.width.min(54), area.height.min(15), area);
            state.layout.modal_area = Some(popup);
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .borders(Borders::ALL)
                .title(" Select Theme (Ctrl+T) ")
                .border_style(Style::default().fg(theme.border_active))
                .style(Style::default().bg(theme.surface_elevated));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let items: Vec<ListItem> = state
                .available_themes
                .iter()
                .enumerate()
                .take(inner.height as usize)
                .map(|(i, (id, name))| {
                    state.layout.modal_items.push((
                        i,
                        Rect {
                            x: inner.x,
                            y: inner.y + i as u16,
                            width: inner.width,
                            height: 1,
                        },
                    ));
                    let cur = state.config.theme == *id;
                    let mark = if cur { "● " } else { "  " };
                    let bg = if i == *selected {
                        theme.selection_background
                    } else {
                        theme.surface_elevated
                    };
                    ListItem::new(format!("{mark}{name} ({id})"))
                        .style(Style::default().bg(bg).fg(theme.text_primary))
                })
                .collect();
            frame.render_widget(List::new(items), inner);
        }
        Modal::Search {
            query,
            hits,
            selected,
        } => {
            let popup = centered_rect(area.width.min(72), area.height.min(18), area);
            state.layout.modal_area = Some(popup);
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .borders(Borders::ALL)
                .title(" Search History (Ctrl+P) ")
                .border_style(Style::default().fg(theme.border_active))
                .style(Style::default().bg(theme.surface_elevated));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(2), Constraint::Min(3)])
                .split(inner);
            frame.render_widget(Paragraph::new(format!(" Search: {query}")), chunks[0]);
            let items: Vec<ListItem> = hits
                .iter()
                .enumerate()
                .take(chunks[1].height as usize)
                .map(|(i, h)| {
                    state.layout.modal_items.push((
                        i,
                        Rect {
                            x: chunks[1].x,
                            y: chunks[1].y + i as u16,
                            width: chunks[1].width,
                            height: 1,
                        },
                    ));
                    let bg = if i == *selected {
                        theme.selection_background
                    } else {
                        theme.surface_elevated
                    };
                    ListItem::new(format!("  {} — {}", h.conversation_title, h.snippet))
                        .style(Style::default().bg(bg).fg(theme.text_primary))
                })
                .collect();
            frame.render_widget(List::new(items), chunks[1]);
        }
        Modal::ImportArchive { path_input, error } => {
            let popup = centered_rect(area.width.min(70), 10, area);
            state.layout.modal_area = Some(popup);
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .borders(Borders::ALL)
                .title(" Import Official ChatGPT ZIP Export ")
                .border_style(Style::default().fg(theme.border_active))
                .style(Style::default().bg(theme.surface_elevated));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);
            let mut lines = vec![
                Line::from(
                    "Enter path to chatgpt-export.zip (validated for traversal & size limits):",
                ),
                Line::default(),
                Line::from(Span::styled(
                    format!(" > {path_input}"),
                    Style::default().fg(theme.primary),
                )),
                Line::default(),
            ];
            if let Some(err) = error {
                lines.push(Line::from(Span::styled(
                    err.clone(),
                    Style::default().fg(theme.error),
                )));
            } else {
                lines.push(Line::from("Enter to import · Esc to cancel"));
            }
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        }
        Modal::ContinueImport {
            source_title,
            messages,
            selected_map,
            cursor,
            preview_text,
            ..
        } => {
            let popup = centered_rect(area.width.min(78), area.height.min(24), area);
            state.layout.modal_area = Some(popup);
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .borders(Borders::ALL)
                .title(" Continue Imported Conversation in New Runtime Thread ")
                .border_style(Style::default().fg(theme.border_active))
                .style(Style::default().bg(theme.surface_elevated));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(3),
                    Constraint::Min(6),
                    Constraint::Length(6),
                    Constraint::Length(2),
                ])
                .split(inner);
            frame.render_widget(
                Paragraph::new(format!(
                    "Source: \"{source_title}\" (read-only archive). Continuing creates a NEW Codex thread and transmits ONLY your selected context."
                ))
                .wrap(Wrap { trim: true }),
                chunks[0],
            );

            let items: Vec<ListItem> = messages
                .iter()
                .enumerate()
                .take(chunks[1].height as usize)
                .map(|(i, m)| {
                    state.layout.modal_items.push((
                        i,
                        Rect {
                            x: chunks[1].x,
                            y: chunks[1].y + i as u16,
                            width: chunks[1].width,
                            height: 1,
                        },
                    ));
                    let checked = *selected_map.get(&i).unwrap_or(&true);
                    let mark = if checked { "[x]" } else { "[ ]" };
                    let snippet: String = m
                        .content
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(54)
                        .collect();
                    let bg = if i == *cursor {
                        theme.selection_background
                    } else {
                        theme.surface_elevated
                    };
                    ListItem::new(format!(" {mark} {}: {snippet}", m.role.as_str()))
                        .style(Style::default().bg(bg))
                })
                .collect();
            frame.render_widget(List::new(items), chunks[1]);

            frame.render_widget(
                Paragraph::new(format!("Preview:\n{preview_text}"))
                    .block(
                        Block::default()
                            .borders(Borders::TOP)
                            .border_style(Style::default().fg(theme.border_subtle)),
                    )
                    .wrap(Wrap { trim: false }),
                chunks[2],
            );

            let ok_lbl = " [Enter] Confirm & Send ";
            let cancel_lbl = " [Esc] Cancel ";
            state.layout.modal_confirm_btn = Some(Rect {
                x: chunks[3].x + 1,
                y: chunks[3].y,
                width: ok_lbl.len() as u16,
                height: 1,
            });
            state.layout.modal_cancel_btn = Some(Rect {
                x: chunks[3].x + 1 + ok_lbl.len() as u16 + 2,
                y: chunks[3].y,
                width: cancel_lbl.len() as u16,
                height: 1,
            });
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::raw(" "),
                    Span::styled(
                        ok_lbl,
                        Style::default()
                            .bg(theme.accent_muted)
                            .fg(theme.primary_hover)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw("  "),
                    Span::styled(
                        cancel_lbl,
                        Style::default().bg(theme.surface).fg(theme.text_secondary),
                    ),
                    Span::styled(
                        "   (Space/Click to toggle)",
                        Style::default().fg(theme.text_muted),
                    ),
                ])),
                chunks[3],
            );
        }
        Modal::Approval(req) => {
            let popup = centered_rect(area.width.min(72), 14, area);
            state.layout.modal_area = Some(popup);
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .borders(Borders::ALL)
                .title(" Action Approval Required ")
                .border_style(Style::default().fg(theme.warning))
                .style(Style::default().bg(theme.surface_elevated));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(4), Constraint::Length(2)])
                .split(inner);

            let desc = match &req.kind {
                ApprovalKind::CommandExecution {
                    command,
                    cwd,
                    reason,
                } => format!(
                    "Command Execution\nCommand: {}\nCwd: {}\nReason: {}",
                    command.as_deref().unwrap_or("(unspecified)"),
                    cwd.as_deref().unwrap_or("(default)"),
                    reason
                        .as_deref()
                        .unwrap_or("Runtime requested command execution")
                ),
                ApprovalKind::FileChange { reason, grant_root } => format!(
                    "File Modification\nGrant root: {}\nReason: {}",
                    grant_root.as_deref().unwrap_or("(workspace)"),
                    reason
                        .as_deref()
                        .unwrap_or("Runtime requested file changes")
                ),
                ApprovalKind::Permissions { reason, details } => format!(
                    "Additional Permissions\nReason: {}\nDetails: {}",
                    reason
                        .as_deref()
                        .unwrap_or("Runtime requested extra permissions"),
                    details
                ),
                ApprovalKind::McpElicitation {
                    server_name,
                    message,
                    ..
                } => format!("MCP Server '{server_name}' Request\n{message}"),
                ApprovalKind::UserInput { questions_summary } => {
                    format!("Tool Input Request\n{questions_summary}")
                }
            };
            frame.render_widget(Paragraph::new(desc).wrap(Wrap { trim: false }), chunks[0]);

            let allow_lbl = " [y] Allow Once ";
            let deny_lbl = " [n / Esc] Decline ";
            state.layout.modal_confirm_btn = Some(Rect {
                x: chunks[1].x + 1,
                y: chunks[1].y,
                width: allow_lbl.len() as u16,
                height: 1,
            });
            state.layout.modal_cancel_btn = Some(Rect {
                x: chunks[1].x + 1 + allow_lbl.len() as u16 + 18,
                y: chunks[1].y,
                width: deny_lbl.len() as u16,
                height: 1,
            });
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::raw(" "),
                    Span::styled(
                        allow_lbl,
                        Style::default()
                            .bg(theme.accent_muted)
                            .fg(theme.success)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "   [s] Session   ",
                        Style::default().fg(theme.text_secondary),
                    ),
                    Span::styled(deny_lbl, Style::default().bg(theme.surface).fg(theme.error)),
                ])),
                chunks[1],
            );
        }
        Modal::AddMcpServer {
            is_http,
            name,
            endpoint_or_cmd,
            args_or_oauth,
            env_vars,
            active_field,
            error,
        } => {
            let popup = centered_rect(area.width.min(74), 16, area);
            state.layout.modal_area = Some(popup);
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .borders(Borders::ALL)
                .title(" Add MCP Server (Isolated in ~/.config/chaty/mcp.toml) ")
                .border_style(Style::default().fg(theme.border_active))
                .style(Style::default().bg(theme.surface_elevated));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let mode_lbl = if *is_http {
                "Remote HTTPS"
            } else {
                "Local Stdio"
            };
            let f_lbl = |idx: usize, title: &str, val: &str| {
                let prefix = if *active_field == idx { "▶ " } else { "  " };
                Line::from(Span::styled(
                    format!("{prefix}{title}: {val}"),
                    if *active_field == idx {
                        Style::default().fg(theme.primary)
                    } else {
                        Style::default().fg(theme.text_primary)
                    },
                ))
            };
            let mut lines = vec![
                Line::from(format!(
                    "Transport: [{mode_lbl}]  (Ctrl+T toggle Stdio/HTTPS)"
                )),
                f_lbl(0, "Server Name", name),
                f_lbl(
                    1,
                    if *is_http { "HTTPS URL" } else { "Executable" },
                    endpoint_or_cmd,
                ),
                f_lbl(
                    2,
                    if *is_http {
                        "OAuth (yes/no)"
                    } else {
                        "Args (space-sep)"
                    },
                    args_or_oauth,
                ),
                f_lbl(3, "Env Var Names ONLY (comma-sep, NO secrets)", env_vars),
                Line::default(),
            ];
            if let Some(err) = error {
                lines.push(Line::from(Span::styled(
                    err.clone(),
                    Style::default().fg(theme.error),
                )));
            }
            lines.push(Line::from("Tab Next field · Enter Save · Esc Cancel"));
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        }
        Modal::McpInspect { server_name } => {
            let popup = centered_rect(area.width.min(76), area.height.min(22), area);
            state.layout.modal_area = Some(popup);
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .borders(Borders::ALL)
                .title(format!(" MCP Inspector: {server_name} "))
                .border_style(Style::default().fg(theme.border_active))
                .style(Style::default().bg(theme.surface_elevated));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let mut lines = Vec::new();
            if let Some(srv) = state.mcp_servers.iter().find(|s| &s.name == server_name) {
                lines.push(Line::from(format!(
                    "Status: {}  Auth: {}",
                    srv.status.as_str(),
                    srv.auth_status
                )));
                lines.push(Line::from(format!("Transport: {}", srv.transport_label)));
                lines.push(Line::from(format!(
                    "Capabilities: {}",
                    srv.capabilities_summary
                )));
                if let Some(err) = &srv.error {
                    lines.push(Line::from(Span::styled(
                        format!("Error: {err}"),
                        Style::default().fg(theme.error),
                    )));
                }
                lines.push(Line::default());
                lines.push(Line::from(Span::styled(
                    format!("Tools ({}):", srv.tools.len()),
                    Style::default().fg(theme.primary),
                )));
                for t in &srv.tools {
                    lines.push(Line::from(format!(
                        "  • {} — {}",
                        t.name,
                        t.description.as_deref().unwrap_or("")
                    )));
                }
                lines.push(Line::default());
                lines.push(Line::from(Span::styled(
                    format!("Resources ({}):", srv.resources.len()),
                    Style::default().fg(theme.info),
                )));
                for r in &srv.resources {
                    lines.push(Line::from(format!("  • {} ({})", r.name, r.uri)));
                }
            }
            lines.push(Line::default());
            lines.push(Line::from("Esc to close"));
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
        }
        Modal::DeviceCodeAuth {
            verification_url,
            user_code,
        } => {
            let popup = centered_rect(area.width.min(64), 10, area);
            state.layout.modal_area = Some(popup);
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .borders(Borders::ALL)
                .title(" ChatGPT Device Code Sign-In ")
                .border_style(Style::default().fg(theme.primary))
                .style(Style::default().bg(theme.surface_elevated));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);
            let lines = vec![
                Line::from(format!("Open: {verification_url}")),
                Line::from(Span::styled(
                    format!("One-time code: {user_code}"),
                    Style::default()
                        .fg(theme.success)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::default(),
                Line::from(format!(
                    "{} Waiting for sign-in completion... (Esc to cancel)",
                    state.anim.arc()
                )),
            ];
            frame.render_widget(
                Paragraph::new(lines)
                    .alignment(Alignment::Left)
                    .wrap(Wrap { trim: false }),
                inner,
            );
        }
        Modal::RenameConversation { title_input, .. } => {
            let popup = centered_rect(area.width.min(56), 7, area);
            state.layout.modal_area = Some(popup);
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .borders(Borders::ALL)
                .title(" Rename Conversation ")
                .border_style(Style::default().fg(theme.border_active))
                .style(Style::default().bg(theme.surface_elevated));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);
            frame.render_widget(
                Paragraph::new(format!(
                    "New title:\n > {title_input}\n\nEnter to save · Esc to cancel"
                )),
                inner,
            );
        }
    }
}

fn parse_swatch_color(hex: &str) -> Color {
    let h = hex.trim_start_matches('#');
    if h.len() == 6
        && let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&h[0..2], 16),
            u8::from_str_radix(&h[2..4], 16),
            u8::from_str_radix(&h[4..6], 16),
        )
    {
        return Color::Rgb(r, g, b);
    }
    Color::Cyan
}

fn centered_rect(width: u16, height: u16, r: Rect) -> Rect {
    let w = width.min(r.width);
    let h = height.min(r.height);
    Rect {
        x: r.x + (r.width.saturating_sub(w)) / 2,
        y: r.y + (r.height.saturating_sub(h)) / 2,
        width: w,
        height: h,
    }
}
