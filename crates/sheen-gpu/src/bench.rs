//! Repeatable performance benchmarks for the render paths.
//!
//! The README states the repository has "no benchmark suite". This module is the
//! smallest honest one: it times the paths that actually dominate `preview` and
//! `run`, reports percentiles, and returns a structured result a CI job or a
//! maintainer can read. It never fabricates numbers: with no GPU adapter it
//! reports `skipped` with a code instead of inventing timings.
//!
//! The goal is not cross-machine absolute equality — it is same-machine,
//! repeatable signal that proves a change (for example moving the aux blur from
//! the CPU to the GPU) actually made things faster, and that a red line is not
//! crossed silently.

use std::time::Instant;

use crate::image::{Rgba, synthetic_desktop};
use crate::preview::{self, PreviewRequest};
use crate::renderer::{self, RenderError, Renderer, RendererSetup};
use sheen_core::{Effect, EffectRegistry, InputState};

/// Default number of timing samples per scenario.
pub const DEFAULT_REPEAT: u32 = 20;
/// Frame size every scenario renders at.
pub const SIZE: (u32, u32) = (1600, 900);
/// The preview red line from the spec (`§4.1`): one frame at 1600×900.
pub const PREVIEW_THRESHOLD_MS: f64 = 300.0;

/// One thing to measure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scenario {
    /// One end-to-end `preview` of a pack that does not read binding 3.
    PreviewNoBlur,
    /// One end-to-end `preview` of a pack that reads binding 3 (the blur cost).
    PreviewBlur,
    /// Back-to-back frame submission on one renderer (a `run` steady-state proxy).
    FrameThroughput,
}

impl Scenario {
    /// Stable name, for JSON and text output.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::PreviewNoBlur => "preview_no_blur",
            Self::PreviewBlur => "preview_blur",
            Self::FrameThroughput => "frame_throughput",
        }
    }
}

/// What to run.
#[derive(Debug, Clone)]
pub struct BenchRequest {
    /// Scenarios to measure, in order.
    pub scenarios: Vec<Scenario>,
    /// Timing samples per scenario.
    pub repeat: u32,
}

impl BenchRequest {
    /// The default suite: all three scenarios, [`DEFAULT_REPEAT`] samples each.
    #[must_use]
    pub fn all() -> Self {
        Self {
            scenarios: vec![
                Scenario::PreviewNoBlur,
                Scenario::PreviewBlur,
                Scenario::FrameThroughput,
            ],
            repeat: DEFAULT_REPEAT,
        }
    }
}

/// The timing summary for one scenario.
#[derive(Debug, Clone)]
pub struct ScenarioResult {
    /// Scenario name.
    pub name: String,
    /// Median sample, milliseconds.
    pub p50_ms: f64,
    /// 95th-percentile sample, milliseconds.
    pub p95_ms: f64,
    /// How many samples were taken.
    pub samples: u32,
    /// The red line this scenario is measured against, if any.
    pub threshold_ms: Option<f64>,
    /// True when `p50_ms` exceeds `threshold_ms`.
    pub over: bool,
    /// Human note (for example the derived fps), when useful.
    pub note: Option<String>,
}

/// The whole run's result.
#[derive(Debug, Clone)]
pub struct BenchReport {
    /// Adapter name, e.g. `NVIDIA GeForce RTX 4070`.
    pub adapter: String,
    /// Backend, e.g. `Dx12`.
    pub backend: String,
    /// True when the software fallback adapter ran it.
    pub software: bool,
    /// True when no scenario ran (no adapter).
    pub skipped: bool,
    /// Stable code when [`Self::skipped`].
    pub skip_code: Option<String>,
    /// Detail for a skip, when available.
    pub detail: Option<String>,
    /// Per-scenario results.
    pub results: Vec<ScenarioResult>,
}

impl BenchReport {
    /// Build a skipped report with a code and a detail line.
    #[must_use]
    fn skipped(code: &str, detail: impl Into<String>) -> Self {
        Self {
            adapter: String::new(),
            backend: String::new(),
            software: false,
            skipped: true,
            skip_code: Some(code.to_owned()),
            detail: Some(detail.into()),
            results: Vec::new(),
        }
    }

    /// True when any non-skipped scenario exceeded its red line.
    #[must_use]
    pub fn any_over(&self) -> bool {
        self.results.iter().any(|result| result.over)
    }
}

/// Nearest-rank percentile of an already-sorted slice. `p` is in `0.0..=1.0`.
fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = (p * sorted.len() as f64).ceil() as usize;
    let index = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[index]
}

/// Sort samples and summarize them. `threshold` marks the result `over` when the
/// median exceeds it.
fn summarize(name: &str, mut samples: Vec<f64>, threshold: Option<f64>) -> ScenarioResult {
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p50_ms = percentile(&samples, 0.5);
    let p95_ms = percentile(&samples, 0.95);
    let over = threshold.is_some_and(|limit| p50_ms > limit);
    ScenarioResult {
        name: name.to_owned(),
        p50_ms,
        p95_ms,
        samples: samples.len() as u32,
        threshold_ms: threshold,
        over,
        note: None,
    }
}

