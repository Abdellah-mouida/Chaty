use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::theme::Theme;

pub const FULL_LOGO_WIDTH: u16 = 42;
pub const FULL_LOGO_HEIGHT: u16 = 6;

const LOGO_ROWS: [&str; 6] = [
    " ██████╗██╗  ██╗ █████╗ ████████╗██╗   ██╗",
    "██╔════╝██║  ██║██╔══██╗╚══██╔══╝╚██╗ ██╔╝",
    "██║     ███████║███████║   ██║    ╚████╔╝ ",
    "██║     ██╔══██║██╔══██║   ██║     ╚██╔╝  ",
    "╚██████╗██║  ██║██║  ██║   ██║      ██║   ",
    " ╚═════╝╚═╝  ╚═╝╚═╝  ╚═╝   ╚═╝      ╚═╝   ",
];

/// Renders the Chaty wordmark colored with the active theme's accent tokens.
/// Automatically switches to a compact wordmark when the available area is too small.
pub fn logo_lines(theme: &Theme, max_width: u16, max_height: u16) -> Vec<Line<'static>> {
    if max_width < FULL_LOGO_WIDTH || max_height < FULL_LOGO_HEIGHT {
        return vec![Line::from(compact_logo_spans(theme))];
    }

    let block_style = Style::default()
        .fg(theme.primary)
        .add_modifier(Modifier::BOLD);
    let shade_style = Style::default().fg(theme.primary_hover);

    LOGO_ROWS
        .iter()
        .map(|row| colorize_logo_row(row, block_style, shade_style))
        .collect()
}

pub fn compact_logo_spans(theme: &Theme) -> Vec<Span<'static>> {
    vec![
        Span::styled("◆ ", Style::default().fg(theme.primary_hover)),
        Span::styled(
            "CHATY",
            Style::default()
                .fg(theme.primary)
                .add_modifier(Modifier::BOLD),
        ),
    ]
}

fn colorize_logo_row(row: &str, block_style: Style, shade_style: Style) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut buf = String::new();
    let mut current_is_block: Option<bool> = None;

    for ch in row.chars() {
        let is_block = ch == '█';
        match current_is_block {
            Some(prev) if prev == is_block => buf.push(ch),
            Some(prev) => {
                let style = if prev { block_style } else { shade_style };
                spans.push(Span::styled(std::mem::take(&mut buf), style));
                buf.push(ch);
                current_is_block = Some(is_block);
            }
            None => {
                buf.push(ch);
                current_is_block = Some(is_block);
            }
        }
    }
    if let Some(prev) = current_is_block
        && !buf.is_empty()
    {
        let style = if prev { block_style } else { shade_style };
        spans.push(Span::styled(buf, style));
    }
    Line::from(spans)
}
