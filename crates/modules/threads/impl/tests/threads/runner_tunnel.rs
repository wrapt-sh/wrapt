//! OV4c T8 (plan D9): tunnel identities from the core. A paired runner never holds the tunnel CA;
//! it asks `POST /sandbox/v1/tunnel-identities` for the identity of a sandbox of a profile it is
//! bound to, and the core signs it with `[threads.pairing] tunnel_ca_dir`. Requests go through the
//! real guard decision (`router_as_service_account`) nested under `/api/internal`.

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, header};
use base64::Engine as _;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_http::idempotency::OmitStoredBody;
use wrapt_runner_pairing::sign_proof;
use wrapt_threads::runner::pairing::{PairingRuntime, PairingSettings};
use wrapt_threads::runner::{NewProfile, create_profile};
use wrapt_threads::sandbox::{router_as, router_as_service_account};
use wrapt_threads_api::AllowedFor;
use wrapt_threads_api::internal::paths;
use wrapt_tunnel_api::{TunnelCa, identity_from_cert_der};

use super::runner_pairing::now_secs;
use super::runner_pairing_guard::{Pairing, confirmed, paired, proof};
use super::support::http::Api;
use super::support::*;

/// A directory holding a fresh tunnel CA, removed when dropped.
struct CaDir {
    path: PathBuf,
    ca: TunnelCa,
}

impl CaDir {
    fn new(fx: &Fx) -> Self {
        let path = std::env::temp_dir().join(format!("wrapt-test-tunnel-ca-{}", Uuid::now_v7()));
        let ca = TunnelCa::generate(fx.now().as_jiff()).unwrap();
        ca.write_dir(&path).unwrap();
        Self { path, ca }
    }
}

impl Drop for CaDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// The fixture with `tunnel_ca_dir` set to `dir` (or unset).
fn with_tunnel_ca_dir(fx: &mut Fx, dir: Option<&std::path::Path>) {
    let mut settings: PairingSettings = fx.deps.pairing.settings().clone();
    settings.tunnel_ca_dir = dir.map(|d| d.to_string_lossy().into_owned());
    fx.deps.pairing = Arc::new(PairingRuntime::new(settings));
}

fn docker(name: &str) -> NewProfile {
    NewProfile {
        name: name.to_owned(),
        kind: "docker".to_owned(),
        config: json!({"host": "unix:///other/docker.sock"}),
        secret_refs: json!({}),
        capabilities: json!({"docker_in_thread": "unprivileged"}),
        backend_identity: Some(format!("docker:{name}-daemon")),
        allowed_for: AllowedFor::default(),
        enabled: true,
        by: None,
    }
}

/// A sandbox pinned to `profile`; returns its id (`th-N`) and the thread's key (`TH-N`). The
/// thread is made on the default runner and its sandbox moved to `profile`, so the test does
/// not depend on admission rules for the profile.
async fn sandbox_on(fx: &Fx, profile: &str) -> (String, String) {
    let key = fx
        .service
        .create(&fx.cx(member(1)), input(json!({"goal": "tunnel"})))
        .await
        .unwrap()
        .summary
        .key;
    let id = format!("th-{}", number_of(&key));
    sqlx::query("UPDATE threads.sandbox SET runner = $2 WHERE id = $1")
        .bind(&id)
        .bind(profile)
        .execute(fx.test.admin())
        .await
        .unwrap();
    (id, key)
}

/// What a call answered.
struct Answer {
    status: u16,
    body: Value,
    no_store: bool,
    omit_stored_body: bool,
}

async fn call(app: Router, body: Value, proof: Option<String>) -> Answer {
    let mut b = Request::builder()
        .method("POST")
        .uri(format!("/api/internal{}", paths::TUNNEL_IDENTITIES))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(proof) = proof {
        b = b.header("wrapt-runner-proof", proof);
    }
    let req = b
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    let res = tower::ServiceExt::oneshot(app, req).await.unwrap();
    let status = res.status().as_u16();
    let no_store = res
        .headers()
        .get(header::CACHE_CONTROL)
        .is_some_and(|v| v == "no-store");
    let omit_stored_body = res.extensions().get::<OmitStoredBody>().is_some();
    let bytes = http_body_util::BodyExt::collect(res.into_body())
        .await
        .unwrap()
        .to_bytes();
    Answer {
        status,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        no_store,
        omit_stored_body,
    }
}

