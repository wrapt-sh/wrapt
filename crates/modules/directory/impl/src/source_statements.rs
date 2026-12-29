//! What the creation sources wrote about people, and its end (ADR-0126 section 10).
//!
//! A plugin ends its own statements under its own rule. What a source wrote follows from data the
//! plugin keeps for a limited time, so every such statement carries the source in its evidence
//! ([`MARK`]): the plugin lists them ([`after`]) and ends those whose data is gone ([`end`]). The
//! statements of its other rules carry no mark and stay.
//!
//! An ended statement is deleted, not closed: an address, its evidence and the place it came from
//! must not outlive the data. The record stays, also with nothing left to support it: a person
//! decides about it.

use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgConnection, Row};
use uuid::Uuid;
use wrapt_directory_api::{DirectoryError, RelationRetractedV1, SourceStatement};
use wrapt_plugin_sdk::directory::CreationSource;

use crate::extensions::drop_source;
use crate::legacy;
use crate::writes::{Done, Fail, Subject, Who, about, draft, identifier_retracted};

/// The key of the evidence that names the creation source.
const MARK: &str = "creation_source";

/// What `source` keeps with a statement: `evidence`, and that it is the source's.
pub(crate) fn marked(source: &CreationSource, evidence: &Value) -> Done<Value> {
    let Value::Object(mut kept) = evidence.clone() else {
        return Err(Fail::Dir(DirectoryError::Invalid(
            "the evidence of a source is not an object".to_owned(),
        )));
    };
    kept.insert(MARK.to_owned(), json!(source.id));
    Ok(Value::Object(kept))
}

/// The mark of `evidence` alone: what a statement that follows from the marked one keeps.
pub(crate) fn mark_of(evidence: &Value) -> Value {
    evidence
        .get(MARK)
        .map_or_else(|| json!({}), |source| json!({ MARK: source }))
}

/// The evidence of what a creation source of the plugin says about the address, if one does.
pub(crate) async fn of_address(
    c: &mut PgConnection,
    who: &Who<'_>,
    project: Uuid,
    address: &str,
) -> Done<Option<Value>> {
    Ok(sqlx::query_scalar(
        "SELECT a.evidence FROM directory.identifier i \
         JOIN directory.identifier_assertion a ON a.identifier_id = i.id \
         WHERE i.project_id = $1 AND i.kind = 'email' AND i.value_norm = $2 \
           AND i.valid_to IS NULL AND a.source_plugin = $3 AND a.valid_to IS NULL \
           AND a.evidence ? 'creation_source'",
    )
    .bind(project)
    .bind(address)
    .bind(who.source)
    .fetch_optional(c)
    .await?)
}

/// See [`DirectoryWrites::source_statements_after`](wrapt_directory_api::DirectoryWrites::source_statements_after).
pub(crate) async fn after(
    c: &mut PgConnection,
    who: &Who<'_>,
    after: Option<Uuid>,
    limit: i64,
) -> Done<Vec<SourceStatement>> {
    let (ids, addresses): (Vec<Uuid>, Vec<Uuid>) = sqlx::query_as::<_, (Uuid, Uuid)>(
        "SELECT id, identifier_id FROM directory.identifier_assertion \
         WHERE source_plugin = $1 AND evidence ? 'creation_source' \
           AND ($2::uuid IS NULL OR id > $2) ORDER BY id LIMIT $3",
    )
    .bind(who.source)
    .bind(after)
    .bind(limit)
    .fetch_all(&mut *c)
    .await?
    .into_iter()
    .unzip();
    // As every writer: first the address, then what is said about it.
    sqlx::query("SELECT id FROM directory.identifier WHERE id = ANY($1) ORDER BY id FOR UPDATE")
        .bind(&addresses)
        .execute(&mut *c)
        .await?;
    let rows: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT a.id, i.entity_id, i.value_norm FROM directory.identifier_assertion a \
         JOIN directory.identifier i ON i.id = a.identifier_id \
         WHERE a.id = ANY($1) AND a.evidence ? 'creation_source' ORDER BY a.id FOR UPDATE OF a",
    )
    .bind(&ids)
    .fetch_all(c)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, person, address)| SourceStatement {
            id,
            person,
            address,
        })
        .collect())
}

