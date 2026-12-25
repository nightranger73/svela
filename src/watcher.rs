//! Native Linux `inotify` filesystem watcher with zero external crate dependencies.
//!
//! Replaces timed polling threads with an event-driven `poll(2)` + `inotify(7)` loop
//! that incurs 0 CPU wakeups while idle and delivers instant notifications for both
//! direct writes and atomic temp+rename saves (`IN_MODIFY | IN_CLOSE_WRITE | IN_MOVED_TO`).

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchEvent {
    ConfigChanged,
    SvWatchChanged,
}

#[cfg(target_os = "linux")]
mod imp {
    use super::WatchEvent;
    use std::ffi::{CString, OsStr, OsString};
    use std::os::raw::{c_int, c_short, c_void};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};

    const O_NONBLOCK: c_int = 0x0000_0800;
    const O_CLOEXEC: c_int = 0x0008_0000;
    const IN_NONBLOCK: c_int = O_NONBLOCK;
    const IN_CLOEXEC: c_int = O_CLOEXEC;

    const IN_MODIFY: u32 = 0x0000_0002;
    const IN_ATTRIB: u32 = 0x0000_0004;
    const IN_CLOSE_WRITE: u32 = 0x0000_0008;
    const IN_MOVED_TO: u32 = 0x0000_0080;
    const IN_CREATE: u32 = 0x0000_0100;
    const IN_DELETE_SELF: u32 = 0x0000_0400;
    const IN_MOVE_SELF: u32 = 0x0000_0800;
    const IN_IGNORED: u32 = 0x0000_8000;

    const DIR_WATCH_MASK: u32 =
        IN_MODIFY | IN_ATTRIB | IN_CLOSE_WRITE | IN_MOVED_TO | IN_CREATE | IN_DELETE_SELF | IN_MOVE_SELF;

    const POLLIN: c_short = 0x0001;
    const DEBOUNCE_MS: c_int = 15;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PollFd {
        fd: c_int,
        events: c_short,
        revents: c_short,
    }

    #[repr(C)]
    struct InotifyEventHeader {
        wd: c_int,
        mask: u32,
        cookie: u32,
        len: u32,
    }

    unsafe extern "C" {
        fn inotify_init1(flags: c_int) -> c_int;
        fn inotify_add_watch(fd: c_int, pathname: *const i8, mask: u32) -> c_int;
        fn inotify_rm_watch(fd: c_int, wd: c_int) -> c_int;
        fn pipe2(pipefd: *mut c_int, flags: c_int) -> c_int;
        fn poll(fds: *mut PollFd, nfds: usize, timeout: c_int) -> c_int;
        fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
        fn close(fd: c_int) -> c_int;
    }

    #[derive(Clone)]
    struct TargetWatch {
        dir: PathBuf,
        file_name: OsString,
        wd: Option<c_int>,
    }

    struct WatchState {
        config_watch: Option<TargetWatch>,
        config_parent_wd: Option<c_int>,
        sv_path: Option<PathBuf>,
        sv_watch: Option<TargetWatch>,
        shutdown: bool,
    }

    pub struct FileWatcher {
        inotify_fd: c_int,
        wake_tx: c_int,
        state: Arc<Mutex<WatchState>>,
        handle: Option<JoinHandle<()>>,
    }

    impl FileWatcher {
        pub fn start<F>(config_path: Option<PathBuf>, on_event: F) -> std::io::Result<Self>
        where
            F: Fn(WatchEvent) + Send + 'static,
        {
            let inotify_fd = unsafe { inotify_init1(IN_NONBLOCK | IN_CLOEXEC) };
            if inotify_fd < 0 {
                return Err(std::io::Error::last_os_error());
            }

            let mut pipe_fds = [0 as c_int; 2];
            if unsafe { pipe2(pipe_fds.as_mut_ptr(), O_NONBLOCK | O_CLOEXEC) } < 0 {
                let err = std::io::Error::last_os_error();
                unsafe {
                    close(inotify_fd);
                }
                return Err(err);
            }
            let wake_rx = pipe_fds[0];
            let wake_tx = pipe_fds[1];

            // Register initial config watch synchronously BEFORE spawning the worker thread
            // so events emitted immediately after `start()` returns are never missed.
            let mut config_parent_wd: Option<c_int> = None;
            let config_watch = config_path.as_deref().and_then(split_parent_and_name).map(
                |(dir, file_name)| {
                    let wd = add_dir_watch(inotify_fd, &dir);
                    if wd.is_none() {
                        if let Some(grandparent) = dir.parent() {
                            config_parent_wd = add_dir_watch(inotify_fd, grandparent);
                        }
                    }
                    TargetWatch { dir, file_name, wd }
                },
            );

            let state = Arc::new(Mutex::new(WatchState {
                config_watch,
                config_parent_wd,
                sv_path: None,
                sv_watch: None,
                shutdown: false,
            }));
            let worker_state = Arc::clone(&state);

            let handle = thread::Builder::new()
                .name("svela-inotify".into())
                .spawn(move || {
                    run_watch_loop(inotify_fd, wake_rx, worker_state, on_event);
                    unsafe {
                        close(wake_rx);
                    }
                })
                .inspect_err(|_| unsafe {
                    close(inotify_fd);
                    close(wake_rx);
                    close(wake_tx);
                })?;

            Ok(Self {
                inotify_fd,
                wake_tx,
                state,
                handle: Some(handle),
            })
        }

        pub fn set_sv_watch(&self, path: Option<PathBuf>) {
            let Ok(mut guard) = self.state.lock() else {
                return;
            };
            if guard.sv_path == path {
                return;
            }
            guard.sv_path = path.clone();

            // Register/remove kernel inotify watch synchronously under the lock so
            // subsequent file writes are captured immediately with zero startup race.
            let keep_cfg_wd = guard
                .config_watch
                .as_ref()
                .and_then(|c| c.wd)
                .or(guard.config_parent_wd);
            let old_sv_wd = guard.sv_watch.as_ref().and_then(|s| s.wd);
            guard.sv_watch = path
                .as_deref()
                .and_then(split_parent_and_name)
                .map(|(dir, file_name)| {
                    let wd = add_dir_watch(self.inotify_fd, &dir);
                    TargetWatch { dir, file_name, wd }
                });
            let new_sv_wd = guard.sv_watch.as_ref().and_then(|s| s.wd);
            if old_sv_wd != new_sv_wd {
                remove_watch_if_unshared(self.inotify_fd, old_sv_wd, keep_cfg_wd);
            }
        }

        fn signal_wake(&self) {
            let byte: u8 = 1;
            let _ = unsafe { write(self.wake_tx, (&byte as *const u8).cast::<c_void>(), 1) };
        }
    }

    impl Drop for FileWatcher {
        fn drop(&mut self) {
            if let Ok(mut guard) = self.state.lock() {
                guard.shutdown = true;
            }
            self.signal_wake();
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
            unsafe {
                close(self.inotify_fd);
                close(self.wake_tx);
            }
        }
    }

    fn split_parent_and_name(path: &Path) -> Option<(PathBuf, OsString)> {
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir().ok()?.join(path)
        };
        let file_name = abs.file_name()?.to_os_string();
        let parent = abs
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("/"));
        Some((parent, file_name))
    }

    fn add_dir_watch(inotify_fd: c_int, dir: &Path) -> Option<c_int> {
        let c_dir = CString::new(dir.as_os_str().as_bytes()).ok()?;
        let wd = unsafe { inotify_add_watch(inotify_fd, c_dir.as_ptr(), DIR_WATCH_MASK) };
        if wd >= 0 { Some(wd) } else { None }
    }

    fn remove_watch_if_unshared(inotify_fd: c_int, wd: Option<c_int>, keep_wd: Option<c_int>) {
        if let Some(id) = wd {
            if Some(id) != keep_wd {
                unsafe {
                    inotify_rm_watch(inotify_fd, id);
                }
            }
        }
    }

    fn drain_fd(fd: c_int) {
        let mut buf = [0u8; 64];
        loop {
            let n = unsafe { read(fd, buf.as_mut_ptr().cast::<c_void>(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }

    fn drain_inotify_events(inotify_fd: c_int, state: &mut WatchState) -> (bool, bool) {
        let mut config_hit = false;
        let mut sv_hit = false;
        let mut buf = [0u8; 8192];
        let hdr_size = std::mem::size_of::<InotifyEventHeader>();

        loop {
            let n = unsafe { read(inotify_fd, buf.as_mut_ptr().cast::<c_void>(), buf.len()) };
            if n <= 0 {
                break;
            }
            let len = n as usize;
            let mut offset = 0usize;
            while offset + hdr_size <= len {
                let hdr = unsafe {
                    std::ptr::read_unaligned(buf.as_ptr().add(offset) as *const InotifyEventHeader)
                };
                let name_start = offset + hdr_size;
                let name_end = (name_start + hdr.len as usize).min(len);
                offset = name_end;

                if (hdr.mask & IN_IGNORED) != 0 {
                    continue;
                }

                let name_bytes = &buf[name_start..name_end];
                let nul_pos = name_bytes
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(name_bytes.len());
                let event_name = OsStr::from_bytes(&name_bytes[..nul_pos]);

                // If the config directory itself did not exist at startup, re-arm once created
                if let (Some(parent_wd), Some(cfg)) =
                    (state.config_parent_wd, state.config_watch.as_mut())
                {
                    if hdr.wd == parent_wd && cfg.wd.is_none() {
                        if let Some(new_wd) = add_dir_watch(inotify_fd, &cfg.dir) {
                            cfg.wd = Some(new_wd);
                            remove_watch_if_unshared(
                                inotify_fd,
                                Some(parent_wd),
                                state.sv_watch.as_ref().and_then(|s| s.wd),
                            );
                            state.config_parent_wd = None;
                            config_hit = true;
                        }
                    }
                }

                if let Some(cfg) = state.config_watch.as_mut() {
                    if cfg.wd == Some(hdr.wd) {
                        if (hdr.mask & (IN_DELETE_SELF | IN_MOVE_SELF)) != 0 {
                            cfg.wd = add_dir_watch(inotify_fd, &cfg.dir);
                            config_hit = true;
                        } else if event_name.is_empty() || event_name == cfg.file_name.as_os_str() {
                            config_hit = true;
                        }
                    }
                }

                if let Some(sv) = state.sv_watch.as_mut() {
                    if sv.wd == Some(hdr.wd) {
                        if (hdr.mask & (IN_DELETE_SELF | IN_MOVE_SELF)) != 0 {
                            sv.wd = add_dir_watch(inotify_fd, &sv.dir);
                            sv_hit = true;
                        } else if event_name.is_empty() || event_name == sv.file_name.as_os_str() {
                            sv_hit = true;
                        }
                    }
                }
            }
        }
        (config_hit, sv_hit)
    }

    fn run_watch_loop<F>(
        inotify_fd: c_int,
        wake_rx: c_int,
        state: Arc<Mutex<WatchState>>,
        on_event: F,
    ) where
        F: Fn(WatchEvent) + Send + 'static,
    {
        let mut pending_config = false;
        let mut pending_sv = false;

        loop {
            let shutdown = state.lock().map(|g| g.shutdown).unwrap_or(true);
            if shutdown {
                break;
            }

            let timeout = if pending_config || pending_sv {
                DEBOUNCE_MS
            } else {
                -1
            };
            let mut fds = [
                PollFd {
                    fd: inotify_fd,
                    events: POLLIN,
                    revents: 0,
                },
                PollFd {
                    fd: wake_rx,
                    events: POLLIN,
                    revents: 0,
                },
            ];

            let ready = unsafe { poll(fds.as_mut_ptr(), fds.len(), timeout) };
            if ready < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }

            if ready == 0 {
                if pending_config {
                    pending_config = false;
                    on_event(WatchEvent::ConfigChanged);
                }
                if pending_sv {
                    pending_sv = false;
                    on_event(WatchEvent::SvWatchChanged);
                }
                continue;
            }

            if (fds[1].revents & POLLIN) != 0 {
                drain_fd(wake_rx);
            }
            if (fds[0].revents & POLLIN) != 0 {
                if let Ok(mut guard) = state.lock() {
                    let (cfg_hit, sv_hit) = drain_inotify_events(inotify_fd, &mut guard);
                    pending_config |= cfg_hit;
                    pending_sv |= sv_hit;
                }
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::WatchEvent;
    use std::path::PathBuf;

    pub struct FileWatcher;

    impl FileWatcher {
        pub fn start<F>(_config_path: Option<PathBuf>, _on_event: F) -> std::io::Result<Self>
        where
            F: Fn(WatchEvent) + Send + 'static,
        {
            Ok(Self)
        }

        pub fn set_sv_watch(&self, _path: Option<PathBuf>) {}
    }
}

pub use imp::FileWatcher;

impl FileWatcher {
    pub fn watch_sv_path(&self, path: Option<&Path>) {
        self.set_sv_watch(path.map(Path::to_path_buf));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod watcher_tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "svela_watcher_test_{label}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn notifies_on_direct_write_and_atomic_rename_and_sv_switch() {
        let dir = make_temp_dir("inotify");
        let cfg_path = dir.join("config.toml");
        let log_path = dir.join("app.log");
        fs::write(&cfg_path, "opacity = 0.9\n").unwrap();
        fs::write(&log_path, "line 1\n").unwrap();

        let (tx, rx) = mpsc::channel();
        let watcher = FileWatcher::start(Some(cfg_path.clone()), move |ev| {
            let _ = tx.send(ev);
        })
        .expect("start Linux inotify watcher");

        // 1. Atomic temp+rename replacement of config.toml (Vim/Neovim style)
        let tmp_cfg = dir.join("config.toml.tmp");
        fs::write(&tmp_cfg, "opacity = 0.85\n").unwrap();
        fs::rename(&tmp_cfg, &cfg_path).unwrap();
        let ev = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("expected ConfigChanged after atomic rename");
        assert_eq!(ev, WatchEvent::ConfigChanged);

        // 2. Enable sv watch on a file in the SAME directory as config.toml
        watcher.set_sv_watch(Some(log_path.clone()));
        fs::write(&log_path, "line 1\nline 2\n").unwrap();
        let ev = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("expected SvWatchChanged after write");
        assert_eq!(ev, WatchEvent::SvWatchChanged);

        // 3. Clearing sv watch must NOT remove the shared config.toml directory watch
        watcher.set_sv_watch(None);
        fs::write(&cfg_path, "opacity = 0.95\n").unwrap();
        let ev = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("config watch must stay active after clearing sv watch");
        assert_eq!(ev, WatchEvent::ConfigChanged);

        drop(watcher);
        let _ = fs::remove_dir_all(&dir);
    }
}
