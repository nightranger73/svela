use crate::term::UnderlineStyle;

#[inline]
pub(super) fn blend_pixel(fb: &mut [u8], fb_w: usize, x: usize, y: usize, color: [u8; 3], alpha: u8) {
    let idx = (y * fb_w + x) * 4;
    if idx + 3 >= fb.len() {
        return;
    }
    if alpha == 255 {
        fb[idx] = color[0];
        fb[idx + 1] = color[1];
        fb[idx + 2] = color[2];
        fb[idx + 3] = 255;
        return;
    }
    if alpha == 0 {
        return;
    }
    let a = alpha as u16;
    let inv = 255 - a;
    fb[idx] = ((color[0] as u16 * a + fb[idx] as u16 * inv + 127) / 255) as u8;
    fb[idx + 1] = ((color[1] as u16 * a + fb[idx + 1] as u16 * inv + 127) / 255) as u8;
    fb[idx + 2] = ((color[2] as u16 * a + fb[idx + 2] as u16 * inv + 127) / 255) as u8;
    fb[idx + 3] = (a + (fb[idx + 3] as u16 * inv + 127) / 255).min(255) as u8;
}

#[allow(clippy::too_many_arguments)]
pub(super) fn fill_rect(
    fb: &mut [u8],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    color: [u8; 3],
    alpha: u8,
) {
    let x_end = (x + w).min(fb_w);
    let y_end = (y + h).min(fb_h);
    if alpha == 255 {
        let px = [color[0], color[1], color[2], 255];
        for yy in y..y_end {
            let row_start = (yy * fb_w + x) * 4;
            let row_end = (yy * fb_w + x_end) * 4;
            if row_end <= fb.len() {
                for slot in fb[row_start..row_end].as_chunks_mut::<4>().0 {
                    *slot = px;
                }
            }
        }
        return;
    }
    for yy in y..y_end {
        for xx in x..x_end {
            blend_pixel(fb, fb_w, xx, yy, color, alpha);
        }
    }
}

