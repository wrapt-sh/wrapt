//! SV3b D4: the status API for OAuth providers: `:connect` answers `202` with the consent URL,
//! and `GET /integrations/oauth/callback` always redirects.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::{IVY, MAYA, TOM, World};
use uuid::Uuid;
use wrapt_core::auth::Authenticated;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpApp, HttpConfig, HttpContext, layers, problems};
use wrapt_integrations::testing::{OauthStub, STUB_REQUIRED_SCOPE, stub_tokens};
use wrapt_integrations::{CallbackParams, Integrations};
use wrapt_integrations_api::dto::ScopeKind;
use wrapt_integrations_api::sdk::ConnectorError;

const ORIGIN: &str = "https://wrapt.example";
const ADMIN_STEP: &str = "admin-step"; // Maya, signed in just now
const MEMBER_STEP: &str = "member-step"; // Tom, signed in just now
const MEMBER_OLD: &str = "member-old"; // Tom, no recent sign-in
const PENDING: &str = "pending-step"; // Tom while the first-run gate holds him, signed in just now
const GUEST: &str = "guest";
const AGENT: &str = "agent";

const CONNECT: &str = "/api/v1/integrations/connections:connect";
const LIST: &str = "/api/v1/integrations/connections";
const CALLBACK: &str = "/api/v1/integrations/oauth/callback";

fn authenticated(principal: Principal) -> Authenticated {
    Authenticated {
        principal: Arc::new(principal),
        credential_id: Uuid::now_v7(),
        access_fingerprint: "fp-fictional".to_owned(),
        csrf_token: Some("csrf-fictional".to_owned()),
    }
}

struct Reply {
    status: u16,
    body: Value,
    raw: String,
    location: Option<String>,
}

struct Api {
    app: HttpApp,
}

impl Api {
    fn new(w: &World) -> Self {
        Self::with_svc(w, w.svc.clone())
    }

    fn with_svc(w: &World, svc: Integrations) -> Self {
        let parts = wrapt_integrations::http::routes(svc).split().unwrap();
        let router = parts.router.merge(problems::router());
        let now = w.now();
        let mut admin = Principal::new(MAYA, Role::Admin, PrincipalKind::Session);
        admin.auth_time = Some(now);
        let mut member = Principal::new(TOM, Role::Member, PrincipalKind::Session);
        member.auth_time = Some(now);
        let auth = StaticAuthenticator::new()
            .with_token(ADMIN_STEP, authenticated(admin))
            .with_token(
                PENDING,
                authenticated(member.clone().with_onboarding_pending(true)),
            )
            .with_token(MEMBER_STEP, authenticated(member))
            .with_token(
                MEMBER_OLD,
                authenticated(Principal::new(TOM, Role::Member, PrincipalKind::Session)),
            )
            .with_token(
                GUEST,
                authenticated(Principal::new(IVY, Role::Guest, PrincipalKind::Session)),
            )
            .with_token(
                AGENT,
                authenticated(Principal::new(TOM, Role::Member, PrincipalKind::Agent)),
            );
        let cx = HttpContext::new(HttpConfig::new(ORIGIN), Arc::new(auth), w.clock.clone())
            .panic_on_late_render(true);
        Self {
            app: layers::apply(router, &parts.routes, Arc::new(cx)),
        }
    }

    async fn call(&self, token: &str, method: &str, uri: &str, body: Option<Value>) -> Reply {
        let b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::ORIGIN, ORIGIN)
            .header("x-csrf-token", "csrf-fictional");
        let req = match body {
            Some(v) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&v).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        let res = tower::ServiceExt::oneshot(self.app.clone(), req)
            .await
            .unwrap();
        let status = res.status().as_u16();
        let location = res
            .headers()
            .get(header::LOCATION)
            .map(|v| v.to_str().unwrap().to_owned());
        let bytes = http_body_util::BodyExt::collect(res.into_body())
            .await
            .unwrap()
            .to_bytes();
        Reply {
            status,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            raw: String::from_utf8_lossy(&bytes).into_owned(),
            location,
        }
    }

    async fn post(&self, token: &str, uri: &str, body: Value) -> Reply {
        self.call(token, "POST", uri, Some(body)).await
    }

    async fn get(&self, token: &str, uri: &str) -> Reply {
        self.call(token, "GET", uri, None).await
    }
}

