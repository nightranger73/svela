use super::geom::{blend_pixel, draw_fallback_glyph, draw_geometric_glyph};
use super::Renderer;
use fontdue::{Font, FontSettings, Metrics};
use std::collections::HashSet;
use std::fs;
use std::process::Command;

pub(super) const MAX_GLYPH_CACHE_ENTRIES: usize = 4096;

pub(super) struct CachedGlyph {
    pub(super) metrics: Metrics,
    pub(super) bitmap: Vec<u8>,
    pub(super) faux_bold: bool,
    pub(super) faux_italic: bool,
    pub(super) center_pua: bool,
}

#[inline]
pub(super) fn is_nerd_font_pua(ch: char) -> bool {
    let cp = ch as u32;
    (0xe000..=0xf8ff).contains(&cp)
        || (0xf0000..=0xffffd).contains(&cp)
        || (0x100000..=0x10fffd).contains(&cp)
}

#[derive(Copy, Clone)]
pub(super) struct ScaledTextStyle {
    pub(super) px: f32,
    pub(super) baseline: usize,
    pub(super) color: [u8; 3],
    pub(super) bold: bool,
}

impl Renderer {
    pub(super) fn measure_char_advance(&self, ch: char, px: f32) -> usize {
        let space_adv = ((px * 0.56).round() as usize).max(4);
        if ch == ' ' {
            return space_adv;
        }
        if let Some(font) = self.fonts.iter().find(|f| f.lookup_glyph_index(ch) != 0) {
            let m = font.metrics(ch, px);
            let adv = m.advance_width.ceil() as usize;
            return adv.max(space_adv.min(m.width.saturating_add(1)));
        }
        space_adv
    }

