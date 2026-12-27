//! OV4a group A (ADR-0117 amendment, plan D4): a control-plane account acts only for the runner
//! profiles it registered or was assigned. Requests go through the internal router with the
//! caller fixed to a named account (`router_as`), so a test can be several accounts.

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_threads::runner::{MAX_OPERATION, NewProfile, TTL, create_profile};
use wrapt_threads::sandbox::router_as;
use wrapt_threads_api::AllowedFor;
use wrapt_threads_api::internal::paths;

use super::support::*;

fn profile(name: &str, refs: Value) -> NewProfile {
    NewProfile {
        name: name.to_owned(),
        kind: "k8s".to_owned(),
        config: json!({"namespace": name}),
        secret_refs: refs,
        capabilities: json!({"docker_in_thread": "unprivileged"}),
        backend_identity: Some(format!("k8s:test/{name}")),
        allowed_for: AllowedFor::default(),
        enabled: true,
        by: None,
    }
}

/// One request as the account `who`; the status of the answer.
async fn call(fx: &Fx, who: &str, method: &str, uri: &str, body: Option<Value>) -> u16 {
    let app = router_as(fx.deps.clone(), who, Uuid::now_v7());
    let b = Request::builder().method(method).uri(uri);
    let req = match body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&v).unwrap())),
        None => b.body(Body::empty()),
    }
    .unwrap();
    tower::ServiceExt::oneshot(app, req)
        .await
        .unwrap()
        .status()
        .as_u16()
}

fn announce_body(name: &str) -> Value {
    json!({"kind": "k8s", "capabilities": {"docker_in_thread": "unprivileged"},
           "backend_identity": format!("k8s:test/{name}")})
}

async fn announce(fx: &Fx, who: &str, name: &str) -> u16 {
    call(
        fx,
        who,
        "POST",
        &format!("/sandbox/runners/{name}:announce"),
        Some(announce_body(name)),
    )
    .await
}

async fn poll(fx: &Fx, who: &str, runners: &str, owner: Option<&str>) -> u16 {
    let mut uri = format!("/sandbox/commands?runner={runners}");
    if let Some(o) = owner {
        uri.push_str(&format!("&owner={o}"));
    }
    // `204` is a poll with nothing to say: served.
    match call(fx, who, "GET", &uri, None).await {
        204 => 200,
        other => other,
    }
}

async fn secret(fx: &Fx, who: &str, name: &str) -> u16 {
    secret_as(fx, who, name, None).await
}

async fn secret_as(fx: &Fx, who: &str, name: &str, owner: Option<&str>) -> u16 {
    let q = owner.map(|o| format!("?owner={o}")).unwrap_or_default();
    call(
        fx,
        who,
        "GET",
        &format!("/sandbox/runners/{name}/secrets/kube{q}"),
        None,
    )
    .await
}

async fn bound(fx: &Fx, profile: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT account FROM threads.runner_binding WHERE profile = $1 ORDER BY account",
    )
    .bind(profile)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

async fn lima(fx: &Fx) {
    create_profile(
        &fx.deps,
        &profile("lima", json!({"kubeconfig": "store:kube"})),
    )
    .await
    .unwrap();
    fx.secrets
        .put("lima", "kube", "ghp_fictionalMARKERvalue0123456789");
}

/// A sandbox pinned to `lima`.
async fn sandbox_on_lima(fx: &Fx) -> String {
    // Admitted while `lima` is momentarily live; afterwards no control plane has polled it.
    fx.live("lima").await;
    let key = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "on lima", "runner": "lima"})),
        )
        .await
        .unwrap()
        .summary
        .key;
    fx.no_lease("lima").await;
    format!("th-{}", number_of(&key))
}

