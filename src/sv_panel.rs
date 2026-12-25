use crate::syntax::SyntaxLang;
use anyhow::{bail, Result};
use flate2::read::{DeflateDecoder, GzDecoder};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq)]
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
        raw_lines: Option<Vec<String>>,
        is_markdown: bool,
        lang: SyntaxLang,
        highlight_line: Option<usize>,
    },
    Image {
        cache_id: u64,
        path: PathBuf,
        width: u32,
        height: u32,
        file_size: u64,
        format_label: String,
        rgba: Vec<u8>,
    },
    Pdf {
        cache_id: u64,
        path: PathBuf,
        page_count: usize,
        current_page: usize,
        file_size: u64,
        page_raster: Option<(u32, u32, Vec<u8>)>,
        markdown_lines: Vec<String>,
    },
    Svg {
        cache_id: u64,
        path: PathBuf,
        raster: Option<(u32, u32, Vec<u8>)>,
        source_lines: Vec<String>,
    },
    Video {
        cache_id: u64,
        path: PathBuf,
        poster: Option<(u32, u32, Vec<u8>)>,
    },
}

pub const SV_CACHE_ID_BASE: u64 = 0x8000_0000_0000_0001;
const MAX_PREVIEW_LINES: usize = 5000;
const MAX_PREVIEW_TEXT_BYTES: u64 = 8 * 1024 * 1024;
const MAX_PREVIEW_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;

pub struct SidePreviewPanel {
    width_pct: f32,
    word_wrap: bool,
    render_markdown: bool,
    scroll_line: usize,
    max_scroll_line: usize,
    tail_follow: bool,
    search_open: bool,
    search_query: String,
    search_matches: Vec<usize>,
    search_active_idx: usize,
    image_zoom: f32,
    image_pan_x: f32,
    image_pan_y: f32,
    content_version: u64,
    next_cache_id: u64,
    active: Option<PreviewPayload>,
    watch_path: Option<PathBuf>,
    watch_mtime: Option<SystemTime>,
    watch_len: Option<u64>,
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
            max_scroll_line: usize::MAX,
            tail_follow: false,
            search_open: false,
            search_query: String::new(),
            search_matches: Vec::new(),
            search_active_idx: 0,
            image_zoom: 1.0,
            image_pan_x: 0.0,
            image_pan_y: 0.0,
            content_version: 1,
            next_cache_id: SV_CACHE_ID_BASE,
            active: None,
            watch_path: None,
            watch_mtime: None,
            watch_len: None,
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

    pub fn watch_path(&self) -> Option<&Path> {
        self.watch_path.as_deref()
    }

    pub fn is_tail_follow(&self) -> bool {
        self.tail_follow
    }

    pub fn toggle_tail_follow(&mut self) {
        self.tail_follow = !self.tail_follow;
        if self.tail_follow && self.max_scroll_line < usize::MAX {
            self.scroll_line = self.max_scroll_line;
        }
    }

    pub fn is_diff(&self) -> bool {
        matches!(
            &self.active,
            Some(PreviewPayload::Text {
                lang: SyntaxLang::Diff,
                ..
            })
        )
    }

    pub fn is_pdf_visual(&self) -> bool {
        matches!(
            &self.active,
            Some(PreviewPayload::Pdf {
                page_raster: Some(_),
                ..
            }) if self.render_markdown
        )
    }

    pub fn is_visual_canvas(&self) -> bool {
        match &self.active {
            Some(PreviewPayload::Image { .. }) => true,
            Some(PreviewPayload::Svg { raster: Some(_), .. }) => self.render_markdown,
            Some(PreviewPayload::Pdf { page_raster: Some(_), .. }) => self.render_markdown,
            _ => false,
        }
    }

    pub fn image_zoom(&self) -> f32 {
        self.image_zoom
    }

    pub fn image_pan(&self) -> (f32, f32) {
        (self.image_pan_x, self.image_pan_y)
    }

    pub fn zoom_image(&mut self, factor: f32) {
        self.image_zoom = (self.image_zoom * factor).clamp(0.25, 8.0);
        if (self.image_zoom - 1.0).abs() < 0.04 {
            self.image_zoom = 1.0;
            self.image_pan_x = 0.0;
            self.image_pan_y = 0.0;
        }
    }

    pub fn reset_image_view(&mut self) {
        self.image_zoom = 1.0;
        self.image_pan_x = 0.0;
        self.image_pan_y = 0.0;
    }

    pub fn pan_image(&mut self, dx: f32, dy: f32) {
        self.image_pan_x = (self.image_pan_x + dx).clamp(-4000.0, 4000.0);
        self.image_pan_y = (self.image_pan_y + dy).clamp(-4000.0, 4000.0);
    }

    pub fn is_search_open(&self) -> bool {
        self.search_open
    }

    pub fn search_query(&self) -> &str {
        &self.search_query
    }

    pub fn search_matches(&self) -> &[usize] {
        &self.search_matches
    }

    pub fn search_active_idx(&self) -> usize {
        self.search_active_idx
    }

    pub fn has_search_matches(&self) -> bool {
        !self.search_matches.is_empty()
    }

    pub fn open_search(&mut self) {
        self.search_open = true;
        self.refresh_search();
    }

    pub fn close_search(&mut self, clear_query: bool) {
        self.search_open = false;
        if clear_query {
            self.search_query.clear();
            self.search_matches.clear();
            self.search_active_idx = 0;
        }
    }

    pub fn push_search_char(&mut self, ch: char) {
        if self.search_query.len() < 96 {
            self.search_query.push(ch);
            self.refresh_search();
        }
    }

    pub fn pop_search_char(&mut self) {
        self.search_query.pop();
        self.refresh_search();
    }

    fn searchable_lines(&self) -> Option<&[String]> {
        match &self.active {
            Some(PreviewPayload::Text {
                lines,
                raw_lines,
                is_markdown,
                ..
            }) => {
                if *is_markdown && !self.render_markdown {
                    if let Some(raw) = raw_lines {
                        return Some(raw.as_slice());
                    }
                }
                Some(lines.as_slice())
            }
            Some(PreviewPayload::Pdf { markdown_lines, .. }) => Some(markdown_lines.as_slice()),
            Some(PreviewPayload::Svg { source_lines, .. }) => Some(source_lines.as_slice()),
            _ => None,
        }
    }

    pub fn refresh_search(&mut self) {
        self.search_matches.clear();
        self.search_active_idx = 0;
        let q = self.search_query.trim().to_lowercase();
        if q.is_empty() {
            return;
        }
        let Some(lines) = self.searchable_lines() else {
            return;
        };
        let mut found = Vec::new();
        for (idx, line) in lines.iter().enumerate() {
            if line.to_lowercase().contains(&q) {
                found.push(idx);
                if found.len() >= 1000 {
                    break;
                }
            }
        }
        self.search_matches = found;
        if !self.search_matches.is_empty() {
            let pos = self
                .search_matches
                .iter()
                .position(|&ln| ln >= self.scroll_line)
                .unwrap_or(0);
            self.search_active_idx = pos;
            self.tail_follow = false;
            self.scroll_line = self.search_matches[pos].saturating_sub(2);
        }
    }

    pub fn step_search(&mut self, delta: isize) -> bool {
        if self.search_matches.is_empty() {
            return false;
        }
        let len = self.search_matches.len() as isize;
        self.search_active_idx =
            ((self.search_active_idx as isize + delta).rem_euclid(len)) as usize;
        self.tail_follow = false;
        self.scroll_line = self.search_matches[self.search_active_idx].saturating_sub(2);
        true
    }

    pub fn jump_diff_hunk(&mut self, dir: isize) -> bool {
        let Some(PreviewPayload::Text {
            lines,
            lang: SyntaxLang::Diff,
            ..
        }) = &self.active
        else {
            return false;
        };
        let hunks: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter_map(|(i, l)| l.starts_with("@@ ").then_some(i))
            .collect();
        if hunks.is_empty() {
            return false;
        }
        let target = if dir >= 0 {
            hunks
                .iter()
                .copied()
                .find(|&h| h > self.scroll_line)
                .unwrap_or(hunks[0])
        } else {
            hunks
                .iter()
                .rev()
                .copied()
                .find(|&h| h < self.scroll_line)
                .unwrap_or(*hunks.last().unwrap_or(&0))
        };
        self.tail_follow = false;
        self.scroll_line = target;
        true
    }

    pub fn scroll_to_top(&mut self) {
        self.tail_follow = false;
        self.scroll_line = 0;
    }

    pub fn scroll_to_bottom(&mut self) {
        if self.max_scroll_line < usize::MAX {
            self.scroll_line = self.max_scroll_line;
        } else if let Some(lines) = self.searchable_lines() {
            self.scroll_line = lines.len().saturating_sub(1);
        }
    }

