//! `GET`/`POST /api/v1/admin/grants` and `PATCH /api/v1/admin/grants/{id}` (Admin > Grants):
//! admin with a recent sign-in only, over identity's `list_grants`, `grant_data_class` and
//! `revoke_person_grant`. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::admin::{audit_count, check};
use support::mcp;
use support::settings::SettingsApi;
use support::{MAYA, TOM, session_cx};
use wrapt_core::Clock;
use wrapt_core::Ctx;
use wrapt_core::ErrorCode;
use wrapt_core::HasErrorCode;
use wrapt_core::principal::{DataClass, Role};
use wrapt_identity::GrantTarget;

const LIST: &str = "/api/v1/admin/grants";
const ITEM: &str = "/api/v1/admin/grants/{id}";
const STATUS: &str = "/api/v1/revenue/status";
const SOURCES: &str = "/api/v1/revenue/sources";
const BOOTSTRAP: &str = "/api/v1/bootstrap";

fn req(
    who: &support::settings::Browser,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Request<Body> {
    let mut r = who.request(method, path, body);
    r.headers_mut()
        .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    r
}

fn item(id: &str) -> String {
    format!("{LIST}/{id}")
}

async fn api() -> SettingsApi {
    SettingsApi::new().await
}

async fn rows(api: &SettingsApi) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM identity.\"grant\"")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap()
}

async fn grant_details(api: &SettingsApi, action: &str) -> Vec<Value> {
    sqlx::query_scalar("SELECT details FROM audit.entry WHERE action = $1 ORDER BY occurred_at, id")
        .bind(action)
        .fetch_all(api.t.test.admin())
        .await
        .unwrap()
}

