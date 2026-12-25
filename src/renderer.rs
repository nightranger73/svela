use crate::clipboard::{ClipboardManager, GridPoint, SelectionTarget, TextSelection};
use crate::config::{SvelaConfig, ThemePalette};
use crate::dir_tree::DirTreePanel;
use crate::kitty::KittyDirectStore;
use crate::sv_panel::{format_size_human, PreviewPayload, SidePreviewPanel, SV_CACHE_ID_BASE};
use crate::syntax::{diff_line_kind, highlight_line, DiffLineKind, SyntaxLang};
use crate::term::{CursorShape, ScreenHint, TerminalGrid, UnderlineStyle};
use anyhow::Result;
use fontdue::{Font, FontSettings, Metrics};
use image::imageops::FilterType;
use image::RgbaImage;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::process::Command;
use std::sync::Arc;
use winit::dpi::PhysicalSize;
use winit::window::Window;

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

struct CachedGlyph {
    metrics: Metrics,
    bitmap: Vec<u8>,
    faux_bold: bool,
    faux_italic: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirTreeHit {
    Outside,
    Inside,
    RowToggle(usize),
    RowActivate(usize),
}

const BLIT_WGSL: &str = r#"
struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>( 3.0,  1.0),
        vec2<f32>(-1.0,  1.0)
    );
    var uvs = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 2.0),
        vec2<f32>(2.0, 0.0),
        vec2<f32>(0.0, 0.0)
    );
    var out: VsOut;
    out.pos = vec4<f32>(positions[idx], 0.0, 1.0);
    out.uv = uvs[idx];
    return out;
}

@group(0) @binding(0) var fb_tex: texture_2d<f32>;
@group(0) @binding(1) var fb_sampler: sampler;

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    return textureSample(fb_tex, fb_sampler, in.uv);
}
"#;

const MAX_GLYPH_CACHE_ENTRIES: usize = 4096;

pub struct Renderer {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface_config: wgpu::SurfaceConfiguration,
    supported_alpha_modes: Vec<wgpu::CompositeAlphaMode>,
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    fb_texture: wgpu::Texture,
    fb_bind_group: wgpu::BindGroup,
    fb_pixels: Vec<u8>,
    tex_format: wgpu::TextureFormat,
    fonts: Vec<Font>,
    bold_font: Option<Font>,
    italic_font: Option<Font>,
    bold_italic_font: Option<Font>,
    loaded_font_paths: HashSet<String>,
    probed_fallback_chars: HashSet<char>,
    glyph_cache: HashMap<(char, u32, u8), CachedGlyph>,
    scaled_image_cache: HashMap<(u64, usize, usize), Vec<u8>>,
    md_cache_key: Option<(u64, usize, u32, bool)>,
    md_cache_rows: Vec<MdVisualRow>,
    scale_factor: f32,
    cell_w: usize,
    cell_h: usize,
    baseline: usize,
    font_px: f32,
    sv_rendered_lines: Vec<SvRenderedLine>,
    sv_link_rects: Vec<(usize, usize, usize, usize, String)>,
    clipboard_row_rects: Vec<(usize, usize, usize, usize, usize)>,
    dir_tree_row_rects: Vec<(usize, usize, usize, usize, usize, usize)>,
    dir_tree_panel_w: usize,
}

