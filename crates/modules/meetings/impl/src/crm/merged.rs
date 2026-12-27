//! The Directory's merge events (CC3 G4b; CC6 D7, D9; ADR-0126 section 8, DR5b):
//! `directory.organization.merged` and `directory.person.merged`.
//!
//! The consumer `meetings.crm_merged` (deduplicated on the event id) turns an event into a cursor
//! job that pages through the meetings holding the old key. A company link (`meeting_company`)
//! is re-pointed to the survivor, or folded into the survivor's row when the meeting has both
//! (participants summed, primary when either was, the survivor's relationship kept unless
//! null); a participant's `person_ref` becomes the survivor's. Each page is one transaction. It
//! bumps the feed's fact version and the CRM input generation, emits
//! `meetings.meeting.updated["crm"]` (the feed and the search facets re-publish) and enqueues the
//! meeting's match, which refreshes names, relationships and categories through C6. Re-running a
//! page finds nothing under the old key, so a replay changes nothing. Meetings stores no deal
//! refs. The CRM's v1 `crm.*.merged` events are not consumed: a merge is applied once.
//!
//! Every row a page changes, folds or deletes is logged in `meetings.merge_move` (the merge
//! record, the table, the row, the before-image and the post-merge value) in the page's
//! transaction, idempotent by the merge record id; the rows are kept 90 days. Each fold of a
//! company link into the survivor's link has its own rows: `deleted`, keyed by the loser's ref,
//! and `coalesced`, keyed `"<survivor ref>+<loser ref>"` (refs never contain `+`), holding the
//! survivor row's images around that fold, so two folds into one survivor row never share a row
//! (a replay builds the same key and logs nothing twice). Rows the previous release wrote key
//! `coalesced` by the survivor ref alone; a reader must accept both forms. The reconciler in
//! [`super::reconcile`] feeds the same job from the Directory's merge records, so a merge whose
//! events retention trimmed is applied all the same.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::refs::Ref;
use wrapt_db::Tx;
use wrapt_directory_api::EntityMergedV1;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_jobs::{JobCtx, JobDraft, JobError, JobHandler, JobSpec};

use crate::SCHEMA;
use crate::deps::{LateMeetings, MeetingsDeps};
use crate::failure::Failure;
use crate::fence::dedupe;
use crate::settings::ensure_enabled;

/// The consumer name.
pub const CRM_MERGED_CONSUMER: &str = "meetings.crm_merged";
/// The cursor job: one page of meetings holding the old key.
pub const CRM_MERGED_KIND: &str = "meetings.crm_merged_repoint";

const COMPANY_MERGED: &str = "directory.organization.merged";
const PERSON_MERGED: &str = "directory.person.merged";
/// Meetings re-pointed per page.
const PAGE: i64 = 200;

/// Turns the Directory's merge events into re-point jobs.
#[must_use]
pub fn crm_merged_consumer(late: LateMeetings) -> ConsumerSpec {
    ConsumerSpec::new(
        CRM_MERGED_CONSUMER,
        EventFilter::Types(vec![COMPANY_MERGED, PERSON_MERGED]),
        Arc::new(Merged(late)),
    )
}

struct Merged(LateMeetings);

fn retryable<T: std::fmt::Display>(error: T) -> HandlerError {
    tracing::warn!(%error, "the CRM merge consumer failed");
    HandlerError::retryable("the meetings store is unavailable")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Company,
    Person,
}

/// The job's arguments: what is re-pointed and where the next page starts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Args {
    pub(super) kind: Kind,
    pub(super) from_ref: String,
    #[serde(default)]
    pub(super) from_id: Option<Uuid>,
    into_ref: String,
    #[serde(default)]
    into_id: Option<Uuid>,
    #[serde(default)]
    into_name: Option<String>,
    #[serde(default)]
    after: Option<Uuid>,
    /// The Directory's merge record: what the moved-row log is keyed by (absent in a job queued
    /// by an older release, which then logs nothing).
    #[serde(default)]
    pub(super) merge_record: Option<Uuid>,
}

impl Args {
    /// The merge a record of the Directory describes.
    pub(super) fn of_merge(
        kind: Kind,
        record: Uuid,
        from: (Uuid, String),
        into: (Uuid, String),
    ) -> Self {
        Self {
            kind,
            from_ref: from.1,
            from_id: Some(from.0),
            into_ref: into.1,
            into_id: Some(into.0),
            into_name: None,
            after: None,
            merge_record: Some(record),
        }
    }
}

fn args_of(event: &Event) -> Result<Option<Args>, HandlerError> {
    let kind = match event.event_type.as_str() {
        COMPANY_MERGED => Kind::Company,
        PERSON_MERGED => Kind::Person,
        _ => return Ok(None),
    };
    let p: EntityMergedV1 = serde_json::from_value(event.payload.clone())
        .map_err(|_| HandlerError::permanent("the directory merge event payload is invalid"))?;
    Ok(Some(Args::of_merge(
        kind,
        p.merge_record_id,
        (p.from_id, p.from_ref),
        (p.into_id, p.into_ref),
    )))
}

