//! Merges in the Directory (ADR-0126 section 8, DR5b design D7).
//!
//! [`run`] is the body of `DirectoryWrites::merge` and of the administrators' merges
//! ([`DirectoryMerger`]): lock both rows in id order, refuse what the CRM refuses, move
//! identifiers, relations and the fields plugins added (the loser's current rows close, copies
//! open on the survivor with each source's assertion), merge the two graph rows, turn the loser into a tombstone, write the
//! merge record and queue `directory.person.merged` or `directory.organization.merged`. It
//! writes no plugin table.

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, PgConnection, Row};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::PrincipalKind;
use wrapt_db::{Db, Tx};
use wrapt_directory_api::{
    DirectoryError, DirectoryMerges, EntityKind, EntityMergedV1, MergeChoices, MergeDone,
    MergeEntities, MergeSide, UnmergeDone,
};
use wrapt_events::Events;
use wrapt_graph::Graph;
use wrapt_projects_api::{ProjectDirectory, ProjectStatus};

use crate::SCHEMA;
use crate::functions::{call_with, context};
use crate::openers::{settle, touch_ends};
use crate::peek::{entities_by_ids, may_merge};
use crate::writes::{Done, Fail, Who, about, draft, finish, invalid};

/// The window a merge can be undone in (ADR-0126 section 8).
const UNDO_DAYS: i32 = 90;

/// What the checks read of a row.
pub(crate) struct Ends {
    pub(crate) id: Uuid,
    pub(crate) project: Uuid,
    pub(crate) status: String,
    visibility: String,
    principals: Vec<Uuid>,
    data_class: Option<String>,
}

/// One identifier that moved: the loser's closed row and the survivor's opened copy.
struct IdentifierMove {
    from: Uuid,
    to: Uuid,
    kind: String,
    was_primary: bool,
}

/// Everything the moves changed, in row ids only (no value), for the merge record.
#[derive(Default)]
struct Moves {
    /// The closed assertions (the record's `assertions`).
    assertions: Vec<Uuid>,
    identifiers: Vec<IdentifierMove>,
    /// `{table, closed, opened}`.
    assertion_map: Vec<Value>,
    /// `{from, to, reused}`.
    relation_map: Vec<Value>,
    /// `{key, opened}`: the loser's fields, and whether the survivor took the value.
    attribute_map: Vec<Value>,
}

pub(crate) const fn table(kind: EntityKind) -> &'static str {
    match kind {
        EntityKind::Person => "person",
        EntityKind::Organization => "organization",
    }
}

pub(crate) fn refused<T>(rule: &str) -> Done<T> {
    Err(Fail::Dir(DirectoryError::Refused(rule.to_owned())))
}

fn same_set(a: &[Uuid], b: &[Uuid]) -> bool {
    let (mut a, mut b) = (a.to_vec(), b.to_vec());
    a.sort_unstable();
    b.sort_unstable();
    a == b
}