fn paired_app(fx: &Fx, p: &Pairing) -> Router {
    let inner = router_as_service_account(
        fx.deps.clone(),
        Arc::new(|_, _| false),
        &p.account,
        p.account_id,
    );
    Router::new().nest("/api/internal", inner)
}

/// A request of the confirmed paired account `p`, signed.
async fn ask(fx: &Fx, p: &Pairing, sandbox: &str, machine: &str) -> Answer {
    let header = proof(fx, p.key(), "POST", paths::TUNNEL_IDENTITIES);
    call(
        paired_app(fx, p),
        json!({"sandbox": sandbox, "machine": machine}),
        Some(header),
    )
    .await
}

fn der_of(pem: &str) -> Vec<u8> {
    let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    base64::engine::general_purpose::STANDARD
        .decode(body)
        .unwrap()
}

#[tokio::test]
async fn a_confirmed_paired_account_obtains_the_identity_of_a_sandbox_of_its_profile() {
    let mut fx = Fx::new().await;
    let dir = CaDir::new(&fx);
    with_tunnel_ca_dir(&mut fx, Some(&dir.path));
    let api = Api::over(fx).await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    let (sandbox, key) = sandbox_on(fx, &p.profile).await;

    let a = ask(fx, &p, &sandbox, "machine-7").await;
    assert_eq!(a.status, 200, "{}", a.body);
    assert!(a.no_store, "Cache-Control: no-store");
    assert!(
        a.omit_stored_body,
        "OmitStoredBody keeps the key out of api.idempotency"
    );
    assert_eq!(a.body["ca_pem"], dir.ca.cert_pem());
    let key_pem = a.body["key_pem"].as_str().unwrap();
    assert!(key_pem.contains("PRIVATE KEY"), "a private key");
    let cert_pem = a.body["cert_pem"].as_str().unwrap();
    let identity = identity_from_cert_der(&der_of(cert_pem)).unwrap();
    assert_eq!(identity.sandbox_id, sandbox);
    assert_eq!(
        identity.thread_key, key,
        "the thread comes from the core's record"
    );
    assert_eq!(identity.machine_id, "machine-7");

    // Every call issues a fresh identity: asking twice is harmless.
    let again = ask(fx, &p, &sandbox, "machine-7").await;
    assert_eq!(again.status, 200);
    assert_ne!(again.body["key_pem"], a.body["key_pem"]);
}

