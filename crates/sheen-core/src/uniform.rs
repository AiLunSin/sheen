//! Byte layout of the `Params` uniform block.
//!
//! Every effect receives its knobs through one uniform buffer, and the shader
//! author writes the matching `struct Params` by hand. Between those two
//! halves sits a set of alignment rules that produce *silent* failures: get an
//! offset wrong and the shader still compiles, the picture still draws, it just
//! draws something subtly wrong. Splitting `vec2<f32>` and `f32` is fine;
//! putting an `f32` where the host wrote a `vec4<f32>` is not.
//!
//! So the layout is computed here, once, and then published as JSON by
//! `sheen check` and `sheen plan`. A doc can drift from the renderer; a number
//! printed by the binary that the renderer itself consumes cannot.
//!
//! The rules implemented are WGSL's uniform address space rules:
//!
//! * `f32` and `u32` are 4-byte aligned,
//! * `vec2<f32>` is 8-byte aligned,
//! * `vec4<f32>` is 16-byte aligned,
//! * the struct itself is padded to a multiple of 16.
//!
//! ```no_run
//! use sheen_core::{EffectRegistry, UniformLayout};
//!
//! let registry = EffectRegistry::builtin();
//! let rain = registry.get("rain").unwrap();
//! let layout = UniformLayout::for_params(&rain.params);
//!
//! // resolution is a vec2<f32>: two floats, then time lands right after it.
//! assert_eq!(layout.field("resolution").unwrap().offset, 0);
//! assert_eq!(layout.field("time").unwrap().offset, 8);
//! assert_eq!(layout.size(), 32); // 20 bytes of fields, padded to 16
//! ```

// Resolution and the channel index are small by construction — a frame is at
// most 7680 wide and a colour has four channels — so these casts are exact.
#![allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]

use crate::param::{ParamKind, ParamSchema, ParamSet, ParamValue};
use std::fmt::Write as _;

/// Members every `Params` struct begins with, before any declared parameter.
///
/// An effect may not use these as parameter keys — that would place two
/// members at one offset and make the buffer ambiguous.
///
/// Cursor and click state deliberately do **not** belong here, even though they
/// are uniform data like these two. Appending a field to this header shifts the
/// offset of every declared parameter, which silently breaks every pack that
/// already exists — the one thing a format must never do. Input lives in its
/// own 16-byte block on binding 5 ([`crate::input`]), so an effect opts in by
/// declaring it.
pub const RESERVED: [&str; 2] = ["resolution", "time"];

/// How a field is spelled in WGSL, and therefore how many bytes it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    /// `f32`
    F32,
    /// `u32` — also how `bool` and `enum` arrive.
    U32,
    /// `vec2<f32>`
    Vec2,
    /// `vec4<f32>` — also how `color` arrives.
    Vec4,
}

impl Encoding {
    /// Alignment in bytes.
    pub const fn align(self) -> u32 {
        match self {
            Self::F32 | Self::U32 => 4,
            Self::Vec2 => 8,
            Self::Vec4 => 16,
        }
    }

    /// Size in bytes.
    pub const fn width(self) -> u32 {
        match self {
            Self::F32 | Self::U32 => 4,
            Self::Vec2 => 8,
            Self::Vec4 => 16,
        }
    }

    /// The WGSL type name, for diagnostics.
    pub const fn wgsl(self) -> &'static str {
        match self {
            Self::F32 => "f32",
            Self::U32 => "u32",
            Self::Vec2 => "vec2<f32>",
            Self::Vec4 => "vec4<f32>",
        }
    }

    const fn for_kind(kind: &ParamKind) -> Self {
        match kind {
            ParamKind::Float { .. } => Self::F32,
            ParamKind::Bool | ParamKind::Enum { .. } => Self::U32,
            ParamKind::Color => Self::Vec4,
        }
    }
}

