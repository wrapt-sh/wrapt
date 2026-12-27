//! The sync streams (ADR-0047 section 3, D3 to D5).
//!
//! * `granola_note` — **backfill**: pass `created`, notes created after `now - backfill_days`.
//!   **Reconcile**: pass `updated` (notes updated after the previous run's watermark,
//!   `Budget.since`), then pass `created` (notes created after `now - reconcile_lookback_days`,
//!   which finds notes shared late without an `updated_at` change), skipping what pass one
//!   emitted. **Incremental**: nothing (the poll uses the other stream).
//! * `granola_note_changes` — **incremental** only, run by the core's poll every two minutes:
//!   notes updated after `Budget.since - 2 min` (the overlap covers clock skew and a page that
//!   failed). Backfill and reconcile answer `done` at once, without a provider call.
//!
//! Every listing names the connection's `folder_id`. Items are thin: the note id and times
//! (`NormalizedItem::granola_note`); the Meetings module reads the note through `GranolaNotes`.
//!
//! **Cursor** (opaque to the core): `{"v": 1, "pass": "updated"|"created", "updated_after"?,
//! "created_after"?, "page"?, "seen_until"?}`. The first page of a run computes the filters from
//! the mode, `cx.now` and the budget and stores them, so a continuation never recomputes them
//! from a later clock. `page` is Granola's cursor of the next page to read; `seen_until` is the
//! pass-one filter that pass two skips.

use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::events::GranolaNoteSyncedV1;
use wrapt_integrations_api::sdk::{
    Budget, ConnCtx, ConnectorError, NormalizedItem, SyncMode, SyncPage, SyncSource,
};

use crate::client::{ListNotes, Via};
use crate::config::GranolaConfig;
use crate::connector::{GranolaConnector, bad_config};

