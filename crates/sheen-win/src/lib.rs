//! Windows platform layer.
//!
//! This crate owns everything that touches the operating system: the layered
//! overlay window, its DirectComposition surface, screen capture, global mouse
//! input, window placement and multi-window regions. `sheen-core` and
//! `sheen-gpu` do not depend on it.
//!
//! [`overlay::run`] presents an effect through the overlay. `bin/overlay-probe`
//! is a standalone diagnostic that checks the same window without an effect.

pub mod capture;
pub mod input;
pub mod multi;
pub mod overlay;
pub mod probe;
pub mod shell;
pub mod window;

/// A failure while building or presenting the overlay.
///
/// `stage` names the step that failed, such as `create_swapchain` or
/// `dcomp_commit`.
#[derive(Debug)]
pub struct OverlayError {
    /// The step that failed, e.g. `create_swapchain`, `dcomp_commit`.
    pub stage: &'static str,
    /// What the system said.
    pub message: String,
}

impl OverlayError {
    /// Wrap a failure with the step it happened in.
    pub fn new(stage: &'static str, message: impl ToString) -> Self {
        Self {
            stage,
            message: message.to_string(),
        }
    }
}

impl std::fmt::Display for OverlayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.stage, self.message)
    }
}

impl std::error::Error for OverlayError {}
