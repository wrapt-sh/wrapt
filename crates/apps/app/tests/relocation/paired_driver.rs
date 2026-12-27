//! OV4g2 T7, second half (plan 2026-12-07 D5, D6, D7, D11; threats T7, T11): the driver of
//! paired server rows over a fake agent on a real loopback link, the `Via::Link` transport, the
//! moved server's commit retry over HTTPS and "Start over". The machine is a pinned mutual TLS
//! listener that the source's link hub dials, as in `paired_home`; the new Wrapt behind its agent
//! is a real target. Every wait is a bounded loop; nothing asserts a duration, and a test drives
//! the driver one tick at a time.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_app::relocation::MoveHooks;
use wrapt_app::relocation::servers::ServerHooks;
use wrapt_relocation::client::{ClientError, Transport, TransportFactory, WireRequest};
use wrapt_relocation::crypto::{hex_encode, sha256};
use wrapt_relocation::servers::store::{NewServerRow, Servers};
use wrapt_relocation_api::{AddressKind, Mode, ServerProvider, Via};
use wrapt_runner_link::agent::{HomeReason, InstallState};

use crate::follow::borrowed;
use crate::paired_home::{
    HOST, InstallAnswer, Machine, Pw, SERVERS, TARGETS, bare_hooks, pair_machine, settings,
    start_hub, with_machine_hooks,
};
use crate::servers::{FakeDns, FakeProbe, start_target};
use crate::support::MAYA;

pub(crate) const DOMAIN: &str = "https://wrapt.example.com";

/// The HTTPS side of the source: it refuses every request and remembers that it was asked, so a
/// test that must never leave the link fails when this is called.
#[derive(Default)]
pub(crate) struct NoHttps {
    pub(crate) asked: Mutex<Vec<(String, Via)>>,
}

impl TransportFactory for NoHttps {
    fn transport(&self, address: &str) -> Result<Arc<dyn Transport>, ClientError> {
        self.transport_via(address, Via::Https)
    }

    fn transport_via(&self, address: &str, via: Via) -> Result<Arc<dyn Transport>, ClientError> {
        self.asked.lock().unwrap().push((address.to_owned(), via));
        Err(ClientError::Transport("no HTTPS here".into()))
    }
}

pub(crate) fn hooks(probe: &Arc<FakeProbe>, https: &Arc<NoHttps>) -> MoveHooks {
    MoveHooks {
        transports: https.clone(),
        servers: ServerHooks {
            resolver: Arc::new(FakeDns::default()),
            probe: probe.clone(),
        },
        ..MoveHooks::default()
    }
}

/// A source with a machine on a live link, a probe and an HTTPS side that fails the test.
struct Dw {
    pw: Pw,
    probe: Arc<FakeProbe>,
    https: Arc<NoHttps>,
}

async fn dw() -> Dw {
    let probe = Arc::new(FakeProbe::default());
    let https = Arc::new(NoHttps::default());
    let pw = Box::pin(with_machine_hooks(Some(Arc::new(hooks(&probe, &https))))).await;
    pw.listed().await;
    Dw { pw, probe, https }
}

impl Dw {
    fn agent(&self) -> &Arc<crate::paired_home::FakeAgent> {
        &self.pw.machine().agent
    }

    fn servers(&self) -> Servers {
        self.pw.w.t.app.platform.move_servers()
    }

    async fn tick(&self) -> usize {
        self.pw
            .w
            .t
            .app
            .platform
            .paired_driver_tick()
            .await
            .expect("a tick")
    }

    async fn create(&self) -> (String, Uuid) {
        let (status, created) = self
            .pw
            .call("POST", SERVERS, Some(self.pw.body("box-home")))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let id = created["id"].as_str().unwrap().to_owned();
        let uuid = id.parse().unwrap();
        (id, uuid)
    }

    async fn state(&self, id: &str) -> String {
        self.pw.column(id, "state").await.unwrap()
    }

    async fn error(&self, id: &str) -> String {
        self.pw.column(id, "error").await.unwrap_or_default()
    }

    /// The new Wrapt behind the machine's agent, holding the hash of the row's setup code.
    async fn new_wrapt(&self, id: Uuid) -> crate::tgt::Target {
        let code = self
            .servers()
            .open_token(id)
            .await
            .unwrap()
            .expect("sealed code");
        let target = start_target(&hash_of(&code)).await;
        self.agent().forward_to(Arc::new(target.wire.clone()));
        target
    }
}

/// The hash the machine is given for the row's sealed code: the move key's hash (or, for a row
/// a test inserted with a `wsetup_` code, as an earlier source made, its SHA-256).
fn hash_of(code: &str) -> String {
    hex_encode(&wrapt_relocation::crypto::SetupCode::parse(code).published_hash())
}

// ------------------------------------------------------------------ what a failure leaves

/// What must stay as it was when an install is refused or fails: the source's mode and writes,
/// the pairing, and the machine's runner profile.
struct Before {
    profile: Value,
    pairing: (String, String),
}

async fn snapshot(pw: &Pw) -> Before {
    let admin = pw.w.t.test.admin();
    let profile: Value =
        sqlx::query_scalar("SELECT to_jsonb(p) FROM threads.runner_profile p WHERE name = 'box-1'")
            .fetch_one(admin)
            .await
            .unwrap();
    let pairing: (String, String) =
        sqlx::query_as("SELECT state, fingerprint FROM threads.runner_pairing WHERE id = $1")
            .bind(pw.machine().pairing)
            .fetch_one(admin)
            .await
            .unwrap();
    Before { profile, pairing }
}

async fn assert_untouched(pw: &Pw, before: &Before) {
    let after = snapshot(pw).await;
    assert_eq!(after.profile, before.profile, "the runner profile changed");
    assert_eq!(after.pairing, before.pairing);
    assert_eq!(after.pairing.0, "confirmed");
    assert_eq!(pw.w.t.app.platform.mode.mode(), Mode::Normal);
    // Writes are still accepted.
    crate::mv::task(&pw.w, "still writable").await;
    let reserved: bool = sqlx::query_scalar(
        "SELECT home_reserved_at IS NOT NULL FROM threads.runner_pairing WHERE id = $1",
    )
    .bind(pw.machine().pairing)
    .fetch_one(pw.w.t.test.admin())
    .await
    .unwrap();
    assert!(!reserved, "the machine is not reserved any more");
}

// ------------------------------------------------------------------ the driver

