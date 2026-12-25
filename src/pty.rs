use crate::AppEvent;
use anyhow::Result;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use std::io::{Read, Write};
use std::path::Path;
use std::thread;
use winit::event_loop::EventLoopProxy;

pub struct PtySession {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    _child: Box<dyn Child + Send + Sync>,
}

impl PtySession {
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        cols: u16,
        rows: u16,
        pixel_width: u16,
        pixel_height: u16,
        working_dir: Option<&Path>,
        command: Option<&[String]>,
        proxy: EventLoopProxy<AppEvent>,
    ) -> Result<Self> {
        let pty_system = native_pty_system();
        let pair = pty_system.openpty(PtySize {
            rows: rows.max(4),
            cols: cols.max(10),
            pixel_width,
            pixel_height,
        })?;

        let mut cmd = if let Some(argv) = command.filter(|a| !a.is_empty()) {
            let mut c = CommandBuilder::new(&argv[0]);
            for arg in &argv[1..] {
                c.arg(arg);
            }
            c
        } else {
            let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into());
            CommandBuilder::new(shell)
        };
        if let Some(dir) = working_dir {
            cmd.cwd(dir);
        } else if let Ok(cwd) = std::env::current_dir() {
            cmd.cwd(cwd);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("TERM_PROGRAM", "svela");
        cmd.env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
        cmd.env("KITTY_WINDOW_ID", "1");
        cmd.env("SVELA_TERM", "1");

        let child = pair.slave.spawn_command(cmd)?;
        drop(pair.slave);

        let mut reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;

        thread::spawn(move || {
            let mut buf = [0u8; 16384];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => {
                        let _ = proxy.send_event(AppEvent::PtyExited);
                        break;
                    }
                    Ok(n) => {
                        if proxy.send_event(AppEvent::PtyBytes(buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        let _ = proxy.send_event(AppEvent::PtyExited);
                        break;
                    }
                }
            }
        });

        Ok(Self {
            master: pair.master,
            writer,
            _child: child,
        })
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        self.writer.write_all(bytes)?;
        self.writer.flush()?;
        Ok(())
    }

    pub fn resize(&self, cols: u16, rows: u16, pixel_width: u16, pixel_height: u16) -> Result<()> {
        self.master.resize(PtySize {
            rows: rows.max(4),
            cols: cols.max(10),
            pixel_width,
            pixel_height,
        })?;
        Ok(())
    }
}
