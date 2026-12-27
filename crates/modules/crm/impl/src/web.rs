//! The Web ports (DT5c D7): [`CompanyDirectory`] and [`WebIntake`] over the CRM service. The
//! directory applies the CRM's own read rules; the intake lives with the resolver it reuses
//! (`service::matching::web_intake`).

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use sqlx::{QueryBuilder, Row};
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::Ctx;
use wrapt_crm_api::{
    CompanyBrief, CompanyDirectory, CrmError, IntakeOutcome, MAX_COMPANY_BRIEFS, Relationship,
    StageBrief, VisitorIdentified, WebIntake,
};

use crate::{
    CrmDeps, repo,
    service::{Failure, Service, invalid},
};

/// The company directory over the CRM tables.
#[must_use]
pub(crate) fn company_directory(deps: CrmDeps) -> Arc<dyn CompanyDirectory> {
    Arc::new(Service::new(deps))
}

/// The intake over the CRM tables.
#[must_use]
pub(crate) fn web_intake(deps: CrmDeps) -> Arc<dyn WebIntake> {
    Arc::new(Service::new(deps))
}

impl Service {
    async fn briefs_in(&self, cx: &Ctx, ids: &[Uuid]) -> Result<Vec<CompanyBrief>, Failure> {
        if ids.len() > MAX_COMPANY_BRIEFS {
            return Err(invalid("/ids", "At most 500 companies per call.").into());
        }
        // Kill switch first; then the module-level rule: a guest or a token without `crm:read`
        // reads nothing, which is an empty answer, not an error.
        match self.module_access(cx, Action::Read) {
            Ok(()) => {}
            Err(CrmError::Forbidden | CrmError::NotFound) => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        }
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = self.begin(cx).await?;
        // A merged id is answered by its survivor; the first asked id fixes the position.
        let mut order: Vec<Uuid> = Vec::with_capacity(ids.len());
        let mut seen: HashSet<Uuid> = HashSet::new();
        for id in ids {
            let survivor = repo::canonical_company(&mut tx, *id).await?;
            if seen.insert(survivor) {
                order.push(survivor);
            }
        }
        // The default pipeline is the first live one by slug, as the pipeline list orders them.
        let mut q = QueryBuilder::new(
            "SELECT c.id, c.number, c.name, c.relationship, st.key AS stage_key, st.name AS stage_name \
             FROM crm.company c LEFT JOIN LATERAL (SELECT s.key, s.name FROM crm.deal d \
               JOIN crm.stage s ON s.id = d.stage_id \
               WHERE d.company_id = c.id AND d.status = 'open' AND d.deleted_at IS NULL \
                 AND d.pipeline_id = (SELECT id FROM crm.pipeline WHERE archived_at IS NULL \
                                      AND project_id = c.project_id \
                                      ORDER BY slug LIMIT 1) AND (",
        );
        repo::visible_deal(&mut q, cx.principal(), "d")?;
        q.push(") ORDER BY d.number LIMIT 1) st ON true WHERE c.id = ANY(")
            .push_bind(order.clone())
            .push(") AND c.deleted_at IS NULL AND c.status <> 'merged' AND (");
        repo::visible(&mut q, cx.principal(), "c")?;
        q.push(")");
        let rows = q.build().fetch_all(&mut *tx).await?;
        let mut found = std::collections::HashMap::with_capacity(rows.len());
        for row in &rows {
            let id: Uuid = row.try_get("id")?;
            let stage = match row.try_get::<Option<String>, _>("stage_key")? {
                Some(key) => Some(StageBrief {
                    key,
                    label: row.try_get("stage_name")?,
                }),
                None => None,
            };
            // The hand-set relationship, else prospect while a deal is open.
            let relationship = match row.try_get::<Option<String>, _>("relationship")? {
                Some(r) => Relationship::parse(&r),
                None => stage.as_ref().map(|_| Relationship::Prospect),
            };
            let number: i64 = row.try_get("number")?;
            found.insert(
                id,
                CompanyBrief {
                    id,
                    key: format!("{}-{number}", wrapt_crm_api::COMPANY),
                    name: row.try_get("name")?,
                    stage,
                    relationship,
                    redirected_from: None,
                },
            );
        }
        tx.rollback().await?;
        Ok(order.iter().filter_map(|id| found.remove(id)).collect())
    }
}

#[async_trait]
impl CompanyDirectory for Service {
    async fn company_briefs(&self, cx: &Ctx, ids: &[Uuid]) -> Result<Vec<CompanyBrief>, CrmError> {
        Ok(self.briefs_in(cx, ids).await?)
    }
}

#[async_trait]
impl WebIntake for Service {
    async fn visitor_identified(
        &self,
        cx: &Ctx,
        visitor: VisitorIdentified,
    ) -> Result<IntakeOutcome, CrmError> {
        self.visitor_identified_in(cx, visitor, None).await
    }

    async fn visitor_identified_in(
        &self,
        cx: &Ctx,
        visitor: VisitorIdentified,
        project: Option<Uuid>,
    ) -> Result<IntakeOutcome, CrmError> {
        Ok(self
            .in_project_id(project)
            .web_intake_in(cx, visitor)
            .await?)
    }
}
