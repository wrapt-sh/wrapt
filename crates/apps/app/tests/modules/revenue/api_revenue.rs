//! `GET /api/v1/revenue/status` through the composed application (DT7c A4): who may read it,
//! and that its response matches the OpenAPI document.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::Value;
use support::{MAYA, TOM, app_with, body_json, get, get_with, http_app, send, session_cx, sign_in};
use wrapt_core::principal::DataClass;
use wrapt_identity::GrantTarget;

const STATUS: &str = "/api/v1/revenue/status";

#[tokio::test]
async fn the_status_needs_dc_revenue_and_matches_the_spec() {
    let t = app_with(vec![]).await;
    support::load_fixture_people(&t).await;
    let app = http_app(&t);
    let spec = support::spec::Spec::new(&wrapt_app::http::document(&t.app).unwrap());

    // Signed out.
    let res = send(&app, get(STATUS), None).await;
    assert_eq!(res.status(), 401);

    // A member and an admin without the class: 403 data_class_required.
    for user in [TOM, MAYA] {
        let cookie = sign_in(&app, user).await;
        let res = send(&app, get_with(STATUS, &cookie), None).await;
        assert_eq!(res.status(), 403);
        let body: Value = body_json(res).await;
        assert_eq!(body["code"], "forbidden", "{body}");
        assert_eq!(body["reason"], "data_class_required", "{body}");
    }

    // Granted: 200 with the documented shape.
    let admin = session_cx(&t, MAYA, wrapt_core::principal::Role::Admin, 60);
    t.app
        .platform
        .identity
        .grant_data_class(
            &admin,
            GrantTarget::User(TOM),
            DataClass::Revenue,
            "support",
            None,
        )
        .await
        .unwrap();
    let cookie = sign_in(&app, TOM).await;
    let res = send(&app, get_with(STATUS, &cookie), None).await;
    assert_eq!(res.status(), 200);
    let body: Value = body_json(res).await;
    spec.check("GET", STATUS, 200, "application/json", &body);
    assert_eq!(body["sources"], serde_json::json!([]));
    assert_eq!(body["runner_configured"], false);
    assert!(body["current_build"].is_null());
}

const BUILDS: &str = "/api/v1/revenue/builds";

/// An admin with `dc:revenue` signed in, with the CSRF token unsafe requests need.
async fn revenue_admin(t: &support::TestApp, app: &wrapt_http::HttpApp) -> support::people::Person {
    let admin = session_cx(t, MAYA, wrapt_core::principal::Role::Admin, 60);
    t.app
        .platform
        .identity
        .grant_data_class(
            &admin,
            GrantTarget::User(MAYA),
            DataClass::Revenue,
            "support",
            None,
        )
        .await
        .unwrap();
    let cookie = sign_in(app, MAYA).await;
    let csrf = support::authenticate(t, &cookie).await.csrf_token.unwrap();
    support::people::Person {
        id: MAYA,
        cookie,
        csrf,
    }
}

#[tokio::test]
async fn builds_list_and_queue_answer_with_the_documented_shapes_and_errors() {
    let t = app_with(vec![]).await;
    support::load_fixture_people(&t).await;
    let app = http_app(&t);
    let spec = support::spec::Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    let maya = revenue_admin(&t, &app).await;

    let (status, list) = support::people::call(&app, &maya, "GET", BUILDS, None).await;
    assert_eq!(status, 200, "{list}");
    spec.check("GET", BUILDS, 200, "application/json", &list);
    assert_eq!(list["items"], serde_json::json!([]));

    // `[revenue.dbt] runner` defaults to none: a build cannot start, and nothing is queued.
    let (status, problem) =
        support::people::call(&app, &maya, "POST", BUILDS, Some(serde_json::json!({}))).await;
    assert_eq!(status, 503, "{problem}");
    assert_eq!(problem["reason"], "runner_unavailable", "{problem}");
    let (_, list) = support::people::call(&app, &maya, "GET", BUILDS, None).await;
    assert_eq!(list["items"], serde_json::json!([]));

    // Not signed in.
    assert_eq!(send(&app, get(BUILDS), None).await.status(), 401);
}

