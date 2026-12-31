//! The annotation registry REST API through the composed HTTP app (DT6 A2, plan D2): create with
//! an idempotency-key retry, read, keyset listing, archive, problems, the graph entity through
//! `/refs/{ref}` and token scopes. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

#[path = "../../../../modules/tasks/impl/tests/tasks/support/files.rs"]
mod files;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::spec::Spec;
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, authenticate, body_json, build_on, config,
    grant_platform_roles, http_app, load_fixture_people, send,
};
use wrapt_app::ProcessRole;
use wrapt_core::time::Clock;
use wrapt_testkit::TestDb;

struct Browser {
    cookie: String,
    csrf: String,
}

struct World {
    t: TestApp,
    app: wrapt_http::HttpApp,
    spec: Spec,
    maya: Browser,
    tom: Browser,
}

async fn browser(t: &TestApp, user: wrapt_core::id::UserId) -> Browser {
    let mut start = wrapt_identity::StartSession::new(user, wrapt_identity::SignInMethod::Dev);
    start.auth_time = Some(t.clock.now());
    let session = t.app.platform.identity.start_session(start).await.unwrap();
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

async fn world() -> World {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let mut cfg = config(&test, &[]);
    cfg.http.rate_limits.expensive = wrapt_http::ratelimit::RateQuota::new(1000, 1, 1000);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    // The prefix table is filled by startup in the real app.
    let system = wrapt_core::Ctx::system("analytics.catalog.tests", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &system)
        .await
        .unwrap();
    let app = http_app(&t);
    let maya = browser(&t, MAYA).await;
    let tom = browser(&t, TOM).await;
    let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    World {
        t,
        app,
        spec,
        maya,
        tom,
    }
}

const LIST: &str = "/api/v1/analytics/annotations";
const ITEM: &str = "/api/v1/analytics/annotations/{id}";
const ARCHIVE: &str = "/api/v1/analytics/annotations/{id}:archive";
const IMPACT: &str = "/api/v1/analytics/impact:query";
const METRICS: &str = "/api/v1/analytics/catalog/metrics";

impl World {
    async fn call(
        &self,
        who: &Browser,
        method: &str,
        template: &str,
        uri: &str,
        body: Option<Value>,
        key: Option<&str>,
    ) -> (u16, Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::COOKIE, &who.cookie);
        if method != "GET" {
            let fresh = uuid::Uuid::now_v7().to_string();
            b = b
                .header(header::ORIGIN, APP_ORIGIN)
                .header("x-csrf-token", &who.csrf)
                .header("idempotency-key", key.unwrap_or(&fresh));
        }
        let request = match body {
            Some(value) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&value).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        let response = send(&self.app, request, None).await;
        let status = response.status().as_u16();
        let kind = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let body = body_json(response).await;
        if !body.is_null() {
            self.spec.check(method, template, status, &kind, &body);
        }
        (status, body)
    }

    /// A POST of a read-class custom method: no `Idempotency-Key`.
    async fn read_post(&self, who: &Browser, body: Value) -> (u16, Value) {
        let request = Request::builder()
            .method("POST")
            .uri(IMPACT)
            .header(header::COOKIE, &who.cookie)
            .header(header::ORIGIN, APP_ORIGIN)
            .header("x-csrf-token", &who.csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let response = send(&self.app, request, None).await;
        let status = response.status().as_u16();
        let kind = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let body = body_json(response).await;
        if !body.is_null() {
            self.spec.check("POST", IMPACT, status, &kind, &body);
        }
        (status, body)
    }

    async fn created_events(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM events.outbox WHERE type = 'product.annotation.created'",
        )
        .fetch_one(self.t.test.admin())
        .await
        .unwrap()
    }
}

fn change(label: &str, at: &str) -> Value {
    json!({"kind": "release", "at": at, "label": label, "namespace": "toucan", "ref": "T-12"})
}

