//! The Meet REST and Drive slice of the fake Google (CC1b D6, D12): conference records,
//! spaces, recordings and Drive files, with media that is generated, never real.
//!
//! Records, recordings and files live in memory. The media endpoint (`alt=media`) writes the
//! body in eight chunks with a short pause between them, so a test can observe that a client
//! streams; it can also break the body half way.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wrapt_core::time::Timestamp;

use super::{FakeGoogle, Fixtures, State_, bearer, google_error, json_response};

/// The body of a media download is written in this many chunks.
const DOWNLOAD_CHUNKS: usize = 8;
/// The pause before each chunk but the first.
const CHUNK_PAUSE: Duration = Duration::from_millis(60);
/// The chunk after which a broken download fails.
const BREAK_AFTER_CHUNKS: usize = 3;
/// A conference record lives this long after it started.
const LIFETIME_DAYS: i64 = 30;

/// The Meet and Drive data and switches of the fake.
#[derive(Default)]
pub(super) struct MeetState {
    records: Vec<Record>,
    recordings: Vec<Rec>,
    files: BTreeMap<String, DriveFile>,
    pub(super) deny_scopes: bool,
    fail_download_mid_stream: bool,
    progress: Arc<Progress>,
}

#[derive(Default)]
struct Progress {
    sent: AtomicUsize,
    total: AtomicUsize,
}

struct Record {
    id: String,
    space: String,
    code: Option<String>,
    start: jiff::Timestamp,
    end: jiff::Timestamp,
}

struct Rec {
    record: String,
    id: String,
    state: String,
    start: jiff::Timestamp,
    end: jiff::Timestamp,
    file: String,
}

struct DriveFile {
    size: usize,
    trashed: bool,
    forbidden: bool,
}

/// A conference with one recording, for [`FakeGoogle::add_meet_recording`]. Adding a second
/// seed with the same `record` adds a second recording to that conference.
#[derive(Debug, Clone)]
pub struct MeetRecordingSeed {
    /// The conference record id (`conferenceRecords/{record}`).
    pub record: String,
    /// The space id (`spaces/{space}`); default `sp-<record>`.
    pub space: String,
    /// The space's meeting code; default `abc-<record>`.
    pub meeting_code: Option<String>,
    /// When the conference started.
    pub conference_start: Timestamp,
    /// When the conference ended.
    pub conference_end: Timestamp,
    /// The recording id.
    pub recording: String,
    /// `STARTED`, `ENDED` or `FILE_GENERATED`.
    pub state: String,
    /// When the recording started; default one minute after the conference.
    pub start: Timestamp,
    /// When the recording ended; default one minute before the conference's end.
    pub end: Timestamp,
    /// The Drive file id; default `file-<recording>`.
    pub file: String,
    /// The file's size in bytes; default 48 KiB.
    pub size: usize,
}

impl MeetRecordingSeed {
    /// A generated recording `recording` of conference `record` between two RFC 3339 times.
    ///
    /// # Panics
    /// When a time does not parse.
    #[must_use]
    #[allow(clippy::expect_used)]
    pub fn new(record: &str, recording: &str, start: &str, end: &str) -> Self {
        let start: jiff::Timestamp = start.parse().expect("an RFC 3339 time");
        let end: jiff::Timestamp = end.parse().expect("an RFC 3339 time");
        let minute = jiff::SignedDuration::from_mins(1);
        Self {
            record: record.to_owned(),
            space: format!("sp-{record}"),
            meeting_code: Some(format!("abc-{record}")),
            conference_start: Timestamp::from_jiff(start),
            conference_end: Timestamp::from_jiff(end),
            recording: recording.to_owned(),
            state: "FILE_GENERATED".to_owned(),
            start: Timestamp::from_jiff(start + minute),
            end: Timestamp::from_jiff(end - minute),
            file: format!("file-{recording}"),
            size: 48 * 1024,
        }
    }
}

/// `size` bytes of fake media: an MP4 `ftyp` box followed by deterministic filler. Never real
/// media.
#[must_use]
pub fn generated_media(size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(&[0, 0, 0, 0x18]);
    out.extend_from_slice(b"ftypisom");
    out.extend_from_slice(&[0, 0, 2, 0]);
    out.extend_from_slice(b"isommp41");
    let mut i = out.len();
    while out.len() < size {
        out.push(u8::try_from((i * 31 + 7) % 251).unwrap_or(0));
        i += 1;
    }
    out.truncate(size);
    out
}

