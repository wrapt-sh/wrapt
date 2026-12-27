//! A deterministic fake Granola API and its fictional fixtures (D10, D11), for the connector's
//! own tests and for `wrapt-app`'s composition tests. Enabled by the `fake` feature.
//!
//! * [`Fixtures`] holds 17 invented notes over two weeks (plus two much older ones), their
//!   folders and spaces, loaded from `tests/fixtures/notes.json` (embedded, so other crates'
//!   tests can use it). The fixture clock is [`Fixtures::clock`], 2026-10-26T12:00:00Z; the
//!   late-shared notes are created exactly 20 and 40 days before it. [`ids`] names the notes
//!   and folders the tests care about.
//! * [`FakeGranola`] serves the documented endpoints on `127.0.0.1:0`:
//!   `GET /v1/notes`, `/v1/notes/{id}` (`include=transcript`), `/v1/notes/{id}/transcript` and
//!   `/v1/folders`. It checks `Authorization: Bearer <key>` (`401` otherwise), lists only notes
//!   that have a summary and a transcript, orders by `(created_at, id)`, and uses opaque cursors.
//!   Date filters are strict (`created_after` means `created_at > value`; a bare date is
//!   midnight UTC): the docs do not say, tests must not depend on the boundary.
//! * Scenario switches change the fake's behaviour; the request log records what the client sent.
//! * [`FakeGranolaNotes`] is an in-memory `GranolaNotes` over the same fixtures.
//!
//! The wire notes are served exactly as the fixtures hold them, including `private_notes_*` and
//! `attachments` for one note: the model must drop them (D2).

// Test support: the handlers return their `Response` as the error of a parse.
#![allow(clippy::result_large_err)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::extract::{Request, State};
use axum::response::Response;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use url::Url;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::domain::GranolaNotes;
use wrapt_integrations_api::granola::GranolaNoteRead;

use crate::model::Note;

/// Ids of the fixture notes, folders and spaces.
pub mod ids {
    /// The "Wrapt" folder, the connection's folder in most tests.
    pub const WRAPT_FOLDER: &str = "fol_hrnsroot000001";
    /// A subfolder of the Wrapt folder ("Wrapt customers").
    pub const SUBFOLDER: &str = "fol_hrnssub0000002";
    /// A folder outside the Wrapt folder, in the main space ("Marketing").
    pub const MARKETING_FOLDER: &str = "fol_othrpub0000001";
    /// A folder in the restricted space ("People ops").
    pub const RESTRICTED_FOLDER: &str = "fol_restrict000001";
    /// The company-wide space.
    pub const MAIN_SPACE: &str = "spa_wrkspcmain0000";
    /// An API-enabled space the Wrapt connection must never import from.
    pub const RESTRICTED_SPACE: &str = "spa_restrctd000000";

