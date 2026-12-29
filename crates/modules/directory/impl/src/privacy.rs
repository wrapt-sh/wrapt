//! The Directory's C15 handler and registry entry (ADR-0126 section 10, ADR-0019).
//!
//! The handler acts in every plugin state: it opens the Directory's own transactions, never the
//! delegated scope, so neither the plugin gate nor the purge fence applies to it (a failed purge
//! leaves personal data erasable). It finds a subject's people by the email identifiers and the
//! person references the request carries (following merges both ways), exports each person with
//! its identifiers and the plugin that asserted every one, and erases by marking the entity
//! `erased` and dropping its values, the same operation the CRM's own erasure runs through the
//! write handle (idempotent: a second run finds nothing).
//!
//! The Directory's one retention rule is the 90 days of the merge snapshots it copied, enforced in
//! `expire` by the privacy sweeper. [`DirectorySubjectResolver`] is the `expand` seam: it is implemented
//! and tested here, and the composition root does not register it, because it would add the
//! person references of every Directory person to every subject (ADR-0126 "As built").

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_core::{Ctx, HasErrorCode};
use wrapt_db::{Db, Tx};
use wrapt_directory_api::MODULE;
use wrapt_graph::GraphError;
use wrapt_identifiers::normalize_email;
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Retention, RetentionRule, RowAcl, RowVisibility,
    SubjectIdentifiers, SubjectResolver,
};

use crate::SCHEMA;

/// The retention rule of the merge snapshots (the CRM's `crm.merge_record` rule is 90 days too).
pub const MERGE_RECORD_RULE: &str = "directory.merge_record";

/// The retention rule of trashed people: after a plugin deleted a person no other plugin asserts,
/// the Directory keeps the person this long (ADR-0126 section 10). The CRM's own rule
/// (`crm.person_trash`) purges the CRM's legacy rows on the same horizon.
pub const PERSON_TRASH_RULE: &str = "directory.person_trash";

/// The C15 handler of the Directory.
#[derive(Debug, Clone)]
pub struct DirectoryPrivacyHandler {
    db: Db,
    graph: Option<wrapt_graph::Graph>,
    /// Days a trashed person stays before the sweeper purges them; 0 keeps them.
    person_trash_days: u32,
}

impl DirectoryPrivacyHandler {
    /// A handler over the platform's database handle.
    #[must_use]
    pub fn new(db: Db) -> Self {
        Self {
            db,
            graph: None,
            person_trash_days: 0,
        }
    }

    /// The same handler with the graph handle the person trash rule needs to purge the graph
    /// entities of the people it deletes.
    #[must_use]
    pub fn with_graph(mut self, graph: wrapt_graph::Graph) -> Self {
        self.graph = Some(graph);
        self
    }

    /// The days a trashed person stays before the sweeper purges them with their graph entity and
    /// Directory rows (`[retention] crm_person_trash_days`, the CRM's 30); 0 keeps them.
    #[must_use]
    pub fn with_person_trash_days(mut self, days: u32) -> Self {
        self.person_trash_days = days;
        self
    }

    async fn begin(&self, cx: &Ctx) -> Result<Tx, PrivacyError> {
        Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| db_failure(&e))
    }
}

fn db_failure(error: &wrapt_db::DbError) -> PrivacyError {
    PrivacyError::Unavailable(error.error_code().as_str().to_owned())
}

fn sql_failure(error: sqlx::Error) -> PrivacyError {
    db_failure(&wrapt_db::DbError::from_sqlx(error))
}

/// Handlers act for the system only.
fn system(cx: &PrivacyCtx) -> Result<(), PrivacyError> {
    if cx.ctx.principal().is_system() {
        Ok(())
    } else {
        Err(PrivacyError::Forbidden)
    }
}

/// The addresses (as typed and normalised), their keys and the person numbers a subject names.
struct Keys {
    emails: Vec<String>,
    match_keys: Vec<String>,
    numbers: Vec<i64>,
}

