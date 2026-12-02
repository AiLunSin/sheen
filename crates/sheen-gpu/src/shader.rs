//! WGSL validation without a GPU.
//!
//! `sheen check` used to be able to say only that a file called `effect.wgsl`
//! existed and contained the string `fn fs_main`. A shader that failed to
//! compile looked perfect until the first frame. This module closes that gap
//! with naga — the same parser and validator wgpu runs internally — so a pack
//! can be checked on a machine with no graphics card at all.
//!
//! Two things are checked:
//!
//! 1. **Does it compile?** Parse, then type-check, with the line number
//!    preserved so the message points at the offending line.
//! 2. **Does it speak the host's binding contract?** Bindings are positional
//!    (`0` desktop texture, `1` sampler, `2` uniforms, `3` aux texture). A
//!    shader that puts its sampler at `0` still compiles — it just never gets
//!    the right resource, and the failure looks like a black frame.

use std::fmt;

/// What a declared binding is, as far as the host is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingKind {
    /// `texture_2d<f32>` — the desktop, or the auxiliary buffer.
    Texture,
    /// `sampler`
    Sampler,
    /// `var<uniform>` — the `Params` block.
    Uniform,
    /// Anything else; not part of the contract.
    Other,
}

impl BindingKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Texture => "texture",
            Self::Sampler => "sampler",
            Self::Uniform => "uniform",
            Self::Other => "other",
        }
    }
}

/// One `@group(0) @binding(n)` declaration found in the shader.
#[derive(Debug, Clone)]
pub struct BindingInfo {
    pub group: u32,
    pub binding: u32,
    pub name: String,
    pub kind: BindingKind,
}

/// A shader that passed validation.
#[derive(Debug, Clone, Default)]
pub struct ShaderInfo {
    /// Fragment entry points, in declaration order.
    pub entry_points: Vec<String>,
    /// Declared bindings, sorted by binding index.
    pub bindings: Vec<BindingInfo>,
}

/// Why a shader was rejected.
#[derive(Debug, Clone)]
pub enum ShaderError {
    /// Not valid WGSL.
    Parse {
        line: u32,
        column: u32,
        message: String,
        /// naga's rendered diagnostic, with the source line and a caret.
        rendered: String,
    },
    /// Parses, but the types do not hold together.
    Validate {
        line: u32,
        column: u32,
        message: String,
        rendered: String,
    },
    /// No fragment entry point called `fs_main`.
    MissingEntryPoint {
        /// Entry points that do exist.
        found: Vec<String>,
    },
    /// `fs_main` has the wrong shape.
    EntryPointSignature { detail: String },
    /// Bindings do not match the host's positional contract.
    Contract { violations: Vec<String> },
}

impl fmt::Display for ShaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse { message, .. } | Self::Validate { message, .. } => f.write_str(message),
            Self::MissingEntryPoint { .. } => {
                f.write_str("no fragment entry point called `fs_main`")
            }
            Self::EntryPointSignature { detail } => {
                write!(f, "`fs_main` has the wrong shape: {detail}")
            }
            Self::Contract { violations } => write!(f, "{}", violations.join("; ")),
        }
    }
}

impl std::error::Error for ShaderError {}

const HINT_PARSE: &str = "WGSL is strict: `let` needs a value, every statement ends in `;`, and generic types are spelled `vec4<f32>`";
const HINT_VALIDATE: &str = "the text parses but the types do not line up — check what you pass to textureSample and sin/pow";
const HINT_ENTRY: &str = "effect.wgsl must define: @fragment fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32>";
const HINT_SIGNATURE: &str = "keep the signature exactly as the template has it: one `uv: vec2<f32>` in, one `vec4<f32>` out";
const HINT_CONTRACT: &str = "bindings are positional: 0 = desktop texture, 1 = sampler, 2 = uniform Params, 3 = aux texture, 4 = previous frame (only with \"graph\": \"feedback\"), 5 = uniform Input";

