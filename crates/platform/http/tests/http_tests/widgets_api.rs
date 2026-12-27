//! T17: the fixture's `widgets` resource through the full layered stack (plan D16): the real
//! handlers, a real database with the link graph, the idempotency layer with
//! `WidgetReplayGuard`, and every JSON response validated against the generated document.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Request, header};
use serde_json::{Value, json};
use support::graph::{QueryDb, Seed, user};
use support::spec::Spec;
use support::{ORIGIN, authenticated_as, authenticated_principal, send, wrapt_cx};
use uuid::Uuid;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::auth::{Authenticated, SESSION_COOKIE};
use wrapt_core::id::GrantId;
use wrapt_core::principal::{DataClass, DataClassSet, Principal, PrincipalKind, Role};
use wrapt_core::refs::Ref;
use wrapt_core::time::Clock;
use wrapt_fixture_widgets::http::{WidgetReplayGuard, WidgetsHttp, api};
use wrapt_http::idempotency::ReplayGuard;
use wrapt_http::ratelimit::{RateLimitConfig, RateQuota};
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpApp, HttpConfig, HttpContext, openapi, problems};
use wrapt_testkit::manual_clock;

const WIDGETS: &str = "/api/v1/widgets";
const ONE: &str = "/api/v1/widgets/{key}";
const ARCHIVE: &str = "/api/v1/widgets/{key}:archive";
const QUERY: &str = "/api/v1/widgets:query";

// --- callers ---------------------------------------------------------------------------------

fn who(actor: &Actor, kind: PrincipalKind) -> Authenticated {
    authenticated_as(actor, kind, "fp-fictional")
}

fn person(n: u128) -> Actor {
    Actor::User { user_id: user(n) }
}

fn agent_for(n: u128) -> Actor {
    Actor::Agent {
        user_id: user(n),
        agent: AgentInfo {
            kind: AgentKind::Thread,
            reference: "TH-1".parse::<Ref>().unwrap(),
            grant_id: GrantId::new(),
            provider: "claude_code".to_owned(),
        },
    }
}

/// What the app answered, with the body parsed when there is one.
struct Reply {
    status: u16,
    headers: HeaderMap,
    body: Value,
}

impl Reply {
    fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .unwrap_or_else(|| panic!("no {name} header"))
            .to_str()
            .unwrap()
    }

    fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or("")
    }
}

struct Fx {
    app: HttpApp,
    db: QueryDb,
    spec: Spec,
}

async fn fx() -> Fx {
    fx_with(HttpConfig::new(ORIGIN)).await
}

async fn fx_with(config: HttpConfig) -> Fx {
    let db = QueryDb::new().await;
    let clock: Arc<dyn Clock> = manual_clock();
    let state = WidgetsHttp::new(db.test.db().clone(), db.graph.clone(), clock);
    let guard: Arc<dyn ReplayGuard> = Arc::new(WidgetReplayGuard::new(state.clone()));

    let parts = api().with_state(state).split().unwrap();
    let doc = openapi::finish(parts.openapi);
    let spec = Spec::new(&doc);
    let router = parts
        .router
        .merge(problems::router())
        .merge(openapi::spec_route(doc));

    let auth = StaticAuthenticator::new()
        .with_token("tok-ann", who(&person(1), PrincipalKind::Pat))
        .with_token("tok-bob", who(&person(2), PrincipalKind::Pat))
        .with_token("tok-agent", who(&agent_for(1), PrincipalKind::Agent))
        .with_session("sess-ann", who(&person(1), PrincipalKind::Session))
        .with_token(
            "tok-ann-tasks",
            authenticated_principal(
                Principal::new(user(1), Role::Member, PrincipalKind::Pat)
                    .with_scopes(["tasks:read".parse().unwrap()].into_iter().collect()),
                "fp-fictional",
            ),
        )
        .with_token(
            "tok-ann-tasks-rw",
            authenticated_principal(
                Principal::new(user(1), Role::Member, PrincipalKind::Pat).with_scopes(
                    [
                        "tasks:read".parse().unwrap(),
                        "tasks:write".parse().unwrap(),
                    ]
                    .into_iter()
                    .collect(),
                ),
                "fp-fictional",
            ),
        )
        .with_session(
            "sess-guest",
            authenticated_principal(
                Principal::new(user(3), Role::Guest, PrincipalKind::Session),
                "fp-fictional",
            ),
        )
        .with_token(
            "tok-guest",
            authenticated_principal(
                Principal::new(user(3), Role::Guest, PrincipalKind::Pat),
                "fp-fictional",
            ),
        )
        .with_token(
            "tok-ann-crm",
            authenticated_principal(
                Principal::new(user(1), Role::Member, PrincipalKind::Pat)
                    .with_data_classes(DataClassSet::from_iter([DataClass::CrmPii])),
                "fp-fictional",
            ),
        );
    let handle = db.test.db().clone();
    let h = wrapt_cx(
        router,
        &parts.routes,
        config,
        auth,
        move |cx: HttpContext| cx.with_idempotency(handle, Some(guard)),
    );
    Fx {
        app: h.app,
        db,
        spec,
    }
}

impl Fx {
    /// Sends `req`; a JSON response is validated against the document for `method template`.
    async fn run(&self, template: &str, req: Request<Body>) -> Reply {
        let method = req.method().to_string();
        let res = send(&self.app, req).await;
        let status = res.status().as_u16();
        let headers = res.headers().clone();
        assert!(
            headers.contains_key("x-request-id"),
            "X-Request-Id on every response ({method} {template} {status})"
        );
        let bytes = support::body_bytes(res).await;
        let content_type = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let body = if bytes.is_empty() {
            Value::Null
        } else if content_type.starts_with("application/json")
            || content_type.starts_with("application/problem+json")
        {
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            let kind = if content_type.starts_with("application/problem") {
                "application/problem+json"
            } else {
                "application/json"
            };
            self.spec.check(&method, template, status, kind, &body);
            body
        } else {
            Value::String(String::from_utf8_lossy(&bytes).into_owned())
        };
        Reply {
            status,
            headers,
            body,
        }
    }

