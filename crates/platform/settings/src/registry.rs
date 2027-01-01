//! Aggregated registration checks for settings (KR11 D4).

use std::collections::BTreeMap;

use crate::{SettingSpec, validate_key_name};

/// Validated setting specs, ordered by their full key name.
#[derive(Default)]
pub struct SettingsRegistry {
    specs: BTreeMap<String, SettingSpec>,
}

impl SettingsRegistry {
    /// Builds a registry from `(origin, spec)` registrations.
    ///
    /// An origin is a module id, or `platform` for the platform's `system.*` keys.
    ///
    /// # Errors
    /// Every duplicate, invalid name, owner mismatch, reserved owner or invalid
    /// default in one list. Each problem names the key and its registrant; duplicate
    /// errors name both registrants.
    pub fn build(registrations: Vec<(String, SettingSpec)>) -> Result<Self, Vec<String>> {
        let mut specs = BTreeMap::new();
        let mut origins = BTreeMap::new();
        let mut problems = Vec::new();
        for (origin, spec) in registrations {
            let key = spec.key();
            if let Some(first) = origins.get(key) {
                problems.push(format!(
                    "duplicate key `{key}` registered by `{first}` and `{origin}`"
                ));
            } else {
                origins.insert(key.to_owned(), origin.clone());
            }
            if let Err(error) = validate_key_name(key) {
                problems.push(format!(
                    "key `{key}` registered by `{origin}` is invalid: {error}"
                ));
            }
            let owner = spec.owner();
            if origin == "platform" {
                if owner != "system" {
                    problems.push(format!("key `{key}` registered by `platform` has owner `{owner}`; platform may register only `system` keys"));
                }
            } else if owner == "system" {
                problems.push(format!(
                    "key `{key}` registered by `{origin}` uses the reserved owner `system`"
                ));
            } else if owner != origin {
                problems.push(format!(
                    "key `{key}` registered by `{origin}` has mismatched owner `{owner}`"
                ));
            }
            if spec.guarded() && !crate::GUARDED_WRITE_KEYS.contains(&key) {
                problems.push(format!(
                    "key `{key}` registered by `{origin}` is guarded but has no guarded writer"
                ));
            }
            if let Err(errors) = spec.check_default() {
                problems.push(format!(
                    "key `{key}` registered by `{origin}` has an invalid default: {errors:?}"
                ));
            }
            specs.insert(key.to_owned(), spec);
        }
        if problems.is_empty() {
            Ok(Self { specs })
        } else {
            Err(problems)
        }
    }

    /// Looks up a registered key.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&SettingSpec> {
        self.specs.get(key)
    }

    /// Iterates over specs sorted by key.
    pub fn iter(&self) -> impl Iterator<Item = &SettingSpec> {
        self.specs.values()
    }

    /// The number of registered keys.
    #[must_use]
    pub fn len(&self) -> usize {
        self.specs.len()
    }

    /// Whether no keys are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.specs.is_empty()
    }
}
