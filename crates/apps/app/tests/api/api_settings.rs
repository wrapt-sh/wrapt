//! KR11 A3: admin settings routes through the full HTTP stack and live OpenAPI schemas.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::json;
use support::build::of_this_build;
use support::settings::{
    BOOTSTRAP, GATE, ITEM, LIST, MAINTENANCE, RELEASE, SettingsApi, with_header,
};
use support::{MAYA, session_cx};
use wrapt_core::principal::Role;

#[tokio::test]
async fn admins_list_sorted_keys_and_get_metadata_and_default_versions() {
    let api = SettingsApi::new().await;
    let (list, headers) = api.check(api.maya.request("GET", LIST, None), 200).await;
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["key"].as_str().unwrap())
            .collect::<Vec<_>>(),
        of_this_build(&[
            "ab.aa_policy",
            "ab.consent_option",
            "ab.defaults",
            "ab.enabled",
            "ab.environments",
            "ab.flag_writers",
            "ab.reviewers",
            "ab.self_approval",
            "ab.show_chance_to_beat",
            "ai.route_overrides",
            "analytics.attribution_readouts",
            "analytics.enabled",
            "analytics.metric_certifiers",
            "boards.enabled",
            "campaigns.currency",
            "campaigns.enabled",
            "campaigns.guardrail_tolerance_pct",
            "campaigns.import_naming_rule",
            "campaigns.link_hosts",
            "campaigns.lookback_days",
            "campaigns.pacing.ahead_pct",
            "campaigns.pacing.behind_pct",
            "campaigns.product_feedback_space",
            "crm.enabled",
            "crm.person_retention_months",
            "crm.web_lead_source",
            "loops.enabled",
            "meetings.enabled",
            "meetings.recordings.max_bytes",
            "meetings.recordings.unmatched_days",
            "meetings.rules.import_hosted_by_others",
            "meetings.rules.keywords",
            "meetings.rules.opt_out_action",
            "meetings.rules.opt_out_markers",
            "notes.enabled",
            "outreach.enabled",
            "plugins.allow_local_sources",
            "plugins.auto_approve_unwidened_upgrades",
            "plugins.check_updates",
            "plugins.store_dir",
            "product.default_dashboard",
            "product.enabled",
            "product.workspaces",
            "projects.isolation",
            "revenue.archive_retention_years",
            "revenue.build_interval_business_min",
            "revenue.build_interval_other_min",
            "revenue.business_hours",
            "revenue.drift_alert_bp",
            "revenue.enabled",
            "revenue.l8_threshold_cents",
            "revenue.metrics_namespace",
            "revenue.nightly_cron",
            "revenue.recorded_window_days",
            "revenue.reporting_timezone",
            "revenue.webhook_failure_alert_min",
            "system.instance_name",
            "system.mail_delivery",
            "system.maintenance",
            "system.release",
            "system.terminal",
            "tasks.archive_after_days",
            "tasks.enabled",
            "tasks.github",
            "threads.codex_enabled",
            "threads.default_agent",
            "threads.default_runner",
            "threads.default_size",
            "threads.enabled",
            "threads.idle_suspend_minutes",
            "threads.lima_runner",
            "threads.lima_runner_status",
            "threads.local_runner",
            "threads.local_runner_status",
            "threads.loop_reserved",
            "threads.max_running",
            "threads.opencode_enabled",
            "web.buying_signal_rules",
            "web.enabled"
        ])
    );
    let (gate, headers) = api.check(api.maya.request("GET", GATE, None), 200).await;
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(headers[header::ETAG], "\"1\"");
    assert_eq!(gate["key"], "loops.enabled");
    assert_eq!(gate["owner"], "loops");
    assert_eq!(gate["kind"], "gate");
    assert_eq!(gate["admin_only"], false);
    assert_eq!(gate["invalid"], false);
    assert_eq!(gate["version"], 1);
    assert_eq!(
        gate["default"],
        json!({"all": true, "groups": [], "users": [], "percentage": 0})
    );
    assert_eq!(gate["effective"], gate["default"]);
    assert!(gate["schema"].is_object());
    for field in ["value", "updated_at", "updated_by"] {
        assert!(gate[field].is_null(), "{field}");
    }
    let (release, _) = api.check(api.maya.request("GET", RELEASE, None), 200).await;
    assert_eq!(release["kind"], "value");
    assert_eq!(release["admin_only"], true);
    assert!(release["effective"].is_null());
    let (maintenance, _) = api
        .check(api.maya.request("GET", MAINTENANCE, None), 200)
        .await;
    assert_eq!(maintenance["effective"], json!({"read_only": false}));
    let schemas = &api.spec.document()["components"]["schemas"];
    let required = schemas["AdminSetting"]["required"].as_array().unwrap();
    for field in ["value", "updated_at", "updated_by"] {
        assert!(required.contains(&json!(field)));
    }
    let patch = &api.spec.document()["paths"][ITEM]["patch"]["requestBody"]["content"];
    assert!(patch["application/json"].is_object());
    assert!(patch["application/merge-patch+json"].is_object());
    assert!(
        api.spec
            .request_errors("PATCH", ITEM, &json!({"value": null}))
            .is_empty()
    );
    assert!(
        !api.spec
            .request_errors("PATCH", ITEM, &json!({"other": true}))
            .is_empty()
    );
}

