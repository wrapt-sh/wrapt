//! The undo of a merge in the Directory (ADR-0126 section 8, OD4 a, DR5c part 2).
//!
//! [`run`] is the body of `DirectoryMerges::unmerge`: in the caller's Directory-role transaction
//! it reopens what the merge closed (identifiers, relations and their assertions, by the maps in
//! `merge_record.moved`), gives both entity rows back their state, calls `Graph::unmerge` with the
//! recorded trail, writes the outcome on the record and queues `directory.person.unmerged` or
//! `directory.organization.unmerged`. Anything that changed after the merge keeps its newer state
//! and is listed in `UnmergeDone::kept`. It writes no plugin table.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgConnection, Row};
use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_directory_api::{
    DirectoryError, EntityKind, EntityUnmergedV1, KeptRow, UnmergeCounts, UnmergeDone,
};
use wrapt_graph::{Graph, GraphError, MergeTrail, Unmerge};

use crate::extensions::{drop_source, is_added, owner};
use crate::merge::{read_rows, refused, table};
use crate::openers::touch_ends;
use crate::writes::{Done, Fail, Who, about, draft};

const CHANGED: &str = "changed_after_merge";
const DELETED: &str = "deleted_after_merge";

#[derive(Deserialize)]
struct IdPair {
    from: Uuid,
    to: Uuid,
}

#[derive(Deserialize)]
struct AssertionPair {
    table: String,
    closed: Uuid,
    opened: Option<Uuid>,
}

#[derive(Deserialize)]
struct RelationPair {
    from: Uuid,
    to: Option<Uuid>,
    reused: bool,
}

/// A field the merge took from the entity that went; `opened` when the survivor took its value.
#[derive(Deserialize)]
struct MovedAttribute {
    key: String,
    opened: bool,
}

#[derive(Deserialize)]
struct Versions {
    into_after: i64,
}

/// What `moved` of a format 2 record holds.
#[derive(Deserialize)]
struct Moved {
    graph: MergeTrail,
    identifier_map: Vec<IdPair>,
    assertion_map: Vec<AssertionPair>,
    relation_map: Vec<RelationPair>,
    /// Empty in a record written before plugins could add fields.
    #[serde(default)]
    attribute_map: Vec<MovedAttribute>,
    primary_demoted: Vec<Uuid>,
    versions: Versions,
    into_sources_before: Vec<String>,
}

/// One assertion row of the maps: its parent row and whether it is current.
struct AssertionRow {
    parent: Uuid,
    current: bool,
}

fn kept(table: &str, id: Uuid, reason: &str) -> KeptRow {
    KeptRow {
        table: table.to_owned(),
        id: Some(id),
        field: None,
        reason: reason.to_owned(),
    }
}

fn kept_field(field: &str) -> KeptRow {
    KeptRow {
        table: "field".to_owned(),
        id: None,
        field: Some(field.to_owned()),
        reason: CHANGED.to_owned(),
    }
}

fn kept_attribute(key: &str, reason: &str) -> KeptRow {
    KeptRow {
        table: "attribute".to_owned(),
        id: None,
        field: Some(key.to_owned()),
        reason: reason.to_owned(),
    }
}

fn unavailable<T>() -> Done<T> {
    refused("unmerge_unavailable")
}

fn conflict<T>() -> Done<T> {
    refused("unmerge_conflict")
}

fn text_list(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(ToOwned::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// The assertion rows named in the maps, by table and id.
async fn load_assertions(
    c: &mut PgConnection,
    pairs: &[AssertionPair],
) -> Done<HashMap<(&'static str, Uuid), AssertionRow>> {
    let mut out = HashMap::new();
    for (table, column) in [
        ("identifier_assertion", "identifier_id"),
        ("relation_assertion", "relation_id"),
    ] {
        let ids: Vec<Uuid> = pairs
            .iter()
            .filter(|p| p.table == table)
            .flat_map(|p| std::iter::once(p.closed).chain(p.opened))
            .collect();
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT id, {column} AS parent, valid_to IS NULL AS current \
             FROM directory.{table} WHERE id = ANY($1) FOR UPDATE"
        )))
        .bind(&ids)
        .fetch_all(&mut *c)
        .await?;
        for r in &rows {
            out.insert(
                (table, r.try_get::<Uuid, _>("id")?),
                AssertionRow {
                    parent: r.try_get("parent")?,
                    current: r.try_get("current")?,
                },
            );
        }
    }
    Ok(out)
}

