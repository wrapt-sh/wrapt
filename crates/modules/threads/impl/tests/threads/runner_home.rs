//! OV4g2 T2: Wrapt's side of a paired machine as a home. The
//! machine is a real link end over loopback (the end of `runner_link_hub`) whose `/agent`
//! stream is served by a fake agent that verifies every grant with the pinned Wrapt key.
//!
//! Every wait is a bounded loop; nothing asserts a duration.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_integrations_api::{CallCtx, CloudServers};
use wrapt_runner_link::agent::{
    AgentHandler, AgentRequest, AgentResponse, GrantContext, GrantOp, HomeCapability, HomeGrant,
    HomeReason, InstallState, InstallStatus, ROUTE_HOME, ROUTE_HOME_INSTALLS, ROUTE_HOME_REMOVALS,
    SignedGrant, install_status_path, serve_agent, verify_grant,
};
use wrapt_runner_link::{OpenError, PeerKey, RunnerLink, StreamKind};
use wrapt_threads_api::{
    HomeAgentRequest, HomeInstallInput, HomeInstallOutcome, HomeRemoveOutcome, LeftHome,
    ThreadsError,
};

use super::runner_cloud_destroy::destroy;
use super::runner_link_hub::{
    MachineEnd, Started, World, await_state, dials_api, link_key_of, point_at, until, wrapt_peer,
};
use super::runner_pairing::{audit_rows, meta};
use super::runner_pairing_guard::{
    Pairing, confirm, confirmed, paired, paired_with, pairing_state,
};
use super::support::cloud::FakeCloud;
use super::support::http::Api;
use super::support::*;

const SERVER_REPO: &str = "registry.example/wrapt/server";
const WEB_REPO: &str = "registry.example/wrapt/web";
const SETUP_HASH: &str = "c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00";

// --- the fake agent --------------------------------------------------------------------------

/// What the machine saw, and what it answers.
struct FakeAgent {
    wrapt: PeerKey,
    pairing: String,
    fingerprint: String,
    now: i64,
    capability: Mutex<HomeCapability>,
    /// Refuses the next installs with this code (409).
    refuse_install: Mutex<Option<&'static str>>,
    /// Refuses removals with this code (409).
    refuse_remove: Mutex<Option<&'static str>>,
    /// What the machine says of a removal it accepted (the post's answer and the status).
    removal_state: Mutex<InstallState>,
    /// The code of a `failed` removal.
    removal_reason: Mutex<Option<HomeReason>>,
    /// The machine does not know a removal grant (a 404 on its status).
    removal_lost: Mutex<bool>,
    /// `(method, path)` of every request.
    seen: Mutex<Vec<(String, String)>>,
    installs: Mutex<Vec<HomeGrant>>,
    removals: Mutex<Vec<HomeGrant>>,
    /// The raw bodies of the grants, to prove no secret travels in them.
    raw: Mutex<Vec<String>>,
    /// What the cloud firewall's extra ports were when an install arrived.
    watch: Option<(Arc<FakeCloud>, String)>,
    ports_at_install: Mutex<Vec<Vec<u16>>>,
}

impl FakeAgent {
    fn new(p: &Pairing, wrapt: PeerKey, now: i64) -> Arc<Self> {
        Arc::new(Self {
            wrapt,
            pairing: p.id.to_string(),
            fingerprint: p.fingerprint(),
            now,
            capability: Mutex::new(HomeCapability::Available {
                fingerprint: p.fingerprint(),
                os: "ubuntu-24.04".to_owned(),
                kind: "docker".to_owned(),
            }),
            refuse_install: Mutex::new(None),
            refuse_remove: Mutex::new(None),
            removal_state: Mutex::new(InstallState::Ready),
            removal_reason: Mutex::new(None),
            removal_lost: Mutex::new(false),
            seen: Mutex::new(Vec::new()),
            installs: Mutex::new(Vec::new()),
            removals: Mutex::new(Vec::new()),
            raw: Mutex::new(Vec::new()),
            watch: None,
            ports_at_install: Mutex::new(Vec::new()),
        })
    }

    fn watching(
        p: &Pairing,
        wrapt: PeerKey,
        now: i64,
        cloud: Arc<FakeCloud>,
        tag: &str,
    ) -> Arc<Self> {
        let mut me = Arc::try_unwrap(Self::new(p, wrapt, now)).ok().unwrap();
        me.watch = Some((cloud, tag.to_owned()));
        Arc::new(me)
    }

    fn removal_status(&self, grant: &str) -> InstallStatus {
        InstallStatus {
            grant: grant.to_owned(),
            state: *self.removal_state.lock().unwrap(),
            reason: *self.removal_reason.lock().unwrap(),
            message: None,
        }
    }

    fn answer(&self, request: &AgentRequest) -> AgentResponse {
        let route = request.route();
        if request.method.as_str() == "GET" && route == ROUTE_HOME {
            return AgentResponse::json(200, &*self.capability.lock().unwrap());
        }
        if let Some(grant) = wrapt_runner_link::agent::parse_install_status_path(route) {
            if self
                .removals
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.grant == grant)
            {
                if *self.removal_lost.lock().unwrap() {
                    return AgentResponse::status(404);
                }
                return AgentResponse::json(200, &self.removal_status(grant));
            }
            return AgentResponse::json(
                200,
                &InstallStatus {
                    grant: grant.to_owned(),
                    state: InstallState::Pulling,
                    reason: None,
                    message: Some("Pulling the images.".to_owned()),
                },
            );
        }
        let removal = route == ROUTE_HOME_REMOVALS;
        if request.method.as_str() == "POST" && (route == ROUTE_HOME_INSTALLS || removal) {
            let signed: SignedGrant = match serde_json::from_slice(&request.body) {
                Ok(signed) => signed,
                Err(_) => return reason(400, HomeReason::GrantInvalid.as_str()),
            };
            self.raw.lock().unwrap().push(signed.grant.clone());
            let ctx = GrantContext {
                wrapt_key: &self.wrapt,
                pairing: &self.pairing,
                fingerprint: &self.fingerprint,
                now: self.now,
                server_repository: SERVER_REPO,
                web_repository: WEB_REPO,
            };
            let grant = match verify_grant(&signed, &ctx, |_| false) {
                Ok(grant) => grant,
                Err(code) => return reason(403, code.as_str()),
            };
            if removal {
                if let Some(code) = *self.refuse_remove.lock().unwrap() {
                    return reason(409, code);
                }
                assert_eq!(grant.op, GrantOp::Remove);
                self.removals.lock().unwrap().push(grant.clone());
                return AgentResponse::json(200, &self.removal_status(&grant.grant));
            }
            if let Some(code) = *self.refuse_install.lock().unwrap() {
                return reason(409, code);
            }
            assert_eq!(grant.op, GrantOp::Install);
            if let Some((cloud, tag)) = &self.watch {
                self.ports_at_install
                    .lock()
                    .unwrap()
                    .push(cloud.open_ports(tag));
            }
            self.installs.lock().unwrap().push(grant.clone());
            return AgentResponse::json(
                200,
                &InstallStatus {
                    grant: grant.grant,
                    state: InstallState::Queued,
                    reason: None,
                    message: None,
                },
            );
        }
        AgentResponse::status(404)
    }
}

fn reason(status: u16, code: &str) -> AgentResponse {
    AgentResponse::json(status, &json!({"reason": code}))
}

#[async_trait::async_trait]
impl AgentHandler for FakeAgent {
    async fn handle(&self, request: AgentRequest) -> AgentResponse {
        self.seen
            .lock()
            .unwrap()
            .push((request.method.to_string(), request.path.clone()));
        self.answer(&request)
    }
}

// --- one paired machine with a live link -----------------------------------------------------

struct Home {
    api: Api,
    world: World,
    p: Pairing,
    end: MachineEnd,
    link: RunnerLink,
    agent: Arc<FakeAgent>,
    _hub: Started,
}

impl Home {
    fn fx(&self) -> &Fx {
        &self.api.fx
    }

    fn admin_cx(&self) -> wrapt_core::Ctx {
        self.fx().cx(admin(1))
    }

    /// Serves another `/agent` stream with `agent` on the same link.
    async fn serve(&self, agent: Arc<FakeAgent>) {
        serve_on(&self.link, agent).await;
    }

    /// Waits until this process holds a live channel and the machine answers.
    async fn ready(&self) {
        let (fx, id) = (self.fx(), self.p.id);
        until("the agent channel", || async {
            fx.service
                .home_agent_request(&fx.system_cx(), id, get(ROUTE_HOME))
                .await
                .ok()
                .map(|_| ())
        })
        .await;
    }

    async fn install(&self, server: Uuid) -> Result<HomeInstallOutcome, ThreadsError> {
        self.fx()
            .service
            .home_install(&self.admin_cx(), input(&self.p, server))
            .await
    }
}

async fn serve_on(link: &RunnerLink, agent: Arc<FakeAgent>) {
    let stream = link
        .open(StreamKind::Agent)
        .await
        .expect("the agent stream opens");
    tokio::spawn(async move {
        let _ = serve_agent(stream, agent).await;
    });
}

fn get(path: &str) -> HomeAgentRequest {
    HomeAgentRequest {
        method: "GET".to_owned(),
        path: path.to_owned(),
        headers: Vec::new(),
        body: Vec::new(),
    }
}