fn state_of(authorize_url: &str) -> String {
    url::Url::parse(authorize_url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .into_owned()
}

/// Starts a user flow of `oauthy` over HTTP as Tom; returns the state.
async fn begin(api: &Api) -> String {
    let r = api
        .post(
            MEMBER_STEP,
            CONNECT,
            json!({"provider": "oauthy", "scope_kind": "user"}),
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.raw);
    state_of(r.body["authorize_url"].as_str().unwrap())
}

async fn connections(api: &Api, token: &str) -> Vec<Value> {
    api.get(token, LIST).await.body.as_array().unwrap().clone()
}

#[tokio::test]
async fn connect_answers_202_with_authorize_url_for_oauth_and_200_for_others() {
    let w = World::with_oauth().await;
    let api = Api::new(&w);
    let r = api
        .post(
            MEMBER_STEP,
            CONNECT,
            json!({"provider": "oauthy", "scope_kind": "user"}),
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.raw);
    assert!(
        r.body["authorize_url"]
            .as_str()
            .unwrap()
            .starts_with("https://oauth.example/authorize?state=")
    );
    assert!(r.body["expires_at"].is_string());
    assert!(r.raw.find("code_challenge_method=S256").is_some());
    let audit: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'integrations.oauth_start' AND outcome = 'success'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(audit, 1);

    // Other providers keep 200 with the connection.
    let r = api
        .post(
            ADMIN_STEP,
            CONNECT,
            json!({"provider": "fake", "scope_kind": "org",
                   "config": {"account_id": "a1"}, "secrets": {"token": "t"}}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.body["provider"], "fake");
}

#[tokio::test]
async fn connect_on_oauth_provider_refuses_config_and_secrets() {
    let w = World::with_oauth().await;
    let api = Api::new(&w);
    for extra in [
        json!({"config": {"x": 1}}),
        json!({"secrets": {"token": "t"}}),
    ] {
        let mut body = json!({"provider": "oauthy", "scope_kind": "user"});
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let r = api.post(MEMBER_STEP, CONNECT, body).await;
        assert_eq!(r.status, 422, "{}", r.raw);
        assert_eq!(r.body["reason"], "invalid_config", "{}", r.raw);
        assert!(!r.raw.contains("\"t\""));
    }
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM integrations.oauth_state")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn connect_on_oauth_provider_needs_step_up_and_a_human() {
    let w = World::with_oauth().await;
    let api = Api::new(&w);
    let body = json!({"provider": "oauthy", "scope_kind": "user"});
    let r = api.post(MEMBER_OLD, CONNECT, body.clone()).await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(r.body["code"], "step_up_required", "{}", r.raw);
    for token in [GUEST, AGENT] {
        let r = api.post(token, CONNECT, body.clone()).await;
        assert_eq!(r.status, 403, "{token}: {}", r.raw);
    }
    // A member cannot start an organization connection.
    let r = api
        .post(
            MEMBER_STEP,
            CONNECT,
            json!({"provider": "oauthorg", "scope_kind": "org"}),
        )
        .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM integrations.oauth_state")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0, "nothing is stored by a refused start");
}

#[tokio::test]
async fn provider_not_configured_is_409_with_reason() {
    let w = World::with_oauth().await;
    let api = Api::with_svc(&w, w.restart_unbound(support::config_with_key()));
    let r = api
        .post(
            MEMBER_STEP,
            CONNECT,
            json!({"provider": "oauthy", "scope_kind": "user"}),
        )
        .await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.body["reason"], "provider_not_configured", "{}", r.raw);
}

#[tokio::test]
async fn reconnect_of_an_oauth_connection_answers_202() {
    let w = World::with_oauth().await;
    let api = Api::new(&w);
    let tom = w.member();
    let state = begin(&api).await;
    let c = w
        .svc
        .oauth_complete(
            &tom,
            CallbackParams {
                state: Some(state),
                code: Some("c".to_owned()),
                error: None,
            },
        )
        .await
        .unwrap();
    let uri = format!("{LIST}/{}:connect", c.id.as_uuid());
    let r = api.post(MEMBER_STEP, &uri, json!({})).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    assert!(r.body["authorize_url"].is_string());
    let target: Option<Uuid> =
        sqlx::query_scalar("SELECT connection_id FROM integrations.oauth_state")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(target, Some(c.id.as_uuid()));
    // Secrets are refused; so is a stale sign-in.
    let r = api
        .post(MEMBER_STEP, &uri, json!({"secrets": {"token": "t"}}))
        .await;
    assert_eq!(r.status, 422, "{}", r.raw);
    assert_eq!(r.body["reason"], "invalid_config");
    let r = api.post(MEMBER_OLD, &uri, json!({})).await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(r.body["code"], "step_up_required");
}

#[tokio::test]
async fn callback_redirects_to_settings_on_success() {
    let w = World::with_oauth().await;
    let api = Api::new(&w);
    let state = begin(&api).await;
    // Unknown members (scope, authuser, prompt, hd) are ignored.
    let r = api
        .get(
            MEMBER_STEP,
            &format!("{CALLBACK}?state={state}&code=code-1&scope=openid&authuser=0&prompt=consent&hd=x.example"),
        )
        .await;
    assert_eq!(r.status, 303, "{}", r.raw);
    let list = connections(&api, MEMBER_STEP).await;
    assert_eq!(list.len(), 1);
    let id = list[0]["id"].as_str().unwrap();
    assert_eq!(
        r.location.as_deref(),
        Some(
            format!("/settings/connections?oauth=connected&provider=oauthy&connection={id}")
                .as_str()
        )
    );
    let audit: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'integrations.oauth_callback' AND outcome = 'success'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(audit, 1);
}

#[tokio::test]
async fn a_pending_person_lands_on_the_welcome_page_with_the_same_parameters() {
    let w = World::with_oauth().await;
    let api = Api::new(&w);
    let r = api
        .post(
            PENDING,
            CONNECT,
            json!({"provider": "oauthy", "scope_kind": "user"}),
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let state = state_of(r.body["authorize_url"].as_str().unwrap());
    let r = api
        .get(PENDING, &format!("{CALLBACK}?state={state}&code=code-1"))
        .await;
    assert_eq!(r.status, 303, "{}", r.raw);
    let list = connections(&api, PENDING).await;
    let id = list[0]["id"].as_str().unwrap();
    assert_eq!(
        r.location.as_deref(),
        Some(format!("/welcome?oauth=connected&provider=oauthy&connection={id}").as_str())
    );
    // A failure goes to the same page, with its reason.
    let r = api
        .get(PENDING, &format!("{CALLBACK}?state=nope&code=c"))
        .await;
    assert_eq!(r.status, 303);
    assert_eq!(
        r.location.as_deref(),
        Some("/welcome?oauth=failed&reason=state_invalid")
    );
}

#[tokio::test]
async fn callback_redirects_with_a_reason_for_every_failure() {
    let w = World::with_oauth().await;
    let api = Api::new(&w);
    let oauth = w.connectors.oauth.state();
    let failed = |reason: &str, provider: Option<&str>| {
        let mut s = format!("/settings/connections?oauth=failed&reason={reason}");
        if let Some(p) = provider {
            s.push_str(&format!("&provider={p}"));
        }
        s
    };

    // Unknown state: no provider known.
    let r = api
        .get(MEMBER_STEP, &format!("{CALLBACK}?state=nope&code=c"))
        .await;
    assert_eq!(r.status, 303);
    assert_eq!(
        r.location.as_deref(),
        Some(failed("state_invalid", None).as_str())
    );
    let r = api.get(MEMBER_STEP, CALLBACK).await;
    assert_eq!(r.status, 303);
    assert_eq!(
        r.location.as_deref(),
        Some(failed("state_invalid", None).as_str())
    );

    // Expired.
    let state = begin(&api).await;
    w.advance(601);
    let r = api
        .get(MEMBER_STEP, &format!("{CALLBACK}?state={state}&code=c"))
        .await;
    assert_eq!(
        r.location.as_deref(),
        Some(failed("state_expired", Some("oauthy")).as_str())
    );

    // Another person's state.
    let state = begin(&api).await;
    let r = api
        .get(ADMIN_STEP, &format!("{CALLBACK}?state={state}&code=c"))
        .await;
    assert_eq!(
        r.location.as_deref(),
        Some(failed("wrong_user", Some("oauthy")).as_str())
    );

    // Denied; an error with a description is not echoed; no code.
    let state = begin(&api).await;
    let r = api
        .get(
            MEMBER_STEP,
            &format!("{CALLBACK}?state={state}&error=access_denied"),
        )
        .await;
    assert_eq!(
        r.location.as_deref(),
        Some(failed("access_denied", Some("oauthy")).as_str())
    );
    let state = begin(&api).await;
    let r = api
        .get(
            MEMBER_STEP,
            &format!(
                "{CALLBACK}?state={state}&error=server_error&error_description=secret%20detail"
            ),
        )
        .await;
    assert_eq!(
        r.location.as_deref(),
        Some(failed("oauth_failed", Some("oauthy")).as_str())
    );
    assert!(!r.location.unwrap().contains("secret"));
    let state = begin(&api).await;
    let r = api
        .get(MEMBER_STEP, &format!("{CALLBACK}?state={state}"))
        .await;
    assert_eq!(
        r.location.as_deref(),
        Some(failed("oauth_failed", Some("oauthy")).as_str())
    );

    // Provider answers.
    oauth.script(Err(ConnectorError::InvalidGrant("no".to_owned())));
    let state = begin(&api).await;
    let r = api
        .get(MEMBER_STEP, &format!("{CALLBACK}?state={state}&code=c"))
        .await;
    assert_eq!(
        r.location.as_deref(),
        Some(failed("provider_rejected", Some("oauthy")).as_str())
    );
    oauth.script(Err(ConnectorError::Transient("503".to_owned())));
    let state = begin(&api).await;
    let r = api
        .get(MEMBER_STEP, &format!("{CALLBACK}?state={state}&code=c"))
        .await;
    assert_eq!(
        r.location.as_deref(),
        Some(failed("provider_unavailable", Some("oauthy")).as_str())
    );
    oauth.script(Ok(stub_tokens("a", Some("r"), &["openid"])));
    let state = begin(&api).await;
    let r = api
        .get(MEMBER_STEP, &format!("{CALLBACK}?state={state}&code=c"))
        .await;
    assert_eq!(
        r.location.as_deref(),
        Some(failed("scope_missing", Some("oauthy")).as_str())
    );

    // A reconnect with another account.
    let state = begin(&api).await;
    let r = api
        .get(MEMBER_STEP, &format!("{CALLBACK}?state={state}&code=c"))
        .await;
    assert!(
        r.location
            .unwrap()
            .starts_with("/settings/connections?oauth=connected")
    );
    let id = connections(&api, MEMBER_STEP).await[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let r = api
        .post(MEMBER_STEP, &format!("{LIST}/{id}:connect"), json!({}))
        .await;
    let state = state_of(r.body["authorize_url"].as_str().unwrap());
    oauth.set_account("acc-other", "acct-2");
    oauth.script(Ok(stub_tokens(
        "acc-other",
        Some("r2"),
        &["openid", STUB_REQUIRED_SCOPE],
    )));
    let r = api
        .get(MEMBER_STEP, &format!("{CALLBACK}?state={state}&code=c"))
        .await;
    assert_eq!(
        r.location.as_deref(),
        Some(failed("account_mismatch", Some("oauthy")).as_str())
    );
}

#[tokio::test]
async fn org_flows_return_to_the_admin_screen() {
    let w = World::with_oauth().await;
    let api = Api::new(&w);
    let state = begin_org(&api).await;
    let r = api
        .get(
            ADMIN_STEP,
            &format!("{CALLBACK}?state={state}&error=access_denied"),
        )
        .await;
    assert_eq!(
        r.location.as_deref(),
        Some("/admin/integrations?oauth=failed&reason=access_denied&provider=oauthorg")
    );
    let state = begin_org(&api).await;
    let r = api
        .get(ADMIN_STEP, &format!("{CALLBACK}?state={state}&code=c"))
        .await;
    assert_eq!(r.status, 303);
    let list = connections(&api, ADMIN_STEP).await;
    let id = list[0]["id"].as_str().unwrap();
    assert_eq!(
        r.location.as_deref(),
        Some(
            format!("/admin/integrations?oauth=connected&provider=oauthorg&connection={id}")
                .as_str()
        )
    );
}

/// Move's DigitalOcean sign-in (ADR-0130 finding 2): Settings → Move Wrapt sends `return_to`
/// `/settings/move`, the setup wizard's step sends `/setup`; both start, and the callback brings
/// the person back there. A stub stands in for the DigitalOcean connector under its id.
#[tokio::test]
async fn a_digitalocean_connect_from_move_returns_to_move_or_the_setup_wizard() {
    let w = World::with_extra(vec![OauthStub::new(
        "digitalocean",
        &[ScopeKind::Org, ScopeKind::User],
    )])
    .await;
    w.svc
        .bind_oauth_redirect(support::REDIRECT.parse().unwrap());
    let api = Api::new(&w);
    for (token, scope, return_to) in [
        (ADMIN_STEP, "org", "/settings/move"),
        (MEMBER_STEP, "user", "/settings/move"),
        (ADMIN_STEP, "org", "/setup"),
    ] {
        let r = api
            .post(
                token,
                CONNECT,
                json!({"provider": "digitalocean", "scope_kind": scope, "return_to": return_to}),
            )
            .await;
        assert_eq!(r.status, 202, "{return_to}: {}", r.raw);
        let state = state_of(r.body["authorize_url"].as_str().unwrap());
        let r = api
            .get(token, &format!("{CALLBACK}?state={state}&code=c"))
            .await;
        assert_eq!(r.status, 303, "{}", r.raw);
        let location = r.location.unwrap();
        assert!(
            location.starts_with(&format!(
                "{return_to}?oauth=connected&provider=digitalocean&connection="
            )),
            "{location}"
        );
    }
    for bad in ["/setupx", "/settings/movex", "/setup//evil.example"] {
        let r = api
            .post(
                ADMIN_STEP,
                CONNECT,
                json!({"provider": "digitalocean", "scope_kind": "org", "return_to": bad}),
            )
            .await;
        assert_eq!(r.status, 422, "{bad}: {}", r.raw);
        assert_eq!(r.body["reason"], "return_to_invalid", "{bad}: {}", r.raw);
    }
}

/// A consent that fails once its state is known and checked (live, the caller's own, a scope they
/// may connect) returns to the screen it started from, with the reason, as a success does: Move
/// and the setup wizard read `?oauth=failed&provider=digitalocean` on their own page (the
/// follow-up of #611). A state that cannot be trusted (unknown, expired, another person's) keeps
/// the scope's default screen.
#[tokio::test]
async fn a_failed_consent_returns_to_its_return_to_unless_the_state_is_untrusted() {
    let digitalocean = OauthStub::new("digitalocean", &[ScopeKind::Org, ScopeKind::User]);
    let w = World::with_extra(vec![digitalocean.clone()]).await;
    w.svc
        .bind_oauth_redirect(support::REDIRECT.parse().unwrap());
    let api = Api::new(&w);
    let start = |token: &'static str, scope: &'static str, return_to: &'static str| {
        let api = &api;
        async move {
            let r = api
                .post(
                    token,
                    CONNECT,
                    json!({"provider": "digitalocean", "scope_kind": scope, "return_to": return_to}),
                )
                .await;
            assert_eq!(r.status, 202, "{return_to}: {}", r.raw);
            state_of(r.body["authorize_url"].as_str().unwrap())
        }
    };
    let callback = |state: &str, rest: &str| format!("{CALLBACK}?state={state}{rest}");

    // The person says no at the provider: back to Move, the wizard, or the runners screen, with
    // its own query and fragment kept.
    for (token, scope, return_to, expected) in [
        (
            MEMBER_STEP,
            "user",
            "/settings/move",
            "/settings/move?oauth=failed&reason=access_denied&provider=digitalocean",
        ),
        (
            ADMIN_STEP,
            "org",
            "/settings/move",
            "/settings/move?oauth=failed&reason=access_denied&provider=digitalocean",
        ),
        (
            ADMIN_STEP,
            "org",
            "/setup",
            "/setup?oauth=failed&reason=access_denied&provider=digitalocean",
        ),
        (
            ADMIN_STEP,
            "org",
            "/admin/runners?tab=cloud#do",
            "/admin/runners?tab=cloud&oauth=failed&reason=access_denied&provider=digitalocean#do",
        ),
    ] {
        let state = start(token, scope, return_to).await;
        let r = api
            .get(token, &callback(&state, "&error=access_denied"))
            .await;
        assert_eq!(r.status, 303, "{return_to}: {}", r.raw);
        assert_eq!(r.location.as_deref(), Some(expected), "{return_to}");
    }

    // Every other failure past the state checks goes there too.
    let state = start(MEMBER_STEP, "user", "/settings/move").await;
    let r = api
        .get(MEMBER_STEP, &callback(&state, "&error=server_error"))
        .await;
    assert_eq!(
        r.location.as_deref(),
        Some("/settings/move?oauth=failed&reason=oauth_failed&provider=digitalocean")
    );
    let state = start(MEMBER_STEP, "user", "/settings/move").await;
    let r = api.get(MEMBER_STEP, &callback(&state, "")).await;
    assert_eq!(
        r.location.as_deref(),
        Some("/settings/move?oauth=failed&reason=oauth_failed&provider=digitalocean")
    );
    digitalocean
        .state()
        .script(Err(ConnectorError::InvalidGrant("no".to_owned())));
    let state = start(ADMIN_STEP, "org", "/setup").await;
    let r = api.get(ADMIN_STEP, &callback(&state, "&code=c")).await;
    assert_eq!(
        r.location.as_deref(),
        Some("/setup?oauth=failed&reason=provider_rejected&provider=digitalocean")
    );
    digitalocean
        .state()
        .script(Ok(stub_tokens("a", Some("r"), &["openid"])));
    let state = start(ADMIN_STEP, "org", "/setup").await;
    let r = api.get(ADMIN_STEP, &callback(&state, "&code=c")).await;
    assert_eq!(
        r.location.as_deref(),
        Some("/setup?oauth=failed&reason=scope_missing&provider=digitalocean")
    );

    // Untrusted states keep the default screen, whatever `return_to` they were started with.
    let state = start(MEMBER_STEP, "user", "/settings/move").await;
    w.advance(601);
    let r = api
        .get(MEMBER_STEP, &callback(&state, "&error=access_denied"))
        .await;
    assert_eq!(
        r.location.as_deref(),
        Some("/settings/connections?oauth=failed&reason=state_expired&provider=digitalocean")
    );
    // Tom's state used by Maya: `wrong_user` goes to the default screen of the state's scope.
    let state = start(MEMBER_STEP, "user", "/settings/move").await;
    let r = api
        .get(ADMIN_STEP, &callback(&state, "&error=access_denied"))
        .await;
    assert_eq!(
        r.location.as_deref(),
        Some("/settings/connections?oauth=failed&reason=wrong_user&provider=digitalocean")
    );
    for uri in [
        callback("never-issued", "&error=access_denied"),
        format!("{CALLBACK}?error=access_denied"),
    ] {
        let r = api.get(MEMBER_STEP, &uri).await;
        assert_eq!(
            r.location.as_deref(),
            Some("/settings/connections?oauth=failed&reason=state_invalid"),
            "{uri}"
        );
    }
}

/// The callback checks the stored `return_to` against the allow-list again before it follows it,
/// for a success and a failure: a path that does not pass (here written into the state row
/// directly, as a screen taken off the list while the state was pending would be) is dropped and
/// the default screen applies.
#[tokio::test]
async fn a_stored_return_to_off_the_allow_list_is_not_followed() {
    let w = World::with_oauth().await;
    let api = Api::new(&w);
    for (rest, outcome) in [
        ("&error=access_denied", "oauth=failed&reason=access_denied"),
        ("&code=c", "oauth=connected"),
    ] {
        let r = api
            .post(
                MEMBER_STEP,
                CONNECT,
                json!({"provider": "oauthy", "scope_kind": "user", "return_to": "/settings/move"}),
            )
            .await;
        assert_eq!(r.status, 202, "{}", r.raw);
        let state = state_of(r.body["authorize_url"].as_str().unwrap());
        sqlx::query("UPDATE integrations.oauth_state SET return_to = '/settings/elsewhere'")
            .execute(w.test.admin())
            .await
            .unwrap();
        let r = api
            .get(MEMBER_STEP, &format!("{CALLBACK}?state={state}{rest}"))
            .await;
        assert_eq!(r.status, 303, "{}", r.raw);
        let location = r.location.unwrap();
        assert!(
            location.starts_with(&format!("/settings/connections?{outcome}")),
            "{location}"
        );
    }
}

#[tokio::test]
async fn callback_needs_a_session_and_a_human() {
    let w = World::with_oauth().await;
    let api = Api::new(&w);
    let state = begin(&api).await;
    let uri = format!("{CALLBACK}?state={state}&code=c");
    assert_eq!(api.get("nobody", &uri).await.status, 401);
    for token in [GUEST, AGENT] {
        assert_eq!(api.get(token, &uri).await.status, 403, "{token}");
    }
    // The refused calls left the state alone.
    let r = api.get(MEMBER_STEP, &uri).await;
    assert_eq!(r.status, 303);
    assert!(r.location.unwrap().contains("oauth=connected"));
}

async fn begin_org(api: &Api) -> String {
    let r = api
        .post(
            ADMIN_STEP,
            CONNECT,
            json!({"provider": "oauthorg", "scope_kind": "org"}),
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.raw);
    state_of(r.body["authorize_url"].as_str().unwrap())
}