impl EventHandler for Merged {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if event.event_type != COMPANY_MERGED && event.event_type != PERSON_MERGED {
                return Ok(());
            }
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the event type or version is unknown",
                ));
            }
            let Some(args) = args_of(event)? else {
                return Ok(());
            };
            let deps = self
                .0
                .get()
                .ok_or_else(|| HandlerError::retryable("meetings are not wired yet"))?;
            let jobs = deps
                .jobs
                .get()
                .ok_or_else(|| HandlerError::retryable("the jobs handle is not bound yet"))?;
            // A merge that is already undone is never applied: Meetings was off through both the
            // merge and its undo, and its restore found nothing to restore.
            let undone = match (&deps.directory_reads, args.merge_record) {
                (Some(reads), Some(record)) => reads
                    .merge_undone(cx.ctx(), record)
                    .await
                    .map_err(retryable)?,
                _ => None,
            };
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            if !dedupe(&mut tx, cx.consumer(), event.id).await? || undone.is_some() {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            jobs.enqueue(
                &mut tx,
                JobDraft::new(CRM_MERGED_KIND, &args)
                    .unique_key(&format!("crm_merged:{}:start", event.id)),
            )
            .await
            .map_err(retryable)?;
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}

struct Repoint(MeetingsDeps);

impl JobHandler for Repoint {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: Args = job.args()?;
            let cx = Ctx::system(CRM_MERGED_KIND, self.0.clock.clone());
            if ensure_enabled(&self.0.settings, cx.principal()).is_err() {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = page(&self.0, &cx, &args) => result.map_err(|e| e.job_error()),
            }
        })
    }
}

/// `meetings.crm_merged_repoint {kind, from_ref, ..., after}`: one page, then the job for the
/// next.
#[must_use]
pub fn crm_merged_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: CRM_MERGED_KIND,
            queue: "default",
            max_attempts: 5,
            timeout: Duration::from_secs(2 * 60),
            critical: false,
        },
        Arc::new(Repoint(deps)),
    )
}

/// The job's arguments with the survivor resolved through the graph's merge chain: a parked
/// `A -> B` event replayed after `B -> C` must end on `C`. An unknown, deleted-and-purged or
/// invisible survivor keeps the payload's `into`.
async fn follow_chain(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    args: &Args,
) -> Result<Args, Failure> {
    let Ok(into) = args.into_ref.parse::<Ref>() else {
        return Ok(args.clone());
    };
    let resolution = deps.graph.resolve_one(tx, cx.principal(), &into).await?;
    let Some(canonical) = resolution.canonical_ref else {
        return Ok(args.clone());
    };
    let canonical = canonical.to_string();
    let title = resolution.title.filter(|t| !t.is_empty());
    if canonical == args.into_ref {
        // The payload carries no name (the Directory's event holds ids and keys only): the
        // survivor's is the graph's title.
        return Ok(Args {
            into_name: args.into_name.clone().or(title),
            into_id: args.into_id.or(resolution.id),
            ..args.clone()
        });
    }
    Ok(Args {
        into_name: Some(title.unwrap_or_else(|| canonical.clone())),
        into_ref: canonical,
        into_id: resolution.id,
        ..args.clone()
    })
}