pub(crate) async fn read_rows(
    c: &mut PgConnection,
    kind: EntityKind,
    ids: [Uuid; 2],
    lock: bool,
) -> Result<Vec<Ends>, sqlx::Error> {
    // An organization a plugin holds in its own trash is trashed for a merge and its undo: the
    // plugin could restore the end the merge took away.
    let status = match kind {
        EntityKind::Person => "status",
        EntityKind::Organization => {
            "CASE WHEN status IN ('active', 'hidden') AND NOT (trashed_by <@ sources) \
                  THEN 'trashed' ELSE status END AS status"
        }
    };
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT id, project_id, {status}, visibility, acl_principals, data_class \
         FROM directory.{} WHERE id = ANY($1) ORDER BY id{}",
        table(kind),
        if lock { " FOR UPDATE" } else { "" }
    )))
    .bind(ids.as_slice())
    .fetch_all(c)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(Ends {
                id: r.try_get("id")?,
                project: r.try_get("project_id")?,
                status: r.try_get("status")?,
                visibility: r.try_get("visibility")?,
                principals: r.try_get("acl_principals")?,
                data_class: r.try_get("data_class")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
}

/// The rows' state as the merge's snapshot: the entity row, its current identifiers and
/// relations. The identifiers plugins added are left out: their plugin can forget a value, and
/// no copy of it may stay behind here (the undo works from the rows, not from the snapshot).
async fn snapshot(c: &mut PgConnection, kind: EntityKind, id: Uuid) -> Done<Value> {
    let entity: Value = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT to_jsonb(e) FROM directory.{} e WHERE id = $1",
        table(kind)
    )))
    .bind(id)
    .fetch_one(&mut *c)
    .await?;
    let identifiers: Value = sqlx::query_scalar(
        "SELECT COALESCE(jsonb_agg(jsonb_build_object('id', id, 'kind', kind, \
         'value_norm', value_norm, 'match_key', match_key, 'is_primary', is_primary) ORDER BY id), \
         '[]'::jsonb) FROM directory.identifier WHERE entity_id = $1 AND valid_to IS NULL \
           AND kind NOT LIKE '%.%'",
    )
    .bind(id)
    .fetch_one(&mut *c)
    .await?;
    let relations: Value = sqlx::query_scalar(
        "SELECT COALESCE(jsonb_agg(jsonb_build_object('id', id, 'kind', kind, 'from_id', from_id, \
         'to_id', to_id) ORDER BY id), '[]'::jsonb) FROM directory.relation \
         WHERE (from_id = $1 OR to_id = $1) AND valid_to IS NULL",
    )
    .bind(id)
    .fetch_one(c)
    .await?;
    Ok(json!({"entity": entity, "identifiers": identifiers, "relations": relations}))
}

/// Moves the loser's current identifiers: each closes and a copy opens on the survivor, with a
/// copy of every current assertion (the source stays with its value). A value is never primary on
/// both. Returns the count and the ids of the closed assertions.
async fn move_identifiers(
    c: &mut PgConnection,
    loser: Uuid,
    survivor: Uuid,
    moves: &mut Moves,
) -> Done<usize> {
    let rows = sqlx::query(
        "SELECT id, project_id, kind, value_norm, match_key, value_hmac, is_primary \
         FROM directory.identifier WHERE entity_id = $1 AND valid_to IS NULL ORDER BY id FOR UPDATE",
    )
    .bind(loser)
    .fetch_all(&mut *c)
    .await?;
    for row in &rows {
        let old: Uuid = row.try_get("id")?;
        let kind: String = row.try_get("kind")?;
        let primary: bool = row.try_get("is_primary")?;
        let survivor_primary: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM directory.identifier WHERE entity_id = $1 AND kind = $2 \
             AND is_primary AND valid_to IS NULL)",
        )
        .bind(survivor)
        .bind(&kind)
        .fetch_one(&mut *c)
        .await?;
        sqlx::query("UPDATE directory.identifier SET valid_to = now() WHERE id = $1")
            .bind(old)
            .execute(&mut *c)
            .await?;
        let new = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO directory.identifier (id, project_id, kind, value_norm, match_key, \
             value_hmac, entity_id, is_primary) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(new)
        .bind(row.try_get::<Uuid, _>("project_id")?)
        .bind(&kind)
        .bind(row.try_get::<String, _>("value_norm")?)
        .bind(row.try_get::<Option<String>, _>("match_key")?)
        .bind(row.try_get::<Option<Vec<u8>>, _>("value_hmac")?)
        .bind(survivor)
        .bind(primary && !survivor_primary)
        .execute(&mut *c)
        .await?;
        moves.identifiers.push(IdentifierMove {
            from: old,
            to: new,
            kind,
            was_primary: primary,
        });
        move_assertions(c, "identifier_assertion", "identifier_id", old, new, moves).await?;
    }
    Ok(rows.len())
}

