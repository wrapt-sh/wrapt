//! Typed setting specs with an erased decoder (KR11 D3).

use std::any::Any;
use std::borrow::Cow;
use std::sync::Arc;

use serde_json::Value;
use wrapt_core::FieldError;

use crate::{SettingKind, SettingValue};

type Validator<T> = fn(&T) -> Result<(), Vec<FieldError>>;
type Decoder = dyn Fn(&Value) -> Result<Decoded, Vec<FieldError>> + Send + Sync;

/// Builds the metadata and optional validator for a typed setting key.
pub struct SpecBuilder<T> {
    key: &'static str,
    default: fn() -> T,
    description: String,
    admin_only: bool,
    scope: SettingScope,
    guarded: bool,
    validator: Option<Validator<T>>,
}

impl<T: SettingValue> SpecBuilder<T> {
    pub(crate) fn new(key: &'static str, default: fn() -> T) -> Self {
        Self {
            key,
            default,
            description: String::new(),
            admin_only: true,
            scope: SettingScope::Workspace,
            guarded: false,
            validator: None,
        }
    }

    /// Sets the description shown to administrators.
    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// Sets whether the key is visible only to administrators (default: true).
    #[must_use]
    pub const fn admin_only(mut self, admin_only: bool) -> Self {
        self.admin_only = admin_only;
        self
    }

    /// Marks the key as project-scoped (ADR-0112): a project may later override the workspace
    /// value. Until the contract step only the workspace value is stored and read; a key is
    /// workspace-scoped by default.
    #[must_use]
    pub const fn project_scoped(mut self) -> Self {
        self.scope = SettingScope::Project;
        self
    }

    /// Marks the key as guarded: [`Settings::update`](crate::Settings::update), reset and every
    /// generic admin write refuse it with `projects.isolation_guarded`. Only the owning service
    /// writes it, through [`Settings::write_guarded`](crate::Settings::write_guarded), and only
    /// keys in [`GUARDED_WRITE_KEYS`](crate::GUARDED_WRITE_KEYS) can be guarded.
    #[must_use]
    pub const fn guarded(mut self) -> Self {
        self.guarded = true;
        self
    }

    /// Adds validation after the value's built-in normalization and checks.
    #[must_use]
    pub fn validate(mut self, validator: fn(&T) -> Result<(), Vec<FieldError>>) -> Self {
        self.validator = Some(validator);
        self
    }

    /// Erases the type and builds a spec; the registry checks its name and default.
    ///
    /// A serialization failure is retained for the registry's aggregated error report.
    #[must_use]
    pub fn build(self) -> SettingSpec {
        let (default_json, default_error) = match serde_json::to_value((self.default)()) {
            Ok(json) => (json, None),
            Err(error) => (Value::Null, Some(invalid(&error))),
        };
        let validator = self.validator;
        SettingSpec {
            key: Cow::Borrowed(self.key),
            description: self.description,
            kind: T::KIND,
            admin_only: self.admin_only,
            scope: self.scope,
            guarded: self.guarded,
            default_json,
            default_error,
            schema: schemars::schema_for!(T).to_value(),
            decoder: Arc::new(move |value| decode::<T>(value, validator)),
        }
    }
}

/// Where a setting's value lives (ADR-0112).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingScope {
    /// One value for the whole workspace (the default).
    Workspace,
    /// A workspace default that a project can override.
    Project,
}

/// One registered runtime setting's metadata, default, schema and typed decoder.
#[derive(Clone)]
pub struct SettingSpec {
    key: Cow<'static, str>,
    description: String,
    kind: SettingKind,
    admin_only: bool,
    scope: SettingScope,
    guarded: bool,
    default_json: Value,
    default_error: Option<FieldError>,
    schema: Value,
    decoder: Arc<Decoder>,
}

/// A setting as data: how a plugin that is a program of its own says which settings it has.
#[derive(Debug, Clone, PartialEq)]
pub struct DescribedSetting {
    /// The key.
    pub key: String,
    /// What it does, for administrators.
    pub description: String,
    /// A value or a gate.
    pub kind: SettingKind,
    /// Whether only administrators see it.
    pub admin_only: bool,
    /// The value until somebody sets one.
    pub default: Value,
    /// The JSON Schema every value must match.
    pub schema: Value,
}

