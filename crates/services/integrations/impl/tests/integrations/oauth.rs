//! SV3b D2 to D4: the generic OAuth engine (start, callback, connect from tokens, disconnect
//! and purge interplay) against the scripted `OauthStub`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeMap;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use secrecy::ExposeSecret as _;
use sha2::{Digest, Sha256};
use support::{REDIRECT, TOM, World, ZOE};
use url::Url;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_integrations::testing::{STUB_REQUIRED_SCOPE, stub_tokens};
use wrapt_integrations::{CallbackParams, IntegrationsConfig, IntegrationsPrivacy, OAuthFailure};
use wrapt_integrations_api::dto::{ConnectRequest, Connection, ConnectionId, ScopeKind};
use wrapt_integrations_api::sdk::{ConnectorError, CredentialKind};
use wrapt_integrations_api::{IntegrationsError, IntegrationsService as _, OAuthStart};
use wrapt_privacy_api::{
    Cutoffs, EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler as _, SubjectIdentifiers,
    SubjectKind,
};

fn param(start: &OAuthStart, name: &str) -> String {
    Url::parse(&start.authorize_url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

fn cb(state: &str) -> CallbackParams {
    CallbackParams {
        state: Some(state.to_owned()),
        code: Some("code-1".to_owned()),
        error: None,
    }
}

fn reason(r: Result<Connection, OAuthFailure>) -> OAuthFailure {
    r.expect_err("the callback should fail")
}

async fn start(w: &World, cx: &Ctx, provider: &str, target: Option<ConnectionId>) -> String {
    let scope =
        if provider == "oauthorg" && cx.principal().role == wrapt_core::principal::Role::Admin {
            ScopeKind::Org
        } else {
            ScopeKind::User
        };
    let s = w
        .svc
        .oauth_start(cx, provider, scope, target)
        .await
        .unwrap();
    param(&s, "state")
}

/// A full flow for a user connection of `oauthy` with the default tokens.
async fn connect_user(w: &World, cx: &Ctx) -> Connection {
    let state = start(w, cx, "oauthy", None).await;
    w.svc.oauth_complete(cx, cb(&state)).await.unwrap()
}

async fn states(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM integrations.oauth_state")
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

async fn secret(w: &World, id: ConnectionId, kind: CredentialKind) -> Option<String> {
    w.svc
        .active_secrets(id, kind, "test")
        .await
        .unwrap()
        .first()
        .map(|s| s.expose_secret().to_owned())
}

// ---- start -------------------------------------------------------------------------------

#[tokio::test]
async fn start_creates_single_use_state_with_s256_challenge() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let s = w
        .svc
        .oauth_start(&tom, "oauthy", ScopeKind::User, None)
        .await
        .unwrap();
    let url = Url::parse(&s.authorize_url).unwrap();
    assert_eq!(url.host_str(), Some("oauth.example"));
    let state = param(&s, "state");
    let challenge = param(&s, "code_challenge");
    assert_eq!(
        state.len(),
        43,
        "32 random bytes, base64url without padding"
    );
    assert_eq!(challenge.len(), 43);
    assert_eq!(param(&s, "code_challenge_method"), "S256");
    assert_eq!(param(&s, "redirect_uri"), REDIRECT);
    assert_eq!(
        s.expires_at.as_jiff(),
        w.now().as_jiff() + jiff::SignedDuration::from_mins(10)
    );

    // Only the hash of the state is stored, and the verifier is sealed.
    let (hash, user, verifier_ct): (Vec<u8>, uuid::Uuid, Vec<u8>) = sqlx::query_as(
        "SELECT state_hash, user_id, verifier_ciphertext FROM integrations.oauth_state",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(hash, Sha256::digest(state.as_bytes()).to_vec());
    assert_eq!(user, TOM.as_uuid());
    assert!(!verifier_ct.is_empty());

    // The exchange gets the verifier behind the challenge, once.
    let c = w.svc.oauth_complete(&tom, cb(&state)).await.unwrap();
    assert_eq!(c.provider, "oauthy");
    let calls = w.connectors.oauth.state().exchanges();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].code, "code-1");
    assert_eq!(calls[0].redirect_uri, REDIRECT);
    let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(calls[0].verifier.as_bytes()));
    assert_eq!(expected, challenge);
    assert_eq!(calls[0].verifier.len(), 43);
    assert_eq!(states(&w).await, 0, "the state is consumed");
}