/// Closes the current assertions of `old` and, for the sources `new` does not have, opens copies
/// on `new`.
async fn move_assertions(
    c: &mut PgConnection,
    table: &'static str,
    column: &'static str,
    old: Uuid,
    new: Uuid,
    moves: &mut Moves,
) -> Done<()> {
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT id, project_id, source_plugin, method, confidence, evidence, asserted_by, \
         data_class FROM directory.{table} WHERE {column} = $1 AND valid_to IS NULL \
         ORDER BY id FOR UPDATE"
    )))
    .bind(old)
    .fetch_all(&mut *c)
    .await?;
    for row in &rows {
        let id: Uuid = row.try_get("id")?;
        let source: String = row.try_get("source_plugin")?;
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE directory.{table} SET valid_to = now() WHERE id = $1"
        )))
        .bind(id)
        .execute(&mut *c)
        .await?;
        moves.assertions.push(id);
        let has: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT EXISTS (SELECT 1 FROM directory.{table} WHERE {column} = $1 \
             AND source_plugin = $2 AND valid_to IS NULL)"
        )))
        .bind(new)
        .bind(&source)
        .fetch_one(&mut *c)
        .await?;
        if has {
            moves
                .assertion_map
                .push(json!({"table": table, "closed": id, "opened": null}));
            continue;
        }
        let opened = Uuid::now_v7();
        moves
            .assertion_map
            .push(json!({"table": table, "closed": id, "opened": opened}));
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO directory.{table} (id, {column}, project_id, source_plugin, method, \
             confidence, evidence, asserted_by, data_class) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)"
        )))
        .bind(opened)
        .bind(new)
        .bind(row.try_get::<Uuid, _>("project_id")?)
        .bind(&source)
        .bind(row.try_get::<String, _>("method")?)
        .bind(row.try_get::<Option<f32>, _>("confidence")?)
        .bind(row.try_get::<Value, _>("evidence")?)
        .bind(row.try_get::<Option<Uuid>, _>("asserted_by")?)
        .bind(row.try_get::<Option<String>, _>("data_class")?)
        .execute(&mut *c)
        .await?;
    }
    Ok(())
}

/// Moves the relations that start or end at the loser: each closes and a copy opens with the
/// survivor in its place (reusing the survivor's own current relation when it has one).
async fn move_relations(
    c: &mut PgConnection,
    loser: Uuid,
    survivor: Uuid,
    moves: &mut Moves,
) -> Done<usize> {
    let rows = sqlx::query(
        "SELECT id, project_id, kind, from_id, to_id FROM directory.relation \
         WHERE (from_id = $1 OR to_id = $1) AND valid_to IS NULL ORDER BY id FOR UPDATE",
    )
    .bind(loser)
    .fetch_all(&mut *c)
    .await?;
    for row in &rows {
        let old: Uuid = row.try_get("id")?;
        let project: Uuid = row.try_get("project_id")?;
        let kind: String = row.try_get("kind")?;
        let swap = |id: Uuid| if id == loser { survivor } else { id };
        let (from, to) = (swap(row.try_get("from_id")?), swap(row.try_get("to_id")?));
        sqlx::query("UPDATE directory.relation SET valid_to = now() WHERE id = $1")
            .bind(old)
            .execute(&mut *c)
            .await?;
        if from == to {
            let closed: Vec<Uuid> = sqlx::query_scalar(
                "UPDATE directory.relation_assertion SET valid_to = now() \
                 WHERE relation_id = $1 AND valid_to IS NULL RETURNING id",
            )
            .bind(old)
            .fetch_all(&mut *c)
            .await?;
            // Undo reopens them: no copy was opened.
            for id in closed {
                moves
                    .assertion_map
                    .push(json!({"table": "relation_assertion", "closed": id, "opened": null}));
            }
            moves
                .relation_map
                .push(json!({"from": old, "to": null, "reused": false}));
            continue;
        }
        let existing: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM directory.relation WHERE project_id = $1 AND kind = $2 \
             AND from_id = $3 AND to_id = $4 AND valid_to IS NULL",
        )
        .bind(project)
        .bind(&kind)
        .bind(from)
        .bind(to)
        .fetch_optional(&mut *c)
        .await?;
        moves
            .relation_map
            .push(json!({"from": old, "to": null, "reused": existing.is_some()}));
        let target = if let Some(id) = existing {
            id
        } else {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO directory.relation (id, project_id, kind, from_id, to_id) \
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(id)
            .bind(project)
            .bind(&kind)
            .bind(from)
            .bind(to)
            .execute(&mut *c)
            .await?;
            id
        };
        if let Some(last) = moves.relation_map.last_mut() {
            last["to"] = json!(target);
        }
        move_assertions(c, "relation_assertion", "relation_id", old, target, moves).await?;
    }
    Ok(rows.len())
}

