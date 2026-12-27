#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::fake_core;
use crate::fixtures;
#[path = "../control/peer.rs"]
mod peer;
use crate::provider;

use axum::http::Method;
use fake_core::{FakeCore, Recorded};
use secrecy::SecretString;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use wrapt_sandbox::control::{
    core_client::CoreClient,
    worker::{Worker, WorkerOptions},
};
use wrapt_threads_api::{SandboxDesiredState, internal::*};

const G: u64 = 7;
const GET: Method = Method::GET;
const POST: Method = Method::POST;
const ARCHIVE_ID: &str = "0190a1b2-0000-7000-8000-000000000001";

async fn pump() {
    for _ in 0..512 {
        tokio::task::yield_now().await;
    }
}
async fn until(mut predicate: impl FnMut() -> bool) {
    for _ in 0..30_000 {
        if predicate() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("scripted relay did not reach expected state");
}
async fn drive<F: std::future::Future>(future: F) -> F::Output {
    tokio::pin!(future);
    for _ in 0..30_000 {
        tokio::select! {biased;result=&mut future=>return result,()=tokio::task::yield_now()=>{}}
    }
    panic!("scripted HTTP operation did not finish");
}
fn count(f: &FakeCore, suffix: &str) -> usize {
    f.data
        .lock()
        .unwrap()
        .requests
        .iter()
        .filter(|r| r.path.ends_with(suffix))
        .count()
}
fn rows(f: &FakeCore, suffix: &str) -> Vec<Recorded> {
    f.records()
        .into_iter()
        .filter(|r| r.path.ends_with(suffix))
        .collect()
}
fn problem(code: &str) -> Value {
    json!({"code":code})
}
fn replay() -> Value {
    json!({"code":"conflict","completed_status":200})
}
fn credentials(token: &str) -> Value {
    json!({"agent":{"grant_id":"fictional-grant","token":token,"expires_at":"2026-10-26T12:30:00Z","refresh_after":"2026-10-26T12:15:00Z"}})
}
fn event(n: u128) -> Value {
    json!({"event_id":uuid::Uuid::from_u128(n).to_string(),"at":"2026-10-26T09:00:00Z","origin":"chat","kind":if n.is_multiple_of(2) {"message.agent.delta"} else {"message.agent"},"data":{"text":"fictional-event-content"}})
}
fn archive(part: u32, parts: u32) -> Value {
    json!({"t":"archive","id":ARCHIVE_ID,"agent":"claude","session_id":"fictional-session","path":"projects/example/fictional-session.jsonl","sha256":"a".repeat(64),"part":part,"parts":parts,"content_b64":"ZmFrZQ=="})
}
fn archive_ack(complete: bool) -> Value {
    json!({"complete":complete,"stored":false,"sha256":"a".repeat(64)})
}

struct Relay {
    f: FakeCore,
    p: Arc<peer::Peer>,
    provider: Arc<provider::Provider>,
    w: Worker,
}
impl Relay {
    async fn start(configure: impl FnOnce(&FakeCore)) -> Self {
        Self::start_with(&[], configure).await
    }
    async fn start_with(capabilities: &[&str], configure: impl FnOnce(&FakeCore)) -> Self {
        Self::start_fenced(None, capabilities, configure).await
    }
    /// A worker whose profile holds the lease epoch `epoch` (OS4b).
    async fn start_fenced(
        epoch: Option<u64>,
        capabilities: &[&str],
        configure: impl FnOnce(&FakeCore),
    ) -> Self {
        let mut command = fixtures::command();
        command.generation = G;
        command.binding.as_mut().unwrap().generation = G;
        let f = FakeCore::start(command).await;
        configure(&f);
        let p = Arc::new(peer::Peer::default());
        *p.capabilities.lock().unwrap() = capabilities.iter().map(|c| (*c).to_owned()).collect();
        let provider = Arc::new(provider::Provider::scripted());
        let mut core =
            CoreClient::new(&f.url, SecretString::from("fictional-service-token")).unwrap();
        if let Some(epoch) = epoch {
            core = core.with_epoch(wrapt_sandbox::fence::EpochCell::with(epoch));
        }
        let mut w = Worker::new(
            provider.clone(),
            p.clone(),
            core,
            WorkerOptions {
                repo_url_template: "https://git.example/{repo}.git".into(),
                ..WorkerOptions::default()
            },
        );
        w.converge(f.command()).await.unwrap();
        until(|| p.received("binding").len() == 1).await;
        tokio::time::pause();
        Self { f, p, provider, w }
    }
    async fn wait(&self, kind: &str, n: usize) {
        until(|| {
            self.p
                .messages
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, m)| m["t"] == kind)
                .count()
                >= n
        })
        .await;
    }
    async fn request(&self, suffix: &str, n: usize) {
        until(|| count(&self.f, suffix) >= n).await;
    }
    async fn advance(&self, duration: Duration) {
        pump().await;
        tokio::time::advance(duration).await;
        pump().await;
    }
    async fn past(&self, duration: Duration) {
        // Tokio rounds timer deadlines to milliseconds. Cross that clock tick;
        // assertions before the deadline still use the exact advance above.
        self.advance(duration + Duration::from_millis(1)).await;
    }
    async fn move_generation(&mut self) {
        let c = self.f.desired(SandboxDesiredState::Running);
        drive(self.w.converge(c)).await.unwrap();
        self.wait("binding", 2).await;
    }
    async fn reconnect(&mut self) {
        let maintain = self.w.maintain_relay();
        tokio::pin!(maintain);
        for _ in 0..100 {
            for _ in 0..256 {
                tokio::select! {biased;result=&mut maintain=>{result.unwrap();return;},()=tokio::task::yield_now()=>{}}
            }
            tokio::time::advance(Duration::from_millis(100)).await;
        }
        panic!("relay maintenance did not finish");
    }
}

#[tokio::test]
async fn hello_unknown_pong_and_stopped_use_the_existing_lifecycle() {
    let mut r = Relay::start(|_| {}).await;
    r.p.send(json!({"t":"hello","boot_id":"fictional-boot","version":"1","driver":"chat","generation":1})).await;
    r.p.send(json!({"t":"pong"})).await;
    r.p.send(json!({"t":"future_message","secret":"fictional-unknown-secret"}))
        .await;
    r.wait("hello_ack", 2).await;
    assert_eq!(r.p.received("hello_ack")[1]["generation"], G);
    let command = r.f.desired(SandboxDesiredState::Suspended);
    let suspend = r.w.converge(command);
    let peer = async {
        until(|| !r.p.received("shutdown").is_empty()).await;
        r.p.send(json!({"t":"stopped","dirty":true,"write_back_confirmed":true}))
            .await;
    };
    let (result, ()) = tokio::join!(suspend, peer);
    result.unwrap();
    assert_eq!(r.f.states().last().unwrap().dirty, Some(true));
}

#[tokio::test]
async fn events_batch_for_fifty_ms_and_deliver_every_id_including_deltas() {
    let r = Relay::start(|_| {}).await;
    r.p.send(json!({"t":"events","events":[event(1)]})).await;
    pump().await;
    r.advance(Duration::from_millis(20)).await;
    r.p.send(json!({"t":"events","events":[event(2)]})).await;
    r.advance(Duration::from_millis(29)).await;
    assert_eq!(count(&r.f, "/events"), 0);
    r.past(Duration::from_millis(1)).await;
    r.wait("delivered", 1).await;
    let posts = rows(&r.f, "/events");
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].body["events"], json!([event(1), event(2)]));
    let batch: EventBatch = serde_json::from_value(posts[0].body.clone()).unwrap();
    assert_eq!(
        posts[0].key,
        Some(
            wrapt_sandbox::control::core_client::body_key(
                "ev",
                &wrapt_threads_api::internal::paths::events("th-12"),
                &batch
            )
            .unwrap()
        )
    );
    assert_eq!(
        r.p.received("delivered")[0]["event_ids"],
        json!([event(1)["event_id"], event(2)["event_id"]])
    );
}

#[tokio::test]
async fn one_hundred_fifty_events_split_at_one_hundred() {
    let r = Relay::start(|_| {}).await;
    r.p.send(json!({"t":"events","events":(1..=150).map(event).collect::<Vec<_>>()}))
        .await;
    r.wait("delivered", 1).await;
    r.past(Duration::from_millis(50)).await;
    r.wait("delivered", 2).await;
    assert_eq!(
        rows(&r.f, "/events")
            .iter()
            .map(|r| r.body["events"].as_array().unwrap().len())
            .collect::<Vec<_>>(),
        vec![100, 50]
    );
}