    /// 2026-10-12, internal, Wrapt folder; same recurring series as [`WEEKLY_2`].
    pub const WEEKLY_1: &str = "not_weeklysync1000";
    /// 2026-10-19, internal, Wrapt folder.
    pub const WEEKLY_2: &str = "not_weeklysync2000";
    /// 2026-10-13, customer, in the subfolder (membership lists the subfolder and its parent).
    pub const NORTHWIND_1: &str = "not_northwind10000";
    /// The note in the subfolder of the Wrapt folder.
    pub const SUBFOLDER_NOTE: &str = NORTHWIND_1;
    /// 2026-10-20, customer; every `them` line carries `speaker.name`.
    pub const NORTHWIND_2: &str = "not_northwind20000";
    /// The note whose `them` lines are named.
    pub const NAMED_NOTE: &str = NORTHWIND_2;
    /// 2026-10-14, in no folder and no space.
    pub const NO_FOLDER_NOTE: &str = "not_nofolder000100";
    /// 2026-10-15, Wrapt folder; its wire JSON carries `private_notes_*` and `attachments`.
    pub const PRIVATE_FIELDS_NOTE: &str = "not_privatefields0";
    /// 2026-10-16, customer, subfolder.
    pub const CONTOSO_1: &str = "not_contoso1000000";
    /// 2026-10-17, one of two notes of the same `calendar_event_id`.
    pub const CONTOSO_DEMO_A: &str = "not_contosodemoA00";
    /// 2026-10-17, the other note of the same `calendar_event_id`.
    pub const CONTOSO_DEMO_B: &str = "not_contosodemoB00";
    /// 2026-10-18, Wrapt folder; 450 transcript lines, above the `413` threshold.
    pub const LONG_NOTE: &str = "not_longtranscript";
    /// 2026-10-21, Wrapt folder, no calendar event.
    pub const ADHOC_NOTE: &str = "not_adhoc000000100";
    /// 2026-10-22, Wrapt folder, iOS: `Speaker A` and `Speaker B`, both `microphone`.
    pub const IOS_NOTE: &str = "not_iosnote0000010";
    /// 2026-10-23, in the Marketing folder (outside the Wrapt folder).
    pub const MARKETING_NOTE: &str = "not_marketing00010";
    /// 2026-10-24, in a folder of the restricted space: must never be imported.
    pub const RESTRICTED_NOTE: &str = "not_restricted0010";
    /// 2026-10-25, Wrapt folder, no summary yet: never listed, `404` on read.
    pub const UNSUMMARISED_NOTE: &str = "not_unsummarised10";
    /// Created 20 days before the fixture clock, Wrapt folder; for `share_late`.
    pub const LATE_20: &str = "not_late20days0010";
    /// Created 40 days before the fixture clock, Wrapt folder; for `share_late`.
    pub const LATE_40: &str = "not_late40days0010";
}

/// The invented data: notes as Granola's wire JSON, folders and spaces.
#[derive(Debug, Clone)]
pub struct Fixtures {
    /// The key the fake accepts at first.
    pub api_key: String,
    /// The fake's initial "now".
    pub clock: Timestamp,
    /// Transcripts with more lines than this are refused inline (`413`).
    pub transcript_limit_lines: usize,
    /// `Space` objects.
    pub spaces: Vec<Value>,
    /// `Folder` objects (parents before children).
    pub folders: Vec<Value>,
    /// Full `Note` objects, including their transcript; unsummarised ones have a null summary.
    pub notes: Vec<Value>,
}

impl Fixtures {
    /// The embedded fixtures.
    ///
    /// # Panics
    /// If the embedded file is malformed (a bug in the fixtures).
    #[must_use]
    #[allow(clippy::expect_used)]
    pub fn load_default() -> Self {
        Self::from_json(include_str!("../tests/fixtures/notes.json"))
            .expect("the embedded fixtures parse")
    }

    /// Fixtures from JSON: `{api_key, clock, transcript_limit_lines, spaces, folders, notes}`. A
    /// note may carry `transcript_generated: N` instead of a transcript; N deterministic lines
    /// are generated.
    ///
    /// # Errors
    /// A description of what is malformed.
    pub fn from_json(json: &str) -> Result<Self, String> {
        let v: Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
        let arr = |k: &str| {
            v[k].as_array()
                .cloned()
                .ok_or_else(|| format!("`{k}` must be an array"))
        };
        let mut notes = arr("notes")?;
        for n in &mut notes {
            expand(n);
        }
        Ok(Self {
            api_key: v["api_key"].as_str().ok_or("`api_key`")?.to_owned(),
            clock: v["clock"]
                .as_str()
                .and_then(|s| s.parse().ok())
                .ok_or("`clock`")?,
            transcript_limit_lines: usize::try_from(
                v["transcript_limit_lines"]
                    .as_u64()
                    .ok_or("`transcript_limit_lines`")?,
            )
            .map_err(|e| e.to_string())?,
            spaces: arr("spaces")?,
            folders: arr("folders")?,
            notes,
        })
    }

    /// The wire note with `id`.
    #[must_use]
    pub fn note(&self, id: &str) -> Option<&Value> {
        self.notes.iter().find(|n| n["id"] == id)
    }

    /// Whether Granola would list and serve the note: it has a summary and a transcript.
    #[must_use]
    pub fn is_summarised(note: &Value) -> bool {
        note["summary_text"].is_string()
            && note["transcript"].as_array().is_some_and(|t| !t.is_empty())
    }