    /// A bearer-token request.
    async fn call(
        &self,
        token: &str,
        method: &str,
        template: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Reply {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        for (name, value) in headers {
            b = b.header(*name, *value);
        }
        let req = match body {
            Some(v) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&v).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        self.run(template, req).await
    }

    async fn get(&self, token: &str, uri: &str) -> Reply {
        let template = if uri.starts_with("/api/v1/widgets/") {
            ONE
        } else {
            WIDGETS
        };
        self.call(token, "GET", template, uri, &[], None).await
    }

    async fn create(&self, token: &str, body: Value) -> Reply {
        self.call(token, "POST", WIDGETS, WIDGETS, &[], Some(body))
            .await
    }

    async fn create_ok(&self, body: Value) -> Value {
        let r = self.create("tok-ann", body).await;
        assert_eq!(r.status, 201, "{}", r.body);
        r.body
    }

    async fn patch(&self, token: &str, key: &str, headers: &[(&str, &str)], body: Value) -> Reply {
        self.call(
            token,
            "PATCH",
            ONE,
            &format!("{WIDGETS}/{key}"),
            headers,
            Some(body),
        )
        .await
    }

    async fn archive(&self, token: &str, key: &str, headers: &[(&str, &str)]) -> Reply {
        self.call(
            token,
            "POST",
            ARCHIVE,
            &format!("{WIDGETS}/{key}:archive"),
            headers,
            None,
        )
        .await
    }

    async fn query(&self, body: Value) -> Reply {
        self.call("tok-ann", "POST", QUERY, QUERY, &[], Some(body))
            .await
    }

    async fn widget_rows(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM fx_widgets.widget")
            .fetch_one(self.db.test.admin())
            .await
            .unwrap()
    }

    async fn entity_rows(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM graph.entity")
            .fetch_one(self.db.test.admin())
            .await
            .unwrap()
    }

    async fn version_of(&self, key: &str) -> i64 {
        let number: i64 = key.trim_start_matches("WG-").parse().unwrap();
        sqlx::query_scalar("SELECT version FROM fx_widgets.widget WHERE number = $1")
            .bind(number)
            .fetch_one(self.db.test.admin())
            .await
            .unwrap()
    }

    /// Narrows a gadget's ACL to `principals` (the widget's ACL and the fingerprint stay).
    async fn restrict_gadget(&self, id: Uuid, principals: &[Uuid]) {
        sqlx::query(
            "UPDATE graph.entity SET visibility = 'restricted', acl_principals = $2 \
             WHERE id = $1",
        )
        .bind(id)
        .bind(principals)
        .execute(self.db.test.admin())
        .await
        .unwrap();
    }

    /// Widens a gadget's ACL back to the whole organization.
    async fn widen_gadget(&self, id: Uuid) {
        sqlx::query(
            "UPDATE graph.entity SET visibility = 'org', acl_principals = '{}' WHERE id = $1",
        )
        .bind(id)
        .execute(self.db.test.admin())
        .await
        .unwrap();
    }

    /// Narrows a widget's ACL to `principals` (the caller's fingerprint is untouched).
    async fn restrict(&self, id: &str, principals: &[Uuid]) {
        sqlx::query(
            "UPDATE fx_widgets.widget SET visibility = 'restricted', acl_principals = $2 \
             WHERE id = $1::uuid",
        )
        .bind(id)
        .bind(principals)
        .execute(self.db.test.admin())
        .await
        .unwrap();
    }
}

fn title_of(items: &Value) -> Vec<String> {
    items
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["title"].as_str().unwrap().to_owned())
        .collect()
}

fn assert_no_content(reply: &Reply, words: &[&str]) {
    let text = reply.body.to_string();
    for word in words {
        assert!(!text.contains(word), "{word:?} leaked in {text}");
    }
    assert!(!reply.headers.contains_key(header::ETAG));
    assert!(!reply.headers.contains_key(header::LOCATION));
}

// --- the document ----------------------------------------------------------------------------

#[tokio::test]
async fn the_document_has_the_six_operations() {
    let f = fx().await;
    assert_eq!(
        f.spec.operation_ids(),
        [
            "widgets_archive",
            "widgets_create",
            "widgets_get",
            "widgets_list",
            "widgets_query",
            "widgets_update"
        ]
    );
    let paths = f.spec.document()["paths"].as_object().unwrap();
    for path in [WIDGETS, ONE, ARCHIVE, QUERY] {
        assert!(paths.contains_key(path), "{path}");
    }
    let create = &f.spec.document()["paths"][WIDGETS]["post"];
    let headers: Vec<&str> = create["parameters"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["in"] == "header")
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert!(headers.contains(&"Idempotency-Key"), "{headers:?}");
}

// --- create ----------------------------------------------------------------------------------