#[tokio::test]
async fn start_refuses_unknown_provider_unsupported_scope_unconfigured_and_missing_key() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let err = |r: Result<OAuthStart, IntegrationsError>| r.unwrap_err();
    assert_eq!(
        err(w.svc.oauth_start(&tom, "nope", ScopeKind::User, None).await),
        IntegrationsError::UnknownProvider
    );
    assert_eq!(
        err(w
            .svc
            .oauth_start(&w.admin(), "oauthy", ScopeKind::Org, None)
            .await),
        IntegrationsError::UnsupportedScope
    );
    // A member cannot start an organization connection.
    assert_eq!(
        err(w
            .svc
            .oauth_start(&tom, "oauthorg", ScopeKind::Org, None)
            .await),
        IntegrationsError::Forbidden
    );
    assert_eq!(
        err(w
            .svc
            .oauth_start(&w.guest(), "oauthy", ScopeKind::User, None)
            .await),
        IntegrationsError::Forbidden
    );
    // A provider without OAuth endpoints is not configured.
    assert_eq!(
        err(w
            .svc
            .oauth_start(&w.admin(), "fake", ScopeKind::Org, None)
            .await),
        IntegrationsError::ProviderNotConfigured
    );
    // No redirect URL bound.
    let unbound = w.restart_unbound(support::config_with_key());
    assert_eq!(
        err(unbound
            .oauth_start(&tom, "oauthy", ScopeKind::User, None)
            .await),
        IntegrationsError::ProviderNotConfigured
    );
    // No encryption key.
    let keyless = w.restart(IntegrationsConfig::default());
    assert_eq!(
        err(keyless
            .oauth_start(&tom, "oauthy", ScopeKind::User, None)
            .await),
        IntegrationsError::KeyMissing
    );
    assert_eq!(states(&w).await, 0);
}

#[tokio::test]
async fn start_for_reconnect_requires_own_connection() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let mine = connect_user(&w, &tom).await;
    let zoe = w.cx(ZOE, wrapt_core::principal::Role::Admin);

    // Another person's user connection is not found, even for an admin.
    for cx in [&zoe, &w.admin()] {
        let e = w
            .svc
            .oauth_start(cx, "oauthy", ScopeKind::User, Some(mine.id))
            .await
            .unwrap_err();
        assert_eq!(e, IntegrationsError::NotFound);
    }
    // A missing connection, or one of another provider.
    let e = w
        .svc
        .oauth_start(
            &tom,
            "oauthy",
            ScopeKind::User,
            Some(ConnectionId::from_uuid(uuid::Uuid::now_v7())),
        )
        .await
        .unwrap_err();
    assert_eq!(e, IntegrationsError::NotFound);
    let other = w.connect_fake("a1").await;
    let e = w
        .svc
        .oauth_start(&w.admin(), "oauthorg", ScopeKind::Org, Some(other))
        .await
        .unwrap_err();
    assert_eq!(e, IntegrationsError::NotFound);

    w.svc
        .oauth_start(&tom, "oauthy", ScopeKind::User, Some(mine.id))
        .await
        .unwrap();
    let target: Option<uuid::Uuid> =
        sqlx::query_scalar("SELECT connection_id FROM integrations.oauth_state")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(target, Some(mine.id.as_uuid()));
}

// ---- callback ----------------------------------------------------------------------------

#[tokio::test]
async fn callback_connects_and_stores_access_and_refresh_credentials() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let mut tokens = stub_tokens("acc-1", Some("ref-1"), &["openid", STUB_REQUIRED_SCOPE]);
    tokens.expires_at = Some(wrapt_integrations::testing::in_secs(w.now(), 3600));
    w.connectors.oauth.state().script(Ok(tokens.clone()));
    let state = start(&w, &tom, "oauthy", None).await;
    let c = w.svc.oauth_complete(&tom, cb(&state)).await.unwrap();

    assert_eq!(c.provider, "oauthy");
    assert_eq!(c.scope_kind, ScopeKind::User);
    assert_eq!(c.owner.as_ref().unwrap().id, TOM);
    assert_eq!(c.status, wrapt_integrations_api::dto::Status::Active);
    assert_eq!(c.granted_scopes, tokens.scopes);
    assert_eq!(
        *w.connectors
            .oauth
            .state()
            .last_connect_secrets
            .lock()
            .unwrap(),
        ["access_token"]
    );
    assert_eq!(
        w.credentials(c.id).await,
        [
            ("oauth".to_owned(), 1, true),
            ("oauth_refresh".to_owned(), 1, true),
            ("webhook_secret".to_owned(), 1, true),
        ]
    );
    assert_eq!(
        secret(&w, c.id, CredentialKind::Oauth).await.as_deref(),
        Some("acc-1")
    );
    assert_eq!(
        secret(&w, c.id, CredentialKind::OauthRefresh)
            .await
            .as_deref(),
        Some("ref-1")
    );
    let expires: Option<wrapt_core::time::Timestamp> = sqlx::query_scalar(
        "SELECT access_expires_at FROM integrations.credential WHERE connection_id = $1 AND kind = 'oauth'",
    )
    .bind(c.id.as_uuid())
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(expires, tokens.expires_at);
    assert_eq!(
        w.emitted("integrations.connection.connected").await.len(),
        1
    );
    let jobs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM jobs.job WHERE kind = 'integrations.sync'")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(jobs, 1, "a backfill is queued");
}