/// A grant id made at the fixture clock's start (the agent checks the grant's window against it).
fn grant_at_fixture_time() -> Uuid {
    let start: jiff::Timestamp = "2026-10-20T13:06:11Z".parse().unwrap();
    Uuid::new_v7(uuid::Timestamp::from_unix(
        uuid::NoContext,
        u64::try_from(start.as_second()).unwrap(),
        0,
    ))
}

fn input(p: &Pairing, server: Uuid) -> HomeInstallInput {
    HomeInstallInput {
        pairing: p.id,
        fingerprint_seen: p.fingerprint(),
        server,
        grant: grant_at_fixture_time(),
        server_image: format!("{SERVER_REPO}@sha256:{}", "a".repeat(64)),
        web_image: format!("{WEB_REPO}@sha256:{}", "b".repeat(64)),
        tag: "wrapt-home-1".to_owned(),
        domain: "wrapt.home.example".to_owned(),
        files_domain: Some("files.wrapt.home.example".to_owned()),
        home_network: false,
        setup_token_sha256: SETUP_HASH.to_owned(),
    }
}

struct Options {
    hub: &'static [u16],
    runner: &'static [u16],
    confirm: bool,
    serve: bool,
}

const V3: Options = Options {
    hub: &[1, 2, 3],
    runner: &[1, 2, 3],
    confirm: true,
    serve: true,
};

async fn start(options: Options) -> Home {
    let api = dials_api().await;
    start_on(api, options).await
}

async fn start_on(api: Api, options: Options) -> Home {
    let fx = &api.fx;
    let p = if options.confirm {
        confirmed(&api).await
    } else {
        paired(&api).await
    };
    let wrapt = wrapt_peer(fx).await;
    let end = MachineEnd::start(link_key_of(p.key()), wrapt.clone(), p.id, options.runner).await;
    point_at(fx, p.id, end.addr).await;
    let world = World::new().await;
    let hub = world.hub(fx, options.hub).await;
    let (link, _state) = end.next_link().await;
    let now = fx.now().as_jiff().as_second();
    let agent = FakeAgent::new(&p, wrapt, now);
    if options.serve && options.runner.contains(&3) && options.hub.contains(&3) {
        serve_on(&link, agent.clone()).await;
    }
    let home = Home {
        api,
        world,
        p,
        end,
        link,
        agent,
        _hub: hub,
    };
    if options.serve && options.runner.contains(&3) && options.hub.contains(&3) {
        home.ready().await;
    }
    home
}

// --- D1: the policy and the channels -----------------------------------------------------------

#[tokio::test]
async fn home_a_pending_pairing_cannot_open_the_agent_stream() {
    let h = start(Options {
        confirm: false,
        serve: false,
        ..V3
    })
    .await;
    assert!(matches!(
        h.link.open(StreamKind::Agent).await,
        Err(OpenError::Forbidden)
    ));
    // And no channel exists for it.
    let error = h
        .fx()
        .service
        .home_agent_request(&h.fx().system_cx(), h.p.id, get(ROUTE_HOME))
        .await
        .unwrap_err();
    assert!(
        matches!(error, ThreadsError::MachineUnreachable),
        "{error:?}"
    );
    h.world.stop().await;
}

#[tokio::test]
async fn home_a_confirmed_version_3_link_reaches_the_agent() {
    let h = start(V3).await;
    let answer = h
        .fx()
        .service
        .home_agent_request(&h.fx().system_cx(), h.p.id, get(ROUTE_HOME))
        .await
        .unwrap();
    assert_eq!(answer.status, 200);
    let capability: HomeCapability = serde_json::from_slice(&answer.body).unwrap();
    assert!(matches!(capability, HomeCapability::Available { .. }));
    assert!(
        h.agent
            .seen
            .lock()
            .unwrap()
            .contains(&("GET".to_owned(), ROUTE_HOME.to_owned()))
    );
    h.world.stop().await;
}

#[tokio::test]
async fn home_a_version_2_link_has_no_agent_channel() {
    let h = start(Options {
        hub: &[1, 2],
        serve: false,
        ..V3
    })
    .await;
    // The runner's own end refuses to open it on a version 2 link, so Wrapt has no channel.
    assert!(h.link.open(StreamKind::Agent).await.is_err());
    let error = h
        .fx()
        .service
        .home_agent_request(&h.fx().system_cx(), h.p.id, get(ROUTE_HOME))
        .await
        .unwrap_err();
    assert!(
        matches!(error, ThreadsError::MachineUnreachable),
        "{error:?}"
    );
    h.world.stop().await;
}

#[tokio::test]
async fn home_a_second_agent_stream_replaces_the_first() {
    let h = start(V3).await;
    let second = FakeAgent::new(&h.p, wrapt_peer(h.fx()).await, h.agent.now);
    h.serve(second.clone()).await;
    let (fx, id) = (h.fx(), h.p.id);
    // Requests reach the newer agent from some point on.
    until("the second agent answers", || async {
        fx.service
            .home_agent_request(&fx.system_cx(), id, get(ROUTE_HOME))
            .await
            .ok()?;
        (!second.seen.lock().unwrap().is_empty()).then_some(())
    })
    .await;
    let first_before = h.agent.seen.lock().unwrap().len();
    for _ in 0..3 {
        fx.service
            .home_agent_request(&fx.system_cx(), id, get(ROUTE_HOME))
            .await
            .unwrap();
    }
    assert_eq!(
        h.agent.seen.lock().unwrap().len(),
        first_before,
        "the replaced stream gets nothing more"
    );
    h.world.stop().await;
}

#[tokio::test]
async fn home_a_closed_link_removes_the_channel() {
    let h = start(V3).await;
    h.link.close();
    let (fx, id) = (h.fx(), h.p.id);
    until("the channel is gone", || async {
        fx.service
            .home_agent_request(&fx.system_cx(), id, get(ROUTE_HOME))
            .await
            .is_err()
            .then_some(())
    })
    .await;
    h.world.stop().await;
}

#[tokio::test]
async fn home_the_agent_request_is_for_an_administrator_or_the_system_only() {
    let h = start(V3).await;
    let fx = h.fx();
    for cx in [fx.cx(member(2)), fx.cx(guest(3))] {
        let error = fx
            .service
            .home_agent_request(&cx, h.p.id, get(ROUTE_HOME))
            .await
            .unwrap_err();
        assert!(matches!(error, ThreadsError::Forbidden), "{error:?}");
    }
    let (actor, principal) = agent(4);
    let cx = wrapt_core::Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    assert!(matches!(
        fx.service
            .home_agent_request(&cx, h.p.id, get(ROUTE_HOME))
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    ));
    // A path outside the agent's routes is refused before it is sent.
    assert!(
        fx.service
            .home_agent_request(&h.admin_cx(), h.p.id, get("/api/internal/x"))
            .await
            .is_err()
    );
    h.world.stop().await;
}

// --- D13: the machines -------------------------------------------------------------------------

async fn machines(h: &Home) -> Vec<wrapt_threads_api::HomeMachine> {
    h.fx().service.home_machines(&h.admin_cx()).await.unwrap()
}

#[tokio::test]
async fn home_machines_lists_an_available_machine_with_its_facts() {
    let h = start(V3).await;
    let list = machines(&h).await;
    assert_eq!(list.len(), 1, "{list:?}");
    let m = &list[0];
    assert_eq!(m.pairing, h.p.id);
    assert_eq!(m.runner, h.p.profile);
    assert_eq!(m.fingerprint, h.p.fingerprint());
    assert!(!m.hostname.is_empty());
    assert!(m.available, "{m:?}");
    assert_eq!(m.os.as_deref(), Some("ubuntu-24.04"));
    assert_eq!(m.reason, None);
    assert_eq!(m.address.as_deref(), Some(h.end.addr.to_string().as_str()));
    assert!(m.link.is_some());
    h.world.stop().await;
}

#[tokio::test]
async fn home_machines_passes_on_the_machines_own_reasons() {
    let h = start(V3).await;
    for code in [
        HomeReason::NotOffered,
        HomeReason::NotLinux,
        HomeReason::NoHelper,
        HomeReason::ImageStore,
        HomeReason::ComposeMissing,
        HomeReason::PortsBusy,
        HomeReason::AlreadyInstalled,
        HomeReason::Kind,
    ] {
        *h.agent.capability.lock().unwrap() = HomeCapability::Unavailable { reason: code };
        let list = machines(&h).await;
        assert!(!list[0].available);
        assert_eq!(list[0].reason.as_deref(), Some(code.as_str()));
        assert_eq!(list[0].os, None);
    }
    h.world.stop().await;
}

#[tokio::test]
async fn home_machines_a_machine_that_does_not_answer_properly_is_not_connected() {
    let h = start(V3).await;
    // A body that is no capability.
    let broken = FakeAgent::new(&h.p, wrapt_peer(h.fx()).await, h.agent.now);
    *broken.refuse_install.lock().unwrap() = None;
    struct Garbage;
    #[async_trait::async_trait]
    impl AgentHandler for Garbage {
        async fn handle(&self, _: AgentRequest) -> AgentResponse {
            AgentResponse::json(200, &json!({"nonsense": true}))
        }
    }
    let stream = h.link.open(StreamKind::Agent).await.unwrap();
    tokio::spawn(async move {
        let _ = serve_agent(stream, Arc::new(Garbage)).await;
    });
    let (fx, id) = (h.fx(), h.p.id);
    // Wait for the newer channel to be the one that answers garbage.
    until("the garbage agent", || async {
        let answer = fx
            .service
            .home_agent_request(&fx.system_cx(), id, get(ROUTE_HOME))
            .await
            .ok()?;
        (answer.body.starts_with(b"{\"nonsense\"")).then_some(())
    })
    .await;
    let list = machines(&h).await;
    assert!(!list[0].available);
    assert_eq!(list[0].reason.as_deref(), Some("not_connected"));
    h.world.stop().await;
}

