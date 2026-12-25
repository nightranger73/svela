use super::geom::{blur_region, fill_rect};
use super::markdown::PanelRect;
use super::Renderer;
use crate::clipboard::{ClipboardManager, SelectionTarget, TextSelection};
use crate::config::{SvelaConfig, ThemePalette};
use crate::dir_tree::DirTreePanel;
use crate::sv_panel::{format_size_human, PreviewPayload, SidePreviewPanel};
use crate::syntax::{diff_line_kind, highlight_line, DiffLineKind, SyntaxLang};
use crate::term::ScreenHint;

pub struct SearchOverlayState<'a> {
    pub query: &'a str,
    pub matches: &'a [(usize, usize, usize)],
    pub active_idx: usize,
}

pub struct HintsOverlayState<'a> {
    pub hints: &'a [ScreenHint],
    pub input: &'a str,
    pub copy_mode: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirTreeHit {
    Outside,
    Inside,
    RowToggle(usize),
    RowActivate(usize),
}

pub(super) struct SvRenderedLine {
    pub(super) y_start: usize,
    pub(super) y_end: usize,
    pub(super) text: String,
    pub(super) char_bounds: Vec<(usize, usize)>,
}

impl Renderer {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_sv_overlay(
        &mut self,
        w: usize,
        h: usize,
        cfg: &SvelaConfig,
        palette: &ThemePalette,
        panel: &SidePreviewPanel,
        selection: Option<TextSelection>,
        blur_radius: usize,
    ) -> usize {
        let Some(payload) = panel.active() else {
            return 0;
        };
        let panel_w = ((w as f32) * (panel.width_pct() / 100.0)).round() as usize;
        let panel_x = w.saturating_sub(panel_w);

        if cfg.sv_panel.dim_backdrop && panel_x > 0 {
            fill_rect(&mut self.fb_pixels, w, h, 0, 0, panel_x, h, [4, 7, 13], 105);
        }

        if blur_radius > 0 && panel_w > 4 {
            blur_region(&mut self.fb_pixels, w, h, panel_x, 0, panel_w, h, blur_radius);
        }

        // Panel background and left accent border
        let panel_alpha = if blur_radius > 0 { 222 } else { 245 };
        fill_rect(&mut self.fb_pixels, w, h, panel_x, 0, panel_w, h, palette.panel_bg, panel_alpha);
        fill_rect(&mut self.fb_pixels, w, h, panel_x, 0, 2, h, palette.accent, 180);

        let header_h = (self.cell_h + 18).max(36);
        let watch_tag = if panel.is_watching() { " [WATCH]" } else { "" };
        let follow_tag = if panel.is_tail_follow() { " [FOLLOW]" } else { "" };
        let sibling_tag = panel
            .sibling_position()
            .map(|(cur, total)| format!("  [{cur}/{total} · ←/→]"))
            .unwrap_or_default();
        let title = match payload {
            PreviewPayload::Text {
                path,
                is_markdown,
                lang,
                ..
            } => {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
                let lang_tag = if *is_markdown && panel.render_markdown() {
                    String::new()
                } else if *lang == SyntaxLang::Diff {
                    " [Diff · n/p]".to_string()
                } else {
                    lang.label().map(|l| format!(" [{l}]")).unwrap_or_default()
                };
                if *is_markdown {
                    format!(
                        "{name}{lang_tag}{watch_tag}{follow_tag}{sibling_tag}  |  {} (Alt+M)  |  Wrap: {} (Alt+W)  |  / · e · ESC",
                        if panel.render_markdown() { "Markdown" } else { "Source" },
                        if panel.word_wrap() { "On" } else { "Off" }
                    )
                } else {
                    format!(
                        "{name}{lang_tag}{watch_tag}{follow_tag}{sibling_tag}  |  Wrap: {} (Alt+W)  |  / · g/G · F · e · ESC",
                        if panel.word_wrap() { "On" } else { "Off" }
                    )
                }
            }
            PreviewPayload::Image {
                path,
                width,
                height,
                format_label,
                ..
            } => format!(
                "{} ({}×{} {format_label}){watch_tag}{sibling_tag}  |  ESC",
                path.file_name().and_then(|n| n.to_str()).unwrap_or("image"),
                width,
                height
            ),
            PreviewPayload::Pdf {
                path,
                page_count,
                current_page,
                page_raster,
                ..
            } => {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("document.pdf");
                if page_raster.is_some() {
                    format!(
                        "{name} [Page {current_page}/{page_count} · ←/→]{watch_tag}  |  {} (Alt+M)  |  ESC",
                        if panel.render_markdown() { "Visual" } else { "Markdown" }
                    )
                } else {
                    format!("{name} (PDF Text){watch_tag}  |  / · ESC")
                }
            }
            PreviewPayload::Svg { path, raster, .. } => {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("image.svg");
                if raster.is_some() {
                    format!(
                        "{name} (SVG){watch_tag}{sibling_tag}  |  {} (Alt+M)  |  ESC",
                        if panel.render_markdown() { "Preview" } else { "XML Source" }
                    )
                } else {
                    format!("{name} (SVG Source){watch_tag}{sibling_tag}  |  ESC")
                }
            }
            PreviewPayload::Video { path, .. } => format!(
                "{} (video){watch_tag}{sibling_tag}  |  ESC",
                path.file_name().and_then(|n| n.to_str()).unwrap_or("video")
            ),
        };

        self.draw_text_line(w, h, panel_x + 14, 10, &title, palette.accent, panel_w.saturating_sub(28));
        fill_rect(&mut self.fb_pixels, w, h, panel_x, header_h, panel_w, 1, palette.border, 255);

        let has_search_bar = panel.is_search_open() || !panel.search_query().is_empty();
        let has_visual_footer = matches!(payload, PreviewPayload::Image { .. })
            || matches!(payload, PreviewPayload::Pdf { page_raster: Some(_), .. } if panel.render_markdown())
            || matches!(payload, PreviewPayload::Svg { raster: Some(_), .. } if panel.render_markdown());
        let footer_h = if has_search_bar || has_visual_footer {
            (self.cell_h + 14).max(30)
        } else {
            0
        };

        let body_x = panel_x + 14;
        let body_y = header_h + 12;
        let body_w = panel_w.saturating_sub(28);
        let body_h = h.saturating_sub(body_y + footer_h + 14);
        let mut max_scroll_line = 0usize;

        match payload {
            PreviewPayload::Text {
                lines,
                raw_lines,
                is_markdown,
                lang,
                highlight_line,
                ..
            } => {
                if *is_markdown && panel.render_markdown() {
                    let rect = PanelRect {
                        fb_w: w,
                        fb_h: h,
                        x: body_x,
                        y: body_y,
                        w: body_w,
                        h: body_h,
                    };
                    max_scroll_line = self.draw_markdown_body(
                        rect,
                        palette,
                        lines,
                        panel.content_version(),
                        panel.scroll_line(),
                        panel.word_wrap(),
                    );
                } else {
                    let active_lines: &[String] = if *is_markdown && !panel.render_markdown() {
                        raw_lines.as_deref().unwrap_or(lines.as_slice())
                    } else {
                        lines.as_slice()
                    };
                    let gutter_chars = 5;
                    let max_text_chars = (body_w / self.cell_w.max(1)).saturating_sub(gutter_chars + 1).max(8);
                    let mut visual_rows: Vec<(usize, Option<usize>, String)> = Vec::new();

                    for (idx, line) in active_lines.iter().enumerate() {
                        if panel.word_wrap() && line.chars().count() > max_text_chars {
                            let chars: Vec<char> = line.chars().collect();
                            for (chunk_i, chunk) in chars.chunks(max_text_chars).enumerate() {
                                visual_rows.push((
                                    idx,
                                    if chunk_i == 0 { Some(idx + 1) } else { None },
                                    chunk.iter().collect(),
                                ));
                            }
                        } else {
                            visual_rows.push((idx, Some(idx + 1), line.clone()));
                        }
                    }

                    let max_visible = (body_h / self.cell_h.max(1)).max(1);
                    max_scroll_line = visual_rows.len().saturating_sub(max_visible);
                    let start = panel.scroll_line().min(max_scroll_line);
                    let text_max_w = body_w.saturating_sub((gutter_chars + 1) * self.cell_w);
                    let search_matches = panel.search_matches();
                    let active_match_line = search_matches.get(panel.search_active_idx()).copied();

                    for (row_i, (src_idx, lineno, text)) in visual_rows.iter().skip(start).take(max_visible).enumerate() {
                        let y = body_y + row_i * self.cell_h;

                        // Diff row background tints (+ green, - red, @@ accent)
                        match diff_line_kind(*lang, text) {
                            DiffLineKind::Added => {
                                fill_rect(&mut self.fb_pixels, w, h, panel_x + 4, y, panel_w.saturating_sub(8), self.cell_h, palette.ansi[2], 26);
                            }
                            DiffLineKind::Removed => {
                                fill_rect(&mut self.fb_pixels, w, h, panel_x + 4, y, panel_w.saturating_sub(8), self.cell_h, palette.ansi[1], 28);
                            }
                            DiffLineKind::Hunk => {
                                fill_rect(&mut self.fb_pixels, w, h, panel_x + 4, y, panel_w.saturating_sub(8), self.cell_h, palette.accent, 34);
                                fill_rect(&mut self.fb_pixels, w, h, panel_x + 4, y, 3, self.cell_h, palette.accent, 210);
                            }
                            DiffLineKind::FileHeader | DiffLineKind::None => {}
                        }

                        // Highlight search match rows
                        if active_match_line == Some(*src_idx) {
                            fill_rect(&mut self.fb_pixels, w, h, panel_x + 4, y, panel_w.saturating_sub(8), self.cell_h, palette.ansi[3], 64);
                            fill_rect(&mut self.fb_pixels, w, h, panel_x + 4, y, 3, self.cell_h, palette.ansi[3], 235);
                        } else if !search_matches.is_empty() && search_matches.binary_search(src_idx).is_ok() {
                            fill_rect(&mut self.fb_pixels, w, h, panel_x + 4, y, panel_w.saturating_sub(8), self.cell_h, palette.ansi[3], 28);
                        }

                        if highlight_line.is_some() && *lineno == *highlight_line {
                            fill_rect(&mut self.fb_pixels, w, h, panel_x + 4, y, panel_w.saturating_sub(8), self.cell_h, palette.accent, 48);
                            fill_rect(&mut self.fb_pixels, w, h, panel_x + 4, y, 3, self.cell_h, palette.accent, 220);
                        }
                        if let Some(n) = lineno {
                            let num = format!("{:>4}", n);
                            self.draw_text_line(w, h, body_x, y, &num, palette.muted, gutter_chars * self.cell_w);
                        }
                        let text_x = body_x + (gutter_chars + 1) * self.cell_w;
                        let mut rendered = SvRenderedLine {
                            y_start: y,
                            y_end: y + self.cell_h,
                            text: String::new(),
                            char_bounds: Vec::new(),
                        };
                        let mut x = text_x;
                        let limit = text_x.saturating_add(text_max_w);
                        let hl_spans = crate::syntax::highlight_line(*lang, text, palette);
                        'line_draw: for span in hl_spans {
                            for ch in span.text.chars() {
                                if x + self.cell_w > limit {
                                    break 'line_draw;
                                }
                                if ch != ' ' {
                                    self.draw_cell_char(w, h, x, y, ch, span.color, span.bold, false);
                                }
                                rendered.text.push(ch);
                                rendered.char_bounds.push((x, x + self.cell_w));
                                x += self.cell_w;
                            }
                        }
                        self.sv_rendered_lines.push(rendered);
                    }
                }
            }
            PreviewPayload::Image {
                cache_id,
                width,
                height,
                file_size,
                format_label,
                rgba,
                ..
            } => {
                let (pan_x, pan_y) = panel.image_pan();
                self.blit_rgba_viewport(
                    *cache_id,
                    w,
                    h,
                    rgba,
                    *width as usize,
                    *height as usize,
                    body_x,
                    body_y,
                    body_w,
                    body_h,
                    panel.image_zoom(),
                    pan_x,
                    pan_y,
                );
                let footer_y = h.saturating_sub(footer_h);
                fill_rect(&mut self.fb_pixels, w, h, panel_x, footer_y, panel_w, 1, palette.border, 255);
                let info = format!(
                    "{}×{} · {format_label} · {} · Zoom: {:.0}%  |  + / - / 0 · drag pan",
                    width,
                    height,
                    format_size_human(*file_size),
                    panel.image_zoom() * 100.0
                );
                self.draw_text_line(w, h, panel_x + 14, footer_y + 7, &info, palette.muted, panel_w.saturating_sub(28));
            }
            PreviewPayload::Pdf {
                cache_id,
                page_count,
                current_page,
                file_size,
                page_raster,
                markdown_lines,
                ..
            } => {
                if panel.render_markdown() {
                    if let Some((pw, ph, rgba)) = page_raster {
                        let (pan_x, pan_y) = panel.image_pan();
                        self.blit_rgba_viewport(
                            *cache_id,
                            w,
                            h,
                            rgba,
                            *pw as usize,
                            *ph as usize,
                            body_x,
                            body_y,
                            body_w,
                            body_h,
                            panel.image_zoom(),
                            pan_x,
                            pan_y,
                        );
                        let footer_y = h.saturating_sub(footer_h);
                        fill_rect(&mut self.fb_pixels, w, h, panel_x, footer_y, panel_w, 1, palette.border, 255);
                        let info = format!(
                            "Page {current_page}/{page_count} · {} · Zoom: {:.0}%  |  ←/→ page · Alt+M text · +/-/0",
                            format_size_human(*file_size),
                            panel.image_zoom() * 100.0
                        );
                        self.draw_text_line(w, h, panel_x + 14, footer_y + 7, &info, palette.muted, panel_w.saturating_sub(28));
                    } else {
                        let rect = PanelRect {
                            fb_w: w,
                            fb_h: h,
                            x: body_x,
                            y: body_y,
                            w: body_w,
                            h: body_h,
                        };
                        max_scroll_line = self.draw_markdown_body(
                            rect,
                            palette,
                            markdown_lines,
                            panel.content_version(),
                            panel.scroll_line(),
                            panel.word_wrap(),
                        );
                    }
                } else {
                    let rect = PanelRect {
                        fb_w: w,
                        fb_h: h,
                        x: body_x,
                        y: body_y,
                        w: body_w,
                        h: body_h,
                    };
                    max_scroll_line = self.draw_markdown_body(
                        rect,
                        palette,
                        markdown_lines,
                        panel.content_version(),
                        panel.scroll_line(),
                        panel.word_wrap(),
                    );
                }
            }
            PreviewPayload::Svg {
                cache_id,
                raster,
                source_lines,
                ..
            } => {
                if panel.render_markdown() {
                    if let Some((rw, rh, rgba)) = raster {
                        let (pan_x, pan_y) = panel.image_pan();
                        self.blit_rgba_viewport(
                            *cache_id,
                            w,
                            h,
                            rgba,
                            *rw as usize,
                            *rh as usize,
                            body_x,
                            body_y,
                            body_w,
                            body_h,
                            panel.image_zoom(),
                            pan_x,
                            pan_y,
                        );
                        let footer_y = h.saturating_sub(footer_h);
                        fill_rect(&mut self.fb_pixels, w, h, panel_x, footer_y, panel_w, 1, palette.border, 255);
                        let info = format!(
                            "SVG ({rw}×{rh}) · Zoom: {:.0}%  |  + / - / 0 · drag pan · Alt+M XML",
                            panel.image_zoom() * 100.0
                        );
                        self.draw_text_line(w, h, panel_x + 14, footer_y + 7, &info, palette.muted, panel_w.saturating_sub(28));
                    } else {
                        self.draw_text_line(
                            w,
                            h,
                            body_x,
                            body_y,
                            "Install rsvg-convert (librsvg) for SVG visual preview. Showing XML source:",
                            palette.muted,
                            body_w,
                        );
                        let start_y = body_y + self.cell_h + 6;
                        let max_visible = (body_h.saturating_sub(self.cell_h + 6) / self.cell_h.max(1)).max(1);
                        max_scroll_line = source_lines.len().saturating_sub(max_visible);
                        let start = panel.scroll_line().min(max_scroll_line);
                        for (row_i, line) in source_lines.iter().skip(start).take(max_visible).enumerate() {
                            let y = start_y + row_i * self.cell_h;
                            let mut rendered = SvRenderedLine {
                                y_start: y,
                                y_end: y + self.cell_h,
                                text: String::new(),
                                char_bounds: Vec::new(),
                            };
                            let mut x = body_x;
                            let limit = body_x.saturating_add(body_w);
                            for span in highlight_line(SyntaxLang::Html, line, palette) {
                                for ch in span.text.chars() {
                                    if x + self.cell_w > limit {
                                        break;
                                    }
                                    if ch != ' ' {
                                        self.draw_cell_char(w, h, x, y, ch, span.color, span.bold, false);
                                    }
                                    rendered.text.push(ch);
                                    rendered.char_bounds.push((x, x + self.cell_w));
                                    x += self.cell_w;
                                }
                            }
                            self.sv_rendered_lines.push(rendered);
                        }
                    }
                } else {
                    let gutter_chars = 5;
                    let max_visible = (body_h / self.cell_h.max(1)).max(1);
                    max_scroll_line = source_lines.len().saturating_sub(max_visible);
                    let start = panel.scroll_line().min(max_scroll_line);
                    let text_max_w = body_w.saturating_sub((gutter_chars + 1) * self.cell_w);
                    for (row_i, line) in source_lines.iter().skip(start).take(max_visible).enumerate() {
                        let y = body_y + row_i * self.cell_h;
                        let num = format!("{:>4}", start + row_i + 1);
                        self.draw_text_line(w, h, body_x, y, &num, palette.muted, gutter_chars * self.cell_w);
                        let text_x = body_x + (gutter_chars + 1) * self.cell_w;
                        let mut rendered = SvRenderedLine {
                            y_start: y,
                            y_end: y + self.cell_h,
                            text: String::new(),
                            char_bounds: Vec::new(),
                        };
                        let mut x = text_x;
                        let limit = text_x.saturating_add(text_max_w);
                        for span in highlight_line(SyntaxLang::Html, line, palette) {
                            for ch in span.text.chars() {
                                if x + self.cell_w > limit {
                                    break;
                                }
                                if ch != ' ' {
                                    self.draw_cell_char(w, h, x, y, ch, span.color, span.bold, false);
                                }
                                rendered.text.push(ch);
                                rendered.char_bounds.push((x, x + self.cell_w));
                                x += self.cell_w;
                            }
                        }
                        self.sv_rendered_lines.push(rendered);
                    }
                }
            }
            PreviewPayload::Video {
                cache_id, poster, ..
            } => {
                if let Some((pw, ph, rgba)) = poster {
                    self.blit_rgba_lanczos(
                        *cache_id,
                        w,
                        h,
                        rgba,
                        *pw as usize,
                        *ph as usize,
                        body_x as isize,
                        body_y as isize,
                        body_w,
                        body_h.saturating_sub(self.cell_h * 2),
                        false,
                    );
                } else {
                    self.draw_text_line(
                        w,
                        h,
                        body_x,
                        body_y,
                        "Install ffmpeg to extract video frames for preview.",
                        palette.muted,
                        body_w,
                    );
                }
            }
        }

