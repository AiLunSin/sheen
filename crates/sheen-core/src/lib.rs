//! # sheen-core
//!
//! Platform-independent data model shared by the CLI, the renderer and the
//! Windows layer.
//!
//! This crate parses effect manifests, builds render graphs, computes the
//! uniform byte layout and defines the platform traits (`CaptureSource`,
//! `WindowTarget`, `InputSource`). It contains no OS-specific code.
//!
//! ```no_run
//! use sheen_core::{EffectRegistry, RenderGraph};
//!
//! let registry = EffectRegistry::builtin();
//! let effect = registry.get("rain").unwrap();
//! let graph = RenderGraph::for_kind(effect.graph);
//!
//! assert!(graph.needs_capture()); // rain refracts the real desktop
//! ```

#![warn(clippy::pedantic)]
// Pedantic is on to keep the code readable, but these three produce noise
// rather than signal for a library this small.
#![allow(
    clippy::must_use_candidate,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc
)]

pub mod effect;
pub mod graph;
pub mod input;
pub mod param;
pub mod platform;
pub mod scratch;
pub mod uniform;

pub use effect::{Effect, EffectRegistry, Manifest, PackError};
pub use graph::{GraphKind, GraphSpec, GraphSpecError, Pass, PassKind, PassSpec, RenderGraph};
pub use input::{InputSnapshot, InputState};
pub use param::{ParamKind, ParamSchema, ParamSet, ParamValue};
pub use platform::{
    CaptureSource, CapturedFrame, Cursor, DEFAULT_WINDOW_LIMIT, InputEvent, InputSource,
    Interaction, OverlapRule, Placement, PlacementMode, PlacementReport, RegionConfig, RegionLayer,
    RegionRect, RegionReport, RegionSemantics, RegionWindow, RegionWindowPlan, SeamReport,
    TargetWindow, WindowTarget, ZOrder,
};
pub use scratch::{ScratchDir, ScratchError, scratch_dir, sweep_stale};
pub use uniform::{Encoding, UniformField, UniformLayout};
