//! The `github_user` connector: authorize URL, code exchange, identity, revoke, stand-in and the
//! login lookup (OB3 T2). Fakes only.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use secrecy::{ExposeSecret, SecretString};
use serde_json::{Map, json};
use support::{FakeGate, Fixture};
use url::Url;
use uuid::Uuid;
use wiremock::matchers::{body_json, body_string_contains, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use wrapt_core::time::Clock;
use wrapt_integrations_api::domain::GithubApi as _;
use wrapt_integrations_api::dto::{AuthMode, ConnectionId, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    AuthRequest, CallOutcome, ConnCtx, ConnectCtx, ConnectInput, ConnectionInfo, Connector,
    ConnectorError,
};
use wrapt_integrations_github::{
    GithubUserConnector, GithubUserSettings, user_descriptor, user_unconfigured,
};

const CLIENT_ID: &str = "Iv1.example0client";
const CLIENT_SECRET: &str = "client-secret-example";

fn connector(server: &MockServer) -> Arc<GithubUserConnector> {
    GithubUserConnector::new(GithubUserSettings {
        client_id: CLIENT_ID.to_owned(),
        client_secret: SecretString::from(CLIENT_SECRET),
        oauth_base_url: server.uri(),
        api_base_url: server.uri(),
    })
    .expect("configured")
}

fn redirect() -> Url {
    Url::parse("https://wrapt.example/api/v1/integrations/oauth/callback").unwrap()
}

fn ctx_parts() -> (wrapt_core::Ctx, Arc<FakeGate>, wrapt_core::time::Timestamp) {
    let f = Arc::new(wrapt_core::time::ManualClock::new(support::start_time()));
    let now = f.now();
    (
        wrapt_core::Ctx::system("test", f),
        Arc::new(FakeGate::default()),
        now,
    )
}

fn input(token: &str) -> ConnectInput {
    let mut secrets = std::collections::BTreeMap::new();
    secrets.insert("access_token".to_owned(), SecretString::from(token));
    ConnectInput {
        config: Map::new(),
        secrets,
    }
}

#[test]
fn descriptor_is_a_user_scope_oauth_provider_without_streams() {
    let d = user_descriptor();
    assert_eq!(d.id, "github_user");
    assert_eq!(d.name, "GitHub account");
    assert_eq!(d.auth_mode, AuthMode::Oauth2);
    assert_eq!(d.scope_kinds, vec![ScopeKind::User]);
    assert!(d.streams.is_empty());
    assert!(d.secret_names.is_empty() && d.required_secrets.is_empty());
    assert_eq!(
        d.config_schema,
        json!({"type": "object", "additionalProperties": false})
    );
}

#[tokio::test]
async fn authorize_url_has_pkce_and_no_scope() {
    let server = MockServer::start().await;
    let c = connector(&server);
    let oauth = c.oauth().unwrap();
    assert!(oauth.scopes().is_empty() && oauth.required_scopes().is_empty());
    assert!(!oauth.keeps_tokens());
    let url = oauth.authorize_url(&AuthRequest {
        redirect_uri: redirect(),
        state: "state-1".to_owned(),
        pkce_challenge: "challenge-1".to_owned(),
        scopes: vec![],
        features: vec![],
    });
    assert_eq!(url.path(), "/login/oauth/authorize");
    let q: std::collections::BTreeMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(q["client_id"], CLIENT_ID);
    assert_eq!(q["redirect_uri"], redirect().as_str());
    assert_eq!(q["state"], "state-1");
    assert_eq!(q["code_challenge"], "challenge-1");
    assert_eq!(q["code_challenge_method"], "S256");
    assert!(!q.contains_key("scope"));
}

#[tokio::test]
async fn exchange_posts_the_form_and_accepts_both_answer_shapes() {
    let server = MockServer::start().await;
    let c = connector(&server);
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .and(header("accept", "application/json"))
        .and(body_string_contains("client_id=Iv1.example0client"))
        .and(body_string_contains("client_secret=client-secret-example"))
        .and(body_string_contains("code=the-code"))
        .and(body_string_contains("code_verifier=the-verifier"))
        .and(body_string_contains("redirect_uri="))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "ghu_example", "token_type": "bearer", "scope": ""
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    let (cx, gate, now) = ctx_parts();
    let cc = ConnectCtx {
        cx: &cx,
        scope_kind: ScopeKind::User,
        gate: gate.clone(),
        now,
    };
    let t = c
        .oauth()
        .unwrap()
        .exchange(&cc, "the-code", "the-verifier", &redirect())
        .await
        .unwrap();
    assert_eq!(t.access_token.expose_secret(), "ghu_example");
    assert!(t.refresh_token.is_none() && t.expires_at.is_none());

    // With expiring tokens on, GitHub adds a refresh token and expires_in.
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "ghu_example2", "expires_in": 28800,
            "refresh_token": "ghr_example", "refresh_token_expires_in": 15811200,
            "token_type": "bearer", "scope": ""
        })))
        .mount(&server)
        .await;
    let t = c
        .oauth()
        .unwrap()
        .exchange(&cc, "the-code", "the-verifier", &redirect())
        .await
        .unwrap();
    assert_eq!(t.refresh_token.unwrap().expose_secret(), "ghr_example");
    assert!(t.expires_at.is_some());
    assert!(gate.outcomes().iter().all(|o| matches!(o, CallOutcome::Ok)));
}

