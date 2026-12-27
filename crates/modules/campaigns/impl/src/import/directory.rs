//! Campaigns' implementation of [`AdImportDirectory`] (plan D3, D9): what the connector reads
//! next, and how it reports a failure that produced no completion item. System callers only. The
//! app binds it into the connectors' late handle (a later task).

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::ads::{
    AdImportDirectory, AdReachRequest, AdRequestKind, AdRunRequest, FailureKind,
};
use wrapt_integrations_api::dto::ConnectionId;

use super::apply::fail_run;
use super::repo;
use super::status::{self, change_status};
use crate::CampaignsDeps;
use crate::service::{Failure, Service};

/// The directory over the module's handles.
pub struct CampaignsAdImport {
    service: Service,
}

/// The directory as the trait object the connectors hold.
#[must_use]
pub fn ad_import_directory(deps: CampaignsDeps) -> Arc<dyn AdImportDirectory> {
    Arc::new(CampaignsAdImport {
        service: Service::new(deps),
    })
}

/// The platform a provider id reads (`meta_ads` reads `meta`).
fn platform_of(provider: &str) -> Option<&'static str> {
    match provider {
        "meta_ads" => Some("meta"),
        "google_ads" => Some("google"),
        "linkedin_ads" => Some("linkedin"),
        _ => None,
    }
}

fn internal<T>(_: T) -> IntegrationsError {
    tracing::error!("campaigns import failed");
    IntegrationsError::Internal
}

fn failure(f: Failure) -> IntegrationsError {
    match f {
        Failure::Error(wrapt_campaigns_api::CampaignsError::Disabled) => {
            IntegrationsError::Unavailable
        }
        other => internal(other),
    }
}

fn kind_of(kind: &str) -> AdRequestKind {
    match kind {
        "daily" => AdRequestKind::Daily,
        "backfill" => AdRequestKind::Backfill,
        "remap" => AdRequestKind::Remap,
        _ => AdRequestKind::Resync,
    }
}

#[async_trait]
impl AdImportDirectory for CampaignsAdImport {
    async fn plan(
        &self,
        cx: &Ctx,
        provider: &str,
        connection_id: ConnectionId,
    ) -> Result<Vec<AdRunRequest>, IntegrationsError> {
        if !cx.principal().is_system() {
            return Err(IntegrationsError::Forbidden);
        }
        let Some(platform) = platform_of(provider) else {
            return Ok(Vec::new());
        };
        let svc = &self.service;
        if !svc.deps.settings.is_on(&crate::ENABLED, cx.principal()) {
            return Ok(Vec::new());
        }
        let now = cx.now();
        // The fence: nothing is handed out (and nothing marked) while a purge runs.
        let mut tx = match svc.begin(cx).await {
            Ok(tx) => tx,
            Err(Failure::Error(wrapt_campaigns_api::CampaignsError::Disabled)) => {
                return Ok(Vec::new());
            }
            Err(e) => return Err(failure(e)),
        };
        let accounts: Vec<repo::AccountRow> = sqlx::query_as(
            "SELECT id, project_id, connection_ref, platform, platform_account_id, name, currency, timezone, \
             status, status_detail, backfill_from, backfill_cursor, last_success_at, token_expires_at \
             FROM campaigns.ad_account WHERE connection_ref = $1 AND platform = $2 AND status = 'active' \
             ORDER BY created_at, id",
        )
        .bind(connection_id.as_uuid())
        .bind(platform)
        .fetch_all(&mut *tx)
        .await
        .map_err(internal)?;
        let mut out = Vec::new();
        for a in &accounts {
            for run in repo::open_runs(&mut tx, a.id).await.map_err(failure)? {
                repo::mark_running(&mut tx, run.id, now)
                    .await
                    .map_err(failure)?;
                let want_reach = reach_wanted(&mut tx, a, &run, now).await.map_err(failure)?;
                out.push(AdRunRequest {
                    run_id: run.id,
                    platform_account_id: a.platform_account_id.clone(),
                    kind: kind_of(&run.kind),
                    window_from: run.window_from,
                    window_to: run.window_to,
                    want_reach,
                    project: a.project_id,
                });
            }
        }
        tx.commit().await.map_err(internal)?;
        Ok(out)
    }

