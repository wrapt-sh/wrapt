//! The polling intervals of the stream (plan D9, ADR-0046): 10 minutes, 2 minutes while an
//! event is within 30 minutes.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

use crate::support;

use std::time::Duration;

use secrecy::SecretString;
use serde_json::{Value, json};
use support::ts;
use wrapt_integrations_google::{GoogleConnector, GoogleSettings};

const STREAM: &str = "google_calendar_event";
const NOW: &str = "2026-11-02T09:00:00Z";
const TWO: Duration = Duration::from_secs(120);
const TEN: Duration = Duration::from_secs(600);

fn connector() -> std::sync::Arc<GoogleConnector> {
    GoogleConnector::new(GoogleSettings::new("c.example", SecretString::from("s"))).unwrap()
}

fn every(cursor: Option<Value>, stream: &str) -> Option<Duration> {
    let google = connector();
    let dynamic = google.connector();
    dynamic
        .sync()
        .unwrap()
        .poll_every_for(stream, cursor.as_ref(), ts(NOW))
}

fn hot(from: &str, to: &str) -> Value {
    json!({"v": 1, "sync_token": "tok-1", "hot": [{"from": from, "to": to}]})
}

#[test]
fn google_poll_every_is_two_minutes_for_the_stream_only() {
    let google = connector();
    let dynamic = google.connector();
    let source = dynamic.sync().unwrap();
    assert_eq!(source.poll_every(STREAM), Some(TWO));
    assert_eq!(source.poll_every("other"), None);
}

#[test]
fn google_poll_interval_is_ten_minutes_cold_and_two_minutes_hot() {
    // no resting cursor, a null one, one that does not parse: two minutes
    assert_eq!(every(None, STREAM), Some(TWO));
    assert_eq!(every(Some(Value::Null), STREAM), Some(TWO));
    assert_eq!(every(Some(json!("junk")), STREAM), Some(TWO));
    assert_eq!(every(Some(json!({"hot": "x"})), STREAM), Some(TWO));

    // a cursor without a hot window: ten minutes
    assert_eq!(
        every(Some(json!({"v": 1, "sync_token": "t"})), STREAM),
        Some(TEN)
    );
    assert_eq!(
        every(Some(json!({"v": 1, "sync_token": "t", "hot": []})), STREAM),
        Some(TEN)
    );

    // a window that covers now
    let covering = hot("2026-11-02T08:30:00Z", "2026-11-02T09:30:00Z");
    assert_eq!(every(Some(covering), STREAM), Some(TWO));
    // one of several windows
    let several = json!({"v": 1, "sync_token": "t", "hot": [
        {"from": "2026-11-02T07:00:00Z", "to": "2026-11-02T08:00:00Z"},
        {"from": "2026-11-02T08:59:00Z", "to": "2026-11-02T09:01:00Z"},
    ]});
    assert_eq!(every(Some(several), STREAM), Some(TWO));

    // windows in the past or in the future
    let past = hot("2026-11-02T07:00:00Z", "2026-11-02T08:59:59Z");
    assert_eq!(every(Some(past), STREAM), Some(TEN));
    let future = hot("2026-11-02T09:00:01Z", "2026-11-02T10:00:00Z");
    assert_eq!(every(Some(future), STREAM), Some(TEN));

    // the boundaries are inside
    let starts = hot(NOW, "2026-11-02T10:00:00Z");
    assert_eq!(every(Some(starts), STREAM), Some(TWO));
    let ends = hot("2026-11-02T08:00:00Z", NOW);
    assert_eq!(every(Some(ends), STREAM), Some(TWO));

    // any other stream is not polled
    assert_eq!(every(None, "other"), None);
    assert_eq!(every(Some(hot(NOW, NOW)), "other"), None);
}