#[tokio::test]
async fn events_retry_with_the_same_key_and_replayed_completion_is_delivered() {
    let r = Relay::start(|f| {
        f.respond(POST, "/events", 503, problem("service_unavailable"));
        f.respond(POST, "/events", 409, replay());
    })
    .await;
    r.p.send(json!({"t":"events","events":[event(3)]})).await;
    r.past(Duration::from_millis(50)).await;
    r.request("/events", 1).await;
    r.past(Duration::from_secs(2)).await;
    r.wait("delivered", 1).await;
    let posts = rows(&r.f, "/events");
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0].key, posts[1].key);
    assert_eq!(posts[0].body, posts[1].body);
}

#[tokio::test]
async fn command_poll_tracks_highest_seq_and_restarts_at_zero_on_reopen() {
    let mut r = Relay::start(|f| f.respond(GET,"/driver-commands",200,json!({"commands":[{"seq":9,"generation":G,"kind":"interrupt"},{"seq":4,"generation":G,"kind":"stop"}]}))).await;
    r.wait("commands", 1).await;
    r.p.send(json!({"t":"ack","seq":9,"outcome":"ok","detail":"fictional outcome"}))
        .await;
    r.request("/9:ack", 1).await;
    assert_eq!(
        rows(&r.f, "/9:ack")[0].body,
        json!({"generation":G,"outcome":"ok","detail":"fictional outcome"})
    );
    r.advance(Duration::from_secs(1)).await;
    r.request("/driver-commands", 2).await;
    let polls = rows(&r.f, "/driver-commands");
    assert!(polls[0].query.contains("after=0"));
    assert!(polls[0].query.contains("wait=20s"));
    assert!(polls[1].query.contains("after=9"));
    r.p.close();
    pump().await;
    let before = count(&r.f, "/driver-commands");
    r.reconnect().await;
    r.request("/driver-commands", before + 1).await;
    assert_eq!(
        rows(&r.f, "/driver-commands")[before]
            .query
            .split('&')
            .find(|s| s.starts_with("after=")),
        Some("after=0")
    );
}

#[tokio::test]
async fn a_refresh_credentials_command_reaches_the_guest_unchanged() {
    let r = Relay::start(|f| {
        f.respond(
            GET,
            "/driver-commands",
            200,
            json!({"commands":[{"seq":5,"generation":G,"kind":"refresh_credentials"}]}),
        );
    })
    .await;
    r.wait("commands", 1).await;
    assert_eq!(
        r.p.received("commands")[0]["commands"],
        json!([{"seq":5,"generation":G,"kind":"refresh_credentials"}])
    );
}

#[tokio::test]
async fn driver_rotation_commands_refetch_binding_verbatim() {
    let r = Relay::start(|f| f.respond(GET,"/driver-commands",200,json!({"commands":[{"seq":1,"generation":G,"kind":"restart_driver","reason":"seat_rotated"}]}))).await;
    r.wait("commands", 1).await;
    r.wait("binding", 2).await;
    assert!(count(&r.f, "/binding") >= 2);
}

/// A command that changes what the binding says reaches the guest unchanged, and the relay
/// fetches the binding again.
async fn relays_verbatim_and_refetches_binding(body: Value) {
    let mut command = json!({"seq":1,"generation":G});
    for (k, v) in body.as_object().unwrap() {
        command[k] = v.clone();
    }
    let r = Relay::start(|f| {
        f.respond(
            GET,
            "/driver-commands",
            200,
            json!({"commands":[command.clone()]}),
        );
    })
    .await;
    r.wait("commands", 1).await;
    assert_eq!(r.p.received("commands")[0]["commands"], json!([command]));
    r.wait("binding", 2).await;
    assert!(count(&r.f, "/binding") >= 2);
}

#[tokio::test]
async fn set_model_reaches_the_guest_unchanged_and_refetches_binding() {
    relays_verbatim_and_refetches_binding(
        json!({"kind":"set_model","model":"example-model","effort":"high","fast":false}),
    )
    .await;
}

#[tokio::test]
async fn a_plan_send_reaches_the_guest_with_the_flag_intact() {
    let command = json!({"seq":1,"generation":G,"kind":"send","text":"fictional plan","refs":[],"interrupt":false,"plan":true});
    let r = Relay::start(|f| {
        f.respond(
            GET,
            "/driver-commands",
            200,
            json!({"commands":[command.clone()]}),
        );
    })
    .await;
    r.wait("commands", 1).await;
    assert_eq!(r.p.received("commands")[0]["commands"], json!([command]));
}

#[tokio::test]
async fn set_permission_mode_auto_reaches_the_guest_unchanged_and_refetches_binding() {
    relays_verbatim_and_refetches_binding(json!({"kind":"set_permission_mode","mode":"auto"}))
        .await;
}

#[tokio::test]
async fn binding_preserves_unknown_fields_and_uses_the_repo_url_template() {
    let mut expected = serde_json::to_value(fixtures::binding()).unwrap();
    expected["generation"] = G.into();
    expected["kind"] = "loop_run".into();
    expected["skills"] = json!([{"name":"example","future":{"enabled":true}}]);
    expected["owner"]["future"] = json!([1, 2, 3]);
    let r = Relay::start(|f| f.respond(GET, "/binding", 200, expected.clone())).await;
    let message = &r.p.received("binding")[0];
    assert_eq!(message["binding"], expected);
    assert_eq!(
        message["repo_urls"],
        json!({"example/project":"https://git.example/example/project.git"})
    );
}

#[tokio::test]
async fn binding_refreshes_every_thirty_seconds_only_when_changed() {
    let r = Relay::start(|_| {}).await;
    r.past(Duration::from_secs(30)).await;
    r.request("/binding", 2).await;
    pump().await;
    assert_eq!(r.p.received("binding").len(), 1);
    let mut changed = serde_json::to_value(fixtures::binding()).unwrap();
    changed["generation"] = G.into();
    changed["future"] = true.into();
    r.f.respond(GET, "/binding", 200, changed.clone());
    r.past(Duration::from_secs(30)).await;
    r.wait("binding", 2).await;
    assert_eq!(r.p.received("binding")[1]["binding"], changed);
}

#[tokio::test]
async fn seat_delivery_and_not_found_are_typed() {
    let r = Relay::start(|_| {}).await;
    r.p.send(json!({"t":"need_seat","fence":0})).await;
    r.wait("seat", 1).await;
    assert_eq!(
        r.p.received("seat")[0]["delivery"]["secret"],
        "fictional-seat"
    );
    assert!(rows(&r.f, "/seat")[0].query.contains("generation=7"));
    r.f.respond(GET, "/seat", 404, problem("not_found"));
    r.p.send(json!({"t":"need_seat","fence":0})).await;
    r.wait("seat_unavailable", 1).await;
    assert_eq!(r.p.received("seat_unavailable")[0]["reason"], "none");
}

#[tokio::test]
async fn scrub_pending_retries_every_five_seconds_without_blocking_events() {
    let r = Relay::start(|f| f.respond(GET, "/seat", 409, problem("scrub_pending"))).await;
    r.p.send(json!({"t":"need_seat","fence":0})).await;
    r.request("/seat", 1).await;
    r.p.send(json!({"t":"events","events":[event(1)]})).await;
    r.past(Duration::from_millis(50)).await;
    r.wait("delivered", 1).await;
    r.advance(Duration::from_millis(4948)).await;
    assert_eq!(count(&r.f, "/seat"), 1);
    r.past(Duration::from_millis(1)).await;
    r.wait("seat", 1).await;
    assert_eq!(count(&r.f, "/seat"), 2);
}

#[tokio::test]
async fn scrub_pending_stops_after_two_minutes() {
    let r = Relay::start(|f| {
        for _ in 0..25 {
            f.respond(GET, "/seat", 409, problem("scrub_pending"));
        }
    })
    .await;
    r.p.send(json!({"t":"need_seat","fence":0})).await;
    for n in 1..=24 {
        r.request("/seat", n).await;
        r.past(Duration::from_secs(5)).await;
    }
    r.wait("seat_unavailable", 1).await;
    assert_eq!(
        r.p.received("seat_unavailable")[0]["reason"],
        "scrub_pending"
    );
    assert_eq!(count(&r.f, "/seat"), 24);
}

#[tokio::test]
async fn lease_moved_answers_and_refetches_binding() {
    let r = Relay::start(|_| {}).await;
    r.p.send(json!({"t":"need_seat","fence":99})).await;
    r.wait("seat_unavailable", 1).await;
    r.wait("binding", 2).await;
    assert_eq!(r.p.received("seat_unavailable")[0]["reason"], "lease_moved");
    assert_eq!(count(&r.f, "/seat"), 1);
}

