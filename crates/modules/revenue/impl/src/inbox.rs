//! The Revenue Inbox (plan DT7c J3, C14): `revenue.sync_failed` and `revenue.checks_failed` go to
//! the revenue admins (org admins that hold `dc:revenue`) when Stripe sync or the build breaks,
//! and `revenue.unmapped_digest` lists the largest unmapped customers once a week.
//!
//! A describer is pure and cannot look people up, so the `revenue.inbox` consumer raises through
//! `InboxService` (the way Threads does for its alerts). One item per incident: the dedupe key is
//! `sync:<source warehouse id>` or `checks:<build kind>`, so a repeat updates the open item. An incident
//! ends on recovery: `revenue.source.resumed` and `revenue.build.published` resolve it, and the
//! condition checks answer the same question when a snooze ends (source active with no failure
//! streak, a newer build of the kind published). Titles carry the source label or build number;
//! no emails, no Stripe ids.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_db::Tx;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_revenue_api::{
    BuildFailedV1, BuildPublishedV1, RevenueMapping, SourceResumedV1, SyncFailedV1, TestsFailedV1,
};
use wrapt_shell_api::{
    Channel, ConditionCheck, ConditionItem, InboxClass, InboxDraft, InboxService, InboxTypeSpec,
    Lifecycle, PrimaryAction, Severity,
};

use crate::consumer::LateRevenue;
use crate::{RevenueDeps, SCHEMA};

/// Stripe sync broke for a source: webhooks missing, a paused cursor or credentials, drift.
pub const SYNC_FAILED: &str = "revenue.sync_failed";
/// A build failed or critical tests failed.
pub const CHECKS_FAILED: &str = "revenue.checks_failed";
/// The weekly list of the largest unmapped customers.
pub const UNMAPPED_DIGEST: &str = "revenue.unmapped_digest";
/// The consumer's name.
pub const INBOX_CONSUMER: &str = "revenue.inbox";
/// The digest's job kind.
pub const UNMAPPED_DIGEST_JOB: &str = "revenue.unmapped_digest";

const FAILURE_CHANNELS: &[Channel] = &[Channel::InApp, Channel::EmailImmediate];
const DIGEST_CHANNELS: &[Channel] = &[Channel::InApp, Channel::EmailDigest];
/// The inbox keeps 2 KB of body; leave room for the ellipsis.
const BODY_MAX: usize = 1900;
/// Customers named in the digest.
const DIGEST_SIZE: u32 = 5;

/// The Revenue Inbox types, registered by the shell adapter before its registry is built.
#[must_use]
pub fn inbox_types() -> Vec<InboxTypeSpec> {
    vec![
        InboxTypeSpec {
            id: SYNC_FAILED,
            class: InboxClass::Alert,
            severity: Severity::Bad,
            lifecycle: Lifecycle::Condition,
            group_key: None,
            default_channels: FAILURE_CHANNELS,
            resolve_on: &[],
            rate_limit_per_hour: 20,
            done_allowed: false,
        },
        InboxTypeSpec {
            id: CHECKS_FAILED,
            class: InboxClass::Alert,
            severity: Severity::Bad,
            lifecycle: Lifecycle::Condition,
            group_key: None,
            default_channels: FAILURE_CHANNELS,
            resolve_on: &[],
            rate_limit_per_hour: 20,
            done_allowed: false,
        },
        InboxTypeSpec {
            id: UNMAPPED_DIGEST,
            class: InboxClass::ActionItem,
            severity: Severity::Info,
            lifecycle: Lifecycle::Event,
            group_key: None,
            default_channels: DIGEST_CHANNELS,
            resolve_on: &[],
            rate_limit_per_hour: 5,
            done_allowed: true,
        },
    ]
}

/// The people the failure alerts go to.
#[async_trait]
pub trait RevenueAdmins: Send + Sync {
    /// Active org admins that hold `dc:revenue`.
    ///
    /// # Errors
    /// The directory cannot be read.
    async fn revenue_admins(&self) -> Result<Vec<UserId>, String>;
}