/// Fast 2-pass separable sliding-window box blur on a framebuffer region for frosted-glass overlays.
#[allow(clippy::too_many_arguments)]
pub(super) fn blur_region(
    fb: &mut [u8],
    fb_w: usize,
    fb_h: usize,
    rx: usize,
    ry: usize,
    rw: usize,
    rh: usize,
    radius: usize,
) {
    let r = radius.clamp(1, 24);
    let x0 = rx.min(fb_w);
    let y0 = ry.min(fb_h);
    let x1 = (rx + rw).min(fb_w);
    let y1 = (ry + rh).min(fb_h);
    let w = x1.saturating_sub(x0);
    let h = y1.saturating_sub(y0);
    if w < 2 || h < 2 {
        return;
    }

    let mut tmp = vec![0u8; w * h * 4];
    let mut scratch = vec![0u8; w * h * 4];

    for yy in 0..h {
        let src_off = ((y0 + yy) * fb_w + x0) * 4;
        let dst_off = yy * w * 4;
        tmp[dst_off..dst_off + w * 4].copy_from_slice(&fb[src_off..src_off + w * 4]);
    }

    let win = (2 * r + 1) as u32;
    for _pass in 0..2 {
        // Horizontal pass: tmp -> scratch
        for yy in 0..h {
            let row = yy * w;
            let mut sr = 0u32;
            let mut sg = 0u32;
            let mut sb = 0u32;
            let mut sa = 0u32;
            for dx in -(r as isize)..=(r as isize) {
                let cx = dx.clamp(0, (w - 1) as isize) as usize;
                let idx = (row + cx) * 4;
                sr += tmp[idx] as u32;
                sg += tmp[idx + 1] as u32;
                sb += tmp[idx + 2] as u32;
                sa += tmp[idx + 3] as u32;
            }
            for xx in 0..w {
                let dst = (row + xx) * 4;
                scratch[dst] = (sr / win) as u8;
                scratch[dst + 1] = (sg / win) as u8;
                scratch[dst + 2] = (sb / win) as u8;
                scratch[dst + 3] = (sa / win) as u8;

                let rem_x = (xx as isize - r as isize).clamp(0, (w - 1) as isize) as usize;
                let add_x = (xx + r + 1).min(w - 1);
                let rem_i = (row + rem_x) * 4;
                let add_i = (row + add_x) * 4;
                sr = sr + tmp[add_i] as u32 - tmp[rem_i] as u32;
                sg = sg + tmp[add_i + 1] as u32 - tmp[rem_i + 1] as u32;
                sb = sb + tmp[add_i + 2] as u32 - tmp[rem_i + 2] as u32;
                sa = sa + tmp[add_i + 3] as u32 - tmp[rem_i + 3] as u32;
            }
        }

        // Vertical pass: scratch -> tmp
        for xx in 0..w {
            let mut sr = 0u32;
            let mut sg = 0u32;
            let mut sb = 0u32;
            let mut sa = 0u32;
            for dy in -(r as isize)..=(r as isize) {
                let cy = dy.clamp(0, (h - 1) as isize) as usize;
                let idx = (cy * w + xx) * 4;
                sr += scratch[idx] as u32;
                sg += scratch[idx + 1] as u32;
                sb += scratch[idx + 2] as u32;
                sa += scratch[idx + 3] as u32;
            }
            for yy in 0..h {
                let dst = (yy * w + xx) * 4;
                tmp[dst] = (sr / win) as u8;
                tmp[dst + 1] = (sg / win) as u8;
                tmp[dst + 2] = (sb / win) as u8;
                tmp[dst + 3] = (sa / win) as u8;

                let rem_y = (yy as isize - r as isize).clamp(0, (h - 1) as isize) as usize;
                let add_y = (yy + r + 1).min(h - 1);
                let rem_i = (rem_y * w + xx) * 4;
                let add_i = (add_y * w + xx) * 4;
                sr = sr + scratch[add_i] as u32 - scratch[rem_i] as u32;
                sg = sg + scratch[add_i + 1] as u32 - scratch[rem_i + 1] as u32;
                sb = sb + scratch[add_i + 2] as u32 - scratch[rem_i + 2] as u32;
                sa = sa + scratch[add_i + 3] as u32 - scratch[rem_i + 3] as u32;
            }
        }
    }

    for yy in 0..h {
        let src_off = yy * w * 4;
        let dst_off = ((y0 + yy) * fb_w + x0) * 4;
        fb[dst_off..dst_off + w * 4].copy_from_slice(&tmp[src_off..src_off + w * 4]);
    }
}

