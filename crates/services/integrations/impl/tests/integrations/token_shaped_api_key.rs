//! An `api_key`-mode connector with a pasted access token and refresh token (CM6c, LinkedIn Ads):
//! the refresh token is stored as the `oauth_refresh` series, the refresher is handed it (not the
//! access token), the rotated one is persisted, and an expired token with nothing to refresh with
//! moves the connection to `needs_reauth`.
#![allow(clippy::unwrap_used)]

use crate::support;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use support::World;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::dto::{AuthMode, Descriptor, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    ConnCtx, ConnectCtx, ConnectHandler, ConnectInput, Connector, ConnectorError, CredentialKind,
    Discovered, InitialCredential, IssuedToken, Rediscovered, RefreshCtx, TokenRefresher,
};

fn plus_secs(t: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_jiff(t.as_jiff() + jiff::SignedDuration::from_secs(secs))
}

#[derive(Default)]
struct Seen {
    currents: Mutex<Vec<Option<String>>>,
    script: Mutex<Vec<Result<IssuedToken, ConnectorError>>>,
}

struct Lk(Arc<Seen>);

impl Connector for Lk {
    fn descriptor(&self) -> Descriptor {
        Descriptor {
            id: "lk".to_owned(),
            name: "Lk".to_owned(),
            auth_mode: AuthMode::ApiKey,
            scope_kinds: vec![ScopeKind::Org],
            config_schema: json!({"type": "object"}),
            secret_names: vec!["access_token".to_owned(), "refresh_token".to_owned()],
            required_secrets: vec!["access_token".to_owned()],
            streams: vec![],
            max_body_bytes: 1024,
            mark: None,
            logo: None,
        }
    }

    fn refresher(&self) -> Option<&dyn TokenRefresher> {
        Some(self)
    }

    fn connect(&self) -> &dyn ConnectHandler {
        self
    }
}

#[async_trait]
impl ConnectHandler for Lk {
    async fn connect(
        &self,
        cx: &ConnectCtx<'_>,
        req: &ConnectInput,
    ) -> Result<Discovered, ConnectorError> {
        let access = req.secrets["access_token"].clone();
        let mut credentials = vec![InitialCredential {
            kind: CredentialKind::ApiKey,
            secret: access,
            access_expires_at: Some(plus_secs(cx.now, 3600)),
            refresh_expires_at: None,
        }];
        if let Some(refresh) = req.secrets.get("refresh_token") {
            credentials.push(InitialCredential {
                kind: CredentialKind::OauthRefresh,
                secret: refresh.clone(),
                access_expires_at: None,
                refresh_expires_at: Some(plus_secs(cx.now, 86_400)),
            });
        }
        Ok(Discovered {
            external_account_id: "lk-1".to_owned(),
            display_name: "Lk".to_owned(),
            granted_scopes: vec![],
            metadata: json!({}),
            credentials,
        })
    }

    async fn rediscover(&self, _cx: &ConnCtx) -> Result<Rediscovered, ConnectorError> {
        Ok(Rediscovered {
            status: Status::Active,
            detail: None,
            metadata: json!({}),
        })
    }
}

#[async_trait]
impl TokenRefresher for Lk {
    async fn refresh(
        &self,
        cx: &RefreshCtx<'_>,
        current: Option<&SecretString>,
    ) -> Result<IssuedToken, ConnectorError> {
        self.0
            .currents
            .lock()
            .unwrap()
            .push(current.map(|c| c.expose_secret().to_owned()));
        let next = self.0.script.lock().unwrap().pop();
        next.unwrap_or_else(|| {
            Ok(IssuedToken {
                token: SecretString::from("access-2"),
                expires_at: Some(plus_secs(cx.now, 3600)),
                refresh_token: Some(SecretString::from("refresh-2")),
                refresh_expires_at: Some(plus_secs(cx.now, 80_000)),
                scopes: vec![],
            })
        })
    }
}

async fn world() -> (World, Arc<Seen>) {
    let seen = Arc::new(Seen::default());
    let w = World::with_extra(vec![Arc::new(Lk(seen.clone()))]).await;
    (w, seen)
}

