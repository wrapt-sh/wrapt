//! The CRM sections of a seed pack (OS7e, ADR-0121 D3): create-if-missing pipelines and custom
//! field definitions in one transaction, and the `replaces` rename of the pristine neutral rows.

use serde_json::json;
use sqlx::{QueryBuilder, Row};
use uuid::Uuid;
use wrapt_authz::{Action, require_admin};
use wrapt_core::{Ctx, FieldError};
use wrapt_crm_api::{
    CrmError, CrmSeed, CrmSeedReport, FieldEntity, SeedField, SeedPipeline, StageKind,
    default_probabilities,
};
use wrapt_db::Tx;
use wrapt_events::audit::{AuditCategory, AuditDraft, AuditOutcome, record};

use super::{Failure, Service, in_tx, is_agent};
use crate::repo;

/// The neutral pipeline a seed may rename: slug and name, as the neutral-names migration left it.
const NEUTRAL_PIPELINE: (&str, &str) = ("sales", "Sales");
/// The neutral company flag a seed may rename: key and label.
const NEUTRAL_FIELD: (&str, &str) = ("existing_customer", "Existing customer");

fn scoped(sql: &str, column: &str, project: Uuid) -> QueryBuilder<sqlx::Postgres> {
    let mut q = QueryBuilder::new(sql);
    repo::push_in_project(&mut q, column, project);
    q
}

/// Whether the project holds any company: a used instance keeps its names.
async fn has_company(tx: &mut Tx, project: Uuid) -> Result<bool, Failure> {
    let mut q = scoped(
        "SELECT EXISTS (SELECT 1 FROM crm.company WHERE ",
        "project_id",
        project,
    );
    q.push(")");
    Ok(q.build_query_scalar().fetch_one(&mut **tx).await?)
}

fn at(pointer: String, message: &str) -> Failure {
    CrmError::Invalid(vec![FieldError::new(pointer, "invalid_value", message)]).into()
}

