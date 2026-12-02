//! Parameter schema.
//!
//! An effect declares its knobs as data, and the host generates UI from it.
//! That is the whole reason a `.sheen` pack needs no UI code: describe the
//! parameter, and the slider appears.

use serde::{Deserialize, Serialize};

/// What kind of control this parameter should get.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ParamKind {
    /// Continuous value, rendered as a slider.
    Float { min: f32, max: f32 },
    /// On/off switch.
    Bool,
    /// RGBA, each channel 0..1.
    Color,
    /// Picked from a fixed set of strings.
    Enum { options: Vec<String> },
}

/// A parameter's current value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ParamValue {
    Float(f32),
    Bool(bool),
    Color([f32; 4]),
    Enum(String),
}

/// Declaration of one tunable knob.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParamSchema {
    /// Stable key used in the shader's uniform block.
    pub key: String,
    /// Human-readable label; falls back to `key`.
    #[serde(default)]
    pub label: Option<String>,
    pub kind: ParamKind,
    pub default: ParamValue,
}

impl ParamSchema {
    pub fn label(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.key)
    }

    /// Reject values outside the declared range instead of letting them
    /// reach the GPU as garbage.
    pub fn clamp(&self, value: &mut ParamValue) {
        if let (ParamKind::Float { min, max }, ParamValue::Float(v)) = (&self.kind, value) {
            *v = v.clamp(*min, *max);
        }
    }

    /// Structural checks on the declaration itself.
    ///
    /// `serde` will happily accept `{"kind":{"type":"float",...},"default":true}`;
    /// nothing downstream would then notice that the uniform gets a boolean where
    /// a float was promised. Returns a human-readable reason when the default does
    /// not match the kind, a float range is empty, or an enum default is not one
    /// of its options.
    pub fn validate(&self) -> Result<(), String> {
        match &self.kind {
            ParamKind::Float { min, max } => {
                if min > max {
                    return Err(format!("min {min} is greater than max {max}"));
                }
                match &self.default {
                    ParamValue::Float(value) if value >= min && value <= max => Ok(()),
                    ParamValue::Float(value) => {
                        Err(format!("default {value} is outside {min}..={max}"))
                    }
                    _ => Err("default must be a float for a `float` parameter".to_owned()),
                }
            }
            ParamKind::Bool => {
                if matches!(&self.default, ParamValue::Bool(_)) {
                    Ok(())
                } else {
                    Err("default must be true or false for a `bool` parameter".to_owned())
                }
            }
            ParamKind::Color => {
                if matches!(&self.default, ParamValue::Color(_)) {
                    Ok(())
                } else {
                    Err("default must be [r,g,b,a] for a `color` parameter".to_owned())
                }
            }
            ParamKind::Enum { options } => match &self.default {
                ParamValue::Enum(value) if options.iter().any(|option| option == value) => Ok(()),
                ParamValue::Enum(value) => {
                    Err(format!("default `{value}` is not one of {options:?}"))
                }
                _ => Err("default must be a string for an `enum` parameter".to_owned()),
            },
        }
    }
}

/// A complete set of values for one effect, seeded from the schema defaults.
#[derive(Debug, Clone, Default)]
pub struct ParamSet {
    values: Vec<(String, ParamValue)>,
}

impl ParamSet {
    pub fn from_schema(schema: &[ParamSchema]) -> Self {
        Self {
            values: schema
                .iter()
                .map(|p| (p.key.clone(), p.default.clone()))
                .collect(),
        }
    }

    pub fn get(&self, key: &str) -> Option<&ParamValue> {
        self.values.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// Set a value, clamping it against the schema it belongs to.
    /// Returns false if the key does not exist.
    pub fn set(&mut self, key: &str, mut value: ParamValue, schema: &[ParamSchema]) -> bool {
        let Some(slot) = self.values.iter_mut().find(|(k, _)| k == key) else {
            return false;
        };
        if let Some(def) = schema.iter().find(|p| p.key == key) {
            def.clamp(&mut value);
        }
        slot.1 = value;
        true
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn float(min: f32, max: f32, default: ParamValue) -> ParamSchema {
        ParamSchema {
            key: "x".into(),
            label: None,
            kind: ParamKind::Float { min, max },
            default,
        }
    }

    #[test]
    fn a_float_default_outside_its_range_is_rejected() {
        assert!(float(0.0, 1.0, ParamValue::Float(2.0)).validate().is_err());
    }

    #[test]
    fn an_empty_float_range_is_rejected() {
        assert!(float(2.0, 1.0, ParamValue::Float(1.5)).validate().is_err());
    }

    #[test]
    fn a_default_whose_type_does_not_match_the_kind_is_rejected() {
        assert!(float(0.0, 1.0, ParamValue::Bool(true)).validate().is_err());
        let color = ParamSchema {
            key: "c".into(),
            label: None,
            kind: ParamKind::Color,
            default: ParamValue::Float(0.5),
        };
        assert!(color.validate().is_err());
    }

    #[test]
    fn an_enum_default_must_be_one_of_the_options() {
        let schema = ParamSchema {
            key: "m".into(),
            label: None,
            kind: ParamKind::Enum {
                options: vec!["a".into(), "b".into()],
            },
            default: ParamValue::Enum("c".into()),
        };
        assert!(schema.validate().is_err());
        let ok = ParamSchema {
            default: ParamValue::Enum("a".into()),
            ..schema
        };
        assert!(ok.validate().is_ok());
    }

    #[test]
    fn every_builtin_parameter_declaration_is_valid() {
        for effect in crate::EffectRegistry::builtin().iter() {
            for param in &effect.params {
                assert!(
                    param.validate().is_ok(),
                    "{}:{} — {:?}",
                    effect.id,
                    param.key,
                    param.validate()
                );
            }
        }
    }
}