#[tokio::test]
async fn home_machines_a_version_2_link_says_update_runner() {
    let h = start(Options {
        hub: &[1, 2],
        serve: false,
        ..V3
    })
    .await;
    let (fx, id) = (h.fx(), h.p.id);
    await_state(fx, id, "connected").await;
    let list = machines(&h).await;
    assert_eq!(list[0].reason.as_deref(), Some("update_runner"), "{list:?}");
    assert!(!list[0].available);
    h.world.stop().await;
}

#[tokio::test]
async fn home_machines_without_a_live_link_says_not_connected() {
    let api = dials_api().await;
    let p = confirmed(&api).await;
    let list = api
        .fx
        .service
        .home_machines(&api.fx.cx(admin(1)))
        .await
        .unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].pairing, p.id);
    assert_eq!(list[0].reason.as_deref(), Some("not_connected"));
}

#[tokio::test]
async fn home_machines_a_link_live_in_another_process_says_other_process() {
    let api = dials_api().await;
    let p = confirmed(&api).await;
    // Another process recorded the link as connected; this one holds no link and no channel.
    sqlx::query("UPDATE threads.runner_pairing SET link_state = 'connected' WHERE id = $1")
        .bind(p.id)
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    let list = api
        .fx
        .service
        .home_machines(&api.fx.cx(admin(1)))
        .await
        .unwrap();
    assert_eq!(list[0].reason.as_deref(), Some("other_process"), "{list:?}");
}

#[tokio::test]
async fn home_machines_a_cluster_runner_says_kind() {
    let api = dials_api().await;
    let p = confirmed(&api).await;
    sqlx::query("UPDATE threads.runner_pairing SET kind = 'k8s' WHERE id = $1")
        .bind(p.id)
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    let list = api
        .fx
        .service
        .home_machines(&api.fx.cx(admin(1)))
        .await
        .unwrap();
    assert_eq!(list[0].reason.as_deref(), Some("kind"), "{list:?}");
}

/// A live cloud server of `provider` that has `profile` as a member.
async fn server_of(fx: &Fx, provider: &str, profile: &str, firewall_port: Option<i32>) -> Uuid {
    let id = Uuid::now_v7();
    let connection = (provider == "digitalocean").then(|| fx.cloud.org().as_uuid());
    sqlx::query(
        "INSERT INTO threads.cloud_server
            (id, provider, name, region, size, state, provider_ref, connection_id,
             connection_scope, tag, created_at, updated_at, firewall_port)
         VALUES ($1, $2, $3, 'fra1', 's-2vcpu-4gb', 'running', '400101', $4,
                 CASE WHEN $4::uuid IS NULL THEN NULL ELSE 'org' END, $5, now(), now(), $6)",
    )
    .bind(id)
    .bind(provider)
    .bind(format!("home-{}", &id.to_string()[..8]))
    .bind(connection)
    .bind(tag_of(id))
    .bind(firewall_port)
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.cloud_server_member
            (server_id, profile, fingerprint, backend_identity, added_at)
         VALUES ($1, $2, 'SHA256:x', 'docker:x', now())",
    )
    .bind(id)
    .bind(profile)
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

fn tag_of(id: Uuid) -> String {
    format!("wrapt-server-{id}")
}

#[tokio::test]
async fn home_machines_a_server_wrapt_made_at_aws_says_cloud_aws() {
    let api = dials_api().await;
    let p = confirmed(&api).await;
    server_of(&api.fx, "aws", &p.profile, None).await;
    let list = api
        .fx
        .service
        .home_machines(&api.fx.cx(admin(1)))
        .await
        .unwrap();
    assert_eq!(list[0].reason.as_deref(), Some("cloud_aws"), "{list:?}");
}

#[tokio::test]
async fn home_machines_does_not_list_a_pending_pairing() {
    let api = dials_api().await;
    let _pending = paired(&api).await;
    let list = api
        .fx
        .service
        .home_machines(&api.fx.cx(admin(1)))
        .await
        .unwrap();
    assert!(list.is_empty(), "{list:?}");
}

#[tokio::test]
async fn home_machines_is_for_an_administrator_or_the_system_only() {
    let api = dials_api().await;
    let _p = confirmed(&api).await;
    let fx = &api.fx;
    assert!(matches!(
        fx.service
            .home_machines(&fx.cx(member(2)))
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    ));
    assert!(fx.service.home_machines(&fx.system_cx()).await.is_ok());
}

// --- D2, D8: installing ------------------------------------------------------------------------

