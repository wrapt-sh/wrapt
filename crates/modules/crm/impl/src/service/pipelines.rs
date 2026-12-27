//! Pipelines, stages and custom field definitions (CC4 D4 "Stages and pipeline", D6).

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::{Action, require_admin};
use wrapt_core::{Ctx, FieldError, Version, id::UserId};
use wrapt_crm_api::{
    CrmError, CustomFieldDefinition, FieldEntity, Pipeline, PipelinePatch, RenameStage,
};
use wrapt_events::audit::{AuditCategory, AuditDraft, AuditOutcome, record};
use wrapt_identity::UserStatus;

use super::{Failure, Service, custom, in_tx, is_agent, next_version, unavailable, view};

const MAX_LOST_REASONS: usize = 50;

/// Whether the CRM stores any deal amount: system-level, no module gate, no archive filter. The
/// first project's start-up check reads it (ADR-0112, ADR-0111 CP3b).
pub(crate) struct StoredAmounts {
    deps: crate::CrmDeps,
}

impl StoredAmounts {
    pub(crate) fn new(deps: crate::CrmDeps) -> Self {
        Self { deps }
    }
}

#[async_trait::async_trait]
impl wrapt_crm_api::CrmStoredAmounts for StoredAmounts {
    async fn holds_amounts(&self) -> Result<bool, CrmError> {
        let cx = Ctx::system(
            "crm.stored_amounts",
            std::sync::Arc::clone(&self.deps.clock),
        );
        let mut tx = wrapt_db::Tx::begin(&self.deps.db, crate::SCHEMA, &cx)
            .await
            .map_err(unavailable)?;
        let found: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM crm.deal \
             WHERE value_cents IS NOT NULL OR value_one_time_cents IS NOT NULL)",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(found)
    }

    async fn fallback_priced_deals(&self) -> Result<u64, CrmError> {
        let cx = Ctx::system(
            "crm.stored_amounts",
            std::sync::Arc::clone(&self.deps.clock),
        );
        let mut tx = wrapt_db::Tx::begin(&self.deps.db, crate::SCHEMA, &cx)
            .await
            .map_err(unavailable)?;
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM crm.deal d JOIN crm.pipeline p ON p.id = d.pipeline_id \
             WHERE d.deleted_at IS NULL AND NOT d.value_is_manual AND d.value_cents IS NOT NULL \
               AND p.value_mode <> 'manual' \
               AND NOT EXISTS (SELECT 1 FROM crm.deal_price dp WHERE dp.deal_id = d.id)",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(u64::try_from(count).unwrap_or(0))
    }
}

