//! The generic credentials of a thread (OS7d-1 T4, ADR-0121 P6 and P7). `credentials` carries
//! every delivered credential by harness-qualified id; the requirements come from the thread's
//! pins; `credentials_missing` lists what the owner still has to connect; the loop-run rule is
//! per provider; a repository's opt-ins are stored per harness.

use std::sync::Arc;

use serde_json::{Value, json};
use wrapt_threads::sandbox;
use wrapt_threads_api::internal::{
    CredentialsQuery, InternalErrorCode, RepoConfig, RepoConfigEntry, SandboxCredentials,
};

use super::loop_runs::{RUN, spec, start};
use super::support::harness::{acme, credential, credentials_bundle};
use super::support::*;

const KEY_ANN: &str = "ak_fictional_0001";
const URL_ANN: &str = "https://acme.example";

fn query() -> CredentialsQuery {
    CredentialsQuery { generation: 1 }
}

fn with_keys(fx: &Fx, keys: &Arc<FakePersonalKeys>) -> wrapt_threads::ThreadsDeps {
    let mut deps = fx.deps.clone();
    deps.personal_credentials = keys.clone();
    deps
}

async fn thread_of(fx: &Fx, n: u128) {
    let project = fx
        .pproject(&format!("Project {n}"), &[("acme/app", "main")])
        .await;
    fx.service
        .create(
            &fx.cx(member(n)),
            input(json!({"goal": "x", "project": project})),
        )
        .await
        .unwrap();
}

/// Builds the binding of `th-<n>`, which pins the harnesses that apply now.
async fn pin(fx: &Fx, n: u128) {
    sandbox::binding(&fx.deps, &format!("th-{n}"))
        .await
        .unwrap();
}

fn acme_new(sha: char) -> wrapt_plugins_api::ContentBundle {
    credentials_bundle(
        "acme-harness",
        "2.0.0",
        sha,
        vec![credential(
            "acme-new",
            "acme",
            &[("ACME_NEW_TOKEN", "token")],
        )],
    )
}

async fn delivered(deps: &wrapt_threads::ThreadsDeps) -> SandboxCredentials {
    sandbox::credentials(deps, "th-1", &query()).await.unwrap()
}

fn ids(got: &SandboxCredentials) -> Vec<String> {
    got.credentials.keys().cloned().collect()
}

async fn audit_details(fx: &Fx) -> Vec<Value> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT details::text FROM audit.entry WHERE action = 'threads.credentials.delivered'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    rows.iter()
        .map(|t| serde_json::from_str(t).unwrap())
        .collect()
}

// ---- the wire ---------------------------------------------------------------------------------

#[tokio::test]
async fn without_a_key_the_map_is_empty_and_omitted() {
    let fx = Fx::new().await;
    fx.harness.install(acme("1.0.0", 'a'));
    thread_of(&fx, 1).await;
    pin(&fx, 1).await;
    let got = delivered(&with_keys(&fx, &FakePersonalKeys::new())).await;
    assert!(got.credentials.is_empty());
    let wire = serde_json::to_value(&got).unwrap();
    assert!(wire.get("credentials").is_none(), "an empty map is omitted");
    let back: SandboxCredentials = serde_json::from_value(wire).unwrap();
    assert!(back.credentials.is_empty(), "serde default when absent");
}

// ---- generic over the thread's pinned harnesses -----------------------------------------------

#[tokio::test]
async fn a_pinned_harness_credential_is_delivered_by_its_qualified_id() {
    let fx = Fx::new().await;
    fx.harness.install(acme("1.0.0", 'a'));
    thread_of(&fx, 1).await;
    pin(&fx, 1).await;
    let keys = FakePersonalKeys::new();
    keys.set(user(1), KEY_ANN, URL_ANN);
    let got = delivered(&with_keys(&fx, &keys)).await;
    assert_eq!(ids(&got), ["acme-harness.acme-key"]);
    let c = &got.credentials["acme-harness.acme-key"];
    assert_eq!(
        (c.token.expose(), c.base_url.as_str(), c.provider.as_str()),
        (KEY_ANN, URL_ANN, "acme")
    );
    assert_eq!(c.env["ACME_API_TOKEN"], "token");
    let audit = audit_details(&fx).await;
    assert_eq!(audit[0]["credentials"], json!(["acme-harness.acme-key"]));
    assert_eq!(
        audit[0]["credentials_owner"],
        json!(user(1).as_uuid().to_string())
    );
    assert!(
        !audit[0].to_string().contains(KEY_ANN),
        "the key is never audited"
    );
}

fn same_id_harnesses(fx: &Fx, env_of: impl Fn(&str) -> String) {
    for (plugin, provider, sha) in [
        ("alpha-harness", "alpha", 'a'),
        ("beta-harness", "beta", 'b'),
    ] {
        fx.harness.install(credentials_bundle(
            plugin,
            "1.0.0",
            sha,
            vec![credential("key", provider, &[(&env_of(provider), "token")])],
        ));
    }
}

