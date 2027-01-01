//! `DirectoryReader`: the read side, in transactions of its own as the Directory.

use std::collections::HashMap;
use std::sync::Arc;

use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{Db, Tx};
use wrapt_directory_api::{
    AssertionRecord, DecisionRecord, DirectoryError, DirectoryReads, DomainRule, DomainRuleKind,
    EntityKind, Identifier, IdentifierKind, Lineage, MatchOverride, MergeMirror, MergeRecord,
    Organization, OrganizationStatus, OrganizationUpsert, Person, PersonStatus, PersonUpsert,
    Readiness, Relation, RelationKind, RuleSet, StandardColumns, Visibility,
};

use crate::SCHEMA;
use crate::resolver::ResolverConfig;

/// Reads from the Directory.
#[derive(Clone)]
pub struct DirectoryReader {
    pub(crate) db: Db,
    pub(crate) resolver: Option<Arc<ResolverConfig>>,
}

impl std::fmt::Debug for DirectoryReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryReader").finish_non_exhaustive()
    }
}

impl DirectoryReader {
    /// A reader over the platform's database handle. The resolver methods
    /// ([`DirectoryResolver`](wrapt_directory_api::DirectoryResolver)) answer `Unavailable` until
    /// [`with_resolver`](Self::with_resolver) gives it its configuration.
    #[must_use]
    pub fn new(db: Db) -> Self {
        Self { db, resolver: None }
    }

    /// The same reader with the resolver configured (the workspace domains, the erased-address
    /// ledgers, the module whose access rules apply).
    #[must_use]
    pub fn with_resolver(mut self, config: ResolverConfig) -> Self {
        self.resolver = Some(Arc::new(config));
        self
    }

    async fn read<T, F>(&self, cx: &Ctx, f: F) -> Result<T, DirectoryError>
    where
        F: for<'c> FnOnce(
            &'c mut PgConnection,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<T, sqlx::Error>> + Send + 'c>,
        >,
    {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| db_failure(&e))?;
        let out = f(&mut tx)
            .await
            .map_err(|e| db_failure(&wrapt_db::DbError::from_sqlx(e)))?;
        tx.rollback().await.map_err(|e| db_failure(&e))?;
        Ok(out)
    }
}

fn db_failure(error: &wrapt_db::DbError) -> DirectoryError {
    crate::writes::db_error(error)
}

fn bad(what: &str) -> sqlx::Error {
    sqlx::Error::Decode(format!("unknown stored {what}").into())
}

const STANDARD: &str = "version, visibility, acl_principals, data_class, created_at, updated_at, \
                        created_by, updated_by, created_via, updated_via, archived_at, deleted_at";

fn standard(row: &PgRow) -> Result<StandardColumns, sqlx::Error> {
    Ok(StandardColumns {
        version: row.try_get("version")?,
        visibility: Visibility::Org,
        acl_principals: row.try_get("acl_principals")?,
        data_class: row.try_get("data_class")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        created_by: row.try_get("created_by")?,
        updated_by: row.try_get("updated_by")?,
        created_via: row.try_get("created_via")?,
        updated_via: row.try_get("updated_via")?,
        archived_at: row.try_get("archived_at")?,
        deleted_at: row.try_get("deleted_at")?,
    })
    .and_then(|mut s| {
        let text: String = row.try_get("visibility")?;
        s.visibility = match text.as_str() {
            "org" => Visibility::Org,
            "restricted" => Visibility::Restricted,
            _ => return Err(bad("visibility")),
        };
        Ok(s)
    })
}

pub(crate) fn person(row: &PgRow) -> Result<Person, sqlx::Error> {
    let status: String = row.try_get("status")?;
    Ok(Person {
        row: PersonUpsert {
            id: row.try_get("id")?,
            number: row.try_get("number")?,
            project_id: row.try_get("project_id")?,
            standard: standard(row)?,
            display_name: row.try_get("display_name")?,
            status: PersonStatus::parse(&status).ok_or_else(|| bad("person status"))?,
            merged_into: row.try_get("merged_into")?,
        },
        sources: row.try_get("sources")?,
    })
}