#[tokio::test]
async fn create_returns_201_with_location_and_etag() {
    let f = fx().await;
    let r = f
        .create(
            "tok-ann",
            json!({"title": "Brass hinge", "labels": ["hardware"], "priority": 2}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["key"], "WG-1");
    assert_eq!(r.body["version"], 1);
    assert_eq!(r.body["status"], "todo");
    assert_eq!(r.body["priority"], 2);
    assert_eq!(r.body["labels"], json!(["hardware"]));
    assert!(r.body["note"].is_null() && r.body["archived_at"].is_null());
    assert_eq!(r.header("location"), "/api/v1/widgets/WG-1");
    assert_eq!(r.header("etag"), "\"1\"");
    let second = f.create_ok(json!({"title": "Second"})).await;
    assert_eq!(second["key"], "WG-2");
}

#[tokio::test]
async fn create_with_an_unknown_field_is_400() {
    let f = fx().await;
    let r = f
        .create("tok-ann", json!({"title": "Brass hinge", "colour": "red"}))
        .await;
    assert_eq!(r.status, 400);
    assert_eq!(r.code(), "unknown_field");
    assert!(r.body["valid_fields"].as_array().unwrap().len() > 3);
    assert_eq!(f.widget_rows().await, 0);
}

#[tokio::test]
async fn create_validates_its_fields_with_422() {
    let f = fx().await;
    let long = "x".repeat(300);
    let many: Vec<String> = (0..21).map(|i| format!("l{i}")).collect();
    for (body, pointer) in [
        (json!({"title": long}), "/title"),
        (json!({"title": ""}), "/title"),
        (json!({"title": "ok", "labels": many}), "/labels"),
        (json!({"title": "ok", "priority": 9}), "/priority"),
        (json!({"title": "ok", "status": "blocked"}), "/status"),
    ] {
        let r = f.create("tok-ann", body.clone()).await;
        assert_eq!(r.status, 422, "{body}");
        assert_eq!(r.code(), "validation_failed");
        let pointers: Vec<&str> = r.body["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["pointer"].as_str().unwrap())
            .collect();
        assert!(pointers.contains(&pointer), "{pointers:?} for {body}");
    }
    assert_eq!(f.widget_rows().await, 0);
}

#[tokio::test]
async fn create_resolves_a_gadget_by_key() {
    let f = fx().await;
    let (_, gadget) = f.db.gadget("Spring clip").await;
    let r = f
        .create(
            "tok-ann",
            json!({"title": "Hinge", "gadget": gadget.to_string()}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["gadget"], gadget.to_string());
    let unknown = f
        .create("tok-ann", json!({"title": "Hinge", "gadget": "GD-999"}))
        .await;
    assert_eq!(unknown.status, 422);
    let wrong = f
        .create("tok-ann", json!({"title": "Hinge", "gadget": "WG-1"}))
        .await;
    assert_eq!(wrong.status, 422);
}

#[tokio::test]
async fn create_replayed_with_the_same_key_creates_one_widget() {
    let f = fx().await;
    let body = json!({"title": "Brass hinge"});
    let hdr = [("idempotency-key", "create-0001")];
    let first = f
        .call(
            "tok-ann",
            "POST",
            WIDGETS,
            WIDGETS,
            &hdr,
            Some(body.clone()),
        )
        .await;
    assert_eq!(first.status, 201);
    let again = f
        .call("tok-ann", "POST", WIDGETS, WIDGETS, &hdr, Some(body))
        .await;
    assert_eq!(again.status, 201, "{}", again.body);
    assert_eq!(again.header("idempotent-replayed"), "true");
    assert_eq!(again.body["key"], first.body["key"]);
    assert_eq!(again.header("location"), "/api/v1/widgets/WG-1");
    assert_eq!(f.widget_rows().await, 1);
}

#[tokio::test]
async fn replays_are_refused_once_the_widget_is_no_longer_readable() {
    // The caller's access fingerprint is unchanged, but the widget's ACL no
    // longer includes them; no replay may show the stored content.
    let f = fx().await;
    let created = f
        .call(
            "tok-ann",
            "POST",
            WIDGETS,
            WIDGETS,
            &[("idempotency-key", "k-create")],
            Some(json!({"title": "Brass hinge", "note": "secret plans"})),
        )
        .await;
    assert_eq!(created.status, 201);
    let id = created.body["id"].as_str().unwrap().to_owned();

    let stale = f
        .patch(
            "tok-ann",
            "WG-1",
            &[("if-match", "\"99\""), ("idempotency-key", "k-stale")],
            json!({"title": "Renamed"}),
        )
        .await;
    assert_eq!(stale.status, 412);
    assert!(stale.body["current"]["title"].is_string(), "{}", stale.body);

    let archived = f
        .archive(
            "tok-ann",
            "WG-1",
            &[("if-match", "\"1\""), ("idempotency-key", "k-archive")],
        )
        .await;
    assert_eq!(archived.status, 200, "{}", archived.body);

    // while readable, a replay is served with its content
    let ok = f
        .call(
            "tok-ann",
            "POST",
            WIDGETS,
            WIDGETS,
            &[("idempotency-key", "k-create")],
            Some(json!({"title": "Brass hinge", "note": "secret plans"})),
        )
        .await;
    assert_eq!(ok.status, 201);
    assert_eq!(ok.header("idempotent-replayed"), "true");

    f.restrict(&id, &[user(2).as_uuid()]).await;

    let replayed = f
        .call(
            "tok-ann",
            "POST",
            WIDGETS,
            WIDGETS,
            &[("idempotency-key", "k-create")],
            Some(json!({"title": "Brass hinge", "note": "secret plans"})),
        )
        .await;
    assert_eq!(replayed.status, 409);
    assert_eq!(replayed.code(), "conflict");
    assert_eq!(replayed.body["completed_status"], 201);
    assert_no_content(&replayed, &["Brass hinge", "secret plans", "WG-1", &id]);

    let replayed = f
        .patch(
            "tok-ann",
            "WG-1",
            &[("if-match", "\"99\""), ("idempotency-key", "k-stale")],
            json!({"title": "Renamed"}),
        )
        .await;
    assert_eq!(replayed.status, 409);
    assert_eq!(replayed.body["completed_status"], 412);
    assert_no_content(&replayed, &["Brass hinge", "secret plans", "Renamed", &id]);

    let replayed = f
        .archive(
            "tok-ann",
            "WG-1",
            &[("if-match", "\"1\""), ("idempotency-key", "k-archive")],
        )
        .await;
    assert_eq!(replayed.status, 409);
    assert_eq!(replayed.body["completed_status"], 200);
    assert_no_content(&replayed, &["Brass hinge", "secret plans", &id]);
}

#[tokio::test]
async fn replays_are_refused_once_the_referenced_gadget_is_no_longer_readable() {
    // Only the gadget's ACL narrows; the widget and the fingerprint stay the same.
    let f = fx().await;
    let (gadget, gadget_key) = f.db.gadget("Spring clip").await;
    let gk = gadget_key.to_string();
    f.create_ok(json!({"title": "Hinge"})).await;
    let patch_body = json!({"title": "Renamed", "gadget": gk});
    let patch = |key: &'static str, version: &'static str, body: Value| {
        let f = &f;
        async move {
            f.patch(
                "tok-ann",
                "WG-1",
                &[("if-match", version), ("idempotency-key", key)],
                body,
            )
            .await
        }
    };
    let first = patch("k-patch", "\"1\"", patch_body.clone()).await;
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(first.body["gadget"], gk);
    // a stale write: the stored 412 carries `current` with the gadget key
    let stale = patch("k-stale", "\"1\"", json!({"title": "Other"})).await;
    assert_eq!(stale.status, 412, "{}", stale.body);
    assert_eq!(stale.body["current"]["gadget"], gk);
    let archived = f
        .archive(
            "tok-ann",
            "WG-1",
            &[("if-match", "\"2\""), ("idempotency-key", "k-archive")],
        )
        .await;
    assert_eq!(archived.status, 200, "{}", archived.body);
    assert_eq!(archived.body["gadget"], gk);

    // nothing changed: replays still succeed
    let again = patch("k-patch", "\"1\"", patch_body.clone()).await;
    assert_eq!(again.status, 200, "{}", again.body);
    assert_eq!(again.header("idempotent-replayed"), "true");
    assert_eq!(again.body["gadget"], gk);
    let again = patch("k-stale", "\"1\"", json!({"title": "Other"})).await;
    assert_eq!(again.status, 412);
    assert_eq!(again.header("idempotent-replayed"), "true");

    f.restrict_gadget(gadget, &[user(2).as_uuid()]).await;

    let replay = patch("k-patch", "\"1\"", patch_body).await;
    assert_eq!(replay.status, 409, "{}", replay.body);
    assert_eq!(replay.code(), "conflict");
    assert_eq!(replay.body["completed_status"], 200);
    assert_no_content(&replay, &[&gk, "Renamed"]);
    let replay = patch("k-stale", "\"1\"", json!({"title": "Other"})).await;
    assert_eq!(replay.status, 409, "{}", replay.body);
    assert_eq!(replay.body["completed_status"], 412);
    assert_no_content(&replay, &[&gk, "Renamed"]);
    let replay = f
        .archive(
            "tok-ann",
            "WG-1",
            &[("if-match", "\"2\""), ("idempotency-key", "k-archive")],
        )
        .await;
    assert_eq!(replay.status, 409, "{}", replay.body);
    assert_no_content(&replay, &[&gk]);
    // a fresh read hides the key but the widget stays readable
    let got = f
        .call("tok-ann", "GET", ONE, &format!("{WIDGETS}/WG-1"), &[], None)
        .await;
    assert_eq!(got.status, 200);
    assert!(got.body["gadget"].is_null());
}

#[tokio::test]
async fn a_create_naming_a_gadget_is_not_replayable_after_the_gadget_is_hidden() {
    let f = fx().await;
    let (gadget, gadget_key) = f.db.gadget("Spring clip").await;
    let gk = gadget_key.to_string();
    let hdr = [("idempotency-key", "k-create-gd")];
    let body = json!({"title": "Hinge", "gadget": gk});
    let first = f
        .call(
            "tok-ann",
            "POST",
            WIDGETS,
            WIDGETS,
            &hdr,
            Some(body.clone()),
        )
        .await;
    assert_eq!(first.status, 201, "{}", first.body);
    f.restrict_gadget(gadget, &[user(2).as_uuid()]).await;
    let replay = f
        .call("tok-ann", "POST", WIDGETS, WIDGETS, &hdr, Some(body))
        .await;
    assert_eq!(replay.status, 409, "{}", replay.body);
    assert_no_content(&replay, &[&gk, "Hinge"]);
}

// --- get -------------------------------------------------------------------------------------

#[tokio::test]
async fn get_by_key_and_by_uuid_return_the_same_body() {
    let f = fx().await;
    let created = f.create_ok(json!({"title": "Brass hinge"})).await;
    let by_key = f.get("tok-ann", "/api/v1/widgets/WG-1").await;
    let id = created["id"].as_str().unwrap();
    let by_id = f.get("tok-ann", &format!("/api/v1/widgets/{id}")).await;
    assert_eq!(by_key.status, 200);
    assert_eq!(by_key.body, by_id.body);
    assert_eq!(by_key.body, created);
    assert_eq!(by_key.header("etag"), "\"1\"");
}

#[tokio::test]
async fn unknown_malformed_and_restricted_widgets_are_the_same_404() {
    let f = fx().await;
    let (secret, _) =
        f.db.widget(Seed::new("Board minutes").restricted_to(&[user(1).as_uuid()]))
            .await;
    let (open, _) = f.db.widget(Seed::new("Open item")).await;
    assert_ne!(secret, open);

    let probes = [
        "/api/v1/widgets/WG-999",
        "/api/v1/widgets/not-a-key",
        "/api/v1/widgets/WG-1",
        &format!("/api/v1/widgets/{}", Uuid::now_v7()),
        &format!("/api/v1/widgets/{secret}"),
    ];
    let mut bodies = Vec::new();
    for uri in probes {
        let r = f.get("tok-bob", uri).await;
        assert_eq!(r.status, 404, "{uri}");
        let mut body = r.body.clone();
        for member in ["request_id", "instance"] {
            body.as_object_mut().unwrap().remove(member);
        }
        bodies.push((uri, body));
    }
    let first = &bodies[0].1;
    for (uri, body) in &bodies {
        assert_eq!(body, first, "the 404 for {uri} differs");
    }
    // the restricted widget is there for a principal on its ACL
    assert_eq!(f.get("tok-ann", "/api/v1/widgets/WG-1").await.status, 200);
    assert_eq!(f.get("tok-bob", "/api/v1/widgets/WG-2").await.status, 200);
}

#[tokio::test]
async fn if_none_match_gives_304() {
    let f = fx().await;
    f.create_ok(json!({"title": "Brass hinge"})).await;
    let uri = "/api/v1/widgets/WG-1";
    let r = f
        .call(
            "tok-ann",
            "GET",
            ONE,
            uri,
            &[("if-none-match", "\"1\"")],
            None,
        )
        .await;
    assert_eq!(r.status, 304);
    assert_eq!(r.header("etag"), "\"1\"");
    assert!(r.body.is_null());
    let r = f
        .call(
            "tok-ann",
            "GET",
            ONE,
            uri,
            &[("if-none-match", "\"7\"")],
            None,
        )
        .await;
    assert_eq!(r.status, 200);
}

async fn get_if_none_match(f: &Fx, etag: &str) -> Reply {
    f.call(
        "tok-ann",
        "GET",
        ONE,
        "/api/v1/widgets/WG-1",
        &[("if-none-match", etag)],
        None,
    )
    .await
}

#[tokio::test]
async fn a_hidden_gadget_is_never_answered_with_a_304() {
    // The ETag is the widget's version, but the body shows the gadget key only
    // while the viewer can see the gadget.
    let f = fx().await;
    let (gadget, gadget_key) = f.db.gadget("Spring clip").await;
    let gk = gadget_key.to_string();
    f.create_ok(json!({"title": "Hinge", "gadget": gk})).await;
    let first = f.get("tok-ann", "/api/v1/widgets/WG-1").await;
    assert_eq!(first.body["gadget"], gk);
    let etag = first.header("etag").to_owned();

    f.restrict_gadget(gadget, &[user(2).as_uuid()]).await;

    let again = get_if_none_match(&f, &etag).await;
    assert_eq!(again.status, 200, "{}", again.body);
    assert_eq!(again.header("etag"), etag);
    assert!(again.body["gadget"].is_null());
    assert!(!again.body.to_string().contains(&gk), "{}", again.body);
    // the same ETag still guards writes
    let patched = f
        .patch(
            "tok-ann",
            "WG-1",
            &[("if-match", &etag)],
            json!({"title": "Renamed"}),
        )
        .await;
    assert_eq!(patched.status, 200, "{}", patched.body);
    assert_eq!(patched.header("etag"), "\"2\"");
}

#[tokio::test]
async fn a_gadget_that_becomes_visible_is_never_answered_with_a_304() {
    let f = fx().await;
    let (gadget, gadget_key) = f.db.gadget("Spring clip").await;
    let gk = gadget_key.to_string();
    f.create_ok(json!({"title": "Hinge", "gadget": gk})).await;
    f.restrict_gadget(gadget, &[user(2).as_uuid()]).await;
    let first = f.get("tok-ann", "/api/v1/widgets/WG-1").await;
    assert!(first.body["gadget"].is_null());
    let etag = first.header("etag").to_owned();

    f.widen_gadget(gadget).await;

    let again = get_if_none_match(&f, &etag).await;
    assert_eq!(again.status, 200, "{}", again.body);
    assert_eq!(again.header("etag"), etag);
    assert_eq!(again.body["gadget"], gk);
}

#[tokio::test]
async fn a_widget_without_a_gadget_still_gives_304() {
    let f = fx().await;
    f.create_ok(json!({"title": "Hinge"})).await;
    let r = get_if_none_match(&f, "\"1\"").await;
    assert_eq!(r.status, 304);
}

// --- update ----------------------------------------------------------------------------------

#[tokio::test]
async fn patch_with_the_current_if_match_gives_version_2() {
    let f = fx().await;
    f.create_ok(json!({"title": "Brass hinge"})).await;
    let r = f
        .patch(
            "tok-ann",
            "WG-1",
            &[("if-match", "\"1\"")],
            json!({"title": "Steel hinge", "status": "doing", "labels": ["a", "b"]}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["version"], 2);
    assert_eq!(r.body["title"], "Steel hinge");
    assert_eq!(r.body["status"], "doing");
    assert_eq!(r.header("etag"), "\"2\"");
    let again = f.get("tok-ann", "/api/v1/widgets/WG-1").await;
    assert_eq!(again.body, r.body);
}

#[tokio::test]
async fn patch_with_expected_version_in_the_body_works() {
    let f = fx().await;
    f.create_ok(json!({"title": "Brass hinge"})).await;
    let r = f
        .patch(
            "tok-ann",
            "WG-1",
            &[],
            json!({"title": "B", "expected_version": 1}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let clash = f
        .patch(
            "tok-ann",
            "WG-1",
            &[("if-match", "\"2\"")],
            json!({"title": "C", "expected_version": 1}),
        )
        .await;
    assert_eq!(clash.status, 400);
}

#[tokio::test]
async fn a_stale_patch_is_412_with_the_current_version_and_widget() {
    let f = fx().await;
    f.create_ok(json!({"title": "Brass hinge"})).await;
    f.patch(
        "tok-ann",
        "WG-1",
        &[("if-match", "\"1\"")],
        json!({"title": "Two"}),
    )
    .await;
    let r = f
        .patch(
            "tok-ann",
            "WG-1",
            &[("if-match", "\"1\"")],
            json!({"title": "Three"}),
        )
        .await;
    assert_eq!(r.status, 412);
    assert_eq!(r.code(), "version_conflict");
    assert_eq!(r.body["current_version"], 2);
    assert_eq!(r.body["current"]["title"], "Two");
    assert_eq!(r.body["current"]["version"], 2);
}

#[tokio::test]
async fn a_stale_patch_does_not_show_a_widget_the_caller_cannot_read() {
    let f = fx().await;
    f.db.widget(Seed::new("Board minutes").restricted_to(&[user(1).as_uuid()]))
        .await;
    let r = f
        .patch(
            "tok-bob",
            "WG-1",
            &[("if-match", "\"5\"")],
            json!({"title": "x"}),
        )
        .await;
    assert_eq!(r.status, 404);
    assert_no_content(&r, &["Board minutes", "current"]);
}

#[tokio::test]
async fn patch_with_null_clears_a_nullable_field() {
    let f = fx().await;
    f.create_ok(json!({"title": "Brass hinge", "note": "keep me", "priority": 3}))
        .await;
    let r = f.patch("tok-ann", "WG-1", &[], json!({"note": null})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body["note"].is_null());
    assert_eq!(r.body["priority"], 3, "absent members keep their value");
    assert_eq!(r.body["title"], "Brass hinge");
}

#[tokio::test]
async fn patch_validates_and_refuses_unknown_members() {
    let f = fx().await;
    f.create_ok(json!({"title": "Brass hinge"})).await;
    let r = f.patch("tok-ann", "WG-1", &[], json!({"title": ""})).await;
    assert_eq!(r.status, 422);
    let r = f
        .patch("tok-ann", "WG-1", &[], json!({"colour": "red"}))
        .await;
    assert_eq!(r.status, 400);
    assert_eq!(r.code(), "unknown_field");
    let r = f
        .patch("tok-ann", "WG-1", &[], json!({"title": null}))
        .await;
    assert_eq!(r.status, 400, "a title cannot be cleared");
    assert_eq!(r.code(), "malformed_request");
}

#[tokio::test]
async fn an_agent_needs_if_match_to_patch() {
    let f = fx().await;
    f.create_ok(json!({"title": "Brass hinge"})).await;
    let r = f
        .patch("tok-agent", "WG-1", &[], json!({"title": "Agent edit"}))
        .await;
    assert_eq!(r.status, 428);
    assert_eq!(r.code(), "precondition_required");
    let r = f
        .patch(
            "tok-agent",
            "WG-1",
            &[("if-match", "\"1\"")],
            json!({"title": "Agent edit"}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["version"], 2);
}

// --- archive ---------------------------------------------------------------------------------

#[tokio::test]
async fn archive_goes_through_the_dispatcher_and_leaves_the_list() {
    let f = fx().await;
    f.create_ok(json!({"title": "Keep"})).await;
    f.create_ok(json!({"title": "Archive me"})).await;
    let r = f.archive("tok-ann", "WG-2", &[("if-match", "\"1\"")]).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["version"], 2);
    assert!(r.body["archived_at"].is_string());
    assert_eq!(r.header("etag"), "\"2\"");

    let list = f.get("tok-ann", WIDGETS).await;
    assert_eq!(list.status, 200);
    assert_eq!(title_of(&list.body["items"]), ["Keep"]);
    let one = f.get("tok-ann", "/api/v1/widgets/WG-2").await;
    assert_eq!(one.status, 200);
    assert_eq!(one.body["title"], "Archive me");
    assert!(one.body["archived_at"].is_string());

    // a stale If-Match is refused
    let stale = f.archive("tok-ann", "WG-1", &[("if-match", "\"4\"")]).await;
    assert_eq!(stale.status, 412);
    // the archive path only answers its own method
    let wrong = send(
        &f.app,
        Request::builder()
            .uri("/api/v1/widgets/WG-1:archive")
            .header(header::AUTHORIZATION, "Bearer tok-ann")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(wrong.status(), 405);
    assert_eq!(wrong.headers()[header::ALLOW], "POST");
}

#[tokio::test]
async fn archiving_twice_is_harmless() {
    let f = fx().await;
    f.create_ok(json!({"title": "Once"})).await;
    let first = f.archive("tok-ann", "WG-1", &[]).await;
    assert_eq!(first.status, 200, "{}", first.body);
    let second = f.archive("tok-ann", "WG-1", &[]).await;
    assert_eq!(second.status, 200, "{}", second.body);
    assert_eq!(second.body["archived_at"], first.body["archived_at"]);
}

#[tokio::test]
async fn an_agent_needs_a_key_to_create_and_a_version_to_archive() {
    let f = fx().await;
    let no_key = f
        .call(
            "tok-agent",
            "POST",
            WIDGETS,
            WIDGETS,
            &[],
            Some(json!({"title": "Agent widget"})),
        )
        .await;
    assert_eq!(no_key.status, 428);
    assert_eq!(f.widget_rows().await, 0);

    let created = f
        .call(
            "tok-agent",
            "POST",
            WIDGETS,
            WIDGETS,
            &[("idempotency-key", "agent-create-1")],
            Some(json!({"title": "Agent widget"})),
        )
        .await;
    assert_eq!(created.status, 201, "{}", created.body);

    let no_version = f
        .archive("tok-agent", "WG-1", &[("idempotency-key", "agent-arch-1")])
        .await;
    assert_eq!(no_version.status, 428);
    let archived = f
        .archive(
            "tok-agent",
            "WG-1",
            &[("idempotency-key", "agent-arch-2"), ("if-match", "\"1\"")],
        )
        .await;
    assert_eq!(archived.status, 200, "{}", archived.body);
}

// --- sessions --------------------------------------------------------------------------------

fn session_request(
    method: &str,
    uri: &str,
    extra: &[(&str, &str)],
    body: Option<Value>,
) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::COOKIE, format!("{SESSION_COOKIE}=sess-ann"));
    for (name, value) in extra {
        b = b.header(*name, *value);
    }
    match body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&v).unwrap())),
        None => b.body(Body::empty()),
    }
    .unwrap()
}

#[tokio::test]
async fn a_session_with_a_basic_authorization_header_is_served() {
    let f = fx().await;
    f.create_ok(json!({"title": "Brass hinge"})).await;
    let req = session_request(
        "GET",
        "/api/v1/widgets/WG-1",
        &[("authorization", "Basic YW5uOnNlY3JldA==")],
        None,
    );
    let r = f.run(ONE, req).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["key"], "WG-1");
}