type Bound = (Arc<dyn InboxService>, Arc<dyn RevenueAdmins>);

/// The Inbox service and the admin directory, bound once the platform exists (the consumer and
/// the job are registered before it does).
#[derive(Clone, Default)]
pub struct LateInbox(Arc<OnceLock<Bound>>);

impl std::fmt::Debug for LateInbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateInbox")
            .field("bound", &self.0.get().is_some())
            .finish()
    }
}

impl LateInbox {
    /// An unbound handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the services once; returns whether this call bound them.
    pub fn bind(&self, inbox: Arc<dyn InboxService>, admins: Arc<dyn RevenueAdmins>) -> bool {
        self.0.set((inbox, admins)).is_ok()
    }

    fn get(&self) -> Option<&Bound> {
        self.0.get()
    }
}

fn retryable<T: std::fmt::Debug>(failure: T) -> HandlerError {
    tracing::warn!(?failure, "a revenue Inbox step failed");
    HandlerError::retryable("the Inbox or the revenue store is unavailable")
}

fn clip(mut text: String) -> String {
    if text.len() > BODY_MAX {
        let mut end = BODY_MAX;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push('…');
    }
    text
}

fn draft(
    type_id: &str,
    recipients: Vec<UserId>,
    dedupe_key: String,
    title: String,
    body: String,
) -> InboxDraft {
    InboxDraft {
        project_id: None,
        type_id: type_id.to_owned(),
        recipients,
        subject_ref: None,
        source_ref: None,
        title,
        body_md: clip(body),
        due_at: None,
        group_vars: Default::default(),
        primary_action: PrimaryAction::Open,
        dedupe_key: Some(dedupe_key),
        test: false,
    }
}

/// The `revenue.inbox` consumer: failures raise, recoveries resolve.
#[must_use]
pub fn inbox_consumer(late: LateRevenue, inbox: LateInbox) -> ConsumerSpec {
    ConsumerSpec::new(
        INBOX_CONSUMER,
        EventFilter::Types(vec![
            "revenue.sync.failed",
            "revenue.build.failed",
            "revenue.tests.failed",
            "revenue.build.published",
            "revenue.source.resumed",
        ]),
        Arc::new(InboxConsumer { late, inbox }),
    )
}

struct InboxConsumer {
    late: LateRevenue,
    inbox: LateInbox,
}