/// Deletes the address or the relation when nobody ever said anything else about it, and closes
/// it when nobody says so now. Answers whether it is over.
async fn settle(c: &mut PgConnection, kind: Subject, id: Uuid) -> Done<bool> {
    let (table, column) = (kind.table(), kind.column());
    let owner = match kind {
        Subject::Identifier => "identifier",
        Subject::Relation => "relation",
    };
    let deleted = sqlx::query(AssertSqlSafe(format!(
        "DELETE FROM directory.{owner} WHERE id = $1 \
         AND NOT EXISTS (SELECT 1 FROM directory.{table} WHERE {column} = $1)"
    )))
    .bind(id)
    .execute(&mut *c)
    .await?;
    let closed = sqlx::query(AssertSqlSafe(format!(
        "UPDATE directory.{owner} SET valid_to = now() WHERE id = $1 AND valid_to IS NULL \
         AND NOT EXISTS (SELECT 1 FROM directory.{table} WHERE {column} = $1 AND valid_to IS NULL)"
    )))
    .bind(id)
    .execute(c)
    .await?;
    Ok(deleted.rows_affected() + closed.rows_affected() > 0)
}

/// See [`DirectoryWrites::end_source_statements`](wrapt_directory_api::DirectoryWrites::end_source_statements).
pub(crate) async fn end(c: &mut PgConnection, who: &Who<'_>, ids: &[Uuid]) -> Done<u64> {
    let ended: Vec<(Uuid, Uuid, Uuid, String, bool)> = sqlx::query_as(
        "DELETE FROM directory.identifier_assertion a USING directory.identifier i \
         WHERE a.id = ANY($1) AND a.source_plugin = $2 AND a.evidence ? 'creation_source' \
           AND i.id = a.identifier_id \
         RETURNING i.id, i.project_id, i.entity_id, i.value_norm, a.valid_to IS NULL",
    )
    .bind(ids)
    .bind(who.source)
    .fetch_all(&mut *c)
    .await?;
    let mut touched: Vec<Uuid> = Vec::new();
    for (id, _, person, _, current) in &ended {
        let over = settle(c, Subject::Identifier, *id).await?;
        // One that a merge or the plugin had closed was reported then.
        if *current {
            identifier_retracted(c, who, *person, "email", *id, over).await?;
        }
        touched.push(*person);
    }
    for (_, project, _, address, _) in &ended {
        legacy::forget_email(c, *project, address).await?;
    }
    touched.sort_unstable();
    touched.dedup();
    let people = touched.clone();
    end_relations(c, who, &people, &mut touched).await?;
    let addresses: Vec<&str> = ended.iter().map(|e| e.3.as_str()).collect();
    forget_in_merges(c, who, &people, &addresses).await?;
    for entity in touched {
        drop_source(c, who, entity, who.source).await?;
    }
    Ok(u64::try_from(ended.len()).unwrap_or(u64::MAX))
}

/// Where the sources of the plugin say the `people` work followed from their addresses: it ends
/// with the last of them. Adds the organizations to `touched`.
async fn end_relations(
    c: &mut PgConnection,
    who: &Who<'_>,
    people: &[Uuid],
    touched: &mut Vec<Uuid>,
) -> Done<()> {
    let ended: Vec<(Uuid, String, Uuid, Uuid, bool)> = sqlx::query_as(
        "DELETE FROM directory.relation_assertion a USING directory.relation r \
         WHERE r.from_id = ANY($1) AND a.relation_id = r.id AND a.source_plugin = $2 \
           AND a.evidence ? 'creation_source' \
           AND NOT EXISTS (SELECT 1 FROM directory.identifier i \
             JOIN directory.identifier_assertion s ON s.identifier_id = i.id \
             WHERE i.entity_id = r.from_id AND s.source_plugin = $2 \
               AND s.evidence ? 'creation_source') \
         RETURNING r.id, r.kind, r.from_id, r.to_id, a.valid_to IS NULL",
    )
    .bind(people)
    .bind(who.source)
    .fetch_all(&mut *c)
    .await?;
    for (id, kind, from, to, current) in ended {
        let over = settle(c, Subject::Relation, id).await?;
        if over {
            legacy::forget_affiliation(c, from, to).await?;
        }
        if current
            && who.emit
            && let Some(about) = about(c, from).await?
        {
            who.push_about(
                draft(
                    "directory.relation.retracted",
                    &about,
                    &RelationRetractedV1 {
                        relation_id: id,
                        kind,
                        from_id: from,
                        to_id: to,
                        source_plugin: who.source.to_owned(),
                        closed: over,
                    },
                ),
                [from, to],
            );
        }
        touched.push(to);
    }
    Ok(())
}

