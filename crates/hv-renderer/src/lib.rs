use bytemuck::{Pod, Zeroable};
use egui_wgpu::ScreenDescriptor;
use hv_core::{DecodedImage, TransformMatrix2D, ViewState};
use std::collections::VecDeque;
use std::sync::Arc;
use thiserror::Error;
use wgpu::util::DeviceExt;
use winit::window::Window;

#[derive(Debug, Error)]
pub enum RenderError {
    #[error("Failed to create wgpu surface: {0}")]
    SurfaceCreation(String),
    #[error("No compatible Metal/GPU adapter found")]
    NoAdapter,
    #[error("Failed to request GPU device: {0}")]
    DeviceRequest(String),
    #[error("Image dimensions {0}x{1} exceed maximum GPU texture limit ({2})")]
    TextureTooLarge(u32, u32, u32),
    #[error(
        "VRAM budget exceeded: requested {requested_bytes} bytes, available {available_bytes} bytes (limit {budget_bytes} bytes)"
    )]
    VramBudgetExceeded {
        requested_bytes: usize,
        available_bytes: usize,
        budget_bytes: usize,
    },
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct ImageUniforms {
    viewport_size: [f32; 2],
    display_size: [f32; 2],
    raw_size: [f32; 2],
    pan: [f32; 2],
    uv_matrix: [f32; 4],
    bg_color: [f32; 4],
    zoom: f32,
    gamma: f32,
    filter_mode: u32,
    flags: u32,
}

/// Unique texture cache identity matching a decoded image instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextureKey {
    pub generation: u64,
    pub index: usize,
}

struct GpuImageTexture {
    /// Original logical image dimensions (preserved for zoom, aspect ratio & Webtoon scroll).
    width: u32,
    height: u32,
    /// Actual uploaded Metal texture dimensions (may be downscaled to stay inside VRAM cap).
    tex_width: u32,
    tex_height: u32,
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

/// Default Metal VRAM budget for resident image textures (256 MiB).
pub const DEFAULT_MAX_VRAM_BYTES: usize = 256 * 1024 * 1024;
/// Default maximum number of resident Metal image textures.
pub const DEFAULT_MAX_VRAM_TEXTURES: usize = 12;

struct VramEntry<T> {
    key: TextureKey,
    bytes: usize,
    value: T,
}

/// Strictly hard-capped LRU texture cache (`current_bytes <= max_bytes` and `len <= max_textures`).
/// Evicts non-protected entries BEFORE GPU allocation and returns `false` if room cannot be freed
/// without breaking the hard cap or evicting protected textures.
struct VramTextureCache<T> {
    entries: VecDeque<VramEntry<T>>,
    protected: Vec<TextureKey>,
    current_bytes: usize,
    peak_bytes: usize,
    max_bytes: usize,
    max_textures: usize,
}

impl<T> VramTextureCache<T> {
    fn new(max_bytes: usize, max_textures: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            protected: Vec::new(),
            current_bytes: 0,
            peak_bytes: 0,
            max_bytes: max_bytes.max(1),
            max_textures: max_textures.max(1),
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.protected.clear();
        self.current_bytes = 0;
    }

    fn set_protected(&mut self, keys: &[TextureKey]) {
        self.protected.clear();
        self.protected.extend_from_slice(keys);
    }

    fn is_protected(&self, key: TextureKey) -> bool {
        self.protected.contains(&key)
    }

    fn position(&self, key: TextureKey) -> Option<usize> {
        self.entries.iter().position(|e| e.key == key)
    }

    fn entry_bytes(&self, key: TextureKey) -> Option<usize> {
        self.entries.iter().find(|e| e.key == key).map(|e| e.bytes)
    }

    fn remove_entry(&mut self, key: TextureKey) -> Option<VramEntry<T>> {
        let pos = self.position(key)?;
        let removed = self.entries.remove(pos)?;
        self.current_bytes = self.current_bytes.saturating_sub(removed.bytes);
        Some(removed)
    }

    fn touch(&mut self, key: TextureKey) -> bool {
        if let Some(pos) = self.position(key) {
            if let Some(item) = self.entries.remove(pos) {
                self.entries.push_back(item);
            }
            true
        } else {
            false
        }
    }

    /// Returns the maximum bytes available for one new texture after evicting all non-protected items.
    fn available_bytes_after_eviction(&self) -> usize {
        let mut protected_count = 0usize;
        let mut protected_bytes = 0usize;
        for e in &self.entries {
            if self.is_protected(e.key) {
                protected_count += 1;
                protected_bytes = protected_bytes.saturating_add(e.bytes);
            }
        }
        if protected_count >= self.max_textures {
            return 0;
        }
        self.max_bytes.saturating_sub(protected_bytes)
    }

    /// Evicts oldest non-protected entries BEFORE allocating `incoming_bytes` on the GPU.
    /// Returns `true` ONLY if inserting `incoming_bytes` will stay strictly within
    /// `max_bytes` AND `max_textures`; otherwise returns `false` without over-committing.
    fn make_room_for(&mut self, incoming_bytes: usize) -> bool {
        if incoming_bytes > self.max_bytes {
            return false;
        }
        while self.current_bytes.saturating_add(incoming_bytes) > self.max_bytes
            || self.entries.len() >= self.max_textures
        {
            let Some(victim_pos) = self
                .entries
                .iter()
                .position(|e| !self.is_protected(e.key))
            else {
                // Only protected (currently visible) textures remain; refuse over-allocation.
                return false;
            };
            if let Some(evicted) = self.entries.remove(victim_pos) {
                self.current_bytes = self.current_bytes.saturating_sub(evicted.bytes);
            }
        }
        self.current_bytes.saturating_add(incoming_bytes) <= self.max_bytes
            && self.entries.len() < self.max_textures
    }

    /// Inserts a texture ONLY if it strictly satisfies the hard byte & count invariants.
    fn insert(&mut self, key: TextureKey, bytes: usize, value: T) -> bool {
        if let Some(pos) = self.position(key)
            && let Some(prev) = self.entries.remove(pos)
        {
            self.current_bytes = self.current_bytes.saturating_sub(prev.bytes);
        }
        if !self.make_room_for(bytes) {
            return false;
        }
        self.entries.push_back(VramEntry { key, bytes, value });
        self.current_bytes = self.current_bytes.saturating_add(bytes);
        self.peak_bytes = self.peak_bytes.max(self.current_bytes);
        true
    }

    fn get(&self, idx: usize) -> &T {
        &self.entries[idx].value
    }