enum Step {
    Raise(Box<InboxDraft>),
    Resolve(&'static str, String),
    Nothing,
}

async fn source_label(
    tx: &mut Tx,
    source_id: uuid::Uuid,
    fallback: &str,
) -> Result<String, HandlerError> {
    let label: Option<String> =
        sqlx::query_scalar("SELECT label FROM revenue.source WHERE id = $1")
            .bind(source_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(retryable)?;
    Ok(label.unwrap_or_else(|| fallback.to_owned()))
}

/// The warehouse identity of a source (ADR-0112 "PJ8h notes"): the key of a sync incident's
/// dedupe item, because a key alone no longer names one source. Equal to the key for every source
/// made before PJ8h, so open items keep their dedupe key.
async fn warehouse_id(
    tx: &mut Tx,
    source_id: uuid::Uuid,
    fallback: &str,
) -> Result<String, HandlerError> {
    let id: Option<String> =
        sqlx::query_scalar("SELECT warehouse_id FROM revenue.source WHERE id = $1")
            .bind(source_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(retryable)?;
    Ok(id.unwrap_or_else(|| fallback.to_owned()))
}

async fn build_kind(tx: &mut Tx, build_id: uuid::Uuid) -> Result<Option<String>, HandlerError> {
    sqlx::query_scalar("SELECT kind FROM revenue.build WHERE id = $1")
        .bind(build_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(retryable)
}

fn sync_text(p: &SyncFailedV1, label: &str) -> String {
    match p.kind.as_str() {
        "webhook" => format!(
            "No Stripe webhook has reached {label} for more than 15 minutes (since {}). Events are \
             still pulled, but revenue data lags until webhooks resume.",
            p.since
        ),
        "credentials" => format!(
            "Stripe rejected the credentials of {label}; the source is paused (since {}). Replace \
             the key and resume the source.",
            p.since
        ),
        "cursor" => format!(
            "The Events API cursor of {label} is paused after repeated failures (since {}).",
            p.since
        ),
        "drift" => {
            let share = p.drift_ratio.map_or_else(String::new, |r| {
                format!("{:.0}% of the re-read objects", r * 100.0)
            });
            format!(
                "{share} of {label} differed from the stored copy in the nightly sweep. Webhooks \
                 may be missing events."
            )
        }
        other => format!("Syncing {label} failed ({other}) since {}.", p.since),
    }
}

impl InboxConsumer {
    async fn step(&self, event: &Event, tx: &mut Tx) -> Result<Step, HandlerError> {
        let decode = |e: serde_json::Error| {
            tracing::warn!(error = %e, "a revenue event does not decode");
            HandlerError::permanent("the revenue event does not decode")
        };
        Ok(match event.event_type.as_str() {
            "revenue.sync.failed" => {
                let p: SyncFailedV1 =
                    serde_json::from_value(event.payload.clone()).map_err(decode)?;
                let label = source_label(tx, p.source_id, &p.key).await?;
                let identity = warehouse_id(tx, p.source_id, &p.key).await?;
                Step::Raise(Box::new(draft(
                    SYNC_FAILED,
                    Vec::new(),
                    format!("sync:{identity}"),
                    format!("Stripe sync problem: {label}"),
                    sync_text(&p, &label),
                )))
            }
            "revenue.build.failed" => {
                let p: BuildFailedV1 =
                    serde_json::from_value(event.payload.clone()).map_err(decode)?;
                let Some(kind) = build_kind(tx, p.build_id).await? else {
                    return Ok(Step::Nothing);
                };
                // REV-FR-32: two failed builds. One failure is retried by the next build; the
                // alert needs the previous finished build of the kind to have failed as well.
                let previous: Option<String> = sqlx::query_scalar(
                    "SELECT status FROM revenue.build
                     WHERE kind = $1 AND number < $2 AND status IN ('published', 'failed')
                     ORDER BY number DESC LIMIT 1",
                )
                .bind(&kind)
                .bind(p.number)
                .fetch_optional(&mut **tx)
                .await
                .map_err(retryable)?;
                if previous.as_deref() != Some("failed") {
                    return Ok(Step::Nothing);
                }
                Step::Raise(Box::new(draft(
                    CHECKS_FAILED,
                    Vec::new(),
                    format!("checks:{kind}"),
                    format!("Revenue build #{} failed", p.number),
                    format!(
                        "The {kind} build #{} failed with `{}`: {}",
                        p.number, p.error_code, p.error_summary
                    ),
                )))
            }
            "revenue.tests.failed" => {
                let p: TestsFailedV1 =
                    serde_json::from_value(event.payload.clone()).map_err(decode)?;
                let Some(kind) = build_kind(tx, p.build_id).await? else {
                    return Ok(Step::Nothing);
                };
                Step::Raise(Box::new(draft(
                    CHECKS_FAILED,
                    Vec::new(),
                    format!("checks:{kind}"),
                    format!(
                        "Revenue build #{}: {} tests failed",
                        p.number, p.tests_failed
                    ),
                    format!(
                        "The {kind} build #{} was not published. Failing tests: {}.",
                        p.number,
                        p.failed.join(", ")
                    ),
                )))
            }
            "revenue.build.published" => {
                let p: BuildPublishedV1 =
                    serde_json::from_value(event.payload.clone()).map_err(decode)?;
                Step::Resolve(CHECKS_FAILED, format!("checks:{}", p.kind))
            }
            "revenue.source.resumed" => {
                let p: SourceResumedV1 =
                    serde_json::from_value(event.payload.clone()).map_err(decode)?;
                let identity = warehouse_id(tx, p.source_id, &p.key).await?;
                Step::Resolve(SYNC_FAILED, format!("sync:{identity}"))
            }
            _ => Step::Nothing,
        })
    }
}

impl EventHandler for InboxConsumer {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the revenue event version is unknown",
                ));
            }
            let deps = self
                .late
                .get()
                .ok_or_else(|| HandlerError::retryable("revenue is not wired yet"))?;
            let (inbox, admins) = self
                .inbox
                .get()
                .ok_or_else(|| HandlerError::retryable("the Inbox is not wired yet"))?;
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            if !crate::fence::dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            let step = self.step(event, &mut tx).await?;
            let system = Ctx::system("revenue.inbox", deps.clock.clone());
            match step {
                Step::Raise(mut draft) => {
                    draft.recipients = admins.revenue_admins().await.map_err(retryable)?;
                    if draft.recipients.is_empty() {
                        tracing::warn!("no revenue admin to tell about a failure");
                    } else {
                        inbox.raise(&system, *draft).await.map_err(retryable)?;
                    }
                }
                Step::Resolve(type_id, key) => {
                    inbox
                        .resolve(&system, type_id, &key)
                        .await
                        .map_err(retryable)?;
                }
                Step::Nothing => {}
            }
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}

/// The condition checks: a snoozed item reopens only while its incident goes on. A failed read
/// cannot prove recovery, so the item stays.
#[must_use]
pub fn condition_checks(late: LateRevenue) -> Vec<(&'static str, Arc<dyn ConditionCheck>)> {
    vec![
        (
            SYNC_FAILED,
            Arc::new(SourceStillFailing { late: late.clone() }) as Arc<dyn ConditionCheck>,
        ),
        (
            CHECKS_FAILED,
            Arc::new(BuildStillFailing { late }) as Arc<dyn ConditionCheck>,
        ),
    ]
}

struct SourceStillFailing {
    late: LateRevenue,
}

#[async_trait]
impl ConditionCheck for SourceStillFailing {
    async fn still_true(&self, cx: &Ctx, item: &ConditionItem) -> bool {
        let Some(deps) = self.late.get() else {
            return true;
        };
        let Some(key) = item
            .dedupe_key
            .as_deref()
            .and_then(|k| k.strip_prefix("sync:"))
        else {
            return false;
        };
        let Ok(mut tx) = Tx::begin(&deps.db, SCHEMA, cx).await else {
            return true;
        };
        // A webhook incident lasts while a fetch has been failing for longer than the threshold.
        let limit = jiff::SignedDuration::from_mins(i64::from(
            deps.settings
                .get(&crate::settings::WEBHOOK_FAILURE_ALERT_MIN),
        ));
        let cutoff = wrapt_core::Timestamp::from_jiff(
            deps.clock
                .now()
                .as_jiff()
                .checked_sub(limit)
                .unwrap_or(jiff::Timestamp::MIN),
        );
        let failing: Result<Option<bool>, _> = sqlx::query_scalar(
            "SELECT status <> 'active' OR consecutive_failures > 0 OR EXISTS (
                 SELECT 1 FROM revenue.fetch_request f
                 WHERE f.source_id = s.id AND f.first_failed_at IS NOT NULL
                   AND f.requested_gen > f.served_gen AND f.first_failed_at <= $2)
             FROM revenue.source s WHERE warehouse_id = $1",
        )
        .bind(key)
        .bind(cutoff)
        .fetch_optional(&mut *tx)
        .await;
        let _ = tx.rollback().await;
        match failing {
            // A source that is gone has no incident left.
            Ok(failing) => failing == Some(true),
            Err(_) => true,
        }
    }
}