    /// Every folder id the note is in: its memberships and their ancestors.
    #[must_use]
    pub fn folder_ids_of(&self, note: &Value) -> BTreeSet<String> {
        let parents: BTreeMap<&str, &str> = self
            .folders
            .iter()
            .filter_map(|f| Some((f["id"].as_str()?, f["parent_folder_id"].as_str()?)))
            .collect();
        let mut out = BTreeSet::new();
        for f in note["folder_membership"].as_array().into_iter().flatten() {
            let mut cur = f["id"].as_str();
            for _ in 0..32 {
                let Some(id) = cur else { break };
                out.insert(id.to_owned());
                cur = parents.get(id).copied();
            }
        }
        out
    }
}

/// Replaces `transcript_generated: N` by N deterministic lines.
fn expand(note: &mut Value) {
    let Some(n) = note["transcript_generated"].as_u64() else {
        return;
    };
    let start: Timestamp = note["created_at"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| Timestamp::from_jiff(jiff::Timestamp::UNIX_EPOCH));
    let lines: Vec<Value> = (0..n)
        .map(|i| {
            let i = i64::try_from(i).unwrap_or(0);
            let at = start.as_jiff() + jiff::SignedDuration::from_secs(10 * i);
            let end = at + jiff::SignedDuration::from_secs(8);
            let speaker = if i % 2 == 0 {
                json!({"source": "microphone", "attribution": "me"})
            } else {
                json!({"source": "speaker", "attribution": "them"})
            };
            json!({
                "speaker": speaker,
                "text": format!("Planning item number {i}."),
                "start_time": at.to_string(),
                "end_time": end.to_string(),
            })
        })
        .collect();
    if let Some(o) = note.as_object_mut() {
        o.remove("transcript_generated");
        o.insert("transcript".to_owned(), Value::Array(lines));
    }
}

/// One request the fake received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggedRequest {
    /// The HTTP method.
    pub method: String,
    /// The path, for example `/v1/notes`.
    pub path: String,
    /// The query parameters in the order sent.
    pub query: Vec<(String, String)>,
}

impl LoggedRequest {
    /// The first query parameter called `name`.
    #[must_use]
    pub fn param(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

struct State_ {
    fx: Fixtures,
    key: String,
    revoked: bool,
    now: Timestamp,
    rate_limit: Option<(u32, Option<u64>)>,
    fail: Option<(u32, u16)>,
    late: BTreeMap<String, Timestamp>,
    delay: Duration,
    log: Vec<LoggedRequest>,
}

type Shared = Arc<Mutex<State_>>;

fn lock(s: &Shared) -> MutexGuard<'_, State_> {
    s.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A fake Granola API on loopback. It stops when dropped or on [`stop`](Self::stop).
pub struct FakeGranola {
    shared: Shared,
    base: Url,
    shutdown: Mutex<Option<oneshot::Sender<()>>>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for FakeGranola {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeGranola")
            .field("base", &self.base.as_str())
            .finish_non_exhaustive()
    }
}

impl FakeGranola {
    /// Serves `fixtures` on `127.0.0.1` at a free port.
    ///
    /// # Panics
    /// If the loopback interface cannot be bound.
    #[allow(clippy::expect_used)]
    pub async fn start(fixtures: Fixtures) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind a loopback port");
        let addr = listener.local_addr().expect("local address");
        let base = Url::parse(&format!("http://{addr}/")).expect("a URL");
        let shared: Shared = Arc::new(Mutex::new(State_ {
            key: fixtures.api_key.clone(),
            now: fixtures.clock,
            fx: fixtures,
            revoked: false,
            rate_limit: None,
            fail: None,
            late: BTreeMap::new(),
            delay: Duration::ZERO,
            log: Vec::new(),
        }));
        let app = Router::new().fallback(handle).with_state(shared.clone());
        let (tx, rx) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        Self {
            shared,
            base,
            shutdown: Mutex::new(Some(tx)),
            task: Mutex::new(Some(task)),
        }
    }

    /// The base URL, with a trailing slash: `http://127.0.0.1:<port>/`.
    #[must_use]
    pub fn base_url(&self) -> Url {
        self.base.clone()
    }

    /// The key the fake currently accepts.
    #[must_use]
    pub fn api_key(&self) -> String {
        lock(&self.shared).key.clone()
    }

    /// Stops serving and waits until the port is free.
    pub async fn stop(self) {
        self.stop_serving().await;
    }

    /// Like [`stop`](Self::stop), through a shared reference (the fake then refuses connections).
    pub async fn stop_serving(&self) {
        if let Some(tx) = self
            .shutdown
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            let _ = tx.send(());
        }
        let task = self
            .task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(mut task) = task
            && tokio::time::timeout(Duration::from_secs(2), &mut task)
                .await
                .is_err()
        {
            task.abort();
        }
    }