#[tokio::test]
async fn pasted_refresh_token_is_its_own_series_and_the_refresher_gets_it() {
    let (w, seen) = world().await;
    let id = w
        .connect_with(
            "lk",
            json!({}),
            &[("access_token", "access-1"), ("refresh_token", "refresh-1")],
        )
        .await;
    let rows = w.credentials(id).await;
    assert!(
        rows.iter()
            .any(|(k, _, active)| k == "oauth_refresh" && *active),
        "{rows:?}"
    );
    let ctx = w.svc.conn_ctx_by_id(id).await.unwrap().unwrap();
    // Fresh: the stored access token, no refresh.
    assert_eq!(
        ctx.tokens.access_token().await.unwrap().expose_secret(),
        "access-1"
    );
    assert!(seen.currents.lock().unwrap().is_empty());
    // Past its expiry: refreshed with the stored refresh token, and the rotation is persisted.
    w.advance(3600);
    let token = ctx.tokens.access_token().await.unwrap();
    assert_eq!(token.expose_secret(), "access-2");
    assert_eq!(
        seen.currents.lock().unwrap().clone(),
        vec![Some("refresh-1".to_owned())]
    );
    w.advance(3600);
    let _ = ctx.tokens.access_token().await.unwrap();
    assert_eq!(
        seen.currents.lock().unwrap().clone(),
        vec![Some("refresh-1".to_owned()), Some("refresh-2".to_owned())],
        "the rotated refresh token is what the next refresh sends"
    );
    assert_eq!(w.status_of(id).await, "active");
}

#[tokio::test]
async fn rejected_token_is_refreshed_once_then_used() {
    let (w, seen) = world().await;
    let id = w
        .connect_with(
            "lk",
            json!({}),
            &[("access_token", "access-1"), ("refresh_token", "refresh-1")],
        )
        .await;
    let ctx = w.svc.conn_ctx_by_id(id).await.unwrap().unwrap();
    let first = ctx.tokens.access_token().await.unwrap();
    ctx.tokens.rejected(&first).await;
    let second = ctx.tokens.access_token().await.unwrap();
    assert_eq!(second.expose_secret(), "access-2");
    assert_eq!(seen.currents.lock().unwrap().len(), 1);
    assert_eq!(w.status_of(id).await, "active");
}

// A refresh that fails transiently after a 401 is reported by `rejected_checked`
// (the stored token is unchanged and still valid locally), the connection stays active, and a
// later rejection refreshes for real.
#[tokio::test]
async fn rejected_token_reports_a_transient_refresh_failure_then_refreshes_later() {
    let (w, seen) = world().await;
    let id = w
        .connect_with(
            "lk",
            json!({}),
            &[("access_token", "access-1"), ("refresh_token", "refresh-1")],
        )
        .await;
    let ctx = w.svc.conn_ctx_by_id(id).await.unwrap().unwrap();
    let first = ctx.tokens.access_token().await.unwrap();
    seen.script
        .lock()
        .unwrap()
        .push(Err(ConnectorError::Transient("503".to_owned())));
    let error = ctx.tokens.rejected_checked(&first).await.unwrap_err();
    assert_eq!(error, ConnectorError::Transient("503".to_owned()));
    let same = ctx.tokens.access_token().await.unwrap();
    assert_eq!(same.expose_secret(), "access-1", "nothing was refreshed");
    assert_eq!(w.status_of(id).await, "active");
    // Later: the rejection refreshes and the new token is handed out.
    ctx.tokens.rejected_checked(&first).await.unwrap();
    let second = ctx.tokens.access_token().await.unwrap();
    assert_eq!(second.expose_secret(), "access-2");
}

#[tokio::test]
async fn expired_token_with_no_way_to_refresh_needs_reauth() {
    let (w, seen) = world().await;
    let id = w
        .connect_with("lk", json!({}), &[("access_token", "access-1")])
        .await;
    seen.script
        .lock()
        .unwrap()
        .push(Err(ConnectorError::InvalidGrant(
            "token_expired".to_owned(),
        )));
    let ctx = w.svc.conn_ctx_by_id(id).await.unwrap().unwrap();
    w.advance(3600);
    let error = ctx.tokens.access_token().await.unwrap_err();
    assert_eq!(
        error,
        ConnectorError::InvalidGrant("token_expired".to_owned())
    );
    assert_eq!(w.status_of(id).await, "needs_reauth");
    assert_eq!(
        w.emitted("integrations.connection.reauth_required")
            .await
            .len(),
        1
    );
}
