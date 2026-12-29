//! The reads behind the REST routes (ADR-0126 sections 8, 9 and 13): the peek, the candidates
//! and the keys of a merge and its undo, in the Directory's own read transaction. Nothing here
//! writes. The handlers in `http/` run no SQL (ADR-0004); they call these reads.
//!
//! * **Access.** An entity opens as it does on every other surface (`wrapt_authz::contact_visible`):
//!   through one plugin that states something about it, is enabled and is open to the reader, who
//!   holds the class of the statement. The openers come from the Directory's own tables, which
//!   the graph's copy follows. Anything else is "not found", so existence is not revealed.
//! * **Redaction (section 9).** An identifier's value is visible when the reader holds the data
//!   class of at least one current assertion of it; an assertion with no class counts as
//!   `crm.pii`. A name follows the same rule over the entity's own assertions (addresses,
//!   domains and relations); an entity with none shows its name, because the row's own class was
//!   already checked when the row was opened. There is no field-level provenance for
//!   `display_name` in the schema, so the entity's assertions stand for it.
//! * **What plugins add** (section 7) is gated by the data class its plugin declared, and by
//!   nothing else than the record when it declared none. It says nothing about the name: a
//!   reader of a plugin's identifiers does not learn a name by it, and its class hides none.
//! * **A merged-away record** is shown as it was: its rows closed by the merge (their `valid_to`
//!   is the merge's `at`), and its name from the merge record's snapshot, because the merge
//!   cleared the person's name.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, PgConnection, Row};
use uuid::Uuid;
use wrapt_authz::{
    DataClassSet, Principal, ProjectFacts, Resource, Visibility as AuthzVisibility, Visible,
    contact_administrable, contact_visible, effective_classes,
};
use wrapt_core::Ctx;
use wrapt_core::principal::{DataClass, Opener};
use wrapt_core::time::Timestamp;
use wrapt_db::{Db, Tx};
use wrapt_directory_api::{EntityKind, PluginLabel, PluginLabels, SectionProvider};

use crate::SCHEMA;
use crate::extensions::{ExtensionCatalog, PluginExtensions, entity_of, is_added};
use crate::http::dto::{
    DirectoryAccount, DirectoryAttribute, DirectoryCandidate, DirectoryHidden, DirectoryIdentifier,
    DirectoryKnownTo, DirectoryMerge, DirectoryMergedInto, DirectoryPeek, DirectoryPluginName,
    DirectoryRelated, DirectoryRelation, DirectorySection, DirectorySectionField, DirectorySource,
};
use crate::openers::{self, Openers};

/// The plugins that move facets on a merge (ADR-0126 section 8).
const MOVERS: [&str; 5] = ["crm", "meetings", "tasks", "revenue", "campaigns"];
/// The most people an organization lists.
const PEOPLE_LIMIT: usize = 50;
/// The most candidates an answer lists.
const CANDIDATE_LIMIT: usize = 20;
/// The most merges the peek lists.
const MERGE_LIMIT: i64 = 50;
/// How many rows are read before the reader's access narrows them (people, candidates).
const SCAN_LIMIT: i64 = 500;

/// Whether the caller is an administrator and not an agent: the rule of the merges
/// ([`DirectoryMerger`](crate::DirectoryMerger)).
pub(crate) fn is_admin(cx: &Ctx) -> bool {
    crate::merge::DirectoryMerger::admin_only(cx).is_ok()
}

/// Why a read has no answer.
#[derive(Debug)]
pub(crate) enum Failed {
    /// Unknown, erased or not readable by the caller.
    NotFound,
    /// Readable, but only for administrators.
    Forbidden,
    /// The database failed.
    Internal(String),
}

impl From<sqlx::Error> for Failed {
    fn from(error: sqlx::Error) -> Self {
        Self::Internal(error.to_string())
    }
}

/// The peek's reads.
#[derive(Clone)]
pub(crate) struct Reader {
    pub(crate) db: Db,
    pub(crate) plugins: Arc<dyn PluginLabels>,
    pub(crate) extensions: Arc<dyn ExtensionCatalog>,
    pub(crate) sections: Vec<Arc<dyn SectionProvider>>,
}

/// A person's or an organization's row, as the peek reads it.
pub(crate) struct Entity {
    pub(crate) id: Uuid,
    pub(crate) kind: EntityKind,
    number: i64,
    pub(crate) project: Uuid,
    visibility: String,
    acl: Vec<Uuid>,
    data_class: Option<String>,
    pub(crate) status: String,
    name: Option<String>,
    sources: Vec<String>,
    openers: Vec<Opener>,
}

impl Entity {
    fn reference(&self) -> String {
        reference(self.kind, self.number)
    }

    /// The status the API reports.
    fn api_status(&self) -> &str {
        match self.status.as_str() {
            "merged" => "merged",
            "trashed" => "trashed",
            _ => "active",
        }
    }
}

fn reference(kind: EntityKind, number: i64) -> String {
    match kind {
        EntityKind::Person => format!("P-{number}"),
        EntityKind::Organization => format!("C-{number}"),
    }
}

const fn table(kind: EntityKind) -> &'static str {
    match kind {
        EntityKind::Person => "person",
        EntityKind::Organization => "organization",
    }
}

const fn name_column(kind: EntityKind) -> &'static str {
    match kind {
        EntityKind::Person => "display_name",
        EntityKind::Organization => "name",
    }
}

/// `P-n` or `C-n` with a plain positive number.
pub(crate) fn parse_ref(text: &str) -> Option<(EntityKind, i64)> {
    let (kind, digits) = match text.split_at_checked(2)? {
        ("P-", digits) => (EntityKind::Person, digits),
        ("C-", digits) => (EntityKind::Organization, digits),
        _ => return None,
    };
    if digits.is_empty() || digits.len() > 18 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let number: i64 = digits.parse().ok()?;
    (number > 0).then_some((kind, number))
}

