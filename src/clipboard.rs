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
}

pub struct ClipboardManager {
    entries: Vec<String>,
    open: bool,
    selected: usize,
}

impl ClipboardManager {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            open: false,
            selected: 0,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn record(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        self.entries.retain(|existing| existing != &text);
        self.entries.insert(0, text);
        if self.entries.len() > MAX_HISTORY_ENTRIES {
            self.entries.truncate(MAX_HISTORY_ENTRIES);
        }
        if self.selected >= self.entries.len() {
            self.selected = 0;
        }
    }

    pub fn copy(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        let _ = write_system_clipboard(&text);
        self.record(text);
    }

    pub fn paste(&mut self) -> Option<String> {
        if let Some(sys) = read_system_clipboard() {
            if !sys.is_empty() {
                self.record(sys.clone());
                return Some(sys);
            }
        }
        self.entries.first().cloned()
    }

    pub fn toggle_history(&mut self) {
        if self.open {
            self.close_history();
        } else {
            self.open_history();
        }
    }

    pub fn open_history(&mut self) {
        if let Some(sys) = read_system_clipboard() {
            if !sys.is_empty() {
                self.record(sys);
            }
        }
        self.open = true;
        self.selected = 0;
    }

    pub fn close_history(&mut self) {
        self.open = false;
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.entries.is_empty() {
            self.selected = 0;
            return;
        }
        let max_idx = self.entries.len() - 1;
        if delta < 0 {
            self.selected = self.selected.saturating_sub(delta.unsigned_abs());
        } else {
            self.selected = self.selected.saturating_add(delta as usize).min(max_idx);
        }
    }

    pub fn confirm_selection(&mut self) -> Option<String> {
        self.select_index(self.selected)
    }

    pub fn select_index(&mut self, idx: usize) -> Option<String> {
        let chosen = self.entries.get(idx)?.clone();
        self.open = false;
        let _ = write_system_clipboard(&chosen);
        self.record(chosen.clone());
        Some(chosen)
    }

    pub fn delete_selected(&mut self) {
        if self.selected < self.entries.len() {
            self.entries.remove(self.selected);
            if self.selected >= self.entries.len() && !self.entries.is_empty() {
                self.selected = self.entries.len() - 1;
            }
        }
    }
}

fn write_system_clipboard(text: &str) -> bool {
    let candidates: &[(&str, &[&str])] = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        &[
            ("wl-copy", &[]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ]
    } else {
        &[
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
            ("wl-copy", &[]),
        ]
    };

    for (cmd, args) in candidates {
        if let Ok(mut child) = Command::new(cmd)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                if stdin.write_all(text.as_bytes()).is_ok() {
                    drop(stdin);
                    let _ = child.wait();
                    return true;
                }
            }
        }
    }
    false
}

fn read_system_clipboard() -> Option<String> {
    let candidates: &[(&str, &[&str])] = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        &[
            ("wl-paste", &["--no-newline"]),
            ("xclip", &["-selection", "clipboard", "-o"]),
            ("xsel", &["--clipboard", "--output"]),
        ]
    } else {
        &[
            ("xclip", &["-selection", "clipboard", "-o"]),
            ("xsel", &["--clipboard", "--output"]),
            ("wl-paste", &["--no-newline"]),
        ]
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
    fn history_deduplicates_and_selects() {
        let mut mgr = ClipboardManager::new();
        mgr.record("first".to_string());
        mgr.record("second".to_string());
        mgr.record("first".to_string());
        assert_eq!(mgr.entries(), &["first".to_string(), "second".to_string()]);
        mgr.move_selection(1);
        assert_eq!(mgr.selected(), 1);
        let picked = mgr.confirm_selection();
        assert_eq!(picked.as_deref(), Some("second"));
        assert_eq!(mgr.entries()[0], "second");
    }
}