impl Fixtures {
    /// The fixtures of `tests/fixtures/meet.json`: the calendar account with no events and a
    /// few fictional conferences with recordings.
    ///
    /// # Panics
    /// Never: the file is checked by this crate's tests.
    #[must_use]
    #[allow(clippy::expect_used)]
    pub fn meet() -> Self {
        Self::from_json(include_str!("../../tests/fixtures/meet.json"))
            .expect("the bundled Meet fixtures parse")
    }
}

impl FakeGoogle {
    /// Adds a conference (when new) and one recording of it.
    pub fn add_meet_recording(&self, seed: MeetRecordingSeed) {
        self.state().meet.add(seed);
    }

    /// Adds a conference with no recording (the seed's recording members are ignored).
    pub fn add_meet_conference(&self, seed: &MeetRecordingSeed) {
        self.state().meet.add_record(seed);
    }

    /// The names of the recordings the fake holds.
    #[must_use]
    pub fn meet_recordings(&self) -> Vec<String> {
        self.state()
            .meet
            .recordings
            .iter()
            .map(|r| format!("conferenceRecords/{}/recordings/{}", r.record, r.id))
            .collect()
    }

    /// Sets a recording's state (`ENDED`, `FILE_GENERATED`, ...).
    pub fn set_recording_state(&self, recording: &str, state: &str) {
        for r in &mut self.state().meet.recordings {
            if r.id == recording {
                state.clone_into(&mut r.state);
            }
        }
    }

    /// Grants issued from now on lack the Meet and Drive scopes.
    pub fn deny_meet_scopes(&self) {
        self.state().meet.deny_scopes = true;
    }

    /// The next media download breaks after a few chunks.
    pub fn fail_download_mid_stream(&self) {
        self.state().meet.fail_download_mid_stream = true;
    }

    /// Reads of this Drive file answer `403`.
    pub fn set_drive_file_forbidden(&self, file: &str) {
        if let Some(f) = self.state().meet.files.get_mut(file) {
            f.forbidden = true;
        }
    }

    /// This Drive file is in the trash.
    pub fn set_drive_file_trashed(&self, file: &str) {
        if let Some(f) = self.state().meet.files.get_mut(file) {
            f.trashed = true;
        }
    }

    /// Removes a Drive file (reads answer `404`).
    pub fn remove_drive_file(&self, file: &str) {
        self.state().meet.files.remove(file);
    }

    /// How many chunks of the latest media download the fake has produced, and how many it
    /// will produce in all.
    #[must_use]
    pub fn download_progress(&self) -> (usize, usize) {
        let st = self.state();
        (
            st.meet.progress.sent.load(Ordering::SeqCst),
            st.meet.progress.total.load(Ordering::SeqCst),
        )
    }
}

impl MeetState {
    /// Loads the `meet` member of a fixtures document.
    pub(super) fn load(&mut self, meet: &Value) {
        let text = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().to_owned();
        for record in meet.as_array().into_iter().flatten() {
            let (start, end) = (text(record, "start"), text(record, "end"));
            let mut base = MeetRecordingSeed::new(&text(record, "id"), "", &start, &end);
            base.space = text(record, "space");
            base.meeting_code = record["meeting_code"].as_str().map(str::to_owned);
            self.add_record(&base);
            for rec in record["recordings"].as_array().into_iter().flatten() {
                let mut seed = base.clone();
                seed.recording = text(rec, "id");
                seed.state = text(rec, "state");
                seed.start = rec["start"]
                    .as_str()
                    .and_then(|t| t.parse().ok())
                    .unwrap_or(seed.start);
                seed.end = rec["end"]
                    .as_str()
                    .and_then(|t| t.parse().ok())
                    .unwrap_or(seed.end);
                seed.file = text(rec, "file");
                seed.size = usize::try_from(rec["size"].as_u64().unwrap_or(4096)).unwrap_or(4096);
                self.add(seed);
            }
        }
    }

