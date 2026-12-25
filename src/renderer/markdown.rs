use super::font::ScaledTextStyle;
use super::geom::fill_rect;
use super::overlays::SvRenderedLine;
use super::Renderer;
use crate::config::ThemePalette;

#[derive(Copy, Clone)]
pub(super) struct PanelRect {
    pub(super) fb_w: usize,
    pub(super) fb_h: usize,
    pub(super) x: usize,
    pub(super) y: usize,
    pub(super) w: usize,
    pub(super) h: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MdSpan {
    pub(super) text: String,
    pub(super) bold: bool,
    pub(super) italic: bool,
    pub(super) code: bool,
    pub(super) link: bool,
    pub(super) url: Option<String>,
    pub(super) strike: bool,
}

impl MdSpan {
    fn plain(text: String) -> Self {
        Self {
            text,
            bold: false,
            italic: false,
            code: false,
            link: false,
            url: None,
            strike: false,
        }
    }
}

pub(super) enum MdVisualRow {
    Blank {
        height: usize,
    },
    Rule,
    Heading {
        level: u8,
        spans: Vec<MdSpan>,
        is_last_line: bool,
    },
    Paragraph {
        spans: Vec<MdSpan>,
    },
    Quote {
        spans: Vec<MdSpan>,
    },
    ListItem {
        prefix: String,
        spans: Vec<MdSpan>,
        is_first_line: bool,
    },
    CodeLine {
        text: String,
    },
    TableRow {
        cells: Vec<String>,
        col_widths: Vec<usize>,
        is_header: bool,
        row_idx: usize,
    },
}

impl Renderer {
    pub(super) fn draw_markdown_body(
        &mut self,
        rect: PanelRect,
        palette: &ThemePalette,
        lines: &[String],
        content_version: u64,
        scroll_line: usize,
        word_wrap: bool,
    ) -> usize {
        let cache_key = (
            content_version,
            rect.w,
            (self.font_px * 10.0).round() as u32,
            word_wrap,
        );
        if self.md_cache_key != Some(cache_key) {
            self.md_cache_rows = build_md_visual_rows(
                lines,
                rect.w,
                self.font_px,
                self.cell_w.max(1),
                self.cell_h.max(1),
                word_wrap,
                |ch, px| self.measure_char_advance(ch, px),
            );
            self.md_cache_key = Some(cache_key);
        }
        if self.md_cache_rows.is_empty() {
            return 0;
        }
        let rows = std::mem::take(&mut self.md_cache_rows);
        let max_scroll = rows.len().saturating_sub(1);
        let start = scroll_line.min(max_scroll);
        let mut y = rect.y;
        let max_y = rect.y.saturating_add(rect.h);

        for row in rows.iter().skip(start) {
            let row_h = md_row_height(row, self.cell_h.max(1));
            if y + row_h > max_y {
                break;
            }
            match row {
                MdVisualRow::Blank { .. } => {}
                MdVisualRow::Rule => {
                    let rule_y = y + row_h / 2;
                    fill_rect(&mut self.fb_pixels, rect.fb_w, rect.fb_h, rect.x, rule_y, rect.w, 1, palette.border, 220);
                }
                MdVisualRow::Heading {
                    level,
                    spans,
                    is_last_line,
                } => {
                    let (scale, color) = match level {
                        1 => (1.55_f32, palette.fg),
                        2 => (1.30_f32, palette.accent),
                        3 => (1.14_f32, palette.ansi[6]),
                        _ => (1.00_f32, palette.muted),
                    };
                    let px = (self.font_px * scale).clamp(11.0, 48.0);
                    let baseline = ((self.baseline as f32) * scale).round() as usize;
                    self.draw_md_spans(
                        rect,
                        rect.x,
                        y + 2,
                        rect.w,
                        spans,
                        ScaledTextStyle {
                            px,
                            baseline,
                            color,
                            bold: true,
                        },
                        palette,
                    );
                    if *is_last_line && *level <= 2 {
                        let line_y = y + row_h.saturating_sub(4);
                        let alpha = if *level == 1 { 210 } else { 125 };
                        fill_rect(&mut self.fb_pixels, rect.fb_w, rect.fb_h, rect.x, line_y, rect.w, 1, palette.border, alpha);
                    }
                }
                MdVisualRow::Paragraph { spans } => {
                    self.draw_md_spans(
                        rect,
                        rect.x,
                        y + 1,
                        rect.w,
                        spans,
                        ScaledTextStyle {
                            px: self.font_px,
                            baseline: self.baseline,
                            color: palette.fg,
                            bold: false,
                        },
                        palette,
                    );
                }
                MdVisualRow::Quote { spans } => {
                    fill_rect(&mut self.fb_pixels, rect.fb_w, rect.fb_h, rect.x, y, rect.w, row_h, palette.border, 40);
                    fill_rect(&mut self.fb_pixels, rect.fb_w, rect.fb_h, rect.x, y, 3, row_h, palette.accent, 210);
                    let inset = 12;
                    self.draw_md_spans(
                        rect,
                        rect.x + inset,
                        y + 1,
                        rect.w.saturating_sub(inset + 6),
                        spans,
                        ScaledTextStyle {
                            px: self.font_px,
                            baseline: self.baseline,
                            color: palette.muted,
                            bold: false,
                        },
                        palette,
                    );
                }
                MdVisualRow::ListItem {
                    prefix,
                    spans,
                    is_first_line,
                } => {
                    let indent = (self.cell_w * 3).max(20);
                    if *is_first_line {
                        self.draw_text_line(rect.fb_w, rect.fb_h, rect.x + 2, y + 1, prefix, palette.accent, indent);
                    }
                    self.draw_md_spans(
                        rect,
                        rect.x + indent,
                        y + 1,
                        rect.w.saturating_sub(indent),
                        spans,
                        ScaledTextStyle {
                            px: self.font_px,
                            baseline: self.baseline,
                            color: palette.fg,
                            bold: false,
                        },
                        palette,
                    );
                }
                MdVisualRow::CodeLine { text } => {
                    fill_rect(&mut self.fb_pixels, rect.fb_w, rect.fb_h, rect.x, y, rect.w, row_h, palette.bg, 210);
                    fill_rect(&mut self.fb_pixels, rect.fb_w, rect.fb_h, rect.x, y, 2, row_h, palette.accent, 150);
                    let start_x = rect.x + 10;
                    let limit = start_x.saturating_add(rect.w.saturating_sub(14));
                    let mut x = start_x;
                    let mut rendered = SvRenderedLine {
                        y_start: y,
                        y_end: y + row_h,
                        text: String::new(),
                        char_bounds: Vec::new(),
                    };
                    for ch in text.chars() {
                        if x + self.cell_w > limit {
                            break;
                        }
                        if ch != ' ' {
                            self.draw_char(rect.fb_w, rect.fb_h, x, y + 1, ch, palette.ansi[2]);
                        }
                        rendered.text.push(ch);
                        rendered.char_bounds.push((x, x + self.cell_w));
                        x += self.cell_w;
                    }
                    self.sv_rendered_lines.push(rendered);
                }
                MdVisualRow::TableRow {
                    cells,
                    col_widths,
                    is_header,
                    row_idx,
                } => {
                    let table_w: usize = col_widths.iter().sum::<usize>().min(rect.w);
                    if *is_header {
                        fill_rect(&mut self.fb_pixels, rect.fb_w, rect.fb_h, rect.x, y, table_w, row_h, palette.accent, 42);
                        fill_rect(&mut self.fb_pixels, rect.fb_w, rect.fb_h, rect.x, y + row_h.saturating_sub(1), table_w, 1, palette.accent, 190);
                    } else if row_idx % 2 == 1 {
                        fill_rect(&mut self.fb_pixels, rect.fb_w, rect.fb_h, rect.x, y, table_w, row_h, palette.bg, 95);
                    }
                    fill_rect(&mut self.fb_pixels, rect.fb_w, rect.fb_h, rect.x, y + row_h.saturating_sub(1), table_w, 1, palette.border, 120);

                    let mut rendered = SvRenderedLine {
                        y_start: y,
                        y_end: y + row_h,
                        text: String::new(),
                        char_bounds: Vec::new(),
                    };
                    let mut col_x = rect.x;
                    let text_color = if *is_header { palette.accent } else { palette.fg };
                    for (ci, col_w) in col_widths.iter().enumerate() {
                        if col_x >= rect.x + rect.w {
                            break;
                        }
                        if ci > 0 {
                            fill_rect(&mut self.fb_pixels, rect.fb_w, rect.fb_h, col_x, y, 1, row_h, palette.border, 140);
                            rendered.text.push('\t');
                            rendered.char_bounds.push((col_x, col_x + 1));
                        }
                        let cell_text = cells.get(ci).map(String::as_str).unwrap_or("");
                        let cell_limit = (col_x + col_w).saturating_sub(6).min(rect.x + rect.w);
                        let mut cx = col_x + 6;
                        for ch in cell_text.chars() {
                            if cx + self.cell_w > cell_limit {
                                break;
                            }
                            if ch != ' ' {
                                self.draw_cell_char(rect.fb_w, rect.fb_h, cx, y + 3, ch, text_color, *is_header, false);
                            }
                            rendered.text.push(ch);
                            rendered.char_bounds.push((cx, cx + self.cell_w));
                            cx += self.cell_w;
                        }
                        col_x = col_x.saturating_add(*col_w);
                    }
                    self.sv_rendered_lines.push(rendered);
                }
            }
            y += row_h;
        }
        self.md_cache_rows = rows;
        max_scroll
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_md_spans(
        &mut self,
        rect: PanelRect,
        start_x: usize,
        y: usize,
        max_w: usize,
        spans: &[MdSpan],
        base: ScaledTextStyle,
        palette: &ThemePalette,
    ) {
        let mut x = start_x;
        let limit = start_x.saturating_add(max_w);
        let line_h = ((base.px * 1.25).ceil() as usize).max(self.cell_h);
        let mut rendered = SvRenderedLine {
            y_start: y.saturating_sub(1),
            y_end: y + line_h,
            text: String::new(),
            char_bounds: Vec::new(),
        };

        for span in spans {
            if x >= limit {
                break;
            }
            let span_start_x = x;
            let span_color = if span.code {
                palette.ansi[6]
            } else if span.link {
                palette.accent
            } else if span.italic {
                palette.ansi[3]
            } else if span.strike {
                palette.muted
            } else {
                base.color
            };
            let span_style = ScaledTextStyle {
                px: if span.code { (base.px * 0.94).max(10.0) } else { base.px },
                baseline: base.baseline,
                color: span_color,
                bold: base.bold || span.bold,
            };

            if span.code {
                let est_w = ((span.text.chars().count() as f32) * (span_style.px * 0.62)).ceil() as usize + 8;
                let pill_w = est_w.min(limit.saturating_sub(x));
                if pill_w > 2 {
                    fill_rect(
                        &mut self.fb_pixels,
                        rect.fb_w,
                        rect.fb_h,
                        x,
                        y.saturating_sub(1),
                        pill_w,
                        line_h.saturating_sub(1).max(12),
                        palette.border,
                        95,
                    );
                }
                x = x.saturating_add(4);
            }

            for ch in span.text.chars() {
                if x >= limit {
                    break;
                }
                let adv = self.draw_char_scaled(rect.fb_w, rect.fb_h, x, y, ch, span_style);
                rendered.text.push(ch);
                rendered.char_bounds.push((x, x.saturating_add(adv)));
                x = x.saturating_add(adv);
            }

            if span.code {
                x = x.saturating_add(4);
            }
            if span.link && x > span_start_x {
                let uw = x.min(limit).saturating_sub(span_start_x);
                fill_rect(
                    &mut self.fb_pixels,
                    rect.fb_w,
                    rect.fb_h,
                    span_start_x,
                    y + base.baseline + 2,
                    uw,
                    1,
                    palette.accent,
                    190,
                );
                if let Some(url) = &span.url {
                    self.sv_link_rects
                        .push((span_start_x, y.saturating_sub(1), uw, line_h, url.clone()));
                }
            }
            if span.strike && x > span_start_x {
                let sw = x.min(limit).saturating_sub(span_start_x);
                fill_rect(
                    &mut self.fb_pixels,
                    rect.fb_w,
                    rect.fb_h,
                    span_start_x,
                    y + (base.baseline / 2) + 2,
                    sw,
                    1,
                    palette.muted,
                    200,
                );
            }
        }
        self.sv_rendered_lines.push(rendered);
    }
}

fn md_row_height(row: &MdVisualRow, base_cell_h: usize) -> usize {
    match row {
        MdVisualRow::Blank { height } => *height,
        MdVisualRow::Rule => base_cell_h.max(12),
        MdVisualRow::Heading {
            level,
            is_last_line,
            ..
        } => {
            let scale = match level {
                1 => 1.65_f32,
                2 => 1.40_f32,
                3 => 1.24_f32,
                _ => 1.12_f32,
            };
            let extra = if *is_last_line {
                match level {
                    1 => 10,
                    2 => 8,
                    _ => 4,
                }
            } else {
                2
            };
            (((base_cell_h as f32) * scale).ceil() as usize) + extra
        }
        MdVisualRow::Paragraph { .. }
        | MdVisualRow::Quote { .. }
        | MdVisualRow::ListItem { .. } => base_cell_h + 5,
        MdVisualRow::CodeLine { .. } => base_cell_h + 2,
        MdVisualRow::TableRow { .. } => base_cell_h + 6,
    }
}

#[allow(clippy::collapsible_if)]
fn parse_md_inline(input: &str) -> Vec<MdSpan> {
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut i = 0;
    let mut out: Vec<MdSpan> = Vec::new();
    let mut buf = String::new();

    let flush_plain = |buf: &mut String, out: &mut Vec<MdSpan>| {
        if !buf.is_empty() {
            out.push(MdSpan::plain(std::mem::take(buf)));
        }
    };

    while i < len {
        // Inline code: `...`
        if chars[i] == '`' {
            if let Some(end) = chars[i + 1..].iter().position(|&c| c == '`') {
                let inner: String = chars[i + 1..i + 1 + end].iter().collect();
                if !inner.is_empty() {
                    flush_plain(&mut buf, &mut out);
                    out.push(MdSpan {
                        text: inner,
                        code: true,
                        ..MdSpan::plain(String::new())
                    });
                    i += end + 2;
                    continue;
                }
            }
        }

        // Bold: **...** or __...__
        if i + 1 < len && ((chars[i] == '*' && chars[i + 1] == '*') || (chars[i] == '_' && chars[i + 1] == '_')) {
            let delim = chars[i];
            let mut j = i + 2;
            let mut found = None;
            while j + 1 < len {
                if chars[j] == delim && chars[j + 1] == delim {
                    found = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(end) = found {
                let inner: String = chars[i + 2..end].iter().collect();
                if !inner.is_empty() {
                    flush_plain(&mut buf, &mut out);
                    out.push(MdSpan {
                        text: inner,
                        bold: true,
                        ..MdSpan::plain(String::new())
                    });
                    i = end + 2;
                    continue;
                }
            }
        }

        // Strikethrough: ~~...~~
        if i + 1 < len && chars[i] == '~' && chars[i + 1] == '~' {
            let mut j = i + 2;
            let mut found = None;
            while j + 1 < len {
                if chars[j] == '~' && chars[j + 1] == '~' {
                    found = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(end) = found {
                let inner: String = chars[i + 2..end].iter().collect();
                if !inner.is_empty() {
                    flush_plain(&mut buf, &mut out);
                    out.push(MdSpan {
                        text: inner,
                        strike: true,
                        ..MdSpan::plain(String::new())
                    });
                    i = end + 2;
                    continue;
                }
            }
        }

        // Markdown link: [label](url)
        if chars[i] == '[' {
            if let Some(rel_close_b) = chars[i + 1..].iter().position(|&c| c == ']') {
                let close_b = i + 1 + rel_close_b;
                if close_b + 1 < len && chars[close_b + 1] == '(' {
                    if let Some(rel_close_p) = chars[close_b + 2..].iter().position(|&c| c == ')') {
                        let close_p = close_b + 2 + rel_close_p;
                        let label: String = chars[i + 1..close_b].iter().collect();
                        let url_raw: String = chars[close_b + 2..close_p].iter().collect();
                        let url_clean = url_raw.trim().to_string();
                        if !label.is_empty() {
                            flush_plain(&mut buf, &mut out);
                            out.push(MdSpan {
                                text: label,
                                link: true,
                                url: (!url_clean.is_empty()).then_some(url_clean),
                                ..MdSpan::plain(String::new())
                            });
                            i = close_p + 1;
                            continue;
                        }
                    }
                }
            }
        }

        // Italic: *...* or _..._
        if chars[i] == '*' || chars[i] == '_' {
            let delim = chars[i];
            if i + 1 < len && chars[i + 1] != ' ' {
                if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == delim) {
                    let end = i + 1 + rel_end;
                    if end > i + 1 && chars[end - 1] != ' ' {
                        let inner: String = chars[i + 1..end].iter().collect();
                        flush_plain(&mut buf, &mut out);
                        out.push(MdSpan {
                            text: inner,
                            italic: true,
                            ..MdSpan::plain(String::new())
                        });
                        i = end + 1;
                        continue;
                    }
                }
            }
        }

        buf.push(chars[i]);
        i += 1;
    }

    flush_plain(&mut buf, &mut out);
    if out.is_empty() {
        out.push(MdSpan::plain(String::new()));
    }
    out
}

fn measure_span_text_px<F>(text: &str, px: f32, is_code: bool, measure: &F) -> usize
where
    F: Fn(char, f32) -> usize,
{
    let effective_px = if is_code { (px * 0.94).max(10.0) } else { px };
    let mut w = 0usize;
    for ch in text.chars() {
        w = w.saturating_add(measure(ch, effective_px));
    }
    if is_code && !text.is_empty() {
        w = w.saturating_add(8);
    }
    w
}

fn wrap_md_spans_px<F>(
    spans: &[MdSpan],
    max_px: usize,
    base_px: f32,
    word_wrap: bool,
    measure: &F,
) -> Vec<Vec<MdSpan>>
where
    F: Fn(char, f32) -> usize,
{
    if !word_wrap {
        return vec![spans.to_vec()];
    }

    let limit = max_px.max(48);
    let mut lines: Vec<Vec<MdSpan>> = Vec::new();
    let mut current: Vec<MdSpan> = Vec::new();
    let mut line_px = 0usize;

    for span in spans {
        if span.code {
            // Keep inline code pills intact when possible; split only if wider than the line
            let pill_px = measure_span_text_px(&span.text, base_px, true, measure);
            if line_px > 0 && line_px + pill_px > limit {
                lines.push(std::mem::take(&mut current));
                line_px = 0;
            }
            if pill_px <= limit {
                line_px = line_px.saturating_add(pill_px);
                current.push(span.clone());
            } else {
                let eff_px = (base_px * 0.94).max(10.0);
                let mut buf = String::new();
                let mut buf_px = 8usize;
                for ch in span.text.chars() {
                    let cw = measure(ch, eff_px);
                    if !buf.is_empty() && line_px + buf_px + cw > limit {
                        let mut piece = span.clone();
                        piece.text = std::mem::take(&mut buf);
                        current.push(piece);
                        lines.push(std::mem::take(&mut current));
                        line_px = 0;
                        buf_px = 8;
                    }
                    buf.push(ch);
                    buf_px = buf_px.saturating_add(cw);
                }
                if !buf.is_empty() {
                    let mut piece = span.clone();
                    piece.text = buf;
                    line_px = line_px.saturating_add(buf_px);
                    current.push(piece);
                }
            }
            continue;
        }

        let mut token = String::new();
        let push_token =
            |tok: &str, lines: &mut Vec<Vec<MdSpan>>, current: &mut Vec<MdSpan>, line_px: &mut usize| {
                if tok.is_empty() {
                    return;
                }
                let tok_px = measure_span_text_px(tok, base_px, false, measure);
                if *line_px > 0 && *line_px + tok_px > limit && tok != " " {
                    lines.push(std::mem::take(current));
                    *line_px = 0;
                }
                if *line_px == 0 && tok == " " {
                    return;
                }
                if tok_px > limit {
                    let mut chunk = String::new();
                    let mut chunk_px = 0usize;
                    for ch in tok.chars() {
                        let cw = measure(ch, base_px);
                        if !chunk.is_empty() && *line_px + chunk_px + cw > limit {
                            let mut piece = span.clone();
                            piece.text = std::mem::take(&mut chunk);
                            current.push(piece);
                            lines.push(std::mem::take(current));
                            *line_px = 0;
                            chunk_px = 0;
                        }
                        chunk.push(ch);
                        chunk_px = chunk_px.saturating_add(cw);
                    }
                    if !chunk.is_empty() {
                        let mut piece = span.clone();
                        piece.text = chunk;
                        *line_px = line_px.saturating_add(chunk_px);
                        current.push(piece);
                    }
                } else {
                    let mut piece = span.clone();
                    piece.text = tok.to_string();
                    *line_px = line_px.saturating_add(tok_px);
                    current.push(piece);
                }
            };

        for ch in span.text.chars() {
            if ch == ' ' {
                if !token.is_empty() {
                    push_token(&token, &mut lines, &mut current, &mut line_px);
                    token.clear();
                }
                push_token(" ", &mut lines, &mut current, &mut line_px);
            } else {
                token.push(ch);
            }
        }
        if !token.is_empty() {
            push_token(&token, &mut lines, &mut current, &mut line_px);
        }
    }

    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

fn is_md_horizontal_rule(trimmed: &str) -> bool {
    if trimmed.len() < 3 {
        return false;
    }
    let first = match trimmed.chars().next() {
        Some(c @ ('-' | '*' | '_')) => c,
        _ => return false,
    };
    let count = trimmed.chars().filter(|&c| c == first).count();
    count >= 3 && trimmed.chars().all(|c| c == first || c == ' ')
}

fn parse_ordered_list_item(trimmed: &str) -> Option<(String, &str)> {
    let dot_pos = trimmed.find(". ")?;
    if dot_pos == 0 || dot_pos > 4 {
        return None;
    }
    let prefix_num = &trimmed[..dot_pos];
    if !prefix_num.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((format!("{prefix_num}."), trimmed[dot_pos + 2..].trim()))
}

fn is_gfm_table_line(trimmed: &str) -> bool {
    trimmed.starts_with('|') && trimmed.ends_with('|') && trimmed.len() >= 3
}

fn is_gfm_table_separator(trimmed: &str) -> bool {
    is_gfm_table_line(trimmed)
        && trimmed
            .chars()
            .all(|c| matches!(c, '|' | '-' | ':' | ' '))
        && trimmed.contains('-')
}

fn split_gfm_table_cells(trimmed: &str) -> Vec<String> {
    let inner = trimmed
        .strip_prefix('|')
        .unwrap_or(trimmed)
        .strip_suffix('|')
        .unwrap_or(trimmed);
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut esc = false;
    for ch in inner.chars() {
        if esc {
            cur.push(ch);
            esc = false;
        } else if ch == '\\' {
            esc = true;
        } else if ch == '|' {
            cells.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    cells.push(cur.trim().to_string());
    cells
}

#[allow(clippy::too_many_arguments)]
fn build_md_visual_rows<F>(
    lines: &[String],
    body_w: usize,
    base_font_px: f32,
    base_cell_w: usize,
    base_cell_h: usize,
    word_wrap: bool,
    measure: F,
) -> Vec<MdVisualRow>
where
    F: Fn(char, f32) -> usize,
{
    let mut rows: Vec<MdVisualRow> = Vec::new();
    let mut in_code_fence = false;
    let safe_w = body_w.saturating_sub(6).max(48);
    let code_max_chars = (body_w.saturating_sub(16) / base_cell_w.max(1)).max(8);
    let list_indent = (base_cell_w * 3).max(20);

    let mut line_idx = 0usize;
    while line_idx < lines.len() {
        let raw = &lines[line_idx];
        let trimmed = raw.trim();

        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
            rows.push(MdVisualRow::Blank {
                height: (base_cell_h / 3).max(4),
            });
            line_idx += 1;
            continue;
        }

        if in_code_fence {
            if word_wrap && raw.chars().count() > code_max_chars {
                let chars: Vec<char> = raw.chars().collect();
                for chunk in chars.chunks(code_max_chars) {
                    rows.push(MdVisualRow::CodeLine {
                        text: chunk.iter().collect(),
                    });
                }
            } else {
                rows.push(MdVisualRow::CodeLine { text: raw.clone() });
            }
            line_idx += 1;
            continue;
        }

        // Contiguous GFM table block (`| ... |` rows)
        if is_gfm_table_line(trimmed) {
            let mut table_rows: Vec<(Vec<String>, bool)> = Vec::new();
            let mut has_header_sep = false;
            while line_idx < lines.len() {
                let t = lines[line_idx].trim();
                if !is_gfm_table_line(t) {
                    break;
                }
                if is_gfm_table_separator(t) {
                    if table_rows.len() == 1 {
                        table_rows[0].1 = true;
                        has_header_sep = true;
                    }
                    line_idx += 1;
                    continue;
                }
                table_rows.push((split_gfm_table_cells(t), false));
                line_idx += 1;
            }
            if !table_rows.is_empty() {
                if !has_header_sep && table_rows.len() > 1 {
                    table_rows[0].1 = true;
                }
                let col_count = table_rows.iter().map(|(c, _)| c.len()).max().unwrap_or(1).max(1);
                let mut max_chars = vec![3usize; col_count];
                for (cells, _) in &table_rows {
                    for (ci, cell) in cells.iter().enumerate() {
                        max_chars[ci] = max_chars[ci].max(cell.chars().count().min(36));
                    }
                }
                let mut col_widths: Vec<usize> = max_chars
                    .iter()
                    .map(|&ch_n| (ch_n * base_cell_w.max(1) + 16).max(40))
                    .collect();
                let total_w: usize = col_widths.iter().sum();
                if total_w > safe_w && total_w > 0 {
                    let scale = safe_w as f32 / total_w as f32;
                    for w in &mut col_widths {
                        *w = ((*w as f32 * scale).floor() as usize).max(28);
                    }
                }
                for (row_idx, (cells, is_header)) in table_rows.into_iter().enumerate() {
                    rows.push(MdVisualRow::TableRow {
                        cells,
                        col_widths: col_widths.clone(),
                        is_header,
                        row_idx,
                    });
                }
                rows.push(MdVisualRow::Blank {
                    height: (base_cell_h / 2).max(6),
                });
            }
            continue;
        }

        if trimmed.is_empty() {
            if !matches!(rows.last(), Some(MdVisualRow::Blank { .. })) {
                rows.push(MdVisualRow::Blank {
                    height: (base_cell_h / 2).max(6),
                });
            }
            line_idx += 1;
            continue;
        }

        if is_md_horizontal_rule(trimmed) {
            rows.push(MdVisualRow::Rule);
            line_idx += 1;
            continue;
        }

        // ATX Headings (# to ######)
        let hashes = trimmed.chars().take_while(|&c| c == '#').count();
        if (1..=6).contains(&hashes) && trimmed.as_bytes().get(hashes) == Some(&b' ') {
            if !rows.is_empty() && !matches!(rows.last(), Some(MdVisualRow::Blank { .. })) {
                rows.push(MdVisualRow::Blank {
                    height: (base_cell_h / 2).max(6),
                });
            }
            let level = hashes as u8;
            let scale = match level {
                1 => 1.55_f32,
                2 => 1.30_f32,
                3 => 1.14_f32,
                _ => 1.00_f32,
            };
            let heading_px = (base_font_px * scale).clamp(11.0, 48.0);
            let spans = parse_md_inline(trimmed[hashes + 1..].trim());
            let wrapped = wrap_md_spans_px(&spans, safe_w, heading_px, word_wrap, &measure);
            let total = wrapped.len();
            for (idx, line_spans) in wrapped.into_iter().enumerate() {
                rows.push(MdVisualRow::Heading {
                    level,
                    spans: line_spans,
                    is_last_line: idx + 1 == total,
                });
            }
            line_idx += 1;
            continue;
        }

        // Blockquotes (> ...)
        if let Some(rest) = trimmed.strip_prefix('>') {
            let spans = parse_md_inline(rest.trim());
            let max_px = safe_w.saturating_sub(18).max(48);
            for line_spans in wrap_md_spans_px(&spans, max_px, base_font_px, word_wrap, &measure) {
                rows.push(MdVisualRow::Quote { spans: line_spans });
            }
            line_idx += 1;
            continue;
        }

        // Unordered list items (-, *, +)
        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "))
        {
            let spans = parse_md_inline(rest.trim());
            let max_px = safe_w.saturating_sub(list_indent).max(48);
            for (idx, line_spans) in
                wrap_md_spans_px(&spans, max_px, base_font_px, word_wrap, &measure)
                    .into_iter()
                    .enumerate()
            {
                rows.push(MdVisualRow::ListItem {
                    prefix: "•".to_string(),
                    spans: line_spans,
                    is_first_line: idx == 0,
                });
            }
            line_idx += 1;
            continue;
        }

        // Ordered list items (1. ...)
        if let Some((prefix, rest)) = parse_ordered_list_item(trimmed) {
            let spans = parse_md_inline(rest);
            let max_px = safe_w.saturating_sub(list_indent).max(48);
            for (idx, line_spans) in
                wrap_md_spans_px(&spans, max_px, base_font_px, word_wrap, &measure)
                    .into_iter()
                    .enumerate()
            {
                rows.push(MdVisualRow::ListItem {
                    prefix: prefix.clone(),
                    spans: line_spans,
                    is_first_line: idx == 0,
                });
            }
            line_idx += 1;
            continue;
        }

        // Normal paragraph line
        let spans = parse_md_inline(trimmed);
        for line_spans in wrap_md_spans_px(&spans, safe_w, base_font_px, word_wrap, &measure) {
            rows.push(MdVisualRow::Paragraph { spans: line_spans });
        }
        line_idx += 1;
    }

    rows
}

#[cfg(test)]
mod markdown_tests {
    use super::*;

    fn test_measure(_ch: char, px: f32) -> usize {
        (px * 0.62).ceil() as usize
    }

    #[test]
    fn parses_inline_markdown_spans() {
        let spans = parse_md_inline("Hello **Svela** with `sv README.md` and [docs](https://example.com)");
        assert!(spans.iter().any(|s| s.bold && s.text == "Svela"));
        assert!(spans.iter().any(|s| s.code && s.text == "sv README.md"));
        assert!(spans
            .iter()
            .any(|s| s.link && s.text == "docs" && s.url.as_deref() == Some("https://example.com")));
    }

    #[test]
    fn builds_aligned_gfm_table_rows() {
        let lines = vec![
            "| Name | Role |".to_string(),
            "| --- | --- |".to_string(),
            "| Svela | Terminal |".to_string(),
        ];
        let rows = build_md_visual_rows(&lines, 400, 14.0, 9, 18, true, test_measure);
        let table_rows: Vec<_> = rows
            .iter()
            .filter_map(|r| match r {
                MdVisualRow::TableRow {
                    cells, is_header, ..
                } => Some((cells.clone(), *is_header)),
                _ => None,
            })
            .collect();
        assert_eq!(table_rows.len(), 2);
        assert_eq!(table_rows[0], (vec!["Name".to_string(), "Role".to_string()], true));
        assert_eq!(table_rows[1], (vec!["Svela".to_string(), "Terminal".to_string()], false));
    }

    #[test]
    fn builds_scaled_headings_and_honors_word_wrap_toggle() {
        let lines = vec![
            "# Title".to_string(),
            "This is a long Markdown paragraph that should wrap cleanly when word wrap is enabled and stay on one line when disabled.".to_string(),
            "```bash".to_string(),
            "sv README.md".to_string(),
            "```".to_string(),
        ];
        let wrapped = build_md_visual_rows(&lines, 240, 14.0, 9, 18, true, test_measure);
        let unwrapped = build_md_visual_rows(&lines, 240, 14.0, 9, 18, false, test_measure);

        let wrapped_para_rows = wrapped
            .iter()
            .filter(|r| matches!(r, MdVisualRow::Paragraph { .. }))
            .count();
        let unwrapped_para_rows = unwrapped
            .iter()
            .filter(|r| matches!(r, MdVisualRow::Paragraph { .. }))
            .count();

        assert!(wrapped_para_rows > 1);
        assert_eq!(unwrapped_para_rows, 1);
        assert!(wrapped.iter().any(|r| matches!(r, MdVisualRow::Heading { level: 1, .. })));
        assert!(wrapped.iter().any(|r| matches!(r, MdVisualRow::CodeLine { text } if text == "sv README.md")));
    }
}