#[tokio::test]
async fn a_listed_control_plane_account_bound_to_the_profile_obtains_it_too() {
    let mut fx = Fx::new().await;
    let dir = CaDir::new(&fx);
    with_tunnel_ca_dir(&mut fx, Some(&dir.path));
    create_profile(&fx.deps, &docker("lima")).await.unwrap();
    let (sandbox, _) = sandbox_on(&fx, "lima").await;
    sqlx::query("DELETE FROM threads.runner_binding WHERE profile = 'lima'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    wrapt_threads::runner::binding::bind_account(&fx.deps, "lima", "plane-a")
        .await
        .unwrap();
    let body = json!({"sandbox": sandbox, "machine": "m-1"});
    let ok = call(
        Router::new().nest(
            "/api/internal",
            router_as(fx.deps.clone(), "plane-a", Uuid::now_v7()),
        ),
        body.clone(),
        None,
    )
    .await;
    assert_eq!(ok.status, 200, "{}", ok.body);
    let other = call(
        Router::new().nest(
            "/api/internal",
            router_as(fx.deps.clone(), "plane-b", Uuid::now_v7()),
        ),
        body,
        None,
    )
    .await;
    assert_eq!(other.status, 403, "{}", other.body);
    assert_eq!(other.body["code"], "runner_not_bound");
}

#[tokio::test]
async fn a_sandbox_of_another_profile_is_unknown_to_a_paired_account() {
    let mut fx = Fx::new().await;
    let dir = CaDir::new(&fx);
    with_tunnel_ca_dir(&mut fx, Some(&dir.path));
    create_profile(&fx.deps, &docker("elsewhere"))
        .await
        .unwrap();
    let (sandbox, _) = sandbox_on(&fx, "elsewhere").await;
    let api = Api::over(fx).await;
    let fx = &api.fx;
    let p = confirmed(&api).await;

    let a = ask(fx, &p, &sandbox, "machine-7").await;
    // D1: the same `404` an unknown sandbox gets, with
    // no profile named.
    assert_eq!(a.status, 404, "{}", a.body);
    assert_eq!(a.body["code"], "not_found");
    assert!(a.body.get("profile").is_none());
    assert!(a.body.get("key_pem").is_none());
}

#[tokio::test]
async fn an_unknown_sandbox_is_404_and_a_terminated_one_is_409() {
    let mut fx = Fx::new().await;
    let dir = CaDir::new(&fx);
    with_tunnel_ca_dir(&mut fx, Some(&dir.path));
    let api = Api::over(fx).await;
    let fx = &api.fx;
    let p = confirmed(&api).await;

    let a = ask(fx, &p, "th-999999", "machine-7").await;
    assert_eq!(a.status, 404, "{}", a.body);
    assert_eq!(a.body["code"], "not_found");

    let (sandbox, _) = sandbox_on(fx, &p.profile).await;
    sqlx::query("UPDATE threads.sandbox SET state = 'terminated' WHERE id = $1")
        .bind(&sandbox)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let a = ask(fx, &p, &sandbox, "machine-7").await;
    assert_eq!(a.status, 409, "{}", a.body);
    assert_eq!(a.body["code"], "sandbox_terminated");
    assert!(a.body.get("key_pem").is_none());
}

#[tokio::test]
async fn without_a_loadable_tunnel_ca_the_route_answers_tunnel_unavailable() {
    // No `tunnel_ca_dir`.
    let api = Api::new().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    let (sandbox, _) = sandbox_on(fx, &p.profile).await;
    let a = ask(fx, &p, &sandbox, "machine-7").await;
    assert_eq!(a.status, 503, "{}", a.body);
    assert_eq!(a.body["code"], "tunnel_unavailable");
    assert!(!a.omit_stored_body || a.body.get("key_pem").is_none());

    // A directory that holds no CA.
    let mut fx = Fx::new().await;
    let empty = std::env::temp_dir().join(format!("wrapt-test-no-ca-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&empty).unwrap();
    with_tunnel_ca_dir(&mut fx, Some(&empty));
    let api = Api::over(fx).await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    let (sandbox, _) = sandbox_on(fx, &p.profile).await;
    let a = ask(fx, &p, &sandbox, "machine-7").await;
    let _ = std::fs::remove_dir_all(&empty);
    assert_eq!(a.status, 503, "{}", a.body);
    assert_eq!(a.body["code"], "tunnel_unavailable");
}

#[tokio::test]
async fn a_pending_paired_account_is_refused_as_unconfirmed() {
    let mut fx = Fx::new().await;
    let dir = CaDir::new(&fx);
    with_tunnel_ca_dir(&mut fx, Some(&dir.path));
    let api = Api::over(fx).await;
    let fx = &api.fx;
    let p = paired(&api).await;
    let signed = sign_proof(
        p.key(),
        "POST",
        &format!("/api/internal{}", paths::TUNNEL_IDENTITIES),
        now_secs(fx),
    );
    let a = call(
        paired_app(fx, &p),
        json!({"sandbox": "th-1", "machine": "machine-7"}),
        Some(signed),
    )
    .await;
    assert_eq!(a.status, 403, "{}", a.body);
    assert_eq!(a.body["code"], "runner_unconfirmed");
}

#[tokio::test]
async fn a_malformed_machine_id_is_a_validation_error_and_issues_nothing() {
    let mut fx = Fx::new().await;
    let dir = CaDir::new(&fx);
    with_tunnel_ca_dir(&mut fx, Some(&dir.path));
    let api = Api::over(fx).await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    let (sandbox, _) = sandbox_on(fx, &p.profile).await;
    let a = ask(fx, &p, &sandbox, "not a machine id!").await;
    assert_eq!(a.status, 422, "{}", a.body);
    assert!(a.body.get("key_pem").is_none());
}
