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
    pub underline: bool,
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
            underline: false,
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

struct SavedScreen {
    cells: Vec<Cell>,
    cols: usize,
    rows: usize,
    cursor_x: usize,
    cursor_y: usize,
    scroll_top: usize,
    scroll_bottom: usize,
    pending_wrap: bool,
    origin_mode: bool,
}

struct SavedCursorState {
    x: usize,
    y: usize,
    fg: CellColor,
    bg: Option<CellColor>,
    bold: bool,
    italic: bool,
    underline: bool,
    dim: bool,
    strikethrough: bool,
    inverse: bool,
}

pub struct TerminalGrid {
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<Cell>,
    scrollback: VecDeque<Vec<Cell>>,
    scroll_offset: usize,
    alt_screen: Option<SavedScreen>,
    scroll_top: usize,
    scroll_bottom: usize,
    origin_mode: bool,
    pub cursor_x: usize,
    pub cursor_y: usize,
    pub cursor_visible: bool,
    pub cursor_shape: CursorShape,
    pub bracketed_paste: bool,
    pub app_cursor_keys: bool,
    pub mouse_mode: u16,
    pub mouse_sgr: bool,
    pub cwd: Option<PathBuf>,
    pending_wrap: bool,
    saved_cursor: SavedCursorState,
    last_char: char,
    palette: ThemePalette,
    cur_fg: CellColor,
    cur_bg: Option<CellColor>,
    cur_bold: bool,
    cur_italic: bool,
    cur_underline: bool,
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
            scrollback: VecDeque::with_capacity(512),
            scroll_offset: 0,
            alt_screen: None,
            scroll_top: 0,
            scroll_bottom: rows.saturating_sub(1),
            origin_mode: false,
            cursor_x: 0,
            cursor_y: 0,
            cursor_visible: true,
            cursor_shape: CursorShape::Block,
            bracketed_paste: false,
            app_cursor_keys: false,
            mouse_mode: 0,
            mouse_sgr: false,
            cwd: None,
            pending_wrap: false,
            saved_cursor: SavedCursorState {
                x: 0,
                y: 0,
                fg: CellColor::DefaultFg,
                bg: None,
                bold: false,
                italic: false,
                underline: false,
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
            cur_underline: false,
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
            underline: false,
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
    }

    pub fn scroll_to_bottom(&mut self) {
        self.scroll_offset = 0;
    }

    pub fn scroll_to_abs_row(&mut self, abs_row: usize) {
        if self.in_alt_screen() {
            return;
        }
        let hist_len = self.scrollback.len();
        let target_top = abs_row.saturating_sub(self.rows / 3);
        if target_top >= hist_len {
            self.scroll_offset = 0;
        } else {
            self.scroll_offset = (hist_len - target_top).min(hist_len);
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
                return true;
            }
        } else if dir > 0 {
            if let Some(&next) = self.prompt_rows.iter().find(|&&r| r > cur_top) {
                let hist_len = self.scrollback.len();
                self.scroll_offset = hist_len.saturating_sub(next).min(hist_len);
                return true;
            } else if self.scroll_offset > 0 {
                self.scroll_offset = 0;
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
            self.scrollback.get(abs_row).and_then(|r| r.get(col).copied())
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
                .and_then(|line| line.get(col).copied())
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
        self.scroll_top = 0;
        self.scroll_bottom = new_rows.saturating_sub(1);
        self.cursor_x = self.cursor_x.min(new_cols.saturating_sub(1));
        self.cursor_y = self.cursor_y.min(new_rows.saturating_sub(1));
        self.pending_wrap = false;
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
            cols: self.cols,
            rows: self.rows,
            cursor_x: self.cursor_x,
            cursor_y: self.cursor_y,
            scroll_top: self.scroll_top,
            scroll_bottom: self.scroll_bottom,
            pending_wrap: self.pending_wrap,
            origin_mode: self.origin_mode,
        };
        self.alt_screen = Some(saved);
        self.scroll_offset = 0;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows.saturating_sub(1);
        self.origin_mode = false;
        self.cursor_x = 0;
        self.cursor_y = 0;
        self.pending_wrap = false;
    }

    fn leave_alt_screen(&mut self, restore_cursor: bool, kitty: &mut KittyDirectStore) {
        kitty.clear_placements(true);
        if let Some(saved) = self.alt_screen.take() {
            if saved.cols == self.cols && saved.rows == self.rows {
                self.cells = saved.cells;
            } else {
                let mut resized = vec![Cell::blank(); self.cols * self.rows];
                let copy_rows = saved.rows.min(self.rows);
                let copy_cols = saved.cols.min(self.cols);
                for r in 0..copy_rows {
                    for c in 0..copy_cols {
                        resized[r * self.cols + c] = saved.cells[r * saved.cols + c];
                    }
                }
                self.cells = resized;
            }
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
        }
        if restore_cursor {
            self.restore_cursor();
        }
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
                b'(' | b')' | b'*' | b'+' => {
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
                    self.app_cursor_keys = false;
                    self.bracketed_paste = false;
                    self.mouse_mode = 0;
                    self.mouse_sgr = false;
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
            self.cursor_x = 0;
            self.line_feed(kitty, outcome);
            self.pending_wrap = false;
        }

        if width == 2 && self.cursor_x + 1 >= self.cols {
            self.cursor_x = 0;
            self.line_feed(kitty, outcome);
        }

        self.clear_wide_overlap(self.cursor_y, self.cursor_x);
        if width == 2 && self.cursor_x + 1 < self.cols {
            self.clear_wide_overlap(self.cursor_y, self.cursor_x + 1);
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
                dim: self.cur_dim,
                strikethrough: self.cur_strikethrough,
                hyperlink_id: self.cur_hyperlink,
                continuation: true,
            };
        }