#[tokio::test]
async fn a_session_patch_needs_the_csrf_token() {
    let f = fx().await;
    f.create_ok(json!({"title": "Brass hinge"})).await;
    let uri = "/api/v1/widgets/WG-1";
    let without = f
        .run(
            ONE,
            session_request(
                "PATCH",
                uri,
                &[("origin", ORIGIN)],
                Some(json!({"title": "x"})),
            ),
        )
        .await;
    assert_eq!(without.status, 403);
    let with = f
        .run(
            ONE,
            session_request(
                "PATCH",
                uri,
                &[("origin", ORIGIN), ("x-csrf-token", "csrf-fictional-1")],
                Some(json!({"title": "x"})),
            ),
        )
        .await;
    assert_eq!(with.status, 200, "{}", with.body);
}

#[tokio::test]
async fn a_request_without_credentials_is_401() {
    let f = fx().await;
    let r = f
        .run(
            WIDGETS,
            Request::builder().uri(WIDGETS).body(Body::empty()).unwrap(),
        )
        .await;
    assert_eq!(r.status, 401);
    assert_eq!(r.code(), "unauthenticated");
}

// --- list and query --------------------------------------------------------------------------

async fn seed_board(f: &Fx) {
    for body in [
        json!({"title": "Alpha", "status": "todo", "priority": 1}),
        json!({"title": "Bravo", "status": "doing", "priority": 3}),
        json!({"title": "Charlie", "status": "todo", "priority": 2}),
        json!({"title": "Delta cable", "status": "done"}),
    ] {
        f.create_ok(body).await;
    }
}