    // -- the clock ------------------------------------------------------------------------

    /// The fake's "now": the fixture clock until [`set_now`](Self::set_now).
    #[must_use]
    pub fn now(&self) -> Timestamp {
        lock(&self.shared).now
    }

    /// Moves the fake's clock. A note shared with [`share_late`](Self::share_late) appears once
    /// the clock reaches its time.
    pub fn set_now(&self, now: Timestamp) {
        lock(&self.shared).now = now;
    }

    /// The instant `days` days before the fake's "now".
    #[must_use]
    pub fn days_ago(&self, days: i64) -> Timestamp {
        Timestamp::from_jiff(self.now().as_jiff() - jiff::SignedDuration::from_hours(24 * days))
    }

    // -- scenario switches ----------------------------------------------------------------

    /// The next `n` requests get `429`, with `Retry-After: <seconds>` when given.
    pub fn rate_limit_next(&self, n: u32, retry_after: Option<u64>) {
        lock(&self.shared).rate_limit = Some((n, retry_after));
    }

    /// The next `n` requests get `status` (for example 503, or 403).
    pub fn fail_next(&self, n: u32, status: u16) {
        lock(&self.shared).fail = Some((n, status));
    }

    /// Every request gets `401` from now on (the workspace key was revoked).
    pub fn revoke_key(&self) {
        lock(&self.shared).revoked = true;
    }

    /// Accepts `new` instead of the current key (and clears a revocation).
    pub fn rotate_key(&self, new: impl Into<String>) {
        let mut s = lock(&self.shared);
        s.key = new.into();
        s.revoked = false;
    }

    /// Hides the note from listings and reads until the fake's clock reaches `at`. Its
    /// `updated_at` does not change: a poll by `updated_after` never finds it.
    pub fn share_late(&self, note_id: &str, at: Timestamp) {
        lock(&self.shared).late.insert(note_id.to_owned(), at);
    }

    /// Sets the note's `updated_at` to `at` (an edit of the summary).
    pub fn edit(&self, note_id: &str, at: Timestamp) {
        let mut s = lock(&self.shared);
        if let Some(n) = s.fx.notes.iter_mut().find(|n| n["id"] == note_id) {
            n["updated_at"] = Value::String(at.to_string());
        }
    }

    /// Marks the note deleted at `at`. Like Granola for a key that sees all workspace notes, the
    /// fake keeps listing it (with `deleted_at`) and `GET /v1/notes/{id}` still answers `200`.
    pub fn delete(&self, note_id: &str, at: Timestamp) {
        let mut s = lock(&self.shared);
        if let Some(n) = s.fx.notes.iter_mut().find(|n| n["id"] == note_id) {
            n["deleted_at"] = Value::String(at.to_string());
        }
    }

    /// Every response waits `delay` before it is sent (slow-API scenarios).
    pub fn delay_responses(&self, delay: Duration) {
        lock(&self.shared).delay = delay;
    }

    /// Adds a full wire note (see [`wire_note`](Self::wire_note) for a template).
    pub fn add_note(&self, mut note: Value) {
        expand(&mut note);
        lock(&self.shared).fx.notes.push(note);
    }