#[tokio::test]
async fn member_sessions_missing_credentials_and_tokens_without_admin_scope_are_refused() {
    let api = SettingsApi::new().await;
    let cx = session_cx(&api.t, MAYA, Role::Admin, 0);
    let token = api
        .t
        .app
        .platform
        .identity
        .tokens()
        .create(
            &cx,
            wrapt_identity::CreatePat {
                name: "Settings read test".into(),
                scopes: Some(vec!["tasks:read".parse().unwrap()]),
                expires_in_days: Some(1),
            },
        )
        .await
        .unwrap();
    for (method, path, body) in [
        ("GET", LIST, None),
        ("GET", GATE, None),
        ("PATCH", GATE, Some(json!({"value": {"all": false}}))),
    ] {
        api.problem(
            api.tom.request(method, path, body.clone()),
            403,
            "forbidden",
        )
        .await;
        let anonymous = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json");
        let bytes = body
            .as_ref()
            .map_or_else(Vec::new, |body| serde_json::to_vec(body).unwrap());
        let anonymous = anonymous.body(Body::from(bytes.clone())).unwrap();
        api.problem(anonymous, 401, "unauthenticated").await;
        let bearer = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {}", token.token))
            .body(Body::from(bytes))
            .unwrap();
        api.problem(bearer, 403, "forbidden").await;
    }
}

#[tokio::test]
async fn an_update_requires_a_recent_sign_in_but_listing_does_not() {
    let api = SettingsApi::new().await;
    api.t
        .clock
        .advance(jiff::SignedDuration::from_secs(16 * 60));
    api.check(api.maya.request("GET", LIST, None), 200).await;
    api.problem(
        api.maya
            .request("PATCH", GATE, Some(json!({"value": {"all": false}}))),
        403,
        "step_up_required",
    )
    .await;
}

#[tokio::test]
async fn unset_and_updated_keys_honor_etags_and_stale_patches_include_the_current_view() {
    let api = SettingsApi::new().await;
    let (_, headers) = api.check(api.maya.request("GET", GATE, None), 200).await;
    let initial = headers[header::ETAG].to_str().unwrap();
    assert_eq!(initial, "\"1\"");
    let (_, headers) = api
        .check(
            with_header(
                api.maya.request("GET", GATE, None),
                "if-none-match",
                initial,
            ),
            304,
        )
        .await;
    assert_eq!(headers[header::ETAG], initial);
    let patch = json!({"value": {"all": false, "percentage": 25}});
    let (updated, headers) = api
        .check(
            with_header(
                api.maya.request("PATCH", GATE, Some(patch.clone())),
                "if-match",
                initial,
            ),
            200,
        )
        .await;
    assert_eq!(updated["version"], 2);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(headers[header::ETAG], "\"2\"");
    assert_eq!(
        updated["value"],
        json!({"all": false, "groups": [], "users": [], "percentage": 25})
    );
    assert_eq!(updated["effective"], updated["value"]);
    assert_eq!(
        updated["updated_by"],
        json!({"user_id": MAYA, "via": {"type": "user", "user_id": MAYA}})
    );
    assert_eq!(
        updated["updated_at"],
        serde_json::to_value(wrapt_core::time::Clock::now(&*api.t.clock)).unwrap()
    );
    let stale = api
        .problem(
            with_header(
                api.maya.request("PATCH", GATE, Some(patch)),
                "if-match",
                initial,
            ),
            412,
            "version_conflict",
        )
        .await;
    assert_eq!(stale["current_version"], 2);
    assert_eq!(stale["current"], updated);
    api.check(
        with_header(
            api.maya.request("GET", GATE, None),
            "if-none-match",
            "\"2\"",
        ),
        304,
    )
    .await;
    let (current, _) = api
        .check(
            with_header(
                api.maya.request("GET", GATE, None),
                "if-none-match",
                initial,
            ),
            200,
        )
        .await;
    assert_eq!(current, updated);
    // Normal JSON is accepted too, and a merge changes only the named gate field.
    let request = with_header(
        api.maya
            .request("PATCH", GATE, Some(json!({"value": {"percentage": 30}}))),
        "content-type",
        "application/json",
    );
    let (merged, _) = api.check(request, 200).await;
    assert_eq!(
        merged["effective"],
        json!({"all": false, "groups": [], "users": [], "percentage": 30})
    );
}

#[tokio::test]
async fn null_resets_the_override_and_preserves_monotone_versions() {
    let api = SettingsApi::new().await;
    api.check(
        api.maya
            .request("PATCH", GATE, Some(json!({"value": {"all": false}}))),
        200,
    )
    .await;
    let (reset, headers) = api
        .check(
            with_header(
                api.maya
                    .request("PATCH", GATE, Some(json!({"value": null}))),
                "if-match",
                "\"2\"",
            ),
            200,
        )
        .await;
    assert!(reset["value"].is_null());
    assert_eq!(reset["effective"], reset["default"]);
    assert_eq!(reset["version"], 3);
    assert_eq!(headers[header::ETAG], "\"3\"");
    let (noop, _) = api
        .check(
            api.maya
                .request("PATCH", GATE, Some(json!({"value": null}))),
            200,
        )
        .await;
    assert_eq!(noop, reset);
}

