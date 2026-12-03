//! The blur behind the raised bottom screen.

use super::{Gpu, rect_bind_group, screens_bind_group};

/// Lines the top screen is blurred at, at most; the blur then halves this
/// `BLUR_LEVELS` times and doubles back up, so it looks the same at any
/// window size from 540 lines up.
const BLUR_HEIGHT: u32 = 540;
const BLUR_LEVELS: usize = 2;

const BLUR_SHADER: &str = include_str!("blur.wgsl");

/// The top screen blurred behind the raised bottom screen: drawn into the
/// first of a chain of textures, each half the size of the one before,
/// halved down the chain and doubled back up it (a dual Kawase blur), so
/// the first ends up blurred.
pub(super) struct Blur {
    /// The first texture's size.
    pub(super) size: (u32, u32),
    pub(super) levels: Vec<wgpu::TextureView>,
    down: wgpu::RenderPipeline,
    up: wgpu::RenderPipeline,
    /// Reading level `i`, to draw level `i + 1`.
    down_groups: Vec<wgpu::BindGroup>,
    /// Reading level `i + 1`, to draw level `i`.
    up_groups: Vec<wgpu::BindGroup>,
    /// The first level, for drawing over the window.
    pub(super) shown: wgpu::BindGroup,
    /// All of the first level (`View::rect` for it).
    pub(super) whole: wgpu::BindGroup,
}

impl Blur {
    pub(super) fn new(gpu: &Gpu, size: (u32, u32)) -> Self {
        let device = &gpu.device;
        let mut levels = Vec::new();
        let mut sizes = Vec::new();
        for level in 0..=BLUR_LEVELS {
            let (width, height) = ((size.0 >> level).max(1), (size.1 >> level).max(1));
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("top screen blur"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: gpu.format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            levels.push(texture.create_view(&wgpu::TextureViewDescriptor::default()));
            sizes.push((width as f32, height as f32));
        }
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("top screen blur layout"),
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
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let group = |source: usize, spread: f32| {
            let (width, height) = sizes[source];
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("top screen blur spread"),
                size: 16,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            gpu.queue.write_buffer(
                &buffer,
                0,
                bytemuck::cast_slice(&[spread / width, spread / height, 0.0, 0.0]),
            );
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("top screen blur bind group"),
                layout: &layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&levels[source]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&gpu.smooth),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: buffer.as_entire_binding(),
                    },
                ],
            })
        };
        // Down a texel from the middle of each 2x2 block; back up half a
        // texel of the smaller level.
        let down_groups = (0..BLUR_LEVELS).map(|level| group(level, 1.0)).collect();
        let up_groups = (0..BLUR_LEVELS)
            .map(|level| group(level + 1, 0.5))
            .collect();
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("top screen blur shader"),
            source: wgpu::ShaderSource::Wgsl(BLUR_SHADER.into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("top screen blur pipeline layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = |entry: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("top screen blur pipeline"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: gpu.format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let shown = screens_bind_group(device, &gpu.layout, &levels[0], &gpu.smooth);
        let (whole_rect, whole) = rect_bind_group(device, &gpu.rect_layout);
        gpu.queue.write_buffer(
            &whole_rect,
            0,
            bytemuck::cast_slice(&[0.0f32, 0.0, 1.0, 1.0]),
        );
        Self {
            size,
            down: pipeline("fs_down"),
            up: pipeline("fs_up"),
            levels,
            down_groups,
            up_groups,
            shown,
            whole,
        }
    }

    /// The first level's size for a top screen drawn `width` by `height`.
    pub(super) fn size_for(width: f32, height: f32) -> (u32, u32) {
        let lines = (height.round() as u32).clamp(1, BLUR_HEIGHT);
        let columns = ((width * lines as f32 / height).round() as u32).max(1);
        (columns, lines)
    }

    /// Blur what has been drawn into the first level.
    pub(super) fn run(&self, encoder: &mut wgpu::CommandEncoder) {
        let pass = |encoder: &mut wgpu::CommandEncoder,
                    pipeline: &wgpu::RenderPipeline,
                    group: &wgpu::BindGroup,
                    target: &wgpu::TextureView| {
            let colors = [Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })];
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("blur top screen"),
                color_attachments: &colors,
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, group, &[]);
            pass.draw(0..3, 0..1);
        };
        for level in 0..BLUR_LEVELS {
            pass(
                encoder,
                &self.down,
                &self.down_groups[level],
                &self.levels[level + 1],
            );
        }
        for level in (0..BLUR_LEVELS).rev() {
            pass(
                encoder,
                &self.up,
                &self.up_groups[level],
                &self.levels[level],
            );
        }
    }
}
