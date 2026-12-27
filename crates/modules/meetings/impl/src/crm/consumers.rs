//! Re-matching when the CRM's domains change (CC3 plan D6, MTG-FR-68): the consumer
//! `meetings.crm_domain` turns `crm.company.domain_added`, `crm.company.domain_removed` and
//! `crm.company.created` (which carries the new company's domains; the CRM announces those with
//! no `domain_added`) into a
//! cursor job that pages through the meetings with an external participant on that domain
//! (through the index on the lowered address domain), advances their input generation and
//! enqueues their match.
//!
//! `crm.company.merged` and `crm.person.merged` are consumed by `merged.rs` (G4b).

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_crm_api::{CompanyDomainAddedV1, CompanyDomainRemovedV1};
use wrapt_db::Tx;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_jobs::{JobCtx, JobDraft, JobError, JobHandler, JobSpec};

use crate::SCHEMA;
use crate::deps::{LateMeetings, MeetingsDeps};
use crate::failure::Failure;
use crate::settings::ensure_enabled;

/// The consumer name.
pub const CRM_DOMAIN_CONSUMER: &str = "meetings.crm_domain";
/// The cursor job: one page of meetings on a domain.
pub const CRM_REMATCH_DOMAIN_KIND: &str = "meetings.crm_rematch_domain";

const COMPANY_CREATED: &str = "crm.company.created";
const DOMAIN_ADDED: &str = "crm.company.domain_added";
const DOMAIN_REMOVED: &str = "crm.company.domain_removed";
/// Meetings re-matched per page.
const PAGE: i64 = 200;

/// Turns the CRM's domain events into re-match jobs.
#[must_use]
pub fn crm_domain_consumer(late: LateMeetings) -> ConsumerSpec {
    ConsumerSpec::new(
        CRM_DOMAIN_CONSUMER,
        EventFilter::Types(vec![COMPANY_CREATED, DOMAIN_ADDED, DOMAIN_REMOVED]),
        Arc::new(Domains(late)),
    )
}

struct Domains(LateMeetings);

fn retryable<T: std::fmt::Display>(error: T) -> HandlerError {
    tracing::warn!(%error, "the CRM domain consumer failed");
    HandlerError::retryable("the meetings store is unavailable")
}

/// The part of `crm.company.created` Meetings reads: the new company's domains.
#[derive(Deserialize)]
struct Created {
    #[serde(default)]
    domains: Vec<String>,
}

/// The domains an event is about, normalised; `None` for a payload that does not parse.
fn domains_of(event: &Event) -> Option<Vec<String>> {
    let raw = match event.event_type.as_str() {
        COMPANY_CREATED => {
            serde_json::from_value::<Created>(event.payload.clone())
                .ok()?
                .domains
        }
        DOMAIN_ADDED => vec![
            serde_json::from_value::<CompanyDomainAddedV1>(event.payload.clone())
                .ok()?
                .domain,
        ],
        DOMAIN_REMOVED => vec![
            serde_json::from_value::<CompanyDomainRemovedV1>(event.payload.clone())
                .ok()?
                .domain,
        ],
        _ => return None,
    };
    let mut domains: Vec<String> = raw
        .iter()
        .map(|d| d.trim().trim_matches('.').to_lowercase())
        .filter(|d| !d.is_empty())
        .collect();
    domains.sort();
    domains.dedup();
    Some(domains)
}

impl EventHandler for Domains {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the event type or version is unknown",
                ));
            }
            let domains = domains_of(event).ok_or_else(|| {
                HandlerError::permanent("the CRM domain event payload is invalid")
            })?;
            let deps = self
                .0
                .get()
                .ok_or_else(|| HandlerError::retryable("meetings are not wired yet"))?;
            let jobs = deps
                .jobs
                .get()
                .ok_or_else(|| HandlerError::retryable("the jobs handle is not bound yet"))?;
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            if crate::fence::is_set(&mut tx).await.map_err(retryable)? {
                // A purge is running (PL5): the event is acknowledged, nothing is queued.
                tx.rollback().await.map_err(retryable)?;
                return Ok(());
            }
            for domain in domains {
                jobs.enqueue(
                    &mut tx,
                    JobDraft::new(
                        CRM_REMATCH_DOMAIN_KIND,
                        &json!({"domain": domain, "after": null}),
                    )
                    .unique_key(&format!("crm_rematch_domain:{}:{domain}:start", event.id)),
                )
                .await
                .map_err(retryable)?;
            }
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}

#[derive(Deserialize)]
struct Args {
    domain: String,
    #[serde(default)]
    after: Option<Uuid>,
}

struct Rematch(MeetingsDeps);

impl JobHandler for Rematch {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: Args = job.args()?;
            let cx = Ctx::system(CRM_REMATCH_DOMAIN_KIND, self.0.clock.clone());
            if ensure_enabled(&self.0.settings, cx.principal()).is_err() {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = page(&self.0, &cx, &args.domain, args.after) => {
                    result.map_err(|e| e.job_error())
                }
            }
        })
    }
}

/// `meetings.crm_rematch_domain {domain, after}`: one page, then the job for the next.
#[must_use]
pub fn rematch_domain_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: CRM_REMATCH_DOMAIN_KIND,
            queue: "default",
            max_attempts: 5,
            timeout: Duration::from_secs(2 * 60),
            critical: false,
        },
        Arc::new(Rematch(deps)),
    )
}

/// A `LIKE` pattern for every subdomain of `domain` (`_`, `%` and `\` escaped).
fn subdomains(domain: &str) -> String {
    let mut pattern = String::from("%.");
    for c in domain.chars() {
        if matches!(c, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern
}

async fn page(
    deps: &MeetingsDeps,
    cx: &Ctx,
    domain: &str,
    after: Option<Uuid>,
) -> Result<(), Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    crate::fence::ensure_open(&mut tx).await?;
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT p.meeting_id FROM meetings.participant p \
         JOIN meetings.meeting m ON m.id = p.meeting_id AND m.merged_into IS NULL \
         WHERE p.email IS NOT NULL AND NOT p.internal \
           AND (lower(split_part(p.email, '@', 2)) = $1 \
                OR lower(split_part(p.email, '@', 2)) LIKE $2) \
           AND ($3::uuid IS NULL OR p.meeting_id > $3) \
         ORDER BY p.meeting_id LIMIT $4",
    )
    .bind(domain)
    .bind(subdomains(domain))
    .bind(after)
    .bind(PAGE)
    .fetch_all(&mut *tx)
    .await?;
    for id in &ids {
        super::rematch(deps, &mut tx, *id).await?;
    }
    if i64::try_from(ids.len()).unwrap_or(0) == PAGE
        && let (Some(last), Some(jobs)) = (ids.last(), deps.jobs.get())
    {
        jobs.enqueue(
            &mut tx,
            JobDraft::new(
                CRM_REMATCH_DOMAIN_KIND,
                &json!({"domain": domain, "after": last}),
            )
            .unique_key(&format!("crm_rematch_domain:{domain}:{last}")),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}
