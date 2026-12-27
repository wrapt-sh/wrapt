//! The stream `zoom_recording` (CC1b D7): the account's active users, each user's cloud
//! recordings in a date window, and one item per meeting instance whose MP4 files are all
//! `completed`.
//!
//! * **Windows.** An incremental run starts at the date of `Budget.since` minus 2 days (so an
//!   outage of any length is caught up as soon as runs succeed again), never earlier than
//!   `now - backfill_days`; a backfill or reconcile reads the whole `backfill_days`. `to` is
//!   today (UTC). Zoom answers one month at most, so a window is read in calls of at most 30
//!   days.
//! * **Pending set.** An instance with an MP4 not yet `completed` is kept in the cursor and
//!   re-read by UUID (`GET /meetings/{uuid}/recordings`) on every run, whatever the window, until
//!   it completes, Zoom forgets it, or 7 days have passed since it was first seen.
//! * **Seen map.** `uuid -> version` of the instances already emitted, so an unchanged instance
//!   is not emitted again (re-emission would be harmless: the consumer upserts). Bounded, and
//!   pruned by instance start.
//! * **Version.** The latest MP4 `recording_end` in milliseconds times 1000 plus the number of
//!   completed MP4 files: it grows when a later recording part is added and completes.
//!
//! **Cursor** (opaque to the core): `{"v": 1, "pending": {uuid: {"first_seen"}}, "seen": {uuid:
//! {"version", "start"}}, "run"?: {...}}`. `run` exists while a run continues across calls: its
//! window (computed once, from the clock of its first call), the UUIDs still to re-read, the
//! users still to scan and the position inside the current user's chunks and pages.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use jiff::civil::Date;
use jiff::{SignedDuration, Span};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::events::{ZoomRecordingFileV1, ZoomRecordingSyncedV1};
use wrapt_integrations_api::sdk::{
    Budget, ConnCtx, ConnectorError, NormalizedItem, SyncMode, SyncPage, SyncSource,
};

use crate::connector::ZoomConnector;
use crate::model::{WireFile, WireMeeting};

/// The stream's name.
pub const STREAM: &str = "zoom_recording";

const CURSOR_VERSION: u32 = 1;
/// How often the stream is polled.
const POLL_EVERY: Duration = Duration::from_secs(15 * 60);
/// An incremental window starts this many days before the previous run began.
const INCREMENTAL_MARGIN_DAYS: i64 = 2;
/// Zoom answers at most a month for one call.
const CHUNK_DAYS: i64 = 30;
/// An unfinished instance is re-read for this long after it was first seen.
const PENDING_DAYS: i64 = 7;
/// One call stops after this many items.
const MAX_ITEMS: usize = 500;
/// Bounds of the cursor's maps.
const MAX_SEEN: usize = 5000;
const MAX_PENDING: usize = 500;

/// An instance with a file still being processed.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Pending {
    first_seen: Timestamp,
}

/// An instance already emitted.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Seen {
    version: i64,
    start: Timestamp,
}

/// The position inside one user's recordings.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Scan {
    user: String,
    chunk: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    page_token: Option<String>,
}

/// A run that continues across calls.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Run {
    from: Date,
    to: Date,
    /// Pending UUIDs still to re-read by id.
    #[serde(default)]
    recheck: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    users_token: Option<String>,
    #[serde(default)]
    users_done: bool,
    /// Users still to scan (read from the back).
    #[serde(default)]
    users: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scan: Option<Scan>,
}

impl Run {
    fn more(&self) -> bool {
        !self.recheck.is_empty()
            || self.scan.is_some()
            || !self.users.is_empty()
            || !self.users_done
    }

    /// The `(from, to)` of chunk `index` of the window.
    fn chunk(&self, index: u32) -> Option<(Date, Date)> {
        let start = self
            .from
            .checked_add(Span::new().days(i64::from(index) * CHUNK_DAYS))
            .ok()?;
        if start > self.to {
            return None;
        }
        let end = start
            .checked_add(Span::new().days(CHUNK_DAYS - 1))
            .ok()?
            .min(self.to);
        Some((start, end))
    }
}

/// The stream's cursor.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Cursor {
    v: u32,
    pending: BTreeMap<String, Pending>,
    seen: BTreeMap<String, Seen>,
    #[serde(skip_serializing_if = "Option::is_none")]
    run: Option<Run>,
}

fn minus(ts: Timestamp, by: SignedDuration) -> Timestamp {
    ts.as_jiff()
        .checked_sub(by)
        .map_or(ts, Timestamp::from_jiff)
}

fn days(n: i64) -> SignedDuration {
    SignedDuration::from_hours(24 * n)
}

fn date_of(ts: Timestamp) -> Date {
    ts.as_jiff().to_zoned(jiff::tz::TimeZone::UTC).date()
}

