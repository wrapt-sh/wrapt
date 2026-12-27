//! The per-person "Connect GitHub" flow through the composed app and a mock GitHub (OB3):
//! OAuth for identity only, no stored credential, the token revoked after the connect, the
//! first-run gate (ADR-0109) and `GithubApi::users_by_login`. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::collections::BTreeMap;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::integrations::{Api, Github, Session, borrowed, master_key};
use support::{MAYA, TOM, TestApp, body_text, pending_user, send};
use wiremock::matchers::{basic_auth, body_string_contains, header as header_is, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use wrapt_core::Ctx;
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::sdk::CredentialKind;

const CATALOG: &str = "/api/v1/integrations/catalog";
const LIST: &str = "/api/v1/integrations/connections";
const CONNECT: &str = "/api/v1/integrations/connections:connect";
const ITEM_CONNECT: &str = "/api/v1/integrations/connections/{id}:connect";
const ITEM_DISCONNECT: &str = "/api/v1/integrations/connections/{id}:disconnect";
const CLIENT_ID: &str = "Iv1.example-client";
const CLIENT_SECRET: &str = "client-secret-example";

struct World {
    api: Api,
    gh: Github,
}

/// Registers the two codes `code-a`/`code-b` (tokens `ghu_a`/`ghu_b`) and the accounts behind
/// them (`mo-example` 101, `lee-example` 202).
async fn mock_accounts(server: &MockServer) {
    for (code, token, id, login) in [
        ("code-a", "ghu_a", 101, "mo-example"),
        ("code-b", "ghu_b", 202, "lee-example"),
    ] {
        Mock::given(method("POST"))
            .and(path("/login/oauth/access_token"))
            .and(body_string_contains(format!("code={code}")))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    json!({"access_token": token, "token_type": "bearer", "scope": ""}),
                ),
            )
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/user"))
            .and(header_is(
                "authorization",
                format!("Bearer {token}").as_str(),
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"id": id, "login": login})),
            )
            .mount(server)
            .await;
    }
    Mock::given(method("DELETE"))
        .and(path(format!("/applications/{CLIENT_ID}/token")))
        .and(basic_auth(CLIENT_ID, CLIENT_SECRET))
        .respond_with(ResponseTemplate::new(204))
        .mount(server)
        .await;
}

fn settings(gh: &Github, with_client: bool) -> Vec<(String, String)> {
    let mut out = gh.settings(&master_key());
    if with_client {
        let pair = |k: &str, v: &str| (k.to_owned(), v.to_owned());
        out.push(pair("WRAPT__INTEGRATIONS__GITHUB__CLIENT_ID", CLIENT_ID));
        out.push(pair(
            "WRAPT__INTEGRATIONS__GITHUB__CLIENT_SECRET",
            CLIENT_SECRET,
        ));
        out.push(pair(
            "WRAPT__INTEGRATIONS__GITHUB__OAUTH_BASE_URL",
            &gh.server.uri(),
        ));
    }
    out
}

async fn world() -> World {
    let gh = Github::start().await;
    mock_accounts(&gh.server).await;
    let api = Api::new(&borrowed(&settings(&gh, true))).await;
    World { api, gh }
}

async fn navigate(api: &Api, who: &Session, uri: &str) -> (u16, Option<String>, String) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header(header::COOKIE, &who.cookie)
        .body(Body::empty())
        .unwrap();
    let res = send(&api.app, req, None).await;
    let status = res.status().as_u16();
    let location = res
        .headers()
        .get(header::LOCATION)
        .map(|v| v.to_str().unwrap().to_owned());
    (status, location, body_text(res).await)
}