/// Moves the fields plugins added to the loser: each closes, and a copy opens on the survivor
/// unless it has a current value of its own. A field has one row per record, so a copy replaces a
/// closed one.
async fn move_attributes(
    c: &mut PgConnection,
    loser: Uuid,
    survivor: Uuid,
    moves: &mut Moves,
) -> Done<usize> {
    let keys: Vec<String> = sqlx::query_scalar(
        "UPDATE directory.attribute SET valid_to = now() \
         WHERE entity_id = $1 AND valid_to IS NULL RETURNING key",
    )
    .bind(loser)
    .fetch_all(&mut *c)
    .await?;
    let opened: Vec<String> = sqlx::query_scalar(
        "INSERT INTO directory.attribute AS t (entity_id, key, project_id, value, source_plugin, \
           method, confidence, evidence, asserted_by, data_class) \
         SELECT $2, key, project_id, value, source_plugin, method, confidence, evidence, \
           asserted_by, data_class FROM directory.attribute \
         WHERE entity_id = $1 AND key = ANY($3) \
         ON CONFLICT (entity_id, key) DO UPDATE SET project_id = EXCLUDED.project_id, \
           value = EXCLUDED.value, source_plugin = EXCLUDED.source_plugin, \
           method = EXCLUDED.method, confidence = EXCLUDED.confidence, \
           evidence = EXCLUDED.evidence, asserted_by = EXCLUDED.asserted_by, \
           data_class = EXCLUDED.data_class, valid_from = now(), valid_to = NULL \
         WHERE t.valid_to IS NOT NULL RETURNING key",
    )
    .bind(loser)
    .bind(survivor)
    .bind(&keys)
    .fetch_all(c)
    .await?;
    moves.attribute_map = keys
        .iter()
        .map(|key| json!({"key": key, "opened": opened.contains(key)}))
        .collect();
    Ok(keys.len())
}

/// The `primary_email` choice `From`: the survivor's current primary email stops being primary
/// and the email that came from the loser's primary one takes its place. Returns the ids of the
/// demoted identifiers. Nothing changes when the loser had no primary email.
async fn take_primary_email(
    c: &mut PgConnection,
    survivor: Uuid,
    moves: &Moves,
) -> Done<Vec<Uuid>> {
    let Some(chosen) = moves
        .identifiers
        .iter()
        .find(|m| m.kind == "email" && m.was_primary)
        .map(|m| m.to)
    else {
        return Ok(Vec::new());
    };
    let demoted: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE directory.identifier SET is_primary = false WHERE entity_id = $1 \
         AND kind = 'email' AND is_primary AND valid_to IS NULL AND id <> $2 RETURNING id",
    )
    .bind(survivor)
    .bind(chosen)
    .fetch_all(&mut *c)
    .await?;
    sqlx::query("UPDATE directory.identifier SET is_primary = true WHERE id = $1")
        .bind(chosen)
        .execute(c)
        .await?;
    Ok(demoted)
}