pub(crate) fn organization(row: &PgRow) -> Result<Organization, sqlx::Error> {
    let status: String = row.try_get("status")?;
    Ok(Organization {
        row: OrganizationUpsert {
            id: row.try_get("id")?,
            number: row.try_get("number")?,
            project_id: row.try_get("project_id")?,
            standard: standard(row)?,
            name: row.try_get("name")?,
            website: row.try_get("website")?,
            status: OrganizationStatus::parse(&status).ok_or_else(|| bad("organization status"))?,
            merged_into: row.try_get("merged_into")?,
        },
        sources: row.try_get("sources")?,
    })
}

fn identifier(row: &PgRow) -> Result<Identifier, sqlx::Error> {
    Ok(Identifier {
        id: row.try_get("id")?,
        project_id: row.try_get("project_id")?,
        kind: row.try_get("kind")?,
        value: row.try_get("value_norm")?,
        entity_id: row.try_get("entity_id")?,
        is_primary: row.try_get("is_primary")?,
        valid_from: row.try_get("valid_from")?,
        valid_to: row.try_get("valid_to")?,
    })
}

fn assertion(row: &PgRow) -> Result<AssertionRecord, sqlx::Error> {
    Ok(AssertionRecord {
        subject_id: row.try_get("subject_id")?,
        source_plugin: row.try_get("source_plugin")?,
        method: row.try_get("method")?,
        confidence: row.try_get("confidence")?,
        evidence: row.try_get("evidence")?,
        asserted_by: row.try_get("asserted_by")?,
        data_class: row.try_get("data_class")?,
        valid_from: row.try_get("valid_from")?,
        valid_to: row.try_get("valid_to")?,
    })
}