impl Renderer {
    pub async fn new(window: Arc<Window>, cfg: &SvelaConfig) -> Result<Self> {
        let size = window.inner_size();
        let width = size.width.max(1);
        let height = size.height.max(1);
        let scale_factor = window.scale_factor().clamp(1.0, 3.0) as f32;

        let instance = wgpu::Instance::default();
        let surface = instance.create_surface(window)?;

        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
            })
            .await
            .ok_or_else(|| anyhow::anyhow!("No compatible GPU adapter found"))?;

        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor::default(), None)
            .await?;

        let caps = surface.get_capabilities(&adapter);
        let surface_format = caps
            .formats
            .first()
            .copied()
            .ok_or_else(|| anyhow::anyhow!("Surface reported no supported texture formats"))?;
        let wants_alpha = cfg.window.opacity < 1.0 || cfg.window.border_radius > 0;
        let alpha_mode = if wants_alpha
            && caps
                .alpha_modes
                .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
        {
            wgpu::CompositeAlphaMode::PreMultiplied
        } else {
            caps.alpha_modes
                .first()
                .copied()
                .unwrap_or(wgpu::CompositeAlphaMode::Auto)
        };
        let supported_alpha_modes = caps.alpha_modes;

        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            width,
            height,
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &surface_config);

        let tex_format = if surface_format.is_srgb() {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("svela_blit_shader"),
            source: wgpu::ShaderSource::Wgsl(BLIT_WGSL.into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("svela_fb_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("svela_pipeline_layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("svela_blit_pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: "vs_main",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: "fs_main",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("svela_fb_sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let (fb_texture, fb_bind_group) =
            create_fb_resources(&device, &bind_group_layout, &sampler, width, height, tex_format);

        let font_px = cfg.font.size.clamp(8.0, 36.0) * scale_factor * 1.15;
        let (fonts, loaded_font_paths, primary_path) = load_system_fonts(&cfg.font.family);
        let (bold_font, italic_font, bold_italic_font) =
            load_styled_primary_fonts(&cfg.font.family, primary_path.as_deref());
        let (cell_w, cell_h, baseline) = if let Some(f) = fonts.first() {
            let (m, _) = f.rasterize('0', font_px);
            let cw = (m.advance_width.round() as usize).max(6);
            let ch = ((font_px * cfg.font.line_height.clamp(1.1, 2.2)).round() as usize).max(12);
            let base = (font_px * 0.90).round() as usize;
            (cw, ch, base.min(ch.saturating_sub(2)))
        } else {
            (8, 16, 12)
        };

        Ok(Self {
            surface,
            device,
            queue,
            surface_config,
            supported_alpha_modes,
            pipeline,
            bind_group_layout,
            sampler,
            fb_texture,
            fb_bind_group,
            fb_pixels: vec![0u8; (width * height * 4) as usize],
            tex_format,
            fonts,
            bold_font,
            italic_font,
            bold_italic_font,
            loaded_font_paths,
            probed_fallback_chars: HashSet::new(),
            glyph_cache: HashMap::new(),
            scaled_image_cache: HashMap::new(),
            md_cache_key: None,
            md_cache_rows: Vec::new(),
            scale_factor,
            cell_w,
            cell_h,
            baseline,
            font_px,
            sv_rendered_lines: Vec::new(),
            sv_link_rects: Vec::new(),
            clipboard_row_rects: Vec::new(),
            dir_tree_row_rects: Vec::new(),
            dir_tree_panel_w: 0,
        })
    }

    pub fn set_font_size(&mut self, pt: f32, line_height: f32) {
        let font_px = pt.clamp(8.0, 36.0) * self.scale_factor * 1.15;
        let (cell_w, cell_h, baseline) = if let Some(f) = self.fonts.first() {
            let (m, _) = f.rasterize('0', font_px);
            let cw = (m.advance_width.round() as usize).max(6);
            let ch = ((font_px * line_height.clamp(1.1, 2.2)).round() as usize).max(12);
            let base = (font_px * 0.90).round() as usize;
            (cw, ch, base.min(ch.saturating_sub(2)))
        } else {
            (8, 16, 12)
        };
        self.font_px = font_px;
        self.cell_w = cell_w;
        self.cell_h = cell_h;
        self.baseline = baseline;
        self.glyph_cache.clear();
        self.md_cache_key = None;
    }

    pub fn set_scale_factor(&mut self, scale_factor: f64, font_pt: f32, line_height: f32) {
        let clamped = scale_factor.clamp(1.0, 3.0) as f32;
        if (clamped - self.scale_factor).abs() > 0.01 {
            self.scale_factor = clamped;
            self.set_font_size(font_pt, line_height);
        }
    }

    pub fn set_font_family(&mut self, family: &str, font_pt: f32, line_height: f32) {
        let (fonts, loaded_paths, primary_path) = load_system_fonts(family);
        if !fonts.is_empty() {
            let (bold_font, italic_font, bold_italic_font) =
                load_styled_primary_fonts(family, primary_path.as_deref());
            self.fonts = fonts;
            self.bold_font = bold_font;
            self.italic_font = italic_font;
            self.bold_italic_font = bold_italic_font;
            self.loaded_font_paths = loaded_paths;
            self.probed_fallback_chars.clear();
            self.set_font_size(font_pt, line_height);
        }
    }

    pub fn update_transparency(&mut self, wants_alpha: bool) {
        let desired = if wants_alpha
            && self
                .supported_alpha_modes
                .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
        {
            wgpu::CompositeAlphaMode::PreMultiplied
        } else {
            self.supported_alpha_modes
                .first()
                .copied()
                .unwrap_or(wgpu::CompositeAlphaMode::Auto)
        };
        if self.surface_config.alpha_mode != desired {
            self.surface_config.alpha_mode = desired;
            self.surface.configure(&self.device, &self.surface_config);
        }
    }

    pub fn cell_size(&self) -> (usize, usize) {
        (self.cell_w, self.cell_h)
    }

    pub fn compute_grid_size(&self, width: u32, height: u32, cfg: &SvelaConfig) -> (usize, usize) {
        let pad = cfg.window.padding as usize;
        let usable_w = (width as usize).saturating_sub(pad * 2);
        let usable_h = (height as usize).saturating_sub(pad * 2);
        let cols = (usable_w / self.cell_w.max(1)).max(10);
        let rows = (usable_h / self.cell_h.max(1)).max(4);
        (cols, rows)
    }

    pub fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width == 0 || size.height == 0 {
            return;
        }
        self.surface_config.width = size.width;
        self.surface_config.height = size.height;
        self.surface.configure(&self.device, &self.surface_config);

        let (tex, bg) = create_fb_resources(
            &self.device,
            &self.bind_group_layout,
            &self.sampler,
            size.width,
            size.height,
            self.tex_format,
        );
        self.fb_texture = tex;
        self.fb_bind_group = bg;
        self.fb_pixels
            .resize((size.width * size.height * 4) as usize, 0);
    }

    pub fn hit_test_terminal(
        &self,
        mx: f64,
        my: f64,
        cfg: &SvelaConfig,
        term: &TerminalGrid,
    ) -> Option<GridPoint> {
        let pad = cfg.window.padding as f64;
        if mx < 0.0 || my < 0.0 || term.cols == 0 || term.rows == 0 {
            return None;
        }
        let col = (((mx - pad).max(0.0)) / (self.cell_w.max(1) as f64)).floor() as usize;
        let vis_row = (((my - pad).max(0.0)) / (self.cell_h.max(1) as f64)).floor() as usize;
        let col = col.min(term.cols.saturating_sub(1));
        let vis_row = vis_row.min(term.rows.saturating_sub(1));
        Some(GridPoint {
            row: term.visible_to_abs_row(vis_row),
            col,
        })
    }

    pub fn is_over_sv_text(&self, mx: f64, my: f64) -> bool {
        if self.sv_rendered_lines.is_empty() || mx < 0.0 || my < 0.0 {
            return false;
        }
        let uy = my.round() as usize;
        let first_y = self.sv_rendered_lines[0].y_start;
        let last_y = self.sv_rendered_lines[self.sv_rendered_lines.len() - 1].y_end;
        uy >= first_y && uy <= last_y
    }

    pub fn hit_test_sv_link(&self, mx: f64, my: f64) -> Option<&str> {
        if mx < 0.0 || my < 0.0 {
            return None;
        }
        let ux = mx.round() as usize;
        let uy = my.round() as usize;
        for (x, y, w, h, url) in &self.sv_link_rects {
            if ux >= *x && ux < x + w && uy >= *y && uy < y + h {
                return Some(url.as_str());
            }
        }
        None
    }

    pub fn hit_test_sv_panel(&self, mx: f64, my: f64) -> Option<GridPoint> {
        if self.sv_rendered_lines.is_empty() || mx < 0.0 || my < 0.0 {
            return None;
        }
        let ux = mx.round() as usize;
        let uy = my.round() as usize;
        let row_idx = self
            .sv_rendered_lines
            .iter()
            .position(|l| uy >= l.y_start && uy <= l.y_end)
            .or_else(|| {
                if uy < self.sv_rendered_lines[0].y_start {
                    Some(0)
                } else {
                    Some(self.sv_rendered_lines.len().saturating_sub(1))
                }
            })?;
        let line = &self.sv_rendered_lines[row_idx];
        if line.char_bounds.is_empty() {
            return Some(GridPoint { row: row_idx, col: 0 });
        }
        let mut col = line.char_bounds.len().saturating_sub(1);
        for (i, &(x0, x1)) in line.char_bounds.iter().enumerate() {
            if ux <= x1 || ux < x0 {
                col = i;
                break;
            }
        }
        Some(GridPoint { row: row_idx, col })
    }

    pub fn extract_sv_selection(&self, start: GridPoint, end: GridPoint) -> String {
        if self.sv_rendered_lines.is_empty() {
            return String::new();
        }
        let last_row = end.row.min(self.sv_rendered_lines.len().saturating_sub(1));
        if start.row > last_row {
            return String::new();
        }
        let mut out_lines: Vec<String> = Vec::new();
        for (r, rendered_line) in self
            .sv_rendered_lines
            .iter()
            .enumerate()
            .take(last_row + 1)
            .skip(start.row)
        {
            let chars: Vec<char> = rendered_line.text.chars().collect();
            if chars.is_empty() {
                out_lines.push(String::new());
                continue;
            }
            let c_start = if r == start.row {
                start.col.min(chars.len().saturating_sub(1))
            } else {
                0
            };
            let c_end = if r == last_row {
                end.col.min(chars.len().saturating_sub(1))
            } else {
                chars.len().saturating_sub(1)
            };
            if c_start <= c_end {
                out_lines.push(chars[c_start..=c_end].iter().collect::<String>());
            } else {
                out_lines.push(String::new());
            }
        }
        out_lines.join("\n")
    }

    pub fn hit_test_clipboard_entry(&self, mx: f64, my: f64) -> Option<usize> {
        if mx < 0.0 || my < 0.0 {
            return None;
        }
        let ux = mx.round() as usize;
        let uy = my.round() as usize;
        for &(x, y, w, h, idx) in &self.clipboard_row_rects {
            if ux >= x && ux < x + w && uy >= y && uy < y + h {
                return Some(idx);
            }
        }
        None
    }

    pub fn hit_test_dir_tree(&self, mx: f64, my: f64) -> DirTreeHit {
        if mx < 0.0 || my < 0.0 || self.dir_tree_panel_w == 0 {
            return DirTreeHit::Outside;
        }
        let ux = mx.round() as usize;
        let uy = my.round() as usize;
        if ux > self.dir_tree_panel_w {
            return DirTreeHit::Outside;
        }
        for &(x, y, w, h, toggle_end_x, idx) in &self.dir_tree_row_rects {
            if ux >= x && ux < x + w && uy >= y && uy < y + h {
                if ux <= toggle_end_x {
                    return DirTreeHit::RowToggle(idx);
                }
                return DirTreeHit::RowActivate(idx);
            }
        }
        DirTreeHit::Inside
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        cfg: &SvelaConfig,
        term: &TerminalGrid,
        kitty: &KittyDirectStore,
        panel: &mut SidePreviewPanel,
        dir_tree: &DirTreePanel,
        selection: Option<TextSelection>,
        clipboard: &ClipboardManager,
        search: Option<SearchOverlayState<'_>>,
        hints: Option<HintsOverlayState<'_>>,
    ) {
        let w = self.surface_config.width as usize;
        let h = self.surface_config.height as usize;
        if w == 0 || h == 0 {
            return;
        }

        let palette = cfg.theme.preset.palette();
        let alpha_f = cfg.window.opacity.clamp(0.35, 1.0);
        let bg_a = (alpha_f * 255.0).round() as u8;

        // 1. Clear framebuffer with premultiplied alpha background
        let pr = ((palette.bg[0] as f32) * alpha_f) as u8;
        let pg = ((palette.bg[1] as f32) * alpha_f) as u8;
        let pb = ((palette.bg[2] as f32) * alpha_f) as u8;
        let bg_px = [pr, pg, pb, bg_a];
        for px in self.fb_pixels.as_chunks_mut::<4>().0 {
            *px = bg_px;
        }

        let pad = cfg.window.padding as usize;
        let scroll_off = term.scroll_offset();
        let in_alt = term.is_alt_screen();

        // 2. Render Kitty images beneath text (z < 0) for the active screen, synced with scrollback
        for img in kitty
            .placements
            .iter()
            .filter(|p| p.alt_screen == in_alt && p.z_index < 0)
        {
            let dst_x = pad as isize + (img.placed_col * self.cell_w) as isize;
            let dst_y = pad as isize + (img.placed_row + scroll_off as isize) * (self.cell_h as isize);
            self.blit_rgba_lanczos(
                img.generation,
                w,
                h,
                &img.rgba,
                img.width as usize,
                img.height as usize,
                dst_x,
                dst_y,
                img.render_w_px,
                img.render_h_px,
                true,
            );
        }

        // 3. Render character grid (live or scrollback) with SGR styles, search matches, and font fallback
        for r in 0..term.rows {
            let py = pad + r * self.cell_h;
            if py >= h {
                break;
            }
            let abs_row = term.visible_to_abs_row(r);
            // Pre-slice search matches for this row via binary search (O(log M) per row)
            let row_search_slice = search.as_ref().map(|s| {
                let first = s.matches.partition_point(|m| m.0 < abs_row);
                let mut end = first;
                while end < s.matches.len() && s.matches[end].0 == abs_row {
                    end += 1;
                }
                (first, &s.matches[first..end])
            });
            for c in 0..term.cols {
                let px = pad + c * self.cell_w;
                if px >= w {
                    break;
                }
                let cell = term.visible_cell(r, c);
                if cell.continuation {
                    continue;
                }
                if let Some(bg) = term.cell_bg(&cell) {
                    fill_rect(&mut self.fb_pixels, w, h, px, py, self.cell_w, self.cell_h, bg, 255);
                }
                if let (Some(ref s), Some((base_idx, row_matches))) = (&search, row_search_slice) {
                    for (offset, &(_m_row, m_start, m_end)) in row_matches.iter().enumerate() {
                        if c >= m_start && c <= m_end {
                            let is_active = base_idx + offset == s.active_idx;
                            let hl = if is_active { palette.accent } else { [224, 175, 104] };
                            let alpha = if is_active { 165 } else { 85 };
                            fill_rect(&mut self.fb_pixels, w, h, px, py, self.cell_w, self.cell_h, hl, alpha);
                            break;
                        }
                    }
                }
                if let Some(sel) = selection {
                    if sel.contains(SelectionTarget::Terminal, abs_row, c) {
                        fill_rect(
                            &mut self.fb_pixels,
                            w,
                            h,
                            px,
                            py,
                            self.cell_w,
                            self.cell_h,
                            palette.accent,
                            105,
                        );
                    }
                }
                let base_fg = term.cell_fg(&cell);
                let fg = if cell.dim {
                    [
                        ((base_fg[0] as u16 * 158) / 255) as u8,
                        ((base_fg[1] as u16 * 158) / 255) as u8,
                        ((base_fg[2] as u16 * 158) / 255) as u8,
                    ]
                } else {
                    base_fg
                };
                if cell.ch != ' ' && cell.ch != '\0' {
                    self.draw_cell_char(w, h, px, py, cell.ch, fg, cell.bold, cell.italic);
                }
                if cell.underline != UnderlineStyle::None {
                    let u_color = term.cell_underline_color(&cell).unwrap_or(fg);
                    draw_underline(
                        &mut self.fb_pixels,
                        w,
                        h,
                        px,
                        py,
                        self.cell_w,
                        self.cell_h,
                        self.baseline,
                        cell.underline,
                        u_color,
                    );
                } else if cell.hyperlink_id.is_some() {
                    let uy = (py + self.baseline + 2).min(py + self.cell_h.saturating_sub(1));
                    fill_rect(&mut self.fb_pixels, w, h, px, uy, self.cell_w, 1, palette.accent, 120);
                }
                if cell.strikethrough {
                    let sy = py + (self.cell_h / 2);
                    fill_rect(&mut self.fb_pixels, w, h, px, sy, self.cell_w, 1, fg, 210);
                }
            }
        }

        // 3b. Render Kitty images above text (z >= 0) for the active screen, synced with scrollback
        for img in kitty
            .placements
            .iter()
            .filter(|p| p.alt_screen == in_alt && p.z_index >= 0)
        {
            let dst_x = pad as isize + (img.placed_col * self.cell_w) as isize;
            let dst_y = pad as isize + (img.placed_row + scroll_off as isize) * (self.cell_h as isize);
            self.blit_rgba_lanczos(
                img.generation,
                w,
                h,
                &img.rgba,
                img.width as usize,
                img.height as usize,
                dst_x,
                dst_y,
                img.render_w_px,
                img.render_h_px,
                true,
            );
        }

        // Cursor visible only on the live view (scroll_offset == 0) honoring DECSCUSR shape
        if term.cursor_visible && scroll_off == 0 {
            let cur_x = pad + term.cursor_x.min(term.cols.saturating_sub(1)) * self.cell_w;
            let cur_y = pad + term.cursor_y.min(term.rows.saturating_sub(1)) * self.cell_h;
            match term.cursor_shape {
                CursorShape::Block => {
                    fill_rect(
                        &mut self.fb_pixels,
                        w,
                        h,
                        cur_x,
                        cur_y,
                        self.cell_w.max(2),
                        self.cell_h,
                        palette.cursor,
                        195,
                    );
                }
                CursorShape::Underline => {
                    fill_rect(
                        &mut self.fb_pixels,
                        w,
                        h,
                        cur_x,
                        cur_y + self.cell_h.saturating_sub(3),
                        self.cell_w.max(2),
                        3,
                        palette.cursor,
                        235,
                    );
                }
                CursorShape::Bar => {
                    fill_rect(
                        &mut self.fb_pixels,
                        w,
                        h,
                        cur_x,
                        cur_y,
                        2,
                        self.cell_h,
                        palette.cursor,
                        235,
                    );
                }
            }
        }

        // Minimal right-edge scrollbar indicator when viewing scrollback history
        let hist_len = term.scrollback_len();
        if scroll_off > 0 && hist_len > 0 && h > 24 {
            let total_lines = (hist_len + term.rows) as f32;
            let track_h = h.saturating_sub(16);
            let thumb_h = ((term.rows as f32 / total_lines) * track_h as f32)
                .round()
                .clamp(24.0, track_h as f32) as usize;
            let progress = 1.0 - (scroll_off as f32 / hist_len as f32);
            let thumb_y = 8 + ((track_h.saturating_sub(thumb_h) as f32) * progress).round() as usize;
            fill_rect(
                &mut self.fb_pixels,
                w,
                h,
                w.saturating_sub(6),
                thumb_y,
                4,
                thumb_h,
                palette.accent,
                190,
            );
        }

        // 4. Render sv side overlay panel (when open)
        self.sv_rendered_lines.clear();
        self.sv_link_rects.clear();
        let blur_radius = ((cfg.window.blur_radius as f32) * self.scale_factor).round() as usize;
        if panel.is_open() {
            let max_scroll = self.draw_sv_overlay(w, h, cfg, &palette, panel, selection, blur_radius);
            panel.set_max_scroll_line(max_scroll);
        }

        // 4a. Render left Folder Tree drawer (Ctrl+Super+D)
        self.dir_tree_row_rects.clear();
        self.dir_tree_panel_w = 0;
        if dir_tree.is_open() {
            self.draw_dir_tree_overlay(w, h, &palette, dir_tree, blur_radius);
        }

        // 4b. Render floating scrollback search bar (Ctrl+Shift+F)
        if let Some(search_state) = search {
            self.draw_search_overlay(w, h, &palette, search_state, blur_radius);
        }

        // 4c. Render interactive Clipboard History overlay (Ctrl+Super+V)
        self.clipboard_row_rects.clear();
        if clipboard.is_open() {
            self.draw_clipboard_overlay(w, h, &palette, clipboard, blur_radius);
        }

        // 4d. Render keyboard Quick Hints badges (Ctrl+Shift+H)
        if let Some(hints_state) = hints {
            self.draw_hints_overlay(w, h, pad, &palette, hints_state, blur_radius);
        }

        // 4e. Apply anti-aliased window rounded corners when configured and alpha-capable
        if cfg.window.border_radius > 0
            && self.surface_config.alpha_mode == wgpu::CompositeAlphaMode::PreMultiplied
        {
            let radius_px = (cfg.window.border_radius as f32) * self.scale_factor;
            apply_window_border_radius(&mut self.fb_pixels, w, h, radius_px);
        }

        // 5. Upload framebuffer to GPU texture and draw fullscreen triangle
        self.queue.write_texture(
            wgpu::ImageCopyTexture {
                texture: &self.fb_texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &self.fb_pixels,
            wgpu::ImageDataLayout {
                offset: 0,
                bytes_per_row: Some((w * 4) as u32),
                rows_per_image: Some(h as u32),
            },
            wgpu::Extent3d {
                width: w as u32,
                height: h as u32,
                depth_or_array_layers: 1,
            },
        );

        let frame = match self.surface.get_current_texture() {
            Ok(f) => f,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                self.surface.configure(&self.device, &self.surface_config);
                match self.surface.get_current_texture() {
                    Ok(f) => f,
                    Err(_) => return,
                }
            }
            Err(_) => return,
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("svela_frame_encoder"),
            });

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("svela_blit_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.fb_bind_group, &[]);
            pass.draw(0..3, 0..1);
        }

        self.queue.submit(Some(encoder.finish()));
        frame.present();
    }

    #[allow(clippy::too_many_arguments)]
    fn blit_rgba_lanczos(
        &mut self,
        cache_id: u64,
        fb_w: usize,
        fb_h: usize,
        src: &[u8],
        src_w: usize,
        src_h: usize,
        dst_x: isize,
        dst_y: isize,
        max_w: usize,
        max_h: usize,
        allow_upscale: bool,
    ) {
        if src_w == 0 || src_h == 0 || max_w == 0 || max_h == 0 {
            return;
        }
        let mut scale = (max_w as f32 / src_w as f32).min(max_h as f32 / src_h as f32);
        if !allow_upscale {
            scale = scale.min(1.0);
        }
        let out_w = ((src_w as f32 * scale).round() as usize).max(1);
        let out_h = ((src_h as f32 * scale).round() as usize).max(1);

        let key = (cache_id, out_w, out_h);
        if !self.scaled_image_cache.contains_key(&key) {
            if cache_id >= SV_CACHE_ID_BASE {
                self.scaled_image_cache
                    .retain(|(id, _, _), _| *id < SV_CACHE_ID_BASE || *id == cache_id);
            }
            if self.scaled_image_cache.len() > 24 {
                self.scaled_image_cache.clear();
            }
            let resized = if out_w == src_w && out_h == src_h {
                src.to_vec()
            } else if let Some(img) = RgbaImage::from_raw(src_w as u32, src_h as u32, src.to_vec()) {
                image::imageops::resize(&img, out_w as u32, out_h as u32, FilterType::Lanczos3)
                    .into_raw()
            } else {
                src.to_vec()
            };
            self.scaled_image_cache.insert(key, resized);
        }

        let Some(pixels) = self.scaled_image_cache.get(&key) else {
            return;
        };

        for oy in 0..out_h {
            let dy = dst_y + oy as isize;
            if dy < 0 || dy >= fb_h as isize {
                continue;
            }
            for ox in 0..out_w {
                let dx = dst_x + ox as isize;
                if dx < 0 || dx >= fb_w as isize {
                    continue;
                }
                let s_idx = (oy * out_w + ox) * 4;
                if s_idx + 3 >= pixels.len() {
                    continue;
                }
                let a = pixels[s_idx + 3];
                if a == 0 {
                    continue;
                }
                blend_pixel(
                    &mut self.fb_pixels,
                    fb_w,
                    dx as usize,
                    dy as usize,
                    [pixels[s_idx], pixels[s_idx + 1], pixels[s_idx + 2]],
                    a,
                );
            }
        }
    }

    /// Renders an RGBA image centered inside a viewport rect with zoom, pan, and strict clipping.
    #[allow(clippy::too_many_arguments)]
    fn blit_rgba_viewport(
        &mut self,
        cache_id: u64,
        fb_w: usize,
        fb_h: usize,
        src: &[u8],
        src_w: usize,
        src_h: usize,
        view_x: usize,
        view_y: usize,
        view_w: usize,
        view_h: usize,
        zoom: f32,
        pan_x: f32,
        pan_y: f32,
    ) {
        if src_w == 0 || src_h == 0 || view_w == 0 || view_h == 0 {
            return;
        }
        let fit_scale = (view_w as f32 / src_w as f32)
            .min(view_h as f32 / src_h as f32)
            .min(1.0);
        let scale = (fit_scale * zoom.clamp(0.25, 8.0)).clamp(0.05, 8.0);
        let out_w = ((src_w as f32 * scale).round() as usize).clamp(1, 4096);
        let out_h = ((src_h as f32 * scale).round() as usize).clamp(1, 4096);

        let key = (cache_id, out_w, out_h);
        if !self.scaled_image_cache.contains_key(&key) {
            if cache_id >= SV_CACHE_ID_BASE {
                self.scaled_image_cache
                    .retain(|(id, _, _), _| *id < SV_CACHE_ID_BASE || *id == cache_id);
            }
            if self.scaled_image_cache.len() > 24 {
                self.scaled_image_cache.clear();
            }
            let resized = if out_w == src_w && out_h == src_h {
                src.to_vec()
            } else if let Some(img) = RgbaImage::from_raw(src_w as u32, src_h as u32, src.to_vec()) {
                let filter = if (zoom - 1.0).abs() > 0.05 {
                    FilterType::Triangle
                } else {
                    FilterType::Lanczos3
                };
                image::imageops::resize(&img, out_w as u32, out_h as u32, filter).into_raw()
            } else {
                src.to_vec()
            };
            self.scaled_image_cache.insert(key, resized);
        }

        let Some(pixels) = self.scaled_image_cache.get(&key) else {
            return;
        };

        let dst_x = view_x as isize + ((view_w as isize - out_w as isize) / 2) + pan_x.round() as isize;
        let dst_y = view_y as isize + ((view_h as isize - out_h as isize) / 2) + pan_y.round() as isize;
        let clip_x0 = view_x as isize;
        let clip_y0 = view_y as isize;
        let clip_x1 = (view_x + view_w).min(fb_w) as isize;
        let clip_y1 = (view_y + view_h).min(fb_h) as isize;

        let oy_start = (clip_y0 - dst_y).max(0) as usize;
        let oy_end = (clip_y1 - dst_y).clamp(0, out_h as isize) as usize;
        let ox_start = (clip_x0 - dst_x).max(0) as usize;
        let ox_end = (clip_x1 - dst_x).clamp(0, out_w as isize) as usize;

        for oy in oy_start..oy_end {
            let dy = (dst_y + oy as isize) as usize;
            for ox in ox_start..ox_end {
                let dx = (dst_x + ox as isize) as usize;
                let s_idx = (oy * out_w + ox) * 4;
                if s_idx + 3 >= pixels.len() {
                    continue;
                }
                let a = pixels[s_idx + 3];
                if a == 0 {
                    continue;
                }
                blend_pixel(
                    &mut self.fb_pixels,
                    fb_w,
                    dx,
                    dy,
                    [pixels[s_idx], pixels[s_idx + 1], pixels[s_idx + 2]],
                    a,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_sv_overlay(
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

    fn draw_search_overlay(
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

    fn draw_hints_overlay(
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

    fn draw_clipboard_overlay(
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

    fn draw_dir_tree_overlay(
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

    fn measure_char_advance(&self, ch: char, px: f32) -> usize {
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

    fn draw_markdown_body(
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

    fn draw_char_scaled(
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
    fn draw_text_line(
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

    fn resolve_font_for_char(&mut self, ch: char) -> Option<usize> {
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

    fn draw_char(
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
    fn draw_cell_char(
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

        let style_tag: u8 = 4 | (u8::from(bold) << 1) | u8::from(italic);
        let key = (ch, (self.font_px * 10.0).round() as u32, style_tag);
        if !self.glyph_cache.contains_key(&key) {
            if self.glyph_cache.len() >= MAX_GLYPH_CACHE_ENTRIES {
                self.glyph_cache.clear();
            }
            // Prefer real Bold / Italic / Bold-Italic primary font faces when available
            let styled_hit = match (bold, italic) {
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
                    },
                );
            } else if let Some(font_idx) = self.resolve_font_for_char(ch) {
                let font = &self.fonts[font_idx];
                let mut px = self.font_px;
                if font_idx > 0 {
                    let m = font.metrics(ch, px);
                    if m.advance_width > (self.cell_w as f32) * 1.45 {
                        let scale = ((self.cell_w as f32) * 1.15 / m.advance_width).clamp(0.55, 1.0);
                        px *= scale;
                    }
                }
                let (metrics, bitmap) = font.rasterize(ch, px);
                self.glyph_cache.insert(
                    key,
                    CachedGlyph {
                        metrics,
                        bitmap,
                        faux_bold: bold,
                        faux_italic: italic,
                    },
                );
            }
        }

        if let Some(cached) = self.glyph_cache.get(&key) {
            let metrics = &cached.metrics;
            let bitmap = &cached.bitmap;
            let gx = cell_x as isize + metrics.xmin as isize;
            let gy = cell_y as isize + self.baseline as isize - metrics.height as isize - metrics.ymin as isize;
            for row in 0..metrics.height {
                let dy = gy + row as isize;
                if dy < 0 || dy >= fb_h as isize {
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

#[allow(clippy::too_many_arguments)]
fn draw_underline(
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

/// Renders Unicode block elements (U+2580..=U+259F), sextants (U+1FB00..=U+1FB3B),
/// braille (U+2800..=U+28FF), and box-drawing (U+2500..=U+257F) pixel-aligned
/// to each cell (cell_w x cell_h) to eliminate jagged seams in chafa/TUI apps.
#[allow(clippy::too_many_arguments)]
fn draw_geometric_glyph(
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

fn create_fb_resources(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
) -> (wgpu::Texture, wgpu::BindGroup) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("svela_fb_texture"),
        size: wgpu::Extent3d {
            width: width.max(1),
            height: height.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("svela_fb_bg"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });
    (texture, bind_group)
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

fn load_styled_primary_fonts(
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

fn load_system_fonts(preferred_family: &str) -> (Vec<Font>, HashSet<String>, Option<String>) {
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

#[inline]
fn blend_pixel(fb: &mut [u8], fb_w: usize, x: usize, y: usize, color: [u8; 3], alpha: u8) {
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
fn fill_rect(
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
fn blur_region(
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
fn apply_window_border_radius(fb: &mut [u8], w: usize, h: usize, radius: f32) {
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

fn draw_fallback_glyph(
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

struct SvRenderedLine {
    y_start: usize,
    y_end: usize,
    text: String,
    char_bounds: Vec<(usize, usize)>,
}

#[derive(Copy, Clone)]
struct PanelRect {
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

#[derive(Copy, Clone)]
struct ScaledTextStyle {
    px: f32,
    baseline: usize,
    color: [u8; 3],
    bold: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MdSpan {
    text: String,
    bold: bool,
    italic: bool,
    code: bool,
    link: bool,
    url: Option<String>,
    strike: bool,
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

enum MdVisualRow {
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