impl Service {
    pub(crate) async fn list_pipelines(&self, cx: &Ctx) -> Result<Vec<Pipeline>, Failure> {
        self.module_access(cx, Action::Read)?;
        let scope = self.collection(cx).await?;
        let mut tx = self.begin(cx).await?;
        let mut q =
            sqlx::QueryBuilder::new("SELECT id FROM crm.pipeline WHERE archived_at IS NULL");
        scope.push(&mut q, "project_id");
        q.push(" ORDER BY slug");
        let ids: Vec<Uuid> = q.build_query_scalar().fetch_all(&mut *tx).await?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.push(view::pipeline(&mut tx, id).await?);
        }
        Ok(out)
    }

    /// Each visible pipeline's slug with its project's currency, in the order and under the
    /// visibility of [`Self::list_pipelines`].
    pub(crate) async fn list_pipeline_currencies(
        &self,
        cx: &Ctx,
    ) -> Result<Vec<wrapt_crm_api::PipelineCurrency>, Failure> {
        self.module_access(cx, Action::Read)?;
        let scope = self.collection(cx).await?;
        let mut tx = self.begin(cx).await?;
        let mut q = sqlx::QueryBuilder::new(
            "SELECT slug, project_id FROM crm.pipeline WHERE archived_at IS NULL",
        );
        scope.push(&mut q, "project_id");
        q.push(" ORDER BY slug");
        let rows = q.build().fetch_all(&mut *tx).await?;
        let currencies = self.currencies();
        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            out.push(wrapt_crm_api::PipelineCurrency {
                slug: r.try_get("slug")?,
                currency: currencies.of(r.try_get("project_id")?).await?,
            });
        }
        Ok(out)
    }

    pub(crate) async fn get_pipeline(&self, cx: &Ctx, slug: &str) -> Result<Pipeline, Failure> {
        self.module_access(cx, Action::Read)?;
        let project = self.project(cx, false).await?;
        let mut tx = self.begin(cx).await?;
        let id = pipeline_id(&mut tx, project, slug, false).await?;
        view::pipeline(&mut tx, id).await
    }

    pub(crate) async fn patch_pipeline(
        &self,
        cx: &Ctx,
        slug: &str,
        patch: PipelinePatch,
        expected: Option<Version>,
    ) -> Result<Pipeline, Failure> {
        self.module_access(cx, Action::Admin)?;
        if is_agent(cx) {
            return Err(CrmError::Forbidden.into());
        }
        require_admin(cx.principal()).map_err(|_| CrmError::Forbidden)?;
        let reasons = patch
            .lost_reasons
            .as_ref()
            .map(|r| lost_reasons(r))
            .transpose()?;
        if let Some(Some(lead)) = patch.lead_user_id {
            let user = self
                .deps
                .identity
                .user(lead)
                .await
                .map_err(unavailable)?
                .filter(|u| u.status == UserStatus::Active && !u.is_system);
            if user.is_none() {
                return Err(super::invalid(
                    "/lead_user_id",
                    "The lead must be an active, non-system user.",
                )
                .into());
            }
        }
        let project = self.project(cx, true).await?;
        let (s, caller, slug) = (self.clone(), cx.clone(), slug.to_owned());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, slug, patch, reasons) =
                (s.clone(), caller.clone(), slug.clone(), patch.clone(), reasons.clone());
            Box::pin(async move {
                let id = pipeline_id(tx, project, &slug, true).await?;
                let current = view::pipeline(tx, id).await?;
                Service::stale(expected, current.version, id, &current)?;
                let lead = match patch.lead_user_id {
                    Some(lead) => lead.as_ref().map(UserId::as_uuid),
                    None => current.lead_user_id.as_ref().map(UserId::as_uuid),
                };
                let reasons = reasons.unwrap_or_else(|| current.lost_reasons.clone());
                // A pricing rule is saved, and the open deals recomputed, in this transaction.
                let rule = match &patch.pricing {
                    Some(rule) => Some(s.save_rule(tx, &cx, id, rule).await?),
                    None => None,
                };
                sqlx::query(
                    "UPDATE crm.pipeline SET lead_user_id = $2, lost_reasons = $3, version = $4 WHERE id = $1",
                )
                .bind(id)
                .bind(lead)
                .bind(&reasons)
                .bind(next_version(current.version)?)
                .execute(&mut **tx)
                .await?;
                record(
                    tx,
                    AuditDraft::new(
                        AuditCategory::DomainWrite,
                        "crm.pipeline_updated",
                        AuditOutcome::Success,
                    )
                    .details(json!({
                        "pipeline": slug,
                        "lead_changed": lead != current.lead_user_id.as_ref().map(UserId::as_uuid),
                        "lost_reasons": reasons.len(),
                        "pricing": rule,
                    })),
                )
                .await?;
                let _ = &cx;
                view::pipeline(tx, id).await
            })
        })
        .await
    }

    pub(crate) async fn rename_stage_in(
        &self,
        cx: &Ctx,
        slug: &str,
        stage: &str,
        input: RenameStage,
    ) -> Result<Pipeline, Failure> {
        self.module_access(cx, Action::Write)?;
        if is_agent(cx) {
            return Err(CrmError::Forbidden.into());
        }
        let name = input.name.trim().to_owned();
        let length = name.chars().count();
        if length == 0 || length > 40 {
            return Err(
                super::invalid("/name", "The name must contain 1 to 40 characters.").into(),
            );
        }
        let project = self.project(cx, true).await?;
        let (slug, stage) = (slug.to_owned(), stage.to_owned());
        in_tx(&self.deps.db, cx, move |tx| {
            let (slug, stage, name) = (slug.clone(), stage.clone(), name.clone());
            Box::pin(async move {
                let id = pipeline_id(tx, project, &slug, true).await?;
                let renamed = sqlx::query(
                    "UPDATE crm.stage SET name = $3 WHERE pipeline_id = $1 AND key = $2",
                )
                .bind(id)
                .bind(&stage)
                .bind(&name)
                .execute(&mut **tx)
                .await?;
                if renamed.rows_affected() == 0 {
                    return Err(CrmError::NotFound.into());
                }
                let version: Version =
                    sqlx::query_scalar("SELECT version FROM crm.pipeline WHERE id = $1")
                        .bind(id)
                        .fetch_one(&mut **tx)
                        .await?;
                sqlx::query("UPDATE crm.pipeline SET version = $2 WHERE id = $1")
                    .bind(id)
                    .bind(next_version(version)?)
                    .execute(&mut **tx)
                    .await?;
                record(
                    tx,
                    AuditDraft::new(
                        AuditCategory::DomainWrite,
                        "crm.stage_renamed",
                        AuditOutcome::Success,
                    )
                    .details(json!({"pipeline": slug, "stage": stage})),
                )
                .await?;
                view::pipeline(tx, id).await
            })
        })
        .await
    }

    pub(crate) async fn list_fields(
        &self,
        cx: &Ctx,
        entity: Option<FieldEntity>,
    ) -> Result<Vec<CustomFieldDefinition>, Failure> {
        self.module_access(cx, Action::Read)?;
        let project = self.project(cx, false).await?;
        let mut tx = self.begin(cx).await?;
        let mut out = Vec::new();
        for e in entity.map_or_else(|| FieldEntity::ALL.to_vec(), |e| vec![e]) {
            out.extend(custom::definitions(&mut tx, e, project).await?);
        }
        Ok(out)
    }
}

