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
    width: u32,
    height: u32,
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

/// Byte-budgeted LRU texture cache that evicts non-protected entries BEFORE new GPU allocations
/// so neither steady-state VRAM nor upload-time peak VRAM balloons on large images.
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

    /// Evicts oldest non-protected entries BEFORE allocating `incoming_bytes` on the GPU.
    fn make_room_for(&mut self, incoming_bytes: usize) {
        while self.current_bytes.saturating_add(incoming_bytes) > self.max_bytes
            || self.entries.len() >= self.max_textures
        {
            let Some(victim_pos) = self
                .entries
                .iter()
                .position(|e| !self.is_protected(e.key))
            else {
                // Only protected (currently visible) textures remain; never evict them mid-frame.
                break;
            };
            if let Some(evicted) = self.entries.remove(victim_pos) {
                self.current_bytes = self.current_bytes.saturating_sub(evicted.bytes);
            }
        }
    }

    fn insert(&mut self, key: TextureKey, bytes: usize, value: T) {
        if let Some(pos) = self.position(key)
            && let Some(prev) = self.entries.remove(pos)
        {
            self.current_bytes = self.current_bytes.saturating_sub(prev.bytes);
        }
        self.entries.push_back(VramEntry { key, bytes, value });
        self.current_bytes = self.current_bytes.saturating_add(bytes);
        self.peak_bytes = self.peak_bytes.max(self.current_bytes);
    }

    fn get(&self, idx: usize) -> &T {
        &self.entries[idx].value
    }

    fn find(&self, key: TextureKey) -> Option<&T> {
        self.entries.iter().find(|e| e.key == key).map(|e| &e.value)
    }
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

    /// Uploads a decoded RGBA8 image to a Metal texture if not already resident in VRAM,
    /// evicting non-protected LRU textures BEFORE allocating to stay within the VRAM byte budget.
    pub fn ensure_texture(
        &mut self,
        key: TextureKey,
        image: &DecodedImage,
    ) -> Result<(), RenderError> {
        if self.textures.touch(key) {
            return Ok(());
        }

        if image.width > self.max_texture_dim || image.height > self.max_texture_dim {
            return Err(RenderError::TextureTooLarge(
                image.width,
                image.height,
                self.max_texture_dim,
            ));
        }

        let tex_bytes = (image.width as usize)
            .saturating_mul(image.height as usize)
            .saturating_mul(4);

        // Evict oldest non-protected textures BEFORE allocating the new Metal texture!
        self.textures.make_room_for(tex_bytes);

        let extent = wgpu::Extent3d {
            width: image.width,
            height: image.height,
            depth_or_array_layers: 1,
        };

        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("hv-image-tex"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });

        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &image.rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * image.width),
                rows_per_image: Some(image.height),
            },
            extent,
        );

        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("hv-image-bind-group"),
            layout: &self.texture_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
            ],
        });

        self.textures.insert(
            key,
            tex_bytes,
            GpuImageTexture {
                width: image.width,
                height: image.height,
                texture,
                bind_group,
            },
        );

        Ok(())
    }

    /// Updates pixels in an already-resident Metal texture without reallocating (for smooth animation frames).
    pub fn update_texture_pixels(&mut self, key: TextureKey, rgba: &[u8]) {
        let Some(tex) = self.textures.find(key) else {
            return;
        };
        let expected = (tex.width as usize)
            .saturating_mul(tex.height as usize)
            .saturating_mul(4);
        if rgba.len() != expected {
            return;
        }
        let extent = wgpu::Extent3d {
            width: tex.width,
            height: tex.height,
            depth_or_array_layers: 1,
        };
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
                bytes_per_row: Some(4 * tex.width),
                rows_per_image: Some(tex.height),
            },
            extent,
        );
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
                            raw_size: [tex.width as f32, tex.height as f32],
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
                            raw_size: [l_tex.width as f32, l_tex.height as f32],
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
                            raw_size: [r_tex.width as f32, r_tex.height as f32],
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
                            raw_size: [tex.width as f32, tex.height as f32],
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vram_cache_evicts_before_insert_and_protects_active_textures() {
        // 256 MiB budget, 12 texture cap; each 4096x4096 RGBA texture = 64 MiB
        let tex_bytes = 4096 * 4096 * 4;
        let mut cache = VramTextureCache::<u32>::new(DEFAULT_MAX_VRAM_BYTES, DEFAULT_MAX_VRAM_TEXTURES);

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
            cache.make_room_for(tex_bytes);
            cache.insert(key, tex_bytes, i as u32);
        }

        // Steady-state AND peak VRAM bytes must NEVER exceed 256 MiB (4 × 64 MiB),
        // unlike count-only 12 × 64 MiB = 768 MiB!
        assert_eq!(cache.current_bytes, 256 * 1024 * 1024);
        assert_eq!(cache.peak_bytes, 256 * 1024 * 1024);
        // Active protected texture must still be resident
        assert!(cache.position(active_key).is_some());
    }
}