#[tokio::test]
async fn list_filters_sorts_and_pages_with_cursors() {
    let f = fx().await;
    seed_board(&f).await;

    let all = f.get("tok-ann", &format!("{WIDGETS}?sort=title")).await;
    assert_eq!(all.status, 200, "{}", all.body);
    assert_eq!(
        title_of(&all.body["items"]),
        ["Alpha", "Bravo", "Charlie", "Delta cable"]
    );

    let page1 = f
        .get(
            "tok-ann",
            &format!("{WIDGETS}?q=status:todo&sort=-priority&limit=1"),
        )
        .await;
    assert_eq!(page1.status, 200, "{}", page1.body);
    assert_eq!(title_of(&page1.body["items"]), ["Charlie"]);
    let cursor = page1.body["next_cursor"].as_str().unwrap().to_owned();
    let page2 = f
        .get(
            "tok-ann",
            &format!("{WIDGETS}?q=status:todo&sort=-priority&limit=1&cursor={cursor}"),
        )
        .await;
    assert_eq!(title_of(&page2.body["items"]), ["Alpha"]);
    assert!(page2.body["next_cursor"].is_null());

    let words = f.get("tok-ann", &format!("{WIDGETS}?q=cable")).await;
    assert_eq!(title_of(&words.body["items"]), ["Delta cable"]);
}