    pub fn step_pdf_page(&mut self, delta: isize) -> bool {
        let Some(PreviewPayload::Pdf {
            path,
            page_count,
            current_page,
            ..
        }) = &self.active
        else {
            return false;
        };
        if *page_count <= 1 {
            return false;
        }
        let next = (*current_page as isize + delta).clamp(1, *page_count as isize) as usize;
        if next == *current_page {
            return false;
        }
        let pdf_path = path.clone();
        let raster = render_pdf_page(&pdf_path, next);
        let new_cache_id = self.alloc_cache_id();
        if let Some(PreviewPayload::Pdf {
            cache_id,
            current_page,
            page_raster,
            ..
        }) = &mut self.active
        {
            *cache_id = new_cache_id;
            *current_page = next;
            *page_raster = raster;
            self.reset_image_view();
            self.bump_version();
            return true;
        }
        false
    }

    pub fn active_path(&self) -> Option<&Path> {
        match &self.active {
            Some(PreviewPayload::Text { path, .. })
            | Some(PreviewPayload::Image { path, .. })
            | Some(PreviewPayload::Pdf { path, .. })
            | Some(PreviewPayload::Svg { path, .. })
            | Some(PreviewPayload::Video { path, .. }) => Some(path.as_path()),
            None => None,
        }
    }

    /// Formats a POSIX shell command to open the currently previewed file in `$VISUAL`/`$EDITOR`
    /// at the currently viewed line number.
    pub fn editor_open_command(&self) -> Option<String> {
        let path = self.active_path()?;
        if !path.is_file() {
            return None;
        }
        let editor = std::env::var("VISUAL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| std::env::var("EDITOR").ok().filter(|s| !s.trim().is_empty()))
            .unwrap_or_else(|| "vi".to_string());
        let line = match &self.active {
            Some(PreviewPayload::Text { highlight_line, .. }) => {
                if self.scroll_line > 0 {
                    Some(self.scroll_line + 1)
                } else {
                    *highlight_line
                }
            }
            _ => None,
        };
        Some(format_editor_command(&editor, path, line))
    }

    pub fn content_version(&self) -> u64 {
        self.content_version
    }

    pub fn set_max_scroll_line(&mut self, max_line: usize) {
        self.max_scroll_line = max_line;
        if self.tail_follow || self.scroll_line > max_line {
            self.scroll_line = max_line;
        }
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
        self.max_scroll_line = usize::MAX;
        self.tail_follow = false;
        self.reset_image_view();
    }

    pub fn scroll_by(&mut self, delta: isize) {
        if delta < 0 {
            self.tail_follow = false;
            self.scroll_line = self.scroll_line.saturating_sub(delta.unsigned_abs());
        } else {
            self.scroll_line = self
                .scroll_line
                .saturating_add(delta as usize)
                .min(self.max_scroll_line);
        }
    }

    pub fn active(&self) -> Option<&PreviewPayload> {
        self.active.as_ref()
    }

    pub fn dismiss(&mut self) {
        self.cleanup_pipe_temp_if_any();
        self.active = None;
        self.scroll_line = 0;
        self.max_scroll_line = usize::MAX;
        self.tail_follow = false;
        self.close_search(true);
        self.reset_image_view();
        self.watch_path = None;
        self.watch_mtime = None;
        self.watch_len = None;
        self.siblings.clear();
        self.sibling_idx = 0;
        self.bump_version();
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
        self.cleanup_pipe_temp_if_any();
        self.scroll_line = 0;
        self.max_scroll_line = usize::MAX;
        self.tail_follow = false;
        self.close_search(true);
        self.reset_image_view();
        self.render_markdown = false;
        self.watch_path = None;
        self.watch_mtime = None;
        self.watch_len = None;
        self.siblings.clear();
        self.sibling_idx = 0;
        let path = PathBuf::from(title);
        let lines: Vec<String> = content
            .lines()
            .take(MAX_PREVIEW_LINES)
            .map(str::to_string)
            .collect();
        let lang = SyntaxLang::from_path_and_lines(&path, &lines);
        self.active = Some(PreviewPayload::Text {
            path,
            lines,
            raw_lines: None,
            is_markdown: false,
            lang,
            highlight_line: None,
        });
        self.bump_version();
    }

    pub fn apply_loaded_payload(
        &mut self,
        path: &Path,
        payload: PreviewPayload,
        line: Option<usize>,
        watch: bool,
        refresh_siblings: bool,
    ) {
        self.cleanup_pipe_temp_if_any();
        self.scroll_line = line.map(|n| n.saturating_sub(4)).unwrap_or(0);
        self.max_scroll_line = usize::MAX;
        self.tail_follow = false;
        self.close_search(true);
        self.reset_image_view();
        self.render_markdown = line.is_none();
        self.active = Some(payload);
        self.bump_version();
        if refresh_siblings {
            self.refresh_siblings(path);
        }
        if watch {
            self.watch_path = Some(path.to_path_buf());
            let meta = fs::metadata(path).ok();
            self.watch_mtime = meta.as_ref().and_then(|m| m.modified().ok());
            self.watch_len = meta.as_ref().map(|m| m.len());
        } else {
            self.watch_path = None;
            self.watch_mtime = None;
            self.watch_len = None;
        }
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
        let cache_id = self.alloc_cache_id();
        if let Ok(payload) = load_preview_payload(&target, None, cache_id) {
            self.sibling_idx = next;
            self.apply_loaded_payload(&target, payload, None, watch, false);
            true
        } else {
            false
        }
    }

    pub fn poll_watch_reload(&mut self) -> bool {
        let Some(path) = self.watch_path.clone() else {
            return false;
        };
        let Ok(meta) = fs::metadata(&path) else {
            return false;
        };
        let mtime = meta.modified().ok();
        let len = Some(meta.len());
        if self.watch_mtime == mtime && self.watch_len == len {
            return false;
        }
        let preserved_scroll = self.scroll_line;
        let preserved_md = self.render_markdown;
        let preserved_follow = self.tail_follow;
        let preserved_hl = match &self.active {
            Some(PreviewPayload::Text { highlight_line, .. }) => *highlight_line,
            _ => None,
        };
        let cache_id = self.alloc_cache_id();
        if let Ok(payload) = load_preview_payload(&path, preserved_hl, cache_id) {
            self.active = Some(payload);
            self.watch_mtime = mtime;
            self.watch_len = len;
            self.scroll_line = preserved_scroll;
            self.max_scroll_line = usize::MAX;
            self.render_markdown = preserved_md;
            self.tail_follow = preserved_follow;
            if !self.search_query.is_empty() {
                self.refresh_search();
                if self.tail_follow {
                    self.scroll_to_bottom();
                }
            }
            self.bump_version();
            true
        } else {
            false
        }
    }

    pub fn alloc_cache_id(&mut self) -> u64 {
        let id = self.next_cache_id;
        self.next_cache_id = self.next_cache_id.wrapping_add(1).max(SV_CACHE_ID_BASE);
        id
    }

    fn bump_version(&mut self) {
        self.content_version = self.content_version.wrapping_add(1).max(1);
    }

    fn cleanup_pipe_temp_if_any(&self) {
        let Some(PreviewPayload::Text { path, .. }) = &self.active else {
            return;
        };
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if name.starts_with("svela-pipe-") && name.ends_with(".txt") {
                let tmp = std::env::temp_dir();
                if path.starts_with(&tmp) || path.starts_with("/tmp") {
                    let _ = fs::remove_file(path);
                }
            }
        }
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
}

pub fn load_preview_payload(
    path: &Path,
    line: Option<usize>,
    cache_id: u64,
) -> Result<PreviewPayload> {
    if !path.exists() {
        bail!("File not found: {}", path.display());
    }

    // Directory preview: tree + file stats + embedded README if present
    if path.is_dir() {
        let md = directory_to_markdown(path);
        let lines = md
            .lines()
            .take(MAX_PREVIEW_LINES)
            .map(str::to_string)
            .collect();
        return Ok(PreviewPayload::Text {
            path: path.to_path_buf(),
            lines,
            raw_lines: None,
            is_markdown: true,
            lang: SyntaxLang::Plain,
            highlight_line: None,
        });
    }

    let file_name_lower = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    // Compound archive extensions first
    if is_archive_name(&file_name_lower, &ext) {
        let md = inspect_archive_to_markdown(path, &file_name_lower, &ext);
        let lines = md
            .lines()
            .take(MAX_PREVIEW_LINES)
            .map(str::to_string)
            .collect();
        return Ok(PreviewPayload::Text {
            path: path.to_path_buf(),
            lines,
            raw_lines: None,
            is_markdown: true,
            lang: SyntaxLang::Plain,
            highlight_line: None,
        });
    }

    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "jfif" | "jpe" | "webp" | "gif" | "bmp" | "ico" | "tif"
        | "tiff" | "avif" | "heic" | "heif" => match decode_image_with_fallbacks(path) {
            Ok((width, height, format_label, rgba)) => {
                let file_size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
                Ok(PreviewPayload::Image {
                    cache_id,
                    path: path.to_path_buf(),
                    width,
                    height,
                    file_size,
                    format_label,
                    rgba,
                })
            }
            Err(reason) => Ok(incompatible_image_payload(path, &reason)),
        },
        "svg" => {
            let source_lines = read_text_lines_bounded(path).unwrap_or_default();
            let raster = rasterize_svg(path);
            Ok(PreviewPayload::Svg {
                cache_id,
                path: path.to_path_buf(),
                raster,
                source_lines,
            })
        }
        "mp4" | "webm" | "mkv" | "mov" => {
            let poster = extract_video_frame_ffmpeg(path);
            Ok(PreviewPayload::Video {
                cache_id,
                path: path.to_path_buf(),
                poster,
            })
        }
        "pdf" => {
            let file_size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            let (md, page_count) = pdf_to_markdown_and_pages(path);
            let markdown_lines = md
                .lines()
                .take(MAX_PREVIEW_LINES)
                .map(str::to_string)
                .collect();
            let page_raster = render_pdf_page(path, 1);
            Ok(PreviewPayload::Pdf {
                cache_id,
                path: path.to_path_buf(),
                page_count: page_count.max(1),
                current_page: 1,
                file_size,
                page_raster,
                markdown_lines,
            })
        }
        "csv" | "tsv" => {
            let delim = if ext == "tsv" { '\t' } else { ',' };
            let (raw, _) = read_utf8_lossy_bounded(path)?;
            let raw_lines: Vec<String> = raw
                .lines()
                .take(MAX_PREVIEW_LINES)
                .map(str::to_string)
                .collect();
            let file_size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            let display_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("table");
            let md = csv_to_markdown(display_name, file_size, &raw, delim);
            let lines = md
                .lines()
                .take(MAX_PREVIEW_LINES)
                .map(str::to_string)
                .collect();
            Ok(PreviewPayload::Text {
                path: path.to_path_buf(),
                lines,
                raw_lines: Some(raw_lines),
                is_markdown: true,
                lang: SyntaxLang::Plain,
                highlight_line: line,
            })
        }
        "docx" | "odt" | "doc" | "rtf" | "epub" => {
            let md = document_to_markdown(path, &ext);
            let lines = md
                .lines()
                .take(MAX_PREVIEW_LINES)
                .map(str::to_string)
                .collect();
            Ok(PreviewPayload::Text {
                path: path.to_path_buf(),
                lines,
                raw_lines: None,
                is_markdown: true,
                lang: SyntaxLang::Plain,
                highlight_line: None,
            })
        }
        "json" => {
            let (raw, truncated) = read_utf8_lossy_bounded(path)?;
            let formatted = if line.is_none() && !truncated {
                pretty_format_json(&raw)
            } else {
                raw
            };
            let mut lines: Vec<String> = formatted
                .lines()
                .take(MAX_PREVIEW_LINES)
                .map(str::to_string)
                .collect();
            if truncated {
                lines.push(format!(
                    "... [truncated preview at {}]",
                    format_size_human(MAX_PREVIEW_TEXT_BYTES)
                ));
            }
            Ok(PreviewPayload::Text {
                path: path.to_path_buf(),
                lines,
                raw_lines: None,
                is_markdown: false,
                lang: SyntaxLang::Json,
                highlight_line: line,
            })
        }
        _ => {
            let lines = read_text_lines_bounded(path)?;
            let is_markdown = matches!(ext.as_str(), "md" | "markdown" | "mdx");
            let lang = SyntaxLang::from_path_and_lines(path, &lines);
            Ok(PreviewPayload::Text {
                path: path.to_path_buf(),
                lines,
                raw_lines: None,
                is_markdown,
                lang,
                highlight_line: line,
            })
        }
    }
}

