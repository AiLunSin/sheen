//! The renderer: one device, one pipeline, two textures, and a frame.
//!
//! This is the part `preview` and `run` share. They differ only in where the
//! finished frame goes — a PNG or a swapchain — and that difference is *not*
//! allowed to grow, because a preview that stops predicting what the overlay
//! shows is worse than no preview at all.
//!
//! The split is drawn at the frame:
//!
//! ```text
//! Renderer::frame()   effect shader → ping-pong texture (binding 4 back in)
//!        ├── preview: read the texture back, composite on the CPU, write PNG
//!        └── run:     Renderer::present(), DWM composites it for us
//! ```
//!
//! Why the ping-pong cannot live in the swapchain: a flip-model back buffer is
//! recycled by the presentation engine and its contents are not promised, so
//! "last frame" would be a guess. Two owned textures are the state; the
//! swapchain is only the exit.

use crate::image::Rgba;
use crate::shader::{self, ShaderError};
use sheen_core::input::INPUT_SIZE;
use sheen_core::{Effect, InputState, ParamSet, UniformLayout};

/// Smallest dimension the renderer will accept.
pub const MIN_DIM: u32 = 16;
/// Largest dimension the renderer will accept (D3D12 guaranteed floor).
pub const MAX_DIM: u32 = 7680;

/// The frame format. Straight `Unorm`, not `Srgb`, so a value written by the
/// shader is the value in the PNG: no hidden encode/decode between what the
/// author typed and what they see.
pub const FRAME_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Everything needed to stand a renderer up.
pub struct RendererSetup<'a> {
    /// The instance the surface (if any) was created from.
    ///
    /// Required, and not created internally, because a surface belongs to the
    /// instance that made it: handing wgpu a surface from a different instance
    /// does not error, it panics deep inside `wgpu-core` with a resource id that
    /// means nothing to the caller. One instance, passed around explicitly.
    pub instance: &'a wgpu::Instance,
    /// The pack to draw.
    pub effect: &'a Effect,
    /// Output size in pixels.
    pub size: (u32, u32),
    /// What sits "behind" the effect. Sampled by refractive packs, and blurred
    /// into the aux texture when a shader reads binding 3.
    pub desktop: &'a Rgba,
    /// The swapchain to present into, when there is one. Supplying it also
    /// constrains the adapter choice, and builds the presenter pipeline in the
    /// surface's format.
    pub surface: Option<&'a wgpu::Surface<'static>>,
    /// Present only this part of the frame, in frame pixels. Used by the
    /// cross-band multi-window overlay: each window covers one region, but the
    /// effect still runs at full-frame size so the regions line up.
    pub present_crop: Option<sheen_core::RegionRect>,
}

/// Why a frame could not be produced.
#[derive(Debug)]
pub enum RenderError {
    /// No usable GPU adapter, even the software one.
    NoAdapter { detail: String },
    /// Width or height outside [`MIN_DIM`]..=[`MAX_DIM`].
    InvalidSize { width: u32, height: u32 },
    /// The shader was rejected before any GPU work happened.
    Shader(ShaderError),
    /// The GPU rejected the pipeline, or readback failed.
    Backend {
        stage: &'static str,
        message: String,
    },
}

impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoAdapter { detail } => write!(f, "no usable GPU adapter: {detail}"),
            Self::InvalidSize { width, height } => {
                write!(f, "{width}x{height} is outside {MIN_DIM}..={MAX_DIM}")
            }
            Self::Shader(err) => write!(f, "{err}"),
            Self::Backend { stage, message } => write!(f, "{stage}: {message}"),
        }
    }
}

impl std::error::Error for RenderError {}

/// What [`Renderer::resize`] did to renderer state.
#[derive(Debug, Clone, Copy)]
pub struct ResizeOutcome {
    /// The new frame size in pixels.
    pub size: (u32, u32),
    /// Whether renderer state (the ping-pong targets) was reset by the rebuild.
    pub state_reset: bool,
    /// Whether the feedback buffer was cleared (true whenever state was reset).
    pub feedback_cleared: bool,
}

impl RenderError {
    /// Stable machine-readable identifier.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoAdapter { .. } => "no_gpu_adapter",
            Self::InvalidSize { .. } => "invalid_size",
            Self::Shader(err) => err.code(),
            Self::Backend { .. } => "render_error",
        }
    }

    /// How to fix it.
    pub fn hint(&self) -> &'static str {
        match self {
            Self::NoAdapter { .. } => {
                "install a graphics driver, or run this on a machine with D3D12; `sheen check` still works without a GPU"
            }
            Self::InvalidSize { .. } => "use --size 1280x720, with both sides between 16 and 7680",
            Self::Shader(err) => err.hint(),
            Self::Backend { .. } => {
                "the shader compiled but the pipeline did not; check the errors above for the offending binding or type"
            }
        }
    }
}

/// A fullscreen triangle. Emits uv already oriented top-left, so the fragment
/// stage can pass it straight to `textureSample` and to the PNG writer.
const FULLSCREEN_VS: &str = r"
struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VsOut {
    var corners = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    let p = corners[index];

    var out: VsOut;
    out.position = vec4<f32>(p, 0.0, 1.0);
    // y flipped: NDC up is screen up, but texture v grows downward.
    out.uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    return out;
}
";

/// The presenter: copies the effect's premultiplied output onto the swapchain
/// with no interpretation at all. DWM does the compositing, which is the whole
/// reason the swapchain is created with `PreMultiplied` alpha.
const PRESENT_SHADER: &str = r"
struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@group(0) @binding(0) var source_tex: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;
// (offset.x, offset.y, scale.x, scale.y): the frame rectangle this window shows.
@group(0) @binding(2) var<uniform> crop: vec4<f32>;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VsOut {
    var corners = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    let p = corners[index];
    var out: VsOut;
    out.position = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    return out;
}

@fragment
fn fs_present(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    return textureSample(source_tex, linear_sampler, crop.xy + uv * crop.zw);
}
";

/// The single extra pass a combination pack runs: treat the effect's output as a
/// perturbation field and sample the real desktop through it. It reuses the
/// fullscreen vertex shader; only the fragment entry differs.
const REFRACT_FS: &str = r"
@group(0) @binding(0) var desktop_tex: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;
@group(0) @binding(2) var field_tex: texture_2d<f32>;

@fragment
fn fs_refract(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let field = textureSample(field_tex, linear_sampler, uv);
    let alpha = field.a;
    if (alpha <= 0.001) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    let dir = clamp(
        field.rgb / alpha,
        vec3<f32>(0.0, 0.0, 0.0),
        vec3<f32>(1.0, 1.0, 1.0),
    );
    let offset = (dir.xy - vec2<f32>(0.5, 0.5)) * 2.0 * 0.06;
    let warped = textureSample(desktop_tex, linear_sampler, uv + offset);
    return vec4<f32>(warped.rgb * alpha, alpha);
}
";

