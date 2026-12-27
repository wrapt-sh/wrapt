//! The stream `google_meet_recording` (CC1b D6): conference records, their recordings and the
//! Drive file of each generated one.
//!
//! * **Windows.** An incremental run lists conference records that ended at or after
//!   `Budget.since - 6 h` (so an outage of any length is caught up once runs succeed again);
//!   a backfill or reconcile lists the whole horizon, `min(backfill_days, 30)` days. Nothing
//!   reaches back further than Meet keeps a record (30 days).
//! * **Pending set.** A conference that ended with a recording not yet `FILE_GENERATED` is kept
//!   in the cursor and re-read by name on every run, whatever the window, until every recording
//!   is generated or the record expires.
//! * **Seen set.** The names of the recordings already emitted, for 30 days, so a re-read does
//!   not emit them again (re-emission would be harmless: the consumer upserts).

use std::collections::{BTreeMap, HashMap};

use http::Method;
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::events::{GoogleMeetRecording, GoogleMeetRecordingSyncedV1};
use wrapt_integrations_api::sdk::{
    Budget, ConnCtx, ConnectorError, NormalizedItem, SyncMode, SyncPage,
};

use crate::client::{Client, Surface, Via};
use crate::connector::GoogleConnector;
use crate::model::{WireConferenceRecord, WireRecordingsPage, WireRecordsPage, WireSpace};
use crate::oauth::{DRIVE_MEET_SCOPE, MEET_SCOPE};
use crate::sync::Stopwatch;

const CURSOR_VERSION: u32 = 1;
/// How long Meet keeps a conference record.
const HORIZON_DAYS: i64 = 30;
/// An incremental window starts this long before the previous run began.
const INCREMENTAL_MARGIN: SignedDuration = SignedDuration::from_hours(6);
/// One call stops after this many items.
const MAX_ITEMS: usize = 500;
/// `pageSize` of the Meet listings.
const MAX_PAGE_SIZE: u32 = 100;
/// Pages of one record's recordings read at most.
const MAX_RECORDING_PAGES: usize = 10;
/// Bounds of the cursor's sets.
const MAX_SEEN: usize = 5000;
const MAX_PENDING: usize = 500;

fn horizon() -> SignedDuration {
    SignedDuration::from_hours(24 * HORIZON_DAYS)
}

fn minus(ts: Timestamp, by: SignedDuration) -> Timestamp {
    ts.as_jiff()
        .checked_sub(by)
        .map_or(ts, Timestamp::from_jiff)
}

fn time(text: Option<&str>) -> Option<Timestamp> {
    text?
        .parse::<jiff::Timestamp>()
        .ok()
        .map(Timestamp::from_jiff)
}

/// A conference that ended with a recording not yet generated.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Pending {
    space: String,
    start: Timestamp,
    end: Timestamp,
    first_seen: Timestamp,
}

/// A conference record still to read in this run.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Todo {
    name: String,
    space: String,
    start: Timestamp,
    end: Timestamp,
}

/// A run that continues across calls.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Run {
    window_start: Timestamp,
    /// The next `conferenceRecords.list` page; `None` before the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    page_token: Option<String>,
    #[serde(default)]
    listed: bool,
    #[serde(default)]
    list_done: bool,
    #[serde(default)]
    todo: Vec<Todo>,
    /// Pending records queued at the start of the run, so the listing does not queue them twice.
    #[serde(default)]
    queued: Vec<String>,
}

/// The stream's cursor.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Cursor {
    v: u32,
    pending: BTreeMap<String, Pending>,
    seen: BTreeMap<String, Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    run: Option<Run>,
}

impl Cursor {
    fn parse(value: Option<Value>) -> Self {
        let Some(value) = value.filter(|v| !v.is_null()) else {
            return Self::default();
        };
        match serde_json::from_value::<Self>(value) {
            Ok(cursor) if cursor.v <= CURSOR_VERSION => cursor,
            _ => {
                tracing::warn!("the Google Meet cursor does not parse; reading from scratch");
                Self::default()
            }
        }
    }

    fn to_value(&self) -> Option<Value> {
        let mut copy = self.clone();
        copy.v = CURSOR_VERSION;
        serde_json::to_value(copy).ok()
    }