        if self.cursor_x + width >= self.cols {
            self.cursor_x = self.cols.saturating_sub(1);
            self.pending_wrap = true;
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
                self.scrollback
                    .push_back(self.cells[row_start..row_end].to_vec());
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
        }
        let clear_start = (bottom + 1 - n) * self.cols;
        let clear_end = (bottom + 1) * self.cols;
        self.cells[clear_start..clear_end].fill(blank);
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
        }
        let clear_start = top * self.cols;
        let clear_end = (top + n) * self.cols;
        self.cells[clear_start..clear_end].fill(blank);
    }

    fn clear_all(&mut self, kitty: &mut KittyDirectStore) {
        let blank = self.blank_cell();
        self.cells.fill(blank);
        kitty.clear_placements(self.in_alt_screen());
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
                    }
                    1 => {
                        let end = (self.cursor_y * self.cols + self.cursor_x + 1).min(self.cells.len());
                        self.cells[..end].fill(blank);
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
                    }
                    1 => {
                        let cur_inc = (cur + 1).min(row_end);
                        self.cells[row_start..cur_inc].fill(blank);
                    }
                    2 => {
                        self.cells[row_start..row_end].fill(blank);
                    }
                    _ => {}
                }
            }
            'X' => {
                let blank = self.blank_cell();
                let n = p0.max(1);
                let row_start = self.cursor_y * self.cols;
                let start = (row_start + self.cursor_x).min(self.cells.len());
                let end = (start + n).min(row_start + self.cols).min(self.cells.len());
                self.cells[start..end].fill(blank);
            }
            '@' => {
                let blank = self.blank_cell();
                let n = p0.max(1).min(self.cols.saturating_sub(self.cursor_x));
                let row_start = self.cursor_y * self.cols;
                for x in (self.cursor_x + n..self.cols).rev() {
                    self.cells[row_start + x] = self.cells[row_start + x - n];
                }
                for x in self.cursor_x..(self.cursor_x + n) {
                    self.cells[row_start + x] = blank;
                }
            }
            'P' => {
                let blank = self.blank_cell();
                let n = p0.max(1);
                let row_start = self.cursor_y * self.cols;
                let cur = self.cursor_x.min(self.cols);
                let del = n.min(self.cols.saturating_sub(cur));
                for x in cur..(self.cols - del) {
                    self.cells[row_start + x] = self.cells[row_start + x + del];
                }
                for x in (self.cols - del)..self.cols {
                    self.cells[row_start + x] = blank;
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
                    (4, m) => self.cur_underline = m > 0,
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
                    (38, 2) | (48, 2) => {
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
                        if code == 38 {
                            self.cur_fg = CellColor::Rgb([r, g, b]);
                        } else {
                            self.cur_bg = Some(CellColor::Rgb([r, g, b]));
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
                4 => self.cur_underline = true,
                7 => self.cur_inverse = true,
                9 => self.cur_strikethrough = true,
                22 => {
                    self.cur_bold = false;
                    self.cur_dim = false;
                }
                23 => self.cur_italic = false,
                24 => self.cur_underline = false,
                27 => self.cur_inverse = false,
                29 => self.cur_strikethrough = false,
                30..=37 => self.cur_fg = CellColor::Ansi((val - 30) as u8),
                39 => self.cur_fg = CellColor::DefaultFg,
                40..=47 => self.cur_bg = Some(CellColor::Ansi((val - 40) as u8)),
                49 => self.cur_bg = None,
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
        self.cur_underline = false;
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
    if (0x0300..=0x036f).contains(&cp)
        || (0xfe00..=0xfe0f).contains(&cp)
        || cp == 0x200d
        || cp == 0x200b
    {
        return 0;
    }
    if (0x1100..=0x115f).contains(&cp)
        || (0x2e80..=0xa4cf).contains(&cp)
        || (0xac00..=0xd7a3).contains(&cp)
        || (0xf900..=0xfaff).contains(&cp)
        || (0xfe10..=0xfe6f).contains(&cp)
        || (0xff00..=0xff60).contains(&cp)
        || (0x1f300..=0x1faff).contains(&cp)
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
        assert!(grid.cells[0].underline);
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
}