/// One member of the uniform block.
#[derive(Debug, Clone)]
pub struct UniformField {
    /// Key in the manifest, or `resolution` / `time`.
    pub key: String,
    /// WGSL type used for it.
    pub encoding: Encoding,
    /// Byte offset from the start of the buffer.
    pub offset: u32,
    /// Enum options, so a value can be packed as an index. Empty otherwise.
    pub options: Vec<String>,
}

/// A complete, computed layout for one effect.
#[derive(Debug, Clone, Default)]
pub struct UniformLayout {
    fields: Vec<UniformField>,
    size: u32,
}

/// Round `value` up to the next multiple of `align`.
const fn align_to(value: u32, align: u32) -> u32 {
    value.div_ceil(align) * align
}

impl UniformLayout {
    /// Compute the layout for a manifest's parameter list.
    pub fn for_params(params: &[ParamSchema]) -> Self {
        let mut fields = Vec::with_capacity(params.len() + RESERVED.len());
        let mut offset = 0;

        // The header is fixed: resolution then time, in that order.
        for (key, encoding) in [("resolution", Encoding::Vec2), ("time", Encoding::F32)] {
            offset = align_to(offset, encoding.align());
            fields.push(UniformField {
                key: key.to_owned(),
                encoding,
                offset,
                options: Vec::new(),
            });
            offset += encoding.width();
        }

        for param in params {
            let encoding = Encoding::for_kind(&param.kind);
            offset = align_to(offset, encoding.align());
            fields.push(UniformField {
                key: param.key.clone(),
                encoding,
                offset,
                options: match &param.kind {
                    ParamKind::Enum { options } => options.clone(),
                    _ => Vec::new(),
                },
            });
            offset += encoding.width();
        }

        Self {
            fields,
            size: align_to(offset, 16),
        }
    }

    /// Members in declaration order.
    pub fn fields(&self) -> &[UniformField] {
        &self.fields
    }

    /// Look up one member by key.
    pub fn field(&self, key: &str) -> Option<&UniformField> {
        self.fields.iter().find(|f| f.key == key)
    }

    /// Buffer size in bytes: the last member's end, padded to 16.
    pub fn size(&self) -> u32 {
        self.size
    }

    /// Render the layout as the WGSL struct the author must write.
    ///
    /// Printed by `sheen plan` in text mode: the fastest way to fix a shader
    /// whose `Params` drifted from its manifest is to paste this over it.
    pub fn wgsl_struct(&self) -> String {
        let mut out = String::from("struct Params {\n");
        for field in &self.fields {
            let _ = writeln!(
                out,
                "    {:<12} {},",
                format!("{}:", field.key),
                field.encoding.wgsl()
            );
        }
        out.push_str("};");
        out
    }

    /// Serialise current values into a buffer of exactly [`Self::size`] bytes.
    ///
    /// Values absent from `values` are written as zero rather than left as
    /// garbage — a missing key should look like "off", not like noise.
    pub fn pack(&self, values: &ParamSet, resolution: (u32, u32), time: f32) -> Vec<u8> {
        let mut buffer = vec![0u8; self.size as usize];

        for field in &self.fields {
            match field.key.as_str() {
                "resolution" => {
                    put_f32(&mut buffer, field.offset, resolution.0 as f32);
                    put_f32(&mut buffer, field.offset + 4, resolution.1 as f32);
                    continue;
                }
                "time" => {
                    put_f32(&mut buffer, field.offset, time);
                    continue;
                }
                _ => {}
            }

            match values.get(&field.key) {
                Some(ParamValue::Float(v)) => put_f32(&mut buffer, field.offset, *v),
                Some(ParamValue::Bool(v)) => put_u32(&mut buffer, field.offset, u32::from(*v)),
                Some(ParamValue::Color(c)) => {
                    for (i, channel) in c.iter().enumerate() {
                        put_f32(&mut buffer, field.offset + 4 * i as u32, *channel);
                    }
                }
                Some(ParamValue::Enum(name)) => {
                    let index = field.options.iter().position(|o| o == name).unwrap_or(0);
                    put_u32(&mut buffer, field.offset, index as u32);
                }
                None => {}
            }
        }

        buffer
    }
}