pub(crate) async fn people_by_ids(
    c: &mut PgConnection,
    ids: &[Uuid],
) -> Result<Vec<Person>, sqlx::Error> {
    let sql = format!(
        "SELECT id, number, project_id, {STANDARD}, display_name, status, merged_into, sources \
         FROM directory.person WHERE id = ANY($1)"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(ids)
        .fetch_all(c)
        .await?;
    let mut by_id = HashMap::new();
    for row in &rows {
        let p = person(row)?;
        by_id.insert(p.row.id, p);
    }
    Ok(ids.iter().filter_map(|id| by_id.get(id).cloned()).collect())
}

pub(crate) async fn organizations_by_ids(
    c: &mut PgConnection,
    ids: &[Uuid],
) -> Result<Vec<Organization>, sqlx::Error> {
    let sql = format!(
        "SELECT id, number, project_id, {STANDARD}, name, website, status, merged_into, sources \
         FROM directory.organization WHERE id = ANY($1)"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(ids)
        .fetch_all(c)
        .await?;
    let mut by_id = HashMap::new();
    for row in &rows {
        let o = organization(row)?;
        by_id.insert(o.row.id, o);
    }
    Ok(ids.iter().filter_map(|id| by_id.get(id).cloned()).collect())
}

#[async_trait::async_trait]
impl DirectoryReads for DirectoryReader {
    async fn person(&self, cx: &Ctx, id: Uuid) -> Result<Option<Person>, DirectoryError> {
        self.read(cx, move |c| {
            Box::pin(async move { Ok(people_by_ids(c, &[id]).await?.into_iter().next()) })
        })
        .await
    }

    async fn people(&self, cx: &Ctx, ids: &[Uuid]) -> Result<Vec<Person>, DirectoryError> {
        let ids = ids.to_vec();
        self.read(cx, move |c| {
            Box::pin(async move { people_by_ids(c, &ids).await })
        })
        .await
    }

    async fn organization(
        &self,
        cx: &Ctx,
        id: Uuid,
    ) -> Result<Option<Organization>, DirectoryError> {
        self.read(cx, move |c| {
            Box::pin(async move { Ok(organizations_by_ids(c, &[id]).await?.into_iter().next()) })
        })
        .await
    }

    async fn organizations(
        &self,
        cx: &Ctx,
        ids: &[Uuid],
    ) -> Result<Vec<Organization>, DirectoryError> {
        let ids = ids.to_vec();
        self.read(cx, move |c| {
            Box::pin(async move { organizations_by_ids(c, &ids).await })
        })
        .await
    }

    async fn find_by_identifier(
        &self,
        cx: &Ctx,
        project_id: Uuid,
        kind: IdentifierKind,
        value: &str,
    ) -> Result<Option<Identifier>, DirectoryError> {
        let value = value.to_owned();
        self.read(cx, move |c| {
            Box::pin(async move {
                let row = sqlx::query(
                    "SELECT id, project_id, kind, value_norm, entity_id, is_primary, valid_from, \
                     valid_to FROM directory.identifier \
                     WHERE project_id = $1 AND kind = $2 AND value_norm = $3 AND valid_to IS NULL",
                )
                .bind(project_id)
                .bind(kind.as_str())
                .bind(&value)
                .fetch_optional(c)
                .await?;
                row.as_ref().map(identifier).transpose()
            })
        })
        .await
    }

    async fn lineage(&self, cx: &Ctx, entity: Uuid) -> Result<Lineage, DirectoryError> {
        self.read(cx, move |c| {
            Box::pin(async move { lineage(c, entity).await })
        })
        .await
    }

    async fn changed_since(
        &self,
        cx: &Ctx,
        after: Option<wrapt_directory_api::Watermark>,
        limit: i64,
    ) -> Result<Vec<wrapt_directory_api::Changed>, DirectoryError> {
        let limit = limit.clamp(1, 1_000);
        self.read(cx, move |c| {
            Box::pin(async move {
                let (at, id) = after.map_or((None, None), |w| (Some(w.updated_at), Some(w.id)));
                let mut out = Vec::new();
                for kind in ["person", "organization"] {
                    let ids: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                        "SELECT id FROM directory.{kind} \
                         WHERE $1::timestamptz IS NULL OR (updated_at, id) > ($1, $2) \
                         ORDER BY updated_at, id LIMIT $3"
                    )))
                    .bind(at)
                    .bind(id)
                    .bind(limit)
                    .fetch_all(&mut *c)
                    .await?;
                    if kind == "person" {
                        out.extend(
                            people_by_ids(c, &ids)
                                .await?
                                .into_iter()
                                .map(wrapt_directory_api::Changed::Person),
                        );
                    } else {
                        out.extend(
                            organizations_by_ids(c, &ids)
                                .await?
                                .into_iter()
                                .map(wrapt_directory_api::Changed::Organization),
                        );
                    }
                }
                out.sort_by_key(|row| {
                    let w = row.watermark();
                    (w.updated_at, w.id)
                });
                out.truncate(usize::try_from(limit).unwrap_or(1_000));
                Ok(out)
            })
        })
        .await
    }

    async fn merges_since(
        &self,
        cx: &Ctx,
        after: Option<wrapt_directory_api::MergeWatermark>,
        limit: i64,
    ) -> Result<Vec<MergeMirror>, DirectoryError> {
        let limit = limit.clamp(1, 1_000);
        self.read(cx, move |c| {
            Box::pin(async move {
                let (at, id) = after.map_or((None, None), |w| (Some(w.at), Some(w.id)));
                let rows = sqlx::query(
                    "SELECT m.id, project_id, entity, from_id, into_id, snapshot, moved, choices, \
                       actor, at, undo_until, undone_at, \
                       COALESCE((SELECT 'P-' || number FROM directory.person WHERE id = m.from_id), \
                                (SELECT 'C-' || number FROM directory.organization \
                                  WHERE id = m.from_id)) AS from_ref, \
                       COALESCE((SELECT 'P-' || number FROM directory.person WHERE id = m.into_id), \
                                (SELECT 'C-' || number FROM directory.organization \
                                  WHERE id = m.into_id)) AS into_ref \
                     FROM directory.merge_record m \
                     WHERE $1::timestamptz IS NULL OR (at, m.id) > ($1, $2) \
                     ORDER BY at, m.id LIMIT $3",
                )
                .bind(at)
                .bind(id)
                .bind(limit)
                .fetch_all(&mut *c)
                .await?;
                let merge = |row: &PgRow| {
                    Ok(MergeMirror {
                        from_ref: row.try_get("from_ref")?,
                        into_ref: row.try_get("into_ref")?,
                        ..merge_of(row)?
                    })
                };
                rows.iter().map(merge).collect()
            })
        })
        .await
    }

    async fn merge_record(
        &self,
        cx: &Ctx,
        merge_record: Uuid,
    ) -> Result<Option<MergeMirror>, DirectoryError> {
        self.read(cx, move |c| {
            Box::pin(async move {
                let row = sqlx::query(
                    "SELECT id, project_id, entity, from_id, into_id, snapshot, moved, choices, \
                     actor, at, undo_until, undone_at FROM directory.merge_record WHERE id = $1",
                )
                .bind(merge_record)
                .fetch_optional(&mut *c)
                .await?;
                row.as_ref().map(merge_of).transpose()
            })
        })
        .await
    }

    async fn merge_undone(
        &self,
        cx: &Ctx,
        merge_record: Uuid,
    ) -> Result<Option<wrapt_core::Timestamp>, DirectoryError> {
        self.read(cx, move |c| {
            Box::pin(async move {
                let undone: Option<Option<wrapt_core::Timestamp>> = sqlx::query_scalar(
                    "SELECT undone_at FROM directory.merge_record WHERE id = $1",
                )
                .bind(merge_record)
                .fetch_optional(&mut *c)
                .await?;
                Ok(undone.flatten())
            })
        })
        .await
    }

    async fn unmerges_since(
        &self,
        cx: &Ctx,
        after: Option<wrapt_directory_api::MergeWatermark>,
        limit: i64,
    ) -> Result<Vec<wrapt_directory_api::UnmergeMirror>, DirectoryError> {
        let limit = limit.clamp(1, 1_000);
        self.read(cx, move |c| {
            Box::pin(async move {
                let (at, id) = after.map_or((None, None), |w| (Some(w.at), Some(w.id)));
                let rows = sqlx::query(
                    "SELECT m.id, m.project_id, m.entity, m.from_id, m.into_id, m.undone_at, \
                       COALESCE((SELECT 'P-' || number FROM directory.person WHERE id = m.from_id), \
                                (SELECT 'C-' || number FROM directory.organization \
                                  WHERE id = m.from_id)) AS from_ref, \
                       COALESCE((SELECT 'P-' || number FROM directory.person WHERE id = m.into_id), \
                                (SELECT 'C-' || number FROM directory.organization \
                                  WHERE id = m.into_id)) AS into_ref \
                     FROM directory.merge_record m WHERE m.undone_at IS NOT NULL \
                       AND ($1::timestamptz IS NULL OR (m.undone_at, m.id) > ($1, $2)) \
                     ORDER BY m.undone_at, m.id LIMIT $3",
                )
                .bind(at)
                .bind(id)
                .bind(limit)
                .fetch_all(&mut *c)
                .await?;
                rows.iter()
                    .map(|r| {
                        let kind: String = r.try_get("entity")?;
                        Ok(wrapt_directory_api::UnmergeMirror {
                            merge_record: r.try_get("id")?,
                            project_id: r.try_get("project_id")?,
                            kind: match kind.as_str() {
                                "person" => EntityKind::Person,
                                "organization" => EntityKind::Organization,
                                _ => return Err(bad("merge entity")),
                            },
                            from_id: r.try_get("from_id")?,
                            from_ref: r.try_get("from_ref")?,
                            into_id: r.try_get("into_id")?,
                            into_ref: r.try_get("into_ref")?,
                            undone_at: r.try_get("undone_at")?,
                        })
                    })
                    .collect()
            })
        })
        .await
    }

    async fn sourced_among(
        &self,
        cx: &Ctx,
        source: &str,
        ids: &[Uuid],
    ) -> Result<Vec<Uuid>, DirectoryError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let (source, ids) = (source.to_owned(), ids.to_vec());
        self.read(cx, move |c| {
            Box::pin(async move {
                sqlx::query_scalar(
                    "SELECT id FROM directory.person WHERE id = ANY($2) AND $1 = ANY(sources) \
                     UNION SELECT id FROM directory.organization \
                       WHERE id = ANY($2) AND ($1 = ANY(sources) OR $1 = ANY(trashed_by)) \
                     UNION SELECT id FROM directory.account \
                       WHERE id = ANY($2) AND $1 = ANY(sources)",
                )
                .bind(&source)
                .bind(&ids)
                .fetch_all(c)
                .await
            })
        })
        .await
    }

    async fn purge_counts(
        &self,
        cx: &Ctx,
        source: &str,
    ) -> Result<wrapt_directory_api::PurgeCounts, DirectoryError> {
        let source = source.to_owned();
        self.read(cx, move |c| {
            Box::pin(async move {
                let mut out = wrapt_directory_api::PurgeCounts::default();
                let mut keepers: std::collections::BTreeMap<String, (i64, i64)> =
                    std::collections::BTreeMap::new();
                for table in ["person", "organization"] {
                    // The rule of `purge_source`: it removes `source` from `sources` and deletes
                    // the entity that is left with none, unless another plugin holds the
                    // organization in its own trash (`holders`: who keeps it then).
                    let holders = if table == "person" {
                        "array_remove(sources, $1)"
                    } else {
                        "CASE WHEN cardinality(array_remove(sources, $1)) > 0 \
                              THEN array_remove(sources, $1) ELSE array_remove(trashed_by, $1) END"
                    };
                    let known = if table == "person" {
                        "$1 = ANY(sources)"
                    } else {
                        "($1 = ANY(sources) OR (sources = '{}' AND $1 = ANY(trashed_by)))"
                    };
                    let (deleted, kept): (i64, i64) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                        "SELECT count(*) FILTER (WHERE cardinality({holders}) = 0), \
                                count(*) FILTER (WHERE cardinality({holders}) > 0) \
                         FROM directory.{table} \
                         WHERE {known} AND status NOT IN ('merged', 'erased')"
                    )))
                    .bind(&source)
                    .fetch_one(&mut *c)
                    .await?;
                    let by: Vec<(String, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                        "SELECT k, count(*) FROM directory.{table}, unnest({holders}) k \
                         WHERE {known} AND status NOT IN ('merged', 'erased') GROUP BY k"
                    )))
                    .bind(&source)
                    .fetch_all(&mut *c)
                    .await?;
                    if table == "person" {
                        (out.people_deleted, out.people_kept) = (deleted, kept);
                    } else {
                        (out.organizations_deleted, out.organizations_kept) = (deleted, kept);
                    }
                    for (plugin, n) in by {
                        let entry = keepers.entry(plugin).or_default();
                        if table == "person" {
                            entry.0 = n;
                        } else {
                            entry.1 = n;
                        }
                    }
                }
                out.kept_by = keepers
                    .into_iter()
                    .map(
                        |(plugin, (people, organizations))| wrapt_directory_api::PurgeKeeper {
                            plugin,
                            people,
                            organizations,
                        },
                    )
                    .collect();
                Ok(out)
            })
        })
        .await
    }

    async fn has_source(&self, cx: &Ctx, source: &str) -> Result<bool, DirectoryError> {
        let source = source.to_owned();
        self.read(cx, move |c| {
            Box::pin(async move {
                sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM directory.person WHERE $1 = ANY(sources)) \
                         OR EXISTS (SELECT 1 FROM directory.organization \
                                    WHERE $1 = ANY(sources) OR $1 = ANY(trashed_by)) \
                         OR EXISTS (SELECT 1 FROM directory.account WHERE $1 = ANY(sources))",
                )
                .bind(&source)
                .fetch_one(c)
                .await
            })
        })
        .await
    }

    async fn readiness(&self, cx: &Ctx) -> Result<Readiness, DirectoryError> {
        self.read(cx, |c| {
            Box::pin(async move {
                let Some(row) = sqlx::query(
                    "SELECT backfill_completed_at, rules_copied_at, last_drift_full_at, \
                     last_drift_count FROM directory.sync_state",
                )
                .fetch_optional(c)
                .await?
                else {
                    // A purge deleted the row and nothing has run since: the seeded state.
                    return Ok(Readiness {
                        ready: false,
                        backfill_completed_at: None,
                        rules_copied_at: None,
                        last_drift_full_at: None,
                        last_drift_count: None,
                    });
                };
                let backfill_completed_at: Option<wrapt_core::Timestamp> =
                    row.try_get("backfill_completed_at")?;
                let rules_copied_at: Option<wrapt_core::Timestamp> =
                    row.try_get("rules_copied_at")?;
                let last_drift_full_at: Option<wrapt_core::Timestamp> =
                    row.try_get("last_drift_full_at")?;
                let last_drift_count: Option<i64> = row.try_get("last_drift_count")?;
                Ok(Readiness {
                    ready: backfill_completed_at.is_some()
                        && rules_copied_at.is_some()
                        && last_drift_full_at.is_some()
                        && last_drift_count == Some(0),
                    backfill_completed_at,
                    rules_copied_at,
                    last_drift_full_at,
                    last_drift_count,
                })
            })
        })
        .await
    }
}

