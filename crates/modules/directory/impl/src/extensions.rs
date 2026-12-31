//! What other plugins add to people, organizations and accounts (ADR-0126 section 7): the values
//! of the identifier kinds and fields their manifests declare.
//!
//! The manifests are read and checked here. What they say goes to the functions of
//! `directory_api_v1` that write the values.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use wrapt_core::fields::{FieldDef, validate};
use wrapt_core::{Ctx, FieldError};
use wrapt_db::Tx;
use wrapt_directory_api::{DirectoryError, EntityKind, PlaceIdentifier};
use wrapt_plugin_sdk::directory::{
    Attribute, DirectoryEntity, IdentifierKind, ProvidesDirectory, ValueFormat,
};

use crate::writes::{Done, invalid};

/// The most a value of a field holds, serialized (the table's check).
const MAX_VALUE_BYTES: usize = 16_384;
/// The longest value of an identifier.
const MAX_IDENTIFIER: usize = 500;

/// A plugin that adds something to the Directory, as its installed manifest declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginExtensions {
    /// The plugin id.
    pub plugin: String,
    /// Whether the plugin is enabled.
    pub enabled: bool,
    /// What it adds.
    pub provides: ProvidesDirectory,
}

/// The plugins that add something to the Directory. The composition root reads them from the
/// first-party manifests and from the manifests an administrator approved.
#[async_trait::async_trait]
pub trait ExtensionCatalog: Send + Sync {
    /// Every installed plugin that adds something, in id order.
    ///
    /// # Errors
    /// [`DirectoryError::Unavailable`] when the plugins cannot be read.
    async fn installed(&self, cx: &Ctx) -> Result<Vec<PluginExtensions>, DirectoryError>;

    /// Holds the state and the manifest of every plugin as they are until `tx` ends: an upgrade, a
    /// removal and a purge wait for it, and it waits for one that is under way. What
    /// [`installed`](Self::installed) answers after it stays true for the transaction.
    ///
    /// Call it before `tx` locks a row: a purge holds the plugins while it asks for rows here.
    ///
    /// # Errors
    /// [`DirectoryError::Unavailable`] when the wait takes too long or the database fails.
    async fn hold(&self, tx: &mut Tx) -> Result<(), DirectoryError>;

    /// As [`hold`](Self::hold), and answers `false` at once while a plugin is being changed. For a
    /// caller whose other transaction a purge may be waiting for.
    ///
    /// # Errors
    /// [`DirectoryError::Unavailable`] when the database fails.
    async fn try_hold(&self, tx: &mut Tx) -> Result<bool, DirectoryError>;
}

/// The declaration's name of a merge entity.
pub(crate) const fn entity_of(kind: EntityKind) -> DirectoryEntity {
    match kind {
        EntityKind::Person => DirectoryEntity::Person,
        EntityKind::Organization => DirectoryEntity::Organization,
    }
}

/// Whether `kind` was added by a plugin (`<plugin>.<name>`), and is not one of the Directory's
/// own.
pub(crate) fn is_added(kind: &str) -> bool {
    kind.contains('.')
}

impl PluginExtensions {
    /// The declaration of the identifier kind `kind`, if it is this plugin's.
    pub(crate) fn kind(&self, kind: &str) -> Option<&IdentifierKind> {
        self.provides
            .identifier_kinds
            .iter()
            .find(|k| k.kind == kind)
    }

    /// The declaration of the field `key`, if it is this plugin's.
    pub(crate) fn attribute(&self, key: &str) -> Option<&Attribute> {
        self.provides.attributes.iter().find(|a| a.key == key)
    }
}

const fn table(entity: DirectoryEntity) -> &'static str {
    entity.as_str()
}

/// The project of the account `directory.account a`: its own, or that of the organization it is
/// billed as. The CRM's product accounts have none of their own.
pub(crate) const ACCOUNT_PROJECT: &str = "COALESCE(a.project_id, (SELECT r.project_id \
     FROM directory.relation r WHERE r.to_id = a.id AND r.kind = 'billed_as' \
     AND r.valid_to IS NULL ORDER BY r.valid_from DESC, r.id LIMIT 1))";

/// The declaration of `kind`; a kind another plugin declares, or nobody, is refused.
fn declared<'a>(provides: &'a ProvidesDirectory, kind: &str) -> Done<&'a IdentifierKind> {
    match provides.identifier_kinds.iter().find(|k| k.kind == kind) {
        Some(k) => Ok(k),
        None => invalid(&format!(
            "the plugin did not declare the identifier {kind:?}"
        )),
    }
}

