mod cli;
mod clipboard;
mod config;
mod dir_tree;
mod kitty;
mod pty;
mod renderer;
mod sv_panel;
mod syntax;
mod term;
mod watcher;

use anyhow::Result;
use cli::{parse_cli_args, CliAction, CliLaunchOptions};
use clipboard::{ClipboardManager, ClipboardReadKind, GridPoint, SelectionTarget, TextSelection};
use config::{CompiledKeybindings, SvelaConfig, WindowState};
use dir_tree::DirTreePanel;
use kitty::KittyDirectStore;
use pty::PtySession;
use renderer::{DirTreeHit, HintsOverlayState, Renderer, SearchOverlayState};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use sv_panel::{error_payload, load_preview_payload, PreviewCommand, PreviewPayload, SidePreviewPanel};
use term::{ClickedTarget, HintTarget, ScreenHint, TerminalGrid};
use watcher::{FileWatcher, WatchEvent};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{CursorIcon, Window, WindowAttributes, WindowId};

#[derive(Debug)]
pub enum AppEvent {
    PtyBytes(Vec<u8>),
    PtyExited,
    ConfigChanged,
    SvWatchChanged,
    ClipboardRead {
        kind: ClipboardReadKind,
        text: Option<String>,
    },
    SyncFlush,
    SvLoaded {
        request_id: u64,
        path: PathBuf,
        line: Option<usize>,
        watch: bool,
        payload: PreviewPayload,
    },
}

struct SvelaApp {
    config: SvelaConfig,
    keybindings: CompiledKeybindings,
    launch: CliLaunchOptions,
    config_mtime: Option<SystemTime>,
    font_size_pt: f32,
    proxy: EventLoopProxy<AppEvent>,
    watcher: Option<FileWatcher>,
    sv_load_seq: u64,
    sync_dirty: bool,
    sync_timer_armed: bool,
    window: Option<Arc<Window>>,
    window_state: WindowState,
    window_state_dirty: bool,
    renderer: Option<Renderer>,
    pty: Option<PtySession>,
    term: TerminalGrid,
    kitty: KittyDirectStore,
    sv_panel: SidePreviewPanel,
    dir_tree: DirTreePanel,
    clipboard: ClipboardManager,
    selection: Option<TextSelection>,
    selecting: bool,
    selection_moved: bool,
    mouse_left_down: bool,
    last_click_at: Option<Instant>,
    last_click_pt: Option<GridPoint>,
    click_count: u8,
    search_open: bool,
    search_query: String,
    search_matches: Vec<(usize, usize, usize)>,
    search_active_idx: usize,
    hints_open: bool,
    hints_items: Vec<ScreenHint>,
    hints_input: String,
    hints_copy_mode: bool,
    modifiers: ModifiersState,
    window_focused: bool,
    cursor_x: f64,
    cursor_y: f64,
    cursor_inside: bool,
    cursor_icon: CursorIcon,
    dragging_divider: bool,
    panning_sv_image: bool,
    pan_last_x: f64,
    pan_last_y: f64,
}

impl SvelaApp {
    fn new(
        config: SvelaConfig,
        launch: CliLaunchOptions,
        proxy: EventLoopProxy<AppEvent>,
        watcher: Option<FileWatcher>,
    ) -> Self {
        let width_pct = config.sv_panel.default_width_pct;
        let word_wrap = config.sv_panel.word_wrap;
        let palette = config.theme.preset.palette();
        let font_size_pt = config.font.size;
        let keybindings = config.keybindings.compile();
        let config_mtime = SvelaConfig::config_path()
            .and_then(|p| fs::metadata(p).ok())
            .and_then(|m| m.modified().ok());
        let mut term = TerminalGrid::new(96, 28, palette);
        if let Some(dir) = &launch.working_dir {
            term.cwd = Some(dir.clone());
        }
        Self {
            config,
            keybindings,
            launch,
            config_mtime,
            font_size_pt,
            proxy,
            watcher,
            sv_load_seq: 0,
            sync_dirty: false,
            sync_timer_armed: false,
            window: None,
            window_state: WindowState::load(),
            window_state_dirty: false,
            renderer: None,
            pty: None,
            term,
            kitty: KittyDirectStore::default(),
            sv_panel: SidePreviewPanel::new(width_pct, word_wrap),
            dir_tree: DirTreePanel::new(),
            clipboard: ClipboardManager::new(),
            selection: None,
            selecting: false,
            selection_moved: false,
            mouse_left_down: false,
            last_click_at: None,
            last_click_pt: None,
            click_count: 0,
            search_open: false,
            search_query: String::new(),
            search_matches: Vec::new(),
            search_active_idx: 0,
            hints_open: false,
            hints_items: Vec::new(),
            hints_input: String::new(),
            hints_copy_mode: false,
            modifiers: ModifiersState::empty(),
            window_focused: true,
            cursor_x: 0.0,
            cursor_y: 0.0,
            cursor_inside: false,
            cursor_icon: CursorIcon::Default,
            dragging_divider: false,
            panning_sv_image: false,
            pan_last_x: 0.0,
            pan_last_y: 0.0,
        }
    }

    fn mouse_cell_coords(&self, x: f64, y: f64) -> Option<(usize, usize)> {
        let renderer = self.renderer.as_ref()?;
        let pad = self.config.window.padding as f64;
        let (cw, ch) = renderer.cell_size();
        let col = (((x - pad).max(0.0)) / (cw.max(1) as f64))
            .floor()
            .min(self.term.cols.saturating_sub(1) as f64) as usize;
        let row = (((y - pad).max(0.0)) / (ch.max(1) as f64))
            .floor()
            .min(self.term.rows.saturating_sub(1) as f64) as usize;
        Some((col, row))
    }