/// Pipeline + output texture for the combination `refract` pass. Present only
/// when the pack declared a `refract` pass; default packs never allocate it.
struct ComboState {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    /// One per parity: desktop + sampler + the ping-pong view the effect wrote.
    groups: [wgpu::BindGroup; 2],
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

/// A renderer with its device, its pair of targets, and the frame counter that
/// decides which of the two is "previous".
pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter: wgpu::Adapter,
    layout: UniformLayout,
    params_buffer: wgpu::Buffer,
    input_buffer: wgpu::Buffer,
    pipeline: wgpu::RenderPipeline,
    /// Only built when a surface was supplied.
    present: Option<(wgpu::RenderPipeline, [wgpu::BindGroup; 2])>,
    /// The format the presenter was built for; the caller must configure its
    /// surface with the same one, or the pipeline will not match.
    present_format: Option<wgpu::TextureFormat>,
    /// The frame rectangle the presenter shows; `None` shows the whole frame.
    present_crop: Option<sheen_core::RegionRect>,
    /// The combination `refract` pass, present only for packs that declared it.
    combo: Option<ComboState>,
    /// The additive bloom pass, present only for emissive / bloom-declaring
    /// packs. `None` leaves the frame untouched.
    bloom: Option<BloomState>,

    targets: [wgpu::Texture; 2],
    views: [wgpu::TextureView; 2],
    /// Bind groups for the effect pass: one per parity, differing only in which
    /// target sits at binding 4.
    groups: [wgpu::BindGroup; 2],
    /// Kept so [`Self::rebuild_groups`] can rebuild the effect bind groups when
    /// the desktop texture (binding 0) is replaced at a new size.
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// The desktop image on binding 0, and its view. Held (not just the view) so
    /// [`Self::update_desktop`] can overwrite it in place on a live capture.
    desktop_texture: wgpu::Texture,
    desktop_view: wgpu::TextureView,
    desktop_size: (u32, u32),
    /// The blurred copy on binding 3, likewise held so it can be refreshed when
    /// the desktop changes size. `declares_aux` is false when no shader reads it.
    aux_texture: wgpu::Texture,
    aux_view: wgpu::TextureView,
    declares_aux: bool,
    size: (u32, u32),
    /// Frames rendered since creation; its parity is the last target written.
    step: u32,
}

impl Renderer {
    /// Stand up the device, the pipeline and the buffers.
    ///
    /// # Errors
    /// [`RenderError::Shader`] if the pack's WGSL does not compile,
    /// [`RenderError::NoAdapter`] on machines with no adapter at all, and
    /// [`RenderError::InvalidSize`] for a size outside the supported range.
    pub fn new(setup: &RendererSetup<'_>) -> Result<Self, RenderError> {
        let (width, height) = setup.size;
        if !(MIN_DIM..=MAX_DIM).contains(&width) || !(MIN_DIM..=MAX_DIM).contains(&height) {
            return Err(RenderError::InvalidSize { width, height });
        }

        // Validate before touching the GPU: it makes the error line-accurate and
        // keeps the wgpu error path for things naga cannot see. The result is
        // also how the renderer knows which optional resources to build — a pack
        // that never reads the aux texture should not pay for the CPU blur.
        let shader_info = shader::inspect(&setup.effect.shader).map_err(RenderError::Shader)?;

        pollster::block_on(Self::new_async(setup, &shader_info))
    }

