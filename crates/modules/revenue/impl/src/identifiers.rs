//! The Stripe customers of an organization in the Directory (ADR-0126 section 7): Revenue asserts
//! `revenue.stripe_customer` = `<source key>:<customer id>` on the organization a customer's
//! current link names.
//!
//! [`crate::links::replace_link`] is the only writer of the links, and it calls [`follow`] in the
//! same transaction, so the two cannot differ. The job `revenue.directory_identifiers` asserts
//! the links that were made before (and what a purge of the Directory took); it changes nothing
//! when everything is in place. Revenue names records the Directory has and never creates one.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_directory_api::{AssertionMethod, DirectoryError, DirectoryWrites, PlaceIdentifier};
use wrapt_jobs::{
    JobCtx, JobDraft, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule,
};
use wrapt_revenue_api::RevenueError;

use crate::links::{CompanyMethod, CompanySide};
use crate::service::unavailable;
use crate::{RevenueDeps, SCHEMA};

/// The identifier kind of the manifest.
pub(crate) const STRIPE_CUSTOMER: &str = "revenue.stripe_customer";
/// The back-fill's job kind and schedule name.
pub const DIRECTORY_IDENTIFIERS: &str = "revenue.directory_identifiers";
/// Links per transaction.
const BATCH: i64 = 500;

const fn method(method: CompanyMethod) -> AssertionMethod {
    match method {
        CompanyMethod::Manual => AssertionMethod::Manual,
        CompanyMethod::AccountCompany => AssertionMethod::Plugin,
        CompanyMethod::CrmResolverDomain => AssertionMethod::DomainExact,
    }
}

fn placement(
    source: &str,
    customer: &str,
    old: Option<Uuid>,
    new: Option<&CompanySide>,
) -> PlaceIdentifier {
    PlaceIdentifier {
        kind: STRIPE_CUSTOMER.to_owned(),
        value: format!("{source}:{customer}"),
        from: old,
        to: new.map(|c| c.id),
        method: new.map_or(AssertionMethod::Plugin, |c| method(c.method)),
        // The column holds three decimals.
        #[allow(clippy::cast_possible_truncation)]
        confidence: new.map(|c| c.confidence as f32),
    }
}

/// What a refusal of the Directory means for the link that is being written: an answer that
/// leaves the transaction usable never fails the link (the Directory is being purged, or a value
/// it does not take); the back-fill asserts the link later. Anything else fails it.
fn settle(result: Result<(), DirectoryError>) -> Result<(), RevenueError> {
    match result {
        Err(e) if e.aborts_transaction() => Err(unavailable(e)),
        Err(error) => {
            tracing::warn!(%error, "the directory did not take a stripe customer");
            Ok(())
        }
        Ok(()) => Ok(()),
    }
}

/// Moves the customer's identifier with its link, in the link's transaction.
pub(crate) async fn follow(
    deps: &RevenueDeps,
    tx: &mut Tx,
    source: &str,
    customer: &str,
    old: Option<&CompanySide>,
    new: Option<&CompanySide>,
) -> Result<(), RevenueError> {
    let Some(directory) = deps
        .directory
        .as_ref()
        .filter(|_| old.is_some() || new.is_some())
    else {
        return Ok(());
    };
    let item = placement(source, customer, old.map(|c| c.id), new);
    settle(directory.place_identifiers(tx, &[item]).await.map(|_| ()))
}

/// Deletes the customer's identifier with its history (an erasure).
pub(crate) async fn forget(
    deps: &RevenueDeps,
    tx: &mut Tx,
    source: &str,
    customer: &str,
) -> Result<(), RevenueError> {
    let Some(directory) = &deps.directory else {
        return Ok(());
    };
    let values = [format!("{source}:{customer}")];
    settle(
        directory
            .forget_identifiers(tx, STRIPE_CUSTOMER, &values)
            .await,
    )
}

#[derive(sqlx::FromRow)]
struct LinkRow {
    id: Uuid,
    key: String,
    stripe_customer_id: String,
    company_id: Uuid,
    company_key: Option<String>,
    company_method: String,
    company_confidence: Option<f64>,
}

struct BackFill(RevenueDeps);

fn failed(error: impl std::fmt::Display) -> JobError {
    tracing::warn!(%error, "a batch of stripe customers did not reach the directory");
    JobError::retryable("the stripe customers did not reach the directory")
}

