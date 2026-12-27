//! CSV export (CC4 D7, CRM-FR-36): RFC 4180 with formula escaping, readable rows only, contact
//! details masked without `dc:crm.pii`, refused for agents, audited with counts and no content.

use std::collections::HashMap;

use serde_json::json;
use sqlx::{QueryBuilder, Row};
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::{Ctx, id::UserId, principal::Principal};
use wrapt_crm_api::{CrmError, ExportEntity};
use wrapt_db::Tx;
use wrapt_events::audit::{AuditCategory, AuditDraft, AuditOutcome, record};

use super::{Failure, Service, is_agent, next, project::Scope, query::deal_card, unavailable};
use crate::{
    csv::record as line,
    fields::{COMPANY_SELECT, DEAL_CARD_SELECT},
    pii::Viewer,
    repo,
};

fn opt<T: ToString>(value: Option<T>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

fn money(cents: Option<i64>) -> String {
    cents
        .map(|c| format!("{}.{:02}", c / 100, c % 100))
        .unwrap_or_default()
}

impl Service {
    /// The display names of `ids`, one lookup each.
    async fn owner_names(&self, ids: Vec<Uuid>) -> Result<HashMap<Uuid, String>, Failure> {
        let mut out = HashMap::new();
        for id in ids {
            if out.contains_key(&id) {
                continue;
            }
            let user = self
                .deps
                .identity
                .user(UserId::from_uuid(id))
                .await
                .map_err(unavailable)?;
            out.insert(id, user.map(|u| u.display_name).unwrap_or_default());
        }
        Ok(out)
    }

    pub(crate) async fn export_in(
        &self,
        cx: &Ctx,
        entity: ExportEntity,
    ) -> Result<String, Failure> {
        self.module_access(cx, Action::Read)?;
        if is_agent(cx) {
            return Err(CrmError::Forbidden.into());
        }
        let scope = self.collection(cx).await?;
        let mut tx = self.begin(cx).await?;
        let (name, csv, rows) = match entity {
            ExportEntity::Companies => {
                let (csv, rows) = self.companies_csv(&mut tx, cx.principal(), &scope).await?;
                ("companies", csv, rows)
            }
            ExportEntity::Contacts => {
                let (csv, rows) = Self::contacts_csv(&mut tx, cx.principal(), &scope).await?;
                ("contacts", csv, rows)
            }
            ExportEntity::Deals => {
                let (csv, rows) = self.deals_csv(&mut tx, cx.principal(), &scope).await?;
                ("deals", csv, rows)
            }
        };
        // The audit entry names the entity and the row count, never a value.
        record(
            &mut tx,
            AuditDraft::new(
                AuditCategory::SensitiveRead,
                "crm.export",
                AuditOutcome::Success,
            )
            .details(json!({"entity": name, "rows": rows})),
        )
        .await?;
        tx.commit().await?;
        Ok(csv)
    }

    async fn companies_csv(
        &self,
        tx: &mut Tx,
        p: &Principal,
        scope: &Scope,
    ) -> Result<(String, usize), Failure> {
        let mut q = QueryBuilder::new(format!(
            "SELECT {COMPANY_SELECT}, c.website, c.source, c.origin FROM crm.company c \
             WHERE c.deleted_at IS NULL AND "
        ));
        repo::visible(&mut q, p, "c")?;
        scope.push(&mut q, "c.project_id");
        q.push(" ORDER BY c.number");
        let rows = q.build().fetch_all(&mut **tx).await?;
        let ids: Vec<Uuid> = rows
            .iter()
            .filter_map(|r| r.try_get::<Option<Uuid>, _>("owner_id").ok().flatten())
            .collect();
        let owners = self.owner_names(ids).await?;
        let mut out = String::new();
        line(
            &mut out,
            &[
                "Key",
                "Name",
                "Status",
                "Relationship",
                "Owner",
                "Website",
                "Primary domain",
                "Source",
                "Origin",
                "Open deal",
                "Stage",
                "Seats",
                "Last activity",
                "Created",
            ]
            .map(String::from),
        );
        for r in &rows {
            let owner: Option<Uuid> = r.try_get("owner_id")?;
            line(
                &mut out,
                &[
                    format!("C-{}", r.try_get::<i64, _>("number")?),
                    r.try_get("name")?,
                    r.try_get("status")?,
                    opt(r.try_get::<Option<String>, _>("relationship")?),
                    owner
                        .and_then(|o| owners.get(&o).cloned())
                        .unwrap_or_default(),
                    opt(r.try_get::<Option<String>, _>("website")?),
                    opt(r.try_get::<Option<String>, _>("primary_domain")?),
                    opt(r.try_get::<Option<String>, _>("source")?),
                    r.try_get("origin")?,
                    opt(r.try_get::<Option<String>, _>("open_deal")?),
                    opt(r.try_get::<Option<String>, _>("open_stage")?),
                    opt(r.try_get::<Option<i64>, _>("seats")?),
                    opt(r.try_get::<Option<wrapt_core::Timestamp>, _>("last_activity_at")?),
                    r.try_get::<wrapt_core::Timestamp, _>("created_at")?
                        .to_string(),
                ],
            );
        }
        Ok((out, rows.len()))
    }

    async fn contacts_csv(
        tx: &mut Tx,
        p: &Principal,
        scope: &Scope,
    ) -> Result<(String, usize), Failure> {
        let viewer = Viewer::of(p);
        let mut q = QueryBuilder::new(format!(
            "SELECT {}, p.phone, p.linkedin_url, \
             (SELECT e.email FROM crm.person_email e WHERE e.person_id = p.id \
              ORDER BY e.is_primary DESC, e.email LIMIT 1) AS email \
             FROM crm.person p WHERE p.deleted_at IS NULL AND p.status <> 'erased' AND ",
            crate::fields::PERSON_SELECT
        ));
        repo::visible(&mut q, p, "p")?;
        scope.push(&mut q, "p.project_id");
        q.push(" ORDER BY p.number");
        let rows = q.build().fetch_all(&mut **tx).await?;
        let mut out = String::new();
        line(
            &mut out,
            &[
                "Key",
                "Name",
                "Title",
                "Company",
                "Company name",
                "Email",
                "Phone",
                "LinkedIn",
                "Last meeting",
                "Created",
            ]
            .map(String::from),
        );
        for r in &rows {
            let email: Option<String> = r.try_get("email")?;
            let phone: Option<String> = r.try_get("phone")?;
            let linkedin: Option<String> = r.try_get("linkedin_url")?;
            line(
                &mut out,
                &[
                    format!("P-{}", r.try_get::<i64, _>("number")?),
                    opt(r.try_get::<Option<String>, _>("full_name")?),
                    opt(r.try_get::<Option<String>, _>("title")?),
                    r.try_get::<Option<i64>, _>("company_number")?
                        .map(|n| format!("C-{n}"))
                        .unwrap_or_default(),
                    opt(r.try_get::<Option<String>, _>("company_name")?),
                    email
                        .as_deref()
                        .map(|e| viewer.email(e))
                        .unwrap_or_default(),
                    viewer.phone(phone.as_deref()).unwrap_or_default(),
                    viewer.linkedin(linkedin.as_deref()).unwrap_or_default(),
                    opt(r.try_get::<Option<wrapt_core::Timestamp>, _>("last_meeting_at")?),
                    r.try_get::<wrapt_core::Timestamp, _>("created_at")?
                        .to_string(),
                ],
            );
        }
        Ok((out, rows.len()))
    }

    async fn deals_csv(
        &self,
        tx: &mut Tx,
        p: &Principal,
        scope: &Scope,
    ) -> Result<(String, usize), Failure> {
        let mut q = QueryBuilder::new(format!(
            "SELECT {DEAL_CARD_SELECT}, (SELECT pl.slug FROM crm.pipeline pl WHERE pl.id = d.pipeline_id) AS pipeline \
             FROM crm.deal d WHERE d.deleted_at IS NULL AND d.status <> 'merged' AND "
        ));
        repo::visible_deal(&mut q, p, "d")?;
        q.push(
            " AND EXISTS(SELECT 1 FROM crm.company rc WHERE rc.id = d.company_id AND rc.deleted_at IS NULL AND ",
        );
        repo::visible(&mut q, p, "rc")?;
        q.push(")");
        scope.push(
            &mut q,
            "(SELECT pl.project_id FROM crm.pipeline pl WHERE pl.id = d.pipeline_id)",
        );
        q.push(" ORDER BY d.number");
        let rows = q.build().fetch_all(&mut **tx).await?;
        let mut cards = rows.iter().map(deal_card).collect::<Result<Vec<_>, _>>()?;
        let quantities =
            super::pricing::price_cards(tx, &self.currencies(), cards.iter_mut().collect()).await?;
        let ids: Vec<Uuid> = cards.iter().map(|c| c.id.as_uuid()).collect();
        let mut viewed = next::viewed(tx, p, &ids).await?;
        let owner_ids: Vec<Uuid> = cards
            .iter()
            .filter_map(|c| c.owner_id.map(|o| o.as_uuid()))
            .collect();
        let owners = self.owner_names(owner_ids).await?;
        let mut out = String::new();
        line(
            &mut out,
            &[
                "Key",
                "Company",
                "Company name",
                "Pipeline",
                "Stage",
                "Status",
                "Owner",
                "Value (USD)",
                "Price",
                "Quantity",
                "One-time (USD)",
                "Weighted (USD)",
                "Next action",
                "Next action due",
                "Stage entered",
                "Closed",
                "Lost reason",
            ]
            .map(String::from),
        );
        for (card, row) in cards.iter_mut().zip(&rows) {
            let next = viewed
                .remove(&card.id.as_uuid())
                .and_then(|v| v.next_action);
            line(
                &mut out,
                &[
                    card.deal.clone(),
                    card.company.clone(),
                    card.company_name.clone(),
                    row.try_get("pipeline")?,
                    card.stage.clone(),
                    card.status.as_str().to_owned(),
                    card.owner_id
                        .and_then(|o| owners.get(&o.as_uuid()).cloned())
                        .unwrap_or_default(),
                    money(card.value_cents),
                    card.price
                        .as_ref()
                        .map(|p| match &p.nickname {
                            Some(n) => format!("{} ({n})", p.product_name),
                            None => p.product_name.clone(),
                        })
                        .unwrap_or_default(),
                    opt(quantities.get(&card.id.as_uuid()).copied().flatten()),
                    money(card.value_one_time_cents),
                    money(card.weighted_value_cents),
                    next.as_ref()
                        .map(|n| n.kind.as_str().to_owned())
                        .unwrap_or_default(),
                    opt(next.as_ref().and_then(|n| n.due)),
                    card.stage_entered_at.to_string(),
                    opt(card.closed_at),
                    opt(card.lost_reason.clone()),
                ],
            );
        }
        Ok((out, cards.len()))
    }
}