async fn page(deps: &MeetingsDeps, cx: &Ctx, job_args: &Args) -> Result<(), Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    crate::fence::ensure_open(&mut tx).await?;
    // The merge's undo and its pages never overlap, and a merge undone meanwhile stops here: the
    // rows it moved were restored, so no later page moves anything.
    if let Some(record) = job_args.merge_record {
        super::unmerged::lock_merge(&mut tx, record).await?;
        if let Some(reads) = &deps.directory_reads
            && reads
                .merge_undone(cx, record)
                .await
                .map_err(|_| Failure::Invalid("the directory is unavailable"))?
                .is_some()
        {
            tx.commit().await?;
            return Ok(());
        }
    }
    // Resolved in the page's transaction, so every page sees the latest merge. The next page's
    // arguments keep the payload's `into` (job args and unique keys do not change).
    let resolved = follow_chain(deps, &mut tx, cx, job_args).await?;
    let (args, job_args) = (&resolved, job_args);
    let ids: Vec<Uuid> = match args.kind {
        Kind::Company => {
            sqlx::query_scalar(
                "SELECT DISTINCT meeting_id FROM meetings.meeting_company \
                 WHERE (company_ref = $1 OR company_id = $2) \
                   AND ($3::uuid IS NULL OR meeting_id > $3) \
                 ORDER BY meeting_id LIMIT $4",
            )
            .bind(&args.from_ref)
            .bind(args.from_id)
            .bind(args.after)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await?
        }
        Kind::Person => {
            sqlx::query_scalar(
                "SELECT DISTINCT meeting_id FROM meetings.participant \
                 WHERE person_ref = $1 AND ($2::uuid IS NULL OR meeting_id > $2) \
                 ORDER BY meeting_id LIMIT $3",
            )
            .bind(&args.from_ref)
            .bind(args.after)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await?
        }
    };
    for id in &ids {
        match args.kind {
            Kind::Company => repoint_company(&mut tx, *id, args).await?,
            Kind::Person => repoint_person(&mut tx, *id, args).await?,
        }
        announce(deps, cx, &mut tx, *id).await?;
    }
    if i64::try_from(ids.len()).unwrap_or(0) == PAGE
        && let (Some(last), Some(jobs)) = (ids.last(), deps.jobs.get())
    {
        let next = Args {
            after: Some(*last),
            ..job_args.clone()
        };
        jobs.enqueue(
            &mut tx,
            JobDraft::new(CRM_MERGED_KIND, &next).unique_key(&format!(
                "crm_merged:{:?}:{}:{}:{last}",
                job_args.kind, job_args.from_ref, job_args.into_ref
            )),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// One row of `meetings.merge_move`. `row_id` is the row's key: a participant's id, a company
/// link's ref, or for a `coalesced` link `"<survivor ref>+<folded loser ref>"` (one per fold; the
/// previous release used the survivor ref alone).
struct Logged<'a> {
    table: &'static str,
    row_id: String,
    meeting: Uuid,
    action: &'static str,
    before: Value,
    after: Option<Value>,
    args: &'a Args,
}

/// Logs a moved row under the merge's record; a second log of the same row changes nothing. A job
/// without a record (queued by an older release) logs nothing.
async fn log_move(tx: &mut Tx, m: Logged<'_>) -> Result<(), Failure> {
    let Some(record) = m.args.merge_record else {
        return Ok(());
    };
    let entities: Vec<Uuid> = [m.args.from_id, m.args.into_id]
        .into_iter()
        .flatten()
        .collect();
    sqlx::query(
        "INSERT INTO meetings.merge_move \
           (merge_record_id, table_name, row_id, meeting_id, entity_ids, action, before, after) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
         ON CONFLICT (merge_record_id, table_name, meeting_id, row_id) DO NOTHING",
    )
    .bind(record)
    .bind(m.table)
    .bind(&m.row_id)
    .bind(m.meeting)
    .bind(&entities)
    .bind(m.action)
    .bind(&m.before)
    .bind(&m.after)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Moves the meeting's participants from the old person key to the survivor's.
async fn repoint_person(tx: &mut Tx, meeting: Uuid, args: &Args) -> Result<(), Failure> {
    let moved: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE meetings.participant SET person_ref = $3 \
         WHERE meeting_id = $1 AND person_ref = $2 RETURNING id",
    )
    .bind(meeting)
    .bind(&args.from_ref)
    .bind(&args.into_ref)
    .fetch_all(&mut **tx)
    .await?;
    for id in moved {
        log_move(
            tx,
            Logged {
                table: "participant",
                row_id: id.to_string(),
                meeting,
                action: "repointed",
                before: json!({"person_ref": args.from_ref}),
                after: Some(json!({"person_ref": args.into_ref})),
                args,
            },
        )
        .await?;
    }
    Ok(())
}

/// Moves the meeting's link from the old company to the survivor.
async fn repoint_company(tx: &mut Tx, meeting: Uuid, args: &Args) -> Result<(), Failure> {
    let survivor_name = args.into_name.as_deref().unwrap_or(&args.into_ref);
    let losers = sqlx::query(
        "SELECT company_ref, company_id, relationship, is_primary, participants \
         FROM meetings.meeting_company \
         WHERE meeting_id = $1 AND company_ref <> $3 AND (company_ref = $2 OR company_id = $4) \
         FOR UPDATE",
    )
    .bind(meeting)
    .bind(&args.from_ref)
    .bind(&args.into_ref)
    .bind(args.from_id)
    .fetch_all(&mut **tx)
    .await?;
    for loser in &losers {
        let old: String = loser.try_get("company_ref")?;
        let old_id: Option<Uuid> = loser.try_get("company_id")?;
        let relationship: Option<String> = loser.try_get("relationship")?;
        let primary: bool = loser.try_get("is_primary")?;
        let participants: i32 = loser.try_get("participants")?;
        // The survivor's row as it is before the fold (it may not exist).
        let before = sqlx::query(
            "SELECT company_id, relationship, is_primary, participants \
             FROM meetings.meeting_company WHERE meeting_id = $1 AND company_ref = $2 FOR UPDATE",
        )
        .bind(meeting)
        .bind(&args.into_ref)
        .fetch_optional(&mut **tx)
        .await?;
        let folded = sqlx::query(
            "UPDATE meetings.meeting_company SET company_name = $3, \
               company_id = COALESCE(company_id, $4), \
               relationship = COALESCE(relationship, $5), \
               is_primary = is_primary OR $6, participants = participants + $7 \
             WHERE meeting_id = $1 AND company_ref = $2 \
             RETURNING company_id, relationship, is_primary, participants",
        )
        .bind(meeting)
        .bind(&args.into_ref)
        .bind(survivor_name)
        .bind(args.into_id)
        .bind(&relationship)
        .bind(primary)
        .bind(participants)
        .fetch_optional(&mut **tx)
        .await?;
        if let (Some(before), Some(after)) = (before, folded) {
            sqlx::query(
                "DELETE FROM meetings.meeting_company WHERE meeting_id = $1 AND company_ref = $2",
            )
            .bind(meeting)
            .bind(&old)
            .execute(&mut **tx)
            .await?;
            let image = |row: &sqlx::postgres::PgRow| -> Result<Value, Failure> {
                Ok(json!({
                    "company_id": row.try_get::<Option<Uuid>, _>("company_id")?,
                    "relationship": row.try_get::<Option<String>, _>("relationship")?,
                    "is_primary": row.try_get::<bool, _>("is_primary")?,
                    "participants": row.try_get::<i32, _>("participants")?,
                }))
            };
            log_move(
                tx,
                Logged {
                    table: "meeting_company",
                    row_id: format!("{}+{old}", args.into_ref),
                    meeting,
                    action: "coalesced",
                    before: image(&before)?,
                    after: Some(image(&after)?),
                    args,
                },
            )
            .await?;
            log_move(
                tx,
                Logged {
                    table: "meeting_company",
                    row_id: old.clone(),
                    meeting,
                    action: "deleted",
                    before: json!({
                        "company_ref": old, "company_id": old_id, "relationship": relationship,
                        "is_primary": primary, "participants": participants,
                    }),
                    after: None,
                    args,
                },
            )
            .await?;
        } else {
            sqlx::query(
                "UPDATE meetings.meeting_company SET company_ref = $3, company_id = $4, \
                   company_name = $5 WHERE meeting_id = $1 AND company_ref = $2",
            )
            .bind(meeting)
            .bind(&old)
            .bind(&args.into_ref)
            .bind(args.into_id)
            .bind(survivor_name)
            .execute(&mut **tx)
            .await?;
            log_move(
                tx,
                Logged {
                    table: "meeting_company",
                    row_id: old.clone(),
                    meeting,
                    action: "repointed",
                    before: json!({"company_ref": old, "company_id": old_id}),
                    after: Some(json!({"company_ref": args.into_ref, "company_id": args.into_id})),
                    args,
                },
            )
            .await?;
        }
    }
    // A link to the survivor without a graph id is completed from the event.
    let completed = sqlx::query(
        "UPDATE meetings.meeting_company SET company_id = $3 \
         WHERE meeting_id = $1 AND company_ref = $2 AND company_id IS NULL AND $3::uuid IS NOT NULL",
    )
    .bind(meeting)
    .bind(&args.into_ref)
    .bind(args.into_id)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if completed > 0 {
        log_move(
            tx,
            Logged {
                table: "meeting_company",
                row_id: args.into_ref.clone(),
                meeting,
                action: "completed",
                before: json!({"company_id": null}),
                after: Some(json!({"company_id": args.into_id})),
                args,
            },
        )
        .await?;
    }
    Ok(())
}

/// After a re-point: the feed's fact version and the CRM input generation advance, the match is
/// enqueued, and `meetings.meeting.updated["crm"]` is emitted (live meetings only).
pub(super) async fn announce(
    deps: &MeetingsDeps,
    cx: &Ctx,
    tx: &mut Tx,
    meeting: Uuid,
) -> Result<(), Failure> {
    let live: Option<bool> = sqlx::query_scalar(
        "SELECT merged_into IS NULL AND deleted_at IS NULL FROM meetings.meeting WHERE id = $1",
    )
    .bind(meeting)
    .fetch_optional(&mut **tx)
    .await?;
    if live != Some(true) {
        return Ok(());
    }
    sqlx::query(
        "UPDATE meetings.meeting SET crm_fact_version = crm_fact_version + 1, \
           version = version + 1, updated_at = $2 WHERE id = $1",
    )
    .bind(meeting)
    .bind(cx.now())
    .execute(&mut **tx)
    .await?;
    super::rematch(deps, tx, meeting).await?;
    crate::events::emit_updated(deps, tx, meeting, &["crm"]).await
}