#[tokio::test]
async fn the_driver_walks_a_paired_row_to_connected_and_sends_the_grant_once() {
    let dw = Box::pin(dw()).await;
    let (id, uuid) = dw.create().await;
    let code = dw.servers().open_token(uuid).await.unwrap().unwrap();
    let _target = dw.new_wrapt(uuid).await;

    // requested -> installing: the grant goes out, with the hash of the code and never the code.
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.state(&id).await, "installing");
    assert_eq!(
        dw.pw.column(&id, "install_step").await.as_deref(),
        Some("queued")
    );
    let grants = dw.agent().grants.lock().unwrap().clone();
    assert_eq!(grants.len(), 1, "{grants:?}");
    let grant = &grants[0];
    assert_eq!(grant["op"], "install");
    assert_eq!(grant["pairing"], json!(dw.pw.machine().pairing));
    assert_eq!(grant["fingerprint"], json!(dw.pw.machine().fingerprint));
    assert_eq!(grant["server"], json!(id));
    assert_eq!(grant["domain"], HOST);
    assert_eq!(grant["files_domain"], "files.wrapt.example.com");
    assert_eq!(grant["home_network"], false);
    assert!(code.starts_with("wmovekey_"), "a move key");
    assert_eq!(grant["setup_token_sha256"], json!(hash_of(&code)));
    assert_ne!(
        grant["setup_token_sha256"],
        json!(hex_encode(&sha256(code.as_bytes()))),
        "the grant carries the key's hash, not a hash of the key"
    );
    assert_eq!(
        grant["server_image"],
        json!(crate::paired_home::server_image())
    );
    assert_eq!(
        grant["web_image"],
        json!(format!(
            "registry.example/wrapt/web@sha256:{}",
            "b".repeat(64)
        ))
    );
    assert!(grant["tag"].as_str().unwrap().starts_with("wrapt-home-"));
    assert!(!grant.to_string().contains(&code));
    assert_eq!(
        dw.pw.column(&id, "grant_id").await.as_deref(),
        grant["grant"].as_str()
    );

    // installing: the machine's step is mirrored, and no second grant is sent.
    assert_eq!(dw.tick().await, 0, "nothing changed yet");
    dw.agent().set_status(InstallState::Pulling, None, None);
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.state(&id).await, "installing");
    assert_eq!(
        dw.pw.column(&id, "install_step").await.as_deref(),
        Some("pulling")
    );
    let (_, read) = dw.pw.call("GET", &format!("{SERVERS}/{id}"), None).await;
    assert_eq!(read["install_step"], "pulling", "{read}");

    // ready -> waiting_tls, and the health probe decides the next step.
    dw.agent().set_status(InstallState::Ready, None, None);
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.state(&id).await, "waiting_tls");
    assert_eq!(dw.tick().await, 0);
    assert_eq!(dw.state(&id).await, "waiting_tls");
    assert!(dw.probe.asked().contains(&(DOMAIN.to_owned(), false)));
    dw.probe.up(DOMAIN);
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.state(&id).await, "answering");

    // answering: hello and claim go over the link; the row is connected with its draft attempt.
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.state(&id).await, "connected", "{}", dw.error(&id).await);
    let attempt = dw.servers().attempt_of(uuid).await.unwrap();
    assert!(attempt.is_some(), "the draft attempt");
    assert!(!dw.servers().has_token(uuid).await.unwrap());
    assert_eq!(
        dw.agent().grants.lock().unwrap().len(),
        1,
        "the grant went out once"
    );
    let paths: Vec<String> = dw
        .agent()
        .forwarded
        .lock()
        .unwrap()
        .iter()
        .map(|(p, _)| p.clone())
        .collect();
    assert!(paths.iter().any(|p| p.ends_with("/hello")), "{paths:?}");
    assert!(paths.iter().any(|p| p.ends_with("/claim")), "{paths:?}");
    assert!(
        dw.https.asked.lock().unwrap().is_empty(),
        "nothing left the link: {:?}",
        dw.https.asked.lock().unwrap()
    );
    // Connected rows are not the driver's any more.
    assert_eq!(dw.tick().await, 0);
    dw.pw.stop().await;
}

#[tokio::test]
async fn a_refusal_ends_the_row_failed_with_words_and_leaves_the_source_as_it_was() {
    let dw = Box::pin(dw()).await;
    let before = snapshot(&dw.pw).await;
    let (id, _) = dw.create().await;
    dw.agent()
        .answer_installs(InstallAnswer::Refuse("ports_busy"));
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.state(&id).await, "failed");
    let words = dw.error(&id).await;
    assert!(
        words.contains("443"),
        "the machine's reason in words: {words}"
    );
    // The machine started nothing, so there is nothing to remove.
    assert!(dw.agent().removals.lock().unwrap().is_empty());
    assert_eq!(dw.agent().grants.lock().unwrap().len(), 1);
    // The row is over: no more grants on later ticks, and the setup code is gone.
    assert_eq!(dw.tick().await, 0);
    assert_eq!(dw.agent().grants.lock().unwrap().len(), 1);
    assert_untouched(&dw.pw, &before).await;
    dw.pw.stop().await;
}

#[tokio::test]
async fn a_failed_install_ends_the_row_failed_with_the_machines_words_and_sends_remove() {
    let dw = Box::pin(dw()).await;
    let before = snapshot(&dw.pw).await;
    let (id, _) = dw.create().await;
    assert_eq!(dw.tick().await, 1);
    let grant = dw.agent().grants.lock().unwrap()[0]["grant"].clone();
    dw.agent().set_status(
        InstallState::Failed,
        Some(HomeReason::PortsBusy),
        Some("Something else is using port 443."),
    );
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.state(&id).await, "failed");
    assert_eq!(dw.error(&id).await, "Something else is using port 443.");
    let removals = dw.agent().removals.lock().unwrap().clone();
    assert_eq!(removals.len(), 1, "{removals:?}");
    assert_eq!(removals[0]["op"], "remove");
    assert_eq!(removals[0]["install"], grant);
    assert!(!dw.servers().has_token(id.parse().unwrap()).await.unwrap());
    assert_untouched(&dw.pw, &before).await;
    dw.pw.stop().await;
}

#[tokio::test]
async fn a_row_whose_pairing_channel_is_not_in_this_process_is_not_taken_until_it_is() {
    let probe = Arc::new(FakeProbe::default());
    let https = Arc::new(NoHttps::default());
    let mut pw = bare_hooks(&[], true, Some(Arc::new(hooks(&probe, &https)))).await;
    // Paired and served, but no hub runs here: this process holds no channel for it.
    pw.machine = Some(pair_machine(&pw.w).await);
    let uuid = insert_row(&pw.w, pw.machine().pairing, "wsetup_fictional-code-1").await;
    let id = uuid.to_string();
    let platform = &pw.w.t.app.platform;
    assert_eq!(platform.paired_driver_tick().await.unwrap(), 0);
    assert_eq!(pw.column(&id, "state").await.as_deref(), Some("requested"));
    assert!(pw.machine().agent.grants.lock().unwrap().is_empty());
    // The hub starts: the channel is here, and the next tick takes the row.
    pw.hub = Some(start_hub(&pw.w).await);
    pw.listed().await;
    assert_eq!(platform.paired_driver_tick().await.unwrap(), 1);
    assert_eq!(pw.column(&id, "state").await.as_deref(), Some("installing"));
    assert_eq!(pw.machine().agent.grants.lock().unwrap().len(), 1);
    pw.stop().await;
}

