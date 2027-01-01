//! OV4d D2: pairing accepts a `k8s` runner from a cluster agent's token
//! claim. `host` stays refused everywhere, the code handshake (a machine on a network) still
//! accepts only `docker`, and the profile a claim creates is a disabled `k8s` profile with the
//! cluster settings the agent reported. The identity the claim records is the one the control
//! plane announces later.
//!
//! `wrapt-sandbox` is not reachable from the threads tests (module boundaries, ADR-0002), so the
//! identity string below is the one `k8s::api::backend_identity` produces for this namespace UID,
//! prefixed `k8s:` as the profile announces it; the sandbox crate's `runner_agent` tests assert
//! that the agent's claim metadata and its control plane's announce both carry exactly this value
//! for a fake cluster with this UID (`the_k8s_claim_and_the_control_announce_carry_one_identity`).

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_runner_pairing::{K8sSettings, MachineKey, Metadata};

use super::runner_pairing::{
    PAIRINGS, audit_rows, claim_for, count, machine, make_token, meta, pair, post_claim, profiles,
};
use super::runner_pairing_guard::{Pairing, call_as, confirm, proof};
use super::support::http::Api;
use super::support::*;

/// `k8s:` plus `namespace-uid:<uid>`, what the agent's profile announces for this namespace.
const IDENTITY: &str = "k8s:namespace-uid:5c2f1d6e-0000-4000-8000-000000000001";
const NAMESPACE: &str = "wrapt-runner-cloud-1";
const THREAD_IMAGE: &str = "registry.example/wrapt-thread@sha256:aa";
const GUEST_URL: &str = "http://wrapt-runner-forward.wrapt-runner-cloud-1.svc:8081";

pub(super) fn k8s_meta() -> Metadata {
    Metadata {
        hostname: "wrapt-runner-6d9f7c-abcde".to_owned(),
        kind: "k8s".to_owned(),
        backend_identity: IDENTITY.to_owned(),
        capabilities: json!({"provider": "k8s", "docker_in_thread": "unprivileged",
                             "isolation": "userns"}),
        docker_host: String::new(),
        link: None,
        k8s: Some(K8sSettings {
            namespace: NAMESPACE.to_owned(),
            image_stable: THREAD_IMAGE.to_owned(),
            guest_core_url: GUEST_URL.to_owned(),
            runtime: Some("kata".to_owned()),
            storage_class: Some("fast-ssd".to_owned()),
            snapshot_class: Some("snaps".to_owned()),
        }),
    }
}

