//! Seams for the integration tests. Not part of the module's API: the MCP tools of the partner
//! pipeline call the same service functions through the same guard.

use std::future::Future;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_campaigns_api::{AccessInput, CampaignsError};
use wrapt_core::{Ctx, Version};

pub use crate::service::partner_access::FailAt;

use crate::CampaignsDeps;
use crate::service::Service;
use crate::service::request::Request;

/// Runs `work` as one agent tool call with idempotency key `key`: replay, rate limit, and the
/// recording of its result, exactly as the MCP write tools do.
///
/// # Errors
/// What `work` returns, or the guard's own refusals.
pub async fn guarded<F, Fut>(
    deps: &CampaignsDeps,
    cx: &Ctx,
    tool: &'static str,
    key: &str,
    args: &Value,
    work: F,
) -> Result<Value, CampaignsError>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<Value, CampaignsError>>,
{
    let request = Request::new(cx, tool, key, args, None, None)?;
    Service::new(deps.clone())
        .guarded::<_, _, CampaignsError>(cx, request, work)
        .await
}

/// The `propose_access` tool call: the stored result is `{status, campaign, partner_id, proposal}`.
///
/// # Errors
/// As the tool: `NotFound`, `Forbidden`, `Closed`, `VersionConflict`, `Invalid`,
/// `AccessProposalPending`.
#[allow(clippy::too_many_arguments)]
pub async fn propose_access(
    deps: &CampaignsDeps,
    cx: &Ctx,
    key: &str,
    campaign: &str,
    partner: Uuid,
    version: Version,
    access: &AccessInput,
    fail: Option<FailAt>,
) -> Result<Value, CampaignsError> {
    let args = json!({
        "campaign": campaign, "partner_id": partner, "version": version, "access": access,
    });
    let s = Service::new(deps.clone());
    let run = guarded(deps, cx, "campaigns.propose_access", key, &args, || async {
        let p = s
            .propose_access_audited(cx, campaign, partner, version, access)
            .await?;
        Ok(json!({
            "status": if p.recorded { "recorded" } else { "proposed" },
            "campaign": campaign, "partner_id": partner, "proposal": p.proposal.key,
        }))
    });
    match fail {
        Some(at) => Box::pin(crate::service::partner_access::with_failpoint(at, run)).await,
        None => run.await,
    }
}

/// Runs `run` (a tool call) with a failure injected at `at`.
pub async fn failing<T>(at: FailAt, run: impl Future<Output = T>) -> T {
    crate::service::partner_access::with_failpoint(at, run).await
}

/// The campaigns service working in the project `selector` names, as a request with `?project=`
/// does.
#[must_use]
pub fn service_in_project(
    deps: CampaignsDeps,
    selector: Option<&str>,
) -> std::sync::Arc<dyn wrapt_campaigns_api::CampaignsService> {
    std::sync::Arc::new(Service::new(deps).in_project(selector.map(str::to_owned)))
}

/// Maps (or with `None` clears the mapping of) an imported ad object, carrying its stored days:
/// the service-level move with the edit-rights checks on every campaign touched.
///
/// # Errors
/// `NotFound`, `Forbidden`, `Closed` (a closed campaign is frozen), `Unavailable`.
pub async fn map_object(
    deps: &CampaignsDeps,
    cx: &Ctx,
    object: Uuid,
    campaign: Option<&str>,
) -> Result<(), CampaignsError> {
    Service::new(deps.clone())
        .map_object_in(cx, object, campaign)
        .await
        .map_err(CampaignsError::from)
}

/// Switches an ad account on (the admin's PATCH, a later task): `active` with the backfill cursor
/// set, or `blocked_currency` when its currency differs from the project's. Returns the status.
///
/// # Errors
/// `NotFound`, `Unavailable`.
pub async fn switch_account_on(
    deps: &CampaignsDeps,
    cx: &Ctx,
    account: Uuid,
    backfill_from: Option<wrapt_core::Date>,
) -> Result<String, CampaignsError> {
    let s = Service::new(deps.clone());
    let caller = cx.clone();
    let worker = s.clone();
    let (status, notices) = crate::service::in_tx(&deps.db, cx, move |tx| {
        let (s, cx) = (worker.clone(), caller.clone());
        Box::pin(async move {
            let mut notices = Vec::new();
            let status = s
                .switch_account_on(tx, &cx, account, backfill_from, &mut notices)
                .await?;
            Ok((status, notices))
        })
    })
    .await
    .map_err(CampaignsError::from)?;
    crate::import::status::deliver(&s.deps, cx, &notices).await;
    Ok(status)
}
