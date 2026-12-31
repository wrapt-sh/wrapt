//! What other plugins add to people, organizations and accounts (ADR-0126 section 7): the values
//! of the identifier kinds and fields their manifests declare. The statements run as the
//! Directory's role, in the scope a delegated writer opened or in the Directory's own
//! transaction (the REST door of plugins that run as their own service).
//!
//! Only a plugin writes its kinds and fields, so its values never conflict with another
//! plugin's: a value moves to the record the plugin names.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgConnection, Row};
use uuid::Uuid;
use wrapt_core::fields::{FieldDef, validate};
use wrapt_core::{Ctx, FieldError};
use wrapt_db::Tx;
use wrapt_directory_api::{
    AssertionMethod, DirectoryError, EntityKind, EntityUpdatedV1, IdentifiedEntity, PlaceIdentifier,
};
use wrapt_plugin_sdk::directory::{
    Attribute, DirectoryEntity, IdentifierKind, ProvidesDirectory, ValueFormat,
};

use crate::writes::{
    Claim, Done, Fail, Subject, Who, about, add_source, draft, identifier_asserted,
    identifier_retracted, invalid, support, withdraw,
};

/// The most a value of a field holds, serialized (the table's check).
const MAX_VALUE_BYTES: usize = 16_384;
/// The longest value of an identifier.
const MAX_IDENTIFIER: usize = 500;
/// How many merges away a record's survivor is looked for.
const CHAIN: usize = 16;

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

/// The plugin that owns an added kind or field: its namespace.
pub(crate) fn owner(key: &str) -> &str {
    key.split_once('.').map_or(key, |(plugin, _)| plugin)
}

const fn table(entity: DirectoryEntity) -> &'static str {
    entity.as_str()
}

/// The project of the account `directory.account a`: its own, or that of the organization it is
/// billed as. The CRM's product accounts have none of their own.
pub(crate) const ACCOUNT_PROJECT: &str = "COALESCE(a.project_id, (SELECT r.project_id \
     FROM directory.relation r WHERE r.to_id = a.id AND r.kind = 'billed_as' \
     AND r.valid_to IS NULL ORDER BY r.valid_from DESC, r.id LIMIT 1))";

/// A live record: the survivor of the one asked for.
struct Live {
    id: Uuid,
    project: Option<Uuid>,
}

/// Follows merges from `id` to the record that stands for it now and holds that row until the
/// transaction ends, so no merge or erasure passes it by. `None` when there is no such record;
/// the flag is false when it was erased or trashed.
async fn standing(
    c: &mut PgConnection,
    entity: DirectoryEntity,
    id: Uuid,
) -> Result<Option<(Live, bool)>, sqlx::Error> {
    let columns = match entity {
        DirectoryEntity::Account => {
            format!(
                "{ACCOUNT_PROJECT} AS project_id, 'active' AS status, NULL::uuid AS merged_into"
            )
        }
        _ => "a.project_id, a.status, a.merged_into".to_owned(),
    };
    let sql = format!(
        "SELECT {columns} FROM directory.{} a WHERE a.id = $1 FOR SHARE OF a",
        table(entity)
    );
    let mut id = id;
    for _ in 0..CHAIN {
        let Some(row) = sqlx::query(AssertSqlSafe(sql.clone()))
            .bind(id)
            .fetch_optional(&mut *c)
            .await?
        else {
            return Ok(None);
        };
        if let Some(next) = row.try_get::<Option<Uuid>, _>("merged_into")? {
            id = next;
            continue;
        }
        let status: String = row.try_get("status")?;
        return Ok(Some((
            Live {
                id,
                project: row.try_get("project_id")?,
            },
            matches!(status.as_str(), "active" | "hidden"),
        )));
    }
    Ok(None)
}

/// The declaration of `kind`; a kind another plugin declares, or nobody, is refused.
fn declared<'a>(provides: &'a ProvidesDirectory, kind: &str) -> Done<&'a IdentifierKind> {
    match provides.identifier_kinds.iter().find(|k| k.kind == kind) {
        Some(k) => Ok(k),
        None => invalid(&format!(
            "the plugin did not declare the identifier {kind:?}"
        )),
    }
}

