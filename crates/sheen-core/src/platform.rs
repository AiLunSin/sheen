//! Platform boundary.
//!
//! Nothing in this module may reference a Windows (or X11, or macOS) type.
//! The desktop runtime implements these traits; the browser demo implements
//! the subset it needs. This is what keeps `sheen-core` compilable to wasm.

/// One frame of the user's actual desktop.
#[derive(Debug, Clone, Copy)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    /// Monotonic counter; skip work when it hasn't moved.
    pub generation: u64,
}

/// Where refraction comes from.
///
/// Capturing every frame is expensive, so the graph only asks for a frame
/// when an effect actually samples the desktop. Effects that are pure
/// additive (dust, embers) never touch this at all.
///
/// Implemented by `sheen-win`'s GDI `DesktopCapture` for both `preview
/// --desktop live` (one grab) and `run` (a grab per frame). A DXGI Desktop
/// Duplication source would slot in behind the same trait.
pub trait CaptureSource {
    fn target_size(&self) -> (u32, u32);
    /// Returns `None` when nothing changed since the last call.
    fn acquire(&mut self) -> Option<CapturedFrame>;
    /// Turn the duplication session off entirely (battery, fullscreen game).
    fn set_enabled(&mut self, enabled: bool);
    fn is_enabled(&self) -> bool;
}

/// The overlay window itself.
pub trait WindowTarget {
    /// Toggle `WS_EX_TRANSPARENT` (or the platform equivalent).
    fn set_click_through(&mut self, on: bool);
    fn is_click_through(&self) -> bool;
    /// Drop the window from the compositor entirely — used by the panic key.
    fn set_visible(&mut self, visible: bool);
}

/// The three interaction states from the design doc.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Interaction {
    /// Every click goes to the window underneath.
    PassThrough,
    /// Clicks pass through, but we still read the cursor to make effects react.
    #[default]
    Soft,
    /// Clicks inside the hit mask are consumed by the effect.
    Hard,
}

impl Interaction {
    /// Whether clicks should fall through to the window below.
    #[must_use]
    pub const fn click_through(self) -> bool {
        !matches!(self, Self::Hard)
    }

    /// The stable name used in JSON.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::PassThrough => "pass_through",
            Self::Soft => "soft",
            Self::Hard => "hard",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Cursor {
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Copy)]
pub enum InputEvent {
    Moved(Cursor),
    Pressed(Cursor),
    Released(Cursor),
    /// The panic chord fired. Host must drop to `PassThrough` immediately.
    Panic,
}

/// Global cursor + click stream, independent of window focus.
///
/// `sheen-win`'s `WinInput` implements this with `GetCursorPos` +
/// `GetAsyncKeyState` on a per-frame poll. The headless renderer folds
/// [`Cursor`] plus press state into the 16-byte `Input` block on binding 5
/// (see [`crate::input::InputState`]). A `WH_MOUSE_LL` hook is the accurate
/// future swap and needs care around the panic chord.
pub trait InputSource {
    fn cursor(&self) -> Option<Cursor>;
    fn poll(&mut self) -> Option<InputEvent>;
}
/// Where the overlay sits in the desktop's stacking (z) order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZOrder {
    /// Above ordinary application windows (what `sheen run` does today).
    AboveWindows,
    /// Below ordinary application windows but above the desktop.
    BelowWindows,
    /// Among the desktop icons, above them.
    IconAbove,
    /// Below the desktop icons.
    IconBelow,
}

impl ZOrder {
    /// The stable name used in JSON and on the CLI.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::AboveWindows => "above_windows",
            Self::BelowWindows => "below_windows",
            Self::IconAbove => "icon_above",
            Self::IconBelow => "icon_below",
        }
    }

    /// Parse a name back to a value.
    #[must_use]
    pub fn parse_name(name: &str) -> Option<Self> {
        match name {
            "above_windows" => Some(Self::AboveWindows),
            "below_windows" => Some(Self::BelowWindows),
            "icon_above" => Some(Self::IconAbove),
            "icon_below" => Some(Self::IconBelow),
            _ => None,
        }
    }
}

/// A window a relative placement attaches to. The `hwnd` is an opaque integer so
/// this stays platform-agnostic; the desktop backend interprets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetWindow {
    pub hwnd: i64,
    pub title: String,
    pub pid: u32,
}

/// Whether a placement is global or relative to a target window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacementMode {
    Global,
    Relative,
}

/// A requested placement: a z-order, applied globally or relative to a target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub requested: ZOrder,
    pub mode: PlacementMode,
    pub target: Option<TargetWindow>,
}