async fn reserved(fx: &Fx, id: Uuid) -> (bool, Option<Uuid>) {
    sqlx::query_as(
        "SELECT home_reserved_at IS NOT NULL, home_server FROM threads.runner_pairing WHERE id = $1",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn home_install_sends_a_grant_the_machine_verifies_with_the_pinned_key() {
    let h = start(V3).await;
    let server = Uuid::now_v7();
    let issued = h.fx().now().as_jiff().as_second();
    let outcome = h.install(server).await.unwrap();
    let HomeInstallOutcome::Started { grant, status } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(status.grant, grant.to_string());
    assert_eq!(status.state, "queued");
    let seen = h.agent.installs.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "the grant is sent once");
    let g = &seen[0];
    assert_eq!(g.op, GrantOp::Install);
    assert_eq!(g.grant, grant.to_string());
    assert_eq!(g.pairing, h.p.id.to_string());
    assert_eq!(g.fingerprint, h.p.fingerprint());
    assert_eq!(g.server, server.to_string());
    assert_eq!(g.issued_at, issued);
    assert_eq!(g.expires_at, issued + 600);
    assert_eq!(
        g.server_image.as_deref(),
        Some(format!("{SERVER_REPO}@sha256:{}", "a".repeat(64)).as_str())
    );
    assert_eq!(
        g.web_image.as_deref(),
        Some(format!("{WEB_REPO}@sha256:{}", "b".repeat(64)).as_str())
    );
    assert_eq!(g.tag.as_deref(), Some("wrapt-home-1"));
    assert_eq!(g.domain.as_deref(), Some("wrapt.home.example"));
    assert_eq!(g.files_domain.as_deref(), Some("files.wrapt.home.example"));
    assert_eq!(g.home_network, Some(false));
    assert_eq!(g.setup_token_sha256.as_deref(), Some(SETUP_HASH));
    assert_eq!(g.install, None);
    // The machine is reserved for that server, and the pairing stays as it was.
    assert_eq!(reserved(h.fx(), h.p.id).await, (true, Some(server)));
    assert_eq!(pairing_state(h.fx(), h.p.id).await, "confirmed");
    h.world.stop().await;
}

#[tokio::test]
async fn home_install_audits_the_grant_without_the_setup_hash() {
    let h = start(V3).await;
    let outcome = h.install(Uuid::now_v7()).await.unwrap();
    let HomeInstallOutcome::Started { grant, .. } = outcome else {
        panic!("{outcome:?}");
    };
    let rows = audit_rows(h.fx(), "threads.runner_home_grant").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let details: Value = serde_json::from_str(&rows[0].1).unwrap();
    assert_eq!(rows[0].0, "success");
    assert_eq!(details["operation"], "install", "{details}");
    assert_eq!(details["pairing"], h.p.id.to_string(), "{details}");
    assert_eq!(details["grant"], grant.to_string(), "{details}");
    for (_, text) in audit_rows(h.fx(), "threads.runner_home_grant").await {
        assert!(!text.contains(SETUP_HASH), "{text}");
    }
    h.world.stop().await;
}

#[tokio::test]
async fn home_install_status_asks_the_machine() {
    let h = start(V3).await;
    let outcome = h.install(Uuid::now_v7()).await.unwrap();
    let HomeInstallOutcome::Started { grant, .. } = outcome else {
        panic!("{outcome:?}");
    };
    let status = h
        .fx()
        .service
        .home_install_status(&h.admin_cx(), h.p.id, grant)
        .await
        .unwrap();
    assert_eq!(status.grant, grant.to_string());
    assert_eq!(status.state, "pulling");
    assert!(
        h.agent
            .seen
            .lock()
            .unwrap()
            .contains(&("GET".to_owned(), install_status_path(&grant.to_string())))
    );
    h.world.stop().await;
}

#[tokio::test]
async fn home_install_refuses_a_fingerprint_that_differs_and_sends_nothing() {
    let h = start(V3).await;
    let mut wrong = input(&h.p, Uuid::now_v7());
    wrong.fingerprint_seen = "SHA256:someOtherMachine".to_owned();
    let error = h
        .fx()
        .service
        .home_install(&h.admin_cx(), wrong)
        .await
        .unwrap_err();
    assert!(
        matches!(error, ThreadsError::FingerprintMismatch),
        "{error:?}"
    );
    assert!(h.agent.installs.lock().unwrap().is_empty());
    assert_eq!(reserved(h.fx(), h.p.id).await, (false, None));
    assert!(
        audit_rows(h.fx(), "threads.runner_home_grant")
            .await
            .is_empty()
    );
    h.world.stop().await;
}

#[tokio::test]
async fn home_install_refuses_a_pending_and_an_ended_pairing() {
    let api = dials_api().await;
    let fx = &api.fx;
    let pending = paired(&api).await;
    let error = fx
        .service
        .home_install(&fx.cx(admin(1)), input(&pending, Uuid::now_v7()))
        .await
        .unwrap_err();
    assert!(
        matches!(error, ThreadsError::RunnerUnconfirmed),
        "{error:?}"
    );
    // An ended pairing: confirmed, then replaced.
    let ended = confirmed(&api).await;
    sqlx::query(
        "UPDATE threads.runner_pairing SET state = 'cancelled', ended_at = now() WHERE id = $1",
    )
    .bind(ended.id)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let error = fx
        .service
        .home_install(&fx.cx(admin(1)), input(&ended, Uuid::now_v7()))
        .await
        .unwrap_err();
    assert!(
        matches!(error, ThreadsError::RunnerUnconfirmed),
        "{error:?}"
    );
    for p in [&pending, &ended] {
        assert_eq!(reserved(fx, p.id).await, (false, None));
    }
    assert!(audit_rows(fx, "threads.runner_home_grant").await.is_empty());
}

#[tokio::test]
async fn home_install_is_for_an_administrator_or_the_system_only() {
    let h = start(V3).await;
    let fx = h.fx();
    for cx in [fx.cx(member(2)), fx.cx(guest(3))] {
        let error = fx
            .service
            .home_install(&cx, input(&h.p, Uuid::now_v7()))
            .await
            .unwrap_err();
        assert!(matches!(error, ThreadsError::Forbidden), "{error:?}");
    }
    assert!(h.agent.installs.lock().unwrap().is_empty());
    assert_eq!(reserved(fx, h.p.id).await, (false, None));
    // The system (the move's driver) may.
    let outcome = fx
        .service
        .home_install(&fx.system_cx(), input(&h.p, Uuid::now_v7()))
        .await
        .unwrap();
    assert!(
        matches!(outcome, HomeInstallOutcome::Started { .. }),
        "{outcome:?}"
    );
    h.world.stop().await;
}

#[tokio::test]
async fn home_install_without_a_channel_in_this_process_is_unreachable_and_reserves_nothing() {
    let api = dials_api().await;
    let p = confirmed(&api).await;
    let error = api
        .fx
        .service
        .home_install(&api.fx.cx(admin(1)), input(&p, Uuid::now_v7()))
        .await
        .unwrap_err();
    assert!(
        matches!(error, ThreadsError::MachineUnreachable),
        "{error:?}"
    );
    // Nothing was sent, so nothing can be running: the reservation is not kept.
    assert_eq!(reserved(&api.fx, p.id).await, (false, None));
}

#[tokio::test]
async fn home_a_refusal_by_the_machine_is_audited_and_the_pairing_stays_confirmed_and_enabled() {
    let h = start(V3).await;
    let enabled_before = profile_enabled(h.fx(), &h.p.profile).await;
    *h.agent.refuse_install.lock().unwrap() = Some("ports_busy");
    let outcome = h.install(Uuid::now_v7()).await.unwrap();
    assert_eq!(
        outcome,
        HomeInstallOutcome::Refused {
            code: "ports_busy".to_owned()
        }
    );
    let rows = audit_rows(h.fx(), "threads.runner_home_refused").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let details: Value = serde_json::from_str(&rows[0].1).unwrap();
    assert_eq!(details["code"], "ports_busy", "{details}");
    assert_eq!(details["pairing"], h.p.id.to_string(), "{details}");
    // The machine started nothing, so nothing is reserved; the pairing and its runner are as
    // they were.
    assert_eq!(reserved(h.fx(), h.p.id).await, (false, None));
    assert_eq!(pairing_state(h.fx(), h.p.id).await, "confirmed");
    assert_eq!(profile_enabled(h.fx(), &h.p.profile).await, enabled_before);
    h.world.stop().await;
}

async fn profile_enabled(fx: &Fx, name: &str) -> bool {
    sqlx::query_scalar("SELECT enabled FROM threads.runner_profile WHERE name = $1")
        .bind(name)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn home_a_grant_the_machine_cannot_verify_is_a_refusal_with_its_code() {
    // The machine pins another Wrapt key: its check fails the signature.
    let h = start(V3).await;
    let other = wrapt_runner_link::LinkKey::from_seed([7; 32]).public_key();
    let strict = FakeAgent::new(&h.p, other, h.agent.now);
    h.serve(strict).await;
    let (fx, id) = (h.fx(), h.p.id);
    until("the strict agent", || async {
        let outcome = h.install(Uuid::now_v7()).await.ok()?;
        matches!(outcome, HomeInstallOutcome::Refused { .. }).then_some(outcome)
    })
    .await;
    let rows = audit_rows(fx, "threads.runner_home_refused").await;
    assert!(
        rows.iter().any(|(_, d)| d.contains("grant_signature")),
        "{rows:?}"
    );
    assert_eq!(reserved(fx, id).await, (false, None));
    h.world.stop().await;
}

// --- D8: the reservation, destroy and unpair ---------------------------------------------------

async fn unpair(api: &Api, name: &str) -> super::support::http::Reply {
    api.call_as_session(
        "sess-admin",
        "POST",
        "/api/v1/admin/runners/{name}:unpair",
        &format!("/api/v1/admin/runners/{name}:unpair"),
        &[],
        Some(json!({})),
    )
    .await
}

fn is_home_refusal(r: &super::support::http::Reply) -> bool {
    r.status == 409
        && r.reason() == "runner_server_home"
        && r.body
            .to_string()
            .contains("This server runs Wrapt. Move Wrapt elsewhere first.")
}

#[tokio::test]
async fn home_destroy_server_is_refused_while_the_machine_is_reserved_and_allowed_after_the_remove()
{
    let h = start(V3).await;
    let fx = h.fx();
    let server = server_of(fx, "digitalocean", &h.p.profile, None).await;
    let HomeInstallOutcome::Started { grant, .. } = h.install(server).await.unwrap() else {
        panic!("started");
    };
    for mode in ["manual", "provider"] {
        let r = destroy(&h.api, server, mode).await;
        assert!(is_home_refusal(&r), "{} {}", r.status, r.body);
    }
    let state: String = sqlx::query_scalar("SELECT state FROM threads.cloud_server WHERE id = $1")
        .bind(server)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "running", "nothing was destroyed");
    // A refused removal keeps the mark.
    *h.agent.refuse_remove.lock().unwrap() = Some("remove_refused");
    let refused = fx
        .service
        .home_remove(&h.admin_cx(), h.p.id, server, grant)
        .await
        .unwrap();
    assert_eq!(
        refused,
        HomeRemoveOutcome::Refused {
            code: "remove_refused".to_owned()
        }
    );
    assert_eq!(reserved(fx, h.p.id).await, (true, Some(server)));
    assert!(is_home_refusal(&destroy(&h.api, server, "manual").await));
    // A successful remove clears it, and the destroy goes through.
    *h.agent.refuse_remove.lock().unwrap() = None;
    assert_eq!(
        fx.service
            .home_remove(&h.admin_cx(), h.p.id, server, grant)
            .await
            .unwrap(),
        HomeRemoveOutcome::Removed
    );
    assert_eq!(reserved(fx, h.p.id).await, (false, None));
    let r = destroy(&h.api, server, "manual").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "released", "{}", r.body);
    h.world.stop().await;
}

#[tokio::test]
async fn home_unpair_is_refused_while_the_machine_is_reserved_and_allowed_after_the_remove() {
    let h = start(V3).await;
    let fx = h.fx();
    let server = Uuid::now_v7();
    let HomeInstallOutcome::Started { grant, .. } = h.install(server).await.unwrap() else {
        panic!("started");
    };
    let r = unpair(&h.api, &h.p.profile).await;
    assert!(is_home_refusal(&r), "{} {}", r.status, r.body);
    assert_eq!(pairing_state(fx, h.p.id).await, "confirmed");
    fx.service
        .home_remove(&h.admin_cx(), h.p.id, server, grant)
        .await
        .unwrap();
    let r = unpair(&h.api, &h.p.profile).await;
    assert_eq!(r.status, 200, "{} {}", r.status, r.body);
    h.world.stop().await;
}

#[tokio::test]
async fn home_remove_sends_a_signed_remove_grant_naming_the_install_and_audits_it() {
    let h = start(V3).await;
    let server = Uuid::now_v7();
    let HomeInstallOutcome::Started { grant, .. } = h.install(server).await.unwrap() else {
        panic!("started");
    };
    h.fx()
        .service
        .home_remove(&h.admin_cx(), h.p.id, server, grant)
        .await
        .unwrap();
    let removals = h.agent.removals.lock().unwrap().clone();
    assert_eq!(removals.len(), 1);
    let r = &removals[0];
    assert_eq!(r.op, GrantOp::Remove);
    assert_eq!(r.install.as_deref(), Some(grant.to_string().as_str()));
    assert_eq!(r.pairing, h.p.id.to_string());
    assert_eq!(r.fingerprint, h.p.fingerprint());
    assert_eq!(r.server, server.to_string());
    assert_ne!(r.grant, grant.to_string(), "a new grant id");
    assert_eq!(r.expires_at, r.issued_at + 600);
    assert_eq!(r.setup_token_sha256, None);
    let rows = audit_rows(h.fx(), "threads.runner_home_grant").await;
    let ops: Vec<String> = rows
        .iter()
        .map(|(_, d)| serde_json::from_str::<Value>(d).unwrap()["operation"].to_string())
        .collect();
    assert_eq!(ops, ["\"install\"", "\"remove\""]);
    h.world.stop().await;
}