/// The notes stream (backfill and reconcile).
pub const NOTE_STREAM: &str = "granola_note";
/// The polled stream of changes.
pub const CHANGES_STREAM: &str = "granola_note_changes";
/// Granola's largest page.
const PAGE_SIZE: u32 = 30;
/// How often the changes stream is polled.
const POLL_EVERY: Duration = Duration::from_secs(120);
/// The poll re-reads this much before its watermark.
const POLL_OVERLAP_SECS: i64 = 120;
/// How far back a run without a watermark looks.
const FIRST_LOOKBACK_DAYS: i64 = 7;
const DAY_SECS: i64 = 24 * 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Pass {
    Updated,
    Created,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Cursor {
    v: u32,
    pass: Pass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    updated_after: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created_after: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    page: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seen_until: Option<Timestamp>,
}

fn minus_secs(t: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_jiff(t.as_jiff() - jiff::SignedDuration::from_secs(secs))
}

impl Cursor {
    /// The cursor of the first page of a run, or `None` when the stream has nothing to do in
    /// this mode.
    fn start(
        stream: &str,
        mode: SyncMode,
        config: &GranolaConfig,
        now: Timestamp,
        since: Option<Timestamp>,
    ) -> Option<Self> {
        let watermark = since.unwrap_or_else(|| minus_secs(now, FIRST_LOOKBACK_DAYS * DAY_SECS));
        let blank = Self {
            v: 1,
            pass: Pass::Created,
            updated_after: None,
            created_after: None,
            page: None,
            seen_until: None,
        };
        match (stream, mode) {
            (NOTE_STREAM, SyncMode::Backfill) => Some(Self {
                created_after: Some(minus_secs(now, config.backfill_days * DAY_SECS)),
                ..blank
            }),
            (NOTE_STREAM, SyncMode::Reconcile) => Some(Self {
                pass: Pass::Updated,
                updated_after: Some(watermark),
                created_after: Some(minus_secs(now, config.reconcile_lookback_days * DAY_SECS)),
                seen_until: Some(watermark),
                ..blank
            }),
            (CHANGES_STREAM, SyncMode::Incremental) => Some(Self {
                pass: Pass::Updated,
                updated_after: Some(minus_secs(watermark, POLL_OVERLAP_SECS)),
                ..blank
            }),
            _ => None,
        }
    }

    fn read(value: &Value) -> Result<Self, ConnectorError> {
        serde_json::from_value(value.clone())
            .ok()
            .filter(|c: &Self| c.v == 1)
            .ok_or_else(|| ConnectorError::Permanent {
                code: "bad_cursor".to_owned(),
                message: "the sync cursor is not one this connector wrote".to_owned(),
            })
    }

    fn to_value(&self) -> Result<Value, ConnectorError> {
        serde_json::to_value(self).map_err(|e| ConnectorError::Permanent {
            code: "bad_cursor".to_owned(),
            message: e.to_string(),
        })
    }
}

/// A cursor value that means "no cursor": the core may pass `null` or an empty object.
fn is_blank(cursor: &Value) -> bool {
    cursor.is_null() || cursor.as_object().is_some_and(|o| !o.contains_key("v"))
}

fn finished() -> SyncPage {
    SyncPage {
        items: Vec::new(),
        cursor: None,
        done: true,
    }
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

#[async_trait]
impl SyncSource for GranolaConnector {
    async fn sync(
        &self,
        cx: &ConnCtx,
        stream: &str,
        mode: SyncMode,
        cursor: Option<Value>,
        budget: Budget,
    ) -> Result<SyncPage, ConnectorError> {
        if stream != NOTE_STREAM && stream != CHANGES_STREAM {
            return Err(ConnectorError::Permanent {
                code: "unknown_stream".to_owned(),
                message: format!("Granola has no stream `{stream}`"),
            });
        }
        let config = GranolaConfig::parse(&cx.connection.config).map_err(bad_config)?;
        let mut cur = match cursor.as_ref().filter(|c| !is_blank(c)) {
            Some(value) => Cursor::read(value)?,
            None => match Cursor::start(stream, mode, &config, cx.now, budget.since) {
                Some(cur) => cur,
                None => return Ok(finished()),
            },
        };
        let reconciling = stream == NOTE_STREAM && mode == SyncMode::Reconcile;

        // Real time spent, so the budget holds whatever clock the core runs on.
        let allowed = budget
            .deadline
            .as_jiff()
            .duration_since(cx.now.as_jiff())
            .as_secs();
        let allowed = Duration::from_secs(u64::try_from(allowed).unwrap_or(0));
        let started = Instant::now();
        let via = Via::of(&self.base, cx);
        let mut pages = 0_u32;
        let mut items: Vec<NormalizedItem> = Vec::new();
        let mut done = false;

        while !done {
            if pages > 0 && (pages >= budget.max_pages || started.elapsed() >= allowed) {
                break;
            }
            let params = ListNotes {
                updated_after: (cur.pass == Pass::Updated)
                    .then_some(cur.updated_after)
                    .flatten(),
                created_after: (cur.pass == Pass::Created)
                    .then_some(cur.created_after)
                    .flatten(),
                folder_id: Some(config.folder_id.clone()),
                cursor: cur.page.clone(),
                page_size: Some(PAGE_SIZE),
                ..ListNotes::default()
            };
            let page = match self.client.list_notes(&via, &params).await {
                Ok(page) => page,
                // Later pages of a run that read some: hand over what was read, with the cursor at
                // the failed page, and let the next call meet the same limit or outage with
                // nothing to lose, so the retry delay applies (ADR-0015 item 11).
                Err(e) if pages > 0 && is_retryable(&e) => break,
                Err(e) => return Err(e),
            };
            pages += 1;
            for note in page.notes {
                // Pass two skips what pass one (updated after the watermark) already emitted;
                // the provider's filter is strict, so is this one.
                if cur.pass == Pass::Created
                    && reconciling
                    && cur.seen_until.is_some_and(|s| note.updated_at > s)
                {
                    continue;
                }
                items.push(NormalizedItem::granola_note(GranolaNoteSyncedV1 {
                    connection_id: cx.connection.id.as_uuid(),
                    note_id: note.id,
                    created_at: note.created_at,
                    updated_at: note.updated_at,
                    deleted_at: note.deleted_at,
                }));
            }
            match page.cursor.filter(|_| page.has_more) {
                Some(next) => cur.page = Some(next),
                None if reconciling && cur.pass == Pass::Updated => {
                    cur.pass = Pass::Created;
                    cur.page = None;
                }
                None => done = true,
            }
        }

        Ok(SyncPage {
            items,
            cursor: if done { None } else { Some(cur.to_value()?) },
            done,
        })
    }

    fn poll_every(&self, stream: &str) -> Option<Duration> {
        (stream == CHANGES_STREAM).then_some(POLL_EVERY)
    }
}
