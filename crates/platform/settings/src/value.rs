//! Value kinds and typed normalization and validation.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use wrapt_core::FieldError;

/// Whether a registered key holds an ordinary value or a feature gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SettingKind {
    /// A typed runtime value.
    Value,
    /// A feature gate evaluated for a principal.
    Gate,
}

/// A runtime value with built-in normalization and validation.
///
/// Decoders normalize first, run [`check`](Self::check), then run the spec's validator.
/// Optional values forward checks and normalization to `Some` and have kind `value`.
pub trait SettingValue:
    Serialize + DeserializeOwned + JsonSchema + Clone + PartialEq + Send + Sync + 'static
{
    /// The kind advertised by the spec.
    const KIND: SettingKind = SettingKind::Value;

    /// Checks the normalized value's built-in constraints.
    ///
    /// # Errors
    /// Field errors below `/value`; the decoder also prefixes relative pointers.
    fn check(&self) -> Result<(), Vec<FieldError>> {
        Ok(())
    }

    /// Canonicalizes the value before validation and storage.
    fn normalize(&mut self) {}
}

impl SettingValue for bool {}
impl SettingValue for i64 {}
impl SettingValue for u32 {}
impl SettingValue for String {}

impl<T: SettingValue> SettingValue for Option<T> {
    fn check(&self) -> Result<(), Vec<FieldError>> {
        self.as_ref().map_or(Ok(()), SettingValue::check)
    }

    fn normalize(&mut self) {
        if let Some(value) = self {
            value.normalize();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Gate;

    #[test]
    fn primitive_values_have_value_kind_and_no_builtin_restrictions() {
        fn unchanged<T: SettingValue + std::fmt::Debug>(mut value: T) {
            let original = value.clone();
            assert_eq!(T::KIND, SettingKind::Value);
            assert_eq!(value.check(), Ok(()));
            value.normalize();
            assert_eq!(value, original);
        }
        unchanged(true);
        unchanged(i64::MIN);
        unchanged(u32::MAX);
        unchanged(String::from("A fictional setting"));
        unchanged(None::<bool>);
        unchanged(Some(42u32));
    }

    #[test]
    fn option_delegates_validation_and_normalization() {
        assert_eq!(<Option<Gate>>::KIND, SettingKind::Value);
        let mut absent: Option<Gate> = None;
        assert_eq!(absent.check(), Ok(()));
        absent.normalize();
        assert_eq!(absent, None);
        let mut present = Some(Gate {
            percentage: 101,
            users: vec![uuid::Uuid::nil(); 2],
            ..Gate::off()
        });
        assert!(present.check().is_err());
        present.normalize();
        assert_eq!(present.as_ref().map(|gate| gate.users.len()), Some(1));
        assert!(present.check().is_err());
    }
}