impl Keys {
    fn of(s: &SubjectIdentifiers) -> Option<Self> {
        let mut emails = BTreeSet::new();
        let mut match_keys = BTreeSet::new();
        for email in &s.emails {
            let lower = email.trim().to_lowercase();
            if lower.is_empty() {
                continue;
            }
            match normalize_email(&lower) {
                Ok(n) => {
                    emails.insert(n.email);
                    match_keys.insert(n.match_key);
                }
                Err(_) => {
                    emails.insert(lower);
                }
            }
        }
        let numbers: BTreeSet<i64> = s
            .person_refs
            .iter()
            .filter_map(|r| {
                let number = r
                    .trim()
                    .strip_prefix("P-")
                    .or_else(|| r.trim().strip_prefix("p-"))?;
                number.parse().ok()
            })
            .collect();
        if emails.is_empty() && numbers.is_empty() {
            return None;
        }
        Some(Self {
            emails: emails.into_iter().collect(),
            match_keys: match_keys.into_iter().collect(),
            numbers: numbers.into_iter().collect(),
        })
    }
}

/// The people the keys name and every person linked to them by a merge, either way.
async fn merged_closure(c: &mut PgConnection, keys: &Keys) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut ids: BTreeSet<Uuid> = BTreeSet::new();
    ids.extend(
        sqlx::query_scalar::<_, Uuid>(
            "SELECT DISTINCT entity_id FROM directory.identifier WHERE kind = 'email' \
             AND (value_norm = ANY($1) OR match_key = ANY($2))",
        )
        .bind(&keys.emails)
        .bind(&keys.match_keys)
        .fetch_all(&mut *c)
        .await?,
    );
    ids.extend(
        sqlx::query_scalar::<_, Uuid>("SELECT id FROM directory.person WHERE number = ANY($1)")
            .bind(&keys.numbers)
            .fetch_all(&mut *c)
            .await?,
    );
    loop {
        let known: Vec<Uuid> = ids.iter().copied().collect();
        let more: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM directory.person WHERE merged_into = ANY($1) \
             UNION SELECT merged_into FROM directory.person \
             WHERE id = ANY($1) AND merged_into IS NOT NULL",
        )
        .bind(&known)
        .fetch_all(&mut *c)
        .await?;
        let before = ids.len();
        ids.extend(more);
        if ids.len() == before {
            break;
        }
    }
    Ok(ids.into_iter().collect())
}

/// The people of the subject that still hold values: an erased person has nothing left to find.
async fn people(c: &mut PgConnection, s: &SubjectIdentifiers) -> Result<Vec<Uuid>, sqlx::Error> {
    let Some(keys) = Keys::of(s) else {
        return Ok(Vec::new());
    };
    let ids = merged_closure(&mut *c, &keys).await?;
    if ids.is_empty() {
        return Ok(ids);
    }
    sqlx::query_scalar(
        "SELECT id FROM directory.person WHERE id = ANY($1) AND status <> 'erased' ORDER BY number",
    )
    .bind(&ids)
    .fetch_all(c)
    .await
}