#[tokio::test]
async fn the_mapping_routes_need_write_and_the_class_and_validate_their_input() {
    let t = app_with(vec![]).await;
    support::load_fixture_people(&t).await;
    let app = http_app(&t);
    let spec = support::spec::Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    let queue = "/api/v1/revenue/mapping/unmapped";

    // Signed in without `dc:revenue`: its own 403.
    let cookie = sign_in(&app, TOM).await;
    let csrf = support::authenticate(&t, &cookie).await.csrf_token.unwrap();
    let tom = support::people::Person {
        id: TOM,
        cookie,
        csrf,
    };
    let (status, problem) = support::people::call(&app, &tom, "GET", queue, None).await;
    assert_eq!(status, 403, "{problem}");
    assert_eq!(problem["reason"], "data_class_required", "{problem}");

    let maya = revenue_admin(&t, &app).await;
    let (status, list) = support::people::call(&app, &maya, "GET", queue, None).await;
    assert_eq!(status, 200, "{list}");
    spec.check("GET", queue, 200, "application/json", &list);
    assert_eq!(list["items"], serde_json::json!([]));

    // Nothing to set, an unknown source: 422 and 404, with the reasons.
    let link = "/api/v1/revenue/customers/demo/cus_DT7cNone:link";
    let (status, problem) =
        support::people::call(&app, &maya, "POST", link, Some(serde_json::json!({}))).await;
    assert_eq!(status, 422, "{problem}");
    assert_eq!(problem["reason"], "validation_failed", "{problem}");
    let (status, problem) = support::people::call(
        &app,
        &maya,
        "POST",
        link,
        Some(serde_json::json!({"account_ref": "quince:ws_1"})),
    )
    .await;
    assert_eq!(status, 404, "{problem}");
    let (status, _) = support::people::call(
        &app,
        &maya,
        "POST",
        "/api/v1/revenue/customers/demo/cus_DT7cNone:acceptSuggestion",
        Some(serde_json::json!({"suggestion_id": "0192b1c0-0000-7000-8000-000000000001"})),
    )
    .await;
    assert_eq!(status, 404);
    assert_eq!(send(&app, get(queue), None).await.status(), 401);
}

const READS: [&str; 12] = [
    "summary",
    "mrr",
    "movements",
    "movements/largest",
    "movements/activities",
    "cohorts?period=quarter&mode=logo",
    "customers?status=all&limit=10",
    "customers/demo/cus_DT7cNone",
    "cashflow",
    "churn",
    "metered",
    "summary?source=all&from=2026-03-01&to=2026-03-31",
];