/// The entity of `row`; its openers are in `openers`.
fn entity(row: &PgRow, kind: EntityKind, openers: &mut Openers) -> Result<Entity, sqlx::Error> {
    let id = row.try_get("id")?;
    Ok(Entity {
        id,
        kind,
        number: row.try_get("number")?,
        project: row.try_get("project_id")?,
        visibility: row.try_get("visibility")?,
        acl: row.try_get("acl_principals")?,
        data_class: row.try_get("data_class")?,
        status: row.try_get("status")?,
        name: row.try_get("name")?,
        sources: row.try_get("sources")?,
        openers: openers.remove(&id).unwrap_or_default(),
    })
}

const ENTITY_COLUMNS: &str = "id, number, project_id, visibility, acl_principals, data_class, \
                              status, sources";

pub(crate) async fn row_by_number(
    c: &mut PgConnection,
    kind: EntityKind,
    number: i64,
) -> Result<Option<Entity>, sqlx::Error> {
    let row = sqlx::query(AssertSqlSafe(format!(
        "SELECT {ENTITY_COLUMNS}, {} AS name FROM directory.{} WHERE number = $1",
        name_column(kind),
        table(kind)
    )))
    .bind(number)
    .fetch_optional(&mut *c)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let mut openers = openers::to_judge(c, &[row.try_get("id")?]).await?;
    entity(&row, kind, &mut openers).map(Some)
}

/// The people and organizations among `ids`, in number order per kind.
pub(crate) async fn entities_by_ids(
    c: &mut PgConnection,
    ids: &[Uuid],
) -> Result<Vec<Entity>, sqlx::Error> {
    let mut out = Vec::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let mut openers = openers::to_judge(c, ids).await?;
    for kind in [EntityKind::Person, EntityKind::Organization] {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {ENTITY_COLUMNS}, {} AS name FROM directory.{} WHERE id = ANY($1) \
             ORDER BY number",
            name_column(kind),
            table(kind)
        )))
        .bind(ids)
        .fetch_all(&mut *c)
        .await?;
        for row in &rows {
            out.push(entity(row, kind, &mut openers)?);
        }
    }
    Ok(out)
}

/// The id of the person or organization numbered `number`, unless it was erased.
async fn id_of(
    c: &mut PgConnection,
    kind: EntityKind,
    number: i64,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT id FROM directory.{} WHERE number = $1 AND status <> 'erased'",
        table(kind)
    )))
    .bind(number)
    .fetch_optional(c)
    .await
}

impl Entity {
    /// The answer of `rule` for this contact; `false` for a row with a value this build does not
    /// know.
    fn asked(
        &self,
        rule: impl FnOnce(&Resource<'_>, Option<&[Opener]>, &ProjectFacts) -> bool,
    ) -> bool {
        let Some(visibility) = AuthzVisibility::parse(&self.visibility) else {
            return false;
        };
        let data_class = match self.data_class.as_deref().map(str::parse::<DataClass>) {
            None => None,
            Some(Ok(class)) => Some(class),
            Some(Err(_)) => return false,
        };
        let resource = Resource {
            id: self.id,
            module: wrapt_directory_api::MODULE,
            visibility,
            acl_principals: &self.acl,
            data_class,
        };
        rule(
            &resource,
            Some(&self.openers),
            &ProjectFacts::in_project(self.project),
        )
    }
}

/// Whether `p` may read `e`.
pub(crate) fn may_read(p: &Principal, e: &Entity) -> bool {
    e.asked(|r, openers, facts| contact_visible(p, r, openers, facts, Visible::Content))
}

/// Whether `p` may merge `e` and undo a merge of it: one opener shows it to them, on whose module
/// they are an administrator.
pub(crate) fn may_merge(p: &Principal, e: &Entity) -> bool {
    e.asked(|r, openers, facts| contact_administrable(p, r, openers, facts))
}

/// The rows of a table alias that held at `$2` (`NULL`: now).
fn held(alias: &str) -> String {
    format!(
        "({alias}.valid_from <= COALESCE($2::timestamptz, 'infinity'::timestamptz) \
         AND ({alias}.valid_to IS NULL OR ($2::timestamptz IS NOT NULL AND {alias}.valid_to >= $2::timestamptz)))"
    )
}

/// The data class ids of the current assertions of each entity: identifiers and relations (both
/// ends), without what plugins added. An assertion with no class is `None`.
type Classes = HashMap<Uuid, Vec<Option<String>>>;

async fn classes_of(
    c: &mut PgConnection,
    ids: &[Uuid],
    as_of: Option<Timestamp>,
) -> Result<Classes, sqlx::Error> {
    let mut out = Classes::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let (i, a, r) = (held("i"), held("a"), held("r"));
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT t.id, t.class FROM ( \
           SELECT i.entity_id AS id, a.data_class AS class FROM directory.identifier i \
             JOIN directory.identifier_assertion a ON a.identifier_id = i.id \
             WHERE i.entity_id = ANY($1) AND i.kind NOT LIKE '%.%' AND {i} AND {a} \
           UNION ALL \
           SELECT r.from_id, a.data_class FROM directory.relation r \
             JOIN directory.relation_assertion a ON a.relation_id = r.id \
             WHERE r.from_id = ANY($1) AND {r} AND {a} \
           UNION ALL \
           SELECT r.to_id, a.data_class FROM directory.relation r \
             JOIN directory.relation_assertion a ON a.relation_id = r.id \
             WHERE r.to_id = ANY($1) AND {r} AND {a} \
         ) t"
    )))
    .bind(ids)
    .bind(as_of)
    .fetch_all(c)
    .await?;
    for row in &rows {
        out.entry(row.try_get("id")?)
            .or_default()
            .push(row.try_get("class")?);
    }
    Ok(out)
}

fn holds(classes: DataClassSet, class: Option<&str>) -> bool {
    class
        .unwrap_or(DataClass::CrmPii.as_str())
        .parse::<DataClass>()
        .is_ok_and(|c| classes.contains(c))
}