/// What the Directory holds about `people`, by store; stores with nothing are left out.
async fn counts(
    c: &mut PgConnection,
    people: &[Uuid],
) -> Result<Vec<(&'static str, u64)>, sqlx::Error> {
    let mut out = vec![(
        "directory.person",
        u64::try_from(people.len()).unwrap_or(u64::MAX),
    )];
    for (store, sql) in [
        (
            "directory.identifier",
            "SELECT count(*) FROM directory.identifier WHERE entity_id = ANY($1)",
        ),
        (
            "directory.identifier_assertion",
            "SELECT count(*) FROM directory.identifier_assertion a \
             JOIN directory.identifier i ON i.id = a.identifier_id WHERE i.entity_id = ANY($1)",
        ),
        (
            "directory.relation",
            "SELECT count(*) FROM directory.relation WHERE from_id = ANY($1) OR to_id = ANY($1)",
        ),
        (
            "directory.relation_assertion",
            "SELECT count(*) FROM directory.relation_assertion a \
             JOIN directory.relation r ON r.id = a.relation_id \
             WHERE r.from_id = ANY($1) OR r.to_id = ANY($1)",
        ),
        (
            "directory.attribute",
            "SELECT count(*) FROM directory.attribute WHERE entity_id = ANY($1)",
        ),
        (
            "directory.merge_record",
            "SELECT count(*) FROM directory.merge_record WHERE from_id = ANY($1) OR into_id = ANY($1)",
        ),
    ] {
        let n: i64 = sqlx::query_scalar(sql)
            .bind(people)
            .fetch_one(&mut *c)
            .await?;
        out.push((store, u64::try_from(n).unwrap_or(0)));
    }
    out.retain(|(_, n)| *n > 0);
    Ok(out)
}

fn classes(data_class: Option<&str>) -> Vec<DataClass> {
    data_class
        .and_then(|c| c.parse::<DataClass>().ok())
        .map_or_else(|| vec![DataClass::CrmPii], |c| vec![c])
}

#[async_trait]
impl PrivacyHandler for DirectoryPrivacyHandler {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        system(cx)?;
        let mut tx = self.begin(&cx.ctx).await?;
        let ids = people(&mut tx, s).await.map_err(sql_failure)?;
        let found = counts(&mut tx, &ids).await.map_err(sql_failure)?;
        tx.rollback().await.map_err(|e| db_failure(&e))?;
        Ok(found
            .into_iter()
            .map(|(store, count)| Finding {
                store: store.to_owned(),
                relation: "person".to_owned(),
                count,
            })
            .collect())
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        system(cx)?;
        let mut bundle = ExportBundle::new(MODULE);
        let mut tx = self.begin(&cx.ctx).await?;
        let ids = people(&mut tx, s).await.map_err(sql_failure)?;
        if ids.is_empty() {
            tx.rollback().await.map_err(|e| db_failure(&e))?;
            return Ok(bundle);
        }
        // Each person with the access rules of its own row; its identifiers, relations and
        // merges carry the person's rules.
        let rows = sqlx::query(
            "SELECT id, visibility, acl_principals, data_class, \
             jsonb_build_object('id', id, 'number', number, 'project_id', project_id, \
               'display_name', display_name, 'status', status, 'merged_into', merged_into, \
               'sources', sources, 'created_at', created_at, 'updated_at', updated_at) AS data \
             FROM directory.person WHERE id = ANY($1) ORDER BY number",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_failure)?;
        let mut acls: HashMap<Uuid, RowAcl> = HashMap::new();
        let mut people_rows = Vec::new();
        for row in &rows {
            let id: Uuid = row.try_get("id").map_err(sql_failure)?;
            let visibility: String = row.try_get("visibility").map_err(sql_failure)?;
            let data_class: Option<String> = row.try_get("data_class").map_err(sql_failure)?;
            let acl = RowAcl {
                visibility: if visibility == "restricted" {
                    RowVisibility::Restricted
                } else {
                    RowVisibility::Org
                },
                principals: row.try_get("acl_principals").map_err(sql_failure)?,
                data_classes: classes(data_class.as_deref()),
                entity_id: None,
            };
            people_rows.push(ExportRow {
                acl: Some(acl.clone()),
                data: row.try_get("data").map_err(sql_failure)?,
            });
            acls.insert(id, acl);
        }
        bundle.sections.push(ExportSection {
            store: "directory.person".to_owned(),
            rows: people_rows,
        });

