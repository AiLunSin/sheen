//! Render graph.
//!
//! The graph is the contract between an effect and the renderer. An effect
//! never touches the swapchain, never decides whether to capture the desktop —
//! it declares a [`GraphKind`], and the host decides what runs.
//!
//! This is also where the "only capture when it matters" optimisation lives:
//! additive and emissive effects never open a duplication session, so they
//! cost one or two full-screen passes and nothing else.

use serde::{Deserialize, Serialize};

/// What an effect needs from the host.
///
/// Declared in `manifest.json` as `"graph"`. Defaults to `additive` so a new
/// pack works before its author has thought about the render path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphKind {
    /// Samples the desktop through perturbed UVs. Pays for DXGI capture.
    /// Use for anything that should look like glass, fog or water.
    Refractive,
    /// Drawn on top without reading the desktop. Cheapest.
    /// Use for particles, sparks, dust, overlays.
    #[default]
    Additive,
    /// Emissive, with bloom. Never captures, but pays for the bloom chain.
    /// Use for anything that glows.
    Emissive,
    /// Reads the previous frame back on binding 4, so state survives between
    /// frames. Never captures.
    /// Use for trails, accumulation, wiping, anything that remembers.
    ///
    /// Opt-in on purpose: making this the default would change what every
    /// existing pack means (a shader that ignores binding 4 would start paying
    /// for a second texture), and `Additive` must stay the default so a pack
    /// that forgot to declare a graph never starts recording the screen.
    Feedback,
}

/// One step of the render pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Pass {
    /// Make last frame's result readable as this frame's input (binding 4).
    ///
    /// In the headless renderer this is what the ping-pong swap does; it is a
    /// pass here so that `sheen plan` can show the dependency. An effect that
    /// declares [`GraphKind::Feedback`] without reading binding 4 still runs —
    /// it just gets a cleared texture, which `sheen check` warns about.
    Feedback,
    /// Copy the desktop into a refraction source at half resolution.
    Capture,
    /// Build normal + height from the effect's procedural field.
    NormalHeight,
    /// Sample the desktop through perturbed UVs.
    Refract,
    /// Separable gaussian, run at reduced mip.
    Blur {
        /// Kernel radius in pixels.
        radius: f32,
    },
    /// Threshold + downsample + upsample.
    Bloom {
        /// Luminance above which a pixel blooms.
        threshold: f32,
    },
    /// Specular highlight, fresnel rim, ambient tint.
    Lighting,
    /// Premultiplied alpha into the composition swapchain.
    Composite,
}

/// A pass kind named in a manifest's `passes` array — the author-facing protocol.
///
/// This is **not** a general engine. It is a fixed vocabulary that lets an author
/// say "this pack reads the previous frame *and* refracts the desktop", which a
/// single [`GraphKind`] cannot express. Only `feedback`, `capture`, `refract` and
/// `composite` are executed today; the rest can be declared and appear as
/// `[declared]` in `sheen plan`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PassKind {
    Feedback,
    Capture,
    NormalHeight,
    Refract,
    Blur,
    Bloom,
    Lighting,
    Composite,
}

impl PassKind {
    /// The renderer's pass for this kind.
    #[must_use]
    pub fn to_pass(self) -> Pass {
        match self {
            Self::Feedback => Pass::Feedback,
            Self::Capture => Pass::Capture,
            Self::NormalHeight => Pass::NormalHeight,
            Self::Refract => Pass::Refract,
            Self::Blur => Pass::Blur { radius: 6.0 },
            Self::Bloom => Pass::Bloom { threshold: 0.8 },
            Self::Lighting => Pass::Lighting,
            Self::Composite => Pass::Composite,
        }
    }
}

/// One pass in an author-declared `passes` array.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PassSpec {
    /// Which pass this is.
    pub kind: PassKind,
    /// Bindings this pass reads (e.g. `4` = previous frame, `0` = desktop).
    #[serde(default)]
    pub reads: Vec<u32>,
}

/// A whole `passes` array from a manifest. The last pass should be `composite`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphSpec {
    /// Ordered passes.
    pub passes: Vec<PassSpec>,
}

/// Why an author's `passes` array is invalid (or merely suspect).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphSpecError {
    /// A pass reads binding 4 but no `feedback` pass exists to produce it.
    FeedbackBindingWithoutPass,
    /// `graph` and `passes` disagree. Warning: `passes` wins.
    GraphPassesConflict,
    /// A `kind` string is not a known pass kind.
    UnknownPassKind(String),
}