#[tokio::test]
async fn missing_value_unknown_members_invalid_values_and_unknown_keys_are_problems() {
    let api = SettingsApi::new().await;
    let missing = api
        .problem(
            api.maya.request("PATCH", GATE, Some(json!({}))),
            422,
            "validation_failed",
        )
        .await;
    assert_eq!(missing["errors"][0]["pointer"], "/value");
    api.problem(
        api.maya.request(
            "PATCH",
            GATE,
            Some(json!({"value": null, "surprise": true})),
        ),
        400,
        "unknown_field",
    )
    .await;
    let invalid = api
        .problem(
            api.maya
                .request("PATCH", GATE, Some(json!({"value": {"percentage": 101}}))),
            422,
            "validation_failed",
        )
        .await;
    assert_eq!(invalid["errors"][0]["pointer"], "/value/percentage");
    for method in ["GET", "PATCH"] {
        api.problem(
            api.maya.request(
                method,
                "/api/v1/admin/settings/tasks.missing",
                (method == "PATCH").then(|| json!({"value": true})),
            ),
            404,
            "not_found",
        )
        .await;
    }
}

#[tokio::test]
async fn an_update_writes_the_security_audit_in_the_request_transaction() {
    let api = SettingsApi::new().await;
    api.check(
        api.maya.request(
            "PATCH",
            MAINTENANCE,
            Some(json!({"value": {"message": "Scheduled work"}})),
        ),
        200,
    )
    .await;
    let rows: Vec<(String, String, serde_json::Value, serde_json::Value)> = sqlx::query_as(
        "SELECT category, action, actor, details FROM audit.entry WHERE action = 'settings.value.updated'")
        .fetch_all(api.t.test.admin()).await.unwrap();
    assert_eq!(rows.len(), 1);
    let (category, action, actor, details) = &rows[0];
    assert_eq!(category, "security");
    assert_eq!(action, "settings.value.updated");
    assert_eq!(actor, &json!({"type": "user", "user_id": MAYA}));
    assert_eq!(details["key"], "system.maintenance");
    assert_eq!(details["fields"], json!(["message"]));
    assert!(!details.to_string().contains("Scheduled work"));
}

#[tokio::test]
async fn idempotent_update_replay_is_a_conflict_without_a_second_write() {
    let api = SettingsApi::new().await;
    for status in [200, 409] {
        let (body, _) = api
            .check(
                with_header(
                    api.maya
                        .request("PATCH", GATE, Some(json!({"value": {"all": false}}))),
                    "idempotency-key",
                    "settings-change",
                ),
                status,
            )
            .await;
        if status == 409 {
            assert_eq!(body["code"], "conflict");
            assert_eq!(body["completed_status"], 200);
            assert!(body.get("current").is_none());
        }
    }
    let (gate, _) = api.check(api.maya.request("GET", GATE, None), 200).await;
    assert_eq!(gate["version"], 2);
}

const INSTANCE_NAME: &str = "/api/v1/admin/settings/system.instance_name";

#[tokio::test]
async fn the_instance_name_defaults_to_wrapt_and_takes_a_valid_update_with_an_audit_row() {
    let api = SettingsApi::new().await;
    let (setting, _) = api
        .check(api.maya.request("GET", INSTANCE_NAME, None), 200)
        .await;
    assert_eq!(setting["admin_only"], false);
    assert_eq!(setting["effective"], json!({"name": "Wrapt"}));
    api.check(
        api.maya.request(
            "PATCH",
            INSTANCE_NAME,
            Some(json!({"value": {"name": "Lind Studio"}})),
        ),
        200,
    )
    .await;
    let (bootstrap, _) = api
        .check(api.tom.request("GET", BOOTSTRAP, None), 200)
        .await;
    assert_eq!(
        bootstrap["settings"]["system.instance_name"],
        json!({"name": "Lind Studio"})
    );
    let rows: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT action, details FROM audit.entry WHERE action = 'settings.value.updated'",
    )
    .fetch_all(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1["key"], "system.instance_name");
}

#[tokio::test]
async fn an_invalid_instance_name_is_refused_and_changes_nothing() {
    let api = SettingsApi::new().await;
    for bad in [
        json!(""),
        json!("a".repeat(81)),
        json!("line\nbreak"),
        json!("tab\there"),
    ] {
        let problem = api
            .problem(
                api.maya.request(
                    "PATCH",
                    INSTANCE_NAME,
                    Some(json!({"value": {"name": bad}})),
                ),
                422,
                "validation_failed",
            )
            .await;
        assert_eq!(problem["errors"][0]["pointer"], "/value/name");
    }
    let (setting, _) = api
        .check(api.maya.request("GET", INSTANCE_NAME, None), 200)
        .await;
    assert_eq!(setting["effective"], json!({"name": "Wrapt"}));
}