/// Every rule and override the Directory holds (the drift checker's side of the comparison).
pub(crate) async fn rule_set(c: &mut PgConnection) -> Result<RuleSet, sqlx::Error> {
    let mut domain_rules = Vec::new();
    for row in sqlx::query(
        "SELECT pattern, project_id, kind, source, created_at, created_by \
         FROM directory.domain_rule ORDER BY pattern",
    )
    .fetch_all(&mut *c)
    .await?
    {
        let kind: String = row.try_get("kind")?;
        domain_rules.push(DomainRule {
            pattern: row.try_get("pattern")?,
            project_id: row.try_get("project_id")?,
            kind: DomainRuleKind::parse(&kind).ok_or_else(|| bad("domain rule kind"))?,
            source: row.try_get("source")?,
            created_at: row.try_get("created_at")?,
            created_by: row.try_get("created_by")?,
        });
    }
    let mut overrides = Vec::new();
    for row in sqlx::query(
        "SELECT id, project_id, subject_kind, subject_key, target_ref, created_by, created_at \
         FROM directory.match_override ORDER BY id",
    )
    .fetch_all(&mut *c)
    .await?
    {
        overrides.push(MatchOverride {
            id: row.try_get("id")?,
            project_id: row.try_get("project_id")?,
            subject_kind: row.try_get("subject_kind")?,
            subject_key: row.try_get("subject_key")?,
            target_ref: row.try_get("target_ref")?,
            created_by: row.try_get("created_by")?,
            created_at: row.try_get("created_at")?,
        });
    }
    Ok(RuleSet {
        domain_rules,
        overrides,
    })
}