    // A GPU setup sequence is linear by nature: instance, adapter, device,
    // targets, modules, layout, pipeline, resources. Splitting it into helpers
    // that pass a dozen arguments each would hide the order, and the order is
    // the thing that matters here.
    #[allow(clippy::too_many_lines)]
    async fn new_async(
        setup: &RendererSetup<'_>,
        shader_info: &shader::ShaderInfo,
    ) -> Result<Self, RenderError> {
        let (width, height) = setup.size;

        let adapter = request_adapter(setup.instance, setup.surface).await?;

        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("sheen.renderer"),
                ..Default::default()
            })
            .await
            .map_err(|err| RenderError::Backend {
                stage: "request_device",
                message: err.to_string(),
            })?;

        // From here on, any validation error is collected rather than logged, so
        // it can be reported as a value the caller can branch on.
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);

        // Two of these: frame n reads one while writing the other.
        let targets = [
            create_target(&device, width, height, "sheen.frame.0"),
            create_target(&device, width, height, "sheen.frame.1"),
        ];
        let views = [
            targets[0].create_view(&wgpu::TextureViewDescriptor::default()),
            targets[1].create_view(&wgpu::TextureViewDescriptor::default()),
        ];

        let vertex_module = create_fullscreen_module(&device, "sheen.fullscreen");
        let effect_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sheen.effect"),
            source: wgpu::ShaderSource::Wgsl(setup.effect.shader.as_str().into()),
        });

        let bind_group_layout = effect_layout(&device);
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sheen.pipeline_layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("sheen.pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &vertex_module,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &effect_module,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: FRAME_FORMAT,
                    // No blending: the shader's premultiplied output is what the
                    // caller asked for, and the compositing step is explicit —
                    // the CPU for a PNG, DWM for a window. Nothing here can
                    // quietly "fix" a shader that got alpha wrong.
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            multiview_mask: None,
            cache: None,
        });

        let present_format = setup.surface.map(|surface| {
            surface
                .get_capabilities(&adapter)
                .formats
                .first()
                .copied()
                .unwrap_or(wgpu::TextureFormat::Bgra8Unorm)
        });

        if let Some(err) = scope.pop().await {
            return Err(RenderError::Backend {
                stage: "pipeline",
                message: err.to_string(),
            });
        }

        // Resources: desktop, sampler, uniforms, aux, and the previous frame.
        let (desktop_texture, desktop_view) =
            create_sampling_texture(&device, &queue, setup.desktop, "sheen.desktop");
        let desktop_size = (setup.desktop.width, setup.desktop.height);

        // The aux texture is a CPU blur of the whole desktop, about 650 ms at
        // 1600x900. Only build it when the shader
        // actually declares binding 3; otherwise hand it a 1x1 placeholder so the
        // bind group stays complete without paying for pixels nobody reads.
        //
        // NEXT(gpu-blur): this is the last big CPU cost in a preview, and in the
        // overlay it becomes a *per-frame* cost the moment the desktop is
        // captured live rather than a still image.
        let declares_aux = declares(shader_info, 3);
        let (aux_texture, aux_view) = if declares_aux {
            // Prefer the GPU separable blur (fast); fall back to the CPU box blur
            // if the adapter cannot build the trivial pipeline. `desktop_view` is
            // the binding-0 source, blurred at the desktop's own resolution.
            let (dw, dh) = (setup.desktop.width, setup.desktop.height);
            let radius = (dw / 160).max(2);
            gpu_blur_aux(&device, &queue, &desktop_view, dw, dh, radius).unwrap_or_else(|| {
                create_sampling_texture(
                    &device,
                    &queue,
                    &setup.desktop.box_blur(radius),
                    "sheen.aux",
                )
            })
        } else {
            placeholder(&device, &queue, "sheen.aux.unused")
        };

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("sheen.sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });

        let layout = UniformLayout::for_params(&setup.effect.params);
        let params_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sheen.params"),
            size: u64::from(layout.size()),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let input_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sheen.input"),
            size: u64::from(INPUT_SIZE),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        // Two bind groups, one per parity. They differ only in which target sits
        // at binding 4; rebuilding them per frame would be sixty allocations for
        // the same two arrangements.
        let groups = [
            effect_bindings(
                &device,
                &bind_group_layout,
                &views[0],
                &desktop_view,
                &sampler,
                &aux_view,
                &params_buffer,
                &input_buffer,
            ),
            effect_bindings(
                &device,
                &bind_group_layout,
                &views[1],
                &desktop_view,
                &sampler,
                &aux_view,
                &params_buffer,
                &input_buffer,
            ),
        ];

        // Combination `refract` pass: only packs that declared it allocate it.
        let combo_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let combo_refract = setup.effect.passes.as_ref().is_some_and(|passes| {
            passes
                .iter()
                .any(|p| p.kind == sheen_core::graph::PassKind::Refract)
        });
        let combo = combo_refract
            .then(|| build_combo(&device, &sampler, &desktop_view, &views, width, height));
        let present = present_format.map(|format| {
            let sources = match &combo {
                Some(combo) => [combo.view.clone(), combo.view.clone()],
                None => views.clone(),
            };
            build_presenter(
                &device,
                &sources,
                format,
                crop_uv(setup.present_crop, (width, height)),
            )
        });
        if let Some(err) = combo_scope.pop().await {
            return Err(RenderError::Backend {
                stage: "combo_pipeline",
                message: err.to_string(),
            });
        }

        // Additive bloom: only for emissive / bloom-declaring packs. A failed
        // pipeline build leaves `bloom` as `None`, so the frame is unchanged.
        let bloom = bloom_threshold(setup.effect).and_then(|threshold| {
            let bloom_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
            let state = build_bloom(&device, threshold);
            pollster::block_on(bloom_scope.pop()).map_or(Some(state), |_err| None)
        });

        let renderer = Self {
            device,
            queue,
            adapter,
            layout,
            params_buffer,
            input_buffer,
            pipeline,
            present,
            present_format,
            present_crop: setup.present_crop,
            combo,
            bloom,
            targets,
            views,
            groups,
            bind_group_layout,
            sampler,
            desktop_texture,
            desktop_view,
            desktop_size,
            aux_texture,
            aux_view,
            declares_aux,
            size: (width, height),
            step: 0,
        };

        // Both targets start as transparent black, written by the GPU rather
        // than left undefined. This is the answer to "what does the first frame
        // read": nothing, stated 0/0/0/0, which is also what "no effect here"
        // means for a premultiplied shader.
        renderer.clear_targets();
        Ok(renderer)
    }

    /// The device, for a caller that has its own surface to configure.
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    /// The queue, for a caller that has its own frame to present.
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// The adapter, for a caller that needs surface capabilities.
    pub fn adapter(&self) -> &wgpu::Adapter {
        &self.adapter
    }

    /// Adapter name, backend and whether it is the software fallback.
    pub fn describe_gpu(&self) -> (String, String, bool) {
        let info = self.adapter.get_info();
        (
            info.name.clone(),
            format!("{:?}", info.backend),
            info.device_type == wgpu::DeviceType::Cpu,
        )
    }

    /// The swapchain format the presenter was built for, when a surface was
    /// supplied. Configure the surface with exactly this.
    pub fn present_format(&self) -> Option<wgpu::TextureFormat> {
        self.present_format
    }

    /// Frame size in pixels.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Frames rendered so far.
    pub fn frames(&self) -> u32 {
        self.step
    }

    /// Draw one frame of the effect.
    ///
    /// Advances the ping-pong: the target written is [`Self::last_texture`]
    /// afterwards, and the one it read becomes next frame's input.
    pub fn frame(
        &mut self,
        params: &ParamSet,
        time: f32,
        input: &InputState,
    ) -> Result<(), RenderError> {
        let index = self.step;
        // Write the target that is *not* the previous frame.
        let write = ((index + 1) % 2) as usize;

        // One submission per frame, because `write_buffer` lands at submit time:
        // batching a whole sequence into one encoder would leave every frame
        // reading the *last* write, and `time` would be a constant.
        self.queue.write_buffer(
            &self.params_buffer,
            0,
            &self.layout.pack(params, self.size, time),
        );
        self.queue
            .write_buffer(&self.input_buffer, 0, &input.pack(time));

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("sheen.encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("sheen.pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.views[write],
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        // Transparent black, cleared every frame: a shader may
                        // `discard`, and a stale frame must not survive there.
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.groups[index as usize % 2], &[]);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit(Some(encoder.finish()));

        // Additive bloom: add a glowing halo of the bright areas back onto the
        // frame just written, before the optional combo pass samples it.
        if self.bloom.is_some() {
            run_bloom(self, write);
        }

        // Combination `refract`: warp the desktop through the field the effect
        // just wrote (views[write]) into the combo texture that `present` samples.
        if let Some(combo) = &self.combo {
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("sheen.combo.encoder"),
                });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("sheen.combo.pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &combo.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&combo.pipeline);
                pass.set_bind_group(0, &combo.groups[write], &[]);
                pass.draw(0..3, 0..1);
            }
            self.queue.submit(Some(encoder.finish()));
        }

        self.step += 1;
        Ok(())
    }

    /// The texture the last [`Self::frame`] wrote.
    pub fn last_texture(&self) -> &wgpu::Texture {
        match &self.combo {
            Some(combo) => &combo.texture,
            None => &self.targets[(self.step % 2) as usize],
        }
    }

    /// The view of the texture the last [`Self::frame`] wrote.
    pub fn last_view(&self) -> &wgpu::TextureView {
        match &self.combo {
            Some(combo) => &combo.view,
            None => &self.views[(self.step % 2) as usize],
        }
    }

    /// Read one rectangle out of the last frame.
    ///
    /// The multi-window overlay uses this to hand each region its own pixels for
    /// an evidence image; it is also what a test can assert against without a
    /// swapchain. Coordinates are frame pixels.
    ///
    /// # Errors
    /// [`RenderError::Backend`] when the rectangle has no area or lies outside
    /// the frame, or when the readback cannot be mapped.
    pub fn read_region(&self, region: sheen_core::RegionRect) -> Result<Rgba, RenderError> {
        let (frame_width, frame_height) = self.size;
        if region.w == 0 || region.h == 0 || region.x >= frame_width || region.y >= frame_height {
            return Err(RenderError::Backend {
                stage: "read_region",
                message: format!(
                    "{}x{}+{}+{} is outside the {}x{} frame",
                    region.w, region.h, region.x, region.y, frame_width, frame_height
                ),
            });
        }
        let width = region.w.min(frame_width - region.x);
        let height = region.h.min(frame_height - region.y);
        let padded_row = align_to(width * 4, wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sheen.read_region"),
            size: u64::from(padded_row) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("sheen.read_region.encoder"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: self.last_texture(),
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: region.x,
                    y: region.y,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(Some(encoder.finish()));

        let slice = buffer.slice(..);
        let (sender, receiver) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .map_err(|err| RenderError::Backend {
                stage: "read_region",
                message: err.to_string(),
            })?;
        receiver
            .recv()
            .map_err(|err| RenderError::Backend {
                stage: "read_region",
                message: err.to_string(),
            })?
            .map_err(|err| RenderError::Backend {
                stage: "read_region",
                message: err.to_string(),
            })?;

        let mapped = slice
            .get_mapped_range()
            .map_err(|err| RenderError::Backend {
                stage: "read_region",
                message: err.to_string(),
            })?;
        let mut frame = Rgba::new(width, height);
        for row in 0..height {
            let source = &mapped[(row as usize) * (padded_row as usize)..];
            let destination =
                &mut frame.pixels[(row as usize) * (width as usize) * 4..][..(width as usize) * 4];
            destination.copy_from_slice(&source[..(width as usize) * 4]);
        }
        drop(mapped);
        buffer.unmap();
        Ok(frame)
    }

    /// Copy the last frame onto a swapchain image.
    ///
    /// No blending and no interpretation: the effect's output is already
    /// premultiplied, and the swapchain was configured with `PreMultiplied`
    /// alpha so that DWM composites it over the desktop. What this pass adds is
    /// only the format conversion (the effect draws into `Rgba8Unorm`, the
    /// swapchain is `Bgra8Unorm`).
    pub fn present(&self, target: &wgpu::TextureView) -> Result<(), RenderError> {
        let Some((pipeline, groups)) = &self.present else {
            return Err(RenderError::Backend {
                stage: "present",
                message: "the renderer was built without a surface".into(),
            });
        };

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("sheen.present.encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("sheen.present"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &groups[(self.step.wrapping_sub(1) % 2) as usize], &[]);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit(Some(encoder.finish()));
        Ok(())
    }

    /// Rebuild the renderer at a new frame size.
    ///
    /// Rebuilds the ping-pong targets, the effect bind groups and (when a surface
    /// was supplied) the presenter, all on the same device/instance and with the
    /// same per-frame clear and `PreMultiplied` semantics. Rebuilding the targets
    /// loses feedback state, so the outcome says so plainly.
    ///
    /// # Errors
    /// [`RenderError::InvalidSize`] outside [`MIN_DIM`]..=[`MAX_DIM`]. On any
    /// failure the old resources are left untouched, so the caller can keep
    /// rendering at the previous size.
    pub fn resize(&mut self, new_size: (u32, u32)) -> Result<ResizeOutcome, RenderError> {
        let (width, height) = new_size;
        if !(MIN_DIM..=MAX_DIM).contains(&width) || !(MIN_DIM..=MAX_DIM).contains(&height) {
            return Err(RenderError::InvalidSize { width, height });
        }
        if new_size == self.size {
            return Ok(ResizeOutcome {
                size: new_size,
                state_reset: false,
                feedback_cleared: false,
            });
        }

        let targets = [
            create_target(&self.device, width, height, "sheen.frame.0"),
            create_target(&self.device, width, height, "sheen.frame.1"),
        ];
        let views = [
            targets[0].create_view(&wgpu::TextureViewDescriptor::default()),
            targets[1].create_view(&wgpu::TextureViewDescriptor::default()),
        ];
        self.targets = targets;
        self.views = views;
        self.size = new_size;

        // Rebuild the combination refract texture/groups at the new size, then the
        // presenter from the combo view (or the ping-pong views).
        if let Some(mut combo) = self.combo.take() {
            let texture = create_target(&self.device, width, height, "sheen.combo");
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let groups = std::array::from_fn(|parity| {
                combo_binding(
                    &self.device,
                    &combo.layout,
                    &self.desktop_view,
                    &self.sampler,
                    &self.views[parity],
                )
            });
            combo.texture = texture;
            combo.view = view;
            combo.groups = groups;
            self.combo = Some(combo);
        }
        let sources = match &self.combo {
            Some(combo) => [combo.view.clone(), combo.view.clone()],
            None => self.views.clone(),
        };
        self.present = self.present_format.map(|format| {
            build_presenter(
                &self.device,
                &sources,
                format,
                crop_uv(self.present_crop, new_size),
            )
        });
        self.rebuild_groups();
        // New targets are uninitialised; clear them before the next frame.
        self.clear_targets();

        Ok(ResizeOutcome {
            size: new_size,
            state_reset: true,
            feedback_cleared: true,
        })
    }

    /// Refresh binding 0 with a freshly captured desktop frame.
    ///
    /// Same size: overwrite the desktop texture in place — binding 0 already
    /// points at the same view, so no rebind happens. New size: build a new
    /// desktop texture and view, refresh the aux blur when a shader reads it, and
    /// rebuild both effect bind groups so binding 0 points at the new view. The
    /// ping-pong targets are untouched: refreshing the backdrop must not disturb
    /// feedback state.
    ///
    /// # Errors
    /// [`RenderError::Backend`] if the upload fails; the desktop does not change
    /// in that case.
    pub fn update_desktop(&mut self, frame: &Rgba) -> Result<(), RenderError> {
        if (frame.width, frame.height) == self.desktop_size {
            write_texture(&self.queue, &self.desktop_texture, frame);
            return Ok(());
        }

        let (texture, view) =
            create_sampling_texture(&self.device, &self.queue, frame, "sheen.desktop");
        self.desktop_texture = texture;
        self.desktop_view = view;
        self.desktop_size = (frame.width, frame.height);

        if self.declares_aux {
            let (dw, dh) = (frame.width, frame.height);
            let radius = (dw / 160).max(2);
            let gpu = gpu_blur_aux(
                &self.device,
                &self.queue,
                &self.desktop_view,
                dw,
                dh,
                radius,
            );
            let (aux_texture, aux_view) = gpu.unwrap_or_else(|| {
                let blurred = frame.box_blur(radius);
                create_sampling_texture(&self.device, &self.queue, &blurred, "sheen.aux")
            });
            self.aux_texture = aux_texture;
            self.aux_view = aux_view;
        }
        // The combo `refract` pass keeps its own bind groups (desktop + field),
        // holding the *old* desktop view. Rebuild them alongside the effect
        // groups, or a resized desktop leaves the refract pass sampling the
        // previous texture — a frozen backdrop after a follow/resize.
        let device = &self.device;
        let desktop_view = &self.desktop_view;
        let sampler = &self.sampler;
        let views = &self.views;
        if let Some(combo) = self.combo.as_mut() {
            combo.groups = [
                combo_binding(device, &combo.layout, desktop_view, sampler, &views[0]),
                combo_binding(device, &combo.layout, desktop_view, sampler, &views[1]),
            ];
        }
        self.rebuild_groups();
        Ok(())
    }

    /// Rebuild the two effect bind groups after the desktop (or aux) view changed.
    /// Ping-pong `views` are unchanged, so only binding 0/3 point somewhere new.
    fn rebuild_groups(&mut self) {
        let groups = std::array::from_fn(|parity| {
            effect_bindings(
                &self.device,
                &self.bind_group_layout,
                &self.views[parity],
                &self.desktop_view,
                &self.sampler,
                &self.aux_view,
                &self.params_buffer,
                &self.input_buffer,
            )
        });
        self.groups = groups;
    }

    /// Clear both ping-pong targets to transparent black.
    fn clear_targets(&self) {
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("sheen.clear"),
            });
        for view in &self.views {
            clear_pass(&mut encoder, view);
        }
        self.queue.submit(Some(encoder.finish()));
    }
}