fn read_bytes_bounded(path: &Path, limit: u64) -> Result<(Vec<u8>, bool)> {
    let file = File::open(path)?;
    let mut buf = Vec::new();
    let mut reader = file.take(limit + 1);
    reader.read_to_end(&mut buf)?;
    let truncated = (buf.len() as u64) > limit;
    if truncated {
        buf.truncate(limit as usize);
    }
    Ok((buf, truncated))
}

fn read_utf8_lossy_bounded(path: &Path) -> Result<(String, bool)> {
    let (bytes, truncated) = read_bytes_bounded(path, MAX_PREVIEW_TEXT_BYTES)?;
    Ok((String::from_utf8_lossy(&bytes).into_owned(), truncated))
}

fn read_text_lines_bounded(path: &Path) -> Result<Vec<String>> {
    let (bytes, truncated) = read_bytes_bounded(path, MAX_PREVIEW_TEXT_BYTES)?;
    let sample_len = bytes.len().min(8192);
    if bytes[..sample_len].contains(&0) {
        let file_size = fs::metadata(path).map(|m| m.len()).unwrap_or(bytes.len() as u64);
        let mut out = vec![
            format!("Binary file ({}) — hex preview of first {} bytes:", format_size_human(file_size), bytes.len().min(2048)),
            String::new(),
        ];
        for (offset, chunk) in bytes.iter().take(2048).collect::<Vec<_>>().chunks(16).enumerate() {
            let mut hex = String::with_capacity(48);
            let mut ascii = String::with_capacity(16);
            for (i, &&b) in chunk.iter().enumerate() {
                if i == 8 {
                    hex.push(' ');
                }
                hex.push_str(&format!("{b:02x} "));
                ascii.push(if b.is_ascii_graphic() || b == b' ' { b as char } else { '.' });
            }
            out.push(format!("{:08x}  {:<49} |{}|", offset * 16, hex, ascii));
        }
        return Ok(out);
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<String> = text
        .lines()
        .take(MAX_PREVIEW_LINES)
        .map(str::to_string)
        .collect();
    if truncated || text.lines().nth(MAX_PREVIEW_LINES).is_some() {
        lines.push(format!(
            "... [preview capped at {} lines / {}]",
            MAX_PREVIEW_LINES,
            format_size_human(MAX_PREVIEW_TEXT_BYTES)
        ));
    }
    Ok(lines)
}

pub fn error_payload(path: &Path, message: &str) -> PreviewPayload {
    let display_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("preview");
    let md = format!(
        "# Unable to preview: {display_name}\n\n> {}\n\n{}\n",
        path.display(),
        message
    );
    PreviewPayload::Text {
        path: path.to_path_buf(),
        lines: md.lines().map(str::to_string).collect(),
        raw_lines: None,
        is_markdown: true,
        lang: SyntaxLang::Plain,
        highlight_line: None,
    }
}

pub fn format_editor_command(editor: &str, path: &Path, line: Option<usize>) -> String {
    let escaped = path.to_string_lossy().replace('\'', "'\\''");
    let bin = editor.split_whitespace().next().unwrap_or(editor);
    let base = Path::new(bin)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(bin)
        .to_ascii_lowercase();
    let supports_plus_line = matches!(
        base.as_str(),
        "vi" | "vim" | "nvim" | "nano" | "micro" | "emacs" | "emacsclient" | "hx" | "helix" | "kak" | "less"
    );
    if let Some(ln) = line.filter(|&n| n > 1 && supports_plus_line) {
        format!("{editor} +{ln} '{escaped}'\r")
    } else {
        format!("{editor} '{escaped}'\r")
    }
}

fn image_format_label(fmt: Option<ImageFormat>, path: &Path) -> String {
    match fmt {
        Some(ImageFormat::Png) => "PNG".to_string(),
        Some(ImageFormat::Jpeg) => "JPEG".to_string(),
        Some(ImageFormat::WebP) => "WebP".to_string(),
        Some(ImageFormat::Gif) => "GIF".to_string(),
        Some(ImageFormat::Bmp) => "BMP".to_string(),
        Some(ImageFormat::Ico) => "ICO".to_string(),
        Some(ImageFormat::Tiff) => "TIFF".to_string(),
        Some(ImageFormat::Avif) => "AVIF".to_string(),
        _ => path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_uppercase())
            .unwrap_or_else(|| "IMAGE".to_string()),
    }
}

fn decode_image_with_fallbacks(
    path: &Path,
) -> std::result::Result<(u32, u32, String, Vec<u8>), String> {
    // 1. Native decoding using magic-byte format detection (handles e.g. WebP/PNG renamed to .jpg)
    let native_err = match ImageReader::open(path).and_then(|r| r.with_guessed_format()) {
        Ok(reader) => {
            let fmt_label = image_format_label(reader.format(), path);
            match reader.into_decoder() {
                Ok(mut decoder) => {
                    let orientation = decoder.orientation().ok();
                    match DynamicImage::from_decoder(decoder) {
                        Ok(mut dyn_img) => {
                            if let Some(orient) = orientation {
                                dyn_img.apply_orientation(orient);
                            }
                            let rgba = dyn_img.to_rgba8();
                            let (w, h) = rgba.dimensions();
                            if w > 0 && h > 0 {
                                return Ok((w, h, fmt_label, rgba.into_raw()));
                            }
                            "Decoded image has zero dimensions".to_string()
                        }
                        Err(err) => err.to_string(),
                    }
                }
                Err(err) => err.to_string(),
            }
        }
        Err(err) => err.to_string(),
    };

    // 2. CLI fallbacks for CMYK/YCCK/non-standard JPEGs, AVIF/HEIC/TIFF/BMP, or slightly damaged files
    if let Some((w, h, rgba)) = decode_image_cli_fallback(path) {
        return Ok((w, h, image_format_label(None, path), rgba));
    }

    Err(native_err)
}

