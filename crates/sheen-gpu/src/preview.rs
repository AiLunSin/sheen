//! Headless rendering: a pack in, a PNG out.
//!
//! No window, no surface, no event loop. The frame itself is drawn by
//! [`crate::Renderer`] — the same renderer `sheen run` drives — and this module
//! only adds the two steps a file needs: read the texture back, and composite
//! the premultiplied result over a desktop image on the CPU.
//!
//! That split is load-bearing. If `preview` grew its own draw path it would stop
//! predicting what the overlay shows, and an author would be debugging a frame
//! nobody ever sees.
//!
//! Why the readback and the CPU composite stay here rather than in the renderer:
//! the overlay lets DWM composite (that is what a `PreMultiplied` swapchain is
//! for), and a tool that quietly did the same blend twice would hide exactly the
//! alpha mistakes this command exists to expose.

use crate::image::Rgba;
use crate::renderer::{self, RenderError, Renderer, RendererSetup, align_to};
use sheen_core::{Effect, InputState, ParamSet};

pub use crate::renderer::{MAX_DIM, MIN_DIM};

/// Width used when `--size` is not given.
pub const DEFAULT_WIDTH: u32 = 1280;
/// Height used when `--size` is not given.
pub const DEFAULT_HEIGHT: u32 = 720;
/// Frames simulated when the caller does not say.
///
/// One, not sixty: a single frame is the honest default for a stateless effect,
/// and pretending otherwise would make `preview` slower for no visible gain.
pub const DEFAULT_FRAMES: u32 = 1;
/// Frames a stateful effect gets when the caller does not say.
///
/// A pack that reads binding 4 needs frames before it looks like itself. At one
/// frame `wipe` renders an almost empty desktop because its relaxation step has
/// run only once, which looks like a shader bug but is not. Sixty frames (about
/// two seconds of simulated time) avoid that failure mode, so the feedback
/// graph gets this by default.
pub const DEFAULT_FEEDBACK_FRAMES: u32 = 60;
/// Seconds between simulated frames. 60 Hz, the refresh rate the product
/// assumes; `--time` still names the *last* frame, so the animation a caller
/// asks for is the animation they get.
pub const FRAME_DT: f32 = 1.0 / 60.0;

/// Everything needed for one preview.
pub struct PreviewRequest<'a> {
    /// The pack to draw.
    pub effect: &'a Effect,
    /// Values for its declared parameters.
    pub params: &'a ParamSet,
    /// Output width in pixels.
    pub width: u32,
    /// Output height in pixels.
    pub height: u32,
    /// Seconds on the last simulated frame; picks a moment of the animation.
    pub time: f32,
    /// How many frames to simulate before reading back. State needs `> 1`.
    pub frames: u32,
    /// What sits "behind" the effect. Sampled by refractive packs.
    pub desktop: &'a Rgba,
    /// Cursor and click state, as binding 5 sees it.
    pub input: &'a InputState,
}

impl PreviewRequest<'_> {
    /// The time of a given simulated frame, oldest first.
    ///
    /// The last frame lands exactly on `request.time`, so `--time 4.5
    /// --frames 60` means "the animation up to 4.5s", not "4.5s plus a second".
    fn frame_time(&self, frames: u32, index: u32) -> f32 {
        let remaining = (frames - 1 - index) as f32;
        (self.time - remaining * FRAME_DT).max(0.0)
    }
}

/// One read-back frame, for multi-frame output.
#[derive(Debug, Clone)]
pub struct FrameRecord {
    /// 1-based frame number (frame 1 is the first simulated frame).
    pub index: u32,
    /// The simulated time of this frame.
    pub time: f32,
    /// The composited frame (premultiplied effect over the desktop), opaque.
    pub image: Rgba,
}