/// The merge, in the Directory's scope.
pub(crate) async fn run(
    graph: &Graph,
    tx: &mut Tx,
    who: &Who<'_>,
    req: &MergeEntities,
) -> Done<MergeDone> {
    let (kind, loser, survivor) = (req.kind, req.loser, req.survivor);
    if loser == survivor {
        return invalid("an entity cannot be merged into itself");
    }
    let Some(actor) = who.actor else {
        return invalid("a merge needs an actor");
    };
    let actor_json = serde_json::to_value(tx.actor())
        .map_err(|_| Fail::Dir(DirectoryError::Internal("actor".to_owned())))?;
    let t = table(kind);
    let rows = read_rows(tx, kind, [loser, survivor], true).await?;
    let find = |id: Uuid| rows.iter().find(|r| r.id == id);
    let (Some(l), Some(s)) = (find(loser), find(survivor)) else {
        return Err(Fail::Dir(DirectoryError::NotFound));
    };
    // The CRM's rules (`plan_company`, `plan_person`): a merged, erased or trashed end, two
    // projects, and two rows visible to different people are refused before anything changes.
    for r in [l, s] {
        let live =
            r.status == "active" || (kind == EntityKind::Organization && r.status == "hidden");
        if !live {
            return refused("status");
        }
    }
    if l.project != s.project {
        return refused("project");
    }
    if l.visibility != s.visibility
        || !same_set(&l.principals, &s.principals)
        || l.data_class != s.data_class
    {
        return refused("acl_mismatch");
    }
    let (before_loser, before_survivor) = (
        snapshot(tx, kind, loser).await?,
        snapshot(tx, kind, survivor).await?,
    );
    // The field choices of a merge started in the Directory (sides only).
    let choices: MergeChoices = req
        .choices
        .get("directory")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let mut moves = Moves::default();
    let identifiers = move_identifiers(tx, loser, survivor, &mut moves).await?;
    let identifier_assertions = moves.assertions.len();
    let relations = move_relations(tx, loser, survivor, &mut moves).await?;
    let attributes = move_attributes(tx, loser, survivor, &mut moves).await?;
    let primary_demoted =
        if kind == EntityKind::Person && choices.primary_email == Some(MergeSide::From) {
            take_primary_email(tx, survivor, &moves).await?
        } else {
            Vec::new()
        };
    // Earlier tombstones now point at the survivor.
    sqlx::query(AssertSqlSafe(format!(
        "UPDATE directory.{t} SET merged_into = $2 WHERE merged_into = $1"
    )))
    .bind(loser)
    .bind(survivor)
    .execute(&mut **tx)
    .await?;
    who.touch(survivor);
    let moved_relations: Vec<Uuid> = moves
        .relation_map
        .iter()
        .filter_map(|m| m["from"].as_str()?.parse().ok())
        .collect();
    touch_ends(tx, who, &moved_relations).await?;
    let recorded = graph.merge_recorded(tx, loser, survivor).await?;

    let c: &mut PgConnection = tx;
    let clear_name = if kind == EntityKind::Person {
        ", display_name = NULL"
    } else {
        ""
    };
    sqlx::query(AssertSqlSafe(format!(
        "UPDATE directory.{t} SET status = 'merged', merged_into = $2, version = version + 1, \
         updated_at = now(), updated_by = $3, updated_via = $4{clear_name} WHERE id = $1"
    )))
    .bind(loser)
    .bind(survivor)
    .bind(actor)
    .bind(&actor_json)
    .execute(&mut *c)
    .await?;
    sqlx::query(AssertSqlSafe(format!(
        "UPDATE directory.{t} SET version = version + 1, updated_at = now(), updated_by = $2, \
         updated_via = $3, sources = (SELECT COALESCE(array_agg(DISTINCT x ORDER BY x), '{{}}') \
           FROM unnest(sources || (SELECT sources FROM directory.{t} WHERE id = $4)) x) \
         WHERE id = $1"
    )))
    .bind(survivor)
    .bind(actor)
    .bind(&actor_json)
    .bind(loser)
    .execute(&mut *c)
    .await?;
    // The choice of the loser's name: the loser's row held it before it became a tombstone.
    let name_column = match kind {
        EntityKind::Person => ("display_name", choices.display_name),
        EntityKind::Organization => ("name", choices.name),
    };
    if name_column.1 == Some(MergeSide::From)
        && let Some(name) = before_loser["entity"][name_column.0].as_str()
    {
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE directory.{t} SET {} = $2 WHERE id = $1",
            name_column.0
        )))
        .bind(survivor)
        .bind(name)
        .execute(&mut *c)
        .await?;
    }
    let (from_after, into_after): (i64, i64) = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT (SELECT version FROM directory.{t} WHERE id = $1), \
                (SELECT version FROM directory.{t} WHERE id = $2)"
    )))
    .bind(loser)
    .bind(survivor)
    .fetch_one(&mut *c)
    .await?;
    let ids = |pairs: &[IdentifierMove]| -> Vec<Value> {
        pairs
            .iter()
            .map(|m| json!({"from": m.from, "to": m.to}))
            .collect()
    };
    // Row ids, sources and versions only: no personal value outside `snapshot`, so the erasure
    // that redacts the snapshot and empties `moved` removes every value.
    let moved = json!({
        "identifiers": identifiers,
        "relations": relations,
        "attributes": attributes,
        "identifier_assertions": identifier_assertions,
        "assertions": moves.assertions,
        "format": 2,
        "graph": serde_json::to_value(&recorded.trail)
            .map_err(|_| Fail::Dir(DirectoryError::Internal("merge trail".to_owned())))?,
        "identifier_map": ids(&moves.identifiers),
        "assertion_map": moves.assertion_map,
        "relation_map": moves.relation_map,
        "attribute_map": moves.attribute_map,
        "primary_demoted": primary_demoted,
        "versions": {"from_after": from_after, "into_after": into_after},
        "into_sources_before": before_survivor["entity"]["sources"],
    });
    sqlx::query(
        "INSERT INTO directory.merge_record (id, project_id, entity, from_id, into_id, snapshot, \
         moved, choices, actor, at, undo_until) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, now(), now() + make_interval(days => $10))",
    )
    .bind(req.merge_record)
    .bind(l.project)
    .bind(t)
    .bind(loser)
    .bind(survivor)
    .bind(json!({"from": before_loser, "into": before_survivor}))
    .bind(&moved)
    .bind(&req.choices)
    .bind(actor)
    .bind(UNDO_DAYS)
    .execute(&mut *c)
    .await?;

    let from = about(c, loser).await?;
    let into = about(c, survivor).await?;
    let (Some(from), Some(into)) = (from, into) else {
        return Err(Fail::Dir(DirectoryError::NotFound));
    };
    if who.emit {
        who.push_about(
            draft(
                match kind {
                    EntityKind::Person => "directory.person.merged",
                    EntityKind::Organization => "directory.organization.merged",
                },
                &into,
                &EntityMergedV1 {
                    from_id: loser,
                    from_ref: from.reference.clone(),
                    into_id: survivor,
                    into_ref: into.reference.clone(),
                    merge_record_id: req.merge_record,
                    source_plugin: who.source.to_owned(),
                },
            ),
            [loser, survivor],
        );
    }
    Ok(MergeDone {
        merge_record: req.merge_record,
        loser_ref: from.reference,
        survivor_ref: into.reference,
    })
}