    /// Deletes the folder and its subfolders: they vanish from `/v1/folders` and from every
    /// note's membership, so a listing filtered by them is empty.
    pub fn remove_folder(&self, folder_id: &str) {
        let mut s = lock(&self.shared);
        let mut gone: BTreeSet<String> = BTreeSet::from([folder_id.to_owned()]);
        loop {
            let before = gone.len();
            for f in &s.fx.folders {
                if let (Some(id), Some(parent)) = (f["id"].as_str(), f["parent_folder_id"].as_str())
                    && gone.contains(parent)
                {
                    gone.insert(id.to_owned());
                }
            }
            if gone.len() == before {
                break;
            }
        }
        s.fx.folders
            .retain(|f| f["id"].as_str().is_none_or(|id| !gone.contains(id)));
        for n in &mut s.fx.notes {
            if let Some(m) = n["folder_membership"].as_array_mut() {
                m.retain(|f| f["id"].as_str().is_none_or(|id| !gone.contains(id)));
            }
        }
    }

    /// A copy of a note's wire JSON, whether or not it is currently visible.
    #[must_use]
    pub fn wire_note(&self, id: &str) -> Option<Value> {
        lock(&self.shared).fx.note(id).cloned()
    }

    // -- the request log ------------------------------------------------------------------

    /// The requests received so far, oldest first (including refused ones).
    #[must_use]
    pub fn requests(&self) -> Vec<LoggedRequest> {
        lock(&self.shared).log.clone()
    }

    /// Forgets the logged requests.
    pub fn clear_requests(&self) {
        lock(&self.shared).log.clear();
    }
}

