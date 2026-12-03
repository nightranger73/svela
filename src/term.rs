use crate::config::ThemePalette;
use crate::kitty::{KittyActionOutcome, KittyDirectStore};
use crate::sv_panel::PreviewCommand;
use std::collections::VecDeque;
use std::path::PathBuf;

const MAX_SCROLLBACK_LINES: usize = 5000;

#[derive(Debug, Clone, Copy)]
pub struct Cell {
    pub ch: char,
    pub fg: [u8; 3],
    pub bg: Option<[u8; 3]>,
    pub bold: bool,
    pub continuation: bool,
}

impl Cell {
    fn blank(fg: [u8; 3]) -> Self {
        Self {
            ch: ' ',
            fg,
            bg: None,
            bold: false,
            continuation: false,
        }
    }
}

#[derive(Default)]
pub struct FeedOutcome {
    pub sv_commands: Vec<PreviewCommand>,
    pub window_title: Option<String>,
    pub pty_replies: Vec<Vec<u8>>,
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

pub struct TerminalGrid {
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<Cell>,
    scrollback: VecDeque<Vec<Cell>>,
    scroll_offset: usize,
    pub cursor_x: usize,
    pub cursor_y: usize,
    pub cursor_visible: bool,
    pending_wrap: bool,
    saved_cursor: (usize, usize, [u8; 3], Option<[u8; 3]>, bool, bool),
    last_char: char,
    palette: ThemePalette,
    cur_fg: [u8; 3],
    cur_bg: Option<[u8; 3]>,
    cur_bold: bool,
    cur_inverse: bool,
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
            cells: vec![Cell::blank(palette.fg); cols * rows],
            scrollback: VecDeque::with_capacity(512),
            scroll_offset: 0,
            cursor_x: 0,
            cursor_y: 0,
            cursor_visible: true,
            pending_wrap: false,
            saved_cursor: (0, 0, palette.fg, None, false, false),
            last_char: ' ',
            palette,
            cur_fg: palette.fg,
            cur_bg: None,
            cur_bold: false,
            cur_inverse: false,
            state: ParserState::Ground,
            buf: Vec::with_capacity(256),
            utf8_buf: Vec::with_capacity(4),
        }
    }

    pub fn scroll_offset(&self) -> usize {
        self.scroll_offset.min(self.scrollback.len())
    }

    pub fn scrollback_len(&self) -> usize {
        self.scrollback.len()
    }

    pub fn scroll_view(&mut self, delta_lines: isize) {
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

    pub fn visible_cell(&self, row: usize, col: usize) -> Cell {
        let hist_len = self.scrollback.len();
        let offset = self.scroll_offset.min(hist_len);
        let virt = hist_len + row - offset;
        if virt < hist_len {
            self.scrollback
                .get(virt)
                .and_then(|line| line.get(col).copied())
                .unwrap_or_else(|| Cell::blank(self.palette.fg))
        } else {
            let grid_r = virt - hist_len;
            self.cells
                .get(grid_r * self.cols + col)
                .copied()
                .unwrap_or_else(|| Cell::blank(self.palette.fg))
        }
    }

    pub fn resize(&mut self, new_cols: usize, new_rows: usize) {
        let new_cols = new_cols.max(10);
        let new_rows = new_rows.max(4);
        if new_cols == self.cols && new_rows == self.rows {
            return;
        }
        let mut next = vec![Cell::blank(self.palette.fg); new_cols * new_rows];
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
        self.cursor_x = self.cursor_x.min(new_cols.saturating_sub(1));
        self.cursor_y = self.cursor_y.min(new_rows.saturating_sub(1));
        self.pending_wrap = false;
    }

    pub fn feed(
        &mut self,
        bytes: &[u8],
        kitty: &mut KittyDirectStore,
        cell_w: usize,
        cell_h: usize,
        max_inline_height_px: usize,
    ) -> FeedOutcome {
        let mut outcome = FeedOutcome::default();
        for &b in bytes {
            self.process_byte(b, kitty, cell_w, cell_h, max_inline_height_px, &mut outcome);
        }
        outcome
    }

    fn process_byte(
        &mut self,
        b: u8,
        kitty: &mut KittyDirectStore,
        cell_w: usize,
        cell_h: usize,
        max_inline_height_px: usize,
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
                                self.put_char(ch, kitty);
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
                        self.line_feed(kitty);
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
                    0x20..=0x7e => self.put_char(b as char, kitty),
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
                    self.line_feed(kitty);
                    self.state = ParserState::Ground;
                }
                b'E' => {
                    self.cursor_x = 0;
                    self.pending_wrap = false;
                    self.line_feed(kitty);
                    self.state = ParserState::Ground;
                }
                b'M' => {
                    self.pending_wrap = false;
                    if self.cursor_y > 0 {
                        self.cursor_y -= 1;
                    }
                    self.state = ParserState::Ground;
                }
                b'c' => {
                    self.clear_all(kitty);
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
                if (0x40..=0x7e).contains(&b) {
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
                _ => {
                    if self.buf.len() < 4096 {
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
                            max_inline_height_px,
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
                                // Kitty spec: advance cursor to the cell right after the bottom-right corner
                                for _ in 0..rows_occupied.saturating_sub(1) {
                                    self.line_feed(kitty);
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
        self.saved_cursor = (
            self.cursor_x,
            self.cursor_y,
            self.cur_fg,
            self.cur_bg,
            self.cur_bold,
            self.cur_inverse,
        );
    }

    fn restore_cursor(&mut self) {
        let (x, y, fg, bg, bold, inv) = self.saved_cursor;
        self.cursor_x = x.min(self.cols.saturating_sub(1));
        self.cursor_y = y.min(self.rows.saturating_sub(1));
        self.cur_fg = fg;
        self.cur_bg = bg;
        self.cur_bold = bold;
        self.cur_inverse = inv;
        self.pending_wrap = false;
    }

    fn put_char(&mut self, ch: char, kitty: &mut KittyDirectStore) {
        let width = char_display_width(ch);
        if width == 0 {
            return;
        }
        self.last_char = ch;

        if self.pending_wrap {
            self.cursor_x = 0;
            self.line_feed(kitty);
            self.pending_wrap = false;
        }

        if width == 2 && self.cursor_x + 1 >= self.cols {
            self.cursor_x = 0;
            self.line_feed(kitty);
        }

        let idx = self.cursor_y * self.cols + self.cursor_x;
        let (fg, bg) = if self.cur_inverse {
            (self.cur_bg.unwrap_or(self.palette.bg), Some(self.cur_fg))
        } else {
            (self.cur_fg, self.cur_bg)
        };
        if idx < self.cells.len() {
            self.cells[idx] = Cell {
                ch,
                fg,
                bg,
                bold: self.cur_bold,
                continuation: false,
            };
        }
        if width == 2 && idx + 1 < self.cells.len() {
            self.cells[idx + 1] = Cell {
                ch: ' ',
                fg,
                bg,
                bold: self.cur_bold,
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

    fn line_feed(&mut self, kitty: &mut KittyDirectStore) {
        if self.cursor_y + 1 < self.rows {
            self.cursor_y += 1;
        } else {
            self.scroll_up(1, kitty);
        }
    }

    fn scroll_up(&mut self, n: usize, kitty: &mut KittyDirectStore) {
        let n = n.min(self.rows);
        if n == 0 {
            return;
        }
        for r in 0..n {
            let row_start = r * self.cols;
            let row_end = (row_start + self.cols).min(self.cells.len());
            self.scrollback.push_back(self.cells[row_start..row_end].to_vec());
            if self.scrollback.len() > MAX_SCROLLBACK_LINES {
                self.scrollback.pop_front();
            }
        }
        if self.scroll_offset > 0 {
            self.scroll_offset = (self.scroll_offset + n).min(self.scrollback.len());
        }
        let shift = n * self.cols;
        self.cells.copy_within(shift.., 0);
        let start = self.cells.len() - shift;
        for cell in &mut self.cells[start..] {
            *cell = Cell::blank(self.palette.fg);
        }
        kitty.scroll_up(n);
    }

    fn clear_all(&mut self, kitty: &mut KittyDirectStore) {
        for cell in &mut self.cells {
            *cell = Cell::blank(self.palette.fg);
        }
        kitty.clear_placements();
    }

    fn handle_osc(&mut self, seq: &str, outcome: &mut FeedOutcome) {
        if let Some(rest) = seq.strip_prefix("777;sv;") {
            if let Some(path) = rest.strip_prefix("open;") {
                outcome
                    .sv_commands
                    .push(PreviewCommand::Open(PathBuf::from(path.trim())));
            } else if rest.trim() == "close" {
                outcome.sv_commands.push(PreviewCommand::Close);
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
            if action == 'h' && p0 == 25 {
                self.cursor_visible = true;
            } else if action == 'l' && p0 == 25 {
                self.cursor_visible = false;
            }
            return;
        }

        if is_secondary {
            match action {
                'c' => outcome.pty_replies.push(b"\x1b[>1;10;0c".to_vec()),
                'q' => outcome.pty_replies.push(b"\x1bP>|svela 0.1.0\x1b\\".to_vec()),
                _ => {}
            }
            return;
        }

        match action {
            'A' => {
                self.pending_wrap = false;
                self.cursor_y = self.cursor_y.saturating_sub(p0.max(1));
            }
            'B' => {
                self.pending_wrap = false;
                self.cursor_y = (self.cursor_y + p0.max(1)).min(self.rows.saturating_sub(1));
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
                self.cursor_y = p0.saturating_sub(1).min(self.rows.saturating_sub(1));
            }
            'H' | 'f' => {
                self.pending_wrap = false;
                self.cursor_y = p0.saturating_sub(1).min(self.rows.saturating_sub(1));
                self.cursor_x = p1.saturating_sub(1).min(self.cols.saturating_sub(1));
            }
            's' => self.save_cursor(),
            'u' => self.restore_cursor(),
            'b' => {
                let count = p0.max(1).min(self.cols * 2);
                let ch = self.last_char;
                for _ in 0..count {
                    self.put_char(ch, kitty);
                }
            }
            'J' => {
                self.pending_wrap = false;
                match p0 {
                    2 => self.clear_all(kitty),
                    3 => {
                        self.clear_all(kitty);
                        self.scrollback.clear();
                        self.scroll_offset = 0;
                    }
                    0 => {
                        let start = (self.cursor_y * self.cols + self.cursor_x).min(self.cells.len());
                        for c in &mut self.cells[start..] {
                            *c = Cell::blank(self.palette.fg);
                        }
                    }
                    1 => {
                        let end = (self.cursor_y * self.cols + self.cursor_x + 1).min(self.cells.len());
                        for c in &mut self.cells[..end] {
                            *c = Cell::blank(self.palette.fg);
                        }
                    }
                    _ => {}
                }
            }
            'K' => {
                self.pending_wrap = false;
                let row_start = self.cursor_y * self.cols;
                let row_end = (row_start + self.cols).min(self.cells.len());
                let cur = (row_start + self.cursor_x).min(row_end);
                match p0 {
                    0 => {
                        for c in &mut self.cells[cur..row_end] {
                            *c = Cell::blank(self.palette.fg);
                        }
                    }
                    1 => {
                        for c in &mut self.cells[row_start..cur] {
                            *c = Cell::blank(self.palette.fg);
                        }
                    }
                    2 => {
                        for c in &mut self.cells[row_start..row_end] {
                            *c = Cell::blank(self.palette.fg);
                        }
                    }
                    _ => {}
                }
            }
            'X' => {
                let n = p0.max(1);
                let row_start = self.cursor_y * self.cols;
                let start = (row_start + self.cursor_x).min(self.cells.len());
                let end = (start + n).min(row_start + self.cols).min(self.cells.len());
                for c in &mut self.cells[start..end] {
                    *c = Cell::blank(self.palette.fg);
                }
            }
            '@' => {
                let n = p0.max(1).min(self.cols.saturating_sub(self.cursor_x));
                let row_start = self.cursor_y * self.cols;
                for x in (self.cursor_x + n..self.cols).rev() {
                    self.cells[row_start + x] = self.cells[row_start + x - n];
                }
                for x in self.cursor_x..(self.cursor_x + n) {
                    self.cells[row_start + x] = Cell::blank(self.palette.fg);
                }
            }
            'P' => {
                let n = p0.max(1);
                let row_start = self.cursor_y * self.cols;
                let cur = self.cursor_x.min(self.cols);
                let del = n.min(self.cols.saturating_sub(cur));
                for x in cur..(self.cols - del) {
                    self.cells[row_start + x] = self.cells[row_start + x + del];
                }
                for x in (self.cols - del)..self.cols {
                    self.cells[row_start + x] = Cell::blank(self.palette.fg);
                }
            }
            'S' => self.scroll_up(p0.max(1), kitty),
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
                    (38, 5) => {
                        if let Some(idx) = parts.get(2).and_then(|s| s.parse::<u8>().ok()) {
                            self.cur_fg = self.ansi256(idx);
                        }
                    }
                    (48, 5) => {
                        if let Some(idx) = parts.get(2).and_then(|s| s.parse::<u8>().ok()) {
                            self.cur_bg = Some(self.ansi256(idx));
                        }
                    }
                    (38, 2) | (48, 2) => {
                        // ISO-8613-6: 38:2:colorspace:R:G:B or 38:2:R:G:B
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
                            self.cur_fg = [r, g, b];
                        } else {
                            self.cur_bg = Some([r, g, b]);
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
                22 => self.cur_bold = false,
                7 => self.cur_inverse = true,
                27 => self.cur_inverse = false,
                30..=37 => self.cur_fg = self.palette.ansi[val - 30],
                39 => self.cur_fg = self.palette.fg,
                40..=47 => self.cur_bg = Some(self.palette.ansi[val - 40]),
                49 => self.cur_bg = None,
                90..=97 => self.cur_fg = self.palette.ansi[8 + (val - 90)],
                100..=107 => self.cur_bg = Some(self.palette.ansi[8 + (val - 100)]),
                38 if i + 2 < tokens.len() && tokens[i + 1] == "5" => {
                    let idx = tokens[i + 2].parse::<u8>().unwrap_or(0);
                    self.cur_fg = self.ansi256(idx);
                    i += 2;
                }
                48 if i + 2 < tokens.len() && tokens[i + 1] == "5" => {
                    let idx = tokens[i + 2].parse::<u8>().unwrap_or(0);
                    self.cur_bg = Some(self.ansi256(idx));
                    i += 2;
                }
                38 if i + 4 < tokens.len() && tokens[i + 1] == "2" => {
                    self.cur_fg = [
                        tokens[i + 2].parse::<u8>().unwrap_or(0),
                        tokens[i + 3].parse::<u8>().unwrap_or(0),
                        tokens[i + 4].parse::<u8>().unwrap_or(0),
                    ];
                    i += 4;
                }
                48 if i + 4 < tokens.len() && tokens[i + 1] == "2" => {
                    self.cur_bg = Some([
                        tokens[i + 2].parse::<u8>().unwrap_or(0),
                        tokens[i + 3].parse::<u8>().unwrap_or(0),
                        tokens[i + 4].parse::<u8>().unwrap_or(0),
                    ]);
                    i += 4;
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn reset_style(&mut self) {
        self.cur_fg = self.palette.fg;
        self.cur_bg = None;
        self.cur_bold = false;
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
        let out = grid.feed(
            b"\x1b[38:2::120:200:80mdev@linux\x1b[0m $ \x1b]777;sv;open;/tmp/a.rs\x07",
            &mut kitty,
            9,
            20,
            260,
        );
        assert_eq!(grid.cells[0].ch, 'd');
        assert_eq!(grid.cells[0].fg, [120, 200, 80]);
        assert_eq!(grid.cells[10].ch, '$');
        assert_eq!(out.sv_commands.len(), 1);
    }

    #[test]
    fn responds_to_cell_size_and_kitty_query() {
        let mut grid = TerminalGrid::new(80, 24, ThemePreset::TokyoNight.palette());
        let mut kitty = KittyDirectStore::default();
        let out = grid.feed(
            b"\x1b[16t\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\",
            &mut kitty,
            9,
            19,
            260,
        );
        assert_eq!(out.pty_replies.len(), 2);
        assert_eq!(out.pty_replies[0], b"\x1b[6;19;9t");
        assert_eq!(out.pty_replies[1], b"\x1b_Gi=31;OK\x1b\\");
    }

    #[test]
    fn preserves_scrollback_and_scroll_offset() {
        let mut grid = TerminalGrid::new(20, 4, ThemePreset::TokyoNight.palette());
        let mut kitty = KittyDirectStore::default();
        grid.feed(b"L1\r\nL2\r\nL3\r\nL4\r\nL5\r\nL6", &mut kitty, 9, 19, 260);
        assert_eq!(grid.scrollback_len(), 2);
        assert_eq!(grid.visible_cell(0, 0).ch, 'L');
        assert_eq!(grid.visible_cell(0, 1).ch, '3');
        grid.scroll_view(2);
        assert_eq!(grid.visible_cell(0, 1).ch, '1');
        grid.scroll_to_bottom();
        assert_eq!(grid.visible_cell(0, 1).ch, '3');
    }
}