/// A ping-pong target: renderable, readable as a texture, copyable out.
fn create_target(device: &wgpu::Device, width: u32, height: u32, label: &str) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FRAME_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

/// Whether the shader reads `@group(0) @binding(n)`.
fn declares(info: &shader::ShaderInfo, binding: u32) -> bool {
    info.bindings
        .iter()
        .any(|b| b.group == 0 && b.binding == binding)
}

fn create_fullscreen_module(device: &wgpu::Device, label: &str) -> wgpu::ShaderModule {
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(FULLSCREEN_VS.into()),
    })
}

/// The five-entry contract the effect shader sees.
fn effect_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("sheen.contract"),
        entries: &[
            texture_entry(0),
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            uniform_entry(2),
            texture_entry(3),
            texture_entry(4),
            uniform_entry(5),
        ],
    })
}

/// The frame rectangle a presenter shows, as `(offset.x, offset.y, scale.x,
/// scale.y)` in normalised texture coordinates. A missing or empty rectangle
/// means the whole frame.
#[must_use]
pub fn crop_uv(crop: Option<sheen_core::RegionRect>, size: (u32, u32)) -> [f32; 4] {
    let Some(rect) = crop else {
        return [0.0, 0.0, 1.0, 1.0];
    };
    if rect.w == 0
        || rect.h == 0
        || size.0 == 0
        || size.1 == 0
        || rect.x >= size.0
        || rect.y >= size.1
    {
        return [0.0, 0.0, 1.0, 1.0];
    }
    let width = size.0 as f32;
    let height = size.1 as f32;
    let visible_w = rect.w.min(size.0 - rect.x);
    let visible_h = rect.h.min(size.1 - rect.y);
    [
        rect.x as f32 / width,
        rect.y as f32 / height,
        visible_w as f32 / width,
        visible_h as f32 / height,
    ]
}