async fn token(api: &Api, name: &str) -> wrapt_runner_pairing::PairingToken {
    let r = make_token(api, json!({"name": name})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    wrapt_runner_pairing::PairingToken::parse(r.body["token"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn a_k8s_claim_creates_a_disabled_k8s_profile_with_the_cluster_settings() {
    let api = Api::new().await;
    let fx = &api.fx;
    let baseline = profiles(fx).await;
    let token = token(&api, "cluster-1").await;
    let key = MachineKey::generate().unwrap();

    let r = post_claim(
        fx,
        &claim_for(fx, &key, &token, &k8s_meta()),
        "198.51.100.20",
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "pending");
    assert_eq!(profiles(fx).await, baseline + 1);

    let (kind, enabled, config, cross, identity): (String, bool, Value, String, Option<String>) =
        sqlx::query_as(
            "SELECT kind, enabled, config, cross_thread, backend_identity
             FROM threads.runner_profile WHERE name = 'cluster-1'",
        )
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(kind, "k8s");
    assert!(
        !enabled,
        "enabling is a separate step after the fingerprint"
    );
    assert_eq!(
        config,
        json!({
            "namespace": NAMESPACE,
            "image_stable": THREAD_IMAGE,
            "guest_core_url": GUEST_URL,
            "runtime": "kata",
            "storage_class": "fast-ssd",
            "snapshot_class": "snaps",
        })
    );
    assert_eq!(
        cross, "isolated",
        "no shared-daemon acknowledgement is needed"
    );
    assert_eq!(identity.as_deref(), Some(IDENTITY));
    // The pairing row says what the machine is, and has no Docker endpoint.
    let (pairing_kind, pairing_identity, docker_host): (String, String, Option<String>) =
        sqlx::query_as("SELECT kind, backend_identity, docker_host FROM threads.runner_pairing")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(pairing_kind, "k8s");
    assert_eq!(pairing_identity, IDENTITY);
    assert_eq!(docker_host, None);
    // The account is bound to the profile, as for a Docker machine.
    let bound: i64 = count(
        fx,
        "SELECT count(*) FROM threads.runner_binding WHERE profile = 'cluster-1'",
    )
    .await;
    assert_eq!(bound, 1);
}

#[tokio::test]
async fn the_optional_cluster_settings_are_left_out_when_the_agent_reports_none() {
    let api = Api::new().await;
    let fx = &api.fx;
    let token = token(&api, "cluster-2").await;
    let key = MachineKey::generate().unwrap();
    let mut metadata = k8s_meta();
    metadata.k8s = Some(K8sSettings {
        runtime: None,
        storage_class: None,
        snapshot_class: None,
        ..metadata.k8s.unwrap()
    });
    let r = post_claim(fx, &claim_for(fx, &key, &token, &metadata), "198.51.100.21").await;
    assert_eq!(r.status, 200, "{}", r.body);
    let config: Value =
        sqlx::query_scalar("SELECT config FROM threads.runner_profile WHERE name = 'cluster-2'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(
        config,
        json!({"namespace": NAMESPACE, "image_stable": THREAD_IMAGE, "guest_core_url": GUEST_URL})
    );
}

#[tokio::test]
async fn host_is_still_refused_with_or_without_cluster_settings() {
    let api = Api::new().await;
    let fx = &api.fx;
    let baseline = profiles(fx).await;
    let token = token(&api, "cluster-3").await;
    let key = MachineKey::generate().unwrap();
    for metadata in [
        Metadata {
            kind: "host".to_owned(),
            ..k8s_meta()
        },
        Metadata {
            kind: "host".to_owned(),
            ..meta()
        },
    ] {
        let r = post_claim(fx, &claim_for(fx, &key, &token, &metadata), "198.51.100.22").await;
        assert_eq!(r.status, 422, "{}", r.body);
        assert_eq!(r.body["code"], "paired_host_refused");
    }
    assert_eq!(profiles(fx).await, baseline);
    let unused = count(
        fx,
        "SELECT count(*) FROM threads.runner_pairing_token WHERE used_at IS NULL",
    )
    .await;
    assert_eq!(unused, 1, "a refused claim leaves the token unused");
    assert_eq!(
        audit_rows(fx, "threads.runner_pairing_refused").await.len(),
        2
    );
}

#[tokio::test]
async fn any_other_kind_is_still_refused() {
    let api = Api::new().await;
    let fx = &api.fx;
    let token = token(&api, "cluster-4").await;
    let key = MachineKey::generate().unwrap();
    for kind in ["podman", "lima", "unannounced"] {
        let metadata = Metadata {
            kind: kind.to_owned(),
            ..k8s_meta()
        };
        let r = post_claim(fx, &claim_for(fx, &key, &token, &metadata), "198.51.100.23").await;
        assert_eq!(r.status, 422, "{kind}: {}", r.body);
        assert_eq!(r.body["code"], "paired_kind_refused", "{kind}");
    }
}

#[tokio::test]
async fn a_machine_found_by_its_code_announcing_k8s_is_refused() {
    let api = Api::new().await;
    let fx = &api.fx;
    let baseline = profiles(fx).await;
    let m = machine(fx, k8s_meta()).await;
    let r = pair(&api, "sess-admin", &m.address(), &m.code(), json!({})).await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.reason(), "paired_kind_refused", "{}", r.body);
    assert_eq!(profiles(fx).await, baseline);
    assert_eq!(
        count(fx, "SELECT count(*) FROM threads.runner_pairing").await,
        0
    );
    // The list of pairings has nothing either.
    let list = api
        .call_as_session("sess-admin", "GET", PAIRINGS, PAIRINGS, &[], None)
        .await;
    assert_eq!(list.status, 200, "{}", list.body);
}

#[tokio::test]
async fn a_k8s_claim_must_describe_its_cluster_in_the_form_the_agent_reports() {
    let api = Api::new().await;
    let fx = &api.fx;
    let baseline = profiles(fx).await;
    let token = token(&api, "cluster-5").await;
    let key = MachineKey::generate().unwrap();
    let cases: Vec<(&str, Metadata)> = vec![
        (
            "no cluster settings",
            Metadata {
                k8s: None,
                ..k8s_meta()
            },
        ),
        (
            "a Docker identity",
            Metadata {
                backend_identity: "docker:9f3a7c1e-fictional".to_owned(),
                ..k8s_meta()
            },
        ),
        (
            "an empty identity",
            Metadata {
                backend_identity: String::new(),
                ..k8s_meta()
            },
        ),
        (
            "a namespace that is not a name",
            Metadata {
                k8s: Some(K8sSettings {
                    namespace: "Not A Namespace".to_owned(),
                    ..k8s_meta().k8s.unwrap()
                }),
                ..k8s_meta()
            },
        ),
        (
            "no thread image",
            Metadata {
                k8s: Some(K8sSettings {
                    image_stable: String::new(),
                    ..k8s_meta().k8s.unwrap()
                }),
                ..k8s_meta()
            },
        ),
        (
            "a guest URL with a password",
            Metadata {
                k8s: Some(K8sSettings {
                    guest_core_url: "http://user:pw@wrapt-runner-forward.example:8081".to_owned(),
                    ..k8s_meta().k8s.unwrap()
                }),
                ..k8s_meta()
            },
        ),
        (
            "an unknown runtime",
            Metadata {
                k8s: Some(K8sSettings {
                    runtime: Some("gvisor".to_owned()),
                    ..k8s_meta().k8s.unwrap()
                }),
                ..k8s_meta()
            },
        ),
    ];
    for (what, metadata) in cases {
        let r = post_claim(fx, &claim_for(fx, &key, &token, &metadata), "198.51.100.24").await;
        assert_eq!(r.status, 422, "{what}: {}", r.body);
        assert_eq!(r.body["code"], "validation_failed", "{what}: {}", r.body);
    }
    assert_eq!(profiles(fx).await, baseline);
    let unused = count(
        fx,
        "SELECT count(*) FROM threads.runner_pairing_token WHERE used_at IS NULL",
    )
    .await;
    assert_eq!(unused, 1);
    // The settings of a Docker machine are not read for a Docker claim.
    let docker = Metadata {
        k8s: Some(k8s_meta().k8s.unwrap()),
        ..meta()
    };
    let r = post_claim(fx, &claim_for(fx, &key, &token, &docker), "198.51.100.24").await;
    assert_eq!(r.status, 422, "{}", r.body);
}

/// The claimed machine as the guard tests model one: the pairing's account and the key.
async fn claimed_pairing(api: &Api, name: &str, metadata: &Metadata) -> Pairing {
    let fx = &api.fx;
    let m = machine(fx, metadata.clone()).await;
    let token = token(api, name).await;
    let r = post_claim(
        fx,
        &claim_for(fx, &m.key, &token, metadata),
        "198.51.100.25",
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let id: uuid::Uuid = r.body["pairing_id"].as_str().unwrap().parse().unwrap();
    let (account, account_id): (String, uuid::Uuid) =
        sqlx::query_as("SELECT account_name, account_id FROM threads.runner_pairing WHERE id = $1")
            .bind(id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    Pairing {
        machine: m,
        id,
        profile: name.to_owned(),
        account,
        account_id,
    }
}

fn announce_body(identity: &str) -> Value {
    json!({
        "kind": "k8s",
        "capabilities": k8s_meta().capabilities,
        "backend_identity": identity,
    })
}

async fn announce(fx: &Fx, p: &Pairing, identity: &str) -> (u16, Value) {
    let uri = format!("/sandbox/runners/{}:announce", p.profile);
    let header = proof(fx, p.key(), "POST", &uri);
    call_as(
        fx,
        p,
        "POST",
        &uri,
        Some(announce_body(identity)),
        Some(header),
    )
    .await
}

/// Claim, confirmation, then the control plane's own announce with the identity its
/// profile derives. The agent's claim and its announce are asserted equal in the sandbox crate.
#[tokio::test]
async fn claim_then_confirmation_then_the_control_plane_announce_is_accepted_with_the_same_identity()
 {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = claimed_pairing(&api, "cluster-6", &k8s_meta()).await;

    let r = confirm(&api, "sess-admin", p.id, &p.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);

    // Another namespace UID is another backend: refused, nothing changes.
    let (status, problem) = announce(
        fx,
        &p,
        "k8s:namespace-uid:5c2f1d6e-0000-4000-8000-0000000000ff",
    )
    .await;
    assert_eq!(status, 409, "{problem}");
    assert_eq!(problem["code"], "runner_identity_changed");

    // The identity the claim recorded is accepted, and the profile stays what the claim made.
    let (status, view) = announce(fx, &p, IDENTITY).await;
    assert_eq!(status, 200, "{view}");
    assert_eq!(view["kind"], "k8s");
    assert_eq!(view["backend_identity"], IDENTITY);
    assert_eq!(view["cross_thread"], "isolated");
    let (kind, identity, config): (String, Option<String>, Value) = sqlx::query_as(
        "SELECT kind, backend_identity, config FROM threads.runner_profile WHERE name = 'cluster-6'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(kind, "k8s");
    assert_eq!(identity.as_deref(), Some(IDENTITY));
    assert_eq!(config["namespace"], NAMESPACE);
    // The control plane reads its profile with the guests' address in it.
    let uri = "/sandbox/runners/cluster-6";
    let header = proof(fx, p.key(), "GET", uri);
    let (status, view) = call_as(fx, &p, "GET", uri, None, Some(header)).await;
    assert_eq!(status, 200, "{view}");
    assert_eq!(view["config"]["guest_core_url"], GUEST_URL);
    assert_eq!(view["config"]["image_stable"], THREAD_IMAGE);
}

/// Identity rules are unchanged: a paired account bound to a Docker profile cannot turn it into
/// a Kubernetes one by announcing `k8s`.
#[tokio::test]
async fn a_k8s_announce_by_an_account_bound_to_a_docker_profile_is_refused() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = super::runner_pairing_guard::confirmed(&api).await;
    let before: (String, Value, Option<String>, i64) = sqlx::query_as(
        "SELECT kind, config, backend_identity, version FROM threads.runner_profile WHERE name = $1",
    )
    .bind(&p.profile)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    let (status, problem) = announce(fx, &p, IDENTITY).await;
    assert_eq!(status, 409, "{problem}");
    assert_eq!(problem["code"], "runner_identity_changed", "{problem}");
    let after: (String, Value, Option<String>, i64) = sqlx::query_as(
        "SELECT kind, config, backend_identity, version FROM threads.runner_profile WHERE name = $1",
    )
    .bind(&p.profile)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(after, before, "the Docker profile is unchanged");
    // And `host` is refused for a paired account whatever the profile is.
    let uri = format!("/sandbox/runners/{}:announce", p.profile);
    let header = proof(fx, p.key(), "POST", &uri);
    let mut body = announce_body(IDENTITY);
    body["kind"] = json!("host");
    let (status, problem) = call_as(fx, &p, "POST", &uri, Some(body), Some(header)).await;
    assert_eq!(status, 422, "{problem}");
    assert_eq!(problem["code"], "paired_host_refused");
}

/// Two clusters are two machines: a claim from a second cluster with another namespace UID gets
/// its own profile.
#[tokio::test]
async fn two_clusters_pair_as_two_profiles() {
    let api = Api::new().await;
    let fx = &api.fx;
    for (name, uid) in [("cluster-7", "0001"), ("cluster-8", "0002")] {
        let token = token(&api, name).await;
        let key = MachineKey::generate().unwrap();
        let metadata = Metadata {
            backend_identity: format!("k8s:namespace-uid:5c2f1d6e-0000-4000-8000-00000000{uid}"),
            ..k8s_meta()
        };
        let r = post_claim(fx, &claim_for(fx, &key, &token, &metadata), "198.51.100.26").await;
        assert_eq!(r.status, 200, "{name}: {}", r.body);
    }
    let kinds: Vec<String> = sqlx::query_scalar(
        "SELECT kind FROM threads.runner_profile WHERE name IN ('cluster-7', 'cluster-8')",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(kinds, ["k8s", "k8s"]);
}

/// The identity of a cluster that cannot tell its namespace UID is the endpoint fallback
/// `backend_identity` has; the claim takes that form too.
#[tokio::test]
async fn the_endpoint_fallback_identity_is_accepted_like_the_namespace_uid_one() {
    let api = Api::new().await;
    let fx = &api.fx;
    let token = token(&api, "cluster-9").await;
    let key = MachineKey::generate().unwrap();
    let metadata = Metadata {
        backend_identity: format!("k8s:https://203.0.113.9:6443/|{NAMESPACE}"),
        ..k8s_meta()
    };
    let r = post_claim(fx, &claim_for(fx, &key, &token, &metadata), "198.51.100.27").await;
    assert_eq!(r.status, 200, "{}", r.body);
}

// --- OV4d2 T10: the link rule of a k8s claim, and the laptop Helm line -------------------------

use std::sync::Arc;

use wrapt_threads::runner::link::{
    ConsoleTarget, LinkHub, LinkHubHandle, LinkOptions, LinkTargets,
};
use wrapt_threads::runner::link_key::load_or_create;
use wrapt_threads::runner::pairing::{PairingRuntime, PairingSettings};
use wrapt_threads::seats::AesSeatSecrets;

const HELM: &str = "/api/v1/admin/runner-pairing-tokens:helm";
const RUNNER_IMAGE: &str = "registry.example/wrapt/wrapt@sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const HELM_THREAD_IMAGE: &str = "registry.example/wrapt/thread@sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn linked(mut metadata: Metadata) -> Metadata {
    metadata.link = Some(vec![1]);
    metadata
}

/// A fixture whose Wrapt has no `seat_key`.
async fn api_without_seat_key() -> Api {
    let mut fx = Fx::new().await;
    fx.deps.seats = Arc::new(AesSeatSecrets::new(None));
    fx.service = wrapt_threads::service(fx.deps.clone());
    Api::over(fx).await
}

#[tokio::test]
async fn a_k8s_claim_with_link_versions_gets_runner_dials_when_the_link_key_exists() {
    let api = Api::new().await;
    let fx = &api.fx;
    let token = token(&api, "cluster-5").await;
    let key = MachineKey::generate().unwrap();
    let wrapt = load_or_create(&fx.deps).await.unwrap();
    let r = post_claim(
        fx,
        &claim_for(fx, &key, &token, &linked(k8s_meta())),
        "198.51.100.30",
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["link"]["direction"], "runner_dials");
    assert_eq!(r.body["link"]["wrapt_key"], wrapt.public_line());
    let (direction, versions): (Option<String>, Option<Vec<i16>>) =
        sqlx::query_as("SELECT link_direction, link_versions FROM threads.runner_pairing")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(direction.as_deref(), Some("runner_dials"));
    assert_eq!(versions, Some(vec![1]));
}

#[tokio::test]
async fn a_k8s_claim_with_link_versions_pairs_in_direct_mode_without_seat_key() {
    // Merging this change must alter nothing on an installation without `seat_key` (plan D8).
    let api = api_without_seat_key().await;
    let fx = &api.fx;
    let token = token(&api, "cluster-6").await;
    let key = MachineKey::generate().unwrap();
    let r = post_claim(
        fx,
        &claim_for(fx, &key, &token, &linked(k8s_meta())),
        "198.51.100.31",
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body.get("link").is_none_or(Value::is_null), "{}", r.body);
    let (direction, state): (Option<String>, String) =
        sqlx::query_as("SELECT link_direction, state FROM threads.runner_pairing")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!((direction, state.as_str()), (None, "pending"));
    // The same claim again returns the same pairing, still without a link.
    let again = post_claim(
        fx,
        &claim_for(fx, &key, &token, &linked(k8s_meta())),
        "198.51.100.31",
    )
    .await;
    assert_eq!(again.status, 200, "{}", again.body);
    assert_eq!(again.body["pairing_id"], r.body["pairing_id"]);
    assert!(again.body.get("link").is_none_or(Value::is_null));
}

#[tokio::test]
async fn a_docker_claim_with_link_versions_keeps_the_service_unavailable_rule_without_seat_key() {
    let api = api_without_seat_key().await;
    let fx = &api.fx;
    let token = token(&api, "docker-1").await;
    let key = MachineKey::generate().unwrap();
    let r = post_claim(
        fx,
        &claim_for(fx, &key, &token, &linked(meta())),
        "198.51.100.32",
    )
    .await;
    assert_eq!(r.status, 503, "{}", r.body);
    assert!(r.body.to_string().contains("seat_key"), "{}", r.body);
    let unused = count(
        fx,
        "SELECT count(*) FROM threads.runner_pairing_token WHERE used_at IS NULL",
    )
    .await;
    assert_eq!(unused, 1, "the token stays unused");
}

/// Wrapt on a computer without a stable address: no `core_url`, the runner and thread images.
async fn laptop_api(seat_key: bool) -> Api {
    let mut fx = Fx::new().await;
    let mut s: PairingSettings = fx.deps.pairing.settings().clone();
    s.core_url = None;
    s.runner_binary_url = None;
    s.runner_binary_sha256 = None;
    s.runner_image = Some(RUNNER_IMAGE.to_owned());
    s.thread_image = Some(HELM_THREAD_IMAGE.to_owned());
    fx.deps.pairing = Arc::new(PairingRuntime::new(s));
    if !seat_key {
        fx.deps.seats = Arc::new(AesSeatSecrets::new(None));
    }
    fx.service = wrapt_threads::service(fx.deps.clone());
    Api::over(fx).await
}

/// The link hub, attached to the fixture's runtime (the targets are not used here).
async fn start_hub(api: &Api) -> LinkHubHandle {
    let key = load_or_create(&api.fx.deps).await.unwrap();
    let nowhere = "127.0.0.1:9".parse().unwrap();
    LinkHub::start(
        api.fx.deps.clone(),
        key,
        LinkTargets {
            sandbox: nowhere,
            console: ConsoleTarget::Fixed(nowhere.to_string()),
            app: axum::Router::new(),
        },
        LinkOptions::default(),
    )
}

async fn helm(api: &Api, body: Value) -> super::support::http::Reply {
    api.call_as_session("sess-admin", "POST", HELM, HELM, &[], Some(body))
        .await
}

#[tokio::test]
async fn the_laptop_helm_line_waits_for_wrapt_and_the_response_carries_the_token_id() {
    let api = laptop_api(true).await;
    let hub = start_hub(&api).await;
    let fx = &api.fx;
    let wrapt = load_or_create(&fx.deps).await.unwrap();
    let r = helm(&api, json!({"name": "k8s-1"})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let token = r.body["token"].as_str().unwrap().to_owned();
    let line = r.body["helm_command"].as_str().unwrap();
    assert_eq!(
        line,
        format!(
            "helm install wrapt-runner-k8s-1 https://wrapt.example/runner/chart.tgz \
             --namespace wrapt-runner-k8s-1 --create-namespace --set linkService=LoadBalancer \
             --set 'wraptKey={}' --set image={RUNNER_IMAGE} --set threadImage={HELM_THREAD_IMAGE} \
             --set-file pairingToken=wrapt-pairing-token",
            wrapt.public_line()
        )
    );
    assert!(!line.contains("server="), "no server in the laptop line");
    assert!(!line.contains(&token) && !line.contains("wrpt_pair_"));
    // The token is a join token: sealed, waiting for an address, and `id` names its row.
    let id: Uuid = r.body["id"].as_str().unwrap().parse().unwrap();
    let (sealed, state, profile): (bool, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT join_sealed IS NOT NULL, join_state, profile
         FROM threads.runner_pairing_token WHERE id = $1",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        (sealed, state.as_deref(), profile.as_deref()),
        (true, Some("waiting"), Some("k8s-1"))
    );
    let audit = audit_rows(fx, "threads.runner_pairing_token_created").await;
    assert_eq!(audit.len(), 1);
    assert!(!audit[0].1.contains(&token));
    hub.stop().await;
}

#[tokio::test]
async fn the_stable_address_helm_line_is_unchanged_and_also_carries_the_id() {
    let mut fx = Fx::new().await;
    let mut s = fx.deps.pairing.settings().clone();
    s.runner_image = Some(RUNNER_IMAGE.to_owned());
    s.thread_image = Some(HELM_THREAD_IMAGE.to_owned());
    fx.deps.pairing = Arc::new(PairingRuntime::new(s));
    fx.service = wrapt_threads::service(fx.deps.clone());
    let api = Api::over(fx).await;
    let r = helm(&api, json!({"name": "k8s-2"})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let line = r.body["helm_command"].as_str().unwrap();
    assert!(line.contains("--set server="), "{line}");
    assert!(
        !line.contains("linkService") && !line.contains("wraptKey"),
        "{line}"
    );
    let id: Uuid = r.body["id"].as_str().unwrap().parse().unwrap();
    let sealed: bool = sqlx::query_scalar(
        "SELECT join_sealed IS NOT NULL FROM threads.runner_pairing_token WHERE id = $1",
    )
    .bind(id)
    .fetch_one(api.fx.test.admin())
    .await
    .unwrap();
    assert!(!sealed, "a stable address needs no sealed token");
}

#[tokio::test]
async fn the_laptop_helm_route_needs_the_link_and_names_seat_key() {
    // No seat_key: the key cannot load.
    let api = laptop_api(false).await;
    let r = helm(&api, json!({"name": "k8s-3"})).await;
    assert_eq!(r.status, 503, "{}", r.body);
    assert_eq!(r.reason(), "pairing_unavailable");
    assert!(r.body.to_string().contains("seat_key"), "{}", r.body);
    assert_eq!(
        count(&api.fx, "SELECT count(*) FROM threads.runner_pairing_token").await,
        0
    );
    // seat_key but no hub running: also unavailable, also naming it.
    let api = laptop_api(true).await;
    let r = helm(&api, json!({"name": "k8s-4"})).await;
    assert_eq!(r.status, 503, "{}", r.body);
    assert_eq!(r.reason(), "pairing_unavailable");
    assert!(r.body.to_string().contains("seat_key"), "{}", r.body);
    assert_eq!(
        count(&api.fx, "SELECT count(*) FROM threads.runner_pairing_token").await,
        0
    );
}