impl Drop for FakeGranola {
    fn drop(&mut self) {
        if let Some(tx) = self
            .shutdown
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            let _ = tx.send(());
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The server

async fn handle(State(shared): State<Shared>, req: Request) -> Response {
    let method = req.method().to_string();
    let path = req.uri().path().to_owned();
    let query: Vec<(String, String)> =
        url::form_urlencoded::parse(req.uri().query().unwrap_or("").as_bytes())
            .into_owned()
            .collect();
    let auth = req
        .headers()
        .get(http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let (response, delay) = {
        let mut s = lock(&shared);
        s.log.push(LoggedRequest {
            method: method.clone(),
            path: path.clone(),
            query: query.clone(),
        });
        let delay = s.delay;
        (
            respond(&mut s, &method, &path, &query, auth.as_deref()),
            delay,
        )
    };
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
    response
}

fn reply(status: u16, body: &Value) -> Response {
    http::Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap_or_default()
}

fn refuse(status: u16, code: &str, message: &str) -> Response {
    reply(
        status,
        &json!({"error": {"code": code, "message": message}}),
    )
}

fn respond(
    s: &mut State_,
    method: &str,
    path: &str,
    query: &[(String, String)],
    auth: Option<&str>,
) -> Response {
    if let Some((n, retry_after)) = s.rate_limit
        && n > 0
    {
        s.rate_limit = Some((n - 1, retry_after));
        let mut r = refuse(429, "rate_limited", "slow down");
        if let Some(secs) = retry_after {
            r.headers_mut()
                .insert(http::header::RETRY_AFTER, http::HeaderValue::from(secs));
        }
        return r;
    }
    if let Some((n, status)) = s.fail
        && n > 0
    {
        s.fail = Some((n - 1, status));
        return refuse(status, "scenario", "a scripted failure");
    }
    let expected = format!("Bearer {}", s.key);
    if s.revoked || auth != Some(expected.as_str()) {
        return refuse(401, "unauthorized", "invalid or revoked API key");
    }
    if method != "GET" {
        return refuse(405, "method_not_allowed", "read-only API");
    }
    let q = |name: &str| {
        query
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    match segments.as_slice() {
        ["v1", "notes"] => list_notes(s, &q),
        ["v1", "notes", id] => get_note(s, id, q("include") == Some("transcript")),
        ["v1", "notes", id, "transcript"] => get_transcript(s, id, &q),
        ["v1", "folders"] => list_folders(s, &q),
        _ => refuse(404, "not_found", "no such endpoint"),
    }
}

/// `page_size` within `1..=max`, `default` when absent; `Err` is the 400.
fn page_size<'a>(
    q: &impl Fn(&str) -> Option<&'a str>,
    default: usize,
    max: usize,
) -> Result<usize, Response> {
    match q("page_size") {
        None => Ok(default),
        Some(v) => v
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(|| {
                refuse(
                    400,
                    "invalid_page_size",
                    &format!("page_size must be 1 to {max}"),
                )
            }),
    }
}

fn parse_when(v: &str) -> Option<Timestamp> {
    v.parse().ok().or_else(|| {
        (v.len() == 10)
            .then(|| format!("{v}T00:00:00Z").parse().ok())
            .flatten()
    })
}

fn time_of(note: &Value, field: &str) -> Option<Timestamp> {
    note[field].as_str().and_then(|s| s.parse().ok())
}

fn encode_cursor(raw: &str) -> String {
    URL_SAFE_NO_PAD.encode(raw)
}

fn decode_cursor(c: &str) -> Option<String> {
    String::from_utf8(URL_SAFE_NO_PAD.decode(c).ok()?).ok()
}

fn bad_cursor() -> Response {
    refuse(400, "invalid_cursor", "unknown cursor")
}

fn visible(s: &State_, note: &Value) -> bool {
    let shared = note["id"]
        .as_str()
        .and_then(|id| s.late.get(id))
        .is_none_or(|at| s.now >= *at);
    shared && Fixtures::is_summarised(note)
}

fn summary_of(note: &Value) -> Value {
    json!({
        "id": note["id"], "object": "note", "title": note["title"], "owner": note["owner"],
        "created_at": note["created_at"], "updated_at": note["updated_at"],
        "deleted_at": note["deleted_at"],
    })
}

fn list_notes<'a>(s: &State_, q: &impl Fn(&str) -> Option<&'a str>) -> Response {
    let size = match page_size(q, 10, 30) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let mut when = BTreeMap::new();
    for name in ["created_before", "created_after", "updated_after"] {
        if let Some(v) = q(name) {
            match parse_when(v) {
                Some(t) => {
                    when.insert(name, t);
                }
                None => return refuse(400, "invalid_date", &format!("{name} is not a date")),
            }
        }
    }
    let after = match q("cursor") {
        None => None,
        Some(c) => {
            let parsed = decode_cursor(c).and_then(|raw| {
                let rest = raw.strip_prefix("n|")?;
                let (micros, id) = rest.split_once('|')?;
                Some((micros.parse::<i64>().ok()?, id.to_owned()))
            });
            match parsed {
                Some(p) => Some(p),
                None => return bad_cursor(),
            }
        }
    };
    let mut hits: Vec<(i64, &str, &Value)> =
        s.fx.notes
            .iter()
            .filter(|n| visible(s, n))
            .filter(|n| {
                let created = time_of(n, "created_at");
                let updated = time_of(n, "updated_at");
                when.get("created_before")
                    .is_none_or(|t| created.is_some_and(|c| c < *t))
                    && when
                        .get("created_after")
                        .is_none_or(|t| created.is_some_and(|c| c > *t))
                    && when
                        .get("updated_after")
                        .is_none_or(|t| updated.is_some_and(|u| u > *t))
            })
            .filter(|n| q("folder_id").is_none_or(|f| s.fx.folder_ids_of(n).contains(f)))
            .filter(|n| {
                q("space_id").is_none_or(|sp| {
                    n["space_membership"]
                        .as_array()
                        .is_some_and(|m| m.iter().any(|x| x["id"] == sp))
                })
            })
            .filter_map(|n| {
                Some((
                    time_of(n, "created_at")?.as_microsecond(),
                    n["id"].as_str()?,
                    n,
                ))
            })
            .collect();
    hits.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    if let Some((micros, id)) = &after {
        hits.retain(|h| (h.0, h.1) > (*micros, id.as_str()));
    }
    let has_more = hits.len() > size;
    hits.truncate(size);
    let cursor = if has_more {
        hits.last()
            .map(|h| Value::String(encode_cursor(&format!("n|{}|{}", h.0, h.1))))
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    reply(
        200,
        &json!({
            "notes": hits.iter().map(|h| summary_of(h.2)).collect::<Vec<_>>(),
            "hasMore": has_more,
            "cursor": cursor,
        }),
    )
}

fn find_visible<'a>(s: &'a State_, id: &str) -> Option<&'a Value> {
    s.fx.notes
        .iter()
        .find(|n| n["id"] == id)
        .filter(|n| visible(s, n))
}

fn get_note(s: &State_, id: &str, include_transcript: bool) -> Response {
    let Some(note) = find_visible(s, id) else {
        return refuse(404, "not_found", "no such note");
    };
    let mut out = note.clone();
    if include_transcript {
        let lines = note["transcript"].as_array().map_or(0, Vec::len);
        if lines > s.fx.transcript_limit_lines {
            return refuse(413, "TRANSCRIPT_TOO_LARGE", "fetch the transcript in pages");
        }
    } else {
        out["transcript"] = Value::Null;
    }
    reply(200, &out)
}

/// A page of `items` by an offset cursor (`o|<offset>`).
fn offset_page<'a>(
    items: &[Value],
    q: &impl Fn(&str) -> Option<&'a str>,
    key: &str,
    default: usize,
    max: usize,
) -> Response {
    let size = match page_size(q, default, max) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let offset = match q("cursor") {
        None => 0,
        Some(c) => {
            let parsed =
                decode_cursor(c).and_then(|raw| raw.strip_prefix("o|")?.parse::<usize>().ok());
            match parsed {
                Some(o) => o,
                None => return bad_cursor(),
            }
        }
    };
    let end = (offset + size).min(items.len());
    let page = items.get(offset..end).unwrap_or_default();
    let has_more = end < items.len();
    let cursor = if has_more {
        Value::String(encode_cursor(&format!("o|{end}")))
    } else {
        Value::Null
    };
    reply(
        200,
        &json!({ key: page, "hasMore": has_more, "cursor": cursor }),
    )
}

