use anyhow::{bail, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

#[derive(Debug, Clone)]
pub enum PreviewCommand {
    Open {
        path: PathBuf,
        line: Option<usize>,
        watch: bool,
    },
    Close,
}

#[derive(Debug, Clone)]
pub enum PreviewPayload {
    Text {
        path: PathBuf,
        lines: Vec<String>,
        is_markdown: bool,
        highlight_line: Option<usize>,
    },
    Image {
        cache_id: u64,
        path: PathBuf,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    Video {
        cache_id: u64,
        path: PathBuf,
        poster: Option<(u32, u32, Vec<u8>)>,
    },
}

pub const SV_CACHE_ID_BASE: u64 = 0x8000_0000_0000_0001;

pub struct SidePreviewPanel {
    width_pct: f32,
    word_wrap: bool,
    render_markdown: bool,
    scroll_line: usize,
    next_cache_id: u64,
    active: Option<PreviewPayload>,
    watch_path: Option<PathBuf>,
    watch_mtime: Option<SystemTime>,
    siblings: Vec<PathBuf>,
    sibling_idx: usize,
}

impl SidePreviewPanel {
    pub fn new(default_width_pct: f32, word_wrap: bool) -> Self {
        Self {
            width_pct: default_width_pct.clamp(30.0, 78.0),
            word_wrap,
            render_markdown: true,
            scroll_line: 0,
            next_cache_id: SV_CACHE_ID_BASE,
            active: None,
            watch_path: None,
            watch_mtime: None,
            siblings: Vec::new(),
            sibling_idx: 0,
        }
    }

    pub fn is_open(&self) -> bool {
        self.active.is_some()
    }

    pub fn is_watching(&self) -> bool {
        self.watch_path.is_some()
    }

    pub fn sibling_position(&self) -> Option<(usize, usize)> {
        if self.siblings.len() > 1 {
            Some((self.sibling_idx + 1, self.siblings.len()))
        } else {
            None
        }
    }

    pub fn width_pct(&self) -> f32 {
        self.width_pct
    }

    pub fn word_wrap(&self) -> bool {
        self.word_wrap
    }

    pub fn set_word_wrap(&mut self, wrap: bool) {
        self.word_wrap = wrap;
    }

    pub fn render_markdown(&self) -> bool {
        self.render_markdown
    }

    pub fn scroll_line(&self) -> usize {
        self.scroll_line
    }

    pub fn toggle_word_wrap(&mut self) {
        self.word_wrap = !self.word_wrap;
    }

    pub fn toggle_markdown_mode(&mut self) {
        self.render_markdown = !self.render_markdown;
        self.scroll_line = 0;
    }

    pub fn scroll_by(&mut self, delta: isize) {
        if delta < 0 {
            self.scroll_line = self.scroll_line.saturating_sub(delta.unsigned_abs());
        } else {
            self.scroll_line = self.scroll_line.saturating_add(delta as usize);
        }
    }

    pub fn active(&self) -> Option<&PreviewPayload> {
        self.active.as_ref()
    }

    pub fn dismiss(&mut self) {
        self.active = None;
        self.scroll_line = 0;
        self.watch_path = None;
        self.watch_mtime = None;
        self.siblings.clear();
        self.sibling_idx = 0;
    }

    pub fn set_width_pct(&mut self, pct: f32) {
        self.width_pct = pct.clamp(30.0, 78.0);
    }

    pub fn nudge_width(&mut self, delta_pct: f32) {
        self.set_width_pct(self.width_pct + delta_pct);
    }

    pub fn divider_x(&self, window_width: f32) -> f32 {
        window_width * (1.0 - self.width_pct / 100.0)
    }

    pub fn open_inline_text(&mut self, title: &str, content: &str) {
        self.scroll_line = 0;
        self.render_markdown = false;
        self.watch_path = None;
        self.watch_mtime = None;
        self.siblings.clear();
        self.sibling_idx = 0;
        let lines = content.lines().take(5000).map(str::to_string).collect();
        self.active = Some(PreviewPayload::Text {
            path: PathBuf::from(title),
            lines,
            is_markdown: false,
            highlight_line: None,
        });
    }

    pub fn open_path_opts(&mut self, path: &Path, line: Option<usize>, watch: bool) -> Result<()> {
        self.load_file_inner(path, line, true)?;
        self.refresh_siblings(path);
        if watch {
            self.watch_path = Some(path.to_path_buf());
            self.watch_mtime = fs::metadata(path).and_then(|m| m.modified()).ok();
        } else {
            self.watch_path = None;
            self.watch_mtime = None;
        }
        Ok(())
    }

    pub fn step_sibling(&mut self, delta: isize) -> bool {
        if self.siblings.len() <= 1 {
            return false;
        }
        let len = self.siblings.len() as isize;
        let next = ((self.sibling_idx as isize + delta).rem_euclid(len)) as usize;
        if next == self.sibling_idx {
            return false;
        }
        let target = self.siblings[next].clone();
        let watch = self.watch_path.is_some();
        if self.load_file_inner(&target, None, true).is_ok() {
            self.sibling_idx = next;
            if watch {
                self.watch_path = Some(target.clone());
                self.watch_mtime = fs::metadata(&target).and_then(|m| m.modified()).ok();
            }
            true
        } else {
            false
        }
    }

    pub fn poll_watch_reload(&mut self) -> bool {
        let Some(path) = self.watch_path.clone() else {
            return false;
        };
        let Ok(mtime) = fs::metadata(&path).and_then(|m| m.modified()) else {
            return false;
        };
        if self.watch_mtime == Some(mtime) {
            return false;
        }
        let preserved_scroll = self.scroll_line;
        if self.load_file_inner(&path, None, false).is_ok() {
            self.watch_mtime = Some(mtime);
            self.scroll_line = preserved_scroll;
            true
        } else {
            false
        }
    }

    fn load_file_inner(
        &mut self,
        path: &Path,
        line: Option<usize>,
        reset_scroll: bool,
    ) -> Result<()> {
        if !path.exists() {
            bail!("File not found: {}", path.display());
        }
        if reset_scroll {
            self.scroll_line = line.map(|n| n.saturating_sub(4)).unwrap_or(0);
            self.render_markdown = line.is_none();
        }

        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();

        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "gif" => {
                let img = image::open(path)?.to_rgba8();
                let (width, height) = img.dimensions();
                let cache_id = self.alloc_cache_id();
                self.active = Some(PreviewPayload::Image {
                    cache_id,
                    path: path.to_path_buf(),
                    width,
                    height,
                    rgba: img.into_raw(),
                });
            }
            "mp4" | "webm" | "mkv" | "mov" => {
                let poster = extract_video_frame_ffmpeg(path);
                let cache_id = self.alloc_cache_id();
                self.active = Some(PreviewPayload::Video {
                    cache_id,
                    path: path.to_path_buf(),
                    poster,
                });
            }
            _ => {
                let content = fs::read_to_string(path)?;
                let lines = content.lines().take(5000).map(str::to_string).collect();
                let is_markdown = matches!(ext.as_str(), "md" | "markdown" | "mdx");
                self.active = Some(PreviewPayload::Text {
                    path: path.to_path_buf(),
                    lines,
                    is_markdown,
                    highlight_line: line,
                });
            }
        }
        Ok(())
    }

    fn refresh_siblings(&mut self, path: &Path) {
        self.siblings.clear();
        self.sibling_idx = 0;
        let Some(parent) = path.parent() else {
            return;
        };
        let target_is_media = is_media_ext(path);
        let Ok(rd) = fs::read_dir(parent) else {
            return;
        };
        let mut list: Vec<PathBuf> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                if !p.is_file() {
                    return false;
                }
                if target_is_media {
                    is_media_ext(p)
                } else {
                    !is_media_ext(p)
                        && p.file_name()
                            .and_then(|n| n.to_str())
                            .map(|n| !n.starts_with('.'))
                            .unwrap_or(false)
                }
            })
            .collect();
        list.sort();
        if let Some(pos) = list.iter().position(|p| p == path) {
            self.sibling_idx = pos;
            self.siblings = list;
        }
    }

    fn alloc_cache_id(&mut self) -> u64 {
        let id = self.next_cache_id;
        self.next_cache_id = self.next_cache_id.wrapping_add(1).max(SV_CACHE_ID_BASE);
        id
    }
}

fn is_media_ext(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "mp4" | "webm" | "mkv" | "mov"
    )
}

fn extract_video_frame_ffmpeg(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "-"])
        .output()
        .ok()?;
    if !output.status.success() || output.stdout.is_empty() {
        return None;
    }
    let img = image::load_from_memory(&output.stdout).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    Some((w, h, img.into_raw()))
}
