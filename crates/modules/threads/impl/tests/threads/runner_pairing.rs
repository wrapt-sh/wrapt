//! OV4b T2 and T3: pending pairings by code and by token, the disabled
//! profile and its bound account, the claim and status routes of the sandbox listener, the token
//! response that is shown once, and the installer script. The machine is in-process: the real
//! `wrapt_runner_pairing::server::machine_router` on a loopback port.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_runner_pairing::server::machine_router_with_interval;
use wrapt_runner_pairing::{
    ClaimRequest, MachineKey, MachineSession, Metadata, PairingCode, PairingToken, canonical_json,
    sign_claim, sign_status,
};
use wrapt_threads::runner::pairing::{
    LinkDirectionSetting, PairingRuntime, PairingSettings, service,
};
use wrapt_threads::runner::{NewProfile, create_profile};
use wrapt_threads::sandbox::pairing_router;
use wrapt_threads_api::{
    AllowedFor, DiscoveredMachine, PairMachineInput, PairingTokenInput, ThreadsError,
};

use super::support::http::Api;
use super::support::*;

pub(super) const PAIRINGS: &str = "/api/v1/admin/runner-pairings";
pub(super) const TOKENS: &str = "/api/v1/admin/runner-pairing-tokens";
pub(super) const INSTALLER_URI: &str = "/api/v1/admin/runner-pairing-installer";
pub(super) const DISCOVER: &str = "/api/v1/admin/runner-pairings:discover";

pub(super) fn meta() -> Metadata {
    Metadata {
        hostname: "build-1.example".to_owned(),
        kind: "docker".to_owned(),
        backend_identity: "docker:9f3a7c1e-fictional".to_owned(),
        capabilities: json!({"docker_in_thread": "unprivileged", "isolation": "container"}),
        docker_host: "unix:///var/run/docker.sock".to_owned(),
        k8s: None,
        link: None,
    }
}

/// An in-process machine showing a one-time code.
pub(super) struct Machine {
    pub(super) addr: SocketAddr,
    pub(super) key: Arc<MachineKey>,
    pub(super) code: PairingCode,
    pub(super) joined: Arc<Mutex<Vec<wrapt_runner_pairing::Joined>>>,
}

impl Machine {
    pub(super) fn address(&self) -> String {
        self.addr.to_string()
    }
    pub(super) fn code(&self) -> String {
        self.code.display()
    }
}