#[tokio::test]
async fn callback_consumes_state_once() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let state = start(&w, &tom, "oauthy", None).await;
    w.svc.oauth_complete(&tom, cb(&state)).await.unwrap();
    let f = reason(w.svc.oauth_complete(&tom, cb(&state)).await);
    assert_eq!(f.reason, "state_invalid");
    assert_eq!(f.provider, None);
    let f = reason(w.svc.oauth_complete(&tom, cb("never-issued")).await);
    assert_eq!(f.reason, "state_invalid");
    let f = reason(w.svc.oauth_complete(&tom, CallbackParams::default()).await);
    assert_eq!(f.reason, "state_invalid");
    assert_eq!(w.connectors.oauth.state().exchanges().len(), 1);
}

#[tokio::test]
async fn callback_expired_state() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let state = start(&w, &tom, "oauthy", None).await;
    w.advance(601);
    let f = reason(w.svc.oauth_complete(&tom, cb(&state)).await);
    assert_eq!(f.reason, "state_expired");
    assert_eq!(f.provider.as_deref(), Some("oauthy"));
    assert_eq!(f.scope, Some(ScopeKind::User));
    assert_eq!(states(&w).await, 0, "an expired state is consumed too");
    assert!(w.connectors.oauth.state().exchanges().is_empty());
}

#[tokio::test]
async fn callback_wrong_user() {
    let w = World::with_oauth().await;
    let state = start(&w, &w.member(), "oauthy", None).await;
    let f = reason(w.svc.oauth_complete(&w.admin(), cb(&state)).await);
    assert_eq!(f.reason, "wrong_user");
    assert_eq!(f.provider.as_deref(), Some("oauthy"));
    // The state is spent: the rightful user cannot use it either.
    let f = reason(w.svc.oauth_complete(&w.member(), cb(&state)).await);
    assert_eq!(f.reason, "state_invalid");
    assert!(w.connectors.oauth.state().exchanges().is_empty());
    assert!(w.svc.list_for(&w.admin()).await.unwrap().is_empty());
}

#[tokio::test]
async fn callback_access_denied() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let state = start(&w, &tom, "oauthy", None).await;
    let f = reason(
        w.svc
            .oauth_complete(
                &tom,
                CallbackParams {
                    state: Some(state),
                    code: None,
                    error: Some("access_denied".to_owned()),
                },
            )
            .await,
    );
    assert_eq!(f.reason, "access_denied");
    assert_eq!(f.provider.as_deref(), Some("oauthy"));
    assert!(w.connectors.oauth.state().exchanges().is_empty());
}

#[tokio::test]
async fn callback_provider_error_is_oauth_failed_without_echo() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let state = start(&w, &tom, "oauthy", None).await;
    let f = reason(
        w.svc
            .oauth_complete(
                &tom,
                CallbackParams {
                    state: Some(state),
                    code: None,
                    error: Some("server_error leaked-detail-1".to_owned()),
                },
            )
            .await,
    );
    assert_eq!(f.reason, "oauth_failed");
    assert!(!format!("{f:?}").contains("leaked-detail-1"));
    // No code and no error is the same.
    let state = start(&w, &tom, "oauthy", None).await;
    let f = reason(
        w.svc
            .oauth_complete(
                &tom,
                CallbackParams {
                    state: Some(state),
                    code: None,
                    error: None,
                },
            )
            .await,
    );
    assert_eq!(f.reason, "oauth_failed");
    assert!(w.connectors.oauth.state().exchanges().is_empty());
}