        // Identifiers with the plugins that asserted them (and no other plugin's facets).
        let rows = sqlx::query(
            "SELECT i.entity_id, jsonb_build_object('kind', i.kind, 'value', i.value_norm, \
               'is_primary', i.is_primary, 'valid_from', i.valid_from, 'valid_to', i.valid_to, \
               'person', i.entity_id, \
               'sources', COALESCE(to_jsonb(array_agg(DISTINCT a.source_plugin) \
                 FILTER (WHERE a.source_plugin IS NOT NULL)), '[]'::jsonb)) AS data, \
               array_agg(DISTINCT a.data_class) FILTER (WHERE i.kind LIKE '%.%') AS classes \
             FROM directory.identifier i \
             LEFT JOIN directory.identifier_assertion a ON a.identifier_id = i.id \
             WHERE i.entity_id = ANY($1) GROUP BY i.id ORDER BY i.entity_id, i.kind, i.value_norm",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_failure)?;
        push(&mut bundle, "directory.identifier", &rows, &acls)?;

        let rows = sqlx::query(
            "SELECT r.from_id AS entity_id, jsonb_build_object('kind', r.kind, 'from', r.from_id, \
               'to', r.to_id, 'valid_from', r.valid_from, 'valid_to', r.valid_to, \
               'sources', COALESCE(to_jsonb(array_agg(DISTINCT a.source_plugin) \
                 FILTER (WHERE a.source_plugin IS NOT NULL)), '[]'::jsonb)) AS data \
             FROM directory.relation r \
             LEFT JOIN directory.relation_assertion a ON a.relation_id = r.id \
             WHERE r.from_id = ANY($1) OR r.to_id = ANY($1) GROUP BY r.id ORDER BY r.id",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_failure)?;
        push(&mut bundle, "directory.relation", &rows, &acls)?;

        // The fields plugins added, with their values: a plugin that runs as its own service has
        // no handler, and the Directory's row is the only copy.
        let rows = sqlx::query(
            "SELECT entity_id, jsonb_build_object('key', key, 'value', value, \
               'source', source_plugin, 'valid_from', valid_from, 'valid_to', valid_to) AS data, \
               ARRAY[data_class] AS classes \
             FROM directory.attribute WHERE entity_id = ANY($1) ORDER BY entity_id, key",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_failure)?;
        push(&mut bundle, "directory.attribute", &rows, &acls)?;

        // A merge names the two people and when; its snapshot is not exported.
        let rows = sqlx::query(
            "SELECT CASE WHEN from_id = ANY($1) THEN from_id ELSE into_id END AS entity_id, \
               jsonb_build_object('entity', entity, 'from', from_id, \
               'into', into_id, 'at', at) AS data \
             FROM directory.merge_record WHERE from_id = ANY($1) OR into_id = ANY($1) \
             ORDER BY at, id",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_failure)?;
        push(&mut bundle, "directory.merge_record", &rows, &acls)?;
        tx.rollback().await.map_err(|e| db_failure(&e))?;
        Ok(bundle)
    }

    /// Erases the people the subject names in one transaction. It takes
    /// [`MERGE_ERASURE_LOCK`] exclusively as its first statement, so no merge or purge
    /// transaction runs beside it (a purge in flight makes it wait, and the reverse), and it
    /// runs the whole transaction again on a deadlock or serialization failure, at most
    /// `RetryPolicy::default().max_attempts` times. All or nothing either way.
    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        _mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        system(cx)?;
        let before = wrapt_db::retry_tx(
            &self.db,
            SCHEMA,
            &cx.ctx,
            &wrapt_db::RetryPolicy::default(),
            |tx| {
                let subject = s.clone();
                Box::pin(async move { erase_in(tx, &subject).await })
            },
        )
        .await
        .map_err(|e| db_failure(&e))?;
        let mut report = EraseReport::new();
        for (store, count) in before {
            let action = match store {
                "directory.person" => EraseAction::Pseudonymized,
                "directory.merge_record" => EraseAction::Redacted,
                "directory.relation" | "directory.relation_assertion" => EraseAction::Retained {
                    reason: "links between ids only, with no personal value".to_owned(),
                },
                _ => EraseAction::Deleted,
            };
            report.add(store, action, count);
        }
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        // Each plugin expires its own assertions (ADR-0126 section 10); the Directory expires
        // the merge snapshots it copied, 90 days after the merge itself like the CRM's record.
        // It runs in every plugin state (its own transaction, no gate), skipping what a legal
        // hold covers.
        system(cx)?;
        let mut report = ExpireReport::new();
        if let Some(before) = cutoffs.cutoff(MERGE_RECORD_RULE) {
            let held: Vec<Uuid> = cutoffs.holds.ids().collect();
            let mut tx = self.begin(&cx.ctx).await?;
            let deleted = sqlx::query(
                "DELETE FROM directory.merge_record WHERE at < $1 \
                 AND NOT (from_id = ANY($2) OR into_id = ANY($2))",
            )
            .bind(before)
            .bind(&held)
            .execute(&mut *tx)
            .await
            .map_err(sql_failure)?
            .rows_affected();
            tx.commit().await.map_err(|e| db_failure(&e))?;
            report.add(MERGE_RECORD_RULE, "directory.merge_record", deleted);
        }
        if let Some(before) = cutoffs.cutoff(PERSON_TRASH_RULE) {
            let held: Vec<Uuid> = cutoffs.holds.ids().collect();
            let purged = self.purge_person_trash(&cx.ctx, before, &held).await?;
            report.add(PERSON_TRASH_RULE, "directory.person", purged);
        }
        Ok(report)
    }
}