#[tokio::test]
async fn exchange_maps_a_200_with_error_to_invalid_grant() {
    let server = MockServer::start().await;
    let c = connector(&server);
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "error": "bad_verification_code", "error_description": "The code passed is incorrect"
        })))
        .mount(&server)
        .await;
    let (cx, gate, now) = ctx_parts();
    let cc = ConnectCtx {
        cx: &cx,
        scope_kind: ScopeKind::User,
        gate,
        now,
    };
    let err = c
        .oauth()
        .unwrap()
        .exchange(&cc, "x", "y", &redirect())
        .await
        .unwrap_err();
    assert!(
        matches!(err, ConnectorError::InvalidGrant(ref m) if m == "bad_verification_code"),
        "{err:?}"
    );
}

#[tokio::test]
async fn connect_reads_the_user() {
    let server = MockServer::start().await;
    let c = connector(&server);
    Mock::given(method("GET"))
        .and(path("/user"))
        .and(header("authorization", "Bearer ghu_example"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "login": "Mo-Example", "id": 4242, "type": "User", "email": null
        })))
        .mount(&server)
        .await;
    let (cx, gate, now) = ctx_parts();
    let cc = ConnectCtx {
        cx: &cx,
        scope_kind: ScopeKind::User,
        gate,
        now,
    };
    let d = c
        .connect()
        .connect(&cc, &input("ghu_example"))
        .await
        .unwrap();
    assert_eq!(d.external_account_id, "4242");
    assert_eq!(d.display_name, "Mo-Example");
    assert_eq!(d.metadata, json!({"login": "Mo-Example", "id": 4242}));
    assert!(d.granted_scopes.is_empty() && d.credentials.is_empty());
}

#[tokio::test]
async fn connect_maps_401_and_a_body_without_an_id() {
    let server = MockServer::start().await;
    let c = connector(&server);
    let (cx, gate, now) = ctx_parts();
    let cc = ConnectCtx {
        cx: &cx,
        scope_kind: ScopeKind::User,
        gate,
        now,
    };
    Mock::given(method("GET"))
        .and(path("/user"))
        .and(header("authorization", "Bearer revoked"))
        .respond_with(
            ResponseTemplate::new(401).set_body_json(json!({"message": "Bad credentials"})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .and(header("authorization", "Bearer odd"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"login": "mo-example"})))
        .mount(&server)
        .await;
    let err = c
        .connect()
        .connect(&cc, &input("revoked"))
        .await
        .unwrap_err();
    assert!(matches!(err, ConnectorError::InvalidGrant(_)), "{err:?}");
    let err = c.connect().connect(&cc, &input("odd")).await.unwrap_err();
    assert!(
        matches!(err, ConnectorError::Permanent { ref code, .. } if code == "bad_response"),
        "{err:?}"
    );
}