impl Cursor {
    fn parse(value: Option<Value>) -> Self {
        let Some(value) = value.filter(|v| !v.is_null()) else {
            return Self::default();
        };
        match serde_json::from_value::<Self>(value) {
            Ok(cursor) if cursor.v <= CURSOR_VERSION => cursor,
            _ => {
                tracing::warn!("the Zoom cursor does not parse; reading from scratch");
                Self::default()
            }
        }
    }

    fn to_value(&self) -> Option<Value> {
        let mut copy = self.clone();
        copy.v = CURSOR_VERSION;
        serde_json::to_value(copy).ok()
    }

    /// Forgets what the horizon makes irrelevant and bounds the maps.
    fn prune(&mut self, now: Timestamp, backfill_days: i64) {
        let pending_floor = minus(now, days(PENDING_DAYS));
        self.pending.retain(|_, p| p.first_seen >= pending_floor);
        let seen_floor = minus(now, days(backfill_days + INCREMENTAL_MARGIN_DAYS + 1));
        self.seen.retain(|_, s| s.start >= seen_floor);
        while self.seen.len() > MAX_SEEN {
            let oldest = self
                .seen
                .iter()
                .min_by_key(|(_, s)| s.start)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(key) => self.seen.remove(&key),
                None => break,
            };
        }
        while self.pending.len() > MAX_PENDING {
            let oldest = self
                .pending
                .iter()
                .min_by_key(|(_, p)| p.first_seen)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(key) => self.pending.remove(&key),
                None => break,
            };
        }
    }
}

/// The window `(from, to)` of a new run.
fn window(mode: SyncMode, budget: &Budget, now: Timestamp, backfill_days: i64) -> (Date, Date) {
    let today = date_of(now);
    let floor = date_of(minus(now, days(backfill_days)));
    let from = match mode {
        SyncMode::Incremental => {
            let base = date_of(budget.since.unwrap_or(now));
            base.checked_sub(Span::new().days(INCREMENTAL_MARGIN_DAYS))
                .unwrap_or(base)
                .max(floor)
        }
        SyncMode::Backfill | SyncMode::Reconcile => floor,
    };
    (from.min(today), today)
}

/// Whether a failure leaves the pages already read worth keeping (ADR-0015 item 11).
fn is_retryable(error: &ConnectorError) -> bool {
    matches!(
        error,
        ConnectorError::RateLimited { .. }
            | ConnectorError::Unavailable { .. }
            | ConnectorError::Transient(_)
    )
}

/// Real time spent, so the budget holds whatever clock the core runs on.
struct Stopwatch {
    started: Instant,
    allowed: Duration,
}

impl Stopwatch {
    fn new(cx: &ConnCtx, budget: &Budget) -> Self {
        let seconds = budget
            .deadline
            .as_jiff()
            .duration_since(cx.now.as_jiff())
            .as_secs();
        Self {
            started: Instant::now(),
            allowed: Duration::from_secs(u64::try_from(seconds).unwrap_or(0)),
        }
    }

    fn expired(&self) -> bool {
        self.started.elapsed() >= self.allowed
    }
}

fn file_event(file: &WireFile) -> ZoomRecordingFileV1 {
    ZoomRecordingFileV1 {
        id: file.id.clone(),
        recording_type: file.recording_type.clone(),
        file_type: file.file_type.clone(),
        file_extension: file.file_extension.clone(),
        file_size: file.file_size.unwrap_or(0),
        recording_start: file.start(),
        recording_end: file.end(),
    }
}

impl ZoomConnector {
    /// Decides what one meeting instance becomes: an item, a pending entry, or nothing.
    fn evaluate(
        &self,
        cx: &ConnCtx,
        state: &mut Cursor,
        meeting: &WireMeeting,
        items: &mut Vec<NormalizedItem>,
    ) {
        let mp4s: Vec<&WireFile> = meeting
            .recording_files
            .iter()
            .filter(|f| f.is_mp4())
            .collect();
        // No video (a transcript or chat only): nothing to fetch, nothing to wait for.
        if mp4s.is_empty() {
            state.pending.remove(&meeting.uuid);
            return;
        }
        let Some(start) = meeting.start() else {
            return;
        };
        if !mp4s.iter().all(|f| f.is_completed()) {
            state
                .pending
                .entry(meeting.uuid.clone())
                .or_insert(Pending { first_seen: cx.now });
            return;
        }
        state.pending.remove(&meeting.uuid);
        let latest = mp4s.iter().filter_map(|f| f.end()).max().unwrap_or(start);
        let item = NormalizedItem::zoom_recording(
            ZoomRecordingSyncedV1 {
                connection_id: cx.connection.id.as_uuid(),
                meeting_uuid: meeting.uuid.clone(),
                meeting_id: meeting.id,
                start_time: start,
                files: meeting
                    .recording_files
                    .iter()
                    .filter(|f| f.is_completed())
                    .map(file_event)
                    .collect(),
            },
            &cx.connection.external_account_id,
            latest,
            mp4s.len(),
        );
        if state
            .seen
            .get(&meeting.uuid)
            .is_some_and(|s| s.version == item.version)
        {
            return;
        }
        state.seen.insert(
            meeting.uuid.clone(),
            Seen {
                version: item.version,
                start,
            },
        );
        items.push(item);
    }