/// One attempt of [`DirectoryPrivacyHandler::erase`]: the exclusive erasure lock first, then the
/// erasure of the people the subject names. Returns what was there before, per store (empty when
/// the subject names nobody).
async fn erase_in(
    tx: &mut Tx,
    s: &SubjectIdentifiers,
) -> Result<Vec<(&'static str, u64)>, wrapt_db::DbError> {
    let sql = wrapt_db::DbError::from_sqlx;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(wrapt_directory_api::MERGE_ERASURE_LOCK)
        .execute(&mut **tx)
        .await
        .map_err(sql)?;
    let ids = people(tx, s).await.map_err(sql)?;
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let before = counts(tx, &ids).await.map_err(sql)?;
    for id in &ids {
        crate::writes::erase_values(tx, *id).await.map_err(sql)?;
    }
    Ok(before)
}

/// Trashed people past the cutoff (`$1`) that no hold covers (`$2` the held ids): not held, no
/// merged-away record held, and no relation, ended ones included, to a held organization or one
/// merged into a held organization's record.
const ELIGIBLE: &str = "p.status = 'trashed' AND p.deleted_at < $1 AND NOT (p.id = ANY($2)) \
     AND NOT EXISTS (SELECT 1 FROM directory.person l WHERE l.merged_into = p.id AND l.id = ANY($2)) \
     AND NOT EXISTS (SELECT 1 FROM directory.relation r \
         WHERE (r.from_id = p.id OR r.from_id IN (SELECT m.id FROM directory.person m WHERE m.merged_into = p.id)) \
           AND (r.to_id = ANY($2) \
                OR EXISTS (SELECT 1 FROM directory.organization h \
                           WHERE h.merged_into = r.to_id AND h.id = ANY($2))))";

/// People read per page.
const PAGE: i64 = 200;