#[tokio::test]
async fn credentials_are_flattened_and_carry_the_harness_credentials_when_there_are_any() {
    let r = Relay::start(|_| {}).await;
    r.p.send(json!({"t":"need_credentials","generation":G}))
        .await;
    r.wait("credentials", 1).await;
    let message = r.p.received("credentials").remove(0);
    assert_eq!(message["agent"]["token"], "fictional-agent-token");
    assert!(message.get("credentials").is_none(), "omitted when empty");
    let mut with_acme = credentials("fictional-other-agent-token");
    let acme = json!({"acme-harness.acme":{"provider":"acme","token":"fictional-acme-token",
        "base_url":"https://acme.example","env":{"ACME_API_TOKEN":"token"}}});
    with_acme["credentials"] = acme.clone();
    r.f.respond(GET, "/credentials", 200, with_acme);
    r.p.send(json!({"t":"need_credentials","generation":G}))
        .await;
    r.wait("credentials", 2).await;
    // Whole, as the guest needs it: the token and the variables to fill.
    assert_eq!(r.p.received("credentials")[1]["credentials"], acme);
}

#[tokio::test]
async fn credentials_relay_passes_github_through() {
    let r = Relay::start(|_| {}).await;
    // Without a GitHub credential the field is an explicit null and the denied list is empty.
    r.p.send(json!({"t":"need_credentials","generation":G}))
        .await;
    r.wait("credentials", 1).await;
    let message = r.p.received("credentials").remove(0);
    assert!(message.as_object().unwrap().contains_key("github"));
    assert!(message["github"].is_null());
    assert_eq!(message["github_denied"], json!([]));
    // D3: an empty read-only list is not forwarded at all, so the message is unchanged.
    assert!(
        !message
            .as_object()
            .unwrap()
            .contains_key("github_public_read_only")
    );
    // With one, the whole credential and the denied list reach the guest.
    let mut with_github = credentials("fictional-other-agent-token");
    with_github["github"] = json!({"token":"ghs_fictional-installation-token","expires_at":"2026-10-26T13:00:00Z","refresh_after":"2026-10-26T12:30:00Z","repositories":["acme/app"]});
    with_github["github_denied"] = json!(["acme/infra"]);
    r.f.respond(GET, "/credentials", 200, with_github);
    r.p.send(json!({"t":"need_credentials","generation":G}))
        .await;
    r.wait("credentials", 2).await;
    let message = r.p.received("credentials").remove(1);
    assert_eq!(
        message["github"]["token"],
        "ghs_fictional-installation-token"
    );
    assert_eq!(message["github"]["expires_at"], "2026-10-26T13:00:00Z");
    assert_eq!(message["github"]["refresh_after"], "2026-10-26T12:30:00Z");
    assert_eq!(message["github"]["repositories"], json!(["acme/app"]));
    assert_eq!(message["github_denied"], json!(["acme/infra"]));
    assert!(
        !message
            .as_object()
            .unwrap()
            .contains_key("github_public_read_only")
    );
}

#[tokio::test]
async fn credentials_relay_forwards_public_read_only_when_listed() {
    let r = Relay::start(|_| {}).await;
    let mut restricted = credentials("fictional-other-agent-token");
    restricted["github_public_read_only"] = json!(["acme/docs", "acme/site"]);
    r.f.respond(GET, "/credentials", 200, restricted);
    r.p.send(json!({"t":"need_credentials","generation":G}))
        .await;
    r.wait("credentials", 1).await;
    let message = r.p.received("credentials").remove(0);
    assert_eq!(
        message["github_public_read_only"],
        json!(["acme/docs", "acme/site"])
    );
    assert!(message["github"].is_null());
}

#[tokio::test]
async fn slow_old_credentials_are_dropped_after_new_binding_and_new_request_succeeds() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut r = Relay::start(|f| {
        f.respond_gated(
            GET,
            "/credentials",
            200,
            credentials("fictional-generation-seven"),
            Some(gate.clone()),
        );
    })
    .await;
    r.p.send(json!({"t":"need_credentials","generation":G}))
        .await;
    r.request("/credentials", 1).await;
    r.move_generation().await;
    assert_eq!(
        r.p.opens(),
        1,
        "generation changes must use the existing bridge writer"
    );
    gate.add_permits(1);
    pump().await;
    r.p.send(json!({"t":"need_credentials","generation":G+1}))
        .await;
    r.request("/credentials", 2).await;
    r.wait("credentials", 1).await;
    pump().await;
    let replies = r.p.received("credentials");
    assert_eq!(replies.len(), 1);
    assert_ne!(replies[0]["agent"]["token"], "fictional-generation-seven");
    assert!(rows(&r.f, "/credentials")[1].query.contains("generation=8"));
}

#[tokio::test]
async fn credentials_failures_map_to_wire_reasons() {
    let r = Relay::start(|_| {}).await;
    for (n, status, code, reason) in [
        (1, 409, "stale_generation", "stale_generation"),
        (2, 410, "grant_revoked", "grant_revoked"),
        (3, 404, "not_found", "unknown"),
        (4, 403, "forbidden", "unavailable"),
        // An owner change mid-call: retryable, so the guest keeps its credentials and asks again.
        (5, 409, "scrub_pending", "unavailable"),
    ] {
        r.f.respond(GET, "/credentials", status, problem(code));
        r.p.send(json!({"t":"need_credentials","generation":G}))
            .await;
        r.wait("credentials_unavailable", n).await;
        assert_eq!(
            r.p.received("credentials_unavailable")[n - 1]["reason"],
            reason
        );
    }
}

fn skill_body() -> Value {
    json!({"name":"release-notes","version":3,"digest":"d".repeat(64),
        "files":[{"path":"SKILL.md","executable":false,"content_b64":"ZmFrZQ=="},
                 {"path":"scripts/run.sh","executable":true,"content_b64":"ZWNobw=="}]})
}

#[tokio::test]
async fn need_skill_round_trip_relays_the_core_files_with_the_pinned_version() {
    let r = Relay::start(|f| f.respond(GET, "/skills/release-notes/3", 200, skill_body())).await;
    r.p.send(json!({"t":"need_skill","generation":G,"name":"release-notes","version":3}))
        .await;
    r.wait("skill", 1).await;
    let message = r.p.received("skill").remove(0);
    assert_eq!(message["name"], "release-notes");
    assert_eq!(message["version"], 3);
    assert_eq!(message["digest"], "d".repeat(64));
    assert_eq!(message["files"][1]["path"], "scripts/run.sh");
    assert_eq!(message["files"][1]["executable"], true);
    assert_eq!(message["files"][0]["content_b64"], "ZmFrZQ==");
    let rows = rows(&r.f, "/skills/release-notes/3");
    assert_eq!(rows.len(), 1);
    assert!(rows[0].query.contains("generation=7"));
}

#[tokio::test]
async fn skill_failures_map_to_wire_reasons() {
    let r = Relay::start(|_| {}).await;
    for (n, status, code, reason) in [
        (1, 409, "stale_generation", "stale_generation"),
        (2, 404, "not_found", "unknown"),
        (3, 403, "forbidden", "unavailable"),
    ] {
        r.f.respond(GET, "/skills/release-notes/3", status, problem(code));
        r.p.send(json!({"t":"need_skill","generation":G,"name":"release-notes","version":3}))
            .await;
        r.wait("skill_unavailable", n).await;
        let message = &r.p.received("skill_unavailable")[n - 1];
        assert_eq!(message["reason"], reason);
        assert_eq!(message["name"], "release-notes");
    }
}

#[tokio::test]
async fn need_skill_with_a_traversal_name_is_refused_without_a_core_request() {
    let r = Relay::start(|_| {}).await;
    let bad = [
        "../../th-2/skills/private-runbook",
        "a/b",
        "Upper",
        "-lead",
        "trail-",
        "dou--ble",
        "",
        &"a".repeat(65),
    ];
    for (i, name) in bad.iter().enumerate() {
        r.p.send(json!({"t":"need_skill","generation":G,"name":name,"version":1}))
            .await;
        r.wait("skill_unavailable", i + 1).await;
        let message = &r.p.received("skill_unavailable")[i];
        assert_eq!(message["reason"], "unknown", "{name}");
    }
    assert!(
        r.f.records().iter().all(|x| !x.path.contains("/skills")),
        "no skill request may reach the core"
    );
}

