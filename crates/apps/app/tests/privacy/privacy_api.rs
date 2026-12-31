//! The privacy admin API through the composed app (SV7 G2b, plan D12): the request lifecycle
//! over REST with a fixture handler registered through `privacy_with`, erasure with its ledger
//! and tombstones, the export download, retention overrides, legal holds, authorization (member,
//! agent, missing step-up), audit rows and the Inbox items of a request running out of time.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::http::header;
use serde_json::{Value, json};
use support::build::of_this_build;
use support::privacy::{self, PrivacyApi};
use support::settings::Browser;
use support::{body_json, header_of, send};
use wrapt_core::time::Clock as _;
use wrapt_privacy_api::{EraseMode, IdentifierKind, PrivacyService as _};

const REQUESTS: &str = "/api/v1/admin/privacy/requests";
const REQUEST: &str = "/api/v1/admin/privacy/requests/{id}";
const VERIFY: &str = "/api/v1/admin/privacy/requests/{id}:verify";
const REJECT: &str = "/api/v1/admin/privacy/requests/{id}:reject";
const RETRY: &str = "/api/v1/admin/privacy/requests/{id}:retry";
const CLOSE: &str = "/api/v1/admin/privacy/requests/{id}:close";
const EXPORT: &str = "/api/v1/admin/privacy/requests/{id}/export";
const REGISTRY: &str = "/api/v1/admin/privacy/registry";
const RETENTION: &str = "/api/v1/admin/privacy/retention";
const RULE: &str = "/api/v1/admin/privacy/retention/{rule}";
const HOLDS: &str = "/api/v1/admin/privacy/legal-holds";
const RELEASE: &str = "/api/v1/admin/privacy/legal-holds/{id}:release";
const SWEEPS: &str = "/api/v1/admin/privacy/sweeps";

const EMAIL: &str = "rowan.vale@wrapt.example";

/// One request, checked against the live OpenAPI document; `Cache-Control: no-store` always.
async fn call(
    p: &PrivacyApi,
    who: &Browser,
    method: &str,
    path: &str,
    template: &str,
    body: Option<Value>,
    status: u16,
) -> Value {
    let response = send(&p.api.app, who.request(method, path, body), None).await;
    let got = response.status().as_u16();
    assert_eq!(
        header_of(&response, "cache-control"),
        "no-store",
        "{method} {path}"
    );
    let content = header_of(&response, "content-type")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let value = body_json(response).await;
    assert_eq!(got, status, "{method} {path}: {value}");
    p.api.spec.check(method, template, status, &content, &value);
    value
}

fn intake(request_type: &str) -> Value {
    let mut body = json!({
        "request_type": request_type,
        "subject_kind": "external_person",
        "identifiers": {"emails": ["Rowan.Vale@wrapt.example"], "names": ["Rowan Vale"]},
        "notes": "Asked by email",
    });
    if request_type == "erasure" {
        body["erase_mode"] = json!("delete");
    }
    body
}

async fn open(p: &PrivacyApi, request_type: &str) -> String {
    let made = call(
        p,
        &p.api.maya,
        "POST",
        REQUESTS,
        REQUESTS,
        Some(intake(request_type)),
        200,
    )
    .await;
    assert_eq!(made["status"], "received");
    made["id"].as_str().unwrap().to_owned()
}

fn at(path: &str, id: &str) -> String {
    path.replace("{id}", id)
}