/// Administrators' merges, in transactions of the Directory's own.
#[derive(Clone)]
pub struct DirectoryMerger {
    db: Db,
    graph: Graph,
    events: Events,
    projects: Option<Arc<dyn ProjectDirectory>>,
    /// Runs the rules as they were before `directory_api_v1`, for the comparison of both.
    before: bool,
}

impl std::fmt::Debug for DirectoryMerger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryMerger").finish_non_exhaustive()
    }
}

impl DirectoryMerger {
    /// A merger over the platform's handles. `projects` is the registry that says whether a
    /// project is archived (`None`: nothing is looked up); it is asked only while project
    /// isolation is on, as the CRM does.
    #[must_use]
    pub fn new(
        db: Db,
        graph: Graph,
        events: Events,
        projects: Option<Arc<dyn ProjectDirectory>>,
    ) -> Self {
        Self {
            db,
            graph,
            events,
            projects,
            before: false,
        }
    }

    /// The rules as the server had them before `directory_api_v1`, for the comparison of both.
    #[doc(hidden)]
    #[must_use]
    pub fn before_functions(mut self) -> Self {
        self.before = true;
        self
    }

    /// Administrators only, never an agent.
    pub(crate) fn admin_only(cx: &Ctx) -> Result<(), DirectoryError> {
        let p = cx.principal();
        let agent = p.kind == PrincipalKind::Agent
            || p.plugin_id.is_some()
            || p.agent.is_some()
            || cx.actor().kind() == wrapt_core::actor::ActorKind::Agent;
        if agent || wrapt_authz::require_admin(p).is_err() {
            return Err(DirectoryError::Forbidden);
        }
        Ok(())
    }

