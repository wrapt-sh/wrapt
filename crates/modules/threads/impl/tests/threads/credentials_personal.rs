//! The owner's personal credential in `GET /sandbox/{id}/credentials`: the one of
//! `threads.thread.owner_id` and no one else's, no per-repository gate for an interactive thread,
//! the audit names whose credentials were delivered, and a handover landing during a delivery never
//! moves the old owner's to the new owner's machine.

use std::sync::Arc;

use serde_json::json;
use wrapt_threads::sandbox;
use wrapt_threads_api::RequestHandover;
use wrapt_threads_api::internal::{
    CredentialsQuery, DeliveredCredential, InternalErrorCode, SandboxCredentials,
};

use super::loop_runs::{RUN, spec, start};
use super::support::harness::acme;
use super::support::*;

const KEY_ANN: &str = "tk_fictional_0001";
const KEY_BOB: &str = "tk_fictional_0002";
const URL_ANN: &str = "https://acme.ann.example";
const URL_BOB: &str = "https://acme.bob.example";

fn query() -> CredentialsQuery {
    CredentialsQuery { generation: 1 }
}

fn with_keys(fx: &Fx, keys: &Arc<FakePersonalKeys>) -> wrapt_threads::ThreadsDeps {
    let mut deps = fx.deps.clone();
    deps.personal_credentials = keys.clone();
    deps
}

/// A server with `acme-harness` installed.
async fn with_acme() -> Fx {
    let fx = Fx::new().await;
    fx.harness.install(acme("1.0.0", 'a'));
    fx
}

/// The delivered credential of `acme-harness`.
fn key(got: &SandboxCredentials) -> Option<&DeliveredCredential> {
    got.credentials.get("acme-harness.acme-key")
}

/// Thread TH-n started by user n in a project with a repository, bound to its harnesses.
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
    pin(fx, n).await;
}

/// Builds the binding of `th-<n>`, which pins the harnesses that apply now.
async fn pin(fx: &Fx, n: u128) {
    sandbox::binding(&fx.deps, &format!("th-{n}"))
        .await
        .unwrap();
}

async fn audit_details(fx: &Fx) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT details::text FROM audit.entry WHERE action = 'threads.credentials.delivered'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn the_starters_key_and_base_url_are_delivered_without_any_repository_flag() {
    let fx = with_acme().await;
    thread_of(&fx, 1).await;
    let keys = FakePersonalKeys::new();
    keys.set(user(1), KEY_ANN, URL_ANN);
    let got = sandbox::credentials(&with_keys(&fx, &keys), "th-1", &query())
        .await
        .unwrap();
    let c = key(&got).expect("the starter's key");
    assert_eq!(c.token.expose(), KEY_ANN);
    assert_eq!(c.base_url, URL_ANN);
    assert_eq!(keys.asked(), [user(1).as_uuid()]);
}

#[tokio::test]
async fn another_persons_key_is_never_delivered() {
    let fx = with_acme().await;
    thread_of(&fx, 1).await;
    thread_of(&fx, 2).await;
    let keys = FakePersonalKeys::new();
    keys.set(user(1), KEY_ANN, URL_ANN);
    keys.set(user(2), KEY_BOB, URL_BOB);
    let deps = with_keys(&fx, &keys);
    let ann = sandbox::credentials(&deps, "th-1", &query()).await.unwrap();
    let bob = sandbox::credentials(&deps, "th-2", &query()).await.unwrap();
    assert_eq!(key(&ann).unwrap().token.expose(), KEY_ANN);
    let bob = key(&bob).unwrap();
    assert_eq!(
        (bob.token.expose(), bob.base_url.as_str()),
        (KEY_BOB, URL_BOB)
    );
    // A thread whose owner has no key never gets someone else's.
    keys.remove(user(2));
    let bob = sandbox::credentials(&deps, "th-2", &query()).await.unwrap();
    assert!(key(&bob).is_none());
}

#[tokio::test]
async fn no_key_gives_no_credential_and_the_agent_token_is_still_delivered() {
    let fx = with_acme().await;
    thread_of(&fx, 1).await;
    let keys = FakePersonalKeys::new();
    let got = sandbox::credentials(&with_keys(&fx, &keys), "th-1", &query())
        .await
        .unwrap();
    assert!(key(&got).is_none());
    assert!(!got.agent.token.expose().is_empty());
    let audit = audit_details(&fx).await.join("");
    assert!(
        !audit.contains("credentials_owner"),
        "no owner when nothing was delivered"
    );
}