/// Anti-aliased rounded corners mask applied to the 4 window corners (premultiplied RGBA).
pub(super) fn apply_window_border_radius(fb: &mut [u8], w: usize, h: usize, radius: f32) {
    let max_r = (w.min(h) as f32) * 0.5;
    let r = radius.min(max_r);
    if r <= 0.5 {
        return;
    }
    let ri = r.ceil() as usize;
    let corners = [
        (0usize, 0usize, r, r),
        (w.saturating_sub(ri), 0usize, (w as f32) - r, r),
        (0usize, h.saturating_sub(ri), r, (h as f32) - r),
        (
            w.saturating_sub(ri),
            h.saturating_sub(ri),
            (w as f32) - r,
            (h as f32) - r,
        ),
    ];

    for (x0, y0, cx, cy) in corners {
        let x1 = (x0 + ri).min(w);
        let y1 = (y0 + ri).min(h);
        for yy in y0..y1 {
            let dy = (yy as f32 + 0.5) - cy;
            let outside_y = (y0 == 0 && dy < 0.0) || (y0 > 0 && dy > 0.0);
            if !outside_y {
                continue;
            }
            for xx in x0..x1 {
                let dx = (xx as f32 + 0.5) - cx;
                let outside_x = (x0 == 0 && dx < 0.0) || (x0 > 0 && dx > 0.0);
                if !outside_x {
                    continue;
                }
                let dist = (dx * dx + dy * dy).sqrt();
                let cov = (r - dist + 0.5).clamp(0.0, 1.0);
                if cov < 1.0 {
                    let idx = (yy * w + xx) * 4;
                    if idx + 3 < fb.len() {
                        if cov <= 0.0 {
                            fb[idx] = 0;
                            fb[idx + 1] = 0;
                            fb[idx + 2] = 0;
                            fb[idx + 3] = 0;
                        } else {
                            fb[idx] = ((fb[idx] as f32) * cov).round() as u8;
                            fb[idx + 1] = ((fb[idx + 1] as f32) * cov).round() as u8;
                            fb[idx + 2] = ((fb[idx + 2] as f32) * cov).round() as u8;
                            fb[idx + 3] = ((fb[idx + 3] as f32) * cov).round() as u8;
                        }
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_underline(
    fb: &mut [u8],
    fb_w: usize,
    fb_h: usize,
    px: usize,
    py: usize,
    cell_w: usize,
    cell_h: usize,
    baseline: usize,
    style: UnderlineStyle,
    color: [u8; 3],
) {
    let max_y = (py + cell_h.saturating_sub(1)).min(fb_h.saturating_sub(1));
    let base_y = (py + baseline + 2).min(max_y);
    match style {
        UnderlineStyle::None => {}
        UnderlineStyle::Single => {
            fill_rect(fb, fb_w, fb_h, px, base_y, cell_w, 1, color, 225);
        }
        UnderlineStyle::Double => {
            let y1 = (py + baseline + 1).min(max_y);
            let y2 = (y1 + 2).min(max_y);
            fill_rect(fb, fb_w, fb_h, px, y1, cell_w, 1, color, 225);
            if y2 != y1 {
                fill_rect(fb, fb_w, fb_h, px, y2, cell_w, 1, color, 225);
            }
        }
        UnderlineStyle::Curly => {
            let wave_top = base_y.saturating_sub(1);
            let x_end = (px + cell_w).min(fb_w);
            for xx in px..x_end {
                let phase = xx % 4;
                let dy = match phase {
                    0 => 0,
                    1 | 3 => 1,
                    _ => 2,
                };
                let yy = (wave_top + dy).min(max_y);
                blend_pixel(fb, fb_w, xx, yy, color, 235);
            }
        }
        UnderlineStyle::Dotted => {
            let x_end = (px + cell_w).min(fb_w);
            for xx in (px..x_end).step_by(2) {
                blend_pixel(fb, fb_w, xx, base_y, color, 225);
            }
        }
        UnderlineStyle::Dashed => {
            let x_end = (px + cell_w).min(fb_w);
            for xx in px..x_end {
                if (xx - px) % 5 < 3 {
                    blend_pixel(fb, fb_w, xx, base_y, color, 225);
                }
            }
        }
    }
}

/// Renders Unicode Powerline separators (U+E0B0..=U+E0BF), block elements (U+2580..=U+259F),
/// sextants (U+1FB00..=U+1FB3B), braille (U+2800..=U+28FF), and box-drawing (U+2500..=U+257F)
/// pixel-aligned to each cell (cell_w x cell_h) to eliminate seams and height mismatches.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_geometric_glyph(
    fb: &mut [u8],
    fb_w: usize,
    fb_h: usize,
    cx: usize,
    cy: usize,
    cw: usize,
    ch_h: usize,
    ch: char,
    color: [u8; 3],
) -> bool {
    let cp = ch as u32;

    // 0. Powerline separators & rounded pill caps (U+E0B0..=U+E0BF)
    if (0xe0b0..=0xe0bf).contains(&cp) {
        return draw_powerline_glyph(fb, fb_w, fb_h, cx, cy, cw, ch_h, cp, color);
    }

    // 1. Block Elements (U+2580..=U+259F)
    if (0x2580..=0x259f).contains(&cp) {
        let half_w = cw / 2;
        let half_h = ch_h / 2;
        match cp {
            0x2580 => fill_rect(fb, fb_w, fb_h, cx, cy, cw, half_h, color, 255), // ▀
            0x2581..=0x2588 => {
                let eighths = (cp - 0x2580) as usize;
                let h = (ch_h * eighths + 4) / 8;
                let y = cy + ch_h.saturating_sub(h);
                fill_rect(fb, fb_w, fb_h, cx, y, cw, h, color, 255);
            }
            0x2589..=0x258f => {
                let eighths = (0x2590 - cp) as usize;
                let w = (cw * eighths + 4) / 8;
                fill_rect(fb, fb_w, fb_h, cx, cy, w, ch_h, color, 255);
            }
            0x2590 => fill_rect(fb, fb_w, fb_h, cx + half_w, cy, cw - half_w, ch_h, color, 255), // ▐
            0x2591 => fill_rect(fb, fb_w, fb_h, cx, cy, cw, ch_h, color, 64),  // ░
            0x2592 => fill_rect(fb, fb_w, fb_h, cx, cy, cw, ch_h, color, 128), // ▒
            0x2593 => fill_rect(fb, fb_w, fb_h, cx, cy, cw, ch_h, color, 192), // ▓
            0x2594 => {
                let h = (ch_h / 8).max(1);
                fill_rect(fb, fb_w, fb_h, cx, cy, cw, h, color, 255); // ▔
            }
            0x2595 => {
                let w = (cw / 8).max(1);
                fill_rect(fb, fb_w, fb_h, cx + cw.saturating_sub(w), cy, w, ch_h, color, 255); // ▕
            }
            0x2596..=0x259f => {
                // Quadrant bitmask: bit0=TL, bit1=TR, bit2=BL, bit3=BR
                let mask: u8 = match cp {
                    0x2596 => 0b0100, // ▖
                    0x2597 => 0b1000, // ▗
                    0x2598 => 0b0001, // ▘
                    0x2599 => 0b1101, // ▙
                    0x259a => 0b1001, // ▚
                    0x259b => 0b0111, // ▛
                    0x259c => 0b1011, // ▜
                    0x259d => 0b0010, // ▝
                    0x259e => 0b0110, // ▞
                    0x259f => 0b1110, // ▟
                    _ => 0,
                };
                if mask & 0b0001 != 0 {
                    fill_rect(fb, fb_w, fb_h, cx, cy, half_w, half_h, color, 255);
                }
                if mask & 0b0010 != 0 {
                    fill_rect(fb, fb_w, fb_h, cx + half_w, cy, cw - half_w, half_h, color, 255);
                }
                if mask & 0b0100 != 0 {
                    fill_rect(fb, fb_w, fb_h, cx, cy + half_h, half_w, ch_h - half_h, color, 255);
                }
                if mask & 0b1000 != 0 {
                    fill_rect(fb, fb_w, fb_h, cx + half_w, cy + half_h, cw - half_w, ch_h - half_h, color, 255);
                }
            }
            _ => {}
        }
        return true;
    }

    // 2. Legacy Computing Block Sextants (U+1FB00..=U+1FB3B) used by chafa
    if (0x1fb00..=0x1fb3b).contains(&cp) {
        let idx = cp - 0x1fb00;
        let mask = if idx < 20 {
            idx + 1
        } else if idx < 40 {
            idx + 2
        } else {
            idx + 3
        };
        let xs = [0, cw / 2, cw];
        let ys = [0, ch_h / 3, (ch_h * 2) / 3, ch_h];
        for row in 0..3 {
            for col in 0..2 {
                let bit = 1u32 << (row * 2 + col);
                if mask & bit != 0 {
                    fill_rect(
                        fb,
                        fb_w,
                        fb_h,
                        cx + xs[col],
                        cy + ys[row],
                        xs[col + 1] - xs[col],
                        ys[row + 1] - ys[row],
                        color,
                        255,
                    );
                }
            }
        }
        return true;
    }

    // 3. Braille Patterns (U+2800..=U+28FF)
    if (0x2800..=0x28ff).contains(&cp) {
        let bits = cp - 0x2800;
        let dot_w = (cw / 3).max(1);
        let dot_h = (ch_h / 6).max(1);
        let col_x = [cx + cw / 6, cx + (cw * 3) / 5];
        let dots: [(u32, usize, usize); 8] = [
            (0x01, 0, 0),
            (0x02, 0, 1),
            (0x04, 0, 2),
            (0x40, 0, 3),
            (0x08, 1, 0),
            (0x10, 1, 1),
            (0x20, 1, 2),
            (0x80, 1, 3),
        ];
        for (bit, c, r) in dots {
            if bits & bit != 0 {
                let y = cy + (r * ch_h) / 4 + 1;
                fill_rect(fb, fb_w, fb_h, col_x[c], y, dot_w, dot_h, color, 255);
            }
        }
        return true;
    }

    // 4. Primary Box Drawing characters (U+2500..=U+257F)
    let mx = cx + cw / 2;
    let my = cy + ch_h / 2;
    let t = (cw / 7).max(1);
    let draw_l = |fb: &mut [u8]| fill_rect(fb, fb_w, fb_h, cx, my, cw / 2 + t, t, color, 255);
    let draw_r = |fb: &mut [u8]| fill_rect(fb, fb_w, fb_h, mx, my, cw - cw / 2, t, color, 255);
    let draw_u = |fb: &mut [u8]| fill_rect(fb, fb_w, fb_h, mx, cy, t, ch_h / 2 + t, color, 255);
    let draw_d = |fb: &mut [u8]| fill_rect(fb, fb_w, fb_h, mx, my, t, ch_h - ch_h / 2, color, 255);

    match ch {
        '─' | '━' | '═' => {
            draw_l(fb);
            draw_r(fb);
            true
        }
        '│' | '┃' | '║' => {
            draw_u(fb);
            draw_d(fb);
            true
        }
        '┌' | '┏' | '╭' | '╔' => {
            draw_r(fb);
            draw_d(fb);
            true
        }
        '┐' | '┓' | '╮' | '╗' => {
            draw_l(fb);
            draw_d(fb);
            true
        }
        '└' | '┗' | '╰' | '╚' => {
            draw_r(fb);
            draw_u(fb);
            true
        }
        '┘' | '┛' | '╯' | '╝' => {
            draw_l(fb);
            draw_u(fb);
            true
        }
        '├' | '┣' | '╠' => {
            draw_u(fb);
            draw_d(fb);
            draw_r(fb);
            true
        }
        '┤' | '┫' | '╣' => {
            draw_u(fb);
            draw_d(fb);
            draw_l(fb);
            true
        }
        '┬' | '┳' | '╦' => {
            draw_l(fb);
            draw_r(fb);
            draw_d(fb);
            true
        }
        '┴' | '┻' | '╩' => {
            draw_l(fb);
            draw_r(fb);
            draw_u(fb);
            true
        }
        '┼' | '╋' | '╬' => {
            draw_l(fb);
            draw_r(fb);
            draw_u(fb);
            draw_d(fb);
            true
        }
        _ => false,
    }
}

pub(super) fn draw_fallback_glyph(
    fb: &mut [u8],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    ch: char,
    color: [u8; 3],
) {
    if ch.is_whitespace() {
        return;
    }
    fill_rect(fb, fb_w, fb_h, x, y, 5, 8, color, 200);
}

/// Anti-aliased procedural rendering of Powerline glyphs (U+E0B0..=U+E0BF) at exact (cw x ch_h).
/// Ensures rounded pill caps (U+E0B4 / U+E0B6), triangles (U+E0B0 / U+E0B2), and wedges match
/// the exact cell height at any `line_height` with zero vertical step or horizontal seam.
#[allow(clippy::too_many_arguments)]
fn draw_powerline_glyph(
    fb: &mut [u8],
    fb_w: usize,
    fb_h: usize,
    cx: usize,
    cy: usize,
    cw: usize,
    ch_h: usize,
    cp: u32,
    color: [u8; 3],
) -> bool {
    if cw == 0 || ch_h == 0 {
        return true;
    }
    let fw = cw as f32;
    let fh = ch_h as f32;
    let half_h = fh * 0.5;
    let stroke = (fw * 0.14).clamp(1.2, 2.5);
    let x_limit = cw.min(fb_w.saturating_sub(cx));
    let y_limit = ch_h.min(fb_h.saturating_sub(cy));

    match cp {
        // U+E0B0  right-pointing solid triangle, U+E0B2  left-pointing solid triangle
        0xe0b0 | 0xe0b2 => {
            let right = cp == 0xe0b0;
            let inv_norm = 1.0 / (1.0 + (fw / half_h).powi(2)).sqrt();
            for ly in 0..y_limit {
                let py = ly as f32 + 0.5;
                let t = 1.0 - ((py - half_h).abs() / half_h);
                let edge_x = if right { fw * t } else { fw * (1.0 - t) };
                for lx in 0..x_limit {
                    let px = lx as f32 + 0.5;
                    let signed = if right { edge_x - px } else { px - edge_x } * inv_norm;
                    let cov = (signed + 0.5).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        blend_pixel(fb, fb_w, cx + lx, cy + ly, color, (cov * 255.0).round() as u8);
                    }
                }
            }
            true
        }
        // U+E0B1  right-pointing thin chevron, U+E0B3  left-pointing thin chevron
        0xe0b1 | 0xe0b3 => {
            let right = cp == 0xe0b1;
            let inv_norm = 1.0 / (1.0 + (fw / half_h).powi(2)).sqrt();
            let half_stroke = stroke * 0.5;
            for ly in 0..y_limit {
                let py = ly as f32 + 0.5;
                let t = 1.0 - ((py - half_h).abs() / half_h);
                let edge_x = if right { fw * t } else { fw * (1.0 - t) };
                for lx in 0..x_limit {
                    let px = lx as f32 + 0.5;
                    let dist = (px - edge_x).abs() * inv_norm;
                    let cov = (half_stroke + 0.5 - dist).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        blend_pixel(fb, fb_w, cx + lx, cy + ly, color, (cov * 255.0).round() as u8);
                    }
                }
            }
            true
        }
        // U+E0B4  right half-circle solid cap, U+E0B6  left half-circle solid cap
        0xe0b4 | 0xe0b6 => {
            let right_cap = cp == 0xe0b4;
            let ry = half_h;
            let rx = fw.min(ry).max(1.0);
            let center_x = if right_cap { 0.0 } else { fw };
            let center_y = ry;
            for ly in 0..y_limit {
                let dy = (ly as f32 + 0.5) - center_y;
                let ny = dy / ry;
                for lx in 0..x_limit {
                    let dx = (lx as f32 + 0.5) - center_x;
                    let nx = dx / rx;
                    let r_norm = (nx * nx + ny * ny).sqrt();
                    let grad = ((nx / rx).powi(2) + (ny / ry).powi(2)).sqrt().max(1e-5);
                    let dist_px = (r_norm - 1.0) / grad;
                    let cov = (0.5 - dist_px).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        blend_pixel(fb, fb_w, cx + lx, cy + ly, color, (cov * 255.0).round() as u8);
                    }
                }
            }
            true
        }
        // U+E0B5  right half-circle thin arc, U+E0B7  left half-circle thin arc
        0xe0b5 | 0xe0b7 => {
            let right_cap = cp == 0xe0b5;
            let ry = (half_h - stroke * 0.5).max(1.0);
            let rx = (fw - stroke * 0.5).min(ry).max(1.0);
            let center_x = if right_cap { 0.0 } else { fw };
            let center_y = half_h;
            let half_stroke = stroke * 0.5;
            for ly in 0..y_limit {
                let dy = (ly as f32 + 0.5) - center_y;
                let ny = dy / ry;
                for lx in 0..x_limit {
                    let dx = (lx as f32 + 0.5) - center_x;
                    let nx = dx / rx;
                    let r_norm = (nx * nx + ny * ny).sqrt();
                    let grad = ((nx / rx).powi(2) + (ny / ry).powi(2)).sqrt().max(1e-5);
                    let dist_px = ((r_norm - 1.0) / grad).abs();
                    let cov = (half_stroke + 0.5 - dist_px).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        blend_pixel(fb, fb_w, cx + lx, cy + ly, color, (cov * 255.0).round() as u8);
                    }
                }
            }
            true
        }
        // Solid diagonal triangles:  (E0B8 lower-left),  (E0BA lower-right),  (E0BC upper-left),  (E0BE upper-right)
        0xe0b8 | 0xe0ba | 0xe0bc | 0xe0be => {
            let inv_norm = 1.0 / (1.0 + (fw / fh).powi(2)).sqrt();
            for ly in 0..y_limit {
                let py = ly as f32 + 0.5;
                let t = py / fh;
                for lx in 0..x_limit {
                    let px = lx as f32 + 0.5;
                    let signed = match cp {
                        0xe0b8 => (fw * t - px) * inv_norm,
                        0xe0ba => (px - fw * (1.0 - t)) * inv_norm,
                        0xe0bc => (fw * (1.0 - t) - px) * inv_norm,
                        _ => (px - fw * t) * inv_norm,
                    };
                    let cov = (signed + 0.5).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        blend_pixel(fb, fb_w, cx + lx, cy + ly, color, (cov * 255.0).round() as u8);
                    }
                }
            }
            true
        }
        // Thin diagonal lines:  /  (backslash),  /  (slash)
        0xe0b9 | 0xe0bb | 0xe0bd | 0xe0bf => {
            let backslash = matches!(cp, 0xe0b9 | 0xe0bf);
            let inv_norm = 1.0 / (1.0 + (fw / fh).powi(2)).sqrt();
            let half_stroke = stroke * 0.5;
            for ly in 0..y_limit {
                let py = ly as f32 + 0.5;
                let t = py / fh;
                let edge_x = if backslash { fw * t } else { fw * (1.0 - t) };
                for lx in 0..x_limit {
                    let px = lx as f32 + 0.5;
                    let dist = (px - edge_x).abs() * inv_norm;
                    let cov = (half_stroke + 0.5 - dist).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        blend_pixel(fb, fb_w, cx + lx, cy + ly, color, (cov * 255.0).round() as u8);
                    }
                }
            }
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod geom_tests {
    use super::*;

    #[test]
    fn powerline_pill_caps_span_full_cell_height_seamlessly() {
        let cw = 12usize;
        let ch = 28usize;
        let mut fb = vec![0u8; cw * ch * 4];

        // Left cap U+E0B6  must be opaque along right edge across full cell height
        assert!(draw_geometric_glyph(&mut fb, cw, ch, 0, 0, cw, ch, '\u{e0b6}', [140, 180, 160]));
        let top_right_a = fb[(cw + (cw - 1)) * 4 + 3];
        let mid_right_a = fb[((ch / 2) * cw + (cw - 1)) * 4 + 3];
        let bot_right_a = fb[((ch - 2) * cw + (cw - 1)) * 4 + 3];
        let top_left_a = fb[3];
        assert!(top_right_a > 120);
        assert_eq!(mid_right_a, 255);
        assert!(bot_right_a > 120);
        assert_eq!(top_left_a, 0);

        // Right cap U+E0B4  must be opaque along left edge across full cell height
        fb.fill(0);
        assert!(draw_geometric_glyph(&mut fb, cw, ch, 0, 0, cw, ch, '\u{e0b4}', [140, 180, 160]));
        let mid_left_a = fb[((ch / 2) * cw) * 4 + 3];
        let top_right_a = fb[(cw - 1) * 4 + 3];
        assert_eq!(mid_left_a, 255);
        assert_eq!(top_right_a, 0);
    }
}