    fn spawn_sv_load(&mut self, path: PathBuf, line: Option<usize>, watch: bool) {
        self.sv_load_seq = self.sv_load_seq.wrapping_add(1);
        let request_id = self.sv_load_seq;
        let cache_id = self.sv_panel.alloc_cache_id();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let payload = match load_preview_payload(&path, line, cache_id) {
                Ok(payload) => payload,
                Err(err) => {
                    eprintln!("sv preview error: {err}");
                    error_payload(&path, &err.to_string())
                }
            };
            let _ = proxy.send_event(AppEvent::SvLoaded {
                request_id,
                path,
                line,
                watch,
                payload,
            });
        });
    }

    fn capture_window_geometry(&mut self) {
        let Some(win) = &self.window else {
            return;
        };
        if win.is_maximized() || win.fullscreen().is_some() {
            return;
        }
        let scale = win.scale_factor().max(0.5);
        let logical = win.inner_size().to_logical::<f64>(scale);
        if logical.width >= 200.0 && logical.height >= 120.0 {
            let next_w = logical.width.round();
            let next_h = logical.height.round();
            if (self.window_state.width - next_w).abs() >= 1.0
                || (self.window_state.height - next_h).abs() >= 1.0
            {
                self.window_state.width = next_w;
                self.window_state.height = next_h;
                self.window_state_dirty = true;
            }
        }
        if let Ok(pos) = win.outer_position() {
            if self.window_state.x != Some(pos.x) || self.window_state.y != Some(pos.y) {
                self.window_state.x = Some(pos.x);
                self.window_state.y = Some(pos.y);
                self.window_state_dirty = true;
            }
        }
    }

    fn persist_window_state(&mut self) {
        self.capture_window_geometry();
        if self.window_state_dirty {
            self.window_state.save();
            self.window_state_dirty = false;
        }
    }

    fn sync_sv_watcher(&self) {
        if let Some(watcher) = &self.watcher {
            watcher.watch_sv_path(self.sv_panel.watch_path());
        }
    }

    fn request_clipboard_read(&self, kind: ClipboardReadKind) {
        let primary = matches!(kind, ClipboardReadKind::PastePrimary);
        let proxy = self.proxy.clone();
        ClipboardManager::spawn_system_read(primary, move |text| {
            let _ = proxy.send_event(AppEvent::ClipboardRead { kind, text });
        });
    }

    fn dismiss_sv_panel(&mut self) {
        self.sv_load_seq = self.sv_load_seq.wrapping_add(1);
        self.sv_panel.dismiss();
        self.sync_sv_watcher();
        if matches!(self.selection, Some(s) if s.target == SelectionTarget::SvPanel) {
            self.selection = None;
        }
        self.update_cursor_icon();
    }

    fn is_cursor_over_sv(&self) -> bool {
        if !self.sv_panel.is_open() {
            return false;
        }
        self.window
            .as_ref()
            .map(|w| {
                let divider_x = self.sv_panel.divider_x(w.inner_size().width as f32);
                (self.cursor_x as f32) >= divider_x
            })
            .unwrap_or(false)
    }

    fn is_cursor_over_dir_tree(&self) -> bool {
        if !self.dir_tree.is_open() {
            return false;
        }
        self.window
            .as_ref()
            .map(|w| {
                let panel_w = self.dir_tree.panel_width(w.inner_size().width as f32);
                (self.cursor_x as f32) <= panel_w
            })
            .unwrap_or(false)
    }

    fn mouse_reporting_active(&self) -> bool {
        self.term.mouse_mode != 0
            && !self.modifiers.shift_key()
            && !self.clipboard.is_open()
            && !self.search_open
            && !self.hints_open
            && !self.is_cursor_over_sv()
            && !self.is_cursor_over_dir_tree()
    }

    fn send_mouse_report(&mut self, button_code: u8, pressed: bool, col: usize, vis_row: usize) {
        let mut cb = button_code;
        if self.modifiers.shift_key() {
            cb |= 4;
        }
        if self.modifiers.alt_key() {
            cb |= 8;
        }
        if self.modifiers.control_key() {
            cb |= 16;
        }
        let x = col.saturating_add(1);
        let y = vis_row.saturating_add(1);
        let seq = if self.term.mouse_sgr {
            let suffix = if pressed { 'M' } else { 'm' };
            format!("\x1b[<{cb};{x};{y}{suffix}").into_bytes()
        } else if x <= 223 && y <= 223 {
            let code = if pressed { cb } else { 3 };
            vec![0x1b, b'[', b'M', code.saturating_add(32), (x as u8).saturating_add(32), (y as u8).saturating_add(32)]
        } else {
            return;
        };
        if let Some(pty) = &mut self.pty {
            let _ = pty.write_bytes(&seq);
        }
    }

    fn set_cursor_icon(&mut self, desired: CursorIcon) {
        if desired != self.cursor_icon {
            self.cursor_icon = desired;
            if let Some(win) = &self.window {
                win.set_cursor(desired);
            }
        }
    }

    fn update_cursor_icon(&mut self) {
        let Some(win) = &self.window else {
            return;
        };
        let size = win.inner_size();
        let win_w = size.width as f64;
        let win_h = size.height as f64;
        let margin = (self.config.window.padding as f64).max(6.0);

        let desired = if self.dragging_divider {
            CursorIcon::ColResize
        } else if self.panning_sv_image {
            CursorIcon::Grabbing
        } else if !self.cursor_inside
            || self.cursor_x < margin
            || self.cursor_y < margin
            || self.cursor_x >= (win_w - margin)
            || self.cursor_y >= (win_h - margin)
        {
            CursorIcon::Default
        } else if self.clipboard.is_open() {
            let over_entry = self
                .renderer
                .as_ref()
                .and_then(|r| r.hit_test_clipboard_entry(self.cursor_x, self.cursor_y))
                .is_some();
            if over_entry {
                CursorIcon::Pointer
            } else {
                CursorIcon::Default
            }
        } else if self.is_cursor_over_dir_tree() {
            match self
                .renderer
                .as_ref()
                .map(|r| r.hit_test_dir_tree(self.cursor_x, self.cursor_y))
                .unwrap_or(DirTreeHit::Outside)
            {
                DirTreeHit::RowToggle(_) | DirTreeHit::RowActivate(_) => CursorIcon::Pointer,
                DirTreeHit::Inside | DirTreeHit::Outside => CursorIcon::Default,
            }
        } else if self.sv_panel.is_open() {
            let divider_x = self.sv_panel.divider_x(size.width as f32);
            if (self.cursor_x as f32 - divider_x).abs() <= 10.0 {
                CursorIcon::ColResize
            } else if (self.cursor_x as f32) > divider_x {
                let over_sv_link = self
                    .renderer
                    .as_ref()
                    .and_then(|r| r.hit_test_sv_link(self.cursor_x, self.cursor_y))
                    .is_some();
                if over_sv_link {
                    CursorIcon::Pointer
                } else if self.sv_panel.is_visual_canvas() {
                    CursorIcon::Grab
                } else {
                    let over_sv_text = self
                        .renderer
                        .as_ref()
                        .map(|r| r.is_over_sv_text(self.cursor_x, self.cursor_y))
                        .unwrap_or(false);
                    if over_sv_text {
                        CursorIcon::Text
                    } else {
                        CursorIcon::Default
                    }
                }
            } else {
                self.terminal_cursor_icon()
            }
        } else {
            self.terminal_cursor_icon()
        };

        self.set_cursor_icon(desired);
    }

    fn terminal_cursor_icon(&self) -> CursorIcon {
        if self.mouse_reporting_active() {
            return CursorIcon::Default;
        }
        if self.modifiers.control_key() || self.modifiers.alt_key() {
            if let Some(pt) = self.renderer.as_ref().and_then(|r| {
                r.hit_test_terminal(self.cursor_x, self.cursor_y, &self.config, &self.term)
            }) {
                if self.term.url_or_path_at(pt.row, pt.col).is_some() {
                    return CursorIcon::Pointer;
                }
            }
        }
        CursorIcon::Text
    }

    fn sync_grid_size(&mut self, width_px: u32, height_px: u32) {
        let Some(renderer) = &self.renderer else {
            return;
        };
        let (cols, rows) = renderer.compute_grid_size(width_px, height_px, &self.config);
        let (cell_w, cell_h) = renderer.cell_size();
        self.term.resize(cols, rows);
        if let Some(pty) = &self.pty {
            let grid_w = (cols * cell_w).min(u16::MAX as usize) as u16;
            let grid_h = (rows * cell_h).min(u16::MAX as usize) as u16;
            let _ = pty.resize(cols as u16, rows as u16, grid_w, grid_h);
        }
    }

    fn apply_font_zoom(&mut self, new_pt: f32) {
        let clamped = new_pt.clamp(8.0, 36.0);
        if (clamped - self.font_size_pt).abs() < 0.05 {
            return;
        }
        self.font_size_pt = clamped;
        if let Some(renderer) = &mut self.renderer {
            renderer.set_font_size(self.font_size_pt, self.config.font.line_height);
        }
        if let Some(size) = self.window.as_ref().map(|win| win.inner_size()) {
            self.sync_grid_size(size.width, size.height);
            if let Some(win) = &self.window {
                win.request_redraw();
            }
        }
    }

    fn poll_config_reload(&mut self) -> bool {
        let Some(path) = SvelaConfig::config_path() else {
            return false;
        };
        let Ok(mtime) = fs::metadata(&path).and_then(|m| m.modified()) else {
            return false;
        };
        if self.config_mtime == Some(mtime) {
            return false;
        }
        let Ok(next_cfg) = SvelaConfig::load_or_default() else {
            return false;
        };
        self.config_mtime = Some(mtime);

        let font_family_changed = next_cfg.font.family != self.config.font.family;
        let font_changed = (next_cfg.font.size - self.config.font.size).abs() > 0.05
            || (next_cfg.font.line_height - self.config.font.line_height).abs() > 0.02;
        let titlebar_changed = next_cfg.window.show_titlebar != self.config.window.show_titlebar;
        let title_changed = next_cfg.window.title != self.config.window.title;
        let padding_changed = next_cfg.window.padding != self.config.window.padding;
        let prev_alpha = self.config.window.opacity < 1.0 || self.config.window.border_radius > 0;
        let next_alpha = next_cfg.window.opacity < 1.0 || next_cfg.window.border_radius > 0;
        let width_pct_changed =
            (next_cfg.sv_panel.default_width_pct - self.config.sv_panel.default_width_pct).abs() > 0.1;

        self.config = next_cfg;
        self.keybindings = self.config.keybindings.compile();
        self.term.set_palette(self.config.theme.preset.palette());
        self.sv_panel.set_word_wrap(self.config.sv_panel.word_wrap);
        if width_pct_changed {
            self.sv_panel.set_width_pct(self.config.sv_panel.default_width_pct);
        }

        if titlebar_changed {
            if let Some(win) = &self.window {
                win.set_decorations(self.config.window.show_titlebar);
            }
        }
        if title_changed {
            if let Some(win) = &self.window {
                win.set_title(&self.config.window.title);
            }
        }
        if prev_alpha != next_alpha {
            if let Some(win) = &self.window {
                win.set_transparent(next_alpha);
            }
            if let Some(renderer) = &mut self.renderer {
                renderer.update_transparency(next_alpha);
            }
        }
        if font_family_changed {
            self.font_size_pt = self.config.font.size;
            if let Some(renderer) = &mut self.renderer {
                renderer.set_font_family(
                    &self.config.font.family,
                    self.font_size_pt,
                    self.config.font.line_height,
                );
            }
        } else if font_changed {
            self.font_size_pt = self.config.font.size;
            if let Some(renderer) = &mut self.renderer {
                renderer.set_font_size(self.font_size_pt, self.config.font.line_height);
            }
        }
        if font_family_changed || font_changed || padding_changed {
            if let Some(size) = self.window.as_ref().map(|win| win.inner_size()) {
                self.sync_grid_size(size.width, size.height);
            }
        }
        true
    }

    fn refresh_search(&mut self) {
        self.search_matches = self.term.search_matches(&self.search_query);
        if self.search_matches.is_empty() {
            self.search_active_idx = 0;
        } else {
            self.search_active_idx = self.search_matches.len() - 1;
            let row = self.search_matches[self.search_active_idx].0;
            self.term.scroll_to_abs_row(row);
        }
    }

    fn step_search(&mut self, delta: isize) {
        if self.search_matches.is_empty() {
            return;
        }
        let len = self.search_matches.len() as isize;
        self.search_active_idx = ((self.search_active_idx as isize + delta).rem_euclid(len)) as usize;
        let row = self.search_matches[self.search_active_idx].0;
        self.term.scroll_to_abs_row(row);
    }

    fn apply_osc_sv(&mut self, command: PreviewCommand) {
        match command {
            PreviewCommand::Open { path, line, watch } => {
                self.spawn_sv_load(path, line, watch);
            }
            PreviewCommand::Close => {
                self.dismiss_sv_panel();
            }
        }
    }

    fn paste_text_to_pty(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let normalized = text.replace("\r\n", "\n");
        let payload = if self.term.bracketed_paste {
            format!("\x1b[200~{normalized}\x1b[201~").into_bytes()
        } else {
            normalized.replace('\n', "\r").into_bytes()
        };
        if self.term.scroll_offset() > 0 {
            self.term.scroll_to_bottom();
        }
        if let Some(pty) = &mut self.pty {
            let _ = pty.write_bytes(&payload);
        }
    }

    fn active_selection_text(&self) -> Option<String> {
        let sel = self.selection?;
        let (start, end) = sel.ordered();
        let text = match sel.target {
            SelectionTarget::Terminal => self.term.extract_selection(start, end),
            SelectionTarget::SvPanel => self
                .renderer
                .as_ref()
                .map(|r| r.extract_sv_selection(start, end))
                .unwrap_or_default(),
        };
        if text.is_empty() { None } else { Some(text) }
    }

    fn copy_active_selection(&mut self) {
        if let Some(text) = self.active_selection_text() {
            self.clipboard.copy(text);
        }
    }

    fn copy_selection_to_primary(&self) {
        if let Some(text) = self.active_selection_text() {
            self.clipboard.copy_primary(&text);
        }
    }

    fn activate_hint(&mut self, hint: ScreenHint, force_copy: bool) {
        self.hints_open = false;
        self.hints_items.clear();
        self.hints_input.clear();
        if force_copy || self.hints_copy_mode {
            self.clipboard.copy(hint.target.copy_text());
            return;
        }
        match hint.target {
            HintTarget::Url(url) => open_external_url(&url),
            HintTarget::FilePath { path, line } => self.spawn_sv_load(path, line, false),
            HintTarget::GitHash(hash) => self.clipboard.copy(hash),
        }
    }

    fn encode_key_to_pty(&self, key_event: &KeyEvent) -> Option<Vec<u8>> {
        let shift = self.modifiers.shift_key();
        let alt = self.modifiers.alt_key();
        let ctrl = self.modifiers.control_key();
        let super_key = self.modifiers.super_key();

        let kitty_flags = self.term.kitty_keyboard_flags();
        if kitty_flags & 1 != 0 {
            if let Some(seq) = encode_kitty_csi_u(key_event, shift, alt, ctrl, super_key, kitty_flags)
            {
                return Some(seq);
            }
        }

        let xterm_mod: u8 = 1
            + u8::from(shift)
            + (u8::from(alt) << 1)
            + (u8::from(ctrl) << 2);
        let app_cursor = self.term.app_cursor_keys;

        let cursor_seq = |letter: char| -> Vec<u8> {
            if xterm_mod > 1 {
                format!("\x1b[1;{xterm_mod}{letter}").into_bytes()
            } else if app_cursor {
                format!("\x1bO{letter}").into_bytes()
            } else {
                format!("\x1b[{letter}").into_bytes()
            }
        };
        let tilde_seq = |code: u8| -> Vec<u8> {
            if xterm_mod > 1 {
                format!("\x1b[{code};{xterm_mod}~").into_bytes()
            } else {
                format!("\x1b[{code}~").into_bytes()
            }
        };
        let fn_ss3_seq = |letter: char| -> Vec<u8> {
            if xterm_mod > 1 {
                format!("\x1b[1;{xterm_mod}{letter}").into_bytes()
            } else {
                format!("\x1bO{letter}").into_bytes()
            }
        };

        if ctrl {
            if let Key::Character(c) = &key_event.logical_key {
                if let Some(ch) = c.chars().next() {
                    let lower = ch.to_ascii_lowercase();
                    let ctrl_byte = if lower.is_ascii_alphabetic() {
                        Some((lower as u8) - b'a' + 1)
                    } else {
                        match ch {
                            ' ' | '@' | '2' => Some(0x00),
                            '[' => Some(0x1b),
                            '\\' => Some(0x1c),
                            ']' => Some(0x1d),
                            '^' | '6' => Some(0x1e),
                            '_' | '/' => Some(0x1f),
                            _ => None,
                        }
                    };
                    if let Some(b) = ctrl_byte {
                        return Some(if alt { vec![0x1b, b] } else { vec![b] });
                    }
                }
            }
        }

        match &key_event.logical_key {
            Key::Named(NamedKey::Enter) => {
                Some(if alt { b"\x1b\r".to_vec() } else { b"\r".to_vec() })
            }
            Key::Named(NamedKey::Backspace) => {
                if alt {
                    Some(vec![0x1b, 0x7f])
                } else if ctrl {
                    Some(vec![0x08])
                } else {
                    Some(vec![0x7f])
                }
            }
            Key::Named(NamedKey::Tab) => {
                Some(if shift { b"\x1b[Z".to_vec() } else { b"\t".to_vec() })
            }
            Key::Named(NamedKey::Escape) => Some(vec![0x1b]),
            Key::Named(NamedKey::ArrowUp) => Some(cursor_seq('A')),
            Key::Named(NamedKey::ArrowDown) => Some(cursor_seq('B')),
            Key::Named(NamedKey::ArrowRight) => Some(cursor_seq('C')),
            Key::Named(NamedKey::ArrowLeft) => Some(cursor_seq('D')),
            Key::Named(NamedKey::Home) => Some(cursor_seq('H')),
            Key::Named(NamedKey::End) => Some(cursor_seq('F')),
            Key::Named(NamedKey::Insert) => Some(tilde_seq(2)),
            Key::Named(NamedKey::Delete) => Some(tilde_seq(3)),
            Key::Named(NamedKey::PageUp) => Some(tilde_seq(5)),
            Key::Named(NamedKey::PageDown) => Some(tilde_seq(6)),
            Key::Named(NamedKey::F1) => Some(fn_ss3_seq('P')),
            Key::Named(NamedKey::F2) => Some(fn_ss3_seq('Q')),
            Key::Named(NamedKey::F3) => Some(fn_ss3_seq('R')),
            Key::Named(NamedKey::F4) => Some(fn_ss3_seq('S')),
            Key::Named(NamedKey::F5) => Some(tilde_seq(15)),
            Key::Named(NamedKey::F6) => Some(tilde_seq(17)),
            Key::Named(NamedKey::F7) => Some(tilde_seq(18)),
            Key::Named(NamedKey::F8) => Some(tilde_seq(19)),
            Key::Named(NamedKey::F9) => Some(tilde_seq(20)),
            Key::Named(NamedKey::F10) => Some(tilde_seq(21)),
            Key::Named(NamedKey::F11) => Some(tilde_seq(23)),
            Key::Named(NamedKey::F12) => Some(tilde_seq(24)),
            Key::Named(NamedKey::Space) => {
                if ctrl {
                    Some(vec![0x00])
                } else if alt {
                    Some(b"\x1b ".to_vec())
                } else {
                    Some(b" ".to_vec())
                }
            }
            Key::Character(c) if alt && key_event.text.as_deref().unwrap_or("").is_empty() => {
                if c.is_empty() {
                    None
                } else {
                    let mut out = Vec::with_capacity(c.len() + 1);
                    out.push(0x1b);
                    out.extend_from_slice(c.as_bytes());
                    Some(out)
                }
            }
            _ => {
                let text = key_event.text.as_deref()?;
                if text.is_empty() {
                    return None;
                }
                if alt {
                    let mut out = Vec::with_capacity(text.len() + 1);
                    out.push(0x1b);
                    out.extend_from_slice(text.as_bytes());
                    Some(out)
                } else {
                    Some(text.as_bytes().to_vec())
                }
            }
        }
    }
}