impl GraphSpecError {
    /// Stable machine-readable identifier, in the same family as the existing
    /// `feedback_binding_without_graph` warning.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::FeedbackBindingWithoutPass => "feedback_binding_without_pass",
            Self::GraphPassesConflict => "graph_passes_conflict",
            Self::UnknownPassKind(_) => "unknown_pass_kind",
        }
    }

    /// One-line, actionable fix.
    #[must_use]
    pub fn hint(&self) -> &'static str {
        match self {
            Self::FeedbackBindingWithoutPass => {
                "add a `feedback` pass to `passes`, or stop reading binding 4"
            }
            Self::GraphPassesConflict => {
                "`passes` is authoritative; align the `graph` string with it, or drop one"
            }
            Self::UnknownPassKind(_) => {
                "use one of: feedback, capture, normal_height, refract, blur, bloom, lighting, composite"
            }
        }
    }

    /// Human-readable message.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::FeedbackBindingWithoutPass => {
                "a pass reads binding 4 (previous frame) but no `feedback` pass is declared".into()
            }
            Self::GraphPassesConflict => "`graph` and `passes` disagree; `passes` wins".into(),
            Self::UnknownPassKind(kind) => format!("unknown pass kind `{kind}`"),
        }
    }
}

/// The ordered pass list a given effect will execute.
#[derive(Debug, Clone, Default)]
pub struct RenderGraph {
    passes: Vec<Pass>,
}

impl RenderGraph {
    fn new(passes: Vec<Pass>) -> Self {
        Self { passes }
    }

    /// The pass list for a declared graph kind.
    pub fn for_kind(kind: GraphKind) -> Self {
        match kind {
            GraphKind::Refractive => Self::new(vec![
                Pass::Capture,
                Pass::NormalHeight,
                Pass::Refract,
                Pass::Blur { radius: 6.0 },
                Pass::Lighting,
                Pass::Composite,
            ]),
            GraphKind::Additive => {
                Self::new(vec![Pass::NormalHeight, Pass::Lighting, Pass::Composite])
            }
            GraphKind::Emissive => Self::new(vec![
                Pass::NormalHeight,
                Pass::Bloom { threshold: 0.8 },
                Pass::Lighting,
                Pass::Composite,
            ]),
            // Nothing else runs for feedback: state is an extra *input*, not an
            // extra pipeline. A wipe that also refracts would need a second
            // graph kind, and that is a real gap — recorded, not hidden.
            GraphKind::Feedback => Self::new(vec![
                Pass::Feedback,
                Pass::NormalHeight,
                Pass::Lighting,
                Pass::Composite,
            ]),
        }
    }

    /// The passes, in execution order.
    pub fn passes(&self) -> &[Pass] {
        &self.passes
    }

    /// Whether the desktop duplication session must be running.
    pub fn needs_capture(&self) -> bool {
        self.passes.contains(&Pass::Capture)
    }

    /// Validate an author `passes` array against the declared `graph`.
    ///
    /// Returns `Err` for a hard error (a pass reads binding 4 with no `feedback`
    /// pass), or `Ok(warnings)` otherwise. `graph`/`passes` disagreement is a
    /// warning, not an error: `passes` is authoritative and the author is told.
    pub fn validate_spec(
        spec: &GraphSpec,
        kind: GraphKind,
    ) -> Result<Vec<GraphSpecError>, GraphSpecError> {
        let has_feedback = spec.passes.iter().any(|p| p.kind == PassKind::Feedback);
        let reads_previous = spec.passes.iter().any(|p| p.reads.contains(&4));
        if reads_previous && !has_feedback {
            return Err(GraphSpecError::FeedbackBindingWithoutPass);
        }

        let mut warnings = Vec::new();
        let has_capture = spec.passes.iter().any(|p| p.kind == PassKind::Capture);
        let capture_expected = kind == GraphKind::Refractive;
        let feedback_expected = kind == GraphKind::Feedback;
        if capture_expected != has_capture || feedback_expected != has_feedback {
            warnings.push(GraphSpecError::GraphPassesConflict);
        }
        Ok(warnings)
    }

    /// Build a graph from an already-validated author `passes` array.
    #[must_use]
    pub fn from_spec(spec: &GraphSpec) -> Self {
        Self::new(spec.passes.iter().map(|p| p.kind.to_pass()).collect())
    }

