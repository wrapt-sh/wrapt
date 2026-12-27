//! The provider test at the new address (plan D7): the source starts an authorization
//! whose redirect is the provider's callback at the target origin; for a database provider the
//! source's callback validates the state, exchanges the code and records the result; for a
//! provider the target configures in its file, the target's own credentials do the exchange and
//! the source records what it reports. Against a local identity provider that accepts only the
//! address, the client and the secret it expects.

use axum::http::StatusCode;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_config::Secret;
use wrapt_core::principal::Role;
use wrapt_identity::NewAuthProvider;
use wrapt_relocation::crypto::Key32;

use crate::checks::{call, facts, get, post};
use crate::fx::World;
use crate::idp::{CLIENT_ID, CLIENT_SECRET, Idp};
use crate::support::{MAYA, body_text, send, session_cx};

const NEW: &str = "https://new.wrapt.example";
const CHECKS: &str = "/api/v1/admin/move/checks";

fn key() -> String {
    STANDARD.encode([7_u8; 32])
}

async fn world() -> World {
    World::with(&[("WRAPT__IDENTITY__PROVIDER_SECRET_KEY", &key())]).await
}

/// An enabled OIDC provider of the registry on `idp`, with its client secret sealed.
async fn provider(w: &World, slug: &str, idp: &Idp) -> Uuid {
    let identity = &w.t.app.platform.identity;
    let cx = session_cx(&w.t, MAYA, Role::Admin, 60);
    let created = identity
        .create_auth_provider(
            &cx,
            NewAuthProvider::oidc(slug, &format!("Acme {slug}"), &idp.issuer, CLIENT_ID),
        )
        .await
        .unwrap();
    let id = created.id.unwrap();
    identity
        .set_auth_provider_secret(&cx, id, Secret::new(CLIENT_SECRET), None)
        .await
        .unwrap();
    identity
        .set_auth_provider_enabled(&cx, id, true, None)
        .await
        .unwrap();
    id
}

