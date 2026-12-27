//! ML1a tasks 1 and 2: optional OAuth features (`email`), the `return_to` allow-list stored with
//! the state, the feature outcome of the callback, and the `mail_send` consent record and audit
//! entry (ADR-0110 §2, review answers M5), against the scripted `OauthStub`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use support::{TOM, World};
use url::Url;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_integrations::testing::{STUB_FEATURE_SCOPE, STUB_REQUIRED_SCOPE, stub_tokens};
use wrapt_integrations::{CallbackParams, OAuthOptions};
use wrapt_integrations_api::dto::ScopeKind;
use wrapt_integrations_api::{IntegrationsError, OAuthStart};
use wrapt_privacy_api::{
    Consent, ConsentDraft, ConsentPurpose, ConsentState, IdentifierKind, PrivacyError,
    PrivacyService,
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

fn opts(features: &[&str], return_to: Option<&str>) -> OAuthOptions {
    OAuthOptions {
        features: features.iter().map(|f| (*f).to_owned()).collect(),
        return_to: return_to.map(str::to_owned),
    }
}

async fn start(
    w: &World,
    cx: &Ctx,
    options: OAuthOptions,
) -> Result<OAuthStart, IntegrationsError> {
    w.svc
        .oauth_start_with(cx, "oauthy", ScopeKind::User, None, options)
        .await
}

/// Records every consent a flow writes.
#[derive(Default)]
struct RecordingPrivacy {
    drafts: Mutex<Vec<ConsentDraft>>,
}

#[async_trait]
impl PrivacyService for RecordingPrivacy {
    async fn is_tombstoned(
        &self,
        _cx: &Ctx,
        _kind: IdentifierKind,
        _value: &str,
    ) -> Result<bool, PrivacyError> {
        Ok(false)
    }

    async fn held(&self, _cx: &Ctx, _ids: &[Uuid]) -> Result<Vec<Uuid>, PrivacyError> {
        Ok(vec![])
    }

    async fn record_consent(&self, _cx: &Ctx, draft: ConsentDraft) -> Result<Uuid, PrivacyError> {
        self.drafts.lock().unwrap().push(draft);
        Ok(Uuid::now_v7())
    }

    async fn consents(&self, _cx: &Ctx, _subject: &str) -> Result<Vec<Consent>, PrivacyError> {
        Ok(vec![])
    }
}

// ---- start ---------------------------------------------------------------------------------

#[tokio::test]
async fn features_add_their_scopes_and_are_stored_with_the_state() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let s = start(&w, &tom, opts(&["email"], Some("/crm/people/P-12")))
        .await
        .unwrap();
    let scope = param(&s, "scope");
    assert!(scope.split(' ').any(|x| x == "stub.send"), "{scope}");
    assert!(scope.split(' ').any(|x| x == STUB_REQUIRED_SCOPE));
    let calls = w
        .connectors
        .oauth
        .state()
        .authorize_calls
        .lock()
        .unwrap()
        .clone();
    assert_eq!(calls.last().unwrap().features, ["email"]);

    let (features, return_to): (Vec<String>, Option<String>) =
        sqlx::query_as("SELECT features, return_to FROM integrations.oauth_state")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(features, ["email"]);
    assert_eq!(return_to.as_deref(), Some("/crm/people/P-12"));
}

#[tokio::test]
async fn a_plain_start_is_unchanged() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let s = w
        .svc
        .oauth_start(&tom, "oauthy", ScopeKind::User, None)
        .await
        .unwrap();
    assert!(!param(&s, "scope").contains(STUB_FEATURE_SCOPE));
    let calls = w
        .connectors
        .oauth
        .state()
        .authorize_calls
        .lock()
        .unwrap()
        .clone();
    assert!(calls.last().unwrap().features.is_empty());
    let (features, return_to): (Vec<String>, Option<String>) =
        sqlx::query_as("SELECT features, return_to FROM integrations.oauth_state")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert!(features.is_empty());
    assert_eq!(return_to, None);
}

