//! Drawing the screens into the windows with wgpu: the frames, scaled or
//! not, the raised bottom screen over the blurred top one, the stick's
//! stylus and the PC settings menu.

mod blur;

use super::MAX_SCALE;
use super::layout::{View, display_panel_rect, display_placement};
use crate::Result;
use crate::nds::gpu2d::{Frame, HEIGHT, WIDTH};
use crate::nds::gpu3d::{DisplayList, Matched};
use crate::runtime::pacing::Fps;
use crate::runtime::settings_menu;
use blur::Blur;
use std::sync::Arc;
use winit::window::Window;

const SHADER: &str = include_str!("gpu/screen.wgsl");

pub(super) struct Gpu {
    pub(super) render_size: Option<(u32, u32)>,
    menu_renderer: settings_menu::Renderer,
    pub(super) menu_vertices: Vec<settings_menu::Vertex>,
    pub(super) native_options: bool,
    pub(super) targets: Vec<SurfaceTarget>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// Software frames, at the DS resolution.
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    nearest: wgpu::Sampler,
    linear: wgpu::Sampler,
    /// Frames drawn at a multiple of the DS resolution.
    scaled: Option<crate::runtime::scaled::Renderer>,
    /// The scaled output's scale and width, sampled nearest and linear (for
    /// windows smaller than the output), while it is what is shown.
    scaled_view: Option<((u32, u32), wgpu::BindGroup, wgpu::BindGroup)>,
    pub(super) showing_scaled: bool,
    /// The widescreen columns on each side of the shown frame's top screen.
    extra: usize,
    rect_layout: wgpu::BindGroupLayout,
    /// The windows' colour format, which drawing in between uses too.
    format: wgpu::TextureFormat,
    /// Bilinear both ways, for the blur.
    smooth: wgpu::Sampler,
    /// Draws like `pipeline`, mixed over what is there by the blend
    /// constant: the blurred top screen over the sharp one.
    blend_pipeline: wgpu::RenderPipeline,
    /// How far the bottom screen is raised in single-screen windows, 0 to 1.
    pub(super) panel: f32,
    /// The stick's stylus on the raised bottom screen, in DS pixels, and
    /// whether it touches.
    pub(super) cursor: Option<((f32, f32), bool)>,
    /// Draw the stylus, up and touching.
    cursor_pipelines: [wgpu::RenderPipeline; 2],
    /// The single-screen window's blur, for its current size.
    blur: Option<Blur>,
}

pub(super) struct SurfaceTarget {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    pub(super) view: View,
    pub(super) occluded: bool,
    pub(super) reconfigure: bool,
    /// What part of the screens the window shows (`View::rect`).
    rect: wgpu::Buffer,
    rect_bind_group: wgpu::BindGroup,
    /// The bottom screen's part, raised over the top one in single-screen
    /// windows.
    panel_rect: wgpu::Buffer,
    panel_bind_group: wgpu::BindGroup,
}

/// The stick's stylus: a light ring with a dark edge, filled while it
/// touches, drawn over a square viewport.
const CURSOR_SHADER: &str = include_str!("gpu/cursor.wgsl");

/// The stick's stylus's radius, in DS pixels.
const CURSOR_RADIUS: f32 = 5.0;

fn rect_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
) -> (wgpu::Buffer, wgpu::BindGroup) {
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("DS screens rect"),
        size: 16,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("DS screens rect bind group"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: buffer.as_entire_binding(),
        }],
    });
    (buffer, bind_group)
}