#[tokio::test]
async fn the_read_routes_need_dc_revenue_and_say_so_before_the_first_build() {
    let t = app_with(vec![]).await;
    support::load_fixture_people(&t).await;
    let app = http_app(&t);
    let paths = serde_json::to_string(&wrapt_app::http::document(&t.app).unwrap()).unwrap();
    for path in [
        "/api/v1/revenue/summary",
        "/api/v1/revenue/mrr",
        "/api/v1/revenue/movements",
        "/api/v1/revenue/movements/largest",
        "/api/v1/revenue/movements/activities",
        "/api/v1/revenue/cohorts",
        "/api/v1/revenue/customers",
        "/api/v1/revenue/customers/{source}/{customer_id}",
        "/api/v1/revenue/cashflow",
        "/api/v1/revenue/churn",
        "/api/v1/revenue/metered",
    ] {
        assert!(
            paths.contains(&format!("\"{path}\"")),
            "{path} is documented"
        );
    }

    // Signed out, then a member without the class: 403 data_class_required on every read.
    let cookie = sign_in(&app, TOM).await;
    let csrf = support::authenticate(&t, &cookie).await.csrf_token.unwrap();
    let tom = support::people::Person {
        id: TOM,
        cookie,
        csrf,
    };
    for read in READS {
        let url = format!("/api/v1/revenue/{read}");
        assert_eq!(send(&app, get(&url), None).await.status(), 401, "{url}");
        let (status, problem) = support::people::call(&app, &tom, "GET", &url, None).await;
        assert_eq!(status, 403, "{url}: {problem}");
        assert_eq!(problem["reason"], "data_class_required", "{url}");
    }

    // With the class but nothing connected or published: 503 revenue_unavailable, also for CSV.
    let maya = revenue_admin(&t, &app).await;
    for read in READS {
        let url = format!("/api/v1/revenue/{read}");
        let (status, problem) = support::people::call(&app, &maya, "GET", &url, None).await;
        assert_eq!(status, 503, "{url}: {problem}");
        assert_eq!(problem["reason"], "revenue_unavailable", "{url}");
    }
    let mut request = get_with("/api/v1/revenue/mrr", &maya.cookie);
    request
        .headers_mut()
        .insert("accept", "text/csv".parse().unwrap());
    assert_eq!(send(&app, request, None).await.status(), 503);
}