    fn add_record(&mut self, seed: &MeetRecordingSeed) {
        if !self.records.iter().any(|r| r.id == seed.record) {
            self.records.push(Record {
                id: seed.record.clone(),
                space: seed.space.clone(),
                code: seed.meeting_code.clone(),
                start: seed.conference_start.as_jiff(),
                end: seed.conference_end.as_jiff(),
            });
        }
    }

    fn add(&mut self, seed: MeetRecordingSeed) {
        self.add_record(&seed);
        self.files.insert(
            seed.file.clone(),
            DriveFile {
                size: seed.size,
                trashed: false,
                forbidden: false,
            },
        );
        self.recordings.push(Rec {
            record: seed.record,
            id: seed.recording,
            state: seed.state,
            start: seed.start.as_jiff(),
            end: seed.end.as_jiff(),
            file: seed.file,
        });
    }
}

fn guard(st: &mut State_, headers: &HeaderMap) -> Result<(), Box<Response>> {
    let (_, meet) = bearer(st, headers)?;
    if !meet {
        return Err(Box::new(google_error(
            403,
            "insufficientPermissions",
            "Insufficient Permission",
        )));
    }
    if st.rate_limit_left > 0 {
        st.rate_limit_left -= 1;
        return Err(Box::new(google_error(
            403,
            "rateLimitExceeded",
            "Quota exceeded.",
        )));
    }
    Ok(())
}

/// Serves the Meet and Drive paths, or `None` for another path.
pub(super) fn route(
    st: &mut State_,
    method: &str,
    path: &str,
    q: &HashMap<String, String>,
    headers: &HeaderMap,
) -> Option<Response> {
    if method != "GET" {
        return None;
    }
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    let answer = match segments.as_slice() {
        ["v2", "conferenceRecords"] => with_guard(st, headers, |st| list_records(st, q)),
        ["v2", "conferenceRecords", record, "recordings"] => {
            with_guard(st, headers, |st| list_recordings(st, record, q))
        }
        ["v2", "spaces", space] => with_guard(st, headers, |st| get_space(st, space)),
        ["drive", "v3", "files", file] => with_guard(st, headers, |st| get_file(st, file, q)),
        _ => return None,
    };
    Some(answer)
}

fn with_guard(
    st: &mut State_,
    headers: &HeaderMap,
    f: impl FnOnce(&mut State_) -> Response,
) -> Response {
    match guard(st, headers) {
        Ok(()) => f(st),
        Err(response) => *response,
    }
}

fn expired(st: &State_, record: &Record) -> bool {
    record.start + jiff::SignedDuration::from_hours(24 * LIFETIME_DAYS) < st.now
}

fn page<'a, T>(items: &'a [T], q: &HashMap<String, String>) -> (&'a [T], Option<String>) {
    let size = q
        .get("pageSize")
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(100);
    let from = q
        .get("pageToken")
        .and_then(|t| t.strip_prefix("p-"))
        .and_then(|t| t.parse::<usize>().ok())
        .unwrap_or(0)
        .min(items.len());
    let to = (from + size).min(items.len());
    let next = (to < items.len()).then(|| format!("p-{to}"));
    (&items[from..to], next)
}

fn list_records(st: &State_, q: &HashMap<String, String>) -> Response {
    let filter = q.get("filter").map_or("", String::as_str);
    let since: Option<jiff::Timestamp> = filter
        .strip_prefix("end_time")
        .and_then(|rest| rest.trim_start().strip_prefix(">="))
        .map(|rest| rest.trim().trim_matches('"'))
        .and_then(|t| t.parse().ok());
    if !filter.is_empty() && since.is_none() {
        return google_error(400, "badRequest", "Unsupported filter");
    }
    let live: Vec<&Record> = st
        .meet
        .records
        .iter()
        .filter(|r| !expired(st, r))
        .filter(|r| since.is_none_or(|s| r.end >= s))
        .collect();
    let (slice, next) = page(&live, q);
    let records: Vec<Value> = slice
        .iter()
        .map(|r| {
            json!({
                "name": format!("conferenceRecords/{}", r.id),
                "startTime": r.start.to_string(),
                "endTime": r.end.to_string(),
                "expireTime": (r.start + jiff::SignedDuration::from_hours(24 * LIFETIME_DAYS)).to_string(),
                "space": format!("spaces/{}", r.space),
            })
        })
        .collect();
    let mut body = json!({"conferenceRecords": records});
    if let Some(next) = next {
        body["nextPageToken"] = json!(next);
    }
    json_response(200, &body)
}

