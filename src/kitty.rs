use crate::config::KittyConfig;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use base64::Engine as _;
use flate2::read::ZlibDecoder;
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

const MAX_KITTY_DIM: u32 = 8192;
const MAX_KITTY_DECODED_BYTES: usize = 64 * 1024 * 1024;
const MAX_KITTY_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_STORED_IMAGES: usize = 64;
const MAX_PLACEMENTS: usize = 32;

#[derive(Debug, Clone)]
pub struct StoredImage {
    pub id: u32,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct KittyPlacement {
    pub image_id: u32,
    pub placement_id: u32,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<Vec<u8>>,
    pub placed_col: usize,
    pub placed_row: isize,
    pub render_w_px: usize,
    pub render_h_px: usize,
    pub z_index: i32,
    pub alt_screen: bool,
}

pub enum KittyActionOutcome {
    None,
    Placed {
        cols_occupied: usize,
        rows_occupied: usize,
        move_cursor: bool,
    },
}

pub struct KittyApcResult {
    pub reply: Option<Vec<u8>>,
    pub action: KittyActionOutcome,
}

#[derive(Default)]
pub struct KittyDirectStore {
    chunk_buffer: String,
    next_auto_id: u32,
    next_generation: u64,
    active_action: char,
    active_transmission: char,
    active_format: u32,
    active_compressed: bool,
    active_width: u32,
    active_height: u32,
    active_offset: usize,
    active_size: Option<usize>,
    active_cols: Option<usize>,
    active_rows: Option<usize>,
    active_no_cursor_move: bool,
    active_quiet: u8,
    active_id: u32,
    active_placement_id: u32,
    active_z_index: i32,
    active_delete: char,
    in_chunked_transfer: bool,
    stored: HashMap<u32, StoredImage>,
    pub placements: Vec<KittyPlacement>,
}

impl KittyDirectStore {
    pub fn scroll_up(&mut self, rows: usize, alt_screen: bool) {
        let delta = rows as isize;
        for p in &mut self.placements {
            if p.alt_screen == alt_screen {
                p.placed_row -= delta;
            }
        }
        self.placements.retain(|p| p.placed_row >= -5000);
    }

    pub fn clear_placements(&mut self, alt_screen: bool) {
        self.placements.retain(|p| p.alt_screen != alt_screen);
    }

    pub fn clear_all_placements(&mut self) {
        self.placements.clear();
    }