#[tokio::test]
async fn a_skill_answer_for_an_old_generation_is_dropped_after_a_new_binding() {
    let mut r = Relay::start(|f| {
        f.respond_gated(
            GET,
            "/skills/release-notes/3",
            200,
            skill_body(),
            Some(Arc::new(tokio::sync::Semaphore::new(0))),
        );
    })
    .await;
    r.p.send(json!({"t":"need_skill","generation":G,"name":"release-notes","version":3}))
        .await;
    r.request("/skills/release-notes/3", 1).await;
    r.move_generation().await;
    pump().await;
    assert!(r.p.received("skill").is_empty());
}

#[tokio::test]
async fn the_ready_report_carries_the_capabilities_the_guest_announced() {
    let r = Relay::start_with(&["skills_v1"], |_| {}).await;
    let ready =
        r.f.states()
            .into_iter()
            .find(|s| s.state == wrapt_threads_api::SandboxState::Ready);
    assert_eq!(
        ready.unwrap().machine.unwrap().capabilities,
        vec![
            "skills_v1".to_owned(),
            "relay_refresh_credentials_v1".to_owned(),
            "relay_model_controls_v1".to_owned(),
            "relay_plan_mode_v1".to_owned(),
            "relay_opencode_v1".to_owned()
        ]
    );
}

#[tokio::test]
async fn an_old_guest_without_capabilities_reports_only_the_relay_marker() {
    let r = Relay::start(|_| {}).await;
    let ready =
        r.f.states()
            .into_iter()
            .find(|s| s.state == wrapt_threads_api::SandboxState::Ready);
    assert_eq!(
        ready.unwrap().machine.unwrap().capabilities,
        vec![
            "relay_refresh_credentials_v1".to_owned(),
            "relay_model_controls_v1".to_owned(),
            "relay_plan_mode_v1".to_owned(),
            "relay_opencode_v1".to_owned()
        ]
    );
}

#[tokio::test]
async fn the_relay_marker_is_reported_once_even_if_the_guest_announces_it() {
    let r = Relay::start_with(&["relay_refresh_credentials_v1", "skills_v1"], |_| {}).await;
    let ready =
        r.f.states()
            .into_iter()
            .find(|s| s.state == wrapt_threads_api::SandboxState::Ready);
    assert_eq!(
        ready.unwrap().machine.unwrap().capabilities,
        vec![
            "relay_refresh_credentials_v1".to_owned(),
            "skills_v1".to_owned(),
            "relay_model_controls_v1".to_owned(),
            "relay_plan_mode_v1".to_owned(),
            "relay_opencode_v1".to_owned()
        ]
    );
}

#[tokio::test]
async fn write_back_uses_bridge_generation_and_limit_preserves_origin_generation_and_fence() {
    let r = Relay::start(|f| {
        f.respond(POST, ":writeBack", 410, problem("lease_moved"));
        f.respond(POST, "/limits", 410, problem("lease_moved"));
    })
    .await;
    r.p.send(json!({"t":"write_back","id":ARCHIVE_ID,"credential_id":uuid::Uuid::nil(),"generation":3,"fence":11,"content":"fictional-refreshed-secret"})).await;
    r.p.send(json!({"t":"limit","generation":3,"lease_fence":11,"signal":"limit_hit","five_hour_pct":99.0})).await;
    r.wait("write_back_ack", 1).await;
    r.request("/limits", 1).await;
    assert_eq!(r.p.received("write_back_ack")[0]["result"], "lease_moved");
    let wb = &rows(&r.f, ":writeBack")[0].body;
    assert_eq!(wb["generation"], G);
    assert_eq!(wb["fence"], 11);
    assert_eq!(wb["sandbox"], "th-12");
    let limit = &rows(&r.f, "/limits")[0].body;
    assert_eq!(limit["generation"], 3);
    assert_eq!(limit["lease_fence"], 11);
    r.advance(Duration::from_secs(60)).await;
    assert_eq!(count(&r.f, "/limits"), 1);
    assert_eq!(count(&r.f, ":writeBack"), 1);
}

/// ADR-0054 (2026-12-09): the login revision of a write-back reaches the core; an older threadd
/// sends none and none is sent on.
#[tokio::test]
async fn write_back_passes_the_login_revision_through_and_omits_an_absent_one() {
    let r = Relay::start(|f| {
        f.respond(POST, ":writeBack", 410, problem("lease_moved"));
    })
    .await;
    r.p.send(json!({"t":"write_back","id":ARCHIVE_ID,"credential_id":uuid::Uuid::nil(),"generation":G,"fence":0,"content":"fictional-refreshed-secret","login_revision":3})).await;
    r.wait("write_back_ack", 1).await;
    r.p.send(json!({"t":"write_back","id":uuid::Uuid::from_u128(7),"credential_id":uuid::Uuid::nil(),"generation":G,"fence":0,"content":"fictional-refreshed-secret"})).await;
    r.wait("write_back_ack", 2).await;
    let bodies = rows(&r.f, ":writeBack");
    assert_eq!(bodies[0].body["login_revision"], 3);
    assert!(
        bodies[1].body.get("login_revision").is_none(),
        "{}",
        bodies[1].body
    );
}

#[tokio::test]
async fn write_back_results_include_unchanged_failed_and_replayed_stored() {
    let r = Relay::start(|_| {}).await;
    for (n, status, body, expected) in [
        (
            1,
            200,
            json!({"credential_id":uuid::Uuid::nil(),"stored":false}),
            "unchanged",
        ),
        (2, 422, problem("validation_failed"), "failed"),
        (3, 409, replay(), "stored"),
    ] {
        r.f.respond(POST, ":writeBack", status, body);
        r.p.send(json!({"t":"write_back","id":uuid::Uuid::from_u128(n as u128),"credential_id":uuid::Uuid::nil(),"generation":G,"fence":0,"content":"fictional-secret"})).await;
        r.wait("write_back_ack", n).await;
        assert_eq!(r.p.received("write_back_ack")[n - 1]["result"], expected);
    }
}

#[tokio::test]
async fn steps_and_repo_config_preserve_late_generation_and_body_hash_keys() {
    let r = Relay::start(|f| {
        f.respond(POST, "/steps", 409, replay());
    })
    .await;
    // The configured replay also verifies G8a's bring-up steps path.
    r.p.send(json!({"t":"steps","generation":3,"steps":[{"key":"run_repo_setup","state":"done"}]}))
        .await;
    r.p.send(json!({"t":"repo_config","generation":3,"repos":[{"repo":"example/project","egress":["api.example"],"harness_opt_in":{"acme-harness":true}}]})).await;
    r.request("/steps", 2).await;
    r.request("/repo-config", 1).await;
    let steps = rows(&r.f, "/steps").pop().unwrap();
    assert_eq!(steps.body["generation"], 3);
    assert_eq!(
        steps.key,
        Some(
            wrapt_sandbox::control::core_client::body_key(
                "steps",
                &wrapt_threads_api::internal::paths::steps("th-12"),
                &steps.body
            )
            .unwrap()
        )
    );
    assert_eq!(rows(&r.f, "/repo-config")[0].body["generation"], 3);
}

/// OS4b PR review M3: the guest knows nothing of leases; the controller stamps its epoch on the
/// guest's step reports, or the core rejects every one of them as `stale_epoch`.
#[tokio::test]
async fn guest_step_reports_carry_the_controllers_epoch() {
    let r = Relay::start_fenced(Some(5), &[], |_| {}).await;
    r.p.send(json!({"t":"steps","generation":G,"steps":[{"key":"start_agent","state":"done"}]}))
        .await;
    until(|| {
        rows(&r.f, "/steps")
            .iter()
            .any(|row| row.body["steps"][0]["key"] == "start_agent")
    })
    .await;
    let guest = rows(&r.f, "/steps")
        .into_iter()
        .find(|row| row.body["steps"][0]["key"] == "start_agent")
        .unwrap();
    assert_eq!(guest.body["epoch"], 5);
}

#[tokio::test]
async fn fetch_repos_failure_reports_fatal_once_for_current_attempt() {
    let mut r = Relay::start(|_| {}).await;
    let envelope = json!({"t":"steps","generation":G,"steps":[{"key":"fetch_repos","state":"failed","detail":"fictional checkout failed"}]});
    r.p.send(envelope.clone()).await;
    r.p.send(envelope).await;
    r.request("/steps", 3).await;
    pump().await;
    r.reconnect().await;
    let reports =
        r.f.states()
            .into_iter()
            .filter(|s| {
                s.error
                    .as_ref()
                    .is_some_and(|e| e.class == ReportErrorClass::RepoAccess)
            })
            .collect::<Vec<_>>();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].generation, G);
    assert_eq!(reports[0].transition, Transition::Attach);
    assert_eq!(reports[0].attempt, 1);
    assert_eq!(reports[0].state, wrapt_threads_api::SandboxState::Failed);
    assert!(!reports[0].error.as_ref().unwrap().retryable);
}