impl ShaderError {
    /// Stable machine-readable identifier, for `--json` consumers.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Parse { .. } => "shader_parse_error",
            Self::Validate { .. } => "shader_validation_error",
            Self::MissingEntryPoint { .. } => "missing_entry_point",
            Self::EntryPointSignature { .. } => "entry_point_signature",
            Self::Contract { .. } => "binding_contract",
        }
    }

    /// How to fix it, phrased as an instruction.
    pub fn hint(&self) -> &'static str {
        match self {
            Self::Parse { .. } => HINT_PARSE,
            Self::Validate { .. } => HINT_VALIDATE,
            Self::MissingEntryPoint { .. } => HINT_ENTRY,
            Self::EntryPointSignature { .. } => HINT_SIGNATURE,
            Self::Contract { .. } => HINT_CONTRACT,
        }
    }

    /// 1-based line, when the error came from a specific place.
    pub fn line(&self) -> Option<u32> {
        match self {
            Self::Parse { line, .. } | Self::Validate { line, .. } if *line > 0 => Some(*line),
            _ => None,
        }
    }

    /// 1-based column, when the error came from a specific place.
    pub fn column(&self) -> Option<u32> {
        match self {
            Self::Parse { column, .. } | Self::Validate { column, .. } if *column > 0 => {
                Some(*column)
            }
            _ => None,
        }
    }

    /// The full diagnostic, source excerpt included.
    pub fn rendered(&self) -> Option<&str> {
        match self {
            Self::Parse { rendered, .. } | Self::Validate { rendered, .. } => Some(rendered),
            _ => None,
        }
    }

    /// Every code this module can emit, paired with its hint.
    pub fn catalog() -> Vec<(&'static str, &'static str)> {
        vec![
            ("shader_parse_error", HINT_PARSE),
            ("shader_validation_error", HINT_VALIDATE),
            ("missing_entry_point", HINT_ENTRY),
            ("entry_point_signature", HINT_SIGNATURE),
            ("binding_contract", HINT_CONTRACT),
        ]
    }
}

/// Validate a shader and describe what it binds.
pub fn inspect(source: &str) -> Result<ShaderInfo, ShaderError> {
    let module = naga::front::wgsl::parse_str(source).map_err(|err| {
        let (line, column) = err
            .location(source)
            .map_or((0, 0), |l| (l.line_number, l.line_position));
        let rendered = err.emit_to_string(source);
        ShaderError::Parse {
            line,
            column,
            message: first_line(&rendered).unwrap_or_else(|| "WGSL parse error".into()),
            rendered,
        }
    })?;

    let mut validator = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    );
    let module_info = validator.validate(&module).map_err(|err| {
        let (line, column) = err
            .location(source)
            .map_or((0, 0), |l| (l.line_number, l.line_position));
        let rendered = err.emit_to_string(source);
        ShaderError::Validate {
            line,
            column,
            message: first_line(&rendered).unwrap_or_else(|| "WGSL validation error".into()),
            rendered,
        }
    })?;
    let _ = module_info;

    let entry_points: Vec<String> = module
        .entry_points
        .iter()
        .filter(|ep| ep.stage == naga::ShaderStage::Fragment)
        .map(|ep| ep.name.clone())
        .collect();

    let bindings = collect_bindings(&module);

    let Some(entry) = module
        .entry_points
        .iter()
        .find(|ep| ep.name == "fs_main" && ep.stage == naga::ShaderStage::Fragment)
    else {
        return Err(ShaderError::MissingEntryPoint {
            found: entry_points,
        });
    };

    // The renderer draws one fullscreen triangle and hands the fragment stage
    // exactly one interpolated uv, at location 0, and reads one vec4 at location
    // 0. Checking the whole shape here means a shader that would fail pipeline
    // creation is rejected by `check`, not on the first frame.
    check_entry_signature(&module, entry)?;

    check_contract(&bindings)?;

    Ok(ShaderInfo {
        entry_points,
        bindings,
    })
}

