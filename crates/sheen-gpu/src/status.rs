//! What the renderer actually runs, as opposed to what a graph declares.
//!
//! Reports what the renderer actually executes, as opposed to what a graph
//! declares.
//!
//! Every pass carries `implemented` and a note naming the substitute when there
//! is one. `sheen plan` prints both, so an author can compare the declared
//! intent with the implemented work.
//!
//! What is real today:
//!
//! * `Feedback` — the ping-pong pair. It is the one pass with host-side work.
//! * `Composite` — CPU blending into a PNG for `preview`, or DWM blending from
//!   the premultiplied composition swapchain for `run`.
//!
//! Everything else is done inside the pack's shader.

use sheen_core::Pass;

/// Truth about one pass, next to the intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PassStatus {
    /// Whether the renderer executes this pass today.
    pub implemented: bool,
    /// What happens instead, when it does not.
    pub note: &'static str,
}

/// The renderer's account of one pass.
pub fn pass_status(pass: Pass) -> PassStatus {
    match pass {
        Pass::Feedback => PassStatus {
            implemented: true,
            note: "host-side: each frame reads the target it did not write",
        },
        Pass::Capture => PassStatus {
            implemented: true,
            note: "host-side: a GDI grab of the primary screen feeds binding 0 in `run` and `preview --desktop live`",
        },
        Pass::NormalHeight => PassStatus {
            implemented: false,
            note: "no host pass: the fragment shader computes its own field",
        },
        Pass::Refract => PassStatus {
            implemented: false,
            note: "no host pass: refraction happens inside the shader",
        },
        Pass::Blur { .. } => PassStatus {
            implemented: true,
            note: "host-side: a GPU separable gaussian fills binding 3, only when a shader reads it (CPU box blur is the fallback)",
        },
        Pass::Bloom { .. } => PassStatus {
            implemented: true,
            note: "host-side: an additive thresholded blur adds a halo for emissive or bloom-declaring packs",
        },
        Pass::Lighting => PassStatus {
            implemented: false,
            note: "no host pass: lighting happens inside the shader",
        },
        Pass::Composite => PassStatus {
            implemented: true,
            note: "preview blends on the CPU into a PNG; run presents to a premultiplied swapchain for DWM",
        },
    }
}

/// One instance of every pass variant, for `sheen schema`.
///
/// Values on `Blur`/`Bloom` are the ones the graphs actually use; they are
/// irrelevant to the status, which is the point.
pub fn catalog() -> Vec<Pass> {
    vec![
        Pass::Feedback,
        Pass::Capture,
        Pass::NormalHeight,
        Pass::Refract,
        Pass::Blur { radius: 6.0 },
        Pass::Bloom { threshold: 0.8 },
        Pass::Lighting,
        Pass::Composite,
    ]
}

/// The manifest name of a pass, for text and JSON.
pub fn pass_name(pass: Pass) -> &'static str {
    match pass {
        Pass::Feedback => "feedback",
        Pass::Capture => "capture",
        Pass::NormalHeight => "normal_height",
        Pass::Refract => "refract",
        Pass::Blur { .. } => "blur",
        Pass::Bloom { .. } => "bloom",
        Pass::Lighting => "lighting",
        Pass::Composite => "composite",
    }
}

/// Something the *host* does not do yet.
///
/// [`pass_status`] covers the graph; these are capabilities that live outside
/// it, and they are the reason `sheen run` starts with an admitted gap list
/// instead of a triumphant one. When one of them lands it is deleted from here,
/// and every command that prints them stops mentioning it — without anyone
/// having to remember to reword a paragraph.
/// Why a capability is a gap: a stub, a platform approximation, or optional.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GapCategory {
    /// Not implemented at all (a stub).
    HostStub,
    /// Implemented only approximately; the exact result depends on the OS.
    PlatformApprox,
    /// Optional feature, absent until configured.
    Optional,
}

