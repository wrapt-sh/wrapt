//! Typed setting handles and audit-safe key names (KR11 D3).

use serde_json::json;

use crate::{SettingValue, SpecBuilder};

/// A typed runtime setting's name and default constructor.
///
/// Modules define these as constants and register [`spec`](Self::spec) at composition.
#[derive(Debug)]
pub struct SettingKey<T> {
    name: &'static str,
    default: fn() -> T,
}

impl<T> Copy for SettingKey<T> {}

impl<T> Clone for SettingKey<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: SettingValue> SettingKey<T> {
    /// Declares a key and its default; the registry validates the name and default.
    #[must_use]
    pub const fn new(name: &'static str, default: fn() -> T) -> Self {
        Self { name, default }
    }

    /// The full dot-separated key name.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// Constructs a fresh typed default.
    #[must_use]
    pub fn default_value(&self) -> T {
        (self.default)()
    }

    /// Starts this key's registration spec, admin-only by default.
    #[must_use]
    pub fn spec(&self) -> SpecBuilder<T> {
        SpecBuilder::new(self.name, self.default)
    }
}

/// Validates both the key grammar and the audit content gate.
///
/// Names have at least two dot-separated segments, each starting with a lowercase
/// ASCII letter followed by lowercase letters, digits or underscores, and at most
/// 100 characters. The audit gate additionally refuses content such as phone-like digits.
///
/// # Errors
/// A grammar, length or audit-content explanation.
pub fn validate_key_name(name: &str) -> Result<(), String> {
    let valid_segment = |segment: &str| {
        segment
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_lowercase)
            && segment
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    };
    if name.len() > 100 || !name.contains('.') || !name.split('.').all(valid_segment) {
        return Err(
            "must match ^[a-z][a-z0-9_]*(\\.[a-z][a-z0-9_]*)+$ and be at most 100 characters"
                .into(),
        );
    }
    wrapt_events::audit::check_details(&json!({"key": name}))
        .map_err(|error| format!("key fails the audit content gate: {error}"))
}