    fn find(&self, key: TextureKey) -> Option<&T> {
        self.entries.iter().find(|e| e.key == key).map(|e| &e.value)
    }

    /// Prepares a complete display batch (1P, 2P spread, or up to 8 Webtoon pages) within the
    /// hard VRAM byte & count cap.
    ///
    /// If the combined resident + incoming bytes exceed `max_bytes`, oversized already-resident
    /// textures in the batch are removed FIRST (freeing VRAM before allocating replacements so
    /// peak bytes never exceed `max_bytes`) and re-uploaded within `per_slot_cap`. Already-resident
    /// textures that fit within the budget are touched with zero re-uploads.
    fn prepare_display_batch_with<F>(
        &mut self,
        items: &[(TextureKey, u32, u32)],
        max_dim: u32,
        mut build_value: F,
    ) -> Result<(), RenderError>
    where
        F: FnMut(usize, u32, u32) -> T,
    {
        if items.is_empty() {
            return Ok(());
        }

        // Deduplicate keys while preserving layout order.
        let mut unique: Vec<(usize, TextureKey, u32, u32)> = Vec::with_capacity(items.len());
        for (idx, &(key, w, h)) in items.iter().enumerate() {
            if w == 0 || h == 0 {
                return Err(RenderError::TextureTooLarge(w, h, max_dim));
            }
            if !unique.iter().any(|&(_, k, _, _)| k == key) {
                unique.push((idx, key, w, h));
            }
        }

        if unique.len() > self.max_textures {
            return Err(RenderError::VramBudgetExceeded {
                requested_bytes: self.max_bytes,
                available_bytes: 0,
                budget_bytes: self.max_bytes,
            });
        }

        let batch_keys: Vec<TextureKey> = unique.iter().map(|&(_, k, _, _)| k).collect();
        self.set_protected(&batch_keys);

        // Compute total desired bytes across the whole batch (using existing bytes for cache hits
        // and native/single-slot bytes for misses).
        let mut desired_total_bytes = 0usize;
        for &(_, key, w, h) in &unique {
            let item_bytes = if let Some(existing) = self.entry_bytes(key) {
                existing
            } else if let Some((tw, th)) = fit_dimensions_to_budget(w, h, max_dim, self.max_bytes) {
                (tw as usize).saturating_mul(th as usize).saturating_mul(4)
            } else {
                (w as usize).saturating_mul(h as usize).saturating_mul(4)
            };
            desired_total_bytes = desired_total_bytes.saturating_add(item_bytes);
        }

        let per_slot_cap = if desired_total_bytes > self.max_bytes {
            self.max_bytes / unique.len()
        } else {
            self.max_bytes
        };

        // Pass 1: Re-evaluate & shrink oversized ALREADY-RESIDENT textures FIRST, dropping the
        // oversized GPU texture before allocating its downscaled replacement so peak VRAM stays
        // strictly <= max_bytes.
        for &(orig_idx, key, w, h) in &unique {
            if let Some(existing_bytes) = self.entry_bytes(key)
                && existing_bytes > per_slot_cap
            {
                let Some((tw, th)) = fit_dimensions_to_budget(w, h, max_dim, per_slot_cap) else {
                    return Err(RenderError::VramBudgetExceeded {
                        requested_bytes: existing_bytes,
                        available_bytes: per_slot_cap,
                        budget_bytes: self.max_bytes,
                    });
                };
                let scaled_bytes = (tw as usize).saturating_mul(th as usize).saturating_mul(4);
                let _ = self.remove_entry(key);
                if !self.make_room_for(scaled_bytes) {
                    return Err(RenderError::VramBudgetExceeded {
                        requested_bytes: scaled_bytes,
                        available_bytes: self.available_bytes_after_eviction(),
                        budget_bytes: self.max_bytes,
                    });
                }
                let val = build_value(orig_idx, tw, th);
                if !self.insert(key, scaled_bytes, val) {
                    return Err(RenderError::VramBudgetExceeded {
                        requested_bytes: scaled_bytes,
                        available_bytes: self.available_bytes_after_eviction(),
                        budget_bytes: self.max_bytes,
                    });
                }
            }
        }

        // Pass 2: Touch fitting resident items (zero re-uploads) and upload missing batch items.
        for &(orig_idx, key, w, h) in &unique {
            if self.entry_bytes(key).is_some() {
                self.touch(key);
                continue;
            }
            let avail = self.available_bytes_after_eviction().min(per_slot_cap);
            let Some((tw, th)) = fit_dimensions_to_budget(w, h, max_dim, avail) else {
                let raw_bytes = (w as usize).saturating_mul(h as usize).saturating_mul(4);
                return Err(RenderError::VramBudgetExceeded {
                    requested_bytes: raw_bytes,
                    available_bytes: avail,
                    budget_bytes: self.max_bytes,
                });
            };
            let scaled_bytes = (tw as usize).saturating_mul(th as usize).saturating_mul(4);
            if !self.make_room_for(scaled_bytes) {
                return Err(RenderError::VramBudgetExceeded {
                    requested_bytes: scaled_bytes,
                    available_bytes: avail,
                    budget_bytes: self.max_bytes,
                });
            }
            let val = build_value(orig_idx, tw, th);
            if !self.insert(key, scaled_bytes, val) {
                return Err(RenderError::VramBudgetExceeded {
                    requested_bytes: scaled_bytes,
                    available_bytes: avail,
                    budget_bytes: self.max_bytes,
                });
            }
        }

        Ok(())
    }
}

/// Computes largest aspect-ratio-preserving `(tw, th)` fitting within both `max_dim` and `max_bytes`.
fn fit_dimensions_to_budget(w: u32, h: u32, max_dim: u32, max_bytes: usize) -> Option<(u32, u32)> {
    if w == 0 || h == 0 || max_dim == 0 || max_bytes < 4 {
        return None;
    }
    let max_pixels = (max_bytes / 4) as f64;
    let wf = w as f64;
    let hf = h as f64;
    let dim_scale = (max_dim as f64 / wf).min(max_dim as f64 / hf).min(1.0);
    let pix_scale = (max_pixels / (wf * hf)).sqrt().min(1.0);
    let scale = dim_scale.min(pix_scale);

    let mut tw = ((wf * scale).floor() as u32).clamp(1, max_dim);
    let mut th = ((hf * scale).floor() as u32).clamp(1, max_dim);

    // Guard against rounding pushing `tw * th * 4` 1 row over `max_bytes`
    while (tw as usize).saturating_mul(th as usize).saturating_mul(4) > max_bytes {
        if tw >= th && tw > 1 {
            tw -= 1;
        } else if th > 1 {
            th -= 1;
        } else {
            return None;
        }
    }
    Some((tw, th))
}

/// Fast bilinear downscaler for RGBA8 images so oversized or multi-page Webtoon images
/// remain visible while strictly respecting the 256 MiB Metal VRAM cap.
fn downscale_rgba8(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let sw_u = sw as usize;
    let sh_u = sh as usize;
    let dw_u = dw as usize;
    let dh_u = dh as usize;
    let mut dst = vec![0u8; dw_u * dh_u * 4];
    if sw_u == 0 || sh_u == 0 || src.len() < sw_u * sh_u * 4 {
        return dst;
    }

    let x_scale = sw as f32 / dw as f32;
    let y_scale = sh as f32 / dh as f32;

    for dy in 0..dh_u {
        let sy_f = ((dy as f32 + 0.5) * y_scale - 0.5).clamp(0.0, (sh_u - 1) as f32);
        let y0 = sy_f.floor() as usize;
        let y1 = (y0 + 1).min(sh_u - 1);
        let wy = sy_f - y0 as f32;

        for dx in 0..dw_u {
            let sx_f = ((dx as f32 + 0.5) * x_scale - 0.5).clamp(0.0, (sw_u - 1) as f32);
            let x0 = sx_f.floor() as usize;
            let x1 = (x0 + 1).min(sw_u - 1);
            let wx = sx_f - x0 as f32;

            let i00 = (y0 * sw_u + x0) * 4;
            let i10 = (y0 * sw_u + x1) * 4;
            let i01 = (y1 * sw_u + x0) * 4;
            let i11 = (y1 * sw_u + x1) * 4;
            let out_i = (dy * dw_u + dx) * 4;

            for c in 0..4 {
                let top = src[i00 + c] as f32 * (1.0 - wx) + src[i10 + c] as f32 * wx;
                let bot = src[i01 + c] as f32 * (1.0 - wx) + src[i11 + c] as f32 * wx;
                dst[out_i + c] = (top * (1.0 - wy) + bot * wy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    dst
}

/// Result of attempting to render a single frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameStatus {
    Presented,
    NeedsReconfigure,
    Skipped,
}

const MAX_DRAW_SLOTS: usize = 8;

/// Single image slot for GPU rendering.
#[derive(Debug, Clone, Copy)]
pub struct ImageSlot {
    pub key: TextureKey,
    pub combined_matrix: TransformMatrix2D,
}

/// Explicitly positioned image quad for Webtoon continuous vertical strip rendering.
#[derive(Debug, Clone, Copy)]
pub struct QuadSlot {
    pub key: TextureKey,
    pub combined_matrix: TransformMatrix2D,
    /// Center X offset from viewport center in physical pixels.
    pub offset_x: f32,
    /// Center Y offset from viewport center in physical pixels.
    pub offset_y: f32,
    /// Scale in physical pixels per displayed image texel.
    pub zoom: f32,
}

/// Layout of active image(s) to draw on the Metal canvas (single, two-page spread, or webtoon strip).
#[derive(Debug, Clone)]
pub enum ImageDrawLayout {
    Single(ImageSlot),
    Double {
        left: ImageSlot,
        right: ImageSlot,
        /// Gap between left and right pages in virtual pixels (0.0 for seamless spreads).
        gap_px: f32,
    },
    /// Up to `MAX_DRAW_SLOTS` simultaneously visible images in vertical continuous scroll mode.
    Strip(Vec<QuadSlot>),
}

/// Hardware-accelerated wgpu (Metal) image + egui overlay renderer.
pub struct GpuRenderer {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface_config: wgpu::SurfaceConfiguration,
    image_pipeline: wgpu::RenderPipeline,
    uniform_buffers: Vec<wgpu::Buffer>,
    uniform_bind_groups: Vec<wgpu::BindGroup>,
    texture_bind_group_layout: wgpu::BindGroupLayout,
    linear_sampler: wgpu::Sampler,
    /// Byte-budgeted VRAM LRU cache (max 256 MiB / 12 textures) protecting active visible textures.
    textures: VramTextureCache<GpuImageTexture>,
    egui_renderer: egui_wgpu::Renderer,
    max_texture_dim: u32,
}

impl GpuRenderer {
    pub fn new(window: Arc<Window>) -> Result<Self, RenderError> {
        let size = window.inner_size();
        let width = size.width.max(1);
        let height = size.height.max(1);

        let backends = if cfg!(target_os = "macos") {
            wgpu::Backends::METAL
        } else {
            wgpu::Backends::PRIMARY
        };

        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });

        let surface = instance
            .create_surface(window)
            .map_err(|e| RenderError::SurfaceCreation(e.to_string()))?;

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .map_err(|_| RenderError::NoAdapter)?;

        tracing::info!(
            "Using GPU adapter: {} ({:?})",
            adapter.get_info().name,
            adapter.get_info().backend
        );

        let limits = adapter.limits();
        let max_texture_dim = limits.max_texture_dimension_2d;

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("kkulpix-device"),
            required_features: wgpu::Features::empty(),
            required_limits: limits,
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        }))
        .map_err(|e| RenderError::DeviceRequest(e.to_string()))?;