impl DirectoryPrivacyHandler {
    /// Purges the trashed people (see [`PERSON_TRASH_RULE`]): the graph entity of each (and the
    /// erasure of those merged into them), their identifiers, relations, attributes, merge records
    /// and rows. A person who was restored, held or purged meanwhile is skipped. Returns how many
    /// people went.
    async fn purge_person_trash(
        &self,
        cx: &Ctx,
        before: wrapt_core::Timestamp,
        held: &[Uuid],
    ) -> Result<u64, PrivacyError> {
        let page_sql = format!(
            "SELECT p.id FROM directory.person p WHERE p.id > $3 AND {ELIGIBLE} ORDER BY p.id LIMIT $4"
        );
        let check_sql = format!(
            "SELECT EXISTS (SELECT 1 FROM directory.person p WHERE p.id = $3 AND {ELIGIBLE})"
        );
        let (mut purged, mut after) = (0, Uuid::nil());
        loop {
            let mut tx = self.begin(cx).await?;
            let ids: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(page_sql.clone()))
                .bind(before)
                .bind(held)
                .bind(after)
                .bind(PAGE)
                .fetch_all(&mut *tx)
                .await
                .map_err(sql_failure)?;
            tx.rollback().await.map_err(|e| db_failure(&e))?;
            let Some(last) = ids.last().copied() else {
                return Ok(purged);
            };
            for id in ids {
                let mut tx = self.begin(cx).await?;
                // Lock first, then check: a restore, a merge or a plugin that asserts the person
                // again waits for this transaction or has committed before the check.
                let locked: Option<Uuid> =
                    sqlx::query_scalar("SELECT id FROM directory.person WHERE id = $1 FOR UPDATE")
                        .bind(id)
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(sql_failure)?;
                let eligible: bool = if locked.is_some() {
                    sqlx::query_scalar(sqlx::AssertSqlSafe(check_sql.clone()))
                        .bind(before)
                        .bind(held)
                        .bind(id)
                        .fetch_one(&mut *tx)
                        .await
                        .map_err(sql_failure)?
                } else {
                    false
                };
                if !eligible {
                    tx.rollback().await.map_err(|e| db_failure(&e))?;
                    continue;
                }
                self.purge_one(&mut tx, id).await?;
                tx.commit().await.map_err(|e| db_failure(&e))?;
                purged += 1;
            }
            after = last;
        }
    }

    async fn purge_one(&self, tx: &mut Tx, id: Uuid) -> Result<(), PrivacyError> {
        let losers: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, status FROM directory.person WHERE merged_into = $1 ORDER BY id FOR UPDATE",
        )
        .bind(id)
        .fetch_all(&mut **tx)
        .await
        .map_err(sql_failure)?;
        let live: Vec<Uuid> = losers
            .iter()
            .filter(|(_, status)| status != "erased")
            .map(|(l, _)| *l)
            .collect();
        if let Some(graph) = &self.graph {
            // Deleted goes to purged; active or archived is deleted first. Anything else (no
            // entity, erased, purged) has nothing left to take.
            match graph.delete(tx, id).await {
                Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
                Err(e) => return Err(graph_failure(&e)),
            }
            match graph.purge(tx, id).await {
                Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
                Err(e) => return Err(graph_failure(&e)),
            }
            for loser in &live {
                match graph.erase(tx, *loser).await {
                    Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
                    Err(e) => return Err(graph_failure(&e)),
                }
            }
        }
        let mut ids = vec![id];
        ids.extend(live);
        let failed =
            |_| PrivacyError::Unavailable("a directory row could not be deleted".to_owned());
        let others = crate::writes::delete_entity_rows(tx, &ids)
            .await
            .map_err(failed)?;
        if let Some(graph) = &self.graph {
            crate::openers::align(graph, tx, &others)
                .await
                .map_err(failed)?;
        }
        Ok(())
    }
}

fn graph_failure(error: &GraphError) -> PrivacyError {
    PrivacyError::Unavailable(error.error_code().as_str().to_owned())
}