/// Closes the survivor's copies and reopens the loser's assertions of one owner row pair. A copy
/// that was closed after the merge is kept (and its loser's assertion stays closed).
#[allow(clippy::too_many_arguments)]
async fn swap_assertions(
    c: &mut PgConnection,
    table: &'static str,
    pairs: &[AssertionPair],
    rows: &HashMap<(&'static str, Uuid), AssertionRow>,
    from: Uuid,
    out: &mut (Vec<KeptRow>, UnmergeCounts),
) -> Done<()> {
    for p in pairs.iter().filter(|p| p.table == table) {
        if rows.get(&(table, p.closed)).map(|r| r.parent) != Some(from) {
            continue;
        }
        if let Some(opened) = p.opened {
            let current = rows.get(&(table, opened)).is_some_and(|r| r.current);
            if !current {
                out.0.push(kept(table, opened, DELETED));
                continue;
            }
            sqlx::query(AssertSqlSafe(format!(
                "UPDATE directory.{table} SET valid_to = now() WHERE id = $1 AND valid_to IS NULL"
            )))
            .bind(opened)
            .execute(&mut *c)
            .await?;
        }
        let reopened = sqlx::query(AssertSqlSafe(format!(
            "UPDATE directory.{table} SET valid_to = NULL WHERE id = $1 AND valid_to IS NOT NULL"
        )))
        .bind(p.closed)
        .execute(&mut *c)
        .await?
        .rows_affected();
        out.1.assertions += i64::try_from(reopened).unwrap_or(0);
        // The merge copied the statement as it was: what differs was said since, and is kept.
        if let Some(opened) = p.opened {
            sqlx::query(AssertSqlSafe(format!(
                "UPDATE directory.{table} t SET method = o.method, confidence = o.confidence, \
                   evidence = o.evidence, asserted_by = o.asserted_by, data_class = o.data_class \
                 FROM directory.{table} o WHERE t.id = $1 AND o.id = $2 AND \
                   (t.method, t.confidence, t.evidence, t.data_class) IS DISTINCT FROM \
                   (o.method, o.confidence, o.evidence, o.data_class)"
            )))
            .bind(p.closed)
            .bind(opened)
            .execute(&mut *c)
            .await?;
        }
    }
    Ok(())
}

/// How many current assertions of the owner row `to` the merge did not open (asserted since).
async fn asserted_since(
    c: &mut PgConnection,
    table: &'static str,
    column: &'static str,
    to: Uuid,
    opened: &[Uuid],
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT count(*) FROM directory.{table} WHERE {column} = $1 AND valid_to IS NULL \
         AND id <> ALL($2)"
    )))
    .bind(to)
    .bind(opened)
    .fetch_one(c)
    .await
}