        let surface_caps = surface.get_capabilities(&adapter);
        // Prefer non-sRGB swapchain (Bgra8Unorm / Rgba8Unorm) so egui renders with accurate sRGB colors,
        // while our image shader performs linear-light filtering and explicit linear->sRGB encoding.
        let surface_format = surface_caps
            .formats
            .iter()
            .copied()
            .find(|f| {
                matches!(
                    f,
                    wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
                )
            })
            .or_else(|| surface_caps.formats.iter().copied().find(|f| !f.is_srgb()))
            .unwrap_or(surface_caps.formats[0]);

        let present_mode = if surface_caps.present_modes.contains(&wgpu::PresentMode::Fifo) {
            wgpu::PresentMode::Fifo
        } else {
            surface_caps.present_modes[0]
        };

        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width,
            height,
            present_mode,
            alpha_mode: surface_caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &surface_config);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kkulpix-image-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/image.wgsl").into()),
        });

        let uniform_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("uniform-bind-group-layout"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
            });

        let texture_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("texture-bind-group-layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            multisampled: false,
                            view_dimension: wgpu::TextureViewDimension::D2,
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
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
            label: Some("image-pipeline-layout"),
            bind_group_layouts: &[
                Some(&uniform_bind_group_layout),
                Some(&texture_bind_group_layout),
            ],
            immediate_size: 0,
        });

        let image_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("image-render-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let default_uniforms = ImageUniforms {
            viewport_size: [width as f32, height as f32],
            display_size: [1.0, 1.0],
            raw_size: [1.0, 1.0],
            pan: [0.0, 0.0],
            uv_matrix: TransformMatrix2D::IDENTITY.as_f32_array(),
            bg_color: [0.078, 0.078, 0.086, 1.0],
            zoom: 1.0,
            gamma: 1.0,
            filter_mode: 2,
            flags: 0,
        };

        let mut uniform_buffers = Vec::with_capacity(MAX_DRAW_SLOTS);
        let mut uniform_bind_groups = Vec::with_capacity(MAX_DRAW_SLOTS);
        for i in 0..MAX_DRAW_SLOTS {
            let buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(&format!("image-uniforms-{i}")),
                contents: bytemuck::bytes_of(&default_uniforms),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            });
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(&format!("uniform-bind-group-{i}")),
                layout: &uniform_bind_group_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buf.as_entire_binding(),
                }],
            });
            uniform_buffers.push(buf);
            uniform_bind_groups.push(bg);
        }

        let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("image-linear-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let egui_renderer = egui_wgpu::Renderer::new(
            &device,
            surface_format,
            egui_wgpu::RendererOptions {
                msaa_samples: 1,
                depth_stencil_format: None,
                dithering: false,
                predictable_texture_filtering: false,
            },
        );

        Ok(Self {
            surface,
            device,
            queue,
            surface_config,
            image_pipeline,
            uniform_buffers,
            uniform_bind_groups,
            texture_bind_group_layout,
            linear_sampler,
            textures: VramTextureCache::new(DEFAULT_MAX_VRAM_BYTES, DEFAULT_MAX_VRAM_TEXTURES),
            egui_renderer,
            max_texture_dim,
        })
    }

    pub fn viewport_size(&self) -> (u32, u32) {
        (self.surface_config.width, self.surface_config.height)
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.surface_config.width = width;
        self.surface_config.height = height;
        self.surface.configure(&self.device, &self.surface_config);
    }

    pub fn clear_vram_textures(&mut self) {
        self.textures.clear();
    }

    /// Marks currently displayed texture keys as protected from LRU VRAM eviction.
    pub fn set_protected_textures(&mut self, keys: &[TextureKey]) {
        self.textures.set_protected(keys);
    }

    /// Currently resident Metal texture pixel bytes.
    pub fn vram_bytes(&self) -> usize {
        self.textures.current_bytes
    }

    /// Peak resident Metal texture pixel bytes observed since startup.
    pub fn peak_vram_bytes(&self) -> usize {
        self.textures.peak_bytes
    }

    pub fn has_texture(&self, key: TextureKey) -> bool {
        self.textures.position(key).is_some()
    }

    /// Background neighbor pre-upload: skips silently when VRAM cannot accommodate the full-res
    /// texture without disturbing protected active textures or exceeding the 256 MiB / 12-item cap.
    pub fn try_ensure_texture_prefetch(&mut self, key: TextureKey, image: &DecodedImage) -> bool {
        if self.textures.touch(key) {
            return true;
        }
        if image.width == 0
            || image.height == 0
            || image.width > self.max_texture_dim
            || image.height > self.max_texture_dim
        {
            return false;
        }
        let tex_bytes = (image.width as usize)
            .saturating_mul(image.height as usize)
            .saturating_mul(4);
        if !self.textures.make_room_for(tex_bytes) {
            return false;
        }
        self.upload_texture_raw(
            key,
            image.width,
            image.height,
            image.width,
            image.height,
            &image.rgba,
        )
    }

    /// Prepares all textures for an active display layout (1P, 2P spread, or Webtoon strip) as
    /// a single budget-aware batch.
    ///
    /// Protects all batch keys together, shrinks any oversized already-resident textures FIRST
    /// (freeing old GPU textures before allocating replacements so peak VRAM stays <= 256 MiB),
    /// skips unnecessary re-uploads for textures that already fit, and uploads missing pages
    /// within the remaining per-slot cap.
    pub fn prepare_display_batch(
        &mut self,
        items: &[(TextureKey, &DecodedImage)],
    ) -> Result<(), RenderError> {
        let specs: Vec<(TextureKey, u32, u32)> = items
            .iter()
            .map(|&(key, img)| (key, img.width, img.height))
            .collect();
        let device = &self.device;
        let queue = &self.queue;
        let layout = &self.texture_bind_group_layout;
        let sampler = &self.linear_sampler;
        let max_dim = self.max_texture_dim;

        self.textures
            .prepare_display_batch_with(&specs, max_dim, |idx, tw, th| {
                let img = items[idx].1;
                create_gpu_image_texture(device, queue, layout, sampler, img, tw, th)
            })
    }

    /// Uploads a decoded RGBA8 image for active display, strictly enforcing the 256 MiB / 12-item
    /// VRAM hard cap. If the image is already resident and exceeds `slot_max_bytes`, drops the
    /// oversized texture FIRST and replaces it with a downscaled copy while preserving logical dims.
    pub fn ensure_texture(
        &mut self,
        key: TextureKey,
        image: &DecodedImage,
    ) -> Result<(), RenderError> {
        self.ensure_texture_for_display(key, image, None)
    }

    pub fn ensure_texture_for_display(
        &mut self,
        key: TextureKey,
        image: &DecodedImage,
        slot_max_bytes: Option<usize>,
    ) -> Result<(), RenderError> {
        if image.width == 0 || image.height == 0 {
            return Err(RenderError::TextureTooLarge(0, 0, self.max_texture_dim));
        }

        let budget_cap = slot_max_bytes
            .unwrap_or(self.textures.max_bytes)
            .min(self.textures.max_bytes);

        if let Some(existing_bytes) = self.textures.entry_bytes(key) {
            if existing_bytes <= budget_cap {
                self.textures.touch(key);
                return Ok(());
            }
            // Existing texture exceeds the new slot cap: drop it FIRST so peak VRAM never spikes.
            let _ = self.textures.remove_entry(key);
        }

        let raw_bytes = (image.width as usize)
            .saturating_mul(image.height as usize)
            .saturating_mul(4);

        // Fast path: upload at full native resolution when it fits within GPU dim & VRAM cap.
        if image.width <= self.max_texture_dim
            && image.height <= self.max_texture_dim
            && raw_bytes <= budget_cap
            && self.textures.make_room_for(raw_bytes)
            && self.upload_texture_raw(
                key,
                image.width,
                image.height,
                image.width,
                image.height,
                &image.rgba,
            )
        {
            return Ok(());
        }

        // Display-downscale fallback: fit within available VRAM after evicting non-protected items.
        let avail = self
            .textures
            .available_bytes_after_eviction()
            .min(budget_cap);
        let Some((tw, th)) =
            fit_dimensions_to_budget(image.width, image.height, self.max_texture_dim, avail)
        else {
            return Err(RenderError::VramBudgetExceeded {
                requested_bytes: raw_bytes,
                available_bytes: avail,
                budget_bytes: self.textures.max_bytes,
            });
        };

        let scaled_bytes = (tw as usize).saturating_mul(th as usize).saturating_mul(4);
        if !self.textures.make_room_for(scaled_bytes) {
            return Err(RenderError::VramBudgetExceeded {
                requested_bytes: scaled_bytes,
                available_bytes: avail,
                budget_bytes: self.textures.max_bytes,
            });
        }

        let scaled_rgba = downscale_rgba8(&image.rgba, image.width, image.height, tw, th);
        if self.upload_texture_raw(key, image.width, image.height, tw, th, &scaled_rgba) {
            Ok(())
        } else {
            Err(RenderError::VramBudgetExceeded {
                requested_bytes: scaled_bytes,
                available_bytes: avail,
                budget_bytes: self.textures.max_bytes,
            })
        }
    }

    fn upload_texture_raw(
        &mut self,
        key: TextureKey,
        orig_w: u32,
        orig_h: u32,
        tex_w: u32,
        tex_h: u32,
        rgba: &[u8],
    ) -> bool {
        let tex_bytes = (tex_w as usize).saturating_mul(tex_h as usize).saturating_mul(4);
        if !self.textures.make_room_for(tex_bytes) {
            return false;
        }
        let gpu_tex = create_gpu_image_texture_raw(
            &self.device,
            &self.queue,
            &self.texture_bind_group_layout,
            &self.linear_sampler,
            orig_w,
            orig_h,
            tex_w,
            tex_h,
            rgba,
        );
        self.textures.insert(key, tex_bytes, gpu_tex)
    }

    /// Updates pixels in an already-resident Metal texture without reallocating (for smooth animation frames).
    pub fn update_texture_pixels(&mut self, key: TextureKey, rgba: &[u8]) {
        let Some(tex) = self.textures.find(key) else {
            return;
        };
        let orig_expected = (tex.width as usize)
            .saturating_mul(tex.height as usize)
            .saturating_mul(4);
        if rgba.len() != orig_expected {
            return;
        }
        let extent = wgpu::Extent3d {
            width: tex.tex_width,
            height: tex.tex_height,
            depth_or_array_layers: 1,
        };
        if tex.tex_width == tex.width && tex.tex_height == tex.height {
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &tex.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                rgba,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * tex.tex_width),
                    rows_per_image: Some(tex.tex_height),
                },
                extent,
            );
        } else {
            let scaled = downscale_rgba8(rgba, tex.width, tex.height, tex.tex_width, tex.tex_height);
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &tex.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &scaled,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * tex.tex_width),
                    rows_per_image: Some(tex.tex_height),
                },
                extent,
            );
        }
    }

    /// Renders the active image(s) (if any) followed by the egui overlay in a single Metal pass.
    pub fn render_frame(
        &mut self,
        layout: Option<&ImageDrawLayout>,
        view_state: &ViewState,
        bg_rgb: [f32; 3],
        egui_ctx: &egui::Context,
        egui_output: egui::FullOutput,
        pixels_per_point: f32,
    ) -> FrameStatus {
        // Always apply egui texture allocations/updates BEFORE acquiring the swapchain texture,
        // so that an Outdated/Occluded frame never drops font-atlas or thumbnail allocations.
        for (id, deltas) in &egui_output.textures_delta.set {
            for delta in deltas {
                self.egui_renderer
                    .update_texture(&self.device, &self.queue, *id, delta);
            }
        }

        let output = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(tex)
            | wgpu::CurrentSurfaceTexture::Suboptimal(tex) => tex,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                for id in &egui_output.textures_delta.free {
                    self.egui_renderer.free_texture(id);
                }
                self.queue.submit([]);
                return FrameStatus::NeedsReconfigure;
            }
            wgpu::CurrentSurfaceTexture::Timeout
            | wgpu::CurrentSurfaceTexture::Occluded
            | wgpu::CurrentSurfaceTexture::Validation => {
                for id in &egui_output.textures_delta.free {
                    self.egui_renderer.free_texture(id);
                }
                self.queue.submit([]);
                return FrameStatus::Skipped;
            }
        };
        let surface_view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kkulpix-frame-encoder"),
            });

        let encode_srgb_flag = if !self.surface_config.format.is_srgb() {
            2u32
        } else {
            0u32
        };
        let flags = u32::from(view_state.transform.invert_colors) | encode_srgb_flag;
        let vw = self.surface_config.width;
        let vh = self.surface_config.height;

        // Prepare up to MAX_DRAW_SLOTS draw calls: `(uniform_slot, texture_index)`
        let mut draw_calls: [(usize, usize); MAX_DRAW_SLOTS] = [(0, 0); MAX_DRAW_SLOTS];
        let mut draw_count = 0usize;

        if let Some(draw_layout) = layout {
            match draw_layout {
                ImageDrawLayout::Single(slot) => {
                    if let Some(tex_idx) = self.textures.position(slot.key) {
                        let tex = self.textures.get(tex_idx);
                        let (disp_w, disp_h) = if slot.combined_matrix.swaps_axes() {
                            (tex.height, tex.width)
                        } else {
                            (tex.width, tex.height)
                        };
                        let zoom = view_state.effective_zoom(disp_w, disp_h, vw, vh);
                        let uniforms = ImageUniforms {
                            viewport_size: [vw as f32, vh as f32],
                            display_size: [disp_w as f32, disp_h as f32],
                            raw_size: [tex.tex_width as f32, tex.tex_height as f32],
                            pan: [view_state.pan_x, view_state.pan_y],
                            uv_matrix: slot.combined_matrix.as_f32_array(),
                            bg_color: [bg_rgb[0], bg_rgb[1], bg_rgb[2], 1.0],
                            zoom,
                            gamma: view_state.transform.gamma,
                            filter_mode: view_state.filter_mode as u32,
                            flags,
                        };
                        self.queue.write_buffer(
                            &self.uniform_buffers[0],
                            0,
                            bytemuck::bytes_of(&uniforms),
                        );
                        draw_calls[0] = (0, tex_idx);
                        draw_count = 1;
                    }
                }
                ImageDrawLayout::Double {
                    left,
                    right,
                    gap_px,
                } => {
                    let left_idx = self.textures.position(left.key);
                    let right_idx = self.textures.position(right.key);

                    if let (Some(l_idx), Some(r_idx)) = (left_idx, right_idx) {
                        let l_tex = self.textures.get(l_idx);
                        let r_tex = self.textures.get(r_idx);
                        let (lw, lh) = if left.combined_matrix.swaps_axes() {
                            (l_tex.height, l_tex.width)
                        } else {
                            (l_tex.width, l_tex.height)
                        };
                        let (rw, rh) = if right.combined_matrix.swaps_axes() {
                            (r_tex.height, r_tex.width)
                        } else {
                            (r_tex.width, r_tex.height)
                        };

                        // Height-normalize both pages to form a seamless unified spread
                        let ref_h = (lh as f32).max(rh as f32).max(1.0);
                        let l_norm = ref_h / (lh as f32).max(1.0);
                        let r_norm = ref_h / (rh as f32).max(1.0);
                        let l_virt_w = lw as f32 * l_norm;
                        let r_virt_w = rw as f32 * r_norm;
                        let total_virt_w = l_virt_w + *gap_px + r_virt_w;

                        let spread_zoom = view_state.effective_zoom(
                            total_virt_w.round().max(1.0) as u32,
                            ref_h.round().max(1.0) as u32,
                            vw,
                            vh,
                        );

                        let total_screen_w = total_virt_w * spread_zoom;
                        let l_screen_w = l_virt_w * spread_zoom;
                        let r_screen_w = r_virt_w * spread_zoom;

                        let l_offset_x = -total_screen_w * 0.5 + l_screen_w * 0.5;
                        let r_offset_x = total_screen_w * 0.5 - r_screen_w * 0.5;

                        let u_left = ImageUniforms {
                            viewport_size: [vw as f32, vh as f32],
                            display_size: [lw as f32, lh as f32],
                            raw_size: [l_tex.tex_width as f32, l_tex.tex_height as f32],
                            pan: [view_state.pan_x + l_offset_x, view_state.pan_y],
                            uv_matrix: left.combined_matrix.as_f32_array(),
                            bg_color: [bg_rgb[0], bg_rgb[1], bg_rgb[2], 1.0],
                            zoom: l_norm * spread_zoom,
                            gamma: view_state.transform.gamma,
                            filter_mode: view_state.filter_mode as u32,
                            flags,
                        };
                        let u_right = ImageUniforms {
                            viewport_size: [vw as f32, vh as f32],
                            display_size: [rw as f32, rh as f32],
                            raw_size: [r_tex.tex_width as f32, r_tex.tex_height as f32],
                            pan: [view_state.pan_x + r_offset_x, view_state.pan_y],
                            uv_matrix: right.combined_matrix.as_f32_array(),
                            bg_color: [bg_rgb[0], bg_rgb[1], bg_rgb[2], 1.0],
                            zoom: r_norm * spread_zoom,
                            gamma: view_state.transform.gamma,
                            filter_mode: view_state.filter_mode as u32,
                            flags,
                        };

                        self.queue.write_buffer(
                            &self.uniform_buffers[0],
                            0,
                            bytemuck::bytes_of(&u_left),
                        );
                        self.queue.write_buffer(
                            &self.uniform_buffers[1],
                            0,
                            bytemuck::bytes_of(&u_right),
                        );
                        draw_calls[0] = (0, l_idx);
                        draw_calls[1] = (1, r_idx);
                        draw_count = 2;
                    }
                }
                ImageDrawLayout::Strip(quads) => {
                    for quad in quads.iter().take(MAX_DRAW_SLOTS) {
                        let Some(tex_idx) = self.textures.position(quad.key) else {
                            continue;
                        };
                        let tex = self.textures.get(tex_idx);
                        let (disp_w, disp_h) = if quad.combined_matrix.swaps_axes() {
                            (tex.height, tex.width)
                        } else {
                            (tex.width, tex.height)
                        };
                        let uniforms = ImageUniforms {
                            viewport_size: [vw as f32, vh as f32],
                            display_size: [disp_w as f32, disp_h as f32],
                            raw_size: [tex.tex_width as f32, tex.tex_height as f32],
                            pan: [quad.offset_x, quad.offset_y],
                            uv_matrix: quad.combined_matrix.as_f32_array(),
                            bg_color: [bg_rgb[0], bg_rgb[1], bg_rgb[2], 1.0],
                            zoom: quad.zoom,
                            gamma: view_state.transform.gamma,
                            filter_mode: view_state.filter_mode as u32,
                            flags,
                        };
                        self.queue.write_buffer(
                            &self.uniform_buffers[draw_count],
                            0,
                            bytemuck::bytes_of(&uniforms),
                        );
                        draw_calls[draw_count] = (draw_count, tex_idx);
                        draw_count += 1;
                    }
                }
            }
        }

        // Prepare egui geometry buffers
        let screen_descriptor = ScreenDescriptor {
            size_in_pixels: [self.surface_config.width, self.surface_config.height],
            pixels_per_point,
        };

        let paint_jobs = egui_ctx.tessellate(egui_output.shapes, egui_output.pixels_per_point);
        self.egui_renderer.update_buffers(
            &self.device,
            &self.queue,
            &mut encoder,
            &paint_jobs,
            &screen_descriptor,
        );

        // Render pass: clear background -> draw 1 or 2 image quads -> draw egui overlay
        {
            let render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("kkulpix-main-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &surface_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: bg_rgb[0] as f64,
                            g: bg_rgb[1] as f64,
                            b: bg_rgb[2] as f64,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            let mut render_pass = render_pass.forget_lifetime();

            if draw_count > 0 {
                render_pass.set_pipeline(&self.image_pipeline);
                for &(u_slot, tex_idx) in &draw_calls[..draw_count] {
                    render_pass.set_bind_group(0, &self.uniform_bind_groups[u_slot], &[]);
                    render_pass.set_bind_group(1, &self.textures.get(tex_idx).bind_group, &[]);
                    render_pass.draw(0..3, 0..1);
                }
            }

            self.egui_renderer
                .render(&mut render_pass, &paint_jobs, &screen_descriptor);
        }

        for id in &egui_output.textures_delta.free {
            self.egui_renderer.free_texture(id);
        }

        self.queue.submit(std::iter::once(encoder.finish()));
        self.queue.present(output);
        FrameStatus::Presented
    }
}

