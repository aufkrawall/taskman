//! CLEARCPU: LCD edges can blend per channel wherever the compositor has no remaining
//! influence. A small render pass finds those pixels, including clipped and textured panels
//! in the very same mesh as the text. An opaque fragment later in draw order also proves
//! the pixel safe: it replaces every earlier contribution to that pixel.

use super::{Renderer, ScissorRect, ScreenDescriptor};
use epaint::{ClippedPrimitive, Primitive};
use wgpu::*;

pub(super) struct Mask {
    view: TextureView,
    pub(super) group: BindGroup,
    multisampled: Option<TextureView>,
    size: [u32; 2],
}

impl Mask {
    fn new(device: &Device, layout: &BindGroupLayout, size: [u32; 2], samples: u32) -> Self {
        let make = |count, usage| {
            device
                .create_texture(&TextureDescriptor {
                    label: Some("LCD background opacity"),
                    size: Extent3d {
                        width: size[0],
                        height: size[1],
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: count,
                    dimension: TextureDimension::D2,
                    format: TextureFormat::R8Unorm,
                    usage,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                })
                .create_view(&Default::default())
        };
        let view = make(
            1,
            TextureUsages::TEXTURE_BINDING | TextureUsages::RENDER_ATTACHMENT,
        );
        let group = device.create_bind_group(&BindGroupDescriptor {
            label: Some("LCD opacity mask"),
            layout,
            entries: &[BindGroupEntry {
                binding: 0,
                resource: BindingResource::TextureView(&view),
            }],
        });
        Self {
            view,
            group,
            size,
            multisampled: (samples > 1).then(|| make(samples, TextureUsages::RENDER_ATTACHMENT)),
        }
    }
}

pub(super) struct Opacity {
    pub(super) layout: BindGroupLayout,
    pub(super) opaque: Mask,
    surface: Option<Mask>,
    pipelines: Option<(RenderPipeline, RenderPipeline)>,
}

impl Opacity {
    pub(super) fn new(device: &Device) -> Self {
        let layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("LCD opacity mask"),
            entries: &[BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Texture {
                    sample_type: TextureSampleType::Float { filterable: false },
                    view_dimension: TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        // WebGPU guarantees a newly sampled texture reads as zero.
        let opaque = Mask::new(device, &layout, [1, 1], 1);
        Self {
            layout,
            opaque,
            surface: None,
            pipelines: None,
        }
    }
}

const MARK: &str = r"
@fragment
fn fs_opaque(in: VertexOutput) -> @location(0) vec4<f32> {
    let texel = sample_texture(in);
    if texel.a * in.color.a < 1.0 { discard; }
    return vec4<f32>(0.0);
}";

impl Renderer {
    fn opacity_pipelines(&self, device: &Device, samples: u32) -> (RenderPipeline, RenderPipeline) {
        let layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: Some("LCD opacity geometry"),
            bind_group_layouts: &[
                Some(&self.uniform_bind_group_layout),
                Some(&self.texture_bind_group_layout),
            ],
            immediate_size: 0,
        });
        let mesh = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("LCD opaque fragments"),
            source: ShaderSource::Wgsl(format!("{}{MARK}", include_str!("../egui.wgsl")).into()),
        });
        let clear = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("LCD erase opacity"),
            source: ShaderSource::Wgsl(concat!(
                include_str!("../clear.wgsl"),
                "\n@fragment fn fs_unknown() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }"
            ).into()),
        });
        let create = |geometry| {
            let buffers = [Some(VertexBufferLayout {
                array_stride: core::mem::size_of::<epaint::Vertex>() as u64,
                step_mode: VertexStepMode::Vertex,
                attributes: &vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Uint32],
            })];
            let module = if geometry { &mesh } else { &clear };
            let constants = [(
                "manual_texture_filtering",
                f64::from(u8::from(self.options.predictable_texture_filtering)),
            )];
            device.create_render_pipeline(&RenderPipelineDescriptor {
                label: Some("LCD background coverage"),
                layout: geometry.then_some(&layout),
                vertex: VertexState {
                    module,
                    entry_point: Some("vs_main"),
                    buffers: if geometry { &buffers } else { &[] },
                    compilation_options: Default::default(),
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: MultisampleState {
                    count: samples,
                    ..Default::default()
                },
                fragment: Some(FragmentState {
                    module,
                    entry_point: Some(if geometry { "fs_opaque" } else { "fs_unknown" }),
                    targets: &[Some(ColorTargetState {
                        format: TextureFormat::R8Unorm,
                        blend: None,
                        write_mask: ColorWrites::RED,
                    })],
                    compilation_options: PipelineCompilationOptions {
                        constants: if geometry { &constants } else { &[] },
                        ..Default::default()
                    },
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        (create(true), create(false))
    }

    /// Record the background opacity pass after updating buffers and before opening the
    /// color pass. Pass the returned binding to `render_transparent` in the same frame.
    /// With an entirely opaque target, or without LCD text, ordinary `render` suffices.
    pub fn prepare_transparent(
        &mut self,
        device: &Device,
        encoder: &mut CommandEncoder,
        jobs: &[ClippedPrimitive],
        screen: &ScreenDescriptor,
        clear_alpha: f32,
    ) -> Option<BindGroup> {
        if !self.has_subpixel_pipeline()
            || !self.font_atlas_has_subpixel
            || self.subpixel_mode.is_off()
            || (clear_alpha >= 1.0
                && jobs
                    .iter()
                    .all(|j| matches!(j.primitive, Primitive::Mesh(_))))
        {
            return None;
        }
        let samples = self.options.msaa_samples.max(1);
        if self.opacity.pipelines.is_none() {
            self.opacity.pipelines = Some(self.opacity_pipelines(device, samples));
        }
        let (mark, erase) = self.opacity.pipelines.as_ref()?;
        let size = screen.size_in_pixels;
        if self.opacity.surface.as_ref().is_none_or(|m| m.size != size) {
            self.opacity.surface = Some(Mask::new(device, &self.opacity.layout, size, samples));
        }
        let mask = self.opacity.surface.as_ref()?;
        let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
            label: Some("LCD background coverage"),
            color_attachments: &[Some(RenderPassColorAttachment {
                view: mask.multisampled.as_ref().unwrap_or(&mask.view),
                resolve_target: mask.multisampled.as_ref().map(|_| &mask.view),
                ops: Operations {
                    load: LoadOp::Clear(if clear_alpha >= 1.0 {
                        Color::BLACK
                    } else {
                        Color::WHITE
                    }),
                    store: StoreOp::Store,
                },
                depth_slice: None,
            })],
            ..Default::default()
        });
        let mut slices = self
            .index_buffer
            .slices
            .iter()
            .zip(&self.vertex_buffer.slices);
        for job in jobs {
            let clip = match &job.primitive {
                Primitive::Clear(rect) => job.clip_rect.intersect(*rect),
                // A custom callback can replace alpha and override our scissor.
                Primitive::Callback(_) => epaint::emath::Rect::EVERYTHING,
                Primitive::Mesh(_) => job.clip_rect,
            };
            let rect = ScissorRect::new(&clip, screen.pixels_per_point, size);
            let geometry = matches!(&job.primitive, Primitive::Mesh(_))
                .then(|| slices.next().expect("buffers for mesh"));
            if rect.width == 0 || rect.height == 0 {
                continue;
            }
            pass.set_scissor_rect(rect.x, rect.y, rect.width, rect.height);
            if let (Primitive::Mesh(mesh), Some((indices, vertices))) = (&job.primitive, geometry) {
                let Some(texture) = self.textures.get(&mesh.texture_id) else {
                    continue;
                };
                pass.set_pipeline(mark);
                pass.set_bind_group(0, &self.uniform_bind_group, &[]);
                pass.set_bind_group(1, &texture.bind_group, &[]);
                pass.set_index_buffer(
                    self.index_buffer
                        .buffer
                        .slice(indices.start as u64..indices.end as u64),
                    IndexFormat::Uint32,
                );
                pass.set_vertex_buffer(
                    0,
                    self.vertex_buffer
                        .buffer
                        .slice(vertices.start as u64..vertices.end as u64),
                );
                pass.draw_indexed(0..mesh.indices.len() as u32, 0, 0..1);
            } else {
                pass.set_pipeline(erase);
                pass.draw(0..3, 0..1);
            }
        }
        Some(mask.group.clone())
    }

    /// Draw into a compositor-visible target with the mask from `prepare_transparent`.
    pub fn render_transparent(
        &self,
        pass: &mut RenderPass<'static>,
        jobs: &[ClippedPrimitive],
        screen: &ScreenDescriptor,
        mask: &BindGroup,
    ) {
        self.render_with_opacity(pass, jobs, screen, mask);
    }
}