#[tokio::test]
async fn list_rejects_a_bad_query_and_a_cursor_of_another_query() {
    let f = fx().await;
    seed_board(&f).await;
    let bad = f.get("tok-ann", &format!("{WIDGETS}?limit=0")).await;
    assert_eq!(bad.status, 400);
    assert_eq!(bad.code(), "invalid_query");
    let unknown = f.get("tok-ann", &format!("{WIDGETS}?q=colour:red")).await;
    assert_eq!(unknown.code(), "invalid_query");

    let page = f
        .get("tok-ann", &format!("{WIDGETS}?q=status:todo&limit=1"))
        .await;
    let cursor = page.body["next_cursor"].as_str().unwrap().to_owned();
    let mismatch = f
        .get(
            "tok-ann",
            &format!("{WIDGETS}?q=status:doing&limit=1&cursor={cursor}"),
        )
        .await;
    assert_eq!(mismatch.status, 400);
    assert_eq!(mismatch.code(), "cursor_mismatch");
}

#[tokio::test]
async fn list_never_shows_widgets_the_caller_cannot_read() {
    let f = fx().await;
    f.db.widget(Seed::new("Board minutes").restricted_to(&[user(1).as_uuid()]))
        .await;
    f.db.widget(Seed::new("Open item")).await;
    let ann = f.get("tok-ann", WIDGETS).await;
    assert_eq!(ann.body["items"].as_array().unwrap().len(), 2);
    let bob = f.get("tok-bob", WIDGETS).await;
    assert_eq!(title_of(&bob.body["items"]), ["Open item"]);
}