impl BackFill {
    async fn run(&self, cx: &Ctx, stop: impl Fn() -> bool) -> Result<u64, JobError> {
        let deps = &self.0;
        let Some(directory) = &deps.directory else {
            return Ok(0);
        };
        let (mut after, mut moved) = (None::<Uuid>, 0);
        loop {
            if stop() {
                return Err(JobError::Cancelled);
            }
            let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(failed)?;
            if crate::fence::is_set(&mut tx).await.map_err(failed)? {
                return Err(JobError::Cancelled);
            }
            // The shared row locks hold back whoever changes one of these links, and its own
            // `follow`, until this transaction has committed.
            let rows: Vec<LinkRow> = sqlx::query_as(
                "SELECT l.id, s.key, l.stripe_customer_id, l.company_id, l.company_key,
                        l.company_method, l.company_confidence::float8 AS company_confidence
                 FROM revenue.customer_link l JOIN revenue.source s ON s.id = l.source_id
                 WHERE l.valid_to IS NULL AND l.company_id IS NOT NULL
                   AND ($1::uuid IS NULL OR l.id > $1)
                 ORDER BY l.id LIMIT $2 FOR SHARE OF l",
            )
            .bind(after)
            .bind(BATCH)
            .fetch_all(&mut *tx)
            .await
            .map_err(failed)?;
            let Some(last) = rows.last().map(|r| r.id) else {
                return Ok(moved);
            };
            let items: Vec<PlaceIdentifier> = rows
                .into_iter()
                .filter_map(|r| {
                    let company = CompanySide {
                        id: r.company_id,
                        key: r.company_key.unwrap_or_default(),
                        method: CompanyMethod::parse(&r.company_method)?,
                        confidence: r.company_confidence.unwrap_or(1.0),
                    };
                    Some(placement(
                        &r.key,
                        &r.stripe_customer_id,
                        None,
                        Some(&company),
                    ))
                })
                .collect();
            moved += place(directory.as_ref(), &mut tx, &items).await?;
            tx.commit().await.map_err(failed)?;
            after = Some(last);
        }
    }
}

/// Places a batch; a value the Directory refuses is left out on its own, not with its batch.
async fn place(
    directory: &dyn DirectoryWrites,
    tx: &mut Tx,
    items: &[PlaceIdentifier],
) -> Result<u64, JobError> {
    match directory.place_identifiers(tx, items).await {
        Ok(moved) => return Ok(moved),
        Err(DirectoryError::Invalid(_)) => {}
        Err(e) => return Err(failed(e)),
    }
    let mut moved = 0;
    for item in items {
        match directory
            .place_identifiers(tx, std::slice::from_ref(item))
            .await
        {
            Ok(n) => moved += n,
            Err(DirectoryError::Invalid(error)) => {
                tracing::warn!(%error, "the directory did not take a stripe customer");
            }
            Err(e) => return Err(failed(e)),
        }
    }
    Ok(moved)
}

impl JobHandler for BackFill {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let system = Ctx::system(DIRECTORY_IDENTIFIERS, self.0.clock.clone());
            let moved = self.run(&system, || cx.cancelled().is_cancelled()).await?;
            if moved > 0 {
                tracing::info!(moved, "stripe customers asserted in the directory");
            }
            Ok(())
        })
    }
}

/// The `revenue.directory_identifiers` kind and its handler (idempotent).
#[must_use]
pub fn directory_identifiers_job(deps: RevenueDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: DIRECTORY_IDENTIFIERS,
            queue: "maintenance",
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(BackFill(deps)),
    )
}

/// Every hour. A missed fire runs once, a running job is not doubled.
#[must_use]
pub fn directory_identifiers_schedule() -> StaticSchedule {
    StaticSchedule {
        name: DIRECTORY_IDENTIFIERS,
        cron: "17 * * * *",
        timezone: "UTC",
        kind: DIRECTORY_IDENTIFIERS,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

/// Asks for the back-fill now: the composition calls it when Revenue is enabled. The job stays
/// held until the gate opens.
///
/// # Errors
/// A database or job failure, as text.
pub async fn request_directory_identifiers(
    deps: &RevenueDeps,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
) -> Result<(), String> {
    let jobs = deps.jobs.get().ok_or("the jobs are not bound")?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
        .await
        .map_err(|e| e.to_string())?;
    if crate::fence::is_set(&mut tx)
        .await
        .map_err(|e| e.to_string())?
    {
        return Ok(());
    }
    jobs.enqueue(
        &mut tx,
        JobDraft::new(DIRECTORY_IDENTIFIERS, &json!({}))
            .unique_key(&format!("identifiers:{started}")),
    )
    .await
    .map_err(|e| format!("{e:?}"))?;
    tx.commit().await.map_err(|e| e.to_string())
}