fn maya_cx(api: &SettingsApi) -> Ctx {
    session_cx(&api.t, MAYA, Role::Admin, 60)
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_owner_grants_themselves_revenue_and_it_opens_in_the_same_session() {
    let api = api().await;
    // Maya is an admin with no class: Revenue is closed.
    for path in [STATUS, SOURCES] {
        let body = check(&api, req(&api.maya, "GET", path, None), path, 403).await;
        assert_eq!(body["reason"], "data_class_required", "{body}");
    }
    let created = check(
        &api,
        req(
            &api.maya,
            "POST",
            LIST,
            Some(json!({"user_id": MAYA, "data_class": "revenue", "reason": "monthly_review"})),
        ),
        LIST,
        201,
    )
    .await;
    assert_eq!(created["data_class"], "revenue");
    assert_eq!(created["user_id"], MAYA.as_uuid().to_string());
    assert_eq!(created["reason"], "monthly_review");
    assert_eq!(created["granted_by"]["id"], MAYA.as_uuid().to_string());
    assert!(!created["granted_by"]["name"].as_str().unwrap().is_empty());
    assert!(created["expires_at"].is_null());
    assert!(created["revoked_at"].is_null());

    let list = check(&api, req(&api.maya, "GET", LIST, None), LIST, 200).await;
    let items = list["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], created["id"]);
    assert_eq!(items[0]["granted_by"], created["granted_by"]);
    let boot = check(&api, req(&api.maya, "GET", BOOTSTRAP, None), BOOTSTRAP, 200).await;
    assert!(
        boot["data_classes"]
            .as_array()
            .unwrap()
            .contains(&json!("revenue")),
        "{boot}"
    );
    for path in [STATUS, SOURCES] {
        check(&api, req(&api.maya, "GET", path, None), path, 200).await;
    }

    // A prose reason is kept as a hash and a length in the audit row.
    let prose = check(
        &api,
        req(
            &api.maya,
            "POST",
            LIST,
            Some(json!({"user_id": TOM, "data_class": "crm.pii", "reason": "Support needs to reach customers"})),
        ),
        LIST,
        201,
    )
    .await;
    let rows_created = grant_details(&api, "grant.created").await;
    assert_eq!(rows_created.len(), 2);
    assert_eq!(rows_created[0]["reason"], "monthly_review");
    assert_eq!(rows_created[0]["granted_by"], MAYA.as_uuid().to_string());
    assert!(
        rows_created[1].get("reason").is_none(),
        "{}",
        rows_created[1]
    );
    assert_eq!(rows_created[1]["reason_chars"], 32);
    assert_eq!(
        rows_created[1]["reason_sha256_128"].as_str().unwrap().len(),
        32
    );

    // Revoking closes Revenue again on the same cookie.
    let id = created["id"].as_str().unwrap();
    let revoked = check(
        &api,
        req(
            &api.maya,
            "PATCH",
            &item(id),
            Some(json!({"revoked": true})),
        ),
        ITEM,
        200,
    )
    .await;
    assert_eq!(revoked["id"], created["id"]);
    assert!(revoked["revoked_at"].is_string());
    for path in [STATUS, SOURCES] {
        check(&api, req(&api.maya, "GET", path, None), path, 403).await;
    }
    let after = check(&api, req(&api.maya, "GET", LIST, None), LIST, 200).await;
    assert_eq!(after["items"].as_array().unwrap().len(), 1);
    assert_eq!(after["items"][0]["id"], prose["id"]);
    let revoked_rows = grant_details(&api, "grant.revoked").await;
    assert_eq!(revoked_rows.len(), 1);
    assert_eq!(revoked_rows[0]["revoked_by"], MAYA.as_uuid().to_string());
}

/// A reason shaped like a code but holding a run of seven digits (a ticket number) is one the
/// audit content gate reads as a phone number. It must not fail the grant: the audit row keeps
/// its hash and length, and the grant keeps the text as typed.
#[tokio::test]
async fn a_ticket_number_reason_is_granted_and_audited_as_a_hash() {
    let api = api().await;
    let created = check(
        &api,
        req(
            &api.maya,
            "POST",
            LIST,
            Some(json!({"user_id": TOM, "data_class": "revenue", "reason": "ticket-1234567"})),
        ),
        LIST,
        201,
    )
    .await;
    assert_eq!(created["reason"], "ticket-1234567");
    assert_eq!(rows(&api).await, 1);
    let list = check(&api, req(&api.maya, "GET", LIST, None), LIST, 200).await;
    assert_eq!(list["items"][0]["id"], created["id"]);
    assert_eq!(list["items"][0]["reason"], "ticket-1234567");
    let audited = grant_details(&api, "grant.created").await;
    assert_eq!(audited.len(), 1);
    assert_eq!(audited[0]["grant_id"], created["id"]);
    assert_eq!(audited[0]["granted_by"], MAYA.as_uuid().to_string());
    assert!(audited[0].get("reason").is_none(), "{}", audited[0]);
    assert!(
        !audited[0].to_string().contains("1234567"),
        "{}",
        audited[0]
    );
    assert_eq!(audited[0]["reason_chars"], 14);
    assert_eq!(audited[0]["reason_sha256_128"].as_str().unwrap().len(), 32);
}

#[tokio::test]
async fn a_member_can_neither_read_nor_change_grants() {
    let api = api().await;
    let existing = api
        .t
        .app
        .platform
        .identity
        .grant_data_class(
            &maya_cx(&api),
            GrantTarget::User(TOM),
            DataClass::Revenue,
            "r",
            None,
        )
        .await
        .unwrap();
    let before = rows(&api).await;
    let audit = audit_count(&api, "grant.created").await;
    let revoked = audit_count(&api, "grant.revoked").await;
    let path = item(&existing.id.to_string());
    for (method, p, template, body) in [
        ("GET", LIST.to_owned(), LIST, None),
        (
            "POST",
            LIST.to_owned(),
            LIST,
            Some(json!({"user_id": TOM, "data_class": "revenue", "reason": "mine"})),
        ),
        ("PATCH", path, ITEM, Some(json!({"revoked": true}))),
    ] {
        let body = check(&api, req(&api.tom, method, &p, body), template, 403).await;
        assert_eq!(body["code"], "forbidden", "{method}: {body}");
    }
    assert_eq!(rows(&api).await, before);
    assert_eq!(audit_count(&api, "grant.created").await, audit);
    assert_eq!(audit_count(&api, "grant.revoked").await, revoked);
}

/// The context of a real agent token of Maya on the sandbox listener.
async fn agent_cx(t: &support::TestApp) -> Ctx {
    use std::sync::Arc;
    use wrapt_core::auth::{Authenticator, Authorization, Credentials, Listener};
    use wrapt_core::time::Clock;
    let creds = mcp::agent_with(
        t,
        MAYA,
        "sbx-grants",
        mcp::AgentProfile {
            toolsets: &["core"],
            scopes: &[],
            data_classes: &[],
            resource_limit: None,
            policies: json!({"*": {"mode": "review"}}),
        },
    )
    .await;
    let who = Authenticator::authenticate(
        &t.app.platform.identity,
        &Credentials {
            listener: Listener::Sandbox,
            session: None,
            authorization: Some(Authorization::Bearer(creds.token)),
            client_ip: None,
            sandbox: Some(creds.sandbox),
        },
    )
    .await
    .unwrap();
    let clock: Arc<dyn Clock> = t.clock.clone();
    Ctx::builder(who.actor(), (*who.principal).clone(), clock)
        .build()
        .unwrap()
}

#[tokio::test]
async fn an_agent_of_an_admin_cannot_list_grant_or_revoke() {
    let api = api().await;
    let existing = api
        .t
        .app
        .platform
        .identity
        .grant_data_class(
            &maya_cx(&api),
            GrantTarget::User(TOM),
            DataClass::Revenue,
            "r",
            None,
        )
        .await
        .unwrap();
    let path = item(&existing.id.to_string());
    let routes = [
        ("GET", LIST, LIST, None),
        (
            "POST",
            LIST,
            LIST,
            Some(json!({"user_id": TOM, "data_class": "revenue", "reason": "agent"})),
        ),
        ("PATCH", path.as_str(), ITEM, Some(json!({"revoked": true}))),
    ];
    support::admin::agents_refused(&api, &routes).await;

    let agent = agent_cx(&api.t).await;
    let identity = &api.t.app.platform.identity;
    let forbidden = |e: wrapt_identity::IdentityError| e.error_code();
    assert_eq!(
        identity
            .list_grants(&agent)
            .await
            .map_err(forbidden)
            .unwrap_err(),
        ErrorCode::Forbidden
    );
    assert_eq!(
        identity
            .grant_data_class(
                &agent,
                GrantTarget::User(TOM),
                DataClass::Revenue,
                "x",
                None
            )
            .await
            .map_err(forbidden)
            .unwrap_err(),
        ErrorCode::Forbidden
    );
    assert_eq!(
        identity
            .revoke_person_grant(&agent, existing.id)
            .await
            .map_err(forbidden)
            .unwrap_err(),
        ErrorCode::Forbidden
    );
    assert_eq!(rows(&api).await, 1);
}

#[tokio::test]
async fn after_sixteen_minutes_writes_need_the_step_up_and_reads_still_work() {
    let api = api().await;
    let created = check(
        &api,
        req(
            &api.maya,
            "POST",
            LIST,
            Some(json!({"user_id": TOM, "data_class": "revenue", "reason": "r"})),
        ),
        LIST,
        201,
    )
    .await;
    support::admin::advance(&api);
    let body = check(
        &api,
        req(
            &api.maya,
            "POST",
            LIST,
            Some(json!({"user_id": MAYA, "data_class": "revenue", "reason": "r"})),
        ),
        LIST,
        403,
    )
    .await;
    assert_eq!(body["code"], "step_up_required", "{body}");
    let id = created["id"].as_str().unwrap();
    let body = check(
        &api,
        req(
            &api.maya,
            "PATCH",
            &item(id),
            Some(json!({"revoked": true})),
        ),
        ITEM,
        403,
    )
    .await;
    assert_eq!(body["code"], "step_up_required", "{body}");
    let list = check(&api, req(&api.maya, "GET", LIST, None), LIST, 200).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert_eq!(rows(&api).await, 1);
}

async fn post_problem(api: &SettingsApi, body: Value, status: u16, code: &str) -> Value {
    let problem = check(api, req(&api.maya, "POST", LIST, Some(body)), LIST, status).await;
    assert_eq!(problem["code"], code, "{problem}");
    problem
}

fn pointers(problem: &Value) -> Vec<String> {
    problem["errors"]
        .as_array()
        .map(|e| {
            e.iter()
                .map(|f| f["pointer"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn a_grant_body_is_validated() {
    let api = api().await;
    let ok = |extra: Value| {
        let mut b = json!({"user_id": TOM, "data_class": "revenue", "reason": "r"});
        b.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        b
    };
    for reason in [json!(""), json!("x".repeat(1001))] {
        let p = post_problem(
            &api,
            ok(json!({"reason": reason})),
            422,
            "validation_failed",
        )
        .await;
        assert_eq!(pointers(&p), ["/reason"], "{p}");
    }
    let past = api
        .t
        .clock
        .now()
        .as_jiff()
        .checked_sub(jiff::SignedDuration::from_secs(60))
        .unwrap();
    let p = post_problem(
        &api,
        ok(json!({"expires_at": past.to_string()})),
        422,
        "validation_failed",
    )
    .await;
    assert_eq!(pointers(&p), ["/expires_at"], "{p}");
    // An unknown class: the JSON extractor's own problem.
    let p = check(
        &api,
        req(
            &api.maya,
            "POST",
            LIST,
            Some(ok(json!({"data_class": "plugin:thing"}))),
        ),
        LIST,
        UNKNOWN_CLASS_STATUS,
    )
    .await;
    assert_eq!(p["code"], UNKNOWN_CLASS_CODE, "{p}");
    // An unknown member and a missing one.
    post_problem(&api, ok(json!({"extra": 1})), 400, "unknown_field").await;
    // An unknown user, the system user and a duplicate.
    post_problem(
        &api,
        ok(json!({"user_id": uuid::Uuid::now_v7()})),
        404,
        "not_found",
    )
    .await;
    post_problem(
        &api,
        ok(json!({"user_id": wrapt_identity::SYSTEM_USER_ID})),
        409,
        "conflict",
    )
    .await;
    check(
        &api,
        req(&api.maya, "POST", LIST, Some(ok(json!({})))),
        LIST,
        201,
    )
    .await;
    post_problem(&api, ok(json!({})), 409, "conflict").await;
    assert_eq!(rows(&api).await, 1);
}

const UNKNOWN_CLASS_STATUS: u16 = 400;
const UNKNOWN_CLASS_CODE: &str = "malformed_request";

#[tokio::test]
async fn a_revoke_patch_is_validated_and_idempotent() {
    let api = api().await;
    let created = check(
        &api,
        req(
            &api.maya,
            "POST",
            LIST,
            Some(json!({"user_id": TOM, "data_class": "revenue", "reason": "r"})),
        ),
        LIST,
        201,
    )
    .await;
    let path = item(created["id"].as_str().unwrap());
    for body in [json!({}), json!({"revoked": false})] {
        let p = check(&api, req(&api.maya, "PATCH", &path, Some(body)), ITEM, 422).await;
        assert_eq!(p["code"], "validation_failed", "{p}");
        assert_eq!(pointers(&p), ["/revoked"], "{p}");
    }
    let p = check(
        &api,
        req(
            &api.maya,
            "PATCH",
            &path,
            Some(json!({"revoked": true, "reason": "x"})),
        ),
        ITEM,
        400,
    )
    .await;
    assert_eq!(p["code"], "unknown_field", "{p}");
    let p = check(
        &api,
        req(
            &api.maya,
            "PATCH",
            &item(&uuid::Uuid::now_v7().to_string()),
            Some(json!({"revoked": true})),
        ),
        ITEM,
        404,
    )
    .await;
    assert_eq!(p["code"], "not_found", "{p}");
    assert_eq!(audit_count(&api, "grant.revoked").await, 0);

    let first = check(
        &api,
        req(&api.maya, "PATCH", &path, Some(json!({"revoked": true}))),
        ITEM,
        200,
    )
    .await;
    api.t.clock.advance(jiff::SignedDuration::from_secs(30));
    let second = check(
        &api,
        req(&api.maya, "PATCH", &path, Some(json!({"revoked": true}))),
        ITEM,
        200,
    )
    .await;
    assert_eq!(first["revoked_at"], second["revoked_at"]);
    assert_eq!(audit_count(&api, "grant.revoked").await, 1);
}

#[tokio::test]
async fn a_group_grant_and_a_plugin_class_grant_do_not_exist_for_this_api() {
    let api = api().await;
    let group = uuid::Uuid::from_u128(0x0192_bbbb_0000_7000_8000_0000_0000_0003);
    sqlx::query("INSERT INTO identity.\"group\" (id, slug, name, source) VALUES ($1, 'eng', 'Eng', 'local')")
        .bind(group)
        .execute(api.t.test.admin())
        .await
        .unwrap();
    let identity = &api.t.app.platform.identity;
    let cx = maya_cx(&api);
    let group_grant = identity
        .grant_data_class(
            &cx,
            GrantTarget::Group(group),
            DataClass::Revenue,
            "g",
            None,
        )
        .await
        .unwrap();
    let plugin = wrapt_core::principal::register_plugin_data_class("demo:ledger").unwrap();
    let plugin_grant = identity
        .grant_data_class(&cx, GrantTarget::User(TOM), plugin, "p", None)
        .await
        .unwrap();
    // Neither is listed.
    let list = check(&api, req(&api.maya, "GET", LIST, None), LIST, 200).await;
    assert!(list["items"].as_array().unwrap().is_empty(), "{list}");
    for id in [group_grant.id, plugin_grant.id] {
        let p = check(
            &api,
            req(
                &api.maya,
                "PATCH",
                &item(&id.to_string()),
                Some(json!({"revoked": true})),
            ),
            ITEM,
            404,
        )
        .await;
        assert_eq!(p["code"], "not_found", "{p}");
        let revoked: bool = sqlx::query_scalar(
            "SELECT revoked_at IS NOT NULL FROM identity.\"grant\" WHERE id = $1",
        )
        .bind(id)
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
        assert!(!revoked);
    }
    assert_eq!(audit_count(&api, "grant.revoked").await, 0);
}