/// Every request an internal route accepts for the sandbox `sb` (and the profile `lima`), one
/// per route template and method, with a body where the method wants one.
pub(super) fn every_route(sb: &str) -> Vec<(&'static str, &'static str, String, Option<Value>)> {
    let id = |t: &str| t.replace("{id}", sb);
    let empty = || Some(json!({}));
    vec![
        (
            paths::COMMANDS,
            "GET",
            "/sandbox/commands?runner=lima".to_owned(),
            None,
        ),
        (
            paths::RUNNER,
            "GET",
            "/sandbox/runners/lima".to_owned(),
            None,
        ),
        (
            paths::RUNNER,
            "POST",
            "/sandbox/runners/lima:announce".to_owned(),
            Some(announce_body("lima")),
        ),
        (
            paths::RUNNER_SECRET,
            "GET",
            "/sandbox/runners/lima/secrets/kube".to_owned(),
            None,
        ),
        (paths::SANDBOX, "GET", id(paths::SANDBOX), None),
        (paths::STATE, "POST", id(paths::STATE), empty()),
        (paths::STEPS, "POST", id(paths::STEPS), empty()),
        (paths::BINDING, "GET", id(paths::BINDING), None),
        (paths::REPO_CONFIG, "POST", id(paths::REPO_CONFIG), empty()),
        (paths::SEAT, "GET", id(paths::SEAT), None),
        (paths::CREDENTIALS, "GET", id(paths::CREDENTIALS), None),
        (paths::SKILL, "GET", id("/sandbox/{id}/skills/x/1"), None),
        (
            paths::HARNESS_SKILL,
            "GET",
            id("/sandbox/{id}/harness-skills/p/1/x"),
            None,
        ),
        (
            paths::WRITE_BACK,
            "POST",
            format!("/sandbox/credentials/{}:writeBack", Uuid::now_v7()),
            Some(json!({"sandbox": sb, "generation": 1, "fence": 1, "content": "x"})),
        ),
        (paths::EVENTS, "POST", id(paths::EVENTS), empty()),
        (
            paths::DRIVER_COMMANDS,
            "GET",
            id(paths::DRIVER_COMMANDS),
            None,
        ),
        (
            paths::DRIVER_COMMAND_ACK,
            "POST",
            id("/sandbox/{id}/driver-commands/1:ack"),
            empty(),
        ),
        (paths::LIMITS, "POST", id(paths::LIMITS), empty()),
        (
            paths::TUNNEL_IDENTITIES,
            "POST",
            paths::TUNNEL_IDENTITIES.to_owned(),
            Some(json!({"sandbox": sb, "machine": "m-1"})),
        ),
        (
            paths::SESSION_ARCHIVE,
            "GET",
            id(paths::SESSION_ARCHIVE),
            None,
        ),
        (
            paths::SESSION_ARCHIVE,
            "POST",
            id(paths::SESSION_ARCHIVE),
            empty(),
        ),
    ]
}

#[tokio::test]
async fn the_route_table_covers_every_internal_template() {
    let covered: std::collections::BTreeSet<&str> =
        every_route("th-1").iter().map(|r| r.0).collect();
    let all: std::collections::BTreeSet<&str> = paths::ALL.iter().copied().collect();
    assert_eq!(
        covered, all,
        "a new internal route needs a binding row here"
    );
}

#[tokio::test]
async fn another_account_is_refused_on_announce_poll_and_secret_of_a_bound_profile() {
    let fx = Fx::new().await;
    lima(&fx).await;
    assert_eq!(poll(&fx, "plane-a", "lima", Some("o1")).await, 200);
    assert_eq!(bound(&fx, "lima").await, ["plane-a"]);
    assert_eq!(announce(&fx, "plane-b", "lima").await, 403);
    assert_eq!(poll(&fx, "plane-b", "lima", Some("o2")).await, 403);
    assert_eq!(poll(&fx, "plane-b", "lima", None).await, 403);
    assert_eq!(secret(&fx, "plane-b", "lima").await, 403);
    // The profile of a poll is all-or-nothing: one foreign profile refuses the list, and the
    // other one is not claimed.
    create_profile(&fx.deps, &profile("other", json!({})))
        .await
        .unwrap();
    assert_eq!(poll(&fx, "plane-b", "other,lima", Some("o2")).await, 403);
    assert!(bound(&fx, "other").await.is_empty());
    // The owner is served.
    assert_eq!(announce(&fx, "plane-a", "lima").await, 200);
    assert_eq!(secret_as(&fx, "plane-a", "lima", Some("o1")).await, 200);
    assert_eq!(poll(&fx, "plane-a", "lima", Some("o1")).await, 200);
    assert_eq!(bound(&fx, "lima").await, ["plane-a"]);
}

#[tokio::test]
async fn another_account_is_refused_on_every_route_of_a_sandbox_of_a_bound_profile() {
    let fx = Fx::new().await;
    lima(&fx).await;
    let sb = sandbox_on_lima(&fx).await;
    assert_eq!(poll(&fx, "plane-a", "lima", Some("o1")).await, 200);
    for (template, method, uri, body) in every_route(&sb) {
        assert_eq!(
            call(&fx, "plane-b", method, &uri, body).await,
            403,
            "{method} {template}"
        );
    }
    // The owner passes the guard (whatever the route then says about its body).
    for (template, method, uri, body) in every_route(&sb) {
        let status = call(&fx, "plane-a", method, &uri, body).await;
        assert_ne!(status, 403, "{method} {template}");
    }
}

#[tokio::test]
async fn a_sandbox_route_needs_a_positive_binding_even_when_nothing_is_bound() {
    let fx = Fx::new().await;
    lima(&fx).await;
    let sb = sandbox_on_lima(&fx).await;
    // `lima` is unbound: a sandbox route never claims it.
    for (template, method, uri, body) in every_route(&sb) {
        if matches!(
            template,
            t if t == paths::COMMANDS || t == paths::RUNNER_SECRET || t == paths::RUNNER
        ) {
            continue;
        }
        assert_eq!(
            call(&fx, "plane-a", method, &uri, body).await,
            403,
            "{method} {template}"
        );
    }
    assert!(bound(&fx, "lima").await.is_empty());
}