fn query_of(location: &str) -> BTreeMap<String, String> {
    url::Url::parse(&format!("http://app.example{location}"))
        .unwrap()
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// Starts a connect (`connection` set: the reconnect of it), plays GitHub's consent with `code`
/// and returns the callback path and query the browser would load.
async fn start(api: &Api, who: &Session, connection: Option<&str>, code: &str) -> String {
    let started = match connection {
        None => {
            api.check(
                Some(who),
                "POST",
                CONNECT,
                CONNECT,
                Some(&json!({"provider": "github_user", "scope_kind": "user"})),
                202,
            )
            .await
        }
        Some(id) => {
            api.check(
                Some(who),
                "POST",
                ITEM_CONNECT,
                &format!("{LIST}/{id}:connect"),
                Some(&json!({})),
                202,
            )
            .await
        }
    };
    let authorize = url::Url::parse(started["authorize_url"].as_str().unwrap()).unwrap();
    assert_eq!(authorize.path(), "/login/oauth/authorize");
    let q: BTreeMap<_, _> = authorize.query_pairs().into_owned().collect();
    assert_eq!(q["client_id"], CLIENT_ID);
    assert_eq!(q["code_challenge_method"], "S256");
    let redirect = url::Url::parse(&q["redirect_uri"]).unwrap();
    format!(
        "{}?code={code}&state={}",
        redirect.path(),
        url::form_urlencoded::byte_serialize(q["state"].as_bytes()).collect::<String>()
    )
}

/// Connects `code`'s account as `who`; the callback's redirect location.
async fn connect(api: &Api, who: &Session, code: &str) -> String {
    let callback = start(api, who, None, code).await;
    let (status, location, body) = navigate(api, who, &callback).await;
    assert_eq!(status, 303, "{body}");
    location.unwrap()
}

async fn connections_of(api: &Api, who: &Session) -> Vec<Value> {
    api.check(Some(who), "GET", LIST, LIST, None, 200)
        .await
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["provider"] == "github_user")
        .cloned()
        .collect()
}

/// Whether the connection holds a stored credential of any OAuth kind.
async fn holds_credentials(t: &TestApp, id: &str) -> bool {
    let svc = &t.app.platform.integrations;
    let cx = svc.system_cx();
    let mut tx = wrapt_db::Tx::begin(svc.db(), wrapt_integrations::SCHEMA, &cx)
        .await
        .unwrap();
    let mut any = false;
    for kind in [CredentialKind::Oauth, CredentialKind::OauthRefresh] {
        any |= svc
            .credentials()
            .newest_active(
                &mut tx,
                ConnectionId::from_uuid(id.parse().unwrap()),
                kind,
                "test",
            )
            .await
            .unwrap()
            .is_some();
    }
    tx.rollback().await.unwrap();
    any
}