    /// Administrators only, never an agent; and each of the two records opens to the caller
    /// through a module that they administer ([`may_merge`]). A token that may write a module but
    /// not administer it is refused, as the CRM's own merge route refuses it (ADR-0126 section 9).
    async fn authorize(
        &self,
        cx: &Ctx,
        kind: EntityKind,
        ids: [Uuid; 2],
    ) -> Result<(), DirectoryError> {
        Self::admin_only(cx)?;
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| db_failure(&e))?;
        let rows = entities_by_ids(&mut tx, &ids).await;
        let _ = tx.rollback().await;
        let mut rows = rows.map_err(|e| db_failure(&wrapt_db::DbError::from_sqlx(e)))?;
        rows.retain(|r| r.kind == kind);
        if rows.len() != 2 {
            return Err(DirectoryError::NotFound);
        }
        if !rows.iter().all(|r| may_merge(cx.principal(), r)) {
            return Err(DirectoryError::Forbidden);
        }
        for r in &rows {
            writable(self.projects.as_deref(), cx, r.project).await?;
        }
        Ok(())
    }

    async fn merge(
        &self,
        cx: &Ctx,
        kind: EntityKind,
        loser: Uuid,
        survivor: Uuid,
        choices: &MergeChoices,
    ) -> Result<MergeDone, DirectoryError> {
        self.authorize(cx, kind, [loser, survivor]).await?;
        for _ in 0..RERUNS {
            match self.merge_in_tx(cx, kind, loser, survivor, choices).await {
                Err(error) if error.is_transient() => {}
                done => return done,
            }
        }
        self.merge_in_tx(cx, kind, loser, survivor, choices).await
    }

    async fn merge_in_tx(
        &self,
        cx: &Ctx,
        kind: EntityKind,
        loser: Uuid,
        survivor: Uuid,
        choices: &MergeChoices,
    ) -> Result<MergeDone, DirectoryError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| db_failure(&e))?;
        // The shared erasure lock, before the delegated scope or any row lock: a running erasure
        // holds it exclusively (as `purge_source` does).
        if let Err(e) = sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
            .bind(wrapt_directory_api::MERGE_ERASURE_LOCK)
            .execute(&mut *tx)
            .await
        {
            let _ = tx.rollback().await;
            return Err(db_failure(&wrapt_db::DbError::from_sqlx(e)));
        }
        let request = MergeEntities {
            kind,
            loser,
            survivor,
            merge_record: Uuid::now_v7(),
            choices: json!({"directory": choices}),
        };
        if !self.before {
            let context = context(&tx, wrapt_directory_api::MODULE, true, true);
            let done: Result<MergeDone, DirectoryError> = call_with!(
                &mut tx,
                context,
                "SELECT directory_api_v1.merge($1, $2)",
                Json(&request)
            );
            return ended(tx, done).await;
        }
        let who = Who::new(
            wrapt_directory_api::MODULE,
            tx.actor().map(|a| a.user_id().as_uuid()),
            true,
        );
        let done = match run(&self.graph, &mut tx, &who, &request).await {
            Ok(done) => done,
            Err(fail) => {
                let _ = tx.rollback().await;
                return Err(finish(fail));
            }
        };
        if let Err(fail) = settle(Some(&self.graph), Some(&self.events), &mut tx, &who).await {
            let _ = tx.rollback().await;
            return Err(finish(fail));
        }
        tx.commit().await.map_err(|e| db_failure(&e))?;
        Ok(done)
    }

    async fn unmerge_in_tx(
        &self,
        cx: &Ctx,
        merge_record: Uuid,
    ) -> Result<UnmergeDone, DirectoryError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| db_failure(&e))?;
        if let Err(e) = sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
            .bind(wrapt_directory_api::MERGE_ERASURE_LOCK)
            .execute(&mut *tx)
            .await
        {
            let _ = tx.rollback().await;
            return Err(db_failure(&wrapt_db::DbError::from_sqlx(e)));
        }
        if !self.before {
            let context = context(&tx, wrapt_directory_api::MODULE, true, true);
            let done: Result<UnmergeDone, DirectoryError> = call_with!(
                &mut tx,
                context,
                "SELECT directory_api_v1.unmerge($1, $2)",
                merge_record
            );
            return ended(tx, done).await;
        }
        let who = Who::new(
            wrapt_directory_api::MODULE,
            tx.actor().map(|a| a.user_id().as_uuid()),
            true,
        );
        let done = match crate::unmerge::run(&self.graph, &mut tx, &who, merge_record).await {
            Ok(done) => done,
            Err(fail) => {
                let _ = tx.rollback().await;
                return Err(finish(fail));
            }
        };
        if let Err(fail) = settle(Some(&self.graph), Some(&self.events), &mut tx, &who).await {
            let _ = tx.rollback().await;
            return Err(finish(fail));
        }
        tx.commit().await.map_err(|e| db_failure(&e))?;
        Ok(done)
    }
}