/// Which frames to compare in a montage. Frame numbers are 1-based; `None`
/// means "the first" / "the last".
#[derive(Debug, Clone, Copy)]
pub struct CompareSpec {
    /// First frame of the comparison (default: frame 1).
    pub first: Option<u32>,
    /// Last frame of the comparison (default: the final frame).
    pub last: Option<u32>,
}

/// Extra output a caller can ask for beyond the single composited PNG.
#[derive(Debug, Clone, Copy, Default)]
pub struct SweepSpec {
    /// Capture every Nth frame (1-based) in addition to the last. `None` keeps
    /// the old single-frame behaviour exactly.
    pub every: Option<u32>,
    /// Also build a before/after montage of the named frames.
    pub compare: Option<CompareSpec>,
}

/// The rendered frame and what drew it.
#[derive(Debug)]
pub struct PreviewOutput {
    /// Composited frame, opaque.
    pub image: Rgba,
    /// How many frames were simulated to produce [`Self::image`].
    pub frames: u32,
    /// Adapter name, e.g. `NVIDIA GeForce RTX 4070`.
    pub adapter: String,
    /// Backend that ran it, e.g. `Dx12`.
    pub backend: String,
    /// True when the adapter was the software fallback rather than a GPU.
    pub software: bool,
    /// Every frame read back this run (always includes the last). In the default
    /// single-frame case this is just the last frame.
    pub captured: Vec<FrameRecord>,
    /// A montage of the compared frames, when [`SweepSpec::compare`] was set.
    pub compare_image: Option<Rgba>,
}

/// Render one frame, or a sequence of them, and read the last one back.
///
/// # Errors
/// Returns [`RenderError::Shader`] if the pack's WGSL does not compile, and
/// [`RenderError::NoAdapter`] on machines with no graphics adapter at all.
pub fn render(request: &PreviewRequest<'_>) -> Result<PreviewOutput, RenderError> {
    render_with(request, &SweepSpec::default())
}

/// Render with an optional multi-frame sweep / comparison.
///
/// With a default [`SweepSpec`] this is byte-for-byte the old single-frame
/// behaviour. With `every`/`compare` set it reads back more frames and can build
/// a before/after montage, so a reader can judge "is the trail growing or
/// settling?" from one file.
///
/// # Errors
/// Returns [`RenderError::Shader`] if the pack's WGSL does not compile,
/// [`RenderError::NoAdapter`] on machines with no graphics adapter, and
/// [`RenderError::Backend`] with `stage: "every"` when `every` is zero.
pub fn render_with(
    request: &PreviewRequest<'_>,
    sweep: &SweepSpec,
) -> Result<PreviewOutput, RenderError> {
    let frames = request.frames.max(1);
    if sweep.every == Some(0) {
        return Err(RenderError::Backend {
            stage: "every",
            message: "--every must be at least 1".into(),
        });
    }

    let instance = renderer::create_instance();
    let mut renderer = Renderer::new(&RendererSetup {
        instance: &instance,
        effect: request.effect,
        size: (request.width, request.height),
        desktop: request.desktop,
        surface: None,
        present_crop: None,
    })?;
    let (width, height) = renderer.size();

    let multi = sweep.every.is_some() || sweep.compare.is_some();

    let mut captured: Vec<FrameRecord> = Vec::new();
    let mut last_image: Option<Rgba> = None;

    for index in 0..frames {
        let time = request.frame_time(frames, index);
        renderer.frame(request.params, time, request.input)?;
        let frame_no = index + 1;
        let is_last = frame_no == frames;
        let want = if multi {
            let every_hit = sweep.every.is_some_and(|every| frame_no % every == 0);
            let compare_hit = sweep.compare.as_ref().is_some_and(|spec| {
                spec.first.map_or(frame_no == 1, |n| n == frame_no)
                    || spec.last.map_or(is_last, |n| n == frame_no)
            });
            every_hit || is_last || compare_hit
        } else {
            is_last
        };
        if want {
            let effect_frame = read_back(&renderer, width, height)?;
            let composited = effect_frame.composite_premultiplied_over(request.desktop);
            if is_last {
                last_image = Some(composited.clone());
            }
            captured.push(FrameRecord {
                index: frame_no,
                time,
                image: composited,
            });
        }
    }

    let image = if let Some(image) = last_image {
        image
    } else {
        let effect_frame = read_back(&renderer, width, height)?;
        effect_frame.composite_premultiplied_over(request.desktop)
    };

    let compare_image = sweep.compare.as_ref().and_then(|spec| {
        let first = spec.first.unwrap_or(1);
        let last = spec.last.unwrap_or(frames);
        let a = captured.iter().find(|record| record.index == first)?;
        let b = captured.iter().find(|record| record.index == last)?;
        Some(Rgba::montage(
            &[(&a.image, "first"), (&b.image, "last")],
            8,
            [16, 16, 24, 255],
        ))
    });

    let (adapter, backend, software) = renderer.describe_gpu();

    Ok(PreviewOutput {
        image,
        frames,
        adapter,
        backend,
        software,
        captured,
        compare_image,
    })
}

