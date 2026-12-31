mod font;
mod geom;
mod markdown;
mod overlays;

use crate::clipboard::{ClipboardManager, GridPoint, SelectionTarget, TextSelection};
use crate::config::{SvelaConfig, ThemePalette};
use crate::dir_tree::DirTreePanel;
use crate::kitty::KittyDirectStore;
use crate::sv_panel::{SidePreviewPanel, SV_CACHE_ID_BASE};
use crate::term::{CursorShape, TerminalGrid, UnderlineStyle};
use anyhow::Result;
use font::{load_styled_primary_fonts, load_system_fonts, CachedGlyph};
use fontdue::Font;
use geom::{apply_window_border_radius, blend_pixel, draw_underline, fill_rect};
use image::imageops::FilterType;
use image::RgbaImage;
use markdown::MdVisualRow;
use overlays::SvRenderedLine;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use winit::dpi::PhysicalSize;
use winit::window::Window;

pub use overlays::{DirTreeHit, HintsOverlayState, SearchOverlayState};

type CursorSnapshot = (usize, usize, CursorShape, bool);
type ThemeSignature = ([u8; 3], [u8; 3], [u8; 3], u32, u32, u32, usize, usize);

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
    // Dirty-region incremental rendering state
    prev_cursor: Option<CursorSnapshot>,
    prev_had_overlay: bool,
    prev_scroll_off: usize,
    prev_theme_sig: Option<ThemeSignature>,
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
        let (cell_w, cell_h, baseline) =
            compute_cell_metrics(fonts.first(), font_px, cfg.font.line_height);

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
            prev_cursor: None,
            prev_had_overlay: false,
            prev_scroll_off: 0,
            prev_theme_sig: None,
        })
    }

    pub fn invalidate_framebuffer(&mut self) {
        self.prev_theme_sig = None;
    }

    pub fn set_font_size(&mut self, pt: f32, line_height: f32) {
        let font_px = pt.clamp(8.0, 36.0) * self.scale_factor * 1.15;
        let (cell_w, cell_h, baseline) =
            compute_cell_metrics(self.fonts.first(), font_px, line_height);
        self.font_px = font_px;
        self.cell_w = cell_w;
        self.cell_h = cell_h;
        self.baseline = baseline;
        self.glyph_cache.clear();
        self.md_cache_key = None;
        self.invalidate_framebuffer();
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
            self.invalidate_framebuffer();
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
        self.invalidate_framebuffer();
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
    fn draw_terminal_row(
        &mut self,
        w: usize,
        h: usize,
        pad: usize,
        r: usize,
        term: &TerminalGrid,
        palette: &ThemePalette,
        selection: Option<TextSelection>,
        search: Option<&SearchOverlayState<'_>>,
    ) {
        let py = pad + r * self.cell_h;
        if py >= h {
            return;
        }
        let abs_row = term.visible_to_abs_row(r);
        let row_search_slice = search.map(|s| {
            let first = s.matches.partition_point(|m| m.0 < abs_row);
            let mut end = first;
            while end < s.matches.len() && s.matches[end].0 == abs_row {
                end += 1;
            }
            (first, &s.matches[first..end])
        });
        // Pass 1: paint all cell backgrounds, search highlights, and selection highlights first
        // so wide glyphs & Nerd Font icons spanning into adjacent space cells are never clipped.
        for c in 0..term.cols {
            let px = pad + c * self.cell_w;
            if px >= w {
                break;
            }
            let cell = term.visible_cell(r, c);
            if let Some(bg) = term.cell_bg(&cell) {
                fill_rect(&mut self.fb_pixels, w, h, px, py, self.cell_w, self.cell_h, bg, 255);
            }
            if let (Some(s), Some((base_idx, row_matches))) = (search, row_search_slice) {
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
        }

        // Pass 2: paint foreground glyphs, underlines, hyperlinks, and strikethroughs
        for c in 0..term.cols {
            let px = pad + c * self.cell_w;
            if px >= w {
                break;
            }
            let cell = term.visible_cell(r, c);
            if cell.continuation {
                continue;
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
                let next_cell = (c + 1 < term.cols).then(|| term.visible_cell(r, c + 1));
                let is_wide_pair = next_cell.is_some_and(|n| n.continuation);
                let next_is_space =
                    next_cell.is_some_and(|n| !n.continuation && (n.ch == ' ' || n.ch == '\0'));
                let allow_double =
                    is_wide_pair || (font::is_nerd_font_pua(cell.ch) && next_is_space);
                self.draw_cell_char_ex(
                    w,
                    h,
                    px,
                    py,
                    cell.ch,
                    fg,
                    cell.bold,
                    cell.italic,
                    allow_double,
                );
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

    fn draw_cursor(
        &mut self,
        w: usize,
        h: usize,
        pad: usize,
        cursor: CursorSnapshot,
        palette: &ThemePalette,
    ) {
        let (col, row, shape, _) = cursor;
        let cur_x = pad + col * self.cell_w;
        let cur_y = pad + row * self.cell_h;
        match shape {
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

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        cfg: &SvelaConfig,
        term: &mut TerminalGrid,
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
        let pr = ((palette.bg[0] as f32) * alpha_f) as u8;
        let pg = ((palette.bg[1] as f32) * alpha_f) as u8;
        let pb = ((palette.bg[2] as f32) * alpha_f) as u8;
        let bg_px = [pr, pg, pb, bg_a];

        let pad = cfg.window.padding as usize;
        let scroll_off = term.scroll_offset();
        let in_alt = term.is_alt_screen();
        let hist_len = term.scrollback_len();
        let has_kitty = kitty.placements.iter().any(|p| p.alt_screen == in_alt);
        let has_overlay = panel.is_open()
            || dir_tree.is_open()
            || clipboard.is_open()
            || search.is_some()
            || hints.is_some()
            || selection.is_some()
            || (scroll_off > 0 && hist_len > 0)
            || has_kitty;

        let cur_snapshot = if term.cursor_visible && scroll_off == 0 && term.cols > 0 && term.rows > 0 {
            Some((
                term.cursor_x.min(term.cols.saturating_sub(1)),
                term.cursor_y.min(term.rows.saturating_sub(1)),
                term.cursor_shape,
                true,
            ))
        } else {
            None
        };

        let theme_sig: ThemeSignature = (
            palette.bg,
            palette.fg,
            palette.cursor,
            alpha_f.to_bits(),
            cfg.window.padding,
            cfg.window.border_radius,
            w,
            h,
        );

        let full_redraw = term.is_full_dirty()
            || has_overlay
            || self.prev_had_overlay
            || self.prev_scroll_off != scroll_off
            || self.prev_theme_sig != Some(theme_sig);

        let upload_band: Option<(usize, usize)> = if full_redraw {
            // Full framebuffer redraw path
            for px in self.fb_pixels.as_chunks_mut::<4>().0 {
                *px = bg_px;
            }

            // Kitty images beneath text (z < 0)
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

            // Terminal character grid
            for r in 0..term.rows {
                self.draw_terminal_row(w, h, pad, r, term, &palette, selection, search.as_ref());
            }

            // Kitty images above text (z >= 0)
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

            if let Some(cursor) = cur_snapshot {
                self.draw_cursor(w, h, pad, cursor, &palette);
            }

            // Scrollback indicator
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

            // Overlays
            self.sv_rendered_lines.clear();
            self.sv_link_rects.clear();
            let blur_radius = ((cfg.window.blur_radius as f32) * self.scale_factor).round() as usize;
            if panel.is_open() {
                let max_scroll = self.draw_sv_overlay(w, h, cfg, &palette, panel, selection, blur_radius);
                panel.set_max_scroll_line(max_scroll);
            }

            self.dir_tree_row_rects.clear();
            self.dir_tree_panel_w = 0;
            if dir_tree.is_open() {
                self.draw_dir_tree_overlay(w, h, &palette, dir_tree, blur_radius);
            }

            if let Some(search_state) = search {
                self.draw_search_overlay(w, h, &palette, search_state, blur_radius);
            }

            self.clipboard_row_rects.clear();
            if clipboard.is_open() {
                self.draw_clipboard_overlay(w, h, &palette, clipboard, blur_radius);
            }

            if let Some(hints_state) = hints {
                self.draw_hints_overlay(w, h, pad, &palette, hints_state, blur_radius);
            }

            if cfg.window.border_radius > 0
                && self.surface_config.alpha_mode == wgpu::CompositeAlphaMode::PreMultiplied
            {
                let radius_px = (cfg.window.border_radius as f32) * self.scale_factor;
                apply_window_border_radius(&mut self.fb_pixels, w, h, radius_px);
            }

            Some((0, h))
        } else {
            // Fast incremental dirty-row update path: redraw & upload only changed rows
            self.sv_rendered_lines.clear();
            self.sv_link_rects.clear();
            self.dir_tree_row_rects.clear();
            self.dir_tree_panel_w = 0;
            self.clipboard_row_rects.clear();

            if let Some((dirty_mask, min_r, max_r)) =
                compute_dirty_rows(term.rows, term.dirty_rows(), self.prev_cursor, cur_snapshot)
            {
                let mut min_y = (pad + min_r * self.cell_h).min(h);
                let mut max_y = (pad + (max_r + 1) * self.cell_h).min(h);

                for (r, &is_dirty) in dirty_mask.iter().enumerate() {
                    if !is_dirty {
                        continue;
                    }
                    let py = pad + r * self.cell_h;
                    if py >= h {
                        break;
                    }
                    let row_end_y = (py + self.cell_h).min(h);
                    let slice_start = py * w * 4;
                    let slice_end = row_end_y * w * 4;
                    if slice_end <= self.fb_pixels.len() {
                        for px in self.fb_pixels[slice_start..slice_end].as_chunks_mut::<4>().0 {
                            *px = bg_px;
                        }
                    }
                    self.draw_terminal_row(w, h, pad, r, term, &palette, None, None);
                }

                if let Some(cursor) = cur_snapshot {
                    if dirty_mask.get(cursor.1).copied().unwrap_or(false) {
                        self.draw_cursor(w, h, pad, cursor, &palette);
                    }
                }

                if cfg.window.border_radius > 0
                    && self.surface_config.alpha_mode == wgpu::CompositeAlphaMode::PreMultiplied
                {
                    let radius_px = (cfg.window.border_radius as f32) * self.scale_factor;
                    let ri = radius_px.ceil() as usize;
                    if min_y < ri || max_y > h.saturating_sub(ri) {
                        apply_window_border_radius(&mut self.fb_pixels, w, h, radius_px);
                        if min_y < ri {
                            min_y = 0;
                        }
                        if max_y > h.saturating_sub(ri) {
                            max_y = h;
                        }
                    }
                }

                if max_y > min_y {
                    Some((min_y, max_y))
                } else {
                    None
                }
            } else {
                None
            }
        };

        term.clear_dirty();
        self.prev_cursor = cur_snapshot;
        self.prev_had_overlay = has_overlay;
        self.prev_scroll_off = scroll_off;
        self.prev_theme_sig = Some(theme_sig);

        // Upload either the full framebuffer or only the tight vertical dirty sub-rect to GPU
        if let Some((y_start, y_end)) = upload_band {
            let upload_h = y_end.saturating_sub(y_start);
            if upload_h > 0 {
                let byte_start = y_start * w * 4;
                let byte_end = y_end * w * 4;
                if byte_end <= self.fb_pixels.len() {
                    self.queue.write_texture(
                        wgpu::ImageCopyTexture {
                            texture: &self.fb_texture,
                            mip_level: 0,
                            origin: wgpu::Origin3d {
                                x: 0,
                                y: y_start as u32,
                                z: 0,
                            },
                            aspect: wgpu::TextureAspect::All,
                        },
                        &self.fb_pixels[byte_start..byte_end],
                        wgpu::ImageDataLayout {
                            offset: 0,
                            bytes_per_row: Some((w * 4) as u32),
                            rows_per_image: Some(upload_h as u32),
                        },
                        wgpu::Extent3d {
                            width: w as u32,
                            height: upload_h as u32,
                            depth_or_array_layers: 1,
                        },
                    );
                }
            }
        }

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
    pub(super) fn blit_rgba_lanczos(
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
    pub(super) fn blit_rgba_viewport(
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
}

fn compute_cell_metrics(
    font: Option<&Font>,
    font_px: f32,
    line_height: f32,
) -> (usize, usize, usize) {
    let Some(f) = font else {
        return (8, 16, 12);
    };
    let m = f.metrics('0', font_px);
    let cw = (m.advance_width.round() as usize).max(6);
    let ch = ((font_px * line_height.clamp(1.1, 2.2)).round() as usize).max(12);
    let base = if let Some(lm) = f.horizontal_line_metrics(font_px) {
        let ascent = lm.ascent.max(font_px * 0.65);
        let descent = (-lm.descent).max(0.0);
        let natural_h = ascent + descent;
        let top_pad = ((ch as f32) - natural_h).max(0.0) * 0.5;
        (ascent + top_pad).round() as usize
    } else {
        let cap_h = (m.height as f32).max(font_px * 0.72);
        let top_pad = ((ch as f32) - cap_h).max(0.0) * 0.5;
        (top_pad + cap_h).round() as usize
    };
    (cw, ch, base.clamp(1, ch.saturating_sub(2).max(1)))
}

fn compute_dirty_rows(
    rows: usize,
    term_dirty: &[bool],
    prev_cursor: Option<CursorSnapshot>,
    cur_cursor: Option<CursorSnapshot>,
) -> Option<(Vec<bool>, usize, usize)> {
    if rows == 0 {
        return None;
    }
    let mut mask = vec![false; rows];
    for (r, slot) in mask.iter_mut().enumerate() {
        *slot = term_dirty.get(r).copied().unwrap_or(false);
    }
    if prev_cursor != cur_cursor {
        if let Some((_, py, _, _)) = prev_cursor {
            if py < rows {
                mask[py] = true;
            }
        }
        if let Some((_, cy, _, _)) = cur_cursor {
            if cy < rows {
                mask[cy] = true;
            }
        }
    }
    let min_r = mask.iter().position(|&d| d)?;
    let max_r = mask.iter().rposition(|&d| d)?;
    Some((mask, min_r, max_r))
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

#[cfg(test)]
mod dirty_rect_tests {
    use super::*;

    #[test]
    fn computes_tight_dirty_row_band_including_cursor_motion() {
        let clean = vec![false; 10];
        let prev = Some((2, 3, CursorShape::Block, true));
        let cur = Some((4, 3, CursorShape::Block, true));

        // Same cursor & no dirty rows -> nothing to upload
        assert!(compute_dirty_rows(10, &clean, prev, prev).is_none());

        // Cursor moved horizontally on row 3 -> only row 3 dirty
        let (mask, min_r, max_r) = compute_dirty_rows(10, &clean, prev, cur).unwrap();
        assert_eq!((min_r, max_r), (3, 3));
        assert!(mask[3]);

        // Row 7 modified + cursor jumped from row 3 to row 5 -> band [3..=7]
        let mut dirty = vec![false; 10];
        dirty[7] = true;
        let next = Some((0, 5, CursorShape::Bar, true));
        let (mask, min_r, max_r) = compute_dirty_rows(10, &dirty, prev, next).unwrap();
        assert_eq!((min_r, max_r), (3, 7));
        assert!(mask[3] && mask[5] && mask[7] && !mask[4] && !mask[6]);
    }
}