    async fn report_failure(
        &self,
        cx: &Ctx,
        run_id: Uuid,
        kind: FailureKind,
        detail: &str,
    ) -> Result<(), IntegrationsError> {
        if !cx.principal().is_system() {
            return Err(IntegrationsError::Forbidden);
        }
        let svc = &self.service;
        let now = cx.now();
        let mut notices = Vec::new();
        let mut tx = match svc.begin(cx).await {
            Ok(tx) => tx,
            Err(e) => return Err(failure(e)),
        };
        let Some(run) = repo::run_by_id(&mut tx, run_id, true)
            .await
            .map_err(failure)?
        else {
            return Ok(());
        };
        let Some(account) = repo::account_by_id(&mut tx, run.ad_account_id, true)
            .await
            .map_err(failure)?
        else {
            return Ok(());
        };
        if account.status == "off" && matches!(run.status.as_str(), "requested" | "running") {
            // An administrator switched the account off meanwhile: that stays, whatever the
            // connector found out late (M5).
            fail_run(&mut tx, run.id, "switched_off", now)
                .await
                .map_err(failure)?;
        } else if matches!(run.status.as_str(), "requested" | "running") {
            // The detail is a short safe text; it is kept to a bounded length.
            let detail: String = detail.chars().take(200).collect();
            match kind {
                // The run stays requested: the connector asks again after its delay.
                FailureKind::Throttled => {}
                FailureKind::TokenInvalid => {
                    change_status(
                        &self.service.deps.events,
                        &mut tx,
                        &account,
                        "needs_reauth",
                        &detail,
                        now,
                        &mut notices,
                    )
                    .await
                    .map_err(failure)?;
                    fail_run(&mut tx, run.id, "token_invalid", now)
                        .await
                        .map_err(failure)?;
                }
                FailureKind::SchemaError => {
                    change_status(
                        &self.service.deps.events,
                        &mut tx,
                        &account,
                        "unavailable",
                        "The platform answered in an unexpected shape",
                        now,
                        &mut notices,
                    )
                    .await
                    .map_err(failure)?;
                    fail_run(&mut tx, run.id, "schema_error", now)
                        .await
                        .map_err(failure)?;
                }
            }
        }
        tx.commit().await.map_err(internal)?;
        status::deliver(&svc.deps, cx, &notices).await;
        Ok(())
    }
}

/// Reach to read with a run: each mapped object over its mapped campaign's own dates (start to
/// end, the end capped at yesterday of the account's day; no end means yesterday), whatever the
/// run's spend window is. A campaign with no start date gets no request, and neither does one that
/// starts after yesterday. Backfill steps read none.
async fn reach_wanted(
    tx: &mut wrapt_db::Tx,
    account: &repo::AccountRow,
    run: &repo::RunRow,
    now: wrapt_core::Timestamp,
) -> Result<Vec<AdReachRequest>, Failure> {
    if run.kind == "backfill" {
        return Ok(Vec::new());
    }
    let (today, _) = super::tick::local(now, &account.timezone);
    let yesterday = super::tick::add_days(today, -1);
    let rows: Vec<(String, Option<wrapt_core::Date>, Option<wrapt_core::Date>)> = sqlx::query_as(
        "SELECT o.platform_object_id, c.start_date, c.end_date FROM campaigns.platform_object o \
             JOIN campaigns.ad_mapping m ON m.platform_object_id = o.id \
             JOIN campaigns.campaign c ON c.id = m.campaign_id \
             WHERE o.ad_account_id = $1 AND c.deleted_at IS NULL ORDER BY o.platform_object_id",
    )
    .bind(account.id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(object_id, start, end)| {
            let from = start?;
            let to = end.map_or(yesterday, |e| e.min(yesterday));
            (from <= to).then_some(AdReachRequest {
                object_id,
                from,
                to,
            })
        })
        .collect())
}