#[tokio::test]
async fn the_annotation_lifecycle_through_http() {
    let w = world().await;
    // Create; a retry with the same Idempotency-Key replays the response and emits once.
    let key = "0192b000-0000-7000-8000-00000000a001";
    let (status, made) = w
        .call(
            &w.tom,
            "POST",
            LIST,
            LIST,
            Some(change("Server-side CLI ingestion", "2026-10-01T10:00:00Z")),
            Some(key),
        )
        .await;
    assert_eq!(status, 201, "{made}");
    assert_eq!(made["source"], "manual");
    assert_eq!(made["created_by"], json!(TOM.as_uuid()));
    assert_eq!(made["restricted"], false);
    let id = made["id"].as_str().unwrap().to_owned();
    let (status, replay) = w
        .call(
            &w.tom,
            "POST",
            LIST,
            LIST,
            Some(change("Server-side CLI ingestion", "2026-10-01T10:00:00Z")),
            Some(key),
        )
        .await;
    assert_eq!(status, 201, "{replay}");
    assert_eq!(replay["id"], made["id"]);
    assert_eq!(w.created_events().await, 1);

    // Read, list and filter.
    let item = format!("{LIST}/{id}");
    let (status, got) = w.call(&w.maya, "GET", ITEM, &item, None, None).await;
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["label"], "Server-side CLI ingestion");
    for n in 2..=4 {
        let (status, _) = w
            .call(
                &w.tom,
                "POST",
                LIST,
                LIST,
                Some(change(
                    &format!("Change {n}"),
                    &format!("2026-10-0{n}T10:00:00Z"),
                )),
                None,
            )
            .await;
        assert_eq!(status, 201);
    }
    let (status, page) = w
        .call(
            &w.maya,
            "GET",
            LIST,
            &format!("{LIST}?limit=3&namespace=toucan"),
            None,
            None,
        )
        .await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["items"].as_array().unwrap().len(), 3);
    let cursor = page["next_cursor"].as_str().unwrap().to_owned();
    let (status, rest) = w
        .call(
            &w.maya,
            "GET",
            LIST,
            &format!("{LIST}?limit=3&cursor={cursor}"),
            None,
            None,
        )
        .await;
    assert_eq!(status, 200, "{rest}");
    assert_eq!(rest["items"].as_array().unwrap().len(), 1);
    assert!(rest.get("next_cursor").is_none());
    let (status, by_ref) = w
        .call(
            &w.maya,
            "GET",
            LIST,
            &format!("{LIST}?ref=T-12&kind=release&from=2026-10-03T00:00:00Z"),
            None,
            None,
        )
        .await;
    assert_eq!(status, 200, "{by_ref}");
    assert_eq!(by_ref["items"].as_array().unwrap().len(), 2);
    let (status, bad) = w
        .call(
            &w.maya,
            "GET",
            LIST,
            &format!("{LIST}?limit=500"),
            None,
            None,
        )
        .await;
    assert_eq!(status, 422, "{bad}");
    let (status, bad) = w
        .call(
            &w.maya,
            "GET",
            LIST,
            &format!("{LIST}?kind=deploy"),
            None,
            None,
        )
        .await;
    assert_eq!(status, 400, "{bad}");

    // Problems: a bad body names its pointer; an unknown id is 404.
    let (status, invalid) = w
        .call(&w.tom, "POST", LIST, LIST, Some(json!({"kind": "flag", "at": "2026-10-02T10:00:00Z", "ends_at": "2026-10-01T10:00:00Z", "label": ""})), None)
        .await;
    assert_eq!(status, 422, "{invalid}");
    let pointers: Vec<_> = invalid["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["pointer"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        pointers.contains(&"/label".to_owned()) && pointers.contains(&"/ends_at".to_owned()),
        "{pointers:?}"
    );
    let missing = format!("{LIST}/0192b000-0000-7000-8000-00000000ffff");
    let (status, _) = w.call(&w.maya, "GET", ITEM, &missing, None, None).await;
    assert_eq!(status, 404);
    let (status, _) = w
        .call(
            &w.maya,
            "GET",
            ITEM,
            &format!("{LIST}/not-an-id"),
            None,
            None,
        )
        .await;
    assert_eq!(status, 404);

    // Archive: the creator may, twice; an administrator may archive another member's.
    let archive = format!("{item}:archive");
    let (status, done) = w.call(&w.tom, "POST", ARCHIVE, &archive, None, None).await;
    assert_eq!(status, 200, "{done}");
    let archived_at = done["archived_at"].clone();
    assert!(archived_at.is_string());
    let (status, again) = w.call(&w.tom, "POST", ARCHIVE, &archive, None, None).await;
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["archived_at"], archived_at);
    let (_, all) = w.call(&w.maya, "GET", LIST, LIST, None, None).await;
    let labels: Vec<_> = all["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["label"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(labels, ["Change 2", "Change 3", "Change 4"]);
    let other = all["items"][0]["id"].as_str().unwrap().to_owned();
    let (status, by_admin) = w
        .call(
            &w.maya,
            "POST",
            ARCHIVE,
            &format!("{LIST}/{other}:archive"),
            None,
            None,
        )
        .await;
    assert_eq!(status, 200, "{by_admin}");
}

