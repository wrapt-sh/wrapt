//! `POST /api/v1/rum` (plan D13): validation, `204`, sessions only, and the `tracing` events it
//! records at target `wrapt_shell::rum`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use support::Fx;
use support::http::{Api, Reply};
use tracing::field::{Field, Visit};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::{Context, SubscriberExt};

const RUM: &str = "/api/v1/rum";

/// The fields of one recorded event.
type Event = Vec<(String, String)>;

struct Capture(Arc<Mutex<Vec<Event>>>);

struct Fields(Vec<(String, String)>);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.push((field.name().to_owned(), format!("{value:?}")));
    }
}

impl<S: tracing::Subscriber> Layer<S> for Capture {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        if event.metadata().target() == "wrapt_shell::rum" {
            let mut fields = Fields(Vec::new());
            event.record(&mut fields);
            self.0.lock().unwrap().push(fields.0);
        }
    }
}

async fn send(api: &Api, token: &str, body: Value) -> Reply {
    api.call(token, "POST", RUM, RUM, Some(body)).await
}

fn metric(name: &str, value: f64) -> Value {
    json!({"name": name, "value": value, "rating": "good", "route": "/tasks/{key}"})
}

async fn setup() -> (Fx, Api) {
    let fx = Fx::comments().await;
    let api = Api::new(fx.deps.clone(), fx.clock.clone());
    (fx, api)
}

#[tokio::test]
async fn valid_metrics_answer_204_and_are_recorded_as_tracing_events() {
    let (_fx, api) = setup().await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(Capture(seen.clone()));
    let _guard = tracing::subscriber::set_default(subscriber);
    let body = json!({"metrics": [
        metric("LCP", 1840.5),
        metric("INP", 120.0),
        metric("CLS", 0.02),
        metric("FCP", 900.0),
        {"name": "TTFB", "value": 80.0, "route": "/"},
    ]});
    let r = send(&api, "u1-session", body).await;
    assert_eq!(r.status, 204, "{:?}", r.body);
    assert_eq!(r.body, Value::Null);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 5);
    let get = |event: &Event, name: &str| {
        event
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.trim_matches('"').to_owned())
    };
    assert_eq!(get(&seen[0], "metric").as_deref(), Some("LCP"));
    assert_eq!(get(&seen[0], "value").as_deref(), Some("1840.5"));
    assert_eq!(get(&seen[0], "rating").as_deref(), Some("good"));
    assert_eq!(get(&seen[0], "route").as_deref(), Some("/tasks/{key}"));
    assert_eq!(get(&seen[4], "metric").as_deref(), Some("TTFB"));
    // no user identity is recorded with a metric
    assert!(
        seen.iter()
            .flatten()
            .all(|(k, _)| k != "user_id" && k != "user")
    );
}

#[tokio::test]
async fn invalid_metrics_are_422() {
    let (_fx, api) = setup().await;
    let many: Vec<Value> = (0..21).map(|_| metric("LCP", 1.0)).collect();
    let bad = [
        json!({"metrics": []}),
        json!({"metrics": many}),
        json!({"metrics": [metric("FID", 1.0)]}),
        json!({"metrics": [metric("lcp", 1.0)]}),
        json!({"metrics": [metric("LCP", -1.0)]}),
        json!({"metrics": [metric("LCP", 1.0e12)]}),
        json!({"metrics": [{"name": "LCP", "value": 1.0, "route": ""}]}),
        json!({"metrics": [{"name": "LCP", "value": 1.0, "route": "x".repeat(201)}]}),
        json!({"metrics": [{"name": "LCP", "value": 1.0, "route": "/a", "rating": "great"}]}),
    ];
    for body in bad {
        let r = send(&api, "u1-session", body.clone()).await;
        assert_eq!(
            (r.status, r.code()),
            (422, "validation_failed"),
            "{body}: {:?}",
            r.body
        );
    }
    // twenty is the limit
    let twenty: Vec<Value> = (0..20).map(|_| metric("LCP", 1.0)).collect();
    assert_eq!(
        send(&api, "u1-session", json!({"metrics": twenty}))
            .await
            .status,
        204
    );
    let missing = send(&api, "u1-session", json!({})).await;
    assert_eq!(missing.status, 400);
}

#[tokio::test]
async fn only_browser_sessions_may_report() {
    let (_fx, api) = setup().await;
    let body = json!({"metrics": [metric("LCP", 1.0)]});
    for token in ["u1", "u1-hw", "agent-v", "agent1"] {
        let r = send(&api, token, body.clone()).await;
        assert_eq!((r.status, r.code()), (403, "forbidden"), "{token}");
    }
    let r = send(&api, "nobody", body).await;
    assert_eq!(r.status, 401);
}