/// Commits what `done` did, or takes it back.
async fn ended<T>(tx: Tx, done: Result<T, DirectoryError>) -> Result<T, DirectoryError> {
    if done.is_ok() {
        tx.commit().await.map_err(|e| db_failure(&e))?;
    } else {
        let _ = tx.rollback().await;
    }
    done
}

/// How often a merge or an undo starts again when the database ended it for another transaction.
/// It holds its two records and then the ends of their relations; a plugin that states something
/// about one of each holds them in the order of their ids. The next run waits where it meets it.
const RERUNS: u32 = 4;

/// Refuses a write in an archived project (`Refused("project_archived")`).
pub(crate) async fn writable(
    projects: Option<&dyn ProjectDirectory>,
    cx: &Ctx,
    project: Uuid,
) -> Result<(), DirectoryError> {
    let Some(projects) = projects else {
        return Ok(());
    };
    if !cx.principal().projects.is_scoped() {
        return Ok(());
    }
    let found = projects
        .find(&project.to_string())
        .await
        .map_err(|_| DirectoryError::Unavailable)?;
    match found {
        Some(r) if r.project.status == ProjectStatus::Archived => {
            Err(DirectoryError::Refused("project_archived".to_owned()))
        }
        _ => Ok(()),
    }
}

fn db_failure(error: &wrapt_db::DbError) -> DirectoryError {
    crate::writes::db_error(error)
}

#[async_trait::async_trait]
impl DirectoryMerges for DirectoryMerger {
    async fn merge_person_with(
        &self,
        cx: &Ctx,
        loser: Uuid,
        survivor: Uuid,
        choices: &MergeChoices,
    ) -> Result<MergeDone, DirectoryError> {
        self.merge(cx, EntityKind::Person, loser, survivor, choices)
            .await
    }

    async fn merge_organization_with(
        &self,
        cx: &Ctx,
        loser: Uuid,
        survivor: Uuid,
        choices: &MergeChoices,
    ) -> Result<MergeDone, DirectoryError> {
        self.merge(cx, EntityKind::Organization, loser, survivor, choices)
            .await
    }

    async fn unmerge(&self, cx: &Ctx, merge_record: Uuid) -> Result<UnmergeDone, DirectoryError> {
        Self::admin_only(cx)?;
        // Who and what the record names, for the authorization (the record is read again under
        // its lock below).
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| db_failure(&e))?;
        let found = sqlx::query_as::<_, (String, Uuid, Uuid)>(
            "SELECT entity, from_id, into_id FROM directory.merge_record WHERE id = $1",
        )
        .bind(merge_record)
        .fetch_optional(&mut *tx)
        .await;
        let _ = tx.rollback().await;
        let (entity, from, into) = found
            .map_err(|e| db_failure(&wrapt_db::DbError::from_sqlx(e)))?
            .ok_or(DirectoryError::NotFound)?;
        let kind = match entity.as_str() {
            "person" => EntityKind::Person,
            "organization" => EntityKind::Organization,
            _ => return Err(DirectoryError::Internal("merge entity".to_owned())),
        };
        self.authorize(cx, kind, [from, into]).await?;
        for _ in 0..RERUNS {
            match self.unmerge_in_tx(cx, merge_record).await {
                Err(error) if error.is_transient() => {}
                done => return done,
            }
        }
        self.unmerge_in_tx(cx, merge_record).await
    }
}