        // Draw internal sv search bar (/) at the bottom of the panel
        if has_search_bar {
            let footer_y = h.saturating_sub(footer_h);
            fill_rect(&mut self.fb_pixels, w, h, panel_x + 2, footer_y, panel_w.saturating_sub(2), footer_h, palette.bg, 235);
            fill_rect(&mut self.fb_pixels, w, h, panel_x + 2, footer_y, panel_w.saturating_sub(2), 1, palette.accent, 220);
            let matches = panel.search_matches();
            let count_str = if matches.is_empty() {
                "0/0".to_string()
            } else {
                format!("{}/{}", panel.search_active_idx() + 1, matches.len())
            };
            let cursor = if panel.is_search_open() { "_" } else { "" };
            let prompt = format!("/{}{cursor}", panel.search_query());
            let count_w = (count_str.len() + 2) * self.cell_w;
            self.draw_text_line(
                w,
                h,
                panel_x + 14,
                footer_y + 7,
                &prompt,
                palette.fg,
                panel_w.saturating_sub(count_w + 32),
            );
            self.draw_text_line(
                w,
                h,
                panel_x + panel_w.saturating_sub(count_w + 10),
                footer_y + 7,
                &count_str,
                palette.accent,
                count_w,
            );
        }

        // Draw selection highlight overlay over selected character bounds in sv panel
        if let Some(sel) = selection {
            if sel.target == SelectionTarget::SvPanel && !self.sv_rendered_lines.is_empty() {
                let (start, end) = sel.ordered();
                let last_row = end.row.min(self.sv_rendered_lines.len().saturating_sub(1));
                if start.row <= last_row {
                    for (r, line) in self
                        .sv_rendered_lines
                        .iter()
                        .enumerate()
                        .take(last_row + 1)
                        .skip(start.row)
                    {
                        if line.char_bounds.is_empty() {
                            continue;
                        }
                        let c0 = if r == start.row {
                            start.col.min(line.char_bounds.len().saturating_sub(1))
                        } else {
                            0
                        };
                        let c1 = if r == last_row {
                            end.col.min(line.char_bounds.len().saturating_sub(1))
                        } else {
                            line.char_bounds.len().saturating_sub(1)
                        };
                        if c0 <= c1 {
                            let x0 = line.char_bounds[c0].0;
                            let x1 = line.char_bounds[c1].1;
                            let sel_w = x1.saturating_sub(x0);
                            let sel_h = line.y_end.saturating_sub(line.y_start);
                            if sel_w > 0 && sel_h > 0 {
                                fill_rect(
                                    &mut self.fb_pixels,
                                    w,
                                    h,
                                    x0,
                                    line.y_start,
                                    sel_w,
                                    sel_h,
                                    palette.accent,
                                    90,
                                );
                            }
                        }
                    }
                }
            }
        }