/// Copy the renderer's last frame out of the GPU.
fn read_back(renderer: &Renderer, width: u32, height: u32) -> Result<Rgba, RenderError> {
    let device = renderer.device();
    let queue = renderer.queue();

    let padded_row = align_to(width * 4, wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("sheen.readback"),
        size: u64::from(padded_row) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("sheen.readback.encoder"),
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: renderer.last_texture(),
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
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
    queue.submit(Some(encoder.finish()));

    let slice = readback.slice(..);
    let (sender, receiver) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = sender.send(result);
    });
    let _ = device.poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: None,
    });

    receiver
        .recv()
        .map_err(|err| RenderError::Backend {
            stage: "readback",
            message: err.to_string(),
        })?
        .map_err(|err| RenderError::Backend {
            stage: "readback",
            message: err.to_string(),
        })?;

    let mapped = slice
        .get_mapped_range()
        .map_err(|err| RenderError::Backend {
            stage: "readback",
            message: err.to_string(),
        })?;
    let mut frame = Rgba::new(width, height);
    for y in 0..height {
        let row = &mapped[(y as usize) * (padded_row as usize)..];
        let destination =
            &mut frame.pixels[(y as usize) * (width as usize) * 4..][..(width as usize) * 4];
        destination.copy_from_slice(&row[..(width as usize) * 4]);
    }
    drop(mapped);
    readback.unmap();

    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::synthetic_desktop;
    use sheen_core::EffectRegistry;

    fn render_builtin(id: &str) -> Option<PreviewOutput> {
        let registry = EffectRegistry::builtin();
        let effect = registry.get(id).unwrap();
        let params = effect.default_params();
        let desktop = synthetic_desktop(320, 180);

        // A machine without a GPU is not a test failure — `sheen check` is the
        // command that must work everywhere.
        match render(&PreviewRequest {
            effect,
            params: &params,
            width: 320,
            height: 180,
            time: 1.5,
            frames: DEFAULT_FRAMES,
            desktop: &desktop,
            input: &InputState::idle(),
        }) {
            Ok(output) => Some(output),
            Err(RenderError::NoAdapter { .. }) => None,
            Err(err) => panic!("`{id}` failed to render: {err}"),
        }
    }

    /// Render `wipe` for `frames` frames at a small size. `None` means this
    /// machine has no adapter at all.
    fn render_wipe(frames: u32, input: &InputState) -> Option<PreviewOutput> {
        let registry = EffectRegistry::builtin();
        let effect = registry.get("wipe").unwrap();
        let params = effect.default_params();
        let desktop = synthetic_desktop(320, 180);

        match render(&PreviewRequest {
            effect,
            params: &params,
            width: 320,
            height: 180,
            time: 1.5,
            frames,
            desktop: &desktop,
            input,
        }) {
            Ok(output) => Some(output),
            Err(RenderError::NoAdapter { .. }) => None,
            Err(err) => panic!("`wipe@{frames}` failed to render: {err}"),
        }
    }

    #[test]
    fn every_builtin_pack_produces_a_frame() {
        for id in ["rain", "mist", "magma", "wipe"] {
            let Some(output) = render_builtin(id) else {
                return;
            };
            assert_eq!((output.image.width, output.image.height), (320, 180));
            // Composited over an opaque desktop, so alpha is always 255.
            assert_eq!(output.image.pixel(10, 10)[3], 255);
        }
    }

    #[test]
    fn the_frame_is_not_a_flat_colour() {
        let Some(output) = render_builtin("rain") else {
            return;
        };
        let mut distinct = std::collections::HashSet::new();
        for y in (0..output.image.height).step_by(7) {
            for x in (0..output.image.width).step_by(7) {
                distinct.insert(output.image.pixel(x, y));
            }
        }
        assert!(distinct.len() > 10, "the rain frame looks empty");
    }

    #[test]
    fn an_impossible_size_is_rejected_before_the_gpu_is_touched() {
        let registry = EffectRegistry::builtin();
        let effect = registry.get("rain").unwrap();
        let params = effect.default_params();
        let desktop = synthetic_desktop(32, 32);

        let err = render(&PreviewRequest {
            effect,
            params: &params,
            width: 1,
            height: 1,
            time: 0.0,
            frames: 1,
            desktop: &desktop,
            input: &InputState::idle(),
        })
        .unwrap_err();

        assert_eq!(err.code(), "invalid_size");
    }

    #[test]
    fn the_last_frame_lands_on_the_requested_time() {
        let registry = EffectRegistry::builtin();
        let effect = registry.get("rain").unwrap();
        let params = effect.default_params();
        let desktop = synthetic_desktop(16, 16);
        let input = InputState::idle();
        let request = PreviewRequest {
            effect,
            params: &params,
            width: 16,
            height: 16,
            time: 1.5,
            frames: 60,
            desktop: &desktop,
            input: &input,
        };

        assert!((request.frame_time(60, 59) - 1.5).abs() < 1e-6);
        assert!((request.frame_time(60, 0) - (1.5 - 59.0 * FRAME_DT)).abs() < 1e-5);
        // Never negative, even when the caller asks for a very short moment.
        let early = PreviewRequest {
            time: 0.1,
            ..request
        };
        assert_eq!(early.frame_time(60, 0), 0.0);
    }

    #[test]
    fn frames_do_not_leak_into_a_stateless_pack() {
        // The regression that matters most about the ping-pong: an effect that
        // never declared `feedback` must be pixel-identical at one frame and at
        // sixty. If these ever diverge, state has leaked into packs that did not
        // ask for it, and every existing effect changes meaning.
        let registry = EffectRegistry::builtin();
        let effect = registry.get("rain").unwrap();
        let params = effect.default_params();
        let desktop = synthetic_desktop(320, 180);
        let input = InputState::idle();

        let render_frames = |frames: u32| -> Option<PreviewOutput> {
            match render(&PreviewRequest {
                effect,
                params: &params,
                width: 320,
                height: 180,
                time: 1.5,
                frames,
                desktop: &desktop,
                input: &input,
            }) {
                Ok(output) => Some(output),
                Err(RenderError::NoAdapter { .. }) => None,
                Err(err) => panic!("rain failed to render: {err}"),
            }
        };

        let (Some(one), Some(sixty)) = (render_frames(1), render_frames(60)) else {
            return;
        };
        assert_eq!(one.image.pixels, sixty.image.pixels);
    }

    #[test]
    fn state_accumulates_across_frames() {
        // The acceptance test for feedback, and the reason `--frames` exists:
        // a pack that remembers must look different after 60 frames than after
        // one. `wipe` carries its accumulated thickness in alpha, so comparing
        // one frame against sixty proves the ping-pong carries state without
        // asserting anything about the effect's looks.
        //
        // Cursor parked in a corner so the brush does not dominate the
        // comparison.
        let input = InputState::hovering(0.1, 0.9);
        let Some(single) = render_wipe(1, &input) else {
            return;
        };
        let accumulated = render_wipe(60, &input).expect("wipe failed to render 60 frames");
        assert_eq!(accumulated.frames, 60);

        let mut differing = 0;
        for y in (0..180).step_by(5) {
            for x in (0..320).step_by(5) {
                if single.image.pixel(x, y) != accumulated.image.pixel(x, y) {
                    differing += 1;
                }
            }
        }
        assert!(
            differing > 50,
            "60 frames look like one frame — the feedback buffer is not carrying state ({differing} samples differ)"
        );
    }

    #[test]
    fn a_cursor_changes_the_frame() {
        // Binding 5 has to reach the shader. `wipe` clears fog around the
        // pointer, so two cursor positions must give two different frames —
        // and it has to survive the sixty frames, or the brush only affected
        // frame zero.
        let left = render_wipe(60, &InputState::hovering(0.2, 0.5));
        let right = render_wipe(60, &InputState::hovering(0.8, 0.5));
        let (Some(left), Some(right)) = (left, right) else {
            return;
        };

        assert!(
            left.image.pixel(64, 90) != right.image.pixel(64, 90),
            "moving the cursor did not change the frame — binding 5 is not reaching the shader"
        );
    }
}