/// The presenter pipeline: one sampler, one texture, one crop rectangle, in the
/// surface format.
fn build_presenter(
    device: &wgpu::Device,
    sources: &[wgpu::TextureView; 2],
    format: wgpu::TextureFormat,
    crop: [f32; 4],
) -> (wgpu::RenderPipeline, [wgpu::BindGroup; 2]) {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("sheen.presenter"),
        source: wgpu::ShaderSource::Wgsl(PRESENT_SHADER.into()),
    });
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("sheen.present.layout"),
        entries: &[
            texture_entry(0),
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            uniform_entry(2),
        ],
    });
    // The crop is fixed for the life of this presenter (a region window never
    // changes which part of the frame it shows), so a tiny mapped-at-creation
    // buffer is enough; there is no per-frame write.
    let crop_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("sheen.present.crop"),
        size: 16,
        usage: wgpu::BufferUsages::UNIFORM,
        mapped_at_creation: true,
    });
    {
        let mut bytes = [0u8; 16];
        for (index, value) in crop.iter().enumerate() {
            bytes[index * 4..][..4].copy_from_slice(&value.to_le_bytes());
        }
        crop_buffer
            .slice(..)
            .get_mapped_range_mut()
            .expect("a mapped-at-creation buffer is mapped")
            .copy_from_slice(&bytes);
    }
    crop_buffer.unmap();
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("sheen.present.pipeline_layout"),
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("sheen.present.pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs_present"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                // The source is already premultiplied and covers the whole
                // frame exactly once, so blending would only blend it with
                // itself.
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        multiview_mask: None,
        cache: None,
    });

    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("sheen.present.sampler"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
        ..Default::default()
    });

    let groups = sources.each_ref().map(|source| {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sheen.present.bindings"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(source),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: crop_buffer.as_entire_binding(),
                },
            ],
        })
    });

    (pipeline, groups)
}

/// The refract pass bind group layout: desktop (0), sampler (1), field (2).
fn combo_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("sheen.combo.layout"),
        entries: &[
            texture_entry(0),
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            texture_entry(2),
        ],
    })
}

fn combo_binding(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    desktop: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
    field: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("sheen.combo.bindings"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(desktop),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(field),
            },
        ],
    })
}

/// Build the combination refract pass at `width`x`height`.
fn build_combo(
    device: &wgpu::Device,
    sampler: &wgpu::Sampler,
    desktop: &wgpu::TextureView,
    fields: &[wgpu::TextureView; 2],
    width: u32,
    height: u32,
) -> ComboState {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("sheen.refract"),
        source: wgpu::ShaderSource::Wgsl(format!("{FULLSCREEN_VS}{REFRACT_FS}").into()),
    });
    let layout = combo_layout(device);
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("sheen.combo.pipeline_layout"),
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("sheen.combo.pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs_refract"),
            targets: &[Some(wgpu::ColorTargetState {
                format: FRAME_FORMAT,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        multiview_mask: None,
        cache: None,
    });
    let texture = create_target(device, width, height, "sheen.combo");
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let groups = [
        combo_binding(device, &layout, desktop, sampler, &fields[0]),
        combo_binding(device, &layout, desktop, sampler, &fields[1]),
    ];
    ComboState {
        pipeline,
        layout,
        groups,
        texture,
        view,
    }
}

#[allow(clippy::too_many_arguments)]
fn effect_bindings(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    previous: &wgpu::TextureView,
    desktop: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
    aux: &wgpu::TextureView,
    params: &wgpu::Buffer,
    input: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("sheen.bindings"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(desktop),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: params.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(aux),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(previous),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: input.as_entire_binding(),
            },
        ],
    })
}

/// Clear one target to transparent black.
fn clear_pass(encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView) {
    let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("sheen.clear"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
}

fn texture_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn uniform_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

/// An instance with no display handle: everything here renders off-screen or
/// into a composition surface, neither of which needs one.
///
/// Callers create this themselves and keep it alive for as long as their
/// surface, because surfaces are not portable between instances.
pub fn create_instance() -> wgpu::Instance {
    wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle())
}

/// Pick an adapter, falling back to the software rasteriser.
///
/// WARP (D3D12) is real, if slow, and it is what makes this work at all in a VM,
/// over RDP, or in CI. A preview that renders in half a second on a CPU beats
/// one that refuses to render.
async fn request_adapter(
    instance: &wgpu::Instance,
    surface: Option<&wgpu::Surface<'static>>,
) -> Result<wgpu::Adapter, RenderError> {
    let mut options = wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: surface,
        // Only relevant to untrusted content (fingerprinting); always off here.
        apply_limit_buckets: false,
    };

    match instance.request_adapter(&options).await {
        Ok(adapter) => Ok(adapter),
        Err(first) => {
            options.force_fallback_adapter = true;
            instance
                .request_adapter(&options)
                .await
                .map_err(|second| RenderError::NoAdapter {
                    detail: format!("{first}; software fallback: {second}"),
                })
        }
    }
}

