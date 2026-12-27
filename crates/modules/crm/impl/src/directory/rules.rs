//! The CRM's domain rules and match overrides in the Directory (ADR-0126 section 4, plan DR4
//! task 7). `crm.domain_rule` and `crm.match_override` have no project: they belong to the whole
//! instance. The copy files a domain rule workspace-wide (`project_id` `NULL`) and an override
//! under the Default project ([`INSTANCE_PROJECT`], the first project of every instance), which
//! the Directory's resolver reads for every project, so its answer is the CRM's whatever the
//! caller's project.
//!
//! Every writer of the two tables calls a helper here in the same transaction, after its own
//! write: the Directory's row commits or rolls back with the CRM's. The back-fill and the drift
//! checker read the whole of both tables through [`rule_set`].

use std::any::Any;

use sqlx::Row;
use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_directory_api::{DirectoryWrites, DomainRule, DomainRuleKind, MatchOverride, RuleSet};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::service::{Failure, unavailable};

/// The project the CRM's overrides are filed under in the Directory.
pub(crate) const INSTANCE_PROJECT: Uuid = DEFAULT_PROJECT_ID;

fn erased(tx: &mut Tx) -> &mut (dyn Any + Send) {
    tx
}

const RULE_COLUMNS: &str = "pattern, kind, source, created_at, created_by";
const OVERRIDE_COLUMNS: &str = "id, subject_kind, subject_key, target_ref, created_by, created_at";

fn rule_of(row: &sqlx::postgres::PgRow) -> Result<DomainRule, Failure> {
    let kind: String = row.try_get("kind")?;
    Ok(DomainRule {
        pattern: row.try_get("pattern")?,
        project_id: None,
        kind: DomainRuleKind::parse(&kind).ok_or_else(|| unavailable("domain rule kind"))?,
        source: row.try_get("source")?,
        created_at: row.try_get("created_at")?,
        created_by: row.try_get("created_by")?,
    })
}

fn override_of(row: &sqlx::postgres::PgRow) -> Result<MatchOverride, Failure> {
    Ok(MatchOverride {
        id: row.try_get("id")?,
        project_id: INSTANCE_PROJECT,
        subject_kind: row.try_get("subject_kind")?,
        subject_key: row.try_get("subject_key")?,
        target_ref: row.try_get("target_ref")?,
        created_by: row.try_get("created_by")?,
        created_at: row.try_get("created_at")?,
    })
}

/// Mirrors the domain rule `pattern` as the CRM holds it now.
pub(crate) async fn mirror_domain_rule(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    pattern: &str,
) -> Result<(), Failure> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {RULE_COLUMNS} FROM crm.domain_rule WHERE pattern = $1"
    )))
    .bind(pattern)
    .fetch_optional(&mut **tx)
    .await?;
    match row {
        Some(row) => dir.upsert_domain_rule(erased(tx), &rule_of(&row)?).await?,
        None => dir.delete_domain_rule(erased(tx), pattern).await?,
    }
    Ok(())
}

/// Mirrors the overrides with these ids as the CRM holds them now (a missing one is deleted).
pub(crate) async fn mirror_overrides(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    ids: &[Uuid],
) -> Result<(), Failure> {
    for id in ids {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {OVERRIDE_COLUMNS} FROM crm.match_override WHERE id = $1"
        )))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
        match row {
            Some(row) => {
                dir.upsert_match_override(erased(tx), &override_of(&row)?)
                    .await?;
            }
            None => dir.delete_match_override(erased(tx), *id).await?,
        }
    }
    Ok(())
}

/// Mirrors the deletion of overrides the CRM has just deleted.
pub(crate) async fn forget_overrides(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    ids: &[Uuid],
) -> Result<(), Failure> {
    for id in ids {
        dir.delete_match_override(erased(tx), *id).await?;
    }
    Ok(())
}

/// Every rule and override of the CRM.
pub(crate) async fn rule_set(tx: &mut Tx) -> Result<RuleSet, Failure> {
    let domain_rules = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {RULE_COLUMNS} FROM crm.domain_rule ORDER BY pattern"
    )))
    .fetch_all(&mut **tx)
    .await?
    .iter()
    .map(rule_of)
    .collect::<Result<Vec<_>, _>>()?;
    let overrides = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {OVERRIDE_COLUMNS} FROM crm.match_override ORDER BY id"
    )))
    .fetch_all(&mut **tx)
    .await?
    .iter()
    .map(override_of)
    .collect::<Result<Vec<_>, _>>()?;
    Ok(RuleSet {
        domain_rules,
        overrides,
    })
}

/// Copies both tables into the Directory, exactly, in this transaction. The tables are locked
/// against writers until it ends, so a rule a live writer commits is either read here or
/// mirrored by that writer after this commit, never lost between the two.
pub(crate) async fn copy_rules(tx: &mut Tx, dir: &dyn DirectoryWrites) -> Result<(), Failure> {
    sqlx::query("LOCK TABLE crm.domain_rule, crm.match_override IN SHARE MODE")
        .execute(&mut **tx)
        .await?;
    let rules = rule_set(tx).await?;
    dir.copy_rules(erased(tx), &rules).await?;
    Ok(())
}