#[tokio::test]
async fn a_token_scoped_to_another_module_reads_no_widgets() {
    let f = fx().await;
    f.db.widget(Seed::new("Open item")).await;
    f.db.widget(Seed::new("Second item")).await;
    // the same user's session sees them
    assert_eq!(
        f.get("tok-ann", WIDGETS).await.body["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    // a PAT scoped to `tasks` lists nothing, queries nothing and cannot read one
    let scoped = f.get("tok-ann-tasks", WIDGETS).await;
    assert_eq!(scoped.status, 200, "{}", scoped.body);
    assert!(scoped.body["items"].as_array().unwrap().is_empty());
    let r = f
        .call(
            "tok-ann-tasks",
            "POST",
            QUERY,
            QUERY,
            &[],
            Some(json!({"include_total": true})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body["items"].as_array().unwrap().is_empty());
    assert_eq!(r.body["total"], 0);
    assert_eq!(
        f.get("tok-ann-tasks", "/api/v1/widgets/WG-1").await.status,
        404
    );
}

#[tokio::test]
async fn a_guest_sees_only_widgets_that_name_them_and_a_data_class_needs_the_grant() {
    let f = fx().await;
    f.db.widget(Seed::new("Open item")).await;
    f.db.widget(Seed::new("For the guest").restricted_to(&[user(3).as_uuid()]))
        .await;
    f.db.widget(Seed::new("Customer sheet").data_class(DataClass::CrmPii))
        .await;
    let guest = f.get("tok-guest", WIDGETS).await;
    assert_eq!(title_of(&guest.body["items"]), ["For the guest"]);
    let member = f.get("tok-ann", WIDGETS).await;
    assert_eq!(title_of(&member.body["items"]), ["Open item"]);
    let holder = f.get("tok-ann-crm", WIDGETS).await;
    let mut titles = title_of(&holder.body["items"]);
    titles.sort();
    assert_eq!(titles, ["Customer sheet", "Open item"]);
}

#[tokio::test]
async fn query_returns_flat_pages_with_a_total() {
    let f = fx().await;
    seed_board(&f).await;
    let r = f
        .query(json!({
            "filter": {"field": "status", "op": "in", "value": ["todo", "doing"]},
            "sort": [{"field": "priority", "dir": "desc"}],
            "limit": 2,
            "include_total": true
        }))
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(title_of(&r.body["items"]), ["Bravo", "Charlie"]);
    assert_eq!(r.body["total"], 3);
    assert!(r.body["next_cursor"].is_string());
}

#[tokio::test]
async fn query_returns_groups_for_a_board() {
    let f = fx().await;
    seed_board(&f).await;
    let r = f
        .query(json!({
            "group_by": {"field": "status", "per_group_limit": 1},
            "sort": [{"field": "title", "dir": "asc"}]
        }))
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let groups = r.body["groups"].as_array().unwrap();
    let keys: Vec<&str> = groups.iter().map(|g| g["key"].as_str().unwrap()).collect();
    assert_eq!(keys, ["todo", "doing", "done"]);
    assert_eq!(groups[0]["count"], 2);
    assert_eq!(groups[0]["items"].as_array().unwrap().len(), 1);
    assert!(groups[0]["next_cursor"].is_string());
    assert!(groups[1]["next_cursor"].is_null());
}

#[tokio::test]
async fn query_failures_are_invalid_query() {
    let f = fx().await;
    let r = f.query(json!({"limit": 0})).await;
    assert_eq!(r.status, 400);
    assert_eq!(r.code(), "invalid_query");
    let r = f
        .query(json!({"filter": {"field": "colour", "op": "eq", "value": "red"}}))
        .await;
    assert_eq!(r.code(), "invalid_query");
    let r = f.query(json!({"limit": 5, "frobnicate": true})).await;
    assert_eq!(r.code(), "unknown_field");
}

#[tokio::test]
async fn query_by_linked_gadget_finds_the_widget() {
    let f = fx().await;
    let (gadget_id, gadget_key) = f.db.gadget("Spring clip").await;
    let created = f
        .create_ok(json!({"title": "Hinge", "gadget": gadget_key.to_string()}))
        .await;
    f.create_ok(json!({"title": "Unrelated"})).await;
    assert_eq!(created["gadget"], gadget_key.to_string());
    let r = f
        .query(json!({"filter": {"field": "gadget", "op": "eq", "value": gadget_key.to_string()}}))
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(title_of(&r.body["items"]), ["Hinge"]);
    assert_ne!(gadget_id, Uuid::nil());
}

// --- problems, spec route and limits ---------------------------------------------------------

#[tokio::test]
async fn a_problem_type_resolves_through_the_problems_router() {
    let f = fx().await;
    let r = f.get("tok-ann", "/api/v1/widgets/WG-404").await;
    assert_eq!(r.status, 404);
    let ty = r.body["type"].as_str().unwrap();
    assert!(ty.starts_with("/problems/"), "{ty}");
    let page = f
        .run(
            "/problems/{code}",
            Request::builder().uri(ty).body(Body::empty()).unwrap(),
        )
        .await;
    assert_eq!(page.status, 200);
}

#[tokio::test]
async fn the_spec_route_serves_the_document() {
    let f = fx().await;
    let res = send(
        &f.app,
        Request::builder()
            .uri("/api/v1/openapi.json")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), 200);
    let body = support::body_json(res).await;
    assert_eq!(body["openapi"], "3.1.0");
    assert!(body["paths"][ONE]["patch"].is_object());
}

#[tokio::test]
async fn a_tiny_quota_gives_429() {
    let mut config = HttpConfig::new(ORIGIN);
    config.rate_limits = RateLimitConfig {
        token: RateQuota::new(1, 60, 2),
        ..RateLimitConfig::default()
    };
    let f = fx_with(config).await;
    f.create_ok(json!({"title": "One"})).await;
    assert_eq!(f.get("tok-ann", WIDGETS).await.status, 200);
    let limited = f.get("tok-ann", WIDGETS).await;
    assert_eq!(limited.status, 429);
    assert_eq!(limited.code(), "rate_limited");
    assert!(limited.headers.contains_key(header::RETRY_AFTER));
}

// --- the validation helper itself ------------------------------------------------------------

fn spec_only() -> Spec {
    let parts = api().split().unwrap();
    Spec::new(&openapi::finish(parts.openapi))
}

#[test]
#[should_panic(expected = "does not match the document")]
fn the_spec_check_rejects_a_widget_of_the_wrong_shape() {
    spec_only().check(
        "GET",
        ONE,
        200,
        "application/json",
        &json!({"id": "not-a-uuid", "key": 7, "title": "no version"}),
    );
}

#[test]
#[should_panic(expected = "does not match the document")]
fn the_spec_check_rejects_a_problem_without_a_code() {
    spec_only().check(
        "GET",
        ONE,
        404,
        "application/problem+json",
        &json!({"title": "Not found", "status": 404}),
    );
}

#[test]
fn the_spec_check_accepts_a_problem_for_an_undeclared_status() {
    spec_only().check(
        "PATCH",
        ONE,
        428,
        "application/problem+json",
        &json!({"type": "/problems/precondition_required", "title": "Precondition required",
                "status": 428, "code": "precondition_required"}),
    );
}

// --- request schemas accept what the handlers accept ------------------------------------------

#[test]
fn the_query_request_schema_accepts_a_null_a_scalar_and_an_absent_group_key() {
    let spec = spec_only();
    for group_by in [
        json!({"field": "assignee", "group_key": null}),
        json!({"field": "status", "group_key": "todo"}),
        json!({"field": "priority", "group_key": 2}),
        json!({"field": "assignee"}),
    ] {
        let body = json!({"group_by": group_by});
        let errors = spec.request_errors("POST", QUERY, &body);
        assert!(errors.is_empty(), "{body} should be accepted: {errors:?}");
    }
}

#[test]
fn the_update_request_schema_rejects_null_for_fields_that_cannot_be_cleared() {
    let spec = spec_only();
    for body in [
        json!({"title": null}),
        json!({"status": null}),
        json!({"labels": null}),
    ] {
        assert!(
            !spec.request_errors("PATCH", ONE, &body).is_empty(),
            "{body} should be rejected"
        );
    }
    for body in [
        json!({"note": null}),
        json!({"priority": null}),
        json!({"title": "x"}),
    ] {
        let errors = spec.request_errors("PATCH", ONE, &body);
        assert!(errors.is_empty(), "{body} should be accepted: {errors:?}");
    }
}

// --- writes authorize themselves ---------------------------------------------------------------

#[tokio::test]
async fn a_token_that_cannot_write_widgets_cannot_create_one() {
    let f = fx().await;
    let (widgets, entities) = (f.widget_rows().await, f.entity_rows().await);
    for token in ["tok-ann-tasks", "tok-ann-tasks-rw"] {
        let r = f
            .create(
                token,
                json!({"title": "Secret hinge", "note": "private note"}),
            )
            .await;
        assert_eq!(r.status, 403, "{token}: {}", r.body);
        assert_eq!(r.code(), "forbidden", "{token}");
        assert_no_content(&r, &["Secret hinge", "private note"]);
        assert_eq!(f.widget_rows().await, widgets, "{token}");
        assert_eq!(f.entity_rows().await, entities, "{token}");
    }
}

#[tokio::test]
async fn a_guest_cannot_create_an_org_widget() {
    let f = fx().await;
    let (widgets, entities) = (f.widget_rows().await, f.entity_rows().await);
    let mut req = session_request(
        "POST",
        WIDGETS,
        &[("origin", ORIGIN), ("x-csrf-token", "csrf-fictional-1")],
        Some(json!({"title": "Guest hinge"})),
    );
    req.headers_mut().insert(
        header::COOKIE,
        format!("{SESSION_COOKIE}=sess-guest").parse().unwrap(),
    );
    let r = f.run(WIDGETS, req).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.code(), "forbidden");
    assert_eq!(f.widget_rows().await, widgets);
    assert_eq!(f.entity_rows().await, entities);
}

#[tokio::test]
async fn a_token_that_cannot_write_widgets_cannot_update_or_archive_one() {
    let f = fx().await;
    f.create_ok(json!({"title": "Brass hinge"})).await;
    let before = f.version_of("WG-1").await;
    let r = f
        .patch("tok-ann-tasks", "WG-1", &[], json!({"title": "Changed"}))
        .await;
    assert_eq!(r.status, 404, "{}", r.body);
    assert_eq!(r.code(), "not_found");
    let r = f.archive("tok-ann-tasks", "WG-1", &[]).await;
    assert_eq!(r.status, 404, "{}", r.body);
    assert_eq!(r.code(), "not_found");
    assert_eq!(f.version_of("WG-1").await, before);
}

// --- a change committed while a write is in flight -------------------------------

const SECRET: &str = "vault combination 00-00-00";

/// Runs `request` while another transaction holds uncommitted `mutation` on `WG-1`; once the
/// request is waiting on a lock (or after 2 s with no waiter) the transaction commits.
async fn during(
    f: &Fx,
    mutation: &str,
    request: impl std::future::Future<Output = Reply>,
) -> Reply {
    use sqlx::Connection;
    let mut conn = f.db.test.connect_admin().await.unwrap();
    sqlx::query("BEGIN").execute(&mut conn).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(mutation.to_owned()))
        .execute(&mut conn)
        .await
        .unwrap();
    let release = async {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .fetch_one(f.db.test.admin())
            .await
            .unwrap();
            if waiting > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        sqlx::query("COMMIT").execute(&mut conn).await.unwrap();
        conn.close().await.unwrap();
    };
    let (reply, ()) = tokio::join!(request, release);
    reply
}

fn restrict_and_rewrite() -> String {
    format!(
        "UPDATE fx_widgets.widget SET visibility = 'restricted', acl_principals = '{{}}', \
         note = '{SECRET}', version = version + 1 WHERE number = 1"
    )
}