    pub(super) fn draw_char_scaled(
        &mut self,
        fb_w: usize,
        fb_h: usize,
        cell_x: usize,
        cell_y: usize,
        ch: char,
        style: ScaledTextStyle,
    ) -> usize {
        let space_adv = ((style.px * 0.56).round() as usize).max(4);
        if ch == ' ' {
            return space_adv;
        }

        let style_tag: u8 = u8::from(style.bold) << 1;
        let key = (ch, (style.px * 10.0).round() as u32, style_tag);
        if !self.glyph_cache.contains_key(&key) {
            if self.glyph_cache.len() >= MAX_GLYPH_CACHE_ENTRIES {
                self.glyph_cache.clear();
            }
            if style.bold {
                if let Some(bf) = self.bold_font.as_ref().filter(|f| f.lookup_glyph_index(ch) != 0) {
                    let (metrics, bitmap) = bf.rasterize(ch, style.px);
                    self.glyph_cache.insert(
                        key,
                        CachedGlyph {
                            metrics,
                            bitmap,
                            faux_bold: false,
                            faux_italic: false,
                            center_pua: false,
                        },
                    );
                }
            }
            if !self.glyph_cache.contains_key(&key) {
                if let Some(font_idx) = self.resolve_font_for_char(ch) {
                    let font = &self.fonts[font_idx];
                    let (metrics, bitmap) = font.rasterize(ch, style.px);
                    self.glyph_cache.insert(
                        key,
                        CachedGlyph {
                            metrics,
                            bitmap,
                            faux_bold: style.bold,
                            faux_italic: false,
                            center_pua: false,
                        },
                    );
                }
            }
        }

        if let Some(cached) = self.glyph_cache.get(&key) {
            let metrics = &cached.metrics;
            let bitmap = &cached.bitmap;
            let gx = cell_x as isize + metrics.xmin as isize;
            let gy = cell_y as isize + style.baseline as isize - metrics.height as isize - metrics.ymin as isize;
            for row in 0..metrics.height {
                let dy = gy + row as isize;
                if dy < 0 || dy >= fb_h as isize {
                    continue;
                }
                for col in 0..metrics.width {
                    let cov = bitmap[row * metrics.width + col];
                    if cov == 0 {
                        continue;
                    }
                    let dx = gx + col as isize;
                    if dx >= 0 && dx < fb_w as isize {
                        blend_pixel(&mut self.fb_pixels, fb_w, dx as usize, dy as usize, style.color, cov);
                    }
                    if cached.faux_bold {
                        let dx2 = dx + 1;
                        if dx2 >= 0 && dx2 < fb_w as isize {
                            let bold_cov = ((cov as u16) * 3 / 4) as u8;
                            blend_pixel(&mut self.fb_pixels, fb_w, dx2 as usize, dy as usize, style.color, bold_cov);
                        }
                    }
                }
            }
            let adv = metrics.advance_width.ceil() as usize;
            return adv.max(space_adv.min(metrics.width.saturating_add(1)));
        }

        draw_fallback_glyph(&mut self.fb_pixels, fb_w, fb_h, cell_x + 1, cell_y + 4, ch, style.color);
        space_adv
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_text_line(
        &mut self,
        fb_w: usize,
        fb_h: usize,
        start_x: usize,
        y: usize,
        text: &str,
        color: [u8; 3],
        max_w: usize,
    ) {
        let mut x = start_x;
        let limit = start_x.saturating_add(max_w);
        for ch in text.chars() {
            if x + self.cell_w > limit {
                break;
            }
            if ch != ' ' {
                self.draw_char(fb_w, fb_h, x, y, ch, color);
            }
            x += self.cell_w;
        }
    }

    pub(super) fn resolve_font_for_char(&mut self, ch: char) -> Option<usize> {
        if let Some(idx) = self.fonts.iter().position(|f| f.lookup_glyph_index(ch) != 0) {
            return Some(idx);
        }
        if self.probed_fallback_chars.contains(&ch) {
            return None;
        }
        self.probed_fallback_chars.insert(ch);

        // Dynamically ask fontconfig which system font provides the missing codepoint
        let cp = ch as u32;
        let queries = [
            format!(":charset={cp:x}:outline=true:scalable=true"),
            format!(":charset={cp:x}"),
        ];
        for query in queries {
            if let Ok(out) = Command::new("fc-match").args(["-f", "%{file}", &query]).output() {
                if out.status.success() {
                    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if path.is_empty() || self.loaded_font_paths.contains(&path) {
                        continue;
                    }
                    if let Ok(bytes) = fs::read(&path) {
                        if let Ok(font) = Font::from_bytes(bytes, FontSettings::default()) {
                            self.loaded_font_paths.insert(path);
                            if font.lookup_glyph_index(ch) != 0 {
                                self.fonts.push(font);
                                return Some(self.fonts.len() - 1);
                            }
                            self.fonts.push(font);
                        }
                    }
                }
            }
        }
        None
    }

    pub(super) fn draw_char(
        &mut self,
        fb_w: usize,
        fb_h: usize,
        cell_x: usize,
        cell_y: usize,
        ch: char,
        color: [u8; 3],
    ) {
        self.draw_cell_char(fb_w, fb_h, cell_x, cell_y, ch, color, false, false);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_cell_char(
        &mut self,
        fb_w: usize,
        fb_h: usize,
        cell_x: usize,
        cell_y: usize,
        ch: char,
        color: [u8; 3],
        bold: bool,
        italic: bool,
    ) {
        self.draw_cell_char_ex(fb_w, fb_h, cell_x, cell_y, ch, color, bold, italic, false);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_cell_char_ex(
        &mut self,
        fb_w: usize,
        fb_h: usize,
        cell_x: usize,
        cell_y: usize,
        ch: char,
        color: [u8; 3],
        bold: bool,
        italic: bool,
        allow_double_width: bool,
    ) {
        if draw_geometric_glyph(
            &mut self.fb_pixels,
            fb_w,
            fb_h,
            cell_x,
            cell_y,
            self.cell_w,
            self.cell_h,
            ch,
            color,
        ) {
            return;
        }

        let is_pua = is_nerd_font_pua(ch);
        let style_tag: u8 =
            4 | (u8::from(bold) << 1) | u8::from(italic) | (u8::from(allow_double_width) << 3);
        let key = (ch, (self.font_px * 10.0).round() as u32, style_tag);
        if !self.glyph_cache.contains_key(&key) {
            if self.glyph_cache.len() >= MAX_GLYPH_CACHE_ENTRIES {
                self.glyph_cache.clear();
            }
            // Prefer real Bold / Italic / Bold-Italic primary font faces when available
            let styled_hit = if is_pua {
                None
            } else {
                match (bold, italic) {
                    (true, true) => self
                        .bold_italic_font
                        .as_ref()
                        .filter(|f| f.lookup_glyph_index(ch) != 0)
                        .map(|f| (f, false, false))
                        .or_else(|| {
                            self.bold_font
                                .as_ref()
                                .filter(|f| f.lookup_glyph_index(ch) != 0)
                                .map(|f| (f, false, true))
                        })
                        .or_else(|| {
                            self.italic_font
                                .as_ref()
                                .filter(|f| f.lookup_glyph_index(ch) != 0)
                                .map(|f| (f, true, false))
                        }),
                    (true, false) => self
                        .bold_font
                        .as_ref()
                        .filter(|f| f.lookup_glyph_index(ch) != 0)
                        .map(|f| (f, false, false)),
                    (false, true) => self
                        .italic_font
                        .as_ref()
                        .filter(|f| f.lookup_glyph_index(ch) != 0)
                        .map(|f| (f, false, false)),
                    (false, false) => None,
                }
            };

            if let Some((font, faux_bold, faux_italic)) = styled_hit {
                let (metrics, bitmap) = font.rasterize(ch, self.font_px);
                self.glyph_cache.insert(
                    key,
                    CachedGlyph {
                        metrics,
                        bitmap,
                        faux_bold,
                        faux_italic,
                        center_pua: false,
                    },
                );
            } else if let Some(font_idx) = self.resolve_font_for_char(ch) {
                let font = &self.fonts[font_idx];
                let mut px = self.font_px;
                if is_pua {
                    let m = font.metrics(ch, px);
                    let max_w = if allow_double_width {
                        (self.cell_w as f32) * 1.75
                    } else {
                        (self.cell_w as f32) * 0.96
                    };
                    let max_h = (self.cell_h as f32) * 0.84;
                    let gw = (m.width as f32).max(m.advance_width);
                    let gh = m.height as f32;
                    let mut scale = 1.0_f32;
                    if gw > max_w && gw > 1.0 {
                        scale = scale.min(max_w / gw);
                    }
                    if gh > max_h && gh > 1.0 {
                        scale = scale.min(max_h / gh);
                    }
                    if scale < 1.0 {
                        px *= scale.clamp(0.35, 1.0);
                    }
                } else if font_idx > 0 {
                    let m = font.metrics(ch, px);
                    let max_w = if allow_double_width {
                        (self.cell_w as f32) * 1.95
                    } else {
                        (self.cell_w as f32) * 1.08
                    };
                    let gw = (m.width as f32).max(m.advance_width);
                    if gw > max_w && gw > 1.0 {
                        px *= (max_w / gw).clamp(0.45, 1.0);
                    }
                }
                let (metrics, bitmap) = font.rasterize(ch, px);
                self.glyph_cache.insert(
                    key,
                    CachedGlyph {
                        metrics,
                        bitmap,
                        faux_bold: bold && !is_pua,
                        faux_italic: italic && !is_pua,
                        center_pua: is_pua,
                    },
                );
            }
        }

        if let Some(cached) = self.glyph_cache.get(&key) {
            let metrics = &cached.metrics;
            let bitmap = &cached.bitmap;
            let (gx, gy) = if cached.center_pua {
                let slot_w = if allow_double_width && metrics.width > self.cell_w {
                    self.cell_w * 2
                } else {
                    self.cell_w
                };
                let x = cell_x as isize + ((slot_w as isize - metrics.width as isize) / 2);
                let y = cell_y as isize + ((self.cell_h as isize - metrics.height as isize) / 2);
                (x, y)
            } else {
                (
                    cell_x as isize + metrics.xmin as isize,
                    cell_y as isize + self.baseline as isize - metrics.height as isize - metrics.ymin as isize,
                )
            };
            let row_y_min = cell_y as isize;
            let row_y_max = (cell_y + self.cell_h).min(fb_h) as isize;
            for row in 0..metrics.height {
                let dy = gy + row as isize;
                if dy < row_y_min || dy >= row_y_max {
                    continue;
                }
                let shear = if cached.faux_italic {
                    ((metrics.height.saturating_sub(row)) as isize) / 5
                } else {
                    0
                };
                for col in 0..metrics.width {
                    let cov = bitmap[row * metrics.width + col];
                    if cov == 0 {
                        continue;
                    }
                    let dx = gx + col as isize + shear;
                    if dx >= 0 && dx < fb_w as isize {
                        blend_pixel(&mut self.fb_pixels, fb_w, dx as usize, dy as usize, color, cov);
                    }
                    if cached.faux_bold {
                        let dx2 = dx + 1;
                        if dx2 >= 0 && dx2 < fb_w as isize {
                            let bold_cov = ((cov as u16) * 3 / 4) as u8;
                            blend_pixel(&mut self.fb_pixels, fb_w, dx2 as usize, dy as usize, color, bold_cov);
                        }
                    }
                }
            }
            return;
        }

        draw_fallback_glyph(&mut self.fb_pixels, fb_w, fb_h, cell_x + 1, cell_y + 4, ch, color);
    }
}

fn is_monospace(font: &Font) -> bool {
    let narrow = font.metrics('i', 20.0).advance_width;
    let wide = font.metrics('W', 20.0).advance_width;
    narrow > 1.0 && (narrow - wide).abs() < 0.5
}

fn try_load_font_path(
    path: &str,
    require_mono: bool,
    fonts: &mut Vec<Font>,
    loaded: &mut HashSet<String>,
) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() || loaded.contains(trimmed) {
        return false;
    }
    let Ok(bytes) = fs::read(trimmed) else {
        return false;
    };
    let Ok(font) = Font::from_bytes(bytes, FontSettings::default()) else {
        return false;
    };
    if require_mono && !is_monospace(&font) {
        return false;
    }
    loaded.insert(trimmed.to_string());
    fonts.push(font);
    true
}

fn load_styled_font_variant(
    queries: &[String],
    regular_path: Option<&str>,
) -> Option<Font> {
    for q in queries {
        if let Ok(out) = Command::new("fc-match").args(["-f", "%{file}", q]).output() {
            if out.status.success() {
                let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if path.is_empty() || regular_path == Some(path.as_str()) {
                    continue;
                }
                if let Ok(bytes) = fs::read(&path) {
                    if let Ok(font) = Font::from_bytes(bytes, FontSettings::default()) {
                        if is_monospace(&font) {
                            return Some(font);
                        }
                    }
                }
            }
        }
    }
    None
}

pub(super) fn load_styled_primary_fonts(
    preferred_family: &str,
    regular_path: Option<&str>,
) -> (Option<Font>, Option<Font>, Option<Font>) {
    let bold_queries = [
        format!("{preferred_family}:style=Bold:spacing=100"),
        format!("{preferred_family}:weight=bold"),
    ];
    let italic_queries = [
        format!("{preferred_family}:style=Italic:spacing=100"),
        format!("{preferred_family}:style=Oblique:spacing=100"),
        format!("{preferred_family}:slant=italic"),
    ];
    let bold_italic_queries = [
        format!("{preferred_family}:style=Bold Italic:spacing=100"),
        format!("{preferred_family}:style=Bold Oblique:spacing=100"),
        format!("{preferred_family}:weight=bold:slant=italic"),
    ];
    (
        load_styled_font_variant(&bold_queries, regular_path),
        load_styled_font_variant(&italic_queries, regular_path),
        load_styled_font_variant(&bold_italic_queries, regular_path),
    )
}

pub(super) fn load_system_fonts(preferred_family: &str) -> (Vec<Font>, HashSet<String>, Option<String>) {
    let mut fonts = Vec::new();
    let mut loaded = HashSet::new();
    let mut primary_path = None;

    // 1. Primary monospace font (also accepts dual-width Nerd Fonts when i/W share advance width)
    let preferred_mono = format!("{preferred_family}:spacing=100");
    for query in [preferred_family, preferred_mono.as_str(), "monospace"] {
        if let Ok(out) = Command::new("fc-match").args(["-f", "%{file}", query]).output() {
            if out.status.success() {
                let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if try_load_font_path(&path, true, &mut fonts, &mut loaded) {
                    primary_path = Some(path);
                    break;
                }
            }
        }
    }

    if fonts.is_empty() {
        let candidates = [
            "/usr/share/fonts/TTF/JetBrainsMono-Regular.ttf",
            "/usr/share/fonts/truetype/jetbrains-mono/JetBrainsMono-Regular.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
            "/usr/share/fonts/truetype/ubuntu/UbuntuMono-R.ttf",
            "/usr/share/fonts/noto/NotoSansMono-Regular.ttf",
        ];
        for path in candidates {
            if try_load_font_path(path, true, &mut fonts, &mut loaded) {
                primary_path = Some(path.to_string());
                break;
            }
        }
    }

    // 2. Fontconfig fallback chain (Oh-My-Zsh arrow ➜, symbols, Nerd Fonts, Powerline)
    let sort_query = format!("{preferred_family},monospace:outline=true:scalable=true");
    if let Ok(out) = Command::new("fc-match")
        .args(["-s", "-f", "%{file}\n", &sort_query])
        .output()
    {
        if out.status.success() {
            let stdout = String::from_utf8_lossy(&out.stdout);
            for line in stdout.lines() {
                if fonts.len() >= 10 {
                    break;
                }
                let _ = try_load_font_path(line, false, &mut fonts, &mut loaded);
            }
        }
    }

    // 3. Explicit fallbacks for common Linux symbol glyphs (e.g. ➜ U+279C, ❯, ✗, Nerd Font)
    for symbol_query in [
        "Symbols Nerd Font Mono",
        "Noto Sans Symbols 2",
        "Noto Sans Symbols",
        "DejaVu Sans Mono",
        "DejaVu Sans",
    ] {
        if let Ok(out) = Command::new("fc-match")
            .args(["-f", "%{file}", symbol_query])
            .output()
        {
            if out.status.success() {
                let path = String::from_utf8_lossy(&out.stdout);
                let _ = try_load_font_path(&path, false, &mut fonts, &mut loaded);
            }
        }
    }

    (fonts, loaded, primary_path)
}