async fn revoked_tokens(gh: &Github) -> Vec<String> {
    gh.server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == "DELETE")
        .map(|r| {
            serde_json::from_slice::<Value>(&r.body).unwrap()["access_token"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

async fn catalog_entry(api: &Api, who: &Session) -> Value {
    api.check(Some(who), "GET", CATALOG, CATALOG, None, 200)
        .await
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "github_user")
        .expect("github_user is always in the catalogue")
        .clone()
}

#[tokio::test]
async fn the_catalogue_lists_github_user_configured_only_with_client_values() {
    let w = world().await;
    let entry = catalog_entry(&w.api, &w.api.tom).await;
    assert_eq!(entry["configured"], true);
    assert_eq!(entry["name"], "GitHub account");
    assert_eq!(entry["scope_kinds"], json!(["user"]));
    assert!(!entry.to_string().contains(CLIENT_SECRET));

    // The App without client values: listed, not configured, and connecting says so.
    let gh = Github::start().await;
    let bare = Api::new(&borrowed(&settings(&gh, false))).await;
    assert_eq!(catalog_entry(&bare, &bare.tom).await["configured"], false);
    let refused = bare
        .call(
            Some(&bare.tom),
            "POST",
            CONNECT,
            Some(&json!({"provider": "github_user", "scope_kind": "user"})),
        )
        .await;
    assert_eq!(refused.0, 409, "{}", refused.2);

    // Client values the connector cannot use (not an http URL): the catalogue agrees it is off.
    let mut broken = settings(&gh, true);
    broken.retain(|(k, _)| !k.ends_with("OAUTH_BASE_URL"));
    broken.push((
        "WRAPT__INTEGRATIONS__GITHUB__OAUTH_BASE_URL".to_owned(),
        "ftp://github.example".to_owned(),
    ));
    let api = Api::new(&borrowed(&broken)).await;
    assert_eq!(catalog_entry(&api, &api.tom).await["configured"], false);
}

#[tokio::test]
async fn a_member_connects_with_no_stored_credential_and_the_token_is_revoked() {
    let w = world().await;
    let api = &w.api;
    let location = connect(api, &api.tom, "code-a").await;
    let q = query_of(&location);
    assert!(location.starts_with("/settings/connections?"), "{location}");
    assert_eq!(q["oauth"], "connected", "{location}");
    assert_eq!(q["provider"], "github_user");
    let id = q["connection"].clone();

    let mine = connections_of(api, &api.tom).await;
    assert_eq!(mine.len(), 1, "{mine:?}");
    assert_eq!(mine[0]["status"], "active");
    assert_eq!(mine[0]["scope_kind"], "user");
    assert_eq!(mine[0]["display_name"], "mo-example");
    assert_eq!(mine[0]["id"], id);
    assert!(!mine[0].to_string().contains("ghu_a"));
    assert!(!holds_credentials(&api.t, &id).await);
    assert_eq!(revoked_tokens(&w.gh).await, vec!["ghu_a".to_owned()]);

    // `GithubApi::users_by_login` maps the login (any case) to Tom, and nobody else.
    let cx = Ctx::system("tasks", api.t.clock.clone());
    let map = api
        .t
        .app
        .platform
        .github_api()
        .users_by_login(&cx, &["MO-Example".to_owned(), "lee-example".to_owned()])
        .await
        .unwrap();
    assert_eq!(map.len(), 1, "{map:?}");
    assert_eq!(map["mo-example"], TOM.as_uuid());
}

#[tokio::test]
async fn disconnect_then_reconnect_and_nobody_else_sees_or_disconnects_it() {
    let w = world().await;
    let api = &w.api;
    let id = query_of(&connect(api, &api.tom, "code-a").await)["connection"].clone();

    // An admin sees every user connection but changes none of them; once the admin is gated
    // again (narrowed to their own connections) they do not even see it.
    assert_eq!(connections_of(api, &api.maya).await.len(), 1);
    let uri = format!("{LIST}/{id}:disconnect");
    let refused = api
        .call(Some(&api.maya), "POST", &uri, Some(&json!({})))
        .await;
    assert!(
        refused.0 == 403 || refused.0 == 404,
        "{} {}",
        refused.0,
        refused.2
    );
    assert_eq!(connections_of(api, &api.tom).await.len(), 1);
    pending_user(&api.t, MAYA).await;
    assert!(connections_of(api, &api.maya).await.is_empty());
    let refused = api
        .call(Some(&api.maya), "POST", &uri, Some(&json!({})))
        .await;
    assert!(
        refused.0 == 403 || refused.0 == 404,
        "{} {}",
        refused.0,
        refused.2
    );

    // Tom disconnects: nothing to revoke at GitHub beyond the connect-time call.
    api.check(
        Some(&api.tom),
        "POST",
        ITEM_DISCONNECT,
        &uri,
        Some(&json!({})),
        200,
    )
    .await;
    let after = connections_of(api, &api.tom).await;
    assert!(
        after.iter().all(|c| c["status"] != "active"),
        "no active connection is left: {after:?}"
    );
    let map = api
        .t
        .app
        .platform
        .github_api()
        .users_by_login(
            &Ctx::system("tasks", api.t.clock.clone()),
            &["mo-example".to_owned()],
        )
        .await
        .unwrap();
    assert!(map.is_empty());

    // He connects again.
    let q = query_of(&connect(api, &api.tom, "code-a").await);
    assert_eq!(q["oauth"], "connected");
    let active: Vec<_> = connections_of(api, &api.tom)
        .await
        .into_iter()
        .filter(|c| c["status"] == "active")
        .collect();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0]["display_name"], "mo-example");
}

#[tokio::test]
async fn a_different_github_account_on_reconnect_is_account_mismatch() {
    let w = world().await;
    let api = &w.api;
    let id = query_of(&connect(api, &api.tom, "code-a").await)["connection"].clone();
    let callback = start(api, &api.tom, Some(&id), "code-b").await;
    let (status, location, body) = navigate(api, &api.tom, &callback).await;
    assert_eq!(status, 303, "{body}");
    let q = query_of(&location.unwrap());
    assert_eq!(q["oauth"], "failed");
    assert_eq!(q["reason"], "account_mismatch");
    let mine = connections_of(api, &api.tom).await;
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0]["display_name"], "mo-example");
}

#[tokio::test]
async fn a_pending_member_and_a_pending_admin_complete_the_flow_and_land_on_welcome() {
    let w = world().await;
    let api = &w.api;
    for (who, user, code, login) in [
        (&api.tom, TOM, "code-a", "mo-example"),
        (&api.maya, MAYA, "code-b", "lee-example"),
    ] {
        pending_user(&api.t, user).await;
        let location = connect(api, who, code).await;
        assert!(location.starts_with("/welcome?"), "{location}");
        let q = query_of(&location);
        assert_eq!(q["oauth"], "connected", "{location}");
        assert_eq!(q["provider"], "github_user");
        let mine = connections_of(api, who).await;
        assert_eq!(mine.len(), 1, "{mine:?}");
        assert_eq!(mine[0]["display_name"], login);
        // The gated person disconnects too.
        let uri = format!("{LIST}/{}:disconnect", q["connection"]);
        api.check(
            Some(who),
            "POST",
            ITEM_DISCONNECT,
            &uri,
            Some(&json!({})),
            200,
        )
        .await;
    }
}