/// Create a sampled texture, write `image` into it, and return both the texture
/// (kept so [`Renderer::update_desktop`] can overwrite it later) and its view.
fn create_sampling_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    image: &Rgba,
    label: &str,
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = create_sampling_texture_handle(device, image.width, image.height, label);
    write_texture(queue, &texture, image);
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

/// An empty sampled texture of the given size, ready to be filled.
fn create_sampling_texture_handle(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    label: &str,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: width.max(1),
            height: height.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FRAME_FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

/// Overwrite a whole sampled texture with `image`, padding rows to the 256-byte
/// alignment `write_texture` demands.
fn write_texture(queue: &wgpu::Queue, texture: &wgpu::Texture, image: &Rgba) {
    let unpadded_row = image.width * 4;
    let padded_row = align_to(unpadded_row, wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let mut padded = vec![0u8; (padded_row * image.height) as usize];
    for y in 0..image.height {
        let source = &image.pixels[(y * unpadded_row) as usize..][..unpadded_row as usize];
        let destination = &mut padded[(y * padded_row) as usize..][..unpadded_row as usize];
        destination.copy_from_slice(source);
    }

    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &padded,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(padded_row),
            rows_per_image: Some(image.height),
        },
        wgpu::Extent3d {
            width: image.width,
            height: image.height,
            depth_or_array_layers: 1,
        },
    );
}

/// A single transparent pixel, standing in for a texture no shader reads.
fn placeholder(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = create_sampling_texture_handle(device, 1, 1, label);
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &[0u8; 4],
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4),
            rows_per_image: Some(1),
        },
        wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

/// Row alignment for `copy_texture_to_buffer`.
pub const fn align_to(value: u32, align: u32) -> u32 {
    value.div_ceil(align) * align
}

/// Separable-gaussian fragment shader for the binding-3 aux blur. Paired with
/// [`FULLSCREEN_VS`], which supplies `@location(0)` uv.
const BLUR_FS: &str = r"
struct BlurU {
    texel: vec2<f32>,
    pad: vec2<f32>,
};

@group(0) @binding(0) var blur_samp: sampler;
@group(0) @binding(1) var blur_tex: texture_2d<f32>;
@group(0) @binding(2) var<uniform> blur_u: BlurU;

@fragment
fn fs_blur(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let center = textureSample(blur_tex, blur_samp, uv);
    var rgb = center.rgb * 0.2270270270;
    let o1 = blur_u.texel * 1.0;
    let o2 = blur_u.texel * 2.0;
    let o3 = blur_u.texel * 3.0;
    let o4 = blur_u.texel * 4.0;
    rgb = rgb + textureSample(blur_tex, blur_samp, uv + o1).rgb * 0.1945945946;
    rgb = rgb + textureSample(blur_tex, blur_samp, uv - o1).rgb * 0.1945945946;
    rgb = rgb + textureSample(blur_tex, blur_samp, uv + o2).rgb * 0.1216216216;
    rgb = rgb + textureSample(blur_tex, blur_samp, uv - o2).rgb * 0.1216216216;
    rgb = rgb + textureSample(blur_tex, blur_samp, uv + o3).rgb * 0.0540540541;
    rgb = rgb + textureSample(blur_tex, blur_samp, uv - o3).rgb * 0.0540540541;
    rgb = rgb + textureSample(blur_tex, blur_samp, uv + o4).rgb * 0.0162162162;
    rgb = rgb + textureSample(blur_tex, blur_samp, uv - o4).rgb * 0.0162162162;
    return vec4<f32>(rgb, center.a);
}
";

/// The blur pass bind-group layout: sampler, source texture, direction uniform.
fn blur_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("sheen.blur.layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            texture_entry(1),
            uniform_entry(2),
        ],
    })
}

/// Build the blur pipeline (fullscreen triangle, one direction per pass).
fn build_blur_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
) -> wgpu::RenderPipeline {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("sheen.blur"),
        source: wgpu::ShaderSource::Wgsl(format!("{FULLSCREEN_VS}{BLUR_FS}").into()),
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("sheen.blur.pipeline_layout"),
        bind_group_layouts: &[Some(layout)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("sheen.blur.pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs_blur"),
            targets: &[Some(wgpu::ColorTargetState {
                format: FRAME_FORMAT,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// One directional blur pass: draw a fullscreen triangle into `dst`, sampling
/// `src`. `texel` is the per-tap uv step.
#[allow(clippy::too_many_arguments)]
fn blur_pass(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipeline: &wgpu::RenderPipeline,
    layout: &wgpu::BindGroupLayout,
    uniform: &wgpu::Buffer,
    sampler: &wgpu::Sampler,
    src: &wgpu::TextureView,
    dst: &wgpu::TextureView,
    texel: [f32; 2],
) {
    let bytes: Vec<u8> = [texel[0], texel[1], 0.0, 0.0]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    queue.write_buffer(uniform, 0, &bytes);
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("sheen.blur.bindings"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(src),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: uniform.as_entire_binding(),
            },
        ],
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("sheen.blur.encoder"),
    });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("sheen.blur.pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: dst,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
    queue.submit(Some(encoder.finish()));
}

/// Blur `source` into a fresh aux texture on the GPU (separable gaussian, two
/// passes). Returns `None` when the adapter cannot build the trivial pipeline, so
/// the caller can fall back to the CPU box blur.
fn gpu_blur_aux(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    source: &wgpu::TextureView,
    width: u32,
    height: u32,
    radius: u32,
) -> Option<(wgpu::Texture, wgpu::TextureView)> {
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let layout = blur_layout(device);
    let pipeline = build_blur_pipeline(device, &layout);
    if pollster::block_on(scope.pop()).is_some() {
        return None;
    }

    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("sheen.blur.sampler"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });
    let uniform = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("sheen.blur.uniform"),
        size: 16,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let tmp = create_target(device, width, height, "sheen.blur.tmp");
    let tmp_view = tmp.create_view(&wgpu::TextureViewDescriptor::default());
    let aux = create_target(device, width, height, "sheen.aux");
    let aux_view = aux.create_view(&wgpu::TextureViewDescriptor::default());

    // Split the blur radius across the four gaussian taps on each side.
    let step = (radius as f32) / 4.0;
    let texel_h = [step / width as f32, 0.0];
    let texel_v = [0.0, step / height as f32];
    blur_pass(
        device, queue, &pipeline, &layout, &uniform, &sampler, source, &tmp_view, texel_h,
    );
    blur_pass(
        device, queue, &pipeline, &layout, &uniform, &sampler, &tmp_view, &aux_view, texel_v,
    );
    Some((aux, aux_view))
}

/// Additive bloom fragment shader: threshold the bright areas of the copied
/// frame, spread them with a small weighted kernel, and add the result back.
const BLOOM_FS: &str = r"
struct BloomU {
    texel: vec2<f32>,
    threshold: f32,
    intensity: f32,
};
@group(0) @binding(0) var b_samp: sampler;
@group(0) @binding(1) var b_tex: texture_2d<f32>;
@group(0) @binding(2) var<uniform> b_u: BloomU;

fn bright(c: vec3<f32>) -> vec3<f32> {
    let lum = dot(c, vec3<f32>(0.299, 0.587, 0.114));
    let k = max(lum - b_u.threshold, 0.0);
    return c * k;
}

@fragment
fn fs_bloom(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let o = b_u.texel;
    var acc = bright(textureSample(b_tex, b_samp, uv).rgb) * 0.25;
    acc = acc + bright(textureSample(b_tex, b_samp, uv + vec2<f32>(o.x, 0.0)).rgb) * 0.125;
    acc = acc + bright(textureSample(b_tex, b_samp, uv - vec2<f32>(o.x, 0.0)).rgb) * 0.125;
    acc = acc + bright(textureSample(b_tex, b_samp, uv + vec2<f32>(0.0, o.y)).rgb) * 0.125;
    acc = acc + bright(textureSample(b_tex, b_samp, uv - vec2<f32>(0.0, o.y)).rgb) * 0.125;
    acc = acc + bright(textureSample(b_tex, b_samp, uv + o).rgb) * 0.0625;
    acc = acc + bright(textureSample(b_tex, b_samp, uv - o).rgb) * 0.0625;
    acc = acc + bright(textureSample(b_tex, b_samp, uv + vec2<f32>(o.x, -o.y)).rgb) * 0.0625;
    acc = acc + bright(textureSample(b_tex, b_samp, uv - vec2<f32>(o.x, -o.y)).rgb) * 0.0625;
    return vec4<f32>(acc * b_u.intensity, 0.0);
}
";

/// Pipeline + bindings for the additive bloom pass.
struct BloomState {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform: wgpu::Buffer,
    threshold: f32,
}

/// The threshold a pack asks for: an explicit `bloom` pass wins, else `emissive`.
/// `PassKind` is the manifest-level kind (it carries no per-pass value), so the
/// same default threshold 0.8 applies to both paths.
fn bloom_threshold(effect: &Effect) -> Option<f32> {
    let declares_bloom = effect.passes.as_ref().is_some_and(|passes| {
        passes
            .iter()
            .any(|pass| pass.kind == sheen_core::graph::PassKind::Bloom)
    });
    if declares_bloom || effect.graph == sheen_core::GraphKind::Emissive {
        return Some(0.8);
    }
    None
}

fn bloom_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("sheen.bloom.layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            texture_entry(1),
            uniform_entry(2),
        ],
    })
}

