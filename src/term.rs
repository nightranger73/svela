use crate::clipboard::GridPoint;
use crate::config::{KittyConfig, ThemePalette};
use crate::kitty::{KittyActionOutcome, KittyDirectStore};
use crate::sv_panel::PreviewCommand;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use base64::Engine as _;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const MAX_SCROLLBACK_LINES: usize = 5000;
const MAX_HYPERLINKS: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellColor {
    DefaultFg,
    DefaultBg,
    Ansi(u8),
    Rgb([u8; 3]),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnderlineStyle {
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HintTarget {
    Url(String),
    FilePath { path: PathBuf, line: Option<usize> },
    GitHash(String),
}

impl HintTarget {
    pub fn copy_text(&self) -> String {
        match self {
            Self::Url(u) => u.clone(),
            Self::FilePath { path, line: Some(l) } => format!("{}:{l}", path.display()),
            Self::FilePath { path, line: None } => path.display().to_string(),
            Self::GitHash(h) => h.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenHint {
    pub label: String,
    pub vis_row: usize,
    pub col_start: usize,
    pub col_end: usize,
    pub target: HintTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Underline,
    Bar,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClickedTarget {
    Url(String),
    FilePath { path: PathBuf, line: Option<usize> },
}

#[derive(Debug, Clone, Copy)]
pub struct Cell {
    pub ch: char,
    pub fg: CellColor,
    pub bg: Option<CellColor>,
    pub bold: bool,
    pub italic: bool,
    pub underline: UnderlineStyle,
    pub underline_color: Option<CellColor>,
    pub dim: bool,
    pub strikethrough: bool,
    pub hyperlink_id: Option<u32>,
    pub continuation: bool,
}

impl Cell {
    fn blank() -> Self {
        Self {
            ch: ' ',
            fg: CellColor::DefaultFg,
            bg: None,
            bold: false,
            italic: false,
            underline: UnderlineStyle::None,
            underline_color: None,
            dim: false,
            strikethrough: false,
            hyperlink_id: None,
            continuation: false,
        }
    }
}

#[derive(Default)]
pub struct FeedOutcome {
    pub sv_commands: Vec<PreviewCommand>,
    pub window_title: Option<String>,
    pub pty_replies: Vec<Vec<u8>>,
    pub osc52_copies: Vec<String>,
    pub command_finished: Option<(i32, Duration)>,
    pub evicted_scrollback_rows: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParserState {
    Ground,
    Escape,
    Csi,
    Osc,
    OscEsc,
    Apc,
    ApcEsc,
    Charset,
}

#[derive(Debug, Clone)]
struct ScrollbackRow {
    cells: Vec<Cell>,
    wrapped: bool,
}

struct SavedScreen {
    cells: Vec<Cell>,
    row_wrapped: Vec<bool>,
    cols: usize,
    rows: usize,
    cursor_x: usize,
    cursor_y: usize,
    scroll_top: usize,
    scroll_bottom: usize,
    pending_wrap: bool,
    origin_mode: bool,
    auto_wrap: bool,
}

struct SavedCursorState {
    x: usize,
    y: usize,
    fg: CellColor,
    bg: Option<CellColor>,
    bold: bool,
    italic: bool,
    underline: UnderlineStyle,
    underline_color: Option<CellColor>,
    dim: bool,
    strikethrough: bool,
    inverse: bool,
}

pub struct TerminalGrid {
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<Cell>,
    row_wrapped: Vec<bool>,
    dirty_rows: Vec<bool>,
    full_dirty: bool,
    scrollback: VecDeque<ScrollbackRow>,
    scroll_offset: usize,
    alt_screen: Option<SavedScreen>,
    scroll_top: usize,
    scroll_bottom: usize,
    origin_mode: bool,
    auto_wrap: bool,
    insert_mode: bool,
    pub cursor_x: usize,
    pub cursor_y: usize,
    pub cursor_visible: bool,
    pub cursor_shape: CursorShape,
    pub bracketed_paste: bool,
    pub app_cursor_keys: bool,
    pub mouse_mode: u16,
    pub mouse_sgr: bool,
    pub synchronized_output: bool,
    sync_started_at: Option<Instant>,
    kitty_kbd_stack: Vec<u8>,
    alt_kitty_kbd_stack: Vec<u8>,
    pub cwd: Option<PathBuf>,
    pending_wrap: bool,
    saved_cursor: SavedCursorState,
    last_char: char,
    palette: ThemePalette,
    cur_fg: CellColor,
    cur_bg: Option<CellColor>,
    cur_bold: bool,
    cur_italic: bool,
    cur_underline: UnderlineStyle,
    cur_underline_color: Option<CellColor>,
    cur_dim: bool,
    cur_strikethrough: bool,
    cur_inverse: bool,
    hyperlinks: HashMap<u32, String>,
    hyperlink_by_uri: HashMap<String, u32>,
    hyperlink_order: VecDeque<u32>,
    next_hyperlink_id: u32,
    cur_hyperlink: Option<u32>,
    prompt_rows: Vec<usize>,
    cmd_output_start: Option<usize>,
    last_output_range: Option<(usize, usize)>,
    cmd_started_at: Option<Instant>,
    state: ParserState,
    buf: Vec<u8>,
    utf8_buf: Vec<u8>,
}

impl TerminalGrid {
    pub fn new(cols: usize, rows: usize, palette: ThemePalette) -> Self {
        let cols = cols.max(10);
        let rows = rows.max(4);
        Self {
            cols,
            rows,
            cells: vec![Cell::blank(); cols * rows],
            row_wrapped: vec![false; rows],
            dirty_rows: vec![true; rows],
            full_dirty: true,
            scrollback: VecDeque::with_capacity(512),
            scroll_offset: 0,
            alt_screen: None,
            scroll_top: 0,
            scroll_bottom: rows.saturating_sub(1),
            origin_mode: false,
            auto_wrap: true,
            insert_mode: false,
            cursor_x: 0,
            cursor_y: 0,
            cursor_visible: true,
            cursor_shape: CursorShape::Block,
            bracketed_paste: false,
            app_cursor_keys: false,
            mouse_mode: 0,
            mouse_sgr: false,
            synchronized_output: false,
            sync_started_at: None,
            kitty_kbd_stack: Vec::new(),
            alt_kitty_kbd_stack: Vec::new(),
            cwd: None,
            pending_wrap: false,
            saved_cursor: SavedCursorState {
                x: 0,
                y: 0,
                fg: CellColor::DefaultFg,
                bg: None,
                bold: false,
                italic: false,
                underline: UnderlineStyle::None,
                underline_color: None,
                dim: false,
                strikethrough: false,
                inverse: false,
            },
            last_char: ' ',
            palette,
            cur_fg: CellColor::DefaultFg,
            cur_bg: None,
            cur_bold: false,
            cur_italic: false,
            cur_underline: UnderlineStyle::None,
            cur_underline_color: None,
            cur_dim: false,
            cur_strikethrough: false,
            cur_inverse: false,
            hyperlinks: HashMap::new(),
            hyperlink_by_uri: HashMap::new(),
            hyperlink_order: VecDeque::new(),
            next_hyperlink_id: 1,
            cur_hyperlink: None,
            prompt_rows: Vec::new(),
            cmd_output_start: None,
            last_output_range: None,
            cmd_started_at: None,
            state: ParserState::Ground,
            buf: Vec::with_capacity(256),
            utf8_buf: Vec::with_capacity(4),
        }
    }

    pub fn set_palette(&mut self, palette: ThemePalette) {
        self.palette = palette;
        self.mark_all_dirty();
    }

    pub fn is_full_dirty(&self) -> bool {
        self.full_dirty
    }

    pub fn dirty_rows(&self) -> &[bool] {
        &self.dirty_rows
    }

    pub fn mark_all_dirty(&mut self) {
        self.full_dirty = true;
        self.dirty_rows.fill(true);
    }

    pub fn clear_dirty(&mut self) {
        self.full_dirty = false;
        self.dirty_rows.fill(false);
    }

    #[inline]
    fn mark_row_dirty(&mut self, row: usize) {
        if let Some(slot) = self.dirty_rows.get_mut(row) {
            *slot = true;
        }
    }

    #[inline]
    fn mark_rows_dirty(&mut self, start: usize, end_inclusive: usize) {
        let hi = end_inclusive.min(self.dirty_rows.len().saturating_sub(1));
        self.dirty_rows[start..=hi].fill(true);
    }

    pub fn kitty_keyboard_flags(&self) -> u8 {
        if self.in_alt_screen() {
            self.alt_kitty_kbd_stack.last().copied().unwrap_or(0)
        } else {
            self.kitty_kbd_stack.last().copied().unwrap_or(0)
        }
    }

    fn active_kitty_kbd_stack_mut(&mut self) -> &mut Vec<u8> {
        if self.in_alt_screen() {
            &mut self.alt_kitty_kbd_stack
        } else {
            &mut self.kitty_kbd_stack
        }
    }

    /// Returns true while DEC mode 2026 synchronized output is active (auto-expires after 120ms safety timeout).
    pub fn is_sync_output_active(&mut self) -> bool {
        if !self.synchronized_output {
            return false;
        }
        if let Some(started) = self.sync_started_at {
            if started.elapsed() >= Duration::from_millis(120) {
                self.synchronized_output = false;
                self.sync_started_at = None;
                return false;
            }
        }
        true
    }

    pub fn resolve_color(&self, color: CellColor) -> [u8; 3] {
        match color {
            CellColor::DefaultFg => self.palette.fg,
            CellColor::DefaultBg => self.palette.bg,
            CellColor::Ansi(idx) => self.ansi256(idx),
            CellColor::Rgb(rgb) => rgb,
        }
    }

    pub fn cell_fg(&self, cell: &Cell) -> [u8; 3] {
        self.resolve_color(cell.fg)
    }

    pub fn cell_bg(&self, cell: &Cell) -> Option<[u8; 3]> {
        cell.bg.map(|c| self.resolve_color(c))
    }

    pub fn cell_underline_color(&self, cell: &Cell) -> Option<[u8; 3]> {
        cell.underline_color.map(|c| self.resolve_color(c))
    }

    fn blank_cell(&self) -> Cell {
        let bg = if self.cur_inverse {
            Some(self.cur_fg)
        } else {
            self.cur_bg
        };
        Cell {
            ch: ' ',
            fg: CellColor::DefaultFg,
            bg,
            bold: false,
            italic: false,
            underline: UnderlineStyle::None,
            underline_color: None,
            dim: false,
            strikethrough: false,
            hyperlink_id: None,
            continuation: false,
        }
    }

    fn in_alt_screen(&self) -> bool {
        self.alt_screen.is_some()
    }

    pub fn is_alt_screen(&self) -> bool {
        self.in_alt_screen()
    }

    pub fn scroll_offset(&self) -> usize {
        if self.in_alt_screen() {
            0
        } else {
            self.scroll_offset.min(self.scrollback.len())
        }
    }

    pub fn scrollback_len(&self) -> usize {
        self.scrollback.len()
    }

    pub fn scroll_view(&mut self, delta_lines: isize) {
        if self.in_alt_screen() {
            return;
        }
        let prev = self.scroll_offset;
        let max_off = self.scrollback.len();
        if delta_lines >= 0 {
            self.scroll_offset = self
                .scroll_offset
                .saturating_add(delta_lines as usize)
                .min(max_off);
        } else {
            self.scroll_offset = self
                .scroll_offset
                .saturating_sub(delta_lines.unsigned_abs());
        }
        if self.scroll_offset != prev {
            self.mark_all_dirty();
        }
    }

    pub fn scroll_to_bottom(&mut self) {
        if self.scroll_offset != 0 {
            self.scroll_offset = 0;
            self.mark_all_dirty();
        }
    }

    pub fn scroll_to_abs_row(&mut self, abs_row: usize) {
        if self.in_alt_screen() {
            return;
        }
        let prev = self.scroll_offset;
        let hist_len = self.scrollback.len();
        let target_top = abs_row.saturating_sub(self.rows / 3);
        if target_top >= hist_len {
            self.scroll_offset = 0;
        } else {
            self.scroll_offset = (hist_len - target_top).min(hist_len);
        }
        if self.scroll_offset != prev {
            self.mark_all_dirty();
        }
    }

    pub fn jump_prompt(&mut self, dir: isize) -> bool {
        if self.in_alt_screen() || self.prompt_rows.is_empty() {
            return false;
        }
        let cur_top = self.visible_to_abs_row(0);
        if dir < 0 {
            if let Some(&prev) = self.prompt_rows.iter().rev().find(|&&r| r < cur_top) {
                let hist_len = self.scrollback.len();
                self.scroll_offset = hist_len.saturating_sub(prev).min(hist_len);
                self.mark_all_dirty();
                return true;
            }
        } else if dir > 0 {
            if let Some(&next) = self.prompt_rows.iter().find(|&&r| r > cur_top) {
                let hist_len = self.scrollback.len();
                self.scroll_offset = hist_len.saturating_sub(next).min(hist_len);
                self.mark_all_dirty();
                return true;
            } else if self.scroll_offset > 0 {
                self.scroll_offset = 0;
                self.mark_all_dirty();
                return true;
            }
        }
        false
    }

    pub fn last_command_output(&self) -> Option<String> {
        if let Some((start, end)) = self.last_output_range {
            if start <= end {
                let text = self.extract_selection(
                    GridPoint { row: start, col: 0 },
                    GridPoint {
                        row: end,
                        col: self.cols.saturating_sub(1),
                    },
                );
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        // Fallback when shell has not emitted OSC 133 hooks: grab recent non-empty buffer
        let total = self.total_abs_rows();
        let end = total.saturating_sub(1);
        let start = end.saturating_sub(80);
        let text = self.extract_selection(
            GridPoint { row: start, col: 0 },
            GridPoint {
                row: end,
                col: self.cols.saturating_sub(1),
            },
        );
        let trimmed = text.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    pub fn visible_to_abs_row(&self, vis_row: usize) -> usize {
        if self.in_alt_screen() {
            return vis_row;
        }
        let hist_len = self.scrollback.len();
        let offset = self.scroll_offset.min(hist_len);
        hist_len + vis_row - offset
    }

    fn current_abs_row(&self) -> usize {
        if self.in_alt_screen() {
            self.cursor_y
        } else {
            self.scrollback.len() + self.cursor_y
        }
    }

    fn total_abs_rows(&self) -> usize {
        if self.in_alt_screen() {
            self.rows
        } else {
            self.scrollback.len() + self.rows
        }
    }

    fn abs_cell(&self, abs_row: usize, col: usize) -> Option<Cell> {
        let hist_len = if self.in_alt_screen() {
            0
        } else {
            self.scrollback.len()
        };
        if !self.in_alt_screen() && abs_row < hist_len {
            self.scrollback
                .get(abs_row)
                .and_then(|r| r.cells.get(col).copied())
        } else {
            let grid_r = abs_row.saturating_sub(hist_len);
            if grid_r < self.rows && col < self.cols {
                self.cells.get(grid_r * self.cols + col).copied()
            } else {
                None
            }
        }
    }

    fn abs_row_chars(&self, abs_row: usize) -> Vec<char> {
        let mut chars = Vec::with_capacity(self.cols);
        for col in 0..self.cols {
            let ch = self
                .abs_cell(abs_row, col)
                .map(|c| if c.ch == '\0' { ' ' } else { c.ch })
                .unwrap_or(' ');
            chars.push(ch);
        }
        chars
    }

    pub fn word_bounds_at(&self, abs_row: usize, col: usize) -> (usize, usize) {
        let chars = self.abs_row_chars(abs_row);
        if chars.is_empty() {
            return (0, 0);
        }
        let c = col.min(chars.len().saturating_sub(1));
        let is_word = |ch: char| {
            ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/' | ':' | '~' | '@' | '%')
        };
        if !is_word(chars[c]) {
            return (c, c);
        }
        let mut start = c;
        while start > 0 && is_word(chars[start - 1]) {
            start -= 1;
        }
        let mut end = c;
        while end + 1 < chars.len() && is_word(chars[end + 1]) {
            end += 1;
        }
        (start, end)
    }

    pub fn line_bounds_at(&self, abs_row: usize) -> (usize, usize) {
        let chars = self.abs_row_chars(abs_row);
        let mut end = chars.len().saturating_sub(1);
        while end > 0 && chars[end] == ' ' {
            end -= 1;
        }
        (0, end)
    }

    pub fn hyperlink_url(&self, id: u32) -> Option<&str> {
        self.hyperlinks.get(&id).map(String::as_str)
    }

    pub fn url_or_path_at(&self, abs_row: usize, col: usize) -> Option<ClickedTarget> {
        if let Some(cell) = self.abs_cell(abs_row, col) {
            if let Some(id) = cell.hyperlink_id {
                if let Some(uri) = self.hyperlink_url(id) {
                    return Some(ClickedTarget::Url(uri.to_string()));
                }
            }
        }
        let chars = self.abs_row_chars(abs_row);
        if col >= chars.len() || chars[col].is_whitespace() {
            return None;
        }
        let is_delim = |ch: char| {
            ch.is_whitespace()
                || matches!(ch, '"' | '\'' | '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}')
        };
        if is_delim(chars[col]) {
            return None;
        }
        let mut start = col;
        while start > 0 && !is_delim(chars[start - 1]) {
            start -= 1;
        }
        let mut end = col;
        while end + 1 < chars.len() && !is_delim(chars[end + 1]) {
            end += 1;
        }
        let raw: String = chars[start..=end].iter().collect();
        let trimmed = raw.trim_end_matches(['.', ',', ';', '!', '?']);
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return Some(ClickedTarget::Url(trimmed.to_string()));
        }

        // Parse optional path:line or path:line:col
        let (path_part, line) = parse_path_and_line(trimmed);
        if path_part.is_empty() {
            return None;
        }
        let expanded = if let Some(rest) = path_part.strip_prefix("~/") {
            std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join(rest))
                .unwrap_or_else(|| PathBuf::from(path_part))
        } else {
            PathBuf::from(path_part)
        };
        let candidate = if expanded.is_absolute() {
            expanded
        } else if let Some(cwd) = &self.cwd {
            cwd.join(&expanded)
        } else if let Ok(cur) = std::env::current_dir() {
            cur.join(&expanded)
        } else {
            expanded
        };
        if candidate.is_file() {
            return Some(ClickedTarget::FilePath {
                path: candidate,
                line,
            });
        }
        None
    }

    /// Scans visible screen rows for URLs, OSC 8 links, existing file paths (`file:line`),
    /// and git commit hashes, returning keyboard-selectable Quick Hints with home-row labels.
    pub fn collect_visible_hints(&self) -> Vec<ScreenHint> {
        let mut raw_hints: Vec<(usize, usize, usize, HintTarget)> = Vec::new();
        let is_delim = |ch: char| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    '"' | '\'' | '`' | '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
                )
        };

        for vis_row in 0..self.rows {
            let abs_row = self.visible_to_abs_row(vis_row);
            let chars = self.abs_row_chars(abs_row);

            // 1. Collect OSC 8 hyperlink spans first
            let mut osc_covered = vec![false; self.cols];
            let mut col = 0;
            while col < self.cols {
                if let Some(cell) = self.abs_cell(abs_row, col) {
                    if let Some(id) = cell.hyperlink_id {
                        if let Some(uri) = self.hyperlink_url(id) {
                            let start = col;
                            while col + 1 < self.cols
                                && self
                                    .abs_cell(abs_row, col + 1)
                                    .and_then(|c| c.hyperlink_id)
                                    == Some(id)
                            {
                                col += 1;
                            }
                            for flag in &mut osc_covered[start..=col] {
                                *flag = true;
                            }
                            raw_hints.push((
                                vis_row,
                                start,
                                col,
                                HintTarget::Url(uri.to_string()),
                            ));
                        }
                    }
                }
                col += 1;
            }

            // 2. Scan delimited tokens for URLs, local file[:line] paths, and git commit hashes
            let mut c = 0;
            while c < chars.len() {
                if is_delim(chars[c]) || osc_covered[c] {
                    c += 1;
                    continue;
                }
                let start = c;
                while c < chars.len() && !is_delim(chars[c]) && !osc_covered[c] {
                    c += 1;
                }
                let end_raw = c - 1;
                let token: String = chars[start..=end_raw].iter().collect();
                let trimmed = token.trim_end_matches(['.', ',', ';', '!', '?', ':']);
                if trimmed.is_empty() {
                    continue;
                }
                let trimmed_len = trimmed.chars().count();
                let end = start + trimmed_len.saturating_sub(1);

                if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                    raw_hints.push((vis_row, start, end, HintTarget::Url(trimmed.to_string())));
                    continue;
                }

                // Local file path (optional :line or :line:col)
                let (path_part, line) = parse_path_and_line(trimmed);
                if !path_part.is_empty()
                    && (path_part.contains('/') || path_part.contains('.') || line.is_some())
                {
                    let expanded = if let Some(rest) = path_part.strip_prefix("~/") {
                        std::env::var_os("HOME")
                            .map(|h| PathBuf::from(h).join(rest))
                            .unwrap_or_else(|| PathBuf::from(path_part))
                    } else {
                        PathBuf::from(path_part)
                    };
                    let candidate = if expanded.is_absolute() {
                        expanded
                    } else if let Some(cwd) = &self.cwd {
                        cwd.join(&expanded)
                    } else if let Ok(cur) = std::env::current_dir() {
                        cur.join(&expanded)
                    } else {
                        expanded
                    };
                    if candidate.is_file() {
                        raw_hints.push((
                            vis_row,
                            start,
                            end,
                            HintTarget::FilePath {
                                path: candidate,
                                line,
                            },
                        ));
                        continue;
                    }
                }

                // Git commit SHA (7..=40 lowercase hex chars with both a digit and a..=f)
                if is_git_commit_hash(trimmed) {
                    raw_hints.push((
                        vis_row,
                        start,
                        end,
                        HintTarget::GitHash(trimmed.to_string()),
                    ));
                }
            }
        }

        let labels = generate_hint_labels(raw_hints.len());
        raw_hints
            .into_iter()
            .zip(labels)
            .map(|((vis_row, col_start, col_end, target), label)| ScreenHint {
                label,
                vis_row,
                col_start,
                col_end,
                target,
            })
            .collect()
    }

    /// Case-insensitive scrollback + live screen search. Returns (abs_row, col_start, col_end_inclusive).
    pub fn search_matches(&self, query: &str) -> Vec<(usize, usize, usize)> {
        let q: Vec<char> = query.to_lowercase().chars().collect();
        if q.is_empty() {
            return Vec::new();
        }
        let mut results = Vec::new();
        let total = self.total_abs_rows();
        for abs_row in 0..total {
            let row_chars: Vec<char> = self
                .abs_row_chars(abs_row)
                .into_iter()
                .map(|c| c.to_lowercase().next().unwrap_or(c))
                .collect();
            if row_chars.len() < q.len() {
                continue;
            }
            let mut c = 0;
            while c + q.len() <= row_chars.len() {
                if row_chars[c..c + q.len()] == q[..] {
                    results.push((abs_row, c, c + q.len() - 1));
                    c += q.len();
                    if results.len() >= 1000 {
                        return results;
                    }
                } else {
                    c += 1;
                }
            }
        }
        results
    }

    pub fn extract_selection(&self, start: GridPoint, end: GridPoint) -> String {
        let mut out_lines: Vec<String> = Vec::new();
        for abs_row in start.row..=end.row {
            let c_start = if abs_row == start.row { start.col } else { 0 };
            let c_end = if abs_row == end.row {
                end.col.min(self.cols.saturating_sub(1))
            } else {
                self.cols.saturating_sub(1)
            };
            if c_start > c_end {
                out_lines.push(String::new());
                continue;
            }
            let mut line = String::new();
            for col in c_start..=c_end {
                if let Some(c) = self.abs_cell(abs_row, col) {
                    if !c.continuation {
                        line.push(if c.ch == '\0' { ' ' } else { c.ch });
                    }
                }
            }
            out_lines.push(line.trim_end().to_string());
        }
        out_lines.join("\n")
    }

    pub fn visible_cell(&self, row: usize, col: usize) -> Cell {
        if self.in_alt_screen() {
            return self
                .cells
                .get(row * self.cols + col)
                .copied()
                .unwrap_or_else(Cell::blank);
        }
        let hist_len = self.scrollback.len();
        let offset = self.scroll_offset.min(hist_len);
        let virt = hist_len + row - offset;
        if virt < hist_len {
            self.scrollback
                .get(virt)
                .and_then(|line| line.cells.get(col).copied())
                .unwrap_or_else(Cell::blank)
        } else {
            let grid_r = virt - hist_len;
            self.cells
                .get(grid_r * self.cols + col)
                .copied()
                .unwrap_or_else(Cell::blank)
        }
    }

    pub fn resize(&mut self, new_cols: usize, new_rows: usize) {
        let new_cols = new_cols.max(10);
        let new_rows = new_rows.max(4);
        if new_cols == self.cols && new_rows == self.rows {
            return;
        }

        if self.in_alt_screen() {
            // Fullscreen TUI apps redraw on SIGWINCH; crop/pad alt screen directly
            let mut next = vec![Cell::blank(); new_cols * new_rows];
            let copy_rows = self.rows.min(new_rows);
            let copy_cols = self.cols.min(new_cols);
            for r in 0..copy_rows {
                for c in 0..copy_cols {
                    next[r * new_cols + c] = self.cells[r * self.cols + c];
                }
            }
            self.cols = new_cols;
            self.rows = new_rows;
            self.cells = next;
            self.row_wrapped = vec![false; new_rows];
            self.dirty_rows = vec![true; new_rows];
            self.full_dirty = true;
            self.scroll_top = 0;
            self.scroll_bottom = new_rows.saturating_sub(1);
            self.cursor_x = self.cursor_x.min(new_cols.saturating_sub(1));
            self.cursor_y = self.cursor_y.min(new_rows.saturating_sub(1));
            self.pending_wrap = false;
            return;
        }

        // Primary screen: reflow soft-wrapped scrollback + live rows to new_cols
        let mut all_phys: Vec<ScrollbackRow> = Vec::with_capacity(self.scrollback.len() + self.rows);
        while let Some(row) = self.scrollback.pop_front() {
            all_phys.push(row);
        }

        let last_used_live_row = (0..self.rows)
            .rev()
            .find(|&r| {
                let start = r * self.cols;
                self.cells[start..start + self.cols]
                    .iter()
                    .any(|c| !is_default_blank_cell(c))
            })
            .unwrap_or(0)
            .max(self.cursor_y);

        let cursor_phys_row = all_phys.len() + self.cursor_y;
        let cursor_phys_col = self.cursor_x;

        for r in 0..=last_used_live_row {
            let start = r * self.cols;
            let row_cells = self.cells[start..start + self.cols].to_vec();
            let wrapped = self.row_wrapped.get(r).copied().unwrap_or(false)
                && r < last_used_live_row;
            all_phys.push(ScrollbackRow {
                cells: row_cells,
                wrapped,
            });
        }

        // Join consecutive wrapped physical rows into logical lines, tracking cursor offset
        struct LogicalLine {
            cells: Vec<Cell>,
            cursor_offset: Option<usize>,
        }
        let mut logical_lines: Vec<LogicalLine> = Vec::new();
        let mut cur_cells: Vec<Cell> = Vec::new();
        let mut cur_cursor: Option<usize> = None;

        for (phys_idx, row) in all_phys.into_iter().enumerate() {
            let base_offset = cur_cells.len();
            if phys_idx == cursor_phys_row {
                cur_cursor = Some(base_offset + cursor_phys_col);
            }
            if row.wrapped {
                cur_cells.extend(row.cells);
            } else {
                // Trim trailing default blank cells on the final physical segment (keep up to cursor if on this line)
                let mut trimmed_len = row.cells.len();
                while trimmed_len > 0 && is_default_blank_cell(&row.cells[trimmed_len - 1]) {
                    trimmed_len -= 1;
                }
                if phys_idx == cursor_phys_row {
                    trimmed_len = trimmed_len.max(cursor_phys_col.min(row.cells.len()));
                }
                cur_cells.extend(row.cells.into_iter().take(trimmed_len));
                logical_lines.push(LogicalLine {
                    cells: std::mem::take(&mut cur_cells),
                    cursor_offset: cur_cursor.take(),
                });
            }
        }
        if !cur_cells.is_empty() || cur_cursor.is_some() {
            logical_lines.push(LogicalLine {
                cells: cur_cells,
                cursor_offset: cur_cursor,
            });
        }

        // Re-wrap each logical line to `new_cols`, remapping cursor (row, col)
        let mut reflowed: Vec<ScrollbackRow> = Vec::with_capacity(logical_lines.len());
        let mut new_cursor_abs_row = 0usize;
        let mut new_cursor_col = 0usize;
        let mut cursor_placed = false;

        for line in logical_lines {
            if line.cells.is_empty() {
                if line.cursor_offset.is_some() {
                    new_cursor_abs_row = reflowed.len();
                    new_cursor_col = 0;
                    cursor_placed = true;
                }
                reflowed.push(ScrollbackRow {
                    cells: vec![Cell::blank(); new_cols],
                    wrapped: false,
                });
                continue;
            }

            let mut row_buf: Vec<Cell> = Vec::with_capacity(new_cols);
            let mut i = 0usize;
            while i < line.cells.len() {
                let cell = line.cells[i];
                let is_wide = i + 1 < line.cells.len() && line.cells[i + 1].continuation;
                let step = if is_wide { 2 } else { 1 };

                if row_buf.len() + step > new_cols && !row_buf.is_empty() {
                    while row_buf.len() < new_cols {
                        row_buf.push(Cell::blank());
                    }
                    reflowed.push(ScrollbackRow {
                        cells: std::mem::replace(&mut row_buf, Vec::with_capacity(new_cols)),
                        wrapped: true,
                    });
                }

                if line.cursor_offset == Some(i) {
                    new_cursor_abs_row = reflowed.len();
                    new_cursor_col = row_buf.len().min(new_cols.saturating_sub(1));
                    cursor_placed = true;
                }

                row_buf.push(cell);
                if is_wide {
                    if line.cursor_offset == Some(i + 1) {
                        new_cursor_abs_row = reflowed.len();
                        new_cursor_col = row_buf.len().min(new_cols.saturating_sub(1));
                        cursor_placed = true;
                    }
                    row_buf.push(line.cells[i + 1]);
                }
                i += step;
            }

            if !cursor_placed {
                if let Some(off) = line.cursor_offset {
                    if off >= line.cells.len() {
                        if row_buf.len() >= new_cols {
                            reflowed.push(ScrollbackRow {
                                cells: std::mem::replace(&mut row_buf, Vec::with_capacity(new_cols)),
                                wrapped: true,
                            });
                            new_cursor_abs_row = reflowed.len();
                            new_cursor_col = 0;
                        } else {
                            new_cursor_abs_row = reflowed.len();
                            new_cursor_col = row_buf.len().min(new_cols.saturating_sub(1));
                        }
                        cursor_placed = true;
                    }
                }
            }

            while row_buf.len() < new_cols {
                row_buf.push(Cell::blank());
            }
            reflowed.push(ScrollbackRow {
                cells: row_buf,
                wrapped: false,
            });
        }

        // Split reflowed physical rows into scrollback + visible screen of `new_rows`
        let total = reflowed.len();
        let screen_start = total.saturating_sub(new_rows);
        let hist_keep_start = screen_start.saturating_sub(MAX_SCROLLBACK_LINES);

        let mut next_cells = vec![Cell::blank(); new_cols * new_rows];
        let mut next_wrapped = vec![false; new_rows];
        let mut next_scrollback = VecDeque::with_capacity(screen_start - hist_keep_start);

        for (idx, row) in reflowed.into_iter().enumerate() {
            if idx < hist_keep_start {
                continue;
            }
            if idx < screen_start {
                next_scrollback.push_back(row);
            } else {
                let r = idx - screen_start;
                if r < new_rows {
                    let dst = r * new_cols;
                    let len = row.cells.len().min(new_cols);
                    next_cells[dst..dst + len].copy_from_slice(&row.cells[..len]);
                    next_wrapped[r] = row.wrapped;
                }
            }
        }

        self.cols = new_cols;
        self.rows = new_rows;
        self.cells = next_cells;
        self.row_wrapped = next_wrapped;
        self.scrollback = next_scrollback;
        self.scroll_offset = self.scroll_offset.min(self.scrollback.len());
        self.scroll_top = 0;
        self.scroll_bottom = new_rows.saturating_sub(1);
        if cursor_placed {
            self.cursor_y = new_cursor_abs_row
                .saturating_sub(screen_start)
                .min(new_rows.saturating_sub(1));
            self.cursor_x = new_cursor_col.min(new_cols.saturating_sub(1));
        } else {
            self.cursor_x = self.cursor_x.min(new_cols.saturating_sub(1));
            self.cursor_y = self.cursor_y.min(new_rows.saturating_sub(1));
        }
        self.pending_wrap = false;
        self.dirty_rows = vec![true; new_rows];
        self.full_dirty = true;
    }

    fn enter_alt_screen(&mut self, save_cursor: bool) {
        if save_cursor {
            self.save_cursor();
        }
        if self.alt_screen.is_some() {
            return;
        }
        let saved = SavedScreen {
            cells: std::mem::replace(
                &mut self.cells,
                vec![Cell::blank(); self.cols * self.rows],
            ),
            row_wrapped: std::mem::replace(&mut self.row_wrapped, vec![false; self.rows]),
            cols: self.cols,
            rows: self.rows,
            cursor_x: self.cursor_x,
            cursor_y: self.cursor_y,
            scroll_top: self.scroll_top,
            scroll_bottom: self.scroll_bottom,
            pending_wrap: self.pending_wrap,
            origin_mode: self.origin_mode,
            auto_wrap: self.auto_wrap,
        };
        self.alt_screen = Some(saved);
        self.scroll_offset = 0;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows.saturating_sub(1);
        self.origin_mode = false;
        self.auto_wrap = true;
        self.cursor_x = 0;
        self.cursor_y = 0;
        self.pending_wrap = false;
        self.mark_all_dirty();
    }

    fn leave_alt_screen(&mut self, restore_cursor: bool, kitty: &mut KittyDirectStore) {
        kitty.clear_placements(true);
        self.alt_kitty_kbd_stack.clear();
        if let Some(saved) = self.alt_screen.take() {
            if saved.cols == self.cols && saved.rows == self.rows {
                self.cells = saved.cells;
                self.row_wrapped = saved.row_wrapped;
                self.cursor_x = saved.cursor_x.min(self.cols.saturating_sub(1));
                self.cursor_y = saved.cursor_y.min(self.rows.saturating_sub(1));
                self.scroll_top = saved.scroll_top.min(self.rows.saturating_sub(1));
                self.scroll_bottom = saved.scroll_bottom.min(self.rows.saturating_sub(1));
                if self.scroll_top >= self.scroll_bottom {
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows.saturating_sub(1);
                }
                self.pending_wrap = saved.pending_wrap;
                self.origin_mode = saved.origin_mode;
                self.auto_wrap = saved.auto_wrap;
            } else {
                // Restore original dimensions temporarily and run full primary reflow to current size
                let target_cols = self.cols;
                let target_rows = self.rows;
                self.cells = saved.cells;
                self.row_wrapped = saved.row_wrapped;
                self.cols = saved.cols;
                self.rows = saved.rows;
                self.cursor_x = saved.cursor_x;
                self.cursor_y = saved.cursor_y;
                self.pending_wrap = saved.pending_wrap;
                self.origin_mode = saved.origin_mode;
                self.auto_wrap = saved.auto_wrap;
                self.resize(target_cols, target_rows);
            }
        }
        if restore_cursor {
            self.restore_cursor();
        }
        self.mark_all_dirty();
    }

    pub fn feed(
        &mut self,
        bytes: &[u8],
        kitty: &mut KittyDirectStore,
        cell_w: usize,
        cell_h: usize,
        kitty_cfg: &KittyConfig,
    ) -> FeedOutcome {
        let mut outcome = FeedOutcome::default();
        for &b in bytes {
            self.process_byte(b, kitty, cell_w, cell_h, kitty_cfg, &mut outcome);
        }
        outcome
    }

    fn process_byte(
        &mut self,
        b: u8,
        kitty: &mut KittyDirectStore,
        cell_w: usize,
        cell_h: usize,
        kitty_cfg: &KittyConfig,
        outcome: &mut FeedOutcome,
    ) {
        match self.state {
            ParserState::Ground => {
                if !self.utf8_buf.is_empty() {
                    if (b & 0b1100_0000) == 0b1000_0000 {
                        self.utf8_buf.push(b);
                        if let Ok(s) = std::str::from_utf8(&self.utf8_buf) {
                            let chars: Vec<char> = s.chars().collect();
                            self.utf8_buf.clear();
                            for ch in chars {
                                self.put_char(ch, kitty, outcome);
                            }
                        } else if self.utf8_buf.len() >= 4 {
                            self.utf8_buf.clear();
                        }
                        return;
                    } else {
                        self.utf8_buf.clear();
                    }
                }

                match b {
                    0x1b => self.state = ParserState::Escape,
                    b'\r' => {
                        self.cursor_x = 0;
                        self.pending_wrap = false;
                    }
                    b'\n' | 0x0b | 0x0c => {
                        self.pending_wrap = false;
                        self.line_feed(kitty, outcome);
                    }
                    0x08 => {
                        self.pending_wrap = false;
                        self.cursor_x = self.cursor_x.saturating_sub(1);
                    }
                    b'\t' => {
                        self.pending_wrap = false;
                        let next_tab = ((self.cursor_x / 8) + 1) * 8;
                        self.cursor_x = next_tab.min(self.cols.saturating_sub(1));
                    }
                    0x07 | 0x00 => {}
                    0x20..=0x7e => self.put_char(b as char, kitty, outcome),
                    0xc0..=0xf7 => self.utf8_buf.push(b),
                    _ => {}
                }
            }
            ParserState::Escape => match b {
                b'[' => {
                    self.buf.clear();
                    self.state = ParserState::Csi;
                }
                b']' => {
                    self.buf.clear();
                    self.state = ParserState::Osc;
                }
                b'_' => {
                    self.buf.clear();
                    self.state = ParserState::Apc;
                }
                b'(' | b')' | b'*' | b'+' | b'%' => {
                    self.state = ParserState::Charset;
                }
                b'7' => {
                    self.save_cursor();
                    self.state = ParserState::Ground;
                }
                b'8' => {
                    self.restore_cursor();
                    self.state = ParserState::Ground;
                }
                b'D' => {
                    self.pending_wrap = false;
                    self.line_feed(kitty, outcome);
                    self.state = ParserState::Ground;
                }
                b'E' => {
                    self.cursor_x = 0;
                    self.pending_wrap = false;
                    self.line_feed(kitty, outcome);
                    self.state = ParserState::Ground;
                }
                b'M' => {
                    self.pending_wrap = false;
                    self.reverse_index();
                    self.state = ParserState::Ground;
                }
                b'c' => {
                    self.alt_screen = None;
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows.saturating_sub(1);
                    self.origin_mode = false;
                    self.auto_wrap = true;
                    self.insert_mode = false;
                    self.app_cursor_keys = false;
                    self.bracketed_paste = false;
                    self.mouse_mode = 0;
                    self.mouse_sgr = false;
                    self.synchronized_output = false;
                    self.sync_started_at = None;
                    self.kitty_kbd_stack.clear();
                    self.alt_kitty_kbd_stack.clear();
                    self.cursor_shape = CursorShape::Block;
                    self.cur_hyperlink = None;
                    self.reset_style();
                    self.clear_all(kitty);
                    kitty.clear_all_placements();
                    self.cursor_x = 0;
                    self.cursor_y = 0;
                    self.pending_wrap = false;
                    self.state = ParserState::Ground;
                }
                _ => self.state = ParserState::Ground,
            },
            ParserState::Charset => {
                self.state = ParserState::Ground;
            }
            ParserState::Csi => {
                if b == 0x1b {
                    self.buf.clear();
                    self.state = ParserState::Escape;
                } else if b == 0x18 || b == 0x1a {
                    self.buf.clear();
                    self.state = ParserState::Ground;
                } else if (0x40..=0x7e).contains(&b) {
                    let seq = String::from_utf8_lossy(&self.buf).to_string();
                    self.buf.clear();
                    self.state = ParserState::Ground;
                    self.handle_csi(&seq, b as char, kitty, cell_w, cell_h, outcome);
                } else if self.buf.len() < 256 {
                    self.buf.push(b);
                }
            }
            ParserState::Osc => match b {
                0x07 => {
                    let seq = String::from_utf8_lossy(&self.buf).to_string();
                    self.buf.clear();
                    self.state = ParserState::Ground;
                    self.handle_osc(&seq, outcome);
                }
                0x1b => self.state = ParserState::OscEsc,
                0x18 | 0x1a => {
                    self.buf.clear();
                    self.state = ParserState::Ground;
                }
                _ => {
                    // Allow up to 128 KB so OSC 52 clipboard payloads fit cleanly
                    if self.buf.len() < 131_072 {
                        self.buf.push(b);
                    }
                }
            },
            ParserState::OscEsc => {
                if b == b'\\' {
                    let seq = String::from_utf8_lossy(&self.buf).to_string();
                    self.buf.clear();
                    self.state = ParserState::Ground;
                    self.handle_osc(&seq, outcome);
                } else {
                    self.buf.clear();
                    self.state = ParserState::Ground;
                }
            }
            ParserState::Apc => match b {
                0x1b => self.state = ParserState::ApcEsc,
                0x18 | 0x1a => {
                    self.buf.clear();
                    self.state = ParserState::Ground;
                }
                _ => {
                    if self.buf.len() < 16 * 1024 * 1024 {
                        self.buf.push(b);
                    }
                }
            },
            ParserState::ApcEsc => {
                if b == b'\\' {
                    let seq = String::from_utf8_lossy(&self.buf).to_string();
                    self.buf.clear();
                    self.state = ParserState::Ground;
                    if let Some(body) = seq.strip_prefix('G') {
                        let (ctrl, payload) = body.split_once(';').unwrap_or((body, ""));
                        let start_col = self.cursor_x;
                        let res = kitty.process_apc(
                            ctrl,
                            payload,
                            self.cursor_x,
                            self.cursor_y,
                            self.cols,
                            self.rows,
                            cell_w,
                            cell_h,
                            kitty_cfg,
                            self.in_alt_screen(),
                        );
                        if let Some(reply) = res.reply {
                            outcome.pty_replies.push(reply);
                        }
                        if let KittyActionOutcome::Placed {
                            cols_occupied,
                            rows_occupied,
                            move_cursor,
                        } = res.action
                        {
                            if move_cursor && rows_occupied > 0 {
                                for _ in 0..rows_occupied.saturating_sub(1) {
                                    self.line_feed(kitty, outcome);
                                }
                                let next_x = start_col.saturating_add(cols_occupied);
                                if next_x >= self.cols {
                                    self.cursor_x = self.cols.saturating_sub(1);
                                    self.pending_wrap = true;
                                } else {
                                    self.cursor_x = next_x;
                                    self.pending_wrap = false;
                                }
                            }
                        }
                    }
                } else {
                    self.buf.clear();
                    self.state = ParserState::Ground;
                }
            }
        }
    }

    fn save_cursor(&mut self) {
        self.saved_cursor = SavedCursorState {
            x: self.cursor_x,
            y: self.cursor_y,
            fg: self.cur_fg,
            bg: self.cur_bg,
            bold: self.cur_bold,
            italic: self.cur_italic,
            underline: self.cur_underline,
            underline_color: self.cur_underline_color,
            dim: self.cur_dim,
            strikethrough: self.cur_strikethrough,
            inverse: self.cur_inverse,
        };
    }

    fn restore_cursor(&mut self) {
        self.cursor_x = self.saved_cursor.x.min(self.cols.saturating_sub(1));
        self.cursor_y = self.saved_cursor.y.min(self.rows.saturating_sub(1));
        self.cur_fg = self.saved_cursor.fg;
        self.cur_bg = self.saved_cursor.bg;
        self.cur_bold = self.saved_cursor.bold;
        self.cur_italic = self.saved_cursor.italic;
        self.cur_underline = self.saved_cursor.underline;
        self.cur_underline_color = self.saved_cursor.underline_color;
        self.cur_dim = self.saved_cursor.dim;
        self.cur_strikethrough = self.saved_cursor.strikethrough;
        self.cur_inverse = self.saved_cursor.inverse;
        self.pending_wrap = false;
    }

    fn clear_wide_overlap(&mut self, row: usize, col: usize) {
        let base = row * self.cols;
        let idx = base + col;
        if idx >= self.cells.len() {
            return;
        }
        let blank = self.blank_cell();
        if self.cells[idx].continuation && col > 0 {
            self.cells[idx - 1] = blank;
        }
        if col + 1 < self.cols && idx + 1 < self.cells.len() && self.cells[idx + 1].continuation {
            self.cells[idx + 1] = blank;
        }
    }

    fn put_char(&mut self, ch: char, kitty: &mut KittyDirectStore, outcome: &mut FeedOutcome) {
        let width = char_display_width(ch);
        if width == 0 {
            return;
        }
        self.last_char = ch;

        if self.pending_wrap {
            if self.auto_wrap {
                if let Some(w) = self.row_wrapped.get_mut(self.cursor_y) {
                    *w = true;
                }
                self.cursor_x = 0;
                self.line_feed(kitty, outcome);
            }
            self.pending_wrap = false;
        }

        if width == 2 && self.cursor_x + 1 >= self.cols {
            if self.auto_wrap {
                if let Some(w) = self.row_wrapped.get_mut(self.cursor_y) {
                    *w = true;
                }
                self.cursor_x = 0;
                self.line_feed(kitty, outcome);
            } else {
                self.cursor_x = self.cols.saturating_sub(2);
            }
        }

        // IRM (CSI 4 h): shift existing cells right by `width` before writing
        if self.insert_mode && self.cursor_x + width < self.cols {
            self.clear_wide_overlap(self.cursor_y, self.cursor_x);
            let row_start = self.cursor_y * self.cols;
            for x in (self.cursor_x + width..self.cols).rev() {
                self.cells[row_start + x] = self.cells[row_start + x - width];
            }
            // If shifting pushed a wide char's continuation past the right margin, clear the orphan lead cell
            let last_idx = row_start + self.cols - 1;
            if last_idx < self.cells.len() && char_display_width(self.cells[last_idx].ch) == 2 {
                self.cells[last_idx] = self.blank_cell();
            }
        } else {
            self.clear_wide_overlap(self.cursor_y, self.cursor_x);
            if width == 2 && self.cursor_x + 1 < self.cols {
                self.clear_wide_overlap(self.cursor_y, self.cursor_x + 1);
            }
        }

        let idx = self.cursor_y * self.cols + self.cursor_x;
        let (fg, bg) = if self.cur_inverse {
            (self.cur_bg.unwrap_or(CellColor::DefaultBg), Some(self.cur_fg))
        } else {
            (self.cur_fg, self.cur_bg)
        };
        if idx < self.cells.len() {
            self.cells[idx] = Cell {
                ch,
                fg,
                bg,
                bold: self.cur_bold,
                italic: self.cur_italic,
                underline: self.cur_underline,
                underline_color: self.cur_underline_color,
                dim: self.cur_dim,
                strikethrough: self.cur_strikethrough,
                hyperlink_id: self.cur_hyperlink,
                continuation: false,
            };
        }
        if width == 2 && idx + 1 < self.cells.len() {
            self.cells[idx + 1] = Cell {
                ch: ' ',
                fg,
                bg,
                bold: self.cur_bold,
                italic: self.cur_italic,
                underline: self.cur_underline,
                underline_color: self.cur_underline_color,
                dim: self.cur_dim,
                strikethrough: self.cur_strikethrough,
                hyperlink_id: self.cur_hyperlink,
                continuation: true,
            };
        }
        self.mark_row_dirty(self.cursor_y);

        if self.cursor_x + width >= self.cols {
            self.cursor_x = self.cols.saturating_sub(1);
            self.pending_wrap = self.auto_wrap;
        } else {
            self.cursor_x += width;
        }
    }

    fn line_feed(&mut self, kitty: &mut KittyDirectStore, outcome: &mut FeedOutcome) {
        if self.cursor_y == self.scroll_bottom {
            self.scroll_region_up(self.scroll_top, self.scroll_bottom, 1, kitty, outcome);
        } else if self.cursor_y + 1 < self.rows {
            self.cursor_y += 1;
        }
    }

    fn reverse_index(&mut self) {
        if self.cursor_y == self.scroll_top {
            self.scroll_region_down(self.scroll_top, self.scroll_bottom, 1);
        } else if self.cursor_y > 0 {
            self.cursor_y -= 1;
        }
    }

    fn scroll_region_up(
        &mut self,
        top: usize,
        bottom: usize,
        n: usize,
        kitty: &mut KittyDirectStore,
        outcome: &mut FeedOutcome,
    ) {
        if self.rows == 0 || top > bottom || bottom >= self.rows {
            return;
        }
        let region_rows = bottom - top + 1;
        let n = n.min(region_rows);
        if n == 0 {
            return;
        }

        let is_full_primary = !self.in_alt_screen() && top == 0 && bottom + 1 == self.rows;
        if is_full_primary {
            let mut evicted = 0usize;
            for r in 0..n {
                let row_start = r * self.cols;
                let row_end = (row_start + self.cols).min(self.cells.len());
                let wrapped = self.row_wrapped.get(r).copied().unwrap_or(false);
                self.scrollback.push_back(ScrollbackRow {
                    cells: self.cells[row_start..row_end].to_vec(),
                    wrapped,
                });
                if self.scrollback.len() > MAX_SCROLLBACK_LINES {
                    self.scrollback.pop_front();
                    evicted += 1;
                }
            }
            if evicted > 0 {
                outcome.evicted_scrollback_rows =
                    outcome.evicted_scrollback_rows.saturating_add(evicted);
                self.prompt_rows.retain_mut(|r| {
                    if *r >= evicted {
                        *r -= evicted;
                        true
                    } else {
                        false
                    }
                });
                self.cmd_output_start = self
                    .cmd_output_start
                    .and_then(|s| s.checked_sub(evicted));
                self.last_output_range = self.last_output_range.and_then(|(s, e)| {
                    let ns = s.saturating_sub(evicted);
                    e.checked_sub(evicted).map(|ne| (ns, ne))
                });
            }
            if self.scroll_offset > 0 {
                self.scroll_offset = (self.scroll_offset + n).min(self.scrollback.len());
            }
            kitty.scroll_up(n, false);
        } else if self.in_alt_screen() && top == 0 && bottom + 1 == self.rows {
            kitty.scroll_up(n, true);
        }

        let blank = self.blank_cell();
        if n < region_rows {
            let src_start = (top + n) * self.cols;
            let src_end = (bottom + 1) * self.cols;
            let dst_start = top * self.cols;
            self.cells.copy_within(src_start..src_end, dst_start);
            self.row_wrapped.copy_within((top + n)..(bottom + 1), top);
        }
        let clear_start = (bottom + 1 - n) * self.cols;
        let clear_end = (bottom + 1) * self.cols;
        self.cells[clear_start..clear_end].fill(blank);
        self.row_wrapped[(bottom + 1 - n)..(bottom + 1)].fill(false);
        self.mark_rows_dirty(top, bottom);
    }

    fn scroll_region_down(&mut self, top: usize, bottom: usize, n: usize) {
        if self.rows == 0 || top > bottom || bottom >= self.rows {
            return;
        }
        let region_rows = bottom - top + 1;
        let n = n.min(region_rows);
        if n == 0 {
            return;
        }

        let blank = self.blank_cell();
        if n < region_rows {
            let src_start = top * self.cols;
            let src_end = (bottom + 1 - n) * self.cols;
            let dst_start = (top + n) * self.cols;
            self.cells.copy_within(src_start..src_end, dst_start);
            self.row_wrapped.copy_within(top..(bottom + 1 - n), top + n);
        }
        let clear_start = top * self.cols;
        let clear_end = (top + n) * self.cols;
        self.cells[clear_start..clear_end].fill(blank);
        self.row_wrapped[top..(top + n)].fill(false);
        self.mark_rows_dirty(top, bottom);
    }

    fn clear_all(&mut self, kitty: &mut KittyDirectStore) {
        let blank = self.blank_cell();
        self.cells.fill(blank);
        self.row_wrapped.fill(false);
        kitty.clear_placements(self.in_alt_screen());
        self.mark_all_dirty();
    }

    fn handle_osc(&mut self, seq: &str, outcome: &mut FeedOutcome) {
        // Svela native side-preview commands (OSC 777;sv;...)
        if let Some(rest) = seq.strip_prefix("777;sv;") {
            if let Some(path) = rest.strip_prefix("open;") {
                outcome.sv_commands.push(PreviewCommand::Open {
                    path: PathBuf::from(path.trim()),
                    line: None,
                    watch: false,
                });
            } else if let Some(path) = rest.strip_prefix("watch;") {
                outcome.sv_commands.push(PreviewCommand::Open {
                    path: PathBuf::from(path.trim()),
                    line: None,
                    watch: true,
                });
            } else if let Some(after) = rest.strip_prefix("open-watch-line;") {
                if let Some((line_str, path)) = after.split_once(';') {
                    let line = line_str.trim().parse::<usize>().ok().filter(|&n| n > 0);
                    outcome.sv_commands.push(PreviewCommand::Open {
                        path: PathBuf::from(path.trim()),
                        line,
                        watch: true,
                    });
                }
            } else if let Some(after) = rest.strip_prefix("open-line;") {
                if let Some((line_str, path)) = after.split_once(';') {
                    let line = line_str.trim().parse::<usize>().ok().filter(|&n| n > 0);
                    outcome.sv_commands.push(PreviewCommand::Open {
                        path: PathBuf::from(path.trim()),
                        line,
                        watch: false,
                    });
                }
            } else if rest.trim() == "close" {
                outcome.sv_commands.push(PreviewCommand::Close);
            }
            return;
        }

        // OSC 52: Clipboard write (e.g. from tmux / neovim / remote SSH)
        if let Some(rest) = seq.strip_prefix("52;") {
            if let Some((_sel, b64)) = rest.split_once(';') {
                let payload = b64.trim();
                // Ignore "?" read queries for security (never leak local clipboard to remote PTY)
                if !payload.is_empty() && payload != "?" {
                    if let Ok(bytes) = STANDARD
                        .decode(payload)
                        .or_else(|_| STANDARD_NO_PAD.decode(payload.trim_end_matches('=')))
                    {
                        if let Ok(text) = String::from_utf8(bytes) {
                            if !text.is_empty() {
                                outcome.osc52_copies.push(text);
                            }
                        }
                    }
                }
            }
            return;
        }

        // OSC 8: Hyperlinks (ESC ] 8 ; params ; uri ST) with monotonic IDs (never recycled)
        if let Some(rest) = seq.strip_prefix("8;") {
            if let Some((_params, uri)) = rest.split_once(';') {
                let uri = uri.trim();
                if uri.is_empty() {
                    self.cur_hyperlink = None;
                } else if let Some(&existing_id) = self.hyperlink_by_uri.get(uri) {
                    self.cur_hyperlink = Some(existing_id);
                } else {
                    while self.hyperlink_order.len() >= MAX_HYPERLINKS {
                        if let Some(old_id) = self.hyperlink_order.pop_front() {
                            if let Some(old_uri) = self.hyperlinks.remove(&old_id) {
                                self.hyperlink_by_uri.remove(&old_uri);
                            }
                        }
                    }
                    let id = self.next_hyperlink_id;
                    self.next_hyperlink_id = self.next_hyperlink_id.wrapping_add(1).max(1);
                    let owned = uri.to_string();
                    self.hyperlinks.insert(id, owned.clone());
                    self.hyperlink_by_uri.insert(owned, id);
                    self.hyperlink_order.push_back(id);
                    self.cur_hyperlink = Some(id);
                }
            }
            return;
        }

        // OSC 7: Current Working Directory tracking (file://hostname/path)
        if let Some(rest) = seq.strip_prefix("7;") {
            if let Some(after_scheme) = rest.trim().strip_prefix("file://") {
                if let Some(slash_idx) = after_scheme.find('/') {
                    let decoded = percent_decode(&after_scheme[slash_idx..]);
                    let pb = PathBuf::from(decoded);
                    if pb.is_dir() || pb.is_absolute() {
                        self.cwd = Some(pb);
                    }
                }
            }
            return;
        }

        // OSC 133: FinalTerm / Shell Integration (A=prompt, C=command start, D=command finish)
        if let Some(rest) = seq.strip_prefix("133;") {
            let mut parts = rest.split(';');
            let marker = parts.next().unwrap_or("");
            match marker {
                "A" => {
                    let row = self.current_abs_row();
                    if self.prompt_rows.last().copied() != Some(row) {
                        self.prompt_rows.push(row);
                        if self.prompt_rows.len() > 256 {
                            self.prompt_rows.remove(0);
                        }
                    }
                }
                "C" => {
                    self.cmd_output_start = Some(self.current_abs_row());
                    self.cmd_started_at = Some(Instant::now());
                }
                "D" => {
                    let exit_code = parts
                        .next()
                        .and_then(|s| s.parse::<i32>().ok())
                        .unwrap_or(0);
                    let end_row = self.current_abs_row();
                    if let Some(start_row) = self.cmd_output_start.take() {
                        if start_row <= end_row {
                            self.last_output_range = Some((start_row, end_row));
                        }
                    }
                    if let Some(started) = self.cmd_started_at.take() {
                        outcome.command_finished = Some((exit_code, started.elapsed()));
                    }
                }
                _ => {}
            }
            return;
        }

        if let Some(title) = seq.strip_prefix("0;").or_else(|| seq.strip_prefix("2;")) {
            outcome.window_title = Some(title.to_string());
        }
    }

    fn handle_csi(
        &mut self,
        raw: &str,
        action: char,
        kitty: &mut KittyDirectStore,
        cell_w: usize,
        cell_h: usize,
        outcome: &mut FeedOutcome,
    ) {
        // DECSCUSR: Set Cursor Style (CSI Ps SP q)
        if action == 'q' && raw.ends_with(' ') {
            let ps = raw
                .trim_end_matches(' ')
                .parse::<usize>()
                .unwrap_or(0);
            self.cursor_shape = match ps {
                3 | 4 => CursorShape::Underline,
                5 | 6 => CursorShape::Bar,
                _ => CursorShape::Block,
            };
            return;
        }

        // DECSTR: Soft Terminal Reset (CSI ! p)
        if action == 'p' && raw == "!" {
            self.scroll_top = 0;
            self.scroll_bottom = self.rows.saturating_sub(1);
            self.origin_mode = false;
            self.auto_wrap = true;
            self.insert_mode = false;
            self.cursor_visible = true;
            self.pending_wrap = false;
            self.cur_hyperlink = None;
            self.reset_style();
            return;
        }

        // DECRQM: Request DEC Private Mode (CSI ? Ps $ p) or ANSI Mode (CSI Ps $ p)
        if action == 'p' && raw.ends_with('$') {
            if let Some(priv_str) = raw.strip_prefix('?') {
                if let Ok(mode) = priv_str[..priv_str.len() - 1].parse::<usize>() {
                    let status: u8 = match mode {
                        1 => if self.app_cursor_keys { 1 } else { 2 },
                        6 => if self.origin_mode { 1 } else { 2 },
                        7 => if self.auto_wrap { 1 } else { 2 },
                        25 => if self.cursor_visible { 1 } else { 2 },
                        1000 | 1002 | 1003 => if self.mouse_mode == mode as u16 { 1 } else { 2 },
                        1006 => if self.mouse_sgr { 1 } else { 2 },
                        1049 => if self.in_alt_screen() { 1 } else { 2 },
                        2004 => if self.bracketed_paste { 1 } else { 2 },
                        2026 => if self.synchronized_output { 1 } else { 2 },
                        _ => 0,
                    };
                    outcome
                        .pty_replies
                        .push(format!("\x1b[?{mode};{status}$y").into_bytes());
                }
            } else if let Ok(mode) = raw[..raw.len() - 1].parse::<usize>() {
                let status: u8 = match mode {
                    4 => if self.insert_mode { 1 } else { 2 },
                    _ => 0,
                };
                outcome
                    .pty_replies
                    .push(format!("\x1b[{mode};{status}$y").into_bytes());
            }
            return;
        }

        // Kitty Keyboard Protocol progressive enhancement (CSI ? u, CSI > flags u, CSI < n u, CSI = flags;mode u)
        if action == 'u' {
            if raw == "?" {
                let flags = self.kitty_keyboard_flags();
                outcome
                    .pty_replies
                    .push(format!("\x1b[?{flags}u").into_bytes());
                return;
            }
            if let Some(rest) = raw.strip_prefix('>') {
                let flags = rest.parse::<u8>().unwrap_or(0);
                let stack = self.active_kitty_kbd_stack_mut();
                if stack.len() >= 32 {
                    stack.remove(0);
                }
                stack.push(flags);
                return;
            }
            if let Some(rest) = raw.strip_prefix('<') {
                let count = rest.parse::<usize>().unwrap_or(1).max(1);
                let stack = self.active_kitty_kbd_stack_mut();
                let new_len = stack.len().saturating_sub(count);
                stack.truncate(new_len);
                return;
            }
            if let Some(rest) = raw.strip_prefix('=') {
                let mut parts = rest.split(';');
                let flags = parts.next().and_then(|s| s.parse::<u8>().ok()).unwrap_or(0);
                let mode = parts.next().and_then(|s| s.parse::<u8>().ok()).unwrap_or(1);
                let stack = self.active_kitty_kbd_stack_mut();
                if stack.is_empty() {
                    stack.push(0);
                }
                if let Some(top) = stack.last_mut() {
                    match mode {
                        2 => *top |= flags,
                        3 => *top &= !flags,
                        _ => *top = flags,
                    }
                }
                return;
            }
        }

        let is_private = raw.starts_with('?');
        let is_secondary = raw.starts_with('>');
        let cleaned = raw.trim_start_matches(['?', '>', '!', '=']);

        if action == 'm' && !is_private && !is_secondary {
            self.handle_sgr_raw(cleaned);
            return;
        }

        let params: Vec<usize> = if cleaned.is_empty() {
            Vec::new()
        } else {
            cleaned
                .split(';')
                .map(|p| p.parse::<usize>().unwrap_or(0))
                .collect()
        };
        let p0 = params.first().copied().unwrap_or(0);
        let p1 = params.get(1).copied().unwrap_or(0);

        if is_private {
            if action == 'h' || action == 'l' {
                let enable = action == 'h';
                for &mode in &params {
                    match mode {
                        1 => {
                            self.app_cursor_keys = enable;
                        }
                        6 => {
                            self.origin_mode = enable;
                            self.cursor_x = 0;
                            self.cursor_y = if enable { self.scroll_top } else { 0 };
                            self.pending_wrap = false;
                        }
                        7 => {
                            self.auto_wrap = enable;
                            if !enable {
                                self.pending_wrap = false;
                            }
                        }
                        25 => {
                            self.cursor_visible = enable;
                        }
                        47 | 1047 => {
                            if enable {
                                self.enter_alt_screen(false);
                            } else {
                                self.leave_alt_screen(false, kitty);
                            }
                        }
                        1049 => {
                            if enable {
                                self.enter_alt_screen(true);
                            } else {
                                self.leave_alt_screen(true, kitty);
                            }
                        }
                        1000 | 1002 | 1003 => {
                            if enable {
                                self.mouse_mode = mode as u16;
                            } else if self.mouse_mode == mode as u16 {
                                self.mouse_mode = 0;
                            }
                        }
                        1006 => {
                            self.mouse_sgr = enable;
                        }
                        2004 => {
                            self.bracketed_paste = enable;
                        }
                        2026 => {
                            self.synchronized_output = enable;
                            self.sync_started_at = if enable { Some(Instant::now()) } else { None };
                        }
                        _ => {}
                    }
                }
            }
            return;
        }

        if is_secondary {
            match action {
                'c' => outcome.pty_replies.push(b"\x1b[>1;10;0c".to_vec()),
                'q' => outcome
                    .pty_replies
                    .push(format!("\x1bP>|svela {}\x1b\\", env!("CARGO_PKG_VERSION")).into_bytes()),
                _ => {}
            }
            return;
        }

        match action {
            'A' => {
                self.pending_wrap = false;
                let min_y = if self.cursor_y >= self.scroll_top {
                    self.scroll_top
                } else {
                    0
                };
                self.cursor_y = self.cursor_y.saturating_sub(p0.max(1)).max(min_y);
            }
            'B' => {
                self.pending_wrap = false;
                let max_y = if self.cursor_y <= self.scroll_bottom {
                    self.scroll_bottom
                } else {
                    self.rows.saturating_sub(1)
                };
                self.cursor_y = (self.cursor_y + p0.max(1)).min(max_y);
            }
            'C' => {
                self.pending_wrap = false;
                self.cursor_x = (self.cursor_x + p0.max(1)).min(self.cols.saturating_sub(1));
            }
            'D' => {
                self.pending_wrap = false;
                self.cursor_x = self.cursor_x.saturating_sub(p0.max(1));
            }
            'E' => {
                self.pending_wrap = false;
                self.cursor_x = 0;
                self.cursor_y = (self.cursor_y + p0.max(1)).min(self.rows.saturating_sub(1));
            }
            'F' => {
                self.pending_wrap = false;
                self.cursor_x = 0;
                self.cursor_y = self.cursor_y.saturating_sub(p0.max(1));
            }
            'G' | '`' => {
                self.pending_wrap = false;
                self.cursor_x = p0.saturating_sub(1).min(self.cols.saturating_sub(1));
            }
            'd' => {
                self.pending_wrap = false;
                let target = p0.saturating_sub(1);
                self.cursor_y = if self.origin_mode {
                    self.scroll_top.saturating_add(target).min(self.scroll_bottom)
                } else {
                    target.min(self.rows.saturating_sub(1))
                };
            }
            'H' | 'f' => {
                self.pending_wrap = false;
                let row_target = p0.saturating_sub(1);
                self.cursor_y = if self.origin_mode {
                    self.scroll_top
                        .saturating_add(row_target)
                        .min(self.scroll_bottom)
                } else {
                    row_target.min(self.rows.saturating_sub(1))
                };
                self.cursor_x = p1.saturating_sub(1).min(self.cols.saturating_sub(1));
            }
            'r' => {
                let top = if p0 == 0 { 0 } else { p0.saturating_sub(1) };
                let bottom = if p1 == 0 {
                    self.rows.saturating_sub(1)
                } else {
                    p1.saturating_sub(1).min(self.rows.saturating_sub(1))
                };
                if top < bottom {
                    self.scroll_top = top;
                    self.scroll_bottom = bottom;
                } else {
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows.saturating_sub(1);
                }
                self.cursor_x = 0;
                self.cursor_y = if self.origin_mode { self.scroll_top } else { 0 };
                self.pending_wrap = false;
            }
            'L' => {
                self.pending_wrap = false;
                if self.cursor_y >= self.scroll_top && self.cursor_y <= self.scroll_bottom {
                    self.scroll_region_down(self.cursor_y, self.scroll_bottom, p0.max(1));
                    self.cursor_x = 0;
                }
            }
            'M' => {
                self.pending_wrap = false;
                if self.cursor_y >= self.scroll_top && self.cursor_y <= self.scroll_bottom {
                    self.scroll_region_up(self.cursor_y, self.scroll_bottom, p0.max(1), kitty, outcome);
                    self.cursor_x = 0;
                }
            }
            'S' => {
                self.pending_wrap = false;
                self.scroll_region_up(self.scroll_top, self.scroll_bottom, p0.max(1), kitty, outcome);
            }
            'T' => {
                self.pending_wrap = false;
                self.scroll_region_down(self.scroll_top, self.scroll_bottom, p0.max(1));
            }
            's' => self.save_cursor(),
            'u' => self.restore_cursor(),
            'b' => {
                let count = p0.max(1).min(self.cols * 2);
                let ch = self.last_char;
                for _ in 0..count {
                    self.put_char(ch, kitty, outcome);
                }
            }
            'J' => {
                self.pending_wrap = false;
                let blank = self.blank_cell();
                match p0 {
                    2 => self.clear_all(kitty),
                    3 => {
                        self.clear_all(kitty);
                        self.scrollback.clear();
                        self.scroll_offset = 0;
                        self.prompt_rows.clear();
                    }
                    0 => {
                        let start = (self.cursor_y * self.cols + self.cursor_x).min(self.cells.len());
                        self.cells[start..].fill(blank);
                        for r in self.cursor_y..self.rows {
                            self.row_wrapped[r] = false;
                        }
                        self.mark_rows_dirty(self.cursor_y, self.rows.saturating_sub(1));
                    }
                    1 => {
                        let end = (self.cursor_y * self.cols + self.cursor_x + 1).min(self.cells.len());
                        self.cells[..end].fill(blank);
                        for r in 0..=self.cursor_y.min(self.rows.saturating_sub(1)) {
                            self.row_wrapped[r] = false;
                        }
                        self.mark_rows_dirty(0, self.cursor_y);
                    }
                    _ => {}
                }
            }
            'K' => {
                self.pending_wrap = false;
                let blank = self.blank_cell();
                let row_start = self.cursor_y * self.cols;
                let row_end = (row_start + self.cols).min(self.cells.len());
                let cur = (row_start + self.cursor_x).min(row_end);
                match p0 {
                    0 => {
                        self.cells[cur..row_end].fill(blank);
                        if let Some(w) = self.row_wrapped.get_mut(self.cursor_y) {
                            *w = false;
                        }
                    }
                    1 => {
                        let cur_inc = (cur + 1).min(row_end);
                        self.cells[row_start..cur_inc].fill(blank);
                    }
                    2 => {
                        self.cells[row_start..row_end].fill(blank);
                        if let Some(w) = self.row_wrapped.get_mut(self.cursor_y) {
                            *w = false;
                        }
                    }
                    _ => {}
                }
                self.mark_row_dirty(self.cursor_y);
            }
            'h' | 'l' => {
                let enable = action == 'h';
                for &mode in &params {
                    if mode == 4 {
                        self.insert_mode = enable;
                    }
                }
            }
            'I' => {
                // CHT: Cursor Forward Tabulation
                self.pending_wrap = false;
                let n = p0.max(1);
                for _ in 0..n {
                    let next_tab = ((self.cursor_x / 8) + 1) * 8;
                    self.cursor_x = next_tab.min(self.cols.saturating_sub(1));
                }
            }
            'Z' => {
                // CBT: Cursor Backward Tabulation (xterm-256color `cbt=\E[Z`)
                self.pending_wrap = false;
                let n = p0.max(1);
                for _ in 0..n {
                    if self.cursor_x == 0 {
                        break;
                    }
                    self.cursor_x = ((self.cursor_x - 1) / 8) * 8;
                }
            }
            'X' => {
                self.pending_wrap = false;
                let blank = self.blank_cell();
                let n = p0.max(1);
                let row_start = self.cursor_y * self.cols;
                let col_end = (self.cursor_x + n).min(self.cols);
                self.clear_wide_overlap(self.cursor_y, self.cursor_x);
                if col_end < self.cols {
                    self.clear_wide_overlap(self.cursor_y, col_end);
                }
                let start = (row_start + self.cursor_x).min(self.cells.len());
                let end = (row_start + col_end).min(self.cells.len());
                self.cells[start..end].fill(blank);
                self.mark_row_dirty(self.cursor_y);
            }
            '@' => {
                self.pending_wrap = false;
                let blank = self.blank_cell();
                let n = p0.max(1).min(self.cols.saturating_sub(self.cursor_x));
                self.clear_wide_overlap(self.cursor_y, self.cursor_x);
                let row_start = self.cursor_y * self.cols;
                for x in (self.cursor_x + n..self.cols).rev() {
                    self.cells[row_start + x] = self.cells[row_start + x - n];
                }
                for x in self.cursor_x..(self.cursor_x + n) {
                    self.cells[row_start + x] = blank;
                }
                // Clear orphaned lead half of a wide char pushed onto the last column
                let last_idx = row_start + self.cols - 1;
                if last_idx < self.cells.len() && char_display_width(self.cells[last_idx].ch) == 2 {
                    self.cells[last_idx] = blank;
                }
                self.mark_row_dirty(self.cursor_y);
            }
            'P' => {
                self.pending_wrap = false;
                let blank = self.blank_cell();
                let n = p0.max(1);
                let row_start = self.cursor_y * self.cols;
                let cur = self.cursor_x.min(self.cols);
                let del = n.min(self.cols.saturating_sub(cur));
                if del > 0 {
                    self.clear_wide_overlap(self.cursor_y, cur);
                    if cur + del < self.cols {
                        self.clear_wide_overlap(self.cursor_y, cur + del);
                    }
                    for x in cur..(self.cols - del) {
                        self.cells[row_start + x] = self.cells[row_start + x + del];
                    }
                    for x in (self.cols - del)..self.cols {
                        self.cells[row_start + x] = blank;
                    }
                    self.mark_row_dirty(self.cursor_y);
                }
            }
            'n' if p0 == 6 => {
                let reply = format!("\x1b[{};{}R", self.cursor_y + 1, self.cursor_x + 1);
                outcome.pty_replies.push(reply.into_bytes());
            }
            'c' if raw.is_empty() || p0 == 0 => {
                outcome.pty_replies.push(b"\x1b[?62;22c".to_vec());
            }
            't' => match p0 {
                14 => {
                    let reply = format!("\x1b[4;{};{}t", self.rows * cell_h, self.cols * cell_w);
                    outcome.pty_replies.push(reply.into_bytes());
                }
                16 => {
                    let reply = format!("\x1b[6;{};{}t", cell_h, cell_w);
                    outcome.pty_replies.push(reply.into_bytes());
                }
                18 => {
                    let reply = format!("\x1b[8;{};{}t", self.rows, self.cols);
                    outcome.pty_replies.push(reply.into_bytes());
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn handle_sgr_raw(&mut self, cleaned: &str) {
        if cleaned.is_empty() {
            self.reset_style();
            return;
        }
        let tokens: Vec<&str> = cleaned.split(';').collect();
        let mut i = 0;
        while i < tokens.len() {
            let tok = tokens[i];
            if tok.contains(':') {
                let parts: Vec<&str> = tok.split(':').collect();
                let code = parts.first().and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
                let mode = parts.get(1).and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
                match (code, mode) {
                    (4, m) => {
                        self.cur_underline = match m {
                            0 => UnderlineStyle::None,
                            1 => UnderlineStyle::Single,
                            2 => UnderlineStyle::Double,
                            3 => UnderlineStyle::Curly,
                            4 => UnderlineStyle::Dotted,
                            5 => UnderlineStyle::Dashed,
                            _ => UnderlineStyle::Single,
                        };
                    }
                    (38, 5) => {
                        if let Some(idx) = parts.get(2).and_then(|s| s.parse::<u8>().ok()) {
                            self.cur_fg = CellColor::Ansi(idx);
                        }
                    }
                    (48, 5) => {
                        if let Some(idx) = parts.get(2).and_then(|s| s.parse::<u8>().ok()) {
                            self.cur_bg = Some(CellColor::Ansi(idx));
                        }
                    }
                    (58, 5) => {
                        if let Some(idx) = parts.get(2).and_then(|s| s.parse::<u8>().ok()) {
                            self.cur_underline_color = Some(CellColor::Ansi(idx));
                        }
                    }
                    (38, 2) | (48, 2) | (58, 2) => {
                        let (r, g, b) = if parts.len() >= 6 {
                            (
                                parts[3].parse::<u8>().unwrap_or(0),
                                parts[4].parse::<u8>().unwrap_or(0),
                                parts[5].parse::<u8>().unwrap_or(0),
                            )
                        } else if parts.len() >= 5 {
                            (
                                parts[2].parse::<u8>().unwrap_or(0),
                                parts[3].parse::<u8>().unwrap_or(0),
                                parts[4].parse::<u8>().unwrap_or(0),
                            )
                        } else {
                            (0, 0, 0)
                        };
                        match code {
                            38 => self.cur_fg = CellColor::Rgb([r, g, b]),
                            48 => self.cur_bg = Some(CellColor::Rgb([r, g, b])),
                            _ => self.cur_underline_color = Some(CellColor::Rgb([r, g, b])),
                        }
                    }
                    _ => {}
                }
                i += 1;
                continue;
            }

            let val = tok.parse::<usize>().unwrap_or(0);
            match val {
                0 => self.reset_style(),
                1 => self.cur_bold = true,
                2 => self.cur_dim = true,
                3 => self.cur_italic = true,
                4 => self.cur_underline = UnderlineStyle::Single,
                7 => self.cur_inverse = true,
                9 => self.cur_strikethrough = true,
                22 => {
                    self.cur_bold = false;
                    self.cur_dim = false;
                }
                23 => self.cur_italic = false,
                24 => self.cur_underline = UnderlineStyle::None,
                27 => self.cur_inverse = false,
                29 => self.cur_strikethrough = false,
                30..=37 => self.cur_fg = CellColor::Ansi((val - 30) as u8),
                39 => self.cur_fg = CellColor::DefaultFg,
                40..=47 => self.cur_bg = Some(CellColor::Ansi((val - 40) as u8)),
                49 => self.cur_bg = None,
                59 => self.cur_underline_color = None,
                90..=97 => self.cur_fg = CellColor::Ansi((8 + (val - 90)) as u8),
                100..=107 => self.cur_bg = Some(CellColor::Ansi((8 + (val - 100)) as u8)),
                38 if i + 2 < tokens.len() && tokens[i + 1] == "5" => {
                    let idx = tokens[i + 2].parse::<u8>().unwrap_or(0);
                    self.cur_fg = CellColor::Ansi(idx);
                    i += 2;
                }
                48 if i + 2 < tokens.len() && tokens[i + 1] == "5" => {
                    let idx = tokens[i + 2].parse::<u8>().unwrap_or(0);
                    self.cur_bg = Some(CellColor::Ansi(idx));
                    i += 2;
                }
                58 if i + 2 < tokens.len() && tokens[i + 1] == "5" => {
                    let idx = tokens[i + 2].parse::<u8>().unwrap_or(0);
                    self.cur_underline_color = Some(CellColor::Ansi(idx));
                    i += 2;
                }
                38 if i + 4 < tokens.len() && tokens[i + 1] == "2" => {
                    self.cur_fg = CellColor::Rgb([
                        tokens[i + 2].parse::<u8>().unwrap_or(0),
                        tokens[i + 3].parse::<u8>().unwrap_or(0),
                        tokens[i + 4].parse::<u8>().unwrap_or(0),
                    ]);
                    i += 4;
                }
                48 if i + 4 < tokens.len() && tokens[i + 1] == "2" => {
                    self.cur_bg = Some(CellColor::Rgb([
                        tokens[i + 2].parse::<u8>().unwrap_or(0),
                        tokens[i + 3].parse::<u8>().unwrap_or(0),
                        tokens[i + 4].parse::<u8>().unwrap_or(0),
                    ]));
                    i += 4;
                }
                58 if i + 4 < tokens.len() && tokens[i + 1] == "2" => {
                    self.cur_underline_color = Some(CellColor::Rgb([
                        tokens[i + 2].parse::<u8>().unwrap_or(0),
                        tokens[i + 3].parse::<u8>().unwrap_or(0),
                        tokens[i + 4].parse::<u8>().unwrap_or(0),
                    ]));
                    i += 4;
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn reset_style(&mut self) {
        self.cur_fg = CellColor::DefaultFg;
        self.cur_bg = None;
        self.cur_bold = false;
        self.cur_italic = false;
        self.cur_underline = UnderlineStyle::None;
        self.cur_underline_color = None;
        self.cur_dim = false;
        self.cur_strikethrough = false;
        self.cur_inverse = false;
    }

    fn ansi256(&self, idx: u8) -> [u8; 3] {
        if idx < 16 {
            return self.palette.ansi[idx as usize];
        }
        if idx >= 232 {
            let v = 8 + (idx - 232) * 10;
            return [v, v, v];
        }
        let n = idx - 16;
        let r = (n / 36) * 51;
        let g = ((n % 36) / 6) * 51;
        let b = (n % 6) * 51;
        [r, g, b]
    }
}

fn is_default_blank_cell(c: &Cell) -> bool {
    c.ch == ' '
        && c.bg.is_none()
        && c.underline == UnderlineStyle::None
        && !c.strikethrough
        && c.hyperlink_id.is_none()
        && !c.continuation
}

fn is_git_commit_hash(token: &str) -> bool {
    let len = token.len();
    if !(7..=40).contains(&len) {
        return false;
    }
    let mut has_digit = false;
    let mut has_hex_letter = false;
    for b in token.bytes() {
        if b.is_ascii_digit() {
            has_digit = true;
        } else if (b'a'..=b'f').contains(&b) {
            has_hex_letter = true;
        } else {
            return false;
        }
    }
    has_digit && has_hex_letter
}

fn generate_hint_labels(count: usize) -> Vec<String> {
    const ALPHABET: &[u8] = b"asdfghjklqwertyuiopzxcvbnm";
    let mut out = Vec::with_capacity(count);
    if count <= ALPHABET.len() {
        for &b in ALPHABET.iter().take(count) {
            out.push((b as char).to_string());
        }
        return out;
    }
    // Two-letter prefix-free labels when there are more than 26 hints
    'outer: for &first in ALPHABET {
        for &second in ALPHABET {
            out.push(format!("{}{}", first as char, second as char));
            if out.len() >= count {
                break 'outer;
            }
        }
    }
    out
}

fn parse_path_and_line(token: &str) -> (&str, Option<usize>) {
    let trimmed = token.trim_end_matches(':');
    let parts: Vec<&str> = trimmed.rsplitn(3, ':').collect();
    if parts.len() == 3 {
        if let (Ok(_col), Ok(line)) = (parts[0].parse::<usize>(), parts[1].parse::<usize>()) {
            return (parts[2], Some(line));
        }
    }
    if parts.len() >= 2 {
        if let Ok(line) = parts[0].parse::<usize>() {
            let prefix_len = trimmed.len().saturating_sub(parts[0].len() + 1);
            return (&trimmed[..prefix_len], Some(line));
        }
    }
    (trimmed, None)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn char_display_width(ch: char) -> usize {
    let cp = ch as u32;
    if cp < 0x20 || (0x7f..0xa0).contains(&cp) {
        return 0;
    }
    // Zero-width combining marks, variation selectors, and format characters
    if cp == 0x00ad
        || (0x0300..=0x036f).contains(&cp)
        || (0x1ab0..=0x1aff).contains(&cp)
        || (0x1dc0..=0x1dff).contains(&cp)
        || (0x200b..=0x200f).contains(&cp)
        || (0x202a..=0x202e).contains(&cp)
        || (0x2060..=0x206f).contains(&cp)
        || (0x20d0..=0x20ff).contains(&cp)
        || (0x302a..=0x302d).contains(&cp)
        || (0x3099..=0x309a).contains(&cp)
        || (0xfe00..=0xfe0f).contains(&cp)
        || (0xfe20..=0xfe2f).contains(&cp)
        || cp == 0xfeff
        || (0xe0100..=0xe01ef).contains(&cp)
    {
        return 0;
    }
    // Emoji with default Emoji_Presentation in U+2300..U+2BFF (glibc wcwidth == 2)
    if matches!(
        cp,
        0x231a..=0x231b
            | 0x2329..=0x232a
            | 0x23e9..=0x23ec
            | 0x23f0
            | 0x23f3
            | 0x25fd..=0x25fe
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267f
            | 0x2693
            | 0x26a1
            | 0x26aa..=0x26ab
            | 0x26bd..=0x26be
            | 0x26c4..=0x26c5
            | 0x26ce
            | 0x26d4
            | 0x26ea
            | 0x26f2..=0x26f3
            | 0x26f5
            | 0x26fa
            | 0x26fd
            | 0x2705
            | 0x270a..=0x270b
            | 0x2728
            | 0x274c
            | 0x274e
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27b0
            | 0x27bf
            | 0x2b1b..=0x2b1c
            | 0x2b50
            | 0x2b55
    ) {
        return 2;
    }
    // Wide CJK, Hangul, Fullwidth, and Supplemental Emoji blocks
    if (0x1100..=0x115f).contains(&cp)
        || (0x2e80..=0x303e).contains(&cp)
        || (0x3040..=0xa4cf).contains(&cp)
        || (0xac00..=0xd7a3).contains(&cp)
        || (0xf900..=0xfaff).contains(&cp)
        || (0xfe10..=0xfe6f).contains(&cp)
        || (0xff00..=0xff60).contains(&cp)
        || (0xffe0..=0xffe6).contains(&cp)
        || (0x1f000..=0x1faff).contains(&cp)
        || (0x20000..=0x3fffd).contains(&cp)
    {
        return 2;
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ThemePreset;

    #[test]
    fn renders_shell_prompt_and_osc_sv() {
        let mut grid = TerminalGrid::new(40, 10, ThemePreset::TokyoNight.palette());
        let mut kitty = KittyDirectStore::default();
        let kitty_cfg = KittyConfig::default();
        let out = grid.feed(
            b"\x1b[38:2::120:200:80mdev@linux\x1b[0m $ \x1b]777;sv;open-line;42;/tmp/a.rs\x07",
            &mut kitty,
            9,
            20,
            &kitty_cfg,
        );
        assert_eq!(grid.cells[0].ch, 'd');
        assert_eq!(grid.cell_fg(&grid.cells[0]), [120, 200, 80]);
        assert_eq!(grid.cells[10].ch, '$');
        assert_eq!(out.sv_commands.len(), 1);
        assert_eq!(
            out.sv_commands[0],
            PreviewCommand::Open {
                path: PathBuf::from("/tmp/a.rs"),
                line: Some(42),
                watch: false,
            }
        );
    }

    #[test]
    fn supports_sgr_styles_cursor_shapes_mouse_and_osc52_8_133() {
        let mut grid = TerminalGrid::new(40, 6, ThemePreset::TokyoNight.palette());
        let mut kitty = KittyDirectStore::default();
        let kitty_cfg = KittyConfig::default();
        let out = grid.feed(
            b"\x1b[3;4;2;9mA\x1b[0m\x1b[5 q\x1b[?1002;1006h\x1b]52;c;aGVsbG8=\x07\x1b]8;;https://example.com\x07Link\x1b]8;;\x07",
            &mut kitty,
            9,
            19,
            &kitty_cfg,
        );
        assert!(grid.cells[0].italic);
        assert_eq!(grid.cells[0].underline, UnderlineStyle::Single);
        assert!(grid.cells[0].dim);
        assert!(grid.cells[0].strikethrough);
        assert_eq!(grid.cursor_shape, CursorShape::Bar);
        assert_eq!(grid.mouse_mode, 1002);
        assert!(grid.mouse_sgr);
        assert_eq!(out.osc52_copies, vec!["hello".to_string()]);
        assert_eq!(
            grid.url_or_path_at(0, 2),
            Some(ClickedTarget::Url("https://example.com".to_string()))
        );
        assert_eq!(grid.search_matches("link").len(), 1);
    }

    #[test]
    fn responds_to_cell_size_and_kitty_query() {
        let mut grid = TerminalGrid::new(80, 24, ThemePreset::TokyoNight.palette());
        let mut kitty = KittyDirectStore::default();
        let kitty_cfg = KittyConfig::default();
        let out = grid.feed(
            b"\x1b[16t\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\",
            &mut kitty,
            9,
            19,
            &kitty_cfg,
        );
        assert_eq!(out.pty_replies.len(), 2);
        assert_eq!(out.pty_replies[0], b"\x1b[6;19;9t");
        assert_eq!(out.pty_replies[1], b"\x1b_Gi=31;OK\x1b\\");
    }

    #[test]
    fn preserves_scrollback_and_scroll_offset() {
        let mut grid = TerminalGrid::new(20, 4, ThemePreset::TokyoNight.palette());
        let mut kitty = KittyDirectStore::default();
        let kitty_cfg = KittyConfig::default();
        grid.feed(b"L1\r\nL2\r\nL3\r\nL4\r\nL5\r\nL6", &mut kitty, 9, 19, &kitty_cfg);
        assert_eq!(grid.scrollback_len(), 2);
        assert_eq!(grid.visible_cell(0, 0).ch, 'L');
        assert_eq!(grid.visible_cell(0, 1).ch, '3');
        grid.scroll_view(2);
        assert_eq!(grid.visible_cell(0, 1).ch, '1');
        grid.scroll_to_bottom();
        assert_eq!(grid.visible_cell(0, 1).ch, '3');
    }

    #[test]
    fn supports_nano_scroll_region_insert_delete_and_alt_screen() {
        let mut grid = TerminalGrid::new(20, 6, ThemePreset::TokyoNight.palette());
        let mut kitty = KittyDirectStore::default();
        let kitty_cfg = KittyConfig::default();
        grid.feed(b"shell>", &mut kitty, 9, 19, &kitty_cfg);
        grid.feed(
            b"\x1b[?1049h\x1b[1;1HHEADER\x1b[2;1HAAA\x1b[3;1HBBB\x1b[6;1HFOOTER",
            &mut kitty,
            9,
            19,
            &kitty_cfg,
        );
        grid.feed(b"\x1b[2;5r\x1b[3;1H\x1b[1LNEW", &mut kitty, 9, 19, &kitty_cfg);
        assert_eq!(grid.visible_cell(0, 0).ch, 'H');
        assert_eq!(grid.visible_cell(1, 0).ch, 'A');
        assert_eq!(grid.visible_cell(2, 0).ch, 'N');
        assert_eq!(grid.visible_cell(3, 0).ch, 'B');
        assert_eq!(grid.visible_cell(5, 0).ch, 'F');

        grid.feed(b"\x1b[3;1H\x1b[1M", &mut kitty, 9, 19, &kitty_cfg);
        assert_eq!(grid.visible_cell(2, 0).ch, 'B');
        assert_eq!(grid.visible_cell(5, 0).ch, 'F');

        grid.feed(b"\x1b[?1049l", &mut kitty, 9, 19, &kitty_cfg);
        assert_eq!(grid.visible_cell(0, 0).ch, 's');
    }

    #[test]
    fn extracts_selection_and_tracks_bracketed_paste() {
        let mut grid = TerminalGrid::new(20, 4, ThemePreset::TokyoNight.palette());
        let mut kitty = KittyDirectStore::default();
        let kitty_cfg = KittyConfig::default();
        grid.feed(b"\x1b[?2004hhello world\r\nsecond line", &mut kitty, 9, 19, &kitty_cfg);
        assert!(grid.bracketed_paste);
        let text = grid.extract_selection(
            GridPoint { row: 0, col: 6 },
            GridPoint { row: 1, col: 5 },
        );
        assert_eq!(text, "world\nsecond");
        grid.feed(b"\x1b[?2004l", &mut kitty, 9, 19, &kitty_cfg);
        assert!(!grid.bracketed_paste);
    }

    #[test]
    fn el1_clears_cursor_cell_and_palette_updates_scrollback() {
        let mut grid = TerminalGrid::new(20, 4, ThemePreset::TokyoNight.palette());
        let mut kitty = KittyDirectStore::default();
        let kitty_cfg = KittyConfig::default();
        grid.feed(b"ABCDE\x1b[1;3H\x1b[1K", &mut kitty, 9, 19, &kitty_cfg);
        assert_eq!(grid.cells[0].ch, ' ');
        assert_eq!(grid.cells[1].ch, ' ');
        assert_eq!(grid.cells[2].ch, ' ');
        assert_eq!(grid.cells[3].ch, 'D');

        grid.set_palette(ThemePreset::PaperLight.palette());
        assert_eq!(
            grid.cell_fg(&grid.cells[3]),
            ThemePreset::PaperLight.palette().fg
        );
    }

    #[test]
    fn wide_char_overwrite_and_csi_esc_recovery() {
        let mut grid = TerminalGrid::new(20, 4, ThemePreset::TokyoNight.palette());
        let mut kitty = KittyDirectStore::default();
        let kitty_cfg = KittyConfig::default();
        // Write a 2-column CJK char at col 0..2, then overwrite col 1 with 'X'
        grid.feed("中\x1b[1;2HX".as_bytes(), &mut kitty, 9, 19, &kitty_cfg);
        assert_eq!(grid.cells[0].ch, ' ');
        assert!(!grid.cells[0].continuation);
        assert_eq!(grid.cells[1].ch, 'X');
        assert!(!grid.cells[1].continuation);

        // Interleaved ESC inside incomplete CSI should start a fresh escape sequence
        grid.feed(b"\x1b[12\x1b[1;1HZ", &mut kitty, 9, 19, &kitty_cfg);
        assert_eq!(grid.cells[0].ch, 'Z');
    }

    #[test]
    fn supports_dec2026_decrqm_kitty_kbd_underlines_and_hints() {
        let mut grid = TerminalGrid::new(60, 6, ThemePreset::TokyoNight.palette());
        let mut kitty = KittyDirectStore::default();
        let kitty_cfg = KittyConfig::default();

        // DEC 2026 + DECRQM query
        let out = grid.feed(b"\x1b[?2026h\x1b[?2026$p", &mut kitty, 9, 19, &kitty_cfg);
        assert!(grid.synchronized_output);
        assert_eq!(out.pty_replies, vec![b"\x1b[?2026;1$y".to_vec()]);
        grid.feed(b"\x1b[?2026l", &mut kitty, 9, 19, &kitty_cfg);
        assert!(!grid.synchronized_output);

        // Kitty Keyboard Protocol push / query / pop
        let out = grid.feed(b"\x1b[>1u\x1b[?u", &mut kitty, 9, 19, &kitty_cfg);
        assert_eq!(grid.kitty_keyboard_flags(), 1);
        assert_eq!(out.pty_replies, vec![b"\x1b[?1u".to_vec()]);
        grid.feed(b"\x1b[<1u", &mut kitty, 9, 19, &kitty_cfg);
        assert_eq!(grid.kitty_keyboard_flags(), 0);

        // Curly underline + SGR 58 underline color
        grid.feed(
            b"\x1b[4:3;58:2::255:80:80mE\x1b[0m https://svela.dev a1b2c3d",
            &mut kitty,
            9,
            19,
            &kitty_cfg,
        );
        assert_eq!(grid.cells[0].underline, UnderlineStyle::Curly);
        assert_eq!(grid.cell_underline_color(&grid.cells[0]), Some([255, 80, 80]));

        // Quick Hints detects URL and git commit SHA
        let hints = grid.collect_visible_hints();
        assert_eq!(hints.len(), 2);
        assert_eq!(hints[0].target, HintTarget::Url("https://svela.dev".into()));
        assert_eq!(hints[1].target, HintTarget::GitHash("a1b2c3d".into()));
    }

    #[test]
    fn reflows_wrapped_lines_on_resize_and_tracks_dirty_rows() {
        let mut grid = TerminalGrid::new(20, 6, ThemePreset::TokyoNight.palette());
        let mut kitty = KittyDirectStore::default();
        let kitty_cfg = KittyConfig::default();

        // Write a 26-char logical line that soft-wraps across 2 rows at width 20
        grid.feed(b"abcdefghijklmnopqrstuvwxyz", &mut kitty, 9, 19, &kitty_cfg);
        assert_eq!(grid.visible_cell(0, 0).ch, 'a');
        assert_eq!(grid.visible_cell(1, 0).ch, 'u');
        assert_eq!(grid.visible_cell(1, 5).ch, 'z');

        // Narrow to 10 cols -> wraps into 3 rows (0..10, 10..20, 20..26)
        grid.resize(10, 6);
        assert_eq!(grid.visible_cell(0, 0).ch, 'a');
        assert_eq!(grid.visible_cell(1, 0).ch, 'k');
        assert_eq!(grid.visible_cell(2, 0).ch, 'u');
        assert_eq!(grid.visible_cell(2, 5).ch, 'z');

        // Widen back to 30 cols -> rejoins cleanly into 1 row!
        grid.resize(30, 6);
        assert_eq!(grid.visible_cell(0, 0).ch, 'a');
        assert_eq!(grid.visible_cell(0, 25).ch, 'z');
        assert_eq!(grid.visible_cell(1, 0).ch, ' ');

        // Dirty-row tracking marks only the touched row after clear_dirty()
        grid.clear_dirty();
        assert!(!grid.is_full_dirty());
        assert!(grid.dirty_rows().iter().all(|&d| !d));
        grid.feed(b"\x1b[3;1H!", &mut kitty, 9, 19, &kitty_cfg);
        assert!(!grid.is_full_dirty());
        assert!(!grid.dirty_rows()[0]);
        assert!(!grid.dirty_rows()[1]);
        assert!(grid.dirty_rows()[2]);
    }

    #[test]
    fn supports_nano_irm_cbt_decawm_decstr_and_wide_ich_dch() {
        let mut grid = TerminalGrid::new(24, 6, ThemePreset::TokyoNight.palette());
        let mut kitty = KittyDirectStore::default();
        let kitty_cfg = KittyConfig::default();

        // IRM (CSI 4 h / CSI 4 l): insert inside quotes without overwriting tail
        grid.feed(b"\"hello world\"\x1b[1;8H\x1b[4hbig \x1b[4l", &mut kitty, 9, 19, &kitty_cfg);
        let row0: String = (0..17).map(|c| grid.visible_cell(0, c).ch).collect();
        assert_eq!(row0, "\"hello big world\"");

        // CBT (CSI Z) and CHT (CSI I) tab-stop cursor navigation
        grid.feed(b"\x1b[1;15H\x1b[Z", &mut kitty, 9, 19, &kitty_cfg);
        assert_eq!(grid.cursor_x, 8);
        grid.feed(b"\x1b[I", &mut kitty, 9, 19, &kitty_cfg);
        assert_eq!(grid.cursor_x, 16);
        grid.feed(b"\x1b[2Z", &mut kitty, 9, 19, &kitty_cfg);
        assert_eq!(grid.cursor_x, 0);

        // DECAWM off (CSI ? 7 l): writing past right edge stays on same row
        grid.feed(b"\x1b[?7l\x1b[2;23HXYZ", &mut kitty, 9, 19, &kitty_cfg);
        assert_eq!(grid.cursor_y, 1);
        assert_eq!(grid.cursor_x, 23);
        assert_eq!(grid.visible_cell(1, 23).ch, 'Z');

        // DECSTR (CSI ! p) restores auto_wrap and disables insert_mode
        let out = grid.feed(b"\x1b[4h\x1b[!p\x1b[?7$p\x1b[4$p", &mut kitty, 9, 19, &kitty_cfg);
        assert_eq!(
            out.pty_replies,
            vec![b"\x1b[?7;1$y".to_vec(), b"\x1b[4;2$y".to_vec()]
        );

        // Wide emoji presentation width (✅ == 2) and clean DCH boundary cleanup
        assert_eq!(char_display_width('✅'), 2);
        assert_eq!(char_display_width('\u{200d}'), 0);
    }
}