fn decode_image_cli_fallback(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let mut first_frame_arg = path.as_os_str().to_os_string();
    first_frame_arg.push("[0]");

    for bin in ["magick", "convert"] {
        if let Ok(output) = Command::new(bin)
            .arg(&first_frame_arg)
            .arg("png:-")
            .output()
        {
            if output.status.success() && !output.stdout.is_empty() {
                if let Ok(img) = image::load_from_memory(&output.stdout) {
                    let rgba = img.to_rgba8();
                    let (w, h) = rgba.dimensions();
                    if w > 0 && h > 0 {
                        return Some((w, h, rgba.into_raw()));
                    }
                }
            }
        }
    }

    if let Ok(output) = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "-"])
        .output()
    {
        if output.status.success() && !output.stdout.is_empty() {
            if let Ok(img) = image::load_from_memory(&output.stdout) {
                let rgba = img.to_rgba8();
                let (w, h) = rgba.dimensions();
                if w > 0 && h > 0 {
                    return Some((w, h, rgba.into_raw()));
                }
            }
        }
    }

    None
}

fn describe_magic_header(bytes: &[u8]) -> &'static str {
    if bytes.is_empty() {
        return "empty file (0 bytes)";
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return "JPEG header (FF D8 FF)";
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return "PNG header";
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "WebP header";
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return "GIF header";
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        return "ISO BMFF / AVIF / HEIC container";
    }
    if bytes.starts_with(b"<!DOCTYPE")
        || bytes.starts_with(b"<html")
        || bytes.starts_with(b"<HTML")
        || bytes.starts_with(b"<?xml")
    {
        return "HTML/XML text (not a binary image)";
    }
    if bytes.starts_with(b"%PDF-") {
        return "PDF document";
    }
    "unrecognized binary/text signature"
}

fn incompatible_image_payload(path: &Path, native_err: &str) -> PreviewPayload {
    let display_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("image");
    let file_size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let header_bytes = read_bytes_bounded(path, 16)
        .map(|(b, _)| b)
        .unwrap_or_default();
    let magic_desc = describe_magic_header(&header_bytes);
    let hex_preview: String = if header_bytes.is_empty() {
        "(empty)".to_string()
    } else {
        header_bytes
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ")
    };

    let md = format!(
        "# Incompatible or Corrupted Image\n\n\
         > `{display_name}` · {} · Detected: {magic_desc}\n\n\
         ---\n\n\
         Svela could not render this image using magic-byte detection or external fallbacks (`magick`, `convert`, `ffmpeg`).\n\n\
         - **Decoder error**: `{native_err}`\n\
         - **Magic bytes**: `{hex_preview}`\n\n\
         The file may be **corrupted**, **truncated**, or saved in an unsupported format.\n",
        format_size_human(file_size),
    );
    PreviewPayload::Text {
        path: path.to_path_buf(),
        lines: md.lines().map(str::to_string).collect(),
        raw_lines: None,
        is_markdown: true,
        lang: SyntaxLang::Plain,
        highlight_line: None,
    }
}

pub fn parse_delimited_row(line: &str, delim: char) -> Vec<String> {
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    current.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                current.push(ch);
            }
        } else if ch == '"' && current.is_empty() {
            in_quotes = true;
        } else if ch == delim {
            cells.push(current.trim().to_string());
            current.clear();
        } else {
            current.push(ch);
        }
    }
    cells.push(current.trim().to_string());
    cells
}

pub fn csv_to_markdown(display_name: &str, file_size: u64, raw: &str, delim: char) -> String {
    let mut rows: Vec<Vec<String>> = raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .take(501)
        .map(|l| parse_delimited_row(l, delim))
        .collect();
    if rows.is_empty() {
        return format!(
            "# {display_name}\n\n> Empty table ({})\n",
            format_size_human(file_size)
        );
    }
    let col_count = rows
        .iter()
        .map(Vec::len)
        .max()
        .unwrap_or(1)
        .clamp(1, 24);
    for row in &mut rows {
        row.truncate(col_count);
        while row.len() < col_count {
            row.push(String::new());
        }
        for cell in row.iter_mut() {
            if cell.contains('|') {
                *cell = cell.replace('|', "\\|");
            }
        }
    }
    let total_non_empty = raw.lines().filter(|l| !l.trim().is_empty()).count();
    let data_rows = total_non_empty.saturating_sub(1);
    let kind = if delim == '\t' { "TSV" } else { "CSV" };
    let mut md = format!(
        "# {display_name}\n\n> {kind} table · {data_rows} rows × {col_count} columns · {}\n\n",
        format_size_human(file_size)
    );
    md.push_str("| ");
    md.push_str(&rows[0].join(" | "));
    md.push_str(" |\n| ");
    md.push_str(&vec!["---"; col_count].join(" | "));
    md.push_str(" |\n");
    for row in rows.iter().skip(1) {
        md.push_str("| ");
        md.push_str(&row.join(" | "));
        md.push_str(" |\n");
    }
    if total_non_empty > 501 {
        md.push_str(&format!("\n> Showing first 500 of {data_rows} rows.\n"));
    }
    md
}

pub fn directory_to_markdown(dir: &Path) -> String {
    let display_name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| dir.display().to_string());

    let mut dirs_count = 0usize;
    let mut files_count = 0usize;
    let mut total_bytes = 0u64;
    let mut tree_lines: Vec<String> = Vec::new();
    let mut readme_path: Option<PathBuf> = None;

    if let Ok(rd) = fs::read_dir(dir) {
        let mut items: Vec<(bool, String, PathBuf, u64)> = rd
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let p = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    return None;
                }
                let meta = e.metadata().ok();
                let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or_else(|| p.is_dir());
                let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                Some((is_dir, name, p, size))
            })
            .collect();

        items.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
        });

        for (is_dir, name, p, size) in &items {
            if *is_dir {
                dirs_count += 1;
            } else {
                files_count += 1;
                total_bytes = total_bytes.saturating_add(*size);
                if readme_path.is_none()
                    && matches!(
                        name.to_ascii_lowercase().as_str(),
                        "readme.md" | "readme.markdown" | "readme.txt" | "readme"
                    )
                {
                    readme_path = Some(p.clone());
                }
            }
        }

        for (is_dir, name, p, size) in items.iter().take(120) {
            if *is_dir {
                tree_lines.push(format!("dir   {name}/"));
                if tree_lines.len() < 120 {
                    if let Ok(sub_rd) = fs::read_dir(p) {
                        let mut sub: Vec<(bool, String, u64)> = sub_rd
                            .filter_map(|e| e.ok())
                            .filter_map(|e| {
                                let sn = e.file_name().to_string_lossy().into_owned();
                                if sn.starts_with('.') {
                                    return None;
                                }
                                let sm = e.metadata().ok();
                                let sd = sm.as_ref().map(|m| m.is_dir()).unwrap_or(false);
                                let ss = sm.as_ref().map(|m| m.len()).unwrap_or(0);
                                Some((sd, sn, ss))
                            })
                            .collect();
                        sub.sort_by(|a, b| {
                            b.0.cmp(&a.0)
                                .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
                        });
                        for (sd, sn, ss) in sub.iter().take(12) {
                            if tree_lines.len() >= 120 {
                                break;
                            }
                            if *sd {
                                tree_lines.push(format!("  ├─  {sn}/"));
                            } else {
                                tree_lines.push(format!(
                                    "  ├─  {:>9}  {sn}",
                                    format_size_human(*ss)
                                ));
                            }
                        }
                        if sub.len() > 12 && tree_lines.len() < 120 {
                            tree_lines.push(format!("  └─  ... ({} more)", sub.len() - 12));
                        }
                    }
                }
            } else {
                tree_lines.push(format!("file  {:>9}  {name}", format_size_human(*size)));
            }
        }
    }

    let mut md = format!(
        "# Directory: {display_name}/\n\n> {dirs_count} folders · {files_count} files · {} (top-level)\n\n```text\n",
        format_size_human(total_bytes)
    );
    if tree_lines.is_empty() {
        md.push_str("(empty directory)\n");
    } else {
        for line in &tree_lines {
            md.push_str(line);
            md.push('\n');
        }
    }
    md.push_str("```\n");

    if let Some(rm) = readme_path {
        if let Ok((content, _)) = read_utf8_lossy_bounded(&rm) {
            let trimmed = content.trim();
            if !trimmed.is_empty() {
                md.push_str("\n---\n\n");
                for line in trimmed.lines().take(400) {
                    md.push_str(line);
                    md.push('\n');
                }
            }
        }
    }
    md
}

fn is_media_ext(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    matches!(
        ext.as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "jfif"
            | "jpe"
            | "webp"
            | "gif"
            | "bmp"
            | "ico"
            | "tif"
            | "tiff"
            | "avif"
            | "heic"
            | "heif"
            | "svg"
            | "mp4"
            | "webm"
            | "mkv"
            | "mov"
    )
}