fn get_transcript<'a>(s: &State_, id: &str, q: &impl Fn(&str) -> Option<&'a str>) -> Response {
    let Some(note) = find_visible(s, id) else {
        return refuse(404, "not_found", "no such note");
    };
    let lines = note["transcript"].as_array().cloned().unwrap_or_default();
    offset_page(&lines, q, "transcript", 50, 100)
}

fn list_folders<'a>(s: &State_, q: &impl Fn(&str) -> Option<&'a str>) -> Response {
    offset_page(&s.fx.folders, q, "folders", 10, 30)
}

// ---------------------------------------------------------------------------------------------
// GranolaNotes over the fixtures

/// An in-memory [`GranolaNotes`] over the fixtures, for unit tests of modules that import notes.
///
/// Like the real implementation it is folder-scoped: a note outside the configured folder (its
/// subfolders count) is [`NotFound`](GranolaNoteRead::NotFound), as is an unknown, deleted or
/// unsummarised one. Unlike the real one it does **not** check the caller's `Ctx` (every caller is allowed):
/// the system/service rule belongs to the real implementation and its tests.
#[derive(Debug, Clone)]
pub struct FakeGranolaNotes {
    fixtures: Fixtures,
    folder_id: Option<String>,
}

impl FakeGranolaNotes {
    /// Serves the notes of `folder_id` and its subfolders.
    #[must_use]
    pub fn new(fixtures: Fixtures, folder_id: impl Into<String>) -> Self {
        Self {
            fixtures,
            folder_id: Some(folder_id.into()),
        }
    }

    /// Answers [`NotConfigured`](GranolaNoteRead::NotConfigured) for every note.
    #[must_use]
    pub fn unconfigured() -> Self {
        Self {
            fixtures: Fixtures::load_default(),
            folder_id: None,
        }
    }
}

#[async_trait]
impl GranolaNotes for FakeGranolaNotes {
    async fn note(&self, _cx: &Ctx, note_id: &str) -> Result<GranolaNoteRead, IntegrationsError> {
        let Some(folder) = &self.folder_id else {
            return Ok(GranolaNoteRead::NotConfigured);
        };
        let Some(wire) = self
            .fixtures
            .note(note_id)
            .filter(|n| Fixtures::is_summarised(n))
            .filter(|n| n["deleted_at"].is_null())
            .filter(|n| self.fixtures.folder_ids_of(n).contains(folder))
        else {
            return Ok(GranolaNoteRead::NotFound);
        };
        let note: Note =
            serde_json::from_value(wire.clone()).map_err(|_| IntegrationsError::Internal)?;
        let note = note
            .into_domain()
            .map_err(|_| IntegrationsError::Internal)?;
        Ok(GranolaNoteRead::Found(Box::new(note)))
    }
}
