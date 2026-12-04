mod clipboard;
mod config;
mod kitty;
mod pty;
mod renderer;
mod sv_panel;
mod term;

use anyhow::Result;
use clipboard::{ClipboardManager, SelectionTarget, TextSelection};
use config::SvelaConfig;
use kitty::KittyDirectStore;
use pty::PtySession;
use renderer::Renderer;
use sv_panel::{PreviewCommand, SidePreviewPanel};
use term::TerminalGrid;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{CursorIcon, Window, WindowAttributes, WindowId};

#[derive(Debug)]
pub enum AppEvent {
    PtyBytes(Vec<u8>),
    PtyExited,
}

struct SvelaApp {
    config: SvelaConfig,
    proxy: EventLoopProxy<AppEvent>,
    window: Option<std::sync::Arc<Window>>,
    renderer: Option<Renderer>,
    pty: Option<PtySession>,
    term: TerminalGrid,
    kitty: KittyDirectStore,
    sv_panel: SidePreviewPanel,
    clipboard: ClipboardManager,
    selection: Option<TextSelection>,
    selecting: bool,
    selection_moved: bool,
    modifiers: ModifiersState,
    cursor_x: f64,
    cursor_y: f64,
    cursor_inside: bool,
    cursor_icon: CursorIcon,
    dragging_divider: bool,
}