#[tokio::test]
async fn callback_scope_missing_revokes_token() {
    let w = World::with_oauth().await;
    let tom = w.member();
    w.connectors
        .oauth
        .state()
        .script(Ok(stub_tokens("acc-x", Some("ref-x"), &["openid"])));
    let state = start(&w, &tom, "oauthy", None).await;
    let f = reason(w.svc.oauth_complete(&tom, cb(&state)).await);
    assert_eq!(f.reason, "scope_missing");
    assert_eq!(w.connectors.oauth.state().revoked(), ["ref-x"]);
    assert!(w.svc.list_for(&tom).await.unwrap().is_empty());
}

#[tokio::test]
async fn callback_exchange_rejected_and_unavailable() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let oauth = w.connectors.oauth.state();
    oauth.script(Err(ConnectorError::InvalidGrant("bad code".to_owned())));
    let state = start(&w, &tom, "oauthy", None).await;
    assert_eq!(
        reason(w.svc.oauth_complete(&tom, cb(&state)).await).reason,
        "provider_rejected"
    );
    oauth.script(Err(ConnectorError::Transient("503".to_owned())));
    let state = start(&w, &tom, "oauthy", None).await;
    let f = reason(w.svc.oauth_complete(&tom, cb(&state)).await);
    assert_eq!(f.reason, "provider_unavailable");
    assert_eq!(f.provider.as_deref(), Some("oauthy"));
}

#[tokio::test]
async fn callback_new_connection_without_refresh_token_rejected() {
    let w = World::with_oauth().await;
    let tom = w.member();
    w.connectors.oauth.state().script(Ok(stub_tokens(
        "acc-n",
        None,
        &["openid", STUB_REQUIRED_SCOPE],
    )));
    let state = start(&w, &tom, "oauthy", None).await;
    let f = reason(w.svc.oauth_complete(&tom, cb(&state)).await);
    assert_eq!(f.reason, "provider_rejected");
    assert!(w.svc.list_for(&tom).await.unwrap().is_empty());
    assert_eq!(w.connectors.oauth.state().revoked(), ["acc-n"]);
}

// ---- reconnect ---------------------------------------------------------------------------

#[tokio::test]
async fn reconnect_via_oauth_reactivates_and_resolves() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let c = connect_user(&w, &tom).await;
    sqlx::query("UPDATE integrations.connection SET status = 'needs_reauth' WHERE id = $1")
        .bind(c.id.as_uuid())
        .execute(w.test.admin())
        .await
        .unwrap();
    w.advance(30);
    w.connectors.oauth.state().script(Ok(stub_tokens(
        "acc-2",
        Some("ref-2"),
        &["openid", STUB_REQUIRED_SCOPE],
    )));
    let state = start(&w, &tom, "oauthy", Some(c.id)).await;
    let again = w.svc.oauth_complete(&tom, cb(&state)).await.unwrap();
    assert_eq!(again.id, c.id);
    assert_eq!(w.status_of(c.id).await, "active");
    assert_eq!(
        secret(&w, c.id, CredentialKind::Oauth).await.as_deref(),
        Some("acc-2")
    );
    assert_eq!(
        secret(&w, c.id, CredentialKind::OauthRefresh)
            .await
            .as_deref(),
        Some("ref-2")
    );
    let changes = w.emitted("integrations.connection.status_changed").await;
    let last = &changes.last().unwrap().1;
    assert_eq!(last["from"], "needs_reauth");
    assert_eq!(last["to"], "active");
    assert_eq!(
        w.emitted("integrations.connection.connected").await.len(),
        2
    );
}

#[tokio::test]
async fn reconnect_with_other_account_is_account_mismatch() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let c = connect_user(&w, &tom).await;
    let oauth = w.connectors.oauth.state();
    oauth.set_account("acc-other", "acct-2");
    oauth.script(Ok(stub_tokens(
        "acc-other",
        Some("ref-other"),
        &["openid", STUB_REQUIRED_SCOPE],
    )));
    let state = start(&w, &tom, "oauthy", Some(c.id)).await;
    let f = reason(w.svc.oauth_complete(&tom, cb(&state)).await);
    assert_eq!(f.reason, "account_mismatch");
    assert_eq!(f.provider.as_deref(), Some("oauthy"));
    assert_eq!(
        w.credentials(c.id).await,
        [
            ("oauth".to_owned(), 1, true),
            ("oauth_refresh".to_owned(), 1, true),
            ("webhook_secret".to_owned(), 1, true),
        ]
    );
    assert_eq!(oauth.revoked(), ["ref-other"]);
}