impl Placement {
    /// A global placement.
    #[must_use]
    pub const fn global(requested: ZOrder) -> Self {
        Self {
            requested,
            mode: PlacementMode::Global,
            target: None,
        }
    }

    /// A placement relative to `target`.
    #[must_use]
    pub fn relative(requested: ZOrder, target: TargetWindow) -> Self {
        Self {
            requested,
            mode: PlacementMode::Relative,
            target: Some(target),
        }
    }

    /// Structural invariants: `Relative` must carry a target; `Global` must not.
    ///
    /// # Errors
    /// A message when the mode and target disagree.
    pub fn validate(&self) -> Result<(), &'static str> {
        match self.mode {
            PlacementMode::Global if self.target.is_some() => {
                Err("global placement must not carry a target window")
            }
            PlacementMode::Relative if self.target.is_none() => {
                Err("relative placement needs a target window")
            }
            _ => Ok(()),
        }
    }
}

/// What actually happened after asking the platform for a placement.
///
/// `effective` is what the host could do; `exact` is true only when that equals
/// the request *and* nothing was approximated. `degrade_reason` says why when it
/// is not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacementReport {
    pub requested: ZOrder,
    pub effective: Option<ZOrder>,
    pub exact: bool,
    pub degrade_reason: Option<String>,
}

impl PlacementReport {
    /// An exact hit: effective == requested and nothing approximated.
    #[must_use]
    pub fn exact(requested: ZOrder) -> Self {
        Self {
            requested,
            effective: Some(requested),
            exact: true,
            degrade_reason: None,
        }
    }

    /// An approximation: effective was reached but is not guaranteed exact.
    #[must_use]
    pub fn approximate(requested: ZOrder, effective: ZOrder, reason: impl Into<String>) -> Self {
        Self {
            requested,
            effective: Some(effective),
            exact: false,
            degrade_reason: Some(reason.into()),
        }
    }

    /// Whether this report claims exact success (the single source of truth).
    #[must_use]
    pub fn is_exact(&self) -> bool {
        self.exact && self.effective == Some(self.requested) && self.degrade_reason.is_none()
    }
}

/// A rectangle in frame pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegionRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl RegionRect {
    /// Whether a point is inside (half-open: `x in [x, x+w)`).
    #[must_use]
    pub const fn contains(self, px: u32, py: u32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }

    /// A region must have positive area.
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.w > 0 && self.h > 0
    }
}

/// Whether a region lives in the overlay's own stacking band or needs its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionSemantics {
    /// Same stacking band as the overlay: alpha/hit masks express it in one window.
    SameBand,
    /// Cross-band (part above windows, part below): needs one window per band.
    CrossBand,
}

/// One region: a rect, an optional per-region z-order (`None` = the overlay's own
/// band), and its click/visibility policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionLayer {
    pub rect: RegionRect,
    pub placement: Option<ZOrder>,
    pub consumes_click: bool,
    pub visible: bool,
}

/// How overlapping regions resolve a point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlapRule {
    /// The first defined region that contains the point wins.
    FirstWins,
    /// The last defined region that contains the point wins.
    LaterWins,
}

/// A set of regions plus the overlap rule. Session-level; not written to a pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionConfig {
    pub regions: Vec<RegionLayer>,
    pub overlap_rule: OverlapRule,
}

impl RegionConfig {
    /// Structural invariants: at least one region, each with positive area.
    ///
    /// # Errors
    /// A message when the config is unusable.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.regions.is_empty() {
            return Err("regions must not be empty");
        }
        if self.regions.iter().any(|region| !region.rect.is_valid()) {
            return Err("a region has zero width or height");
        }
        Ok(())
    }

    /// Which region (if any) claims a point, following the overlap rule.
    #[must_use]
    pub fn hit_test(&self, px: u32, py: u32) -> Option<usize> {
        let mut hit = None;
        for (index, region) in self.regions.iter().enumerate() {
            if region.rect.contains(px, py) {
                match self.overlap_rule {
                    OverlapRule::FirstWins => return Some(index),
                    OverlapRule::LaterWins => hit = Some(index),
                }
            }
        }
        hit
    }

    /// The semantics of one region: `CrossBand` when it carries its own z-order.
    #[must_use]
    pub fn semantics(&self, index: usize) -> Option<RegionSemantics> {
        self.regions.get(index).map(|region| {
            if region.placement.is_some() {
                RegionSemantics::CrossBand
            } else {
                RegionSemantics::SameBand
            }
        })
    }

    /// The honest report for one region. Same-band regions are exact in one
    /// window; a cross-band region is **not** — that needs multiple windows, and
    /// the report says so plainly instead of faking it.
    #[must_use]
    pub fn report(&self, index: usize) -> Option<RegionReport> {
        let semantics = self.semantics(index)?;
        Some(match semantics {
            RegionSemantics::SameBand => RegionReport {
                index,
                semantics,
                exact: true,
                degrade_reason: None,
            },
            RegionSemantics::CrossBand => RegionReport {
                index,
                semantics,
                exact: false,
                degrade_reason: Some(
                    "one window shares a single HWND band; per-region cross-band layering needs multiple windows"
                        .into(),
                ),
            },
        })
    }
}