    /// Processes a Kitty APC sequence: `ESC _G <control>;<payload> ESC \`
    /// Supports `t=d` (direct), `t=f` (file path, e.g. `fastfetch --kitty-direct`),
    /// `t=t` (temp file), zlib compression `o=z`, formats `f=100|32|24`,
    /// actions `a=q|T|t|p|d`, chunking `m=1|0`, and cell dimensions `c=`/`r=`.
    #[allow(clippy::too_many_arguments)]
    pub fn process_apc(
        &mut self,
        control: &str,
        payload: &str,
        cursor_col: usize,
        cursor_row: usize,
        term_cols: usize,
        term_rows: usize,
        cell_w: usize,
        cell_h: usize,
        kitty_cfg: &KittyConfig,
        alt_screen: bool,
    ) -> KittyApcResult {
        let max_inline_height_px = kitty_cfg.max_inline_height_px as usize;
        let max_b64_buf = ((MAX_KITTY_DECODED_BYTES / 3) * 4).saturating_add(kitty_cfg.chunk_size.max(4096));
        let mut more_chunks = false;

        if !self.in_chunked_transfer {
            self.active_action = 'T';
            self.active_transmission = 'd';
            self.active_format = 32;
            self.active_compressed = false;
            self.active_width = 0;
            self.active_height = 0;
            self.active_offset = 0;
            self.active_size = None;
            self.active_cols = None;
            self.active_rows = None;
            self.active_no_cursor_move = false;
            self.active_quiet = 0;
            self.active_id = 0;
            self.active_placement_id = 0;
            self.active_z_index = 0;
            self.active_delete = 'a';
        }

        for token in control.split(',').filter(|s| !s.is_empty()) {
            if let Some((k, v)) = token.split_once('=') {
                match k {
                    "a" => self.active_action = v.chars().next().unwrap_or('T'),
                    "t" => self.active_transmission = v.chars().next().unwrap_or('d'),
                    "f" => self.active_format = v.parse().unwrap_or(32),
                    "o" => self.active_compressed = v == "z",
                    "s" => self.active_width = v.parse().unwrap_or(0),
                    "v" => self.active_height = v.parse().unwrap_or(0),
                    "O" => self.active_offset = v.parse().unwrap_or(0),
                    "S" => self.active_size = v.parse().ok().filter(|&n| n > 0),
                    "c" => self.active_cols = v.parse().ok().filter(|&n| n > 0),
                    "r" => self.active_rows = v.parse().ok().filter(|&n| n > 0),
                    "C" => self.active_no_cursor_move = v == "1",
                    "q" => self.active_quiet = v.parse().unwrap_or(0),
                    "i" => self.active_id = v.parse().unwrap_or(0),
                    "p" => self.active_placement_id = v.parse().unwrap_or(0),
                    "z" => self.active_z_index = v.parse().unwrap_or(0),
                    "d" => self.active_delete = v.chars().next().unwrap_or('a'),
                    "m" => more_chunks = v == "1",
                    _ => {}
                }
            }
        }

        // Query capability: a=q
        if self.active_action == 'q' {
            self.chunk_buffer.clear();
            self.in_chunked_transfer = false;
            let id = if self.active_id == 0 { 1 } else { self.active_id };
            let reply = if self.active_quiet < 2 {
                Some(format!("\x1b_Gi={id};OK\x1b\\").into_bytes())
            } else {
                None
            };
            return KittyApcResult {
                reply,
                action: KittyActionOutcome::None,
            };
        }

        // Delete: a=d
        if self.active_action == 'd' {
            self.chunk_buffer.clear();
            self.in_chunked_transfer = false;
            match self.active_delete {
                'a' | 'A' => {
                    self.placements.retain(|p| p.alt_screen != alt_screen);
                    if self.active_delete == 'A' {
                        self.stored.clear();
                    }
                }
                'i' | 'I' => {
                    let target_id = self.active_id;
                    let target_p = self.active_placement_id;
                    self.placements.retain(|p| {
                        if p.image_id != target_id || p.alt_screen != alt_screen {
                            return true;
                        }
                        if target_p != 0 {
                            p.placement_id != target_p
                        } else {
                            false
                        }
                    });
                    if self.active_delete == 'I' && target_p == 0 {
                        self.stored.remove(&target_id);
                    }
                }
                'c' | 'C' => {
                    self.placements.retain(|p| {
                        !(p.alt_screen == alt_screen
                            && p.placed_col == cursor_col
                            && p.placed_row == cursor_row as isize)
                    });
                }
                _ => {
                    self.placements.retain(|p| p.alt_screen != alt_screen);
                }
            }
            return KittyApcResult {
                reply: None,
                action: KittyActionOutcome::None,
            };
        }

        // Place existing image: a=p
        if self.active_action == 'p' {
            self.chunk_buffer.clear();
            self.in_chunked_transfer = false;
            let Some(img) = self.stored.get(&self.active_id).cloned() else {
                return KittyApcResult {
                    reply: None,
                    action: KittyActionOutcome::None,
                };
            };
            return self.place_image(
                img,
                cursor_col,
                cursor_row,
                term_cols,
                term_rows,
                cell_w,
                cell_h,
                max_inline_height_px,
                alt_screen,
            );
        }

        // Respect config toggle for direct transmission (t=d)
        if self.active_transmission == 'd' && !kitty_cfg.direct_transmission {
            self.chunk_buffer.clear();
            self.in_chunked_transfer = false;
            return KittyApcResult {
                reply: None,
                action: KittyActionOutcome::None,
            };
        }

        // Accumulate base64 payload across multi-chunk transfers (m=1 -> m=0)
        let reserve_hint = kitty_cfg.chunk_size.clamp(1024, 65_536);
        if self.chunk_buffer.is_empty() && !payload.is_empty() {
            self.chunk_buffer
                .reserve(payload.len().min(reserve_hint));
        }
        for ch in payload.chars() {
            if !ch.is_ascii_whitespace() {
                if self.chunk_buffer.len() >= max_b64_buf {
                    self.chunk_buffer.clear();
                    self.in_chunked_transfer = false;
                    return KittyApcResult {
                        reply: None,
                        action: KittyActionOutcome::None,
                    };
                }
                self.chunk_buffer.push(ch);
            }
        }
        if more_chunks {
            self.in_chunked_transfer = true;
            return KittyApcResult {
                reply: None,
                action: KittyActionOutcome::None,
            };
        }
        self.in_chunked_transfer = false;

        let Some(payload_bytes) = decode_base64_flex(&self.chunk_buffer) else {
            self.chunk_buffer.clear();
            return KittyApcResult {
                reply: None,
                action: KittyActionOutcome::None,
            };
        };
        self.chunk_buffer.clear();

        // Load source bytes according to transmission medium t=d | t=f | t=t
        let raw_bytes = match self.active_transmission {
            'd' => payload_bytes,
            'f' | 't' => {
                let Ok(path_str) = std::str::from_utf8(&payload_bytes) else {
                    return KittyApcResult {
                        reply: None,
                        action: KittyActionOutcome::None,
                    };
                };
                let clean_path = path_str.trim_end_matches('\0').trim();
                let path_ref = Path::new(clean_path);
                let Ok(meta) = fs::metadata(path_ref) else {
                    return KittyApcResult {
                        reply: None,
                        action: KittyActionOutcome::None,
                    };
                };
                if !meta.is_file() || meta.len() > MAX_KITTY_FILE_BYTES {
                    return KittyApcResult {
                        reply: None,
                        action: KittyActionOutcome::None,
                    };
                }
                let Ok(mut file_bytes) = fs::read(path_ref) else {
                    return KittyApcResult {
                        reply: None,
                        action: KittyActionOutcome::None,
                    };
                };
                if self.active_transmission == 't' && clean_path.contains("tty-graphics-protocol") {
                    let _ = fs::remove_file(clean_path);
                }
                if self.active_offset > 0 {
                    if self.active_offset >= file_bytes.len() {
                        return KittyApcResult {
                            reply: None,
                            action: KittyActionOutcome::None,
                        };
                    }
                    file_bytes = file_bytes.split_off(self.active_offset);
                }
                if let Some(limit) = self.active_size {
                    file_bytes.truncate(limit);
                }
                file_bytes
            }
            _ => {
                return KittyApcResult {
                    reply: None,
                    action: KittyActionOutcome::None,
                };
            }
        };

        // Optional zlib decompression (o=z) with strict size cap to prevent zip bombs
        let decoded = if self.active_compressed {
            let mut decoder =
                ZlibDecoder::new(&raw_bytes[..]).take((MAX_KITTY_DECODED_BYTES + 1) as u64);
            let mut out = Vec::new();
            if decoder.read_to_end(&mut out).is_err() || out.len() > MAX_KITTY_DECODED_BYTES {
                return KittyApcResult {
                    reply: None,
                    action: KittyActionOutcome::None,
                };
            }
            out
        } else {
            raw_bytes
        };

        // Decode pixels: PNG/image (f=100 or auto-detected), RGBA (f=32), RGB (f=24)
        let (width, height, rgba) = if self.active_format == 100
            || (self.active_width == 0 && self.active_height == 0)
        {
            let Ok(dyn_img) = image::load_from_memory(&decoded) else {
                return KittyApcResult {
                    reply: None,
                    action: KittyActionOutcome::None,
                };
            };
            let rgba_img = dyn_img.to_rgba8();
            let (w, h) = rgba_img.dimensions();
            if w == 0 || h == 0 || w > MAX_KITTY_DIM || h > MAX_KITTY_DIM {
                return KittyApcResult {
                    reply: None,
                    action: KittyActionOutcome::None,
                };
            }
            (w, h, rgba_img.into_raw())
        } else if self.active_format == 32 && self.active_width > 0 && self.active_height > 0 {
            if self.active_width > MAX_KITTY_DIM || self.active_height > MAX_KITTY_DIM {
                return KittyApcResult {
                    reply: None,
                    action: KittyActionOutcome::None,
                };
            }
            let Some(expected) = (self.active_width as usize)
                .checked_mul(self.active_height as usize)
                .and_then(|px| px.checked_mul(4))
            else {
                return KittyApcResult {
                    reply: None,
                    action: KittyActionOutcome::None,
                };
            };
            if expected > MAX_KITTY_DECODED_BYTES || decoded.len() < expected {
                return KittyApcResult {
                    reply: None,
                    action: KittyActionOutcome::None,
                };
            }
            (self.active_width, self.active_height, decoded[..expected].to_vec())
        } else if self.active_format == 24 && self.active_width > 0 && self.active_height > 0 {
            if self.active_width > MAX_KITTY_DIM || self.active_height > MAX_KITTY_DIM {
                return KittyApcResult {
                    reply: None,
                    action: KittyActionOutcome::None,
                };
            }
            let Some(pixel_count) =
                (self.active_width as usize).checked_mul(self.active_height as usize)
            else {
                return KittyApcResult {
                    reply: None,
                    action: KittyActionOutcome::None,
                };
            };
            let Some(expected) = pixel_count.checked_mul(3) else {
                return KittyApcResult {
                    reply: None,
                    action: KittyActionOutcome::None,
                };
            };
            let Some(rgba_len) = pixel_count.checked_mul(4) else {
                return KittyApcResult {
                    reply: None,
                    action: KittyActionOutcome::None,
                };
            };
            if rgba_len > MAX_KITTY_DECODED_BYTES || decoded.len() < expected {
                return KittyApcResult {
                    reply: None,
                    action: KittyActionOutcome::None,
                };
            }
            let mut out = Vec::with_capacity(rgba_len);
            for rgb in decoded[..expected].as_chunks::<3>().0 {
                out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
            (self.active_width, self.active_height, out)
        } else {
            return KittyApcResult {
                reply: None,
                action: KittyActionOutcome::None,
            };
        };

        let id = if self.active_id == 0 {
            self.next_auto_id = self.next_auto_id.wrapping_add(1).max(1);
            self.next_auto_id
        } else {
            self.active_id
        };
        self.next_generation = self.next_generation.wrapping_add(1).max(1);

        let stored_img = StoredImage {
            id,
            generation: self.next_generation,
            width,
            height,
            rgba: Arc::new(rgba),
        };
        if !self.stored.contains_key(&id) && self.stored.len() >= MAX_STORED_IMAGES {
            if let Some(oldest_id) = self
                .stored
                .values()
                .min_by_key(|img| img.generation)
                .map(|img| img.id)
            {
                self.stored.remove(&oldest_id);
            }
        }
        self.stored.insert(id, stored_img.clone());

        // a=t transmits image data without placing it on screen
        if self.active_action == 't' {
            let reply = if self.active_id != 0 && self.active_quiet == 0 {
                Some(format!("\x1b_Gi={id};OK\x1b\\").into_bytes())
            } else {
                None
            };
            return KittyApcResult {
                reply,
                action: KittyActionOutcome::None,
            };
        }

        self.place_image(
            stored_img,
            cursor_col,
            cursor_row,
            term_cols,
            term_rows,
            cell_w,
            cell_h,
            max_inline_height_px,
            alt_screen,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn place_image(
        &mut self,
        img: StoredImage,
        cursor_col: usize,
        cursor_row: usize,
        term_cols: usize,
        term_rows: usize,
        cell_w: usize,
        cell_h: usize,
        max_inline_height_px: usize,
        alt_screen: bool,
    ) -> KittyApcResult {
        let cell_w = cell_w.max(1);
        let cell_h = cell_h.max(1);
        let img_w = img.width.max(1) as usize;
        let img_h = img.height.max(1) as usize;

        let (render_w_px, render_h_px, cols_occupied, rows_occupied) =
            match (self.active_cols, self.active_rows) {
                (Some(c), Some(r)) => {
                    let box_w = c * cell_w;
                    let box_h = r * cell_h;
                    let scale = (box_w as f32 / img_w as f32).min(box_h as f32 / img_h as f32);
                    let rw = ((img_w as f32 * scale).round() as usize).max(1);
                    let rh = ((img_h as f32 * scale).round() as usize).max(1);
                    (rw, rh, c, r)
                }
                (Some(c), None) => {
                    let rw = c * cell_w;
                    let rh = ((img_h as f64 * rw as f64 / img_w as f64).round() as usize).max(1);
                    (rw, rh, c, rh.div_ceil(cell_h).max(1))
                }
                (None, Some(r)) => {
                    let rh = r * cell_h;
                    let rw = ((img_w as f64 * rh as f64 / img_h as f64).round() as usize).max(1);
                    (rw, rh, rw.div_ceil(cell_w).max(1), r)
                }
                (None, None) => {
                    let avail_w = term_cols.saturating_sub(cursor_col).max(1) * cell_w;
                    let avail_h = (term_rows.saturating_sub(1).max(1) * cell_h)
                        .max(max_inline_height_px);
                    let scale = (avail_w as f32 / img_w as f32)
                        .min(avail_h as f32 / img_h as f32)
                        .min(1.0);
                    let rw = ((img_w as f32 * scale).round() as usize).max(1);
                    let rh = ((img_h as f32 * scale).round() as usize).max(1);
                    (rw, rh, rw.div_ceil(cell_w).max(1), rh.div_ceil(cell_h).max(1))
                }
            };

        if self.active_placement_id != 0 {
            self.placements.retain(|p| {
                !(p.alt_screen == alt_screen
                    && p.image_id == img.id
                    && p.placement_id == self.active_placement_id)
            });
        }
        if self.placements.len() >= MAX_PLACEMENTS {
            self.placements.remove(0);
        }

        self.placements.push(KittyPlacement {
            image_id: img.id,
            placement_id: self.active_placement_id,
            generation: img.generation,
            width: img.width,
            height: img.height,
            rgba: img.rgba,
            placed_col: cursor_col,
            placed_row: cursor_row as isize,
            render_w_px,
            render_h_px,
            z_index: self.active_z_index,
            alt_screen,
        });

        let reply = if self.active_id != 0 && self.active_quiet == 0 {
            Some(format!("\x1b_Gi={};OK\x1b\\", img.id).into_bytes())
        } else {
            None
        };

        KittyApcResult {
            reply,
            action: KittyActionOutcome::Placed {
                cols_occupied,
                rows_occupied,
                move_cursor: !self.active_no_cursor_move,
            },
        }
    }
}

fn decode_base64_flex(input: &str) -> Option<Vec<u8>> {
    STANDARD
        .decode(input)
        .or_else(|_| STANDARD_NO_PAD.decode(input.trim_end_matches('=')))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    #[test]
    fn decodes_1x1_png_via_direct_transmission() {
        let mut store = KittyDirectStore::default();
        let cfg = KittyConfig::default();
        let png_1x1 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let res = store.process_apc(
            "a=T,f=100,t=d,i=7,c=20,r=10,m=0",
            png_1x1,
            0,
            0,
            80,
            24,
            9,
            19,
            &cfg,
            false,
        );
        assert!(res.reply.is_some());
        assert_eq!(store.placements.len(), 1);
        assert_eq!((store.placements[0].width, store.placements[0].height), (1, 1));
    }

    #[test]
    fn honors_direct_transmission_disabled_and_guards_oversized_dims() {
        let mut store = KittyDirectStore::default();
        let mut cfg = KittyConfig {
            direct_transmission: false,
            ..Default::default()
        };
        let png_1x1 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let _ = store.process_apc("a=T,f=100,t=d", png_1x1, 0, 0, 80, 24, 9, 19, &cfg, false);
        assert!(store.placements.is_empty());

        cfg.direct_transmission = true;
        let _ = store.process_apc(
            "a=T,f=32,s=4294967295,v=4294967295,t=d",
            "AAAA",
            0,
            0,
            80,
            24,
            9,
            19,
            &cfg,
            false,
        );
        assert!(store.placements.is_empty());
    }

    #[test]
    fn decodes_file_transmission_like_fastfetch_kitty_direct() {
        let mut store = KittyDirectStore::default();
        let cfg = KittyConfig::default();
        let png_1x1 = STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==")
            .unwrap();
        let path = std::env::temp_dir().join("svela_test_kitty_direct.png");
        fs::write(&path, &png_1x1).unwrap();
        let b64_path = STANDARD.encode(path.to_string_lossy().as_bytes());

        let res = store.process_apc(
            "a=T,f=100,t=f,q=2",
            &b64_path,
            0,
            0,
            80,
            24,
            9,
            19,
            &cfg,
            false,
        );
        let _ = fs::remove_file(&path);
        assert!(matches!(res.action, KittyActionOutcome::Placed { cols_occupied: 1, rows_occupied: 1, .. }));
        assert_eq!(store.placements.len(), 1);
    }

    #[test]
    fn decodes_zlib_compressed_rgba() {
        let mut store = KittyDirectStore::default();
        let cfg = KittyConfig::default();
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&[255, 0, 128, 255]).unwrap();
        let compressed = enc.finish().unwrap();
        let b64 = STANDARD.encode(&compressed);

        let _ = store.process_apc(
            "a=T,f=32,s=1,v=1,o=z,t=d,q=2",
            &b64,
            0,
            0,
            80,
            24,
            9,
            19,
            &cfg,
            false,
        );
        assert_eq!(store.placements.len(), 1);
        assert_eq!(store.placements[0].rgba.as_slice(), &[255, 0, 128, 255]);
    }
}