/// `None` when the reader sees the value; otherwise what would open it. No assertion at all
/// means nothing gates the value beyond the row.
fn hidden(classes: DataClassSet, asserted: &[Option<String>]) -> Option<DirectoryHidden> {
    if asserted.is_empty() || asserted.iter().any(|c| holds(classes, c.as_deref())) {
        return None;
    }
    let needs: BTreeSet<String> = asserted
        .iter()
        .map(|c| {
            c.clone()
                .unwrap_or_else(|| DataClass::CrmPii.as_str().to_owned())
        })
        .collect();
    Some(DirectoryHidden {
        needs: needs.into_iter().collect(),
    })
}

/// As [`hidden`], for a value a plugin added: with no declared class, whoever opens the record
/// sees it.
fn hidden_added(classes: DataClassSet, asserted: &[Option<String>]) -> Option<DirectoryHidden> {
    if asserted.iter().any(Option::is_none) {
        return None;
    }
    hidden(classes, asserted)
}

/// A relation is listed only when the reader holds the class of at least one of its current
/// assertions; a relation hidden from the reader is left out, not shown as a placeholder.
fn relation_visible(classes: DataClassSet, asserted: &[Assertion]) -> bool {
    let asserted: Vec<Option<String>> = asserted.iter().map(|a| a.class.clone()).collect();
    hidden(classes, &asserted).is_none()
}

/// The relations among `ids` the reader may see (see [`relation_visible`]).
async fn visible_relations(
    c: &mut PgConnection,
    classes: DataClassSet,
    ids: &[Uuid],
) -> Result<HashSet<Uuid>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT relation_id, data_class FROM directory.relation_assertion \
         WHERE relation_id = ANY($1) AND valid_to IS NULL",
    )
    .bind(ids)
    .fetch_all(c)
    .await?;
    visible_of(classes, ids, &rows, "relation_id")
}

/// The identifiers among `ids` whose value the reader may see.
async fn visible_identifiers(
    c: &mut PgConnection,
    classes: DataClassSet,
    ids: &[Uuid],
) -> Result<HashSet<Uuid>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT identifier_id, data_class FROM directory.identifier_assertion \
         WHERE identifier_id = ANY($1) AND valid_to IS NULL",
    )
    .bind(ids)
    .fetch_all(c)
    .await?;
    visible_of(classes, ids, &rows, "identifier_id")
}

fn visible_of(
    classes: DataClassSet,
    ids: &[Uuid],
    rows: &[sqlx::postgres::PgRow],
    column: &str,
) -> Result<HashSet<Uuid>, sqlx::Error> {
    let mut asserted: HashMap<Uuid, Vec<Option<String>>> = HashMap::new();
    for row in rows {
        asserted
            .entry(row.try_get(column)?)
            .or_default()
            .push(row.try_get("data_class")?);
    }
    Ok(ids
        .iter()
        .filter(|id| hidden(classes, asserted.get(id).map_or(&[][..], Vec::as_slice)).is_none())
        .copied()
        .collect())
}

/// The name a reader sees of an entity: the name, or nothing and what would open it.
fn name_rule(
    classes: DataClassSet,
    name: Option<&str>,
    asserted: &[Option<String>],
) -> (Option<String>, Option<DirectoryHidden>) {
    match hidden(classes, asserted) {
        None => (name.map(str::to_owned), None),
        Some(h) => (None, Some(h)),
    }
}

/// The plugins' labels, by id.
struct Labels(HashMap<String, PluginLabel>);

impl Labels {
    fn name(&self, id: &str) -> String {
        self.0
            .get(id)
            .map_or_else(|| id.to_owned(), |l| l.name.clone())
    }

    /// A plugin that is not installed is gone.
    fn state(&self, id: &str) -> String {
        self.0
            .get(id)
            .map_or_else(|| "purged".to_owned(), |l| l.state.clone())
    }

    fn source(&self, a: &Assertion) -> DirectorySource {
        DirectorySource {
            plugin: a.plugin.clone(),
            name: self.name(&a.plugin),
            state: self.state(&a.plugin),
            method: a.method.clone(),
            since: a.since,
        }
    }

    fn sources(&self, asserted: &[Assertion]) -> Vec<DirectorySource> {
        asserted.iter().map(|a| self.source(a)).collect()
    }
}

pub(crate) struct Assertion {
    pub(crate) plugin: String,
    method: String,
    class: Option<String>,
    since: Timestamp,
}

fn assertion(row: &PgRow) -> Result<Option<Assertion>, sqlx::Error> {
    let plugin: Option<String> = row.try_get("source_plugin")?;
    let Some(plugin) = plugin else {
        return Ok(None);
    };
    Ok(Some(Assertion {
        plugin,
        method: row.try_get("method")?,
        class: row.try_get("data_class")?,
        since: row.try_get("asserted_since")?,
    }))
}

struct Ident {
    kind: String,
    value: String,
    primary: bool,
    asserted: Vec<Assertion>,
}

struct Rel {
    id: Uuid,
    kind: String,
    from: Uuid,
    to: Uuid,
    asserted: Vec<Assertion>,
}

/// An entity's identifiers and relations as they held at `as_of`, with their assertions.
struct Facts {
    identifiers: Vec<Ident>,
    relations: Vec<Rel>,
}

/// A field a plugin added to `entity`.
pub(crate) struct Attr {
    entity: Uuid,
    key: String,
    value: serde_json::Value,
    pub(crate) source: Assertion,
}

/// The fields of `ids` as they held at `as_of`, in key order.
pub(crate) async fn attributes_of(
    c: &mut PgConnection,
    ids: &[Uuid],
    as_of: Option<Timestamp>,
) -> Result<Vec<Attr>, sqlx::Error> {
    sqlx::query(AssertSqlSafe(format!(
        "SELECT x.entity_id, x.key, x.value, x.source_plugin, x.method, x.data_class, \
                x.valid_from FROM directory.attribute x \
         WHERE x.entity_id = ANY($1) AND {} ORDER BY x.entity_id, x.key",
        held("x")
    )))
    .bind(ids)
    .bind(as_of)
    .fetch_all(c)
    .await?
    .iter()
    .map(|row| {
        Ok(Attr {
            entity: row.try_get("entity_id")?,
            key: row.try_get("key")?,
            value: row.try_get("value")?,
            source: Assertion {
                plugin: row.try_get("source_plugin")?,
                method: row.try_get("method")?,
                class: row.try_get("data_class")?,
                since: row.try_get("valid_from")?,
            },
        })
    })
    .collect()
}