/// See [`DirectoryWrites::place_identifiers`](wrapt_directory_api::DirectoryWrites::place_identifiers).
pub(crate) async fn place(
    c: &mut PgConnection,
    who: &Who<'_>,
    provides: &ProvidesDirectory,
    items: &[PlaceIdentifier],
) -> Done<u64> {
    let known = known(c, who, items).await?;
    let mut changes = Vec::new();
    for item in items {
        let kind = declared(provides, &item.kind)?;
        if known
            .get(&(item.kind.clone(), item.value.clone()))
            .is_some_and(|k| k.settles(item, kind))
        {
            continue;
        }
        let formed = ValueFormat::parse(&kind.format).is_some_and(|f| f.matches(&item.value));
        if !formed || item.value.chars().count() > MAX_IDENTIFIER {
            return invalid(&format!(
                "a value of {:?} is 1 to {MAX_IDENTIFIER} characters of the form {}",
                kind.kind, kind.format
            ));
        }
        changes.push((kind, item));
    }
    // Every value is checked by now: a refused one writes nothing of its batch.
    let mut moved = 0;
    for (kind, item) in changes {
        moved += u64::from(place_one(c, who, kind, item).await?);
    }
    Ok(moved)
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
        let refusal = check_values(provides, entity, values).err().map(refusal);
        json!({"classes": classes, "refusal": refusal})
    };
    json!({
        "person": said(DirectoryEntity::Person),
        "organization": said(DirectoryEntity::Organization),
        "account": said(DirectoryEntity::Account),
    })
}

/// The refusal of values that do not fit: where and why, never a value.
fn refusal(errors: Vec<FieldError>) -> String {
    let list: Vec<String> = errors
        .iter()
        .map(|e| format!("{}: {}", e.pointer, e.code))
        .collect();
    list.join(", ")
}

/// How a value stands now.
#[derive(sqlx::FromRow)]
struct Known {
    kind: String,
    value_norm: String,
    entity_id: Uuid,
    method: String,
    confidence: Option<f32>,
    data_class: Option<String>,
}

impl Known {
    /// Whether placing `item` would change nothing.
    fn settles(&self, item: &PlaceIdentifier, kind: &IdentifierKind) -> bool {
        item.to == Some(self.entity_id)
            && item.from.is_none_or(|from| from == self.entity_id)
            && self.method == item.method.as_str()
            && self.confidence == item.confidence
            && self.data_class == kind.data_class
    }
}

/// The current values among `items` with what the plugin says about them, by kind and value: a
/// back-fill that finds everything in place costs one statement.
async fn known(
    c: &mut PgConnection,
    who: &Who<'_>,
    items: &[PlaceIdentifier],
) -> Done<HashMap<(String, String), Known>> {
    let (kinds, values): (Vec<&str>, Vec<&str>) = items
        .iter()
        .map(|i| (i.kind.as_str(), i.value.as_str()))
        .unzip();
    let rows: Vec<Known> = sqlx::query_as(
        "SELECT i.kind, i.value_norm, i.entity_id, a.method, a.confidence, a.data_class \
         FROM directory.identifier i JOIN directory.identifier_assertion a \
           ON a.identifier_id = i.id AND a.source_plugin = $3 AND a.valid_to IS NULL \
         WHERE i.valid_to IS NULL \
           AND (i.kind, i.value_norm) IN (SELECT * FROM unnest($1::text[], $2::text[]))",
    )
    .bind(&kinds)
    .bind(&values)
    .bind(who.source)
    .fetch_all(c)
    .await?;
    Ok(rows
        .into_iter()
        .map(|k| ((k.kind.clone(), k.value_norm.clone()), k))
        .collect())
}

