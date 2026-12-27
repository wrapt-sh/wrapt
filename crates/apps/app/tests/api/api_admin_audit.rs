//! G1: audit routes through the HTTP stack, checked against the live OpenAPI document.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use axum::body::Body;
use axum::http::{HeaderMap, Request, header};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use std::sync::Arc;
use support::settings::SettingsApi;
use uuid::Uuid;
use wrapt_app::http::admin::AuditExportLimit;
use wrapt_core::auth::{AuthFuture, Authenticated, Authenticator, Credentials};
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_http::{HttpApp, HttpContext};

const LIST: &str = "/api/v1/admin/audit";
const ITEM: &str = "/api/v1/admin/audit/{id}";
const EXPORT: &str = "/api/v1/admin/audit:export";
const TYPES: &str = "/api/v1/admin/events/types";

fn template(path: &str) -> &str {
    if path.starts_with(&format!("{LIST}/")) {
        ITEM
    } else {
        path
    }
}

async fn check_on(
    api: &SettingsApi,
    app: &HttpApp,
    request: Request<Body>,
    status: u16,
) -> (Value, HeaderMap) {
    let method = request.method().to_string();
    let path = request.uri().path().to_owned();
    let response = support::send(app, request, None).await;
    let got = response.status().as_u16();
    let headers = response.headers().clone();
    let text = support::body_text(response).await;
    assert_eq!(got, status, "{method} {path}: {text}");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let content = headers[header::CONTENT_TYPE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let body = if content == "application/json" || content == "application/problem+json" {
        serde_json::from_str(&text).unwrap()
    } else {
        Value::String(text)
    };
    api.spec
        .check(&method, template(&path), status, content, &body);
    (body, headers)
}

async fn check(api: &SettingsApi, request: Request<Body>, status: u16) -> (Value, HeaderMap) {
    check_on(api, &api.app, request, status).await
}

fn export(api: &SettingsApi, body: Value, cap: Option<u32>) -> Request<Body> {
    assert!(api.spec.request_errors("POST", EXPORT, &body).is_empty());
    let mut request = api.maya.request("POST", EXPORT, Some(body));
    request
        .headers_mut()
        .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    if let Some(cap) = cap {
        request.extensions_mut().insert(AuditExportLimit(cap));
    }
    request
}

async fn seed(api: &SettingsApi) {
    for (n, category, actor_type, action, outcome) in [
        (1, "security", "user", "test.token.created", "success"),
        (2, "domain_write", "agent", "test.task.updated", "success"),
        (
            3,
            "sensitive_read",
            "integration",
            "test.task.read",
            "denied",
        ),
        (4, "agent_call", "agent", "test.task.read", "failed"),
        (5, "security", "system", "test.system.started", "success"),
    ] {
        let table = if category == "agent_call" {
            "audit.agent_call"
        } else {
            "audit.entry"
        };
        sqlx::query(AssertSqlSafe(format!("INSERT INTO {table} \
            (id,occurred_at,category,action,outcome,actor,actor_user_id,agent_ref,subject_ref,subject_id,correlation_id,request_id,ip,user_agent,details) \
            VALUES ($1,'2026-10-25T12:00:00Z',$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,'203.0.113.7','Wrapt test',$12)")))
            .bind(Uuid::from_u128(n)).bind(category).bind(action).bind(outcome)
            .bind(json!({"type":actor_type,"user_id":support::MAYA}))
            .bind(if n <= 2 || n == 4 { support::MAYA.as_uuid() } else {support::TOM.as_uuid()})
            .bind((actor_type=="agent").then_some("TH-1"))
            .bind(if n==5 {"T-2"}else{"T-1"}).bind(Uuid::from_u128(9))
            .bind(Uuid::from_u128(30)).bind(Uuid::from_u128(40).to_string())
            .bind(json!({"formula":"=SUM(1)","field":"a,\"b\"\r\nc"}))
            .execute(api.t.test.admin()).await.unwrap();
    }
}

struct Agent;
impl Authenticator for Agent {
    fn authenticate<'a>(&'a self, _: &'a Credentials) -> AuthFuture<'a> {
        Box::pin(async {
            Ok(Authenticated {
                principal: Arc::new(Principal::new(
                    support::MAYA,
                    Role::Admin,
                    PrincipalKind::Agent,
                )),
                credential_id: Uuid::from_u128(99),
                access_fingerprint: "audit-test".into(),
                csrf_token: None,
            })
        })
    }
}

#[tokio::test]
async fn every_route_refuses_anonymous_members_agent_principals_and_unscoped_tokens() {
    let api = SettingsApi::new().await;
    let cx = support::session_cx(&api.t, support::MAYA, Role::Admin, 0);
    let token = api
        .t
        .app
        .platform
        .identity
        .tokens()
        .create(
            &cx,
            wrapt_identity::CreatePat {
                name: "Audit scope test".into(),
                scopes: Some(vec!["tasks:read".parse().unwrap()]),
                expires_in_days: Some(1),
            },
        )
        .await
        .unwrap();
    let parts = wrapt_app::http::api_router(&api.t.app, &wrapt_app::http::Readiness::new())
        .split()
        .unwrap();
    let agent = wrapt_http::layers::apply(
        parts.router,
        &parts.routes,
        Arc::new(HttpContext::new(
            api.t.app.platform.http.clone(),
            Arc::new(Agent),
            api.t.clock.clone(),
        )),
    );
    for (method, path, body) in [
        ("GET", LIST.to_owned(), None),
        ("GET", format!("{LIST}/{}", Uuid::nil()), None),
        ("POST", EXPORT.to_owned(), Some(json!({"format":"csv"}))),
        ("GET", TYPES.to_owned(), None),
    ] {
        let bytes = body
            .as_ref()
            .map_or_else(Vec::new, |b| serde_json::to_vec(b).unwrap());
        let anonymous = || {
            Request::builder()
                .method(method)
                .uri(&path)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(bytes.clone()))
                .unwrap()
        };
        assert_eq!(
            check(&api, anonymous(), 401).await.0["code"],
            "unauthenticated"
        );
        assert_eq!(
            check(&api, api.tom.request(method, &path, body), 403)
                .await
                .0["code"],
            "forbidden"
        );
        let mut bearer = anonymous();
        bearer.headers_mut().insert(
            header::AUTHORIZATION,
            format!("Bearer {}", token.token).parse().unwrap(),
        );
        assert_eq!(check(&api, bearer, 403).await.0["code"], "forbidden");
        let mut bearer = anonymous();
        bearer.headers_mut().insert(
            header::AUTHORIZATION,
            "Bearer fictional-agent".parse().unwrap(),
        );
        assert_eq!(
            check_on(&api, &agent, bearer, 403).await.0["code"],
            "forbidden"
        );
    }
}

