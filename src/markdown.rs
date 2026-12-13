use std::sync::OnceLock;

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use syntect::easy::HighlightLines;
use syntect::highlighting::ThemeSet;
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

use crate::domain::CodeBlockEntry;
use crate::theme::{EffectiveColorDepth, Theme};

fn syntax_set() -> &'static SyntaxSet {
    static SS: OnceLock<SyntaxSet> = OnceLock::new();
    SS.get_or_init(SyntaxSet::load_defaults_newlines)
}

fn theme_set() -> &'static ThemeSet {
    static TS: OnceLock<ThemeSet> = OnceLock::new();
    TS.get_or_init(ThemeSet::load_defaults)
}

pub struct CodeBlockRenderMeta {
    pub block_index: usize,
    pub header_line_idx: usize,
    pub copy_btn_col_start: usize,
    pub copy_btn_col_end: usize,
}

pub struct RenderedMarkdown {
    pub lines: Vec<Line<'static>>,
    pub code_blocks: Vec<CodeBlockEntry>,
    pub code_block_headers: Vec<CodeBlockRenderMeta>,
}

pub fn extract_code_blocks(message_id: &str, markdown: &str) -> Vec<CodeBlockEntry> {
    let mut blocks = Vec::new();
    let mut in_code = false;
    let mut lang = String::new();
    let mut buf = String::new();
    let mut idx = 0usize;

    let parser = Parser::new_ext(
        markdown,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
    );

    for event in parser {
        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                in_code = true;
                lang = match kind {
                    CodeBlockKind::Fenced(l) => {
                        l.split_whitespace().next().unwrap_or("").to_string()
                    }
                    CodeBlockKind::Indented => String::new(),
                };
                buf.clear();
            }
            Event::Text(t) if in_code => {
                buf.push_str(&t);
            }
            Event::End(TagEnd::CodeBlock) if in_code => {
                in_code = false;
                let code = buf.trim_end_matches('\n').to_string();
                blocks.push(CodeBlockEntry {
                    message_id: message_id.to_string(),
                    block_index: idx,
                    language: if lang.is_empty() {
                        "text".to_string()
                    } else {
                        lang.clone()
                    },
                    code,
                });
                idx += 1;
            }
            _ => {}
        }
    }
    blocks
}