async fn place_one(
    c: &mut PgConnection,
    who: &Who<'_>,
    kind: &IdentifierKind,
    item: &PlaceIdentifier,
) -> Done<bool> {
    let to = match item.to {
        Some(id) => standing(c, kind.entity, id)
            .await?
            .and_then(|(live, open)| open.then_some(live)),
        None => None,
    };
    let mut changed = false;
    if let Some(from) = item.from
        && let Some((from, _)) = standing(c, kind.entity, from).await?
        && to.as_ref().is_none_or(|t| t.id != from.id)
    {
        let row: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM directory.identifier WHERE entity_id = $1 AND kind = $2 \
             AND value_norm = $3 AND valid_to IS NULL FOR UPDATE",
        )
        .bind(from.id)
        .bind(&kind.kind)
        .bind(&item.value)
        .fetch_optional(&mut *c)
        .await?;
        if let Some(row) = row {
            close(c, who, row, from.id, &kind.kind).await?;
            changed = true;
        }
    }
    // An account that belongs to nobody has no project, and an identifier needs one.
    let Some(Live {
        id: to,
        project: Some(project),
    }) = to
    else {
        return Ok(changed);
    };
    let claim = Claim {
        project,
        method: item.method.as_str(),
        confidence: item.confidence,
        evidence: &json!({}),
        data_class: &kind.data_class,
        valid_from: None,
    };
    // Another transaction may add the same value at the same moment: the insert then waits for it
    // and adds nothing, and the next round finds its row.
    for _ in 0..3 {
        let holder: Option<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT id, entity_id FROM directory.identifier WHERE project_id = $1 AND kind = $2 \
             AND value_norm = $3 AND valid_to IS NULL FOR UPDATE",
        )
        .bind(project)
        .bind(&kind.kind)
        .bind(&item.value)
        .fetch_optional(&mut *c)
        .await?;
        match holder {
            Some((row, entity)) if entity == to => {
                restate(c, who, row, to, &kind.kind, &claim).await?;
                return Ok(changed);
            }
            Some((row, entity)) => close(c, who, row, entity, &kind.kind).await?,
            None => {}
        }
        let id = Uuid::now_v7();
        let added = sqlx::query(
            "INSERT INTO directory.identifier (id, project_id, kind, value_norm, entity_id, \
             is_primary) VALUES ($1, $2, $3, $4, $5, false) \
             ON CONFLICT (project_id, kind, value_norm) WHERE valid_to IS NULL DO NOTHING",
        )
        .bind(id)
        .bind(project)
        .bind(&kind.kind)
        .bind(&item.value)
        .bind(to)
        .execute(&mut *c)
        .await?
        .rows_affected()
            == 1;
        if added {
            support(c, who, Subject::Identifier, id, &claim).await?;
            identifier_asserted(c, who, to, &kind.kind, claim.method, id, "added").await?;
            add_source(c, who, to).await?;
            return Ok(true);
        }
    }
    Err(Fail::Dir(DirectoryError::Transient("40001".to_owned())))
}

/// What the plugin says about its identifier `row` now, where it differs from what it said. The
/// old assertion ends and a new one starts, so the undo of a merge sees a later change; saying
/// the same again writes nothing.
async fn restate(
    c: &mut PgConnection,
    who: &Who<'_>,
    row: Uuid,
    entity: Uuid,
    kind: &str,
    claim: &Claim<'_>,
) -> Done<()> {
    let same: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM directory.identifier_assertion \
         WHERE identifier_id = $1 AND source_plugin = $2 AND valid_to IS NULL AND \
           (method, confidence, data_class) IS NOT DISTINCT FROM ($3, $4::real, $5::text))",
    )
    .bind(row)
    .bind(who.source)
    .bind(claim.method)
    .bind(claim.confidence)
    .bind(claim.data_class)
    .fetch_one(&mut *c)
    .await?;
    if same {
        return Ok(());
    }
    withdraw(c, who, Subject::Identifier, row).await?;
    support(c, who, Subject::Identifier, row, claim).await?;
    identifier_asserted(c, who, entity, kind, claim.method, row, "supported").await
}

/// Ends the plugin's identifier `row` on `entity`; it stays as history.
async fn close(
    c: &mut PgConnection,
    who: &Who<'_>,
    row: Uuid,
    entity: Uuid,
    kind: &str,
) -> Done<()> {
    withdraw(c, who, Subject::Identifier, row).await?;
    sqlx::query("UPDATE directory.identifier SET valid_to = now() WHERE id = $1")
        .bind(row)
        .execute(&mut *c)
        .await?;
    identifier_retracted(c, who, entity, kind, row, true).await?;
    drop_source(c, who, entity, who.source).await
}