#[tokio::test]
async fn home_remove_of_a_pairing_that_is_not_confirmed_is_refused_before_anything_is_sent() {
    let api = dials_api().await;
    let pending = paired(&api).await;
    let error = api
        .fx
        .service
        .home_remove(
            &api.fx.cx(admin(1)),
            pending.id,
            Uuid::now_v7(),
            Uuid::now_v7(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, ThreadsError::RunnerUnconfirmed),
        "{error:?}"
    );
    assert!(
        audit_rows(&api.fx, "threads.runner_home_grant")
            .await
            .is_empty()
    );
}

// --- OV4g2 review M1 and M2: a removal is finished when the machine says so ------------------

#[tokio::test]
async fn home_remove_answered_queued_is_pending_and_clears_nothing_until_the_machine_says_ready() {
    let (h, watcher, server, tag) = laptop_home().await;
    let fx = h.fx();
    let HomeInstallOutcome::Started { grant, .. } = h.install(server).await.unwrap() else {
        panic!("started");
    };
    *watcher.removal_state.lock().unwrap() = InstallState::Queued;
    let outcome = fx
        .service
        .home_remove(&h.admin_cx(), h.p.id, server, grant)
        .await
        .unwrap();
    let HomeRemoveOutcome::Pending { grant: removal } = outcome else {
        panic!("pending, got {outcome:?}");
    };
    assert_eq!(
        watcher.removals.lock().unwrap()[0].grant,
        removal.to_string(),
        "the grant to ask about is the removal's own"
    );
    assert_eq!(reserved(fx, h.p.id).await, (true, Some(server)));
    assert_eq!(fx.cloud.open_ports(&tag), vec![443]);
    // Still running on the machine: still pending, still nothing cleared.
    assert_eq!(
        fx.service
            .home_remove_status(&h.admin_cx(), h.p.id, server, removal)
            .await
            .unwrap(),
        HomeRemoveOutcome::Pending { grant: removal }
    );
    assert_eq!(reserved(fx, h.p.id).await, (true, Some(server)));
    // The machine finished: the reservation and the rule go, once.
    *watcher.removal_state.lock().unwrap() = InstallState::Ready;
    for _ in 0..2 {
        assert_eq!(
            fx.service
                .home_remove_status(&h.admin_cx(), h.p.id, server, removal)
                .await
                .unwrap(),
            HomeRemoveOutcome::Removed
        );
    }
    assert_eq!(reserved(fx, h.p.id).await, (false, None));
    assert_eq!(fx.cloud.open_ports(&tag), Vec::<u16>::new());
    let closes: Vec<_> = fx
        .cloud
        .port_calls()
        .into_iter()
        .filter(|(op, _, _)| *op != "open")
        .collect();
    assert_eq!(closes.len(), 1, "the rule is closed once: {closes:?}");
    h.world.stop().await;
}

#[tokio::test]
async fn home_remove_a_helper_failure_is_refused_and_keeps_the_reservation_and_the_rule() {
    let (h, watcher, server, tag) = laptop_home().await;
    let fx = h.fx();
    let HomeInstallOutcome::Started { grant, .. } = h.install(server).await.unwrap() else {
        panic!("started");
    };
    *watcher.removal_state.lock().unwrap() = InstallState::Queued;
    let HomeRemoveOutcome::Pending { grant: removal } = fx
        .service
        .home_remove(&h.admin_cx(), h.p.id, server, grant)
        .await
        .unwrap()
    else {
        panic!("pending");
    };
    *watcher.removal_state.lock().unwrap() = InstallState::Failed;
    *watcher.removal_reason.lock().unwrap() = Some(HomeReason::RemoveRefused);
    assert_eq!(
        fx.service
            .home_remove_status(&h.admin_cx(), h.p.id, server, removal)
            .await
            .unwrap(),
        HomeRemoveOutcome::Refused {
            code: "remove_refused".to_owned()
        }
    );
    assert_eq!(reserved(fx, h.p.id).await, (true, Some(server)));
    assert_eq!(fx.cloud.open_ports(&tag), vec![443]);
    // A machine that does not know the grant is a refusal too, never a removal.
    *watcher.removal_lost.lock().unwrap() = true;
    assert_eq!(
        fx.service
            .home_remove_status(&h.admin_cx(), h.p.id, server, removal)
            .await
            .unwrap(),
        HomeRemoveOutcome::Refused {
            code: "remove_lost".to_owned()
        }
    );
    assert_eq!(reserved(fx, h.p.id).await, (true, Some(server)));
    h.world.stop().await;
}

#[tokio::test]
async fn home_remove_of_an_earlier_server_never_clears_the_reservation_of_a_newer_one() {
    // M2: attempt A is released, retry B has reserved the machine, then A is released again.
    let (h, _watcher, server_b, tag) = laptop_home().await;
    let fx = h.fx();
    let server_a = Uuid::now_v7();
    let HomeInstallOutcome::Started {
        grant: install_a, ..
    } = h.install(server_b).await.unwrap()
    else {
        panic!("started");
    };
    assert_eq!(reserved(fx, h.p.id).await, (true, Some(server_b)));
    assert_eq!(fx.cloud.open_ports(&tag), vec![443]);
    let outcome = fx
        .service
        .home_remove(&h.admin_cx(), h.p.id, server_a, install_a)
        .await
        .unwrap();
    assert_eq!(outcome, HomeRemoveOutcome::Removed);
    let removals = _watcher.removals.lock().unwrap().clone();
    assert_eq!(removals[0].server, server_a.to_string(), "names A's server");
    assert_eq!(
        reserved(fx, h.p.id).await,
        (true, Some(server_b)),
        "B stays protected"
    );
    assert_eq!(fx.cloud.open_ports(&tag), vec![443], "B's port stays open");
    h.world.stop().await;
}

// --- D8: the DigitalOcean firewall -------------------------------------------------------------

/// A paired machine that is a member of a DigitalOcean server Wrapt made with a firewall (8097),
/// its firewall present at the provider, and an agent that records the firewall's ports when a
/// grant arrives.
async fn laptop_home() -> (Home, Arc<FakeAgent>, Uuid, String) {
    let h = start(V3).await;
    let fx = h.fx();
    let server = server_of(fx, "digitalocean", &h.p.profile, Some(8097)).await;
    let tag = tag_of(server);
    let who = CallCtx::System {
        connection: fx.cloud.org(),
    };
    fx.cloud
        .ensure_firewall(&who, fx.cloud.org(), &tag, "400101", 8097)
        .await
        .unwrap();
    let watcher = FakeAgent::watching(
        &h.p,
        wrapt_peer(fx).await,
        h.agent.now,
        fx.cloud.clone(),
        &tag,
    );
    h.serve(watcher.clone()).await;
    let (fx, id) = (h.fx(), h.p.id);
    until("the watcher answers", || async {
        fx.service
            .home_agent_request(&fx.system_cx(), id, get(ROUTE_HOME))
            .await
            .ok()?;
        (!watcher.seen.lock().unwrap().is_empty()).then_some(())
    })
    .await;
    (h, watcher, server, tag)
}

#[tokio::test]
async fn home_digitalocean_gets_one_tcp_443_rule_before_the_grant_is_sent_and_loses_it_on_remove() {
    let (h, watcher, server, tag) = laptop_home().await;
    let fx = h.fx();
    assert_eq!(fx.cloud.open_ports(&tag), Vec::<u16>::new());
    let HomeInstallOutcome::Started { grant, .. } = h.install(server).await.unwrap() else {
        panic!("started");
    };
    // The rule was there when the grant arrived, exactly once.
    assert_eq!(
        watcher.ports_at_install.lock().unwrap().clone(),
        vec![vec![443]]
    );
    assert_eq!(fx.cloud.open_ports(&tag), vec![443]);
    let opens: Vec<_> = fx
        .cloud
        .port_calls()
        .into_iter()
        .filter(|(op, _, _)| *op == "open")
        .collect();
    assert_eq!(opens, vec![("open", tag.clone(), 443)]);
    // The call was made with the connection the server row names, as the job does.
    assert_eq!(
        fx.cloud.calls_of("open_firewall_port")[0].ctx,
        CallCtx::System {
            connection: fx.cloud.org()
        }
    );
    // A removal takes it back.
    assert_eq!(
        fx.service
            .home_remove(&h.admin_cx(), h.p.id, server, grant)
            .await
            .unwrap(),
        HomeRemoveOutcome::Removed
    );
    assert_eq!(fx.cloud.open_ports(&tag), Vec::<u16>::new());
    // Nothing else of the firewall was touched: it was made once, never removed here.
    assert_eq!(fx.cloud.calls_of("remove_firewall").len(), 0);
    assert_eq!(fx.cloud.firewall_calls().len(), 1);
    h.world.stop().await;
}

#[tokio::test]
async fn home_digitalocean_a_second_install_does_not_add_the_rule_twice() {
    let (h, _watcher, server, tag) = laptop_home().await;
    let fx = h.fx();
    h.install(server).await.unwrap();
    h.install(server).await.unwrap();
    assert_eq!(fx.cloud.open_ports(&tag), vec![443], "one rule");
    h.world.stop().await;
}