pub fn markdown_to_plain_text(markdown: &str) -> String {
    let mut out = String::new();
    let mut in_code = false;
    let parser = Parser::new_ext(
        markdown,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
    );

    for event in parser {
        match event {
            Event::Start(Tag::CodeBlock(_)) => {
                in_code = true;
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code = false;
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            Event::Start(Tag::Item) => {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str("- ");
            }
            Event::Text(t) => out.push_str(&t),
            Event::Code(c) => out.push_str(&c),
            Event::SoftBreak => out.push(if in_code { '\n' } else { ' ' }),
            Event::HardBreak => out.push('\n'),
            Event::End(TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::BlockQuote(_)) => {
                if !out.ends_with("\n\n") {
                    out.push_str("\n\n");
                }
            }
            Event::TaskListMarker(checked) => {
                out.push_str(if checked { "[x] " } else { "[ ] " });
            }
            _ => {}
        }
    }
    out.trim().to_string()
}

pub fn render_markdown(
    message_id: &str,
    markdown: &str,
    theme: &Theme,
    depth: EffectiveColorDepth,
    max_width: usize,
    focused_code_idx: Option<usize>,
) -> RenderedMarkdown {
    let max_w = max_width.max(24);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut current_spans: Vec<Span<'static>> = Vec::new();
    let mut code_blocks = Vec::new();
    let mut code_block_headers = Vec::new();

    let mut bold = false;
    let mut italic = false;
    let mut strike = false;
    let mut in_blockquote = false;
    let mut in_heading: Option<HeadingLevel> = None;
    let mut in_code_block = false;
    let mut code_lang = String::new();
    let mut code_buf = String::new();
    let mut list_stack: Vec<Option<u64>> = Vec::new();
    let mut in_table_row = false;
    let mut table_cells: Vec<String> = Vec::new();
    let mut cur_cell = String::new();
    let mut in_table_cell = false;

    let parser = Parser::new_ext(
        markdown,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
    );

    let flush_spans = |spans: &mut Vec<Span<'static>>, out: &mut Vec<Line<'static>>| {
        if !spans.is_empty() {
            let taken = std::mem::take(spans);
            wrap_spans_into_lines(taken, max_w, out);
        }
    };

    for event in parser {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                flush_spans(&mut current_spans, &mut lines);
                in_heading = Some(level);
            }
            Event::End(TagEnd::Heading(_)) => {
                flush_spans(&mut current_spans, &mut lines);
                lines.push(Line::default());
                in_heading = None;
            }
            Event::Start(Tag::Paragraph) => {}
            Event::End(TagEnd::Paragraph) => {
                flush_spans(&mut current_spans, &mut lines);
                if list_stack.is_empty() {
                    lines.push(Line::default());
                }
            }
            Event::Start(Tag::BlockQuote(_)) => {
                flush_spans(&mut current_spans, &mut lines);
                in_blockquote = true;
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                flush_spans(&mut current_spans, &mut lines);
                in_blockquote = false;
                lines.push(Line::default());
            }
            Event::Start(Tag::List(first)) => {
                flush_spans(&mut current_spans, &mut lines);
                list_stack.push(first);
            }
            Event::End(TagEnd::List(_)) => {
                flush_spans(&mut current_spans, &mut lines);
                list_stack.pop();
                if list_stack.is_empty() {
                    lines.push(Line::default());
                }
            }
            Event::Start(Tag::Item) => {
                flush_spans(&mut current_spans, &mut lines);
                let indent = "  ".repeat(list_stack.len().saturating_sub(1));
                let bullet = match list_stack.last_mut() {
                    Some(Some(n)) => {
                        let s = format!("{indent}{n}. ");
                        *n += 1;
                        s
                    }
                    _ => format!("{indent}• "),
                };
                current_spans.push(Span::styled(bullet, Style::default().fg(theme.primary)));
            }
            Event::End(TagEnd::Item) => {
                flush_spans(&mut current_spans, &mut lines);
            }
            Event::Start(Tag::Emphasis) => italic = true,
            Event::End(TagEnd::Emphasis) => italic = false,
            Event::Start(Tag::Strong) => bold = true,
            Event::End(TagEnd::Strong) => bold = false,
            Event::Start(Tag::Strikethrough) => strike = true,
            Event::End(TagEnd::Strikethrough) => strike = false,
            Event::Start(Tag::Link { dest_url, .. }) => {
                let _ = dest_url;
            }
            Event::End(TagEnd::Link) => {}
            Event::Start(Tag::CodeBlock(kind)) => {
                flush_spans(&mut current_spans, &mut lines);
                in_code_block = true;
                code_lang = match kind {
                    CodeBlockKind::Fenced(l) => {
                        l.split_whitespace().next().unwrap_or("").to_string()
                    }
                    CodeBlockKind::Indented => String::new(),
                };
                code_buf.clear();
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code_block = false;
                let idx = code_blocks.len();
                let clean_code = code_buf.trim_end_matches('\n').to_string();
                let lang_label = if code_lang.is_empty() {
                    "text".to_string()
                } else {
                    code_lang.clone()
                };
                let is_focused = focused_code_idx == Some(idx);

                let block_w = max_w.max(24);
                let left_text = format!(" ┌─ {lang_label} ");
                let copy_label = if is_focused {
                    " ⧉ Copy * "
                } else {
                    " ⧉ Copy "
                };
                let left_w = unicode_width::UnicodeWidthStr::width(left_text.as_str());
                let copy_w = unicode_width::UnicodeWidthStr::width(copy_label);
                let fill_w = block_w.saturating_sub(left_w + copy_w);
                let fill_bar = "─".repeat(fill_w);

                let border_fg = if is_focused {
                    theme.primary
                } else {
                    theme.border
                };
                let copy_style = if is_focused {
                    Style::default()
                        .fg(theme.background)
                        .bg(theme.primary)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                        .fg(theme.primary)
                        .bg(theme.surface_elevated)
                        .add_modifier(Modifier::BOLD)
                };

                let header_line_idx = lines.len();
                lines.push(Line::from(vec![
                    Span::styled(
                        left_text,
                        Style::default()
                            .fg(if is_focused {
                                theme.primary
                            } else {
                                theme.text_secondary
                            })
                            .bg(theme.code_background)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        fill_bar,
                        Style::default().fg(border_fg).bg(theme.code_background),
                    ),
                    Span::styled(copy_label, copy_style),
                ]));

                let copy_btn_col_start = left_w + fill_w;
                let copy_btn_col_end = copy_btn_col_start + copy_w;
                code_block_headers.push(CodeBlockRenderMeta {
                    block_index: idx,
                    header_line_idx,
                    copy_btn_col_start,
                    copy_btn_col_end,
                });

                render_highlighted_code(
                    &clean_code,
                    &lang_label,
                    theme,
                    depth,
                    block_w,
                    is_focused,
                    &mut lines,
                );

                let bottom_bar = format!(" └{}", "─".repeat(block_w.saturating_sub(2)));
                lines.push(Line::from(Span::styled(
                    bottom_bar,
                    Style::default().fg(border_fg).bg(theme.code_background),
                )));
                lines.push(Line::default());

                code_blocks.push(CodeBlockEntry {
                    message_id: message_id.to_string(),
                    block_index: idx,
                    language: lang_label,
                    code: clean_code,
                });
            }
            Event::Start(Tag::Table(_)) => {
                flush_spans(&mut current_spans, &mut lines);
            }
            Event::End(TagEnd::Table) => {
                lines.push(Line::default());
            }
            Event::Start(Tag::TableRow | Tag::TableHead) => {
                in_table_row = true;
                table_cells.clear();
            }
            Event::End(TagEnd::TableRow | TagEnd::TableHead) => {
                in_table_row = false;
                let row_str = format!("│ {} │", table_cells.join(" │ "));
                lines.push(Line::from(Span::styled(
                    row_str,
                    Style::default().fg(theme.text_secondary),
                )));
            }
            Event::Start(Tag::TableCell) => {
                in_table_cell = true;
                cur_cell.clear();
            }
            Event::End(TagEnd::TableCell) => {
                in_table_cell = false;
                table_cells.push(cur_cell.trim().to_string());
            }
            Event::TaskListMarker(checked) => {
                current_spans.push(Span::styled(
                    if checked { "[x] " } else { "[ ] " },
                    Style::default().fg(if checked {
                        theme.success
                    } else {
                        theme.text_muted
                    }),
                ));
            }
            Event::Rule => {
                flush_spans(&mut current_spans, &mut lines);
                lines.push(Line::from(Span::styled(
                    "─".repeat(max_w.min(60)),
                    Style::default().fg(theme.border),
                )));
                lines.push(Line::default());
            }
            Event::Code(c) => {
                if in_table_cell {
                    cur_cell.push_str(&c);
                } else {
                    current_spans.push(Span::styled(
                        format!(" {c} "),
                        Style::default().fg(theme.info).bg(theme.code_background),
                    ));
                }
            }
            Event::Text(t) => {
                if in_code_block {
                    code_buf.push_str(&t);
                } else if in_table_cell {
                    cur_cell.push_str(&t);
                } else {
                    let mut style = Style::default().fg(if in_blockquote {
                        theme.text_secondary
                    } else {
                        theme.text_primary
                    });
                    if let Some(lvl) = in_heading {
                        style = Style::default()
                            .fg(match lvl {
                                HeadingLevel::H1 => theme.primary,
                                HeadingLevel::H2 => theme.info,
                                _ => theme.text_primary,
                            })
                            .add_modifier(Modifier::BOLD);
                    }
                    if bold {
                        style = style.add_modifier(Modifier::BOLD);
                    }
                    if italic {
                        style = style.add_modifier(Modifier::ITALIC);
                    }
                    if strike {
                        style = style.add_modifier(Modifier::CROSSED_OUT);
                    }
                    if in_blockquote && current_spans.is_empty() {
                        current_spans.push(Span::styled("▎ ", Style::default().fg(theme.primary)));
                    }
                    current_spans.push(Span::styled(t.to_string(), style));
                }
            }
            Event::SoftBreak => {
                if in_code_block {
                    code_buf.push('\n');
                } else if in_table_cell {
                    cur_cell.push(' ');
                } else {
                    current_spans.push(Span::raw(" "));
                }
            }
            Event::HardBreak => {
                if in_code_block {
                    code_buf.push('\n');
                } else {
                    flush_spans(&mut current_spans, &mut lines);
                }
            }
            _ => {
                let _ = in_table_row;
            }
        }
    }

    flush_spans(&mut current_spans, &mut lines);
    while lines.last().is_some_and(|l| l.spans.is_empty()) {
        lines.pop();
    }

    RenderedMarkdown {
        lines,
        code_blocks,
        code_block_headers,
    }
}