async fn facts(
    c: &mut PgConnection,
    id: Uuid,
    as_of: Option<Timestamp>,
) -> Result<Facts, sqlx::Error> {
    let (i, a) = (held("i"), held("a"));
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT i.id, i.kind, i.value_norm, i.is_primary, a.source_plugin, a.method, \
                a.data_class, a.valid_from AS asserted_since \
         FROM directory.identifier i \
         LEFT JOIN directory.identifier_assertion a ON a.identifier_id = i.id AND {a} \
         WHERE i.entity_id = $1 AND {i} \
         ORDER BY i.is_primary DESC, i.kind, i.valid_from, i.id, a.valid_from, a.source_plugin"
    )))
    .bind(id)
    .bind(as_of)
    .fetch_all(&mut *c)
    .await?;
    let mut identifiers: Vec<(Uuid, Ident)> = Vec::new();
    for row in &rows {
        let key: Uuid = row.try_get("id")?;
        if identifiers.last().is_none_or(|(k, _)| *k != key) {
            identifiers.push((
                key,
                Ident {
                    kind: row.try_get("kind")?,
                    value: row.try_get("value_norm")?,
                    primary: row.try_get("is_primary")?,
                    asserted: Vec::new(),
                },
            ));
        }
        if let (Some(asserted), Some((_, ident))) = (assertion(row)?, identifiers.last_mut()) {
            ident.asserted.push(asserted);
        }
    }

    let (r, a) = (held("r"), held("a"));
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT r.id, r.kind, r.from_id, r.to_id, a.source_plugin, a.method, a.data_class, \
                a.valid_from AS asserted_since \
         FROM directory.relation r \
         LEFT JOIN directory.relation_assertion a ON a.relation_id = r.id AND {a} \
         WHERE (r.from_id = $1 OR r.to_id = $1) AND {r} \
         ORDER BY r.valid_from, r.id, a.valid_from, a.source_plugin"
    )))
    .bind(id)
    .bind(as_of)
    .fetch_all(&mut *c)
    .await?;
    let mut relations: Vec<Rel> = Vec::new();
    for row in &rows {
        let key: Uuid = row.try_get("id")?;
        if relations.last().is_none_or(|rel| rel.id != key) {
            relations.push(Rel {
                id: key,
                kind: row.try_get("kind")?,
                from: row.try_get("from_id")?,
                to: row.try_get("to_id")?,
                asserted: Vec::new(),
            });
        }
        if let (Some(asserted), Some(rel)) = (assertion(row)?, relations.last_mut()) {
            rel.asserted.push(asserted);
        }
    }

    Ok(Facts {
        identifiers: identifiers.into_iter().map(|(_, i)| i).collect(),
        relations,
    })
}

/// A merge record about an entity.
struct MergeRow {
    id: Uuid,
    from_id: Uuid,
    into_id: Uuid,
    at: Timestamp,
    actor: Uuid,
    undo_until: Option<Timestamp>,
    undoable: bool,
    from_name: Option<String>,
}

const MERGE_COLUMNS: &str = "id, from_id, into_id, at, actor, undo_until, \
    COALESCE(undone_at IS NULL AND moved ->> 'format' = '2' AND undo_until IS NOT NULL \
     AND now() < undo_until, false) AS undoable, \
    COALESCE(snapshot -> 'from' -> 'entity' ->> 'display_name', \
             snapshot -> 'from' -> 'entity' ->> 'name') AS from_name";

fn merge_row(row: &PgRow) -> Result<MergeRow, sqlx::Error> {
    Ok(MergeRow {
        id: row.try_get("id")?,
        from_id: row.try_get("from_id")?,
        into_id: row.try_get("into_id")?,
        at: row.try_get("at")?,
        actor: row.try_get("actor")?,
        undo_until: row.try_get("undo_until")?,
        undoable: row.try_get("undoable")?,
        from_name: row.try_get("from_name")?,
    })
}

/// The SQL that folds a name for comparison: case, outer and repeated spaces.
const NORMALIZED: &str = "lower(regexp_replace(btrim({}), '\\s+', ' ', 'g'))";

fn normalized(column: &str) -> String {
    NORMALIZED.replace("{}", column)
}

/// A plugin's field as the reader sees it.
fn attribute_view(
    classes: DataClassSet,
    labels: &Labels,
    installed: &[PluginExtensions],
    a: &Attr,
) -> DirectoryAttribute {
    let declared = installed.iter().find_map(|e| e.attribute(&a.key));
    let gate = hidden_added(classes, std::slice::from_ref(&a.source.class));
    DirectoryAttribute {
        key: a.key.clone(),
        label: declared.map_or_else(|| a.key.clone(), |d| d.label.clone()),
        field_type: declared.map(|d| d.field_type.as_str().to_owned()),
        value: gate.is_none().then(|| a.value.clone()),
        hidden: gate,
        source: labels.source(&a.source),
    }
}