/// Read the declared bindings out of a parsed module.
fn collect_bindings(module: &naga::Module) -> Vec<BindingInfo> {
    let mut bindings: Vec<BindingInfo> = Vec::new();

    for (_, global) in module.global_variables.iter() {
        let Some(resource) = &global.binding else {
            continue;
        };

        let kind = match &module.types[global.ty].inner {
            naga::TypeInner::Image { .. } => BindingKind::Texture,
            naga::TypeInner::Sampler { .. } => BindingKind::Sampler,
            _ if global.space == naga::AddressSpace::Uniform => BindingKind::Uniform,
            _ => BindingKind::Other,
        };

        bindings.push(BindingInfo {
            group: resource.group,
            binding: resource.binding,
            name: global.name.clone().unwrap_or_else(|| "(unnamed)".into()),
            kind,
        });
    }

    bindings.sort_by_key(|b| (b.group, b.binding));
    bindings
}

/// Check `fs_main`'s shape against the one the renderer draws.
///
/// The pipeline is built with a fullscreen triangle that writes a `vec2<f32>`
/// uv at `@location(0)`, and a single colour target at `@location(0)`
/// `vec4<f32>`. Anything else compiles as WGSL but fails pipeline creation, so
/// `check` must reject it before a frame is ever drawn.
fn check_entry_signature(
    module: &naga::Module,
    entry: &naga::EntryPoint,
) -> Result<(), ShaderError> {
    let function = &entry.function;

    if function.arguments.len() != 1 {
        return Err(ShaderError::EntryPointSignature {
            detail: format!(
                "expected 1 argument (uv), found {}",
                function.arguments.len()
            ),
        });
    }
    let argument = &function.arguments[0];
    if !is_location(argument.binding.as_ref(), 0) {
        return Err(ShaderError::EntryPointSignature {
            detail: "the uv argument must be `@location(0)`".to_owned(),
        });
    }
    if !is_vec_f32(module, argument.ty, naga::VectorSize::Bi) {
        return Err(ShaderError::EntryPointSignature {
            detail: "the uv argument must be `vec2<f32>`".to_owned(),
        });
    }

    let Some(result) = &function.result else {
        return Err(ShaderError::EntryPointSignature {
            detail: "fs_main must return `@location(0) vec4<f32>`".to_owned(),
        });
    };
    if !is_location(result.binding.as_ref(), 0) {
        return Err(ShaderError::EntryPointSignature {
            detail: "the result must be `@location(0)`".to_owned(),
        });
    }
    if !is_vec_f32(module, result.ty, naga::VectorSize::Quad) {
        return Err(ShaderError::EntryPointSignature {
            detail: "the result must be `vec4<f32>`".to_owned(),
        });
    }
    Ok(())
}

fn is_location(binding: Option<&naga::Binding>, expected: u32) -> bool {
    matches!(binding, Some(naga::Binding::Location { location, .. }) if *location == expected)
}

fn is_vec_f32(module: &naga::Module, ty: naga::Handle<naga::Type>, size: naga::VectorSize) -> bool {
    matches!(
        &module.types[ty].inner,
        naga::TypeInner::Vector {
            size: actual,
            scalar,
        } if *actual == size && scalar.kind == naga::ScalarKind::Float && scalar.width == 4
    )
}

/// The positional contract, written once so it can be quoted in errors.
///
/// Slots 4 and 5 landed together with the renderer that binds them, which is
/// the order that matters: `check` must never bless a shader the host cannot
/// run. Adding a sixth slot has to wait for a renderer behind it, for the same
/// reason.
const CONTRACT: [(u32, BindingKind, &str); 6] = [
    (0, BindingKind::Texture, "desktop texture"),
    (1, BindingKind::Sampler, "sampler"),
    (2, BindingKind::Uniform, "uniform Params"),
    (3, BindingKind::Texture, "aux texture"),
    (4, BindingKind::Texture, "previous frame texture"),
    (5, BindingKind::Uniform, "uniform Input"),
];