#[tokio::test]
async fn driver_failed_reports_fatal_and_truncates_detail() {
    let mut r = Relay::start(|_| {}).await;
    r.p.send(json!({"t":"driver_failed","detail":"x".repeat(800)}))
        .await;
    pump().await;
    r.reconnect().await;
    let errors =
        r.f.states()
            .into_iter()
            .filter_map(|s| s.error)
            .collect::<Vec<_>>();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].class, ReportErrorClass::DriverFailed);
    assert!(!errors[0].retryable);
    assert_eq!(errors[0].detail.chars().count(), 500);
}

#[tokio::test]
async fn stale_events_acks_and_steps_refetch_sandbox_and_push_new_binding() {
    for route in ["/events", "/9:ack", "/steps"] {
        let r = Relay::start(|_| {}).await;
        let mut command = r.f.command();
        command.generation += 1;
        r.f.set(command);
        r.f.respond(POST, route, 409, problem("stale_generation"));
        let message = match route {
            "/events" => json!({"t":"events","events":[event(1)]}),
            "/9:ack" => json!({"t":"ack","seq":9,"outcome":"ok"}),
            _ => json!({"t":"steps","generation":G,"steps":[]}),
        };
        r.p.send(message).await;
        r.past(Duration::from_millis(50)).await;
        r.wait("binding", 2).await;
        assert_eq!(r.p.received("binding")[1]["binding"]["generation"], G + 1);
        assert!(count(&r.f, "/th-12") >= 1);
        tokio::time::resume();
    }
}

#[tokio::test]
async fn archive_three_parts_are_posted_in_order_and_only_complete_is_acknowledged() {
    let r = Relay::start(|f| {
        for complete in [false, false, true] {
            f.respond(POST, "/session-archive", 200, archive_ack(complete));
        }
    })
    .await;
    for part in 0..3 {
        r.p.send(archive(part, 3)).await;
    }
    r.wait("archive_ack", 1).await;
    let posts = rows(&r.f, "/session-archive");
    assert_eq!(posts.len(), 3);
    for (part, post) in posts.iter().enumerate() {
        assert_eq!(post.key, Some(format!("ar-{ARCHIVE_ID}-{part}")));
        assert_eq!(post.body["part"], part);
        assert_eq!(post.body["generation"], G);
        assert_eq!(post.body["archive_id"], ARCHIVE_ID);
    }
    assert_eq!(r.p.received("archive_ack")[0]["result"], "stored");
}

#[tokio::test]
async fn archive_refusal_drops_remaining_parts_until_resend() {
    let r =
        Relay::start(|f| f.respond(POST, "/session-archive", 422, problem("validation_failed")))
            .await;
    for part in 0..3 {
        r.p.send(archive(part, 3)).await;
    }
    r.wait("archive_ack", 1).await;
    pump().await;
    assert_eq!(r.p.received("archive_ack")[0]["result"], "failed");
    assert_eq!(count(&r.f, "/session-archive"), 1);
    for complete in [false, false, true] {
        r.f.respond(POST, "/session-archive", 200, archive_ack(complete));
    }
    for part in 0..3 {
        r.p.send(archive(part, 3)).await;
    }
    r.wait("archive_ack", 2).await;
    assert_eq!(r.p.received("archive_ack")[1]["result"], "stored");
}

#[tokio::test]
async fn replayed_archive_parts_continue_and_last_part_acknowledges_stored() {
    let r = Relay::start(|f| {
        for _ in 0..3 {
            f.respond(POST, "/session-archive", 409, replay());
        }
    })
    .await;
    for part in 0..3 {
        r.p.send(archive(part, 3)).await;
    }
    r.wait("archive_ack", 1).await;
    assert_eq!(count(&r.f, "/session-archive"), 3);
    assert_eq!(r.p.received("archive_ack")[0]["result"], "stored");
}

#[tokio::test]
async fn restore_two_mib_splits_base64_into_consecutive_bounded_parts() {
    let content = "YWFh".repeat((2 * 1024 * 1024_usize).div_ceil(3));
    let r = Relay::start(|f| f.respond(GET,"/session-archive",200,json!({"agent":"claude","session_id":"fictional-session","path":"projects/example/fictional-session.jsonl","sha256":"a".repeat(64),"content_b64":content,"created_at":"2026-10-26T09:00:00Z"}))).await;
    r.p.send(json!({"t":"need_restore","agent":"claude","session_id":"fictional-session"}))
        .await;
    r.wait("restore_session", 4).await;
    let parts = r.p.received("restore_session");
    assert!(parts.len() >= 3);
    let mut joined = String::new();
    for (n, part) in parts.iter().enumerate() {
        assert_eq!(part["part"], n);
        assert_eq!(part["parts"], parts.len());
        assert_eq!(part["agent"], "claude");
        assert_eq!(part["session_id"], "fictional-session");
        assert!(part["content_b64"].as_str().unwrap().len() <= 768 * 1024);
        joined.push_str(part["content_b64"].as_str().unwrap());
    }
    assert_eq!(joined, content);
    assert_eq!(
        rows(&r.f, "/session-archive")[0].query,
        "session_id=fictional-session"
    );
}

#[tokio::test]
async fn restore_not_found_and_failed_are_typed() {
    let r = Relay::start(|_| {}).await;
    for (n, status, reason) in [(1, 404, "none"), (2, 422, "failed")] {
        r.f.respond(GET, "/session-archive", status, problem("not_found"));
        r.p.send(json!({"t":"need_restore","agent":"codex","session_id":"fictional-session"}))
            .await;
        r.wait("restore_unavailable", n).await;
        assert_eq!(r.p.received("restore_unavailable")[n - 1]["reason"], reason);
    }
}

#[tokio::test]
async fn relay_close_cancels_inflight_retries_and_core_failure_does_not_close_relay() {
    let mut r = Relay::start(|f| {
        f.respond(POST, "/events", 503, problem("service_unavailable"));
        f.respond(GET, "/credentials", 403, problem("forbidden"));
    })
    .await;
    r.p.send(json!({"t":"need_credentials","generation":G}))
        .await;
    r.wait("credentials_unavailable", 1).await;
    r.p.send(json!({"t":"events","events":[event(1)]})).await;
    r.past(Duration::from_millis(50)).await;
    r.request("/events", 1).await;
    r.p.close();
    pump().await;
    // Disable reopen so this checks only cancellation of the closed session.
    let mut c = r.f.command();
    c.desired = SandboxDesiredState::Suspended;
    r.f.set(c);
    r.reconnect().await;
    r.advance(Duration::from_secs(60)).await;
    assert_eq!(count(&r.f, "/events"), 1);
}

#[tokio::test]
async fn replayed_state_reports_are_acknowledged_by_worker() {
    let r = Relay::start(|f| f.respond(POST, "/state", 409, replay())).await;
    assert_eq!(r.f.command().state, wrapt_threads_api::SandboxState::Ready);
}

#[tokio::test]
async fn secrets_never_appear_in_tracing_or_redacted_debug() {
    use std::{
        io::{self, Write},
        sync::Mutex,
    };
    #[derive(Clone)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let capture = Capture(Arc::default());
    let sink = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || sink.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let r = Relay::start(|f| f.respond(POST, "/session-archive", 200, archive_ack(true))).await;
    r.p.send(json!({"t":"need_seat","fence":0})).await;
    r.p.send(json!({"t":"need_credentials","generation":G}))
        .await;
    r.p.send(json!({"t":"write_back","id":ARCHIVE_ID,"credential_id":uuid::Uuid::nil(),"generation":G,"fence":0,"content":"fictional-refreshed-secret"})).await;
    r.p.send(archive(0, 1)).await;
    r.p.send(json!({"t":"future_message","content":"fictional-unknown-secret"}))
        .await;
    r.wait("seat", 1).await;
    r.wait("credentials", 1).await;
    r.wait("write_back_ack", 1).await;
    r.wait("archive_ack", 1).await;
    let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    for secret in [
        "fictional-service-token",
        "fictional-seat",
        "fictional-agent-token",
        "fictional-refreshed-secret",
        "ZmFrZQ==",
        "fictional-unknown-secret",
    ] {
        assert!(!logs.contains(secret));
        assert!(!format!("{:?}", r.f.records()).contains(secret));
    }
    assert!(logs.contains("future_message"));
}