#[tokio::test]
async fn a_failing_key_lookup_delivers_none_and_keeps_the_agent_token() {
    let (logs, _guard) = log::capture();
    let fx = with_acme().await;
    thread_of(&fx, 1).await;
    let keys = FakePersonalKeys::new();
    keys.set(user(1), KEY_ANN, URL_ANN);
    keys.fail(true);
    let got = sandbox::credentials(&with_keys(&fx, &keys), "th-1", &query())
        .await
        .unwrap();
    assert!(key(&got).is_none());
    assert!(!got.agent.token.expose().is_empty());
    assert!(!logs.text().contains(KEY_ANN));
}

#[tokio::test]
async fn a_loop_run_gets_the_owners_key_only_when_its_version_declares_the_provider() {
    for (declared, delivered) in [
        (vec!["acme"], true),
        (vec!["github"], false),
        (vec![], false),
    ] {
        let fx = with_acme().await;
        let mut s = spec(RUN);
        s.integrations = declared.iter().map(|d| (*d).to_owned()).collect();
        start(&fx, s).await;
        pin(&fx, 1).await;
        let keys = FakePersonalKeys::new();
        keys.set(user(1), KEY_ANN, URL_ANN);
        keys.set(user(2), KEY_BOB, URL_BOB);
        let got = sandbox::credentials(&with_keys(&fx, &keys), "th-1", &query())
            .await
            .unwrap();
        match key(&got) {
            Some(t) => {
                assert!(delivered);
                assert_eq!(t.token.expose(), KEY_ANN, "the loop owner's key");
            }
            None => assert!(!delivered),
        }
    }
}

#[tokio::test]
async fn a_key_removed_between_two_calls_is_absent_on_the_second() {
    let fx = with_acme().await;
    thread_of(&fx, 1).await;
    let keys = FakePersonalKeys::new();
    keys.set(user(1), KEY_ANN, URL_ANN);
    let deps = with_keys(&fx, &keys);
    let got = sandbox::credentials(&deps, "th-1", &query()).await.unwrap();
    assert!(key(&got).is_some());
    keys.remove(user(1));
    let got = sandbox::credentials(&deps, "th-1", &query()).await.unwrap();
    assert!(key(&got).is_none());
}

#[tokio::test]
async fn the_audit_names_the_owner_and_never_the_key() {
    let fx = with_acme().await;
    thread_of(&fx, 1).await;
    let keys = FakePersonalKeys::new();
    keys.set(user(1), KEY_ANN, URL_ANN);
    sandbox::credentials(&with_keys(&fx, &keys), "th-1", &query())
        .await
        .unwrap();
    let rows = audit_details(&fx).await;
    assert_eq!(rows.len(), 1);
    let text = &rows[0];
    assert!(
        text.contains("\"credentials\": [\"acme-harness.acme-key\"]"),
        "{text}"
    );
    assert!(text.contains("\"github\": false"), "{text}");
    assert!(
        text.contains(&format!("\"credentials_owner\": \"{}\"", user(1).as_uuid())),
        "{text}"
    );
    assert!(!text.contains(KEY_ANN), "the key is never audited");
}

// ---- handover fence --------------------------------------------------------

fn to(n: u128) -> RequestHandover {
    RequestHandover { to: user(n) }
}

/// A running thread of user 1 and a handover to user 2 that has been requested but not accepted.
async fn running_with_a_requested_handover() -> Fx {
    let fx = with_acme().await;
    let t = fx.start("work").await;
    pin(&fx, 1).await;
    fx.service
        .request_handover(&fx.cx(member(1)), &t.summary.key, to(2))
        .await
        .unwrap();
    fx
}

/// The whole handover (accept and the scrub confirmation) as one awaited future.
fn handover_hook(
    fx: &Fx,
) -> Arc<dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync>
{
    let service = fx.service.clone();
    let deps = fx.deps.clone();
    let cx = fx.cx(member(2));
    Arc::new(move || {
        let (service, deps, cx) = (service.clone(), deps.clone(), cx.clone());
        Box::pin(async move {
            service.accept_handover(&cx, "TH-1").await.unwrap();
            wrapt_threads::handover::complete_scrubbing(&deps, "TH-1")
                .await
                .unwrap();
        })
    })
}

