use anyhow::{bail, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone)]
pub enum PreviewCommand {
    Open(PathBuf),
    Close,
}

#[derive(Debug, Clone)]
pub enum PreviewPayload {
    Text {
        path: PathBuf,
        lines: Vec<String>,
        is_markdown: bool,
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
        }
    }

    pub fn is_open(&self) -> bool {
        self.active.is_some()
    }

    pub fn width_pct(&self) -> f32 {
        self.width_pct
    }

    pub fn word_wrap(&self) -> bool {
        self.word_wrap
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

    pub fn open_path(&mut self, path: &Path) -> Result<()> {
        if !path.exists() {
            bail!("File not found: {}", path.display());
        }
        self.scroll_line = 0;
        self.render_markdown = true;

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
                });
            }
        }
        Ok(())
    }

    fn alloc_cache_id(&mut self) -> u64 {
        let id = self.next_cache_id;
        self.next_cache_id = self.next_cache_id.wrapping_add(1).max(SV_CACHE_ID_BASE);
        id
    }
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
