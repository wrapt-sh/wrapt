//! The `campaigns.ad_import` consumer (plan D2, D3, D6): one consumer for both ad-report events, so
//! a run's day items are always handled before its completion item (feed order). A day item is
//! staged; a completion item promotes the run; a discovery item creates the `off` ad accounts of the
//! event's project and refreshes their facts. The purge fence defers the event with its cursor kept,
//! and the dedupe row is written in the same transaction as the effect.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_campaigns_api::CampaignsError;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_events::{
    ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError, dedupe,
};
use wrapt_integrations_api::ads::{AdAccountFactV1, AdReportDayV1, AdReportRunV1, AdRunKind};
use wrapt_integrations_api::events::{AD_REPORT_DAY_SYNCED, AD_REPORT_RUN_COMPLETED};

use super::repo;
use super::stage;
use super::status::{self, Notice, change_status};
use super::tick::CONNECTOR_NOT_RUNNING;
use crate::repo::project_of;
use crate::service::{Failure, Service};
use crate::{LateCampaigns, SCHEMA};

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const AD_IMPORT_CONSUMER: &str = "campaigns.ad_import";

/// The `campaigns.ad_import` consumer over the late-bound module handles.
#[must_use]
pub fn ad_import_consumer(late: LateCampaigns) -> ConsumerSpec {
    ConsumerSpec::new(
        AD_IMPORT_CONSUMER,
        EventFilter::Types(vec![AD_REPORT_DAY_SYNCED, AD_REPORT_RUN_COMPLETED]),
        Arc::new(Importer(late)),
    )
}

struct Importer(LateCampaigns);

fn retryable<T>(_: T) -> HandlerError {
    HandlerError::retryable("the ad import is unavailable")
}

/// A failure of the work: a set fence defers, anything else is retried.
fn work_failed(f: &Failure) -> HandlerError {
    match f {
        Failure::Error(CampaignsError::Disabled) => {
            HandlerError::defer("the campaigns purge fence is set")
        }
        _ => HandlerError::retryable("the ad import is unavailable"),
    }
}

fn valid_fact(f: &AdAccountFactV1) -> bool {
    !f.platform_account_id.is_empty()
        && f.platform_account_id.chars().count() <= 200
        && f.currency.len() == 3
        && f.currency.bytes().all(|b| b.is_ascii_uppercase())
        && !f.timezone.is_empty()
        && f.timezone.chars().count() <= 100
}

