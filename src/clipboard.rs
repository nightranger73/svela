use std::io::Write;
use std::process::{Command, Stdio};

const MAX_HISTORY_ENTRIES: usize = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionTarget {
    Terminal,
    SvPanel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridPoint {
    pub row: usize,
    pub col: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextSelection {
    pub target: SelectionTarget,
    pub anchor: GridPoint,
    pub focus: GridPoint,
}

impl TextSelection {
    pub fn ordered(&self) -> (GridPoint, GridPoint) {
        if (self.anchor.row, self.anchor.col) <= (self.focus.row, self.focus.col) {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }

    pub fn contains(&self, target: SelectionTarget, row: usize, col: usize) -> bool {
        if self.target != target {
            return false;
        }
        let (start, end) = self.ordered();
        if row < start.row || row > end.row {
            return false;
        }
        if start.row == end.row {
            col >= start.col && col <= end.col
        } else if row == start.row {
            col >= start.col
        } else if row == end.row {
            col <= end.col
        } else {
            true
        }
    }

    /// Shifts terminal selection rows upward after scrollback eviction.
    /// Returns `false` if the entire selection scrolled out of history.
    pub fn shift_rows_up(&mut self, evicted: usize) -> bool {
        if self.target != SelectionTarget::Terminal || evicted == 0 {
            return true;
        }
        let max_row = self.anchor.row.max(self.focus.row);
        if max_row < evicted {
            return false;
        }
        self.anchor.row = self.anchor.row.saturating_sub(evicted);
        self.focus.row = self.focus.row.saturating_sub(evicted);
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardEntry {
    pub text: String,
    pub pinned: bool,
}

pub struct ClipboardManager {
    entries: Vec<ClipboardEntry>,
    open: bool,
    selected: usize,
    filter: String,
}

impl ClipboardManager {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            open: false,
            selected: 0,
            filter: String::new(),
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn entries(&self) -> &[ClipboardEntry] {
        &self.entries
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn filtered_indices(&self) -> Vec<usize> {
        let needle = self.filter.trim().to_lowercase();
        let mut pinned = Vec::new();
        let mut normal = Vec::new();
        for (idx, entry) in self.entries.iter().enumerate() {
            if !needle.is_empty() && !entry.text.to_lowercase().contains(&needle) {
                continue;
            }
            if entry.pinned {
                pinned.push(idx);
            } else {
                normal.push(idx);
            }
        }
        pinned.extend(normal);
        pinned
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn record(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        let was_pinned = self
            .entries
            .iter()
            .find(|e| e.text == text)
            .map(|e| e.pinned)
            .unwrap_or(false);
        self.entries.retain(|existing| existing.text != text);
        self.entries.insert(
            0,
            ClipboardEntry {
                text,
                pinned: was_pinned,
            },
        );
        // Trim unpinned entries first so pinned snippets never expire
        while self.entries.len() > MAX_HISTORY_ENTRIES {
            if let Some(pos) = self.entries.iter().rposition(|e| !e.pinned) {
                self.entries.remove(pos);
            } else {
                self.entries.pop();
            }
        }
        self.clamp_selection();
    }

    pub fn copy(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        let _ = write_system_clipboard(&text, false);
        self.record(text);
    }

    pub fn copy_primary(&self, text: &str) {
        if !text.is_empty() {
            let _ = write_system_clipboard(text, true);
        }
    }

    pub fn paste(&mut self) -> Option<String> {
        if let Some(sys) = read_system_clipboard(false) {
            if !sys.is_empty() {
                self.record(sys.clone());
                return Some(sys);
            }
        }
        self.entries.first().map(|e| e.text.clone())
    }

    pub fn paste_primary(&mut self) -> Option<String> {
        if let Some(primary) = read_system_clipboard(true) {
            if !primary.is_empty() {
                return Some(primary);
            }
        }
        self.entries.first().map(|e| e.text.clone())
    }

    pub fn toggle_history(&mut self) {
        if self.open {
            self.close_history();
        } else {
            self.open_history();
        }
    }

    pub fn open_history(&mut self) {
        if let Some(sys) = read_system_clipboard(false) {
            if !sys.is_empty() {
                self.record(sys);
            }
        }
        self.open = true;
        self.selected = 0;
        self.filter.clear();
    }

    pub fn close_history(&mut self) {
        self.open = false;
        self.filter.clear();
    }

    pub fn push_filter_char(&mut self, ch: char) {
        if self.filter.len() < 64 {
            self.filter.push(ch);
            self.selected = 0;
        }
    }

    pub fn pop_filter_char(&mut self) -> bool {
        let popped = self.filter.pop().is_some();
        if popped {
            self.selected = 0;
        }
        popped
    }

    pub fn move_selection(&mut self, delta: isize) {
        let count = self.filtered_indices().len();
        if count == 0 {
            self.selected = 0;
            return;
        }
        let max_idx = count - 1;
        if delta < 0 {
            self.selected = self.selected.saturating_sub(delta.unsigned_abs());
        } else {
            self.selected = self.selected.saturating_add(delta as usize).min(max_idx);
        }
    }

    pub fn confirm_selection(&mut self) -> Option<String> {
        self.select_visible_index(self.selected)
    }

    pub fn select_visible_index(&mut self, visible_idx: usize) -> Option<String> {
        let indices = self.filtered_indices();
        let raw_idx = *indices.get(visible_idx)?;
        let chosen = self.entries.get(raw_idx)?.text.clone();
        self.open = false;
        self.filter.clear();
        let _ = write_system_clipboard(&chosen, false);
        self.record(chosen.clone());
        Some(chosen)
    }

    pub fn toggle_pin_selected(&mut self) {
        let indices = self.filtered_indices();
        if let Some(&raw_idx) = indices.get(self.selected) {
            if let Some(entry) = self.entries.get_mut(raw_idx) {
                entry.pinned = !entry.pinned;
            }
            self.clamp_selection();
        }
    }

    pub fn delete_selected(&mut self) {
        let indices = self.filtered_indices();
        if let Some(&raw_idx) = indices.get(self.selected) {
            if raw_idx < self.entries.len() {
                self.entries.remove(raw_idx);
                self.clamp_selection();
            }
        }
    }

    fn clamp_selection(&mut self) {
        let count = self.filtered_indices().len();
        if count == 0 {
            self.selected = 0;
        } else if self.selected >= count {
            self.selected = count - 1;
        }
    }
}

fn write_system_clipboard(text: &str, primary: bool) -> bool {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let candidates: &[(&str, &[&str])] = match (wayland, primary) {
        (true, false) => &[
            ("wl-copy", &[]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ],
        (true, true) => &[
            ("wl-copy", &["--primary"]),
            ("xclip", &["-selection", "primary"]),
            ("xsel", &["--primary", "--input"]),
        ],
        (false, false) => &[
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
            ("wl-copy", &[]),
        ],
        (false, true) => &[
            ("xclip", &["-selection", "primary"]),
            ("xsel", &["--primary", "--input"]),
            ("wl-copy", &["--primary"]),
        ],
    };

    for (cmd, args) in candidates {
        if let Ok(mut child) = Command::new(cmd)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            let write_ok = if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(text.as_bytes()).is_ok()
            } else {
                false
            };
            let status_ok = child.wait().map(|s| s.success()).unwrap_or(false);
            if write_ok && status_ok {
                return true;
            }
        }
    }
    false
}

fn read_system_clipboard(primary: bool) -> Option<String> {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let candidates: &[(&str, &[&str])] = match (wayland, primary) {
        (true, false) => &[
            ("wl-paste", &["--no-newline"]),
            ("xclip", &["-selection", "clipboard", "-o"]),
            ("xsel", &["--clipboard", "--output"]),
        ],
        (true, true) => &[
            ("wl-paste", &["--primary", "--no-newline"]),
            ("xclip", &["-selection", "primary", "-o"]),
            ("xsel", &["--primary", "--output"]),
        ],
        (false, false) => &[
            ("xclip", &["-selection", "clipboard", "-o"]),
            ("xsel", &["--clipboard", "--output"]),
            ("wl-paste", &["--no-newline"]),
        ],
        (false, true) => &[
            ("xclip", &["-selection", "primary", "-o"]),
            ("xsel", &["--primary", "--output"]),
            ("wl-paste", &["--primary", "--no-newline"]),
        ],
    };

    for (cmd, args) in candidates {
        if let Ok(out) = Command::new(cmd).args(*args).output() {
            if out.status.success() {
                return Some(String::from_utf8_lossy(&out.stdout).into_owned());
            }
        }
    }
    None
}

#[cfg(test)]
mod clipboard_tests {
    use super::*;

    #[test]
    fn selection_orders_and_checks_bounds() {
        let sel = TextSelection {
            target: SelectionTarget::Terminal,
            anchor: GridPoint { row: 2, col: 5 },
            focus: GridPoint { row: 1, col: 2 },
        };
        assert!(sel.contains(SelectionTarget::Terminal, 1, 2));
        assert!(sel.contains(SelectionTarget::Terminal, 1, 10));
        assert!(sel.contains(SelectionTarget::Terminal, 2, 5));
        assert!(!sel.contains(SelectionTarget::Terminal, 2, 6));
        assert!(!sel.contains(SelectionTarget::SvPanel, 1, 2));
    }

    #[test]
    fn history_filters_pins_and_selects() {
        let mut mgr = ClipboardManager::new();
        mgr.record("cargo build --release".to_string());
        mgr.record("git status".to_string());
        mgr.record("cargo build --release".to_string());
        assert_eq!(mgr.entries().len(), 2);
        assert_eq!(mgr.entries()[0].text, "cargo build --release");

        // Pin second item ("git status") -> floats to top of filtered view
        mgr.move_selection(1);
        mgr.toggle_pin_selected();
        let vis = mgr.filtered_indices();
        assert_eq!(mgr.entries()[vis[0]].text, "git status");
        assert!(mgr.entries()[vis[0]].pinned);

        // Filter narrows to "cargo"
        for ch in "cargo".chars() {
            mgr.push_filter_char(ch);
        }
        assert_eq!(mgr.filtered_indices().len(), 1);
        let picked = mgr.confirm_selection();
        assert_eq!(picked.as_deref(), Some("cargo build --release"));
    }
}