#[tokio::test]
async fn reconnect_without_refresh_token_keeps_stored_one() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let c = connect_user(&w, &tom).await;
    w.connectors.oauth.state().script(Ok(stub_tokens(
        "acc-2",
        None,
        &["openid", STUB_REQUIRED_SCOPE],
    )));
    let state = start(&w, &tom, "oauthy", Some(c.id)).await;
    w.svc.oauth_complete(&tom, cb(&state)).await.unwrap();
    assert_eq!(
        secret(&w, c.id, CredentialKind::Oauth).await.as_deref(),
        Some("acc-2")
    );
    assert_eq!(
        secret(&w, c.id, CredentialKind::OauthRefresh)
            .await
            .as_deref(),
        Some("stub-refresh")
    );
    let refresh: Vec<_> = w
        .credentials(c.id)
        .await
        .into_iter()
        .filter(|(k, ..)| k == "oauth_refresh")
        .collect();
    assert_eq!(refresh, [("oauth_refresh".to_owned(), 1, true)]);
}

#[tokio::test]
async fn service_connect_on_oauth_provider_is_oauth_required() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let req = ConnectRequest {
        provider: "oauthy".to_owned(),
        scope_kind: ScopeKind::User,
        config: serde_json::Map::new(),
        secrets: std::collections::BTreeMap::new(),
    };
    assert_eq!(
        w.svc.connect(&tom, req).await.unwrap_err(),
        IntegrationsError::OauthRequired
    );
    let c = connect_user(&w, &tom).await;
    let e = w
        .svc
        .reconnect(
            &tom,
            c.id,
            wrapt_integrations_api::dto::ReconnectRequest::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(e, IntegrationsError::OauthRequired);
}

// ---- disconnect --------------------------------------------------------------------------

#[tokio::test]
async fn disconnect_revokes_at_provider_best_effort() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let c = connect_user(&w, &tom).await;
    w.svc.disconnect(&tom, c.id).await.unwrap();
    assert_eq!(w.status_of(c.id).await, "revoked");
    assert_eq!(w.connectors.oauth.state().revoked(), ["stub-refresh"]);
    assert!(w.credentials(c.id).await.iter().all(|(.., active)| !active));

    // A provider that fails to revoke does not fail the disconnect.
    let oauth = w.connectors.oauth.state();
    oauth.set_account("acc-b", "acct-b");
    oauth.script(Ok(stub_tokens(
        "acc-b",
        Some("ref-b"),
        &["openid", STUB_REQUIRED_SCOPE],
    )));
    let state = start(&w, &tom, "oauthy", None).await;
    let b = w.svc.oauth_complete(&tom, cb(&state)).await.unwrap();
    oauth
        .revoke_fails
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let done = w.svc.disconnect(&tom, b.id).await.unwrap();
    assert_eq!(done.status, wrapt_integrations_api::dto::Status::Revoked);
    assert_eq!(oauth.revoked(), ["stub-refresh", "ref-b"]);
}

#[tokio::test]
async fn disconnect_deletes_pending_states() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let zoe = w.cx(ZOE, wrapt_core::principal::Role::Admin);
    let c = connect_user(&w, &tom).await;
    start(&w, &tom, "oauthy", Some(c.id)).await;
    start(&w, &tom, "oauthy", None).await;
    start(&w, &zoe, "oauthy", None).await;
    assert_eq!(states(&w).await, 3);
    w.svc.disconnect(&tom, c.id).await.unwrap();
    let left: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT user_id FROM integrations.oauth_state")
        .fetch_all(w.test.admin())
        .await
        .unwrap();
    assert_eq!(
        left,
        [ZOE.as_uuid()],
        "only another person's pending state remains"
    );
}

#[tokio::test]
async fn callback_in_flight_when_disconnect_commits_is_connection_revoked() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let c = connect_user(&w, &tom).await;
    let oauth = w.connectors.oauth.state();
    oauth.script(Ok(stub_tokens(
        "acc-new",
        Some("ref-new"),
        &["openid", STUB_REQUIRED_SCOPE],
    )));
    let state = start(&w, &tom, "oauthy", Some(c.id)).await;
    w.advance(5);
    // The person disconnects while the code exchange is in flight.
    let svc = w.svc.clone();
    let cx = tom.clone();
    let id = c.id;
    *oauth.on_exchange.lock().unwrap() = Some(Arc::new(move || {
        let svc = svc.clone();
        let cx = cx.clone();
        Box::pin(async move {
            svc.disconnect(&cx, id).await.unwrap();
        })
    }));
    let f = reason(w.svc.oauth_complete(&tom, cb(&state)).await);
    assert_eq!(f.reason, "connection_revoked");
    assert_eq!(w.status_of(c.id).await, "revoked");
    assert!(w.credentials(c.id).await.iter().all(|(.., active)| !active));
    // The old grant (by the disconnect) and the fresh one (by the guard) are both revoked.
    assert_eq!(oauth.revoked(), ["stub-refresh", "ref-new"]);
}