async fn audit(p: &PrivacyApi, like: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT action FROM audit.entry WHERE action LIKE $1 ORDER BY occurred_at, id",
    )
    .bind(like)
    .fetch_all(p.t().test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn an_access_request_runs_from_intake_to_close_over_rest() {
    let p = PrivacyApi::new().await;
    let maya = &p.api.maya;
    let id = open(&p, "access").await;

    // The list, filtered; a bad filter is an invalid query.
    let list = call(
        &p,
        maya,
        "GET",
        &format!("{REQUESTS}?status=received&type=access"),
        REQUESTS,
        None,
        200,
    )
    .await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert_eq!(list["items"][0]["id"], id);
    let none = call(
        &p,
        maya,
        "GET",
        &format!("{REQUESTS}?status=closed"),
        REQUESTS,
        None,
        200,
    )
    .await;
    assert!(none["items"].as_array().unwrap().is_empty());
    for bad in [
        "status=bogus",
        "type=bogus",
        "limit=0",
        "cursor=nope",
        "extra=1",
    ] {
        let problem = call(
            &p,
            maya,
            "GET",
            &format!("{REQUESTS}?{bad}"),
            REQUESTS,
            None,
            400,
        )
        .await;
        assert_eq!(problem["code"], "invalid_query", "{bad}");
    }

    // The detail shows the identifiers before verification.
    let detail = call(&p, maya, "GET", &at(REQUEST, &id), REQUEST, None, 200).await;
    assert_eq!(detail["identifiers"]["emails"], json!([EMAIL]));
    assert_eq!(detail["scrubbed"], false);
    assert_eq!(detail["export_ready"], false);

    // The export is not ready before the work is done.
    let early = call(&p, maya, "GET", &at(EXPORT, &id), EXPORT, None, 409).await;
    assert_eq!(early["reason"], "export_not_ready");

    // Verification answers with the detail, so the admin sees what was resolved.
    let verified = call(&p, maya, "POST", &at(VERIFY, &id), VERIFY, None, 200).await;
    assert_eq!(verified["request"]["status"], "in_progress");
    assert_eq!(verified["identifiers"]["emails"], json!([EMAIL]));
    let modules: Vec<&str> = verified["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["module"].as_str().unwrap())
        .collect();
    // One task per registered handler: the fixture, the service's own, the SV7 services, the shell, tasks and notes modules and the
    // platform stores (identity, audit, events, graph, jobs, api).
    assert_eq!(
        modules,
        of_this_build(&[
            "ab",
            "ai",
            "analytics",
            "api",
            "audit",
            "boards",
            "campaigns",
            "console",
            "crm",
            "directory",
            "events",
            "files",
            privacy::MODULE,
            "graph",
            "identity",
            "integrations",
            "jobs",
            "loops",
            "mail",
            "meetings",
            "notes",
            "outreach",
            "plugins",
            "privacy",
            "revenue",
            "search",
            "shell",
            "tasks",
            "threads"
        ])
    );

    p.drain().await;
    let done = call(&p, maya, "GET", &at(REQUEST, &id), REQUEST, None, 200).await;
    assert_eq!(done["request"]["status"], "completed");
    assert_eq!(done["export_ready"], true);

    // The export: the revenue row is withheld from an admin without the data class.
    let export = call(&p, maya, "GET", &at(EXPORT, &id), EXPORT, None, 200).await;
    let fixture = export["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["module"] == privacy::MODULE)
        .unwrap();
    let markers: Vec<&str> = fixture["sections"][0]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["data"]["marker"].as_str().unwrap())
        .collect();
    assert_eq!(markers, ["personal-plain", "org-plain"]);
    assert_eq!(
        export["withheld"],
        json!([{"module": privacy::MODULE, "store": "fx_privacy.row", "requirement": "dc:revenue", "count": 1}])
    );
    assert!(!export.to_string().contains("revenue-secret"));

    // Closing records the outcome; an empty outcome is a validation error.
    let empty = call(
        &p,
        maya,
        "POST",
        &at(CLOSE, &id),
        CLOSE,
        Some(json!({"outcome": "  "})),
        422,
    )
    .await;
    assert_eq!(empty["code"], "validation_failed");
    let closed = call(
        &p,
        maya,
        "POST",
        &at(CLOSE, &id),
        CLOSE,
        Some(json!({"outcome": "Sent the export"})),
        200,
    )
    .await;
    assert_eq!(closed["status"], "closed");
    assert_eq!(closed["outcome"], "Sent the export");

    // After its seven days the export is gone: 410.
    sqlx::query("UPDATE privacy.request SET export_expires_at = $2 WHERE id = $1::uuid")
        .bind(&id)
        .bind(wrapt_core::time::Timestamp::from_jiff(
            p.t()
                .clock
                .now()
                .as_jiff()
                .checked_sub(jiff::SignedDuration::from_secs(60))
                .unwrap(),
        ))
        .execute(p.t().test.admin())
        .await
        .unwrap();
    let gone = call(&p, maya, "GET", &at(EXPORT, &id), EXPORT, None, 410).await;
    assert_eq!(gone["reason"], "export_expired");

    // Every write left an audit row.
    let actions = audit(&p, "privacy.%").await;
    for want in [
        "privacy.request.intake",
        "privacy.request.verify",
        "privacy.export.download",
        "privacy.request.close",
    ] {
        assert!(actions.iter().any(|a| a == want), "{want} in {actions:?}");
    }
}

#[tokio::test]
async fn a_request_can_be_rejected_and_a_missing_one_is_404() {
    let p = PrivacyApi::new().await;
    let id = open(&p, "access").await;
    let rejected = call(
        &p,
        &p.api.maya,
        "POST",
        &at(REJECT, &id),
        REJECT,
        Some(json!({"reason": "Could not verify"})),
        200,
    )
    .await;
    assert_eq!(rejected["status"], "rejected");
    let unknown = "00000000-0000-7000-8000-000000000000";
    call(
        &p,
        &p.api.maya,
        "GET",
        &at(REQUEST, unknown),
        REQUEST,
        None,
        404,
    )
    .await;
    call(
        &p,
        &p.api.maya,
        "GET",
        &at(REQUEST, "not-a-uuid"),
        REQUEST,
        None,
        404,
    )
    .await;
    call(
        &p,
        &p.api.maya,
        "POST",
        &at(VERIFY, unknown),
        VERIFY,
        None,
        404,
    )
    .await;
    // A rejected request cannot be verified.
    let conflict = call(&p, &p.api.maya, "POST", &at(VERIFY, &id), VERIFY, None, 409).await;
    assert_eq!(conflict["code"], "conflict");
    assert!(audit(&p, "privacy.request.reject").await.len() == 1);
}

#[tokio::test]
async fn an_erasure_writes_tombstones_and_the_ledger_and_scrubs_the_subject() {
    let p = PrivacyApi::new().await;
    let maya = &p.api.maya;
    let id = open(&p, "erasure").await;
    let verified = call(&p, maya, "POST", &at(VERIFY, &id), VERIFY, None, 200).await;
    assert_eq!(verified["request"]["status"], "verified", "{verified}");
    p.drain().await;

    let done = call(&p, maya, "GET", &at(REQUEST, &id), REQUEST, None, 200).await;
    assert_eq!(done["request"]["status"], "completed");
    assert_eq!(done["scrubbed"], true);
    assert!(done["identifiers"].is_null());
    assert!(!done.to_string().contains(EMAIL));

    // The fixture handler erased once, in the requested mode, with the verified identifiers.
    let erased = p.fixture.erased();
    assert_eq!(erased.len(), 1);
    assert_eq!(erased[0].1, EraseMode::Delete);
    assert_eq!(erased[0].0.emails, [EMAIL]);

    // Tombstones: keyed hashes in Postgres and objects outside it.
    let tombstones: i64 = sqlx::query_scalar("SELECT count(*) FROM privacy.tombstone")
        .fetch_one(p.t().test.admin())
        .await
        .unwrap();
    assert_eq!(tombstones, 1);
    let ledger = p.files.keys("hns-test-privacy-ledger");
    assert_eq!(ledger, [format!("tombstones/{id}.json")]);
    let replay = p.files.keys("hns-test-privacy-replay");
    assert_eq!(replay, [format!("replay/{id}.json")]);
    let ledger_text = String::from_utf8(
        p.files
            .get_object("hns-test-privacy-ledger", &ledger[0])
            .unwrap(),
    )
    .unwrap();
    assert!(!ledger_text.contains(EMAIL), "the ledger holds hashes only");
    let replay_bytes = p
        .files
        .get_object("hns-test-privacy-replay", &replay[0])
        .unwrap();
    assert!(
        !replay_bytes
            .windows(EMAIL.len())
            .any(|w| w == EMAIL.as_bytes()),
        "the replay record is sealed"
    );

    // Re-ingestion checks.
    let cx = wrapt_core::Ctx::system("privacy.test", p.t().clock.clone());
    let privacy = &p.t().app.platform.privacy;
    assert!(
        privacy
            .is_tombstoned(&cx, IdentifierKind::Email, "ROWAN.VALE@wrapt.example")
            .await
            .unwrap()
    );
    assert!(
        !privacy
            .is_tombstoned(&cx, IdentifierKind::Email, "morgan.pike@wrapt.example")
            .await
            .unwrap()
    );

    let actions = audit(&p, "privacy.request.%").await;
    assert!(actions.contains(&"privacy.request.verify".to_owned()));
}

#[tokio::test]
async fn the_registry_and_the_retention_rules_describe_the_build() {
    let p = PrivacyApi::new().await;
    let maya = &p.api.maya;
    let ropa = call(&p, maya, "GET", REGISTRY, REGISTRY, None, 200).await;
    let modules: Vec<&str> = ropa["modules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["module"].as_str().unwrap())
        .collect();
    assert!(
        modules.contains(&"privacy") && modules.contains(&privacy::MODULE),
        "{modules:?}"
    );
    let own = ropa["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["module"] == "privacy")
        .unwrap();
    let rules: Vec<&str> = own["retention"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["rule"].as_str().unwrap())
        .collect();
    assert_eq!(
        rules,
        [
            "privacy.sweep",
            "privacy.export",
            "privacy.replay",
            "privacy.consent"
        ]
    );

    let rules = call(&p, maya, "GET", RETENTION, RETENTION, None, 200).await;
    let rule = rules["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["key"] == privacy::RULE)
        .unwrap();
    assert_eq!(rule["overridable"], true);
    assert_eq!(rule["effective"], "30 days");
    let sweeps = call(&p, maya, "GET", SWEEPS, SWEEPS, None, 200).await;
    assert!(sweeps["items"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_retention_override_is_set_audited_and_cleared_and_other_rules_refuse_it() {
    let p = PrivacyApi::new().await;
    let maya = &p.api.maya;
    let path = format!("/api/v1/admin/privacy/retention/{}", privacy::RULE);
    let set = call(
        &p,
        maya,
        "PATCH",
        &path,
        RULE,
        Some(json!({"days": 7, "reason": "Shorter for the pilot"})),
        200,
    )
    .await;
    assert_eq!(set["override"]["days"], 7);
    assert_eq!(set["effective"], "7 days");
    let listed = call(&p, maya, "GET", RETENTION, RETENTION, None, 200).await;
    let rule = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["key"] == privacy::RULE)
        .unwrap();
    assert_eq!(rule["override"]["days"], 7);

    let cleared = call(
        &p,
        maya,
        "PATCH",
        &path,
        RULE,
        Some(json!({"days": null})),
        200,
    )
    .await;
    assert!(cleared["override"].is_null());
    assert_eq!(cleared["effective"], "30 days");

    // `days` must be present; a reason is needed to set; the bounds hold.
    let missing = call(
        &p,
        maya,
        "PATCH",
        &path,
        RULE,
        Some(json!({"reason": "x"})),
        422,
    )
    .await;
    assert_eq!(missing["code"], "validation_failed");
    call(
        &p,
        maya,
        "PATCH",
        &path,
        RULE,
        Some(json!({"days": 5})),
        422,
    )
    .await;
    call(
        &p,
        maya,
        "PATCH",
        &path,
        RULE,
        Some(json!({"days": 0, "reason": "x"})),
        422,
    )
    .await;

    // A rule the sweeper does not enforce takes no override; an unknown one is 404.
    let job_rule = format!("/api/v1/admin/privacy/retention/{}", privacy::JOB_RULE);
    let refused = call(
        &p,
        maya,
        "PATCH",
        &job_rule,
        RULE,
        Some(json!({"days": 3, "reason": "x"})),
        409,
    )
    .await;
    assert_eq!(refused["code"], "conflict");
    assert_eq!(refused["reason"], "not_overridable");
    call(
        &p,
        maya,
        "PATCH",
        "/api/v1/admin/privacy/retention/nobody.nothing",
        RULE,
        Some(json!({"days": 3, "reason": "x"})),
        404,
    )
    .await;

    // There is no PUT and no DELETE.
    for method in ["PUT", "DELETE"] {
        let mut request = maya.request(method, &path, Some(json!({"days": 7, "reason": "x"})));
        request
            .headers_mut()
            .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        let response = send(&p.api.app, request, None).await;
        assert_eq!(response.status().as_u16(), 405, "{method}");
        let body = body_json(response).await;
        assert_eq!(body["code"], "method_not_allowed");
    }

    let actions = audit(&p, "privacy.retention.%").await;
    assert_eq!(
        actions,
        [
            "privacy.retention.override_set",
            "privacy.retention.override_clear"
        ]
    );
}

#[tokio::test]
async fn a_legal_hold_is_placed_listed_and_released() {
    let p = PrivacyApi::new().await;
    let maya = &p.api.maya;
    let held = send(
        &p.api.app,
        maya.request(
            "POST",
            "/api/v1/loops",
            Some(json!({"name": "A held loop", "definition": {"instructions": "Collect the numbers."}})),
        ),
        None,
    )
    .await;
    assert_eq!(held.status().as_u16(), 201);

    let hold = call(
        &p,
        maya,
        "POST",
        HOLDS,
        HOLDS,
        Some(json!({"ref": "L-1", "reason": "Dispute pending"})),
        200,
    )
    .await;
    assert_eq!(hold["entity_ref"], "L-1");
    assert!(hold["released_at"].is_null());
    let id = hold["id"].as_str().unwrap().to_owned();
    let dup = call(
        &p,
        maya,
        "POST",
        HOLDS,
        HOLDS,
        Some(json!({"ref": "L-1", "reason": "Again"})),
        409,
    )
    .await;
    assert_eq!(dup["code"], "conflict");
    call(
        &p,
        maya,
        "POST",
        HOLDS,
        HOLDS,
        Some(json!({"ref": "L-999", "reason": "No such loop"})),
        404,
    )
    .await;
    call(
        &p,
        maya,
        "POST",
        HOLDS,
        HOLDS,
        Some(json!({"ref": "L-1", "reason": ""})),
        422,
    )
    .await;

    let listed = call(&p, maya, "GET", HOLDS, HOLDS, None, 200).await;
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);

    let released = call(
        &p,
        maya,
        "POST",
        &at(RELEASE, &id),
        RELEASE,
        Some(json!({"reason": "Settled"})),
        200,
    )
    .await;
    assert!(!released["released_at"].is_null());
    assert_eq!(released["release_reason"], "Settled");
    call(
        &p,
        maya,
        "POST",
        &at(RELEASE, &id),
        RELEASE,
        Some(json!({"reason": "Again"})),
        409,
    )
    .await;

    let actions = audit(&p, "privacy.hold.%").await;
    assert_eq!(actions, ["privacy.hold.place", "privacy.hold.release"]);
}

#[tokio::test]
async fn members_agents_and_stale_sign_ins_are_refused() {
    let p = PrivacyApi::new().await;
    let maya = &p.api.maya;
    let tom = &p.api.tom;
    let id = open(&p, "access").await;
    let uuid = "00000000-0000-7000-8000-000000000001";

    // Nobody signed in: 401. A member: 403 on every route.
    let reason = || Some(json!({"reason": "x"}));
    for (method, path, template, body) in [
        ("GET", REQUESTS.to_owned(), REQUESTS, None),
        (
            "POST",
            REQUESTS.to_owned(),
            REQUESTS,
            Some(intake("access")),
        ),
        ("GET", at(REQUEST, &id), REQUEST, None),
        ("POST", at(VERIFY, &id), VERIFY, None),
        ("POST", at(REJECT, &id), REJECT, reason()),
        ("POST", at(RETRY, &id), RETRY, None),
        ("POST", at(CLOSE, &id), CLOSE, Some(json!({"outcome": "x"}))),
        ("GET", at(EXPORT, &id), EXPORT, None),
        ("GET", REGISTRY.to_owned(), REGISTRY, None),
        ("GET", RETENTION.to_owned(), RETENTION, None),
        (
            "PATCH",
            format!("{RETENTION}/{}", privacy::RULE),
            RULE,
            Some(json!({"days": 3, "reason": "x"})),
        ),
        ("GET", HOLDS.to_owned(), HOLDS, None),
        (
            "POST",
            HOLDS.to_owned(),
            HOLDS,
            Some(json!({"ref": "T-1", "reason": "x"})),
        ),
        ("POST", at(RELEASE, uuid), RELEASE, reason()),
        ("GET", SWEEPS.to_owned(), SWEEPS, None),
    ] {
        let anonymous = send(&p.api.app, support::get(&path), None).await;
        if method == "GET" {
            assert_eq!(anonymous.status().as_u16(), 401, "{path}");
        }
        let problem = call(&p, tom, method, &path, template, body.clone(), 403).await;
        assert_eq!(problem["code"], "forbidden", "{method} {path}");
    }

    // An agent acting for an admin is refused too.
    support::admin::agents_refused(
        &p.api,
        &[
            ("GET", REQUESTS, REQUESTS, None),
            ("GET", REGISTRY, REGISTRY, None),
            ("GET", RETENTION, RETENTION, None),
            ("GET", HOLDS, HOLDS, None),
            ("GET", SWEEPS, SWEEPS, None),
            ("POST", REQUESTS, REQUESTS, Some(intake("access"))),
            ("POST", &at(VERIFY, &id), VERIFY, None),
            ("GET", &at(EXPORT, &id), EXPORT, None),
        ],
    )
    .await;

    // An admin whose sign-in is older than 15 minutes needs to sign in again for the sensitive
    // routes, and still reads the rest.
    p.lose_step_up();
    for (method, path, template, body) in [
        ("POST", at(VERIFY, &id), VERIFY, None),
        ("POST", at(RETRY, &id), RETRY, None),
        ("GET", at(EXPORT, &id), EXPORT, None),
        (
            "PATCH",
            format!("{RETENTION}/{}", privacy::RULE),
            RULE,
            Some(json!({"days": 7, "reason": "x"})),
        ),
        (
            "POST",
            HOLDS.to_owned(),
            HOLDS,
            Some(json!({"ref": "T-1", "reason": "x"})),
        ),
        (
            "POST",
            at(RELEASE, uuid),
            RELEASE,
            Some(json!({"reason": "x"})),
        ),
    ] {
        let problem = call(&p, maya, method, &path, template, body, 403).await;
        assert_eq!(problem["code"], "step_up_required", "{method} {path}");
    }
    call(&p, maya, "GET", REQUESTS, REQUESTS, None, 200).await;
    call(&p, maya, "GET", &at(REQUEST, &id), REQUEST, None, 200).await;
    call(&p, maya, "GET", REGISTRY, REGISTRY, None, 200).await;
}

#[tokio::test]
async fn a_request_running_out_of_time_reaches_the_admins_inbox_and_leaves_it_on_completion() {
    let p = PrivacyApi::new().await;
    let maya = &p.api.maya;
    // Received 21 days ago.
    let mut body = intake("access");
    body["received_at"] = json!(wrapt_core::time::Timestamp::from_jiff(
        p.t()
            .clock
            .now()
            .as_jiff()
            .checked_sub(jiff::SignedDuration::from_hours(24 * 21))
            .unwrap()
    ));
    let made = call(&p, maya, "POST", REQUESTS, REQUESTS, Some(body), 200).await;
    let id = made["id"].as_str().unwrap().to_owned();
    let report = p.t().app.platform.privacy.check_deadlines().await.unwrap();
    assert_eq!(report.due_soon, 1);
    drain_events(&p).await;

    let items = send(
        &p.api.app,
        maya.request("GET", "/api/v1/inbox/items", None),
        None,
    )
    .await;
    let items = body_json(items).await;
    let mine: Vec<&Value> = items["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i.to_string().contains("harness.privacy_due"))
        .collect();
    assert_eq!(mine.len(), 1, "{items}");
    assert!(
        !mine[0].to_string().contains(EMAIL),
        "no identifiers in the item"
    );
    assert!(mine[0].to_string().contains("/admin/privacy"));

    // Completing the request resolves it.
    call(&p, maya, "POST", &at(VERIFY, &id), VERIFY, None, 200).await;
    p.drain().await;
    drain_events(&p).await;
    let items = send(
        &p.api.app,
        maya.request("GET", "/api/v1/inbox/items", None),
        None,
    )
    .await;
    let items = body_json(items).await;
    assert!(
        items["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| !i.to_string().contains("harness.privacy_due")),
        "{items}"
    );
}

async fn drain_events(p: &PrivacyApi) {
    wrapt_testkit::events::drain(&p.t().app.platform.events, &p.t().app.platform.db)
        .await
        .unwrap();
}

/// A privacy world over a local-disk store whose configuration names the local backend and
/// `create_buckets = false` (OS3c M1): the buckets still appear, with their expiry rules.
#[tokio::test]
async fn privacy_export_and_replay_buckets_are_provisioned_on_the_local_backend() {
    use std::sync::Arc;
    use wrapt_files::{FilesBackend, FilesConfig, LocalConfig, LocalDiskStore};

    let dir = tempfile::tempdir().unwrap();
    let local = LocalConfig {
        dir: dir.path().to_str().unwrap().to_owned(),
        blob_listen: "127.0.0.1:18091".parse().unwrap(),
        blob_origin: "http://127.0.0.1:18091".to_owned(),
        signing_key: None,
    };
    let store = Arc::new(LocalDiskStore::open(&local, "http://localhost:5173").unwrap());
    let mut files_config = FilesConfig::new("hns-test");
    files_config.backend = Some(FilesBackend::Local);
    files_config.create_buckets = false;
    files_config.local = Some(local);
    let p = PrivacyApi::with_store(
        store.clone(),
        files_config,
        Arc::new(wrapt_files::store::memory::MemoryStore::new()),
    )
    .await;

    // An erasure writes the tombstone ledger and the sealed replay record.
    let id = open(&p, "erasure").await;
    call(&p, &p.api.maya, "POST", &at(VERIFY, &id), VERIFY, None, 200).await;
    p.drain().await;
    // An access request builds the export.
    let access = open(&p, "access").await;
    call(
        &p,
        &p.api.maya,
        "POST",
        &at(VERIFY, &access),
        VERIFY,
        None,
        200,
    )
    .await;
    p.drain().await;

    for (bucket, days) in [
        ("hns-test-privacy-replay", Some(40)),
        ("hns-test-privacy-exports", Some(7)),
        ("hns-test-privacy-ledger", None),
    ] {
        let meta = store
            .bucket_meta(bucket)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("{bucket} was not provisioned"));
        assert_eq!(meta.expire_after_days, days, "{bucket}");
        assert!(dir.path().join(bucket).join("bucket.json").exists());
    }
}