fn provider_row(checks: &Value, id: Uuid) -> &Value {
    checks["sign_in"]["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id.to_string())
        .unwrap_or_else(|| panic!("{id} is not in {checks}"))
}

fn query_of(url: &str, name: &str) -> String {
    url::Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
        .unwrap()
}

async fn callback(w: &World, query: &str) -> (StatusCode, String) {
    let request = axum::http::Request::builder()
        .method("GET")
        .uri(format!("/auth/move/provider-test/callback?{query}"))
        .body(axum::body::Body::empty())
        .unwrap();
    let response = send(&w.http, request, None).await;
    let status = response.status();
    (status, body_text(response).await)
}

async fn test_row(w: &World, id: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, detail FROM relocation.provider_test WHERE provider_id = $1")
        .bind(id)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_database_provider_passes_through_the_source_callback_with_the_redirect_at_the_new_address()
 {
    let idp = Idp::start().await;
    let w = world().await;
    let acme = provider(&w, "acme", &idp).await;
    let redirect = format!("{NEW}/auth/oidc/acme/callback");
    idp.register(&redirect);
    w.draft_with_target(NEW, facts(false)).await;

    let (_, checks) = get(&w, CHECKS).await;
    let row = provider_row(&checks, acme);
    assert_eq!(
        (row["testable"].as_bool(), row["tested"].as_bool()),
        (Some(true), Some(false))
    );
    assert_eq!(row["name"], "Acme acme");

    let (status, start) = post(
        &w,
        &format!("/api/v1/admin/move/providers/{acme}:test"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{start}");
    assert_eq!(start["finishes_on"], "source");
    assert_eq!(start["redirect_uri"], redirect);
    let url = start["authorize_url"].as_str().unwrap();
    assert!(
        url.starts_with(&format!("{}/authorize", idp.issuer)),
        "{url}"
    );
    assert_eq!(
        query_of(url, "redirect_uri"),
        redirect,
        "the authorization carries the new address"
    );

    // A wrong state is refused: nothing is recorded and the provider is not asked.
    let code = idp.approve(url).unwrap();
    let (status, page) = callback(&w, &format!("code={code}&state=not-the-state")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{page}");
    assert_eq!(idp.token_calls(), 0);
    assert_eq!(test_row(&w, acme).await.0, "pending");

    // The right state with the code passes, and the token endpoint saw the new address.
    let state = query_of(url, "state");
    let (status, page) = callback(&w, &format!("code={code}&state={state}")).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert!(page.contains("tested"), "{page}");
    assert_eq!(idp.token_redirects(), [redirect]);
    assert_eq!(test_row(&w, acme).await.0, "passed");
    let (_, checks) = get(&w, CHECKS).await;
    assert_eq!(provider_row(&checks, acme)["tested"], true);

    // The state is single use.
    let (status, _) = callback(&w, &format!("code={code}&state={state}")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(idp.token_calls(), 1);
}

#[tokio::test]
async fn a_provider_that_refuses_the_new_address_records_failed_with_the_reason() {
    let idp = Idp::start().await;
    let w = world().await;
    let beta = provider(&w, "beta", &idp).await;
    // The new address is not registered at the provider: its token endpoint refuses it.
    w.draft_with_target(NEW, facts(false)).await;
    let (_, start) = post(
        &w,
        &format!("/api/v1/admin/move/providers/{beta}:test"),
        None,
    )
    .await;
    let url = start["authorize_url"].as_str().unwrap();
    let code = idp.approve(url).unwrap();
    let state = query_of(url, "state");
    let (status, page) = callback(&w, &format!("code={code}&state={state}")).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert!(page.contains("failed"), "{page}");
    let (status_text, detail) = test_row(&w, beta).await;
    assert_eq!(status_text, "failed");
    assert!(detail.unwrap().contains("refused the new address"));
    let (_, checks) = get(&w, CHECKS).await;
    assert_eq!(provider_row(&checks, beta)["tested"], false);
    // The sealed verifier is gone once the test settled.
    let sealed: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT verifier_sealed FROM relocation.provider_test")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert!(sealed.is_none());

    // The provider answering with an error (the person said no) is a failed test too.
    let (_, start) = post(
        &w,
        &format!("/api/v1/admin/move/providers/{beta}:test"),
        None,
    )
    .await;
    let state = query_of(start["authorize_url"].as_str().unwrap(), "state");
    let (status, _) = callback(&w, &format!("error=access_denied&state={state}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(test_row(&w, beta).await.0, "failed");
}

#[tokio::test]
async fn only_a_provider_that_exists_at_the_new_address_can_be_tested() {
    let idp = Idp::start().await;
    let w = world().await;
    let acme = provider(&w, "acme", &idp).await;
    w.draft_with_target(NEW, facts(false)).await;
    // An unknown provider and the password row are not testable.
    let (status, body) = post(
        &w,
        &format!("/api/v1/admin/move/providers/{}:test", Uuid::now_v7()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "provider_not_testable");
    // Switching the provider off (straight in the table: the service keeps the last way in) makes
    // it not exist there.
    sqlx::query("UPDATE identity.auth_provider SET enabled = false WHERE id = $1")
        .bind(acme)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let (status, body) = post(
        &w,
        &format!("/api/v1/admin/move/providers/{acme}:test"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, _) = call(&w, &w.maya, "GET", CHECKS, None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_provider_the_target_configures_in_its_file_is_finished_by_the_target_with_its_own_credentials()
 {
    let idp = Idp::start().await;
    let w = World::with(&[
        ("WRAPT__IDENTITY__GOOGLE__CLIENT_ID", CLIENT_ID),
        ("WRAPT__IDENTITY__GOOGLE__CLIENT_SECRET", CLIENT_SECRET),
        ("WRAPT__IDENTITY__GOOGLE__ISSUER_URL", &idp.issuer),
    ])
    .await;
    // The target reports the same issuer and client id in its file; the source's own file
    // configuration would not count if it did not.
    let reported = json!({"file_providers": [{"kind": "google", "slug": "google",
                                              "issuer": idp.issuer, "client_id": CLIENT_ID}],
                          "sign_in": {"password": false, "passkey": false, "magic_link": false}});
    w.draft_with_target(NEW, reported).await;
    let (_, checks) = get(&w, CHECKS).await;
    let google = checks["sign_in"]["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Google")
        .unwrap()
        .clone();
    assert_eq!(
        (
            google["file_configured"].as_bool(),
            google["testable"].as_bool()
        ),
        (Some(true), Some(true))
    );
    let id: Uuid = google["id"].as_str().unwrap().parse().unwrap();

    // Starting it hands the authorization to the browser; the source cannot exchange for a file
    // provider, so what it keeps is the state and the sealed verifier for the target.
    let cx = session_cx(&w.t, MAYA, Role::Admin, 60);
    let start =
        w.t.app
            .platform
            .start_move_provider_test(&cx, id)
            .await
            .unwrap();
    assert_eq!(start.finishes_on, "target");
    assert_eq!(start.redirect_uri, format!("{NEW}/auth/callback"));
    let secrets = start.target_request.clone().expect("what the target needs");
    let wrap = Key32::new([3; 32]);
    let request = secrets.request(&wrap).unwrap();
    assert_eq!(request.provider_slug, "google");
    assert_eq!(request.state, query_of(&start.authorize_url, "state"));
    assert!(!request.sealed_verifier.is_empty());
    let verifier = wrapt_relocation::checks::open_provider_test_verifier(&wrap, &request).unwrap();
    assert_eq!(verifier.len(), 43, "a PKCE verifier");

    // The source's own callback does not exchange for it ...
    let code = idp.approve(&start.authorize_url).unwrap();
    let (status, page) = callback(&w, &format!("code={code}&state={}", request.state)).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        idp.token_calls(),
        0,
        "the source never calls the token endpoint for a file provider"
    );
    assert_eq!(test_row(&w, id).await.0, "failed");

    // ... the target's report does: it records the result it read back.
    let start =
        w.t.app
            .platform
            .start_move_provider_test(&cx, id)
            .await
            .unwrap();
    let request = start.target_request.unwrap().request(&wrap).unwrap();
    assert!(
        w.t.app
            .platform
            .record_target_provider_result(&request.state, true, None)
            .await
            .unwrap()
    );
    assert_eq!(test_row(&w, id).await.0, "passed");
    let (_, checks) = get(&w, CHECKS).await;
    assert_eq!(provider_row(&checks, id)["tested"], true);
    // A report for a state that is not pending changes nothing.
    assert!(
        !w.t.app
            .platform
            .record_target_provider_result(&request.state, false, Some("late"))
            .await
            .unwrap()
    );
    assert_eq!(test_row(&w, id).await.0, "passed");
}

#[tokio::test]
async fn the_source_callback_passes_the_move_gate_while_moving() {
    let w = world().await;
    let attempt = w.draft_with_target(NEW, facts(false)).await;
    w.freeze(attempt).await;
    assert_eq!(w.mode().await, "moving");
    // The page answers for the state it is given (an unknown one is refused with its own page),
    // not with the freeze's 503: the identity provider's redirect must reach it.
    let (status, page) = callback(&w, "code=c&state=unknown").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{page}");
    assert!(page.contains("Test not accepted"), "{page}");
}