#[tokio::test]
async fn events_keep_retrying_past_five_failures_without_relay_reopen() {
    let r = Relay::start(|f| {
        for _ in 0..6 {
            f.respond(POST, "/events", 503, problem("service_unavailable"));
        }
    })
    .await;
    r.p.send(json!({"t":"events","events":[event(1)]})).await;
    r.past(Duration::from_millis(50)).await;
    for (attempt, delay) in [2, 4, 8, 16, 32, 60].into_iter().enumerate() {
        r.request("/events", attempt + 1).await;
        r.past(Duration::from_secs(delay)).await;
    }
    r.wait("delivered", 1).await;
    assert_eq!(r.p.opens(), 1);
    let posts = rows(&r.f, "/events");
    assert_eq!(posts.len(), 7);
    assert!(
        posts
            .iter()
            .all(|p| p.key == posts[0].key && p.body == posts[0].body)
    );
}

#[tokio::test]
async fn event_batching_respects_the_core_body_limit() {
    let r = Relay::start(|_| {}).await;
    for n in 1..=2 {
        let mut large = event(n);
        large["data"] = json!({"text":"x".repeat(600*1024)});
        r.p.send(json!({"t":"events","events":[large]})).await;
    }
    r.past(Duration::from_millis(50)).await;
    r.wait("delivered", 2).await;
    let posts = rows(&r.f, "/events");
    assert_eq!(posts.len(), 2);
    assert!(
        posts
            .iter()
            .all(|p| serde_json::to_vec(&p.body).unwrap().len() <= 1024 * 1024)
    );
}

#[tokio::test]
async fn one_pending_command_poll_does_not_block_other_request_kinds() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let r = Relay::start(|f| {
        f.respond_gated(
            GET,
            "/driver-commands",
            200,
            json!({"commands":[]}),
            Some(gate.clone()),
        );
    })
    .await;
    r.request("/driver-commands", 1).await;
    r.p.send(json!({"t":"need_credentials","generation":G}))
        .await;
    r.p.send(json!({"t":"need_seat","fence":0})).await;
    r.p.send(json!({"t":"events","events":[event(1)]})).await;
    r.past(Duration::from_millis(50)).await;
    r.wait("credentials", 1).await;
    r.wait("seat", 1).await;
    r.wait("delivered", 1).await;
    assert_eq!(count(&r.f, "/driver-commands"), 1);
}

#[tokio::test]
async fn exhausted_archive_credentials_and_write_back_retries_reply_without_closing() {
    let r = Relay::start(|f| {
        for _ in 0..5 {
            f.respond(
                POST,
                "/session-archive",
                503,
                problem("service_unavailable"),
            );
            f.respond(GET, "/credentials", 503, problem("service_unavailable"));
            f.respond(POST, ":writeBack", 503, problem("service_unavailable"));
        }
    })
    .await;
    r.p.send(archive(0, 1)).await;
    r.p.send(json!({"t":"need_credentials","generation":G}))
        .await;
    r.p.send(json!({"t":"write_back","id":ARCHIVE_ID,"credential_id":uuid::Uuid::nil(),"generation":G,"fence":0,"content":"fictional-secret"})).await;
    for (attempt, delay) in [2, 4, 8, 16].into_iter().enumerate() {
        for route in ["/session-archive", "/credentials", ":writeBack"] {
            r.request(route, attempt + 1).await;
        }
        r.past(Duration::from_secs(delay)).await;
    }
    r.wait("archive_ack", 1).await;
    r.wait("credentials_unavailable", 1).await;
    r.wait("write_back_ack", 1).await;
    assert_eq!(r.p.received("archive_ack")[0]["result"], "failed");
    assert_eq!(
        r.p.received("credentials_unavailable")[0]["reason"],
        "unavailable"
    );
    assert_eq!(r.p.received("write_back_ack")[0]["result"], "failed");
    for route in ["/session-archive", ":writeBack"] {
        let posts = rows(&r.f, route);
        assert_eq!(posts.len(), 5);
        assert!(posts.iter().all(|p| p.key == posts[0].key));
    }
    r.p.send(json!({"t":"need_seat","fence":0})).await;
    r.wait("seat", 1).await;
}

#[tokio::test]
async fn replayed_ack_steps_repo_config_and_limits_complete_once() {
    let r = Relay::start(|_| {}).await;
    for route in ["/9:ack", "/steps", "/repo-config", "/limits"] {
        r.f.respond(POST, route, 409, replay());
    }
    r.p.send(json!({"t":"ack","seq":9,"outcome":"ok"})).await;
    r.p.send(json!({"t":"steps","generation":G,"steps":[]}))
        .await;
    r.p.send(json!({"t":"repo_config","generation":G,"repos":[]}))
        .await;
    r.p.send(json!({"t":"limit","generation":G,"lease_fence":0,"signal":"window_report"}))
        .await;
    for (route, n) in [
        ("/9:ack", 1),
        ("/steps", 2),
        ("/repo-config", 1),
        ("/limits", 1),
    ] {
        r.request(route, n).await;
    }
    r.past(Duration::from_secs(2)).await;
    assert_eq!(count(&r.f, "/9:ack"), 1);
    assert_eq!(count(&r.f, "/steps"), 2);
    assert_eq!(count(&r.f, "/repo-config"), 1);
    assert_eq!(count(&r.f, "/limits"), 1);
    r.p.send(json!({"t":"need_credentials","generation":G}))
        .await;
    r.wait("credentials", 1).await;
}

#[tokio::test]
async fn relay_reopens_at_the_generation_learned_by_a_binding_refresh() {
    let mut r = Relay::start(|_| {}).await;
    let mut c = r.f.command();
    c.generation = G + 1;
    r.f.set(c);
    r.past(Duration::from_secs(30)).await;
    r.wait("binding", 2).await;
    assert_eq!(r.p.received("binding")[1]["binding"]["generation"], G + 1);
    let before = count(&r.f, "/driver-commands");
    r.p.close();
    pump().await;
    r.reconnect().await;
    r.request("/driver-commands", before + 1).await;
    assert_eq!(r.p.opens(), 2);
    let polls = rows(&r.f, "/driver-commands");
    assert!(polls[before].query.contains("generation=8"));
    assert!(polls[before].query.contains("after=0"));
}

#[tokio::test]
async fn fatal_after_bridge_binding_refresh_uses_current_generation_and_attempt() {
    let mut r = Relay::start(|_| {}).await;
    let mut c = r.f.command();
    c.generation = G + 1;
    c.attempt = 3;
    r.f.set(c);
    r.past(Duration::from_secs(30)).await;
    r.wait("binding", 2).await;
    r.p.send(json!({"t":"driver_failed","detail":"fictional supervision failure"}))
        .await;
    pump().await;
    r.reconnect().await;
    let report =
        r.f.states()
            .into_iter()
            .find(|s| s.error.is_some())
            .unwrap();
    assert_eq!(report.generation, G + 1);
    assert_eq!(report.attempt, 3);
    assert_eq!(report.transition, Transition::Observe);
}

#[tokio::test]
async fn step_posts_preserve_relay_order_while_events_continue() {
    let r = Relay::start(|_| {}).await;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    r.f.respond_gated(
        POST,
        "/steps",
        200,
        json!({"recorded":1}),
        Some(gate.clone()),
    );
    r.p.send(
        json!({"t":"steps","generation":G,"steps":[{"key":"run_repo_setup","state":"running"}]}),
    )
    .await;
    r.request("/steps", 2).await;
    r.p.send(json!({"t":"steps","generation":G,"steps":[{"key":"run_repo_setup","state":"done"}]}))
        .await;
    r.p.send(json!({"t":"events","events":[event(1)]})).await;
    r.past(Duration::from_millis(50)).await;
    r.wait("delivered", 1).await;
    assert_eq!(
        count(&r.f, "/steps"),
        2,
        "running must finish before done is posted"
    );
    gate.add_permits(1);
    r.request("/steps", 3).await;
    assert_eq!(rows(&r.f, "/steps")[2].body["steps"][0]["state"], "done");
}

#[tokio::test]
async fn fatal_report_survives_a_transient_sandbox_refetch_failure() {
    let mut r = Relay::start(|_| {}).await;
    let mut c = r.f.command();
    c.generation = G + 1;
    r.f.set(c);
    r.past(Duration::from_secs(30)).await;
    r.wait("binding", 2).await;
    until(|| {
        rows(&r.f, "/driver-commands")
            .iter()
            .any(|p| p.query.contains("generation=8"))
    })
    .await;
    r.f.respond(GET, "/th-12", 503, problem("service_unavailable"));
    r.p.send(json!({"t":"driver_failed","detail":"fictional supervision failure"}))
        .await;
    pump().await;
    assert!(drive(r.w.maintain_relay()).await.is_err());
    r.reconnect().await;
    let reports =
        r.f.states()
            .into_iter()
            .filter(|s| s.error.is_some())
            .collect::<Vec<_>>();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].generation, G + 1);
}