#[tokio::test]
async fn an_unknown_feature_is_refused() {
    let w = World::with_oauth().await;
    let e = start(&w, &w.member(), opts(&["calendar_write"], None))
        .await
        .unwrap_err();
    assert_eq!(e, IntegrationsError::UnsupportedFeature);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM integrations.oauth_state")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0, "a refused start leaves no state");
}

#[tokio::test]
async fn return_to_must_be_on_the_allow_list() {
    let w = World::with_oauth().await;
    let tom = w.member();
    for good in [
        "/settings/connections",
        "/settings/connections?tab=mail",
        "/crm/people/P-12",
        "/crm/",
        "/campaigns/MC-3/partners",
        "/review",
        "/review/PC-4",
        "/inbox/review",
        "/inbox/review?item=PC-4",
        "/r/PC-4",
        "/welcome",
        "/admin/runners",
        "/admin/runners?add=digitalocean",
        "/admin/runners#servers",
        "/settings/move",
        "/settings/move?oauth=connected",
        "/setup",
        "/setup?step=where",
        "/setup/local",
    ] {
        start(&w, &tom, opts(&["email"], Some(good)))
            .await
            .unwrap_or_else(|e| panic!("{good} should be allowed: {e}"));
    }
    for bad in [
        "",
        "https://evil.example/crm/x",
        "//evil.example/crm/",
        "/crm//evil.example",
        "crm/people",
        "/crm",
        "/reviewer",
        "/inbox/reviewer",
        "/inbox",
        "/r",
        "/r//evil.example",
        "/settings/connectionsx",
        "/other",
        "/crm/\\evil.example",
        "/crm/x\r\nSet-Cookie: a=b",
        "/crm/http://evil.example",
        "/crm/ x",
        "/admin",
        "/admin/runnersx",
        "/admin/other",
        "/admin/runners//evil.example",
        "/setupx",
        "/settings/movex",
        "/settings",
        "/setup//evil.example",
    ] {
        let e = start(&w, &tom, opts(&["email"], Some(bad)))
            .await
            .expect_err(bad);
        assert_eq!(e, IntegrationsError::InvalidReturnTo, "{bad:?}");
    }
}

// ---- callback ------------------------------------------------------------------------------

#[tokio::test]
async fn the_callback_reports_the_features_and_the_return_to() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let state = param(
        &start(&w, &tom, opts(&["email"], Some("/crm/people/P-12")))
            .await
            .unwrap(),
        "state",
    );
    w.connectors.oauth.state().script(Ok(stub_tokens(
        "stub-access",
        Some("stub-refresh"),
        &["openid", STUB_REQUIRED_SCOPE, "stub.send"],
    )));
    let done = w.svc.oauth_complete_with(&tom, cb(&state)).await.unwrap();
    assert_eq!(done.return_to.as_deref(), Some("/crm/people/P-12"));
    assert_eq!(done.features.len(), 1);
    assert_eq!(done.features[0].feature, "email");
    assert!(done.features[0].granted);
    assert!(
        done.connection
            .granted_scopes
            .contains(&"stub.send".to_owned())
    );
}

#[tokio::test]
async fn an_unticked_feature_scope_is_declined_and_the_connection_stays_active() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let state = param(
        &start(&w, &tom, opts(&["email"], None)).await.unwrap(),
        "state",
    );
    // The default stub tokens carry the required scope only.
    let done = w.svc.oauth_complete_with(&tom, cb(&state)).await.unwrap();
    assert_eq!(done.return_to, None);
    assert!(!done.features[0].granted);
    assert_eq!(
        done.connection.status,
        wrapt_integrations_api::dto::Status::Active
    );
}

#[tokio::test]
async fn a_plain_flow_reports_no_features() {
    let w = World::with_oauth().await;
    let tom = w.member();
    let state = param(&start(&w, &tom, opts(&[], None)).await.unwrap(), "state");
    let done = w.svc.oauth_complete_with(&tom, cb(&state)).await.unwrap();
    assert!(done.features.is_empty());
    assert_eq!(done.return_to, None);
}

