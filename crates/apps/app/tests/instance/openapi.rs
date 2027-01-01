//! The server's OpenAPI document (plan KR10a D17): built from code alone (no configuration
//! files, environment or database), the same one the running server mounts, and the committed
//! copy `crates/apps/server/openapi.json` is current.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::Value;
use wrapt_http::openapi;

async fn generated() -> Value {
    let doc = wrapt_app::http::static_document().await.unwrap();
    serde_json::to_value(&doc).unwrap()
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn tasks_request_bodies_have_unique_names() {
    let doc = generated().await;
    for (path, method, operation, name) in [
        ("/api/v1/tasks", "post", "tasks_create", "CreateTask"),
        ("/api/v1/tasks/{key}", "patch", "tasks_update", "UpdateTask"),
    ] {
        let op = &doc["paths"][path][method];
        assert_eq!(op["operationId"], operation);
        for body in op["requestBody"]["content"].as_object().unwrap().values() {
            assert_eq!(
                body["schema"]["$ref"],
                format!("#/components/schemas/{name}"),
                "{operation}"
            );
        }
    }
    let schemas = &doc["components"]["schemas"];
    let create = &schemas["CreateTask"];
    assert!(
        create["required"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("title"))
    );
    assert!(create["properties"].get("mode").is_some());
    assert!(create["properties"].get("source").is_some());
    assert!(
        schemas["UpdateTask"]["properties"]
            .get("expected_version")
            .is_some()
    );
    assert!(
        schemas
            .as_object()
            .unwrap()
            .keys()
            .filter(|name| name.as_str() == "CreateTask")
            .count()
            == 1
    );
}

/// OV4e: `GET /threads/runners?project=` takes `project` as an optional query parameter.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_response_checker_follows_references_into_nested_schemas() {
    let spec = support::spec::Spec::new(&wrapt_app::http::static_document().await.unwrap());
    let errors = |body| spec.request_errors("POST", "/api/v1/tasks", &body);
    // The body is a `$ref`, and `source` one more inside it.
    let fine = errors(serde_json::json!({"title": "Fictional task"}));
    assert!(fine.is_empty(), "{fine:?}");
    let nested = errors(serde_json::json!({"title": "Fictional task", "source": 5}));
    assert!(nested.iter().any(|e| e.contains("/source")), "{nested:?}");
}

#[tokio::test]
async fn the_runner_choices_take_project_as_an_optional_query_parameter() {
    let doc = generated().await;
    let params = doc["paths"]["/api/v1/threads/runners"]["get"]["parameters"]
        .as_array()
        .unwrap();
    assert_eq!(params.len(), 1, "{params:?}");
    assert_eq!(params[0]["name"], "project");
    assert_eq!(params[0]["in"], "query", "{}", params[0]);
    assert_ne!(params[0]["required"], true, "{}", params[0]);
}

/// Two Rust enums named `Mode` (Tasks' creation mode and the console's input mode) must not
/// share one component: utoipa keeps one schema per name, which silently changed
/// `CreateTask.mode` to the console's values (AG4 G9 finding).
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_signals_list_and_count_take_optional_query_parameters() {
    // CC5a review M6: the filters are query parameters, not path parameters.
    let doc = generated().await;
    for (path, names) in [
        (
            "/api/v1/crm/signals",
            vec![
                "state", "company", "owner", "source", "cursor", "limit", "project",
            ],
        ),
        (
            "/api/v1/crm/signals:count",
            vec!["state", "owner", "project"],
        ),
    ] {
        let params = doc["paths"][path]["get"]["parameters"].as_array().unwrap();
        let found: BTreeSet<&str> = params.iter().map(|p| p["name"].as_str().unwrap()).collect();
        assert_eq!(
            found,
            names.iter().copied().collect::<BTreeSet<_>>(),
            "{path}"
        );
        for p in params {
            assert_eq!(p["in"], "query", "{path}: {p}");
            assert_ne!(p["required"], true, "{path}: {p}");
        }
    }
}

/// DT5b review M3: the web report and list parameters are query parameters (the only path
/// parameters are the template's own), and `filter` is a repeatable array.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_web_report_parameters_are_query_parameters() {
    let doc = generated().await;
    for (path, query) in [
        (
            "/api/v1/web/properties/{property}/overview",
            vec!["range", "from", "to", "compare", "filter"],
        ),
        ("/api/v1/web/properties/{property}/live", vec!["after"]),
        ("/api/v1/web/properties/{property}/goals", vec!["archived"]),
    ] {
        let params = doc["paths"][path]["get"]["parameters"].as_array().unwrap();
        for p in params {
            let name = p["name"].as_str().unwrap();
            if name == "property" {
                assert_eq!(p["in"], "path", "{path}: {p}");
            } else {
                assert!(query.contains(&name), "{path}: unexpected {p}");
                assert_eq!(p["in"], "query", "{path}: {p}");
                assert_ne!(p["required"], true, "{path}: {p}");
            }
        }
        let names: BTreeSet<&str> = params.iter().map(|p| p["name"].as_str().unwrap()).collect();
        for q in &query {
            assert!(names.contains(q), "{path}: missing {q}");
        }
    }
    let overview = doc["paths"]["/api/v1/web/properties/{property}/overview"]["get"]["parameters"]
        .as_array()
        .unwrap();
    let filter = overview.iter().find(|p| p["name"] == "filter").unwrap();
    assert_eq!(filter["schema"]["type"], "array", "{filter}");
    assert_eq!(filter["explode"], true, "{filter}");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn tasks_mode_and_console_mode_are_distinct_components() {
    let doc = generated().await;
    let schemas = &doc["components"]["schemas"];
    assert_eq!(
        schemas["Mode"]["enum"],
        serde_json::json!(["create", "suggest"])
    );
    assert_eq!(
        schemas["ConsoleMode"]["enum"],
        serde_json::json!(["interactive", "read-only"])
    );
    let console = serde_json::to_string(&schemas["ConsoleTicketResponse"]).unwrap();
    assert!(
        console.contains("#/components/schemas/ConsoleMode"),
        "{console}"
    );
}