fn is_archive_name(file_name_lower: &str, ext: &str) -> bool {
    file_name_lower.ends_with(".tar.gz")
        || file_name_lower.ends_with(".tar.xz")
        || file_name_lower.ends_with(".tar.bz2")
        || file_name_lower.ends_with(".tar.zst")
        || matches!(
            ext,
            "zip" | "tar" | "tgz" | "txz" | "tbz2" | "tzst" | "7z" | "rar" | "deb" | "rpm" | "jar" | "whl"
        )
}

pub(crate) fn format_size_human(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

/// Pure-Rust JSON pretty-printer (preserves strings/escapes; keeps empty {} and [] compact).
pub fn pretty_format_json(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.starts_with('{') && !trimmed.starts_with('[') {
        return raw.to_string();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let mut out = String::with_capacity(trimmed.len() + trimmed.len() / 3);
    let mut indent: usize = 0;
    let mut in_string = false;
    let mut escaped = false;
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        match ch {
            '"' => {
                in_string = true;
                out.push('"');
            }
            '{' | '[' => {
                let closing = if ch == '{' { '}' } else { ']' };
                let mut j = i + 1;
                while j < chars.len() && chars[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < chars.len() && chars[j] == closing {
                    out.push(ch);
                    out.push(closing);
                    i = j + 1;
                    continue;
                }
                out.push(ch);
                indent += 1;
                out.push('\n');
                for _ in 0..(indent * 2) {
                    out.push(' ');
                }
            }
            '}' | ']' => {
                indent = indent.saturating_sub(1);
                out.push('\n');
                for _ in 0..(indent * 2) {
                    out.push(' ');
                }
                out.push(ch);
            }
            ',' => {
                out.push(',');
                out.push('\n');
                for _ in 0..(indent * 2) {
                    out.push(' ');
                }
            }
            ':' => {
                out.push_str(": ");
            }
            c if c.is_ascii_whitespace() => {}
            other => out.push(other),
        }
        i += 1;
    }
    out
}

fn rasterize_svg(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let attempts: [(&str, &[&str], bool); 4] = [
        ("rsvg-convert", &["-w", "960", "-f", "png"], true),
        ("magick", &["-background", "none", "-density", "144"], false),
        ("convert", &["-background", "none", "-density", "144"], false),
        ("inkscape", &["--export-type=png", "--export-filename=-", "-w", "960"], true),
    ];

    for (bin, args, path_last) in attempts {
        let mut cmd = Command::new(bin);
        cmd.args(args);
        cmd.arg(path);
        if !path_last {
            cmd.arg("png:-");
        }
        if let Ok(output) = cmd.output() {
            if output.status.success() && !output.stdout.is_empty() {
                if let Ok(img) = image::load_from_memory(&output.stdout) {
                    let rgba = img.to_rgba8();
                    let (w, h) = rgba.dimensions();
                    return Some((w, h, rgba.into_raw()));
                }
            }
        }
    }
    None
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

// ---------------------------------------------------------------------------
// Pure-Rust ZIP / TAR Archive Inspector & Member Extractor (0 extra crates)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ZipEntry {
    name: String,
    compression_method: u16,
    compressed_size: u32,
    uncompressed_size: u32,
    local_header_offset: u32,
}

fn read_u16_le(data: &[u8], off: usize) -> Option<u16> {
    let s = data.get(off..off + 2)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32_le(data: &[u8], off: usize) -> Option<u32> {
    let s = data.get(off..off + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn parse_zip_central_directory(data: &[u8]) -> Option<Vec<ZipEntry>> {
    if data.len() < 22 {
        return None;
    }
    let search_start = data.len().saturating_sub(65_557);
    let mut eocd_pos = None;
    for pos in (search_start..=data.len() - 22).rev() {
        if data.get(pos..pos + 4) == Some(&[0x50, 0x4b, 0x05, 0x06]) {
            let comment_len = read_u16_le(data, pos + 20).unwrap_or(u16::MAX) as usize;
            if pos + 22 + comment_len == data.len() {
                eocd_pos = Some(pos);
                break;
            }
        }
    }
    let eocd = eocd_pos?;
    let total_entries = read_u16_le(data, eocd + 10)? as usize;
    let cd_offset = read_u32_le(data, eocd + 16)? as usize;

    let mut entries = Vec::with_capacity(total_entries.min(2000));
    let mut pos = cd_offset;
    for _ in 0..total_entries.min(4000) {
        if data.get(pos..pos + 4) != Some(&[0x50, 0x4b, 0x01, 0x02]) {
            break;
        }
        let compression_method = read_u16_le(data, pos + 10)?;
        let compressed_size = read_u32_le(data, pos + 20)?;
        let uncompressed_size = read_u32_le(data, pos + 24)?;
        let name_len = read_u16_le(data, pos + 28)? as usize;
        let extra_len = read_u16_le(data, pos + 30)? as usize;
        let comment_len = read_u16_le(data, pos + 32)? as usize;
        let local_header_offset = read_u32_le(data, pos + 42)?;
        let name_bytes = data.get(pos + 46..pos + 46 + name_len)?;
        let name = String::from_utf8_lossy(name_bytes).into_owned();
        entries.push(ZipEntry {
            name,
            compression_method,
            compressed_size,
            uncompressed_size,
            local_header_offset,
        });
        pos = pos.saturating_add(46 + name_len + extra_len + comment_len);
    }
    Some(entries)
}

fn extract_zip_member(data: &[u8], entry: &ZipEntry) -> Option<Vec<u8>> {
    let off = entry.local_header_offset as usize;
    if data.get(off..off + 4) != Some(&[0x50, 0x4b, 0x03, 0x04]) {
        return None;
    }
    let name_len = read_u16_le(data, off + 26)? as usize;
    let extra_len = read_u16_le(data, off + 28)? as usize;
    let data_start = off.checked_add(30 + name_len + extra_len)?;
    let comp_len = entry.compressed_size as usize;
    let payload = data.get(data_start..data_start.checked_add(comp_len)?)?;

    match entry.compression_method {
        0 => Some(payload.to_vec()),
        8 => {
            let mut dec = DeflateDecoder::new(payload).take(16 * 1024 * 1024);
            let mut out = Vec::new();
            dec.read_to_end(&mut out).ok()?;
            Some(out)
        }
        _ => None,
    }
}

fn read_tar_stream_entries<R: Read>(mut reader: R) -> Vec<(String, u64, bool)> {
    let mut entries = Vec::new();
    let mut header = [0u8; 512];
    let mut pending_long_name: Option<String> = None;
    while entries.len() < 2000 {
        if reader.read_exact(&mut header).is_err() {
            break;
        }
        if header.iter().all(|&b| b == 0) {
            break;
        }
        let name_raw = header[0..100]
            .split(|&b| b == 0)
            .next()
            .unwrap_or(&[]);
        let prefix_raw = header[345..500]
            .split(|&b| b == 0)
            .next()
            .unwrap_or(&[]);
        let name_part = String::from_utf8_lossy(name_raw);
        let prefix_part = String::from_utf8_lossy(prefix_raw);
        let default_name = if prefix_part.is_empty() {
            name_part.into_owned()
        } else {
            format!("{prefix_part}/{name_part}")
        };
        let size_str = String::from_utf8_lossy(&header[124..136]);
        let size = u64::from_str_radix(
            size_str.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace()),
            8,
        )
        .unwrap_or(0);
        let typeflag = header[156];
        let padded = size.checked_next_multiple_of(512).unwrap_or(0);

        // GNU LongName extension ('L'): payload holds the full path for the next entry
        if typeflag == b'L' && padded > 0 && padded <= 65_536 {
            let mut raw = vec![0u8; padded as usize];
            if reader.read_exact(&mut raw).is_err() {
                return entries;
            }
            let slice = &raw[..(size as usize).min(raw.len())];
            let trimmed = slice.split(|&b| b == 0).next().unwrap_or(slice);
            pending_long_name = Some(String::from_utf8_lossy(trimmed).into_owned());
            continue;
        }

        let full_name = pending_long_name.take().unwrap_or(default_name);
        let is_dir = typeflag == b'5' || full_name.ends_with('/');
        if !full_name.is_empty()
            && !matches!(typeflag, b'x' | b'g' | b'L' | b'K')
        {
            entries.push((full_name, size, is_dir));
        }
        if padded > 0 {
            let mut remaining = padded;
            let mut sink = [0u8; 4096];
            while remaining > 0 {
                let step = remaining.min(sink.len() as u64) as usize;
                if reader.read_exact(&mut sink[..step]).is_err() {
                    return entries;
                }
                remaining -= step as u64;
            }
        }
    }
    entries
}

fn inspect_archive_to_markdown(path: &Path, file_name_lower: &str, ext: &str) -> String {
    let display_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("archive");
    let archive_size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);

    // 1. Pure-Rust ZIP inspection (capped to avoid excessive RAM allocation)
    if matches!(ext, "zip" | "jar" | "whl") && archive_size <= MAX_PREVIEW_ARCHIVE_BYTES {
        if let Ok(bytes) = fs::read(path) {
            if let Some(entries) = parse_zip_central_directory(&bytes) {
                let total_uncomp: u64 = entries.iter().map(|e| e.uncompressed_size as u64).sum();
                let mut md = format!(
                    "# Archive: {display_name}\n\n> {} entries · Compressed {} · Uncompressed {}\n\n```text\n",
                    entries.len(),
                    format_size_human(archive_size),
                    format_size_human(total_uncomp)
                );
                for entry in entries.iter().take(600) {
                    let kind = if entry.name.ends_with('/') { "dir " } else { "file" };
                    md.push_str(&format!(
                        "{kind}  {:>9}  {}\n",
                        format_size_human(entry.uncompressed_size as u64),
                        entry.name
                    ));
                }
                if entries.len() > 600 {
                    md.push_str(&format!("... and {} more entries\n", entries.len() - 600));
                }
                md.push_str("```\n");
                return md;
            }
        }
    }

    // 2. Pure-Rust TAR / TAR.GZ inspection
    if ext == "tar" || file_name_lower.ends_with(".tar.gz") || ext == "tgz" {
        if let Ok(file) = File::open(path) {
            let entries = if ext == "tar" {
                read_tar_stream_entries(file)
            } else {
                read_tar_stream_entries(GzDecoder::new(file))
            };
            if !entries.is_empty() {
                let total_size: u64 = entries.iter().map(|(_, s, _)| *s).sum();
                let mut md = format!(
                    "# Archive: {display_name}\n\n> {} entries · Archive {} · Unpacked {}\n\n```text\n",
                    entries.len(),
                    format_size_human(archive_size),
                    format_size_human(total_size)
                );
                for (name, size, is_dir) in entries.iter().take(600) {
                    let kind = if *is_dir { "dir " } else { "file" };
                    md.push_str(&format!("{kind}  {:>9}  {name}\n", format_size_human(*size)));
                }
                if entries.len() > 600 {
                    md.push_str(&format!("... and {} more entries\n", entries.len() - 600));
                }
                md.push_str("```\n");
                return md;
            }
        }
    }

    // 3. System CLI fallback for tar.xz / tar.bz2 / tar.zst / 7z / rar / deb / rpm
    let listing = if file_name_lower.ends_with(".tar.xz")
        || file_name_lower.ends_with(".tar.bz2")
        || file_name_lower.ends_with(".tar.zst")
        || matches!(ext, "txz" | "tbz2" | "tzst")
    {
        run_cmd_stdout("tar", &["-tvf"], path)
    } else if ext == "7z" {
        run_cmd_stdout("7z", &["l"], path).or_else(|| run_cmd_stdout("7za", &["l"], path))
    } else if ext == "rar" {
        run_cmd_stdout("unrar", &["l"], path).or_else(|| run_cmd_stdout("7z", &["l"], path))
    } else if ext == "deb" {
        run_cmd_stdout("dpkg-deb", &["-c"], path).or_else(|| run_cmd_stdout("ar", &["tv"], path))
    } else if ext == "rpm" {
        run_cmd_stdout("rpm", &["-qlpv"], path)
    } else {
        None
    };

    if let Some(output) = listing {
        let lines: Vec<&str> = output.lines().take(600).collect();
        format!(
            "# Archive: {display_name}\n\n> Archive size: {} · {} lines shown\n\n```text\n{}\n```\n",
            format_size_human(archive_size),
            lines.len(),
            lines.join("\n")
        )
    } else {
        format!(
            "# Archive: {display_name}\n\n> Archive size: {}\n\nUnable to list archive contents. Ensure `tar`, `7z`, `dpkg-deb`, or `rpm` is installed.\n",
            format_size_human(archive_size)
        )
    }
}

// ---------------------------------------------------------------------------
// Document (DOCX / ODT / EPUB / DOC / RTF) -> Markdown
// ---------------------------------------------------------------------------

fn document_to_markdown(path: &Path, ext: &str) -> String {
    let display_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("document");
    let file_len = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let size_str = format_size_human(file_len);

    if matches!(ext, "docx" | "odt" | "epub") && file_len <= MAX_PREVIEW_ARCHIVE_BYTES {
        if let Ok(bytes) = fs::read(path) {
            if let Some(entries) = parse_zip_central_directory(&bytes) {
                match ext {
                    "docx" => {
                        if let Some(doc_entry) = entries.iter().find(|e| e.name == "word/document.xml") {
                            if let Some(xml_bytes) = extract_zip_member(&bytes, doc_entry) {
                                let xml = String::from_utf8_lossy(&xml_bytes);
                                let body = docx_xml_to_markdown(&xml);
                                return format!(
                                    "# {display_name}\n\n> DOCX document · {size_str}\n\n---\n\n{body}\n"
                                );
                            }
                        }
                    }
                    "odt" => {
                        if let Some(content_entry) = entries.iter().find(|e| e.name == "content.xml") {
                            if let Some(xml_bytes) = extract_zip_member(&bytes, content_entry) {
                                let xml = String::from_utf8_lossy(&xml_bytes);
                                let body = odt_xml_to_markdown(&xml);
                                return format!(
                                    "# {display_name}\n\n> ODT document · {size_str}\n\n---\n\n{body}\n"
                                );
                            }
                        }
                    }
                    "epub" => {
                        let mut html_entries: Vec<&ZipEntry> = entries
                            .iter()
                            .filter(|e| {
                                let lower = e.name.to_lowercase();
                                (lower.ends_with(".xhtml") || lower.ends_with(".html") || lower.ends_with(".htm"))
                                    && !lower.contains("nav.")
                                    && !lower.contains("toc.")
                            })
                            .collect();
                        html_entries.sort_by(|a, b| a.name.cmp(&b.name));
                        let mut combined = String::new();
                        for ent in html_entries.into_iter().take(25) {
                            if let Some(raw) = extract_zip_member(&bytes, ent) {
                                let text = html_to_markdown(&String::from_utf8_lossy(&raw));
                                if !text.trim().is_empty() {
                                    if !combined.is_empty() {
                                        combined.push_str("\n\n---\n\n");
                                    }
                                    combined.push_str(text.trim());
                                }
                            }
                        }
                        if !combined.is_empty() {
                            return format!(
                                "# {display_name}\n\n> EPUB document · {size_str}\n\n---\n\n{combined}\n"
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // Legacy .doc / .rtf or fallback via pandoc / antiword / catdoc / unrtf
    if let Some(md) = run_cmd_stdout("pandoc", &["-t", "gfm", "--wrap=none"], path) {
        if !md.trim().is_empty() {
            return format!("# {display_name}\n\n> Converted via pandoc · {size_str}\n\n---\n\n{md}");
        }
    }
    let fallback_txt = match ext {
        "doc" => run_cmd_stdout("antiword", &[], path).or_else(|| run_cmd_stdout("catdoc", &[], path)),
        "rtf" => run_cmd_stdout("unrtf", &["--text"], path),
        _ => None,
    };
    if let Some(txt) = fallback_txt {
        let body = plain_text_to_markdown(&txt);
        return format!("# {display_name}\n\n> {ext} document · {size_str}\n\n---\n\n{body}");
    }

    format!(
        "# {display_name}\n\n> {ext} document · {size_str}\n\nCould not extract text from this document. For legacy `.doc`/`.rtf` files, install `pandoc` or `antiword`.\n"
    )
}

pub fn docx_xml_to_markdown(xml: &str) -> String {
    let mut out = String::new();
    let mut in_p = false;
    let mut in_text = false;
    let mut in_cell = false;
    let mut heading_level: usize = 0;
    let mut is_list = false;
    let mut current_para = String::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut current_cell = String::new();

    for token in tokenize_xml(xml) {
        match token {
            XmlToken::Tag(tag) => {
                let t = tag.trim();
                if t.starts_with("w:p ") || t == "w:p" {
                    in_p = true;
                    heading_level = 0;
                    is_list = false;
                    current_para.clear();
                } else if t == "/w:p" {
                    if in_p {
                        let clean = current_para.trim();
                        if in_cell {
                            if !clean.is_empty() {
                                if !current_cell.is_empty() {
                                    current_cell.push(' ');
                                }
                                current_cell.push_str(clean);
                            }
                        } else if !clean.is_empty() {
                            if heading_level > 0 {
                                for _ in 0..heading_level.min(6) {
                                    out.push('#');
                                }
                                out.push(' ');
                                out.push_str(clean);
                                out.push_str("\n\n");
                            } else if is_list {
                                out.push_str("- ");
                                out.push_str(clean);
                                out.push('\n');
                            } else {
                                out.push_str(clean);
                                out.push_str("\n\n");
                            }
                        }
                    }
                    in_p = false;
                } else if t.starts_with("w:pStyle") {
                    if let Some(val) = extract_xml_attr(t, "w:val") {
                        let lower = val.to_lowercase();
                        if lower == "title" || lower == "heading1" || lower == "heading 1" {
                            heading_level = 1;
                        } else if lower == "subtitle" || lower == "heading2" || lower == "heading 2" {
                            heading_level = 2;
                        } else if lower.starts_with("heading") {
                            let lvl = lower
                                .trim_start_matches("heading")
                                .trim()
                                .parse::<usize>()
                                .unwrap_or(3);
                            heading_level = lvl.clamp(1, 6);
                        } else if lower.contains("list") {
                            is_list = true;
                        }
                    }
                } else if t.starts_with("w:numPr") {
                    is_list = true;
                } else if t.starts_with("w:t ") || t == "w:t" {
                    in_text = true;
                } else if t == "/w:t" {
                    in_text = false;
                } else if t.starts_with("w:tab") {
                    current_para.push_str("    ");
                } else if t.starts_with("w:br") || t.starts_with("w:cr") {
                    current_para.push('\n');
                } else if t.starts_with("w:tr ") || t == "w:tr" {
                    current_row.clear();
                } else if t.starts_with("w:tc ") || t == "w:tc" {
                    in_cell = true;
                    current_cell.clear();
                } else if t == "/w:tc" {
                    if in_cell {
                        current_row.push(current_cell.trim().to_string());
                    }
                    in_cell = false;
                } else if t == "/w:tr" && !current_row.is_empty() {
                    out.push_str("| ");
                    out.push_str(&current_row.join(" | "));
                    out.push_str(" |\n");
                    current_row.clear();
                }
            }
            XmlToken::Text(txt) => {
                if in_text {
                    current_para.push_str(&unescape_xml(txt));
                }
            }
        }
    }
    collapse_blank_lines(&out)
}

pub fn odt_xml_to_markdown(xml: &str) -> String {
    let mut out = String::new();
    let mut in_block = false;
    let mut heading_level: usize = 0;
    let mut in_list_item = false;
    let mut buf = String::new();

    for token in tokenize_xml(xml) {
        match token {
            XmlToken::Tag(tag) => {
                let t = tag.trim();
                if t.starts_with("text:h ") || t == "text:h" {
                    in_block = true;
                    heading_level = extract_xml_attr(t, "text:outline-level")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(1)
                        .clamp(1, 6);
                    buf.clear();
                } else if t == "/text:h" {
                    let clean = buf.trim();
                    if !clean.is_empty() {
                        for _ in 0..heading_level {
                            out.push('#');
                        }
                        out.push(' ');
                        out.push_str(clean);
                        out.push_str("\n\n");
                    }
                    in_block = false;
                    heading_level = 0;
                } else if t.starts_with("text:p ") || t == "text:p" {
                    in_block = true;
                    buf.clear();
                } else if t == "/text:p" {
                    let clean = buf.trim();
                    if !clean.is_empty() {
                        if in_list_item {
                            out.push_str("- ");
                            out.push_str(clean);
                            out.push('\n');
                        } else {
                            out.push_str(clean);
                            out.push_str("\n\n");
                        }
                    }
                    in_block = false;
                } else if t.starts_with("text:list-item") {
                    in_list_item = true;
                } else if t == "/text:list-item" {
                    in_list_item = false;
                } else if t.starts_with("text:s") {
                    buf.push(' ');
                } else if t.starts_with("text:tab") {
                    buf.push_str("    ");
                } else if t.starts_with("text:line-break") {
                    buf.push('\n');
                }
            }
            XmlToken::Text(txt) => {
                if in_block {
                    buf.push_str(&unescape_xml(txt));
                }
            }
        }
    }
    collapse_blank_lines(&out)
}

fn html_to_markdown(html: &str) -> String {
    let mut out = String::new();
    let mut skip_depth = 0usize;
    let mut in_pre = false;

    for token in tokenize_xml(html) {
        match token {
            XmlToken::Tag(tag) => {
                let name = tag
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_end_matches('/')
                    .to_lowercase();
                match name.as_str() {
                    "script" | "style" | "head" => skip_depth += 1,
                    "/script" | "/style" | "/head" => skip_depth = skip_depth.saturating_sub(1),
                    _ if skip_depth > 0 => {}
                    "h1" => out.push_str("\n\n# "),
                    "h2" => out.push_str("\n\n## "),
                    "h3" => out.push_str("\n\n### "),
                    "h4" | "h5" | "h6" => out.push_str("\n\n#### "),
                    "/h1" | "/h2" | "/h3" | "/h4" | "/h5" | "/h6" | "/p" | "/div" => {
                        out.push_str("\n\n");
                    }
                    "li" => out.push_str("\n- "),
                    "blockquote" => out.push_str("\n> "),
                    "br" => out.push('\n'),
                    "hr" => out.push_str("\n---\n"),
                    "pre" => {
                        in_pre = true;
                        out.push_str("\n```\n");
                    }
                    "/pre" => {
                        in_pre = false;
                        out.push_str("\n```\n\n");
                    }
                    _ => {}
                }
            }
            XmlToken::Text(txt) => {
                if skip_depth == 0 {
                    let decoded = unescape_xml(txt);
                    if in_pre {
                        out.push_str(&decoded);
                    } else {
                        let collapsed: String = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
                        if !collapsed.is_empty() {
                            if !out.is_empty()
                                && !out.ends_with(' ')
                                && !out.ends_with('\n')
                                && !out.ends_with("# ")
                                && !out.ends_with("- ")
                                && !out.ends_with("> ")
                            {
                                out.push(' ');
                            }
                            out.push_str(&collapsed);
                        }
                    }
                }
            }
        }
    }
    collapse_blank_lines(&out)
}

// ---------------------------------------------------------------------------
// PDF -> Visual page raster (pdftoppm / mutool) & Markdown via pdftotext
// ---------------------------------------------------------------------------

fn render_pdf_page(path: &Path, page: usize) -> Option<(u32, u32, Vec<u8>)> {
    let page_str = page.max(1).to_string();
    // 1. Poppler pdftoppm (writes PNG directly to stdout when output prefix is omitted)
    if let Ok(output) = Command::new("pdftoppm")
        .args(["-png", "-r", "144", "-f", &page_str, "-l", &page_str])
        .arg(path)
        .output()
    {
        if output.status.success() && !output.stdout.is_empty() {
            if let Ok(img) = image::load_from_memory(&output.stdout) {
                let rgba = img.to_rgba8();
                let (w, h) = rgba.dimensions();
                if w > 0 && h > 0 {
                    return Some((w, h, rgba.into_raw()));
                }
            }
        }
    }

    // 2. MuPDF mutool fallback
    if let Ok(output) = Command::new("mutool")
        .args(["draw", "-F", "png", "-r", "144", "-o", "-"])
        .arg(path)
        .arg(&page_str)
        .output()
    {
        if output.status.success() && !output.stdout.is_empty() {
            if let Ok(img) = image::load_from_memory(&output.stdout) {
                let rgba = img.to_rgba8();
                let (w, h) = rgba.dimensions();
                if w > 0 && h > 0 {
                    return Some((w, h, rgba.into_raw()));
                }
            }
        }
    }
    None
}

fn pdf_to_markdown_and_pages(path: &Path) -> (String, usize) {
    let display_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("document.pdf");
    let size_str = format_size_human(fs::metadata(path).map(|m| m.len()).unwrap_or(0));

    let mut title = display_name.to_string();
    let mut meta_parts: Vec<String> = Vec::new();
    let mut page_count = 0usize;
    if let Some(info) = run_cmd_stdout("pdfinfo", &[], path) {
        for line in info.lines() {
            if let Some(val) = line.strip_prefix("Title:") {
                let v = val.trim();
                if !v.is_empty() {
                    title = v.to_string();
                }
            } else if let Some(val) = line.strip_prefix("Author:") {
                let v = val.trim();
                if !v.is_empty() {
                    meta_parts.push(v.to_string());
                }
            } else if let Some(val) = line.strip_prefix("Pages:") {
                let v = val.trim();
                if let Ok(n) = v.parse::<usize>() {
                    page_count = n;
                }
                if !v.is_empty() {
                    meta_parts.push(format!("{v} pages"));
                }
            }
        }
    }
    meta_parts.push(size_str);

    let extracted = run_pdf_text_extractor(path);
    match extracted {
        Some(raw_text) if !raw_text.trim().is_empty() => {
            if page_count == 0 {
                page_count = raw_text
                    .split('\x0c')
                    .filter(|p| !p.trim().is_empty())
                    .count()
                    .max(1);
            }
            (
                pdf_text_to_markdown(&title, &meta_parts.join(" · "), &raw_text),
                page_count,
            )
        }
        Some(_) => (
            format!(
                "# {title}\n\n> {}\n\n*No selectable text found (this PDF may contain only scanned images).*\n",
                meta_parts.join(" · ")
            ),
            page_count.max(1),
        ),
        None => (
            format!(
                "# {title}\n\n> {}\n\nInstall `poppler-utils` (`pdftotext`/`pdftoppm`) or `mupdf-tools` (`mutool`) to preview PDF documents.\n",
                meta_parts.join(" · ")
            ),
            page_count.max(1),
        ),
    }
}

fn run_pdf_text_extractor(path: &Path) -> Option<String> {
    if let Ok(out) = Command::new("pdftotext")
        .args(["-layout"])
        .arg(path)
        .arg("-")
        .output()
    {
        if out.status.success() {
            return Some(String::from_utf8_lossy(&out.stdout).into_owned());
        }
    }
    if let Ok(out) = Command::new("mutool")
        .args(["draw", "-F", "txt"])
        .arg(path)
        .output()
    {
        if out.status.success() {
            return Some(String::from_utf8_lossy(&out.stdout).into_owned());
        }
    }
    None
}

pub fn pdf_text_to_markdown(title: &str, meta: &str, raw_text: &str) -> String {
    let pages: Vec<&str> = raw_text
        .split('\x0c')
        .filter(|p| !p.trim().is_empty())
        .collect();
    let multi_page = pages.len() > 1;
    let mut md = format!("# {title}\n\n> {meta}\n\n---\n\n");

    for (idx, page) in pages.iter().enumerate() {
        if multi_page {
            if idx > 0 {
                md.push_str("\n---\n\n");
            }
            md.push_str(&format!("## Page {}\n\n", idx + 1));
        }
        md.push_str(&plain_text_to_markdown(page));
        md.push('\n');
    }
    collapse_blank_lines(&md)
}

fn plain_text_to_markdown(raw: &str) -> String {
    let mut out = String::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            out.push('\n');
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("• ")
            .or_else(|| trimmed.strip_prefix("▪ "))
            .or_else(|| trimmed.strip_prefix("◦ "))
            .or_else(|| trimmed.strip_prefix("– "))
        {
            out.push_str("- ");
            out.push_str(rest.trim());
            out.push('\n');
        } else {
            out.push_str(trimmed);
            out.push('\n');
        }
    }
    collapse_blank_lines(&out)
}

enum XmlToken<'a> {
    Tag(&'a str),
    Text(&'a str),
}

fn tokenize_xml(input: &str) -> Vec<XmlToken<'_>> {
    let mut tokens = Vec::new();
    let mut rest = input;
    while !rest.is_empty() {
        if let Some(lt) = rest.find('<') {
            if lt > 0 {
                tokens.push(XmlToken::Text(&rest[..lt]));
            }
            let after_lt = &rest[lt + 1..];
            if let Some(gt) = after_lt.find('>') {
                tokens.push(XmlToken::Tag(&after_lt[..gt]));
                rest = &after_lt[gt + 1..];
            } else {
                break;
            }
        } else {
            tokens.push(XmlToken::Text(rest));
            break;
        }
    }
    tokens
}

fn extract_xml_attr<'a>(tag: &'a str, attr: &str) -> Option<&'a str> {
    let pat = format!("{attr}=\"");
    let start = tag.find(&pat)? + pat.len();
    let rest = &tag[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            match entity {
                "amp" => out.push('&'),
                "lt" => out.push('<'),
                "gt" => out.push('>'),
                "quot" => out.push('"'),
                "apos" => out.push('\''),
                "nbsp" => out.push(' '),
                e if e.starts_with("#x") || e.starts_with("#X") => {
                    if let Ok(code) = u32::from_str_radix(&e[2..], 16) {
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                }
                e if e.starts_with('#') => {
                    if let Ok(code) = e[1..].parse::<u32>() {
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                }
                _ => {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            rest = &after[semi + 1..];
        } else {
            out.push_str(&rest[amp..]);
            break;
        }
    }
    out.push_str(rest);
    out
}

fn collapse_blank_lines(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut blanks = 0usize;
    for line in input.lines() {
        if line.trim().is_empty() {
            blanks += 1;
            if blanks <= 1 {
                out.push('\n');
            }
        } else {
            blanks = 0;
            out.push_str(line);
            out.push('\n');
        }
    }
    out.trim().to_string()
}

fn run_cmd_stdout(bin: &str, args: &[&str], path: &Path) -> Option<String> {
    let output = Command::new(bin).args(args).arg(path).output().ok()?;
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        None
    }
}

#[cfg(test)]
mod sv_panel_tests {
    use super::*;

    #[test]
    fn pretty_formats_minified_json() {
        let raw = r#"{"name":"svela","features":["sv","kitty"],"empty":{}}"#;
        let pretty = pretty_format_json(raw);
        assert!(pretty.contains("\n  \"name\": \"svela\","));
        assert!(pretty.contains("\"empty\": {}"));
    }

    #[test]
    fn converts_docx_xml_headings_and_lists_to_markdown() {
        let xml = r#"<w:document><w:body><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Release &amp; Notes</w:t></w:r></w:p><w:p><w:pPr><w:numPr/></w:pPr><w:r><w:t>Fast GPU rendering</w:t></w:r></w:p></w:body></w:document>"#;
        let md = docx_xml_to_markdown(xml);
        assert!(md.contains("# Release & Notes"));
        assert!(md.contains("- Fast GPU rendering"));
    }

    #[test]
    fn converts_pdf_pages_to_markdown() {
        let md = pdf_text_to_markdown("Manual", "2 pages", "Intro text\n• First item\x0cSecond page");
        assert!(md.contains("# Manual"));
        assert!(md.contains("## Page 1"));
        assert!(md.contains("- First item"));
        assert!(md.contains("## Page 2"));
    }

    #[test]
    fn clamps_scroll_and_previews_binary_files_safely() {
        let mut panel = SidePreviewPanel::new(48.0, false);
        panel.set_max_scroll_line(10);
        panel.scroll_by(500);
        assert_eq!(panel.scroll_line(), 10);
        panel.scroll_by(-3);
        assert_eq!(panel.scroll_line(), 7);

        let bin_path = std::env::temp_dir().join("svela_test_binary_preview.bin");
        fs::write(&bin_path, b"\x7fELF\x02\x01\x01\x00hello\x00world").unwrap();
        let payload = load_preview_payload(&bin_path, None, SV_CACHE_ID_BASE).unwrap();
        let _ = fs::remove_file(&bin_path);
        match payload {
            PreviewPayload::Text { lines, .. } => {
                assert!(lines[0].contains("Binary file"));
                assert!(lines.iter().any(|l| l.contains("7f 45 4c 46")));
            }
            _ => panic!("expected hex text preview for binary file"),
        }
    }

    #[test]
    fn decodes_mismatched_extension_via_magic_bytes_and_reports_corrupt_jpg() {
        use base64::engine::general_purpose::STANDARD;
        use base64::Engine as _;

        // Valid 1x1 PNG saved with a .jpg extension must decode via magic bytes
        let png_bytes = STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==")
            .unwrap();
        let renamed_path = std::env::temp_dir().join("svela_test_png_named_as.jpg");
        fs::write(&renamed_path, &png_bytes).unwrap();
        let ok_payload = load_preview_payload(&renamed_path, None, SV_CACHE_ID_BASE).unwrap();
        let _ = fs::remove_file(&renamed_path);
        assert!(matches!(
            ok_payload,
            PreviewPayload::Image {
                width: 1,
                height: 1,
                ..
            }
        ));

        // Corrupted .jpg must open an incompatibility report inside the sv panel
        let corrupt_path = std::env::temp_dir().join("svela_test_corrupt.jpg");
        fs::write(&corrupt_path, b"\xff\xd8\xff\xe0corrupted-payload").unwrap();
        let err_payload = load_preview_payload(&corrupt_path, None, SV_CACHE_ID_BASE).unwrap();
        let _ = fs::remove_file(&corrupt_path);
        match err_payload {
            PreviewPayload::Text {
                lines, is_markdown, ..
            } => {
                assert!(is_markdown);
                assert!(lines.iter().any(|l| l.contains("Incompatible or Corrupted Image")));
                assert!(lines.iter().any(|l| l.contains("JPEG header")));
            }
            _ => panic!("expected markdown diagnostic notice for corrupted jpg"),
        }
    }

    #[test]
    fn converts_csv_and_directory_and_formats_editor_and_diff_hunks() {
        let md = csv_to_markdown("scores.csv", 128, "Name,Score\n\"Alice, B\",98\nBob,87", ',');
        assert!(md.contains("| Name | Score |"));
        assert!(md.contains("| Alice, B | 98 |"));

        let cmd = format_editor_command("nvim", Path::new("/tmp/my file.rs"), Some(42));
        assert_eq!(cmd, "nvim +42 '/tmp/my file.rs'\r");

        let mut panel = SidePreviewPanel::new(48.0, false);
        panel.open_inline_text(
            "patch.diff",
            "diff --git a/a.rs b/a.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n@@ -10,2 +10,2 @@\n+more",
        );
        assert!(panel.is_diff());
        assert!(panel.jump_diff_hunk(1));
        assert_eq!(panel.scroll_line(), 1);
        assert!(panel.jump_diff_hunk(1));
        assert_eq!(panel.scroll_line(), 4);
        assert!(panel.jump_diff_hunk(-1));
        assert_eq!(panel.scroll_line(), 1);

        panel.open_search();
        for ch in "new".chars() {
            panel.push_search_char(ch);
        }
        assert_eq!(panel.search_matches(), &[3]);
    }
}