/// Returns the plugins whose own identifier did not go back.
async fn undo_identifiers(
    c: &mut PgConnection,
    survivor: Uuid,
    moved: &Moved,
    rows: &HashMap<(&'static str, Uuid), AssertionRow>,
    out: &mut (Vec<KeptRow>, UnmergeCounts),
) -> Done<Vec<String>> {
    let mut stayed = Vec::new();
    let opened: Vec<Uuid> = moved
        .assertion_map
        .iter()
        .filter(|a| a.table == "identifier_assertion")
        .filter_map(|a| a.opened)
        .collect();
    for m in &moved.identifier_map {
        let copy = sqlx::query(
            "SELECT valid_to IS NULL AS current, entity_id, kind FROM directory.identifier \
             WHERE id = $1 FOR UPDATE",
        )
        .bind(m.to)
        .fetch_optional(&mut *c)
        .await?;
        let current: Option<String> = match &copy {
            Some(r) if r.try_get::<bool, _>("current")? => {
                if r.try_get::<Uuid, _>("entity_id")? != survivor {
                    return conflict();
                }
                Some(r.try_get("kind")?)
            }
            _ => None,
        };
        if let Some(kind) = &current {
            if asserted_since(c, "identifier_assertion", "identifier_id", m.to, &opened).await? > 0
            {
                if is_added(kind) {
                    stayed.push(owner(kind).to_owned());
                }
                out.0.push(kept("identifier", m.to, CHANGED));
                continue;
            }
            swap_assertions(
                c,
                "identifier_assertion",
                &moved.assertion_map,
                rows,
                m.from,
                out,
            )
            .await?;
            sqlx::query("UPDATE directory.identifier SET valid_to = now() WHERE id = $1")
                .bind(m.to)
                .execute(&mut *c)
                .await?;
            sqlx::query("UPDATE directory.identifier SET valid_to = NULL WHERE id = $1")
                .bind(m.from)
                .execute(&mut *c)
                .await?;
            out.1.identifiers += 1;
        } else {
            // The copy was retracted after the merge: it stays closed, unless another entity
            // holds the value now, which no undo can reconcile. An identifier a plugin added has
            // one writer, so where that plugin put the value since is right.
            let held: Option<(String, Option<Uuid>)> = sqlx::query_as(
                "SELECT f.kind, h.entity_id FROM directory.identifier f \
                 LEFT JOIN directory.identifier h \
                   ON h.project_id = f.project_id AND h.kind = f.kind \
                  AND h.value_norm = f.value_norm AND h.valid_to IS NULL \
                 WHERE f.id = $1",
            )
            .bind(m.from)
            .fetch_optional(&mut *c)
            .await?;
            if let Some((kind, holder)) = held {
                if is_added(&kind) {
                    stayed.push(owner(&kind).to_owned());
                } else if holder.is_some_and(|e| e != survivor) {
                    return conflict();
                }
            }
            out.0.push(kept("identifier", m.to, DELETED));
        }
    }
    // The primary the merge demoted becomes primary again, unless the survivor has one now.
    sqlx::query(
        "UPDATE directory.identifier i SET is_primary = true WHERE i.id = ANY($1) \
         AND i.valid_to IS NULL AND i.entity_id = $2 AND NOT EXISTS (SELECT 1 \
           FROM directory.identifier p WHERE p.entity_id = $2 AND p.kind = i.kind \
           AND p.is_primary AND p.valid_to IS NULL AND p.id <> i.id)",
    )
    .bind(&moved.primary_demoted)
    .bind(survivor)
    .execute(c)
    .await?;
    Ok(stayed)
}

/// Gives the fields back: the survivor's copy goes and the loser's row is current again. A value
/// the plugin wrote or removed after the merge (`merged_at`) stays. Returns the plugins whose
/// field did not go back.
async fn undo_attributes(
    c: &mut PgConnection,
    (loser, survivor): (Uuid, Uuid),
    merged_at: wrapt_core::Timestamp,
    moved: &Moved,
    out: &mut (Vec<KeptRow>, UnmergeCounts),
) -> Done<Vec<String>> {
    let mut stayed = Vec::new();
    for m in &moved.attribute_map {
        if m.opened {
            let copy: Option<bool> = sqlx::query_scalar(
                "SELECT valid_to IS NULL AND valid_from = $3 FROM directory.attribute \
                 WHERE entity_id = $1 AND key = $2 FOR UPDATE",
            )
            .bind(survivor)
            .bind(&m.key)
            .bind(merged_at)
            .fetch_optional(&mut *c)
            .await?;
            if copy != Some(true) {
                let reason = if copy.is_some() { CHANGED } else { DELETED };
                out.0.push(kept_attribute(&m.key, reason));
                stayed.push(owner(&m.key).to_owned());
                continue;
            }
            sqlx::query("DELETE FROM directory.attribute WHERE entity_id = $1 AND key = $2")
                .bind(survivor)
                .bind(&m.key)
                .execute(&mut *c)
                .await?;
        }
        let reopened = sqlx::query(
            "UPDATE directory.attribute SET valid_to = NULL WHERE entity_id = $1 AND key = $2",
        )
        .bind(loser)
        .bind(&m.key)
        .execute(&mut *c)
        .await?
        .rows_affected();
        out.1.attributes += i64::try_from(reopened).unwrap_or(0);
    }
    Ok(stayed)
}

async fn undo_relations(
    c: &mut PgConnection,
    moved: &Moved,
    rows: &HashMap<(&'static str, Uuid), AssertionRow>,
    out: &mut (Vec<KeptRow>, UnmergeCounts),
) -> Done<()> {
    let opened: Vec<Uuid> = moved
        .assertion_map
        .iter()
        .filter(|a| a.table == "relation_assertion")
        .filter_map(|a| a.opened)
        .collect();
    for m in &moved.relation_map {
        if let Some(to) = m.to
            && !m.reused
        {
            let current: Option<bool> = sqlx::query_scalar(
                "SELECT valid_to IS NULL FROM directory.relation WHERE id = $1 FOR UPDATE",
            )
            .bind(to)
            .fetch_optional(&mut *c)
            .await?;
            if current != Some(true) {
                out.0.push(kept("relation", to, DELETED));
                continue;
            }
            if asserted_since(c, "relation_assertion", "relation_id", to, &opened).await? > 0 {
                out.0.push(kept("relation", to, CHANGED));
                continue;
            }
            swap_assertions(
                c,
                "relation_assertion",
                &moved.assertion_map,
                rows,
                m.from,
                out,
            )
            .await?;
            sqlx::query("UPDATE directory.relation SET valid_to = now() WHERE id = $1")
                .bind(to)
                .execute(&mut *c)
                .await?;
        } else {
            swap_assertions(
                c,
                "relation_assertion",
                &moved.assertion_map,
                rows,
                m.from,
                out,
            )
            .await?;
        }
        // The loser's own relation row is current again, unless the same one exists now.
        let taken: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM directory.relation r JOIN directory.relation f \
               ON f.id = $1 AND r.project_id = f.project_id AND r.kind = f.kind \
              AND r.from_id = f.from_id AND r.to_id = f.to_id \
             WHERE r.valid_to IS NULL AND r.id <> f.id)",
        )
        .bind(m.from)
        .fetch_one(&mut *c)
        .await?;
        if taken {
            return conflict();
        }
        sqlx::query("UPDATE directory.relation SET valid_to = NULL WHERE id = $1")
            .bind(m.from)
            .execute(&mut *c)
            .await?;
        out.1.relations += 1;
    }
    Ok(())
}