struct Shutdown {
    f: FakeCore,
    p: Arc<peer::Peer>,
    task: tokio::task::JoinHandle<Result<(), wrapt_sandbox::control::worker::WorkerError>>,
}

async fn shutdown(r: Relay, restart: bool, desired: SandboxDesiredState) -> Shutdown {
    let Relay {
        f,
        p,
        provider,
        mut w,
    } = r;
    let mut command = f.desired(desired);
    if restart {
        command.state = wrapt_threads_api::SandboxState::Suspending;
        f.set(command.clone());
        drop(w);
        let core = CoreClient::new(&f.url, SecretString::from("fictional-service-token")).unwrap();
        w = Worker::new(provider, p.clone(), core, WorkerOptions::default());
    }
    let task = tokio::spawn(async move { w.converge(command).await });
    until(|| !p.received("shutdown").is_empty()).await;
    Shutdown { f, p, task }
}

fn pending_command_poll(f: &FakeCore) {
    // Keep an unrelated stale poll from refreshing the binding during shutdown.
    f.respond_gated(
        GET,
        "/driver-commands",
        200,
        json!({"commands":[]}),
        Some(Arc::new(tokio::sync::Semaphore::new(0))),
    );
}

#[tokio::test]
async fn shutdown_drains_queued_events_and_inflight_write_back_before_stopped() {
    let events_gate = Arc::new(tokio::sync::Semaphore::new(0));
    let write_back_gate = Arc::new(tokio::sync::Semaphore::new(0));
    let r = Relay::start(|f| {
        pending_command_poll(f);
        f.respond_gated(
            POST,
            "/events",
            200,
            json!({"assigned":[{"event_id":event(1)["event_id"],"seq":1}],"stale":false}),
            Some(events_gate.clone()),
        );
        f.respond_gated(
            POST,
            ":writeBack",
            200,
            json!({"credential_id":uuid::Uuid::nil(),"stored":true}),
            Some(write_back_gate.clone()),
        );
    })
    .await;
    r.p.send(json!({"t":"write_back","id":ARCHIVE_ID,"credential_id":uuid::Uuid::nil(),"generation":G,"fence":0,"content":"fictional-refreshed-secret"})).await;
    r.request(":writeBack", 1).await;
    let s = shutdown(r, false, SandboxDesiredState::Suspended).await;
    s.p.send(json!({"t":"events","events":[event(1)]})).await;
    s.p.send(json!({"t":"stopped","dirty":false,"write_back_confirmed":true}))
        .await;
    pump().await;
    assert!(
        !s.task.is_finished(),
        "worker observed stopped before queued events and in-flight write-back were acknowledged"
    );
    until(|| count(&s.f, "/events") == 1).await;
    assert!(s.p.received("delivered").is_empty());
    write_back_gate.add_permits(1);
    until(|| !s.p.received("write_back_ack").is_empty()).await;
    assert_eq!(s.p.received("write_back_ack")[0]["result"], "stored");
    assert!(!s.task.is_finished(), "events POST is still pending");
    events_gate.add_permits(1);
    drive(s.task).await.unwrap().unwrap();
    until(|| !s.p.received("delivered").is_empty()).await;
    assert_eq!(
        s.p.received("delivered")[0]["event_ids"],
        json!([event(1)["event_id"]])
    );
    assert_eq!(s.f.states().last().unwrap().dirty, Some(false));
}

#[tokio::test]
async fn shutdown_drain_retries_events_until_core_acknowledgement() {
    let r = Relay::start(|f| {
        pending_command_poll(f);
        f.respond(POST, "/events", 503, problem("service_unavailable"));
    })
    .await;
    let s = shutdown(r, false, SandboxDesiredState::Suspended).await;
    s.p.send(json!({"t":"events","events":[event(1)]})).await;
    s.p.send(json!({"t":"stopped","dirty":false,"write_back_confirmed":true}))
        .await;
    pump().await;
    assert!(
        !s.task.is_finished(),
        "worker observed stopped before event retry completed"
    );
    until(|| count(&s.f, "/events") == 1).await;
    tokio::time::advance(Duration::from_millis(2001)).await;
    drive(s.task).await.unwrap().unwrap();
    until(|| !s.p.received("delivered").is_empty()).await;
    let posts = rows(&s.f, "/events");
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0].key, posts[1].key);
    assert_eq!(posts[0].body, posts[1].body);
}

#[tokio::test]
async fn shutdown_drain_finishes_on_non_retryable_event_failure() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let r = Relay::start(|f| {
        pending_command_poll(f);
        f.respond_gated(
            POST,
            "/events",
            422,
            problem("invalid_request"),
            Some(gate.clone()),
        );
    })
    .await;
    let s = shutdown(r, false, SandboxDesiredState::Suspended).await;
    s.p.send(json!({"t":"events","events":[event(1)]})).await;
    s.p.send(json!({"t":"stopped","dirty":false,"write_back_confirmed":true}))
        .await;
    pump().await;
    assert!(
        !s.task.is_finished(),
        "worker observed stopped before the terminal events response"
    );
    until(|| count(&s.f, "/events") == 1).await;
    gate.add_permits(1);
    drive(s.task).await.unwrap().unwrap();
    assert_eq!(count(&s.f, "/events"), 1);
    assert!(s.p.received("delivered").is_empty());
}

#[tokio::test]
async fn shutdown_drain_is_bounded_by_worker_deadline_and_stops_reading_guest() {
    let r = Relay::start(|f| {
        pending_command_poll(f);
        f.respond_gated(
            POST,
            "/events",
            200,
            json!({"assigned":[],"stale":false}),
            Some(Arc::new(tokio::sync::Semaphore::new(0))),
        );
    })
    .await;
    let s = shutdown(r, false, SandboxDesiredState::Suspended).await;
    s.p.send(json!({"t":"events","events":[event(1)]})).await;
    s.p.send(json!({"t":"stopped","dirty":false,"write_back_confirmed":true}))
        .await;
    s.p.send(json!({"t":"need_seat","fence":0})).await;
    pump().await;
    assert!(
        !s.task.is_finished(),
        "worker skipped the pending shutdown drain"
    );
    until(|| count(&s.f, "/events") == 1).await;
    tokio::time::advance(Duration::from_secs(59)).await;
    pump().await;
    assert!(!s.task.is_finished(), "shutdown deadline has not expired");
    tokio::time::advance(Duration::from_secs(2)).await;
    drive(s.task).await.unwrap().unwrap();
    assert_eq!(
        count(&s.f, "/seat"),
        0,
        "guest input after stopped must be ignored"
    );
    assert!(s.p.received("delivered").is_empty());
}

async fn shutdown_flush_uses_current_generation(restart: bool, desired: SandboxDesiredState) {
    let credential = uuid::Uuid::from_u128(42);
    let r = Relay::start(|f| {
        pending_command_poll(f);
        let mut data = f.data.lock().unwrap();
        data.fence = 11;
        data.credential = credential;
    })
    .await;
    let s = shutdown(r, restart, desired).await;
    assert_eq!(s.f.command().generation, G + 1);
    assert_eq!(s.p.opens(), if restart { 2 } else { 1 });
    assert_eq!(s.p.received("binding").len(), if restart { 2 } else { 1 });
    s.p.send(json!({"t":"write_back","id":ARCHIVE_ID,"credential_id":credential,"generation":G,"fence":11,"content":"fictional-refreshed-secret"})).await;
    for part in 0..2 {
        s.p.send(archive(part, 2)).await;
    }
    until(|| !s.p.received("write_back_ack").is_empty() && !s.p.received("archive_ack").is_empty())
        .await;
    let write_back = &rows(&s.f, ":writeBack")[0];
    assert_eq!(
        write_back.body["generation"],
        G + 1,
        "shutdown write-back must use the command generation"
    );
    assert_eq!(write_back.body["fence"], 11);
    assert!(
        write_back
            .path
            .ends_with(&format!("/{credential}:writeBack"))
    );
    assert_eq!(s.p.received("write_back_ack")[0]["result"], "stored");
    let parts = rows(&s.f, "/session-archive");
    assert_eq!(parts.len(), 2);
    for (index, part) in parts.iter().enumerate() {
        assert_eq!(part.body["generation"], G + 1);
        assert_eq!(part.body["part"], index);
    }
    assert_eq!(s.p.received("archive_ack")[0]["result"], "stored");
    s.p.send(json!({"t":"stopped","dirty":false,"write_back_confirmed":true}))
        .await;
    drive(s.task).await.unwrap().unwrap();
    tokio::time::resume();
}