/// Callback A is in flight, the person disconnects, and a newer flow B reconnects before A
/// persists: A is still refused and B's credentials survive.
#[tokio::test]
async fn callback_in_flight_across_disconnect_and_newer_reconnect_is_refused() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let c = connect_user(&w, &tom).await;
    let oauth = w.connectors.oauth.state();
    // B's exchange runs inside A's hook, so B's tokens are scripted first.
    oauth.script(Ok(stub_tokens(
        "acc-b",
        Some("ref-b"),
        &["openid", STUB_REQUIRED_SCOPE],
    )));
    oauth.script(Ok(stub_tokens(
        "acc-a",
        Some("ref-a"),
        &["openid", STUB_REQUIRED_SCOPE],
    )));
    let state_a = start(&w, &tom, "oauthy", Some(c.id)).await;
    w.advance(5);
    let (svc, cx, clock, hook_oauth) = (w.svc.clone(), tom.clone(), w.clock.clone(), oauth.clone());
    let id = c.id;
    *oauth.on_exchange.lock().unwrap() = Some(Arc::new(move || {
        let (svc, cx, clock, oauth) = (svc.clone(), cx.clone(), clock.clone(), hook_oauth.clone());
        Box::pin(async move {
            // Once: B's own exchange must not run the hook again.
            *oauth.on_exchange.lock().unwrap() = None;
            svc.disconnect(&cx, id).await.unwrap();
            clock.advance(jiff::SignedDuration::from_secs(5));
            let s = svc
                .oauth_start(&cx, "oauthy", ScopeKind::User, Some(id))
                .await
                .unwrap();
            let state_b = param(&s, "state");
            svc.oauth_complete(&cx, cb(&state_b)).await.unwrap();
        })
    }));
    let f = reason(w.svc.oauth_complete(&tom, cb(&state_a)).await);
    assert_eq!(f.reason, "connection_revoked");
    assert_eq!(w.status_of(c.id).await, "active", "B's reconnect stands");
    assert_eq!(
        secret(&w, c.id, CredentialKind::OauthRefresh)
            .await
            .as_deref(),
        Some("ref-b"),
        "B's credentials survive"
    );
}

#[tokio::test]
async fn connect_started_after_disconnect_reconnects() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let c = connect_user(&w, &tom).await;
    w.svc.disconnect(&tom, c.id).await.unwrap();
    w.advance(5);
    let again = connect_user(&w, &tom).await;
    assert_eq!(again.id, c.id, "the revoked row is connected again");
    assert_eq!(w.status_of(c.id).await, "active");
    assert_eq!(
        secret(&w, c.id, CredentialKind::Oauth).await.as_deref(),
        Some("stub-access")
    );
    // And through an explicit target.
    w.svc.disconnect(&tom, c.id).await.unwrap();
    w.advance(5);
    let state = start(&w, &tom, "oauthy", Some(c.id)).await;
    w.svc.oauth_complete(&tom, cb(&state)).await.unwrap();
    assert_eq!(w.status_of(c.id).await, "active");
}

// ---- purge and erase ---------------------------------------------------------------------

#[tokio::test]
async fn purge_deletes_expired_states() {
    let w = World::with_oauth().await;
    let tom = w.member();
    start(&w, &tom, "oauthy", None).await;
    w.advance(601);
    let fresh = start(&w, &tom, "oauthy", None).await;
    assert_eq!(states(&w).await, 2);
    w.svc.run_purge().await.unwrap();
    assert_eq!(states(&w).await, 1);
    // The surviving one still works.
    w.svc.oauth_complete(&tom, cb(&fresh)).await.unwrap();
}