impl ApplicationHandler<AppEvent> for SvelaApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }

        let title = self
            .launch
            .title
            .clone()
            .unwrap_or_else(|| self.config.window.title.clone());
        let app_id = self
            .launch
            .app_id
            .clone()
            .unwrap_or_else(|| "svela".to_string());

        let saved_geom = self.window_state.sanitized();
        let mut attrs = WindowAttributes::default()
            .with_title(title)
            .with_inner_size(LogicalSize::new(saved_geom.width, saved_geom.height))
            .with_decorations(self.config.window.show_titlebar)
            .with_transparent(
                self.config.window.opacity < 1.0 || self.config.window.border_radius > 0,
            );
        if let (Some(x), Some(y)) = (saved_geom.x, saved_geom.y) {
            attrs = attrs.with_position(PhysicalPosition::new(x, y));
        }

        #[cfg(target_os = "linux")]
        let attrs = {
            let attrs = winit::platform::wayland::WindowAttributesExtWayland::with_name(
                attrs,
                app_id.clone(),
                app_id.clone(),
            );
            winit::platform::x11::WindowAttributesExtX11::with_name(attrs, app_id.clone(), app_id)
        };

        let window = std::sync::Arc::new(
            event_loop
                .create_window(attrs)
                .expect("failed to create Wayland/X11 window"),
        );
        if let (Some(x), Some(y)) = (saved_geom.x, saved_geom.y) {
            window.set_outer_position(PhysicalPosition::new(x, y));
        }

        let renderer = pollster::block_on(Renderer::new(window.clone(), &self.config))
            .expect("wgpu initialization failed");

        let size = window.inner_size();
        let (cols, rows) = renderer.compute_grid_size(size.width, size.height, &self.config);
        let (cell_w, cell_h) = renderer.cell_size();
        self.term.resize(cols, rows);

        let grid_w = (cols * cell_w).min(u16::MAX as usize) as u16;
        let grid_h = (rows * cell_h).min(u16::MAX as usize) as u16;

        let pty = PtySession::spawn(
            cols as u16,
            rows as u16,
            grid_w,
            grid_h,
            self.launch.working_dir.as_deref(),
            self.launch.command.as_deref(),
            self.proxy.clone(),
        )
        .expect("failed to spawn PTY shell");

        window.set_cursor(CursorIcon::Default);
        window.request_redraw();

        self.window = Some(window);
        self.renderer = Some(renderer);
        self.pty = Some(pty);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: AppEvent) {
        match event {
            AppEvent::PtyBytes(bytes) => {
                let (cell_w, cell_h) = self
                    .renderer
                    .as_ref()
                    .map(|r| r.cell_size())
                    .unwrap_or((9, 20));
                let outcome = self.term.feed(
                    &bytes,
                    &mut self.kitty,
                    cell_w,
                    cell_h,
                    &self.config.kitty,
                );

                if outcome.evicted_scrollback_rows > 0 {
                    if let Some(sel) = &mut self.selection {
                        if !sel.shift_rows_up(outcome.evicted_scrollback_rows) {
                            self.selection = None;
                        }
                    }
                }
                if let Some(pty) = &mut self.pty {
                    for reply in outcome.pty_replies {
                        let _ = pty.write_bytes(&reply);
                    }
                }
                for cmd in outcome.sv_commands {
                    self.apply_osc_sv(cmd);
                }
                for clip in outcome.osc52_copies {
                    self.clipboard.copy(clip);
                }
                if let Some((exit_code, duration)) = outcome.command_finished {
                    if !self.window_focused && duration >= Duration::from_secs(5) {
                        send_desktop_notification(exit_code, duration.as_secs());
                    }
                }
                if let Some(title) = outcome.window_title {
                    if let Some(win) = &self.window {
                        win.set_title(&title);
                    }
                }
                if self.search_open && !self.search_query.is_empty() {
                    self.search_matches = self.term.search_matches(&self.search_query);
                    if self.search_active_idx >= self.search_matches.len() {
                        self.search_active_idx = self.search_matches.len().saturating_sub(1);
                    }
                }
                if self.term.is_sync_output_active() {
                    self.sync_dirty = true;
                    if !self.sync_timer_armed {
                        self.sync_timer_armed = true;
                        let proxy = self.proxy.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_millis(125));
                            let _ = proxy.send_event(AppEvent::SyncFlush);
                        });
                    }
                } else {
                    self.sync_dirty = false;
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                }
            }
            AppEvent::SyncFlush => {
                self.sync_timer_armed = false;
                if self.sync_dirty && !self.term.is_sync_output_active() {
                    self.sync_dirty = false;
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                }
            }
            AppEvent::SvLoaded {
                request_id,
                path,
                line,
                watch,
                payload,
            } => {
                if request_id != self.sv_load_seq {
                    return;
                }
                self.sv_panel
                    .apply_loaded_payload(&path, payload, line, watch, true);
                self.sync_sv_watcher();
                if matches!(self.selection, Some(s) if s.target == SelectionTarget::SvPanel) {
                    self.selection = None;
                }
                self.update_cursor_icon();
                if let Some(win) = &self.window {
                    win.request_redraw();
                }
            }
            AppEvent::ConfigChanged => {
                if self.poll_config_reload() {
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                }
            }
            AppEvent::SvWatchChanged => {
                if self.sv_panel.poll_watch_reload() {
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                }
            }
            AppEvent::ClipboardRead { kind, text } => match kind {
                ClipboardReadKind::Paste => {
                    let chosen = text
                        .filter(|t| !t.is_empty())
                        .inspect(|t| self.clipboard.record(t.clone()))
                        .or_else(|| self.clipboard.latest_entry());
                    if let Some(payload) = chosen {
                        self.paste_text_to_pty(&payload);
                        if let Some(win) = &self.window {
                            win.request_redraw();
                        }
                    }
                }
                ClipboardReadKind::PastePrimary => {
                    let chosen = text
                        .filter(|t| !t.is_empty())
                        .or_else(|| self.clipboard.latest_entry());
                    if let Some(payload) = chosen {
                        self.paste_text_to_pty(&payload);
                        if let Some(win) = &self.window {
                            win.request_redraw();
                        }
                    }
                }
                ClipboardReadKind::SyncHistory => {
                    if let Some(t) = text.filter(|t| !t.is_empty()) {
                        self.clipboard.record(t);
                        if self.clipboard.is_open() {
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                        }
                    }
                }
            },
            AppEvent::PtyExited => {
                self.persist_window_state();
                event_loop.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => {
                self.persist_window_state();
                event_loop.exit();
            }
            WindowEvent::Moved(pos) => {
                let can_record = self
                    .window
                    .as_ref()
                    .map(|w| !w.is_maximized() && w.fullscreen().is_none())
                    .unwrap_or(false);
                if can_record
                    && (self.window_state.x != Some(pos.x) || self.window_state.y != Some(pos.y))
                {
                    self.window_state.x = Some(pos.x);
                    self.window_state.y = Some(pos.y);
                    self.window_state_dirty = true;
                }
            }
            WindowEvent::ModifiersChanged(m) => {
                self.modifiers = m.state();
                self.update_cursor_icon();
            }
            WindowEvent::Focused(focused) => {
                self.window_focused = focused;
                if !focused {
                    self.persist_window_state();
                    if !self.dragging_divider && !self.selecting {
                        self.cursor_inside = false;
                        self.set_cursor_icon(CursorIcon::Default);
                    }
                }
            }
            WindowEvent::DroppedFile(path) => {
                if self.modifiers.alt_key() {
                    self.spawn_sv_load(path, None, false);
                } else {
                    let escaped = format!("{} ", shell_escape_path(&path));
                    self.paste_text_to_pty(&escaped);
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                }
            }
            WindowEvent::CursorEntered { .. } => {
                self.cursor_inside = true;
                self.update_cursor_icon();
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor_inside = false;
                if !self.dragging_divider {
                    self.set_cursor_icon(CursorIcon::Default);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor_inside = true;
                self.cursor_x = position.x;
                self.cursor_y = position.y;
                if self.dragging_divider {
                    if let Some(win) = &self.window {
                        let total_w = win.inner_size().width.max(1) as f32;
                        let right_w = (total_w - position.x as f32).max(0.0);
                        self.sv_panel.set_width_pct((right_w / total_w) * 100.0);
                        if matches!(self.selection, Some(s) if s.target == SelectionTarget::SvPanel) {
                            self.selection = None;
                        }
                        win.request_redraw();
                    }
                } else if self.panning_sv_image {
                    let dx = (position.x - self.pan_last_x) as f32;
                    let dy = (position.y - self.pan_last_y) as f32;
                    self.pan_last_x = position.x;
                    self.pan_last_y = position.y;
                    self.sv_panel.pan_image(dx, dy);
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                } else if self.mouse_reporting_active()
                    && (self.term.mouse_mode == 1003
                        || (self.term.mouse_mode == 1002 && self.mouse_left_down))
                {
                    if let Some((col, row)) = self.mouse_cell_coords(position.x, position.y) {
                        let code = if self.mouse_left_down { 32 } else { 35 };
                        self.send_mouse_report(code, true, col, row);
                    }
                } else if self.selecting {
                    if let (Some(sel), Some(renderer)) = (&mut self.selection, &self.renderer) {
                        let next_pt = match sel.target {
                            SelectionTarget::Terminal => {
                                renderer.hit_test_terminal(position.x, position.y, &self.config, &self.term)
                            }
                            SelectionTarget::SvPanel => renderer.hit_test_sv_panel(position.x, position.y),
                        };
                        if let Some(pt) = next_pt {
                            if pt != sel.focus {
                                sel.focus = pt;
                                self.selection_moved = true;
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                            }
                        }
                    }
                }
                self.update_cursor_icon();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                // Middle-click paste (PRIMARY selection) or forward to TUI mouse app
                if button == MouseButton::Middle {
                    if self.mouse_reporting_active() {
                        if let Some((col, row)) = self.mouse_cell_coords(self.cursor_x, self.cursor_y) {
                            self.send_mouse_report(1, state == ElementState::Pressed, col, row);
                        }
                        return;
                    }
                    if state == ElementState::Pressed && !self.clipboard.is_open() {
                        self.request_clipboard_read(ClipboardReadKind::PastePrimary);
                    }
                    return;
                }

                // Right-click forwarded to TUI apps when mouse reporting is enabled
                if button == MouseButton::Right {
                    if self.mouse_reporting_active() {
                        if let Some((col, row)) = self.mouse_cell_coords(self.cursor_x, self.cursor_y) {
                            self.send_mouse_report(2, state == ElementState::Pressed, col, row);
                        }
                    }
                    return;
                }

                if button != MouseButton::Left {
                    return;
                }

                if state == ElementState::Pressed {
                    self.mouse_left_down = true;
                    if self.clipboard.is_open() {
                        let hit = self
                            .renderer
                            .as_ref()
                            .and_then(|r| r.hit_test_clipboard_entry(self.cursor_x, self.cursor_y));
                        if let Some(idx) = hit {
                            if let Some(text) = self.clipboard.select_visible_index(idx) {
                                self.paste_text_to_pty(&text);
                            }
                        } else {
                            self.clipboard.close_history();
                        }
                        if let Some(win) = &self.window {
                            win.request_redraw();
                        }
                        self.update_cursor_icon();
                        return;
                    }

                    if self.dir_tree.is_open() {
                        let hit = self
                            .renderer
                            .as_ref()
                            .map(|r| r.hit_test_dir_tree(self.cursor_x, self.cursor_y))
                            .unwrap_or(DirTreeHit::Outside);
                        match hit {
                            DirTreeHit::RowToggle(idx) => {
                                self.dir_tree.toggle_expand_at(idx);
                            }
                            DirTreeHit::RowActivate(idx) => {
                                if let Some(path) = self.dir_tree.confirm_at(idx) {
                                    if !self.term.is_alt_screen() {
                                        let cmd = DirTreePanel::shell_cd_command(&path);
                                        if let Some(pty) = &mut self.pty {
                                            let _ = pty.write_bytes(cmd.as_bytes());
                                        }
                                        self.term.cwd = Some(path);
                                    }
                                }
                            }
                            DirTreeHit::Inside => {}
                            DirTreeHit::Outside => {
                                self.dir_tree.close();
                            }
                        }
                        if let Some(win) = &self.window {
                            win.request_redraw();
                        }
                        self.update_cursor_icon();
                        return;
                    }

                    if self.sv_panel.is_open() {
                        if let Some(win_w) = self.window.as_ref().map(|win| win.inner_size().width as f32) {
                            let divider_x = self.sv_panel.divider_x(win_w);
                            if (self.cursor_x as f32 - divider_x).abs() <= 10.0 {
                                self.dragging_divider = true;
                                self.update_cursor_icon();
                                return;
                            }
                            if (self.cursor_x as f32) > divider_x {
                                // Clickable Markdown links inside sv
                                if let Some(url) = self
                                    .renderer
                                    .as_ref()
                                    .and_then(|r| r.hit_test_sv_link(self.cursor_x, self.cursor_y))
                                    .map(str::to_string)
                                {
                                    if url.starts_with("http://") || url.starts_with("https://") {
                                        open_external_url(&url);
                                    } else if let Some(base_dir) =
                                        self.sv_panel.active_path().and_then(|p| p.parent())
                                    {
                                        let candidate = base_dir.join(&url);
                                        if candidate.exists() {
                                            self.spawn_sv_load(candidate, None, false);
                                        }
                                    }
                                    return;
                                }
                                // Drag-to-pan on visual image / SVG / PDF canvas
                                if self.sv_panel.is_visual_canvas() {
                                    self.panning_sv_image = true;
                                    self.pan_last_x = self.cursor_x;
                                    self.pan_last_y = self.cursor_y;
                                    self.update_cursor_icon();
                                    return;
                                }
                                if let Some(pt) = self
                                    .renderer
                                    .as_ref()
                                    .and_then(|r| r.hit_test_sv_panel(self.cursor_x, self.cursor_y))
                                {
                                    self.selection = Some(TextSelection {
                                        target: SelectionTarget::SvPanel,
                                        anchor: pt,
                                        focus: pt,
                                    });
                                    self.selecting = true;
                                    self.selection_moved = false;
                                } else {
                                    self.selection = None;
                                }
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                                return;
                            }
                        }
                    }

                    // Forward left-click to TUI apps when mouse reporting is active (hold Shift to bypass & select)
                    if self.mouse_reporting_active() {
                        if let Some((col, row)) = self.mouse_cell_coords(self.cursor_x, self.cursor_y) {
                            self.send_mouse_report(0, true, col, row);
                        }
                        return;
                    }

                    if let Some(pt) = self.renderer.as_ref().and_then(|r| {
                        r.hit_test_terminal(self.cursor_x, self.cursor_y, &self.config, &self.term)
                    }) {
                        // Ctrl+Click opens URLs via xdg-open; Alt+Click opens files/path:line directly in sv
                        if self.modifiers.control_key() || self.modifiers.alt_key() {
                            if let Some(target) = self.term.url_or_path_at(pt.row, pt.col) {
                                match target {
                                    ClickedTarget::Url(url) if self.modifiers.control_key() => {
                                        open_external_url(&url);
                                        return;
                                    }
                                    ClickedTarget::FilePath { path, line } => {
                                        self.spawn_sv_load(path, line, false);
                                        return;
                                    }
                                    _ => {}
                                }
                            }
                        }

                        // Detect double-click (word) and triple-click (line)
                        let now = Instant::now();
                        let is_rapid = self
                            .last_click_at
                            .map(|t| now.duration_since(t) <= Duration::from_millis(400))
                            .unwrap_or(false)
                            && self.last_click_pt == Some(pt);
                        self.click_count = if is_rapid {
                            (self.click_count % 3) + 1
                        } else {
                            1
                        };
                        self.last_click_at = Some(now);
                        self.last_click_pt = Some(pt);

                        match self.click_count {
                            2 => {
                                let (c0, c1) = self.term.word_bounds_at(pt.row, pt.col);
                                self.selection = Some(TextSelection {
                                    target: SelectionTarget::Terminal,
                                    anchor: GridPoint { row: pt.row, col: c0 },
                                    focus: GridPoint { row: pt.row, col: c1 },
                                });
                                self.selecting = false;
                                self.selection_moved = true;
                                self.copy_selection_to_primary();
                            }
                            3 => {
                                let (c0, c1) = self.term.line_bounds_at(pt.row);
                                self.selection = Some(TextSelection {
                                    target: SelectionTarget::Terminal,
                                    anchor: GridPoint { row: pt.row, col: c0 },
                                    focus: GridPoint { row: pt.row, col: c1 },
                                });
                                self.selecting = false;
                                self.selection_moved = true;
                                self.copy_selection_to_primary();
                            }
                            _ => {
                                self.selection = Some(TextSelection {
                                    target: SelectionTarget::Terminal,
                                    anchor: pt,
                                    focus: pt,
                                });
                                self.selecting = true;
                                self.selection_moved = false;
                            }
                        }
                    } else {
                        self.selection = None;
                    }
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                } else {
                    self.mouse_left_down = false;
                    if self.mouse_reporting_active() && !self.selecting && !self.dragging_divider {
                        if let Some((col, row)) = self.mouse_cell_coords(self.cursor_x, self.cursor_y) {
                            self.send_mouse_report(0, false, col, row);
                        }
                    }
                    if self.selecting {
                        if self.selection_moved {
                            self.copy_selection_to_primary();
                        } else {
                            self.selection = None;
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                        }
                    }
                    self.selecting = false;
                    self.dragging_divider = false;
                    self.panning_sv_image = false;
                    self.update_cursor_icon();
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if self.clipboard.is_open() {
                    let step = match delta {
                        MouseScrollDelta::LineDelta(_, y) => if y > 0.0 { -1 } else { 1 },
                        MouseScrollDelta::PixelDelta(pos) => if pos.y > 0.0 { -1 } else { 1 },
                    };
                    self.clipboard.move_selection(step);
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }

                if self.is_cursor_over_dir_tree() {
                    let step = match delta {
                        MouseScrollDelta::LineDelta(_, y) => if y > 0.0 { -2 } else { 2 },
                        MouseScrollDelta::PixelDelta(pos) => if pos.y > 0.0 { -1 } else { 1 },
                    };
                    self.dir_tree.move_selection(step);
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }

                if self.is_cursor_over_sv() {
                    if self.sv_panel.is_visual_canvas() {
                        let up = match delta {
                            MouseScrollDelta::LineDelta(_, y) => y > 0.0,
                            MouseScrollDelta::PixelDelta(pos) => pos.y > 0.0,
                        };
                        if self.modifiers.control_key() || !self.sv_panel.is_pdf_visual() {
                            self.sv_panel.zoom_image(if up { 1.12 } else { 1.0 / 1.12 });
                        } else {
                            self.sv_panel.step_pdf_page(if up { -1 } else { 1 });
                        }
                    } else {
                        let lines = match delta {
                            MouseScrollDelta::LineDelta(_, y) => -(y * 3.0).round() as isize,
                            MouseScrollDelta::PixelDelta(pos) => {
                                let v = -(pos.y / 18.0).round() as isize;
                                if v == 0 && pos.y != 0.0 {
                                    if pos.y > 0.0 { -1 } else { 1 }
                                } else {
                                    v
                                }
                            }
                        };
                        self.sv_panel.scroll_by(lines);
                        if matches!(self.selection, Some(s) if s.target == SelectionTarget::SvPanel) {
                            self.selection = None;
                        }
                    }
                } else if self.mouse_reporting_active() {
                    let scroll_up = match delta {
                        MouseScrollDelta::LineDelta(_, y) => y > 0.0,
                        MouseScrollDelta::PixelDelta(pos) => pos.y > 0.0,
                    };
                    if let Some((col, row)) = self.mouse_cell_coords(self.cursor_x, self.cursor_y) {
                        self.send_mouse_report(if scroll_up { 64 } else { 65 }, true, col, row);
                    }
                    return;
                } else {
                    let lines = match delta {
                        MouseScrollDelta::LineDelta(_, y) => (y * 3.0).round() as isize,
                        MouseScrollDelta::PixelDelta(pos) => {
                            let v = (pos.y / 18.0).round() as isize;
                            if v == 0 && pos.y != 0.0 {
                                if pos.y > 0.0 { 1 } else { -1 }
                            } else {
                                v
                            }
                        }
                    };
                    self.term.scroll_view(lines);
                }

                if let Some(win) = &self.window {
                    win.request_redraw();
                }
            }
            WindowEvent::KeyboardInput {
                event: key_event,
                ..
            } if key_event.state == ElementState::Pressed => {
                let matches_kb = |kb: Option<config::ParsedKeyBinding>| {
                    kb.is_some_and(|b| b.matches(self.modifiers, &key_event))
                };

                // Quick Hints keyboard picker (default Ctrl+Shift+H)
                if matches_kb(self.keybindings.quick_hints) {
                    if self.hints_open {
                        self.hints_open = false;
                        self.hints_items.clear();
                        self.hints_input.clear();
                    } else {
                        self.search_open = false;
                        self.dir_tree.close();
                        self.clipboard.close_history();
                        self.hints_items = self.term.collect_visible_hints();
                        self.hints_input.clear();
                        self.hints_copy_mode = false;
                        self.hints_open = true;
                    }
                    self.update_cursor_icon();
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }

                // Keyboard navigation while Quick Hints overlay is open
                if self.hints_open {
                    match &key_event.logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.hints_open = false;
                            self.hints_items.clear();
                            self.hints_input.clear();
                        }
                        Key::Named(NamedKey::Tab) => {
                            self.hints_copy_mode = !self.hints_copy_mode;
                        }
                        Key::Named(NamedKey::Backspace) => {
                            self.hints_input.pop();
                        }
                        _ => {
                            if !self.modifiers.control_key()
                                && !self.modifiers.alt_key()
                                && !self.modifiers.super_key()
                            {
                                if let Key::Character(c) = &key_event.logical_key {
                                    if let Some(ch) =
                                        c.chars().next().filter(|ch| ch.is_ascii_alphabetic())
                                    {
                                        let lower = ch.to_ascii_lowercase();
                                        self.hints_input.push(lower);
                                        if let Some(found) = self
                                            .hints_items
                                            .iter()
                                            .find(|h| h.label == self.hints_input)
                                            .cloned()
                                        {
                                            let force_copy = self.modifiers.shift_key();
                                            self.activate_hint(found, force_copy);
                                        } else if !self
                                            .hints_items
                                            .iter()
                                            .any(|h| h.label.starts_with(&self.hints_input))
                                        {
                                            self.hints_input.pop();
                                        }
                                    }
                                }
                            }
                        }
                    }
                    self.update_cursor_icon();
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }

                // Toggle left Folder Tree drawer (default Ctrl+Super+D)
                if matches_kb(self.keybindings.dir_tree) {
                    self.search_open = false;
                    self.hints_open = false;
                    self.clipboard.close_history();
                    self.dir_tree.toggle(self.term.cwd.as_deref());
                    self.update_cursor_icon();
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }

                // Toggle searchable & pinnable Clipboard History overlay (default Ctrl+Super+V)
                if matches_kb(self.keybindings.clipboard_history) {
                    self.search_open = false;
                    self.hints_open = false;
                    self.dir_tree.close();
                    if self.clipboard.toggle_history_instant() {
                        self.request_clipboard_read(ClipboardReadKind::SyncHistory);
                    }
                    self.update_cursor_icon();
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }

                // Keyboard navigation while left Folder Tree drawer is open
                if self.dir_tree.is_open() {
                    match &key_event.logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.dir_tree.close();
                        }
                        Key::Named(NamedKey::ArrowUp) => self.dir_tree.move_selection(-1),
                        Key::Named(NamedKey::ArrowDown) => self.dir_tree.move_selection(1),
                        Key::Named(NamedKey::PageUp) => self.dir_tree.move_selection(-12),
                        Key::Named(NamedKey::PageDown) => self.dir_tree.move_selection(12),
                        Key::Named(NamedKey::ArrowRight) | Key::Named(NamedKey::Space) => {
                            self.dir_tree.expand_selected();
                        }
                        Key::Named(NamedKey::ArrowLeft) => {
                            self.dir_tree.collapse_selected();
                        }
                        Key::Named(NamedKey::Backspace) => {
                            self.dir_tree.go_parent();
                        }
                        Key::Named(NamedKey::Enter) => {
                            let target = if self.modifiers.shift_key() {
                                self.dir_tree.selected_path().map(|p| p.to_path_buf())
                            } else {
                                self.dir_tree.confirm_selected()
                            };
                            if let Some(path) = target {
                                if !self.term.is_alt_screen() {
                                    let cmd = DirTreePanel::shell_cd_command(&path);
                                    if let Some(pty) = &mut self.pty {
                                        let _ = pty.write_bytes(cmd.as_bytes());
                                    }
                                    self.term.cwd = Some(path);
                                }
                            }
                        }
                        Key::Character(ch)
                            if !self.modifiers.control_key()
                                && !self.modifiers.alt_key()
                                && !self.modifiers.super_key() =>
                        {
                            match ch.as_str() {
                                "k" => self.dir_tree.move_selection(-1),
                                "j" => self.dir_tree.move_selection(1),
                                "l" => self.dir_tree.expand_selected(),
                                "h" => self.dir_tree.collapse_selected(),
                                "." => self.dir_tree.toggle_hidden(),
                                "~" | "H" => self.dir_tree.go_home(),
                                _ => {}
                            }
                        }
                        _ => {}
                    }
                    self.update_cursor_icon();
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }

                // Keyboard navigation & live search while Clipboard History overlay is open
                if self.clipboard.is_open() {
                    match &key_event.logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.clipboard.close_history();
                        }
                        Key::Named(NamedKey::ArrowUp) => {
                            self.clipboard.move_selection(-1);
                        }
                        Key::Named(NamedKey::ArrowDown) => {
                            self.clipboard.move_selection(1);
                        }
                        Key::Named(NamedKey::Tab) => {
                            self.clipboard.toggle_pin_selected();
                        }
                        Key::Named(NamedKey::Enter) => {
                            if let Some(text) = self.clipboard.confirm_selection() {
                                self.paste_text_to_pty(&text);
                            }
                        }
                        Key::Named(NamedKey::Delete) => {
                            self.clipboard.delete_selected();
                        }
                        Key::Named(NamedKey::Backspace) => {
                            if !self.clipboard.filter().is_empty() {
                                self.clipboard.pop_filter_char();
                            } else {
                                self.clipboard.delete_selected();
                            }
                        }
                        _ => {
                            if !self.modifiers.control_key() && !self.modifiers.alt_key() {
                                if let Some(text) = key_event.text.as_deref() {
                                    for ch in text.chars() {
                                        if !ch.is_control() {
                                            self.clipboard.push_filter_char(ch);
                                        }
                                    }
                                }
                            } else if self.modifiers.alt_key() {
                                if let Key::Character(c) = &key_event.logical_key {
                                    if let Some(d) = c.chars().next().and_then(|ch| ch.to_digit(10)) {
                                        if (1..=9).contains(&d) {
                                            if let Some(text) = self.clipboard.select_visible_index((d - 1) as usize) {
                                                self.paste_text_to_pty(&text);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    self.update_cursor_icon();
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }

                // Toggle scrollback search bar (default Ctrl+Shift+F)
                if matches_kb(self.keybindings.search) {
                    self.search_open = !self.search_open;
                    if self.search_open {
                        self.refresh_search();
                    }
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }

                // Keyboard input while scrollback search bar is open
                if self.search_open {
                    match &key_event.logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.search_open = false;
                        }
                        Key::Named(NamedKey::Enter) => {
                            let step = if self.modifiers.shift_key() { -1 } else { 1 };
                            self.step_search(step);
                        }
                        Key::Named(NamedKey::ArrowUp) => self.step_search(-1),
                        Key::Named(NamedKey::ArrowDown) => self.step_search(1),
                        Key::Named(NamedKey::Backspace) => {
                            self.search_query.pop();
                            self.refresh_search();
                        }
                        _ => {
                            if !self.modifiers.control_key() && !self.modifiers.alt_key() {
                                if let Some(text) = key_event.text.as_deref() {
                                    let mut added = false;
                                    for ch in text.chars() {
                                        if !ch.is_control() {
                                            self.search_query.push(ch);
                                            added = true;
                                        }
                                    }
                                    if added {
                                        self.refresh_search();
                                    }
                                }
                            }
                        }
                    }
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }

                // Dynamic font zoom (defaults: Ctrl+= / Ctrl++ , Ctrl+- , Ctrl+0)
                if matches_kb(self.keybindings.zoom_in) {
                    self.apply_font_zoom(self.font_size_pt + 1.0);
                    return;
                }
                if matches_kb(self.keybindings.zoom_out) {
                    self.apply_font_zoom(self.font_size_pt - 1.0);
                    return;
                }
                if matches_kb(self.keybindings.zoom_reset) {
                    self.apply_font_zoom(self.config.font.size);
                    return;
                }

                // Copy active text selection (default Ctrl+Shift+C)
                if matches_kb(self.keybindings.copy) {
                    self.copy_active_selection();
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }

                // Paste from system clipboard / history (default Ctrl+Shift+V) — non-blocking async read
                if matches_kb(self.keybindings.paste) {
                    self.request_clipboard_read(ClipboardReadKind::Paste);
                    return;
                }

                // Open last command output in sv (default Ctrl+Shift+O)
                if matches_kb(self.keybindings.command_output) {
                    if let Some(output) = self.term.last_command_output() {
                        self.sv_panel.open_inline_text("command-output.txt", &output);
                        self.sync_sv_watcher();
                        self.update_cursor_icon();
                        if let Some(win) = &self.window {
                            win.request_redraw();
                        }
                    }
                    return;
                }

                // Jump between OSC 133 shell prompts (defaults Ctrl+Shift+Up / Ctrl+Shift+Down)
                if !self.term.is_alt_screen() {
                    if matches_kb(self.keybindings.prompt_prev) && self.term.jump_prompt(-1) {
                        if let Some(win) = &self.window {
                            win.request_redraw();
                        }
                        return;
                    }
                    if matches_kb(self.keybindings.prompt_next) && self.term.jump_prompt(1) {
                        if let Some(win) = &self.window {
                            win.request_redraw();
                        }
                        return;
                    }
                }

                // Keyboard input while internal sv search bar (/) is active
                if self.sv_panel.is_open() && self.sv_panel.is_search_open() {
                    match &key_event.logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.sv_panel.close_search(true);
                        }
                        Key::Named(NamedKey::Enter) => {
                            if self.modifiers.shift_key() {
                                self.sv_panel.step_search(-1);
                            } else {
                                self.sv_panel.close_search(false);
                            }
                        }
                        Key::Named(NamedKey::ArrowUp) => {
                            self.sv_panel.step_search(-1);
                        }
                        Key::Named(NamedKey::ArrowDown) => {
                            self.sv_panel.step_search(1);
                        }
                        Key::Named(NamedKey::Backspace) => {
                            self.sv_panel.pop_search_char();
                        }
                        _ => {
                            if !self.modifiers.control_key() && !self.modifiers.alt_key() {
                                if let Some(text) = key_event.text.as_deref() {
                                    for ch in text.chars() {
                                        if !ch.is_control() {
                                            self.sv_panel.push_search_char(ch);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }

                // ESC clears active sv search query first, otherwise immediately dismisses the sv panel
                if self.sv_panel.is_open()
                    && self.config.sv_panel.dismiss_on_esc
                    && key_event.logical_key == Key::Named(NamedKey::Escape)
                {
                    if !self.sv_panel.search_query().is_empty() {
                        self.sv_panel.close_search(true);
                    } else {
                        self.dismiss_sv_panel();
                    }
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }

                // Keyboard terminal scrollback (primary screen only — so Shift+Arrows work in nano/vim)
                if !self.term.is_alt_screen()
                    && !self.sv_panel.is_open()
                    && self.modifiers.shift_key()
                    && !self.modifiers.control_key()
                    && !self.modifiers.alt_key()
                {
                    let page = self.term.rows.saturating_sub(2).max(1) as isize;
                    let handled = match key_event.logical_key {
                        Key::Named(NamedKey::PageUp) => {
                            self.term.scroll_view(page);
                            true
                        }
                        Key::Named(NamedKey::PageDown) => {
                            self.term.scroll_view(-page);
                            true
                        }
                        Key::Named(NamedKey::ArrowUp) => {
                            self.term.scroll_view(1);
                            true
                        }
                        Key::Named(NamedKey::ArrowDown) => {
                            self.term.scroll_view(-1);
                            true
                        }
                        Key::Named(NamedKey::Home) => {
                            self.term.scroll_view(isize::MAX / 2);
                            true
                        }
                        Key::Named(NamedKey::End) => {
                            self.term.scroll_to_bottom();
                            true
                        }
                        _ => false,
                    };
                    if handled {
                        if let Some(win) = &self.window {
                            win.request_redraw();
                        }
                        return;
                    }
                }

                // Navigation, gallery stepping, and controls while the sv panel is open
                if self.sv_panel.is_open() {
                    if self.modifiers.alt_key() {
                        if key_event.logical_key == Key::Named(NamedKey::ArrowLeft) {
                            self.sv_panel.nudge_width(5.0);
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                            return;
                        }
                        if key_event.logical_key == Key::Named(NamedKey::ArrowRight) {
                            self.sv_panel.nudge_width(-5.0);
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                            return;
                        }
                        let is_w = matches!(&key_event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("w"))
                            || key_event.physical_key == PhysicalKey::Code(KeyCode::KeyW);
                        if is_w {
                            self.sv_panel.toggle_word_wrap();
                            if matches!(self.selection, Some(s) if s.target == SelectionTarget::SvPanel) {
                                self.selection = None;
                            }
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                            return;
                        }
                        let is_m = matches!(&key_event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("m"))
                            || key_event.physical_key == PhysicalKey::Code(KeyCode::KeyM);
                        if is_m {
                            self.sv_panel.toggle_markdown_mode();
                            if matches!(self.selection, Some(s) if s.target == SelectionTarget::SvPanel) {
                                self.selection = None;
                            }
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                            return;
                        }
                    } else if !self.modifiers.control_key() && !self.modifiers.super_key() {
                        match &key_event.logical_key {
                            Key::Named(NamedKey::ArrowUp) => {
                                if self.sv_panel.is_visual_canvas() && self.sv_panel.image_zoom() > 1.0 {
                                    self.sv_panel.pan_image(0.0, 40.0);
                                } else {
                                    self.sv_panel.scroll_by(-1);
                                }
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                                return;
                            }
                            Key::Named(NamedKey::ArrowDown) => {
                                if self.sv_panel.is_visual_canvas() && self.sv_panel.image_zoom() > 1.0 {
                                    self.sv_panel.pan_image(0.0, -40.0);
                                } else {
                                    self.sv_panel.scroll_by(1);
                                }
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                                return;
                            }
                            Key::Named(NamedKey::PageUp) => {
                                if self.sv_panel.is_pdf_visual() {
                                    self.sv_panel.step_pdf_page(-1);
                                } else {
                                    self.sv_panel.scroll_by(-18);
                                }
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                                return;
                            }
                            Key::Named(NamedKey::PageDown) => {
                                if self.sv_panel.is_pdf_visual() {
                                    self.sv_panel.step_pdf_page(1);
                                } else {
                                    self.sv_panel.scroll_by(18);
                                }
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                                return;
                            }
                            Key::Named(NamedKey::ArrowLeft) => {
                                let changed = if self.sv_panel.is_pdf_visual() {
                                    self.sv_panel.step_pdf_page(-1)
                                } else {
                                    self.sv_panel.step_sibling(-1)
                                };
                                if changed {
                                    self.sync_sv_watcher();
                                    self.selection = None;
                                    if let Some(win) = &self.window {
                                        win.request_redraw();
                                    }
                                }
                                return;
                            }
                            Key::Named(NamedKey::ArrowRight) => {
                                let changed = if self.sv_panel.is_pdf_visual() {
                                    self.sv_panel.step_pdf_page(1)
                                } else {
                                    self.sv_panel.step_sibling(1)
                                };
                                if changed {
                                    self.sync_sv_watcher();
                                    self.selection = None;
                                    if let Some(win) = &self.window {
                                        win.request_redraw();
                                    }
                                }
                                return;
                            }
                            Key::Character(c) if c == "[" => {
                                let changed = if self.sv_panel.is_pdf_visual() {
                                    self.sv_panel.step_pdf_page(-1)
                                } else {
                                    self.sv_panel.step_sibling(-1)
                                };
                                if changed {
                                    self.sync_sv_watcher();
                                    self.selection = None;
                                    if let Some(win) = &self.window {
                                        win.request_redraw();
                                    }
                                }
                                return;
                            }
                            Key::Character(c) if c == "]" => {
                                let changed = if self.sv_panel.is_pdf_visual() {
                                    self.sv_panel.step_pdf_page(1)
                                } else {
                                    self.sv_panel.step_sibling(1)
                                };
                                if changed {
                                    self.sync_sv_watcher();
                                    self.selection = None;
                                    if let Some(win) = &self.window {
                                        win.request_redraw();
                                    }
                                }
                                return;
                            }
                            Key::Character(c) if c == "/" && !self.sv_panel.is_visual_canvas() => {
                                self.sv_panel.open_search();
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                                return;
                            }
                            Key::Character(c) if c == "g" && !self.sv_panel.is_visual_canvas() => {
                                self.sv_panel.scroll_to_top();
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                                return;
                            }
                            Key::Character(c) if c == "G" && !self.sv_panel.is_visual_canvas() => {
                                self.sv_panel.scroll_to_bottom();
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                                return;
                            }
                            Key::Character(c) if c == "F" && !self.sv_panel.is_visual_canvas() => {
                                self.sv_panel.toggle_tail_follow();
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                                return;
                            }
                            Key::Character(c)
                                if c == "n"
                                    && (self.sv_panel.has_search_matches()
                                        || self.sv_panel.is_diff()) =>
                            {
                                if self.sv_panel.has_search_matches() {
                                    self.sv_panel.step_search(1);
                                } else {
                                    self.sv_panel.jump_diff_hunk(1);
                                }
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                                return;
                            }
                            Key::Character(c)
                                if c == "N" && self.sv_panel.has_search_matches() =>
                            {
                                self.sv_panel.step_search(-1);
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                                return;
                            }
                            Key::Character(c)
                                if c == "p"
                                    && (self.sv_panel.is_diff()
                                        || self.sv_panel.has_search_matches()) =>
                            {
                                if self.sv_panel.is_diff() {
                                    self.sv_panel.jump_diff_hunk(-1);
                                } else {
                                    self.sv_panel.step_search(-1);
                                }
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                                return;
                            }
                            Key::Character(c)
                                if (c == "+" || c == "=") && self.sv_panel.is_visual_canvas() =>
                            {
                                self.sv_panel.zoom_image(1.25);
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                                return;
                            }
                            Key::Character(c)
                                if c == "-" && self.sv_panel.is_visual_canvas() =>
                            {
                                self.sv_panel.zoom_image(1.0 / 1.25);
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                                return;
                            }
                            Key::Character(c)
                                if c == "0" && self.sv_panel.is_visual_canvas() =>
                            {
                                self.sv_panel.reset_image_view();
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                                return;
                            }
                            Key::Character(c)
                                if c == "e" && !self.term.is_alt_screen() =>
                            {
                                if let Some(cmd) = self.sv_panel.editor_open_command() {
                                    self.dismiss_sv_panel();
                                    if let Some(pty) = &mut self.pty {
                                        let _ = pty.write_bytes(cmd.as_bytes());
                                    }
                                    if let Some(win) = &self.window {
                                        win.request_redraw();
                                    }
                                    return;
                                }
                            }
                            _ => {}
                        }
                    }
                }

                // Toggle window titlebar at runtime (default Alt+T)
                if matches_kb(self.keybindings.toggle_titlebar) {
                    self.config.window.show_titlebar = !self.config.window.show_titlebar;
                    if let Some(win) = &self.window {
                        win.set_decorations(self.config.window.show_titlebar);
                    }
                    return;
                }

                // Forward encoded input to the shell PTY (and snap back to the live prompt)
                if let Some(bytes) = self.encode_key_to_pty(&key_event) {
                    if self.term.scroll_offset() > 0 {
                        self.term.scroll_to_bottom();
                        if let Some(win) = &self.window {
                            win.request_redraw();
                        }
                    }
                    if let Some(pty) = &mut self.pty {
                        let _ = pty.write_bytes(&bytes);
                    }
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(renderer) = &mut self.renderer {
                    renderer.set_scale_factor(
                        scale_factor,
                        self.font_size_pt,
                        self.config.font.line_height,
                    );
                }
                if let Some(size) = self.window.as_ref().map(|win| win.inner_size()) {
                    self.sync_grid_size(size.width, size.height);
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                }
            }
            WindowEvent::Resized(new_size) => {
                if let Some(renderer) = &mut self.renderer {
                    renderer.resize(new_size);
                }
                self.sync_grid_size(new_size.width, new_size.height);
                self.capture_window_geometry();
                if let Some(win) = &self.window {
                    win.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                if let Some(renderer) = &mut self.renderer {
                    let search_state = if self.search_open {
                        Some(SearchOverlayState {
                            query: &self.search_query,
                            matches: &self.search_matches,
                            active_idx: self.search_active_idx,
                        })
                    } else {
                        None
                    };
                    let hints_state = if self.hints_open {
                        Some(HintsOverlayState {
                            hints: &self.hints_items,
                            input: &self.hints_input,
                            copy_mode: self.hints_copy_mode,
                        })
                    } else {
                        None
                    };
                    renderer.render(
                        &self.config,
                        &mut self.term,
                        &self.kitty,
                        &mut self.sv_panel,
                        &self.dir_tree,
                        self.selection,
                        &self.clipboard,
                        search_state,
                        hints_state,
                    );
                }
            }
            _ => {}
        }
    }
}

/// Encodes disambiguated keys using Kitty Keyboard Protocol (`CSI codepoint ; mod u`).
fn encode_kitty_csi_u(
    key_event: &KeyEvent,
    shift: bool,
    alt: bool,
    ctrl: bool,
    super_key: bool,
    flags: u8,
) -> Option<Vec<u8>> {
    let mod_bits = u8::from(shift)
        | (u8::from(alt) << 1)
        | (u8::from(ctrl) << 2)
        | (u8::from(super_key) << 3);
    let mod_param = 1 + mod_bits;
    let report_all = (flags & 8) != 0;

    let fmt_csi_u = |cp: u32| -> Vec<u8> {
        if mod_bits == 0 {
            format!("\x1b[{cp}u").into_bytes()
        } else {
            format!("\x1b[{cp};{mod_param}u").into_bytes()
        }
    };

    match &key_event.logical_key {
        Key::Named(NamedKey::Escape) => Some(fmt_csi_u(27)),
        Key::Named(NamedKey::Enter) if mod_bits != 0 || report_all => Some(fmt_csi_u(13)),
        Key::Named(NamedKey::Tab) if mod_bits != 0 || report_all => Some(fmt_csi_u(9)),
        Key::Named(NamedKey::Backspace) if mod_bits != 0 || report_all => Some(fmt_csi_u(127)),
        Key::Named(NamedKey::Space) if ctrl || alt || super_key || report_all => Some(fmt_csi_u(32)),
        Key::Character(c) if ctrl || alt || super_key || report_all => {
            let ch = c.chars().next()?;
            let base = if ch.is_ascii_alphabetic() {
                ch.to_ascii_lowercase()
            } else {
                ch
            };
            Some(fmt_csi_u(base as u32))
        }
        _ => None,
    }
}

fn spawn_and_reap(mut cmd: Command) {
    if let Ok(mut child) = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

fn open_external_url(url: &str) {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return;
    }
    let mut cmd = Command::new("xdg-open");
    cmd.arg(url);
    spawn_and_reap(cmd);
}

fn send_desktop_notification(exit_code: i32, secs: u64) {
    let summary = if exit_code == 0 {
        "Svela — Command completed"
    } else {
        "Svela — Command failed"
    };
    let body = format!("Exited with status {exit_code} after {secs}s");
    let mut cmd = Command::new("notify-send");
    cmd.args(["-a", "Svela", "-i", "svela", summary, &body]);
    spawn_and_reap(cmd);
}

fn shell_escape_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let escaped = raw.replace('\'', "'\\''");
    format!("'{escaped}'")
}

fn main() -> Result<()> {
    let launch = match parse_cli_args(std::env::args())? {
        CliAction::PrintAndExit(out) => {
            print!("{out}");
            return Ok(());
        }
        CliAction::Run(opts) => opts,
    };

    let config = SvelaConfig::load_or_default()?;
    let event_loop: EventLoop<AppEvent> = EventLoop::with_user_event().build()?;
    let proxy = event_loop.create_proxy();

    // Native Linux inotify watcher: 0 idle CPU wakeups, instant hot-reload for config & sv --watch
    let watch_proxy = proxy.clone();
    let watcher = FileWatcher::start(SvelaConfig::config_path(), move |ev| {
        let app_ev = match ev {
            WatchEvent::ConfigChanged => AppEvent::ConfigChanged,
            WatchEvent::SvWatchChanged => AppEvent::SvWatchChanged,
        };
        let _ = watch_proxy.send_event(app_ev);
    })
    .ok();

    let mut app = SvelaApp::new(config, launch, proxy, watcher);
    event_loop.run_app(&mut app)?;
    Ok(())
}