#[tokio::test]
async fn revoke_deletes_the_grant_with_basic_auth_and_treats_404_as_done() {
    let server = MockServer::start().await;
    let c = connector(&server);
    let gate = FakeGate::default();
    let basic = {
        use base64::Engine as _;
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD
                .encode(format!("{CLIENT_ID}:{CLIENT_SECRET}"))
        )
    };
    Mock::given(method("DELETE"))
        .and(path(format!("/applications/{CLIENT_ID}/token")))
        .and(header("authorization", basic.as_str()))
        .and(body_json(json!({"access_token": "ghu_example"})))
        .respond_with(ResponseTemplate::new(204))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    let oauth = c.oauth().unwrap();
    oauth
        .revoke(&gate, &SecretString::from("ghu_example"))
        .await
        .unwrap();
    Mock::given(method("DELETE"))
        .and(path(format!("/applications/{CLIENT_ID}/token")))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    oauth
        .revoke(&gate, &SecretString::from("ghu_example"))
        .await
        .unwrap();
    // A server error is reported.
    server.reset().await;
    Mock::given(method("DELETE"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    assert!(
        oauth
            .revoke(&gate, &SecretString::from("ghu_example"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn rediscover_makes_no_request_and_stays_active() {
    let server = MockServer::start().await;
    let c = connector(&server);
    let f = Fixture::new().await;
    let mut ctx: ConnCtx = f.conn_ctx();
    ctx.connection.metadata = json!({"login": "mo-example", "id": 4242});
    let r = c.connect().rediscover(&ctx).await.unwrap();
    assert_eq!(r.status, Status::Active);
    assert_eq!(r.metadata, json!({"login": "mo-example", "id": 4242}));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn the_stand_in_answers_not_configured() {
    let stand_in = user_unconfigured();
    assert_eq!(stand_in.descriptor().id, "github_user");
    assert!(stand_in.oauth().is_none());
    let (cx, gate, now) = ctx_parts();
    let cc = ConnectCtx {
        cx: &cx,
        scope_kind: ScopeKind::User,
        gate,
        now,
    };
    let err = stand_in
        .connect()
        .connect(&cc, &input("t"))
        .await
        .unwrap_err();
    assert!(
        matches!(err, ConnectorError::Permanent { ref code, .. } if code == "not_configured"),
        "{err:?}"
    );
}

fn user_conn(
    provider: &str,
    scope: ScopeKind,
    status: Status,
    owner: Option<Uuid>,
    login: Option<&str>,
) -> ConnectionInfo {
    ConnectionInfo {
        id: ConnectionId::new(),
        provider: provider.to_owned(),
        scope_kind: scope,
        external_account_id: "1".to_owned(),
        owner_user_id: owner,
        status,
        config: json!({}),
        metadata: login.map_or(json!({}), |l| json!({"login": l, "id": 1})),
        granted_scopes: vec![],
    }
}

#[tokio::test]
async fn users_by_login_answers_only_active_unique_user_connections() {
    let f = Fixture::new().await;
    let (a, b, c) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let u = |owner: Uuid, login: &str| {
        user_conn(
            "github_user",
            ScopeKind::User,
            Status::Active,
            Some(owner),
            Some(login),
        )
    };
    {
        let mut all = f.host.connections.lock().unwrap();
        all.push(u(a, "Mo-Example"));
        all.push(u(b, "dup-example"));
        all.push(u(c, "DUP-example"));
        all.push(u(c, "not-asked-example"));
        all.push(user_conn(
            "github_user",
            ScopeKind::User,
            Status::NeedsReauth,
            Some(b),
            Some("gone-example"),
        ));
        all.push(user_conn(
            "github_user",
            ScopeKind::Org,
            Status::Active,
            Some(b),
            Some("org-example"),
        ));
        all.push(user_conn(
            "github_user",
            ScopeKind::User,
            Status::Active,
            None,
            Some("ownerless-example"),
        ));
        all.push(user_conn(
            "github_user",
            ScopeKind::User,
            Status::Active,
            Some(b),
            None,
        ));
        all.push(user_conn(
            "github",
            ScopeKind::User,
            Status::Active,
            Some(b),
            Some("other-provider-example"),
        ));
    }
    let cx = f.system_cx();
    let asked: Vec<String> = [
        "MO-example",
        "dup-example",
        "gone-example",
        "org-example",
        "ownerless-example",
        "other-provider-example",
        "nobody-example",
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    let map = f.connector.users_by_login(&cx, &asked).await.unwrap();
    assert_eq!(map.len(), 1, "{map:?}");
    assert_eq!(map["mo-example"], a);
    assert!(
        f.connector
            .users_by_login(&cx, &[])
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn one_person_with_two_connections_of_a_login_is_kept() {
    let f = Fixture::new().await;
    let a = Uuid::now_v7();
    {
        let mut all = f.host.connections.lock().unwrap();
        for _ in 0..2 {
            all.push(user_conn(
                "github_user",
                ScopeKind::User,
                Status::Active,
                Some(a),
                Some("mo-example"),
            ));
        }
    }
    let map = f
        .connector
        .users_by_login(&f.system_cx(), &["mo-example".to_owned()])
        .await
        .unwrap();
    assert_eq!(map["mo-example"], a);
}

#[tokio::test]
async fn logins_of_answers_the_connected_logins_of_the_asked_people_only() {
    let f = Fixture::new().await;
    let (a, b, c) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    {
        let mut all = f.host.connections.lock().unwrap();
        let mut add = |provider, scope, status, owner, login| {
            all.push(user_conn(provider, scope, status, owner, login));
        };
        add(
            "github_user",
            ScopeKind::User,
            Status::Active,
            Some(a),
            Some("Dev-Octocat"),
        );
        // A second connection of the same login by the same person: listed once.
        add(
            "github_user",
            ScopeKind::User,
            Status::Active,
            Some(a),
            Some("Dev-Octocat"),
        );
        // Shared with another person: still returned for each of them.
        add(
            "github_user",
            ScopeKind::User,
            Status::Active,
            Some(b),
            Some("Dev-Octocat"),
        );
        add(
            "github_user",
            ScopeKind::User,
            Status::Active,
            Some(c),
            Some("other-example"),
        );
        // Not active, org-scope and other-provider connections do not count.
        add(
            "github_user",
            ScopeKind::User,
            Status::Revoked,
            Some(a),
            Some("revoked-example"),
        );
        add(
            "github_user",
            ScopeKind::Org,
            Status::Active,
            Some(a),
            Some("org-example"),
        );
        add(
            "github",
            ScopeKind::User,
            Status::Active,
            Some(a),
            Some("app-example"),
        );
    }
    let cx = f.system_cx();
    assert_eq!(
        f.connector.logins_of(&cx, &[a]).await.unwrap(),
        ["Dev-Octocat"]
    );
    assert_eq!(
        f.connector.logins_of(&cx, &[b]).await.unwrap(),
        ["Dev-Octocat"]
    );
    assert!(f.connector.logins_of(&cx, &[]).await.unwrap().is_empty());
    assert!(
        f.connector
            .logins_of(&cx, &[Uuid::now_v7()])
            .await
            .unwrap()
            .is_empty()
    );
}

#[test]
fn the_github_descriptors_carry_the_gh_mark_and_no_logo() {
    for d in [
        wrapt_integrations_github::descriptor(),
        wrapt_integrations_github::user_descriptor(),
    ] {
        assert_eq!(d.mark.as_deref(), Some("GH"));
        assert_eq!(d.logo, None);
    }
}