/// Every declared binding must sit where the host will put the resource.
pub fn check_contract(bindings: &[BindingInfo]) -> Result<(), ShaderError> {
    let mut violations = Vec::new();

    for binding in bindings {
        if binding.group != 0 {
            violations.push(format!(
                "`{}` is in @group({}), but the host only binds @group(0)",
                binding.name, binding.group
            ));
            continue;
        }

        match CONTRACT
            .iter()
            .find(|(index, _, _)| *index == binding.binding)
        {
            Some((_, expected, _label)) if *expected == binding.kind => {}
            Some((_, expected, label)) => violations.push(format!(
                "binding {} is reserved for the {label} ({}), but `{}` is a {}",
                binding.binding,
                expected.as_str(),
                binding.name,
                binding.kind.as_str()
            )),
            None => violations.push(format!(
                "`{}` uses @binding({}), which the host never fills — only 0..5 are wired up",
                binding.name, binding.binding
            )),
        }
    }

    if violations.is_empty() {
        Ok(())
    } else {
        Err(ShaderError::Contract { violations })
    }
}

/// The first non-empty line of a rendered diagnostic, for `--json` consumers
/// that want one sentence rather than a box drawing.
fn first_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.trim_start_matches("error:").trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sheen_core::EffectRegistry;

    const GOOD: &str = r"