        max_scroll_line
    }

    pub(super) fn draw_search_overlay(
        &mut self,
        w: usize,
        h: usize,
        palette: &ThemePalette,
        search: SearchOverlayState<'_>,
        blur_radius: usize,
    ) {
        let bar_w = 380usize.min(w.saturating_sub(24));
        let bar_h = (self.cell_h + 14).max(32);
        let bar_x = w.saturating_sub(bar_w + 14);
        let bar_y = 12usize;

        if blur_radius > 0 && bar_w > 4 {
            blur_region(&mut self.fb_pixels, w, h, bar_x, bar_y, bar_w, bar_h, blur_radius.min(12));
        }

        let bar_alpha = if blur_radius > 0 { 226 } else { 248 };
        fill_rect(&mut self.fb_pixels, w, h, bar_x, bar_y, bar_w, bar_h, palette.panel_bg, bar_alpha);
        fill_rect(&mut self.fb_pixels, w, h, bar_x, bar_y, bar_w, 2, palette.accent, 240);
        fill_rect(&mut self.fb_pixels, w, h, bar_x, bar_y + bar_h.saturating_sub(1), bar_w, 1, palette.border, 255);
        fill_rect(&mut self.fb_pixels, w, h, bar_x, bar_y, 1, bar_h, palette.border, 255);
        fill_rect(&mut self.fb_pixels, w, h, bar_x + bar_w.saturating_sub(1), bar_y, 1, bar_h, palette.border, 255);

        let count_str = if search.matches.is_empty() {
            "0/0".to_string()
        } else {
            format!("{}/{}", search.active_idx + 1, search.matches.len())
        };
        let prompt = format!("Find: {}_", search.query);
        let count_w = (count_str.len() + 2) * self.cell_w;
        self.draw_text_line(
            w,
            h,
            bar_x + 10,
            bar_y + 7,
            &prompt,
            palette.fg,
            bar_w.saturating_sub(count_w + 18),
        );
        self.draw_text_line(
            w,
            h,
            bar_x + bar_w.saturating_sub(count_w + 4),
            bar_y + 7,
            &count_str,
            palette.accent,
            count_w,
        );
    }

    pub(super) fn draw_hints_overlay(
        &mut self,
        w: usize,
        h: usize,
        pad: usize,
        palette: &ThemePalette,
        hints_state: HintsOverlayState<'_>,
        blur_radius: usize,
    ) {
        let mut active_count = 0usize;
        for hint in hints_state.hints {
            let matches_prefix = hint.label.starts_with(hints_state.input);
            if matches_prefix {
                active_count += 1;
            }
            let x0 = pad + hint.col_start * self.cell_w;
            let y0 = pad + hint.vis_row * self.cell_h;
            if x0 >= w || y0 >= h {
                continue;
            }
            let span_cols = hint.col_end.saturating_sub(hint.col_start) + 1;
            let span_w = (span_cols * self.cell_w).min(w.saturating_sub(x0));
            if matches_prefix {
                fill_rect(
                    &mut self.fb_pixels,
                    w,
                    h,
                    x0,
                    y0,
                    span_w,
                    self.cell_h,
                    palette.accent,
                    48,
                );
                let uy = (y0 + self.cell_h.saturating_sub(1)).min(h.saturating_sub(1));
                fill_rect(&mut self.fb_pixels, w, h, x0, uy, span_w, 1, palette.accent, 220);
            }

            let badge_chars = hint.label.chars().count().max(1);
            let badge_w = (badge_chars * self.cell_w + 8).min(w.saturating_sub(x0));
            let badge_h = self.cell_h;
            let (badge_bg, badge_fg, badge_alpha) = if matches_prefix {
                (palette.ansi[3], palette.panel_bg, 248)
            } else {
                (palette.border, palette.muted, 150)
            };
            fill_rect(&mut self.fb_pixels, w, h, x0, y0, badge_w, badge_h, badge_bg, badge_alpha);
            let mut bx = x0 + 4;
            for ch in hint.label.chars() {
                if bx + self.cell_w > x0 + badge_w {
                    break;
                }
                self.draw_cell_char(w, h, bx, y0, ch.to_ascii_uppercase(), badge_fg, true, false);
                bx += self.cell_w;
            }
        }

        // Bottom compact status bar for Quick Hints
        let bar_h = (self.cell_h + 14).max(30);
        let bar_w = 540usize.min(w.saturating_sub(24));
        let bar_x = (w.saturating_sub(bar_w)) / 2;
        let bar_y = h.saturating_sub(bar_h + 14);
        if blur_radius > 0 && bar_w > 4 {
            blur_region(&mut self.fb_pixels, w, h, bar_x, bar_y, bar_w, bar_h, blur_radius.min(12));
        }
        fill_rect(
            &mut self.fb_pixels,
            w,
            h,
            bar_x,
            bar_y,
            bar_w,
            bar_h,
            palette.panel_bg,
            238,
        );
        fill_rect(&mut self.fb_pixels, w, h, bar_x, bar_y, bar_w, 2, palette.ansi[3], 240);
        fill_rect(&mut self.fb_pixels, w, h, bar_x, bar_y + bar_h.saturating_sub(1), bar_w, 1, palette.border, 255);
        let mode_label = if hints_state.copy_mode { "COPY" } else { "OPEN" };
        let status = if hints_state.hints.is_empty() {
            "Quick Hints: no URLs, file paths, or git SHAs visible  |  ESC".to_string()
        } else {
            format!(
                "Hints [{mode_label}]: {}_  ({active_count})  |  Tab: toggle Copy  |  ESC",
                hints_state.input.to_ascii_uppercase()
            )
        };
        self.draw_text_line(
            w,
            h,
            bar_x + 12,
            bar_y + 7,
            &status,
            palette.fg,
            bar_w.saturating_sub(24),
        );
    }

    pub(super) fn draw_clipboard_overlay(
        &mut self,
        w: usize,
        h: usize,
        palette: &ThemePalette,
        clipboard: &ClipboardManager,
        blur_radius: usize,
    ) {
        fill_rect(&mut self.fb_pixels, w, h, 0, 0, w, h, [4, 7, 13], 150);

        let modal_w = (w.saturating_sub(64)).clamp(340, 680).min(w);
        let modal_h = (h.saturating_sub(64)).clamp(240, 460).min(h);
        let modal_x = (w.saturating_sub(modal_w)) / 2;
        let modal_y = (h.saturating_sub(modal_h)) / 2;

        if blur_radius > 0 && modal_w > 4 {
            blur_region(&mut self.fb_pixels, w, h, modal_x, modal_y, modal_w, modal_h, blur_radius);
        }

        let modal_alpha = if blur_radius > 0 { 228 } else { 250 };
        fill_rect(&mut self.fb_pixels, w, h, modal_x, modal_y, modal_w, modal_h, palette.panel_bg, modal_alpha);
        fill_rect(&mut self.fb_pixels, w, h, modal_x, modal_y, modal_w, 2, palette.accent, 235);
        fill_rect(&mut self.fb_pixels, w, h, modal_x, modal_y + modal_h.saturating_sub(1), modal_w, 1, palette.border, 255);
        fill_rect(&mut self.fb_pixels, w, h, modal_x, modal_y, 1, modal_h, palette.border, 255);
        fill_rect(&mut self.fb_pixels, w, h, modal_x + modal_w.saturating_sub(1), modal_y, 1, modal_h, palette.border, 255);

        let header_h = (self.cell_h + 14).max(32);
        let filter_h = (self.cell_h + 12).max(28);
        let footer_h = (self.cell_h + 14).max(30);
        let visible_indices = clipboard.filtered_indices();
        let entries = clipboard.entries();

        let title = format!(
            "Clipboard History ({}/{})  —  Ctrl+Super+V",
            visible_indices.len(),
            entries.len()
        );
        self.draw_text_line(
            w,
            h,
            modal_x + 14,
            modal_y + 8,
            &title,
            palette.accent,
            modal_w.saturating_sub(28),
        );
        fill_rect(&mut self.fb_pixels, w, h, modal_x, modal_y + header_h, modal_w, 1, palette.border, 255);

        // Live search filter bar
        let filter_y = modal_y + header_h + 1;
        fill_rect(&mut self.fb_pixels, w, h, modal_x + 1, filter_y, modal_w.saturating_sub(2), filter_h, palette.bg, 140);
        let filter_str = clipboard.filter();
        let (filter_label, filter_color) = if filter_str.is_empty() {
            ("Filter: type to search snippets...".to_string(), palette.muted)
        } else {
            (format!("Filter: {filter_str}_"), palette.fg)
        };
        self.draw_text_line(
            w,
            h,
            modal_x + 14,
            filter_y + 6,
            &filter_label,
            filter_color,
            modal_w.saturating_sub(28),
        );
        fill_rect(&mut self.fb_pixels, w, h, modal_x, filter_y + filter_h, modal_w, 1, palette.border, 255);

        let list_x = modal_x + 10;
        let list_y = filter_y + filter_h + 6;
        let list_w = modal_w.saturating_sub(20);
        let list_h = modal_h.saturating_sub(header_h + filter_h + footer_h + 14);
        let row_h = (self.cell_h + 10).max(26);

        if visible_indices.is_empty() {
            let empty_msg = if entries.is_empty() {
                "History is empty. Select text and press Ctrl+Shift+C."
            } else {
                "No snippets match your filter."
            };
            self.draw_text_line(
                w,
                h,
                list_x + 8,
                list_y + 8,
                empty_msg,
                palette.muted,
                list_w.saturating_sub(16),
            );
        } else {
            let max_visible = (list_h / row_h).max(1);
            let selected = clipboard.selected().min(visible_indices.len().saturating_sub(1));
            let start = if selected >= max_visible {
                selected + 1 - max_visible
            } else {
                0
            };

            for (vis_offset, &real_idx) in visible_indices.iter().skip(start).take(max_visible).enumerate() {
                let vis_idx = start + vis_offset;
                let entry = &entries[real_idx];
                let ry = list_y + vis_offset * row_h;
                let is_sel = vis_idx == selected;
                if is_sel {
                    fill_rect(&mut self.fb_pixels, w, h, list_x, ry, list_w, row_h.saturating_sub(2), palette.accent, 65);
                    fill_rect(&mut self.fb_pixels, w, h, list_x, ry, 3, row_h.saturating_sub(2), palette.accent, 235);
                } else {
                    fill_rect(&mut self.fb_pixels, w, h, list_x, ry, list_w, row_h.saturating_sub(2), palette.bg, 90);
                }
                self.clipboard_row_rects
                    .push((list_x, ry, list_w, row_h.saturating_sub(2), vis_idx));

                let mut text_x = list_x + 10;
                if entry.pinned {
                    self.draw_text_line(
                        w,
                        h,
                        text_x,
                        ry + 4,
                        "[PIN]",
                        palette.ansi[3],
                        self.cell_w * 6,
                    );
                    text_x += self.cell_w * 6;
                } else {
                    let badge = if vis_idx < 9 {
                        format!("{}.", vis_idx + 1)
                    } else {
                        "· ".to_string()
                    };
                    self.draw_text_line(
                        w,
                        h,
                        text_x,
                        ry + 4,
                        &badge,
                        palette.accent,
                        self.cell_w * 3,
                    );
                    text_x += self.cell_w * 3;
                }

                let single_line: String = entry
                    .text
                    .chars()
                    .take(160)
                    .map(|c| match c {
                        '\n' => '↵',
                        '\r' => ' ',
                        '\t' => ' ',
                        other => other,
                    })
                    .collect();
                self.draw_text_line(
                    w,
                    h,
                    text_x,
                    ry + 4,
                    &single_line,
                    if is_sel { palette.ansi[15] } else { palette.fg },
                    list_w.saturating_sub(text_x.saturating_sub(list_x) + 8),
                );
            }
        }

        let footer_y = modal_y + modal_h.saturating_sub(footer_h);
        fill_rect(&mut self.fb_pixels, w, h, modal_x, footer_y, modal_w, 1, palette.border, 255);
        self.draw_text_line(
            w,
            h,
            modal_x + 14,
            footer_y + 7,
            "Type filter · ↑/↓ · Enter / Alt+1-9 paste · Tab pin · Del · ESC",
            palette.muted,
            modal_w.saturating_sub(28),
        );
    }

    pub(super) fn draw_dir_tree_overlay(
        &mut self,
        w: usize,
        h: usize,
        palette: &ThemePalette,
        dir_tree: &DirTreePanel,
        blur_radius: usize,
    ) {
        let panel_w = (dir_tree.panel_width(w as f32).round() as usize).min(w);
        self.dir_tree_panel_w = panel_w;

        if blur_radius > 0 && panel_w > 4 {
            blur_region(&mut self.fb_pixels, w, h, 0, 0, panel_w, h, blur_radius);
        }

        // Drawer surface and crisp right accent border
        let drawer_alpha = if blur_radius > 0 { 224 } else { 248 };
        fill_rect(&mut self.fb_pixels, w, h, 0, 0, panel_w, h, palette.panel_bg, drawer_alpha);
        fill_rect(
            &mut self.fb_pixels,
            w,
            h,
            panel_w.saturating_sub(2),
            0,
            2,
            h,
            palette.accent,
            215,
        );

        let header_h = (self.cell_h * 2 + 18).max(48);
        let footer_h = (self.cell_h + 14).max(30);

        let header_title = if dir_tree.show_hidden() {
            "Folders [.*]  —  Ctrl+Super+D"
        } else {
            "Folders  —  Ctrl+Super+D"
        };
        self.draw_text_line(
            w,
            h,
            14,
            8,
            header_title,
            palette.accent,
            panel_w.saturating_sub(28),
        );
        let root_str = dir_tree.display_root();
        self.draw_text_line(
            w,
            h,
            14,
            8 + self.cell_h + 2,
            &root_str,
            palette.muted,
            panel_w.saturating_sub(28),
        );
        fill_rect(&mut self.fb_pixels, w, h, 0, header_h, panel_w, 1, palette.border, 255);

        let list_y = header_h + 6;
        let list_h = h.saturating_sub(header_h + footer_h + 12);
        let row_h = (self.cell_h + 8).max(24);
        let entries = dir_tree.entries();

        if entries.is_empty() {
            self.draw_text_line(
                w,
                h,
                14,
                list_y + 8,
                "(No subdirectories)",
                palette.muted,
                panel_w.saturating_sub(28),
            );
        } else {
            let max_visible = (list_h / row_h).max(1);
            let selected = dir_tree.selected().min(entries.len().saturating_sub(1));
            let start = if selected >= max_visible {
                selected + 1 - max_visible
            } else {
                0
            };

            for (vis_offset, entry) in entries.iter().skip(start).take(max_visible).enumerate() {
                let idx = start + vis_offset;
                let ry = list_y + vis_offset * row_h;
                let is_sel = idx == selected;
                let is_active_cwd = !entry.is_parent && entry.path == dir_tree.active_cwd();

                if is_sel {
                    fill_rect(
                        &mut self.fb_pixels,
                        w,
                        h,
                        6,
                        ry,
                        panel_w.saturating_sub(14),
                        row_h.saturating_sub(2),
                        palette.accent,
                        65,
                    );
                    fill_rect(
                        &mut self.fb_pixels,
                        w,
                        h,
                        6,
                        ry,
                        3,
                        row_h.saturating_sub(2),
                        palette.accent,
                        235,
                    );
                }

                let indent_px = 14 + entry.depth * (self.cell_w * 2);
                let toggle_end_x = if !entry.is_parent && entry.has_children {
                    indent_px + self.cell_w * 2
                } else {
                    0
                };
                self.dir_tree_row_rects.push((
                    6,
                    ry,
                    panel_w.saturating_sub(14),
                    row_h.saturating_sub(2),
                    toggle_end_x,
                    idx,
                ));

                let prefix = if entry.is_parent {
                    "↑ "
                } else if entry.has_children {
                    if entry.expanded { "▾ " } else { "▸ " }
                } else {
                    "· "
                };
                let prefix_color = if is_sel { palette.accent } else { palette.muted };
                self.draw_text_line(
                    w,
                    h,
                    indent_px,
                    ry + 4,
                    prefix,
                    prefix_color,
                    self.cell_w * 2 + 4,
                );

                let label_x = indent_px + self.cell_w * 2;
                let label = if entry.is_parent {
                    "..".to_string()
                } else if is_active_cwd {
                    format!("{}/  ●", entry.name)
                } else {
                    format!("{}/", entry.name)
                };
                let label_color = if is_active_cwd {
                    palette.ansi[2]
                } else if is_sel {
                    palette.ansi[15]
                } else {
                    palette.fg
                };
                self.draw_text_line(
                    w,
                    h,
                    label_x,
                    ry + 4,
                    &label,
                    label_color,
                    panel_w.saturating_sub(label_x + 12),
                );
            }
        }

        let footer_y = h.saturating_sub(footer_h);
        fill_rect(&mut self.fb_pixels, w, h, 0, footer_y, panel_w, 1, palette.border, 255);
        self.draw_text_line(
            w,
            h,
            12,
            footer_y + 7,
            "Enter cd · ←/→ fold · Bksp up · . hidden · Esc",
            palette.muted,
            panel_w.saturating_sub(24),
        );
    }
}