impl Reader {
    async fn begin(&self, cx: &Ctx) -> Result<Tx, Failed> {
        Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| Failed::Internal(e.to_string()))
    }

    async fn labels(&self, plugins: BTreeSet<String>) -> Labels {
        let ids: Vec<String> = plugins.into_iter().collect();
        Labels(
            self.plugins
                .labels(&ids)
                .await
                .into_iter()
                .map(|l| (l.id.clone(), l))
                .collect(),
        )
    }

    /// What the installed plugins add. Without an answer the values are shown under their keys.
    async fn installed(&self, cx: &Ctx) -> Vec<PluginExtensions> {
        self.extensions.installed(cx).await.unwrap_or_else(|error| {
            tracing::warn!(%error, "directory: what plugins add is unavailable for the peek");
            Vec::new()
        })
    }

    /// `rows` as the caller sees them.
    pub(crate) async fn attribute_views(&self, cx: &Ctx, rows: &[Attr]) -> Vec<DirectoryAttribute> {
        if rows.is_empty() {
            return Vec::new();
        }
        let labels = self
            .labels(rows.iter().map(|a| a.source.plugin.clone()).collect())
            .await;
        let installed = self.installed(cx).await;
        let classes = effective_classes(cx.principal());
        rows.iter()
            .map(|a| attribute_view(classes, &labels, &installed, a))
            .collect()
    }

    /// The ids of the records of `kind` numbered `from` and `into`, each unless it was erased: the
    /// keys of a merge over REST. Who may merge them is the merger's decision.
    pub(crate) async fn merge_ids(
        &self,
        cx: &Ctx,
        kind: EntityKind,
        from: i64,
        into: i64,
    ) -> Result<(Option<Uuid>, Option<Uuid>), Failed> {
        let mut tx = self.begin(cx).await?;
        let found = async {
            Ok::<_, sqlx::Error>((
                id_of(&mut tx, kind, from).await?,
                id_of(&mut tx, kind, into).await?,
            ))
        }
        .await;
        let _ = tx.rollback().await;
        Ok(found?)
    }

    /// When the undo of the merge `merge_id` closes (`None` for a record without a window).
    pub(crate) async fn undo_until(
        &self,
        cx: &Ctx,
        merge_id: Uuid,
    ) -> Result<Option<Timestamp>, Failed> {
        let mut tx = self.begin(cx).await?;
        let undo_until =
            sqlx::query_scalar("SELECT undo_until FROM directory.merge_record WHERE id = $1")
                .bind(merge_id)
                .fetch_one(&mut *tx)
                .await;
        let _ = tx.rollback().await;
        Ok(undo_until?)
    }

    /// The id of the record of `kind` numbered `number` (unless it was erased) and the two ends,
    /// `(from, into)`, of the merge `merge_id`: the keys of an undo over REST.
    pub(crate) async fn unmerge_ends(
        &self,
        cx: &Ctx,
        kind: EntityKind,
        number: i64,
        merge_id: Uuid,
    ) -> Result<(Option<Uuid>, Option<(Uuid, Uuid)>), Failed> {
        let mut tx = self.begin(cx).await?;
        let found = async {
            let id = id_of(&mut tx, kind, number).await?;
            let record: Option<(Uuid, Uuid)> =
                sqlx::query_as("SELECT from_id, into_id FROM directory.merge_record WHERE id = $1")
                    .bind(merge_id)
                    .fetch_optional(&mut *tx)
                    .await?;
            Ok::<_, sqlx::Error>((id, record))
        }
        .await;
        let _ = tx.rollback().await;
        Ok(found?)
    }

    /// The peek of `reference` for the caller.
    pub(crate) async fn peek(&self, cx: &Ctx, reference: &str) -> Result<DirectoryPeek, Failed> {
        let (kind, number) = parse_ref(reference).ok_or(Failed::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let out = self.build(&mut tx, cx, kind, number).await;
        let _ = tx.rollback().await;
        // The plugins read their own tables, so the Directory's transaction is over by now.
        let mut peek = out?;
        if peek.status == "active" {
            peek.sections = self.sections_of(cx, kind, peek.id).await;
        }
        Ok(peek)
    }

    /// What the enabled plugins show on the record: one batch per section, and a plugin that is
    /// off is not asked. A section with nothing the caller may see is left out; a plugin that
    /// fails keeps its place and says so.
    async fn sections_of(&self, cx: &Ctx, kind: EntityKind, id: Uuid) -> Vec<DirectorySection> {
        let mut out = Vec::new();
        if self.sections.is_empty() {
            return out;
        }
        let installed = self.installed(cx).await;
        let labels = self
            .labels(installed.iter().map(|e| e.plugin.clone()).collect())
            .await;
        for plugin in installed.iter().filter(|e| e.enabled) {
            let Some(provider) = self.sections.iter().find(|s| s.plugin() == plugin.plugin) else {
                continue;
            };
            for section in &plugin.provides.sections {
                if !section.entities.contains(&entity_of(kind)) {
                    continue;
                }
                let read = provider.facets_for_many(cx, &section.id, &[id]).await;
                let fields = match read {
                    Ok(mut found) => Some(found.remove(&id).unwrap_or_default()),
                    Err(error) => {
                        tracing::warn!(section = %section.id, %error, "directory: a section failed");
                        None
                    }
                };
                if fields.as_ref().is_some_and(Vec::is_empty) {
                    continue;
                }
                out.push(DirectorySection {
                    id: section.id.clone(),
                    plugin: plugin.plugin.clone(),
                    name: labels.name(&plugin.plugin),
                    title: section.title.clone(),
                    available: fields.is_some(),
                    fields: fields
                        .unwrap_or_default()
                        .into_iter()
                        .map(|f| DirectorySectionField {
                            id: f.id,
                            label: f.label,
                            value: f.value.into(),
                        })
                        .collect(),
                });
            }
        }
        out
    }

    /// The candidates of `reference`: administrators only.
    pub(crate) async fn candidates(
        &self,
        cx: &Ctx,
        reference: &str,
    ) -> Result<Vec<DirectoryCandidate>, Failed> {
        let (kind, number) = parse_ref(reference).ok_or(Failed::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let out = async {
            let p = cx.principal();
            let found = row_by_number(&mut tx, kind, number).await?;
            let Some(e) = found.filter(|e| e.status != "erased" && may_read(p, e)) else {
                return Err(Failed::NotFound);
            };
            if !is_admin(cx) {
                return Err(Failed::Forbidden);
            }
            Ok(self.find_candidates(&mut tx, cx, &e).await?)
        }
        .await;
        let _ = tx.rollback().await;
        out
    }

    async fn build(
        &self,
        c: &mut PgConnection,
        cx: &Ctx,
        kind: EntityKind,
        number: i64,
    ) -> Result<DirectoryPeek, Failed> {
        let p = cx.principal();
        let classes = effective_classes(p);
        let admin = is_admin(cx);
        let found = row_by_number(c, kind, number).await?;
        let Some(e) = found.filter(|e| e.status != "erased" && may_read(p, e)) else {
            return Err(Failed::NotFound);
        };

        // Where a merged-away record went: its newest merge that stands.
        let merged = if e.status == "merged" {
            let row = sqlx::query(AssertSqlSafe(format!(
                "SELECT {MERGE_COLUMNS} FROM directory.merge_record \
                 WHERE from_id = $1 AND undone_at IS NULL ORDER BY at DESC, id DESC LIMIT 1"
            )))
            .bind(e.id)
            .fetch_optional(&mut *c)
            .await?;
            row.as_ref().map(merge_row).transpose()?
        } else {
            None
        };
        let as_of = merged.as_ref().map(|m| m.at);
        let facts = facts(c, e.id, as_of).await?;

        // The merges into this record, newest first.
        let into_rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {MERGE_COLUMNS} FROM directory.merge_record \
             WHERE into_id = $1 AND undone_at IS NULL ORDER BY at DESC, id DESC LIMIT $2"
        )))
        .bind(e.id)
        .bind(MERGE_LIMIT)
        .fetch_all(&mut *c)
        .await?
        .iter()
        .map(merge_row)
        .collect::<Result<Vec<_>, _>>()?;

        // Everything the record points at or is pointed at by, read once.
        let mut related: BTreeSet<Uuid> = BTreeSet::new();
        for rel in &facts.relations {
            related.insert(if rel.from == e.id { rel.to } else { rel.from });
        }
        related.extend(into_rows.iter().map(|m| m.from_id));
        if let Some(m) = &merged {
            related.insert(m.into_id);
        }
        let related_ids: Vec<Uuid> = related.iter().copied().collect();
        let entities: HashMap<Uuid, Entity> = entities_by_ids(c, &related_ids)
            .await?
            .into_iter()
            .filter(|r| {
                // The merge of a related record is shown even though it is merged away; an
                // erased or trashed one never is.
                r.status != "erased" && r.status != "trashed" && may_read(p, r)
            })
            .map(|r| (r.id, r))
            .collect();
        let readable: Vec<Uuid> = entities.keys().copied().collect();
        let related_classes = classes_of(c, &readable, None).await?;
        let related_view = |id: Uuid, name: Option<&str>| -> Option<DirectoryRelated> {
            let r = entities.get(&id)?;
            let asserted = related_classes.get(&id).map_or(&[][..], Vec::as_slice);
            Some(DirectoryRelated {
                reference: r.reference(),
                name: name_rule(classes, name.or(r.name.as_deref()), asserted).0,
            })
        };

        // Accounts: the related ids that are not people or organizations.
        let account_ids: Vec<Uuid> = related
            .iter()
            .filter(|id| !entities.contains_key(id))
            .copied()
            .collect();
        let account_keys: HashMap<Uuid, String> = if kind == EntityKind::Organization {
            sqlx::query("SELECT id, external_key FROM directory.account WHERE id = ANY($1)")
                .bind(&account_ids)
                .fetch_all(&mut *c)
                .await?
                .iter()
                .map(|r| Ok((r.try_get("id")?, r.try_get("external_key")?)))
                .collect::<Result<_, sqlx::Error>>()?
        } else {
            HashMap::new()
        };

        // The fields plugins added to the record and to its accounts, in one read.
        let mut with_fields: Vec<Uuid> = account_keys.keys().copied().collect();
        with_fields.push(e.id);
        let fields = attributes_of(c, &with_fields, as_of).await?;

        // The record's own name, as it was for a merged-away record.
        let own_classes: Vec<Option<String>> = facts
            .identifiers
            .iter()
            .filter(|i| !is_added(&i.kind))
            .flat_map(|i| i.asserted.iter().map(|a| a.class.clone()))
            .chain(
                facts
                    .relations
                    .iter()
                    .flat_map(|r| r.asserted.iter().map(|a| a.class.clone())),
            )
            .collect();
        let own_name = e
            .name
            .clone()
            .or_else(|| merged.as_ref().and_then(|m| m.from_name.clone()));
        let (name, name_hidden) = name_rule(classes, own_name.as_deref(), &own_classes);

        // The plugins that hold it.
        let mut plugin_ids: BTreeSet<String> = e.sources.iter().cloned().collect();
        let mut note = |asserted: &[Assertion]| {
            plugin_ids.extend(asserted.iter().map(|a| a.plugin.clone()));
        };
        for ident in &facts.identifiers {
            note(&ident.asserted);
        }
        for rel in &facts.relations {
            note(&rel.asserted);
        }
        for a in fields.iter().filter(|a| a.entity == e.id) {
            plugin_ids.insert(a.source.plugin.clone());
        }
        let known: Vec<String> = plugin_ids.iter().cloned().collect();
        plugin_ids.extend(fields.iter().map(|a| a.source.plugin.clone()));
        plugin_ids.extend(MOVERS.iter().map(|m| (*m).to_owned()));
        let labels = self.labels(plugin_ids).await;
        let installed = self.installed(cx).await;
        let fields_of = |id: Uuid| -> Vec<DirectoryAttribute> {
            fields
                .iter()
                .filter(|a| a.entity == id)
                .map(|a| attribute_view(classes, &labels, &installed, a))
                .collect()
        };

        let known_to = known
            .iter()
            .map(|id| DirectoryKnownTo {
                plugin: id.clone(),
                name: labels.name(id),
                state: labels.state(id),
            })
            .collect();
        let identifiers = facts
            .identifiers
            .iter()
            .map(|i| {
                let classes_of_value: Vec<Option<String>> =
                    i.asserted.iter().map(|a| a.class.clone()).collect();
                let added = is_added(&i.kind);
                let gate = if added {
                    hidden_added(classes, &classes_of_value)
                } else {
                    hidden(classes, &classes_of_value)
                };
                let label = added.then(|| {
                    installed
                        .iter()
                        .find_map(|p| p.kind(&i.kind))
                        .map_or_else(|| i.kind.clone(), |k| k.label.clone())
                });
                DirectoryIdentifier {
                    kind: i.kind.clone(),
                    label,
                    value: gate.is_none().then(|| i.value.clone()),
                    primary: i.primary,
                    hidden: gate,
                    sources: labels.sources(&i.asserted),
                }
            })
            .collect();

        // Relations from the record to people and organizations the reader may read.
        let relations = facts
            .relations
            .iter()
            .filter(|r| r.from == e.id)
            .filter(|r| relation_visible(classes, &r.asserted))
            .filter_map(|r| {
                Some(DirectoryRelation {
                    kind: r.kind.clone(),
                    target: related_view(r.to, None)?,
                    sources: labels.sources(&r.asserted),
                })
            })
            .collect();

        // An organization's people (those who work there and the reader may read) and accounts.
        let (mut people, mut accounts) = (Vec::new(), Vec::new());
        if kind == EntityKind::Organization {
            let mut listed: Vec<&Entity> = facts
                .relations
                .iter()
                .filter(|r| r.to == e.id && r.kind == "works_at")
                .filter(|r| relation_visible(classes, &r.asserted))
                .filter_map(|r| entities.get(&r.from))
                .filter(|r| r.kind == EntityKind::Person && r.status == "active")
                .collect();
            listed.sort_by_key(|r| r.number);
            listed.dedup_by_key(|r| r.id);
            people = listed
                .into_iter()
                .take(PEOPLE_LIMIT)
                .filter_map(|r| related_view(r.id, None))
                .collect();
            for rel in &facts.relations {
                let account = if rel.from == e.id { rel.to } else { rel.from };
                let Some(key) = account_keys.get(&account) else {
                    continue;
                };
                let asserted: Vec<Option<String>> =
                    rel.asserted.iter().map(|a| a.class.clone()).collect();
                let gate = hidden(classes, &asserted);
                accounts.push(DirectoryAccount {
                    value: gate.is_none().then(|| key.clone()),
                    hidden: gate,
                    sources: labels.sources(&rel.asserted),
                    attributes: fields_of(account),
                });
            }
        }

        // Merges into this record; the loser's name follows the rule over its own rows as they
        // were at the merge.
        let purged: Vec<DirectoryPluginName> = MOVERS
            .iter()
            .filter(|m| labels.0.get(**m).is_some_and(|l| l.state == "purged"))
            .map(|m| DirectoryPluginName {
                plugin: (*m).to_owned(),
                name: labels.name(m),
            })
            .collect();
        let mut merges = Vec::new();
        for m in &into_rows {
            let Some(loser) = entities.get(&m.from_id) else {
                continue;
            };
            let then = classes_of(c, &[m.from_id], Some(m.at)).await?;
            let asserted = then.get(&m.from_id).map_or(&[][..], Vec::as_slice);
            let from_name = name_rule(
                classes,
                m.from_name.as_deref().or(loser.name.as_deref()),
                asserted,
            )
            .0;
            merges.push(DirectoryMerge {
                merge_id: m.id,
                from: DirectoryRelated {
                    reference: loser.reference(),
                    name: from_name,
                },
                at: m.at,
                by: m.actor,
                undo_until: if admin && m.undoable {
                    m.undo_until
                } else {
                    None
                },
                nothing_to_restore: purged.clone(),
            });
        }
        let merged_into = merged.as_ref().and_then(|m| {
            let survivor = related_view(m.into_id, None)?;
            Some(DirectoryMergedInto {
                merge_id: m.id,
                reference: survivor.reference,
                name: survivor.name,
                at: m.at,
                by: m.actor,
                undo_until: if admin && m.undoable {
                    m.undo_until
                } else {
                    None
                },
            })
        });

        let active = e.status == "active" || e.status == "hidden";
        let candidates = if admin {
            Some(if active {
                self.find_candidates(c, cx, &e).await?
            } else {
                Vec::new()
            })
        } else {
            None
        };
        Ok(DirectoryPeek {
            reference: e.reference(),
            id: e.id,
            kind: kind.as_str().to_owned(),
            status: e.api_status().to_owned(),
            name,
            name_hidden,
            known_to,
            identifiers,
            attributes: fields_of(e.id),
            sections: Vec::new(),
            relations,
            people,
            accounts,
            merged_into,
            merges,
            candidates,
            can_merge: admin && active && may_merge(p, &e),
        })
    }

    /// People with a current works-at into the same organization and the same normalised name,
    /// people sharing an email identifier's match key, organizations with the same normalised
    /// name. The record itself and merged, erased and trashed rows are left out; so are rows the
    /// caller cannot read. Evidence needs a value the caller can see: a name or an address the
    /// caller may not read is not compared.
    async fn find_candidates(
        &self,
        c: &mut PgConnection,
        cx: &Ctx,
        e: &Entity,
    ) -> Result<Vec<DirectoryCandidate>, sqlx::Error> {
        let p = cx.principal();
        let classes = effective_classes(p);
        let mut evidence: BTreeMap<Uuid, BTreeSet<&'static str>> = BTreeMap::new();
        let own = classes_of(c, &[e.id], None).await?;
        let asserted = own.get(&e.id).map_or(&[][..], Vec::as_slice);
        let own_name = name_rule(classes, e.name.as_deref(), asserted).0;
        match e.kind {
            EntityKind::Person => {
                if let Some(name) = own_name {
                    let sql = format!(
                        "SELECT DISTINCT p2.id, r1.id AS own_relation, r2.id AS their_relation \
                         FROM directory.relation r1 \
                         JOIN directory.relation r2 ON r2.to_id = r1.to_id AND r2.kind = 'works_at' \
                              AND r2.valid_to IS NULL AND r2.from_id <> r1.from_id \
                         JOIN directory.person p2 ON p2.id = r2.from_id \
                         WHERE r1.from_id = $1 AND r1.kind = 'works_at' AND r1.valid_to IS NULL \
                           AND p2.project_id = $2 AND p2.status = 'active' AND p2.deleted_at IS NULL \
                           AND {} = {} LIMIT {SCAN_LIMIT}",
                        normalized("p2.display_name"),
                        normalized("$3"),
                    );
                    let pairs = sqlx::query(AssertSqlSafe(sql))
                        .bind(e.id)
                        .bind(e.project)
                        .bind(name)
                        .fetch_all(&mut *c)
                        .await?;
                    // Both works-at relations must be ones the caller may see.
                    let mut relation_ids: Vec<Uuid> = Vec::new();
                    for row in &pairs {
                        relation_ids.push(row.try_get("own_relation")?);
                        relation_ids.push(row.try_get("their_relation")?);
                    }
                    let seen = visible_relations(c, classes, &relation_ids).await?;
                    for row in &pairs {
                        let (own, theirs): (Uuid, Uuid) =
                            (row.try_get("own_relation")?, row.try_get("their_relation")?);
                        if seen.contains(&own) && seen.contains(&theirs) {
                            evidence
                                .entry(row.try_get("id")?)
                                .or_default()
                                .insert("same_organization_and_name");
                        }
                    }
                }
                // The record's email match keys the caller may see.
                let rows = sqlx::query(
                    "SELECT i.id, i.match_key, a.data_class, a.id IS NOT NULL AS has_assertion \
                     FROM directory.identifier i \
                     LEFT JOIN directory.identifier_assertion a \
                       ON a.identifier_id = i.id AND a.valid_to IS NULL \
                     WHERE i.entity_id = $1 AND i.kind = 'email' AND i.valid_to IS NULL \
                       AND i.match_key IS NOT NULL",
                )
                .bind(e.id)
                .fetch_all(&mut *c)
                .await?;
                let mut keyed: BTreeMap<Uuid, (String, Vec<Option<String>>)> = BTreeMap::new();
                for row in &rows {
                    let entry = keyed
                        .entry(row.try_get("id")?)
                        .or_insert_with(|| (String::new(), Vec::new()));
                    entry.0 = row.try_get("match_key")?;
                    if row.try_get::<bool, _>("has_assertion")? {
                        entry.1.push(row.try_get("data_class")?);
                    }
                }
                let keys: Vec<String> = keyed
                    .into_values()
                    .filter(|(_, asserted)| hidden(classes, asserted).is_none())
                    .map(|(key, _)| key)
                    .collect();
                if !keys.is_empty() {
                    let matched = sqlx::query(AssertSqlSafe(format!(
                        "SELECT DISTINCT i.entity_id, i.id FROM directory.identifier i \
                         JOIN directory.person p ON p.id = i.entity_id \
                         WHERE i.match_key = ANY($1) AND i.kind = 'email' AND i.valid_to IS NULL \
                           AND i.project_id = $2 AND p.id <> $3 AND p.status = 'active' \
                           AND p.deleted_at IS NULL LIMIT {SCAN_LIMIT}"
                    )))
                    .bind(&keys)
                    .bind(e.project)
                    .bind(e.id)
                    .fetch_all(&mut *c)
                    .await?;
                    // The candidate's address must be one the caller may see too.
                    let identifier_ids: Vec<Uuid> = matched
                        .iter()
                        .map(|row| row.try_get("id"))
                        .collect::<Result<_, _>>()?;
                    let seen = visible_identifiers(c, classes, &identifier_ids).await?;
                    for row in &matched {
                        if seen.contains(&row.try_get::<Uuid, _>("id")?) {
                            evidence
                                .entry(row.try_get("entity_id")?)
                                .or_default()
                                .insert("same_email_match_key");
                        }
                    }
                }
            }
            EntityKind::Organization => {
                if let Some(name) = own_name {
                    let sql = format!(
                        "SELECT id FROM directory.organization \
                         WHERE project_id = $1 AND id <> $2 AND status IN ('active', 'hidden') \
                           AND deleted_at IS NULL AND {} = {} LIMIT {SCAN_LIMIT}",
                        normalized("name"),
                        normalized("$3"),
                    );
                    let ids: Vec<Uuid> = sqlx::query_scalar(AssertSqlSafe(sql))
                        .bind(e.project)
                        .bind(e.id)
                        .bind(name)
                        .fetch_all(&mut *c)
                        .await?;
                    for id in ids {
                        evidence.entry(id).or_default().insert("same_name");
                    }
                }
            }
        }
        evidence.remove(&e.id);
        // A record only a creation source made is no candidate: it is nobody's duplicate until a
        // plugin creates it, and then it becomes that record.
        let mut ids: Vec<Uuid> = evidence.keys().copied().collect();
        let made = crate::creation::source_made_of(c, &ids).await?;
        ids.retain(|id| !made.contains_key(id));
        let mut rows: Vec<Entity> = entities_by_ids(c, &ids)
            .await?
            .into_iter()
            .filter(|r| {
                r.kind == e.kind
                    && matches!(r.status.as_str(), "active" | "hidden")
                    && may_read(p, r)
            })
            .collect();
        rows.sort_by_key(|r| r.number);
        let readable: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
        let class_rows = classes_of(c, &readable, None).await?;
        let mut out = Vec::new();
        for r in &rows {
            let asserted = class_rows.get(&r.id).map_or(&[][..], Vec::as_slice);
            let name = name_rule(classes, r.name.as_deref(), asserted).0;
            // A name match counts only when the caller sees the candidate's name.
            let evidence: Vec<String> = evidence
                .get(&r.id)
                .map(|set| {
                    set.iter()
                        .filter(|s| **s == "same_email_match_key" || name.is_some())
                        .map(|s| (*s).to_owned())
                        .collect()
                })
                .unwrap_or_default();
            if evidence.is_empty() {
                continue;
            }
            out.push(DirectoryCandidate {
                reference: r.reference(),
                name,
                evidence,
            });
            if out.len() == CANDIDATE_LIMIT {
                break;
            }
        }
        Ok(out)
    }
}