fn build_bloom_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
) -> wgpu::RenderPipeline {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("sheen.bloom"),
        source: wgpu::ShaderSource::Wgsl(format!("{FULLSCREEN_VS}{BLOOM_FS}").into()),
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("sheen.bloom.pipeline_layout"),
        bind_group_layouts: &[Some(layout)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("sheen.bloom.pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs_bloom"),
            targets: &[Some(wgpu::ColorTargetState {
                format: FRAME_FORMAT,
                // Additive: src (halo) + dst (original frame). Alpha keeps the
                // original so the composite still composites correctly.
                blend: Some(wgpu::BlendState {
                    color: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::One,
                        dst_factor: wgpu::BlendFactor::One,
                        operation: wgpu::BlendOperation::Add,
                    },
                    alpha: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::Zero,
                        dst_factor: wgpu::BlendFactor::One,
                        operation: wgpu::BlendOperation::Add,
                    },
                }),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn build_bloom(device: &wgpu::Device, threshold: f32) -> BloomState {
    let layout = bloom_layout(device);
    let pipeline = build_bloom_pipeline(device, &layout);
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("sheen.bloom.sampler"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });
    let uniform = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("sheen.bloom.uniform"),
        size: 16,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    BloomState {
        pipeline,
        layout,
        sampler,
        uniform,
        threshold,
    }
}

/// Copy the frame just written, then additively blend a thresholded, blurred
/// halo back onto it. Allocates a small copy texture per call (bloom runs once
/// per frame; the allocation is cheap next to the passes).
fn run_bloom(renderer: &Renderer, write: usize) {
    let Some(bloom) = &renderer.bloom else {
        return;
    };
    let (w, h) = renderer.size;
    let src = create_sampling_texture_handle(&renderer.device, w, h, "sheen.bloom.src");
    let src_view = src.create_view(&wgpu::TextureViewDescriptor::default());

    let mut encoder = renderer
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("sheen.bloom.encoder"),
        });
    encoder.copy_texture_to_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &renderer.targets[write],
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyTextureInfo {
            texture: &src,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );

    // ~12 px spread, threshold, intensity.
    let texel_x = 12.0 / w as f32;
    let texel_y = 12.0 / h as f32;
    let bytes: Vec<u8> = [texel_x, texel_y, bloom.threshold, 0.9]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    renderer.queue.write_buffer(&bloom.uniform, 0, &bytes);

    let bind_group = renderer
        .device
        .create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sheen.bloom.bindings"),
            layout: &bloom.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Sampler(&bloom.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&src_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: bloom.uniform.as_entire_binding(),
                },
            ],
        });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("sheen.bloom.pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &renderer.views[write],
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&bloom.pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
    renderer.queue.submit(Some(encoder.finish()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use sheen_core::{EffectRegistry, InputState};

    /// Copy the renderer's last frame off the GPU. A test-local twin of
    /// `preview::read_back`, so the renderer's own tests do not depend on the
    /// preview module's private helpers.
    fn read_back(renderer: &Renderer) -> Rgba {
        let (width, height) = renderer.size();
        let padded_row = align_to(width * 4, wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = renderer.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("sheen.renderer.test.readback"),
            size: u64::from(padded_row) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = renderer
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: renderer.last_texture(),
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        renderer.queue().submit(Some(encoder.finish()));

        let slice = buffer.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = renderer.device().poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
        rx.recv().unwrap().unwrap();

        let mapped = slice.get_mapped_range().unwrap();
        let mut frame = Rgba::new(width, height);
        for y in 0..height {
            let row = &mapped[(y as usize) * (padded_row as usize)..];
            let dst =
                &mut frame.pixels[(y as usize) * (width as usize) * 4..][..(width as usize) * 4];
            dst.copy_from_slice(&row[..(width as usize) * 4]);
        }
        drop(mapped);
        buffer.unmap();
        frame
    }

    fn solid(width: u32, height: u32, rgba: [u8; 4]) -> Rgba {
        Rgba {
            width,
            height,
            pixels: rgba.repeat((width * height) as usize),
        }
    }

    #[test]
    fn present_crop_maps_the_region_to_normalised_uv() {
        // A window that covers the right half of a 64x48 frame samples the right
        // half of the effect texture — that is what keeps region windows aligned.
        use sheen_core::RegionRect;
        assert_eq!(
            crop_uv(
                Some(RegionRect {
                    x: 32,
                    y: 0,
                    w: 32,
                    h: 48
                }),
                (64, 48)
            ),
            [0.5, 0.0, 0.5, 1.0]
        );
        assert_eq!(crop_uv(None, (64, 48)), [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(
            crop_uv(
                Some(RegionRect {
                    x: 0,
                    y: 0,
                    w: 0,
                    h: 10
                }),
                (64, 48)
            ),
            [0.0, 0.0, 1.0, 1.0]
        );
        // Clamped to the frame instead of sampling outside it.
        assert_eq!(
            crop_uv(
                Some(RegionRect {
                    x: 48,
                    y: 0,
                    w: 32,
                    h: 24
                }),
                (64, 48)
            ),
            [0.75, 0.0, 0.25, 0.5]
        );
    }

    #[test]
    fn read_region_returns_the_cropped_pixels() {
        // Each region window draws the whole frame and shows one rectangle; this
        // is the readback that lets a test (or --dump) see those pixels.
        use sheen_core::RegionRect;
        let instance = create_instance();
        let registry = EffectRegistry::builtin();
        let rain = registry.get("rain").expect("builtin");
        let params = rain.default_params();
        let desktop = solid(64, 48, [30, 60, 90, 255]);
        let mut renderer = match Renderer::new(&RendererSetup {
            instance: &instance,
            effect: rain,
            size: (64, 48),
            desktop: &desktop,
            surface: None,
            present_crop: Some(RegionRect {
                x: 0,
                y: 0,
                w: 32,
                h: 48,
            }),
        }) {
            Ok(r) => r,
            Err(RenderError::NoAdapter { .. }) => return,
            Err(err) => panic!("rain failed to build a renderer: {err}"),
        };
        renderer.frame(&params, 1.0, &InputState::idle()).unwrap();

        let full = read_back(&renderer);
        let left = renderer
            .read_region(RegionRect {
                x: 0,
                y: 0,
                w: 32,
                h: 48,
            })
            .unwrap();
        assert_eq!((left.width, left.height), (32, 48));
        for y in 0..48 {
            for x in 0..32 {
                assert_eq!(left.pixel(x, y), full.pixel(x, y), "pixel {x},{y}");
            }
        }
        assert!(
            renderer
                .read_region(RegionRect {
                    x: 64,
                    y: 0,
                    w: 8,
                    h: 8
                })
                .is_err(),
            "a rectangle outside the frame must be an error, not a silent clamp"
        );
    }

    #[test]
    fn update_desktop_refreshes_binding0() {
        // The claim `update_desktop` makes: a refractive shader reading binding 0
        // samples the *new* desktop after the call. Two very different backdrops
        // must give two different frames of the same effect at the same time.
        let instance = create_instance();
        let effect = EffectRegistry::builtin();
        let rain = effect.get("rain").expect("builtin");
        let params = rain.default_params();
        let (w, h) = (64, 48);

        let first_desktop = solid(w, h, [200, 40, 40, 255]);
        let mut renderer = match Renderer::new(&RendererSetup {
            instance: &instance,
            effect: rain,
            size: (w, h),
            desktop: &first_desktop,
            surface: None,
            present_crop: None,
        }) {
            Ok(r) => r,
            Err(RenderError::NoAdapter { .. }) => return,
            Err(err) => panic!("rain failed to build a renderer: {err}"),
        };

        renderer.frame(&params, 1.0, &InputState::idle()).unwrap();
        let before = read_back(&renderer);

        let second_desktop = solid(w, h, [40, 40, 200, 255]);
        renderer.update_desktop(&second_desktop).unwrap();
        renderer.frame(&params, 1.0, &InputState::idle()).unwrap();
        let after = read_back(&renderer);

        assert!(
            before.pixels != after.pixels,
            "binding 0 did not change — update_desktop did not reach the shader"
        );
    }

    #[test]
    fn renderer_resize_rebuilds_targets_and_clears_state() {
        // After a resize the renderer reports the new size, says state was reset,
        // and still draws a full frame at the new dimensions.
        let instance = create_instance();
        let registry = EffectRegistry::builtin();
        let wipe = registry.get("wipe").expect("builtin");
        let params = wipe.default_params();
        let desktop = solid(64, 48, [10, 20, 30, 255]);

        let mut renderer = match Renderer::new(&RendererSetup {
            instance: &instance,
            effect: wipe,
            size: (64, 48),
            desktop: &desktop,
            surface: None,
            present_crop: None,
        }) {
            Ok(r) => r,
            Err(RenderError::NoAdapter { .. }) => return,
            Err(err) => panic!("wipe failed to build a renderer: {err}"),
        };
        for _ in 0..30 {
            renderer.frame(&params, 1.0, &InputState::idle()).unwrap();
        }

        let outcome = renderer.resize((32, 24)).unwrap();
        assert_eq!(outcome.size, (32, 24));
        assert!(outcome.state_reset && outcome.feedback_cleared);
        assert_eq!(renderer.size(), (32, 24));

        renderer.frame(&params, 1.0, &InputState::idle()).unwrap();
        let frame = read_back(&renderer);
        assert_eq!((frame.width, frame.height), (32, 24));
    }

    #[test]
    fn update_desktop_rebuilds_the_combo_refract_binding() {
        // A combination pack's `refract` pass has its own bind group holding the
        // desktop view. When live capture changes the desktop size, that group
        // must be rebuilt too, or the pass keeps sampling the old texture and
        // the backdrop freezes after a follow/resize.
        use sheen_core::Effect;
        let instance = create_instance();
        let manifest = r#"{"id":"combodesk","name":"ComboDesk","graph":"feedback",
            "passes":[{"kind":"feedback","reads":[4]},{"kind":"refract","reads":[0]},{"kind":"composite","reads":[]}],
            "params":[]}"#;
        let shader = r"
@group(0) @binding(1) var linear_sampler: sampler;
@group(0) @binding(4) var previous_tex: texture_2d<f32>;
@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let prev = textureSample(previous_tex, linear_sampler, uv);
    let cov = max(prev.a, 0.5);
    return vec4<f32>(0.5 * cov, 0.5 * cov, 0.5 * cov, cov);
}
";
        let effect = Effect::from_manifest(manifest, shader).expect("valid combo manifest");
        let params = effect.default_params();
        let (w, h) = (64u32, 48u32);
        let first = solid(w, h, [200, 40, 40, 255]);
        let mut renderer = match Renderer::new(&RendererSetup {
            instance: &instance,
            effect: &effect,
            size: (w, h),
            desktop: &first,
            surface: None,
            present_crop: None,
        }) {
            Ok(r) => r,
            Err(RenderError::NoAdapter { .. }) => return,
            Err(err) => panic!("combo renderer failed: {err}"),
        };
        renderer.frame(&params, 1.0, &InputState::idle()).unwrap();
        let before = read_back(&renderer);

        // A different-sized backdrop: the refract pass must see it, not the old one.
        let second = solid(32, 24, [40, 40, 200, 255]);
        renderer.update_desktop(&second).unwrap();
        renderer.frame(&params, 1.0, &InputState::idle()).unwrap();
        let after = read_back(&renderer);
        assert_ne!(
            before.pixels, after.pixels,
            "the refract pass kept sampling the old desktop after a size change"
        );
    }
}