/// One request with extra headers; the answer is the status, the `ETag` and the JSON body.
async fn call_with(
    app: &wrapt_http::HttpApp,
    who: &support::people::Person,
    method: &str,
    path: &str,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (u16, Option<String>, Value) {
    let mut request = support::people::request(&who.cookie, &who.csrf, method, path, body.as_ref());
    for (name, value) in headers {
        request.headers_mut().insert(
            axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            value.parse().unwrap(),
        );
    }
    let response = send(app, request, None).await;
    let status = response.status().as_u16();
    let etag = response
        .headers()
        .get("etag")
        .map(|v| v.to_str().unwrap().to_owned());
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    (
        status,
        etag,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn the_configuration_routes_check_scopes_if_match_conflicts_and_match_the_spec() {
    use serde_json::json;
    let t = app_with(vec![]).await;
    support::load_fixture_people(&t).await;
    // The dictionary push of every write is a job on the `sync` queue.
    support::sync_jobs(&t).await;
    let app = http_app(&t);
    let spec = support::spec::Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    let base = "/api/v1/revenue";
    let paths = serde_json::to_string(&wrapt_app::http::document(&t.app).unwrap()).unwrap();
    for path in [
        "/sources",
        "/seat-settings/{source}",
        "/price-overrides",
        "/price-overrides/{id}",
        "/mrr-overrides",
        "/mrr-overrides/{id}",
        "/exclusions",
        "/exclusions/{id}",
        "/segments",
        "/segments/{id}",
        "/methodology",
        "/methodology/changes",
    ] {
        assert!(
            paths.contains(&format!("\"{base}{path}\"")),
            "{path} is documented"
        );
    }

    // A member without the class: 403 data_class_required on reads and writes alike.
    let cookie = sign_in(&app, TOM).await;
    let csrf = support::authenticate(&t, &cookie).await.csrf_token.unwrap();
    let tom = support::people::Person {
        id: TOM,
        cookie,
        csrf,
    };
    for (method, path, body) in [
        ("GET", "/segments", None),
        ("GET", "/methodology", None),
        ("GET", "/mrr-overrides", None),
        (
            "POST",
            "/segments",
            Some(json!({"name": "x", "filter": {}})),
        ),
    ] {
        let (status, _, problem) =
            call_with(&app, &tom, method, &format!("{base}{path}"), body, &[]).await;
        assert_eq!(status, 403, "{path}: {problem}");
        assert_eq!(problem["reason"], "data_class_required", "{path}");
    }
    assert_eq!(
        send(&app, get(&format!("{base}/segments")), None)
            .await
            .status(),
        401
    );

    let maya = revenue_admin(&t, &app).await;
    let (status, _, sources) =
        call_with(&app, &maya, "GET", &format!("{base}/sources"), None, &[]).await;
    assert_eq!(status, 200, "{sources}");
    spec.check(
        "GET",
        "/api/v1/revenue/sources",
        200,
        "application/json",
        &sources,
    );
    assert_eq!(sources["items"], json!([]));

    // A source with its seat settings (the connect flow needs Stripe; the row is what matters).
    sqlx::query(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency, reporting_timezone, project_id)
         VALUES ('0192b1c0-0000-7000-8000-0000000000a1', 'toucan', 'Toucan', '0192b1c0-0000-7000-8000-0000000000a2', 'acct_DT7cApi', '2026-01-28', 'usd', 'UTC', '01930000-0000-7000-8000-00000000de01')",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    sqlx::query("INSERT INTO revenue.seat_setting (source_id, seat_metadata_key) VALUES ('0192b1c0-0000-7000-8000-0000000000a1', 'product_name')")
        .execute(t.test.admin())
        .await
        .unwrap();

    // Seat settings: ETag on GET, merge patch needs If-Match (428), a stale one is 412.
    let seat = format!("{base}/seat-settings/toucan");
    let (status, etag, body) = call_with(&app, &maya, "GET", &seat, None, &[]).await;
    assert_eq!((status, etag.as_deref()), (200, Some("\"1\"")), "{body}");
    spec.check(
        "GET",
        "/api/v1/revenue/seat-settings/{source}",
        200,
        "application/json",
        &body,
    );
    let patch = Some(json!({"unlimited_free_threshold": 250}));
    let merge = [("content-type", "application/merge-patch+json")];
    let (status, _, problem) = call_with(&app, &maya, "PATCH", &seat, patch.clone(), &merge).await;
    assert_eq!(status, 428, "{problem}");
    assert_eq!(problem["reason"], "precondition_required");
    let stale = [
        ("content-type", "application/merge-patch+json"),
        ("if-match", "\"7\""),
    ];
    let (status, _, problem) = call_with(&app, &maya, "PATCH", &seat, patch.clone(), &stale).await;
    assert_eq!(status, 412, "{problem}");
    assert_eq!(problem["reason"], "version_conflict");
    let fresh = [
        ("content-type", "application/merge-patch+json"),
        ("if-match", "\"1\""),
    ];
    let (status, etag, body) = call_with(&app, &maya, "PATCH", &seat, patch, &fresh).await;
    assert_eq!((status, etag.as_deref()), (200, Some("\"2\"")), "{body}");
    assert_eq!(body["unlimited_free_threshold"], 250);
    assert_eq!(body["seat_metadata_key"], "product_name");
    spec.check(
        "PATCH",
        "/api/v1/revenue/seat-settings/{source}",
        200,
        "application/json",
        &body,
    );
    // Body errors follow ADR-0004: an unknown member is 400 unknown_field with the valid fields,
    // a wrong-type member is 400 malformed_request with a pointer (not a generic 422).
    let current = [
        ("content-type", "application/merge-patch+json"),
        ("if-match", "\"2\""),
    ];
    let (status, _, problem) = call_with(
        &app,
        &maya,
        "PATCH",
        &seat,
        Some(json!({"unlimited_free_treshold": 5})),
        &current,
    )
    .await;
    assert_eq!(status, 400, "{problem}");
    assert_eq!(problem["code"], "unknown_field", "{problem}");
    assert!(
        problem.to_string().contains("unlimited_free_threshold"),
        "valid fields are listed: {problem}"
    );
    let (status, _, problem) = call_with(
        &app,
        &maya,
        "PATCH",
        &seat,
        Some(json!({"unlimited_free_threshold": "many"})),
        &current,
    )
    .await;
    assert_eq!(status, 400, "{problem}");
    assert_eq!(problem["code"], "malformed_request", "{problem}");
    assert!(
        problem.to_string().contains("/unlimited_free_threshold"),
        "the pointer names the member: {problem}"
    );
    let (status, _, problem) = call_with(
        &app,
        &maya,
        "PATCH",
        &seat,
        Some(json!({"unlimited_free_threshold": -1})),
        &current,
    )
    .await;
    assert_eq!(status, 422, "semantic validation stays 422: {problem}");
    let (status, _, _) = call_with(
        &app,
        &maya,
        "GET",
        &format!("{base}/seat-settings/nobody"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, 404);

    // Price overrides: create (201 with Location and ETag), conflict, patch, delete.
    let (status, etag, created) = call_with(
        &app,
        &maya,
        "POST",
        &format!("{base}/price-overrides"),
        Some(json!({"source": "toucan", "price_id": "price_DT7cApi", "override_category": "team"})),
        &[],
    )
    .await;
    assert_eq!((status, etag.as_deref()), (201, Some("\"1\"")), "{created}");
    spec.check(
        "POST",
        "/api/v1/revenue/price-overrides",
        201,
        "application/json",
        &created,
    );
    let id = created["id"].as_str().unwrap().to_owned();
    let (status, _, problem) = call_with(
        &app,
        &maya,
        "POST",
        &format!("{base}/price-overrides"),
        Some(json!({"source": "toucan", "price_id": "price_DT7cApi"})),
        &[],
    )
    .await;
    assert_eq!(status, 409, "{problem}");
    assert_eq!(problem["reason"], "overlapping_override");
    let one = format!("{base}/price-overrides/{id}");
    let (status, _, patched) = call_with(
        &app,
        &maya,
        "PATCH",
        &one,
        Some(json!({"override_category": null, "override_kind": "paid_seat"})),
        &[
            ("content-type", "application/merge-patch+json"),
            ("if-match", "\"1\""),
        ],
    )
    .await;
    assert_eq!(status, 200, "{patched}");
    assert_eq!(patched["override_category"], "");
    assert_eq!(patched["version"], 2);
    let (status, _, _) =
        call_with(&app, &maya, "DELETE", &one, None, &[("if-match", "\"1\"")]).await;
    assert_eq!(status, 412);
    let (status, _, _) =
        call_with(&app, &maya, "DELETE", &one, None, &[("if-match", "\"2\"")]).await;
    assert_eq!(status, 204);
    let (status, _, _) = call_with(&app, &maya, "GET", &one, None, &[]).await;
    assert_eq!(status, 404);

    // MRR overrides: validation is checked before Stripe's data is consulted.
    let (status, _, list) = call_with(
        &app,
        &maya,
        "GET",
        &format!("{base}/mrr-overrides"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200);
    spec.check(
        "GET",
        "/api/v1/revenue/mrr-overrides",
        200,
        "application/json",
        &list,
    );
    let (status, _, problem) = call_with(
        &app,
        &maya,
        "POST",
        &format!("{base}/mrr-overrides"),
        Some(
            json!({"source": "toucan", "stripe_subscription_id": "sub_DT7cApi", "mrr_cents": -5,
                    "effective_from": "2026-11-01T00:00:00Z", "reason": "by hand"}),
        ),
        &[],
    )
    .await;
    assert_eq!(status, 422, "{problem}");
    assert_eq!(problem["errors"][0]["pointer"], "/mrr_cents");

    // Exclusions: a second live row with the pattern is 409 already_exists.
    let excl = json!({"source": "toucan", "pattern": "%@internal.example", "note": "staff"});
    let (status, _, made) = call_with(
        &app,
        &maya,
        "POST",
        &format!("{base}/exclusions"),
        Some(excl.clone()),
        &[],
    )
    .await;
    assert_eq!(status, 201, "{made}");
    spec.check(
        "POST",
        "/api/v1/revenue/exclusions",
        201,
        "application/json",
        &made,
    );
    let (status, _, problem) = call_with(
        &app,
        &maya,
        "POST",
        &format!("{base}/exclusions"),
        Some(excl),
        &[],
    )
    .await;
    assert_eq!(
        (status, problem["reason"].as_str()),
        (409, Some("already_exists"))
    );

    // Segments, and the segment parameter of the lists: unknown is 404.
    let (status, _, seg) = call_with(
        &app,
        &maya,
        "POST",
        &format!("{base}/segments"),
        Some(json!({"name": "Big", "filter": {"mrr_min": 10000, "mapped": false}})),
        &[],
    )
    .await;
    assert_eq!(status, 201, "{seg}");
    spec.check(
        "POST",
        "/api/v1/revenue/segments",
        201,
        "application/json",
        &seg,
    );
    assert_eq!(seg["mine"], true);
    let (status, _, list) =
        call_with(&app, &maya, "GET", &format!("{base}/segments"), None, &[]).await;
    assert_eq!(status, 200);
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    for read in ["customers", "movements/activities", "movements/largest"] {
        let (status, _, problem) = call_with(
            &app,
            &maya,
            "GET",
            &format!("{base}/{read}?segment=0192b1c0-0000-7000-8000-00000000dead"),
            None,
            &[],
        )
        .await;
        assert_eq!(status, 404, "{read}: {problem}");
    }

    // Methodology: readable by a revenue reader, changes are admin only.
    let (status, _, m) = call_with(
        &app,
        &maya,
        "GET",
        &format!("{base}/methodology"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200, "{m}");
    spec.check(
        "GET",
        "/api/v1/revenue/methodology",
        200,
        "application/json",
        &m,
    );
    assert!(
        m["vars"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["name"] == "mrr_amount_source")
    );
    assert_eq!(m["critical_tests"].as_array().unwrap().len(), 18);
    let (status, _, change) = call_with(
        &app,
        &maya,
        "POST",
        &format!("{base}/methodology/changes"),
        Some(json!({"summary": "MRR overrides apply in subscription_mrr_events"})),
        &[],
    )
    .await;
    assert_eq!(status, 201, "{change}");
    spec.check(
        "POST",
        "/api/v1/revenue/methodology/changes",
        201,
        "application/json",
        &change,
    );
    let admin = session_cx(&t, MAYA, wrapt_core::principal::Role::Admin, 60);
    t.app
        .platform
        .identity
        .grant_data_class(
            &admin,
            GrantTarget::User(TOM),
            DataClass::Revenue,
            "support",
            None,
        )
        .await
        .unwrap();
    let cookie = sign_in(&app, TOM).await;
    let csrf = support::authenticate(&t, &cookie).await.csrf_token.unwrap();
    let tom = support::people::Person {
        id: TOM,
        cookie,
        csrf,
    };
    let (status, _, problem) = call_with(
        &app,
        &tom,
        "POST",
        &format!("{base}/methodology/changes"),
        Some(json!({"summary": "no"})),
        &[],
    )
    .await;
    assert_eq!(status, 403, "{problem}");
    assert_eq!(problem["reason"], "forbidden");
    let (status, _, _) = call_with(&app, &tom, "GET", &format!("{base}/sources"), None, &[]).await;
    assert_eq!(status, 403);
    // A member with the class reads the plain configuration; overrides, exclusions and seat
    // settings are revenue-admin writes (PRD-09 section 11).
    let (status, _, _) =
        call_with(&app, &tom, "GET", &format!("{base}/exclusions"), None, &[]).await;
    assert_eq!(status, 200);
    let (status, _, problem) = call_with(
        &app,
        &tom,
        "POST",
        &format!("{base}/exclusions"),
        Some(json!({"source": "toucan", "pattern": "%@member.example"})),
        &[],
    )
    .await;
    assert_eq!(status, 403, "{problem}");
    assert_eq!(problem["reason"], "forbidden");
}
