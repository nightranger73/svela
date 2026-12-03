mod config;
mod kitty;
mod pty;
mod renderer;
mod sv_panel;
mod term;

use anyhow::Result;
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
use winit::window::{Window, WindowAttributes, WindowId};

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
    modifiers: ModifiersState,
    cursor_x: f64,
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
            modifiers: ModifiersState::empty(),
            cursor_x: 0.0,
            dragging_divider: false,
        }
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
                }
            }
            PreviewCommand::Close => self.sv_panel.dismiss(),
        }
    }

    fn encode_key_to_pty(&self, key_event: &KeyEvent) -> Option<Vec<u8>> {
        let ctrl = self.modifiers.control_key();
        let alt = self.modifiers.alt_key();

        if ctrl {
            if let Key::Character(c) = &key_event.logical_key {
                if let Some(ch) = c.chars().next() {
                    let lower = ch.to_ascii_lowercase();
                    if lower.is_ascii_alphabetic() {
                        return Some(vec![(lower as u8) - b'a' + 1]);
                    }
                    if ch == '[' {
                        return Some(vec![0x1b]);
                    }
                    if ch == ' ' {
                        return Some(vec![0x00]);
                    }
                }
            }
        }

        match &key_event.logical_key {
            Key::Named(NamedKey::Enter) => Some(b"\r".to_vec()),
            Key::Named(NamedKey::Backspace) => Some(vec![0x7f]),
            Key::Named(NamedKey::Tab) => Some(b"\t".to_vec()),
            Key::Named(NamedKey::Escape) => Some(vec![0x1b]),
            Key::Named(NamedKey::ArrowUp) => Some(b"\x1b[A".to_vec()),
            Key::Named(NamedKey::ArrowDown) => Some(b"\x1b[B".to_vec()),
            Key::Named(NamedKey::ArrowRight) => Some(b"\x1b[C".to_vec()),
            Key::Named(NamedKey::ArrowLeft) => Some(b"\x1b[D".to_vec()),
            Key::Named(NamedKey::Home) => Some(b"\x1b[H".to_vec()),
            Key::Named(NamedKey::End) => Some(b"\x1b[F".to_vec()),
            Key::Named(NamedKey::Delete) => Some(b"\x1b[3~".to_vec()),
            Key::Named(NamedKey::PageUp) => Some(b"\x1b[5~".to_vec()),
            Key::Named(NamedKey::PageDown) => Some(b"\x1b[6~".to_vec()),
            Key::Named(NamedKey::Space) => Some(b" ".to_vec()),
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
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor_x = position.x;
                if self.dragging_divider {
                    if let Some(win) = &self.window {
                        let total_w = win.inner_size().width.max(1) as f32;
                        let right_w = (total_w - position.x as f32).max(0.0);
                        self.sv_panel.set_width_pct((right_w / total_w) * 100.0);
                        win.request_redraw();
                    }
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                if state == ElementState::Pressed && self.sv_panel.is_open() {
                    if let Some(win) = &self.window {
                        let divider_x = self.sv_panel.divider_x(win.inner_size().width as f32);
                        if (self.cursor_x as f32 - divider_x).abs() <= 10.0 {
                            self.dragging_divider = true;
                        }
                    }
                } else {
                    self.dragging_divider = false;
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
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
                // ESC immediately dismisses the sv side preview panel
                if self.sv_panel.is_open()
                    && self.config.sv_panel.dismiss_on_esc
                    && key_event.logical_key == Key::Named(NamedKey::Escape)
                {
                    self.sv_panel.dismiss();
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }

                // Keyboard terminal scrollback (Shift + PgUp/PgDn/Up/Down/Home/End)
                if self.modifiers.shift_key() && !self.modifiers.control_key() && !self.modifiers.alt_key() {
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
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                            return;
                        }
                        let is_m = matches!(&key_event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("m"))
                            || key_event.physical_key == PhysicalKey::Code(KeyCode::KeyM);
                        if is_m {
                            self.sv_panel.toggle_markdown_mode();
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
                    renderer.render(&self.config, &self.term, &self.kitty, &self.sv_panel);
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