async fn pat_with(t: &TestApp, scopes: &[&str]) -> String {
    t.app
        .platform
        .identity
        .tokens()
        .create(
            &support::session_cx(t, MAYA, wrapt_core::principal::Role::Admin, 60),
            wrapt_identity::CreatePat {
                name: "fixture".to_owned(),
                scopes: Some(scopes.iter().map(|s| s.parse().unwrap()).collect()),
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token
}

#[tokio::test]
async fn tokens_follow_their_scopes_and_the_entity_resolves_through_the_graph() {
    let w = world().await;
    let (_, made) = w
        .call(
            &w.tom,
            "POST",
            LIST,
            LIST,
            Some(change("Pricing test", "2026-10-01T10:00:00Z")),
            None,
        )
        .await;
    let id = made["id"].as_str().unwrap().to_owned();
    // `/refs/{ref}` resolves `annotation:<id>` to a chip titled with the label.
    let resolve = |token: Option<String>, path: String| {
        let app = w.app.clone();
        let cookie = w.maya.cookie.clone();
        async move {
            let mut b = Request::builder().uri(path);
            b = match token {
                Some(t) => b.header(header::AUTHORIZATION, format!("Bearer {t}")),
                None => b.header(header::COOKIE, cookie),
            };
            let res = send(&app, b.body(Body::empty()).unwrap(), None).await;
            (res.status().as_u16(), body_json(res).await)
        }
    };
    let path = format!("/api/v1/refs/annotation:{id}");
    let (status, chip) = resolve(None, path.clone()).await;
    assert_eq!(status, 200, "{chip}");
    assert_eq!(chip["state"], "active");
    assert_eq!(chip["title"], "Pricing test");
    assert_eq!(chip["url"], format!("/product/changes?annotation={id}"));
    let product = pat_with(&w.t, &["product:read"]).await;
    let (_, chip) = resolve(Some(product.clone()), path.clone()).await;
    assert_eq!(chip["state"], "active");
    // A product:read token lists but cannot create or archive.
    let call = |method: &'static str, uri: String, token: String, body: Option<Value>| {
        let app = w.app.clone();
        async move {
            let mut b = Request::builder()
                .method(method)
                .uri(uri)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header("idempotency-key", uuid::Uuid::now_v7().to_string());
            let request = match body {
                Some(v) => b
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(serde_json::to_vec(&v).unwrap())),
                None => {
                    b = b.header("x-unused", "1");
                    b.body(Body::empty())
                }
            }
            .unwrap();
            let res = send(&app, request, None).await;
            (res.status().as_u16(), body_json(res).await)
        }
    };
    let (status, listed) = call("GET", LIST.to_owned(), product.clone(), None).await;
    assert_eq!(status, 200, "{listed}");
    let (status, refused) = call(
        "POST",
        LIST.to_owned(),
        product.clone(),
        Some(change("Nope", "2026-10-01T10:00:00Z")),
    )
    .await;
    assert_eq!(status, 403, "{refused}");
    let writer = pat_with(&w.t, &["product:read", "product:write"]).await;
    let (status, created) = call(
        "POST",
        LIST.to_owned(),
        writer,
        Some(change("By token", "2026-10-02T10:00:00Z")),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let tasks = pat_with(&w.t, &["tasks:read"]).await;
    let (status, refused) = call("GET", LIST.to_owned(), tasks, None).await;
    assert_eq!(status, 403, "{refused}");
}

#[tokio::test]
async fn impact_query_is_a_read_and_answers_with_reasons() {
    let w = world().await;
    let (_, made) = w
        .call(
            &w.tom,
            "POST",
            LIST,
            LIST,
            Some(change("Pricing test", "2026-10-01T10:00:00Z")),
            None,
        )
        .await;
    let id = made["id"].as_str().unwrap().to_owned();
    let (status, draft) = w
        .call(
            &w.tom,
            "POST",
            METRICS,
            METRICS,
            Some(json!({"spec": {
                "slug": "weekly_active", "name": "Weekly active workspaces", "source": "product",
                "namespace": "toucan", "type": "unique", "unit": "account",
                "event": "workspace_created", "grain": "week",
            }})),
            None,
        )
        .await;
    assert_eq!(status, 201, "{draft}");
    let key = draft["key"].as_str().unwrap().to_owned();

    // A draft metric has no readout: 409 with the reason, and no idempotency key was needed.
    let (status, problem) = w
        .read_post(&w.maya, json!({"annotation_id": id, "metric_keys": [key]}))
        .await;
    assert_eq!(status, 409, "{problem}");
    assert_eq!(problem["reason"], "metric_not_certified");
    // Unknown annotation, unknown metric, a body of neither shape.
    let (status, _) = w
        .read_post(
            &w.maya,
            json!({"annotation_id": "0192b000-0000-7000-8000-00000000ffff"}),
        )
        .await;
    assert_eq!(status, 404);
    let (status, _) = w
        .read_post(
            &w.maya,
            json!({"metric_key": "MET-999", "from": "2026-09-01T00:00:00Z", "to": "2026-10-30T00:00:00Z"}),
        )
        .await;
    assert_eq!(status, 404);
    let (status, _) = w.read_post(&w.maya, json!({"nothing": true})).await;
    assert!((400..500).contains(&status), "{status}");
    // The default metrics of a change without a task or headline metrics: none.
    let (status, empty) = w.read_post(&w.maya, json!({"annotation_id": id})).await;
    assert_eq!(status, 200, "{empty}");
    assert_eq!(empty["items"], json!([]));

    // A token without product or web read scope is refused.
    let tasks = pat_with(&w.t, &["tasks:read"]).await;
    let request = Request::builder()
        .method("POST")
        .uri(IMPACT)
        .header(header::AUTHORIZATION, format!("Bearer {tasks}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({"annotation_id": id})).unwrap(),
        ))
        .unwrap();
    assert_eq!(send(&w.app, request, None).await.status().as_u16(), 403);

    // The gate: off means 409 readouts_disabled.
    sqlx::query(
        "INSERT INTO settings.value (key, value, version, updated_by, updated_at)
         VALUES ('analytics.attribution_readouts', $1, 1, $2, now())",
    )
    .bind(json!({"all": false}))
    .bind(json!({"type": "user", "user_id": MAYA}))
    .execute(w.t.test.admin())
    .await
    .unwrap();
    w.t.app.platform.settings.load().await.unwrap();
    let (status, problem) = w.read_post(&w.maya, json!({"annotation_id": id})).await;
    assert_eq!(status, 409, "{problem}");
    assert_eq!(problem["reason"], "readouts_disabled");
}

// ---- C3b and C3c: done tasks and campaigns, against the real Tasks service ----

const TASKS: &str = "/api/v1/tasks";
const TASK: &str = "/api/v1/tasks/{key}";

impl World {
    async fn drain(&self) {
        let report =
            wrapt_testkit::events::drain(&self.t.app.platform.events, &self.t.app.platform.db)
                .await
                .unwrap();
        assert!(
            report.blocked.is_empty() && report.parked.values().all(|n| *n == 0),
            "{report:?}"
        );
    }

    async fn task(&self, body: Value) -> Value {
        let (status, made) = self
            .call(&self.maya, "POST", TASKS, TASKS, Some(body), None)
            .await;
        assert_eq!(status, 201, "{made}");
        made
    }

    async fn done(&self, key: &str) -> Value {
        let (status, body) = self
            .call(
                &self.maya,
                "PATCH",
                TASK,
                &format!("{TASKS}/{key}"),
                Some(json!({"status": "done"})),
                None,
            )
            .await;
        assert_eq!(status, 200, "{body}");
        body
    }

    /// The annotations of one origin: `(dedupe_key, at, label, ref, namespace, source entity)`.
    async fn annotations(
        &self,
        origin: &str,
    ) -> Vec<(
        String,
        wrapt_core::Timestamp,
        String,
        Option<String>,
        Option<String>,
        Option<uuid::Uuid>,
    )> {
        sqlx::query_as(
            "SELECT dedupe_key, at, label, ref, namespace, source_entity_id
               FROM analytics.annotation WHERE origin = $1 ORDER BY at, dedupe_key",
        )
        .bind(origin)
        .fetch_all(self.t.test.admin())
        .await
        .unwrap()
    }

    fn tasks_service(&self) -> std::sync::Arc<dyn wrapt_tasks_api::TasksService> {
        let p = &self.t.app.platform;
        wrapt_tasks::service(wrapt_tasks::TasksDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            events: p.events.clone(),
            people: std::sync::Arc::new(p.identity.clone()),
            zones: wrapt_shell::time_zones(p.db.clone(), p.identity.clone(), p.zone_cache.clone()),
            files: std::sync::Arc::new(files::TestFiles::default()),
            settings: p.settings.clone(),
            clock: p.clock.clone(),
            github: p.github_api(),
            directory: std::sync::Arc::new(p.projects.clone()),
            directory_reads: None,
        })
    }

    /// A merged pull request linked to the task, and the event Tasks emits when it merges.
    async fn merge_pull_request(&self, task: &Value, number: i64) {
        let id: uuid::Uuid = task["id"].as_str().unwrap().parse().unwrap();
        sqlx::query(
            "INSERT INTO tasks.code_link (id,task_id,repo_id,repo_full_name,kind,number,branch,url,title,state,closing,source,explicit,created_at,updated_at)
             VALUES ($1,$2,4242,'acme-example/app','pr',$3,'maya/widget',$4,'Add widget','merged',true,'api',true,now(),now())",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(id)
        .bind(i32::try_from(number).unwrap())
        .bind(format!("https://github.example/acme-example/app/pull/{number}"))
        .execute(self.t.test.admin())
        .await
        .unwrap();
        let p = &self.t.app.platform;
        let cx = wrapt_core::Ctx::system("analytics.tests", self.t.clock.clone());
        let mut tx = wrapt_db::Tx::begin(&p.db, wrapt_tasks::SCHEMA, &cx)
            .await
            .unwrap();
        let payload = wrapt_tasks_api::CodeLinkStateChangedV1 {
            link_id: uuid::Uuid::now_v7(),
            kind: "pr".into(),
            repo_full_name: "acme-example/app".into(),
            number: Some(number),
            branch: Some("maya/widget".into()),
            url: format!("https://github.example/acme-example/app/pull/{number}"),
            title: Some("Add widget".into()),
            from: "open".into(),
            to: "merged".into(),
            base_ref: Some("main".into()),
            delivery_id: None,
            by_login: None,
            closed_unmerged_notice: false,
        };
        let key = task["key"].as_str().unwrap();
        let draft = wrapt_events::EventDraft::new(
            "tasks.code_link.state_changed",
            wrapt_events::Subject {
                reference: key.parse().unwrap(),
                id,
                version: None,
            },
            &payload,
            wrapt_events::AclSnapshot::org(),
        )
        .unwrap();
        p.events.emit(&mut tx, draft).await.unwrap();
        tx.commit().await.unwrap();
    }
    /// The status event Tasks emits when a GitHub rule moves a task to done, with the cause.
    async fn status_changed_by_merge(&self, task: &Value) {
        let id: uuid::Uuid = task["id"].as_str().unwrap().parse().unwrap();
        let p = &self.t.app.platform;
        let cx = wrapt_core::Ctx::system("analytics.tests", self.t.clock.clone());
        let mut tx = wrapt_db::Tx::begin(&p.db, wrapt_tasks::SCHEMA, &cx)
            .await
            .unwrap();
        let payload = wrapt_tasks_api::TaskStatusChangedV1 {
            from: wrapt_tasks_api::TaskStatus::InReview,
            to: wrapt_tasks_api::TaskStatus::Done,
            cause: Some(wrapt_tasks_api::StatusCause {
                kind: "github".into(),
                rule: "done".into(),
                event: "merged".into(),
                repo_full_name: "acme-example/app".into(),
                number: Some(21),
                branch: None,
                url: "https://github.example/acme-example/app/pull/21".into(),
                by_login: None,
                by_user_id: None,
                by_handle: None,
                delivery_id: None,
            }),
        };
        let draft = wrapt_events::EventDraft::new(
            "tasks.task.status_changed",
            wrapt_events::Subject {
                reference: task["key"].as_str().unwrap().parse().unwrap(),
                id,
                version: None,
            },
            &payload,
            wrapt_events::AclSnapshot::org(),
        )
        .unwrap();
        p.events.emit(&mut tx, draft).await.unwrap();
        tx.commit().await.unwrap();
    }
}

#[tokio::test]
async fn a_task_done_with_the_release_label_creates_one_release_annotation_at_completed_at() {
    let w = world().await;
    let made = w
        .task(json!({"title": "Server-side CLI ingestion", "type": "dev", "labels": ["Release"]}))
        .await;
    w.drain().await;
    assert!(
        w.annotations("task").await.is_empty(),
        "not done yet: no annotation"
    );
    let done = w.done(made["key"].as_str().unwrap()).await;
    w.drain().await;
    let found = w.annotations("task").await;
    assert_eq!(found.len(), 1, "{found:?}");
    let (key, at, label, reference, namespace, source) = &found[0];
    let id: uuid::Uuid = made["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(key, &format!("task:{id}"));
    assert_eq!(
        at.to_string(),
        done["completed_at"]
            .as_str()
            .unwrap()
            .parse::<wrapt_core::Timestamp>()
            .unwrap()
            .to_string()
    );
    assert_eq!(label, "Server-side CLI ingestion");
    assert_eq!(reference.as_deref(), Some(made["key"].as_str().unwrap()));
    assert_eq!((namespace.clone(), *source), (None, Some(id)));
    assert_eq!(w.created_events().await, 1);
    // The change is linked to its task in the graph and shows through the API.
    let (status, listed) = w
        .call(
            &w.tom,
            "GET",
            LIST,
            &format!("{LIST}?kind=release"),
            None,
            None,
        )
        .await;
    assert_eq!(status, 200, "{listed}");
    assert_eq!(listed["items"][0]["ref"], made["key"]);
    assert_eq!(listed["items"][0]["origin"], "task");

    // A replayed event creates nothing more, and neither does a later edit of the done task.
    let report = wrapt_testkit::events::replay(
        &w.t.app.platform.events,
        &w.t.app.platform.db,
        "analytics.annotations_tasks",
    )
    .await
    .unwrap();
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    assert!(report.handled["analytics.annotations_tasks"] >= 1);
    w.drain().await;
    assert_eq!(w.annotations("task").await.len(), 1);
    assert_eq!(w.created_events().await, 1);
}

#[tokio::test]
async fn a_done_task_without_a_release_signal_creates_nothing() {
    let w = world().await;
    let plain = w
        .task(json!({"title": "Tidy the backlog", "type": "dev"}))
        .await;
    w.done(plain["key"].as_str().unwrap()).await;
    let other = w
        .task(json!({"title": "Plan the offsite", "type": "dev", "labels": ["planning"]}))
        .await;
    w.done(other["key"].as_str().unwrap()).await;
    w.drain().await;
    assert!(w.annotations("task").await.is_empty());
    assert_eq!(w.created_events().await, 0);
}

#[tokio::test]
async fn a_done_task_whose_pull_request_merged_creates_one_annotation_in_either_order() {
    let w = world().await;
    // The pull request merges first, then the task is done.
    let first = w
        .task(json!({"title": "Merged then done", "type": "dev"}))
        .await;
    w.merge_pull_request(&first, 11).await;
    w.drain().await;
    assert!(w.annotations("task").await.is_empty(), "not done yet");
    w.done(first["key"].as_str().unwrap()).await;
    w.drain().await;
    // The task is done first, then the pull request merges.
    let second = w
        .task(json!({"title": "Done then merged", "type": "dev"}))
        .await;
    let done = w.done(second["key"].as_str().unwrap()).await;
    w.drain().await;
    assert_eq!(w.annotations("task").await.len(), 1, "the first only");
    w.merge_pull_request(&second, 12).await;
    w.drain().await;
    let found = w.annotations("task").await;
    assert_eq!(found.len(), 2, "{found:?}");
    let late = found
        .iter()
        .find(|a| a.2 == "Done then merged")
        .expect("the second task");
    assert_eq!(
        late.1.to_string(),
        done["completed_at"]
            .as_str()
            .unwrap()
            .parse::<wrapt_core::Timestamp>()
            .unwrap()
            .to_string(),
        "at completed_at, not at the merge"
    );
}

#[tokio::test]
async fn a_task_done_by_a_merge_cause_without_label_or_code_link_creates_one_release_annotation() {
    let w = world().await;
    let made = w
        .task(json!({"title": "Merged by rule", "type": "dev"}))
        .await;
    // Done by hand: no label, no code link and no cause, so nothing yet.
    let done = w.done(made["key"].as_str().unwrap()).await;
    w.drain().await;
    assert!(w.annotations("task").await.is_empty(), "no signal yet");
    // The status event that carries the `merged` cause is the only signal.
    w.status_changed_by_merge(&made).await;
    w.drain().await;
    let found = w.annotations("task").await;
    assert_eq!(found.len(), 1, "{found:?}");
    let id: uuid::Uuid = made["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(found[0].0, format!("task:{id}"));
    assert_eq!(found[0].2, "Merged by rule");
    assert_eq!(
        found[0].1.to_string(),
        done["completed_at"]
            .as_str()
            .unwrap()
            .parse::<wrapt_core::Timestamp>()
            .unwrap()
            .to_string()
    );
    // A second cause event creates nothing more.
    w.status_changed_by_merge(&made).await;
    w.drain().await;
    assert_eq!(w.annotations("task").await.len(), 1);
    assert_eq!(w.created_events().await, 1);
}

#[tokio::test]
async fn a_restricted_task_makes_a_placeholder_change() {
    let w = world().await;
    let secret = w
        .task(json!({
            "title": "Unannounced pricing change", "type": "dev", "labels": ["release"],
            "visibility": "restricted", "principals": [MAYA.as_uuid()],
        }))
        .await;
    w.done(secret["key"].as_str().unwrap()).await;
    w.drain().await;
    assert_eq!(w.annotations("task").await.len(), 1);
    // The event is a placeholder: no label, no ref.
    let payload: Value = sqlx::query_scalar(
        "SELECT payload FROM events.outbox WHERE type = 'product.annotation.created'",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(payload["restricted"], true);
    assert_eq!(payload["label"], "Restricted change");
    assert!(payload["ref"].is_null(), "{payload}");
    assert!(!payload.to_string().contains("pricing"));
    // The graph entity carries the placeholder title.
    let title: String = sqlx::query_scalar(
        "SELECT e.title FROM graph.entity e JOIN analytics.annotation a ON a.id = e.id",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(title, "Restricted change");
    // Tom cannot read the task and sees the placeholder; Maya sees it in full.
    let (_, tom) = w.call(&w.tom, "GET", LIST, LIST, None, None).await;
    assert_eq!(tom["items"][0]["label"], "Restricted change");
    assert_eq!(tom["items"][0]["restricted"], true);
    let (_, maya) = w.call(&w.maya, "GET", LIST, LIST, None, None).await;
    assert_eq!(maya["items"][0]["label"], "Unannounced pricing change");
}

#[tokio::test]
async fn the_annotation_title_follows_the_source_tasks_visibility() {
    let w = world().await;
    let made = w
        .task(json!({"title": "Unannounced pricing change", "type": "dev", "labels": ["release"]}))
        .await;
    let key = made["key"].as_str().unwrap().to_owned();
    w.done(&key).await;
    w.drain().await;
    let annotation: uuid::Uuid = sqlx::query_scalar("SELECT id FROM analytics.annotation")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    // A member shares the task (an admin would be its producer, who can only narrow); the chip resolves through the graph.
    let chip_title = || async {
        let (status, chip) = w
            .call(
                &w.maya,
                "GET",
                "/api/v1/refs/{ref}",
                &format!("/api/v1/refs/annotation:{annotation}"),
                None,
                None,
            )
            .await;
        assert_eq!(status, 200, "{chip}");
        chip["title"].as_str().unwrap().to_owned()
    };
    assert_eq!(chip_title().await, "Unannounced pricing change");
    let set = |body: Value| {
        let uri = format!("/api/v1/tasks/{key}:setVisibility");
        let w = &w;
        async move {
            let (status, task) = w
                .call(
                    &w.tom,
                    "POST",
                    "/api/v1/tasks/{key}:setVisibility",
                    &uri,
                    Some(body),
                    None,
                )
                .await;
            assert_eq!(status, 200, "{task}");
            w.drain().await;
        }
    };
    set(json!({"visibility": "restricted", "principals": [TOM.as_uuid()]})).await;
    assert_eq!(chip_title().await, "Restricted change");
    // Widened again, the title comes back.
    set(json!({"visibility": "org", "principals": []})).await;
    assert_eq!(chip_title().await, "Unannounced pricing change");
}

#[tokio::test]
async fn a_marketing_task_on_its_launch_date_creates_one_campaign_annotation() {
    let w = world().await;
    // The `mkt` type carries `launch_date` since the Campaigns CM1 Tasks migration
    // (`20261102120000_mkt_fields.sql`); nothing to define here.
    let today =
        w.t.clock
            .now()
            .as_jiff()
            .to_zoned(jiff::tz::TimeZone::UTC)
            .date();
    let tomorrow = today.tomorrow().unwrap();
    let launched = w
        .task(json!({"title": "Spring webinar series", "type": "mkt", "custom": {"launch_date": today.to_string()}}))
        .await;
    w.task(json!({"title": "Later campaign", "type": "mkt", "custom": {"launch_date": tomorrow.to_string()}}))
        .await;
    w.task(json!({"title": "A dev task", "type": "dev"})).await;

    let service = wrapt_analytics::service(wrapt_analytics::AnalyticsDeps {
        db: w.t.app.platform.db.clone(),
        graph: w.t.app.platform.graph.clone(),
        events: w.t.app.platform.events.clone(),
        identity: w.t.app.platform.identity.clone(),
        settings: w.t.app.platform.settings.clone(),
        clock: w.t.app.platform.clock.clone(),
        clickhouse: None,
        archive: None,
        jobs: w.t.app.platform.late_jobs.clone(),
    });
    let tasks = w.tasks_service();
    let cx = wrapt_core::Ctx::system("analytics.tests", w.t.clock.clone());
    assert_eq!(service.run_campaigns(&cx, tasks.as_ref()).await.unwrap(), 1);
    let found = w.annotations("campaign").await;
    assert_eq!(found.len(), 1, "{found:?}");
    let id: uuid::Uuid = launched["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(found[0].0, format!("campaign:{id}"));
    assert_eq!(found[0].1.to_string(), format!("{today}T00:00:00Z"));
    assert_eq!(found[0].2, "Spring webinar series");
    assert_eq!(
        found[0].3.as_deref(),
        Some(launched["key"].as_str().unwrap())
    );
    assert_eq!(found[0].5, Some(id));
    let kind: String =
        sqlx::query_scalar("SELECT kind FROM analytics.annotation WHERE origin = 'campaign'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(kind, "campaign");
    // A rerun creates nothing; tomorrow's campaign is annotated when its day comes.
    assert_eq!(service.run_campaigns(&cx, tasks.as_ref()).await.unwrap(), 0);
    w.t.clock.advance(jiff::SignedDuration::from_hours(24));
    assert_eq!(service.run_campaigns(&cx, tasks.as_ref()).await.unwrap(), 1);
    assert_eq!(w.annotations("campaign").await.len(), 2);
}

#[tokio::test]
async fn a_task_sourced_from_a_campaign_gets_no_annotation_from_the_job() {
    let w = world().await;
    let today =
        w.t.clock
            .now()
            .as_jiff()
            .to_zoned(jiff::tz::TimeZone::UTC)
            .date();
    let custom = json!({"launch_date": today.to_string()});
    let from_campaign = w
        .task(json!({"title": "Spring webinar series", "type": "mkt", "custom": custom}))
        .await;
    let plain = w
        .task(json!({"title": "Plain campaign task", "type": "mkt", "custom": custom}))
        .await;
    // The task came from a Campaigns campaign (its source reference is the `MC-` key); another
    // `mkt` task with a note as its source is still annotated.
    sqlx::query("UPDATE tasks.task SET source_ref = 'MC-7' WHERE id = $1")
        .bind(
            from_campaign["id"]
                .as_str()
                .unwrap()
                .parse::<uuid::Uuid>()
                .unwrap(),
        )
        .execute(w.t.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE tasks.task SET source_ref = 'N-3' WHERE id = $1")
        .bind(plain["id"].as_str().unwrap().parse::<uuid::Uuid>().unwrap())
        .execute(w.t.test.admin())
        .await
        .unwrap();

    let service = wrapt_analytics::service(wrapt_analytics::AnalyticsDeps {
        db: w.t.app.platform.db.clone(),
        graph: w.t.app.platform.graph.clone(),
        events: w.t.app.platform.events.clone(),
        identity: w.t.app.platform.identity.clone(),
        settings: w.t.app.platform.settings.clone(),
        clock: w.t.app.platform.clock.clone(),
        clickhouse: None,
        archive: None,
        jobs: w.t.app.platform.late_jobs.clone(),
    });
    let tasks = w.tasks_service();
    let cx = wrapt_core::Ctx::system("analytics.tests", w.t.clock.clone());
    assert_eq!(service.run_campaigns(&cx, tasks.as_ref()).await.unwrap(), 1);
    let found = w.annotations("campaign").await;
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].2, "Plain campaign task");
}

fn plain_service(w: &World) -> wrapt_analytics::Service {
    wrapt_analytics::service(wrapt_analytics::AnalyticsDeps {
        db: w.t.app.platform.db.clone(),
        graph: w.t.app.platform.graph.clone(),
        events: w.t.app.platform.events.clone(),
        identity: w.t.app.platform.identity.clone(),
        settings: w.t.app.platform.settings.clone(),
        clock: w.t.app.platform.clock.clone(),
        clickhouse: None,
        archive: None,
        jobs: w.t.app.platform.late_jobs.clone(),
    })
}

fn launch_annotation(source: uuid::Uuid) -> wrapt_analytics_api::AutoAnnotation {
    wrapt_analytics_api::AutoAnnotation {
        dedupe_key: "campaign-launch:MC-9".to_owned(),
        kind: wrapt_analytics_api::AnnotationKind::Campaign,
        origin: wrapt_analytics_api::AnnotationOrigin::Campaign,
        namespace: None,
        at: "2026-10-27T09:00:00Z".parse().unwrap(),
        ends_at: None,
        scope: wrapt_analytics_api::AnnotationScope::default(),
        reference: Some("MC-9".to_owned()),
        label: "Launch of Spring webinars".to_owned(),
        source_entity_id: Some(source),
    }
}

/// Campaigns inserts its launch annotation bound to the campaign's graph entity. Any graph
/// entity works as the source (here a task stands in for it), so the reads of Analytics apply the
/// entity's visibility: a restricted source gives a placeholder everywhere.
#[tokio::test]
async fn an_annotation_bound_to_a_restricted_source_is_a_placeholder_for_everyone_else() {
    use wrapt_analytics_api::AnnotationService;
    let w = world().await;
    let secret = w
        .task(json!({
            "title": "Secret launch", "type": "mkt",
            "visibility": "restricted", "principals": [MAYA.as_uuid()],
        }))
        .await;
    let source: uuid::Uuid = secret["id"].as_str().unwrap().parse().unwrap();
    let service = plain_service(&w);
    let system = wrapt_core::Ctx::system("campaigns.tests", w.t.clock.clone());
    let made = service
        .insert_if_absent(&system, launch_annotation(source))
        .await
        .unwrap()
        .expect("inserted");
    // The same dedupe key again inserts nothing.
    assert!(
        service
            .insert_if_absent(&system, launch_annotation(source))
            .await
            .unwrap()
            .is_none()
    );
    // The graph title and the event are placeholders from the start.
    let title: String = sqlx::query_scalar("SELECT title FROM graph.entity WHERE id = $1")
        .bind(made.id)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(title, "Restricted change");
    let payload: Value = sqlx::query_scalar(
        "SELECT payload FROM events.outbox WHERE type = 'product.annotation.created'",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(payload["restricted"], true);
    assert!(!payload.to_string().contains("Spring"), "{payload}");
    assert!(!payload.to_string().contains("MC-9"), "{payload}");
    // Tom cannot read the source: the list and the single read are the placeholder, with no
    // source id and no reference. Maya sees it in full.
    let (_, tom) = w.call(&w.tom, "GET", LIST, LIST, None, None).await;
    assert_eq!(tom["items"][0]["label"], "Restricted change");
    assert_eq!(tom["items"][0]["restricted"], true);
    assert!(tom["items"][0]["ref"].is_null(), "{tom}");
    assert!(tom["items"][0]["source_entity_id"].is_null(), "{tom}");
    let one = format!("{LIST}/{}", made.id);
    let (status, tom_one) = w
        .call(
            &w.tom,
            "GET",
            "/api/v1/analytics/annotations/{id}",
            &one,
            None,
            None,
        )
        .await;
    assert_eq!(status, 200, "{tom_one}");
    assert_eq!(tom_one["restricted"], true);
    assert_eq!(tom_one["label"], "Restricted change");
    let (_, maya) = w.call(&w.maya, "GET", LIST, LIST, None, None).await;
    assert_eq!(maya["items"][0]["label"], "Launch of Spring webinars");
    assert_eq!(maya["items"][0]["restricted"], false);
    // Tom's graph reads of the annotation do not lead to the source; Maya's do.
    let links_uri = format!("/api/v1/refs/annotation:{}/links", made.id);
    let (status, tom_links) = w
        .call(
            &w.tom,
            "GET",
            "/api/v1/refs/{ref}/links",
            &links_uri,
            None,
            None,
        )
        .await;
    assert_eq!(status, 200, "{tom_links}");
    assert!(
        !tom_links
            .to_string()
            .contains(secret["key"].as_str().unwrap()),
        "{tom_links}"
    );
    assert!(
        tom_links["groups"].as_array().is_none_or(Vec::is_empty),
        "{tom_links}"
    );
    let (_, maya_links) = w
        .call(
            &w.maya,
            "GET",
            "/api/v1/refs/{ref}/links",
            &links_uri,
            None,
            None,
        )
        .await;
    assert_eq!(
        maya_links["groups"].as_array().map_or(0, Vec::len),
        1,
        "{maya_links}"
    );
}

/// A source made restricted after the annotation exists: the module that owns the source calls
/// `retitle_for_source`, and the title and reads follow (Tasks' own changes arrive by event).
#[tokio::test]
async fn restricting_the_source_later_retitles_the_annotation_through_the_service() {
    use wrapt_analytics_api::AnnotationService;
    let w = world().await;
    let made = w.task(json!({"title": "Open launch", "type": "mkt"})).await;
    let key = made["key"].as_str().unwrap().to_owned();
    let source: uuid::Uuid = made["id"].as_str().unwrap().parse().unwrap();
    let service = plain_service(&w);
    let system = wrapt_core::Ctx::system("campaigns.tests", w.t.clock.clone());
    let annotation = service
        .insert_if_absent(&system, launch_annotation(source))
        .await
        .unwrap()
        .unwrap();
    let title = || async {
        sqlx::query_scalar::<_, String>("SELECT title FROM graph.entity WHERE id = $1")
            .bind(annotation.id)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap()
    };
    assert_eq!(title().await, "Launch of Spring webinars");
    let (_, tom) = w.call(&w.tom, "GET", LIST, LIST, None, None).await;
    assert_eq!(tom["items"][0]["label"], "Launch of Spring webinars");
    // Tom restricts the task to himself (no events are drained: the service does the retitle).
    let (status, body) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/tasks/{key}:setVisibility",
            &format!("/api/v1/tasks/{key}:setVisibility"),
            Some(json!({"visibility": "restricted", "principals": [TOM.as_uuid()]})),
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");
    // The graph title is stale until the call.
    assert_eq!(title().await, "Launch of Spring webinars");
    // Only the system principal may ask.
    let member = wrapt_core::Ctx::builder(
        wrapt_core::Actor::User { user_id: MAYA },
        wrapt_core::principal::Principal::new(
            MAYA,
            wrapt_core::principal::Role::Admin,
            wrapt_core::principal::PrincipalKind::Session,
        ),
        w.t.clock.clone(),
    )
    .build()
    .unwrap();
    assert!(matches!(
        service
            .retitle_for_source(&member, source)
            .await
            .unwrap_err(),
        wrapt_analytics_api::AnalyticsError::Forbidden
    ));
    assert_eq!(
        service.retitle_for_source(&system, source).await.unwrap(),
        1
    );
    assert_eq!(title().await, "Restricted change");
    // Widened again, the title comes back; a source with no annotations visits none.
    let (status, body) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/tasks/{key}:setVisibility",
            &format!("/api/v1/tasks/{key}:setVisibility"),
            Some(json!({"visibility": "org", "principals": []})),
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        service.retitle_for_source(&system, source).await.unwrap(),
        1
    );
    assert_eq!(title().await, "Launch of Spring webinars");
    assert_eq!(
        service
            .retitle_for_source(&system, uuid::Uuid::now_v7())
            .await
            .unwrap(),
        0
    );
}

/// ADR-0112 decision 4: the producers of automatic annotations are wired with the
/// project directory, so a new annotation carries its source entity's project, through the real
/// task consumer and the real campaign job, after the first-project backfill ran.
#[tokio::test]
async fn automatic_annotations_carry_their_source_entitys_project_after_the_backfill() {
    use wrapt_jobs::JobDraft;
    use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

    let w = world().await;
    let halcyon = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, 'halcyon', 'Halcyon')")
        .bind(halcyon)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    // The backfill has run (nothing to adopt yet): what is created afterwards must be stamped.
    let p = &w.t.app.platform;
    let cx = wrapt_core::Ctx::system("analytics.tests", w.t.clock.clone());
    wrapt_analytics::run_project_backfill(
        &wrapt_analytics::AnalyticsDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            events: p.events.clone(),
            identity: p.identity.clone(),
            settings: p.settings.clone(),
            clock: p.clock.clone(),
            clickhouse: None,
            archive: None,
            jobs: p.late_jobs.clone(),
        },
        &cx,
    )
    .await
    .unwrap();
    let assign = |entity: uuid::Uuid| {
        let pool = w.t.test.admin().clone();
        async move {
            sqlx::query("UPDATE graph.entity SET project_id = $2 WHERE id = $1")
                .bind(entity)
                .bind(halcyon)
                .execute(&pool)
                .await
                .unwrap();
        }
    };
    let project_of = |origin: &'static str| {
        let pool = w.t.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, Option<uuid::Uuid>>(
                "SELECT project_id FROM analytics.annotation WHERE origin = $1",
            )
            .bind(origin)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };

    // The done-task consumer.
    let release = w
        .task(json!({"title": "Halcyon release", "type": "dev", "labels": ["Release"]}))
        .await;
    assign(release["id"].as_str().unwrap().parse().unwrap()).await;
    w.done(release["key"].as_str().unwrap()).await;
    w.drain().await;
    assert_eq!(
        project_of("task").await,
        Some(halcyon),
        "the consumer's annotation"
    );

    // The campaign source job.
    let today =
        w.t.clock
            .now()
            .as_jiff()
            .to_zoned(jiff::tz::TimeZone::UTC)
            .date();
    let launch = w
        .task(json!({"title": "Halcyon webinar", "type": "mkt", "custom": {"launch_date": today.to_string()}}))
        .await;
    assign(launch["id"].as_str().unwrap().parse().unwrap()).await;
    w.t.app
        .jobs
        .sync(&p.db, &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    let mut tx = wrapt_db::Tx::begin(&p.db, wrapt_analytics::SCHEMA, &cx)
        .await
        .unwrap();
    w.t.app
        .jobs
        .enqueue(
            &mut tx,
            JobDraft::new(wrapt_analytics::CAMPAIGNS_KIND, &json!({})),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    drain_until_idle(&w.t.app.jobs, w.t.test.db(), DrainOptions::new())
        .await
        .unwrap();
    assert_eq!(
        project_of("campaign").await,
        Some(halcyon),
        "the job's annotation"
    );
}