/// Takes `source` off the record's sources once it asserts nothing about it any more. The
/// record stays, also with no source left: nothing is deleted for the end of an assertion.
pub(crate) async fn drop_source(
    c: &mut PgConnection,
    who: &Who<'_>,
    entity: Uuid,
    source: &str,
) -> Done<()> {
    who.touch(entity);
    for table in ["person", "organization", "account"] {
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE directory.{table} SET sources = array_remove(sources, $2) \
             WHERE id = $1 AND $2 = ANY(sources) \
               AND NOT EXISTS (SELECT 1 FROM directory.identifier i \
                 JOIN directory.identifier_assertion a ON a.identifier_id = i.id \
                 WHERE i.entity_id = $1 AND i.valid_to IS NULL AND a.source_plugin = $2 \
                   AND a.valid_to IS NULL) \
               AND NOT EXISTS (SELECT 1 FROM directory.relation r \
                 JOIN directory.relation_assertion a ON a.relation_id = r.id \
                 WHERE (r.from_id = $1 OR r.to_id = $1) AND r.valid_to IS NULL \
                   AND a.source_plugin = $2 AND a.valid_to IS NULL) \
               AND NOT EXISTS (SELECT 1 FROM directory.attribute x \
                 WHERE x.entity_id = $1 AND x.source_plugin = $2 AND x.valid_to IS NULL)"
        )))
        .bind(entity)
        .bind(source)
        .execute(&mut *c)
        .await?;
    }
    Ok(())
}

/// See [`DirectoryWrites::forget_identifiers`](wrapt_directory_api::DirectoryWrites::forget_identifiers).
pub(crate) async fn forget(
    c: &mut PgConnection,
    who: &Who<'_>,
    provides: &ProvidesDirectory,
    kind: &str,
    values: &[String],
) -> Done<()> {
    declared(provides, kind)?;
    let gone: Vec<(Uuid, Uuid, bool)> = sqlx::query_as(
        "DELETE FROM directory.identifier WHERE kind = $1 AND value_norm = ANY($2) \
         RETURNING id, entity_id, valid_to IS NULL",
    )
    .bind(kind)
    .bind(values)
    .fetch_all(&mut *c)
    .await?;
    for (id, entity, current) in gone {
        if current {
            identifier_retracted(c, who, entity, kind, id, true).await?;
            drop_source(c, who, entity, who.source).await?;
        }
    }
    Ok(())
}

/// See [`DirectoryWrites::identified_after`](wrapt_directory_api::DirectoryWrites::identified_after).
pub(crate) async fn identified_after(
    c: &mut PgConnection,
    provides: &ProvidesDirectory,
    kind: &str,
    after: Option<Uuid>,
    limit: i64,
) -> Done<Vec<IdentifiedEntity>> {
    let entity = declared(provides, kind)?.entity;
    let (key, project, live) = match entity {
        DirectoryEntity::Account => ("a.external_key", ACCOUNT_PROJECT, "true"),
        _ => (
            "NULL::text",
            "a.project_id",
            "a.status IN ('active', 'hidden')",
        ),
    };
    let current = |kind: &str| {
        format!(
            "ARRAY(SELECT i.value_norm FROM directory.identifier i WHERE i.entity_id = a.id \
             AND i.kind = {kind} AND i.valid_to IS NULL ORDER BY i.value_norm)"
        )
    };
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT a.id, {project} AS project_id, {key} AS external_key, {} AS emails, {} AS held \
         FROM directory.{} a WHERE {live} AND ($2::uuid IS NULL OR a.id > $2) \
         ORDER BY a.id LIMIT $3",
        current("'email'"),
        current("$1"),
        table(entity)
    )))
    .bind(kind)
    .bind(after)
    .bind(limit)
    .fetch_all(c)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(IdentifiedEntity {
                id: r.try_get("id")?,
                project: r.try_get("project_id")?,
                emails: r.try_get("emails")?,
                external_key: r.try_get("external_key")?,
                values: r.try_get("held")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Fail::from)
}