fn screens_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    view: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("DS screens bind group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

impl Gpu {
    /// Draw into `windows`, each showing its `views` entry.
    pub(super) async fn new(windows: &[Arc<Window>], views: &[View], fps: Fps) -> Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surfaces = windows
            .iter()
            .map(|window| {
                instance
                    .create_surface(window.clone())
                    .map_err(|error| format!("could not create the window surface: {error}"))
            })
            .collect::<Result<Vec<_>>>()?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: surfaces.first(),
                ..Default::default()
            })
            .await
            .map_err(|error| format!("no compatible graphics adapter was found: {error}"))?;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("gen5 screen"),
                required_limits: wgpu::Limits {
                    max_texture_dimension_2d: adapter.limits().max_texture_dimension_2d,
                    ..Default::default()
                },
                ..Default::default()
            })
            .await
            .map_err(|error| format!("could not create graphics device: {error}"))?;
        let size = windows[0].inner_size();
        let config = surfaces[0]
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .ok_or_else(|| "graphics surface has no supported configuration".to_owned())?;
        let present_mode = if fps.vsync() {
            wgpu::PresentMode::Fifo
        } else {
            wgpu::PresentMode::AutoNoVsync
        };
        let rect_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("DS screens rect layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let mut targets = Vec::new();
        for (index, (surface, window)) in surfaces.into_iter().zip(windows).enumerate() {
            let size = window.inner_size();
            let capabilities = surface.get_capabilities(&adapter);
            if !capabilities.formats.contains(&config.format) {
                return Err(
                    "graphics adapter does not support a shared format for both windows".to_owned(),
                );
            }
            let mut target_config = surface
                .get_default_config(&adapter, size.width.max(1), size.height.max(1))
                .ok_or_else(|| "graphics surface has no supported configuration".to_owned())?;
            target_config.format = config.format;
            target_config.present_mode = present_mode;
            surface.configure(&device, &target_config);
            let (panel_rect, panel_bind_group) = rect_bind_group(&device, &rect_layout);
            let (rect, rect_bind_group) = rect_bind_group(&device, &rect_layout);
            targets.push(SurfaceTarget {
                surface,
                config: target_config,
                view: views[index],
                occluded: false,
                reconfigure: false,
                rect,
                rect_bind_group,
                panel_rect,
                panel_bind_group,
            });
        }

        // Frames are sRGB colours; match the surface so they pass through.
        let format = if config.format.is_srgb() {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("DS screens"),
            size: wgpu::Extent3d {
                width: WIDTH as u32,
                height: 2 * HEIGHT as u32,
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
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("DS screens nearest sampler"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let linear = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("DS screens linear sampler"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let smooth = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("DS screens blur sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("DS screens layout"),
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
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("DS screens bind group"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("DS screens shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("DS screens pipeline layout"),
            bind_group_layouts: &[Some(&layout), Some(&rect_layout)],
            immediate_size: 0,
        });
        let pipeline = |blend: Option<wgpu::BlendState>| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("DS screens pipeline"),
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
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: config.format,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let blend_pipeline = pipeline(Some(wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::Constant,
                dst_factor: wgpu::BlendFactor::OneMinusConstant,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent::REPLACE,
        }));
        let pipeline = pipeline(None);
        let cursor_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("stylus shader"),
            source: wgpu::ShaderSource::Wgsl(CURSOR_SHADER.into()),
        });
        let cursor_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("stylus pipeline layout"),
            bind_group_layouts: &[],
            immediate_size: 0,
        });
        let cursor_pipelines = ["fs_up", "fs_touching"].map(|entry| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("stylus pipeline"),
                layout: Some(&cursor_layout),
                vertex: wgpu::VertexState {
                    module: &cursor_shader,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &cursor_shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: config.format,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        });
        Ok(Self {
            render_size: None,
            targets,
            menu_renderer: settings_menu::Renderer::new(&device, config.format),
            menu_vertices: Vec::new(),
            native_options: false,
            device,
            queue,
            texture,
            bind_group,
            pipeline,
            layout,
            nearest: sampler,
            linear,
            scaled: None,
            scaled_view: None,
            showing_scaled: false,
            extra: 0,
            rect_layout,
            format: config.format,
            smooth,
            blend_pipeline,
            panel: 0.0,
            cursor: None,
            cursor_pipelines,
            blur: None,
        })
    }

    /// Take the frame to show. A scaled frame is drawn by `render_scaled`.
    pub(super) fn upload(&mut self, frame: &Frame) {
        self.showing_scaled = frame.scaled.is_some();
        self.extra = frame.scaled.as_ref().map_or(0, |scaled| scaled.extra);
        if let Some(scaled) = &frame.scaled {
            self.scaled
                .get_or_insert_with(|| {
                    crate::runtime::scaled::Renderer::new(&self.device, &self.queue)
                })
                .set_frame(scaled);
            return;
        }
        let mut pixels = frame.top.clone();
        pixels.extend_from_slice(&frame.bottom);
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(WIDTH as u32 * 4),
                rows_per_image: Some(2 * HEIGHT as u32),
            },
            wgpu::Extent3d {
                width: WIDTH as u32,
                height: 2 * HEIGHT as u32,
                depth_or_array_layers: 1,
            },
        );
    }

    /// Draw the uploaded scaled frame, its 3D moved `alpha` of the way to
    /// `next`.
    pub(super) fn render_scaled(
        &mut self,
        scale: u32,
        next: Option<&DisplayList>,
        alpha: f64,
    ) -> Matched {
        let scale = scale.clamp(1, MAX_SCALE);
        let Some(renderer) = self.scaled.as_mut() else {
            return Matched::default();
        };
        let (output, matched) = match self.render_size {
            Some(size) => {
                let limit = self.device.limits().max_texture_dimension_2d;
                let factor = (limit as f64 / size.0 as f64)
                    .min(limit as f64 / (2 * size.1) as f64)
                    .min(1.0);
                let size = (
                    (size.0 as f64 * factor).round().max(1.0) as u32,
                    (size.1 as f64 * factor).round().max(1.0) as u32,
                );
                renderer.draw_sized(size, next, alpha)
            }
            None => renderer.draw(scale, next, alpha),
        };
        let id = (output.width(), output.height());
        if self
            .scaled_view
            .as_ref()
            .is_none_or(|(shown, _, _)| *shown != id)
        {
            // Sample through the same format as software frames, so
            // sRGB surfaces pass colors through unchanged.
            let view = output.create_view(&wgpu::TextureViewDescriptor {
                format: Some(self.texture.format()),
                ..Default::default()
            });
            let nearest = screens_bind_group(&self.device, &self.layout, &view, &self.nearest);
            let linear = screens_bind_group(&self.device, &self.layout, &view, &self.linear);
            self.scaled_view = Some((id, nearest, linear));
        }
        matched
    }

    /// The screens as last drawn, sampled to suit showing them at `shown`
    /// window pixels per DS pixel.
    fn screens_group(&self, shown: f32) -> &wgpu::BindGroup {
        match &self.scaled_view {
            // Shrinking a large output: average texels rather than skip them.
            Some(((_, height), nearest, linear)) if self.showing_scaled => {
                if (*height as f32 / (2 * HEIGHT) as f32) > shown {
                    linear
                } else {
                    nearest
                }
            }
            _ => &self.bind_group,
        }
    }

    pub(super) fn display_extra(&self) -> f32 {
        if self.extra == 0 {
            return 0.0;
        }
        self.render_size
            .map_or(self.extra as f32, |(width, height)| {
                (HEIGHT as f32 * width as f32 / height as f32 - WIDTH as f32) * 0.5
            })
    }

    fn bottom_viewport(
        &self,
        index: usize,
        size: winit::dpi::PhysicalSize<u32>,
    ) -> Option<(f32, f32, f32, f32)> {
        let view = self.targets[index].view;
        if view == View::Top {
            return None;
        }
        if view == View::Single {
            if self.panel < 0.999 {
                return None;
            }
            let [x, y, w, h] =
                display_panel_rect(size.width, size.height, self.display_extra(), self.panel);
            return Some((x, y, w, h));
        }
        let (x, y, scale) = display_placement(size.width, size.height, view, self.display_extra());
        let x = x + (view.display_width(self.display_extra()) - WIDTH as f32) * scale / 2.;
        let y = y + if view == View::Stacked {
            HEIGHT as f32 * scale
        } else {
            0.
        };
        Some((x, y, WIDTH as f32 * scale, HEIGHT as f32 * scale))
    }

    pub(super) fn draw(&mut self, index: usize, size: winit::dpi::PhysicalSize<u32>) -> Result<()> {
        if size.width == 0 || size.height == 0 || self.targets[index].occluded {
            return Ok(());
        }
        self.prepare(index, size);
        let target = &mut self.targets[index];
        if target.reconfigure
            || (size.width, size.height) != (target.config.width, target.config.height)
        {
            target.config.width = size.width;
            target.config.height = size.height;
            target.surface.configure(&self.device, &target.config);
            target.reconfigure = false;
        }
        let frame = match target.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                target.surface.configure(&self.device, &target.config);
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                return Err("wgpu rejected the current surface texture".to_owned());
            }
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("DS screens frame"),
            });
        self.encode(index, &view, size, &mut encoder);
        if self.menu_vertices.is_empty()
            && self.native_options
            && let Some(rect) = self.bottom_viewport(index, size)
        {
            let mut paint = settings_menu::Paint(Vec::new());
            paint.rect(0., 336., 224., 48., [0.12, 0.17, 0.23, 1.]);
            paint.rect(2., 338., 220., 44., [0.23, 0.46, 0.65, 1.]);
            paint.text_scaled(8., 352., "Y: PC SETTINGS", [1., 1., 1., 1.], 2.);
            self.menu_renderer
                .encode_at(&self.device, &mut encoder, &view, rect, &paint.0);
        }
        self.menu_renderer.encode(
            &self.device,
            &mut encoder,
            &view,
            (size.width, size.height),
            &self.menu_vertices,
        );
        self.queue.submit(std::iter::once(encoder.finish()));
        self.queue.present(frame);
        Ok(())
    }

    /// Bring window `index`'s rects up to date, and the blur when a
    /// single-screen window shows it, for drawing at `size`.
    fn prepare(&mut self, index: usize, size: winit::dpi::PhysicalSize<u32>) {
        let target = &self.targets[index];
        let view = target.view;
        self.queue.write_buffer(
            &target.rect,
            0,
            bytemuck::cast_slice(&view.display_rect(self.display_extra())),
        );
        if view != View::Single {
            return;
        }
        self.queue.write_buffer(
            &target.panel_rect,
            0,
            bytemuck::cast_slice(&View::Bottom.display_rect(self.display_extra())),
        );
        if self.panel > 0.0 {
            let (_, _, scale) =
                display_placement(size.width, size.height, view, self.display_extra());
            let wanted = Blur::size_for(
                view.display_width(self.display_extra()) * scale,
                view.height() as f32 * scale,
            );
            if self.blur.as_ref().is_none_or(|blur| blur.size != wanted) {
                self.blur = Some(Blur::new(self, wanted));
            }
        }
    }

    /// Record drawing window `index`, `size` big, into `output`.
    fn encode(
        &self,
        index: usize,
        output: &wgpu::TextureView,
        size: winit::dpi::PhysicalSize<u32>,
        encoder: &mut wgpu::CommandEncoder,
    ) {
        let target = &self.targets[index];
        let (x, y, scale) =
            display_placement(size.width, size.height, target.view, self.display_extra());
        let width = target.view.display_width(self.display_extra()) * scale;
        let height = target.view.height() as f32 * scale;
        let blur = self
            .blur
            .as_ref()
            .filter(|_| target.view == View::Single && self.panel > 0.0);
        if let Some(blur) = blur {
            // The top screen, small, into the blur's first level.
            let colors = [Some(wgpu::RenderPassColorAttachment {
                view: &blur.levels[0],
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })];
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shrink top screen for blur"),
                color_attachments: &colors,
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(
                0,
                self.screens_group(blur.size.1 as f32 / HEIGHT as f32),
                &[],
            );
            pass.set_bind_group(1, &target.rect_bind_group, &[]);
            pass.draw(0..3, 0..1);
            drop(pass);
            blur.run(encoder);
        }
        let colors = [Some(wgpu::RenderPassColorAttachment {
            view: output,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                store: wgpu::StoreOp::Store,
            },
        })];
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("draw DS screens"),
            color_attachments: &colors,
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_viewport(x, y, width, height, 0.0, 1.0);
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, self.screens_group(scale), &[]);
        pass.set_bind_group(1, &target.rect_bind_group, &[]);
        pass.draw(0..3, 0..1);
        let Some(blur) = blur else {
            return;
        };
        // The blurred top screen over the sharp one, as much as the bottom
        // screen has risen.
        let amount = f64::from(self.panel);
        pass.set_pipeline(&self.blend_pipeline);
        pass.set_blend_constant(wgpu::Color {
            r: amount,
            g: amount,
            b: amount,
            a: amount,
        });
        pass.set_bind_group(0, &blur.shown, &[]);
        pass.set_bind_group(1, &blur.whole, &[]);
        pass.draw(0..3, 0..1);
        // The bottom screen, cut off at the top screen's lower edge.
        let [panel_x, panel_y, panel_width, panel_height] =
            display_panel_rect(size.width, size.height, self.display_extra(), self.panel);
        let left = (panel_x.max(0.0) as u32).min(size.width);
        let right = ((panel_x + panel_width).max(0.0) as u32).min(size.width);
        let top = (panel_y.max(0.0) as u32).min(size.height);
        let bottom = ((y + height).round().max(0.0) as u32).min(size.height);
        if right <= left || bottom <= top {
            return;
        }
        pass.set_scissor_rect(left, top, right - left, bottom - top);
        pass.set_viewport(panel_x, panel_y, panel_width, panel_height, 0.0, 1.0);
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, self.screens_group(panel_height / HEIGHT as f32), &[]);
        pass.set_bind_group(1, &target.panel_bind_group, &[]);
        pass.draw(0..3, 0..1);
        // The stick's stylus, its middle on the point it touches.
        if let Some(((cursor_x, cursor_y), touching)) = self.cursor {
            let scale = panel_height / HEIGHT as f32;
            let radius = (CURSOR_RADIUS * scale).round();
            let x = panel_x + (cursor_x.floor() + 0.5) * scale;
            let y = panel_y + (cursor_y.floor() + 0.5) * scale;
            pass.set_viewport(x - radius, y - radius, 2.0 * radius, 2.0 * radius, 0.0, 1.0);
            pass.set_pipeline(&self.cursor_pipelines[usize::from(touching)]);
            pass.draw(0..3, 0..1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::application::ApplicationHandler;
    use winit::event::WindowEvent;
    use winit::event_loop::{ActiveEventLoop, EventLoop};
    use winit::window::WindowId;

    /// The single-screen window at rest, halfway and raised: the bottom
    /// screen (green) shows only as far as it has risen, cut off at the
    /// window's lower edge, and the top screen (red) stays red through
    /// the blur.
    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires a Windows desktop and graphics adapter"]
    fn single_screen_raises_the_bottom_screen_over_the_blurred_top() {
        use winit::platform::windows::EventLoopBuilderExtWindows;

        struct Smoke;
        impl ApplicationHandler for Smoke {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                let size = winit::dpi::PhysicalSize::new(512, 384);
                let window = Arc::new(
                    event_loop
                        .create_window(
                            Window::default_attributes()
                                .with_title("Single test")
                                .with_inner_size(size),
                        )
                        .unwrap(),
                );
                let mut gpu =
                    pollster::block_on(Gpu::new(&[window], &[View::Single], Fps::Ds)).unwrap();
                let mut frame = Frame::blank();
                for pixel in frame.top.as_chunks_mut::<4>().0 {
                    *pixel = [255, 0, 0, 255];
                }
                for pixel in frame.bottom.as_chunks_mut::<4>().0 {
                    *pixel = [0, 255, 0, 255];
                }
                gpu.upload(&frame);
                // A 4:3 top screen fills 512x384; the bottom screen is
                // 341x256 at x 86, its top at 384 - 256 * raised.
                for (raised, panel_top) in [(0.0, 384), (0.5, 256), (1.0, 128)] {
                    gpu.panel = raised;
                    let pixels = render_window(&mut gpu, size);
                    for (index, actual) in pixels.iter().enumerate() {
                        let (x, y) = (index % 512, index / 512);
                        let panel = (86..427).contains(&x) && y >= panel_top;
                        let expected = if panel {
                            [0, 255, 0, 255]
                        } else {
                            [255, 0, 0, 255]
                        };
                        let close = actual
                            .iter()
                            .zip(expected)
                            .all(|(&a, e)| a.abs_diff(e) <= 2);
                        assert!(
                            close,
                            "raised {raised}, pixel {x}, {y}: {actual:?}, expected {expected:?}"
                        );
                    }
                }
                // The stick's stylus touching the middle of the bottom
                // screen (4/3 window pixels per DS pixel): light in the
                // middle, dark at the rim, the bottom screen around it.
                gpu.cursor = Some(((128.0, 96.0), true));
                let pixels = render_window(&mut gpu, size);
                let at = |x: usize, y: usize| pixels[y * 512 + x];
                let middle = at(257, 256);
                assert!(middle[0] > 200 && middle[2] > 200, "{middle:?}");
                let rim = at(263, 256);
                assert!(rim[0] < 100 && rim[1] < 200, "{rim:?}");
                assert_eq!(at(257 + 12, 256), [0, 255, 0, 255]);
                event_loop.exit();
            }

            fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
        }

        let event_loop = EventLoop::builder().with_any_thread(true).build().unwrap();
        event_loop.run_app(&mut Smoke).unwrap();
    }

    /// Draw window 0 into a texture `size` big and read it back as RGBA.
    #[cfg(target_os = "windows")]
    fn render_window(gpu: &mut Gpu, size: winit::dpi::PhysicalSize<u32>) -> Vec<[u8; 4]> {
        let format = gpu.targets[0].config.format;
        let output = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("window test"),
            size: wgpu::Extent3d {
                width: size.width,
                height: size.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("window test readback"),
            size: u64::from(size.width * size.height * 4),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        gpu.prepare(0, size);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        gpu.encode(
            0,
            &output.create_view(&Default::default()),
            size,
            &mut encoder,
        );
        encoder.copy_texture_to_buffer(
            output.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(size.width * 4),
                    rows_per_image: Some(size.height),
                },
            },
            output.size(),
        );
        gpu.queue.submit(std::iter::once(encoder.finish()));
        let (sender, receiver) = std::sync::mpsc::channel();
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                sender.send(result).unwrap();
            });
        gpu.device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        receiver.recv().unwrap().unwrap();
        let data = buffer.slice(..).get_mapped_range().unwrap();
        data.as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| match format {
                wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb => {
                    [pixel[2], pixel[1], pixel[0], pixel[3]]
                }
                wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb => {
                    [pixel[0], pixel[1], pixel[2], pixel[3]]
                }
                _ => panic!("unexpected test surface format: {format:?}"),
            })
            .collect()
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires a Windows desktop and graphics adapter"]
    fn split_windows_present_native_and_scaled_frames() {
        use winit::platform::windows::EventLoopBuilderExtWindows;

        struct Smoke;
        impl ApplicationHandler for Smoke {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                let windows: Vec<_> = ["Top test", "Bottom test"]
                    .into_iter()
                    .map(|title| {
                        Arc::new(
                            event_loop
                                .create_window(
                                    Window::default_attributes()
                                        .with_title(title)
                                        .with_inner_size(winit::dpi::PhysicalSize::new(512, 384)),
                                )
                                .unwrap(),
                        )
                    })
                    .collect();
                let mut gpu =
                    pollster::block_on(Gpu::new(&windows, &[View::Top, View::Bottom], Fps::Ds))
                        .unwrap();
                assert_eq!(gpu.targets.len(), 2);
                assert_eq!(gpu.targets[0].view, View::Top);
                assert_eq!(gpu.targets[1].view, View::Bottom);
                let mut frame = Frame::blank();
                for pixel in frame.top.as_chunks_mut::<4>().0 {
                    *pixel = [255, 0, 0, 255];
                }
                for pixel in frame.bottom.as_chunks_mut::<4>().0 {
                    *pixel = [0, 255, 0, 255];
                }
                gpu.upload(&frame);
                verify_screen_pixels(&gpu);
                for (index, window) in windows.iter().enumerate() {
                    gpu.draw(index, window.inner_size()).unwrap();
                    gpu.draw(index, winit::dpi::PhysicalSize::new(320, 240))
                        .unwrap();
                    gpu.draw(index, winit::dpi::PhysicalSize::new(0, 0))
                        .unwrap();
                }
                use crate::nds::gpu2d::{Composed, ScaledFrame};
                let mut pixels = vec![Composed::fixed(31).pack(); WIDTH * HEIGHT];
                pixels.extend(vec![Composed::fixed(31 << 5).pack(); WIDTH * HEIGHT]);
                frame.scaled = Some(Box::new(ScaledFrame {
                    pixels,
                    extra: 0,
                    brightness: [0; 2],
                    three_d: None,
                }));
                gpu.upload(&frame);
                for scale in [1, 2, 4] {
                    gpu.render_scaled(scale, None, 0.0);
                    verify_screen_pixels(&gpu);
                    for (index, window) in windows.iter().enumerate() {
                        gpu.draw(index, window.inner_size()).unwrap();
                    }
                }
                event_loop.exit();
            }

            fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
        }

        let event_loop = EventLoop::builder().with_any_thread(true).build().unwrap();
        event_loop.run_app(&mut Smoke).unwrap();
    }

    #[cfg(target_os = "windows")]
    fn verify_screen_pixels(gpu: &Gpu) {
        let format = gpu.targets[0].config.format;
        for view in [View::Stacked, View::Top, View::Bottom] {
            let height = view.height() as u32;
            let output = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("screen selection test"),
                size: wgpu::Extent3d {
                    width: WIDTH as u32,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let output_view = output.create_view(&Default::default());
            let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("screen selection readback"),
                size: u64::from(WIDTH as u32 * height * 4),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            {
                let colors = [Some(wgpu::RenderPassColorAttachment {
                    view: &output_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })];
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &colors,
                    ..Default::default()
                });
                pass.set_pipeline(&gpu.pipeline);
                let bind_group = if gpu.showing_scaled {
                    &gpu.scaled_view.as_ref().unwrap().1
                } else {
                    &gpu.bind_group
                };
                pass.set_bind_group(0, bind_group, &[]);
                let (rect, rect_group) = rect_bind_group(&gpu.device, &gpu.rect_layout);
                gpu.queue
                    .write_buffer(&rect, 0, bytemuck::cast_slice(&view.rect(0)));
                pass.set_bind_group(1, &rect_group, &[]);
                pass.draw(0..3, 0..1);
            }
            encoder.copy_texture_to_buffer(
                output.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(WIDTH as u32 * 4),
                        rows_per_image: Some(height),
                    },
                },
                output.size(),
            );
            gpu.queue.submit(std::iter::once(encoder.finish()));
            let (sender, receiver) = std::sync::mpsc::channel();
            buffer
                .slice(..)
                .map_async(wgpu::MapMode::Read, move |result| {
                    sender.send(result).unwrap();
                });
            gpu.device
                .poll(wgpu::PollType::wait_indefinitely())
                .unwrap();
            receiver.recv().unwrap().unwrap();
            let data = buffer.slice(..).get_mapped_range().unwrap();
            for (index, pixel) in data.as_chunks::<4>().0.iter().enumerate() {
                let bottom =
                    view == View::Bottom || (view == View::Stacked && index >= WIDTH * HEIGHT);
                let expected = if bottom {
                    [0, 255, 0, 255]
                } else {
                    [255, 0, 0, 255]
                };
                let actual = match format {
                    wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb => {
                        [pixel[2], pixel[1], pixel[0], pixel[3]]
                    }
                    wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb => {
                        [pixel[0], pixel[1], pixel[2], pixel[3]]
                    }
                    _ => panic!("unexpected test surface format: {format:?}"),
                };
                assert_eq!(actual, expected, "{view:?}, pixel {index}");
            }
        }
    }
}