/// The pipeline's id by slug; `lock` takes the row `FOR UPDATE`.
pub(crate) async fn pipeline_id(
    tx: &mut wrapt_db::Tx,
    project: Uuid,
    slug: &str,
    lock: bool,
) -> Result<Uuid, Failure> {
    let mut q = sqlx::QueryBuilder::new("SELECT id FROM crm.pipeline WHERE slug = ");
    q.push_bind(slug.to_owned())
        .push(" AND archived_at IS NULL AND ");
    crate::repo::push_in_project(&mut q, "project_id", project);
    if lock {
        q.push(" FOR UPDATE");
    }
    q.build()
        .fetch_optional(&mut **tx)
        .await?
        .map(|r| r.try_get("id"))
        .transpose()?
        .ok_or_else(|| CrmError::NotFound.into())
}

fn lost_reasons(reasons: &[String]) -> Result<Vec<String>, CrmError> {
    if reasons.len() > MAX_LOST_REASONS {
        return Err(super::invalid(
            "/lost_reasons",
            "A pipeline has at most 50 lost reasons.",
        ));
    }
    let mut out: Vec<String> = Vec::with_capacity(reasons.len());
    for (i, reason) in reasons.iter().enumerate() {
        let reason = reason.trim();
        let length = reason.chars().count();
        if length == 0 || length > 200 {
            return Err(CrmError::Invalid(vec![FieldError::new(
                format!("/lost_reasons/{i}"),
                "invalid_value",
                "A lost reason has 1 to 200 characters.",
            )]));
        }
        if out.iter().any(|r| r.eq_ignore_ascii_case(reason)) {
            return Err(CrmError::Invalid(vec![FieldError::new(
                format!("/lost_reasons/{i}"),
                "duplicate",
                "Lost reasons must be different.",
            )]));
        }
        out.push(reason.to_owned());
    }
    Ok(out)
}