    /// Forgets what the horizon makes irrelevant and bounds the sets.
    fn prune(&mut self, now: Timestamp) {
        let floor = minus(now, horizon());
        self.seen.retain(|_, ended| *ended >= floor);
        // A record's lifetime is 30 days from its start.
        self.pending.retain(|_, p| p.start >= floor);
        while self.seen.len() > MAX_SEEN {
            let oldest = self
                .seen
                .iter()
                .min_by_key(|(_, t)| **t)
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

fn window_start(mode: SyncMode, budget: &Budget, now: Timestamp, backfill_days: u32) -> Timestamp {
    let floor = minus(now, horizon());
    match mode {
        SyncMode::Incremental => minus(budget.since.unwrap_or(now), INCREMENTAL_MARGIN).max(floor),
        SyncMode::Backfill | SyncMode::Reconcile => {
            let days = i64::from(backfill_days.min(u32::try_from(HORIZON_DAYS).unwrap_or(30)));
            minus(now, SignedDuration::from_hours(24 * days)).max(floor)
        }
    }
}

fn has_scopes(cx: &ConnCtx) -> bool {
    let granted = &cx.connection.granted_scopes;
    [MEET_SCOPE, DRIVE_MEET_SCOPE]
        .iter()
        .all(|scope| granted.iter().any(|g| g == scope))
}

impl GoogleConnector {
    pub(crate) async fn sync_meet(
        &self,
        cx: &ConnCtx,
        mode: SyncMode,
        cursor: Option<Value>,
        budget: Budget,
    ) -> Result<SyncPage, ConnectorError> {
        if !has_scopes(cx) {
            // The person did not grant (or has not yet re-granted) the Meet scopes: nothing to
            // read, and nothing wrong.
            return Ok(SyncPage {
                items: vec![],
                cursor,
                done: true,
            });
        }
        let owner = cx
            .connection
            .owner_user_id
            .ok_or_else(|| ConnectorError::Permanent {
                code: "no_owner".to_owned(),
                message: "a Google connection has an owner".to_owned(),
            })?;
        let mut state = Cursor::parse(cursor);
        state.prune(cx.now);
        let mut run = match state.run.take() {
            Some(run) => run,
            None => {
                let todo: Vec<Todo> = state
                    .pending
                    .iter()
                    .map(|(name, p)| Todo {
                        name: name.clone(),
                        space: p.space.clone(),
                        start: p.start,
                        end: p.end,
                    })
                    .collect();
                Run {
                    window_start: window_start(
                        mode,
                        &budget,
                        cx.now,
                        self.settings().backfill_days,
                    ),
                    page_token: None,
                    listed: false,
                    list_done: false,
                    queued: todo.iter().map(|t| t.name.clone()).collect(),
                    todo,
                }
            }
        };
        let clock = Stopwatch::new(cx, &budget);
        let mut items: Vec<NormalizedItem> = Vec::new();
        let mut calls = 0_u32;
        let mut spaces: HashMap<String, Option<String>> = HashMap::new();
        loop {
            while let Some(todo) = run.todo.pop() {
                calls += self
                    .read_record(cx, owner, &todo, &mut state, &mut spaces, &mut items)
                    .await?;
                if calls >= budget.max_pages || clock.expired() || items.len() >= MAX_ITEMS {
                    return Ok(self.suspend(state, run, items));
                }
            }
            if run.list_done {
                break;
            }
            let page = self.list_records(cx, &run).await?;
            calls += 1;
            run.listed = true;
            run.page_token = page.next_page_token.filter(|t| !t.is_empty());
            run.list_done = run.page_token.is_none();
            let mut queue: Vec<Todo> = page
                .conference_records
                .iter()
                .filter(|r| !run.queued.contains(&r.name))
                .filter_map(todo_of)
                .collect();
            // Popped from the back: keep the listing's order.
            queue.reverse();
            run.todo = queue;
            if calls >= budget.max_pages || clock.expired() {
                return Ok(self.suspend(state, run, items));
            }
        }
        state.prune(cx.now);
        Ok(SyncPage {
            items,
            cursor: state.to_value(),
            done: true,
        })
    }

    #[allow(clippy::unused_self)]
    fn suspend(&self, mut state: Cursor, run: Run, items: Vec<NormalizedItem>) -> SyncPage {
        state.run = Some(run);
        SyncPage {
            items,
            cursor: state.to_value(),
            done: false,
        }
    }

    async fn meet_get(
        &self,
        cx: &ConnCtx,
        segments: &[&str],
        query: &[(&str, String)],
    ) -> Result<crate::client::Reply, ConnectorError> {
        let url = Client::url(&self.settings().meet_base_url, segments, query);
        self.client()
            .with_tokens(
                cx.tokens.as_ref(),
                Via {
                    gate: cx.gate.as_ref(),
                    now: cx.now,
                },
                Surface::Meet,
                Method::GET,
                &url,
                None,
            )
            .await
    }

    async fn list_records(
        &self,
        cx: &ConnCtx,
        run: &Run,
    ) -> Result<WireRecordsPage, ConnectorError> {
        let mut query = vec![
            ("filter", format!("end_time>=\"{}\"", run.window_start)),
            (
                "pageSize",
                self.settings().page_size.min(MAX_PAGE_SIZE).to_string(),
            ),
        ];
        if let Some(token) = &run.page_token {
            query.push(("pageToken", token.clone()));
        }
        self.meet_get(cx, &["v2", "conferenceRecords"], &query)
            .await?
            .json()
    }

    /// Reads one conference record's recordings. Returns the provider calls made.
    async fn read_record(
        &self,
        cx: &ConnCtx,
        owner: uuid::Uuid,
        todo: &Todo,
        state: &mut Cursor,
        spaces: &mut HashMap<String, Option<String>>,
        items: &mut Vec<NormalizedItem>,
    ) -> Result<u32, ConnectorError> {
        let mut calls = 0_u32;
        let mut unfinished = false;
        let mut page_token: Option<String> = None;
        let record_id = todo.name.rsplit('/').next().unwrap_or_default().to_owned();
        for _ in 0..MAX_RECORDING_PAGES {
            let mut query = vec![(
                "pageSize",
                self.settings().page_size.min(MAX_PAGE_SIZE).to_string(),
            )];
            if let Some(token) = &page_token {
                query.push(("pageToken", token.clone()));
            }
            calls += 1;
            let page: WireRecordingsPage = match self
                .meet_get(
                    cx,
                    &["v2", "conferenceRecords", &record_id, "recordings"],
                    &query,
                )
                .await
            {
                Ok(reply) => reply.json()?,
                Err(ConnectorError::NotFound) => {
                    // The record expired or was deleted: nothing more to wait for.
                    state.pending.remove(&todo.name);
                    return Ok(calls);
                }
                Err(error) => return Err(error),
            };
            for recording in &page.recordings {
                let file = recording
                    .drive_destination
                    .as_ref()
                    .and_then(|d| d.file.as_deref())
                    .map(|f| f.strip_prefix("files/").unwrap_or(f))
                    .filter(|f| !f.is_empty());
                let generated = recording.state.as_deref() == Some("FILE_GENERATED");
                let (true, Some(file)) = (generated, file) else {
                    unfinished = true;
                    continue;
                };
                if state.seen.contains_key(&recording.name) {
                    continue;
                }
                let meeting_code = self
                    .meeting_code(cx, &todo.space, spaces, &mut calls)
                    .await?;
                let start = time(recording.start_time.as_deref()).unwrap_or(todo.start);
                let end = time(recording.end_time.as_deref()).unwrap_or(todo.end);
                items.push(NormalizedItem::google_meet_recording(
                    GoogleMeetRecordingSyncedV1 {
                        connection_id: cx.connection.id.as_uuid(),
                        owner_user_id: owner,
                        recording: GoogleMeetRecording {
                            name: recording.name.clone(),
                            conference_record: todo.name.clone(),
                            space: todo.space.clone(),
                            meeting_code,
                            conference_start: todo.start,
                            conference_end: todo.end,
                            start,
                            end,
                            drive_file_id: file.to_owned(),
                        },
                    },
                    &cx.connection.external_account_id,
                ));
                state.seen.insert(recording.name.clone(), todo.end);
            }
            page_token = page.next_page_token.filter(|t| !t.is_empty());
            if page_token.is_none() {
                break;
            }
        }
        if unfinished && todo.start >= minus(cx.now, horizon()) {
            let first_seen = state
                .pending
                .get(&todo.name)
                .map_or(cx.now, |p| p.first_seen);
            state.pending.insert(
                todo.name.clone(),
                Pending {
                    space: todo.space.clone(),
                    start: todo.start,
                    end: todo.end,
                    first_seen,
                },
            );
        } else {
            state.pending.remove(&todo.name);
        }
        Ok(calls)
    }

    /// The space's meeting code (cached for the call); a missing space has none.
    async fn meeting_code(
        &self,
        cx: &ConnCtx,
        space: &str,
        cache: &mut HashMap<String, Option<String>>,
        calls: &mut u32,
    ) -> Result<Option<String>, ConnectorError> {
        if let Some(hit) = cache.get(space) {
            return Ok(hit.clone());
        }
        let id = space.rsplit('/').next().unwrap_or_default();
        let code = if id.is_empty() {
            None
        } else {
            *calls += 1;
            match self.meet_get(cx, &["v2", "spaces", id], &[]).await {
                Ok(reply) => reply
                    .json::<WireSpace>()?
                    .meeting_code
                    .filter(|c| !c.is_empty()),
                Err(ConnectorError::NotFound) => None,
                Err(error) => return Err(error),
            }
        };
        cache.insert(space.to_owned(), code.clone());
        Ok(code)
    }
}

fn todo_of(record: &WireConferenceRecord) -> Option<Todo> {
    let start = time(record.start_time.as_deref())?;
    // A conference that has not ended has nothing to read yet; the listing's filter on
    // `end_time` should have left it out already.
    let end = time(record.end_time.as_deref())?;
    Some(Todo {
        name: record.name.clone(),
        space: record.space.clone().unwrap_or_default(),
        start,
        end,
    })
}