#[cfg(test)]
mod sweep_tests {
    use super::*;
    use crate::image::synthetic_desktop;
    use sheen_core::EffectRegistry;

    fn request<'a>(
        effect: &'a sheen_core::Effect,
        params: &'a sheen_core::ParamSet,
        desktop: &'a Rgba,
        frames: u32,
    ) -> PreviewRequest<'a> {
        static IDLE: InputState = InputState::idle();
        PreviewRequest {
            effect,
            params,
            width: 32,
            height: 24,
            time: 1.5,
            frames,
            desktop,
            input: &IDLE,
        }
    }

    #[test]
    fn default_output_is_a_single_frame() {
        let registry = EffectRegistry::builtin();
        let effect = registry.get("rain").unwrap();
        let params = effect.default_params();
        let desktop = synthetic_desktop(32, 24);
        let req = request(effect, &params, &desktop, 1);
        match render(&req) {
            Ok(out) => {
                assert_eq!(out.captured.len(), 1);
                assert_eq!(out.captured[0].index, 1);
                assert!(out.compare_image.is_none());
            }
            Err(RenderError::NoAdapter { .. }) => {}
            Err(err) => panic!("rain failed: {err}"),
        }
    }

    #[test]
    fn every_writes_a_predictable_sequence() {
        let registry = EffectRegistry::builtin();
        let effect = registry.get("wipe").unwrap();
        let params = effect.default_params();
        let desktop = synthetic_desktop(32, 24);
        let req = request(effect, &params, &desktop, 60);
        let sweep = SweepSpec {
            every: Some(10),
            compare: None,
        };
        match render_with(&req, &sweep) {
            Ok(out) => {
                let indices: Vec<u32> = out.captured.iter().map(|r| r.index).collect();
                assert_eq!(indices, vec![10, 20, 30, 40, 50, 60]);
            }
            Err(RenderError::NoAdapter { .. }) => {}
            Err(err) => panic!("wipe failed: {err}"),
        }
    }

    #[test]
    fn compare_produces_a_wide_montage() {
        let registry = EffectRegistry::builtin();
        let effect = registry.get("wipe").unwrap();
        let params = effect.default_params();
        let desktop = synthetic_desktop(32, 24);
        let req = request(effect, &params, &desktop, 20);
        let sweep = SweepSpec {
            every: None,
            compare: Some(CompareSpec {
                first: None,
                last: None,
            }),
        };
        match render_with(&req, &sweep) {
            Ok(out) => {
                let montage = out.compare_image.expect("a compare montage");
                // Two 32-wide cells + an 8px gap => 72 wide.
                assert_eq!(montage.width, 32 * 2 + 8);
            }
            Err(RenderError::NoAdapter { .. }) => {}
            Err(err) => panic!("wipe failed: {err}"),
        }
    }

    #[test]
    fn every_zero_is_a_usage_error() {
        let registry = EffectRegistry::builtin();
        let effect = registry.get("rain").unwrap();
        let params = effect.default_params();
        let desktop = synthetic_desktop(16, 16);
        let req = request(effect, &params, &desktop, 1);
        let sweep = SweepSpec {
            every: Some(0),
            compare: None,
        };
        let err = render_with(&req, &sweep).unwrap_err();
        assert!(matches!(err, RenderError::Backend { stage: "every", .. }));
    }
}