#[tokio::test]
async fn two_harnesses_with_the_same_local_id_both_deliver() {
    let fx = Fx::new().await;
    same_id_harnesses(&fx, |p| format!("{}_TOKEN", p.to_uppercase()));
    thread_of(&fx, 1).await;
    pin(&fx, 1).await;
    let keys = FakePersonalKeys::new();
    keys.set_for(
        "alpha",
        user(1),
        "alpha_fictional_1",
        "https://alpha.example",
    );
    keys.set_for("beta", user(1), "beta_fictional_1", "https://beta.example");
    let got = delivered(&with_keys(&fx, &keys)).await;
    assert_eq!(ids(&got), ["alpha-harness.key", "beta-harness.key"]);
    assert_eq!(
        got.credentials["alpha-harness.key"].token.expose(),
        "alpha_fictional_1"
    );
    assert_eq!(
        got.credentials["beta-harness.key"].token.expose(),
        "beta_fictional_1"
    );
}

#[tokio::test]
async fn two_harnesses_declaring_the_same_env_variable_are_refused_at_delivery() {
    let fx = Fx::new().await;
    same_id_harnesses(&fx, |_| "SHARED_TOKEN".to_owned());
    thread_of(&fx, 1).await;
    pin(&fx, 1).await;
    let keys = FakePersonalKeys::new();
    keys.set_for(
        "alpha",
        user(1),
        "alpha_fictional_1",
        "https://alpha.example",
    );
    keys.set_for("beta", user(1), "beta_fictional_1", "https://beta.example");
    let err = sandbox::credentials(&with_keys(&fx, &keys), "th-1", &query())
        .await
        .unwrap_err();
    assert_eq!(err.code, InternalErrorCode::CredentialConflict);
    let detail = err.detail.clone().unwrap_or_default();
    assert!(detail.contains("SHARED_TOKEN"), "{detail}");
    assert!(!detail.contains("fictional_1"), "never quotes a value");
    assert!(audit_details(&fx).await.is_empty(), "nothing was delivered");
}

// ---- M3: requirements follow the pins ---------------------------------------------------------

#[tokio::test]
async fn resume_after_an_upgrade_keeps_the_pinned_requirement() {
    let fx = Fx::new().await;
    fx.harness.install(acme("1.0.0", 'a'));
    thread_of(&fx, 1).await;
    pin(&fx, 1).await;
    // The harness is upgraded: 2.0.0 declares another credential and drops the first.
    fx.harness.install(acme_new('b'));
    let keys = FakePersonalKeys::new();
    keys.set(user(1), KEY_ANN, URL_ANN);
    let got = delivered(&with_keys(&fx, &keys)).await;
    assert!(
        got.credentials.contains_key("acme-harness.acme-key"),
        "{:?}",
        ids(&got)
    );
    assert!(!got.credentials.contains_key("acme-harness.acme-new"));
}

#[tokio::test]
async fn a_new_thread_after_a_harness_upgrade_pins_the_new_requirement() {
    let fx = Fx::new().await;
    fx.harness.install(acme("1.0.0", 'a'));
    fx.harness.install(acme_new('b'));
    thread_of(&fx, 1).await;
    pin(&fx, 1).await;
    let keys = FakePersonalKeys::new();
    keys.set(user(1), KEY_ANN, URL_ANN);
    let got = delivered(&with_keys(&fx, &keys)).await;
    assert!(
        got.credentials.contains_key("acme-harness.acme-new"),
        "{:?}",
        ids(&got)
    );
    assert!(!got.credentials.contains_key("acme-harness.acme-key"));
}

#[tokio::test]
async fn a_thread_with_no_pins_delivers_nothing_and_misses_nothing() {
    let fx = Fx::new().await;
    thread_of(&fx, 1).await;
    let keys = FakePersonalKeys::new();
    keys.set(user(1), KEY_ANN, URL_ANN);
    // A harness installed after the thread was bound (it has no pins) is not adopted.
    fx.harness.install(acme("1.0.0", 'a'));
    let deps = with_keys(&fx, &keys);
    assert!(delivered(&deps).await.credentials.is_empty());
    assert!(keys.asked().is_empty(), "nothing is looked up");
    let view = wrapt_threads::service(deps)
        .get(&fx.cx(member(1)), "TH-1")
        .await
        .unwrap();
    assert!(view.credentials_missing.is_empty());
}

// ---- integration_blocked{provider} ------------------------------------------------------------

#[tokio::test]
async fn a_loop_run_gets_a_credential_only_when_its_version_declares_the_provider() {
    for (declared, expected) in [
        (vec!["acme"], true),
        (vec!["github", "acme"], true),
        (vec!["github"], false),
        (vec![], false),
    ] {
        let fx = Fx::new().await;
        fx.harness.install(acme("1.0.0", 'a'));
        let mut s = spec(RUN);
        s.integrations = declared.iter().map(|d| (*d).to_owned()).collect();
        start(&fx, s).await;
        pin(&fx, 1).await;
        let keys = FakePersonalKeys::new();
        keys.set(user(1), KEY_ANN, URL_ANN);
        let got = delivered(&with_keys(&fx, &keys)).await;
        assert_eq!(
            got.credentials.contains_key("acme-harness.acme-key"),
            expected,
            "{declared:?}"
        );
    }
}