/// A `paired` row with a known setup code, as `paired_create` records it.
pub(crate) async fn insert_row(w: &crate::fx::World, pairing: Uuid, code: &str) -> Uuid {
    use wrapt_core::time::Clock as _;
    let id = Uuid::now_v7();
    let now = w.t.clock.now();
    let row = NewServerRow {
        id,
        provider: ServerProvider::Paired,
        name: format!("box-{}", &id.to_string()[..8]),
        region: None,
        size: None,
        price_hourly: None,
        address: DOMAIN.to_owned(),
        files_address: "https://files.wrapt.example.com".to_owned(),
        address_kind: AddressKind::Domain,
        connection_id: None,
        connection_scope: None,
        code_expires_at: wrapt_core::time::Timestamp::from_jiff(
            now.as_jiff() + jiff::SignedDuration::from_hours(72),
        ),
        tag: format!("wrapt-home-{id}"),
        created_by: MAYA.as_uuid(),
        pairing: Some(pairing),
    };
    w.t.app
        .platform
        .move_servers()
        .insert(&row, code)
        .await
        .expect("the row");
    id
}

#[tokio::test]
async fn the_move_page_never_asks_a_machine_to_decide_the_choice() {
    let dw = Box::pin(dw()).await;
    let asked = dw.agent().capability_questions();
    let (status, options) = dw.pw.call("GET", TARGETS, None).await;
    assert_eq!(status, StatusCode::OK, "{options}");
    let choice = options["choices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["choice"] == "paired_machine")
        .unwrap();
    assert_eq!(choice["available"], true, "{choice}");
    assert_eq!(
        dw.agent().capability_questions(),
        asked,
        "the machine was asked"
    );
    dw.pw.stop().await;
}

// ------------------------------------------------------------------ the Via::Link transport

fn move_hello(path: &str) -> WireRequest {
    WireRequest {
        method: "POST".to_owned(),
        path: path.to_owned(),
        headers: vec![
            ("content-type".to_owned(), "application/json".to_owned()),
            ("cookie".to_owned(), "never-forwarded".to_owned()),
            ("authorization".to_owned(), "Bearer never".to_owned()),
        ],
        body: bytes::Bytes::from_static(b"{}"),
    }
}

#[tokio::test]
async fn the_link_transport_sends_over_the_channel_only_the_allowed_headers_and_never_https() {
    let dw = Box::pin(dw()).await;
    let (_, uuid) = dw.create().await;
    let _target = dw.new_wrapt(uuid).await;
    let factory = dw.pw.w.t.app.platform.move_hooks.transports.clone();
    let transport = factory
        .transport_via(DOMAIN, Via::Link)
        .expect("a link transport");
    let answer = transport
        .send(move_hello("/api/move/v1/status"))
        .await
        .expect("an answer over the link");
    assert_ne!(answer.status, 502, "reached the new Wrapt");
    let forwarded = dw.agent().forwarded.lock().unwrap().clone();
    assert_eq!(forwarded.len(), 1, "{forwarded:?}");
    assert_eq!(forwarded[0].0, "/api/move/v1/status");
    let names: Vec<&str> = forwarded[0].1.iter().map(|(n, _)| n.as_str()).collect();
    assert!(names.contains(&"content-type"), "{names:?}");
    assert!(
        !names.contains(&"cookie") && !names.contains(&"authorization"),
        "{names:?}"
    );
    assert!(dw.https.asked.lock().unwrap().is_empty());
    dw.pw.stop().await;
}

#[tokio::test]
async fn without_a_channel_the_link_transport_errors_and_never_falls_back_to_https() {
    let probe = Arc::new(FakeProbe::default());
    let https = Arc::new(NoHttps::default());
    let mut pw = bare_hooks(&[], true, Some(Arc::new(hooks(&probe, &https)))).await;
    pw.machine = Some(pair_machine(&pw.w).await);
    insert_row(&pw.w, pw.machine().pairing, "wsetup_fictional-code-2").await;
    let factory = pw.w.t.app.platform.move_hooks.transports.clone();
    let transport = factory
        .transport_via(DOMAIN, Via::Link)
        .expect("a link transport");
    let error = transport
        .send(move_hello("/api/move/v1/status"))
        .await
        .expect_err("no channel in this process");
    assert!(matches!(error, ClientError::Transport(_)), "{error:?}");
    // An address no live paired row has is not a link either.
    let other = factory
        .transport_via("https://elsewhere.example", Via::Link)
        .expect("a transport");
    assert!(other.send(move_hello("/api/move/v1/status")).await.is_err());
    assert!(
        https.asked.lock().unwrap().is_empty(),
        "{:?}",
        https.asked.lock().unwrap()
    );
    assert!(pw.machine().agent.forwarded.lock().unwrap().is_empty());
    pw.stop().await;
}

// ------------------------------------------------------------------ the whole move over the link

#[tokio::test]
async fn hello_claim_every_part_and_the_commit_go_over_the_link_and_start_over_is_refused_after_the_switch()
 {
    use crate::rig::{FlakyWire, Rig};
    let Some(bin) = crate::mv::pg_bin() else {
        return;
    };
    let dst = crate::mv::Dst::new(&bin, &[]).await;
    let code = dst.code.clone();
    let probe = Arc::new(FakeProbe::default());
    let https = Arc::new(NoHttps::default());
    let pairs = settings(true);
    let rig = Rig::hooked(&bin, &borrowed(&pairs), dst, |h| {
        let seams = hooks(&probe, &https);
        h.transports = seams.transports;
        h.servers = seams.servers;
    })
    .await;
    let machine: Machine = pair_machine(&rig.w).await;
    machine.agent.forward_to(Arc::new(FlakyWire {
        inner: rig.dst.wire.clone(),
        faults: rig.faults.clone(),
    }));
    let hub = start_hub(&rig.w).await;
    let pw = Pw {
        w: rig.w,
        hub: None,
        machine: Some(machine),
    };
    pw.listed().await;
    let uuid = insert_row(&pw.w, pw.machine().pairing, &code).await;
    let id = uuid.to_string();
    let platform = &pw.w.t.app.platform;
    probe.up(DOMAIN);
    for _ in 0..6 {
        platform.paired_driver_tick().await.unwrap();
        if pw.column(&id, "state").await.as_deref() == Some("waiting_tls") {
            break;
        }
        // The fake machine installs at once.
        pw.machine()
            .agent
            .set_status(InstallState::Ready, None, None);
    }
    for _ in 0..4 {
        platform.paired_driver_tick().await.unwrap();
    }
    assert_eq!(pw.column(&id, "state").await.as_deref(), Some("connected"));

    // The move itself: start, the bundle, the switch and its commit.
    let w = &pw.w;
    async fn view(w: &crate::fx::World, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let method = if body.is_some() { "POST" } else { "GET" };
        crate::paired_home::call(w, &w.maya, method, path, body).await
    }
    let (status, body) = view(w, "/api/v1/admin/move:start", Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut ready = false;
    for _ in 0..1200 {
        let (_, v) = view(w, "/api/v1/admin/move", None).await;
        if v["attempt"]["state"] == "ready" {
            ready = true;
            break;
        }
        assert_ne!(v["attempt"]["state"], "failed", "{v}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready, "the bundle reached the new Wrapt");
    let (status, body) = view(
        w,
        "/api/v1/admin/move:switch",
        Some(json!({"keep_fallback": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let forwarded: Vec<String> = pw
        .machine()
        .agent
        .forwarded
        .lock()
        .unwrap()
        .iter()
        .map(|(p, _)| p.clone())
        .collect();
    for needle in ["/hello", "/claim", "/parts", ":commit"] {
        assert!(
            forwarded.iter().any(|p| p.contains(needle)),
            "{needle} went over the link: {forwarded:?}"
        );
    }
    assert!(
        https.asked.lock().unwrap().is_empty(),
        "the bundle travelled only over the link: {:?}",
        https.asked.lock().unwrap()
    );

    // After the switch the server is Wrapt itself: "Start over" is refused (the route answers
    // `409 move_server_state` for this error), and nothing is removed.
    let refused = pw.w.t.app.platform.move_server_release(uuid).await;
    assert!(
        matches!(
            refused,
            Err(wrapt_app::relocation::servers::ServerError::State(_))
        ),
        "{refused:?}"
    );
    assert!(pw.machine().agent.removals.lock().unwrap().is_empty());
    hub.stop().await;
    pw.machine().task.abort();
}

// ------------------------------------------------------------------ release

#[tokio::test]
async fn start_over_before_the_commit_sends_remove_and_a_refusal_keeps_the_row() {
    let dw = Box::pin(dw()).await;
    let (id, _) = dw.create().await;
    assert_eq!(dw.tick().await, 1);
    let grant = dw.agent().grants.lock().unwrap()[0]["grant"].clone();
    let path = format!("{SERVERS}/{id}:release");

    // The machine refuses the removal: the row stays, with the machine's words.
    dw.agent().refuse_removals(Some("remove_refused"));
    let (status, refused) = dw.pw.call("POST", &path, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["reason"], "move_server_state", "{refused}");
    assert_eq!(dw.state(&id).await, "installing");
    assert_eq!(dw.agent().removals.lock().unwrap().len(), 1);

    // Then it removes: the row is released and the machine is free again.
    dw.agent().refuse_removals(None);
    let (status, released) = dw.pw.call("POST", &path, None).await;
    assert_eq!(status, StatusCode::OK, "{released}");
    assert_eq!(dw.state(&id).await, "released");
    let removals = dw.agent().removals.lock().unwrap().clone();
    assert_eq!(removals.len(), 2, "{removals:?}");
    assert_eq!(removals[1]["install"], grant);
    let reserved: bool = sqlx::query_scalar(
        "SELECT home_reserved_at IS NOT NULL FROM threads.runner_pairing WHERE id = $1",
    )
    .bind(dw.pw.machine().pairing)
    .fetch_one(dw.pw.w.t.test.admin())
    .await
    .unwrap();
    assert!(!reserved);
    // Nothing was sent for a row that never installed.
    let (id2, _) = dw.create().await;
    let (status, _) = dw
        .pw
        .call("POST", &format!("{SERVERS}/{id2}:release"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(dw.agent().removals.lock().unwrap().len(), 2);
    dw.pw.stop().await;
}

/// Whether the machine is reserved as Wrapt's home, and for which server.
async fn reservation(dw: &Dw) -> (bool, Option<Uuid>) {
    sqlx::query_as(
        "SELECT home_reserved_at IS NOT NULL, home_server FROM threads.runner_pairing WHERE id = $1",
    )
    .bind(dw.pw.machine().pairing)
    .fetch_one(dw.pw.w.t.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn start_over_with_a_queued_removal_waits_as_destroying_until_the_machine_says_ready() {
    // OV4g2 review M1: the machine answers a removal before the helper ran it.
    let dw = Box::pin(dw()).await;
    let (id, uuid) = dw.create().await;
    assert_eq!(dw.tick().await, 1);
    assert_eq!(reservation(&dw).await, (true, Some(uuid)));
    dw.agent().set_removal(InstallState::Queued, None);
    let path = format!("{SERVERS}/{id}:release");
    let (status, answered) = dw.pw.call("POST", &path, None).await;
    assert_eq!(status, StatusCode::OK, "{answered}");
    assert_eq!(answered["state"], "destroying", "{answered}");
    assert_eq!(dw.state(&id).await, "destroying");
    assert!(dw.pw.column(&id, "remove_grant").await.is_some());
    // The machine stays protected, and a new install for it is refused with the right words.
    assert_eq!(reservation(&dw).await, (true, Some(uuid)));
    let (status, again) = dw
        .pw
        .call("POST", SERVERS, Some(dw.pw.body("box-home-2")))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{again}");
    assert!(
        again["detail"].to_string().contains("still being removed")
            || again.to_string().contains("still being removed"),
        "{again}"
    );
    // Still running on the machine: nothing changes, however often the driver looks.
    assert_eq!(dw.tick().await, 0);
    assert_eq!(dw.state(&id).await, "destroying");
    assert_eq!(reservation(&dw).await, (true, Some(uuid)));
    // The reconcile job never treats it as a cloud server.
    let (changed, _) = dw
        .pw
        .w
        .t
        .app
        .platform
        .move_servers_reconcile()
        .await
        .unwrap();
    assert_eq!(changed, 0);
    assert_eq!(dw.state(&id).await, "destroying");
    // Done: released, the machine is free.
    dw.agent().set_removal(InstallState::Ready, None);
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.state(&id).await, "released");
    assert_eq!(dw.pw.column(&id, "remove_grant").await, None);
    assert_eq!(reservation(&dw).await, (false, None));
    let (status, second) = dw
        .pw
        .call("POST", SERVERS, Some(dw.pw.body("box-home-2")))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{second}");
    dw.pw.stop().await;
}

#[tokio::test]
async fn a_removal_the_helper_failed_turns_the_destroying_row_failed_and_keeps_the_reservation() {
    let dw = Box::pin(dw()).await;
    let (id, uuid) = dw.create().await;
    assert_eq!(dw.tick().await, 1);
    dw.agent().set_removal(InstallState::Queued, None);
    let (status, answered) = dw
        .pw
        .call("POST", &format!("{SERVERS}/{id}:release"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{answered}");
    dw.agent()
        .set_removal(InstallState::Failed, Some(HomeReason::RemoveRefused));
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.state(&id).await, "failed");
    let words = dw.error(&id).await;
    assert!(words.contains("would not remove Wrapt"), "{words}");
    assert!(words.contains("remove_refused"), "{words}");
    assert_eq!(dw.pw.column(&id, "remove_grant").await, None);
    assert_eq!(
        reservation(&dw).await,
        (true, Some(uuid)),
        "still protected"
    );
    dw.pw.stop().await;
}

#[tokio::test]
async fn a_failed_install_whose_removal_is_queued_keeps_asking_until_the_machine_is_done() {
    let dw = Box::pin(dw()).await;
    let (id, uuid) = dw.create().await;
    assert_eq!(dw.tick().await, 1);
    dw.agent().set_removal(InstallState::Queued, None);
    dw.agent().set_status(
        InstallState::Failed,
        Some(HomeReason::PortsBusy),
        Some("Something else is using port 443."),
    );
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.state(&id).await, "failed");
    assert!(dw.pw.column(&id, "remove_grant").await.is_some());
    assert_eq!(reservation(&dw).await, (true, Some(uuid)));
    assert_eq!(dw.tick().await, 0);
    dw.agent().set_removal(InstallState::Ready, None);
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.state(&id).await, "failed", "the row keeps its words");
    assert_eq!(dw.error(&id).await, "Something else is using port 443.");
    assert_eq!(dw.pw.column(&id, "remove_grant").await, None);
    assert_eq!(reservation(&dw).await, (false, None));
    dw.pw.stop().await;
}

#[tokio::test]
async fn releasing_an_earlier_failed_attempt_never_frees_the_machine_of_a_newer_one() {
    // OV4g2 review M2: A failed and was removed, B started, then A is let go again.
    let dw = Box::pin(dw()).await;
    let (id_a, uuid_a) = dw.create().await;
    assert_eq!(dw.tick().await, 1);
    dw.agent().set_status(
        InstallState::Failed,
        Some(HomeReason::PortsBusy),
        Some("Something else is using port 443."),
    );
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.state(&id_a).await, "failed");
    assert_eq!(reservation(&dw).await, (false, None), "A was removed");
    dw.agent().set_status(InstallState::Queued, None, None);
    let (id_b, uuid_b) = dw.create().await;
    assert_eq!(dw.tick().await, 1);
    assert_eq!(reservation(&dw).await, (true, Some(uuid_b)));
    let (status, released) = dw
        .pw
        .call("POST", &format!("{SERVERS}/{id_a}:release"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{released}");
    assert_eq!(dw.state(&id_a).await, "released");
    let removals = dw.agent().removals.lock().unwrap().clone();
    assert_eq!(
        removals.last().unwrap()["server"],
        uuid_a.to_string(),
        "the grant names A's server"
    );
    assert_eq!(dw.state(&id_b).await, "installing");
    assert_eq!(
        reservation(&dw).await,
        (true, Some(uuid_b)),
        "B is still protected"
    );
    dw.pw.stop().await;
}

// ------------------------------------------------------------------ ended pairings (OV4g3)

/// A source with a machine paired and no channel in this process: the hub does not run here,
/// as in a process that does not hold the machine's link.
async fn without_channel() -> Dw {
    let probe = Arc::new(FakeProbe::default());
    let https = Arc::new(NoHttps::default());
    let mut pw = bare_hooks(&[], true, Some(Arc::new(hooks(&probe, &https)))).await;
    pw.machine = Some(pair_machine(&pw.w).await);
    Dw { pw, probe, https }
}

impl Dw {
    /// A `paired` row of the machine in `state`, with an install grant, that the machine is
    /// reserved for; `removal` is the remove grant of a removal in flight.
    async fn reserved_row(&self, state: &str, removal: bool) -> (String, Uuid) {
        let pairing = self.pw.machine().pairing;
        let id = insert_row(&self.pw.w, pairing, "wsetup_fictional-code-9").await;
        let admin = self.pw.w.t.test.admin();
        sqlx::query(
            "UPDATE relocation.server
                SET state = $2, grant_id = $3, remove_grant = $4 WHERE id = $1",
        )
        .bind(id)
        .bind(state)
        .bind(Uuid::now_v7())
        .bind(removal.then(Uuid::now_v7))
        .execute(admin)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE threads.runner_pairing SET home_reserved_at = now(), home_server = $2
              WHERE id = $1",
        )
        .bind(pairing)
        .bind(id)
        .execute(admin)
        .await
        .unwrap();
        (id.to_string(), id)
    }

    /// The pairing ends: an adoption replaced it.
    async fn end_pairing(&self) {
        sqlx::query("UPDATE threads.runner_pairing SET state = 'replaced' WHERE id = $1")
            .bind(self.pw.machine().pairing)
            .execute(self.pw.w.t.test.admin())
            .await
            .unwrap();
    }

    async fn audits(&self, action: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action = $1")
            .bind(action)
            .fetch_one(self.pw.w.t.test.admin())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn start_over_on_a_row_whose_pairing_ended_releases_it_and_clears_the_reservation() {
    let dw = Box::pin(without_channel()).await;
    let (id, uuid) = dw.reserved_row("installing", false).await;
    assert_eq!(reservation(&dw).await, (true, Some(uuid)));
    dw.end_pairing().await;
    let (status, released) = dw
        .pw
        .call("POST", &format!("{SERVERS}/{id}:release"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{released}");
    assert_eq!(dw.state(&id).await, "released");
    assert_eq!(reservation(&dw).await, (false, None));
    assert_eq!(dw.audits("threads.runner_home_cleared").await, 1);
    dw.pw.stop().await;
}

#[tokio::test]
async fn a_destroying_row_whose_pairing_ended_is_released_by_a_tick_without_the_channel() {
    let dw = Box::pin(without_channel()).await;
    let (id, uuid) = dw.reserved_row("destroying", true).await;
    dw.end_pairing().await;
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.state(&id).await, "released");
    assert_eq!(dw.pw.column(&id, "remove_grant").await, None);
    assert_eq!(reservation(&dw).await, (false, None));
    assert_eq!(dw.audits("move.server_released").await, 1);
    // Nothing is left to do, and nothing is audited twice.
    assert_eq!(dw.tick().await, 0);
    assert_eq!(dw.audits("move.server_released").await, 1);
    assert_eq!(dw.audits("threads.runner_home_cleared").await, 1);
    let _ = uuid;
    dw.pw.stop().await;
}

#[tokio::test]
async fn a_removing_row_whose_pairing_is_confirmed_elsewhere_is_left_alone() {
    let dw = Box::pin(without_channel()).await;
    let (id, uuid) = dw.reserved_row("destroying", true).await;
    assert_eq!(dw.tick().await, 0);
    assert_eq!(dw.state(&id).await, "destroying");
    assert!(dw.pw.column(&id, "remove_grant").await.is_some());
    assert_eq!(reservation(&dw).await, (true, Some(uuid)));
    assert_eq!(dw.audits("move.server_released").await, 0);
    dw.pw.stop().await;
}

#[tokio::test]
async fn a_release_naming_a_server_that_is_not_this_instances_row_is_404_and_clears_nothing() {
    let dw = Box::pin(without_channel()).await;
    // The inherited home: reserved for a server this instance has no row for.
    let elsewhere = Uuid::now_v7();
    sqlx::query(
        "UPDATE threads.runner_pairing SET home_reserved_at = now(), home_server = $2
          WHERE id = $1",
    )
    .bind(dw.pw.machine().pairing)
    .bind(elsewhere)
    .execute(dw.pw.w.t.test.admin())
    .await
    .unwrap();
    dw.end_pairing().await;
    let (status, answer) = dw
        .pw
        .call("POST", &format!("{SERVERS}/{elsewhere}:release"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    assert_eq!(reservation(&dw).await, (true, Some(elsewhere)));
    assert_eq!(dw.audits("threads.runner_home_cleared").await, 0);
    dw.pw.stop().await;
}

#[tokio::test]
async fn a_failed_row_released_while_its_machine_is_away_keeps_the_reservation_until_the_pairing_ends()
 {
    // OV4g3 review M2.
    let dw = Box::pin(without_channel()).await;
    let (id, uuid) = dw.reserved_row("failed", false).await;
    let (status, released) = dw
        .pw
        .call("POST", &format!("{SERVERS}/{id}:release"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{released}");
    assert_eq!(dw.state(&id).await, "released");
    assert_eq!(
        reservation(&dw).await,
        (true, Some(uuid)),
        "the machine keeps its protection"
    );
    // The pairing is still confirmed: a tick keeps the reservation.
    assert_eq!(dw.tick().await, 0);
    assert_eq!(reservation(&dw).await, (true, Some(uuid)));
    assert_eq!(dw.audits("threads.runner_home_cleared").await, 0);
    // The pairing ends; a tick in a process without the channel clears it, once.
    dw.end_pairing().await;
    assert_eq!(dw.tick().await, 1);
    assert_eq!(reservation(&dw).await, (false, None));
    assert_eq!(dw.audits("threads.runner_home_cleared").await, 1);
    assert_eq!(dw.tick().await, 0);
    assert_eq!(dw.audits("threads.runner_home_cleared").await, 1);
    dw.pw.stop().await;
}

// ------------------------------------------------------------------ after the switch

#[tokio::test]
async fn the_moved_servers_commit_retry_goes_over_https_with_the_trust_of_the_rows_address() {
    use wrapt_relocation::client::HttpTransports;
    let target = crate::tgt::Target::new().await;
    // A home network server answers with its own certificate on a private address.
    let origin = crate::home_network::serve_self_signed(&target).await;
    let request = || move_hello("/api/move/v1/status");
    let get = |mut r: WireRequest| {
        r.method = "GET".to_owned();
        r.body = bytes::Bytes::new();
        r
    };
    let https = HttpTransports::default();
    let link = https
        .transport_via(&origin, Via::Link)
        .expect("a transport for a link attempt");
    let answer = link
        .send(get(request()))
        .await
        .expect("trusted by its address kind");
    assert_eq!(answer.status, 200);
    // Without the link's trust the same certificate is refused.
    let plain = https.transport_via(&origin, Via::Https).unwrap();
    assert!(plain.send(get(request())).await.is_err());
}

// ------------------------------------------------------------------ one grant per request

use std::sync::atomic::Ordering;

/// Ticks (bounded) until the row's `column` is `want`; the channel may be down for a moment after
/// a cut.
async fn tick_until_column(dw: &Dw, id: &str, column: &str, want: &str) {
    for _ in 0..400 {
        if dw.pw.column(id, column).await.as_deref() == Some(want) {
            return;
        }
        dw.tick().await;
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("{column} never became {want}");
}

fn grant_ids(dw: &Dw) -> Vec<String> {
    dw.agent()
        .grants
        .lock()
        .unwrap()
        .iter()
        .map(|g| g["grant"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_lost_answer_to_an_accepted_grant_is_found_by_its_status_and_no_second_grant_is_made() {
    let dw = Box::pin(dw()).await;
    let (id, _) = dw.create().await;
    dw.agent().cut_after_record.store(1, Ordering::SeqCst);
    // The machine records the grant, then the link drops before the answer.
    assert_eq!(dw.tick().await, 0);
    assert_eq!(dw.state(&id).await, "installing");
    let recorded = grant_ids(&dw);
    assert_eq!(recorded.len(), 1);
    assert_eq!(
        dw.pw.column(&id, "grant_id").await.as_deref(),
        Some(recorded[0].as_str())
    );
    // The next ticks find the install by its status and the row walks on.
    dw.agent().set_status(InstallState::Pulling, None, None);
    tick_until_column(&dw, &id, "install_step", "pulling").await;
    dw.agent().set_status(InstallState::Ready, None, None);
    tick_until_column(&dw, &id, "state", "waiting_tls").await;
    assert_eq!(
        grant_ids(&dw),
        recorded,
        "exactly one grant ever reached the machine"
    );
    dw.pw.stop().await;
}

#[tokio::test]
async fn a_grant_that_never_arrived_is_sent_again_with_the_same_id_and_accepted_once() {
    let dw = Box::pin(dw()).await;
    let (id, _) = dw.create().await;
    dw.agent().cut_before_record.store(1, Ordering::SeqCst);
    assert_eq!(dw.tick().await, 0);
    // While the machine does not answer the row stays `installing`: no new grant, no failure.
    assert_eq!(dw.state(&id).await, "installing");
    assert!(grant_ids(&dw).is_empty());
    let chosen = dw
        .pw
        .column(&id, "grant_id")
        .await
        .expect("the grant id is on the row");
    tick_until_column(&dw, &id, "install_step", "queued").await;
    for _ in 0..20 {
        if !grant_ids(&dw).is_empty() {
            break;
        }
        dw.tick().await;
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        grant_ids(&dw),
        vec![chosen.clone()],
        "the same grant, sent again"
    );
    for _ in 0..5 {
        dw.tick().await;
    }
    assert_eq!(grant_ids(&dw), vec![chosen]);
    assert_eq!(dw.state(&id).await, "installing");
    dw.pw.stop().await;
}

#[tokio::test]
async fn a_grant_that_never_arrived_and_ran_out_is_refused_and_the_row_fails_with_words() {
    let dw = Box::pin(dw()).await;
    let before = snapshot(&dw.pw).await;
    let clock = dw.pw.w.t.clock.clone();
    dw.agent().set_clock(Arc::new(move || {
        use wrapt_core::time::Clock as _;
        clock.now().as_jiff().as_second()
    }));
    let (id, _) = dw.create().await;
    dw.agent().cut_before_record.store(1, Ordering::SeqCst);
    assert_eq!(dw.tick().await, 0);
    assert_eq!(dw.state(&id).await, "installing");
    // Past the grant's ten minutes and the clock skew the machine allows.
    dw.pw
        .w
        .t
        .clock
        .advance(jiff::SignedDuration::from_secs(1000));
    tick_until_column(&dw, &id, "state", "failed").await;
    let words = dw.error(&id).await;
    assert!(words.contains("in time"), "{words}");
    assert!(
        grant_ids(&dw).is_empty(),
        "the machine never accepted a grant"
    );
    assert_untouched(&dw.pw, &before).await;
    dw.pw.stop().await;
}

#[tokio::test]
async fn an_unreachable_machine_leaves_an_installing_row_alone() {
    let probe = Arc::new(FakeProbe::default());
    let https = Arc::new(NoHttps::default());
    let mut pw = bare_hooks(&[], true, Some(Arc::new(hooks(&probe, &https)))).await;
    pw.machine = Some(pair_machine(&pw.w).await);
    let uuid = insert_row(&pw.w, pw.machine().pairing, "wsetup_fictional-code-3").await;
    let grant = Uuid::now_v7();
    let servers = pw.w.t.app.platform.move_servers();
    servers
        .set_state(
            uuid,
            &[wrapt_relocation_api::ServerState::Requested],
            wrapt_relocation_api::ServerState::Installing,
            &wrapt_relocation::servers::store::Change {
                grant_id: Some(grant),
                install_step: Some("queued"),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    // No channel in this process: the machine may hold a running install, so nothing happens.
    pw.w.t.clock.advance(jiff::SignedDuration::from_secs(3000));
    assert_eq!(pw.w.t.app.platform.paired_driver_tick().await.unwrap(), 0);
    let id = uuid.to_string();
    assert_eq!(pw.column(&id, "state").await.as_deref(), Some("installing"));
    assert_eq!(pw.column(&id, "grant_id").await, Some(grant.to_string()));
    assert!(pw.machine().agent.grants.lock().unwrap().is_empty());
    pw.stop().await;
}

// ------------------------------------------------------------------ OV4g4: residuals

impl Dw {
    /// Another process holds the machine's link: Wrapt recorded it as connected there, and no
    /// hub runs here.
    async fn connected_elsewhere(&self) {
        sqlx::query("UPDATE threads.runner_pairing SET link_state = 'connected' WHERE id = $1")
            .bind(self.pw.machine().pairing)
            .execute(self.pw.w.t.test.admin())
            .await
            .unwrap();
    }

    /// The hub starts in this process: the channel is here. The pairing already says
    /// `connected` (another process), so the list answers `other_process` until this process's
    /// link is up; wait for the machine's own answer over it before the driver ticks.
    async fn channel_here(&mut self) {
        let asked = self.agent().capability_questions();
        self.pw.hub = Some(start_hub(&self.pw.w).await);
        for _ in 0..400 {
            let machine = self.pw.listed().await;
            if machine["reason"] != "other_process" && self.agent().capability_questions() > asked {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the machine never answered over this process's link");
    }

    async fn start_over(&self, id: &str) -> (StatusCode, Value) {
        self.pw
            .call("POST", &format!("{SERVERS}/{id}:release"), None)
            .await
    }

    async fn removals(&self) -> usize {
        self.agent().removals.lock().unwrap().len()
    }
}

#[tokio::test]
async fn start_over_with_the_link_in_another_process_is_deferred_and_the_driver_sends_one_removal()
{
    let mut dw = Box::pin(without_channel()).await;
    let (id, uuid) = dw.reserved_row("waiting_tls", false).await;
    dw.connected_elsewhere().await;
    let (status, answered) = dw.start_over(&id).await;
    assert_eq!(status, StatusCode::OK, "{answered}");
    assert_eq!(answered["state"], "destroying", "{answered}");
    assert_eq!(dw.state(&id).await, "destroying");
    assert_eq!(dw.pw.column(&id, "remove_grant").await, None);
    assert_eq!(dw.removals().await, 0);
    assert_eq!(reservation(&dw).await, (true, Some(uuid)));
    // A second "Start over" answers the same row and sends nothing.
    let (status, again) = dw.start_over(&id).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["state"], "destroying", "{again}");
    assert_eq!(dw.removals().await, 0);
    // A process without the channel sends nothing (the machine's link is another process's).
    assert_eq!(dw.tick().await, 0);
    assert_eq!(dw.removals().await, 0);
    assert_eq!(dw.state(&id).await, "destroying");
    // The channel is here: one removal; the machine says ready.
    dw.channel_here().await;
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.removals().await, 1);
    assert_eq!(dw.state(&id).await, "released");
    assert_eq!(dw.pw.column(&id, "remove_grant").await, None);
    assert_eq!(reservation(&dw).await, (false, None));
    assert_eq!(dw.audits("move.server_released").await, 1);
    assert_eq!(dw.audits("threads.runner_home_cleared").await, 1);
    assert_eq!(dw.tick().await, 0);
    assert_eq!(dw.removals().await, 1);
    assert_eq!(dw.audits("move.server_released").await, 1);
    dw.pw.stop().await;
}

#[tokio::test]
async fn a_deferred_start_over_the_machine_answers_queued_waits_and_a_later_ready_releases_it() {
    let mut dw = Box::pin(without_channel()).await;
    let (id, uuid) = dw.reserved_row("installing", false).await;
    dw.connected_elsewhere().await;
    let (status, answered) = dw.start_over(&id).await;
    assert_eq!(status, StatusCode::OK, "{answered}");
    dw.agent().set_removal(InstallState::Queued, None);
    dw.channel_here().await;
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.removals().await, 1);
    assert_eq!(dw.state(&id).await, "destroying");
    assert!(dw.pw.column(&id, "remove_grant").await.is_some());
    assert_eq!(reservation(&dw).await, (true, Some(uuid)));
    assert_eq!(dw.audits("move.server_released").await, 0);
    // Still queued: nothing changes, nothing more is sent.
    assert_eq!(dw.tick().await, 0);
    assert_eq!(dw.removals().await, 1);
    dw.agent().set_removal(InstallState::Ready, None);
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.state(&id).await, "released");
    assert_eq!(dw.pw.column(&id, "remove_grant").await, None);
    assert_eq!(reservation(&dw).await, (false, None));
    assert_eq!(dw.audits("move.server_released").await, 1);
    assert_eq!(dw.removals().await, 1);
    dw.pw.stop().await;
}

#[tokio::test]
async fn a_deferred_start_over_the_machine_refuses_ends_failed_with_words_and_keeps_the_reservation()
 {
    let mut dw = Box::pin(without_channel()).await;
    let (id, uuid) = dw.reserved_row("waiting_tls", false).await;
    dw.connected_elsewhere().await;
    let (status, _) = dw.start_over(&id).await;
    assert_eq!(status, StatusCode::OK);
    dw.agent().refuse_removals(Some("remove_refused"));
    dw.channel_here().await;
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.state(&id).await, "failed");
    assert_eq!(
        dw.error(&id).await,
        "The machine would not remove Wrapt (remove_refused). Try again, or remove it on the machine."
    );
    assert_eq!(reservation(&dw).await, (true, Some(uuid)));
    assert_eq!(dw.audits("move.server_released").await, 0);
    // A failed row is not asked again.
    assert_eq!(dw.tick().await, 0);
    assert_eq!(dw.removals().await, 1);
    dw.pw.stop().await;
}

#[tokio::test]
async fn start_over_when_the_pairing_is_not_connected_anywhere_keeps_todays_error_and_the_row() {
    let dw = Box::pin(without_channel()).await;
    let (id, uuid) = dw.reserved_row("waiting_tls", false).await;
    let (status, refused) = dw.start_over(&id).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert!(refused.to_string().contains("not connected"), "{refused}");
    assert_eq!(dw.state(&id).await, "waiting_tls");
    assert_eq!(dw.pw.column(&id, "remove_grant").await, None);
    assert_eq!(reservation(&dw).await, (true, Some(uuid)));
    assert_eq!(dw.removals().await, 0);
    dw.pw.stop().await;
}

#[tokio::test]
async fn a_deferred_start_over_whose_pairing_ends_before_any_removal_is_released_by_any_process() {
    // Review M3: queued, then an adoption ends the pairing; no process holds a channel.
    let dw = Box::pin(without_channel()).await;
    let (id, uuid) = dw.reserved_row("waiting_tls", false).await;
    dw.connected_elsewhere().await;
    let (status, _) = dw.start_over(&id).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(dw.state(&id).await, "destroying");
    assert_eq!(reservation(&dw).await, (true, Some(uuid)));
    dw.end_pairing().await;
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.state(&id).await, "released");
    assert_eq!(reservation(&dw).await, (false, None));
    assert_eq!(dw.audits("move.server_released").await, 1);
    assert_eq!(dw.audits("threads.runner_home_cleared").await, 1);
    assert_eq!(dw.tick().await, 0);
    assert_eq!(dw.audits("move.server_released").await, 1);
    assert_eq!(dw.removals().await, 0);
    dw.pw.stop().await;
}

#[tokio::test]
async fn a_destroying_row_without_an_install_grant_is_released_directly() {
    let dw = Box::pin(without_channel()).await;
    let (id, _) = dw.reserved_row("destroying", false).await;
    sqlx::query("UPDATE relocation.server SET grant_id = NULL WHERE id = $1")
        .bind(id.parse::<Uuid>().unwrap())
        .execute(dw.pw.w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.state(&id).await, "released");
    assert_eq!(dw.audits("move.server_released").await, 1);
    assert_eq!(dw.removals().await, 0);
    dw.pw.stop().await;
}

/// A released row of the machine, reserved for it, as a failed row released while the machine
/// was away leaves it.
async fn released_row(dw: &Dw) -> (String, Uuid) {
    let (id, uuid) = dw.reserved_row("failed", false).await;
    let (status, released) = dw.start_over(&id).await;
    assert_eq!(status, StatusCode::OK, "{released}");
    assert_eq!(dw.state(&id).await, "released");
    assert_eq!(reservation(dw).await, (true, Some(uuid)));
    (id, uuid)
}

#[tokio::test]
async fn a_released_row_whose_machine_is_reachable_again_gets_one_removal_and_its_reservation_cleared()
 {
    let mut dw = Box::pin(without_channel()).await;
    let (id, uuid) = released_row(&dw).await;
    // Without the channel here nothing is sent.
    assert_eq!(dw.tick().await, 0);
    assert_eq!(dw.removals().await, 0);
    dw.channel_here().await;
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.removals().await, 1);
    let removal = dw.agent().removals.lock().unwrap()[0].clone();
    assert_eq!(removal["server"], uuid.to_string());
    assert_eq!(reservation(&dw).await, (false, None));
    assert_eq!(dw.audits("threads.runner_home_cleared").await, 1);
    assert_eq!(dw.state(&id).await, "released");
    assert_eq!(dw.tick().await, 0);
    assert_eq!(dw.removals().await, 1);
    assert_eq!(dw.audits("threads.runner_home_cleared").await, 1);
    dw.pw.stop().await;
}

#[tokio::test]
async fn a_released_row_whose_removal_is_queued_notes_the_grant_and_is_followed_to_the_clear() {
    let mut dw = Box::pin(without_channel()).await;
    let (id, uuid) = released_row(&dw).await;
    dw.agent().set_removal(InstallState::Queued, None);
    dw.channel_here().await;
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.removals().await, 1);
    assert!(dw.pw.column(&id, "remove_grant").await.is_some());
    assert_eq!(reservation(&dw).await, (true, Some(uuid)));
    assert_eq!(dw.audits("threads.runner_home_cleared").await, 0);
    dw.agent().set_removal(InstallState::Ready, None);
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.state(&id).await, "released");
    assert_eq!(dw.pw.column(&id, "remove_grant").await, None);
    assert_eq!(reservation(&dw).await, (false, None));
    assert_eq!(dw.audits("threads.runner_home_cleared").await, 1);
    assert_eq!(dw.removals().await, 1);
    dw.pw.stop().await;
}

#[tokio::test]
async fn a_released_row_whose_removal_is_refused_keeps_the_reservation_records_the_words_and_is_never_asked_again()
 {
    let mut dw = Box::pin(without_channel()).await;
    let (id, uuid) = released_row(&dw).await;
    dw.agent().refuse_removals(Some("remove_refused"));
    dw.channel_here().await;
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.removals().await, 1);
    assert_eq!(reservation(&dw).await, (true, Some(uuid)));
    assert!(
        dw.error(&id).await.contains("remove_refused"),
        "{}",
        dw.error(&id).await
    );
    let refused = dw.audits("threads.runner_home_refused").await;
    let grants = dw.audits("threads.runner_home_grant").await;
    for _ in 0..3 {
        assert_eq!(dw.tick().await, 0);
    }
    assert_eq!(dw.removals().await, 1);
    assert_eq!(dw.audits("threads.runner_home_refused").await, refused);
    assert_eq!(dw.audits("threads.runner_home_grant").await, grants);
    assert_eq!(dw.audits("threads.runner_home_cleared").await, 0);
    assert_eq!(dw.state(&id).await, "released");
    dw.pw.stop().await;
}

#[tokio::test]
async fn a_released_row_is_not_asked_when_the_reservation_names_another_server_or_none() {
    let mut dw = Box::pin(without_channel()).await;
    let (id, uuid) = released_row(&dw).await;
    dw.channel_here().await;
    let other = Uuid::now_v7();
    sqlx::query("UPDATE threads.runner_pairing SET home_server = $2 WHERE id = $1")
        .bind(dw.pw.machine().pairing)
        .bind(other)
        .execute(dw.pw.w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(dw.tick().await, 0);
    assert_eq!(dw.removals().await, 0);
    assert_eq!(reservation(&dw).await, (true, Some(other)));
    sqlx::query(
        "UPDATE threads.runner_pairing SET home_server = NULL, home_reserved_at = NULL WHERE id = $1",
    )
    .bind(dw.pw.machine().pairing)
    .execute(dw.pw.w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(dw.tick().await, 0);
    assert_eq!(dw.removals().await, 0);
    assert_eq!(reservation(&dw).await, (false, None));
    assert_eq!(dw.state(&id).await, "released");
    let _ = uuid;
    dw.pw.stop().await;
}

#[tokio::test]
async fn a_released_row_is_not_asked_in_a_mode_other_than_normal() {
    let mut dw = Box::pin(without_channel()).await;
    let (_, uuid) = released_row(&dw).await;
    dw.channel_here().await;
    let platform = &dw.pw.w.t.app.platform;
    sqlx::query("UPDATE relocation.instance SET mode = 'moving'")
        .execute(dw.pw.w.t.test.admin())
        .await
        .unwrap();
    platform.mode.refresh().await.unwrap();
    assert_eq!(platform.mode.mode(), Mode::Moving);
    assert_eq!(dw.tick().await, 0);
    assert_eq!(dw.removals().await, 0);
    assert_eq!(reservation(&dw).await, (true, Some(uuid)));
    sqlx::query("UPDATE relocation.instance SET mode = 'normal'")
        .execute(dw.pw.w.t.test.admin())
        .await
        .unwrap();
    platform.mode.refresh().await.unwrap();
    assert_eq!(dw.tick().await, 1);
    assert_eq!(dw.removals().await, 1);
    assert_eq!(reservation(&dw).await, (false, None));
    dw.pw.stop().await;
}