#[cfg(test)]
mod combo_tests {
    use super::*;
    use crate::image::synthetic_desktop;
    use sheen_core::Effect;

    static IDLE: InputState = InputState::idle();

    const COMBO_SHADER: &str = r"
struct Params { resolution: vec2<f32>, time: f32 };
@group(0) @binding(1) var linear_sampler: sampler;
@group(0) @binding(2) var<uniform> params: Params;
@group(0) @binding(4) var previous_tex: texture_2d<f32>;
@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let prev = textureSample(previous_tex, linear_sampler, uv);
    let c = vec2<f32>(0.5) + vec2<f32>(cos(params.time), sin(params.time)) * 0.2;
    let blob = smoothstep(0.25, 0.0, distance(uv, c));
    let cov = max(prev.a, blob);
    let dir = vec2<f32>(0.5 + 0.25 * sin(uv.y * 10.0), 0.5 + 0.25 * cos(uv.x * 10.0));
    return vec4<f32>(dir.x * cov, dir.y * cov, 0.5 * cov, cov);
}
";

    fn render_imgs(manifest: &str, frames: u32) -> Option<Rgba> {
        let effect = Effect::from_manifest(manifest, COMBO_SHADER).ok()?;
        let params = effect.default_params();
        let desktop = synthetic_desktop(48, 32);
        let request = PreviewRequest {
            effect: &effect,
            params: &params,
            width: 48,
            height: 32,
            time: 1.0,
            frames,
            desktop: &desktop,
            input: &IDLE,
        };
        match render(&request) {
            Ok(out) => Some(out.image),
            Err(RenderError::NoAdapter { .. }) => None,
            Err(err) => panic!("combo render failed: {err}"),
        }
    }

    const WITH_PASSES: &str = r#"{"id":"combo","name":"combo","description":"","graph":"feedback",
        "passes":[{"kind":"feedback","reads":[4]},{"kind":"refract","reads":[0]},{"kind":"composite","reads":[]}],"params":[]}"#;
    const NO_PASSES: &str =
        r#"{"id":"combo","name":"combo","description":"","graph":"feedback","params":[]}"#;

    #[test]
    fn combo_pack_refracts_and_trails() {
        // 1 frame vs 60: the field trails, so the picture must change.
        let (Some(one), Some(many)) = (render_imgs(WITH_PASSES, 1), render_imgs(WITH_PASSES, 60))
        else {
            return; // no adapter
        };
        assert!(
            one.pixels != many.pixels,
            "a combination pack must accumulate a trail across frames"
        );

        // Same shader without a `refract` pass composites the field directly;
        // with the pass it warps the desktop, so the two must differ. This is the
        // pixel-difference proof that the extra host refract pass actually ran.
        let (Some(with), Some(without)) =
            (render_imgs(WITH_PASSES, 60), render_imgs(NO_PASSES, 60))
        else {
            return;
        };
        assert!(
            with.pixels != without.pixels,
            "declaring a `refract` pass must visibly warp the desktop"
        );
    }
}