async fn lineage(c: &mut PgConnection, entity: Uuid) -> Result<Lineage, sqlx::Error> {
    let identifiers = sqlx::query(
        "SELECT id, project_id, kind, value_norm, entity_id, is_primary, valid_from, valid_to \
         FROM directory.identifier WHERE entity_id = $1 ORDER BY valid_from, id",
    )
    .bind(entity)
    .fetch_all(&mut *c)
    .await?
    .iter()
    .map(identifier)
    .collect::<Result<Vec<_>, _>>()?;
    let identifier_assertions = sqlx::query(
        "SELECT a.identifier_id AS subject_id, a.source_plugin, a.method, a.confidence, a.evidence, \
         a.asserted_by, a.data_class, a.valid_from, a.valid_to FROM directory.identifier_assertion a \
         JOIN directory.identifier i ON i.id = a.identifier_id WHERE i.entity_id = $1 \
         ORDER BY a.valid_from, a.source_plugin, a.id",
    )
    .bind(entity)
    .fetch_all(&mut *c)
    .await?
    .iter()
    .map(assertion)
    .collect::<Result<Vec<_>, _>>()?;
    let mut relations = Vec::new();
    for row in sqlx::query(
        "SELECT id, project_id, kind, from_id, to_id, valid_from, valid_to FROM directory.relation \
         WHERE from_id = $1 OR to_id = $1 ORDER BY valid_from, id",
    )
    .bind(entity)
    .fetch_all(&mut *c)
    .await?
    {
        let kind: String = row.try_get("kind")?;
        relations.push(Relation {
            id: row.try_get("id")?,
            project_id: row.try_get("project_id")?,
            kind: relation_kind(&kind)?,
            from_id: row.try_get("from_id")?,
            to_id: row.try_get("to_id")?,
            valid_from: row.try_get("valid_from")?,
            valid_to: row.try_get("valid_to")?,
        });
    }
    let relation_assertions = sqlx::query(
        "SELECT a.relation_id AS subject_id, a.source_plugin, a.method, a.confidence, a.evidence, \
         a.asserted_by, a.data_class, a.valid_from, a.valid_to FROM directory.relation_assertion a \
         JOIN directory.relation r ON r.id = a.relation_id WHERE r.from_id = $1 OR r.to_id = $1 \
         ORDER BY a.valid_from, a.source_plugin, a.id",
    )
    .bind(entity)
    .fetch_all(&mut *c)
    .await?
    .iter()
    .map(assertion)
    .collect::<Result<Vec<_>, _>>()?;
    let mut decisions = Vec::new();
    for row in sqlx::query(
        "SELECT id, project_id, subject_kind, subject_key, caller, rule, result_ref, at \
         FROM directory.decision WHERE caller_ref = $2 \
            OR subject_key IN (SELECT id::text FROM directory.identifier WHERE entity_id = $1) \
         ORDER BY at, id",
    )
    .bind(entity)
    .bind(entity.to_string())
    .fetch_all(&mut *c)
    .await?
    {
        decisions.push(DecisionRecord {
            id: row.try_get("id")?,
            project_id: row.try_get("project_id")?,
            subject_kind: row.try_get("subject_kind")?,
            subject_key: row.try_get("subject_key")?,
            caller: row.try_get("caller")?,
            rule: row.try_get("rule")?,
            result_ref: row.try_get("result_ref")?,
            at: row.try_get("at")?,
        });
    }
    let mut merges = Vec::new();
    for row in sqlx::query(
        "SELECT id, project_id, entity, from_id, into_id, snapshot, moved, choices, actor, at, \
         undo_until, undone_at FROM directory.merge_record WHERE from_id = $1 OR into_id = $1 ORDER BY at, id",
    )
    .bind(entity)
    .fetch_all(&mut *c)
    .await?
    {
        merges.push(MergeRecord {
            merge: merge_of(&row)?,
        });
    }
    Ok(Lineage {
        entity_id: entity,
        identifiers,
        identifier_assertions,
        relations,
        relation_assertions,
        decisions,
        merges,
    })
}

/// One `directory.merge_record` row as the contract's record.
fn merge_of(row: &PgRow) -> Result<MergeMirror, sqlx::Error> {
    let kind: String = row.try_get("entity")?;
    Ok(MergeMirror {
        id: row.try_get("id")?,
        project_id: row.try_get("project_id")?,
        entity: match kind.as_str() {
            "person" => EntityKind::Person,
            "organization" => EntityKind::Organization,
            _ => return Err(bad("merge entity")),
        },
        from_id: row.try_get("from_id")?,
        from_ref: None,
        into_id: row.try_get("into_id")?,
        into_ref: None,
        snapshot: row.try_get("snapshot")?,
        moved: row.try_get("moved")?,
        choices: row.try_get("choices")?,
        actor: row.try_get("actor")?,
        at: row.try_get("at")?,
        undo_until: row.try_get("undo_until")?,
        undone_at: row.try_get("undone_at")?,
    })
}

fn relation_kind(text: &str) -> Result<RelationKind, sqlx::Error> {
    match text {
        "works_at" => Ok(RelationKind::WorksAt),
        "belongs_to" => Ok(RelationKind::BelongsTo),
        "billed_as" => Ok(RelationKind::BilledAs),
        _ => Err(bad("relation kind")),
    }
}