impl GapCategory {
    /// Stable name for JSON.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::HostStub => "host_stub",
            Self::PlatformApprox => "platform_approx",
            Self::Optional => "optional",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct HostGap {
    /// Stable id, for `--json`.
    pub id: &'static str,
    /// Why this is a gap.
    pub category: GapCategory,
    /// One line, in the imperative of what is missing.
    pub summary: &'static str,
    /// What the shader sees *instead*, today.
    pub detail: &'static str,
}

/// The host capabilities that are still stubs.
pub fn host_gaps() -> Vec<HostGap> {
    // Every host capability the plan once listed here — desktop capture, live
    // mouse input, runtime resize — now has an implementation. Anything still
    // missing in a particular run is reported per-run by the overlay, so a
    // static "we can't" list would be a lie in the other direction.
    Vec::new()
}

/// The placement / layering capabilities the host does not deliver exactly.
///
/// These are capability-level facts, not per-run state: `below_windows` and
/// `icon_below` depend on undocumented shell layering, `per_region_z` needs
/// multiple windows for a true cross-band split, and `llm` generation needs a
/// configured provider. They are the single source every front end (CLI / HTTP /
/// MCP / GUI) prints, so no surface can claim otherwise.
pub fn placement_gaps() -> Vec<HostGap> {
    vec![
        HostGap {
            id: "below_windows",
            category: GapCategory::PlatformApprox,
            summary: "below_windows is approximate",
            detail: "SetWindowPos(HWND_BOTTOM) drops below ordinary windows, but the exact relationship to the desktop is Explorer-dependent",
        },
        HostGap {
            id: "icon_below",
            category: GapCategory::PlatformApprox,
            summary: "icon_below is approximate",
            detail: "applied by reparenting the overlay into Explorer's SHELLDLL_DefView host and sinking it below the icons; the shell structure is not public API and is not guaranteed stable across Explorer versions or restarts",
        },
        HostGap {
            id: "per_region_z",
            category: GapCategory::Optional,
            summary: "one window cannot split stacking bands",
            detail: "a single overlay shares one HWND band; `sheen run --multi-window --region x,y,w,h[@band]` builds one window per region (K≤4, measured seams) when you accept that cost",
        },
        HostGap {
            id: "llm",
            category: GapCategory::Optional,
            summary: "no LLM configured",
            detail: "natural-language generation needs LLM_API_KEY / LLM_BASE_URL / LLM_MODEL; the manual editor and CLI remain available",
        },
    ]
}

/// How many of `passes` the renderer actually executes.
pub fn implemented_count(passes: &[Pass]) -> usize {
    passes
        .iter()
        .filter(|p| pass_status(**p).implemented)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sheen_core::{GraphKind, RenderGraph};

    #[test]
    fn only_the_real_host_passes_are_real() {
        // The claim `plan` publishes. If a pass becomes real, this test has to
        // change — which is the point: it is the line between intent and fact.
        // `capture` became real when the GDI session landed; `blur` became
        // host-side when the GPU separable blur replaced the CPU box blur;
        // `bloom` became host-side when the additive halo landed; the remaining
        // shader-resident stages are still declarations.
        let real: Vec<&str> = catalog()
            .into_iter()
            .filter(|p| pass_status(*p).implemented)
            .map(pass_name)
            .collect();
        assert_eq!(real, ["feedback", "capture", "blur", "bloom", "composite"]);
    }

    #[test]
    fn every_unimplemented_pass_says_what_happens_instead() {
        for pass in catalog() {
            let status = pass_status(pass);
            assert!(!status.note.is_empty(), "{} has no note", pass_name(pass));
            if !status.implemented {
                assert!(
                    status.note.len() > 20,
                    "{} only says `{}`",
                    pass_name(pass),
                    status.note
                );
            }
        }
    }

    #[test]
    fn a_refractive_pack_gets_three_real_passes_out_of_six() {
        // The concrete number an author should see for `rain`: capture, blur and
        // composite are host capabilities; the other three stages live inside the
        // shader. "6 passes" reads like six stages of work, so the split must be
        // visible. (`blur` counts as an implemented capability even though it is
        // only built when a shader reads binding 3.)
        let graph = RenderGraph::for_kind(GraphKind::Refractive);
        assert_eq!(graph.passes().len(), 6);
        assert_eq!(implemented_count(graph.passes()), 3);
    }

    #[test]
    fn placement_gaps_ids_are_stable() {
        // Stable ids for callers that branch on them. Changing this set is a
        // contract change and must be deliberate.
        let ids: Vec<&str> = placement_gaps().iter().map(|gap| gap.id).collect();
        assert_eq!(ids, ["below_windows", "icon_below", "per_region_z", "llm"]);
    }
}