#[tokio::test]
async fn shutdown_uses_command_generation_for_write_back_and_two_archive_parts() {
    for desired in [
        SandboxDesiredState::Suspended,
        SandboxDesiredState::Finished,
    ] {
        shutdown_flush_uses_current_generation(false, desired).await;
    }
}

#[tokio::test]
async fn restarted_suspend_uses_command_generation_for_write_back_and_two_archive_parts() {
    shutdown_flush_uses_current_generation(true, SandboxDesiredState::Suspended).await;
}

#[tokio::test]
async fn write_back_uses_current_generation_after_binding_push() {
    let credential = uuid::Uuid::from_u128(42);
    let mut r = Relay::start(|f| {
        let mut data = f.data.lock().unwrap();
        data.fence = 11;
        data.credential = credential;
    })
    .await;
    r.move_generation().await;
    r.p.send(json!({"t":"write_back","id":ARCHIVE_ID,"credential_id":credential,"generation":G,"fence":11,"content":"fictional-refreshed-secret"})).await;
    r.wait("write_back_ack", 1).await;
    let post = &rows(&r.f, ":writeBack")[0];
    assert_eq!(
        post.body["generation"],
        G + 1,
        "write-back must use the bridge's current generation"
    );
    assert_eq!(post.body["fence"], 11);
    assert!(post.path.ends_with(&format!("/{credential}:writeBack")));
    assert_eq!(r.p.received("write_back_ack")[0]["result"], "stored");
}

#[tokio::test]
async fn events_replay_changed_batch_after_reconnect_uses_a_new_key() {
    let mut r = Relay::start(|_| {}).await;
    let original = json!({"t":"events","events":[event(1),event(2)]});
    r.p.send(original.clone()).await;
    r.past(Duration::from_millis(50)).await;
    r.wait("delivered", 1).await;
    r.p.close();
    pump().await;
    r.reconnect().await;
    r.f.respond(POST, "/events", 409, replay());
    r.p.send(original).await;
    r.past(Duration::from_millis(50)).await;
    r.wait("delivered", 2).await;
    let retries = rows(&r.f, "/events");
    assert_eq!(retries[0].key, retries[1].key);
    assert_eq!(retries[0].body, retries[1].body);
    r.p.send(json!({"t":"events","events":[event(1),event(3)]}))
        .await;
    r.past(Duration::from_millis(50)).await;
    r.request("/events", 3).await;
    let posts = rows(&r.f, "/events");
    assert_ne!(
        posts[0].key, posts[2].key,
        "a changed replay batch must not reuse the original idempotency key"
    );
    r.wait("delivered", 3).await;
    assert_eq!(
        r.p.received("delivered")[2]["event_ids"],
        json!([event(1)["event_id"], event(3)["event_id"]])
    );
}

const PLUGIN_SKILL: &str = "/harness-skills/acme-harness/1%2E2%2E0/triage-notes";

fn harness_skill_body() -> Value {
    json!({"plugin":"acme-harness","plugin_version":"1.2.0","name":"triage-notes",
        "digest":"e".repeat(64),
        "files":[{"path":"SKILL.md","executable":false,"content_b64":"ZmFrZQ=="}]})
}

fn need_plugin_skill() -> Value {
    json!({"t":"need_skill","generation":G,"name":"triage-notes",
        "plugin":"acme-harness","plugin_version":"1.2.0"})
}

#[tokio::test]
async fn need_skill_with_a_plugin_is_relayed_to_the_harness_route_and_answered_with_the_plugin() {
    let r = Relay::start(|f| f.respond(GET, PLUGIN_SKILL, 200, harness_skill_body())).await;
    r.p.send(need_plugin_skill()).await;
    r.wait("skill", 1).await;
    let message = r.p.received("skill").remove(0);
    assert_eq!(message["plugin"], "acme-harness");
    assert_eq!(message["plugin_version"], "1.2.0");
    assert_eq!(message["name"], "triage-notes");
    assert_eq!(message["digest"], "e".repeat(64));
    assert_eq!(message["files"][0]["content_b64"], "ZmFrZQ==");
    let rows = rows(&r.f, PLUGIN_SKILL);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].query.contains("generation=7"), "{}", rows[0].query);
    // The library route was not called for it.
    assert_eq!(count(&r.f, "/skills/"), 0);
}

#[tokio::test]
async fn an_old_shape_need_skill_still_reaches_the_library_route() {
    let r = Relay::start(|f| {
        f.respond(GET, "/skills/release-notes/3", 200, skill_body());
        f.respond(GET, PLUGIN_SKILL, 200, harness_skill_body());
    })
    .await;
    r.p.send(json!({"t":"need_skill","generation":G,"name":"release-notes","version":3}))
        .await;
    r.wait("skill", 1).await;
    let message = r.p.received("skill").remove(0);
    assert_eq!(message["version"], 3);
    assert!(message.get("plugin").is_none(), "{message}");
    assert_eq!(count(&r.f, "/skills/release-notes/3"), 1);
    assert_eq!(count(&r.f, "/harness-skills/"), 0);
}

#[tokio::test]
async fn plugin_skill_failures_map_to_wire_reasons_and_name_the_plugin() {
    let r = Relay::start(|_| {}).await;
    for (n, status, code, reason) in [
        (1, 409, "stale_generation", "stale_generation"),
        (2, 404, "not_found", "unknown"),
        (3, 410, "harness_content_gone", "harness_content_gone"),
        (4, 403, "forbidden", "unavailable"),
    ] {
        r.f.respond(GET, PLUGIN_SKILL, status, problem(code));
        r.p.send(need_plugin_skill()).await;
        r.wait("skill_unavailable", n).await;
        let message = &r.p.received("skill_unavailable")[n - 1];
        assert_eq!(message["reason"], reason);
        assert_eq!(message["name"], "triage-notes");
        assert_eq!(message["plugin"], "acme-harness");
        assert_eq!(message["plugin_version"], "1.2.0");
    }
}

#[tokio::test]
async fn a_plugin_skill_request_with_a_hostile_plugin_or_version_is_refused_without_a_core_request()
{
    let r = Relay::start(|_| {}).await;
    let bad: [(&str, &str, &str); 7] = [
        ("../th-2", "1.0.0", "triage-notes"),
        ("a/b", "1.0.0", "triage-notes"),
        ("Acme", "1.0.0", "triage-notes"),
        ("", "1.0.0", "triage-notes"),
        ("acme-harness", "../1", "triage-notes"),
        ("acme-harness", "", "triage-notes"),
        ("acme-harness", "1.0.0", "../x"),
    ];
    for (i, (plugin, version, name)) in bad.iter().enumerate() {
        r.p.send(json!({"t":"need_skill","generation":G,"name":name,
            "plugin":plugin,"plugin_version":version}))
            .await;
        r.wait("skill_unavailable", i + 1).await;
        assert_eq!(
            r.p.received("skill_unavailable")[i]["reason"],
            "unknown",
            "{plugin} {version} {name}"
        );
    }
    // A plugin without a version is not a plugin request.
    r.p.send(
        json!({"t":"need_skill","generation":G,"name":"triage-notes","plugin":"acme-harness"}),
    )
    .await;
    r.wait("skill_unavailable", bad.len() + 1).await;
    assert!(
        r.f.records()
            .iter()
            .all(|x| !x.path.contains("/skills") && !x.path.contains("/harness-skills")),
        "nothing may reach the core"
    );
}

#[tokio::test]
async fn credentials_replies_echo_the_request_number_when_the_guest_sent_one() {
    let r = Relay::start(|_| {}).await;
    r.p.send(json!({"t":"need_credentials","generation":G,"request":5}))
        .await;
    r.wait("credentials", 1).await;
    r.p.send(json!({"t":"need_credentials","generation":G}))
        .await;
    r.wait("credentials", 2).await;
    let replies = r.p.received("credentials");
    assert_eq!(replies[0]["request"], 5);
    // An older guest sees the same message as before: no `request` key.
    assert!(!replies[1].as_object().unwrap().contains_key("request"));
}

#[tokio::test]
async fn credentials_unavailable_echoes_the_request_number_too() {
    let r = Relay::start(|_| {}).await;
    r.f.respond(GET, "/credentials", 410, problem("grant_revoked"));
    r.p.send(json!({"t":"need_credentials","generation":G,"request":9}))
        .await;
    r.wait("credentials_unavailable", 1).await;
    r.f.respond(GET, "/credentials", 410, problem("grant_revoked"));
    r.p.send(json!({"t":"need_credentials","generation":G}))
        .await;
    r.wait("credentials_unavailable", 2).await;
    let replies = r.p.received("credentials_unavailable");
    assert_eq!(replies[0]["request"], 9);
    assert!(!replies[1].as_object().unwrap().contains_key("request"));
}