struct BuildStillFailing {
    late: LateRevenue,
}

#[async_trait]
impl ConditionCheck for BuildStillFailing {
    async fn still_true(&self, cx: &Ctx, item: &ConditionItem) -> bool {
        let Some(deps) = self.late.get() else {
            return true;
        };
        let Some(kind) = item
            .dedupe_key
            .as_deref()
            .and_then(|k| k.strip_prefix("checks:"))
        else {
            return false;
        };
        let Ok(mut tx) = Tx::begin(&deps.db, SCHEMA, cx).await else {
            return true;
        };
        let newest: Result<Option<String>, _> = sqlx::query_scalar(
            "SELECT status FROM revenue.build WHERE kind = $1 AND status IN ('published', 'failed')
             ORDER BY number DESC LIMIT 1",
        )
        .bind(kind)
        .fetch_optional(&mut *tx)
        .await;
        let _ = tx.rollback().await;
        match newest {
            Ok(status) => status.as_deref() == Some("failed"),
            Err(_) => true,
        }
    }
}

fn money(cents: i64, currency: &str) -> String {
    format!(
        "{}.{:02} {}",
        cents / 100,
        cents.rem_euclid(100),
        currency.to_uppercase()
    )
}

/// Tells the revenue admins which customers without an account or a company carry the most MRR.
/// Returns how many admins got the digest; nothing is sent when no customer is unmapped.
///
/// # Errors
/// The queue or the Inbox cannot be read or written.
pub async fn send_unmapped_digest(deps: &RevenueDeps, inbox: &LateInbox) -> Result<usize, String> {
    let (service, admins) = inbox.get().ok_or("the Inbox is not wired yet")?;
    let system = Ctx::system("revenue.unmapped_digest", deps.clock.clone());
    let list = crate::service(deps.clone())
        .unmapped(&system, Some(DIGEST_SIZE))
        .await
        .map_err(|e| format!("reading the Unmapped queue: {}", e.reason()))?;
    if list.items.is_empty() {
        return Ok(0);
    }
    let recipients = admins.revenue_admins().await?;
    if recipients.is_empty() {
        return Ok(0);
    }
    let lines: Vec<String> = list
        .items
        .iter()
        .map(|c| {
            format!(
                "- {} ({}): {} MRR",
                c.name.as_deref().unwrap_or("Unnamed customer"),
                c.source,
                money(c.mrr_cents, &c.currency)
            )
        })
        .collect();
    let week = deps
        .clock
        .now()
        .as_jiff()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date()
        .iso_week_date();
    let count = recipients.len();
    service
        .raise(
            &system,
            draft(
                UNMAPPED_DIGEST,
                recipients,
                format!("unmapped_digest:{}-W{:02}", week.year(), week.week()),
                "Unmapped Stripe customers need a link".to_owned(),
                format!(
                    "The largest customers without an account or a company:\n{}\n\nLink them in \
                     the Unmapped queue.",
                    lines.join("\n")
                ),
            ),
        )
        .await
        .map_err(|e| format!("raising the digest: {e}"))?;
    Ok(count)
}

/// Mondays 08:00 UTC.
#[must_use]
pub fn unmapped_digest_schedule() -> StaticSchedule {
    StaticSchedule {
        name: UNMAPPED_DIGEST_JOB,
        cron: "0 8 * * 1",
        timezone: "UTC",
        kind: UNMAPPED_DIGEST_JOB,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

/// The weekly digest job.
#[must_use]
pub fn unmapped_digest_job(deps: RevenueDeps, inbox: LateInbox) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: UNMAPPED_DIGEST_JOB,
            queue: "default",
            max_attempts: 3,
            timeout: std::time::Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Digest { deps, inbox }),
    )
}

struct Digest {
    deps: RevenueDeps,
    inbox: LateInbox,
}

impl JobHandler for Digest {
    fn run<'a>(&'a self, _job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            send_unmapped_digest(&self.deps, &self.inbox)
                .await
                .map(|_| ())
                .map_err(JobError::retryable)
        })
    }
}
