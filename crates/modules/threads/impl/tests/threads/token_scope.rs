//! A token without a `threads` scope reads nothing of this module (ADR-0009). The first test
//! walks every `GET` in the OpenAPI document, so a new route without the check fails here.

use serde_json::json;
use uuid::Uuid;

use crate::support::http::{Api, THREADS};

/// Lists that answer everybody with what they may see: nothing, for these tokens.
const FILTERED: [&str; 2] = [THREADS, "/api/v1/threads/counts"];

/// Answers everybody 404 here, because the thread has no blob. `chat` reads a real one.
const NEEDS_A_ROW: [&str; 1] = ["/api/v1/threads/{key}/blobs/{id}"];

/// Files a machine downloads before it has an account; they hold nothing of the workspace.
const PUBLIC: [&str; 3] = [
    "/runner/install.sh",
    "/runner/aws-runner.yaml",
    "/runner/chart.tgz",
];

#[tokio::test]
async fn a_token_of_another_module_reads_no_route_of_threads() {
    let api = Api::new_relaxed().await;
    let project = api.fx.pproject("App", &[("acme/app", "main")]).await;
    let made = api
        .create(
            "tok-ann",
            &[],
            json!({"goal": "Fix login", "project": project}),
        )
        .await;
    assert_eq!(made.status, 201, "{}", made.body);
    let key = made.body["key"].as_str().unwrap();

    let templates = api.spec.read_templates();
    for known in FILTERED.iter().chain(&PUBLIC).chain(&NEEDS_A_ROW) {
        assert!(
            templates.iter().any(|t| t == known),
            "{known} is not a route any more"
        );
    }
    let mut open = Vec::new();
    for template in &templates {
        if PUBLIC.contains(&template.as_str()) {
            continue;
        }
        let mut uri = template
            .replace("{key}", key)
            .replace("{project}", "app")
            .replace("{version}", "1")
            .replace("{name}", "docker")
            .replace("{id}", &Uuid::nil().to_string());
        if template.ends_with("/digitalocean/choices") {
            uri.push_str(&format!("?connection={}", Uuid::nil()));
        }
        for token in ["tok-ann-tasks-read", "tok-admin-tasks-read"] {
            let r = api.call(token, "GET", template, &uri, &[], None).await;
            let nothing = if FILTERED.contains(&template.as_str()) {
                r.status == 200
                    && r.body
                        .get("items")
                        .map_or(r.body["open"] == 0 && r.body["mine"] == 0, |items| {
                            *items == json!([])
                        })
            } else if r.status == 404 && !NEEDS_A_ROW.contains(&template.as_str()) {
                // Hidden, not merely missing: the thread's owner or an administrator reads the
                // same address.
                let mut readable = false;
                for reader in ["tok-ann-threads-read", "tok-admin"] {
                    let r = api.call(reader, "GET", template, &uri, &[], None).await;
                    readable |= r.status == 200;
                }
                readable
            } else {
                matches!(r.status, 403 | 404)
            };
            if !nothing {
                open.push(format!("{token} GET {template}: {} {}", r.status, r.body));
            }
        }
    }
    assert!(
        open.is_empty(),
        "open to other scopes, or 404 for everybody:\n{}",
        open.join("\n")
    );

    // The lists are empty because of the scope, not because there is nothing to see.
    let r = api
        .call("tok-ann-threads-read", "GET", THREADS, THREADS, &[], None)
        .await;
    assert_eq!(r.body["items"][0]["key"], *key, "{}", r.body);
}

#[tokio::test]
async fn a_token_with_threads_read_still_opens_the_start_dialog() {
    let api = Api::new().await;
    for path in ["options", "runners", "branches"] {
        let url = format!("{THREADS}/{path}");
        let r = api
            .call("tok-ann-threads-read", "GET", &url, &url, &[], None)
            .await;
        assert_eq!(r.status, 200, "{path}: {}", r.body);
    }
}

#[tokio::test]
async fn a_token_of_another_module_cannot_ask_for_a_model_check() {
    let api = Api::new().await;
    let url = format!("{THREADS}/options");
    // Checking Claude is refused with 422 to a caller who may ask at all, so a 403 here shows
    // that the scope is checked before the check starts, not only before the options are read.
    for (token, status) in [("tok-ann-tasks-read", 403), ("tok-ann-threads-read", 422)] {
        let uri = format!("{url}?check=claude");
        let r = api.call(token, "GET", &url, &uri, &[], None).await;
        assert_eq!(r.status, status, "{token}: {}", r.body);
    }
}

#[tokio::test]
async fn the_managed_runner_pages_need_an_unscoped_or_admin_token() {
    let api = Api::new().await;
    for url in ["/api/v1/admin/local-runner", "/api/v1/admin/lima-runner"] {
        for (token, status) in [
            ("tok-admin", 200),
            // As the other runner pages: `threads:read` is not an administrator's scope.
            ("tok-admin-threads-read", 403),
            ("tok-admin-tasks-read", 403),
            // A member still does not learn that the page exists.
            ("tok-ann", 404),
        ] {
            let r = api.call(token, "GET", url, url, &[], None).await;
            assert_eq!(r.status, status, "{url} {token}: {}", r.body);
        }
    }
}