#[tokio::test]
async fn the_sweeper_rule_deletes_only_states_expired_before_its_cutoff() {
    let w = World::with_oauth().await;
    let tom = w.member();
    start(&w, &tom, "oauthy", None).await;
    w.advance(601 + 3600);
    start(&w, &tom, "oauthy", None).await;
    w.advance(601);
    let fresh = start(&w, &tom, "oauthy", None).await;
    assert_eq!(states(&w).await, 3);
    let privacy = IntegrationsPrivacy::new(w.svc.clone());
    let pcx = PrivacyCtx::system("integrations", w.clock.clone(), LegalHolds::empty(), None);
    // No cutoff for the rule: nothing is deleted.
    let none = privacy
        .expire(
            &pcx,
            &Cutoffs {
                now: w.now(),
                before: BTreeMap::new(),
                holds: LegalHolds::empty(),
            },
        )
        .await
        .unwrap();
    assert_eq!(none.total_deleted(), 0);
    // The rule's cutoff (one hour): only the state that expired more than an hour ago goes.
    let cutoff = Timestamp::from_jiff(
        w.now()
            .as_jiff()
            .checked_sub(jiff::SignedDuration::from_secs(3600))
            .unwrap(),
    );
    let report = privacy
        .expire(
            &pcx,
            &Cutoffs {
                now: w.now(),
                before: BTreeMap::from([("integrations.oauth_state".to_owned(), cutoff)]),
                holds: LegalHolds::empty(),
            },
        )
        .await
        .unwrap();
    assert_eq!(report.total_deleted(), 1);
    assert_eq!(states(&w).await, 2);
    w.svc.oauth_complete(&tom, cb(&fresh)).await.unwrap();
}

#[tokio::test]
async fn erase_deletes_subject_states() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let zoe = w.cx(ZOE, wrapt_core::principal::Role::Admin);
    let c = connect_user(&w, &tom).await;
    start(&w, &tom, "oauthy", None).await;
    start(&w, &zoe, "oauthy", None).await;
    let privacy = IntegrationsPrivacy::new(w.svc.clone());
    let mut subject = SubjectIdentifiers::new(SubjectKind::Staff);
    subject.user_ids = vec![TOM.as_uuid()];
    let pcx = PrivacyCtx::system("integrations", w.clock.clone(), LegalHolds::empty(), None);
    privacy
        .erase(&pcx, &subject, EraseMode::Delete)
        .await
        .unwrap();
    let left: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT user_id FROM integrations.oauth_state")
        .fetch_all(w.test.admin())
        .await
        .unwrap();
    assert_eq!(left, [ZOE.as_uuid()]);
    // The grant was revoked at the provider on the way out.
    assert_eq!(w.connectors.oauth.state().revoked(), ["stub-refresh"]);
    let _ = c;
}

// ---- providers that keep no token (OB3 T1) -------------------------------------------------

fn no_keep(w: &World) {
    w.connectors.oauth.state().set_keeps_tokens(false);
}

/// Tokens with a refresh token, as a provider with expiring tokens would answer.
fn tokens_with_refresh(access: &str, refresh: &str) -> wrapt_integrations_api::sdk::TokenSet {
    stub_tokens(access, Some(refresh), &["openid", STUB_REQUIRED_SCOPE])
}

#[tokio::test]
async fn keeps_tokens_false_connects_with_no_credentials_and_revokes_the_access_token_once() {
    let w = World::with_oauth().await;
    no_keep(&w);
    let tom = w.member();
    let oauth = w.connectors.oauth.state();
    oauth.script(Ok(tokens_with_refresh("acc-nk", "ref-nk")));
    let c = connect_user(&w, &tom).await;
    assert_eq!(c.status, wrapt_integrations_api::dto::Status::Active);
    assert_eq!(c.display_name, "Stub acct-1");
    assert_eq!(c.owner.as_ref().unwrap().id, TOM);
    assert!(w.credentials(c.id).await.is_empty(), "no credential rows");
    assert_eq!(
        oauth.revoked(),
        ["acc-nk"],
        "the access token, once, never the refresh token"
    );
    assert_eq!(
        w.emitted("integrations.connection.connected").await.len(),
        1
    );
    assert_eq!(w.svc.list_for(&tom).await.unwrap().len(), 1);
}

#[tokio::test]
async fn keeps_tokens_false_a_revoke_failure_still_connects() {
    let w = World::with_oauth().await;
    no_keep(&w);
    let tom = w.member();
    let oauth = w.connectors.oauth.state();
    oauth
        .revoke_fails
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let c = connect_user(&w, &tom).await;
    assert_eq!(w.status_of(c.id).await, "active");
    assert_eq!(oauth.revoked().len(), 1, "the revoke was tried");
    assert!(w.credentials(c.id).await.is_empty());
}