/// What a region can honestly claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionReport {
    pub index: usize,
    pub semantics: RegionSemantics,
    pub exact: bool,
    pub degrade_reason: Option<String>,
}

/// How many per-region windows the cross-band path will build by default.
///
/// Four is the number of stacking bands this project distinguishes
/// (`above_windows` / `below_windows` / `icon_above` / `icon_below`), and every
/// window costs a surface and a swapchain. More regions than this are reported
/// as `region_limit_exceeded` instead of silently built.
pub const DEFAULT_WINDOW_LIMIT: usize = 4;

/// One window in a cross-band split: which region it draws, where, and in which
/// stacking band.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegionWindow {
    /// Index into the [`RegionConfig::regions`] this plan came from.
    pub index: usize,
    /// The pixels the window covers, in frame coordinates.
    pub rect: RegionRect,
    /// The band this window sits in. A region without its own placement simply
    /// stays in the overlay's default band.
    pub placement: ZOrder,
}

/// A seam between two region windows, in physical pixels.
///
/// `gap_x`/`gap_y` are positive when there is a gap, negative when the windows
/// overlap, and zero when their edges meet. `aligned` is true only when they
/// meet within one physical pixel — the honest threshold for "no visible seam".
/// Pairs separated by more than a few pixels are not seams and are not listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeamReport {
    pub a: usize,
    pub b: usize,
    pub gap_x: i32,
    pub gap_y: i32,
    pub aligned: bool,
}

/// How a [`RegionConfig`] becomes a set of windows under a cap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionWindowPlan {
    /// One window per region, in definition order, capped at the caller's limit.
    pub windows: Vec<RegionWindow>,
    /// Regions past the cap. They are not drawn; the report says so.
    pub excess: Vec<usize>,
    /// Whether the cap dropped any region.
    pub limit_exceeded: bool,
    /// Seams between windows that touch or overlap.
    pub seams: Vec<SeamReport>,
}

impl RegionConfig {
    /// Split these regions into per-region windows, capped at `k_limit`.
    ///
    /// Every region gets its own window: a same-band region keeps the default
    /// band (`above_windows`), a cross-band region carries the band it named.
    /// Regions past the cap are not built — they are returned in `excess` and
    /// the plan says `limit_exceeded`, because a silently dropped region is
    /// exactly the kind of quiet lie this project refuses.
    #[must_use]
    pub fn plan_windows(&self, k_limit: usize) -> RegionWindowPlan {
        let limit = k_limit.max(1);
        let mut windows = Vec::new();
        let mut excess = Vec::new();
        for (index, region) in self.regions.iter().enumerate() {
            if windows.len() < limit {
                windows.push(RegionWindow {
                    index,
                    rect: region.rect,
                    placement: region.placement.unwrap_or(ZOrder::AboveWindows),
                });
            } else {
                excess.push(index);
            }
        }
        let seams = seams_between(&windows);
        RegionWindowPlan {
            limit_exceeded: !excess.is_empty(),
            windows,
            excess,
            seams,
        }
    }
}

/// Windows separated by more than this many pixels are no longer one visual
/// seam; they are simply different places on screen.
const SEAM_TOLERANCE: i32 = 4;

/// The seams between windows that touch or overlap within one pixel.
fn seams_between(windows: &[RegionWindow]) -> Vec<SeamReport> {
    let mut seams = Vec::new();
    for (position, a) in windows.iter().enumerate() {
        for b in &windows[position + 1..] {
            let vertical_overlap = a.rect.y < b.rect.y + b.rect.h && b.rect.y < a.rect.y + a.rect.h;
            let horizontal_overlap =
                a.rect.x < b.rect.x + b.rect.w && b.rect.x < a.rect.x + a.rect.w;
            let gap_x = span_gap(a.rect.x, a.rect.w, b.rect.x, b.rect.w);
            let gap_y = span_gap(a.rect.y, a.rect.h, b.rect.y, b.rect.h);
            // One seam per pair: side-by-side uses the x gap, stacked uses the y gap.
            let side_by_side = vertical_overlap && gap_x <= SEAM_TOLERANCE;
            let stacked = horizontal_overlap && gap_y <= SEAM_TOLERANCE;
            if side_by_side || stacked {
                let seam_x = if side_by_side { gap_x } else { 0 };
                let seam_y = if stacked { gap_y } else { 0 };
                seams.push(SeamReport {
                    a: a.index,
                    b: b.index,
                    gap_x: seam_x,
                    gap_y: seam_y,
                    aligned: seam_x.abs() <= 1 && seam_y.abs() <= 1,
                });
            }
        }
    }
    seams
}

