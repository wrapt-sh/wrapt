//! Pairing (OV4b) meets unpair (OV4e): an unpaired runner ends its pairings in the same
//! transaction, so a pending one can no longer be confirmed and a confirmed machine never gets a
//! new token; an unpaired runner cannot be adopted.

use serde_json::json;

use super::runner_pairing::{TOKENS, home_profile, machine, meta, pair, post_status};
use super::runner_pairing_guard::{
    account_revoked, confirm, confirmed, paired, paired_with, pairing_state,
};
use super::support::http::{Api, Reply};

async fn unpair(api: &Api, name: &str) -> Reply {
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

#[tokio::test]
async fn unpairing_a_paired_runner_replaces_its_pairing_and_its_machine_gets_no_token() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;

    let r = unpair(&api, &p.profile).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "retired", "{}", r.body);
    assert!(
        r.body.get("pairing").is_none_or(serde_json::Value::is_null),
        "{}",
        r.body
    );
    assert_eq!(pairing_state(fx, p.id).await, "replaced");
    assert!(account_revoked(fx, p.account_id).await);
    let ended: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT details->'pairings_ended' FROM audit.entry
         WHERE action = 'threads.runner_unpaired' ORDER BY occurred_at",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(ended, [json!(1)]);

    // The machine asks for its token: none is issued for an unpaired runner.
    let s = post_status(fx, p.key(), &p.id.to_string(), "198.51.100.41").await;
    assert_eq!(s.status, 200, "{}", s.body);
    assert_eq!(s.body["state"], "replaced");
    assert!(
        s.body.get("token").is_none_or(serde_json::Value::is_null),
        "{}",
        s.body
    );
}

#[tokio::test]
async fn a_pending_pairing_of_an_unpaired_runner_is_cancelled_and_cannot_be_confirmed() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = paired(&api).await;

    let r = unpair(&api, &p.profile).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(pairing_state(fx, p.id).await, "cancelled");

    let c = confirm(&api, "sess-admin", p.id, &p.fingerprint()).await;
    assert_eq!(c.status, 409, "{}", c.body);
    assert_eq!(c.reason(), "pairing_not_pending");
    let s = post_status(fx, p.key(), &p.id.to_string(), "198.51.100.42").await;
    assert_eq!(s.body["state"], "cancelled", "{}", s.body);
}

#[tokio::test]
async fn a_pending_adoption_of_a_runner_that_is_unpaired_is_cancelled() {
    let api = Api::new().await;
    let fx = &api.fx;
    home_profile(fx).await;
    let p = paired_with(&api, meta(), json!({"adopt": "home"})).await;
    assert_eq!(pairing_state(fx, p.id).await, "pending");

    let r = unpair(&api, "home").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(pairing_state(fx, p.id).await, "cancelled");
    assert!(account_revoked(fx, p.account_id).await);
    let c = confirm(&api, "sess-admin", p.id, &p.fingerprint()).await;
    assert_eq!(c.reason(), "pairing_not_pending", "{}", c.body);
}

#[tokio::test]
async fn an_unpaired_runner_cannot_be_adopted_by_code_or_by_token() {
    let api = Api::new().await;
    let fx = &api.fx;
    home_profile(fx).await;
    let r = unpair(&api, "home").await;
    assert_eq!(r.status, 200, "{}", r.body);

    let m = machine(fx, meta()).await;
    let r = pair(
        &api,
        "sess-admin",
        &m.address(),
        &m.code(),
        json!({"adopt": "home"}),
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "runner_retired");
    assert!(m.joined.lock().unwrap().is_empty(), "nothing was dialed");

    let t = api
        .call_as_session(
            "sess-admin",
            "POST",
            TOKENS,
            TOKENS,
            &[],
            Some(json!({"adopt": "home"})),
        )
        .await;
    assert_eq!(t.status, 409, "{}", t.body);
    assert_eq!(t.reason(), "runner_retired");
}