#[tokio::test]
async fn every_filter_normalised_cursors_and_equal_timestamp_pagination() {
    let api = SettingsApi::new().await;
    seed(&api).await;
    for (filter, want) in [
        ("category=security".to_owned(), vec![5, 1]),
        (
            "category=domain_write&category=agent_call".into(),
            vec![4, 2],
        ),
        ("category=domain_write,agent_call".into(), vec![4, 2]),
        (format!("actor_user_id={}", support::MAYA), vec![4, 2, 1]),
        ("actor_type=integration".into(), vec![3]),
        ("actor_type=system".into(), vec![5]),
        ("actor_type=user".into(), vec![1]),
        ("agent_ref=TH-1".into(), vec![4, 2]),
        ("subject_ref=T-2".into(), vec![5]),
        ("action=test.task.read".into(), vec![4, 3]),
        ("action=test.task.*".into(), vec![4, 3, 2]),
        ("outcome=denied".into(), vec![3]),
        ("outcome=failed".into(), vec![4]),
        ("from=2026-10-25T12:00:00Z".into(), vec![5, 4, 3, 2, 1]),
        ("to=2026-10-25T12:00:00Z".into(), vec![]),
        (
            format!(
                "category=domain_write&actor_user_id={}&actor_type=agent&agent_ref=TH-1&subject_ref=T-1&action=test.task.*&outcome=success&from=2026-10-25T11:00:00Z&to=2026-10-25T13:00:00Z",
                support::MAYA
            ),
            vec![2],
        ),
    ] {
        let path = format!("{LIST}?action=test.*&{filter}");
        // An action filter replaces the fixture-only selector rather than repeating it.
        let path = if filter.starts_with("action=") || filter.contains("&action=") {
            format!("{LIST}?{filter}")
        } else {
            path
        };
        let rows = check(&api, api.maya.request("GET", &path, None), 200)
            .await
            .0;
        let ids: Vec<_> = rows["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                Uuid::parse_str(r["id"].as_str().unwrap())
                    .unwrap()
                    .as_u128()
            })
            .collect();
        assert_eq!(ids, want, "{filter}");
        for row in rows["items"].as_array().unwrap() {
            assert!(row.get("ip").is_none() && row.get("user_agent").is_none());
        }
    }
    let mut cursor = None;
    let mut all = Vec::new();
    loop {
        let path = format!(
            "{LIST}?action=test.*&limit=2{}",
            cursor
                .as_ref()
                .map_or_else(String::new, |c| format!("&cursor={c}"))
        );
        let body = check(&api, api.maya.request("GET", &path, None), 200)
            .await
            .0;
        all.extend(
            body["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].clone()),
        );
        cursor = body["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
        let mismatch = format!(
            "{LIST}?action=test.other&cursor={}",
            cursor.as_ref().unwrap()
        );
        assert_eq!(
            check(&api, api.maya.request("GET", &mismatch, None), 400)
                .await
                .0["code"],
            "cursor_mismatch"
        );
    }
    assert_eq!(
        all,
        (1..=5)
            .rev()
            .map(|n| json!(Uuid::from_u128(n)))
            .collect::<Vec<_>>()
    );
    let first = check(
        &api,
        api.maya.request(
            "GET",
            &format!("{LIST}?category=domain_write,agent_call&limit=1"),
            None,
        ),
        200,
    )
    .await
    .0;
    let path = format!(
        "{LIST}?category=agent_call&category=domain_write&category=agent_call&limit=2&cursor={}",
        first["next_cursor"].as_str().unwrap()
    );
    assert_eq!(
        check(&api, api.maya.request("GET", &path, None), 200)
            .await
            .0["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn invalid_query_errors_name_each_parameter() {
    let api = SettingsApi::new().await;
    for (q, name) in [
        ("actor_user_id=bad", "actor_user_id"),
        ("category=bad", "category"),
        ("category=", "category"),
        ("actor_type=bad", "actor_type"),
        ("outcome=bad", "outcome"),
        ("from=bad", "from"),
        ("to=bad", "to"),
        ("from=2026-10-25T12:00:00Z&to=2026-10-25T12:00:00Z", "to"),
        ("from=2026-10-26T12:00:00Z&to=2026-10-25T12:00:00Z", "to"),
        ("limit=0", "limit"),
        ("limit=201", "limit"),
        ("limit=-1", "limit"),
        ("limit=bad", "limit"),
        ("limit=1&limit=2", "limit"),
        ("cursor=bad", "cursor"),
        ("cursor=", "cursor"),
        ("actor_type=user&actor_type=agent", "actor_type"),
        ("surprise=x", "surprise"),
        ("action=test.*.read", "action"),
        ("action=.*", "action"),
        ("action=", "action"),
        ("agent_ref=", "agent_ref"),
        ("subject_ref=", "subject_ref"),
    ] {
        let body = check(
            &api,
            api.maya.request("GET", &format!("{LIST}?{q}"), None),
            400,
        )
        .await
        .0;
        assert_eq!(body["code"], "invalid_query", "{q}: {body}");
        assert!(body.to_string().contains(name), "{body}");
    }
    assert_eq!(
        check(
            &api,
            api.maya.request("GET", &format!("{LIST}/bad"), None),
            400
        )
        .await
        .0["code"],
        "invalid_query"
    );
    for body in [
        json!({"format":"csv","from":"bad"}),
        json!({"format":"csv","category":["bad"]}),
        json!({"format":"csv","actor_user_id":"bad"}),
        json!({"format":"xml"}),
        json!({}),
        json!([]),
        json!({"format":"csv","limit":"1"}),
        json!({"format":"csv","cursor":"bad"}),
        json!({"format":"csv","category":"security"}),
        json!({"format":"csv","category":[1]}),
        json!({"format":"csv","actor_type":1}),
    ] {
        assert_eq!(
            check(&api, api.maya.request("POST", EXPORT, Some(body)), 400)
                .await
                .0["code"],
            "invalid_query"
        );
    }
}

async fn event(api: &SettingsApi, n: u128, cause: Option<u128>, acl: Value) {
    sqlx::query(AssertSqlSafe("INSERT INTO events.outbox (id,type,schema_version,module,actor,subject_ref,subject_id,subject_version,payload,facets,acl,causation_id,correlation_id,feed_seq) \
        VALUES ($1,'tasks.task.updated',1,'tasks',$2,'T-1',$3,2,'{\"changes\":{\"status\":\"done\"}}','{\"status\":\"done\"}',$4,$5,$6,$7)"))
        .bind(Uuid::from_u128(n)).bind(json!({"type":"user","user_id":support::MAYA})).bind(Uuid::from_u128(9))
        .bind(acl).bind(cause.map(Uuid::from_u128)).bind(Uuid::from_u128(30)).bind(i64::try_from(n).unwrap())
        .execute(api.t.test.admin()).await.unwrap();
}

#[tokio::test]
async fn details_security_event_chain_payload_visibility_expired_none_and_unknown() {
    let api = SettingsApi::new().await;
    seed(&api).await;
    let org = json!({"visibility":"org","principals":[],"data_class":null});
    for (n, c) in [
        (100, None),
        (101, Some(100)),
        (102, Some(101)),
        (103, Some(102)),
    ] {
        event(&api, n, c, org.clone()).await;
    }
    sqlx::query(AssertSqlSafe(
        "UPDATE audit.entry SET event_id=$1 WHERE id=$2",
    ))
    .bind(Uuid::from_u128(102))
    .bind(Uuid::from_u128(2))
    .execute(api.t.test.admin())
    .await
    .unwrap();
    sqlx::query(AssertSqlSafe("INSERT INTO audit.entry (id,category,action,outcome,actor,event_id) VALUES ($1,'domain_write','tasks.task.updated','success','{}',$2)"))
        .bind(Uuid::from_u128(50)).bind(Uuid::from_u128(100)).execute(api.t.test.admin()).await.unwrap();
    let path = format!("{LIST}/{}", Uuid::from_u128(2));
    let body = check(&api, api.maya.request("GET", &path, None), 200)
        .await
        .0;
    assert_eq!(body["event_state"], "available");
    assert_eq!(body["event"]["payload"]["changes"]["status"], "done");
    assert_eq!(body["event"]["facets"]["status"], "done");
    assert_eq!(body["event"]["payload_hidden"], false);
    assert_eq!(
        body["causes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].clone())
            .collect::<Vec<_>>(),
        [json!(Uuid::from_u128(100)), json!(Uuid::from_u128(101))]
    );
    assert_eq!(
        body["causes"][0]["audit_entry_id"],
        json!(Uuid::from_u128(50))
    );
    assert_eq!(body["effects"][0]["id"], json!(Uuid::from_u128(103)));
    assert_eq!(body["entry"]["request_id"], json!(Uuid::from_u128(40)));
    assert_eq!(body["entry"]["ip"], "203.0.113.7");
    for acl in [
        json!({"visibility":"org","principals":[],"data_class":"crm.pii"}),
        json!({"visibility":"restricted","principals":[support::TOM],"data_class":null}),
        json!({"visibility":"org","principals":[],"data_class":"unknown"}),
    ] {
        sqlx::query(AssertSqlSafe("UPDATE events.outbox SET acl=$1 WHERE id=$2"))
            .bind(acl)
            .bind(Uuid::from_u128(102))
            .execute(api.t.test.admin())
            .await
            .unwrap();
        let hidden = check(&api, api.maya.request("GET", &path, None), 200)
            .await
            .0;
        assert_eq!(hidden["event"]["payload_hidden"], true);
        assert!(hidden["event"]["payload"].is_null() && hidden["event"]["facets"].is_null());
        assert_eq!(hidden["entry"]["details"], body["entry"]["details"]);
    }
    sqlx::query(AssertSqlSafe("DELETE FROM events.outbox WHERE id=$1"))
        .bind(Uuid::from_u128(102))
        .execute(api.t.test.admin())
        .await
        .unwrap();
    let expired = check(&api, api.maya.request("GET", &path, None), 200)
        .await
        .0;
    assert_eq!(expired["event_state"], "expired");
    assert!(expired["event"].is_null());
    for n in [1, 4] {
        let row = check(
            &api,
            api.maya
                .request("GET", &format!("{LIST}/{}", Uuid::from_u128(n)), None),
            200,
        )
        .await
        .0;
        assert_eq!(row["event_state"], "none");
        assert!(row["event"].is_null());
        assert_eq!(row["related"].as_array().unwrap().len(), 4);
    }
    assert_eq!(
        check(
            &api,
            api.maya
                .request("GET", &format!("{LIST}/{}", Uuid::nil()), None),
            404
        )
        .await
        .0["code"],
        "not_found"
    );
}

/// Maya holds `class` from now on (a fictional grant).
async fn grant(api: &SettingsApi, class: &str) {
    sqlx::query(
        "INSERT INTO identity.\"grant\" (id, principal_kind, principal_id, data_class, reason, granted_by, granted_at) \
         VALUES ($1, 'user', $2, $3, 'fictional test grant', $2, now())",
    )
    .bind(Uuid::now_v7())
    .bind(support::MAYA.as_uuid())
    .bind(class)
    .execute(api.t.test.admin())
    .await
    .unwrap();
    // the grants of a credential are cached for 30 seconds
    api.t.app.platform.identity.evict_cached_user(support::MAYA);
}

#[tokio::test]
async fn the_payload_of_a_multi_class_event_needs_every_class_of_its_snapshot() {
    let api = SettingsApi::new().await;
    seed(&api).await;
    // the event's snapshot lists two classes; the audit entry 2 points at it
    event(
        &api,
        102,
        None,
        json!({"visibility":"org","principals":[],"data_class":"revenue","data_classes":["revenue","crm.pii"]}),
    )
    .await;
    sqlx::query(AssertSqlSafe(
        "UPDATE audit.entry SET event_id=$1 WHERE id=$2",
    ))
    .bind(Uuid::from_u128(102))
    .bind(Uuid::from_u128(2))
    .execute(api.t.test.admin())
    .await
    .unwrap();
    let path = format!("{LIST}/{}", Uuid::from_u128(2));
    let payload_hidden = || async {
        check(&api, api.maya.request("GET", &path, None), 200)
            .await
            .0["event"]["payload_hidden"]
            .as_bool()
            .unwrap()
    };

    assert!(payload_hidden().await, "no class");
    grant(&api, "revenue").await;
    assert!(
        payload_hidden().await,
        "the primary class alone is not enough"
    );
    grant(&api, "crm.pii").await;
    assert!(!payload_hidden().await, "both classes");
}

#[tokio::test]
async fn exports_quote_csv_escape_formulas_omit_personal_fields_and_audit_exactly_the_file_rows() {
    let api = SettingsApi::new().await;
    seed(&api).await;
    // Both ordinary fields and string values within CSV details are formula-safe.
    sqlx::query(AssertSqlSafe(
        "UPDATE audit.entry SET subject_ref='=SUM(1)' WHERE id=$1",
    ))
    .bind(Uuid::from_u128(1))
    .execute(api.t.test.admin())
    .await
    .unwrap();
    for format in ["csv", "jsonl"] {
        let body = json!({"format":format,"action":"test.token.created"});
        let (file, headers) = check(&api, export(&api, body, Some(1)), 200).await;
        let text = file.as_str().unwrap();
        assert_eq!(
            headers[header::CONTENT_TYPE],
            if format == "csv" {
                "text/csv; charset=utf-8"
            } else {
                "application/x-ndjson"
            }
        );
        let extension = if format == "csv" { "csv" } else { "jsonl" };
        let date = api.t.clock.now().to_string()[..10].to_owned();
        assert_eq!(
            headers[header::CONTENT_DISPOSITION],
            format!("attachment; filename=\"wrapt-audit-{date}.{extension}\"")
        );
        assert!(!text.contains("203.0.113.7") && !text.contains("Wrapt test"));
        assert!(!text.contains("ip,") && !text.contains("user_agent"));
        if format == "csv" {
            assert!(text.starts_with("occurred_at,category,action,outcome,actor_type,actor_user_id,agent_ref,subject_ref,subject_id,event_id,correlation_id,request_id,details\r\n"));
            assert!(text.contains(",'=SUM(1),"), "{text}");
            assert!(text.contains("\"\"formula\"\":\"\"'=SUM(1)\"\""), "{text}");
        } else {
            let lines: Vec<Value> = text
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
            assert_eq!(lines.len(), 1);
            assert_eq!(lines[0]["actor_type"], "user");
            assert!(lines[0].get("actor").is_none() && lines[0].get("ip").is_none());
            assert_eq!(lines[0]["details"]["formula"], "=SUM(1)");
            assert_eq!(lines[0].as_object().unwrap().len(), 13);
        }
        let audit = check(
            &api,
            api.maya
                .request("GET", &format!("{LIST}?action=audit.exported"), None),
            200,
        )
        .await
        .0;
        let rows = audit["items"].as_array().unwrap();
        assert_eq!(rows.len(), if format == "csv" { 1 } else { 2 });
        let record = rows
            .iter()
            .find(|r| r["details"]["format"] == format)
            .unwrap();
        assert_eq!(record["category"], "security");
        assert_eq!(
            record["details"],
            json!({"format":format,"rows":1,"filters":["action"]})
        );
    }
    let (file, _) = check(
        &api,
        export(&api, json!({"format":"jsonl","action":"test.*"}), Some(5)),
        200,
    )
    .await;
    let lines = file.as_str().unwrap().lines().count();
    assert_eq!(lines, 5);
    let audit = check(
        &api,
        api.maya.request(
            "GET",
            &format!("{LIST}?action=audit.exported&limit=1"),
            None,
        ),
        200,
    )
    .await
    .0;
    assert_eq!(audit["items"][0]["details"]["rows"], lines);
    let err = check(
        &api,
        export(&api, json!({"format":"csv","action":"test.*"}), Some(4)),
        422,
    )
    .await
    .0;
    assert_eq!(err["code"], "validation_failed");
    assert_eq!(err["errors"][0]["code"], "too_many_rows");
    assert_eq!(err["errors"][0]["field"], "filters");
    assert_eq!(err["errors"][0]["limit"], 4);
    let audit = check(
        &api,
        api.maya
            .request("GET", &format!("{LIST}?action=audit.exported"), None),
        200,
    )
    .await
    .0;
    assert_eq!(audit["items"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn export_step_up_pat_refusal_and_read_only_maintenance_and_sorted_catalogue() {
    let api = SettingsApi::new().await;
    let types = check(&api, api.maya.request("GET", TYPES, None), 200)
        .await
        .0;
    let names: Vec<_> = types["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["type"].as_str().unwrap())
        .collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted);
    assert!(!names.is_empty());
    let expected = api.t.app.platform.events.catalog();
    assert_eq!(expected.len(), names.len());
    for t in types["items"].as_array().unwrap() {
        for name in [
            "type",
            "module",
            "emitter",
            "newest_version",
            "versions",
            "activity",
            "webhook_public",
        ] {
            assert!(t.get(name).is_some());
        }
        assert!(t["versions"][0]["schema"].is_object());
    }
    let cx = support::session_cx(&api.t, support::MAYA, Role::Admin, 0);
    let token = api
        .t
        .app
        .platform
        .identity
        .tokens()
        .create(
            &cx,
            wrapt_identity::CreatePat {
                name: "Audit export test".into(),
                scopes: Some(vec!["harness:admin".parse().unwrap()]),
                expires_in_days: Some(1),
            },
        )
        .await
        .unwrap();
    let bearer = Request::builder()
        .method("POST")
        .uri(EXPORT)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {}", token.token))
        .body(Body::from(r#"{"format":"csv"}"#))
        .unwrap();
    assert_eq!(check(&api, bearer, 403).await.0["code"], "step_up_required");
    let maintenance = api
        .t
        .app
        .platform
        .settings
        .view(&cx, "system.maintenance")
        .await
        .unwrap();
    api.t
        .app
        .platform
        .settings
        .update(
            &cx,
            "system.maintenance",
            wrapt_settings::SettingPatch::Merge(json!({"read_only":true})),
            Some(maintenance.version),
        )
        .await
        .unwrap();
    check(
        &api,
        export(&api, json!({"format":"jsonl","action":"missing"}), None),
        200,
    )
    .await;
    api.t
        .clock
        .advance(jiff::SignedDuration::from_secs(16 * 60));
    assert_eq!(
        check(&api, export(&api, json!({"format":"csv"}), None), 403)
            .await
            .0["code"],
        "step_up_required"
    );
    check(&api, api.maya.request("GET", LIST, None), 200).await;
    let _ = api.t.clock.now();
}