fn create_gpu_image_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    image: &DecodedImage,
    tex_w: u32,
    tex_h: u32,
) -> GpuImageTexture {
    if tex_w == image.width && tex_h == image.height {
        create_gpu_image_texture_raw(
            device,
            queue,
            layout,
            sampler,
            image.width,
            image.height,
            tex_w,
            tex_h,
            &image.rgba,
        )
    } else {
        let scaled = downscale_rgba8(&image.rgba, image.width, image.height, tex_w, tex_h);
        create_gpu_image_texture_raw(
            device,
            queue,
            layout,
            sampler,
            image.width,
            image.height,
            tex_w,
            tex_h,
            &scaled,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn create_gpu_image_texture_raw(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    orig_w: u32,
    orig_h: u32,
    tex_w: u32,
    tex_h: u32,
    rgba: &[u8],
) -> GpuImageTexture {
    let extent = wgpu::Extent3d {
        width: tex_w,
        height: tex_h,
        depth_or_array_layers: 1,
    };

    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("hv-image-tex"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });

    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4 * tex_w),
            rows_per_image: Some(tex_h),
        },
        extent,
    );

    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("hv-image-bind-group"),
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

    GpuImageTexture {
        width: orig_w,
        height: orig_h,
        tex_width: tex_w,
        tex_height: tex_h,
        texture,
        bind_group,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vram_cache_evicts_before_insert_and_protects_active_textures() {
        let tex_bytes = 4096 * 4096 * 4; // 64 MiB each
        let mut cache =
            VramTextureCache::<u32>::new(DEFAULT_MAX_VRAM_BYTES, DEFAULT_MAX_VRAM_TEXTURES);

        let active_key = TextureKey {
            generation: 1,
            index: 0,
        };
        cache.set_protected(&[active_key]);

        for i in 0..12 {
            let key = TextureKey {
                generation: 1,
                index: i,
            };
            assert!(cache.insert(key, tex_bytes, i as u32));
        }

        assert_eq!(cache.current_bytes, 256 * 1024 * 1024);
        assert_eq!(cache.peak_bytes, 256 * 1024 * 1024);
        assert!(cache.position(active_key).is_some());
    }

    #[test]
    fn vram_cache_refuses_allocation_when_protected_entries_fill_budget() {
        let tex_bytes = 64 * 1024 * 1024; // 64 MiB each
        let mut cache =
            VramTextureCache::<u32>::new(DEFAULT_MAX_VRAM_BYTES, DEFAULT_MAX_VRAM_TEXTURES);

        let protected: Vec<TextureKey> = (0..4)
            .map(|i| TextureKey {
                generation: 1,
                index: i,
            })
            .collect();
        cache.set_protected(&protected);

        for (i, &key) in protected.iter().enumerate() {
            assert!(cache.insert(key, tex_bytes, i as u32));
        }
        assert_eq!(cache.current_bytes, 256 * 1024 * 1024);

        // Attempting to add a 5th 64 MiB texture MUST fail instead of pushing cache to 320 MiB!
        let extra = TextureKey {
            generation: 1,
            index: 4,
        };
        assert!(!cache.make_room_for(tex_bytes));
        assert!(!cache.insert(extra, tex_bytes, 4));
        assert_eq!(cache.current_bytes, 256 * 1024 * 1024);
        assert_eq!(cache.peak_bytes, 256 * 1024 * 1024);
        for &key in &protected {
            assert!(cache.position(key).is_some());
        }
    }

    #[test]
    fn vram_cache_refuses_oversized_single_texture_and_downscales_cleanly() {
        let mut cache =
            VramTextureCache::<u32>::new(DEFAULT_MAX_VRAM_BYTES, DEFAULT_MAX_VRAM_TEXTURES);
        let oversized = 300 * 1024 * 1024; // 300 MiB > 256 MiB cap
        let key = TextureKey {
            generation: 1,
            index: 0,
        };
        assert!(!cache.make_room_for(oversized));
        assert!(!cache.insert(key, oversized, 0));
        assert_eq!(cache.current_bytes, 0);
        assert_eq!(cache.peak_bytes, 0);

        // Display downscale calculation fits a 10000x8000 (320 MiB) image strictly inside 256 MiB
        let (tw, th) = fit_dimensions_to_budget(10_000, 8_000, 16_384, DEFAULT_MAX_VRAM_BYTES)
            .expect("should fit via downscale");
        let scaled_bytes = (tw as usize) * (th as usize) * 4;
        assert!(scaled_bytes <= DEFAULT_MAX_VRAM_BYTES);
        assert!(cache.insert(key, scaled_bytes, 0));
        assert!(cache.current_bytes <= DEFAULT_MAX_VRAM_BYTES);
    }

    #[test]
    fn vram_cache_holds_eight_webtoon_pages_simultaneously_within_budget() {
        let mut cache =
            VramTextureCache::<u32>::new(DEFAULT_MAX_VRAM_BYTES, DEFAULT_MAX_VRAM_TEXTURES);
        let keys: Vec<TextureKey> = (0..8)
            .map(|i| TextureKey {
                generation: 1,
                index: i,
            })
            .collect();
        cache.set_protected(&keys);

        let per_slot = DEFAULT_MAX_VRAM_BYTES / keys.len(); // 32 MiB each
        for (i, &key) in keys.iter().enumerate() {
            let (tw, th) = fit_dimensions_to_budget(4096, 4096, 16_384, per_slot).unwrap();
            let bytes = (tw as usize) * (th as usize) * 4;
            assert!(bytes <= per_slot);
            assert!(cache.insert(key, bytes, i as u32));
        }

        // All 8 visible Webtoon pages must remain resident simultaneously with zero evictions
        assert_eq!(cache.entries.len(), 8);
        assert!(cache.current_bytes <= DEFAULT_MAX_VRAM_BYTES);
        assert!(cache.peak_bytes <= DEFAULT_MAX_VRAM_BYTES);
        for &key in &keys {
            assert!(cache.position(key).is_some());
        }
    }

    #[test]
    fn resident_1p_large_texture_shrinks_before_2p_upload_within_256mib_peak() {
        let mut cache =
            VramTextureCache::<(u32, u32)>::new(DEFAULT_MAX_VRAM_BYTES, DEFAULT_MAX_VRAM_TEXTURES);
        let k0 = TextureKey {
            generation: 1,
            index: 0,
        };
        let k1 = TextureKey {
            generation: 1,
            index: 1,
        };
        // 8192 x 6400 x 4 = 200 MiB each
        let (w, h) = (8192u32, 6400u32);
        let mut uploads = Vec::new();

        // Step 1: 1P loads page 0 at full 200 MiB
        cache
            .prepare_display_batch_with(&[(k0, w, h)], 16_384, |_, tw, th| {
                uploads.push((k0, tw, th));
                (tw, th)
            })
            .unwrap();
        assert_eq!(cache.entry_bytes(k0), Some(200 * 1024 * 1024));
        assert_eq!(uploads.len(), 1);

        // Step 2: Switch 1P -> 2P with page 1 (200 MiB). Page 0 MUST shrink FIRST before page 1
        // uploads so current_bytes and peak_bytes NEVER exceed 256 MiB!
        uploads.clear();
        let batch = [(k0, w, h), (k1, w, h)];
        cache
            .prepare_display_batch_with(&batch, 16_384, |idx, tw, th| {
                let key = batch[idx].0;
                uploads.push((key, tw, th));
                (tw, th)
            })
            .unwrap();

        assert_eq!(uploads.len(), 2);
        assert_eq!(uploads[0].0, k0, "oversized resident page 0 must shrink first");
        assert_eq!(uploads[1].0, k1);
        assert!(cache.entry_bytes(k0).unwrap() <= DEFAULT_MAX_VRAM_BYTES / 2);
        assert!(cache.entry_bytes(k1).unwrap() <= DEFAULT_MAX_VRAM_BYTES / 2);
        assert!(cache.current_bytes <= DEFAULT_MAX_VRAM_BYTES);
        assert!(cache.peak_bytes <= DEFAULT_MAX_VRAM_BYTES);
        assert_eq!(cache.entries.len(), 2);

        // Step 3: Calling 2P again with same keys performs ZERO unnecessary re-uploads
        uploads.clear();
        cache
            .prepare_display_batch_with(&batch, 16_384, |idx, tw, th| {
                uploads.push((batch[idx].0, tw, th));
                (tw, th)
            })
            .unwrap();
        assert!(uploads.is_empty(), "already-fitting 2P textures must not re-upload");
    }

    #[test]
    fn resident_1p_large_texture_shrinks_on_webtoon_transition_and_toggles_without_extra_uploads() {
        let mut cache =
            VramTextureCache::<(u32, u32)>::new(DEFAULT_MAX_VRAM_BYTES, DEFAULT_MAX_VRAM_TEXTURES);
        let keys: Vec<TextureKey> = (0..6)
            .map(|i| TextureKey {
                generation: 1,
                index: i,
            })
            .collect();

        // Start in 1P with page 0 at 200 MiB (8192 x 6400)
        cache
            .prepare_display_batch_with(&[(keys[0], 8192, 6400)], 16_384, |_, tw, th| (tw, th))
            .unwrap();
        assert_eq!(cache.entry_bytes(keys[0]), Some(200 * 1024 * 1024));

        // Switch to Webtoon with 6 large pages (page 0 = 200 MiB, pages 1..5 = 100 MiB each: 5120x5120)
        let webtoon_batch = [
            (keys[0], 8192, 6400),
            (keys[1], 5120, 5120),
            (keys[2], 5120, 5120),
            (keys[3], 5120, 5120),
            (keys[4], 5120, 5120),
            (keys[5], 5120, 5120),
        ];
        let mut upload_count = 0usize;
        cache
            .prepare_display_batch_with(&webtoon_batch, 16_384, |_, tw, th| {
                upload_count += 1;
                (tw, th)
            })
            .unwrap();

        assert_eq!(upload_count, 6);
        assert_eq!(cache.entries.len(), 6);
        assert!(cache.current_bytes <= DEFAULT_MAX_VRAM_BYTES);
        assert!(cache.peak_bytes <= DEFAULT_MAX_VRAM_BYTES);
        for &k in &keys {
            assert!(cache.position(k).is_some());
            assert!(cache.entry_bytes(k).unwrap() <= DEFAULT_MAX_VRAM_BYTES / 6);
        }

        // Next Webtoon frame + toggle to 2P + toggle to 1P must perform ZERO unnecessary re-uploads
        upload_count = 0;
        cache
            .prepare_display_batch_with(&webtoon_batch, 16_384, |_, tw, th| {
                upload_count += 1;
                (tw, th)
            })
            .unwrap();
        cache
            .prepare_display_batch_with(&webtoon_batch[..2], 16_384, |_, tw, th| {
                upload_count += 1;
                (tw, th)
            })
            .unwrap();
        cache
            .prepare_display_batch_with(&webtoon_batch[..1], 16_384, |_, tw, th| {
                upload_count += 1;
                (tw, th)
            })
            .unwrap();
        assert_eq!(upload_count, 0);
        assert!(cache.entries.len() <= DEFAULT_MAX_VRAM_TEXTURES);
        assert!(cache.peak_bytes <= DEFAULT_MAX_VRAM_BYTES);
    }

    #[test]
    fn transition_to_2p_skips_shrinking_when_combined_bytes_already_fit_budget() {
        let mut cache =
            VramTextureCache::<(u32, u32)>::new(DEFAULT_MAX_VRAM_BYTES, DEFAULT_MAX_VRAM_TEXTURES);
        let k0 = TextureKey {
            generation: 1,
            index: 0,
        };
        let k1 = TextureKey {
            generation: 1,
            index: 1,
        };

        // Page 0 = 200 MiB (8192 x 6400), Page 1 = 16 MiB (2048 x 2048) -> total 216 MiB <= 256 MiB
        cache
            .prepare_display_batch_with(&[(k0, 8192, 6400)], 16_384, |_, tw, th| (tw, th))
            .unwrap();

        let mut uploaded_keys = Vec::new();
        let batch = [(k0, 8192, 6400), (k1, 2048, 2048)];
        cache
            .prepare_display_batch_with(&batch, 16_384, |idx, tw, th| {
                uploaded_keys.push(batch[idx].0);
                (tw, th)
            })
            .unwrap();

        assert_eq!(uploaded_keys, vec![k1], "page 0 should NOT be re-uploaded when 200+16 <= 256 MiB");
        assert_eq!(cache.entry_bytes(k0), Some(200 * 1024 * 1024));
        assert_eq!(cache.entry_bytes(k1), Some(16 * 1024 * 1024));
        assert!(cache.peak_bytes <= DEFAULT_MAX_VRAM_BYTES);
    }
}
