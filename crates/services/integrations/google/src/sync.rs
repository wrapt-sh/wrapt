//! The stream `google_calendar_event` (SV3b D8): full listings, sync-token reads, the snapshot
//! marker, bounded runs, hot windows and the cursor.

use std::time::{Duration, Instant};

use async_trait::async_trait;
use http::Method;
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::events::{GoogleCalendarEventSyncedV1, GoogleCalendarResyncedV1};
use wrapt_integrations_api::sdk::{
    Budget, ConnCtx, ConnectorError, NormalizedItem, SyncMode, SyncPage, SyncSource,
};

use crate::channel::Channel;
use crate::client::{Client, Surface, Via};
use crate::connector::{GoogleConnector, MEET_STREAM, STREAM};
use crate::minimize::{bounded, map_event};
use crate::model::{EventsPage, WireEvent, WireTime};

/// The only calendar the connector reads.
pub const CALENDAR: &str = "primary";
/// One call stops after this many items.
const MAX_ITEMS: usize = 1000;
/// A window read is repeated after this long even when nothing changed.
const WINDOW_EVERY: SignedDuration = SignedDuration::from_mins(10);
/// A hot window opens this long before the event.
const HOT_LEAD: SignedDuration = SignedDuration::from_mins(30);
/// The window read looks this far ahead.
const HOT_LOOKAHEAD: SignedDuration = SignedDuration::from_mins(40);
/// At most this many hot windows are kept.
const MAX_HOT: usize = 20;
const CURSOR_VERSION: u32 = 1;

/// How often the stream is polled while an event is within 30 minutes (a hot window covers now)
/// or while there is no usable resting cursor (ADR-0046: two-minute polling near an event). It is
/// also what `poll_every` answers: the shortest interval, so the core asks.
const POLL_HOT: Duration = Duration::from_secs(2 * 60);

/// How often the stream is polled otherwise (ADR-0046: 10-minute polling).
const POLL_COLD: Duration = Duration::from_secs(10 * 60);

/// How often the Meet recordings stream is polled (CC1b D6).
const POLL_MEET: Duration = Duration::from_secs(15 * 60);

/// What kind of listing a run is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RunKind {
    /// No token: every live event of the window and every master.
    Full,
    /// With the stored sync token: whatever changed.
    Incremental,
}

/// A run that continues across calls.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Run {
    pub kind: RunKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listing_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_start: Option<Timestamp>,
    #[serde(default)]
    pub tombstones: bool,
    #[serde(default)]
    pub emitted: u32,
}

/// A time at which the stream polls faster: `[event start - 30 min, event end]`. Times only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Hot {
    pub from: Timestamp,
    pub to: Timestamp,
}

/// The stream's cursor (D8). Unknown members are ignored.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Cursor {
    pub v: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<Run>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hot: Vec<Hot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_read_at: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<Channel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_retry_at: Option<Timestamp>,
}

impl Cursor {
    /// The stored cursor; one that does not parse (or is from the future) is a lost cursor.
    fn parse(value: Option<Value>) -> Self {
        let Some(value) = value else {
            return Self::default();
        };
        match serde_json::from_value::<Self>(value) {
            Ok(cursor) if cursor.v <= CURSOR_VERSION => cursor,
            _ => {
                tracing::warn!("the Google calendar cursor does not parse; listing in full");
                Self::default()
            }
        }
    }

    fn to_value(&self) -> Option<Value> {
        let mut copy = self.clone();
        copy.v = CURSOR_VERSION;
        serde_json::to_value(copy).ok()
    }
}

pub(crate) fn plus(ts: Timestamp, by: SignedDuration) -> Timestamp {
    ts.as_jiff()
        .checked_add(by)
        .map_or(ts, Timestamp::from_jiff)
}

fn minus(ts: Timestamp, by: SignedDuration) -> Timestamp {
    ts.as_jiff()
        .checked_sub(by)
        .map_or(ts, Timestamp::from_jiff)
}

fn full_run(now: Timestamp, window_days: u32, tombstones: bool) -> Run {
    Run {
        kind: RunKind::Full,
        page_token: None,
        listing_id: Some(Uuid::now_v7()),
        started_at: Some(now),
        window_start: Some(minus(
            now,
            SignedDuration::from_hours(24 * i64::from(window_days)),
        )),
        tombstones,
        emitted: 0,
    }
}

fn incremental_run(now: Timestamp) -> Run {
    Run {
        kind: RunKind::Incremental,
        page_token: None,
        listing_id: None,
        started_at: Some(now),
        window_start: None,
        tombstones: true,
        emitted: 0,
    }
}

/// An instant of a Google time: `dateTime`, or the date's midnight (UTC).
fn instant(time: &WireTime) -> Option<Timestamp> {
    if let Some(text) = &time.date_time {
        return text.parse().ok();
    }
    let date: jiff::civil::Date = time.date.as_deref()?.parse().ok()?;
    let zoned = date.to_zoned(jiff::tz::TimeZone::UTC).ok()?;
    Some(Timestamp::from_jiff(zoned.timestamp()))
}