    /// One provider call of the run. Returns when the call is done; the run says what is next.
    async fn step(
        &self,
        cx: &ConnCtx,
        state: &mut Cursor,
        run: &mut Run,
        items: &mut Vec<NormalizedItem>,
    ) -> Result<(), ConnectorError> {
        let via = self.via(cx);
        if let Some(uuid) = run.recheck.last().cloned() {
            match self.client.meeting_recordings(&via, &uuid).await {
                Ok(meeting) => self.evaluate(cx, state, &meeting, items),
                // Zoom forgot it (deleted or expired): nothing more to wait for.
                Err(ConnectorError::NotFound) => {
                    state.pending.remove(&uuid);
                }
                Err(error) => return Err(error),
            }
            run.recheck.pop();
            return Ok(());
        }
        if let Some(mut scan) = run.scan.take() {
            let Some((from, to)) = run.chunk(scan.chunk) else {
                return Ok(());
            };
            let page = match self
                .client
                .list_recordings(
                    &via,
                    &scan.user,
                    &from.to_string(),
                    &to.to_string(),
                    scan.page_token.as_deref(),
                )
                .await
            {
                Ok(page) => page,
                // The user was removed since the listing.
                Err(ConnectorError::NotFound) => return Ok(()),
                Err(error) => {
                    run.scan = Some(scan);
                    return Err(error);
                }
            };
            for meeting in &page.meetings {
                self.evaluate(cx, state, meeting, items);
            }
            match page.next_page_token.filter(|t| !t.is_empty()) {
                Some(token) => scan.page_token = Some(token),
                None => {
                    scan.chunk += 1;
                    scan.page_token = None;
                }
            }
            if run.chunk(scan.chunk).is_some() {
                run.scan = Some(scan);
            }
            return Ok(());
        }
        if let Some(user) = run.users.pop() {
            run.scan = Some(Scan {
                user,
                chunk: 0,
                page_token: None,
            });
            return Ok(());
        }
        let page = self
            .client
            .list_users(&via, run.users_token.as_deref())
            .await?;
        run.users_token = page.next_page_token.filter(|t| !t.is_empty());
        run.users_done = run.users_token.is_none();
        // Popped from the back: keep the listing's order.
        run.users.extend(page.users.into_iter().rev().map(|u| u.id));
        Ok(())
    }
}

#[async_trait]
impl SyncSource for ZoomConnector {
    async fn sync(
        &self,
        cx: &ConnCtx,
        stream: &str,
        mode: SyncMode,
        cursor: Option<Value>,
        budget: Budget,
    ) -> Result<SyncPage, ConnectorError> {
        if stream != STREAM {
            return Err(ConnectorError::Permanent {
                code: "unknown_stream".to_owned(),
                message: format!("Zoom has no stream `{stream}`"),
            });
        }
        let backfill_days = self.settings.backfill_days;
        let mut state = Cursor::parse(cursor);
        state.prune(cx.now, backfill_days);
        let mut run = match state.run.take() {
            Some(run) => run,
            None => {
                let (from, to) = window(mode, &budget, cx.now, backfill_days);
                Run {
                    from,
                    to,
                    recheck: state.pending.keys().cloned().collect(),
                    users_token: None,
                    users_done: false,
                    users: Vec::new(),
                    scan: None,
                }
            }
        };
        let clock = Stopwatch::new(cx, &budget);
        let mut items: Vec<NormalizedItem> = Vec::new();
        let mut calls = 0_u32;
        while run.more() {
            match self.step(cx, &mut state, &mut run, &mut items).await {
                Ok(()) => {}
                // Later calls of a run that read some: hand over what was read, with the cursor
                // at the failed call, and let the next call meet the same limit or outage with
                // nothing to lose, so the retry delay applies (ADR-0015 item 11).
                Err(error) if calls > 0 && is_retryable(&error) => break,
                Err(error) => return Err(error),
            }
            calls += 1;
            if calls >= budget.max_pages || clock.expired() || items.len() >= MAX_ITEMS {
                break;
            }
        }
        if run.more() {
            state.run = Some(run);
            return Ok(SyncPage {
                items,
                cursor: state.to_value(),
                done: false,
            });
        }
        state.prune(cx.now, backfill_days);
        Ok(SyncPage {
            items,
            cursor: state.to_value(),
            done: true,
        })
    }

    fn poll_every(&self, stream: &str) -> Option<Duration> {
        (stream == STREAM).then_some(POLL_EVERY)
    }
}