#[tokio::test]
async fn an_unbound_profile_is_claimed_by_the_first_poll_announce_or_secret() {
    let fx = Fx::new().await;
    for (name, first) in [("p-poll", 0), ("p-announce", 1), ("p-secret", 2)] {
        create_profile(
            &fx.deps,
            &profile(name, json!({"kubeconfig": "store:kube"})),
        )
        .await
        .unwrap();
        fx.secrets.put(name, "kube", "v");
        let status = match first {
            0 => poll(&fx, "plane-a", name, Some("o1")).await,
            1 => announce(&fx, "plane-a", name).await,
            _ => secret(&fx, "plane-a", name).await,
        };
        assert_eq!(status, 200, "{name}");
        assert_eq!(bound(&fx, name).await, ["plane-a"], "{name}");
        assert_eq!(announce(&fx, "plane-b", name).await, 403, "{name}");
        assert_eq!(secret(&fx, "plane-b", name).await, 403, "{name}");
        assert_eq!(poll(&fx, "plane-b", name, Some("o2")).await, 403, "{name}");
    }
}

#[tokio::test]
async fn an_announce_of_a_new_name_binds_it() {
    let fx = Fx::new().await;
    assert_eq!(announce(&fx, "plane-a", "fresh").await, 200);
    assert_eq!(bound(&fx, "fresh").await, ["plane-a"]);
    assert_eq!(announce(&fx, "plane-b", "fresh").await, 403);
}

#[tokio::test]
async fn the_owner_keeps_working_after_its_lease_expired_and_renewed() {
    let fx = Fx::new().await;
    lima(&fx).await;
    assert_eq!(poll(&fx, "plane-a", "lima", Some("o1")).await, 200);
    fx.advance(i64::try_from(TTL.as_secs()).unwrap() + 5);
    assert_eq!(poll(&fx, "plane-a", "lima", Some("o1")).await, 200);
    fx.advance(i64::try_from((TTL + MAX_OPERATION).as_secs()).unwrap() + 5);
    // Long past the takeover window the binding is still the owner's: a stranger is refused.
    assert_eq!(poll(&fx, "plane-b", "lima", Some("o2")).await, 403);
    assert_eq!(poll(&fx, "plane-a", "lima", Some("o3")).await, 200);
    assert_eq!(bound(&fx, "lima").await, ["plane-a"]);
}