/// The arguments of `directory_api_v1.place_identifiers`: the values with whether each has the form
/// its kind asks for, and what the manifest says about the kinds.
pub(crate) fn placements(
    provides: &ProvidesDirectory,
    items: &[PlaceIdentifier],
) -> (Value, Value) {
    let kinds: serde_json::Map<String, Value> = provides
        .identifier_kinds
        .iter()
        .map(|k| {
            let refusal = format!(
                "a value of {:?} is 1 to {MAX_IDENTIFIER} characters of the form {}",
                k.kind, k.format
            );
            let said = json!({"entity": k.entity, "data_class": k.data_class, "refusal": refusal});
            (k.kind.clone(), said)
        })
        .collect();
    let items = items
        .iter()
        .map(|item| {
            let format = declared(provides, &item.kind)
                .ok()
                .and_then(|k| ValueFormat::parse(&k.format));
            let mut out = json!(item);
            out["fits"] = json!(format.is_some_and(|f| f.matches(&item.value)));
            out
        })
        .collect();
    (Value::Array(items), Value::Object(kinds))
}

/// The entity that has identifiers of the plugin's own `kind`.
pub(crate) fn entity_with(provides: &ProvidesDirectory, kind: &str) -> Done<&'static str> {
    declared(provides, kind).map(|k| table(k.entity))
}

/// The last argument of `directory_api_v1.write_attributes`: for each type of record the classes
/// of the fields the manifest declares, and why the values do not fit it.
pub(crate) fn fields_by_record(
    provides: &ProvidesDirectory,
    values: &BTreeMap<String, Value>,
) -> Value {
    let said = |entity: DirectoryEntity| {
        let classes: serde_json::Map<String, Value> = provides
            .attributes
            .iter()
            .filter(|a| values.contains_key(&a.key))
            .map(|a| (a.key.clone(), json!(a.data_class)))
            .collect();
        let refusal = check_values(provides, entity, values)
            .err()
            .map(|e| refusal(&e));
        json!({"classes": classes, "refusal": refusal})
    };
    json!({
        "person": said(DirectoryEntity::Person),
        "organization": said(DirectoryEntity::Organization),
        "account": said(DirectoryEntity::Account),
    })
}

/// The refusal of values that do not fit: where and why, never a value.
fn refusal(errors: &[FieldError]) -> String {
    let list: Vec<String> = errors
        .iter()
        .map(|e| format!("{}: {}", e.pointer, e.code))
        .collect();
    list.join(", ")
}

/// The field's definition for the platform's validator; `None` when its options do not fit it.
pub(crate) fn field_def(a: &Attribute) -> Option<FieldDef> {
    let options = serde_json::to_value(&a.options).ok()?;
    FieldDef::parse(&a.key, &a.label, a.field_type.as_str(), options, false).ok()
}

/// Checks `values` (a `null` removes a field) against what the plugin declared for `entity`.
/// Errors point at `/attributes/<key>` and never hold a value.
pub(crate) fn check_values(
    provides: &ProvidesDirectory,
    entity: DirectoryEntity,
    values: &BTreeMap<String, Value>,
) -> Result<(), Vec<FieldError>> {
    let defs: Vec<FieldDef> = provides
        .attributes
        .iter()
        .filter(|a| a.entity == entity)
        .filter_map(field_def)
        .collect();
    let mut errors: Vec<FieldError> = values
        .iter()
        .filter(|(key, _)| !defs.iter().any(|d| d.key == **key))
        .map(|(key, _)| {
            error(
                key,
                "not_declared",
                "The plugin does not add this field to this type of record.",
            )
        })
        .collect();
    for (key, value) in values {
        if value.to_string().len() > MAX_VALUE_BYTES {
            errors.push(error(key, "too_large", "A value is at most 16 KiB."));
        } else if let Some(def) = defs.iter().find(|d| d.key == *key) {
            let one = [(key.clone(), value.clone())].into_iter().collect();
            if let Err(found) = validate(std::slice::from_ref(def), &one) {
                errors.extend(found.into_iter().map(|e| error(key, &e.code, &e.message)));
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn error(key: &str, code: &str, message: &str) -> FieldError {
    let key = key.replace('~', "~0").replace('/', "~1");
    FieldError::new(format!("/attributes/{key}"), code, message)
}