#[tokio::test]
async fn home_digitalocean_a_refused_removal_keeps_the_rule() {
    let (h, watcher, server, tag) = laptop_home().await;
    let fx = h.fx();
    let HomeInstallOutcome::Started { grant, .. } = h.install(server).await.unwrap() else {
        panic!("started");
    };
    *watcher.refuse_remove.lock().unwrap() = Some("remove_refused");
    fx.service
        .home_remove(&h.admin_cx(), h.p.id, server, grant)
        .await
        .unwrap();
    assert_eq!(fx.cloud.open_ports(&tag), vec![443]);
    h.world.stop().await;
}

#[tokio::test]
async fn home_digitalocean_a_refusal_by_the_machine_takes_the_rule_back() {
    let (h, watcher, server, tag) = laptop_home().await;
    let fx = h.fx();
    *watcher.refuse_install.lock().unwrap() = Some("ports_busy");
    let outcome = h.install(server).await.unwrap();
    assert!(
        matches!(outcome, HomeInstallOutcome::Refused { .. }),
        "{outcome:?}"
    );
    assert_eq!(fx.cloud.open_ports(&tag), Vec::<u16>::new());
    h.world.stop().await;
}

#[tokio::test]
async fn home_a_server_with_a_stable_address_never_touches_a_firewall() {
    let h = start(V3).await;
    let fx = h.fx();
    let server = server_of(fx, "digitalocean", &h.p.profile, None).await;
    h.install(server).await.unwrap();
    assert!(fx.cloud.port_calls().is_empty());
    h.world.stop().await;
}

// --- OV4g3 (plan 2026-12-07-move-home-reservation, D1-D3): reservations a move leaves ---------