async fn stored(f: &Fx) -> (String, Option<String>, bool) {
    sqlx::query_as(
        "SELECT title, note, archived_at IS NOT NULL FROM fx_widgets.widget WHERE number = 1",
    )
    .fetch_one(f.db.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_widget_restricted_during_a_patch_is_a_404_without_content() {
    let f = fx().await;
    f.create_ok(json!({"title": "Brass hinge", "note": "plain"}))
        .await;
    let r = during(
        &f,
        &restrict_and_rewrite(),
        f.patch(
            "tok-ann",
            "WG-1",
            &[("if-match", "\"1\"")],
            json!({"title": "Renamed"}),
        ),
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.body);
    assert_eq!(r.code(), "not_found");
    assert_no_content(&r, &[SECRET, "Brass hinge", "Renamed", "current"]);
}

#[tokio::test]
async fn a_widget_restricted_during_an_unconditional_patch_is_a_404_and_is_not_changed() {
    let f = fx().await;
    f.create_ok(json!({"title": "Brass hinge", "note": "plain"}))
        .await;
    let r = during(
        &f,
        &restrict_and_rewrite(),
        f.patch("tok-ann", "WG-1", &[], json!({"title": "Renamed"})),
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.body);
    assert_eq!(r.code(), "not_found");
    assert_no_content(&r, &[SECRET, "Brass hinge", "Renamed"]);
    let (title, note, _) = stored(&f).await;
    assert_eq!(title, "Brass hinge");
    assert_eq!(note.as_deref(), Some(SECRET));
}

#[tokio::test]
async fn a_widget_restricted_during_an_archive_is_a_404_without_content() {
    let f = fx().await;
    f.create_ok(json!({"title": "Brass hinge", "note": "plain"}))
        .await;
    let r = during(
        &f,
        &restrict_and_rewrite(),
        f.archive("tok-ann", "WG-1", &[("if-match", "\"1\"")]),
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.body);
    assert_eq!(r.code(), "not_found");
    assert_no_content(&r, &[SECRET, "Brass hinge", "current"]);

    let f = fx().await;
    f.create_ok(json!({"title": "Brass hinge", "note": "plain"}))
        .await;
    let r = during(
        &f,
        &restrict_and_rewrite(),
        f.archive("tok-ann", "WG-1", &[]),
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.body);
    assert_no_content(&r, &[SECRET, "Brass hinge"]);
    assert!(!stored(&f).await.2, "the archive was not applied");
}

#[tokio::test]
async fn a_change_that_keeps_the_widget_readable_still_gives_412_with_current() {
    let f = fx().await;
    f.create_ok(json!({"title": "Brass hinge", "note": "plain"}))
        .await;
    let r = during(
        &f,
        &format!(
            "UPDATE fx_widgets.widget SET note = '{SECRET}', version = version + 1 \
             WHERE number = 1"
        ),
        f.patch(
            "tok-ann",
            "WG-1",
            &[("if-match", "\"1\"")],
            json!({"title": "Renamed"}),
        ),
    )
    .await;
    assert_eq!(r.status, 412, "{}", r.body);
    assert_eq!(r.code(), "version_conflict");
    assert_eq!(r.body["current"]["note"], SECRET);
    assert_eq!(r.body["current_version"], 2);
}

// --- a read never pairs one version's content with another's authorization --------
//
// A read is one statement: the row and its visibility predicate are evaluated together. An
// interleaving between two plain `SELECT`s of the earlier code cannot be forced from outside
// without a seam in the code, so these tests prove the guarantee (a reader sees the old, readable
// version while a change is uncommitted and only the new state after it commits) rather than
// reproduce the old race. The structural unit test in `service.rs` proves the one statement.

/// An open superuser transaction holding an uncommitted `mutation` on `WG-1`.
async fn open_change(f: &Fx, mutation: &str) -> sqlx::PgConnection {
    let mut conn = f.db.test.connect_admin().await.unwrap();
    sqlx::query("BEGIN").execute(&mut conn).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(mutation.to_owned()))
        .execute(&mut conn)
        .await
        .unwrap();
    conn
}

async fn commit_change(mut conn: sqlx::PgConnection) {
    use sqlx::Connection;
    sqlx::query("COMMIT").execute(&mut conn).await.unwrap();
    conn.close().await.unwrap();
}

/// `GET` of `WG-1` by key and by uuid, with an optional `If-None-Match`.
async fn read_both_ways(f: &Fx, id: &str, if_none_match: Option<&str>) -> [Reply; 2] {
    let headers: Vec<(&str, &str)> = if_none_match
        .map(|etag| ("if-none-match", etag))
        .into_iter()
        .collect();
    let by_key = f
        .call(
            "tok-ann",
            "GET",
            ONE,
            "/api/v1/widgets/WG-1",
            &headers,
            None,
        )
        .await;
    let by_id = f
        .call(
            "tok-ann",
            "GET",
            ONE,
            &format!("{WIDGETS}/{id}"),
            &headers,
            None,
        )
        .await;
    [by_key, by_id]
}

#[tokio::test]
async fn a_widget_made_private_concurrently_is_never_read_with_private_content() {
    let f = fx().await;
    let id = f
        .create_ok(json!({"title": "Brass hinge", "note": "plain"}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let open = open_change(&f, &restrict_and_rewrite()).await;

    // uncommitted: the readers see the old, readable version
    for r in read_both_ways(&f, &id, None).await {
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.body["note"], "plain");
        assert_eq!(r.header("etag"), "\"1\"");
        assert!(!r.body.to_string().contains(SECRET));
    }
    for r in read_both_ways(&f, &id, Some("\"1\"")).await {
        assert_eq!(r.status, 304, "{}", r.body);
        assert_eq!(r.header("etag"), "\"1\"");
    }

    commit_change(open).await;

    // committed: not readable, no content, no 304 for a version the caller can no longer read
    for etag in [None, Some("\"1\""), Some("\"2\"")] {
        for r in read_both_ways(&f, &id, etag).await {
            assert_eq!(r.status, 404, "{}", r.body);
            assert_eq!(r.code(), "not_found");
            assert_no_content(&r, &[SECRET, "Brass hinge", "plain"]);
            assert!(r.headers.get("etag").is_none());
        }
    }
}

#[tokio::test]
async fn a_widget_made_public_concurrently_is_read_only_in_its_new_state() {
    let f = fx().await;
    let id = f
        .create_ok(json!({"title": "Brass hinge", "note": "plain"}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // restricted away from the caller, with a secret note
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE fx_widgets.widget SET visibility = 'restricted', acl_principals = $1, \
         note = '{SECRET}', version = 2 WHERE number = 1"
    )))
    .bind([user(2).as_uuid()])
    .execute(f.db.test.admin())
    .await
    .unwrap();
    let open = open_change(
        &f,
        "UPDATE fx_widgets.widget SET visibility = 'org', acl_principals = '{}', \
         note = 'sanitized', version = 3 WHERE number = 1",
    )
    .await;

    // uncommitted: still not readable, whatever the validator says
    for etag in [None, Some("\"2\""), Some("\"3\"")] {
        for r in read_both_ways(&f, &id, etag).await {
            assert_eq!(r.status, 404, "{}", r.body);
            assert_eq!(r.code(), "not_found");
            assert_no_content(&r, &[SECRET, "sanitized", "Brass hinge"]);
            assert!(r.headers.get("etag").is_none());
        }
    }

    commit_change(open).await;

    // committed: the new state only, its ETag is its own version
    for etag in [None, Some("\"2\"")] {
        for r in read_both_ways(&f, &id, etag).await {
            assert_eq!(r.status, 200, "{}", r.body);
            assert_eq!(r.body["note"], "sanitized");
            assert_eq!(r.body["version"], 3);
            assert_eq!(r.header("etag"), "\"3\"");
            assert!(!r.body.to_string().contains(SECRET));
        }
    }
    for r in read_both_ways(&f, &id, Some("\"3\"")).await {
        assert_eq!(r.status, 304, "{}", r.body);
        assert_eq!(r.header("etag"), "\"3\"");
    }
}