#[tokio::test]
async fn keeps_tokens_false_first_connect_and_reconnect_need_no_refresh_token() {
    let w = World::with_oauth().await;
    no_keep(&w);
    let tom = w.member();
    let oauth = w.connectors.oauth.state();
    oauth.script(Ok(stub_tokens(
        "acc-1",
        None,
        &["openid", STUB_REQUIRED_SCOPE],
    )));
    let c = connect_user(&w, &tom).await;
    oauth.script(Ok(stub_tokens(
        "acc-2",
        None,
        &["openid", STUB_REQUIRED_SCOPE],
    )));
    w.advance(30);
    let state = start(&w, &tom, "oauthy", Some(c.id)).await;
    let again = w.svc.oauth_complete(&tom, cb(&state)).await.unwrap();
    assert_eq!(again.id, c.id, "the same row is updated");
    assert_eq!(w.status_of(c.id).await, "active");
    assert!(w.credentials(c.id).await.is_empty());
    assert_eq!(oauth.revoked(), ["acc-1", "acc-2"]);
    assert_eq!(w.svc.list_for(&tom).await.unwrap().len(), 1);
}

#[tokio::test]
async fn keeps_tokens_true_still_requires_a_refresh_token_on_first_connect() {
    let w = World::with_oauth().await;
    w.connectors.oauth.state().set_keeps_tokens(true);
    let tom = w.member();
    w.connectors.oauth.state().script(Ok(stub_tokens(
        "acc-g",
        None,
        &["openid", STUB_REQUIRED_SCOPE],
    )));
    let state = start(&w, &tom, "oauthy", None).await;
    let f = reason(w.svc.oauth_complete(&tom, cb(&state)).await);
    assert_eq!(f.reason, "provider_rejected");
    assert!(w.svc.list_for(&tom).await.unwrap().is_empty());
}

#[tokio::test]
async fn keeps_tokens_false_account_mismatch_revokes_the_access_token_only() {
    let w = World::with_oauth().await;
    no_keep(&w);
    let tom = w.member();
    let c = connect_user(&w, &tom).await;
    let oauth = w.connectors.oauth.state();
    oauth.set_account("acc-other", "acct-2");
    oauth.script(Ok(tokens_with_refresh("acc-other", "ref-other")));
    let state = start(&w, &tom, "oauthy", Some(c.id)).await;
    let f = reason(w.svc.oauth_complete(&tom, cb(&state)).await);
    assert_eq!(f.reason, "account_mismatch");
    assert!(w.credentials(c.id).await.is_empty());
    assert_eq!(oauth.revoked(), ["stub-access", "acc-other"]);
}

#[tokio::test]
async fn keeps_tokens_false_disconnect_race_is_refused_and_revokes_the_access_token_only() {
    let w = World::with_oauth().await;
    no_keep(&w);
    let tom = w.member();
    let c = connect_user(&w, &tom).await;
    let oauth = w.connectors.oauth.state();
    oauth.script(Ok(tokens_with_refresh("acc-new", "ref-new")));
    let state = start(&w, &tom, "oauthy", Some(c.id)).await;
    w.advance(5);
    let svc = w.svc.clone();
    let cx = tom.clone();
    let id = c.id;
    *oauth.on_exchange.lock().unwrap() = Some(Arc::new(move || {
        let svc = svc.clone();
        let cx = cx.clone();
        Box::pin(async move {
            svc.disconnect(&cx, id).await.unwrap();
        })
    }));
    let f = reason(w.svc.oauth_complete(&tom, cb(&state)).await);
    assert_eq!(f.reason, "connection_revoked");
    assert_eq!(w.status_of(c.id).await, "revoked");
    assert!(w.credentials(c.id).await.is_empty());
    // The first flow's token, then the raced flow's access token; no refresh token anywhere.
    assert_eq!(oauth.revoked(), ["stub-access", "acc-new"]);
}

#[tokio::test]
async fn keeps_tokens_false_scope_missing_revokes_the_access_token_only() {
    let w = World::with_oauth().await;
    no_keep(&w);
    let tom = w.member();
    let oauth = w.connectors.oauth.state();
    oauth.script(Ok(stub_tokens("acc-s", Some("ref-s"), &["openid"])));
    let state = start(&w, &tom, "oauthy", None).await;
    let f = reason(w.svc.oauth_complete(&tom, cb(&state)).await);
    assert_eq!(f.reason, "scope_missing");
    assert_eq!(oauth.revoked(), ["acc-s"]);
}