/// Takes the ended addresses, and the plugin where it said nothing else, out of what the merges
/// of the `people` remember. The undo of a merge works from the rows; from the copy it gives a
/// record its sources back.
async fn forget_in_merges(
    c: &mut PgConnection,
    who: &Who<'_>,
    people: &[Uuid],
    addresses: &[&str],
) -> Done<()> {
    // What the merge itself copied to the record that stayed is not that record's own.
    let says = |entity: &str| {
        let told = |owner: &str, table: &str, column: &str, on: &str| {
            format!(
                "EXISTS (SELECT 1 FROM directory.{owner} o JOIN directory.{table} a \
                   ON a.{column} = o.id WHERE {on} AND a.source_plugin = $2 \
                   AND NOT COALESCE(m.moved -> 'assertion_map', '[]') \
                     @> jsonb_build_array(jsonb_build_object('opened', a.id)))"
            )
        };
        format!(
            "({} OR {} OR EXISTS (SELECT 1 FROM directory.attribute x \
                WHERE x.entity_id = {entity} AND x.source_plugin = $2))",
            told(
                "identifier",
                "identifier_assertion",
                "identifier_id",
                &format!("o.entity_id = {entity}")
            ),
            told(
                "relation",
                "relation_assertion",
                "relation_id",
                &format!("{entity} IN (o.from_id, o.to_id)")
            ),
        )
    };
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT m.id, m.snapshot, m.moved, {} AS from_says, {} AS into_says, \
                ARRAY(SELECT i.value_norm FROM directory.identifier i \
                  WHERE i.entity_id IN (m.from_id, m.into_id) AND i.kind = 'email' \
                    AND i.value_norm = ANY($3)) AS held \
         FROM directory.merge_record m \
         WHERE m.from_id = ANY($1) OR m.into_id = ANY($1) ORDER BY m.id FOR UPDATE OF m",
        says("m.from_id"),
        says("m.into_id")
    )))
    .bind(people)
    .bind(who.source)
    .bind(addresses)
    .fetch_all(&mut *c)
    .await?;
    for row in rows {
        let mut snapshot: Value = row.try_get("snapshot")?;
        let mut moved: Value = row.try_get("moved")?;
        let before = (snapshot.clone(), moved.clone());
        let held: Vec<String> = row.try_get("held")?;
        for (side, says) in [("from", "from_says"), ("into", "into_says")] {
            if let Some(items) = list_at(&mut snapshot, &format!("/{side}/identifiers")) {
                items.retain(|i| {
                    i["kind"] != "email"
                        || !i["value_norm"].as_str().is_some_and(|value| {
                            addresses.contains(&value) && !held.iter().any(|h| h == value)
                        })
                });
            }
            if row.try_get::<bool, _>(says)? {
                continue;
            }
            let mut lists = vec![list_at(&mut snapshot, &format!("/{side}/entity/sources"))];
            if side == "into" {
                lists.push(list_at(&mut moved, "/into_sources_before"));
            }
            for sources in lists.into_iter().flatten() {
                sources.retain(|s| s.as_str() != Some(who.source));
            }
        }
        if (&snapshot, &moved) != (&before.0, &before.1) {
            sqlx::query(
                "UPDATE directory.merge_record SET snapshot = $2, moved = $3 WHERE id = $1",
            )
            .bind(row.try_get::<Uuid, _>("id")?)
            .bind(&snapshot)
            .bind(&moved)
            .execute(&mut *c)
            .await?;
        }
    }
    Ok(())
}

fn list_at<'a>(doc: &'a mut Value, path: &str) -> Option<&'a mut Vec<Value>> {
    doc.pointer_mut(path).and_then(Value::as_array_mut)
}