/// See [`DirectoryWrites::identifier_values_after`](wrapt_directory_api::DirectoryWrites::identifier_values_after).
pub(crate) async fn values_after(
    c: &mut PgConnection,
    provides: &ProvidesDirectory,
    kind: &str,
    after: Option<&str>,
    limit: i64,
) -> Done<Vec<String>> {
    declared(provides, kind)?;
    Ok(sqlx::query_scalar(
        "SELECT DISTINCT value_norm FROM directory.identifier \
         WHERE kind = $1 AND ($2::text IS NULL OR value_norm > $2) ORDER BY value_norm LIMIT $3",
    )
    .bind(kind)
    .bind(after)
    .bind(limit)
    .fetch_all(c)
    .await?)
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

/// The type of the record `id`, whose survivor is locked for the rest of the transaction.
async fn typed(c: &mut PgConnection, id: Uuid) -> Done<(DirectoryEntity, Live)> {
    for entity in [
        DirectoryEntity::Person,
        DirectoryEntity::Organization,
        DirectoryEntity::Account,
    ] {
        if let Some((live, open)) = standing(c, entity, id).await? {
            if open {
                return Ok((entity, live));
            }
            break;
        }
    }
    Err(Fail::Dir(DirectoryError::NotFound))
}

/// See [`DirectoryWrites::write_attributes`](wrapt_directory_api::DirectoryWrites::write_attributes).
pub(crate) async fn write_attributes(
    c: &mut PgConnection,
    who: &Who<'_>,
    provides: &ProvidesDirectory,
    entity: Uuid,
    values: &BTreeMap<String, Value>,
) -> Done<bool> {
    let (kind, live) = typed(c, entity).await?;
    if let Err(errors) = check_values(provides, kind, values) {
        return invalid(&refusal(errors));
    }
    let Some(project) = live.project else {
        return Err(Fail::Dir(DirectoryError::NotFound));
    };
    let mut changed = false;
    for (key, value) in values {
        let rows = if value.is_null() {
            sqlx::query(
                "DELETE FROM directory.attribute \
                 WHERE entity_id = $1 AND key = $2 AND source_plugin = $3",
            )
            .bind(live.id)
            .bind(key)
            .bind(who.source)
            .execute(&mut *c)
            .await?
            .rows_affected()
        } else {
            let class = provides
                .attributes
                .iter()
                .find(|a| a.key == *key)
                .and_then(|a| a.data_class.as_deref());
            sqlx::query(
                "INSERT INTO directory.attribute AS t (entity_id, key, project_id, value, \
                 source_plugin, method, asserted_by, data_class) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
                 ON CONFLICT (entity_id, key) DO UPDATE SET project_id = EXCLUDED.project_id, \
                   value = EXCLUDED.value, method = EXCLUDED.method, \
                   asserted_by = EXCLUDED.asserted_by, data_class = EXCLUDED.data_class, \
                   valid_from = now(), valid_to = NULL \
                 WHERE t.source_plugin = EXCLUDED.source_plugin AND (t.valid_to IS NOT NULL \
                    OR (t.value, t.data_class) IS DISTINCT FROM (EXCLUDED.value, EXCLUDED.data_class))",
            )
            .bind(live.id)
            .bind(key)
            .bind(project)
            .bind(value)
            .bind(who.source)
            .bind(AssertionMethod::Plugin.as_str())
            .bind(who.actor)
            .bind(class)
            .execute(&mut *c)
            .await?
            .rows_affected()
        };
        changed |= rows > 0;
    }
    if !changed {
        return Ok(false);
    }
    if values.values().any(|v| !v.is_null()) {
        add_source(c, who, live.id).await?;
    }
    drop_source(c, who, live.id, who.source).await?;
    if who.emit
        && let Some(about) = about(c, live.id).await?
    {
        who.push(draft(
            match kind {
                DirectoryEntity::Person => "directory.person.updated",
                DirectoryEntity::Organization => "directory.organization.updated",
                DirectoryEntity::Account => "directory.account.updated",
            },
            &about,
            &EntityUpdatedV1 {
                id: live.id,
                reference: about.reference.clone(),
                source_plugin: who.source.to_owned(),
            },
        ));
    }
    Ok(true)
}