/// The sources the survivor asserts now (identifiers, relations that touch it, and fields).
async fn asserted_sources(c: &mut PgConnection, entity: Uuid) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT a.source_plugin FROM directory.identifier_assertion a \
           JOIN directory.identifier i ON i.id = a.identifier_id \
          WHERE i.entity_id = $1 AND i.valid_to IS NULL AND a.valid_to IS NULL \
         UNION SELECT a.source_plugin FROM directory.relation_assertion a \
           JOIN directory.relation r ON r.id = a.relation_id \
          WHERE (r.from_id = $1 OR r.to_id = $1) AND r.valid_to IS NULL AND a.valid_to IS NULL \
         UNION SELECT source_plugin FROM directory.attribute \
          WHERE entity_id = $1 AND valid_to IS NULL",
    )
    .bind(entity)
    .fetch_all(c)
    .await
}

/// The undo, in the Directory's scope. Refusals are `DirectoryError::Refused` and leave the
/// transaction usable; the caller rolls it back.
#[allow(clippy::too_many_lines)]
pub(crate) async fn run(
    graph: &Graph,
    tx: &mut Tx,
    who: &Who<'_>,
    record: Uuid,
) -> Done<UnmergeDone> {
    let Some(actor) = who.actor else {
        return crate::writes::invalid("an undo needs an actor");
    };
    let actor_json = serde_json::to_value(tx.actor())
        .map_err(|_| Fail::Dir(DirectoryError::Internal("actor".to_owned())))?;
    let row = sqlx::query(
        "SELECT entity, from_id, into_id, snapshot, moved, at, undone_at IS NOT NULL AS undone, \
                undo_until, now() > undo_until AS closed \
         FROM directory.merge_record WHERE id = $1 FOR UPDATE",
    )
    .bind(record)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Err(Fail::Dir(DirectoryError::NotFound));
    };
    let kind = match row.try_get::<String, _>("entity")?.as_str() {
        "person" => EntityKind::Person,
        "organization" => EntityKind::Organization,
        _ => return unavailable(),
    };
    let (loser, survivor): (Uuid, Uuid) = (row.try_get("from_id")?, row.try_get("into_id")?);
    if row.try_get::<bool, _>("undone")? {
        return refused("already_undone");
    }
    let moved_json: Value = row.try_get("moved")?;
    let snapshot: Value = row.try_get("snapshot")?;
    let merged_at: wrapt_core::Timestamp = row.try_get("at")?;
    let undo_until: Option<wrapt_core::Timestamp> = row.try_get("undo_until")?;
    let (Some(undo_until), true) = (undo_until, moved_json["format"] == json!(2)) else {
        return unavailable();
    };
    let Ok(moved) = serde_json::from_value::<Moved>(moved_json) else {
        return unavailable();
    };
    if row.try_get::<Option<bool>, _>("closed")? == Some(true) {
        return refused("unmerge_window_closed");
    }
    let t = table(kind);
    let ends = read_rows(tx, kind, [loser, survivor], true).await?;
    let (Some(l), Some(s)) = (
        ends.iter().find(|e| e.id == loser),
        ends.iter().find(|e| e.id == survivor),
    ) else {
        return unavailable();
    };
    // An erasure after the merge wins.
    if l.status == "erased" || s.status == "erased" {
        return unavailable();
    }
    let merged_into: Option<Uuid> = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT merged_into FROM directory.{t} WHERE id = $1"
    )))
    .bind(loser)
    .fetch_one(&mut **tx)
    .await?;
    let live = s.status == "active" || (kind == EntityKind::Organization && s.status == "hidden");
    if l.status != "merged" || merged_into != Some(survivor) || !live {
        return conflict();
    }
    let (name_column, from_entity, into_entity) = (
        match kind {
            EntityKind::Person => "display_name",
            EntityKind::Organization => "name",
        },
        &snapshot["from"]["entity"],
        &snapshot["into"]["entity"],
    );
    let from_status = from_entity["status"].as_str().unwrap_or_default();
    if !(["active"].contains(&from_status)
        || (kind == EntityKind::Organization && from_status == "hidden"))
    {
        return unavailable();
    }

    let c: &mut PgConnection = tx;
    let assertion_rows = load_assertions(c, &moved.assertion_map).await?;
    let mut out = (Vec::<KeptRow>::new(), UnmergeCounts::default());
    let mut stayed = undo_identifiers(c, survivor, &moved, &assertion_rows, &mut out).await?;
    undo_relations(c, &moved, &assertion_rows, &mut out).await?;
    stayed.extend(undo_attributes(c, (loser, survivor), merged_at, &moved, &mut out).await?);

    // The tombstones the merge redirected point at the entity that came back again.
    sqlx::query(AssertSqlSafe(format!(
        "UPDATE directory.{t} SET merged_into = $1 WHERE id = ANY($3) AND merged_into = $2"
    )))
    .bind(loser)
    .bind(survivor)
    .bind(&moved.graph.redirected)
    .execute(&mut *c)
    .await?;

    // The survivor gets its name and sources back only while nothing edited it since.
    let (version, name): (i64, Option<String>) = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT version, {name_column} FROM directory.{t} WHERE id = $1"
    )))
    .bind(survivor)
    .fetch_one(&mut *c)
    .await?;
    let before_name = into_entity[name_column].as_str().map(ToOwned::to_owned);
    let sources_now: Vec<String> = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT sources FROM directory.{t} WHERE id = $1"
    )))
    .bind(survivor)
    .fetch_one(&mut *c)
    .await?;
    let sources_before = {
        let mut v = moved.into_sources_before.clone();
        v.sort();
        v
    };
    let asserted = asserted_sources(&mut *c, survivor).await?;
    let (new_name, new_sources) = if version == moved.versions.into_after {
        // What a plugin adds does not count as an edit of the record (its version stays), so the
        // plugins that came or went since the merge are read from the rows.
        let mut sources: Vec<String> = sources_before
            .iter()
            .filter(|s| sources_now.contains(s))
            .chain(&asserted)
            .cloned()
            .collect();
        sources.sort();
        sources.dedup();
        (before_name.clone(), sources)
    } else {
        // Keep the fields; drop only the sources nothing of the survivor asserts and that came
        // from the loser alone.
        let from_sources = text_list(&from_entity["sources"]);
        let mut keep: Vec<String> = sources_now
            .iter()
            .filter(|s| {
                !(from_sources.contains(s) && !sources_before.contains(s) && !asserted.contains(s))
            })
            .cloned()
            .collect();
        keep.sort();
        keep.dedup();
        if name != before_name {
            out.0.push(kept_field(name_column));
        }
        (name.clone(), keep)
    };
    if version != moved.versions.into_after && new_sources != sources_before {
        out.0.push(kept_field("sources"));
    }
    sqlx::query(AssertSqlSafe(format!(
        "UPDATE directory.{t} SET {name_column} = {}, sources = $3, version = version + 1, \
         updated_at = now(), updated_by = $4, updated_via = $5 WHERE id = $1",
        if kind == EntityKind::Organization {
            "COALESCE($2, name)"
        } else {
            "$2"
        }
    )))
    .bind(survivor)
    .bind(&new_name)
    .bind(&new_sources)
    .bind(actor)
    .bind(&actor_json)
    .execute(&mut *c)
    .await?;

    // The entity that came back.
    sqlx::query(AssertSqlSafe(format!(
        "UPDATE directory.{t} SET status = $2, {name_column} = $3, sources = $4, \
         merged_into = NULL, version = version + 1, updated_at = now(), updated_by = $5, \
         updated_via = $6 WHERE id = $1"
    )))
    .bind(loser)
    .bind(from_status)
    .bind(from_entity[name_column].as_str())
    .bind(text_list(&from_entity["sources"]))
    .bind(actor)
    .bind(&actor_json)
    .execute(&mut *c)
    .await?;
    stayed.sort();
    stayed.dedup();
    for plugin in &stayed {
        drop_source(c, who, loser, plugin).await?;
    }

    who.touch(loser);
    who.touch(survivor);
    let relations: Vec<Uuid> = moved.relation_map.iter().map(|m| m.from).collect();
    touch_ends(&mut *c, who, &relations).await?;

    // The graph.
    let outcome = graph
        .unmerge(
            tx,
            &Unmerge {
                loser,
                winner: survivor,
                trail: &moved.graph,
                undo_until,
            },
        )
        .await
        .map_err(|e| match e {
            GraphError::UnmergeWindowClosed => {
                Fail::Dir(DirectoryError::Refused("unmerge_window_closed".to_owned()))
            }
            GraphError::UnmergeConflict(_) => {
                Fail::Dir(DirectoryError::Refused("unmerge_conflict".to_owned()))
            }
            other => Fail::Graph(other),
        })?;
    for id in &outcome.kept_links {
        let reason = if outcome.kept_deleted.contains(id) {
            DELETED
        } else {
            CHANGED
        };
        out.0.push(kept("graph_link", *id, reason));
    }
    out.1.graph_links =
        i64::try_from(outcome.restored_links.len() + outcome.recreated_links.len()).unwrap_or(0);
    out.1.aliases = i64::try_from(outcome.aliases.len()).unwrap_or(0);

    let c: &mut PgConnection = tx;
    let from = about(c, loser).await?;
    let into = about(c, survivor).await?;
    let (Some(from), Some(into)) = (from, into) else {
        return Err(Fail::Dir(DirectoryError::NotFound));
    };
    let done = UnmergeDone {
        merge_record: record,
        from_ref: from.reference.clone(),
        into_ref: into.reference.clone(),
        kept: out.0,
        restored: out.1,
    };
    sqlx::query(
        "UPDATE directory.merge_record SET undone_at = now(), undone_by = $2, undo_result = $3 \
         WHERE id = $1",
    )
    .bind(record)
    .bind(actor)
    .bind(
        serde_json::to_value(&done)
            .map_err(|_| Fail::Dir(DirectoryError::Internal("result".to_owned())))?,
    )
    .execute(&mut *c)
    .await?;
    if who.emit {
        who.push_about(
            draft(
                match kind {
                    EntityKind::Person => "directory.person.unmerged",
                    EntityKind::Organization => "directory.organization.unmerged",
                },
                &into,
                &EntityUnmergedV1 {
                    from_id: loser,
                    from_ref: done.from_ref.clone(),
                    into_id: survivor,
                    into_ref: done.into_ref.clone(),
                    merge_record_id: record,
                    source_plugin: who.source.to_owned(),
                },
            ),
            [loser, survivor],
        );
    }
    Ok(done)
}