#[tokio::test]
async fn console_preview_list_has_a_named_response_and_thread_key_parameter() {
    let doc = generated().await;
    let op = &doc["paths"]["/api/v1/threads/{key}/previews"]["get"];
    assert_eq!(op["operationId"], "threads_previews_list");
    assert_eq!(op["tags"], serde_json::json!(["console"]));
    assert_eq!(op["parameters"][0]["name"], "key");
    assert_eq!(op["parameters"][0]["in"], "path");
    assert_eq!(op["parameters"][0]["required"], true);
    assert_eq!(
        op["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/ConsolePreviewList"
    );
    let schemas = &doc["components"]["schemas"];
    assert_eq!(
        schemas["ConsolePreviewList"]["properties"]["items"]["items"]["$ref"],
        "#/components/schemas/ConsolePreview"
    );
    let preview = &schemas["ConsolePreview"]["properties"];
    let fields: BTreeSet<_> = preview
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        fields,
        BTreeSet::from(["port", "process", "url", "first_seen_at", "last_seen_at"])
    );
    assert_eq!(preview["port"]["type"], "integer");
    for timestamp in ["first_seen_at", "last_seen_at"] {
        assert_eq!(preview[timestamp]["type"], "string");
        assert_eq!(preview[timestamp]["format"], "date-time");
    }
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn tasks_description_412_documents_problem_with_description_conflict_extensions() {
    let doc = generated().await;
    let conflict = &doc["components"]["schemas"]["DescriptionConflict"];
    assert!(
        conflict.is_object(),
        "DescriptionConflict must be registered"
    );
    for member in ["current", "theirs", "mine", "merged_with_markers"] {
        assert!(conflict["properties"].get(member).is_some(), "{member}");
    }
    let op = &doc["paths"]["/api/v1/tasks/{key}:editDescription"]["post"];
    assert_eq!(op["operationId"], "tasks_edit_description");
    let response = &op["responses"]["412"];
    assert_eq!(
        response["content"]["application/problem+json"]["schema"]["$ref"],
        "#/components/schemas/Problem"
    );
    let description = response["description"].as_str().unwrap();
    assert!(
        description.contains("#/components/schemas/DescriptionConflict"),
        "{description}"
    );
    assert!(description.contains("current_version"), "{description}");
    assert!(description.contains("precondition"), "{description}");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn task_summary_schema_includes_visibility() {
    let doc = generated().await;
    let summary = &doc["components"]["schemas"]["TaskSummary"];
    assert_eq!(
        summary["properties"]["visibility"]["$ref"],
        "#/components/schemas/TaskVisibility"
    );
    assert!(
        summary["required"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("visibility"))
    );
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn task_attachment_schema_has_d14_members_and_task_always_serializes_the_listing() {
    let doc = generated().await;
    let schemas = &doc["components"]["schemas"];
    let members: BTreeSet<_> = schemas["TaskAttachment"]["properties"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        members,
        BTreeSet::from([
            "id",
            "filename",
            "content_type",
            "size_bytes",
            "created_at",
            "created_by",
            "created_by_name",
            "agent_ref",
            "content_url"
        ])
    );
    assert!(schemas["Task"]["properties"].get("attachments").is_some());
    assert!(
        schemas["Task"]["required"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("attachments"))
    );
}

fn paths(doc: &Value) -> BTreeSet<String> {
    doc["paths"].as_object().unwrap().keys().cloned().collect()
}

fn operations(doc: &Value) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for (path, item) in doc["paths"].as_object().unwrap() {
        for method in item.as_object().unwrap().keys() {
            out.insert((method.to_ascii_uppercase(), path.clone()));
        }
    }
    out
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_document_lists_every_platform_path_and_no_fixture_path() {
    let doc = generated().await;
    let expected: BTreeSet<String> = [
        "/api/health",
        "/api/health/ready",
        "/api/v1/analytics/annotations",
        "/api/v1/analytics/annotations/{id}",
        "/api/v1/analytics/annotations/{id}:archive",
        "/api/v1/analytics/catalog/dimensions",
        "/api/v1/analytics/catalog/events",
        "/api/v1/analytics/catalog/events/{namespace}/plan",
        "/api/v1/analytics/catalog/events/{namespace}/plan/versions",
        "/api/v1/analytics/catalog/events/{namespace}/plan/versions/{n}",
        "/api/v1/analytics/catalog/events/{namespace}/{name}",
        "/api/v1/analytics/catalog/events/{namespace}/{name}/properties/{property}",
        "/api/v1/analytics/catalog/events/{namespace}/{name}:deprecate",
        "/api/v1/analytics/catalog/metrics",
        "/api/v1/analytics/catalog/metrics/{key}",
        "/api/v1/analytics/catalog/metrics/{key}/versions",
        "/api/v1/analytics/catalog/metrics/{key}/versions/{n}",
        "/api/v1/analytics/catalog/metrics/{key}/usages",
        "/api/v1/analytics/catalog/metrics/{key}:certify",
        "/api/v1/analytics/catalog/metrics/{key}:deprecate",
        "/api/v1/analytics/experiments/{key}:evaluate",
        "/api/v1/analytics/health",
        "/api/v1/analytics/impact:query",
        "/api/v1/analytics/metrics/{key}:query",
        "/api/v1/analytics/parts",
        "/api/v1/analytics/properties",
        "/api/v1/analytics/properties/{slug}",
        "/api/v1/analytics/properties/{slug}/consent-policies",
        "/api/v1/analytics/properties/{slug}/write-keys",
        "/api/v1/analytics/properties/{slug}/write-keys/{id}:revoke",
        "/api/v1/analytics/properties/{slug}:rotateBrowserKey",
        "/api/v1/analytics/watermark",
        "/api/v1/analytics:query",
        "/api/v1/asks",
        "/api/v1/asks/{id}",
        "/api/v1/asks/{id}/turns",
        "/api/v1/asks/{id}:cancel",
        "/api/v1/auth/jwks",
        "/api/v1/product/dashboards",
        "/api/v1/product/dashboards/{slug}",
        "/api/v1/product/dashboards/{slug}:archive",
        "/api/v1/product/insights",
        "/api/v1/product/insights/{id}",
        "/api/v1/product/insights/{id}:archive",
        "/api/v1/product/workspaces",
        "/api/v1/product/workspaces/{namespace}/{account_id}",
        "/api/v1/web/properties",
        "/api/v1/web/properties/{property}",
        "/api/v1/web/properties/{property}/channel-rules",
        "/api/v1/web/properties/{property}/channel-rules/versions",
        "/api/v1/web/properties/{property}/companies",
        "/api/v1/web/properties/{property}/companies/{company}",
        "/api/v1/web/properties/{property}/events",
        "/api/v1/web/properties/{property}/goals",
        "/api/v1/web/properties/{property}/goals/{slug}",
        "/api/v1/web/properties/{property}/goals/{slug}:archive",
        "/api/v1/web/properties/{property}/live",
        "/api/v1/web/properties/{property}/overview",
        "/api/v1/web/properties/{property}/session-rebuilds",
        "/api/v1/web/properties/{property}/virtual-events",
        "/api/v1/web/properties/{property}/virtual-events/{slug}",
        "/api/v1/web/properties/{property}/virtual-events/{slug}:archive",
        "/api/v1/web/properties/{property}/visitors/{person_id}",
        "/api/v1/threads/{key}/console/ticket",
        "/api/v1/threads/{key}/ssh-cert",
        "/api/v1/threads/{key}/previews",
        "/api/v1/threads/{key}/previews/{port}/open",
        "/api/v1/bootstrap",
        "/api/v1/me",
        "/api/v1/me/sessions",
        "/api/v1/me/sessions/{id}",
        "/api/v1/me/tokens",
        "/api/v1/me/tokens/{id}",
        // A personal access token revokes itself (OS3i-2, ADR-0116): the desktop shell's sign-out
        "/api/v1/me/tokens:revokeCurrent",
        // Password sign-in (OS6a, ADR-0120): whether a password is set, and set or change it.
        "/api/v1/me/password",
        "/api/v1/me/password:change",
        // The local owner's account: a real address and a password end local mode (OV1b D8).
        "/api/v1/me/account:create",
        // A person's sign-in methods: list, unlink and link (OS6g-2, ADR-0120).
        "/api/v1/me/sign-in-methods",
        "/api/v1/me/sign-in-methods/{id}",
        "/api/v1/me/sign-in-methods/{slug}:link",
        // Passkeys (OS6h, ADR-0120): the caller's list, rename and remove.
        "/api/v1/me/passkeys",
        "/api/v1/me/passkeys/{id}",
        // Sign-in provider registry (OS6b, ADR-0120).
        "/api/v1/admin/auth-providers",
        "/api/v1/admin/auth-providers/{id}",
        "/api/v1/admin/auth-providers/{id}:enable",
        "/api/v1/admin/auth-providers/{id}:disable",
        "/api/v1/admin/auth-providers/{id}:setSecret",
        "/api/v1/admin/auth-providers:test",
        // Sign-up modes and requests (OS6d, ADR-0120).
        "/api/v1/admin/signup",
        "/api/v1/admin/signup-requests",
        "/api/v1/admin/signup-requests/{id}:approve",
        "/api/v1/admin/signup-requests/{id}:deny",
        "/api/v1/admin/invites",
        // The first-invite checklist (OV5d, ADR-0125 section 7).
        "/api/v1/admin/first-invite",
        "/api/v1/admin/invites/{id}:resend",
        "/api/v1/admin/invites/{id}:revoke",
        "/api/v1/admin/grants",
        "/api/v1/admin/grants/{id}",
        "/api/v1/admin/users",
        "/api/v1/admin/users/{id}",
        "/api/v1/admin/users/{id}/password-reset-link",
        "/api/v1/users",
        "/api/v1/users/{id}",
        "/api/v1/users:batchGet",
        "/api/v1/version",
        "/api/v1/admin/settings",
        "/api/v1/admin/settings/{key}",
        "/api/v1/ab",
        "/api/v1/ab/{key}",
        "/api/v1/ab/audiences",
        "/api/v1/ab/attributes",
        "/api/v1/ab/layers",
        "/api/v1/ab/sdk-clients",
        "/api/v1/ab/sdk-clients/{client_key}/payload",
        "/api/v1/ab/sdk-clients/{client_key}:revoke",
        "/api/v1/ab/flags",
        "/api/v1/ab/flags/{key}",
        "/api/v1/ab/flags/{key}/changes",
        "/api/v1/ab/flags/{key}/rules/{environment}",
        "/api/v1/ab/flags/{key}:archive",
        "/api/v1/ab/flags/{key}:kill",
        "/api/v1/ab/flags/{key}:restore",
        "/api/v1/ab/{key}/alerts/{id}:acknowledge",
        "/api/v1/ab/{key}/checklist",
        "/api/v1/ab/{key}/manual-results",
        "/api/v1/ab/{key}/results",
        "/api/v1/ab/{key}:approve",
        "/api/v1/ab/{key}:archive",
        "/api/v1/ab/{key}:decide",
        "/api/v1/ab/{key}:extend",
        "/api/v1/ab/{key}:iterate",
        "/api/v1/ab/{key}:qa",
        "/api/v1/ab/{key}:refresh",
        "/api/v1/ab/{key}:reject",
        "/api/v1/ab/{key}:replan",
        "/api/v1/ab/{key}:start",
        "/api/v1/ab/{key}:stop",
        "/api/v1/ab/{key}:submit",
        "/api/v1/ab:import",
        "/api/v1/ab:plan",
        "/api/v1/ab/properties/{property}/aa",
        "/api/v1/admin/agents:freeze",
        "/api/v1/admin/agents:unfreeze",
        "/api/v1/admin/threads:freezeUser",
        "/api/v1/admin/threads:unfreezeUser",
        "/api/v1/admin/audit",
        "/api/v1/admin/audit/{id}",
        "/api/v1/admin/audit:export",
        "/api/v1/admin/demo",
        "/api/v1/admin/demo:apply",
        "/api/v1/admin/demo:remove",
        "/api/v1/admin/events/types",
        "/api/v1/admin/events/consumers",
        "/api/v1/admin/events/consumers/{name}:unblock",
        "/api/v1/admin/events/consumers/{name}:reset",
        "/api/v1/admin/events/consumers/{name}:replay",
        "/api/v1/admin/events/dead-letters",
        "/api/v1/admin/events/dead-letters/{id}:retry",
        "/api/v1/admin/events/dead-letters/{id}:skip",
        "/api/v1/admin/jobs",
        "/api/v1/admin/jobs/{id}",
        "/api/v1/admin/jobs/{id}:retry",
        "/api/v1/admin/jobs/{id}:cancel",
        "/api/v1/admin/privacy/legal-holds",
        "/api/v1/admin/privacy/legal-holds/{id}:release",
        "/api/v1/admin/privacy/registry",
        "/api/v1/admin/privacy/requests",
        "/api/v1/admin/privacy/requests/{id}",
        "/api/v1/admin/privacy/requests/{id}/export",
        "/api/v1/admin/privacy/requests/{id}:close",
        "/api/v1/admin/privacy/requests/{id}:reject",
        "/api/v1/admin/privacy/requests/{id}:retry",
        "/api/v1/admin/privacy/requests/{id}:verify",
        "/api/v1/admin/privacy/retention",
        "/api/v1/admin/privacy/retention/{rule}",
        "/api/v1/admin/privacy/sweeps",
        "/api/v1/admin/queues",
        "/api/v1/admin/queues/{name}:pause",
        "/api/v1/admin/queues/{name}:resume",
        "/api/v1/admin/workflows",
        "/api/v1/admin/workflows/{id}",
        "/api/v1/admin/workflows/{id}:cancel",
        "/api/v1/admin/search/kinds",
        "/api/v1/admin/search:reindex",
        "/api/v1/admin/seed-packs:apply",
        "/api/v1/admin/mail",
        "/api/v1/admin/mail:test",
        "/api/v1/admin/lima-runner",
        "/api/v1/admin/lima-runner:disable",
        "/api/v1/admin/lima-runner:setup",
        "/api/v1/admin/move",
        "/api/v1/admin/move/checks",
        "/api/v1/admin/move/links",
        "/api/v1/admin/move/links:refresh",
        "/api/v1/admin/move/paired-machines",
        "/api/v1/admin/move/people/{id}:deactivate",
        "/api/v1/admin/move/reconnect",
        "/api/v1/admin/move/reconnect/{item}:done",
        "/api/v1/admin/move/reconnect/{item}:test",
        "/api/v1/admin/move/servers",
        "/api/v1/admin/move/servers/digitalocean/choices",
        "/api/v1/admin/move/servers/{id}",
        "/api/v1/admin/move/servers/{id}/setup-file",
        "/api/v1/admin/move/servers/{id}:connect",
        "/api/v1/admin/move/servers/{id}:destroy",
        "/api/v1/admin/move/servers/{id}:release",
        "/api/v1/admin/move/targets",
        "/api/v1/admin/move/providers/{id}:test",
        "/api/v1/admin/move/target:await",
        "/api/v1/admin/move/target:connect",
        "/api/v1/admin/move/target:release",
        "/api/v1/admin/move/threads/{key}:decide",
        "/api/v1/admin/move:cancel",
        "/api/v1/admin/move:retry",
        "/api/v1/admin/move:start",
        "/api/v1/admin/move:switch",
        "/api/v1/admin/local-runner",
        "/api/v1/admin/local-runner:disable",
        "/api/v1/admin/local-runner:enable",
        // Who pays for AI (OV5d).
        "/api/v1/admin/ai-payer",
        "/api/v1/admin/runner-pairing-installer",
        "/api/v1/admin/runner-pairing-tokens",
        "/api/v1/admin/runner-pairing-tokens/{id}/join",
        "/api/v1/admin/runner-pairing-tokens/{id}:address",
        "/api/v1/admin/runner-pairing-tokens:helm",
        "/api/v1/admin/runner-pairings",
        "/api/v1/admin/runner-pairings/{id}:cancel",
        "/api/v1/admin/runner-pairings/{id}:confirm",
        "/api/v1/admin/runner-pairings:discover",
        // Cloud servers created from Admin > Runners (OV4d).
        "/api/v1/admin/runner-servers",
        "/api/v1/admin/runner-servers/digitalocean/choices",
        "/api/v1/admin/runner-servers/options",
        "/api/v1/admin/runner-servers/{id}",
        "/api/v1/admin/runner-servers/{id}/destroy-check",
        "/api/v1/admin/runner-servers/{id}:destroy",
        "/api/v1/admin/runner-servers/{id}:purge",
        "/api/v1/admin/runners",
        "/api/v1/admin/runners/{name}",
        "/api/v1/admin/runners/{name}:disable",
        "/api/v1/admin/runners/{name}:drain",
        "/api/v1/admin/runners/{name}:enable",
        "/api/v1/admin/runners/{name}:unpair",
        "/api/v1/admin/runners/{name}/secrets",
        "/api/v1/admin/runners/{name}/secrets/{secret}",
        "/api/v1/admin/runners:setDefault",
        "/api/v1/admin/runners:setProjectDefault",
        "/api/v1/refs:resolve",
        "/api/v1/refs/{ref}",
        "/api/v1/refs/{ref}/links",
        "/api/v1/search",
        // Tasks core, Group C commands and catalogs (WK1a)
        "/api/v1/tasks",
        "/api/v1/tasks:query",
        "/api/v1/tasks/views",
        "/api/v1/tasks/{key}",
        "/api/v1/tasks/{key}:restore",
        "/api/v1/tasks/{key}:archive",
        "/api/v1/tasks/{key}:unarchive",
        "/api/v1/tasks/{key}:move",
        "/api/v1/tasks/{key}:accept",
        "/api/v1/tasks/{key}:dismiss",
        "/api/v1/tasks/{key}:editDescription",
        "/api/v1/tasks/{key}:setVisibility",
        "/api/v1/tasks/{key}:clearSourceExcerpt",
        "/api/v1/tasks/{key}:subscribe",
        "/api/v1/tasks/{key}:unsubscribe",
        "/api/v1/tasks/{key}:favourite",
        "/api/v1/tasks/{key}:unfavourite",
        "/api/v1/tasks:favourites",
        "/api/v1/tasks/{key}/relations",
        "/api/v1/tasks/{key}/relations/{id}",
        "/api/v1/tasks/{key}/code-links",
        "/api/v1/tasks/{key}/code-links/{id}",
        "/api/v1/tasks/{key}:moveToProject",
        "/api/v1/tasks:batchUpdate",
        "/api/v1/tasks/labels",
        "/api/v1/tasks/labels/{id}",
        "/api/v1/tasks/labels/{id}:merge",
        "/api/v1/tasks/types",
        "/api/v1/tasks/types/{key}",
        // the platform files service (SV2)
        "/api/v1/files/uploads",
        "/api/v1/files/uploads/{id}",
        "/api/v1/files/uploads/{id}:complete",
        "/api/v1/files/uploads/{id}:refresh",
        "/api/v1/files/{id}",
        "/api/v1/files/{id}/content",
        // the shell (SV8a): Inbox, comments, saved views, preferences and RUM
        "/api/v1/inbox/items",
        "/api/v1/inbox/items/{id}:done",
        "/api/v1/inbox/items/{id}:snooze",
        "/api/v1/inbox/items/{id}:unread",
        // Inbox Undo (UI4): the inverses of done and snooze
        "/api/v1/inbox/items/{id}:reopen",
        "/api/v1/inbox/items/{id}:unsnooze",
        "/api/v1/inbox/items:batchUpdate",
        "/api/v1/inbox/counts",
        // The server-built notification title of an item (OS3i-2, ADR-0116 D9)
        "/api/v1/inbox/items/{id}/notification",
        "/api/v1/comments",
        "/api/v1/comments/{id}",
        "/api/v1/comments/{id}:close",
        "/api/v1/comments/{id}:reopen",
        "/api/v1/views",
        "/api/v1/views/{id}",
        "/api/v1/me/preferences",
        // Web Push (OS3f, ADR-0116)
        "/api/v1/me/push-config",
        "/api/v1/me/push-subscriptions",
        "/api/v1/me/push-subscriptions:remove",
        // Recent items (home-launchpad HL1)
        "/api/v1/me/visits",
        "/api/v1/rum",
        // The first-run checklist (OB1, ADR-0109)
        "/api/v1/onboarding",
        "/api/v1/onboarding/steps/{id}:tick",
        "/api/v1/onboarding:complete",
        // The instance policy of each step (OS6e, ADR-0120)
        "/api/v1/admin/onboarding/steps",
        "/api/v1/admin/onboarding/steps/{id}",
        // Instance setup (OS6c, ADR-0120)
        "/api/v1/admin/instance",
        "/api/v1/admin/instance/environment",
        "/api/v1/admin/instance/steps",
        "/api/v1/admin/instance/steps/{id}:complete",
        "/api/v1/admin/instance/steps/{id}:dismiss",
        "/api/v1/admin/instance/steps/{id}:reopen",
        "/api/v1/admin/instance/checklist",
        "/api/v1/admin/instance/presets",
        "/api/v1/admin/instance/presets/{id}:apply",
        "/api/v1/admin/instance/setup:complete",
        // Notes (WK2a): spaces, members and pages
        "/api/v1/notes/spaces",
        "/api/v1/notes/spaces/{id}",
        "/api/v1/notes/spaces/{id}:archive",
        "/api/v1/notes/spaces/{id}/members",
        "/api/v1/notes/spaces/{id}/members/{user_id}",
        "/api/v1/notes/spaces/{id}/tree",
        "/api/v1/notes",
        "/api/v1/notes:query",
        "/api/v1/notes/trash",
        "/api/v1/notes/shared",
        "/api/v1/notes/{key}",
        "/api/v1/notes/{key}/content",
        "/api/v1/notes/{key}/edits",
        "/api/v1/notes/{key}/edits/{edit_id}:revert",
        "/api/v1/notes/{key}/export",
        "/api/v1/notes/{key}/shares",
        "/api/v1/notes/{key}/shares/{user_id}",
        "/api/v1/notes/{key}:move",
        "/api/v1/notes/{key}:moveToProject",
        "/api/v1/notes/{key}:restore",
        "/api/v1/notes/{key}:attach",
        "/api/v1/notes/{key}:detach",
        "/api/v1/notes/{key}:edit",
        // Boards (BD1b)
        "/api/v1/boards",
        "/api/v1/boards/{key}",
        "/api/v1/boards/{key}/link-preview",
        "/api/v1/boards/{key}/members",
        "/api/v1/boards/{key}/members/{principal}",
        "/api/v1/boards/{key}/versions",
        "/api/v1/boards/{key}/versions/{id}",
        "/api/v1/boards/{key}/versions/{id}:restore",
        "/api/v1/boards/{key}:archive",
        "/api/v1/boards/{key}:duplicate",
        "/api/v1/boards/{key}:opened",
        "/api/v1/boards/{key}:restore",
        "/api/v1/boards/{key}:star",
        "/api/v1/boards/{key}:unstar",
        "/api/v1/boards/{key}:saveAsTemplate",
        "/api/v1/boards/{key}:saveFrameAsTemplate",
        "/api/v1/boards/{key}:setThumbnail",
        "/api/v1/boards/{key}:unarchive",
        "/api/v1/boards/shortcuts",
        "/api/v1/boards/{key}/viewers/history",
        "/api/v1/board-folders",
        "/api/v1/board-folders/{id}",
        "/api/v1/board-templates",
        // Campaigns (CM1 B3)
        "/api/v1/campaigns",
        "/api/v1/campaigns/calendar",
        "/api/v1/campaigns/currency",
        "/api/v1/campaigns/currency:change",
        "/api/v1/campaigns/import/accounts",
        "/api/v1/campaigns/import/accounts/{id}",
        "/api/v1/campaigns/import/accounts/{id}:resync",
        "/api/v1/campaigns/import/connectors",
        "/api/v1/campaigns/import/objects",
        "/api/v1/campaigns/import/objects/{id}",
        "/api/v1/campaigns/import/runs",
        "/api/v1/campaigns/import/unattributed",
        "/api/v1/campaigns/portfolio",
        "/api/v1/campaigns/templates",
        "/api/v1/campaigns/templates/{id}",
        "/api/v1/campaigns/unmapped-answers",
        "/api/v1/campaigns/unmapped-answers:dismiss",
        "/api/v1/campaigns/unmapped-answers:map",
        "/api/v1/campaigns/{key}",
        "/api/v1/campaigns/{key}/attendees:import",
        "/api/v1/campaigns/{key}/experiment",
        "/api/v1/campaigns/{key}:setExperiment",
        "/api/v1/campaigns/{key}/aliases",
        "/api/v1/campaigns/{key}/aliases/{answer}",
        "/api/v1/campaigns/{key}/funnel",
        "/api/v1/campaigns/{key}/goals",
        "/api/v1/campaigns/{key}/import",
        "/api/v1/campaigns/{key}/leads",
        "/api/v1/campaigns/{key}/leads:retract",
        "/api/v1/campaigns/{key}/links",
        "/api/v1/campaigns/{key}/links/{code}:archive",
        "/api/v1/campaigns/{key}/measurement",
        "/api/v1/campaigns/{key}/pacing",
        "/api/v1/campaigns/{key}/partners",
        "/api/v1/campaigns/{key}/partners/{id}",
        "/api/v1/campaigns/{key}/partners/{id}/feedback",
        "/api/v1/campaigns/{key}/partners/{id}/feedback/{fid}",
        "/api/v1/campaigns/{key}/partners/{id}/feedback/{fid}:sendToProduct",
        "/api/v1/campaigns/{key}/partners/{id}/feedback/{fid}:toTask",
        "/api/v1/campaigns/{key}/partners/{id}:createLink",
        "/api/v1/campaigns/{key}/partners/{id}:move",
        "/api/v1/campaigns/{key}/partners/{id}:recordAccess",
        "/api/v1/campaigns/{key}/readouts",
        "/api/v1/campaigns/{key}/readouts/{window}:take",
        "/api/v1/campaigns/{key}/readouts/{window}:waive",
        "/api/v1/campaigns/{key}/readouts:draft",
        "/api/v1/campaigns/{key}/spend",
        "/api/v1/campaigns/{key}/spend/{id}",
        "/api/v1/campaigns/{key}/tasks",
        "/api/v1/campaigns/{key}:close",
        "/api/v1/campaigns/{key}:complete",
        "/api/v1/campaigns/{key}:correctVerdict",
        "/api/v1/campaigns/{key}:headline",
        "/api/v1/campaigns/{key}:launch",
        "/api/v1/campaigns/{key}:measure",
        "/api/v1/campaigns/{key}:pause",
        "/api/v1/campaigns/{key}:plan",
        "/api/v1/campaigns/{key}:reopen",
        "/api/v1/campaigns/{key}:resume",
        "/api/v1/campaigns/{key}:stop",
        "/api/v1/campaigns:query",
        "/api/v1/campaigns:utm",
        "/api/v1/board-templates/{key}/items",
        // Threads (AG6a G4)
        "/api/v1/threads",
        "/api/v1/threads/branches",
        "/api/v1/threads/counts",
        "/api/v1/threads/options",
        "/api/v1/threads/runners",
        "/api/v1/threads/pool/buckets",
        "/api/v1/threads/pool/buckets/{id}",
        "/api/v1/threads/pool/buckets/{id}/credential",
        "/api/v1/threads/pool/buckets/{id}:check",
        "/api/v1/threads/pool/buckets/{id}:disable",
        "/api/v1/threads/pool/buckets/{id}:drain",
        "/api/v1/threads/pool/buckets/{id}:enable",
        "/api/v1/threads/pool/pooled-acceptance",
        "/api/v1/threads/pool/summary",
        "/api/v1/threads/repos",
        "/api/v1/threads/repos/available",
        "/api/v1/threads/skills",
        "/api/v1/threads/skills/{id}",
        "/api/v1/threads/skills/{id}/versions",
        "/api/v1/threads/skills/{id}/versions/{version}",
        "/api/v1/threads/skills/{id}/versions/{version}:restore",
        "/api/v1/threads/skills:import",
        "/api/v1/threads/skillsets/{project}",
        "/api/v1/threads/{key}",
        "/api/v1/threads/{key}/approvals",
        "/api/v1/threads/{key}/approvals/{id}:resolve",
        "/api/v1/threads/{key}/blobs/{id}",
        "/api/v1/threads/{key}/context",
        "/api/v1/threads/{key}/context/{id}",
        "/api/v1/threads/{key}/events",
        "/api/v1/threads/{key}/first-input",
        "/api/v1/threads/{key}/members",
        "/api/v1/threads/{key}/members/{user_id}",
        "/api/v1/threads/{key}/messages",
        "/api/v1/threads/{key}/messages/{seq}:resend",
        "/api/v1/threads/{key}/prs",
        "/api/v1/threads/{key}:continueOnRunner",
        "/api/v1/threads/{key}:finish",
        "/api/v1/threads/{key}:handover",
        "/api/v1/threads/{key}:handoverAccept",
        "/api/v1/threads/{key}:handoverDecline",
        "/api/v1/threads/{key}:interrupt",
        "/api/v1/threads/{key}:presence",
        "/api/v1/threads/{key}:resume",
        "/api/v1/threads/{key}:retry",
        "/api/v1/threads/{key}:stop",
        "/api/v1/threads/{key}:suspend",
        "/api/v1/threads/{key}:switchDriver",
        "/api/v1/review/proposals",
        "/api/v1/review/proposals/{key}",
        "/api/v1/review/proposals/{key}:approve",
        "/api/v1/review/proposals/{key}:reject",
        "/api/v1/review/proposals/{key}:withdraw",
        "/api/v1/review/proposals/{key}:retry",
        "/api/v1/review/proposals/{key}:revert",
        // Projects (ADR-0112, PJ1a): the registry
        "/api/v1/plugins",
        "/api/v1/plugins/availability",
        "/api/v1/me/plugin-prefs/{plugin_id}",
        "/api/v1/me/plugin-prefs/{plugin_id}/{key}",
        "/api/v1/plugins/{id}",
        "/api/v1/plugins/{id}/content",
        "/api/v1/plugins/{id}/log",
        "/api/v1/plugins/{id}/purge-preview",
        "/api/v1/plugins/{id}:disable",
        "/api/v1/plugins/{id}:enable",
        "/api/v1/plugins/{id}:purge",
        "/api/v1/plugins/{id}:remove",
        "/api/v1/plugins/{id}:rotateCredentials",
        "/api/v1/plugins/{id}/service",
        "/api/v1/plugins/{id}:refreshTools",
        "/api/v1/plugins/{id}/deliveries",
        "/api/v1/plugins/{id}/deliveries/{delivery}:retry",
        "/api/v1/plugins/{id}/events",
        "/api/v1/plugins/{id}/data/{collection}",
        "/api/v1/plugins/{id}/data/{collection}/{key}",
        "/api/v1/plugins/{id}/panel-data/{collection}",
        "/api/v1/plugins/{id}/panel-data/{collection}/{key}",
        "/api/v1/plugins/{id}:upgrade",
        "/api/v1/plugins:plan",
        "/api/v1/plugins:install",
        "/api/v1/marketplaces",
        "/api/v1/marketplaces:preview",
        "/api/v1/marketplaces/{id}",
        "/api/v1/marketplaces/{id}/plugins",
        "/api/v1/marketplaces/{id}/pending-builds",
        "/api/v1/marketplaces/{id}/usage",
        "/api/v1/marketplaces/{id}:refresh",
        "/api/v1/marketplaces/{id}:remove",
        "/api/v1/projects",
        "/api/v1/projects:activateIsolation",
        "/api/v1/projects/{slug}",
        "/api/v1/projects/{slug}:archive",
        "/api/v1/projects/{slug}:restore",
        "/api/v1/projects/{slug}:changeCurrency",
        "/api/v1/projects/{slug}/members",
        "/api/v1/projects/{slug}/members/{user}",
        "/api/v1/projects/{slug}/modules",
        "/api/v1/projects/{slug}/modules/{module}:enable",
        "/api/v1/projects/{slug}/modules/{module}:disable",
        "/api/v1/projects/{slug}/modules/{module}:finishSetup",
        "/api/v1/projects/{slug}/resources",
        "/api/v1/projects/{slug}/resources/{id}",
        // Loops (AG7): the loop, its versions, lifecycle, runs and templates
        "/api/v1/loops",
        "/api/v1/loops:query",
        "/api/v1/loops:freeze",
        "/api/v1/loops:unfreeze",
        "/api/v1/loops:previewSchedule",
        "/api/v1/loop-templates",
        "/api/v1/loops/plugin-tools",
        "/api/v1/loops/{key}",
        "/api/v1/loops/{key}:saveDraft",
        "/api/v1/loops/{key}:publish",
        "/api/v1/loops/{key}:pause",
        "/api/v1/loops/{key}:resume",
        "/api/v1/loops/{key}:archive",
        "/api/v1/loops/{key}:run",
        "/api/v1/loops/{key}/versions",
        "/api/v1/loops/{key}/versions/{n}",
        "/api/v1/loops/{key}/access",
        "/api/v1/loops/{key}/runs",
        "/api/v1/loops/{key}/runs/{n}",
        "/api/v1/loops/{key}/runs/{n}/events",
        "/api/v1/loops/{key}/runs/{n}:cancel",
        "/api/v1/loops/{key}/reviews",
        "/api/v1/integrations/catalog",
        "/api/v1/integrations/connections",
        "/api/v1/integrations/connections:connect",
        "/api/v1/integrations/connections/{id}:connect",
        "/api/v1/integrations/connections/{id}:disconnect",
        // CRM (CC4 groups A to F): companies, deals, people, pipelines, fields, the board and export
        "/api/v1/companies",
        "/api/v1/companies:query",
        "/api/v1/companies/views",
        "/api/v1/companies/{key}",
        "/api/v1/companies/{key}:restore",
        "/api/v1/companies/{key}/domains",
        "/api/v1/companies/{key}/domains/{domain}",
        "/api/v1/companies/{key}/contacts",
        "/api/v1/companies/{key}/contacts/{person}",
        "/api/v1/companies/{key}/timeline",
        "/api/v1/companies/{key}:merge",
        "/api/v1/companies/{key}/merge-preview",
        "/api/v1/deals",
        "/api/v1/deals:query",
        "/api/v1/deals/{key}",
        "/api/v1/deals/{key}:move",
        "/api/v1/deals/{key}:close",
        "/api/v1/deals/{key}:reopen",
        "/api/v1/deals/{key}:setNextAction",
        "/api/v1/people",
        "/api/v1/people:query",
        "/api/v1/people/{key}",
        "/api/v1/people/{key}:merge",
        "/api/v1/people/{key}/merge-preview",
        "/api/v1/crm/pipelines",
        "/api/v1/crm/pipelines/{slug}",
        "/api/v1/crm/pipelines/{slug}/stages/{key}",
        "/api/v1/crm/pipelines/{slug}/board",
        "/api/v1/crm/pipelines/{slug}/summary",
        "/api/v1/crm/pipelines/{slug}:linkDeals",
        "/api/v1/crm/pipelines/{slug}:previewPricing",
        "/api/v1/crm/pipelines/{slug}/stage-hints",
        "/api/v1/crm/pipelines/{slug}/board/stages/{key}",
        "/api/v1/crm/fields",
        "/api/v1/crm/export",
        "/api/v1/crm/resolve",
        "/api/v1/crm/signal-rules",
        "/api/v1/crm/signal-rules/{key}",
        "/api/v1/crm/signals",
        "/api/v1/crm/signals:count",
        "/api/v1/crm/signals/{id}:acknowledge",
        "/api/v1/crm/signals/{id}:followUp",
        "/api/v1/companies/{key}/revenue",
        "/api/v1/companies/{key}/accounts",
        "/api/v1/companies/{key}/accounts/{account_ref}",
        "/api/v1/crm/suggestions",
        "/api/v1/crm/suggestions/{domain}:add",
        "/api/v1/crm/suggestions/{domain}:ignore",
        "/api/v1/crm/match-overrides",
        "/api/v1/crm/match-overrides/{id}",
        "/api/v1/directory/backfills/{id}",
        "/api/v1/directory/sources",
        "/api/v1/directory/sources/{id}",
        "/api/v1/directory/sources/{id}:backfill",
        "/api/v1/directory/sources/{id}:previewBackfill",
        "/api/v1/directory/{ref}",
        "/api/v1/directory/{ref}/attributes",
        "/api/v1/directory/{ref}/candidates",
        "/api/v1/directory/{ref}:merge",
        "/api/v1/directory/{ref}:unmerge",
        "/api/v1/integrations/oauth/callback",
        "/api/v1/meetings",
        "/api/v1/meetings/action-items",
        "/api/v1/meetings/recorder",
        "/api/v1/meetings/series",
        "/api/v1/meetings/series/{id}",
        "/api/v1/meetings/{key}",
        "/api/v1/meetings/{key}/transcript",
        "/api/v1/meetings/{key}/transcript/download",
        "/api/v1/meetings/{key}/media",
        "/api/v1/meetings/{key}/media/captions.vtt",
        "/api/v1/meetings/{key}/media/timeline.json",
        "/api/v1/meetings/{key}/summary",
        "/api/v1/meetings/{key}/speakers/{id}",
        "/api/v1/meetings/{key}/decisions/{id}",
        "/api/v1/meetings/{key}/decisions/{id}:dismiss",
        "/api/v1/meetings/{key}/action-items/{id}",
        "/api/v1/meetings/{key}/action-items:acceptAll",
        "/api/v1/meetings/{key}:skip",
        "/api/v1/meetings/{key}:unskip",
        "/api/v1/meetings/{key}:regenerate",
        "/api/v1/meetings/{key}:retry",
        "/api/v1/meetings/{key}:share",
        "/api/v1/meetings/{key}:unshare",
        "/api/v1/meetings/{key}:addToCrm",
        "/api/v1/meetings/{key}:dismissCrmSuggestion",
        "/api/v1/outreach/drafts",
        "/api/v1/outreach/drafts/{key}",
        "/api/v1/outreach/messages",
        "/api/v1/outreach/messages/{id}",
        "/api/v1/revenue/builds",
        "/api/v1/revenue/cashflow",
        "/api/v1/revenue/catalog",
        "/api/v1/revenue/catalog/prices",
        "/api/v1/revenue/catalog/prices/{price_id}",
        "/api/v1/revenue/catalog/products",
        "/api/v1/revenue/churn",
        "/api/v1/revenue/cohorts",
        "/api/v1/revenue/customers",
        "/api/v1/revenue/customers/{source}/{customer_id}",
        "/api/v1/revenue/customers/{source}/{customer_id}:acceptSuggestion",
        "/api/v1/revenue/customers/{source}/{customer_id}:link",
        "/api/v1/revenue/customers/{source}/{customer_id}:unlink",
        "/api/v1/revenue/exclusions",
        "/api/v1/revenue/exclusions/{id}",
        "/api/v1/revenue/mapping/unmapped",
        "/api/v1/revenue/metered",
        "/api/v1/revenue/methodology",
        "/api/v1/revenue/methodology/changes",
        "/api/v1/revenue/movements",
        "/api/v1/revenue/movements/activities",
        "/api/v1/revenue/movements/largest",
        "/api/v1/revenue/mrr",
        "/api/v1/revenue/mrr-overrides",
        "/api/v1/revenue/mrr-overrides/{id}",
        "/api/v1/revenue/price-overrides",
        "/api/v1/revenue/price-overrides/{id}",
        "/api/v1/revenue/seat-settings/{source}",
        "/api/v1/revenue/segments",
        "/api/v1/revenue/segments/{id}",
        "/api/v1/revenue/sources",
        "/api/v1/revenue/sources/{key}:backfill",
        "/api/v1/revenue/sources/{key}:pause",
        "/api/v1/revenue/sources/{key}:pull",
        "/api/v1/revenue/sources/{key}:replay",
        "/api/v1/revenue/sources/{key}:resume",
        "/api/v1/revenue/status",
        "/api/v1/revenue/summary",
        "/runner/aws-runner.yaml",
        "/runner/chart.tgz",
        "/runner/install.sh",
    ]
    .map(str::to_owned)
    .into();
    assert_eq!(paths(&doc), expected);
    let text = doc.to_string();
    assert!(
        !text.contains("widget") && !text.contains("gadget"),
        "no fixture in the document"
    );
    assert_eq!(doc["openapi"], "3.1.0");
    // every operation has an id, and the ids are unique
    let ids: Vec<&str> = doc["paths"]
        .as_object()
        .unwrap()
        .values()
        .flat_map(|item| item.as_object().unwrap().values())
        .map(|op| op["operationId"].as_str().expect("an operationId"))
        .collect();
    let unique: BTreeSet<&str> = ids.iter().copied().collect();
    assert_eq!(ids.len(), unique.len(), "{ids:?}");
}

#[tokio::test]
async fn the_document_lists_all_eight_review_operations() {
    let doc = generated().await;
    for (method, path, operation) in [
        (
            "post",
            "/api/v1/review/proposals",
            "review_proposals_create",
        ),
        ("get", "/api/v1/review/proposals", "review_proposals_list"),
        (
            "get",
            "/api/v1/review/proposals/{key}",
            "review_proposals_get",
        ),
        (
            "post",
            "/api/v1/review/proposals/{key}:approve",
            "review_proposals_approve",
        ),
        (
            "post",
            "/api/v1/review/proposals/{key}:reject",
            "review_proposals_reject",
        ),
        (
            "post",
            "/api/v1/review/proposals/{key}:withdraw",
            "review_proposals_withdraw",
        ),
        (
            "post",
            "/api/v1/review/proposals/{key}:retry",
            "review_proposals_retry",
        ),
        (
            "post",
            "/api/v1/review/proposals/{key}:revert",
            "review_proposals_revert",
        ),
    ] {
        assert_eq!(
            doc["paths"][path][method]["operationId"], operation,
            "{method} {path}"
        );
    }
}

#[tokio::test]
async fn the_document_is_what_a_built_app_mounts() {
    let t = support::app_with(vec![]).await;
    let mounted = serde_json::to_value(wrapt_app::http::document(&t.app).unwrap()).unwrap();
    assert_eq!(generated().await, mounted);
    assert_eq!(operations(&mounted), operations(&generated().await));
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_committed_document_is_current() {
    let doc = wrapt_app::http::static_document().await.unwrap();
    let fresh = openapi::to_json(&doc);
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../server/openapi.json");
    let committed = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e}; run `cargo xtask openapi`", path.display()));
    assert!(
        committed == fresh,
        "crates/apps/server/openapi.json is out of date; run `cargo xtask openapi` and commit it"
    );
}

/// The settings patch's only member is required (`{}` is a `422`), while it may
/// be `null` (a reset), so the generated client types `value` as required, not optional.
#[tokio::test]
async fn the_settings_patch_requires_its_value_member() {
    let doc = generated().await;
    let patch = &doc["components"]["schemas"]["AdminSettingPatch"];
    assert_eq!(patch["required"], serde_json::json!(["value"]), "{patch}");
    assert_eq!(patch["additionalProperties"], false, "{patch}");
}

fn collect_refs(value: &Value, out: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            for (key, v) in map {
                match (key.as_str(), v) {
                    ("$ref", Value::String(target)) => {
                        out.insert(target.clone());
                    }
                    _ => collect_refs(v, out),
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|v| collect_refs(v, out)),
        _ => {}
    }
}

#[tokio::test]
async fn every_reference_in_the_document_resolves() {
    let doc = generated().await;
    let mut refs = BTreeSet::new();
    collect_refs(&doc, &mut refs);
    let unresolved: Vec<&String> = refs
        .iter()
        .filter(|target| {
            ["schemas", "responses", "parameters"]
                .iter()
                .all(|section| {
                    target
                        .strip_prefix(&format!("#/components/{section}/"))
                        .is_none_or(|name| doc["components"][*section].get(name).is_none())
                })
        })
        .collect();
    assert!(unresolved.is_empty(), "dangling references: {unresolved:?}");
}

/// Every component the analytics API declares through `ToSchema` (with the ones it pulls in) is
/// in the composed document with its own shape: a name another module or the platform also
/// declares would silently replace it.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn analytics_components_keep_their_own_shape_in_the_composed_document() {
    let doc = generated().await;
    let components = &doc["components"]["schemas"];
    let mut own: Vec<(
        String,
        utoipa::openapi::RefOr<utoipa::openapi::schema::Schema>,
    )> = Vec::new();
    macro_rules! collect {
        ($($t:ty),+ $(,)?) => {$(
            own.push((
                <$t as utoipa::ToSchema>::name().to_string(),
                <$t as utoipa::PartialSchema>::schema(),
            ));
            <$t as utoipa::ToSchema>::schemas(&mut own);
        )+};
    }
    collect!(
        wrapt_analytics_api::AdHocQuery,
        wrapt_analytics_api::AdHocResult,
        wrapt_analytics_api::ArmDayCount,
        wrapt_analytics_api::ArmSums,
        wrapt_analytics_api::ArmUnits,
        wrapt_analytics_api::BreakdownQuery,
        wrapt_analytics_api::BreakdownRow,
        wrapt_analytics_api::BrowserKeyInfo,
        wrapt_analytics_api::Cap,
        wrapt_analytics_api::CertificationRecord,
        wrapt_analytics_api::CohortRow,
        wrapt_analytics_api::Compare,
        wrapt_analytics_api::CompiledUnitValues,
        wrapt_analytics_api::ConsentMode,
        wrapt_analytics_api::ConsentPolicy,
        wrapt_analytics_api::Covariate,
        wrapt_analytics_api::CreateMetric,
        wrapt_analytics_api::CreateProperty,
        wrapt_analytics_api::CreateWriteKey,
        wrapt_analytics_api::CreatedProperty,
        wrapt_analytics_api::DataThrough,
        wrapt_analytics_api::DefinitionChange,
        wrapt_analytics_api::Diagnostics,
        wrapt_analytics_api::Dimension,
        wrapt_analytics_api::DimensionList,
        wrapt_analytics_api::Direction,
        wrapt_analytics_api::EvaluateRequest,
        wrapt_analytics_api::EvaluateResult,
        wrapt_analytics_api::EventRef,
        wrapt_analytics_api::EventSelector,
        wrapt_analytics_api::ExperimentSpec,
        wrapt_analytics_api::ExposureSource,
        wrapt_analytics_api::ExposureWindow,
        wrapt_analytics_api::FactView,
        wrapt_analytics_api::Filter,
        wrapt_analytics_api::FilterOp,
        wrapt_analytics_api::FunnelOrder,
        wrapt_analytics_api::FunnelQuery,
        wrapt_analytics_api::FunnelResult,
        wrapt_analytics_api::FunnelStep,
        wrapt_analytics_api::FunnelStepResult,
        wrapt_analytics_api::FunnelUnit,
        wrapt_analytics_api::Grain,
        wrapt_analytics_api::HostEntry,
        wrapt_analytics_api::ListMetrics,
        wrapt_analytics_api::Measure,
        wrapt_analytics_api::MeasureKind,
        wrapt_analytics_api::MetricEvaluation,
        wrapt_analytics_api::MetricFormat,
        wrapt_analytics_api::MetricList,
        wrapt_analytics_api::MetricQueryRequest,
        wrapt_analytics_api::MetricQueryResponse,
        wrapt_analytics_api::MetricRef,
        wrapt_analytics_api::MetricSource,
        wrapt_analytics_api::MetricSpec,
        wrapt_analytics_api::MetricStatus,
        wrapt_analytics_api::MetricSummary,
        wrapt_analytics_api::MetricType,
        wrapt_analytics_api::MetricUnit,
        wrapt_analytics_api::MetricVersionView,
        wrapt_analytics_api::MetricView,
        wrapt_analytics_api::NewMetricVersion,
        wrapt_analytics_api::NewWriteKey,
        wrapt_analytics_api::Outcome,
        wrapt_analytics_api::Point,
        wrapt_analytics_api::Population,
        wrapt_analytics_api::Property,
        wrapt_analytics_api::PropertyKind,
        wrapt_analytics_api::PropertyList,
        wrapt_analytics_api::QueryMeta,
        wrapt_analytics_api::RetentionMode,
        wrapt_analytics_api::RetentionPeriod,
        wrapt_analytics_api::RetentionQuery,
        wrapt_analytics_api::RetentionUnit,
        wrapt_analytics_api::ReturnEvent,
        wrapt_analytics_api::RevenueFact,
        wrapt_analytics_api::SeenEvent,
        wrapt_analytics_api::Series,
        wrapt_analytics_api::SeriesDef,
        wrapt_analytics_api::SeriesMeasure,
        wrapt_analytics_api::SetConsentPolicy,
        wrapt_analytics_api::SqlParam,
        wrapt_analytics_api::SqlValue,
        wrapt_analytics_api::TimeRange,
        wrapt_analytics_api::TrendGrain,
        wrapt_analytics_api::TrendQuery,
        wrapt_analytics_api::UnitType,
        wrapt_analytics_api::UpdateMetric,
        wrapt_analytics_api::UpdateProperty,
        wrapt_analytics_api::Window,
        wrapt_analytics_api::WindowFrom,
        wrapt_analytics_api::WriteKeyInfo
    );
    let mut compared = 0;
    for (name, schema) in &own {
        let Some(composed) = components.get(name.as_str()) else {
            continue;
        };
        assert_eq!(
            composed,
            &serde_json::to_value(schema).unwrap(),
            "component `{name}` differs from the analytics type of that name"
        );
        compared += 1;
    }
    assert!(
        compared > 40,
        "only {compared} analytics components were compared"
    );
}

/// The analytics filter is its own component, and a metric query's `filters` use it.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_metric_query_filters_use_the_analytics_filter() {
    let doc = generated().await;
    let schemas = &doc["components"]["schemas"];
    let items = &schemas["MetricQueryRequest"]["properties"]["filters"]["items"];
    assert_eq!(
        items["$ref"], "#/components/schemas/AnalyticsFilter",
        "{items}"
    );
    let filter = &schemas["AnalyticsFilter"];
    for field in ["field", "op"] {
        assert!(filter["properties"].get(field).is_some(), "{filter}");
    }
    assert!(filter["properties"].get("value").is_some(), "{filter}");
    let op = &schemas["FilterOp"];
    assert!(op.to_string().contains("is_set"), "{op}");
}

/// The shell's review reject body and the A/B reject body share a Rust-side name pattern; each
/// keeps its own component, so the merged document does not overwrite one with the other.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn review_and_ab_reject_bodies_keep_their_own_schemas() {
    let doc = generated().await;
    let schemas = &doc["components"]["schemas"];
    let body_props = |path: &str| {
        let mut schema =
            &doc["paths"][path]["post"]["requestBody"]["content"]["application/json"]["schema"];
        while let Some(target) = schema["$ref"].as_str() {
            schema = &schemas[target.rsplit('/').next().unwrap()];
        }
        schema["properties"].clone()
    };
    let review = body_props("/api/v1/review/proposals/{key}:reject");
    assert!(review.get("reason_code").is_some(), "{review}");
    let ab = body_props("/api/v1/ab/{key}:reject");
    assert!(ab.get("reason").is_some(), "{ab}");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn revenue_schemas_are_revenue_owned_and_limits_are_query_parameters() {
    let doc = generated().await;
    let schemas = &doc["components"]["schemas"];

    let accept =
        &doc["paths"]["/api/v1/revenue/customers/{source}/{customer_id}:acceptSuggestion"]["post"];
    for body in accept["requestBody"]["content"]
        .as_object()
        .unwrap()
        .values()
    {
        assert_eq!(
            body["schema"]["$ref"],
            "#/components/schemas/RevenueAcceptSuggestion"
        );
    }
    assert!(
        schemas["RevenueAcceptSuggestion"]["properties"]
            .get("suggestion_id")
            .is_some()
    );
    // The Tasks body keeps its own schema.
    assert!(
        schemas["AcceptSuggestion"]["properties"]
            .get("status")
            .is_some()
    );

    let cohorts = &schemas["CohortMatrix"]["properties"]["cohorts"]["items"];
    assert_eq!(cohorts["$ref"], "#/components/schemas/RevenueCohortRow");
    assert!(
        schemas["RevenueCohortRow"]["properties"]
            .get("cohort")
            .is_some()
    );

    for path in ["/api/v1/revenue/mapping/unmapped", "/api/v1/revenue/builds"] {
        let params = doc["paths"][path]["get"]["parameters"].as_array().unwrap();
        let limit = params.iter().find(|p| p["name"] == "limit").unwrap();
        assert_eq!(limit["in"], "query", "{path}");
        assert_ne!(limit["required"], true, "{path}");
    }
}

/// ADR-0004 has no `PUT`: Boards stars and unstars with the custom methods `:star` and
/// `:unstar`, so the idempotency layer (`POST`) covers them.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_boards_module_declares_no_put_operation() {
    let doc = generated().await;
    let paths = doc["paths"].as_object().unwrap();
    let puts: Vec<&String> = paths
        .iter()
        .filter(|(path, item)| path.starts_with("/api/v1/boards") && item.get("put").is_some())
        .map(|(path, _)| path)
        .collect();
    assert!(
        puts.is_empty(),
        "PUT operations in the Boards module: {puts:?}"
    );
    for (path, id) in [
        ("/api/v1/boards/{key}:star", "boards_star"),
        ("/api/v1/boards/{key}:unstar", "boards_unstar"),
    ] {
        assert_eq!(doc["paths"][path]["post"]["operationId"], id, "{path}");
    }
}

