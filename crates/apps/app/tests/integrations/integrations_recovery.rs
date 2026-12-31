//! How the integrations service recovers or gives up when a provider refuses its credentials,
//! through the composed app and mock providers: a paused GitHub installation
//! renews its token once the provider confirms it is unsuspended, a rejected Granola key needs
//! re-authentication, and a rejected GitHub App key moves the connection to `error`.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::TestApp;
use support::integrations::{Api, Github, INSTALLATION, borrowed, master_key};
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};
use wrapt_core::Ctx;
use wrapt_integrations_api::dto::{ConnectionId, Status};
use wrapt_integrations_api::sdk::{ConnectorError, CredentialKind};
use wrapt_integrations_granola::fake::{FakeGranola, Fixtures, ids};

const REAUTH: &str = "integrations.connection.reauth_required";

/// The app with the configured GitHub connection ensured; its id.
async fn github_ready() -> (Api, Github, ConnectionId, Ctx) {
    let github = Github::start().await;
    let settings = github.settings(&master_key());
    let api = Api::new(&borrowed(&settings)).await;
    let cx = Ctx::system("test", api.t.clock.clone());
    api.t
        .app
        .platform
        .integrations
        .ensure_configured(&cx)
        .await
        .unwrap();
    // The backfill that connecting enqueues creates the sync cursors.
    wrapt_testkit::jobs::drain_until_idle(
        &api.t.app.jobs,
        api.t.test.db(),
        wrapt_testkit::jobs::DrainOptions::new().with_clock(api.t.clock.clone()),
    )
    .await
    .unwrap();
    let id: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM integrations.connection WHERE provider = 'github'")
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
    (api, github, ConnectionId::from_uuid(id), cx)
}

async fn status_of(t: &TestApp, id: ConnectionId) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, status_detail FROM integrations.connection WHERE id = $1")
        .bind(id.as_uuid())
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

async fn emitted(t: &TestApp, event_type: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM events.outbox WHERE type = $1")
        .bind(event_type)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

async fn unpaused_cursors(t: &TestApp, id: ConnectionId) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM integrations.sync_cursor WHERE connection_id = $1 AND status <> 'paused'",
    )
    .bind(id.as_uuid())
    .fetch_one(t.test.admin())
    .await
    .unwrap()
}

fn jump_past_the_token_expiry(t: &TestApp) {
    // The mock installation token expires at 14:00; the app clock starts at 13:06.
    t.clock.advance(jiff::SignedDuration::from_secs(3 * 3600));
}

#[tokio::test]
async fn a_paused_installation_recovers_when_the_provider_confirms_it_is_unsuspended() {
    let (api, _github, id, cx) = github_ready().await;
    let t = &api.t;
    let svc = &t.app.platform.integrations;
    svc.set_status(&cx, id, Status::Paused, Some("suspended"))
        .await
        .unwrap();
    // The unsuspend webhook was missed, and the stored token has expired meanwhile.
    jump_past_the_token_expiry(t);
    svc.run_reconcile().await.unwrap();
    let (status, detail) = status_of(t, id).await;
    assert_eq!((status.as_str(), detail), ("active", None));
    // The renewed token is stored.
    let versions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM integrations.credential WHERE connection_id = $1 AND kind = 'app_installation'",
    )
    .bind(id.as_uuid())
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(versions, 2);
}

/// Connects Granola against a fake that accepts the key, then makes the fake refuse it.
async fn granola_whose_key_is_then_rejected() -> (Api, ConnectionId, FakeGranola) {
    let granola = FakeGranola::start(Fixtures::load_default()).await;
    let settings = [
        (
            "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY".to_owned(),
            master_key(),
        ),
        (
            "WRAPT__INTEGRATIONS__GRANOLA__BASE_URL".to_owned(),
            granola.base_url().to_string(),
        ),
    ];
    let api = Api::new(&borrowed(&settings)).await;
    let body = json!({
        "provider": "granola",
        "scope_kind": "org",
        "config": {"folder_id": ids::WRAPT_FOLDER},
        "secrets": {"api_key": granola.api_key()},
    });
    let (status, _, connected) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/integrations/connections:connect",
            Some(&body),
        )
        .await;
    assert_eq!(status, 200, "{connected}");
    let id = ConnectionId::from_uuid(connected["id"].as_str().unwrap().parse().unwrap());
    granola.revoke_key();
    (api, id, granola)
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn rediscovery_of_a_rejected_key_needs_reauthentication() {
    let (api, id, _granola) = Box::pin(granola_whose_key_is_then_rejected()).await;
    let t = &api.t;
    t.app.platform.integrations.run_reconcile().await.unwrap();
    let (status, _) = status_of(t, id).await;
    assert_eq!(status, "needs_reauth");
    assert_eq!(unpaused_cursors(t, id).await, 0);
    let _ = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db()).await;
    assert_eq!(emitted(t, REAUTH).await, 1);
}

async fn reject_the_app_jwt(github: &Github, on: &str, verb: &str) {
    github.server.reset().await;
    Mock::given(method(verb))
        .and(path(on.to_owned()))
        .respond_with(
            ResponseTemplate::new(401).set_body_json(json!({"message": "Bad credentials"})),
        )
        .mount(&github.server)
        .await;
}

#[tokio::test]
async fn a_rejected_app_key_moves_the_connection_to_error_on_refresh() {
    let (api, github, id, _cx) = github_ready().await;
    let t = &api.t;
    jump_past_the_token_expiry(t);
    reject_the_app_jwt(
        &github,
        &format!("/app/installations/{INSTALLATION}/access_tokens"),
        "POST",
    )
    .await;
    let err = t
        .app
        .platform
        .integrations
        .refresh_locked(id, CredentialKind::AppInstallation, None)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ConnectorError::Permanent { code, .. } if code == "app_key_rejected"),
        "{err:?}"
    );
    let (status, detail) = status_of(t, id).await;
    assert_eq!(
        (status.as_str(), detail.as_deref()),
        ("error", Some("app_key_rejected"))
    );
    assert_eq!(unpaused_cursors(t, id).await, 0);
}

#[tokio::test]
async fn a_rejected_app_key_moves_the_connection_to_error_on_rediscovery() {
    let (api, github, id, _cx) = github_ready().await;
    let t = &api.t;
    reject_the_app_jwt(
        &github,
        &format!("/app/installations/{INSTALLATION}"),
        "GET",
    )
    .await;
    t.app.platform.integrations.run_reconcile().await.unwrap();
    let (status, detail) = status_of(t, id).await;
    assert_eq!(
        (status.as_str(), detail.as_deref()),
        ("error", Some("app_key_rejected"))
    );
    assert_eq!(unpaused_cursors(t, id).await, 0);
}