/// Reserves the pairing for `server` by hand (what an install does, without a machine).
async fn reserve(fx: &Fx, id: Uuid, server: Uuid) {
    sqlx::query(
        "UPDATE threads.runner_pairing SET home_reserved_at = now(), home_server = $2 WHERE id = $1",
    )
    .bind(id)
    .bind(server)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

/// Sets the pairing's state by hand: the database-cleanup path.
async fn set_state(fx: &Fx, id: Uuid, state: &str) {
    sqlx::query(
        "UPDATE threads.runner_pairing SET state = $2,
            ended_at = CASE WHEN $2 IN ('replaced', 'cancelled') THEN now() END WHERE id = $1",
    )
    .bind(id)
    .bind(state)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

fn left(pairing: Uuid, server: Uuid) -> LeftHome {
    LeftHome { pairing, server }
}

fn details_of(rows: &[(String, String)]) -> Vec<Value> {
    rows.iter()
        .map(|(_, d)| serde_json::from_str(d).unwrap())
        .collect()
}

fn closes(fx: &Fx) -> usize {
    fx.cloud
        .port_calls()
        .iter()
        .filter(|(op, _, _)| *op == "close")
        .count()
}

/// A confirmed pairing whose profile is a member of a DigitalOcean server with a firewall whose
/// 443 rule is open, and no live link.
struct Laptop {
    api: Api,
    p: Pairing,
    tag: String,
    cloud_server: Uuid,
}

async fn open_rule(fx: &Fx, tag: &str) {
    let who = CallCtx::System {
        connection: fx.cloud.org(),
    };
    fx.cloud
        .open_firewall_port(&who, fx.cloud.org(), tag, 443)
        .await
        .unwrap();
}

async fn laptop() -> Laptop {
    let api = dials_api().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    let server = server_of(fx, "digitalocean", &p.profile, Some(8097)).await;
    let tag = tag_of(server);
    let who = CallCtx::System {
        connection: fx.cloud.org(),
    };
    fx.cloud
        .ensure_firewall(&who, fx.cloud.org(), &tag, "400101", 8097)
        .await
        .unwrap();
    open_rule(fx, &tag).await;
    Laptop {
        api,
        p,
        tag,
        cloud_server: server,
    }
}

fn agent_cx(fx: &Fx) -> wrapt_core::Ctx {
    let (actor, principal) = agent(4);
    wrapt_core::Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap()
}

// T1

#[tokio::test]
async fn home_reservations_lists_every_reserved_pairing_of_every_state_and_refuses_an_agent() {
    let api = dials_api().await;
    let fx = &api.fx;
    let (a, b, c) = (
        confirmed(&api).await,
        confirmed(&api).await,
        confirmed(&api).await,
    );
    let (sa, sb) = (Uuid::now_v7(), Uuid::now_v7());
    reserve(fx, a.id, sa).await;
    reserve(fx, b.id, sb).await;
    set_state(fx, b.id, "replaced").await;
    let list = fx
        .service
        .home_reservations(&fx.cx(admin(1)))
        .await
        .unwrap();
    let mut expected = vec![(a.id, sa, "confirmed"), (b.id, sb, "replaced")];
    expected.sort();
    let got: Vec<_> = list
        .iter()
        .map(|r| (r.pairing, r.server, r.state.as_str()))
        .collect();
    assert_eq!(got, expected, "{list:?}");
    let by_profile = |id: Uuid| {
        list.iter()
            .find(|r| r.pairing == id)
            .unwrap()
            .profile
            .clone()
    };
    assert_eq!(by_profile(a.id), a.profile);
    assert_eq!(by_profile(b.id), b.profile);
    assert!(list.iter().all(|r| r.pairing != c.id));
    assert_eq!(
        fx.service.home_reservations(&fx.system_cx()).await.unwrap(),
        list
    );
    // No `enabled` check.
    fx.gate(false).await;
    assert_eq!(
        fx.service
            .home_reservations(&fx.cx(admin(1)))
            .await
            .unwrap(),
        list
    );
    for cx in [agent_cx(fx), fx.cx(member(2))] {
        let error = fx.service.home_reservations(&cx).await.unwrap_err();
        assert!(matches!(error, ThreadsError::Forbidden), "{error:?}");
    }
}

#[tokio::test]
async fn release_left_homes_clears_exactly_the_listed_pairs_and_audits_each_once() {
    let l = laptop().await;
    let (api, a) = (&l.api, &l.p);
    let fx = &api.fx;
    let (b, c, d) = (
        confirmed(api).await,
        confirmed(api).await,
        confirmed(api).await,
    );
    let (sa, sb, sc, sd) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    for (p, s) in [(a, sa), (&b, sb), (&c, sc), (&d, sd)] {
        reserve(fx, p.id, s).await;
    }
    set_state(fx, b.id, "replaced").await;
    let before = fx.cloud.port_calls().len();
    // `c` is listed with a server it is not reserved for (a newer reservation); `d` is not listed.
    let homes = [left(a.id, sa), left(b.id, sb), left(c.id, Uuid::now_v7())];
    fx.gate(false).await; // works with the module disabled
    let cleared = fx
        .service
        .release_left_homes(&fx.cx(admin(1)), &homes)
        .await
        .unwrap();
    assert_eq!(cleared, 2);
    assert_eq!(reserved(fx, a.id).await, (false, None));
    assert_eq!(
        reserved(fx, b.id).await,
        (false, None),
        "a replaced pairing"
    );
    assert_eq!(reserved(fx, c.id).await, (true, Some(sc)));
    assert_eq!(reserved(fx, d.id).await, (true, Some(sd)));
    let rows = audit_rows(fx, "threads.runner_home_left").await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows.iter().all(|(outcome, _)| outcome == "success"));
    let mut seen: Vec<(String, String)> = details_of(&rows)
        .iter()
        .map(|d| {
            (
                d["pairing"].as_str().unwrap().to_owned(),
                d["server"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    seen.sort();
    let mut want = vec![
        (a.id.to_string(), sa.to_string()),
        (b.id.to_string(), sb.to_string()),
    ];
    want.sort();
    assert_eq!(seen, want);
    // Again: nothing cleared, nothing audited.
    let again = fx
        .service
        .release_left_homes(&fx.system_cx(), &homes)
        .await
        .unwrap();
    assert_eq!(again, 0);
    assert_eq!(audit_rows(fx, "threads.runner_home_left").await.len(), 2);
    assert_eq!(
        fx.service
            .release_left_homes(&fx.system_cx(), &[])
            .await
            .unwrap(),
        0
    );
    // The firewall was never touched.
    assert_eq!(fx.cloud.port_calls().len(), before);
    assert_eq!(fx.cloud.open_ports(&l.tag), vec![443]);
}

#[tokio::test]
async fn release_left_homes_refuses_an_agent_and_a_member_and_clears_nothing() {
    let api = dials_api().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    let server = Uuid::now_v7();
    reserve(fx, p.id, server).await;
    for cx in [agent_cx(fx), fx.cx(member(2)), fx.cx(guest(3))] {
        let error = fx
            .service
            .release_left_homes(&cx, &[left(p.id, server)])
            .await
            .unwrap_err();
        assert!(matches!(error, ThreadsError::Forbidden), "{error:?}");
        let error = fx
            .service
            .home_clear_ended(&cx, &[left(p.id, server)])
            .await
            .unwrap_err();
        assert!(matches!(error, ThreadsError::Forbidden), "{error:?}");
    }
    assert_eq!(reserved(fx, p.id).await, (true, Some(server)));
}

// T2

#[tokio::test]
async fn home_remove_of_an_ended_pairing_clears_locally_and_closes_the_rule_once() {
    let l = laptop().await;
    let (fx, p) = (&l.api.fx, &l.p);
    let (server, install) = (Uuid::now_v7(), Uuid::now_v7());
    reserve(fx, p.id, server).await;
    set_state(fx, p.id, "replaced").await;
    let cx = fx.cx(admin(1));
    // Another server's remove clears nothing and closes nothing.
    assert_eq!(
        fx.service
            .home_remove(&cx, p.id, Uuid::now_v7(), install)
            .await
            .unwrap(),
        HomeRemoveOutcome::Removed
    );
    assert_eq!(reserved(fx, p.id).await, (true, Some(server)));
    assert_eq!(closes(fx), 0);
    assert_eq!(fx.cloud.open_ports(&l.tag), vec![443]);
    // The right one clears, with no channel and no grant.
    assert_eq!(
        fx.service
            .home_remove(&cx, p.id, server, install)
            .await
            .unwrap(),
        HomeRemoveOutcome::Removed
    );
    assert_eq!(reserved(fx, p.id).await, (false, None));
    assert_eq!(closes(fx), 1);
    assert_eq!(fx.cloud.open_ports(&l.tag), Vec::<u16>::new());
    assert!(audit_rows(fx, "threads.runner_home_grant").await.is_empty());
    let rows = audit_rows(fx, "threads.runner_home_cleared").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, "success");
    let d = &details_of(&rows)[0];
    assert_eq!(d["operation"], "remove");
    assert_eq!(d["pairing"], p.id.to_string());
    assert_eq!(d["server"], server.to_string());
    assert_eq!(d["install"], install.to_string());
    assert_eq!(d["pairing_state"], "replaced");
    assert_eq!(d["reason"], "pairing_ended");
    assert_eq!(d["firewall"], "closed");
    // A second call: Removed, nothing audited, nothing closed.
    assert_eq!(
        fx.service
            .home_remove(&cx, p.id, server, install)
            .await
            .unwrap(),
        HomeRemoveOutcome::Removed
    );
    assert_eq!(audit_rows(fx, "threads.runner_home_cleared").await.len(), 1);
    assert_eq!(closes(fx), 1);
}

#[tokio::test]
async fn home_remove_status_of_an_ended_pairing_does_the_same() {
    let l = laptop().await;
    let (fx, p) = (&l.api.fx, &l.p);
    let server = Uuid::now_v7();
    reserve(fx, p.id, server).await;
    set_state(fx, p.id, "cancelled").await;
    let cx = fx.cx(admin(1));
    assert_eq!(
        fx.service
            .home_remove_status(&cx, p.id, Uuid::now_v7(), Uuid::now_v7())
            .await
            .unwrap(),
        HomeRemoveOutcome::Removed
    );
    assert_eq!(reserved(fx, p.id).await, (true, Some(server)));
    assert_eq!(closes(fx), 0);
    assert_eq!(
        fx.service
            .home_remove_status(&cx, p.id, server, Uuid::now_v7())
            .await
            .unwrap(),
        HomeRemoveOutcome::Removed
    );
    assert_eq!(reserved(fx, p.id).await, (false, None));
    assert_eq!(closes(fx), 1);
    let rows = audit_rows(fx, "threads.runner_home_cleared").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(details_of(&rows)[0]["operation"], "remove_status");
    assert_eq!(details_of(&rows)[0]["pairing_state"], "cancelled");
    // Again: nothing more.
    assert_eq!(
        fx.service
            .home_remove_status(&cx, p.id, server, Uuid::now_v7())
            .await
            .unwrap(),
        HomeRemoveOutcome::Removed
    );
    assert_eq!(audit_rows(fx, "threads.runner_home_cleared").await.len(), 1);
    assert_eq!(closes(fx), 1);
}

#[tokio::test]
async fn home_remove_of_a_confirmed_pairing_without_a_channel_is_unreachable_and_clears_nothing() {
    let l = laptop().await;
    let (fx, p) = (&l.api.fx, &l.p);
    let server = Uuid::now_v7();
    reserve(fx, p.id, server).await;
    let cx = fx.cx(admin(1));
    let error = fx
        .service
        .home_remove(&cx, p.id, server, Uuid::now_v7())
        .await
        .unwrap_err();
    assert!(
        matches!(error, ThreadsError::MachineUnreachable),
        "{error:?}"
    );
    let error = fx
        .service
        .home_remove_status(&cx, p.id, server, Uuid::now_v7())
        .await
        .unwrap_err();
    assert!(
        matches!(error, ThreadsError::MachineUnreachable),
        "{error:?}"
    );
    assert_eq!(reserved(fx, p.id).await, (true, Some(server)));
    assert_eq!(closes(fx), 0);
    assert!(
        audit_rows(fx, "threads.runner_home_cleared")
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn home_remove_of_a_missing_pairing_is_not_found() {
    let api = dials_api().await;
    let error = api
        .fx
        .service
        .home_remove(
            &api.fx.cx(admin(1)),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, ThreadsError::NotFound), "{error:?}");
}

#[tokio::test]
async fn home_an_adopted_reserved_profile_is_cleared_locally_and_can_then_be_unpaired() {
    let api = dials_api().await;
    let fx = &api.fx;
    let old = confirmed(&api).await;
    let server = Uuid::now_v7();
    reserve(fx, old.id, server).await;
    let follow = fx.service.runner_follow(&fx.cx(admin(1))).await.unwrap();
    assert!(
        follow
            .iter()
            .any(|f| f.name == old.profile && f.this_machine),
        "{follow:?}"
    );
    // The same backend pairs again onto its profile and the admin confirms it.
    let new = paired_with(&api, meta(), json!({"adopt": old.profile})).await;
    let r = confirm(&api, "sess-admin", new.id, &new.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(pairing_state(fx, old.id).await, "replaced");
    assert_eq!(reserved(fx, old.id).await, (true, Some(server)));
    let r = unpair(&api, &old.profile).await;
    assert!(is_home_refusal(&r), "{} {}", r.status, r.body);
    assert_eq!(
        fx.service
            .home_remove(&fx.cx(admin(1)), old.id, server, Uuid::now_v7())
            .await
            .unwrap(),
        HomeRemoveOutcome::Removed
    );
    assert_eq!(reserved(fx, old.id).await, (false, None));
    let follow = fx.service.runner_follow(&fx.cx(admin(1))).await.unwrap();
    assert!(
        follow.iter().all(|f| !f.this_machine),
        "this_machine is false after the clear: {follow:?}"
    );
    let r = unpair(&api, &old.profile).await;
    assert_eq!(r.status, 200, "{} {}", r.status, r.body);
}

// T2b

/// An old reserved pairing (`l.p`) and its adoption replacement on the profile of a
/// DigitalOcean server with its 443 rule open.
async fn adopted_laptop() -> (Laptop, Pairing, Uuid) {
    let l = laptop().await;
    let server = Uuid::now_v7();
    reserve(&l.api.fx, l.p.id, server).await;
    let new = paired_with(&l.api, meta(), json!({"adopt": l.p.profile})).await;
    let r = confirm(&l.api, "sess-admin", new.id, &new.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(pairing_state(&l.api.fx, l.p.id).await, "replaced");
    (l, new, server)
}

#[tokio::test]
async fn home_clearing_an_old_pairing_keeps_the_rule_while_a_replacement_is_confirmed() {
    let (l, new, server) = adopted_laptop().await;
    let fx = &l.api.fx;
    assert_eq!(
        fx.service
            .home_remove(&fx.cx(admin(1)), l.p.id, server, Uuid::now_v7())
            .await
            .unwrap(),
        HomeRemoveOutcome::Removed
    );
    assert_eq!(reserved(fx, l.p.id).await, (false, None));
    assert_eq!(closes(fx), 0);
    assert_eq!(fx.cloud.open_ports(&l.tag), vec![443]);
    let rows = audit_rows(fx, "threads.runner_home_cleared").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(details_of(&rows)[0]["firewall"], "kept");
    assert_eq!(pairing_state(fx, new.id).await, "confirmed");
}

#[tokio::test]
async fn home_clearing_an_old_pairing_keeps_the_rule_while_another_pairing_is_reserved() {
    let (l, new, server) = adopted_laptop().await;
    let fx = &l.api.fx;
    // The replacement ended too, but a newer install reserved it.
    set_state(fx, new.id, "replaced").await;
    reserve(fx, new.id, Uuid::now_v7()).await;
    fx.service
        .home_remove(&fx.cx(admin(1)), l.p.id, server, Uuid::now_v7())
        .await
        .unwrap();
    assert_eq!(closes(fx), 0);
    assert_eq!(fx.cloud.open_ports(&l.tag), vec![443]);
    let rows = audit_rows(fx, "threads.runner_home_cleared").await;
    assert_eq!(details_of(&rows)[0]["firewall"], "kept");
}

#[tokio::test]
async fn home_clearing_an_old_pairing_closes_the_rule_once_no_other_pairing_is_live_or_reserved() {
    let (l, new, server) = adopted_laptop().await;
    let fx = &l.api.fx;
    set_state(fx, new.id, "cancelled").await;
    fx.service
        .home_remove(&fx.cx(admin(1)), l.p.id, server, Uuid::now_v7())
        .await
        .unwrap();
    assert_eq!(closes(fx), 1);
    assert_eq!(fx.cloud.open_ports(&l.tag), Vec::<u16>::new());
    let rows = audit_rows(fx, "threads.runner_home_cleared").await;
    assert_eq!(details_of(&rows)[0]["firewall"], "closed");
}

#[tokio::test]
async fn home_clear_ended_clears_an_ended_pair_only_and_is_idempotent() {
    let l = laptop().await;
    let (api, ended) = (&l.api, &l.p);
    let fx = &api.fx;
    let live = confirmed(api).await;
    let pending = paired(api).await;
    let wrong = confirmed(api).await;
    let (se, sl, sp, sw) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    for (p, s) in [(ended, se), (&live, sl), (&pending, sp), (&wrong, sw)] {
        reserve(fx, p.id, s).await;
    }
    set_state(fx, ended.id, "replaced").await;
    set_state(fx, wrong.id, "cancelled").await;
    let homes = [
        left(ended.id, se),
        left(live.id, sl),
        left(pending.id, sp),
        left(wrong.id, Uuid::now_v7()),
        left(Uuid::now_v7(), Uuid::now_v7()),
    ];
    let cx = fx.cx(admin(1));
    assert_eq!(fx.service.home_clear_ended(&cx, &homes).await.unwrap(), 1);
    assert_eq!(reserved(fx, ended.id).await, (false, None));
    assert_eq!(reserved(fx, live.id).await, (true, Some(sl)));
    assert_eq!(reserved(fx, pending.id).await, (true, Some(sp)));
    assert_eq!(reserved(fx, wrong.id).await, (true, Some(sw)));
    let rows = audit_rows(fx, "threads.runner_home_cleared").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(closes(fx), 1, "no other pairing of its profile is live");
    // Again: nothing.
    assert_eq!(fx.service.home_clear_ended(&cx, &homes).await.unwrap(), 0);
    assert_eq!(audit_rows(fx, "threads.runner_home_cleared").await.len(), 1);
    assert_eq!(closes(fx), 1);
}

/// A second profile, with a confirmed pairing, that is a member of the same cloud server.
async fn second_member(l: &Laptop) -> Pairing {
    let b = confirmed(&l.api).await;
    sqlx::query(
        "INSERT INTO threads.cloud_server_member
            (server_id, profile, fingerprint, backend_identity, added_at)
         VALUES ($1, $2, 'SHA256:y', 'docker:y', now())",
    )
    .bind(l.cloud_server)
    .bind(&b.profile)
    .execute(l.api.fx.test.admin())
    .await
    .unwrap();
    b
}

#[tokio::test]
async fn home_clearing_keeps_the_rule_while_another_profile_of_the_server_is_live_or_reserved() {
    for reserved_too in [false, true] {
        let l = laptop().await;
        let fx = &l.api.fx;
        let b = second_member(&l).await;
        let server = Uuid::now_v7();
        reserve(fx, l.p.id, server).await;
        set_state(fx, l.p.id, "replaced").await;
        if reserved_too {
            reserve(fx, b.id, Uuid::now_v7()).await;
            set_state(fx, b.id, "replaced").await;
        }
        fx.service
            .home_remove(&fx.cx(admin(1)), l.p.id, server, Uuid::now_v7())
            .await
            .unwrap();
        assert_eq!(reserved(fx, l.p.id).await, (false, None));
        assert_eq!(closes(fx), 0, "reserved_too={reserved_too}");
        assert_eq!(fx.cloud.open_ports(&l.tag), vec![443]);
        let rows = audit_rows(fx, "threads.runner_home_cleared").await;
        assert_eq!(details_of(&rows)[0]["firewall"], "kept");
        // Once the other profile's pairing is ended and unreserved, a later clear closes it.
        let again = Uuid::now_v7();
        reserve(fx, l.p.id, again).await;
        sqlx::query(
            "UPDATE threads.runner_pairing SET state = 'cancelled', home_reserved_at = NULL,
                home_server = NULL WHERE id = $1",
        )
        .bind(b.id)
        .execute(fx.test.admin())
        .await
        .unwrap();
        fx.service
            .home_remove(&fx.cx(admin(1)), l.p.id, again, Uuid::now_v7())
            .await
            .unwrap();
        assert_eq!(closes(fx), 1);
        assert_eq!(fx.cloud.open_ports(&l.tag), Vec::<u16>::new());
    }
}

// OV4g4 T2

#[tokio::test]
async fn home_link_elsewhere_is_true_only_for_a_confirmed_connected_pairing_without_a_channel_here()
{
    let api = dials_api().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    let cx = fx.cx(admin(1));
    // Not connected anywhere.
    assert!(!fx.service.home_link_elsewhere(&cx, p.id).await.unwrap());
    // Another process recorded the link as connected; this one holds no channel.
    sqlx::query("UPDATE threads.runner_pairing SET link_state = 'connected' WHERE id = $1")
        .bind(p.id)
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(fx.service.home_link_elsewhere(&cx, p.id).await.unwrap());
    assert!(
        fx.service
            .home_link_elsewhere(&fx.system_cx(), p.id)
            .await
            .unwrap()
    );
    // A pending pairing, however its link reads.
    let pending = paired(&api).await;
    sqlx::query("UPDATE threads.runner_pairing SET link_state = 'connected' WHERE id = $1")
        .bind(pending.id)
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(
        !fx.service
            .home_link_elsewhere(&cx, pending.id)
            .await
            .unwrap()
    );
    // An ended one.
    set_state(fx, p.id, "replaced").await;
    assert!(!fx.service.home_link_elsewhere(&cx, p.id).await.unwrap());
    // An unknown one.
    let error = fx
        .service
        .home_link_elsewhere(&cx, Uuid::now_v7())
        .await
        .unwrap_err();
    assert!(matches!(error, ThreadsError::NotFound), "{error:?}");
}

#[tokio::test]
async fn home_link_elsewhere_is_false_with_the_channel_here_and_refuses_an_agent_and_a_member() {
    let h = start(V3).await;
    let fx = h.fx();
    assert!(
        !fx.service
            .home_link_elsewhere(&h.admin_cx(), h.p.id)
            .await
            .unwrap()
    );
    for cx in [agent_cx(fx), fx.cx(member(2)), fx.cx(guest(3))] {
        let error = fx
            .service
            .home_link_elsewhere(&cx, h.p.id)
            .await
            .unwrap_err();
        assert!(matches!(error, ThreadsError::Forbidden), "{error:?}");
    }
    h.world.stop().await;
}

#[tokio::test]
async fn home_remove_the_machine_reporting_ready_audits_the_clear_once_with_the_rule_closed() {
    let (h, _watcher, server, tag) = laptop_home().await;
    let fx = h.fx();
    let HomeInstallOutcome::Started { grant, .. } = h.install(server).await.unwrap() else {
        panic!("started");
    };
    for _ in 0..2 {
        assert_eq!(
            fx.service
                .home_remove(&h.admin_cx(), h.p.id, server, grant)
                .await
                .unwrap(),
            HomeRemoveOutcome::Removed
        );
    }
    assert_eq!(fx.cloud.open_ports(&tag), Vec::<u16>::new());
    let rows = audit_rows(fx, "threads.runner_home_cleared").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, "success");
    let d = &details_of(&rows)[0];
    assert_eq!(d["operation"], "remove");
    assert_eq!(d["pairing"], h.p.id.to_string());
    assert_eq!(d["server"], server.to_string());
    assert_eq!(d["reason"], "removed");
    assert_eq!(d["firewall"], "closed");
    h.world.stop().await;
}

#[tokio::test]
async fn home_remove_status_the_machine_reporting_ready_audits_the_clear_once() {
    let (h, watcher, server, _tag) = laptop_home().await;
    let fx = h.fx();
    let HomeInstallOutcome::Started { grant, .. } = h.install(server).await.unwrap() else {
        panic!("started");
    };
    *watcher.removal_state.lock().unwrap() = InstallState::Queued;
    let HomeRemoveOutcome::Pending { grant: removal } = fx
        .service
        .home_remove(&h.admin_cx(), h.p.id, server, grant)
        .await
        .unwrap()
    else {
        panic!("pending");
    };
    assert!(
        audit_rows(fx, "threads.runner_home_cleared")
            .await
            .is_empty()
    );
    *watcher.removal_state.lock().unwrap() = InstallState::Ready;
    for _ in 0..2 {
        assert_eq!(
            fx.service
                .home_remove_status(&h.admin_cx(), h.p.id, server, removal)
                .await
                .unwrap(),
            HomeRemoveOutcome::Removed
        );
    }
    let rows = audit_rows(fx, "threads.runner_home_cleared").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let d = &details_of(&rows)[0];
    assert_eq!(d["operation"], "remove_status");
    assert_eq!(d["pairing"], h.p.id.to_string());
    assert_eq!(d["server"], server.to_string());
    assert_eq!(d["reason"], "removed");
    assert_eq!(d["firewall"], "closed");
    h.world.stop().await;
}

#[tokio::test]
async fn home_remove_of_a_machine_with_no_firewall_audits_the_clear_with_no_rule() {
    let h = start(V3).await;
    let fx = h.fx();
    let server = Uuid::now_v7();
    let HomeInstallOutcome::Started { grant, .. } = h.install(server).await.unwrap() else {
        panic!("started");
    };
    assert_eq!(
        fx.service
            .home_remove(&h.admin_cx(), h.p.id, server, grant)
            .await
            .unwrap(),
        HomeRemoveOutcome::Removed
    );
    let rows = audit_rows(fx, "threads.runner_home_cleared").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let d = &details_of(&rows)[0];
    assert_eq!(d["reason"], "removed");
    assert_eq!(d["firewall"], "none");
    h.world.stop().await;
}