// ---- credentials_missing ----------------------------------------------------------------------

async fn view_of(fx: &Fx, keys: &Arc<FakePersonalKeys>, viewer: u128) -> Vec<(String, String)> {
    wrapt_threads::service(with_keys(fx, keys))
        .get(&fx.cx(member(viewer)), "TH-1")
        .await
        .unwrap()
        .credentials_missing
        .into_iter()
        .map(|m| (m.id, m.label))
        .collect()
}

#[tokio::test]
async fn a_missing_credential_is_listed_with_its_label_for_the_owner_only() {
    let fx = Fx::new().await;
    fx.harness.install(acme("1.0.0", 'a'));
    thread_of(&fx, 1).await;
    pin(&fx, 1).await;
    fx.make_admin(2).await;
    let keys = FakePersonalKeys::new();
    // The owner without a key.
    assert_eq!(
        view_of(&fx, &keys, 1).await,
        [(
            "acme-harness.acme-key".to_owned(),
            "acme-key key".to_owned()
        )]
    );
    // Another viewer: nothing, and the store is not asked.
    let before = keys.asked().len();
    assert_eq!(view_of(&fx, &keys, 2).await, []);
    assert_eq!(keys.asked().len(), before);
    // The owner with a key.
    keys.set(user(1), KEY_ANN, URL_ANN);
    assert_eq!(view_of(&fx, &keys, 1).await, []);
    // A failing lookup is not "missing".
    keys.fail(true);
    assert_eq!(view_of(&fx, &keys, 1).await, []);
}

#[tokio::test]
async fn credentials_missing_is_omitted_when_empty_and_optional_to_read() {
    let fx = Fx::new().await;
    fx.harness.install(acme("1.0.0", 'a'));
    thread_of(&fx, 1).await;
    pin(&fx, 1).await;
    let keys = FakePersonalKeys::new();
    let get = async |keys: &Arc<FakePersonalKeys>| {
        let view = wrapt_threads::service(with_keys(&fx, keys))
            .get(&fx.cx(member(1)), "TH-1")
            .await
            .unwrap();
        serde_json::to_value(&view).unwrap()
    };
    assert_eq!(
        get(&keys).await["credentials_missing"][0]["id"],
        "acme-harness.acme-key"
    );
    keys.set(user(1), KEY_ANN, URL_ANN);
    let wire = get(&keys).await;
    assert!(wire.get("credentials_missing").is_none());
    let back: wrapt_threads_api::Thread = serde_json::from_value(wire).unwrap();
    assert!(back.credentials_missing.is_empty());
}

// ---- redaction learns every delivered value ---------------------------------------------------

#[tokio::test]
async fn every_delivered_credential_value_is_redacted_from_posted_events() {
    use super::stream::{batch, ev};
    let fx = Fx::new().await;
    fx.harness.install(acme("1.0.0", 'a'));
    thread_of(&fx, 1).await;
    pin(&fx, 1).await;
    let keys = FakePersonalKeys::new();
    keys.set(user(1), KEY_ANN, URL_ANN);
    delivered(&with_keys(&fx, &keys)).await;
    let leaked = format!("a={KEY_ANN}");
    let b = batch(
        1,
        vec![ev("message.agent", json!({"msg_id": "m1", "text": leaked}))],
    );
    sandbox::ingest(&fx.deps, "th-1", &b).await.unwrap();
    let stored: Vec<String> =
        sqlx::query_scalar("SELECT payload::text FROM threads.event WHERE kind = 'message.agent'")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(stored.len(), 1);
    assert!(!stored[0].contains(KEY_ANN), "{}", stored[0]);
}

// ---- a repository's opt-ins -------------------------------------------------------------------

#[tokio::test]
async fn repo_config_stores_the_opt_ins_per_harness_and_replaces_them() {
    let fx = Fx::new().await;
    thread_of(&fx, 1).await;
    let stored = async || -> Value {
        sqlx::query_scalar("SELECT harness_opt_in FROM threads.thread_repo ORDER BY repo LIMIT 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap()
    };
    assert_eq!(stored().await, json!({}), "the default");
    let config = |opt_in: &[(&str, bool)]| RepoConfig {
        generation: 1,
        repos: vec![RepoConfigEntry {
            repo: "acme/app".to_owned(),
            egress: vec![],
            harness_opt_in: opt_in.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect(),
        }],
    };
    sandbox::repo_config(
        &fx.deps,
        "th-1",
        &config(&[("acme", true), ("beta", false)]),
    )
    .await
    .unwrap();
    assert_eq!(stored().await, json!({"acme": true, "beta": false}));
    let ack = sandbox::repo_config(&fx.deps, "th-1", &config(&[]))
        .await
        .unwrap();
    assert_eq!(ack.updated, 1);
    assert_eq!(stored().await, json!({}));
}