// ---- consent record and audit ----------------------------------------------------------------

#[tokio::test]
async fn granting_the_mail_scope_writes_a_consent_record_and_an_audit_entry() {
    let w = World::with_oauth().await;
    let privacy = Arc::new(RecordingPrivacy::default());
    w.svc.bind_privacy(privacy.clone());
    let tom = w.member();
    let state = param(
        &start(&w, &tom, opts(&["email"], None)).await.unwrap(),
        "state",
    );
    w.connectors.oauth.state().script(Ok(stub_tokens(
        "stub-access",
        Some("stub-refresh"),
        &["openid", STUB_REQUIRED_SCOPE, "stub.send"],
    )));
    let done = w.svc.oauth_complete_with(&tom, cb(&state)).await.unwrap();

    let drafts = privacy.drafts.lock().unwrap().clone();
    assert_eq!(drafts.len(), 1);
    let d = &drafts[0];
    assert_eq!(d.purpose, ConsentPurpose::MailSend);
    assert_eq!(d.state, ConsentState::Granted);
    assert_eq!(d.source, "integrations.oauth");
    assert_eq!(d.subject_ref, format!("user:{}", TOM.as_uuid()));
    assert!(d.idempotency_key.as_deref().is_some_and(|k| !k.is_empty()));
    assert_eq!(d.evidence["scopes"], serde_json::json!(["stub.send"]));
    assert_eq!(
        d.evidence["connection_id"],
        done.connection.id.as_uuid().to_string()
    );
    assert!(d.evidence["granted_at"].is_string());

    let (category, details): (String, serde_json::Value) = sqlx::query_as(
        "SELECT category, details FROM audit.entry WHERE action = 'integrations.mail_send.granted'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(category, "security");
    assert_eq!(details["scopes"], serde_json::json!(["stub.send"]));
    assert_eq!(details["provider"], "oauthy");
}

#[tokio::test]
async fn a_declined_feature_writes_no_consent_record() {
    let w = World::with_oauth().await;
    let privacy = Arc::new(RecordingPrivacy::default());
    w.svc.bind_privacy(privacy.clone());
    let tom = w.member();
    let state = param(
        &start(&w, &tom, opts(&["email"], None)).await.unwrap(),
        "state",
    );
    w.svc.oauth_complete_with(&tom, cb(&state)).await.unwrap();
    assert!(privacy.drafts.lock().unwrap().is_empty());
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'integrations.mail_send.granted'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn a_reconnect_for_email_without_a_refresh_token_keeps_the_stored_one() {
    use secrecy::ExposeSecret as _;
    use wrapt_integrations_api::sdk::CredentialKind;

    let w = World::with_oauth().await;
    let tom = w.member();
    // A first connect, calendar-style (no feature), with a refresh token.
    let state = param(&start(&w, &tom, opts(&[], None)).await.unwrap(), "state");
    let first = w.svc.oauth_complete_with(&tom, cb(&state)).await.unwrap();
    // The incremental consent answers without a refresh token and with the extra scope.
    let s = w
        .svc
        .oauth_start_with(
            &tom,
            "oauthy",
            ScopeKind::User,
            Some(first.connection.id),
            opts(&["email"], None),
        )
        .await
        .unwrap();
    w.connectors.oauth.state().script(Ok(stub_tokens(
        "stub-access-2",
        None,
        &["openid", STUB_REQUIRED_SCOPE, "stub.send"],
    )));
    let done = w
        .svc
        .oauth_complete_with(&tom, cb(&param(&s, "state")))
        .await
        .unwrap();
    assert_eq!(done.connection.id, first.connection.id);
    assert!(done.features[0].granted);
    let refresh = w
        .svc
        .active_secrets(first.connection.id, CredentialKind::OauthRefresh, "test")
        .await
        .unwrap();
    assert_eq!(
        refresh
            .first()
            .map(|s| s.expose_secret().to_owned())
            .as_deref(),
        Some("stub-refresh")
    );
}
