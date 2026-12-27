//! The calendar consumer and its jobs (plan G6 2): `meetings.calendar_ingest` writes the event
//! cache in feed order, so a snapshot marker sees exactly the events before it, and enqueues one
//! `meetings.calendar_event` job per (user, event) for identity; the job resolves it.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_integrations_api::events::{
    CONNECTION_CONNECTED, ConnectionConnectedV1, GOOGLE_CALENDAR_EVENT_SYNCED,
    GOOGLE_CALENDAR_RESYNCED, GoogleCalendarEventSyncedV1, GoogleCalendarResyncedV1,
};
use wrapt_jobs::{JobCtx, JobDraft, JobError, JobHandler, JobSpec};

use super::cache::{self, Upsert};
use crate::SCHEMA;
use crate::deps::{LateMeetings, MeetingsDeps};
use crate::fence::dedupe;
use crate::settings::OPT_OUT_MARKERS;

/// The consumer name.
pub const CALENDAR_CONSUMER: &str = "meetings.calendar_ingest";
/// The job kind of one calendar event's identity work.
pub const CALENDAR_EVENT_KIND: &str = "meetings.calendar_event";
/// The consumer that ends the connect prompt when a calendar is connected.
pub const CALENDAR_CONNECTED_CONSUMER: &str = "meetings.calendar_connected";

fn retryable<T: std::fmt::Display>(error: T) -> HandlerError {
    tracing::warn!(%error, "the calendar consumer failed");
    HandlerError::retryable("the meetings calendar store is unavailable")
}

/// Turns Google Calendar items into cache rows and identity jobs.
#[must_use]
pub fn calendar_ingest_consumer(late: LateMeetings) -> ConsumerSpec {
    ConsumerSpec::new(
        CALENDAR_CONSUMER,
        EventFilter::Types(vec![GOOGLE_CALENDAR_EVENT_SYNCED, GOOGLE_CALENDAR_RESYNCED]),
        Arc::new(Ingest(late)),
    )
}

/// A key part for an event id: Google ids are up to 1024 bytes, the jobs keys at most 200, so a
/// long id is replaced by its SHA-256 (hex); a short one stays readable.
pub(crate) fn key_part(event_id: &str) -> String {
    if event_id.len() <= 64 {
        return event_id.to_owned();
    }
    let digest = Sha256::digest(event_id.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

/// The identity job of one event copy; the unique key carries the version so an update that
/// arrives while the job runs gets its own job, the ordering key keeps one copy's jobs in order.
pub(crate) fn event_job_draft(owner: Uuid, event_id: &str, discriminator: &str) -> JobDraft {
    let part = key_part(event_id);
    JobDraft::new(
        CALENDAR_EVENT_KIND,
        &json!({"owner_user_id": owner, "event_id": event_id}),
    )
    .unique_key(&format!("cal:{owner}:{part}:{discriminator}"))
    .ordering_key(&format!("cal:{owner}:{part}"))
}

struct Ingest(LateMeetings);

impl EventHandler for Ingest {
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
            let deps = self
                .0
                .get()
                .ok_or_else(|| HandlerError::retryable("meetings are not wired yet"))?;
            let jobs = deps
                .jobs
                .get()
                .ok_or_else(|| HandlerError::retryable("the jobs handle is not bound yet"))?;
            match event.event_type.as_str() {
                GOOGLE_CALENDAR_EVENT_SYNCED => {
                    let payload: GoogleCalendarEventSyncedV1 =
                        serde_json::from_value(event.payload.clone()).map_err(|_| {
                            HandlerError::permanent("the calendar event payload is invalid")
                        })?;
                    let markers = deps.settings.get(&OPT_OUT_MARKERS).0;
                    let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                        .await
                        .map_err(retryable)?;
                    if !dedupe(&mut tx, cx.consumer(), event.id).await? {
                        tx.commit().await.map_err(retryable)?;
                        return Ok(());
                    }
                    let outcome = cache::upsert(&mut tx, &payload, &markers, None, false)
                        .await
                        .map_err(retryable)?;
                    if outcome == Upsert::Applied {
                        jobs.enqueue(
                            &mut tx,
                            event_job_draft(
                                payload.owner_user_id,
                                &payload.event.id,
                                &cache::version_of(&payload.event).to_string(),
                            ),
                        )
                        .await
                        .map_err(retryable)?;
                    }
                    tx.commit().await.map_err(retryable)?;
                }
                GOOGLE_CALENDAR_RESYNCED => {
                    let payload: GoogleCalendarResyncedV1 =
                        serde_json::from_value(event.payload.clone()).map_err(|_| {
                            HandlerError::permanent("the resync payload is invalid")
                        })?;
                    let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                        .await
                        .map_err(retryable)?;
                    if !dedupe(&mut tx, cx.consumer(), event.id).await? {
                        tx.commit().await.map_err(retryable)?;
                        return Ok(());
                    }
                    // The listing did not report these: they no longer exist at Google. Events
                    // Meetings expanded itself are not in a listing of masters and exceptions.
                    let gone: Vec<(String,)> = sqlx::query_as(
                        "UPDATE meetings.calendar_event SET status = 'cancelled' \
                         WHERE owner_user_id = $1 AND connection_id = $2 AND status <> 'cancelled' \
                           AND NOT expanded AND listing_id IS DISTINCT FROM $3 \
                           AND (is_master OR ends_at >= $4) \
                         RETURNING event_id",
                    )
                    .bind(payload.owner_user_id)
                    .bind(payload.connection_id)
                    .bind(payload.listing_id.to_string())
                    .bind(payload.window_start)
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(retryable)?;
                    // A series that is gone takes the instances Meetings expanded with it.
                    let discriminator = format!("resync:{}", payload.listing_id);
                    super::series::cancel_instances(
                        deps,
                        &mut tx,
                        payload.owner_user_id,
                        Some(payload.connection_id),
                        None,
                        &discriminator,
                    )
                    .await
                    .map_err(retryable)?;
                    for (event_id,) in gone {
                        jobs.enqueue(
                            &mut tx,
                            event_job_draft(
                                payload.owner_user_id,
                                &event_id,
                                &format!("resync:{}", payload.listing_id),
                            ),
                        )
                        .await
                        .map_err(retryable)?;
                    }
                    tx.commit().await.map_err(retryable)?;
                }
                _ => return Err(HandlerError::unsupported("the event type is unknown")),
            }
            Ok(())
        })
    }
}