fn list_recordings(st: &State_, record: &str, q: &HashMap<String, String>) -> Response {
    let Some(rec) = st.meet.records.iter().find(|r| r.id == record) else {
        return google_error(404, "notFound", "Not Found");
    };
    if expired(st, rec) {
        return google_error(404, "notFound", "Not Found");
    }
    let mine: Vec<&Rec> = st
        .meet
        .recordings
        .iter()
        .filter(|r| r.record == record)
        .collect();
    let (slice, next) = page(&mine, q);
    let recordings: Vec<Value> = slice
        .iter()
        .map(|r| {
            let mut v = json!({
                "name": format!("conferenceRecords/{}/recordings/{}", r.record, r.id),
                "state": r.state,
                "startTime": r.start.to_string(),
                "endTime": r.end.to_string(),
            });
            if r.state == "FILE_GENERATED" {
                v["driveDestination"] = json!({
                    "file": format!("files/{}", r.file),
                    "exportUri": format!("https://drive.google.example/file/d/{}/view", r.file),
                });
            }
            v
        })
        .collect();
    let mut body = json!({"recordings": recordings});
    if let Some(next) = next {
        body["nextPageToken"] = json!(next);
    }
    json_response(200, &body)
}

fn get_space(st: &State_, space: &str) -> Response {
    let Some(rec) = st.meet.records.iter().find(|r| r.space == space) else {
        return google_error(404, "notFound", "Not Found");
    };
    let mut body = json!({"name": format!("spaces/{space}")});
    if let Some(code) = &rec.code {
        body["meetingCode"] = json!(code);
        body["meetingUri"] = json!(format!("https://meet.google.example/{code}"));
    }
    json_response(200, &body)
}

fn get_file(st: &mut State_, file: &str, q: &HashMap<String, String>) -> Response {
    let Some(entry) = st.meet.files.get(file) else {
        return google_error(404, "notFound", "File not found");
    };
    if entry.forbidden {
        return google_error(
            403,
            "insufficientFilePermissions",
            "The user does not have sufficient permissions for this file.",
        );
    }
    if q.get("alt").is_some_and(|a| a == "media") {
        let size = entry.size;
        return media(&mut st.meet, size);
    }
    let size = entry.size;
    let trashed = entry.trashed;
    let duration = st
        .meet
        .recordings
        .iter()
        .find(|r| r.file == file)
        .map(|r| r.end.duration_since(r.start).as_millis());
    let media = generated_media(size);
    let md5_like: String = Sha256::digest(&media)
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect();
    let mut body = json!({
        "id": file,
        "mimeType": "video/mp4",
        "size": size.to_string(),
        "md5Checksum": md5_like,
        "trashed": trashed,
    });
    if let Some(ms) = duration {
        body["videoMediaMetadata"] = json!({"durationMillis": ms.to_string()});
    }
    json_response(200, &body)
}

fn media(meet: &mut MeetState, size: usize) -> Response {
    let data = generated_media(size);
    let per = data.len().div_ceil(DOWNLOAD_CHUNKS).max(1);
    let chunks: Vec<Bytes> = data.chunks(per).map(Bytes::copy_from_slice).collect();
    let progress = meet.progress.clone();
    progress.sent.store(0, Ordering::SeqCst);
    progress.total.store(chunks.len(), Ordering::SeqCst);
    let break_at = std::mem::take(&mut meet.fail_download_mid_stream).then_some(BREAK_AFTER_CHUNKS);
    let stream = futures_util::stream::unfold(0_usize, move |i| {
        let progress = progress.clone();
        let chunks = chunks.clone();
        async move {
            if i >= chunks.len() {
                return None;
            }
            if i > 0 {
                tokio::time::sleep(CHUNK_PAUSE).await;
            }
            if break_at == Some(i) {
                return Some((Err(io::Error::other("injected failure")), usize::MAX));
            }
            progress.sent.fetch_add(1, Ordering::SeqCst);
            Some((Ok(chunks[i].clone()), i + 1))
        }
    });
    let mut response = (StatusCode::OK, Body::from_stream(stream)).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp4"));
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    response
}