impl Service {
    /// Account discovery: creates `off` accounts of `project`, refreshes the facts of the known
    /// ones, re-evaluates their currency and lets an account the connector can read again resume.
    async fn discovery_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        project: Uuid,
        done: &AdReportRunV1,
        notices: &mut Vec<Notice>,
    ) -> Result<(), Failure> {
        let now = cx.now();
        let mut company: Option<String> = None;
        for f in done.accounts.iter().filter(|f| valid_fact(f)) {
            let known = repo::account_by_platform(
                tx,
                project,
                &done.platform,
                &f.platform_account_id,
                true,
            )
            .await?;
            let Some(account) = known else {
                sqlx::query(
                    "INSERT INTO campaigns.ad_account (id, project_id, connection_ref, platform, platform_account_id, \
                     name, currency, timezone, token_expires_at, created_at, updated_at) \
                     VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$10)",
                )
                .bind(Uuid::now_v7())
                .bind(project)
                .bind(done.connection_id)
                .bind(&done.platform)
                .bind(&f.platform_account_id)
                .bind(f.name.chars().take(500).collect::<String>())
                .bind(&f.currency)
                .bind(&f.timezone)
                .bind(done.token_expires_at)
                .bind(now)
                .execute(&mut **tx)
                .await?;
                continue;
            };
            sqlx::query(
                "UPDATE campaigns.ad_account SET connection_ref = $2, name = $3, currency = $4, timezone = $5, \
                 token_expires_at = coalesce($6, token_expires_at), updated_at = $7 WHERE id = $1",
            )
            .bind(account.id)
            .bind(done.connection_id)
            .bind(f.name.chars().take(500).collect::<String>())
            .bind(&f.currency)
            .bind(&f.timezone)
            .bind(done.token_expires_at)
            .bind(now)
            .execute(&mut **tx)
            .await?;
            let Some(account) = repo::account_by_id(tx, account.id, false).await? else {
                continue;
            };
            // The connector answered for this account: the states that only said it could not.
            let resumes = account.status == "needs_reauth"
                || (account.status == "needs_setup"
                    && account.status_detail == CONNECTOR_NOT_RUNNING)
                || (account.status == "unavailable" && f.status != "disabled");
            if resumes {
                change_status(&self.deps.events, tx, &account, "active", "", now, notices).await?;
            }
            let account = repo::account_by_id(tx, account.id, false)
                .await?
                .unwrap_or(account);
            if account.status == "active" && f.status == "disabled" {
                change_status(
                    &self.deps.events,
                    tx,
                    &account,
                    "unavailable",
                    "The platform says the account is disabled",
                    now,
                    notices,
                )
                .await?;
                continue;
            }
            if matches!(account.status.as_str(), "active" | "blocked_currency") {
                if company.is_none() {
                    company = Some(self.company_currency(Some(project)).await?);
                }
                let same = company.as_deref() == Some(account.currency.as_str());
                if account.status == "active" && !same {
                    change_status(
                        &self.deps.events,
                        tx,
                        &account,
                        "blocked_currency",
                        "The account currency differs from the project's",
                        now,
                        notices,
                    )
                    .await?;
                } else if account.status == "blocked_currency" && same {
                    change_status(&self.deps.events, tx, &account, "active", "", now, notices)
                        .await?;
                }
            }
        }
        Ok(())
    }

    /// Applies one ad-report event of `project` in the consumer's transaction.
    async fn ad_event_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        event: &Event,
        notices: &mut Vec<Notice>,
    ) -> Result<(), HandlerError> {
        let project = project_of(event.acl.project_id);
        if event.event_type == AD_REPORT_DAY_SYNCED {
            let item: AdReportDayV1 = serde_json::from_value(event.payload.clone())
                .map_err(|_| HandlerError::unsupported("the ad day payload is malformed"))?;
            stage::stage_item(tx, project, &item, cx.now())
                .await
                .map_err(|f| work_failed(&f))?;
        } else {
            let done: AdReportRunV1 = serde_json::from_value(event.payload.clone())
                .map_err(|_| HandlerError::unsupported("the ad run payload is malformed"))?;
            match done.kind {
                AdRunKind::Discovery => self
                    .discovery_in(tx, cx, project, &done, notices)
                    .await
                    .map_err(|f| work_failed(&f))?,
                AdRunKind::Report => self
                    .report_completed(tx, cx, project, &done, notices)
                    .await
                    .map_err(|f| work_failed(&f))?,
            }
        }
        Ok(())
    }
}

impl EventHandler for Importer {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported("the ad event version is unknown"));
            }
            let deps = self
                .0
                .deps()
                .ok_or_else(|| HandlerError::retryable("campaigns is not wired yet"))?;
            let service = Service::new(deps.clone());
            // The module's clock, so every timestamp of the import follows one clock.
            let work_cx = Ctx::system(AD_IMPORT_CONSUMER, deps.clock.clone());
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            // The purge fence: the event waits with its cursor kept (deferred, no attempt used).
            if crate::fence::is_set(&mut tx).await.map_err(retryable)? {
                tx.rollback().await.map_err(retryable)?;
                return Err(HandlerError::defer("the campaigns purge fence is set"));
            }
            if !dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            let mut notices = Vec::new();
            if let Err(e) = service
                .ad_event_in(&mut tx, &work_cx, event, &mut notices)
                .await
            {
                let _ = tx.rollback().await;
                return Err(e);
            }
            tx.commit().await.map_err(retryable)?;
            status::deliver(deps, &work_cx, &notices).await;
            Ok(())
        })
    }
}