/// A lease row as the migration found it: held by `owner`, unbound.
async fn seed_lease(fx: &Fx, profile: &str, owner: &str, fenced: bool, expires_in: i64) {
    sqlx::query(
        "INSERT INTO threads.runner_lease (profile, owner_id, epoch, fenced, expires_at, renewed_at)
         VALUES ($1, $2, 3, $3, $4, $5)",
    )
    .bind(profile)
    .bind(owner)
    .bind(fenced)
    .bind(plus(fx.now(), expires_in))
    .bind(plus(fx.now(), expires_in - 90))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_migrated_live_fenced_lease_refuses_a_foreign_account_and_binds_its_own_controller() {
    let fx = Fx::new().await;
    lima(&fx).await;
    let sb = sandbox_on_lima(&fx).await;
    seed_lease(&fx, "lima", "incarnation-1", true, 60).await;
    assert!(bound(&fx, "lima").await.is_empty());
    // A foreign account: announce, secrets, a poll of another incarnation, sandbox routes.
    assert_eq!(announce(&fx, "plane-b", "lima").await, 403);
    assert_eq!(secret(&fx, "plane-b", "lima").await, 403);
    assert_eq!(
        poll(&fx, "plane-b", "lima", Some("incarnation-2")).await,
        403
    );
    assert_eq!(poll(&fx, "plane-b", "lima", None).await, 403);
    for (template, method, uri, body) in every_route(&sb) {
        assert_eq!(
            call(&fx, "plane-b", method, &uri, body).await,
            403,
            "{method} {template}"
        );
    }
    // Neither does the rightful account's announce or secret claim it: only a poll that proves
    // continuity (the same incarnation id) does.
    assert_eq!(announce(&fx, "plane-a", "lima").await, 403);
    assert_eq!(secret(&fx, "plane-a", "lima").await, 403);
    assert!(bound(&fx, "lima").await.is_empty());
    assert_eq!(
        poll(&fx, "plane-a", "lima", Some("incarnation-1")).await,
        200
    );
    assert_eq!(bound(&fx, "lima").await, ["plane-a"]);
    assert_eq!(announce(&fx, "plane-a", "lima").await, 200);
    assert_eq!(announce(&fx, "plane-b", "lima").await, 403);
}

#[tokio::test]
async fn an_unbound_profile_inside_the_takeover_window_is_not_claimed_without_continuity() {
    let fx = Fx::new().await;
    lima(&fx).await;
    // Expired, but not past `expires_at + MAX_OPERATION`.
    seed_lease(&fx, "lima", "incarnation-1", true, -10).await;
    assert_eq!(
        poll(&fx, "plane-b", "lima", Some("incarnation-2")).await,
        403
    );
    assert_eq!(announce(&fx, "plane-b", "lima").await, 403);
    // Past the window the profile is claimable again (the residual of the plan).
    fx.advance(i64::try_from(MAX_OPERATION.as_secs()).unwrap() + 20);
    assert_eq!(announce(&fx, "plane-b", "lima").await, 200);
    assert_eq!(bound(&fx, "lima").await, ["plane-b"]);
}

#[tokio::test]
async fn two_accounts_racing_for_a_fresh_profile_have_one_winner() {
    let fx = Fx::new().await;
    for round in 0..5 {
        let name = format!("race-{round}");
        create_profile(&fx.deps, &profile(&name, json!({})))
            .await
            .unwrap();
        let (a, b) = tokio::join!(
            poll(&fx, "plane-a", &name, Some("o1")),
            poll(&fx, "plane-b", &name, Some("o2")),
        );
        let mut got = [a, b];
        got.sort_unstable();
        assert_eq!(got[0], 200, "{name}: {a} {b}");
        assert_eq!(got[1], 403, "{name}: {a} {b}");
        assert_eq!(bound(&fx, &name).await.len(), 1, "{name}");
    }
}

/// The controller's own startup order for each named profile: read it, fetch its secrets,
/// announce, then poll (crates/sandbox cli). An admin-created profile is claimed by the read.
#[tokio::test]
async fn the_controller_startup_order_works_for_an_admin_created_profile() {
    let fx = Fx::new().await;
    lima(&fx).await;
    let get = |who: &'static str| {
        let fx = &fx;
        async move { call(fx, who, "GET", "/sandbox/runners/lima", None).await }
    };
    assert_eq!(get("plane-a").await, 200);
    assert_eq!(bound(&fx, "lima").await, ["plane-a"]);
    // A second account is refused at every step.
    assert_eq!(get("plane-b").await, 403);
    assert_eq!(secret(&fx, "plane-b", "lima").await, 403);
    assert_eq!(announce(&fx, "plane-b", "lima").await, 403);
    assert_eq!(poll(&fx, "plane-b", "lima", Some("o2")).await, 403);
    // The first account goes on through the rest of the sequence.
    assert_eq!(secret_as(&fx, "plane-a", "lima", Some("o1")).await, 200);
    assert_eq!(announce(&fx, "plane-a", "lima").await, 200);
    assert_eq!(poll(&fx, "plane-a", "lima", Some("o1")).await, 200);
    assert_eq!(bound(&fx, "lima").await, ["plane-a"]);
}

#[tokio::test]
async fn reading_a_migrated_unbound_live_profile_is_refused_to_a_foreign_account() {
    let fx = Fx::new().await;
    lima(&fx).await;
    seed_lease(&fx, "lima", "incarnation-1", true, 60).await;
    assert_eq!(
        call(&fx, "plane-b", "GET", "/sandbox/runners/lima", None).await,
        403
    );
    assert!(bound(&fx, "lima").await.is_empty());
}

/// D1 pin: an account that is not a paired runner's (a listed control-plane account, the Lima
/// runner's account) keeps `403` for a sandbox bound elsewhere and for a retired runner's one.
#[tokio::test]
async fn listed_and_lima_accounts_keep_403_for_a_foreign_or_retired_runners_sandbox() {
    let fx = Fx::new().await;
    lima(&fx).await;
    let sb = sandbox_on_lima(&fx).await;
    assert_eq!(poll(&fx, "plane-a", "lima", Some("o1")).await, 200);
    for who in ["plane-b", wrapt_threads::runner::lima::ACCOUNT_NAME] {
        assert_eq!(
            call(&fx, who, "GET", &format!("/sandbox/{sb}"), None).await,
            403,
            "{who} on a sandbox bound elsewhere"
        );
    }
    sqlx::query("UPDATE threads.runner_profile SET retired_at = now() WHERE name = 'lima'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    for who in [
        "plane-a",
        "plane-b",
        wrapt_threads::runner::lima::ACCOUNT_NAME,
    ] {
        assert_eq!(
            call(&fx, who, "GET", &format!("/sandbox/{sb}"), None).await,
            403,
            "{who} on a retired runner's sandbox"
        );
    }
}
