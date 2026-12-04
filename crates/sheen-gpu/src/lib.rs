//! # sheen-gpu
//!
//! GPU side of Sheen: WGSL validation, a wgpu renderer and headless PNG output.
//!
//! [`Renderer`] owns the device, the pipeline and the ping-pong textures, and
//! draws one frame into a texture. `preview` reads that texture back and
//! composites it on the CPU; `sheen-win` presents it to a
//! `DirectComposition` swapchain. Both paths use the same shader, uniforms and
//! state.
//!
//! ```no_run
//! use sheen_core::{EffectRegistry, InputState};
//! use sheen_gpu::{image::synthetic_desktop, preview, PreviewRequest};
//!
//! let registry = EffectRegistry::builtin();
//! let effect = registry.get("rain").unwrap();
//! let desktop = synthetic_desktop(1280, 720);
//! let params = effect.default_params();
//!
//! let frame = preview::render(&PreviewRequest {
//!     effect,
//!     params: &params,
//!     width: 1280,
//!     height: 720,
//!     time: 1.0,
//!     frames: 1,
//!     desktop: &desktop,
//!     input: &InputState::idle(),
//! })
//! .unwrap();
//!
//! frame.image.write_png(std::path::Path::new("frame.png")).unwrap();
//! ```
//!
//! `frames` is the number of ping-ponged frames simulated before readback: one
//! for a stateless effect, more (say sixty) for anything that reads binding 4.
//! `input` is the cursor and click state binding 5 sees; `InputState::idle()`
//! means "nobody is pointing at this".

#![warn(clippy::pedantic)]
// Pixel maths is float maths on integers by nature. These casts are all
// bounded by the image dimensions we validate on the way in.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::cast_lossless
)]
#![allow(
    clippy::must_use_candidate,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc
)]

pub mod bench;
pub mod image;
pub mod preview;
pub mod renderer;
pub mod shader;
pub mod status;

pub use bench::{BenchReport, BenchRequest, Scenario, ScenarioResult, run_bench};
pub use image::{ImageError, Rgba};
pub use preview::{PreviewOutput, PreviewRequest};
pub use renderer::{RenderError, Renderer, RendererSetup, ResizeOutcome};
pub use shader::{BindingInfo, BindingKind, ShaderError, ShaderInfo};
pub use status::{PassStatus, pass_status};