/// Run `repeat` end-to-end previews of one built-in pack and summarize them.
fn run_preview(
    registry: &EffectRegistry,
    id: &str,
    name: &str,
    repeat: u32,
    desktop: &Rgba,
    input: &InputState,
    threshold: Option<f64>,
) -> ScenarioResult {
    let Some(effect) = registry.get(id) else {
        return summarize(name, Vec::new(), threshold);
    };
    let params = effect.default_params();
    let mut samples = Vec::with_capacity(repeat as usize);
    for _ in 0..repeat {
        let start = Instant::now();
        // The adapter was proven present before we got here, so an error would be
        // a real regression; record the sample regardless and let p50 reveal it.
        let _ = preview::render(&PreviewRequest {
            effect,
            params: &params,
            width: SIZE.0,
            height: SIZE.1,
            time: 1.0,
            frames: 1,
            desktop,
            input,
        });
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    summarize(name, samples, threshold)
}

/// Time back-to-back frame submission on one renderer.
fn run_frames(
    effect: &Effect,
    instance: &wgpu::Instance,
    desktop: &Rgba,
    input: &InputState,
    repeat: u32,
) -> ScenarioResult {
    let params = effect.default_params();
    let Ok(mut renderer) = Renderer::new(&RendererSetup {
        instance,
        effect,
        size: SIZE,
        desktop,
        surface: None,
        present_crop: None,
    }) else {
        return summarize("frame_throughput", Vec::new(), None);
    };
    // Warm up: first submissions pay pipeline/bind-group setup.
    for _ in 0..2 {
        let _ = renderer.frame(&params, 1.0, input);
    }
    let mut samples = Vec::with_capacity(repeat as usize);
    for _ in 0..repeat {
        let start = Instant::now();
        let _ = renderer.frame(&params, 1.0, input);
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    let mut result = summarize("frame_throughput", samples, None);
    if result.p50_ms > 0.0 {
        result.note = Some(format!("~{:.0} fps (CPU submit)", 1000.0 / result.p50_ms));
    }
    result
}

/// Run the requested scenarios. Never panics on a missing adapter: that becomes a
/// `skipped` report with `code = "no_gpu_adapter"`.
#[must_use]
pub fn run_bench(request: &BenchRequest) -> BenchReport {
    let instance = renderer::create_instance();
    let registry = EffectRegistry::builtin();
    let desktop = synthetic_desktop(SIZE.0, SIZE.1);
    let idle = InputState::idle();
    let repeat = request.repeat.max(1);

    let Some(rain) = registry.get("rain") else {
        return BenchReport::skipped("internal_error", "builtin pack `rain` is missing");
    };

    // Probe the adapter once by standing up a renderer; bail out cleanly if none.
    let probe = Renderer::new(&RendererSetup {
        instance: &instance,
        effect: rain,
        size: SIZE,
        desktop: &desktop,
        surface: None,
        present_crop: None,
    });
    let (adapter, backend, software) = match probe {
        Ok(renderer) => renderer.describe_gpu(),
        Err(err @ RenderError::NoAdapter { .. }) => {
            return BenchReport::skipped(err.code(), err.to_string());
        }
        Err(err) => return BenchReport::skipped(err.code(), err.to_string()),
    };

    let mut results = Vec::with_capacity(request.scenarios.len());
    for scenario in &request.scenarios {
        match scenario {
            Scenario::PreviewNoBlur => results.push(run_preview(
                &registry,
                "rain",
                scenario.name(),
                repeat,
                &desktop,
                &idle,
                Some(PREVIEW_THRESHOLD_MS),
            )),
            Scenario::PreviewBlur => results.push(run_preview(
                &registry,
                "mist",
                scenario.name(),
                repeat,
                &desktop,
                &idle,
                Some(PREVIEW_THRESHOLD_MS),
            )),
            Scenario::FrameThroughput => {
                results.push(run_frames(rain, &instance, &desktop, &idle, repeat));
            }
        }
    }

    BenchReport {
        adapter,
        backend,
        software,
        skipped: false,
        skip_code: None,
        detail: None,
        results,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_is_nearest_rank() {
        let sorted = [10.0, 20.0, 30.0, 40.0, 50.0];
        assert_eq!(percentile(&sorted, 0.5), 30.0);
        assert_eq!(percentile(&sorted, 0.95), 50.0);
        assert_eq!(percentile(&sorted, 0.0), 10.0);
        assert_eq!(percentile(&[], 0.5), 0.0);
    }

    #[test]
    fn summarize_reports_percentiles_and_over() {
        let result = summarize("demo", vec![50.0, 10.0, 30.0, 20.0, 40.0], Some(25.0));
        assert_eq!(result.samples, 5);
        assert_eq!(result.p50_ms, 30.0);
        assert_eq!(result.p95_ms, 50.0);
        assert_eq!(result.threshold_ms, Some(25.0));
        assert!(result.over, "median 30 > threshold 25");
    }

    #[test]
    fn summarize_without_threshold_is_never_over() {
        let result = summarize("demo", vec![1000.0, 2000.0], None);
        assert!(!result.over);
        assert!(result.threshold_ms.is_none());
    }

    #[test]
    fn scenario_names_are_stable() {
        assert_eq!(Scenario::PreviewNoBlur.name(), "preview_no_blur");
        assert_eq!(Scenario::PreviewBlur.name(), "preview_blur");
        assert_eq!(Scenario::FrameThroughput.name(), "frame_throughput");
    }

    #[test]
    fn skipped_report_has_code_and_no_results() {
        let report = BenchReport::skipped("no_gpu_adapter", "no adapter found");
        assert!(report.skipped);
        assert_eq!(report.skip_code.as_deref(), Some("no_gpu_adapter"));
        assert!(report.results.is_empty());
        assert!(!report.any_over());
    }
}
