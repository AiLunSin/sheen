//! Effect registry and pack loading.
//!
//! An effect is a directory with two files:
//!
//! ```text
//! packs/ripple/
//! ├── manifest.json   declarative: id, name, parameters
//! └── effect.wgsl     the fragment shader
//! ```
//!
//! The built-ins go through the exact same loader a user-authored pack takes,
//! so the format is exercised on every run rather than being an untested
//! promise in the README.

use crate::graph::{GraphKind, PassSpec};
use crate::param::{ParamSchema, ParamSet};
use serde::Deserialize;
use std::fmt;
use std::path::{Path, PathBuf};

/// Declared in `manifest.json` inside a pack.
#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    /// Unique identifier, also the pack directory name and the `--effect` value.
    pub id: String,
    /// Display name.
    pub name: String,
    /// One or two sentences, shown in `sheen list`.
    #[serde(default)]
    pub description: String,
    /// What the effect needs from the host. Defaults to the cheapest graph.
    #[serde(default)]
    pub graph: GraphKind,
    /// Optional author-declared pass list (the combination protocol). When
    /// present it is authoritative over `graph`; see [`crate::graph::RenderGraph`].
    #[serde(default)]
    pub passes: Option<Vec<PassSpec>>,
    /// Tunable knobs, in the order they appear in the shader's `Params` struct.
    #[serde(default)]
    pub params: Vec<ParamSchema>,
}

/// A loaded effect: manifest plus shader source.
#[derive(Debug, Clone)]
pub struct Effect {
    /// Unique identifier.
    pub id: String,
    /// Display name.
    pub name: String,
    /// One or two sentences.
    pub description: String,
    /// WGSL source. The same file runs on wgpu (desktop) and WebGPU (browser).
    pub shader: String,
    /// Declared render path.
    pub graph: GraphKind,
    /// Author-declared pass list, if any. Authoritative over `graph` when present.
    pub passes: Option<Vec<PassSpec>>,
    /// Declared parameters.
    pub params: Vec<ParamSchema>,
}

/// Why a pack failed to load.
#[derive(Debug)]
pub enum PackError {
    /// A required file was missing or unreadable.
    Io {
        /// File that could not be read.
        path: PathBuf,
        /// Underlying error.
        source: std::io::Error,
    },
    /// `manifest.json` did not parse.
    Json {
        /// File that failed to parse.
        path: PathBuf,
        /// Underlying error.
        source: serde_json::Error,
    },
    /// The shader has no `fs_main` entry point.
    NoEntryPoint {
        /// Effect id.
        id: String,
    },
    /// Two parameters share a key, which would make the uniform block ambiguous.
    DuplicateParam {
        /// Effect id.
        id: String,
        /// The repeated key.
        key: String,
    },
    /// A parameter uses a key the uniform header already owns.
    ReservedParam {
        /// Effect id.
        id: String,
        /// The offending key.
        key: String,
    },
    /// `id` was empty.
    EmptyId,
    /// A parameter's declaration is internally inconsistent: its `default` does
    /// not match its `kind`, a float range is empty, or an enum default is not
    /// one of its options.
    InvalidParam {
        /// Effect id.
        id: String,
        /// The offending key.
        key: String,
        /// What is wrong with the declaration.
        detail: String,
    },
}

impl fmt::Display for PackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => write!(f, "cannot read {}: {source}", path.display()),
            Self::Json { path, source } => {
                write!(f, "{} is not valid JSON: {source}", path.display())
            }
            Self::NoEntryPoint { id } => {
                write!(f, "effect `{id}` has no `fn fs_main` — nothing to draw")
            }
            Self::DuplicateParam { id, key } => {
                write!(f, "effect `{id}` declares `{key}` twice")
            }
            Self::ReservedParam { id, key } => {
                write!(
                    f,
                    "effect `{id}` uses `{key}`, which every Params struct already has"
                )
            }
            Self::EmptyId => write!(f, "`id` must not be empty"),
            Self::InvalidParam { id, key, detail } => {
                write!(f, "effect `{id}` declares `{key}` badly: {detail}")
            }
        }
    }
}

impl std::error::Error for PackError {}

