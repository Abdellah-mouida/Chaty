#[derive(Debug, Clone)]
pub struct Composer {
    pub lines: Vec<String>,
    pub cursor_row: usize,
    pub cursor_col: usize, // byte offset within lines[cursor_row]
    pub history: Vec<String>,
    pub history_idx: Option<usize>,
    pub draft_backup: String,
}

impl Default for Composer {
    fn default() -> Self {
        Self::new()
    }
}

impl Composer {
    pub fn new() -> Self {
        Self {
            lines: vec![String::new()],
            cursor_row: 0,
            cursor_col: 0,
            history: Vec::new(),
            history_idx: None,
            draft_backup: String::new(),
        }
    }

    pub fn is_slash_mode(&self) -> bool {
        self.lines.len() == 1 && self.lines[0].starts_with('/')
    }

    pub fn slash_query(&self) -> &str {
        if self.is_slash_mode() {
            &self.lines[0]
        } else {
            ""
        }
    }

    pub fn is_empty(&self) -> bool {
        self.lines.len() == 1 && self.lines[0].is_empty()
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    pub fn set_text(&mut self, text: &str) {
        let split: Vec<String> = text.split('\n').map(|s| s.to_string()).collect();
        self.lines = if split.is_empty() {
            vec![String::new()]
        } else {
            split
        };
        self.cursor_row = self.lines.len() - 1;
        self.cursor_col = self.lines[self.cursor_row].len();
    }

    pub fn clear(&mut self) {
        self.lines = vec![String::new()];
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.history_idx = None;
    }

    pub fn submit(&mut self) -> Option<String> {
        let full = self.text();
        if full.trim().is_empty() {
            return None;
        }
        if self.history.last().is_none_or(|last| last != &full) {
            self.history.push(full.clone());
        }
        self.clear();
        Some(full)
    }

    pub fn insert_char(&mut self, c: char) {
        if c == '\n' {
            self.insert_newline();
            return;
        }
        let line = &mut self.lines[self.cursor_row];
        line.insert(self.cursor_col, c);
        self.cursor_col += c.len_utf8();
    }

    pub fn insert_str(&mut self, s: &str) {
        for c in s.chars() {
            if c == '\r' {
                continue;
            }
            self.insert_char(c);
        }
    }

    pub fn insert_newline(&mut self) {
        let rest = self.lines[self.cursor_row].split_off(self.cursor_col);
        self.cursor_row += 1;
        self.lines.insert(self.cursor_row, rest);
        self.cursor_col = 0;
    }

    pub fn backspace(&mut self) {
        if self.cursor_col > 0 {
            let line = &mut self.lines[self.cursor_row];
            let prev = prev_char_boundary(line, self.cursor_col);
            line.drain(prev..self.cursor_col);
            self.cursor_col = prev;
        } else if self.cursor_row > 0 {
            let current = self.lines.remove(self.cursor_row);
            self.cursor_row -= 1;
            let prev_len = self.lines[self.cursor_row].len();
            self.lines[self.cursor_row].push_str(&current);
            self.cursor_col = prev_len;
        }
    }

    pub fn delete(&mut self) {
        let line_len = self.lines[self.cursor_row].len();
        if self.cursor_col < line_len {
            let line = &mut self.lines[self.cursor_row];
            let next = next_char_boundary(line, self.cursor_col);
            line.drain(self.cursor_col..next);
        } else if self.cursor_row + 1 < self.lines.len() {
            let next_line = self.lines.remove(self.cursor_row + 1);
            self.lines[self.cursor_row].push_str(&next_line);
        }
    }

    pub fn move_left(&mut self) {
        if self.cursor_col > 0 {
            self.cursor_col = prev_char_boundary(&self.lines[self.cursor_row], self.cursor_col);
        } else if self.cursor_row > 0 {
            self.cursor_row -= 1;
            self.cursor_col = self.lines[self.cursor_row].len();
        }
    }

    pub fn move_right(&mut self) {
        let line_len = self.lines[self.cursor_row].len();
        if self.cursor_col < line_len {
            self.cursor_col = next_char_boundary(&self.lines[self.cursor_row], self.cursor_col);
        } else if self.cursor_row + 1 < self.lines.len() {
            self.cursor_row += 1;
            self.cursor_col = 0;
        }
    }

    pub fn move_up(&mut self) {
        if self.cursor_row > 0 {
            self.cursor_row -= 1;
            self.cursor_col = clamp_char_boundary(&self.lines[self.cursor_row], self.cursor_col);
        } else if !self.history.is_empty() {
            if self.history_idx.is_none() {
                self.draft_backup = self.text();
                self.history_idx = Some(self.history.len() - 1);
            } else if let Some(idx) = self.history_idx
                && idx > 0
            {
                self.history_idx = Some(idx - 1);
            }
            if let Some(idx) = self.history_idx {
                self.set_text(&self.history[idx].clone());
            }
        }
    }

    pub fn move_down(&mut self) {
        if self.cursor_row + 1 < self.lines.len() {
            self.cursor_row += 1;
            self.cursor_col = clamp_char_boundary(&self.lines[self.cursor_row], self.cursor_col);
        } else if let Some(idx) = self.history_idx {
            if idx + 1 < self.history.len() {
                self.history_idx = Some(idx + 1);
                self.set_text(&self.history[idx + 1].clone());
            } else {
                self.history_idx = None;
                let draft = self.draft_backup.clone();
                self.set_text(&draft);
            }
        }
    }

    pub fn move_home(&mut self) {
        self.cursor_col = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor_col = self.lines[self.cursor_row].len();
    }

    pub fn display_cursor_col(&self) -> usize {
        let prefix = &self.lines[self.cursor_row][..self.cursor_col];
        unicode_width::UnicodeWidthStr::width(prefix)
    }
}

fn prev_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.saturating_sub(1);
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn next_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx + 1;
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i.min(s.len())
}

fn clamp_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}
