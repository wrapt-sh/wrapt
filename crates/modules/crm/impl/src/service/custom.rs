//! Custom field definitions and the merge-and-validate step shared by companies, deals and
//! persons (`wrapt_core::fields`, CRM-FR-08).

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use sqlx::{QueryBuilder, Row};
use uuid::Uuid;
use wrapt_core::fields::{FieldDef, validate};
use wrapt_crm_api::{CrmError, CustomFieldDefinition, FieldChange, FieldEntity};
use wrapt_db::Tx;

use super::{Failure, invalid, unavailable};
use crate::repo;

/// The stored definitions of `entity`, in display order, archived ones excluded.
pub(crate) async fn definitions(
    tx: &mut Tx,
    entity: FieldEntity,
    project: Uuid,
) -> Result<Vec<CustomFieldDefinition>, Failure> {
    let mut q = QueryBuilder::new(
        "SELECT entity_type, key, label, type, options, required, position FROM crm.custom_field_def \
         WHERE entity_type = ",
    );
    q.push_bind(entity.as_str())
        .push(" AND archived_at IS NULL AND ");
    repo::push_in_project(&mut q, "project_id", project);
    q.push(" ORDER BY position, key");
    let rows = q.build().fetch_all(&mut **tx).await?;
    rows.iter()
        .map(|r| {
            Ok(CustomFieldDefinition {
                entity,
                key: r.try_get("key")?,
                label: r.try_get("label")?,
                field_type: r.try_get("type")?,
                options: r.try_get("options")?,
                required: r.try_get("required")?,
                position: r.try_get("position")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Failure::from)
}

fn parse(defs: &[CustomFieldDefinition]) -> Result<Vec<FieldDef>, CrmError> {
    defs.iter()
        .map(|d| {
            FieldDef::parse(
                &d.key,
                &d.label,
                &d.field_type,
                d.options.clone(),
                d.required,
            )
        })
        .collect::<Result<_, _>>()
        .map_err(unavailable)
}

fn pointer(key: &str) -> String {
    format!("/custom/{}", key.replace('~', "~0").replace('/', "~1"))
}

/// Applies a per-key merge patch (a null value removes the key) to `current` and validates the
/// result. Returns the new object and the `custom.<key>` changes.
pub(crate) async fn merge(
    tx: &mut Tx,
    entity: FieldEntity,
    project: Uuid,
    current: &Value,
    patch: &Map<String, Value>,
) -> Result<(Map<String, Value>, BTreeMap<String, FieldChange>), Failure> {
    let defs = definitions(tx, entity, project).await?;
    let mut merged = current
        .as_object()
        .cloned()
        .ok_or_else(|| unavailable("custom"))?;
    let mut changes = BTreeMap::new();
    for (key, value) in patch {
        // A null still has to name a defined field, or unknown keys could slip through.
        if !defs.iter().any(|d| d.key == *key) {
            return Err(CrmError::Invalid(vec![wrapt_core::FieldError::new(
                pointer(key),
                "unknown_field",
                "The field is not defined for this entity.",
            )])
            .into());
        }
        let before = merged.get(key).cloned().unwrap_or(Value::Null);
        if value.is_null() {
            merged.remove(key);
        } else {
            merged.insert(key.clone(), value.clone());
        }
        let after = merged.get(key).cloned().unwrap_or(Value::Null);
        if before != after {
            changes.insert(
                format!("custom.{key}"),
                FieldChange {
                    from: before,
                    to: after,
                },
            );
        }
    }
    check(tx, &defs, &merged).await?;
    Ok((merged, changes))
}

/// Validates a complete custom object of a new entity.
pub(crate) async fn validate_new(
    tx: &mut Tx,
    entity: FieldEntity,
    project: Uuid,
    values: &Map<String, Value>,
) -> Result<Map<String, Value>, Failure> {
    let nulls: Map<String, Value> = values.clone();
    let (merged, _) = merge(tx, entity, project, &Value::Object(Map::new()), &nulls).await?;
    Ok(merged)
}

async fn check(
    tx: &mut Tx,
    defs: &[CustomFieldDefinition],
    values: &Map<String, Value>,
) -> Result<(), Failure> {
    validate(&parse(defs)?, values).map_err(CrmError::Invalid)?;
    // jsonb's stored text includes spaces after ':' and ','; ask Postgres for the exact size.
    let bytes: i32 = sqlx::query_scalar("SELECT octet_length($1::jsonb::text)")
        .bind(Value::Object(values.clone()))
        .fetch_one(&mut **tx)
        .await?;
    if bytes > 16384 {
        return Err(invalid(
            "/custom",
            "Custom values must be at most 16 KiB as stored JSON.",
        )
        .into());
    }
    Ok(())
}