#[derive(Deserialize)]
struct EventArgs {
    owner_user_id: Uuid,
    event_id: String,
}

struct EventJob(MeetingsDeps);

impl JobHandler for EventJob {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: EventArgs = job.args()?;
            let cx = Ctx::system(CALENDAR_EVENT_KIND, self.0.clock.clone());
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = super::resolve::resolve_event_now(&self.0, &cx, args.owner_user_id, &args.event_id) => result,
            }
        })
    }
}

/// `meetings.calendar_event {owner_user_id, event_id}`: the identity work of one cached copy.
#[must_use]
pub fn calendar_event_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: CALENDAR_EVENT_KIND,
            queue: "default",
            max_attempts: 8,
            timeout: Duration::from_secs(2 * 60),
            critical: false,
        },
        Arc::new(EventJob(deps)),
    )
}

/// Ends the "Connect your Google Calendar" prompt of a person whose Google connection became
/// active (plan G6 7: resolved on `integrations.connection.connected`).
#[must_use]
pub fn calendar_connected_consumer(late: LateMeetings) -> ConsumerSpec {
    ConsumerSpec::new(
        CALENDAR_CONNECTED_CONSUMER,
        EventFilter::Types(vec![CONNECTION_CONNECTED]),
        Arc::new(Connected(late)),
    )
}

struct Connected(LateMeetings);

impl EventHandler for Connected {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known || event.event_type != CONNECTION_CONNECTED {
                return Err(HandlerError::unsupported(
                    "the event type or version is unknown",
                ));
            }
            let payload: ConnectionConnectedV1 = serde_json::from_value(event.payload.clone())
                .map_err(|_| HandlerError::permanent("the connection event payload is invalid"))?;
            let facts = payload.connection;
            if facts.provider != "google"
                || facts.scope_kind != wrapt_integrations_api::ScopeKind::User
            {
                return Ok(());
            }
            let deps = self
                .0
                .get()
                .ok_or_else(|| HandlerError::retryable("meetings are not wired yet"))?;
            let inbox = deps
                .inbox
                .get()
                .ok_or_else(|| HandlerError::retryable("the inbox is not bound yet"))?;
            let system = Ctx::system(CALENDAR_CONNECTED_CONSUMER, deps.clock.clone());
            let connection = deps
                .integrations
                .list_connections(&system)
                .await
                .map_err(|_| HandlerError::retryable("the connections are not readable"))?
                .into_iter()
                .find(|c| c.id.as_uuid() == facts.connection_id);
            let owner = connection
                .as_ref()
                .and_then(|c| c.owner.as_ref())
                .map(|o| o.id);
            if let Some(user) = owner {
                inbox
                    .resolve(
                        &system,
                        crate::inbox::CONNECT_CALENDAR_TYPE,
                        &crate::calendar::connect::dedupe_key(user.as_uuid()),
                    )
                    .await
                    .map_err(|_| HandlerError::retryable("the inbox did not answer"))?;
                // The reconnect prompt ends only when the reconnected connection holds the Meet
                // and Drive scopes (CC1b D6).
                if connection
                    .as_ref()
                    .is_some_and(|c| crate::reconnect::has_recording_scopes(&c.granted_scopes))
                {
                    inbox
                        .resolve(
                            &system,
                            crate::inbox::RECONNECT_GOOGLE_TYPE,
                            &crate::reconnect::dedupe_key(user.as_uuid()),
                        )
                        .await
                        .map_err(|_| HandlerError::retryable("the inbox did not answer"))?;
                }
            }
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            dedupe(&mut tx, cx.consumer(), event.id).await?;
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}