pub(super) async fn machine(fx: &Fx, metadata: Metadata) -> Machine {
    let clock = fx.clock.clone();
    let now = move || SystemTime::from(clock.now().as_jiff());
    let key = Arc::new(MachineKey::generate().unwrap());
    let session = Arc::new(Mutex::new(MachineSession::new(now()).unwrap()));
    let code = session.lock().unwrap().current_code(now()).unwrap();
    let joined = Arc::new(Mutex::new(Vec::new()));
    let sink = joined.clone();
    // No pause between two `hello`s: the tests pair repeatedly from one address.
    let app = machine_router_with_interval(
        session,
        key.clone(),
        move || metadata.clone(),
        move |j| sink.lock().unwrap().push(j),
        now,
        Duration::ZERO,
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    Machine {
        addr,
        key,
        code,
        joined,
    }
}

pub(super) async fn pair(
    api: &Api,
    session: &str,
    address: &str,
    code: &str,
    extra: Value,
) -> super::support::http::Reply {
    let mut body = json!({"address": address, "code": code});
    if let Some(extra) = extra.as_object() {
        for (k, v) in extra {
            body[k] = v.clone();
        }
    }
    api.call_as_session(session, "POST", PAIRINGS, PAIRINGS, &[], Some(body))
        .await
}

pub(super) fn step_up_admin(fx: &Fx) -> Principal {
    Principal::new(user(4), Role::Admin, PrincipalKind::Session).with_auth_time(fx.now())
}

pub(super) async fn count(fx: &Fx, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

pub(super) async fn live_runner_accounts(fx: &Fx) -> i64 {
    count(
        fx,
        "SELECT count(*) FROM identity.service_account WHERE name LIKE 'runner-%' AND revoked_at IS NULL",
    )
    .await
}

pub(super) async fn all_runner_accounts(fx: &Fx) -> i64 {
    count(
        fx,
        "SELECT count(*) FROM identity.service_account WHERE name LIKE 'runner-%'",
    )
    .await
}

async fn nothing_created(fx: &Fx, baseline_profiles: i64) {
    assert_eq!(
        count(fx, "SELECT count(*) FROM threads.runner_pairing").await,
        0
    );
    assert_eq!(
        count(fx, "SELECT count(*) FROM threads.runner_profile").await,
        baseline_profiles
    );
    assert_eq!(live_runner_accounts(fx).await, 0);
}

pub(super) async fn profiles(fx: &Fx) -> i64 {
    count(fx, "SELECT count(*) FROM threads.runner_profile").await
}

pub(super) async fn audit_rows(fx: &Fx, action: &str) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT outcome, details::text FROM audit.entry WHERE action = $1 ORDER BY occurred_at",
    )
    .bind(action)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

pub(super) fn now_secs(fx: &Fx) -> i64 {
    fx.now().as_jiff().as_second()
}

// --- pairing with a code ---------------------------------------------------------------------

#[tokio::test]
async fn a_pairing_with_the_right_code_creates_a_disabled_bound_profile_and_no_token() {
    let api = Api::new().await;
    let fx = &api.fx;
    let baseline = profiles(fx).await;
    let m = machine(fx, meta()).await;

    let r = pair(&api, "sess-admin", &m.address(), &m.code(), json!({})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["state"], "pending");
    assert_eq!(r.body["method"], "code");
    assert_eq!(r.body["adopting"], false);
    assert_eq!(r.body["fingerprint"], m.key.fingerprint());
    assert_eq!(r.body["hostname"], "build-1.example");
    assert_eq!(r.body["kind"], "docker");
    assert_eq!(r.body["backend_identity"], "docker:9f3a7c1e-fictional");
    assert_eq!(r.body["address"], m.address());
    assert!(r.body["confirmed_at"].is_null());
    let text = r.body.to_string();
    assert!(!text.contains(&m.code().replace('-', "")), "{text}");
    let name = r.body["profile"].as_str().unwrap().to_owned();
    assert_eq!(name, "build-1", "derived from the host name");
    assert_eq!(profiles(fx).await, baseline + 1);

    // The profile: explicit, disabled, from the machine's own report.
    let (kind, enabled, implicit, cross, identity, config, caps): (
        String,
        bool,
        bool,
        String,
        Option<String>,
        Value,
        Value,
    ) = sqlx::query_as(
        "SELECT kind, enabled, implicit, cross_thread, backend_identity, config, capabilities
             FROM threads.runner_profile WHERE name = $1",
    )
    .bind(&name)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(kind, "docker");
    assert!(!enabled, "a pairing never enables the profile");
    assert!(!implicit);
    assert_eq!(
        cross, "isolated",
        "derived from the capabilities, as announce does"
    );
    assert_eq!(identity.as_deref(), Some("docker:9f3a7c1e-fictional"));
    assert_eq!(config["host"], "unix:///var/run/docker.sock");
    assert_eq!(config["guest_core_url"], "http://10.209.255.1:8081");
    assert!(config.get("paired").is_none(), "{config}");
    assert_eq!(caps["docker_in_thread"], "unprivileged");

    // The account: named by the pairing, bound to the profile, holding no live token.
    let id: Uuid = r.body["id"].as_str().unwrap().parse().unwrap();
    let account = format!("runner-{}", id.simple());
    let bound: Vec<String> =
        sqlx::query_scalar("SELECT account FROM threads.runner_binding WHERE profile = $1")
            .bind(&name)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(bound, vec![account.clone()]);
    let (account_id, scopes): (Uuid, Vec<String>) = sqlx::query_as(
        "SELECT id, scopes FROM identity.service_account WHERE name = $1 AND revoked_at IS NULL",
    )
    .bind(&account)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(scopes, vec!["sandbox:admin".to_owned()]);
    let live_tokens = count(
        fx,
        &format!(
            "SELECT count(*) FROM identity.service_account_token WHERE account_id = '{account_id}' AND revoked_at IS NULL"
        ),
    )
    .await;
    assert_eq!(live_tokens, 0, "no token exists before confirmation");

    // The pairing row records the key and the fingerprint; the machine knows what it joined.
    let (state, method, fp, by): (String, String, String, Option<Uuid>) = sqlx::query_as(
        "SELECT state, method, fingerprint, created_by FROM threads.runner_pairing WHERE id = $1",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!((state.as_str(), method.as_str()), ("pending", "code"));
    assert_eq!(fp, m.key.fingerprint());
    assert_eq!(by, Some(user(4).as_uuid()));
    let joined = m.joined.lock().unwrap().clone();
    assert_eq!(joined.len(), 1);
    assert_eq!(joined[0].pairing_id, id.to_string());
    assert_eq!(joined[0].core_url, "https://core.wrapt.example");

    // Audit and event.
    let paired = audit_rows(fx, "threads.runner_paired").await;
    assert_eq!(paired.len(), 1);
    assert_eq!(paired[0].0, "success");
    assert!(
        paired[0].1.contains(&m.key.fingerprint()),
        "{}",
        paired[0].1
    );
    let events = fx.events("threads.runner.changed").await;
    assert!(
        events.iter().any(|e| {
            let payload: Value = sqlx::Row::get(e, "payload");
            payload["action"] == "paired" && payload["name"] == name.as_str()
        }),
        "a paired event"
    );

    // The profile shows its pairing; the pairing is listed.
    let view = api
        .call_as_session(
            "sess-admin",
            "GET",
            "/api/v1/admin/runners/{name}",
            &format!("/api/v1/admin/runners/{name}"),
            &[],
            None,
        )
        .await;
    assert_eq!(view.status, 200, "{}", view.body);
    assert_eq!(view.body["enabled"], false);
    assert_eq!(view.body["pairing"]["state"], "pending");
    assert_eq!(view.body["pairing"]["fingerprint"], m.key.fingerprint());
    assert_eq!(view.body["pairing"]["hostname"], "build-1.example");
    let list = api
        .call_as_session("sess-admin", "GET", PAIRINGS, PAIRINGS, &[], None)
        .await;
    assert_eq!(list.status, 200, "{}", list.body);
    assert_eq!(list.body["pairings"][0]["id"], id.to_string());
}

#[tokio::test]
async fn a_wrong_code_is_refused_and_audited_without_the_code() {
    let api = Api::new().await;
    let fx = &api.fx;
    let baseline = profiles(fx).await;
    let m = machine(fx, meta()).await;
    let wrong = PairingCode::generate().unwrap();

    let r = pair(
        &api,
        "sess-admin",
        &m.address(),
        &wrong.display(),
        json!({"name": "build-1"}),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.reason(), "pairing_code_invalid", "{}", r.body);
    nothing_created(fx, baseline).await;
    assert_eq!(
        all_runner_accounts(fx).await,
        0,
        "no account for a refused code"
    );

    let rows = audit_rows(fx, "threads.runner_pairing_refused").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "failed");
    let details = &rows[0].1;
    assert!(details.contains("code_invalid"), "{details}");
    for code in [wrong.display(), wrong.normalized().to_owned(), m.code()] {
        assert!(
            !details.contains(&code),
            "the audit row names a code: {details}"
        );
    }
    assert!(!r.body.to_string().contains(wrong.normalized()));
    // The machine still takes the right code.
    let ok = pair(
        &api,
        "sess-admin",
        &m.address(),
        &m.code(),
        json!({"name": "build-1"}),
    )
    .await;
    assert_eq!(ok.status, 201, "{}", ok.body);
}

#[tokio::test]
async fn an_expired_code_is_refused() {
    let fx = Fx::new().await;
    let baseline = profiles(&fx).await;
    let m = machine(&fx, meta()).await;
    fx.advance(11 * 60);
    let svc = service(fx.deps.clone());
    let err = svc
        .pair_machine(
            &fx.cx(step_up_admin(&fx)),
            PairMachineInput {
                address: m.address(),
                code: m.code(),
                name: None,
                adopt: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err, ThreadsError::PairingCodeInvalid);
    nothing_created(&fx, baseline).await;
    assert!(m.joined.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_sixth_attempt_of_one_admin_within_a_minute_is_rate_limited() {
    let api = Api::new_relaxed().await;
    let fx = &api.fx;
    let m = machine(fx, meta()).await;
    let wrong = PairingCode::generate().unwrap().display();
    for n in 1..=5 {
        let r = pair(&api, "sess-admin", &m.address(), &wrong, json!({})).await;
        assert_eq!(r.status, 422, "attempt {n}: {}", r.body);
    }
    let r = pair(&api, "sess-admin", &m.address(), &wrong, json!({})).await;
    assert_eq!(r.status, 429, "{}", r.body);
    assert_eq!(r.code(), "rate_limited");
    assert!(
        r.body["detail"].as_str().unwrap().contains("try again"),
        "{}",
        r.body
    );
    assert!(r.headers.get("retry-after").is_some());
    // Charged before dialing: the machine saw five attempts, not six, and the right code was
    // never presented.
    assert!(m.joined.lock().unwrap().is_empty());
    // A minute later the bucket has refilled: the next attempt is dialed (and refused as a code).
    fx.advance(60);
    let r = pair(&api, "sess-admin", &m.address(), &wrong, json!({})).await;
    assert_eq!(r.status, 422, "{}", r.body);
}

#[tokio::test]
async fn members_agents_and_old_sign_ins_are_refused_on_every_route() {
    let api = Api::new().await;
    let fx = &api.fx;
    let baseline = profiles(fx).await;
    let m = machine(fx, meta()).await;
    let body = json!({"address": m.address(), "code": m.code()});

    // A member and an agent are refused on every pairing route, and nothing is dialed.
    for (method, path, template, payload) in [
        ("POST", PAIRINGS, PAIRINGS, Some(body.clone())),
        ("POST", TOKENS, TOKENS, Some(json!({}))),
        ("GET", PAIRINGS, PAIRINGS, None),
        (
            "POST",
            DISCOVER,
            "/api/v1/admin/runner-pairings:discover",
            Some(json!({})),
        ),
    ] {
        let member = api
            .call_as_session("sess-ann", method, template, path, &[], payload.clone())
            .await;
        assert_eq!(
            member.status, 403,
            "member {method} {path}: {}",
            member.body
        );
        let agent = api
            .call("tok-agent", method, template, path, &[], payload.clone())
            .await;
        assert_eq!(agent.status, 403, "agent {method} {path}: {}", agent.body);
    }
    // An admin without a fresh sign-in may not pair or create a token.
    let r = pair(&api, "sess-admin-old", &m.address(), &m.code(), json!({})).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.code(), "step_up_required");
    let r = api
        .call_as_session(
            "sess-admin-old",
            "POST",
            TOKENS,
            TOKENS,
            &[],
            Some(json!({})),
        )
        .await;
    assert_eq!(r.code(), "step_up_required", "{}", r.body);
    // A token is not a session.
    let r = api
        .call("tok-admin", "POST", PAIRINGS, PAIRINGS, &[], Some(body))
        .await;
    assert_eq!(r.code(), "step_up_required", "{}", r.body);
    nothing_created(fx, baseline).await;
    assert!(m.joined.lock().unwrap().is_empty(), "nothing was dialed");
    // Reading needs no sign-in.
    let r = api
        .call_as_session("sess-admin-old", "GET", PAIRINGS, PAIRINGS, &[], None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    // The code is still good.
    let ok = pair(&api, "sess-admin", &m.address(), &m.code(), json!({})).await;
    assert_eq!(ok.status, 201, "{}", ok.body);
}

#[tokio::test]
async fn a_machine_reporting_host_or_another_kind_is_refused_and_nothing_is_created() {
    for (kind, reason) in [
        ("host", "paired_host_refused"),
        ("k8s", "paired_kind_refused"),
    ] {
        let api = Api::new().await;
        let fx = &api.fx;
        let baseline = profiles(fx).await;
        let m = machine(
            fx,
            Metadata {
                kind: kind.to_owned(),
                ..meta()
            },
        )
        .await;
        let r = pair(&api, "sess-admin", &m.address(), &m.code(), json!({})).await;
        assert_eq!(r.status, 422, "{kind}: {}", r.body);
        assert_eq!(r.reason(), reason, "{}", r.body);
        nothing_created(fx, baseline).await;
        let rows = audit_rows(fx, "threads.runner_pairing_refused").await;
        assert_eq!(rows.len(), 1);
        assert!(rows[0].1.contains(reason), "{}", rows[0].1);
    }
}

#[tokio::test]
async fn a_failed_threads_transaction_leaves_no_profile_no_pairing_and_a_revoked_account() {
    let api = Api::new().await;
    let fx = &api.fx;
    let baseline = profiles(fx).await;
    // Another pairing holds the name (its profile row is not there yet), so the pairing's own
    // transaction fails after the account was made.
    sqlx::query(
        "INSERT INTO threads.runner_pairing
            (id, profile, method, state, public_key, fingerprint, hostname, kind, backend_identity,
             account_id, account_name, created_at)
         VALUES ($1, 'taken-name', 'code', 'pending', 'k', 'SHA256:x', 'h', 'docker', 'docker:x',
                 $2, 'runner-planted', now())",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let m = machine(fx, meta()).await;
    let r = pair(
        &api,
        "sess-admin",
        &m.address(),
        &m.code(),
        json!({"name": "taken-name"}),
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.code(), "conflict");
    assert_eq!(
        count(fx, "SELECT count(*) FROM threads.runner_pairing").await,
        1,
        "only the planted row"
    );
    assert_eq!(profiles(fx).await, baseline);
    assert_eq!(live_runner_accounts(fx).await, 0);
    assert_eq!(
        all_runner_accounts(fx).await,
        1,
        "the account was made, then revoked"
    );
    // The machine had already consumed its code, which is the cost of a conflict after the dial.
    assert_eq!(m.joined.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_taken_profile_name_is_a_conflict_before_anything_is_dialed() {
    let api = Api::new().await;
    let fx = &api.fx;
    let m = machine(fx, meta()).await;
    let r = pair(
        &api,
        "sess-admin",
        &m.address(),
        &m.code(),
        json!({"name": "default"}),
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert!(m.joined.lock().unwrap().is_empty());
    let r = pair(
        &api,
        "sess-admin",
        &m.address(),
        &m.code(),
        json!({"name": "Bad Name"}),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.body);
    let r = pair(
        &api,
        "sess-admin",
        "http://evil.example/x",
        &m.code(),
        json!({}),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(all_runner_accounts(fx).await, 0);
}

#[tokio::test]
async fn pairing_is_unavailable_without_core_url_and_the_token_without_the_installer_settings() {
    let fx = Fx::new().await;
    let m = machine(&fx, meta()).await;
    let mut deps = fx.deps.clone();
    // OV4c: without core_url `auto` is `wrapt_dials` and works; a machine that must dial Wrapt
    // (`runner_dials`) needs the address.
    deps.pairing = Arc::new(PairingRuntime::new(PairingSettings {
        link_direction: LinkDirectionSetting::RunnerDials,
        ..PairingSettings::default()
    }));
    let svc = service(deps.clone());
    let cx = fx.cx(step_up_admin(&fx));
    let err = svc
        .pair_machine(
            &cx,
            PairMachineInput {
                address: m.address(),
                code: m.code(),
                name: None,
                adopt: None,
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, ThreadsError::PairingUnavailable(ref t) if t.contains("core_url")),
        "{err:?}"
    );
    let err = svc
        .create_pairing_token(&cx, PairingTokenInput::default())
        .await
        .unwrap_err();
    assert!(
        matches!(err, ThreadsError::PairingUnavailable(_)),
        "{err:?}"
    );
    assert!(m.joined.lock().unwrap().is_empty());

    // Only the installer settings missing: the code flow works, the token flow says what is missing.
    let mut settings = fx.deps.pairing.settings().clone();
    settings.runner_binary_url = None;
    settings.thread_image = None;
    deps.pairing = Arc::new(PairingRuntime::new(settings));
    let svc = service(deps);
    let err = svc
        .create_pairing_token(&cx, PairingTokenInput::default())
        .await
        .unwrap_err();
    let ThreadsError::PairingUnavailable(text) = err else {
        panic!("expected pairing_unavailable");
    };
    assert!(
        text.contains("runner_binary_url") && text.contains("thread_image"),
        "{text}"
    );
    assert!(!text.contains("core_url"));
    assert_eq!(
        count(&fx, "SELECT count(*) FROM threads.runner_pairing_token").await,
        0
    );
}

#[tokio::test]
async fn an_unreachable_machine_is_a_502() {
    let api = Api::new().await;
    let fx = &api.fx;
    let baseline = profiles(fx).await;
    // A port nothing listens on.
    let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = probe.local_addr().unwrap();
    drop(probe);
    let code = PairingCode::generate().unwrap().display();
    let r = pair(&api, "sess-admin", &addr.to_string(), &code, json!({})).await;
    assert_eq!(r.status, 502, "{}", r.body);
    assert_eq!(r.reason(), "machine_unreachable");
    nothing_created(fx, baseline).await;
    let rows = audit_rows(fx, "threads.runner_pairing_refused").await;
    assert!(rows[0].1.contains("machine_unreachable"));
}

// --- adoption ---------------------------------------------------------------------------------

pub(super) async fn home_profile(fx: &Fx) {
    create_profile(
        &fx.deps,
        &NewProfile {
            name: "home".to_owned(),
            kind: "docker".to_owned(),
            config: json!({"host": "tcp://10.0.0.9:2376"}),
            secret_refs: json!({}),
            capabilities: json!({"docker_in_thread": "unprivileged"}),
            backend_identity: Some("docker:9f3a7c1e-fictional".to_owned()),
            allowed_for: AllowedFor::default(),
            enabled: true,
            by: None,
        },
    )
    .await
    .unwrap();
    fx.live_as("home", "static-control", None).await;
}

#[tokio::test]
async fn adopting_a_profile_with_the_same_backend_changes_nothing_until_confirmation() {
    let api = Api::new().await;
    let fx = &api.fx;
    home_profile(fx).await;
    let before: (bool, Value, i64) = sqlx::query_as(
        "SELECT enabled, config, version FROM threads.runner_profile WHERE name = 'home'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    let m = machine(fx, meta()).await;
    let r = pair(
        &api,
        "sess-admin",
        &m.address(),
        &m.code(),
        json!({"adopt": "home"}),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["adopting"], true);
    assert_eq!(r.body["profile"], "home");
    let after: (bool, Value, i64) = sqlx::query_as(
        "SELECT enabled, config, version FROM threads.runner_profile WHERE name = 'home'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(before, after, "the profile is untouched until confirmation");
    let bound: Vec<String> = sqlx::query_scalar(
        "SELECT account FROM threads.runner_binding WHERE profile = 'home' ORDER BY account",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        bound,
        vec!["static-control".to_owned()],
        "the old controller keeps it"
    );
    assert_eq!(live_runner_accounts(fx).await, 1);
    // A second pending pairing of the same profile is a conflict, and its account is revoked.
    let m2 = machine(fx, meta()).await;
    let r = pair(
        &api,
        "sess-admin",
        &m2.address(),
        &m2.code(),
        json!({"adopt": "home"}),
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(live_runner_accounts(fx).await, 1);
    assert_eq!(
        count(fx, "SELECT count(*) FROM threads.runner_pairing").await,
        1
    );
}

#[tokio::test]
async fn adopting_needs_a_docker_profile_on_the_same_backend() {
    let api = Api::new().await;
    let fx = &api.fx;
    home_profile(fx).await;
    // Another daemon: refused after the dial, nothing created.
    let other = machine(
        fx,
        Metadata {
            backend_identity: "docker:another-daemon".to_owned(),
            ..meta()
        },
    )
    .await;
    let r = pair(
        &api,
        "sess-admin",
        &other.address(),
        &other.code(),
        json!({"adopt": "home"}),
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "runner_identity_changed");
    assert_eq!(
        count(fx, "SELECT count(*) FROM threads.runner_pairing").await,
        0
    );
    assert_eq!(live_runner_accounts(fx).await, 0);
    // Not a Docker profile, an unknown one, and the managed local runner.
    let m = machine(fx, meta()).await;
    for adopt in ["default", "missing", "managed-local"] {
        let r = pair(
            &api,
            "sess-admin",
            &m.address(),
            &m.code(),
            json!({"adopt": adopt}),
        )
        .await;
        assert_eq!(r.status, 422, "{adopt}: {}", r.body);
    }
    assert!(m.joined.lock().unwrap().is_empty());
    let r = pair(
        &api,
        "sess-admin",
        &m.address(),
        &m.code(),
        json!({"adopt": "home", "name": "x"}),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.body);
}

// --- discovery --------------------------------------------------------------------------------

#[tokio::test]
async fn discover_lists_the_machines_found_and_needs_no_step_up() {
    let mut api = Api::new().await;
    // Rebuild the app over deps with a finder.
    let mut deps = api.fx.deps.clone();
    let settings = deps.pairing.settings().clone();
    deps.pairing = Arc::new(PairingRuntime::new(settings).with_finder(Arc::new(|| {
        Ok(vec![DiscoveredMachine {
            hostname: "nas.example".to_owned(),
            address: "192.0.2.7".to_owned(),
            port: 8097,
            fingerprint_hint: "AbCdEfGhIjKl".to_owned(),
        }])
    })));
    api.fx.deps = deps;
    let api = Api::over(api.fx).await;
    let r = api
        .call_as_session(
            "sess-admin-old",
            "POST",
            DISCOVER,
            DISCOVER,
            &[],
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["machines"][0]["hostname"], "nas.example");
    assert_eq!(r.body["machines"][0]["port"], 8097);
    assert_eq!(r.body["machines"][0]["fingerprint_hint"], "AbCdEfGhIjKl");
}

// --- the token and its cloud-init block --------------------------------------------------------

pub(super) async fn make_token(api: &Api, body: Value) -> super::support::http::Reply {
    api.call_as_session("sess-admin", "POST", TOKENS, TOKENS, &[], Some(body))
        .await
}

#[tokio::test]
async fn the_token_response_is_shown_once_and_the_block_keeps_the_token_in_a_private_file() {
    let api = Api::new().await;
    let fx = &api.fx;
    let r = make_token(&api, json!({})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.header("cache-control"), "no-store");
    let token = r.body["token"].as_str().unwrap().to_owned();
    assert!(token.starts_with("wrpt_pair_"), "{token}");
    let expires: wrapt_core::Timestamp = r.body["expires_at"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        expires.as_jiff().as_second(),
        now_secs(fx) + 3600,
        "60 minutes"
    );

    let block = r.body["cloud_init"].as_str().unwrap();
    assert!(block.starts_with("#cloud-config"), "{block}");
    assert_eq!(block.matches(&token).count(), 1, "the token appears once");
    // The entry that holds the token is the 0600 file.
    let lines: Vec<&str> = block.lines().collect();
    let at = lines.iter().position(|l| l.contains(&token)).unwrap();
    let entry = lines[..at]
        .iter()
        .rposition(|l| l.starts_with("  - path:"))
        .unwrap();
    assert!(
        lines[entry].contains("/root/wrapt-pairing-token"),
        "{}",
        lines[entry]
    );
    assert!(
        lines[entry..at]
            .iter()
            .any(|l| l.contains("permissions: '0600'"))
    );
    // The installer is the other file, executable by root only.
    let installer = lines
        .iter()
        .position(|l| l.starts_with("  - path: /root/wrapt-install.sh"))
        .unwrap();
    assert!(
        lines[installer..installer + 4]
            .iter()
            .any(|l| l.contains("permissions: '0700'"))
    );
    assert!(
        block.contains("IyEvdXNyL2Jpbi9lbnYgYmFzaA"),
        "the embedded installer, base64"
    );
    // The run command names the configuration and reads the token from the file.
    assert!(block.contains("--pairing-token-file, /root/wrapt-pairing-token"));
    assert!(block.contains("https://downloads.wrapt.example/wrapt-sandbox"));
    assert!(block.contains(&"a".repeat(64)));
    assert!(block.contains(&format!(
        "registry.example/wrapt/thread@sha256:{}",
        "b".repeat(64)
    )));
    assert!(block.contains("\"https://core.wrapt.example\""));

    let command = r.body["install_command"].as_str().unwrap();
    assert!(!command.contains(&token) && !command.contains("wrpt_pair_"));
    assert!(
        command.contains("curl -fsSL https://wrapt.example/runner/install.sh -o wrapt-install.sh")
    );
    assert!(
        command.contains("sudo bash wrapt-install.sh --runner --server https://core.wrapt.example")
    );
    assert!(command.contains("--sandbox-url https://downloads.wrapt.example/wrapt-sandbox"));
    assert!(command.contains(&format!("--sandbox-sha256 {}", "a".repeat(64))));
    // Only the hash (32 bytes) is stored, and the creation is audited without the token.
    let hash_len = count(
        fx,
        "SELECT length(token_hash)::bigint FROM threads.runner_pairing_token",
    )
    .await;
    assert_eq!(hash_len, 32);
    let audit = audit_rows(fx, "threads.runner_pairing_token_created").await;
    assert_eq!(audit.len(), 1);
    assert!(!audit[0].1.contains(&token));
}

#[tokio::test]
async fn the_idempotency_layer_keeps_neither_the_token_nor_the_block() {
    let api = Api::with_idempotency().await;
    let fx = &api.fx;
    let headers = [("Idempotency-Key", "pair-token-1")];
    let first = api
        .call_as_session(
            "sess-admin",
            "POST",
            TOKENS,
            TOKENS,
            &headers,
            Some(json!({})),
        )
        .await;
    assert_eq!(first.status, 201, "{}", first.body);
    let token = first.body["token"].as_str().unwrap().to_owned();
    assert_eq!(first.header("cache-control"), "no-store");
    let again = api
        .call_as_session(
            "sess-admin",
            "POST",
            TOKENS,
            TOKENS,
            &headers,
            Some(json!({})),
        )
        .await;
    assert_eq!(
        again.status, 409,
        "an omitted body is never replayed: {}",
        again.body
    );
    assert!(!again.body.to_string().contains(&token));
    assert!(!again.body.to_string().contains("cloud-config"));
    let stored: Vec<String> = sqlx::query_scalar("SELECT i::text FROM api.idempotency i")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert!(!stored.is_empty(), "the outcome is recorded");
    assert!(
        stored
            .iter()
            .all(|row| !row.contains(&token) && !row.contains("cloud-config")),
        "{stored:?}"
    );
}

// --- the claim route ---------------------------------------------------------------------------

pub(super) struct Claimed {
    pub(super) status: u16,
    pub(super) body: Value,
    pub(super) retry_after: Option<String>,
    pub(super) no_store: bool,
}

pub(super) async fn post_claim(fx: &Fx, request: &ClaimRequest, ip: &str) -> Claimed {
    post_json(
        fx,
        "/runner-pairing/v1/claim",
        serde_json::to_value(request).unwrap(),
        ip,
    )
    .await
}

async fn post_json(fx: &Fx, path: &str, body: Value, ip: &str) -> Claimed {
    let mut req = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::new(ip.parse().unwrap(), 40_000)));
    let res = tower::ServiceExt::oneshot(pairing_router(fx.deps.clone()), req)
        .await
        .unwrap();
    let status = res.status().as_u16();
    let retry_after = res
        .headers()
        .get(header::RETRY_AFTER)
        .map(|v| v.to_str().unwrap().to_owned());
    let no_store = res
        .headers()
        .get(header::CACHE_CONTROL)
        .is_some_and(|v| v == "no-store");
    let bytes = http_body_util::BodyExt::collect(res.into_body())
        .await
        .unwrap()
        .to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Claimed {
        status,
        body,
        retry_after,
        no_store,
    }
}

pub(super) async fn token_for(api: &Api, body: Value) -> PairingToken {
    let r = make_token(api, body).await;
    assert_eq!(r.status, 201, "{}", r.body);
    PairingToken::parse(r.body["token"].as_str().unwrap()).unwrap()
}

pub(super) fn claim_for(
    fx: &Fx,
    key: &MachineKey,
    token: &PairingToken,
    metadata: &Metadata,
) -> ClaimRequest {
    sign_claim(key, token, &canonical_json(metadata), now_secs(fx))
}

#[tokio::test]
async fn a_pairing_token_works_once_and_creates_the_same_pending_pairing() {
    let api = Api::new().await;
    let fx = &api.fx;
    let baseline = profiles(fx).await;
    let token = token_for(&api, json!({"name": "cloud-1"})).await;
    let key = MachineKey::generate().unwrap();
    let request = claim_for(fx, &key, &token, &meta());

    let first = post_claim(fx, &request, "198.51.100.7").await;
    assert_eq!(first.status, 200, "{}", first.body);
    assert!(first.no_store);
    assert_eq!(first.body["state"], "pending");
    let id: Uuid = first.body["pairing_id"].as_str().unwrap().parse().unwrap();

    // A disabled profile of the requested name, bound to the pairing's account, no live token.
    assert_eq!(profiles(fx).await, baseline + 1);
    let (enabled, host): (bool, Value) = sqlx::query_as(
        "SELECT enabled, config->'host' FROM threads.runner_profile WHERE name = 'cloud-1'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(!enabled);
    assert_eq!(host, json!("unix:///var/run/docker.sock"));
    let account = format!("runner-{}", id.simple());
    let bound: Vec<String> =
        sqlx::query_scalar("SELECT account FROM threads.runner_binding WHERE profile = 'cloud-1'")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(bound, vec![account.clone()]);
    assert_eq!(live_runner_accounts(fx).await, 1);
    let live_tokens = count(
        fx,
        &format!(
            "SELECT count(*) FROM identity.service_account_token t JOIN identity.service_account a \
             ON a.id = t.account_id WHERE a.name = '{account}' AND t.revoked_at IS NULL"
        ),
    )
    .await;
    assert_eq!(live_tokens, 0);
    // The pairing records the method, the source address, the key and the token's creator.
    let (method, address, fp, by): (String, Option<String>, String, Option<Uuid>) = sqlx::query_as(
        "SELECT method, address, fingerprint, created_by FROM threads.runner_pairing WHERE id = $1",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(method, "token");
    assert_eq!(address.as_deref(), Some("198.51.100.7"));
    assert_eq!(fp, key.fingerprint());
    assert_eq!(by, Some(user(4).as_uuid()));
    let (used, pairing, key_fp): (bool, Option<Uuid>, Option<String>) = sqlx::query_as(
        "SELECT used_at IS NOT NULL, pairing_id, key_fingerprint FROM threads.runner_pairing_token",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(used);
    assert_eq!(pairing, Some(id));
    assert_eq!(key_fp.as_deref(), Some(key.fingerprint().as_str()));
    assert_eq!(audit_rows(fx, "threads.runner_paired").await.len(), 1);

    // The same claim again (a lost response, a restart): the same pairing, nothing new.
    let again = post_claim(fx, &request, "198.51.100.7").await;
    assert_eq!(again.status, 200, "{}", again.body);
    assert_eq!(again.body["pairing_id"], first.body["pairing_id"]);
    assert_eq!(again.body["state"], "pending");
    assert_eq!(
        count(fx, "SELECT count(*) FROM threads.runner_pairing").await,
        1
    );
    assert_eq!(profiles(fx).await, baseline + 1);
    assert_eq!(all_runner_accounts(fx).await, 1);

    // The used token under another key is refused.
    let other = MachineKey::generate().unwrap();
    let stolen = post_claim(fx, &claim_for(fx, &other, &token, &meta()), "198.51.100.8").await;
    assert_eq!(stolen.status, 401, "{}", stolen.body);
    assert_eq!(stolen.body["code"], "pairing_token_invalid");
    assert_eq!(
        count(fx, "SELECT count(*) FROM threads.runner_pairing").await,
        1
    );
}

#[tokio::test]
async fn a_pairing_token_expires_after_sixty_minutes() {
    let api = Api::new().await;
    let fx = &api.fx;
    let baseline = profiles(fx).await;
    let token = token_for(&api, json!({})).await;
    let key = MachineKey::generate().unwrap();
    fx.advance(60 * 60 + 1);
    let r = post_claim(fx, &claim_for(fx, &key, &token, &meta()), "198.51.100.9").await;
    assert_eq!(r.status, 401, "{}", r.body);
    assert_eq!(r.body["code"], "pairing_token_invalid");
    assert_eq!(profiles(fx).await, baseline);
    assert_eq!(
        all_runner_accounts(fx).await,
        0,
        "no account for a refused claim"
    );
}

#[tokio::test]
async fn a_token_just_inside_its_hour_still_works() {
    let api = Api::new().await;
    let fx = &api.fx;
    let token = token_for(&api, json!({})).await;
    fx.advance(60 * 60 - 1);
    let key = MachineKey::generate().unwrap();
    let r = post_claim(fx, &claim_for(fx, &key, &token, &meta()), "198.51.100.9").await;
    assert_eq!(r.status, 200, "{}", r.body);
}

#[tokio::test]
async fn bad_signatures_changed_metadata_and_unknown_tokens_are_refused() {
    let api = Api::new().await;
    let fx = &api.fx;
    let baseline = profiles(fx).await;
    let token = token_for(&api, json!({})).await;
    let key = MachineKey::generate().unwrap();
    let good = claim_for(fx, &key, &token, &meta());

    // A signature by another key.
    let mut forged = good.clone();
    forged.signature = claim_for(fx, &MachineKey::generate().unwrap(), &token, &meta()).signature;
    let r = post_claim(fx, &forged, "198.51.100.10").await;
    assert_eq!(r.status, 401, "{}", r.body);

    // Capabilities changed after signing: the signature covers the metadata the core records.
    let mut changed = good.clone();
    changed.metadata = canonical_json(&Metadata {
        capabilities: json!({"docker_in_thread": "privileged-vm"}),
        ..meta()
    });
    let r = post_claim(fx, &changed, "198.51.100.10").await;
    assert_eq!(r.status, 401, "{}", r.body);

    // A timestamp outside the window.
    let stale = sign_claim(&key, &token, &canonical_json(&meta()), now_secs(fx) - 301);
    let r = post_claim(fx, &stale, "198.51.100.10").await;
    assert_eq!(r.status, 401, "{}", r.body);

    // A token Wrapt never made.
    let unknown = PairingToken::generate().unwrap();
    let r = post_claim(fx, &claim_for(fx, &key, &unknown, &meta()), "198.51.100.10").await;
    assert_eq!(r.status, 401, "{}", r.body);
    assert_eq!(r.body["code"], "pairing_token_invalid");

    // Not JSON of the right shape.
    let r = post_json(
        fx,
        "/runner-pairing/v1/claim",
        json!({"x": 1}),
        "198.51.100.10",
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.body);

    assert_eq!(profiles(fx).await, baseline);
    assert_eq!(
        count(fx, "SELECT count(*) FROM threads.runner_pairing").await,
        0
    );
    assert_eq!(all_runner_accounts(fx).await, 0);
    // None of that used the token.
    let ok = post_claim(fx, &good, "198.51.100.10").await;
    assert_eq!(ok.status, 200, "{}", ok.body);
}

#[tokio::test]
async fn a_claim_reporting_host_is_refused_and_leaves_the_token_unused() {
    let api = Api::new().await;
    let fx = &api.fx;
    let baseline = profiles(fx).await;
    let token = token_for(&api, json!({})).await;
    let key = MachineKey::generate().unwrap();
    let host = Metadata {
        kind: "host".to_owned(),
        ..meta()
    };
    let r = post_claim(fx, &claim_for(fx, &key, &token, &host), "198.51.100.11").await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.body["code"], "paired_host_refused");
    // Any kind but `docker` and `k8s` (OV4d accepts `k8s` from a cluster agent's claim, D2).
    let other = Metadata {
        kind: "podman".to_owned(),
        ..meta()
    };
    let r = post_claim(fx, &claim_for(fx, &key, &token, &other), "198.51.100.11").await;
    assert_eq!(r.body["code"], "paired_kind_refused");
    assert_eq!(profiles(fx).await, baseline);
    assert_eq!(all_runner_accounts(fx).await, 0);
    let unused = count(
        fx,
        "SELECT count(*) FROM threads.runner_pairing_token WHERE used_at IS NULL",
    )
    .await;
    assert_eq!(unused, 1);
    assert_eq!(
        audit_rows(fx, "threads.runner_pairing_refused").await.len(),
        2
    );
}

#[tokio::test]
async fn the_claim_route_is_rate_limited_per_source_address() {
    let api = Api::new().await;
    let fx = &api.fx;
    let key = MachineKey::generate().unwrap();
    let unknown = PairingToken::generate().unwrap();
    let request = claim_for(fx, &key, &unknown, &meta());
    for n in 1..=10 {
        let r = post_claim(fx, &request, "203.0.113.5").await;
        assert_eq!(r.status, 401, "attempt {n}: {}", r.body);
    }
    let r = post_claim(fx, &request, "203.0.113.5").await;
    assert_eq!(r.status, 429, "{}", r.body);
    assert_eq!(r.body["code"], "rate_limited");
    assert!(r.retry_after.is_some());
    // Another address is not affected.
    let r = post_claim(fx, &request, "203.0.113.6").await;
    assert_eq!(r.status, 401, "{}", r.body);
    // The bucket refills.
    fx.advance(60);
    let r = post_claim(fx, &request, "203.0.113.5").await;
    assert_eq!(r.status, 401, "{}", r.body);
}

#[tokio::test]
async fn ipv6_clients_in_one_slash_64_share_the_claim_bucket_and_other_prefixes_do_not() {
    let api = Api::new().await;
    let fx = &api.fx;
    let key = MachineKey::generate().unwrap();
    let unknown = PairingToken::generate().unwrap();
    let request = claim_for(fx, &key, &unknown, &meta());
    for n in 1..=10 {
        let r = post_claim(fx, &request, "2001:db8:1:2::1").await;
        assert_eq!(r.status, 401, "attempt {n}: {}", r.body);
    }
    let r = post_claim(fx, &request, "2001:db8:1:2::1").await;
    assert_eq!(r.status, 429, "{}", r.body);
    // Another address of the same /64 (a privacy address) has the same bucket.
    let r = post_claim(fx, &request, "2001:db8:1:2:aaaa:bbbb:cccc:dddd").await;
    assert_eq!(r.status, 429, "{}", r.body);
    // Another /64 has its own.
    let r = post_claim(fx, &request, "2001:db8:1:3::1").await;
    assert_eq!(r.status, 401, "{}", r.body);
}

/// `GET /runner-link/v1` without the upgrade: the source limit (30 a minute) runs first.
async fn link_get(fx: &Fx, ip: &str) -> u16 {
    let mut req = Request::builder()
        .method("GET")
        .uri(wrapt_threads::sandbox::LINK_PATH)
        .body(Body::empty())
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::new(ip.parse().unwrap(), 40_000)));
    tower::ServiceExt::oneshot(pairing_router(fx.deps.clone()), req)
        .await
        .unwrap()
        .status()
        .as_u16()
}

#[tokio::test]
async fn ipv6_clients_in_one_slash_64_share_the_link_upgrade_bucket_and_other_prefixes_do_not() {
    let api = Api::new().await;
    let fx = &api.fx;
    let mut limited = false;
    let mut last = 0;
    for _ in 0..100 {
        last = link_get(fx, "2001:db8:5:6::1").await;
        if last == 429 {
            limited = true;
            break;
        }
    }
    assert!(
        limited,
        "the upgrade limit answered; the last status was {last}"
    );
    assert_eq!(link_get(fx, "2001:db8:5:6:1111:2222:3333:4444").await, 429);
    assert_ne!(link_get(fx, "2001:db8:5:7::1").await, 429);
}

#[tokio::test]
async fn a_token_that_adopts_names_the_profile_and_changes_nothing_until_confirmation() {
    let api = Api::new().await;
    let fx = &api.fx;
    home_profile(fx).await;
    let token = token_for(&api, json!({"adopt": "home"})).await;
    let key = MachineKey::generate().unwrap();
    // Another daemon is refused, and the token stays good.
    let other = Metadata {
        backend_identity: "docker:another-daemon".to_owned(),
        ..meta()
    };
    let r = post_claim(fx, &claim_for(fx, &key, &token, &other), "198.51.100.12").await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.body["code"], "runner_identity_changed");
    assert_eq!(live_runner_accounts(fx).await, 0);
    let r = post_claim(fx, &claim_for(fx, &key, &token, &meta()), "198.51.100.12").await;
    assert_eq!(r.status, 200, "{}", r.body);
    let (adopting, profile): (bool, String) =
        sqlx::query_as("SELECT adopting, profile FROM threads.runner_pairing")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(adopting);
    assert_eq!(profile, "home");
    let bound: Vec<String> = sqlx::query_scalar(
        "SELECT account FROM threads.runner_binding WHERE profile = 'home' ORDER BY account",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(bound, vec!["static-control".to_owned()]);
}

// --- the status route --------------------------------------------------------------------------

pub(super) async fn post_status(fx: &Fx, key: &MachineKey, id: &str, ip: &str) -> Claimed {
    let request = sign_status(key, id, now_secs(fx));
    post_json(
        fx,
        "/runner-pairing/v1/status",
        serde_json::to_value(&request).unwrap(),
        ip,
    )
    .await
}

#[tokio::test]
async fn status_answers_pending_cancelled_and_replaced_and_never_a_token_before_confirmation() {
    let api = Api::new().await;
    let fx = &api.fx;
    let token = token_for(&api, json!({})).await;
    let key = MachineKey::generate().unwrap();
    let claimed = post_claim(fx, &claim_for(fx, &key, &token, &meta()), "198.51.100.13").await;
    let id = claimed.body["pairing_id"].as_str().unwrap().to_owned();

    let r = post_status(fx, &key, &id, "198.51.100.13").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.no_store);
    assert_eq!(r.body["state"], "pending");
    assert!(r.body.get("token").is_none_or(Value::is_null), "{}", r.body);

    // Another key cannot read the state.
    let other = MachineKey::generate().unwrap();
    let r = post_status(fx, &other, &id, "198.51.100.13").await;
    assert_eq!(r.status, 401, "{}", r.body);
    assert_eq!(r.body["code"], "pairing_signature_invalid");

    // Unknown and malformed pairing ids.
    let r = post_status(fx, &key, &Uuid::now_v7().to_string(), "198.51.100.13").await;
    assert_eq!(r.status, 404, "{}", r.body);
    assert_eq!(r.body["code"], "unknown_pairing");
    let r = post_status(fx, &key, "not-an-id", "198.51.100.13").await;
    assert_eq!(r.status, 404, "{}", r.body);

    for state in ["cancelled", "replaced"] {
        sqlx::query("UPDATE threads.runner_pairing SET state = $1 WHERE id = $2::uuid")
            .bind(state)
            .bind(&id)
            .execute(fx.test.admin())
            .await
            .unwrap();
        let r = post_status(fx, &key, &id, "198.51.100.13").await;
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.body["state"], state);
    }
    // The confirmed branch is covered by `runner_pairing_guard`: it delivers the token.
}

#[tokio::test]
async fn the_status_route_is_rate_limited_per_pairing() {
    let api = Api::new().await;
    let fx = &api.fx;
    let token = token_for(&api, json!({})).await;
    let key = MachineKey::generate().unwrap();
    let claimed = post_claim(fx, &claim_for(fx, &key, &token, &meta()), "198.51.100.14").await;
    let id = claimed.body["pairing_id"].as_str().unwrap().to_owned();
    for n in 1..=30 {
        let r = post_status(fx, &key, &id, "198.51.100.14").await;
        assert_eq!(r.status, 200, "poll {n}: {}", r.body);
    }
    let r = post_status(fx, &key, &id, "198.51.100.14").await;
    assert_eq!(r.status, 429, "{}", r.body);
    assert!(r.retry_after.is_some());
}

// --- the installer and the routes' shape --------------------------------------------------------

#[tokio::test]
async fn the_installer_script_is_served_publicly() {
    let api = Api::new().await;
    let req = Request::builder()
        .method("GET")
        .uri("/runner/install.sh")
        .body(Body::empty())
        .unwrap();
    let r = api.run("/runner/install.sh", req).await;
    assert_eq!(r.status, 200);
    assert!(r.header("content-type").starts_with("text/x-shellscript"));
    let script = r.body.as_str().unwrap();
    assert!(script.starts_with("#!/usr/bin/env bash\n"), "{script}");
    assert!(script.contains("set -euo pipefail"));
}

#[tokio::test]
async fn profiles_named_like_the_pairing_routes_stay_reachable() {
    let api = Api::new().await;
    let fx = &api.fx;
    for name in ["pairings", "pairing-tokens"] {
        let r = api
            .call_as_session(
                "sess-admin",
                "POST",
                "/api/v1/admin/runners",
                "/api/v1/admin/runners",
                &[],
                Some(json!({"name": name, "kind": "docker", "config": {"host": "tcp://10.0.0.9:2376"}})),
            )
            .await;
        assert_eq!(r.status, 201, "{name}: {}", r.body);
        let r = api
            .call_as_session(
                "sess-admin",
                "GET",
                "/api/v1/admin/runners/{name}",
                &format!("/api/v1/admin/runners/{name}"),
                &[],
                None,
            )
            .await;
        assert_eq!(r.status, 200, "{name}: {}", r.body);
        assert_eq!(r.body["name"], name);
    }
    let _ = fx;
}

// --- privacy (ADR-0019) --------------------------------------------------------------------------

#[tokio::test]
async fn the_people_a_pairing_names_are_found_exported_and_scrubbed() {
    use wrapt_privacy_api::{
        EraseAction, EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers,
        SubjectKind,
    };
    let api = Api::new().await;
    let fx = &api.fx;
    let m = machine(fx, meta()).await;
    let r = pair(&api, "sess-admin", &m.address(), &m.code(), json!({})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let _ = token_for(&api, json!({})).await;
    sqlx::query(
        "UPDATE threads.runner_pairing SET confirmed_by = created_by, ended_by = created_by",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();

    let mut subject = SubjectIdentifiers::new(SubjectKind::Staff);
    subject.user_ids = vec![user(4).as_uuid()];
    let subject = subject.normalized();
    let handler = wrapt_threads::ThreadsPrivacy::new(fx.deps.clone());
    let cx = PrivacyCtx::system("threads", fx.clock.clone(), LegalHolds::default(), None);

    let found = handler.find(&cx, &subject).await.unwrap();
    assert!(
        found.iter().any(|f| f.store == "threads.runner_pairing"),
        "{found:?}"
    );
    assert!(
        found
            .iter()
            .any(|f| f.store == "threads.runner_pairing_token"),
        "{found:?}"
    );
    let export = handler.export(&cx, &subject).await.unwrap();
    assert!(
        export
            .sections
            .iter()
            .any(|s| s.store == "threads.runner_pairing")
    );

    let report = handler
        .erase(&cx, &subject, EraseMode::Pseudonymize)
        .await
        .unwrap();
    let redacted = |store: &str, action: &EraseAction| {
        report
            .entries
            .iter()
            .find(|e| e.store == store && &e.action == action)
            .map_or(0, |e| e.count)
    };
    assert_eq!(
        redacted("threads.runner_pairing", &EraseAction::Redacted),
        1
    );
    assert_eq!(
        redacted("threads.runner_pairing_token", &EraseAction::Deleted),
        1
    );
    let (by, confirmed, ended): (Option<Uuid>, Option<Uuid>, Option<Uuid>) =
        sqlx::query_as("SELECT created_by, confirmed_by, ended_by FROM threads.runner_pairing")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!((by, confirmed, ended), (None, None, None));
    assert_eq!(
        count(fx, "SELECT count(*) FROM threads.runner_pairing_token").await,
        0
    );
    assert_eq!(
        count(fx, "SELECT count(*) FROM threads.runner_pairing").await,
        1,
        "the record of the machine stays"
    );
}

/// OV4b review M7: the administrator who started a pairing is erased (its `created_by` becomes
/// NULL); the one who confirmed it still gets an export that includes the row.
#[tokio::test]
async fn an_export_still_works_for_a_confirmer_after_the_creator_is_erased() {
    use wrapt_privacy_api::{
        EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
    };
    let api = Api::new().await;
    let fx = &api.fx;
    let m = machine(fx, meta()).await;
    let r = pair(&api, "sess-admin", &m.address(), &m.code(), json!({})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    sqlx::query("UPDATE threads.runner_pairing SET confirmed_by = $1")
        .bind(user(5).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let handler = wrapt_threads::ThreadsPrivacy::new(fx.deps.clone());
    let cx = PrivacyCtx::system("threads", fx.clock.clone(), LegalHolds::default(), None);
    let subject = |n: u128| {
        let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
        s.user_ids = vec![user(n).as_uuid()];
        s.normalized()
    };
    handler
        .erase(&cx, &subject(4), EraseMode::Pseudonymize)
        .await
        .unwrap();
    let export = handler.export(&cx, &subject(5)).await.unwrap();
    let section = export
        .sections
        .iter()
        .find(|s| s.store == "threads.runner_pairing")
        .expect("the confirmed pairing is exported");
    assert_eq!(section.rows.len(), 1);
}

/// OV4b review M5: the screen's installer command comes from the server: the code flow (no
/// `--server`, no token) with the configured binary, checksum and thread image.
#[tokio::test]
async fn the_code_flow_installer_command_comes_from_the_server_for_administrators() {
    let api = Api::new().await;
    let fx = &api.fx;
    let r = api
        .call_as_session("sess-admin", "GET", INSTALLER_URI, INSTALLER_URI, &[], None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let command = r.body["install_command"].as_str().unwrap();
    assert!(
        command.starts_with(
            "curl -fsSL https://wrapt.example/runner/install.sh -o wrapt-install.sh && sudo bash wrapt-install.sh"
        ),
        "{command}"
    );
    assert!(
        command.contains("--runner --sandbox-url https://downloads.wrapt.example/wrapt-sandbox")
    );
    assert!(command.contains(&format!("--sandbox-sha256 {}", "a".repeat(64))));
    assert!(command.contains(&format!(
        "--thread-image registry.example/wrapt/thread@sha256:{}",
        "b".repeat(64)
    )));
    assert!(
        !command.contains("--server") && !command.contains("wrpt_pair_"),
        "{command}"
    );
    // A plain read: no audit row and nothing stored.
    assert!(
        audit_rows(fx, "threads.runner_pairing_token_created")
            .await
            .is_empty()
    );

    // Members and agents are refused.
    let member = api
        .call_as_session("sess-ann", "GET", INSTALLER_URI, INSTALLER_URI, &[], None)
        .await;
    assert_eq!(member.status, 403, "{}", member.body);
    let agent = api
        .call("tok-agent", "GET", INSTALLER_URI, INSTALLER_URI, &[], None)
        .await;
    assert_eq!(agent.status, 403, "{}", agent.body);
}

#[tokio::test]
async fn the_code_flow_installer_command_is_null_while_the_installer_settings_are_missing() {
    let fx = Fx::new().await;
    let cx = fx.cx(step_up_admin(&fx));
    for clear in ["runner_binary_url", "runner_binary_sha256", "thread_image"] {
        let mut settings = fx.deps.pairing.settings().clone();
        match clear {
            "runner_binary_url" => settings.runner_binary_url = None,
            "runner_binary_sha256" => settings.runner_binary_sha256 = None,
            _ => settings.thread_image = None,
        }
        let mut deps = fx.deps.clone();
        deps.pairing = Arc::new(PairingRuntime::new(settings));
        let got = service(deps).pairing_installer(&cx).await.unwrap();
        assert_eq!(got.install_command, None, "{clear}");
    }
}