fn render_highlighted_code(
    code: &str,
    lang: &str,
    theme: &Theme,
    depth: EffectiveColorDepth,
    max_width: usize,
    focused: bool,
    out: &mut Vec<Line<'static>>,
) {
    let ss = syntax_set();
    let ts = theme_set();
    let syn = ss
        .find_syntax_by_token(lang)
        .unwrap_or_else(|| ss.find_syntax_plain_text());
    let syn_theme = ts
        .themes
        .get("base16-ocean.dark")
        .or_else(|| ts.themes.values().next());
    let border_fg = if focused { theme.primary } else { theme.border };

    if let (Some(st), false) = (syn_theme, depth == EffectiveColorDepth::NoColor) {
        let mut h = HighlightLines::new(syn, st);
        for line in LinesWithEndings::from(code) {
            let trimmed_nl = line.trim_end_matches(&['\n', '\r'][..]);
            if let Ok(ranges) = h.highlight_line(line, ss) {
                let mut spans = vec![Span::styled(
                    " │ ",
                    Style::default().fg(border_fg).bg(theme.code_background),
                )];
                let mut used_w = 3usize;
                for (style, text) in ranges {
                    let clean = text.trim_end_matches(&['\n', '\r'][..]);
                    if clean.is_empty() {
                        continue;
                    }
                    let fg = match depth {
                        EffectiveColorDepth::Truecolor => {
                            Color::Rgb(style.foreground.r, style.foreground.g, style.foreground.b)
                        }
                        _ => theme.text_primary,
                    };
                    used_w += unicode_width::UnicodeWidthStr::width(clean);
                    spans.push(Span::styled(
                        clean.to_string(),
                        Style::default().fg(fg).bg(theme.code_background),
                    ));
                }
                if used_w < max_width {
                    spans.push(Span::styled(
                        " ".repeat(max_width - used_w),
                        Style::default().bg(theme.code_background),
                    ));
                }
                out.push(Line::from(spans));
            } else {
                let text = format!(" │ {trimmed_nl}");
                let w = unicode_width::UnicodeWidthStr::width(text.as_str());
                let pad = if w < max_width {
                    " ".repeat(max_width - w)
                } else {
                    String::new()
                };
                out.push(Line::from(Span::styled(
                    format!("{text}{pad}"),
                    Style::default()
                        .fg(theme.text_primary)
                        .bg(theme.code_background),
                )));
            }
        }
    } else {
        for line in code.lines() {
            let clipped: String = line.chars().take(max_width.saturating_sub(4)).collect();
            let text = format!(" │ {clipped}");
            let w = unicode_width::UnicodeWidthStr::width(text.as_str());
            let pad = if w < max_width {
                " ".repeat(max_width - w)
            } else {
                String::new()
            };
            out.push(Line::from(Span::styled(
                format!("{text}{pad}"),
                Style::default()
                    .fg(theme.text_primary)
                    .bg(theme.code_background),
            )));
        }
    }
}

fn wrap_spans_into_lines(
    spans: Vec<Span<'static>>,
    max_width: usize,
    out: &mut Vec<Line<'static>>,
) {
    let mut cur_line: Vec<Span<'static>> = Vec::new();
    let mut cur_width = 0usize;

    for span in spans {
        let style = span.style;
        let text = span.content.into_owned();
        for token in text.split_inclusive(' ') {
            let tok_len = unicode_width::UnicodeWidthStr::width(token);
            if cur_width > 0 && cur_width + tok_len > max_width {
                out.push(Line::from(std::mem::take(&mut cur_line)));
                cur_width = 0;
            }
            cur_line.push(Span::styled(token.to_string(), style));
            cur_width += tok_len;
        }
    }
    if !cur_line.is_empty() {
        out.push(Line::from(cur_line));
    }
}