fn put_f32(buffer: &mut [u8], offset: u32, value: f32) {
    let start = offset as usize;
    buffer[start..start + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(buffer: &mut [u8], offset: u32, value: u32) {
    let start = offset as usize;
    buffer[start..start + 4].copy_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effect::EffectRegistry;

    fn rain() -> Vec<ParamSchema> {
        EffectRegistry::builtin()
            .get("rain")
            .expect("rain is built in")
            .params
            .clone()
    }

    #[test]
    fn floats_pack_tightly_after_the_header() {
        let layout = UniformLayout::for_params(&rain());
        assert_eq!(layout.field("resolution").unwrap().offset, 0);
        assert_eq!(layout.field("time").unwrap().offset, 8);
        assert_eq!(layout.field("intensity").unwrap().offset, 12);
        assert_eq!(layout.field("speed").unwrap().offset, 16);
        assert_eq!(layout.field("refraction").unwrap().offset, 20);
        // 20 bytes used, and a uniform struct must end on a 16-byte boundary.
        assert_eq!(layout.size(), 32);
    }

    #[test]
    fn a_colour_jumps_to_the_next_sixteen_byte_boundary() {
        let params = vec![
            ParamSchema {
                key: "a".into(),
                label: None,
                kind: ParamKind::Float { min: 0.0, max: 1.0 },
                default: ParamValue::Float(0.0),
            },
            ParamSchema {
                key: "tint".into(),
                label: None,
                kind: ParamKind::Color,
                default: ParamValue::Color([1.0, 1.0, 1.0, 1.0]),
            },
            ParamSchema {
                key: "b".into(),
                label: None,
                kind: ParamKind::Float { min: 0.0, max: 1.0 },
                default: ParamValue::Float(0.0),
            },
        ];
        let layout = UniformLayout::for_params(&params);

        assert_eq!(layout.field("a").unwrap().offset, 12);
        // 16, not 16 minus one byte: a vec4 may not straddle a 16-byte lane.
        assert_eq!(layout.field("tint").unwrap().offset, 16);
        assert_eq!(layout.field("b").unwrap().offset, 32);
        assert_eq!(layout.size(), 48);
    }

    #[test]
    fn packing_writes_header_values_at_the_documented_offsets() {
        let effect = EffectRegistry::builtin();
        let rain = effect.get("rain").unwrap();
        let layout = UniformLayout::for_params(&rain.params);
        let values = rain.default_params();

        let bytes = layout.pack(&values, (1280, 720), 2.5);
        assert_eq!(bytes.len(), 32);

        let read =
            |offset: usize| f32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
        assert_eq!(read(0), 1280.0);
        assert_eq!(read(4), 720.0);
        assert_eq!(read(8), 2.5);
        assert_eq!(read(12), 0.55); // intensity default
        assert_eq!(read(16), 0.4); // speed default
        assert_eq!(read(20), 0.8); // refraction default
    }

    #[test]
    fn enum_values_pack_as_their_option_index() {
        let params = vec![ParamSchema {
            key: "mode".into(),
            label: None,
            kind: ParamKind::Enum {
                options: vec!["soft".into(), "hard".into()],
            },
            default: ParamValue::Enum("hard".into()),
        }];
        let layout = UniformLayout::for_params(&params);
        let values = ParamSet::from_schema(&params);
        let bytes = layout.pack(&values, (1, 1), 0.0);

        let offset = layout.field("mode").unwrap().offset as usize;
        let index = u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
        assert_eq!(index, 1);
    }

    #[test]
    fn the_printed_struct_matches_the_layout() {
        let printed = UniformLayout::for_params(&rain()).wgsl_struct();
        assert!(printed.starts_with("struct Params {"));
        assert!(printed.contains("resolution:  vec2<f32>,"));
        // Pasting this into a shader must produce the same offsets, so the
        // member order has to follow the manifest exactly.
        let intensity = printed.find("intensity").unwrap();
        let speed = printed.find("speed").unwrap();
        assert!(intensity < speed);
    }
}