fn is_cancelled(event: &WireEvent) -> bool {
    event.status.as_deref() == Some("cancelled")
}

/// Whether a full listing emits `event`: live events that end at or after the window start,
/// every master whatever its first occurrence's dates, and (after a lost token)
/// every cancelled entry.
fn wanted(run: &Run, event: &WireEvent) -> bool {
    if run.kind == RunKind::Incremental {
        return true;
    }
    if is_cancelled(event) {
        return run.tombstones;
    }
    if !event.recurrence.is_empty() {
        return true;
    }
    let Some(window_start) = run.window_start else {
        return true;
    };
    let end = event
        .end
        .as_ref()
        .and_then(instant)
        .or_else(|| event.start.as_ref().and_then(instant));
    end.is_none_or(|end| end >= window_start)
}

/// A sync call's clock: the budget's deadline measured in real time spent, whatever clock the
/// core runs on.
pub(crate) struct Stopwatch {
    started: Instant,
    allowed: Duration,
}

impl Stopwatch {
    pub(crate) fn new(cx: &ConnCtx, budget: &Budget) -> Self {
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

    pub(crate) fn expired(&self) -> bool {
        self.started.elapsed() >= self.allowed
    }
}

impl GoogleConnector {
    /// One listing request: the same parameters for full and token requests.
    async fn list_page(
        &self,
        cx: &ConnCtx,
        page_token: Option<&str>,
        sync_token: Option<&str>,
    ) -> Result<EventsPage, ConnectorError> {
        let mut query = vec![
            ("singleEvents", "false".to_owned()),
            ("showDeleted", "true".to_owned()),
            ("maxResults", self.settings().page_size.to_string()),
        ];
        if let Some(token) = sync_token {
            query.push(("syncToken", token.to_owned()));
        }
        if let Some(token) = page_token {
            query.push(("pageToken", token.to_owned()));
        }
        self.calendar_get(cx, &query).await
    }

    /// `events.list` with `query`.
    pub(crate) async fn calendar_get(
        &self,
        cx: &ConnCtx,
        query: &[(&str, String)],
    ) -> Result<EventsPage, ConnectorError> {
        let url = Client::url(
            &self.settings().api_base_url,
            &["calendar", "v3", "calendars", CALENDAR, "events"],
            query,
        );
        let reply = self
            .client()
            .with_tokens(
                cx.tokens.as_ref(),
                Via {
                    gate: cx.gate.as_ref(),
                    now: cx.now,
                },
                Surface::Calendar,
                Method::GET,
                &url,
                None,
            )
            .await?;
        reply.json()
    }

    fn event_item(cx: &ConnCtx, owner: Uuid, run: &Run, wire: &WireEvent) -> NormalizedItem {
        let payload = GoogleCalendarEventSyncedV1 {
            connection_id: cx.connection.id.as_uuid(),
            owner_user_id: owner,
            account_email: cx
                .connection
                .metadata
                .get("email")
                .and_then(Value::as_str)
                .map(str::to_owned),
            calendar_id: CALENDAR.to_owned(),
            listing_id: if run.kind == RunKind::Full {
                run.listing_id
            } else {
                None
            },
            event: map_event(wire),
        };
        let fallback = run.started_at.unwrap_or(cx.now).as_jiff().as_millisecond();
        NormalizedItem::google_calendar_event(
            bounded(payload),
            &cx.connection.external_account_id,
            fallback,
        )
    }

    /// After a run that reached Google: the window read, then the push channel. Neither can fail
    /// the run.
    async fn after_run(&self, cx: &ConnCtx, state: &mut Cursor, emitted: bool) {
        let due = emitted
            || state
                .window_read_at
                .is_none_or(|at| cx.now.as_jiff().duration_since(at.as_jiff()) >= WINDOW_EVERY);
        if due {
            match self.window_read(cx).await {
                Ok(hot) => {
                    state.hot = hot;
                    state.window_read_at = Some(cx.now);
                }
                Err(error) => tracing::warn!(%error, "the Google hot-window read failed"),
            }
        }
        crate::channel::ensure(self, cx, state).await;
    }

    /// The events in the next 40 minutes as hot windows.
    async fn window_read(&self, cx: &ConnCtx) -> Result<Vec<Hot>, ConnectorError> {
        let query = [
            ("singleEvents", "true".to_owned()),
            ("timeMin", cx.now.to_string()),
            ("timeMax", plus(cx.now, HOT_LOOKAHEAD).to_string()),
            ("showDeleted", "false".to_owned()),
            ("maxResults", "50".to_owned()),
        ];
        let page = self.calendar_get(cx, &query).await?;
        let mut hot = Vec::new();
        for event in page.events() {
            if is_cancelled(&event) {
                continue;
            }
            let Some(start) = event
                .start
                .as_ref()
                .filter(|t| t.date_time.is_some())
                .and_then(instant)
            else {
                continue;
            };
            let end = event.end.as_ref().and_then(instant).unwrap_or(start);
            hot.push(Hot {
                from: minus(start, HOT_LEAD),
                to: end.max(start),
            });
            if hot.len() >= MAX_HOT {
                break;
            }
        }
        Ok(hot)
    }
}

#[async_trait]
impl SyncSource for GoogleConnector {
    fn poll_every(&self, stream: &str) -> Option<Duration> {
        match stream {
            STREAM => Some(POLL_HOT),
            MEET_STREAM => Some(POLL_MEET),
            _ => None,
        }
    }