impl SvelaApp {
    fn new(config: SvelaConfig, proxy: EventLoopProxy<AppEvent>) -> Self {
        let width_pct = config.sv_panel.default_width_pct;
        let word_wrap = config.sv_panel.word_wrap;
        let palette = config.theme.preset.palette();
        Self {
            config,
            proxy,
            window: None,
            renderer: None,
            pty: None,
            term: TerminalGrid::new(96, 28, palette),
            kitty: KittyDirectStore::default(),
            sv_panel: SidePreviewPanel::new(width_pct, word_wrap),
            clipboard: ClipboardManager::new(),
            selection: None,
            selecting: false,
            selection_moved: false,
            modifiers: ModifiersState::empty(),
            cursor_x: 0.0,
            cursor_y: 0.0,
            cursor_inside: false,
            cursor_icon: CursorIcon::Default,
            dragging_divider: false,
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
        } else if self.sv_panel.is_open() {
            let divider_x = self.sv_panel.divider_x(size.width as f32);
            if (self.cursor_x as f32 - divider_x).abs() <= 10.0 {
                CursorIcon::ColResize
            } else if (self.cursor_x as f32) > divider_x {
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
            } else {
                CursorIcon::Text
            }
        } else {
            CursorIcon::Text
        };

        self.set_cursor_icon(desired);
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

    fn apply_osc_sv(&mut self, command: PreviewCommand) {
        match command {
            PreviewCommand::Open(path) => {
                if let Err(err) = self.sv_panel.open_path(&path) {
                    eprintln!("sv preview error: {err}");
                } else if matches!(self.selection, Some(s) if s.target == SelectionTarget::SvPanel) {
                    self.selection = None;
                }
            }
            PreviewCommand::Close => {
                self.sv_panel.dismiss();
                if matches!(self.selection, Some(s) if s.target == SelectionTarget::SvPanel) {
                    self.selection = None;
                }
            }
        }
        self.update_cursor_icon();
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

    fn copy_active_selection(&mut self) {
        let Some(sel) = self.selection else {
            return;
        };
        let (start, end) = sel.ordered();
        let text = match sel.target {
            SelectionTarget::Terminal => self.term.extract_selection(start, end),
            SelectionTarget::SvPanel => self
                .renderer
                .as_ref()
                .map(|r| r.extract_sv_selection(start, end))
                .unwrap_or_default(),
        };
        if !text.is_empty() {
            self.clipboard.copy(text);
        }
    }

    fn encode_key_to_pty(&self, key_event: &KeyEvent) -> Option<Vec<u8>> {
        let shift = self.modifiers.shift_key();
        let alt = self.modifiers.alt_key();
        let ctrl = self.modifiers.control_key();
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

        let attrs = WindowAttributes::default()
            .with_title(self.config.window.title.clone())
            .with_inner_size(LogicalSize::new(1080.0, 680.0))
            .with_decorations(self.config.window.show_titlebar)
            .with_transparent(self.config.window.opacity < 1.0);

        #[cfg(target_os = "linux")]
        let attrs = {
            let attrs = winit::platform::wayland::WindowAttributesExtWayland::with_name(
                attrs,
                "svela",
                "svela",
            );
            winit::platform::x11::WindowAttributesExtX11::with_name(attrs, "svela", "svela")
        };

        let window = std::sync::Arc::new(
            event_loop
                .create_window(attrs)
                .expect("failed to create Wayland/X11 window"),
        );

        let renderer = pollster::block_on(Renderer::new(window.clone(), &self.config))
            .expect("wgpu initialization failed");

        let size = window.inner_size();
        let (cols, rows) = renderer.compute_grid_size(size.width, size.height, &self.config);
        let (cell_w, cell_h) = renderer.cell_size();
        self.term.resize(cols, rows);

        let grid_w = (cols * cell_w).min(u16::MAX as usize) as u16;
        let grid_h = (rows * cell_h).min(u16::MAX as usize) as u16;

        let pty = PtySession::spawn_default_shell(
            cols as u16,
            rows as u16,
            grid_w,
            grid_h,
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
                    self.config.kitty.max_inline_height_px as usize,
                );

                if let Some(pty) = &mut self.pty {
                    for reply in outcome.pty_replies {
                        let _ = pty.write_bytes(&reply);
                    }
                }
                for cmd in outcome.sv_commands {
                    self.apply_osc_sv(cmd);
                }
                if let Some(title) = outcome.window_title {
                    if let Some(win) = &self.window {
                        win.set_title(&title);
                    }
                }
                if let Some(win) = &self.window {
                    win.request_redraw();
                }
            }
            AppEvent::PtyExited => {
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
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::Focused(false) => {
                if !self.dragging_divider && !self.selecting {
                    self.cursor_inside = false;
                    self.set_cursor_icon(CursorIcon::Default);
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
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                if state == ElementState::Pressed {
                    if self.clipboard.is_open() {
                        let hit = self
                            .renderer
                            .as_ref()
                            .and_then(|r| r.hit_test_clipboard_entry(self.cursor_x, self.cursor_y));
                        if let Some(idx) = hit {
                            if let Some(text) = self.clipboard.select_index(idx) {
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

                    if self.sv_panel.is_open() {
                        if let Some(win) = &self.window {
                            let divider_x = self.sv_panel.divider_x(win.inner_size().width as f32);
                            if (self.cursor_x as f32 - divider_x).abs() <= 10.0 {
                                self.dragging_divider = true;
                                self.update_cursor_icon();
                                return;
                            }
                            if (self.cursor_x as f32) > divider_x {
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
                                win.request_redraw();
                                return;
                            }
                        }
                    }

                    if let Some(pt) = self.renderer.as_ref().and_then(|r| {
                        r.hit_test_terminal(self.cursor_x, self.cursor_y, &self.config, &self.term)
                    }) {
                        self.selection = Some(TextSelection {
                            target: SelectionTarget::Terminal,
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
                } else {
                    if self.selecting && !self.selection_moved {
                        self.selection = None;
                        if let Some(win) = &self.window {
                            win.request_redraw();
                        }
                    }
                    self.selecting = false;
                    self.dragging_divider = false;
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

                let over_sv = if self.sv_panel.is_open() {
                    self.window
                        .as_ref()
                        .map(|w| {
                            let divider_x = self.sv_panel.divider_x(w.inner_size().width as f32);
                            (self.cursor_x as f32) >= divider_x
                        })
                        .unwrap_or(true)
                } else {
                    false
                };

                if over_sv {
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
                } else {
                    // Scroll wheel up (y > 0) moves up into terminal scrollback history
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
                let is_c = matches!(&key_event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("c"))
                    || key_event.physical_key == PhysicalKey::Code(KeyCode::KeyC);
                let is_v = matches!(&key_event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("v"))
                    || key_event.physical_key == PhysicalKey::Code(KeyCode::KeyV);

                // Ctrl+Super(Win)+V toggles the interactive Clipboard History overlay
                if self.modifiers.control_key() && self.modifiers.super_key() && is_v {
                    self.clipboard.toggle_history();
                    self.update_cursor_icon();
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }

                // Keyboard navigation while Clipboard History overlay is open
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
                        Key::Named(NamedKey::Enter) => {
                            if let Some(text) = self.clipboard.confirm_selection() {
                                self.paste_text_to_pty(&text);
                            }
                        }
                        Key::Named(NamedKey::Delete) | Key::Named(NamedKey::Backspace) => {
                            self.clipboard.delete_selected();
                        }
                        Key::Character(c) => {
                            if c.eq_ignore_ascii_case("k") {
                                self.clipboard.move_selection(-1);
                            } else if c.eq_ignore_ascii_case("j") {
                                self.clipboard.move_selection(1);
                            } else if let Some(d) = c.chars().next().and_then(|ch| ch.to_digit(10)) {
                                if (1..=9).contains(&d) {
                                    if let Some(text) = self.clipboard.select_index((d - 1) as usize) {
                                        self.paste_text_to_pty(&text);
                                    }
                                }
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

                // Ctrl+Shift+C copies active text selection (Terminal or sv preview panel)
                if self.modifiers.control_key() && self.modifiers.shift_key() && is_c {
                    self.copy_active_selection();
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }

                // Ctrl+Shift+V pastes from system clipboard / history into the PTY
                if self.modifiers.control_key() && self.modifiers.shift_key() && is_v {
                    if let Some(text) = self.clipboard.paste() {
                        self.paste_text_to_pty(&text);
                    }
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }

                // ESC immediately dismisses the sv side preview panel
                if self.sv_panel.is_open()
                    && self.config.sv_panel.dismiss_on_esc
                    && key_event.logical_key == Key::Named(NamedKey::Escape)
                {
                    self.sv_panel.dismiss();
                    if matches!(self.selection, Some(s) if s.target == SelectionTarget::SvPanel) {
                        self.selection = None;
                    }
                    self.update_cursor_icon();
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

                // Navigation and controls while the sv panel is open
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
                    } else {
                        match key_event.logical_key {
                            Key::Named(NamedKey::ArrowUp) => {
                                self.sv_panel.scroll_by(-1);
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                                return;
                            }
                            Key::Named(NamedKey::ArrowDown) => {
                                self.sv_panel.scroll_by(1);
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                                return;
                            }
                            Key::Named(NamedKey::PageUp) => {
                                self.sv_panel.scroll_by(-18);
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                                return;
                            }
                            Key::Named(NamedKey::PageDown) => {
                                self.sv_panel.scroll_by(18);
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                                return;
                            }
                            _ => {}
                        }
                    }
                }

                // Alt+T toggles the window titlebar at runtime
                if self.modifiers.alt_key() {
                    let is_t = matches!(&key_event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("t"))
                        || key_event.physical_key == PhysicalKey::Code(KeyCode::KeyT);
                    if is_t {
                        self.config.window.show_titlebar = !self.config.window.show_titlebar;
                        if let Some(win) = &self.window {
                            win.set_decorations(self.config.window.show_titlebar);
                        }
                        return;
                    }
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
            WindowEvent::Resized(new_size) => {
                if let Some(renderer) = &mut self.renderer {
                    renderer.resize(new_size);
                }
                self.sync_grid_size(new_size.width, new_size.height);
                if let Some(win) = &self.window {
                    win.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                if let Some(renderer) = &mut self.renderer {
                    renderer.render(
                        &self.config,
                        &self.term,
                        &self.kitty,
                        &self.sv_panel,
                        self.selection,
                        &self.clipboard,
                    );
                }
            }
            _ => {}
        }
    }
}

fn main() -> Result<()> {
    let config = SvelaConfig::load_or_default()?;
    let event_loop: EventLoop<AppEvent> = EventLoop::with_user_event().build()?;
    let proxy = event_loop.create_proxy();
    let mut app = SvelaApp::new(config, proxy);
    event_loop.run_app(&mut app)?;
    Ok(())
}