async fn apply_field(
    tx: &mut Tx,
    project: Uuid,
    f: &SeedField,
    used: bool,
    out: &mut Vec<String>,
    existing: &mut Vec<String>,
) -> Result<(), Failure> {
    let label = format!("{}/{}", f.entity.as_str(), f.key);
    let mut q =
        QueryBuilder::new("SELECT EXISTS (SELECT 1 FROM crm.custom_field_def WHERE entity_type = ");
    q.push_bind(f.entity.as_str())
        .push(" AND key = ")
        .push_bind(f.key.clone())
        .push(" AND ");
    repo::push_in_project(&mut q, "project_id", project);
    q.push(")");
    if q.build_query_scalar::<bool>().fetch_one(&mut **tx).await? {
        existing.push(label);
        return Ok(());
    }
    if let Some(replaced) = &f.replaces
        && f.entity == FieldEntity::Company
        && replaced == NEUTRAL_FIELD.0
        && !used
    {
        let mut q = QueryBuilder::new("UPDATE crm.custom_field_def SET key = ");
        q.push_bind(f.key.clone())
            .push(", label = ")
            .push_bind(f.label.clone())
            .push(" WHERE entity_type = 'company' AND archived_at IS NULL AND key = ")
            .push_bind(NEUTRAL_FIELD.0)
            .push(" AND label = ")
            .push_bind(NEUTRAL_FIELD.1)
            .push(" AND type = ")
            .push_bind(f.field_type.clone())
            .push(" AND ");
        repo::push_in_project(&mut q, "project_id", project);
        if q.build().execute(&mut **tx).await?.rows_affected() == 1 {
            out.push(label);
            return Ok(());
        }
    }
    let mut q = QueryBuilder::new(
        "SELECT COALESCE(max(position) + 1, 0) FROM crm.custom_field_def WHERE entity_type = ",
    );
    q.push_bind(f.entity.as_str()).push(" AND ");
    repo::push_in_project(&mut q, "project_id", project);
    let position: i64 = q.build_query_scalar().fetch_one(&mut **tx).await?;
    sqlx::query(
        "INSERT INTO crm.custom_field_def (id, entity_type, key, label, type, options, required, position, project_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(Uuid::now_v7())
    .bind(f.entity.as_str())
    .bind(&f.key)
    .bind(&f.label)
    .bind(&f.field_type)
    .bind(&f.options)
    .bind(f.required)
    .bind(position)
    .bind(project)
    .execute(&mut **tx)
    .await?;
    out.push(label);
    Ok(())
}

async fn apply_pipeline(
    tx: &mut Tx,
    project: Uuid,
    index: usize,
    p: &SeedPipeline,
    used: bool,
    out: &mut Vec<String>,
    existing: &mut Vec<String>,
) -> Result<(), Failure> {
    let mut q = QueryBuilder::new("SELECT EXISTS (SELECT 1 FROM crm.pipeline WHERE slug = ");
    q.push_bind(p.slug.clone()).push(" AND ");
    repo::push_in_project(&mut q, "project_id", project);
    q.push(")");
    if q.build_query_scalar::<bool>().fetch_one(&mut **tx).await? {
        existing.push(p.slug.clone());
        return Ok(());
    }
    if let Some(replaced) = &p.replaces
        && replaced == NEUTRAL_PIPELINE.0
        && !used
    {
        let mut q = QueryBuilder::new("UPDATE crm.pipeline p SET slug = ");
        q.push_bind(p.slug.clone())
            .push(", name = ")
            .push_bind(p.name.clone())
            .push(" WHERE p.slug = ")
            .push_bind(NEUTRAL_PIPELINE.0)
            .push(" AND p.name = ")
            .push_bind(NEUTRAL_PIPELINE.1)
            .push(" AND p.version = 1 AND p.archived_at IS NULL AND NOT EXISTS (SELECT 1 FROM crm.deal d WHERE d.pipeline_id = p.id) AND ");
        repo::push_in_project(&mut q, "p.project_id", project);
        if q.build().execute(&mut **tx).await?.rows_affected() == 1 {
            out.push(p.slug.clone());
            return Ok(());
        }
    }
    if let Some(field) = &p.counted_field {
        let mut q = QueryBuilder::new(
            "SELECT type, options FROM crm.custom_field_def WHERE entity_type = ",
        );
        q.push_bind(field.entity.as_str())
            .push(" AND key = ")
            .push_bind(field.key.clone())
            .push(" AND archived_at IS NULL AND ");
        repo::push_in_project(&mut q, "project_id", project);
        let row = q.build().fetch_optional(&mut **tx).await?;
        let integer = match row {
            Some(r) => {
                let kind: String = r.try_get("type")?;
                let options: serde_json::Value = r.try_get("options")?;
                kind == "number"
                    && options.get("integer").and_then(serde_json::Value::as_bool) == Some(true)
            }
            None => false,
        };
        if !integer {
            return Err(at(
                format!("/pipelines/{index}/counted_field"),
                "The counted field must be an integer field of the company or the deal.",
            ));
        }
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO crm.pipeline (id, slug, name, value_mode, unit_field_key, unit_field_entity, \
         unit_label, unit_label_plural, lost_reasons, project_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(id)
    .bind(&p.slug)
    .bind(p.name.trim())
    .bind(if p.counted_field.is_some() {
        "stripe"
    } else {
        "manual"
    })
    .bind(p.counted_field.as_ref().map(|f| f.key.clone()))
    .bind(
        p.counted_field
            .as_ref()
            .map_or("company", |f| f.entity.as_str()),
    )
    .bind(p.unit_label.as_deref().map_or("unit", str::trim))
    .bind(p.unit_label_plural.as_deref().map_or("units", str::trim))
    .bind(
        p.lost_reasons
            .iter()
            .map(|r| r.trim().to_owned())
            .collect::<Vec<_>>(),
    )
    .bind(project)
    .execute(&mut **tx)
    .await?;
    let ladder = default_probabilities(&p.stages);
    for (position, (stage, default)) in (0_i64..).zip(p.stages.iter().zip(ladder)) {
        let pct = match stage.kind {
            StageKind::Open => stage.win_probability_pct.unwrap_or(default),
            _ => default,
        };
        sqlx::query(
            "INSERT INTO crm.stage (id, pipeline_id, key, name, position, kind, win_probability_pct) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(&stage.key)
        .bind(stage.name.trim())
        .bind(position)
        .bind(stage.kind.as_str())
        .bind(pct)
        .execute(&mut **tx)
        .await?;
    }
    out.push(p.slug.clone());
    Ok(())
}

impl Service {
    pub(crate) async fn apply_seed_in(
        &self,
        cx: &Ctx,
        seed: CrmSeed,
    ) -> Result<CrmSeedReport, Failure> {
        self.module_access(cx, Action::Admin)?;
        if is_agent(cx) {
            return Err(CrmError::Forbidden.into());
        }
        require_admin(cx.principal()).map_err(|_| CrmError::Forbidden)?;
        seed.check().map_err(CrmError::Invalid)?;
        let project = self.project(cx, true).await?;
        in_tx(&self.deps.db, cx, move |tx| {
            let seed = seed.clone();
            Box::pin(async move {
                sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
                    .bind(format!("crm.seed_pack:{project}"))
                    .execute(&mut **tx)
                    .await?;
                // Company creation takes this lock shared before it validates custom values:
                // waiting here lets in-flight creations commit, so emptiness is judged after
                // them and no company is stored under a key the replacement renames away.
                sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
                    .bind(format!("crm.company_create:{project}"))
                    .execute(&mut **tx)
                    .await?;
                let used = has_company(tx, project).await?;
                let mut report = CrmSeedReport::default();
                // Fields first: a pipeline may count one of them.
                for f in &seed.fields {
                    apply_field(
                        tx,
                        project,
                        f,
                        used,
                        &mut report.fields.created,
                        &mut report.fields.existing,
                    )
                    .await?;
                }
                for (i, p) in seed.pipelines.iter().enumerate() {
                    apply_pipeline(
                        tx,
                        project,
                        i,
                        p,
                        used,
                        &mut report.pipelines.created,
                        &mut report.pipelines.existing,
                    )
                    .await?;
                }
                record(
                    tx,
                    AuditDraft::new(
                        AuditCategory::DomainWrite,
                        "crm.seed_applied",
                        AuditOutcome::Success,
                    )
                    .details(json!({
                        "pipelines": {"created": report.pipelines.created.len(),
                            "existing": report.pipelines.existing.len()},
                        "fields": {"created": report.fields.created.len(),
                            "existing": report.fields.existing.len()},
                    })),
                )
                .await?;
                Ok(report)
            })
        })
        .await
    }
}