/// Hints live as constants so `hint()` and `catalog()` cannot drift apart.
const HINT_IO: &str = "a pack needs exactly two files: manifest.json and effect.wgsl";
const HINT_JSON: &str =
    "check for trailing commas, unescaped quotes, and that every key is double-quoted";
const HINT_ENTRY: &str = "effect.wgsl must define: @fragment fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32>";
const HINT_DUPLICATE: &str =
    "every entry in `params` needs a unique `key`; the uniform block is built from them in order";
const HINT_RESERVED: &str =
    "`resolution` and `time` are written by the host at fixed offsets; rename the parameter";
const HINT_EMPTY_ID: &str = "set `id` to the pack's folder name, lowercase, no spaces";
const HINT_INVALID_PARAM: &str = "make `default` match `kind` (float inside min..=max, true/false, [r,g,b,a], or one of `options`) and keep min <= max";

impl PackError {
    /// Every code this crate can emit, paired with its hint.
    ///
    /// `sheen schema` publishes this so a caller can see the failure modes
    /// before writing any WGSL.
    pub fn catalog() -> Vec<(&'static str, &'static str)> {
        vec![
            ("io_error", HINT_IO),
            ("manifest_parse_error", HINT_JSON),
            ("missing_entry_point", HINT_ENTRY),
            ("duplicate_param_key", HINT_DUPLICATE),
            ("reserved_param_key", HINT_RESERVED),
            ("empty_effect_id", HINT_EMPTY_ID),
            ("invalid_param", HINT_INVALID_PARAM),
        ]
    }

    /// Stable machine-readable identifier.
    ///
    /// Callers branch on this, not on the message. Renaming a code is a
    /// breaking change; rewording a message is not.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Io { .. } => "io_error",
            Self::Json { .. } => "manifest_parse_error",
            Self::NoEntryPoint { .. } => "missing_entry_point",
            Self::DuplicateParam { .. } => "duplicate_param_key",
            Self::ReservedParam { .. } => "reserved_param_key",
            Self::EmptyId => "empty_effect_id",
            Self::InvalidParam { .. } => "invalid_param",
        }
    }

    /// What to do about it.
    ///
    /// State the fix, not the symptom. An error that can be corrected from
    /// without help is the difference between a retry and a dead end.
    pub fn hint(&self) -> &'static str {
        match self {
            Self::Io { .. } => HINT_IO,
            Self::Json { .. } => HINT_JSON,
            Self::NoEntryPoint { .. } => HINT_ENTRY,
            Self::DuplicateParam { .. } => HINT_DUPLICATE,
            Self::ReservedParam { .. } => HINT_RESERVED,
            Self::EmptyId => HINT_EMPTY_ID,
            Self::InvalidParam { .. } => HINT_INVALID_PARAM,
        }
    }
}

impl Effect {
    /// Build an effect from an already-read manifest and shader source.
    pub fn from_manifest(manifest: &str, shader: impl Into<String>) -> serde_json::Result<Self> {
        let m: Manifest = serde_json::from_str(manifest)?;
        Ok(Self {
            id: m.id,
            name: m.name,
            description: m.description,
            shader: shader.into(),
            graph: m.graph,
            passes: m.passes,
            params: m.params,
        })
    }

    /// The graph this effect should run: its author `passes` if declared, else
    /// the graph implied by [`Self::graph`].
    ///
    /// A pack that fails to load never reaches here, so an invalid `passes` array
    /// falls back rather than panicking; `sheen check` is where the error surfaces.
    #[must_use]
    pub fn render_graph(&self) -> crate::graph::RenderGraph {
        crate::graph::RenderGraph::from_manifest(self.graph, self.passes.as_deref()).map_or_else(
            |_| crate::graph::RenderGraph::for_kind(self.graph),
            |(graph, _warnings)| graph,
        )
    }

    /// Load and validate a pack directory.
    pub fn from_dir(dir: &Path) -> Result<Self, PackError> {
        let manifest_path = dir.join("manifest.json");
        let shader_path = dir.join("effect.wgsl");

        let manifest = std::fs::read_to_string(&manifest_path).map_err(|source| PackError::Io {
            path: manifest_path.clone(),
            source,
        })?;
        let shader = std::fs::read_to_string(&shader_path).map_err(|source| PackError::Io {
            path: shader_path.clone(),
            source,
        })?;

        let effect = Self::from_manifest(&manifest, shader).map_err(|source| PackError::Json {
            path: manifest_path,
            source,
        })?;

        effect.validate()?;
        Ok(effect)
    }

