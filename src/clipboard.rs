use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MAX_HISTORY_ENTRIES: usize = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionTarget {
    Terminal,
    SvPanel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardReadKind {
    Paste,
    PastePrimary,
    SyncHistory,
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
    storage_path: Option<PathBuf>,
    open: bool,
    selected: usize,
    filter: String,
}

impl ClipboardManager {
    pub fn new() -> Self {
        Self::new_with_storage(default_clipboard_storage_path())
    }

    pub fn new_with_storage(storage_path: Option<PathBuf>) -> Self {
        let mut entries = Vec::new();
        if let Some(path) = storage_path.as_deref() {
            for pinned_text in load_pinned_entries(path) {
                if !pinned_text.is_empty() && !entries.iter().any(|e: &ClipboardEntry| e.text == pinned_text) {
                    entries.push(ClipboardEntry {
                        text: pinned_text,
                        pinned: true,
                    });
                }
            }
            if entries.len() > MAX_HISTORY_ENTRIES {
                entries.truncate(MAX_HISTORY_ENTRIES);
            }
        }
        Self {
            entries,
            storage_path,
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

    pub fn latest_entry(&self) -> Option<String> {
        self.entries.first().map(|e| e.text.clone())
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
        let mut evicted_pin = false;
        while self.entries.len() > MAX_HISTORY_ENTRIES {
            if let Some(pos) = self.entries.iter().rposition(|e| !e.pinned) {
                self.entries.remove(pos);
            } else if let Some(popped) = self.entries.pop() {
                evicted_pin |= popped.pinned;
            }
        }
        if was_pinned || evicted_pin {
            self.persist_pins();
        }
        self.clamp_selection();
    }

    pub fn copy(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        write_system_clipboard_async(text.clone(), false);
        self.record(text);
    }

    pub fn copy_primary(&self, text: &str) {
        if !text.is_empty() {
            write_system_clipboard_async(text.to_string(), true);
        }
    }

    /// Reads the system clipboard asynchronously off the UI thread and invokes `on_done`.
    pub fn spawn_system_read<F>(primary: bool, on_done: F)
    where
        F: FnOnce(Option<String>) + Send + 'static,
    {
        std::thread::spawn(move || {
            let text = read_system_clipboard(primary);
            on_done(text);
        });
    }

    /// Toggles the history overlay without blocking on external clipboard tools.
    /// Returns `true` when the overlay was just opened (caller should kick off async sync).
    pub fn toggle_history_instant(&mut self) -> bool {
        if self.open {
            self.close_history();
            false
        } else {
            self.open = true;
            self.selected = 0;
            self.filter.clear();
            true
        }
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
        write_system_clipboard_async(chosen.clone(), false);
        self.record(chosen.clone());
        Some(chosen)
    }

    pub fn toggle_pin_selected(&mut self) {
        let indices = self.filtered_indices();
        if let Some(&raw_idx) = indices.get(self.selected) {
            if let Some(entry) = self.entries.get_mut(raw_idx) {
                entry.pinned = !entry.pinned;
                self.persist_pins();
            }
            self.clamp_selection();
        }
    }

    pub fn delete_selected(&mut self) {
        let indices = self.filtered_indices();
        if let Some(&raw_idx) = indices.get(self.selected) {
            if raw_idx < self.entries.len() {
                let removed = self.entries.remove(raw_idx);
                if removed.pinned {
                    self.persist_pins();
                }
                self.clamp_selection();
            }
        }
    }

    fn persist_pins(&self) {
        let Some(path) = self.storage_path.as_deref() else {
            return;
        };
        let pinned: Vec<&str> = self
            .entries
            .iter()
            .filter(|e| e.pinned)
            .map(|e| e.text.as_str())
            .collect();
        let _ = save_pinned_entries(path, &pinned);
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

fn default_clipboard_storage_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.trim().is_empty() {
            return Some(PathBuf::from(xdg).join("svela").join("clipboard.json"));
        }
    }
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("svela")
            .join("clipboard.json"),
    )
}

fn load_pinned_entries(path: &Path) -> Vec<String> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    decode_json_string_array(&raw).unwrap_or_default()
}

fn save_pinned_entries(path: &Path, pins: &[&str]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let encoded = encode_json_string_array(pins);
    let tmp_path = path.with_extension("json.tmp");
    fs::write(&tmp_path, encoded)?;
    fs::rename(&tmp_path, path)?;
    Ok(())
}

fn encode_json_string_array(items: &[&str]) -> String {
    let mut out = String::from("[\n");
    for (idx, item) in items.iter().enumerate() {
        out.push_str("  \"");
        for ch in item.chars() {
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\u{08}' => out.push_str("\\b"),
                '\u{0c}' => out.push_str("\\f"),
                c if (c as u32) < 0x20 => {
                    out.push_str(&format!("\\u{:04x}", c as u32));
                }
                c => out.push(c),
            }
        }
        out.push('"');
        if idx + 1 < items.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("]\n");
    out
}

fn decode_json_string_array(input: &str) -> Option<Vec<String>> {
    let mut chars = input.chars().peekable();
    let skip_ws = |it: &mut std::iter::Peekable<std::str::Chars<'_>>| {
        while matches!(it.peek(), Some(c) if c.is_ascii_whitespace()) {
            it.next();
        }
    };

    skip_ws(&mut chars);
    if chars.next()? != '[' {
        return None;
    }

    let mut out = Vec::new();
    loop {
        skip_ws(&mut chars);
        match chars.peek().copied()? {
            ']' => {
                chars.next();
                return Some(out);
            }
            '"' => {
                chars.next();
                let mut s = String::new();
                while let Some(ch) = chars.next() {
                    match ch {
                        '"' => break,
                        '\\' => match chars.next()? {
                            '"' => s.push('"'),
                            '\\' => s.push('\\'),
                            '/' => s.push('/'),
                            'b' => s.push('\u{08}'),
                            'f' => s.push('\u{0c}'),
                            'n' => s.push('\n'),
                            'r' => s.push('\r'),
                            't' => s.push('\t'),
                            'u' => {
                                let code = read_hex4(&mut chars)?;
                                if (0xD800..=0xDBFF).contains(&code) {
                                    // Surrogate pair
                                    if chars.next()? != '\\' || chars.next()? != 'u' {
                                        return None;
                                    }
                                    let low = read_hex4(&mut chars)?;
                                    if !(0xDC00..=0xDFFF).contains(&low) {
                                        return None;
                                    }
                                    let cp = 0x10000
                                        + (((code as u32 - 0xD800) << 10)
                                            | (low as u32 - 0xDC00));
                                    s.push(char::from_u32(cp)?);
                                } else {
                                    s.push(char::from_u32(code as u32)?);
                                }
                            }
                            _ => return None,
                        },
                        other => s.push(other),
                    }
                }
                out.push(s);
                skip_ws(&mut chars);
                match chars.peek().copied()? {
                    ',' => {
                        chars.next();
                    }
                    ']' => {}
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
}

fn read_hex4(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<u16> {
    let mut val = 0u16;
    for _ in 0..4 {
        let d = chars.next()?.to_digit(16)? as u16;
        val = (val << 4) | d;
    }
    Some(val)
}

fn write_system_clipboard_async(text: String, primary: bool) {
    std::thread::spawn(move || {
        let _ = write_system_clipboard(&text, primary);
    });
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
    use std::time::{SystemTime, UNIX_EPOCH};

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
        let mut mgr = ClipboardManager::new_with_storage(None);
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

    #[test]
    fn persists_pinned_snippets_across_restarts_with_escaping() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "svela_clip_test_{}_{}",
            std::process::id(),
            nanos
        ));
        let path = dir.join("clipboard.json");

        let snippet = "echo \"hello\\world\"\n\t🚀 Café";
        {
            let mut mgr = ClipboardManager::new_with_storage(Some(path.clone()));
            mgr.record("temporary unpinned".to_string());
            mgr.record(snippet.to_string());
            mgr.toggle_pin_selected();
        }

        // Reload in a fresh manager: only pinned snippet survives
        let reloaded = ClipboardManager::new_with_storage(Some(path.clone()));
        assert_eq!(reloaded.entries().len(), 1);
        assert_eq!(reloaded.entries()[0].text, snippet);
        assert!(reloaded.entries()[0].pinned);

        let _ = fs::remove_dir_all(&dir);
    }
}