#[tokio::test]
async fn a_handover_landing_between_key_choice_and_delivery_is_retryable_and_gives_no_key() {
    let fx = running_with_a_requested_handover().await;
    let keys = FakePersonalKeys::new();
    keys.set(user(1), KEY_ANN, URL_ANN);
    keys.set(user(2), KEY_BOB, URL_BOB);
    keys.after_choice(handover_hook(&fx));
    let err = sandbox::credentials(&with_keys(&fx, &keys), "th-1", &query())
        .await
        .unwrap_err();
    // Retryable, never `stale_generation`: the generation did not change, so a late
    // `stale_generation` reply would make the guest delete the new owner's credentials.
    assert_eq!(err.code, InternalErrorCode::ScrubPending);
    assert_eq!(
        fx.scalar::<String>(
            "SELECT owner_id::text FROM threads.thread WHERE number = $1::bigint",
            "1"
        )
        .await,
        user(2).as_uuid().to_string(),
        "the handover did land"
    );
    assert!(
        audit_details(&fx).await.is_empty(),
        "nothing was delivered or audited"
    );
}

#[tokio::test]
async fn after_a_handover_the_new_owner_gets_his_own_key_never_the_old_owners() {
    let fx = running_with_a_requested_handover().await;
    fx.service
        .accept_handover(&fx.cx(member(2)), "TH-1")
        .await
        .unwrap();
    wrapt_threads::handover::complete_scrubbing(&fx.deps, "TH-1")
        .await
        .unwrap();
    let keys = FakePersonalKeys::new();
    keys.set(user(1), KEY_ANN, URL_ANN);
    // (iii) the new owner has no key: none, not the old owner's.
    let got = sandbox::credentials(&with_keys(&fx, &keys), "th-1", &query())
        .await
        .unwrap();
    assert!(key(&got).is_none());
    assert_eq!(keys.asked(), [user(2).as_uuid()]);
    // With his own key he gets that one.
    keys.set(user(2), KEY_BOB, URL_BOB);
    let got = sandbox::credentials(&with_keys(&fx, &keys), "th-1", &query())
        .await
        .unwrap();
    assert_eq!(key(&got).unwrap().token.expose(), KEY_BOB);
}

// ---- the notice field ------------------------------------------------------------------------

async fn viewed_by(fx: &Fx, keys: &Arc<FakePersonalKeys>, n: u128, thread: &str) -> bool {
    // `Fx::service` is built from `fx.deps`; the notice reads `deps.personal_credentials` of that service.
    let service = wrapt_threads::service(with_keys(fx, keys));
    service
        .get(&fx.cx(member(n)), thread)
        .await
        .unwrap()
        .credentials_missing
        .iter()
        .any(|m| m.id == "acme-harness.acme-key")
}

#[tokio::test]
async fn the_notice_is_true_only_for_an_owner_without_a_key() {
    let fx = with_acme().await;
    thread_of(&fx, 1).await;
    let keys = FakePersonalKeys::new();
    assert!(
        viewed_by(&fx, &keys, 1, "TH-1").await,
        "owner without a key"
    );
    keys.set(user(1), KEY_ANN, URL_ANN);
    assert!(!viewed_by(&fx, &keys, 1, "TH-1").await, "owner with a key");
    // Another viewer (an administrator who can read the thread) never sees it, and the lookup
    // is not even made for them.
    keys.remove(user(1));
    fx.make_admin(2).await;
    let before = keys.asked().len();
    assert!(!viewed_by(&fx, &keys, 2, "TH-1").await, "another viewer");
    assert_eq!(keys.asked().len(), before, "only the owner's view asks");
}

#[tokio::test]
async fn the_notice_for_a_loop_run_needs_a_declared_provider() {
    for (declared, expected) in [
        (vec!["acme"], true),
        (vec!["github"], false),
        (vec![], false),
    ] {
        let fx = with_acme().await;
        let mut s = spec(RUN);
        s.integrations = declared.iter().map(|d| (*d).to_owned()).collect();
        start(&fx, s).await;
        pin(&fx, 1).await;
        let keys = FakePersonalKeys::new();
        // The run's owner (user 1) has no key.
        assert_eq!(
            viewed_by(&fx, &keys, 1, "TH-1").await,
            expected,
            "{declared:?}"
        );
    }
}