    /// Cheap structural checks. Deliberately not a WGSL compiler — that is
    /// naga's job, and the renderer runs it before the first frame anyway.
    pub fn validate(&self) -> Result<(), PackError> {
        if self.id.trim().is_empty() {
            return Err(PackError::EmptyId);
        }
        if !self.shader.contains("fn fs_main") {
            return Err(PackError::NoEntryPoint {
                id: self.id.clone(),
            });
        }

        let mut seen: Vec<&str> = Vec::new();
        for p in &self.params {
            if crate::uniform::RESERVED.contains(&p.key.as_str()) {
                return Err(PackError::ReservedParam {
                    id: self.id.clone(),
                    key: p.key.clone(),
                });
            }
            if seen.contains(&p.key.as_str()) {
                return Err(PackError::DuplicateParam {
                    id: self.id.clone(),
                    key: p.key.clone(),
                });
            }
            seen.push(&p.key);
            if let Err(detail) = p.validate() {
                return Err(PackError::InvalidParam {
                    id: self.id.clone(),
                    key: p.key.clone(),
                    detail,
                });
            }
        }
        Ok(())
    }

    /// Params declared in the manifest but never mentioned in the shader.
    ///
    /// Not an error — a param can legitimately be read by the host only — but
    /// it is almost always a typo, and silently ignoring it would be worse.
    pub fn unused_params(&self) -> Vec<&str> {
        self.params
            .iter()
            .filter(|p| !self.shader.contains(&p.key))
            .map(|p| p.key.as_str())
            .collect()
    }

    /// Initial parameter values, seeded from the schema defaults.
    pub fn default_params(&self) -> ParamSet {
        ParamSet::from_schema(&self.params)
    }
}

/// All effects the host knows about.
#[derive(Debug, Default)]
pub struct EffectRegistry {
    effects: Vec<Effect>,
}

impl EffectRegistry {
    /// The shipped effects, loaded through the pack code path.
    pub fn builtin() -> Self {
        let mut registry = Self::default();

        for (manifest, shader) in [
            (
                include_str!("../../../packs/rain/manifest.json"),
                include_str!("../../../packs/rain/effect.wgsl"),
            ),
            (
                include_str!("../../../packs/mist/manifest.json"),
                include_str!("../../../packs/mist/effect.wgsl"),
            ),
            (
                include_str!("../../../packs/magma/manifest.json"),
                include_str!("../../../packs/magma/effect.wgsl"),
            ),
            (
                include_str!("../../../packs/wipe/manifest.json"),
                include_str!("../../../packs/wipe/effect.wgsl"),
            ),
        ] {
            registry
                .load(manifest, shader)
                .expect("built-in pack is malformed");
        }

        registry
    }

    /// Load every pack directory under `root`.
    ///
    /// Bad packs are skipped and reported, never fatal: one broken community
    /// effect must not stop the host from starting.
    pub fn load_dir(&mut self, root: &Path) -> Vec<(PathBuf, PackError)> {
        let mut failures = Vec::new();

        let Ok(entries) = std::fs::read_dir(root) else {
            return failures;
        };

        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            match Effect::from_dir(&path) {
                Ok(effect) => self.add(effect),
                Err(err) => failures.push((path, err)),
            }
        }