@group(0) @binding(0) var desktop_tex: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;
struct Params { resolution: vec2<f32>, time: f32 };
@group(0) @binding(2) var<uniform> params: Params;

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    return textureSample(desktop_tex, linear_sampler, uv);
}
";

    #[test]
    fn every_builtin_pack_compiles_and_honours_the_contract() {
        // This is the test that would have caught three unrunnable packs.
        let registry = EffectRegistry::builtin();
        for effect in registry.iter() {
            let info = inspect(&effect.shader).unwrap_or_else(|err| {
                panic!(
                    "`{}` does not compile: {}",
                    effect.id,
                    err.rendered().unwrap_or_default()
                )
            });
            assert!(
                info.entry_points.iter().any(|e| e == "fs_main"),
                "`{}` lost its entry point",
                effect.id
            );
        }
    }

    #[test]
    fn a_good_shader_reports_its_bindings() {
        let info = inspect(GOOD).unwrap();
        let names: Vec<&str> = info.bindings.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["desktop_tex", "linear_sampler", "params"]);
        assert_eq!(info.bindings[2].kind, BindingKind::Uniform);
    }

    #[test]
    fn a_syntax_error_carries_a_line_number() {
        let broken = "@group(0) @binding(0) var t: texture_2d<f32>\n\
                      @fragment\n\
                      fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {\n\
                          return vec4<f32>(uv, 0.0, 1.0);\n\
                      }\n";
        let err = inspect(broken).unwrap_err();
        assert_eq!(err.code(), "shader_parse_error");
        // naga reports the missing `;` where it noticed it — at the start of
        // the next line — not at the end of the line that lacks one.
        assert!(
            matches!(err.line(), Some(1 | 2)),
            "expected a line near the missing semicolon, got {:?}",
            err.line()
        );
        // naga's rendered diagnostic carries the source excerpt, which is the
        // part that makes an error actionable without opening a file.
        let rendered = err.rendered().unwrap();
        assert!(rendered.contains("wgsl:"), "{rendered}");
        assert!(
            rendered.lines().count() > 1,
            "no source excerpt: {rendered}"
        );
    }

    #[test]
    fn a_type_error_is_caught_without_a_gpu() {
        // Type resolution happens during lowering, so naga reports this one as
        // a parse error rather than a validation error. Either way the point
        // stands: it is caught here, with a position, before any GPU work —
        // and before this module existed the pack was reported as `ok`.
        let bad = r"
@group(0) @binding(0) var desktop_tex: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;
@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let wrong: f32 = textureSample(desktop_tex, linear_sampler, uv);
    return vec4<f32>(wrong);
}
";
        let err = inspect(bad).unwrap_err();
        assert!(
            matches!(err.code(), "shader_parse_error" | "shader_validation_error"),
            "unexpected code {}",
            err.code()
        );
        assert_eq!(err.line(), Some(6), "the error should point at the binding");
    }

    #[test]
    fn a_renamed_entry_point_names_the_ones_that_exist() {
        let renamed = GOOD.replace("fn fs_main", "fn fragment_main");
        match inspect(&renamed).unwrap_err() {
            ShaderError::MissingEntryPoint { found } => {
                assert_eq!(found, ["fragment_main"]);
            }
            other => panic!("expected missing entry point, got {other:?}"),
        }
    }

    #[test]
    fn the_wrong_thing_in_a_reserved_slot_is_rejected() {
        // Magma used to put its sampler at binding 0. It compiled, and the
        // host then handed it a texture — a black frame with no error.
        let misplaced = r"
@group(0) @binding(0) var linear_sampler: sampler;
@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(uv, 0.0, 1.0);
}
";
        match inspect(misplaced).unwrap_err() {
            ShaderError::Contract { violations } => {
                assert_eq!(violations.len(), 1);
                assert!(violations[0].contains("desktop texture"), "{violations:?}");
            }
            other => panic!("expected a contract violation, got {other:?}"),
        }
    }

    #[test]
    fn an_unused_binding_number_is_rejected() {
        let extra = GOOD.replace(
            "@group(0) @binding(2) var<uniform> params: Params;",
            "@group(0) @binding(2) var<uniform> params: Params;\n\
             @group(0) @binding(7) var<uniform> extra: Params;",
        );
        match inspect(&extra).unwrap_err() {
            ShaderError::Contract { violations } => {
                assert!(violations[0].contains("only 0..5"), "{violations:?}");
            }
            other => panic!("expected a contract violation, got {other:?}"),
        }
    }

    #[test]
    fn the_feedback_and_input_slots_are_accepted() {
        // 4 = previous frame, 5 = Input. Both are bound by every frame the
        // renderer draws, so a shader that declares them must pass.
        let modern = r"
struct Input { cursor: vec2<f32>, press: vec2<f32> };
@group(0) @binding(0) var desktop_tex: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;
@group(0) @binding(4) var previous_tex: texture_2d<f32>;
@group(0) @binding(5) var<uniform> input: Input;

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let prev = textureSample(previous_tex, linear_sampler, uv);
    return mix(prev, textureSample(desktop_tex, linear_sampler, input.cursor), 0.1);
}
";
        let info = inspect(modern).unwrap();
        let bindings: Vec<u32> = info.bindings.iter().map(|b| b.binding).collect();
        assert_eq!(bindings, [0, 1, 4, 5]);
    }

    #[test]
    fn the_previous_frame_slot_will_not_take_a_uniform() {
        // Positional means positional: 4 is a texture, whatever you want to do
        // with it. Realising this at `check` time is cheap; at frame time it is
        // a black screen.
        let wrong = GOOD.replace(
            "@group(0) @binding(2) var<uniform> params: Params;",
            "@group(0) @binding(2) var<uniform> params: Params;\n\
             @group(0) @binding(4) var<uniform> previous: Params;",
        );
        match inspect(&wrong).unwrap_err() {
            ShaderError::Contract { violations } => {
                assert!(
                    violations[0].contains("previous frame texture"),
                    "{violations:?}"
                );
            }
            other => panic!("expected a contract violation, got {other:?}"),
        }
    }

    #[test]
    fn a_wrong_uv_location_or_type_is_rejected() {
        let wrong_location = r"
@fragment
fn fs_main(@location(1) uv: vec2<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(uv, 0.0, 1.0);
}
";
        assert!(matches!(
            inspect(wrong_location).unwrap_err(),
            ShaderError::EntryPointSignature { .. }
        ));
        let wrong_type = r"
@fragment
fn fs_main(@location(0) uv: vec3<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(uv, 1.0);
}
";
        assert!(matches!(
            inspect(wrong_type).unwrap_err(),
            ShaderError::EntryPointSignature { .. }
        ));
    }

    #[test]
    fn a_wrong_return_type_is_rejected() {
        let wrong = r"
@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec3<f32> {
    return vec3<f32>(uv, 0.0);
}
";
        assert!(matches!(
            inspect(wrong).unwrap_err(),
            ShaderError::EntryPointSignature { .. }
        ));
    }

    #[test]
    fn the_canonical_signature_is_accepted() {
        let good = r"
@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(uv, 0.0, 1.0);
}
";
        let info = inspect(good).unwrap();
        assert!(info.entry_points.iter().any(|e| e == "fs_main"));
    }
}