    /// The graph an effect should run: its `passes` if declared (and valid),
    /// otherwise the graph implied by its `graph` string.
    ///
    /// # Errors
    /// [`GraphSpecError::FeedbackBindingWithoutPass`] when a pass reads binding 4
    /// with no `feedback` pass.
    pub fn from_manifest(
        kind: GraphKind,
        passes: Option<&[PassSpec]>,
    ) -> Result<(Self, Vec<GraphSpecError>), GraphSpecError> {
        match passes {
            Some(passes) if !passes.is_empty() => {
                let spec = GraphSpec {
                    passes: passes.to_vec(),
                };
                let warnings = Self::validate_spec(&spec, kind)?;
                Ok((Self::from_spec(&spec), warnings))
            }
            _ => Ok((Self::for_kind(kind), Vec::new())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_refractive_graphs_capture() {
        // The whole performance story rests on this: additive and emissive
        // effects must not pay for desktop duplication.
        assert!(RenderGraph::for_kind(GraphKind::Refractive).needs_capture());
        assert!(!RenderGraph::for_kind(GraphKind::Additive).needs_capture());
        assert!(!RenderGraph::for_kind(GraphKind::Emissive).needs_capture());
        // Feedback is state, not capture. A trailing effect is cheap.
        assert!(!RenderGraph::for_kind(GraphKind::Feedback).needs_capture());
    }

    #[test]
    fn every_graph_ends_in_composite() {
        for kind in [
            GraphKind::Refractive,
            GraphKind::Additive,
            GraphKind::Emissive,
            GraphKind::Feedback,
        ] {
            let g = RenderGraph::for_kind(kind);
            assert_eq!(g.passes().last(), Some(&Pass::Composite), "{kind:?}");
        }
    }

    #[test]
    fn only_the_feedback_graph_reads_the_previous_frame() {
        // A pack that never declared `feedback` must not be handed a texture it
        // did not ask for — and the reverse: declaring the kind is the only way
        // to get one.
        for kind in [
            GraphKind::Refractive,
            GraphKind::Additive,
            GraphKind::Emissive,
        ] {
            assert!(
                !RenderGraph::for_kind(kind)
                    .passes()
                    .contains(&Pass::Feedback),
                "{kind:?}"
            );
        }
        assert!(
            RenderGraph::for_kind(GraphKind::Feedback)
                .passes()
                .contains(&Pass::Feedback)
        );
    }

    #[test]
    fn default_kind_is_cheapest() {
        // A pack that forgot to declare a graph must not silently start
        // capturing the screen.
        assert_eq!(GraphKind::default(), GraphKind::Additive);
    }

    #[test]
    fn kind_parses_from_manifest_spelling() {
        assert_eq!(
            serde_json::from_str::<GraphKind>("\"refractive\"").unwrap(),
            GraphKind::Refractive
        );
        assert_eq!(
            serde_json::from_str::<GraphKind>("\"feedback\"").unwrap(),
            GraphKind::Feedback
        );
    }

    #[test]
    fn passes_requires_feedback_for_binding4() {
        // Reading the previous frame without a feedback pass is a hard error.
        let bad = GraphSpec {
            passes: vec![
                PassSpec {
                    kind: PassKind::Refract,
                    reads: vec![0, 4],
                },
                PassSpec {
                    kind: PassKind::Composite,
                    reads: vec![],
                },
            ],
        };
        assert_eq!(
            RenderGraph::validate_spec(&bad, GraphKind::Refractive),
            Err(GraphSpecError::FeedbackBindingWithoutPass)
        );

        // With a feedback pass it is accepted, and the pass list is authoritative.
        let good = GraphSpec {
            passes: vec![
                PassSpec {
                    kind: PassKind::Feedback,
                    reads: vec![4],
                },
                PassSpec {
                    kind: PassKind::Refract,
                    reads: vec![0],
                },
                PassSpec {
                    kind: PassKind::Composite,
                    reads: vec![],
                },
            ],
        };
        let (graph, warnings) =
            RenderGraph::from_manifest(GraphKind::Feedback, Some(&good.passes)).unwrap();
        assert_eq!(warnings, Vec::<GraphSpecError>::new());
        assert!(graph.passes().contains(&Pass::Feedback));
        assert!(graph.passes().contains(&Pass::Refract));
    }

    #[test]
    fn from_manifest_falls_back_to_kind_when_no_passes() {
        let (graph, warnings) = RenderGraph::from_manifest(GraphKind::Refractive, None).unwrap();
        assert_eq!(warnings, Vec::<GraphSpecError>::new());
        assert!(graph.needs_capture());
    }

    #[test]
    fn graph_passes_conflict_is_a_warning() {
        // Refractive kind but no capture pass in the author list: warn, don't fail.
        let spec = GraphSpec {
            passes: vec![PassSpec {
                kind: PassKind::Composite,
                reads: vec![],
            }],
        };
        let warnings = RenderGraph::validate_spec(&spec, GraphKind::Refractive).unwrap();
        assert_eq!(warnings, vec![GraphSpecError::GraphPassesConflict]);
    }

    #[test]
    fn author_passes_define_the_graph_that_runs() {
        // `passes` are authoritative. A combination pack that declares a
        // `capture` pass must report `needs_capture` even though its `graph`
        // kind (additive) would not; building the graph with `for_kind` instead
        // silently skipped live capture and printed the wrong pass list.
        let passes = vec![
            PassSpec {
                kind: PassKind::Capture,
                reads: vec![],
            },
            PassSpec {
                kind: PassKind::Refract,
                reads: vec![0],
            },
            PassSpec {
                kind: PassKind::Composite,
                reads: vec![],
            },
        ];
        let (graph, _) = RenderGraph::from_manifest(GraphKind::Additive, Some(&passes)).unwrap();
        assert!(
            graph.needs_capture(),
            "a declared capture pass must set needs_capture"
        );
        assert!(graph.passes().contains(&Pass::Refract));
        assert!(
            !RenderGraph::for_kind(GraphKind::Additive).needs_capture(),
            "the kind alone does not capture; only the passes do"
        );
    }
}