/// ADR-0004 has no `PUT`: the A/B module's three former `PUT` routes are `PATCH`, so the
/// idempotency layer (`POST` and `PATCH`) covers them.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_ab_module_declares_no_put_operation() {
    let doc = generated().await;
    let paths = doc["paths"].as_object().unwrap();
    let puts: Vec<&String> = paths
        .iter()
        .filter(|(path, item)| path.starts_with("/api/v1/ab") && item.get("put").is_some())
        .map(|(path, _)| path)
        .collect();
    assert!(
        puts.is_empty(),
        "PUT operations in the A/B module: {puts:?}"
    );
    for (path, id) in [
        (
            "/api/v1/ab/flags/{key}/rules/{environment}",
            "ab_flags_rules",
        ),
        ("/api/v1/ab/properties/{property}/aa", "ab_property_aa_set"),
        ("/api/v1/ab/{key}/manual-results", "ab_manual_results"),
    ] {
        assert_eq!(doc["paths"][path]["patch"]["operationId"], id, "{path}");
    }
}

/// Two different types must never register one component name: the document keeps one of them,
/// and the other's operations document the wrong shape (`StopBody`, A/B tests and Campaigns).
/// The router refuses the clash while the document is composed, so building it is the guard; the
/// message names both owners.
#[tokio::test]
async fn no_two_types_register_the_same_schema_name() {
    if let Err(error) = wrapt_app::http::static_document().await {
        panic!("the document cannot be composed: {error}");
    }
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_stop_bodies_of_ab_and_campaigns_are_their_own_commands() {
    let doc = generated().await;
    let schemas = &doc["components"]["schemas"];
    for (path, operation, schema, command) in [
        (
            "/api/v1/campaigns/{key}:stop",
            "campaigns_stop",
            "StopCampaignBody",
            "StopCampaign",
        ),
        (
            "/api/v1/ab/{key}:stop",
            "ab_stop",
            "StopBody",
            "StopExperiment",
        ),
    ] {
        let op = &doc["paths"][path]["post"];
        assert_eq!(op["operationId"], operation, "{path}");
        for body in op["requestBody"]["content"].as_object().unwrap().values() {
            assert_eq!(
                body["schema"]["$ref"],
                format!("#/components/schemas/{schema}"),
                "{operation}"
            );
        }
        assert_eq!(
            schemas[schema]["$ref"],
            format!("#/components/schemas/{command}"),
            "{schema}"
        );
    }
}

/// ADR-0109: there is no admin waiver of the first-run
/// checklist. A person who cannot finish a step stays pending; an admin revokes or re-invites.
#[tokio::test]
async fn there_is_no_waive_operation_anywhere() {
    let doc = generated().await;
    for (path, item) in doc["paths"].as_object().unwrap() {
        // Campaigns have their own, unrelated waiver of a readout; nothing else does.
        if path.starts_with("/api/v1/campaigns/") {
            continue;
        }
        assert!(!path.to_lowercase().contains("waive"), "{path}");
        for op in item.as_object().unwrap().values() {
            let id = op["operationId"]
                .as_str()
                .unwrap_or_default()
                .to_lowercase();
            assert!(!id.contains("waive"), "{path}: {id}");
        }
    }
    // Neither the user DTOs nor the onboarding block carry a waiver field.
    assert!(!doc.to_string().contains("onboarding_waived"));
}

/// CP3b: the two CRM fields CP3a deprecated are gone, and the bootstrap project's currency stays
/// optional in the schema (older typed clients are unaffected).
#[tokio::test]
async fn the_cp3b_removals_and_the_optional_project_currency_are_in_the_document() {
    let doc = generated().await;
    let schemas = &doc["components"]["schemas"];
    assert!(schemas["Pipeline"]["properties"].get("currency").is_none());
    assert!(
        schemas["BoardColumn"]["properties"]
            .get("without_seats")
            .is_none()
    );
    let project = &schemas["BootstrapProject"];
    assert!(project["properties"].get("currency").is_some());
    assert!(
        !project["required"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("currency")),
        "the bootstrap project's currency is optional"
    );
}

/// PJ8e (ADR-0112 "N+2", breaking): the `/threads/projects` aliases and their `Project` alias
/// response are gone; the registry's own `Project` (under `/api/v1/projects`) is what is left.
#[tokio::test]
async fn the_threads_project_aliases_are_removed_from_the_document() {
    let doc = generated().await;
    let paths = doc["paths"].as_object().unwrap();
    for path in paths.keys() {
        assert!(
            !path.starts_with("/api/v1/threads/projects"),
            "the alias path {path} is still documented"
        );
    }
    for operation in [
        "threads_projects_list",
        "threads_project_get",
        "threads_project_create",
        "threads_project_update",
        "threads_project_archive",
        "threads_project_restore",
    ] {
        assert!(
            !doc.to_string().contains(&format!("\"{operation}\"")),
            "{operation} is still documented"
        );
    }
    let schemas = &doc["components"]["schemas"];
    assert!(schemas.get("ProjectAlias").is_none());
    // The alias response shared the name `Project`; what remains has none of its alias fields.
    if let Some(project) = schemas.get("Project") {
        for field in ["legacy", "open_threads", "include_builtins"] {
            assert!(project["properties"].get(field).is_none(), "{field}");
        }
    }
    // The paths that replace them stay.
    for path in [
        "/api/v1/projects",
        "/api/v1/threads/repos",
        "/api/v1/threads/skillsets/{project}",
    ] {
        assert!(paths.contains_key(path), "{path}");
    }
}