impl SettingSpec {
    /// The spec of a setting that this program knows only as data. A value is checked against
    /// the schema; a gate works like any other gate. Typed reads happen in the plugin.
    ///
    /// # Errors
    /// The schema cannot be used.
    pub fn described(setting: DescribedSetting) -> Result<Self, String> {
        let schema = setting.schema;
        let decoder: Arc<Decoder> = match setting.kind {
            SettingKind::Gate => Arc::new(|value| decode::<crate::Gate>(value, None)),
            SettingKind::Value => {
                let check = jsonschema::validator_for(&schema)
                    .map_err(|e| format!("the schema of `{}` is unusable: {e}", setting.key))?;
                Arc::new(move |value| {
                    let errors: Vec<FieldError> = check
                        .iter_errors(value)
                        .map(|e| {
                            let at = format!("/value{}", e.instance_path());
                            FieldError::new(at, "invalid", e.to_string())
                        })
                        .collect();
                    if errors.is_empty() {
                        Ok(Decoded {
                            json: value.clone(),
                            typed: Arc::new(value.clone()),
                        })
                    } else {
                        Err(errors)
                    }
                })
            }
        };
        Ok(Self {
            key: Cow::Owned(setting.key),
            description: setting.description,
            kind: setting.kind,
            admin_only: setting.admin_only,
            scope: SettingScope::Workspace,
            guarded: false,
            default_json: setting.default,
            default_error: None,
            schema,
            decoder,
        })
    }

    /// The full dot-separated key name.
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The owner, taken from the key's first dot-separated segment.
    #[must_use]
    pub fn owner(&self) -> &str {
        self.key
            .split_once('.')
            .map_or(&*self.key, |(owner, _)| owner)
    }

    /// The description shown to administrators.
    #[must_use]
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Whether the key holds a value or a gate.
    #[must_use]
    pub const fn kind(&self) -> SettingKind {
        self.kind
    }

    /// Whether the key is visible only to administrators.
    #[must_use]
    pub const fn admin_only(&self) -> bool {
        self.admin_only
    }

    /// Whether a project can override the key.
    #[must_use]
    pub const fn scope(&self) -> SettingScope {
        self.scope
    }

    /// Whether generic writes are refused (only the owning service writes the key).
    #[must_use]
    pub const fn guarded(&self) -> bool {
        self.guarded
    }

    /// The serialized default, validated at registration.
    #[must_use]
    pub fn default_json(&self) -> &Value {
        &self.default_json
    }

    /// The value type's schemars JSON Schema.
    #[must_use]
    pub fn schema(&self) -> &Value {
        &self.schema
    }

    /// Deserializes into the setting type, normalizes, checks, then runs its validator.
    ///
    /// Unknown members are refused when the type uses `serde(deny_unknown_fields)`.
    ///
    /// # Errors
    /// Serde failures have code `invalid` at `/value`. Built-in and custom validation
    /// errors retain their code and message, with pointers scoped below `/value`.
    pub fn decode(&self, value: &Value) -> Result<Decoded, Vec<FieldError>> {
        (self.decoder)(value)
    }

    pub(crate) fn check_default(&self) -> Result<(), Vec<FieldError>> {
        if let Some(error) = &self.default_error {
            return Err(vec![error.clone()]);
        }
        self.decode(&self.default_json).map(|_| ())
    }
}

/// A normalized setting's canonical JSON and shared typed value.
#[derive(Clone)]
pub struct Decoded {
    json: Value,
    typed: Arc<dyn Any + Send + Sync>,
}

impl Decoded {
    /// The normalized JSON to store or expose to clients.
    #[must_use]
    pub fn json(&self) -> &Value {
        &self.json
    }

    /// Borrows the typed value when `T` is the spec's value type.
    #[must_use]
    pub fn downcast<T: SettingValue>(&self) -> Option<&T> {
        self.typed.downcast_ref()
    }
}

fn decode<T: SettingValue>(
    value: &Value,
    validator: Option<Validator<T>>,
) -> Result<Decoded, Vec<FieldError>> {
    let mut typed: T =
        serde_json::from_value(value.clone()).map_err(|error| vec![invalid(&error)])?;
    typed.normalize();
    typed.check().map_err(under_value)?;
    if let Some(validator) = validator {
        validator(&typed).map_err(under_value)?;
    }
    let json = serde_json::to_value(&typed).map_err(|error| vec![invalid(&error)])?;
    Ok(Decoded {
        json,
        typed: Arc::new(typed),
    })
}

fn invalid(error: &serde_json::Error) -> FieldError {
    FieldError::new("/value", "invalid", error.to_string())
}

fn under_value(mut errors: Vec<FieldError>) -> Vec<FieldError> {
    for error in &mut errors {
        if error.pointer != "/value" && !error.pointer.starts_with("/value/") {
            error.pointer = match error.pointer.as_str() {
                "" => "/value".into(),
                pointer if pointer.starts_with('/') => format!("/value{pointer}"),
                pointer => format!("/value/{pointer}"),
            };
        }
    }
    errors
}