/// Distance between two 1-D spans: positive gap, negative overlap.
fn span_gap(a_start: u32, a_len: u32, b_start: u32, b_len: u32) -> i32 {
    let a_start = i64::from(a_start);
    let a_end = a_start + i64::from(a_len);
    let b_start = i64::from(b_start);
    let b_end = b_start + i64::from(b_len);
    let gap = if b_start >= a_end {
        b_start - a_end
    } else if a_start >= b_end {
        a_start - b_end
    } else {
        // Overlap: negative of the shared length.
        -(a_end.min(b_end) - a_start.max(b_start))
    };
    i32::try_from(gap).unwrap_or(i32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [ZOrder; 4] = [
        ZOrder::AboveWindows,
        ZOrder::BelowWindows,
        ZOrder::IconAbove,
        ZOrder::IconBelow,
    ];

    #[test]
    fn zorder_roundtrip() {
        for order in ALL {
            assert_eq!(ZOrder::parse_name(order.name()), Some(order));
        }
        assert_eq!(ZOrder::parse_name("nope"), None);
    }

    #[test]
    fn placement_global_requires_no_target() {
        assert!(Placement::global(ZOrder::AboveWindows).validate().is_ok());
        let with_target = Placement {
            requested: ZOrder::AboveWindows,
            mode: PlacementMode::Global,
            target: Some(TargetWindow {
                hwnd: 1,
                title: "x".into(),
                pid: 2,
            }),
        };
        assert!(with_target.validate().is_err());
        let relative_missing = Placement {
            requested: ZOrder::BelowWindows,
            mode: PlacementMode::Relative,
            target: None,
        };
        assert!(relative_missing.validate().is_err());
        let target = TargetWindow {
            hwnd: 1,
            title: "x".into(),
            pid: 2,
        };
        assert!(
            Placement::relative(ZOrder::BelowWindows, target)
                .validate()
                .is_ok()
        );
    }

    #[test]
    fn placement_report_exact_semantics() {
        assert!(PlacementReport::exact(ZOrder::AboveWindows).is_exact());
        let approx = PlacementReport::approximate(
            ZOrder::IconBelow,
            ZOrder::BelowWindows,
            "approx via WorkerW",
        );
        assert!(!approx.is_exact());
        assert_eq!(approx.effective, Some(ZOrder::BelowWindows));
    }

    #[test]
    fn region_config_validation() {
        let empty = RegionConfig {
            regions: vec![],
            overlap_rule: OverlapRule::LaterWins,
        };
        assert!(empty.validate().is_err());
        let zero = RegionConfig {
            regions: vec![RegionLayer {
                rect: RegionRect {
                    x: 0,
                    y: 0,
                    w: 0,
                    h: 5,
                },
                placement: None,
                consumes_click: false,
                visible: true,
            }],
            overlap_rule: OverlapRule::LaterWins,
        };
        assert!(zero.validate().is_err());
        let ok = RegionConfig {
            regions: vec![RegionLayer {
                rect: RegionRect {
                    x: 0,
                    y: 0,
                    w: 10,
                    h: 10,
                },
                placement: None,
                consumes_click: false,
                visible: true,
            }],
            overlap_rule: OverlapRule::LaterWins,
        };
        assert!(ok.validate().is_ok());
    }

    #[test]
    fn overlap_rule_is_deterministic() {
        let regions = vec![
            RegionLayer {
                rect: RegionRect {
                    x: 0,
                    y: 0,
                    w: 10,
                    h: 10,
                },
                placement: None,
                consumes_click: false,
                visible: true,
            },
            RegionLayer {
                rect: RegionRect {
                    x: 5,
                    y: 5,
                    w: 10,
                    h: 10,
                },
                placement: None,
                consumes_click: false,
                visible: true,
            },
        ];
        let first = RegionConfig {
            regions: regions.clone(),
            overlap_rule: OverlapRule::FirstWins,
        };
        let later = RegionConfig {
            regions,
            overlap_rule: OverlapRule::LaterWins,
        };
        assert_eq!(first.hit_test(7, 7), Some(0));
        assert_eq!(later.hit_test(7, 7), Some(1));
        assert_eq!(first.hit_test(50, 50), None);
    }

    #[test]
    fn region_report_semantics_is_same_band_or_cross_band() {
        let same = RegionConfig {
            regions: vec![RegionLayer {
                rect: RegionRect {
                    x: 0,
                    y: 0,
                    w: 10,
                    h: 10,
                },
                placement: None,
                consumes_click: false,
                visible: true,
            }],
            overlap_rule: OverlapRule::LaterWins,
        };
        let same_report = same.report(0).unwrap();
        assert_eq!(same_report.semantics, RegionSemantics::SameBand);
        assert!(same_report.exact);

        let cross = RegionConfig {
            regions: vec![RegionLayer {
                rect: RegionRect {
                    x: 0,
                    y: 0,
                    w: 10,
                    h: 10,
                },
                placement: Some(ZOrder::BelowWindows),
                consumes_click: false,
                visible: true,
            }],
            overlap_rule: OverlapRule::LaterWins,
        };
        let cross_report = cross.report(0).unwrap();
        assert_eq!(cross_report.semantics, RegionSemantics::CrossBand);
        assert!(!cross_report.exact);
        assert!(cross_report.degrade_reason.is_some());
    }

    fn region(x: u32, y: u32, w: u32, h: u32, placement: Option<ZOrder>) -> RegionLayer {
        RegionLayer {
            rect: RegionRect { x, y, w, h },
            placement,
            consumes_click: false,
            visible: true,
        }
    }

    #[test]
    fn region_window_plan_caps_at_k_and_names_the_excess() {
        // K is a hard cap, and going past it must be visible, not silent.
        let config = RegionConfig {
            regions: (0..5).map(|i| region(i * 10, 0, 8, 8, None)).collect(),
            overlap_rule: OverlapRule::LaterWins,
        };
        let plan = config.plan_windows(4);
        assert_eq!(plan.windows.len(), 4);
        assert_eq!(plan.excess, vec![4]);
        assert!(plan.limit_exceeded);
        assert_eq!(plan.windows[0].index, 0);
        assert_eq!(plan.windows[3].index, 3);

        let under = config.plan_windows(8);
        assert_eq!(under.windows.len(), 5);
        assert!(!under.limit_exceeded);
    }

    #[test]
    fn every_region_gets_its_own_window_in_its_band() {
        // A same-band region stays in the overlay's default band; a cross-band
        // region carries the band it named, in definition order.
        let config = RegionConfig {
            regions: vec![
                region(0, 0, 32, 48, None),
                region(32, 0, 32, 48, Some(ZOrder::BelowWindows)),
            ],
            overlap_rule: OverlapRule::LaterWins,
        };
        let plan = config.plan_windows(4);
        assert_eq!(plan.windows.len(), 2);
        assert_eq!(plan.windows[0].placement, ZOrder::AboveWindows);
        assert_eq!(plan.windows[1].placement, ZOrder::BelowWindows);
        assert_eq!(plan.windows[1].index, 1);
    }

    #[test]
    fn seams_are_measured_in_physical_pixels() {
        // Two halves that meet exactly: one seam, zero gap, aligned. Two regions
        // with a two-pixel gap: a seam with a visible gap. Far apart: not a seam.
        let touching = RegionConfig {
            regions: vec![region(0, 0, 32, 48, None), region(32, 0, 32, 48, None)],
            overlap_rule: OverlapRule::LaterWins,
        };
        let plan = touching.plan_windows(4);
        assert_eq!(plan.seams.len(), 1);
        assert_eq!(plan.seams[0].gap_x, 0);
        assert_eq!(plan.seams[0].gap_y, 0);
        assert!(plan.seams[0].aligned);

        let gapped = RegionConfig {
            regions: vec![region(0, 0, 32, 48, None), region(34, 0, 32, 48, None)],
            overlap_rule: OverlapRule::LaterWins,
        };
        let plan = gapped.plan_windows(4);
        assert_eq!(plan.seams.len(), 1);
        assert_eq!(plan.seams[0].gap_x, 2);
        assert!(!plan.seams[0].aligned);

        let apart = RegionConfig {
            regions: vec![region(0, 0, 10, 10, None), region(40, 0, 10, 10, None)],
            overlap_rule: OverlapRule::LaterWins,
        };
        assert_eq!(apart.plan_windows(4).seams, Vec::new());
    }
}