        failures
    }

    /// Load an effect from a manifest string and its shader source.
    pub fn load(&mut self, manifest: &str, shader: impl Into<String>) -> serde_json::Result<()> {
        let effect = Effect::from_manifest(manifest, shader)?;
        self.add(effect);
        Ok(())
    }

    /// Add an already-loaded effect.
    ///
    /// Duplicate ids are ignored so that callers can layer sources in
    /// priority order: packs on disk first, embedded built-ins as fallback.
    pub fn add(&mut self, effect: Effect) {
        if self.get(&effect.id).is_some() {
            return;
        }
        self.effects.push(effect);
    }

    /// Look up by id.
    pub fn get(&self, id: &str) -> Option<&Effect> {
        self.effects.iter().find(|e| e.id == id)
    }

    /// Iterate in load order.
    pub fn iter(&self) -> impl Iterator<Item = &Effect> {
        self.effects.iter()
    }

    /// Number of loaded effects.
    pub fn len(&self) -> usize {
        self.effects.len()
    }

    /// Whether nothing is loaded.
    pub fn is_empty(&self) -> bool {
        self.effects.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_load() {
        let reg = EffectRegistry::builtin();
        assert_eq!(reg.len(), 4);
        for id in ["rain", "mist", "magma", "wipe"] {
            assert!(reg.get(id).is_some(), "missing effect: {id}");
        }
    }

    #[test]
    fn every_builtin_has_shader_entry_point() {
        let reg = EffectRegistry::builtin();
        for e in reg.iter() {
            assert!(
                e.shader.contains("fn fs_main"),
                "effect '{}' has no fs_main entry point",
                e.id
            );
        }
    }

    #[test]
    fn every_builtin_param_is_referenced_in_its_shader() {
        // Catches the classic typo: manifest says `intensitiy`, shader reads
        // `intensity`, and the slider silently does nothing.
        let reg = EffectRegistry::builtin();
        for e in reg.iter() {
            let unused = e.unused_params();
            assert!(
                unused.is_empty(),
                "effect '{}' never reads {unused:?}",
                e.id
            );
        }
    }

    #[test]
    fn params_seed_from_defaults_and_clamp() {
        let reg = EffectRegistry::builtin();
        let effect = reg.get("rain").unwrap();
        let mut set = effect.default_params();

        assert!(set.get("intensity").is_some());

        set.set(
            "intensity",
            crate::param::ParamValue::Float(9.0),
            &effect.params,
        );
        assert_eq!(
            set.get("intensity"),
            Some(&crate::param::ParamValue::Float(1.0))
        );
    }

    #[test]
    fn missing_entry_point_is_rejected() {
        let effect = Effect::from_manifest(
            r#"{"id":"broken","name":"Broken"}"#,
            "@fragment fn fs_other() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }",
        )
        .unwrap();
        assert!(matches!(
            effect.validate(),
            Err(PackError::NoEntryPoint { .. })
        ));
    }

    #[test]
    fn duplicate_param_keys_are_rejected() {
        let manifest = r#"{
            "id": "dupe", "name": "Dupe",
            "params": [
                {"key":"a","kind":{"type":"bool"},"default":true},
                {"key":"a","kind":{"type":"bool"},"default":false}
            ]
        }"#;
        let effect = Effect::from_manifest(manifest, "fn fs_main() {}").unwrap();
        assert!(matches!(
            effect.validate(),
            Err(PackError::DuplicateParam { .. })
        ));
    }

    #[test]
    fn reserved_param_keys_are_rejected() {
        // `resolution` and `time` sit at fixed offsets in the uniform block.
        // Letting a manifest reuse those keys would write two members to one
        // address, and nothing downstream would notice.
        let manifest = r#"{
            "id": "clash", "name": "Clash",
            "params": [{"key":"time","kind":{"type":"float","min":0.0,"max":1.0},"default":0.5}]
        }"#;
        let effect = Effect::from_manifest(manifest, "fn fs_main() {}").unwrap();
        assert!(matches!(
            effect.validate(),
            Err(PackError::ReservedParam { .. })
        ));
    }

    #[test]
    fn builtin_packs_match_their_own_directories() {
        // The registry loads from embedded strings; the packs on disk must
        // stay in sync, or `sheen new` templates start lying.
        let reg = EffectRegistry::builtin();
        for id in ["rain", "mist", "magma", "wipe"] {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../packs")
                .join(id);
            let from_disk = Effect::from_dir(&dir).expect("pack on disk must load");
            let from_registry = reg.get(id).unwrap();
            assert_eq!(from_disk.shader, from_registry.shader, "{id} drifted");
        }
    }

    #[test]
    fn an_inconsistent_param_default_is_rejected() {
        // serde parses this happily; validate must not let a boolean default
        // reach a float uniform member.
        let manifest = r#"{
            "id": "bad-default", "name": "Bad",
            "params": [{"key":"x","kind":{"type":"float","min":0.0,"max":1.0},"default":true}]
        }"#;
        let effect = Effect::from_manifest(manifest, "fn fs_main() {}").unwrap();
        assert!(matches!(
            effect.validate(),
            Err(PackError::InvalidParam { .. })
        ));
    }
}