    fn poll_every_for(
        &self,
        stream: &str,
        cursor: Option<&Value>,
        now: Timestamp,
    ) -> Option<Duration> {
        if stream == MEET_STREAM {
            return Some(POLL_MEET);
        }
        if stream != STREAM {
            return None;
        }
        // No resting cursor, or one that is not ours: the next run lists in full, so look soon.
        let state = cursor
            .filter(|v| !v.is_null())
            .and_then(|v| serde_json::from_value::<Cursor>(v.clone()).ok())
            .filter(|c| c.v <= CURSOR_VERSION);
        Some(match state {
            Some(c) if !c.hot.iter().any(|h| h.from <= now && now <= h.to) => POLL_COLD,
            _ => POLL_HOT,
        })
    }

    async fn sync(
        &self,
        cx: &ConnCtx,
        stream: &str,
        mode: SyncMode,
        cursor: Option<Value>,
        budget: Budget,
    ) -> Result<SyncPage, ConnectorError> {
        if stream == MEET_STREAM {
            return self.sync_meet(cx, mode, cursor, budget).await;
        }
        if stream != STREAM {
            return Err(ConnectorError::Permanent {
                code: "unknown_stream".to_owned(),
                message: format!("the Google connector has no stream `{stream}`"),
            });
        }
        let owner = cx
            .connection
            .owner_user_id
            .ok_or_else(|| ConnectorError::Permanent {
                code: "no_owner".to_owned(),
                message: "a Google connection has an owner".to_owned(),
            })?;
        let days = self.settings().backfill_days;
        let mut state = Cursor::parse(cursor);
        let mut run = state.run.take().unwrap_or_else(|| match mode {
            SyncMode::Backfill => full_run(cx.now, days, false),
            SyncMode::Incremental | SyncMode::Reconcile => {
                if state.sync_token.is_some() {
                    incremental_run(cx.now)
                } else {
                    full_run(cx.now, days, true)
                }
            }
        });
        let clock = Stopwatch::new(cx, &budget);
        let mut items: Vec<NormalizedItem> = Vec::new();
        let mut pages = 0_u32;
        loop {
            let token = (run.kind == RunKind::Incremental)
                .then(|| state.sync_token.clone())
                .flatten();
            let page = match self
                .list_page(cx, run.page_token.as_deref(), token.as_deref())
                .await
            {
                Ok(page) => page,
                Err(ConnectorError::Permanent { code, .. })
                    if code == "http_410" && token.is_some() =>
                {
                    // The token is gone: the same run continues as a full listing.
                    tracing::info!("the Google sync token expired; listing in full");
                    state.sync_token = None;
                    run = full_run(cx.now, days, true);
                    continue;
                }
                Err(error) => return Err(error),
            };
            pages += 1;
            for wire in page.events() {
                if wanted(&run, &wire) {
                    items.push(Self::event_item(cx, owner, &run, &wire));
                    run.emitted = run.emitted.saturating_add(1);
                }
            }
            run.page_token = page.next_page_token.clone().filter(|t| !t.is_empty());
            if run.page_token.is_none() {
                if page.next_sync_token.is_none() {
                    tracing::warn!("Google sent no sync token; the next run lists in full");
                }
                state.sync_token = page.next_sync_token.clone();
                if run.kind == RunKind::Full {
                    let started_at = run.started_at.unwrap_or(cx.now);
                    items.push(NormalizedItem::google_calendar_resynced(
                        GoogleCalendarResyncedV1 {
                            connection_id: cx.connection.id.as_uuid(),
                            owner_user_id: owner,
                            calendar_id: CALENDAR.to_owned(),
                            listing_id: run.listing_id.unwrap_or_else(Uuid::now_v7),
                            started_at,
                            window_start: run
                                .window_start
                                .unwrap_or_else(|| minus(started_at, SignedDuration::ZERO)),
                            item_count: run.emitted,
                        },
                        &cx.connection.external_account_id,
                    ));
                }
                self.after_run(cx, &mut state, run.emitted > 0).await;
                return Ok(SyncPage {
                    items,
                    cursor: state.to_value(),
                    done: true,
                });
            }
            if pages >= budget.max_pages || clock.expired() || items.len() >= MAX_ITEMS {
                state.run = Some(run);
                return Ok(SyncPage {
                    items,
                    cursor: state.to_value(),
                    done: false,
                });
            }
        }
    }
}
