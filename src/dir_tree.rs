use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const MAX_TREE_DEPTH: usize = 6;
const MAX_TREE_ENTRIES: usize = 400;

#[derive(Debug, Clone)]
pub struct DirTreeEntry {
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub expanded: bool,
    pub has_children: bool,
    pub is_parent: bool,
}

pub struct DirTreePanel {
    open: bool,
    root: PathBuf,
    active_cwd: PathBuf,
    expanded: HashSet<PathBuf>,
    show_hidden: bool,
    entries: Vec<DirTreeEntry>,
    selected: usize,
}

impl Default for DirTreePanel {
    fn default() -> Self {
        Self::new()
    }
}

impl DirTreePanel {
    pub fn new() -> Self {
        let initial = default_start_dir();
        Self {
            open: false,
            root: initial.clone(),
            active_cwd: initial,
            expanded: HashSet::new(),
            show_hidden: false,
            entries: Vec::new(),
            selected: 0,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn active_cwd(&self) -> &Path {
        &self.active_cwd
    }

    pub fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    pub fn entries(&self) -> &[DirTreeEntry] {
        &self.entries
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn selected_path(&self) -> Option<&Path> {
        self.entries.get(self.selected).map(|e| e.path.as_path())
    }

    pub fn panel_width(&self, win_w: f32) -> f32 {
        (win_w * 0.28).clamp(240.0, 380.0).min((win_w * 0.85).max(160.0))
    }

    pub fn display_root(&self) -> String {
        if let Ok(home) = std::env::var("HOME") {
            let home_path = Path::new(&home);
            if let Ok(rel) = self.root.strip_prefix(home_path) {
                if rel.as_os_str().is_empty() {
                    return "~".to_string();
                }
                return format!("~/{}", rel.display());
            }
        }
        self.root.display().to_string()
    }

    pub fn toggle(&mut self, current_cwd: Option<&Path>) {
        if self.open {
            self.open = false;
            return;
        }
        let target = current_cwd
            .filter(|p| p.is_dir())
            .map(Path::to_path_buf)
            .unwrap_or_else(default_start_dir);
        self.active_cwd = target.clone();
        self.root = target;
        self.expanded.clear();
        self.selected = 0;
        self.open = true;
        self.rebuild();
    }

    pub fn rebuild(&mut self) {
        let prev_path = self.entries.get(self.selected).map(|e| e.path.clone());
        self.entries.clear();

        if let Some(parent) = self.root.parent() {
            self.entries.push(DirTreeEntry {
                path: parent.to_path_buf(),
                name: "..".to_string(),
                depth: 0,
                expanded: false,
                has_children: false,
                is_parent: true,
            });
        }

        let root_clone = self.root.clone();
        let mut visited = HashSet::new();
        if let Ok(canon) = fs::canonicalize(&root_clone) {
            visited.insert(canon);
        }
        self.walk_dir(&root_clone, 0, &mut visited);

        if let Some(prev) = prev_path {
            if let Some(idx) = self.entries.iter().position(|e| e.path == prev) {
                self.selected = idx;
                return;
            }
        }
        if self.entries.is_empty() {
            self.selected = 0;
        } else {
            self.selected = self.selected.min(self.entries.len() - 1);
        }
    }

    fn walk_dir(&mut self, dir: &Path, depth: usize, visited: &mut HashSet<PathBuf>) {
        if depth > MAX_TREE_DEPTH || self.entries.len() >= MAX_TREE_ENTRIES {
            return;
        }
        let Ok(rd) = fs::read_dir(dir) else {
            return;
        };
        let mut children: Vec<(String, PathBuf)> = rd
            .filter_map(|res| res.ok())
            .filter_map(|ent| {
                let path = ent.path();
                if !path.is_dir() {
                    return None;
                }
                let name = ent.file_name().to_string_lossy().into_owned();
                if !self.show_hidden && name.starts_with('.') {
                    return None;
                }
                Some((name, path))
            })
            .collect();

        children.sort_by_cached_key(|a| a.0.to_lowercase());

        for (name, path) in children {
            if self.entries.len() >= MAX_TREE_ENTRIES {
                break;
            }
            let is_expanded = self.expanded.contains(&path);
            let has_children = dir_has_subdirs(&path, self.show_hidden);
            self.entries.push(DirTreeEntry {
                path: path.clone(),
                name,
                depth,
                expanded: is_expanded,
                has_children,
                is_parent: false,
            });
            if is_expanded {
                if let Ok(canon) = fs::canonicalize(&path) {
                    if visited.insert(canon.clone()) {
                        self.walk_dir(&path, depth + 1, visited);
                        visited.remove(&canon);
                    }
                }
            }
        }
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.entries.is_empty() {
            self.selected = 0;
            return;
        }
        let max_idx = self.entries.len().saturating_sub(1) as isize;
        self.selected = (self.selected as isize + delta).clamp(0, max_idx) as usize;
    }

    pub fn expand_selected(&mut self) {
        let Some(entry) = self.entries.get(self.selected).cloned() else {
            return;
        };
        if entry.is_parent {
            self.go_parent();
            return;
        }
        if !entry.expanded && entry.has_children {
            self.expanded.insert(entry.path);
            self.rebuild();
        } else if entry.expanded {
            if let Some(next) = self.entries.get(self.selected + 1) {
                if next.depth > entry.depth {
                    self.selected += 1;
                }
            }
        }
    }

    pub fn collapse_selected(&mut self) {
        let Some(entry) = self.entries.get(self.selected).cloned() else {
            return;
        };
        if entry.expanded {
            self.expanded.remove(&entry.path);
            self.rebuild();
            return;
        }
        if entry.depth > 0 {
            for idx in (0..self.selected).rev() {
                if self.entries[idx].depth < entry.depth {
                    self.selected = idx;
                    return;
                }
            }
        }
        self.go_parent();
    }

    pub fn toggle_expand_at(&mut self, idx: usize) {
        let Some(entry) = self.entries.get(idx).cloned() else {
            return;
        };
        self.selected = idx;
        if entry.is_parent {
            self.go_parent();
            return;
        }
        if entry.expanded {
            self.expanded.remove(&entry.path);
        } else if entry.has_children {
            self.expanded.insert(entry.path);
        }
        self.rebuild();
    }

    pub fn go_parent(&mut self) {
        let Some(parent) = self.root.parent().map(Path::to_path_buf) else {
            return;
        };
        let old_root = self.root.clone();
        self.root = parent;
        self.rebuild();
        if let Some(idx) = self.entries.iter().position(|e| e.path == old_root) {
            self.selected = idx;
        } else {
            self.selected = 0;
        }
    }

    pub fn go_home(&mut self) {
        if let Ok(home) = std::env::var("HOME") {
            let p = PathBuf::from(home);
            if p.is_dir() {
                self.root = p;
                self.expanded.clear();
                self.selected = 0;
                self.rebuild();
            }
        }
    }

    pub fn toggle_hidden(&mut self) {
        self.show_hidden = !self.show_hidden;
        self.rebuild();
    }

    pub fn confirm_at(&mut self, idx: usize) -> Option<PathBuf> {
        let entry = self.entries.get(idx)?.clone();
        self.selected = idx;
        self.active_cwd = entry.path.clone();
        self.open = false;
        Some(entry.path)
    }

    pub fn confirm_selected(&mut self) -> Option<PathBuf> {
        self.confirm_at(self.selected)
    }

    /// Formats a POSIX-safe shell command to switch into the chosen directory.
    pub fn shell_cd_command(path: &Path) -> String {
        let raw = path.to_string_lossy();
        let escaped = raw.replace('\'', "'\\''");
        format!("cd '{escaped}'\r")
    }
}

fn default_start_dir() -> PathBuf {
    if let Ok(cwd) = std::env::current_dir() {
        if cwd.is_dir() {
            return cwd;
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let p = PathBuf::from(home);
        if p.is_dir() {
            return p;
        }
    }
    PathBuf::from("/")
}

fn dir_has_subdirs(dir: &Path, show_hidden: bool) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    for ent in rd.flatten() {
        if !show_hidden && ent.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if ent.path().is_dir() {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod dir_tree_tests {
    use super::*;

    #[test]
    fn escapes_single_quotes_and_spaces_in_cd_command() {
        let p = Path::new("/home/dev/My Folder/o'connor");
        assert_eq!(
            DirTreePanel::shell_cd_command(p),
            "cd '/home/dev/My Folder/o'\\''connor'\r"
        );
    }
}