/// Adds a section of `rows` to the bundle, each row with the ACL of its person.
fn push(
    bundle: &mut ExportBundle,
    store: &str,
    rows: &[PgRow],
    acls: &HashMap<Uuid, RowAcl>,
) -> Result<(), PrivacyError> {
    let mut out = Vec::new();
    for row in rows {
        let entity: Uuid = row.try_get("entity_id").map_err(sql_failure)?;
        let data: Value = row.try_get("data").map_err(sql_failure)?;
        let mut acl = acls.get(&entity).cloned();
        // The classes of a value a plugin added, where the statement reads them.
        let classes: Option<Vec<Option<String>>> = match row.try_get("classes") {
            Err(sqlx::Error::ColumnNotFound(_)) => None,
            read => read.map_err(sql_failure)?,
        };
        if let Some(acl) = &mut acl {
            for class in classes.into_iter().flatten().flatten() {
                if let Ok(class) = class.parse::<DataClass>()
                    && !acl.data_classes.contains(&class)
                {
                    acl.data_classes.push(class);
                }
            }
        }
        out.push(ExportRow { acl, data });
    }
    if !out.is_empty() {
        bundle.sections.push(ExportSection {
            store: store.to_owned(),
            rows: out,
        });
    }
    Ok(())
}

/// Completes a subject from the Directory: the references (`P-n`) and addresses of the people
/// its emails and references name, merges included. Implemented and tested, not registered:
/// the references it adds would reach every handler and every tombstone of every request.
#[derive(Debug, Clone)]
pub struct DirectorySubjectResolver {
    db: Db,
}

impl DirectorySubjectResolver {
    /// A resolver over the platform's database handle.
    #[must_use]
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

#[async_trait]
impl SubjectResolver for DirectorySubjectResolver {
    async fn resolve(&self, cx: &Ctx, s: &mut SubjectIdentifiers) -> Result<(), PrivacyError> {
        let Some(keys) = Keys::of(s) else {
            return Ok(());
        };
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| db_failure(&e))?;
        let ids = merged_closure(&mut tx, &keys).await.map_err(sql_failure)?;
        let numbers: Vec<i64> = sqlx::query_scalar(
            "SELECT number FROM directory.person WHERE id = ANY($1) ORDER BY number",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_failure)?;
        let emails: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT value_norm FROM directory.identifier \
             WHERE kind = 'email' AND entity_id = ANY($1) ORDER BY 1",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_failure)?;
        tx.rollback().await.map_err(|e| db_failure(&e))?;
        s.person_refs
            .extend(numbers.iter().map(|n| format!("P-{n}")));
        s.emails.extend(emails);
        *s = s.normalized();
        Ok(())
    }
}

/// The entry for the Directory's tables: every table is covered exactly once.
#[must_use]
pub fn privacy_entry(handler: DirectoryPrivacyHandler) -> PrivacyEntry {
    let person_trash = match handler.person_trash_days {
        0 => Retention::Indefinite,
        days => Retention::Days(days),
    };
    let handler: Arc<dyn PrivacyHandler> = Arc::new(handler);
    PrivacyEntry::new(MODULE)
        .category(CategoryUse::new(
            Category::Contact,
            "Know the external people and organizations the company works with: names, \
             identifiers, relations and where each value came from",
            LegalBasis::LegitimateInterest,
            &[
                "directory.person",
                "directory.organization",
                "directory.account",
                "directory.identifier",
                "directory.identifier_assertion",
                "directory.relation",
                "directory.relation_assertion",
                "directory.merge_record",
                "directory.decision",
                "directory.match_override",
            ],
        ))
        .category(CategoryUse::new(
            Category::AnalyticsIdentified,
            "Join people to the visitors and accounts the analytics plugins identify: \
             attributes the plugins assert about a person",
            LegalBasis::LegitimateInterest,
            &["directory.attribute"],
        ))
        .rule(RetentionRule::new(
            MERGE_RECORD_RULE,
            Category::Contact,
            "snapshots of merged people and companies, 90 days from the merge",
            Retention::Days(90),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            PERSON_TRASH_RULE,
            Category::Contact,
            "people in the trash, after the last plugin that asserted them deleted them, with \
             their identifiers and relations",
            person_trash,
            Enforcement::Sweeper,
        ))
        .not_personal(&[
            "directory.purge_fence",
            "directory.domain_rule",
            "directory.creation_source",
            "directory.creation_backfill",
            "directory.sync_state",
        ])
        .handler(handler)
}
