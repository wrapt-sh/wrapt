//! The integrations status API through the composed app (SV3 G5, D13, D19): the route matrix
//! with real sessions, responses checked against the generated OpenAPI document, the catalog and
//! the unconfigured mode. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::integrations::{Api, Github, borrowed, master_key};
use wrapt_core::Ctx;
use wrapt_integrations_api::RepoTokenOutcome;
use wrapt_integrations_api::domain::RepoTokenRequest;
use wrapt_integrations_granola::fake::{FakeGranola, Fixtures, ids};

const CATALOG: &str = "/api/v1/integrations/catalog";
const LIST: &str = "/api/v1/integrations/connections";
const CONNECT: &str = "/api/v1/integrations/connections:connect";
const ITEM_CONNECT: &str = "/api/v1/integrations/connections/{id}:connect";
const ITEM_DISCONNECT: &str = "/api/v1/integrations/connections/{id}:disconnect";
const GRANOLA_NAME: &str = "Granola \u{b7} Wrapt";

fn granola_body(key: &str) -> Value {
    json!({
        "provider": "granola",
        "scope_kind": "org",
        "config": {"folder_id": ids::WRAPT_FOLDER},
        "secrets": {"api_key": key},
    })
}

async fn configured() -> (Api, Github) {
    let github = Github::start().await;
    let settings = github.settings(&master_key());
    let api = Api::new(&borrowed(&settings)).await;
    (api, github)
}

/// [`configured`] with a fake Granola as well.
async fn with_granola() -> (Api, Github, FakeGranola) {
    let github = Github::start().await;
    let granola = FakeGranola::start(Fixtures::load_default()).await;
    let mut settings = github.settings(&master_key());
    settings.push((
        "WRAPT__INTEGRATIONS__GRANOLA__BASE_URL".to_owned(),
        granola.base_url().to_string(),
    ));
    let api = Api::new(&borrowed(&settings)).await;
    (api, github, granola)
}

/// The providers in the order of the catalog. The core has those it uses itself; the others come
/// with the plugins that read them.
#[cfg(feature = "bundled-plugins")]
const PROVIDERS: &[&str] = &[
    "github",
    "github_user",
    "google",
    "granola",
    "meta_ads",
    "linkedin_ads",
    "zoom",
    "stripe",
    "digitalocean",
];
#[cfg(not(feature = "bundled-plugins"))]
const PROVIDERS: &[&str] = &["github", "github_user", "digitalocean"];

#[tokio::test]
async fn the_catalog_lists_the_providers() {
    let (api, _github) = configured().await;
    for who in [&api.maya, &api.tom] {
        let catalog = api
            .check(Some(who), "GET", CATALOG, CATALOG, None, 200)
            .await;
        let entries = catalog.as_array().unwrap();
        let ids: Vec<&str> = entries.iter().map(|e| e["id"].as_str().unwrap()).collect();
        assert_eq!(ids, PROVIDERS);
        let github = &entries[0];
        assert_eq!(github["name"], "GitHub");
        assert_eq!(github["auth_mode"], "app_installation");
        assert_eq!(github["scope_kinds"], json!(["org"]));
        assert_eq!(github["configured"], true);
        assert_eq!(
            github["streams"],
            json!(["github_pull_request", "github_branch", "github_check_suite"])
        );
        let github_user = &entries[1];
        assert_eq!(github_user["name"], "GitHub account");
        assert_eq!(github_user["auth_mode"], "oauth2");
        assert_eq!(github_user["scope_kinds"], json!(["user"]));
        assert_eq!(
            github_user["configured"], false,
            "no OAuth client in this configuration"
        );
        if cfg!(feature = "bundled-plugins") {
            let google = &entries[2];
            assert_eq!(google["name"], "Google Calendar");
            assert_eq!(google["auth_mode"], "oauth2");
            assert_eq!(
                google["configured"], false,
                "no client in this configuration"
            );
            let granola = &entries[3];
            assert_eq!(granola["name"], "Granola");
            assert_eq!(granola["auth_mode"], "api_key");
            assert_eq!(granola["required_secrets"], json!(["api_key"]));
            assert_eq!(granola["configured"], true);
        }
    }
    // Nothing leaks secrets: the catalog names secrets, never values.
    let (status, _, _) = api.call(None, "GET", CATALOG, None).await;
    assert_eq!(status, 401);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn status_api_route_matrix() {
    let (api, _github, granola) = with_granola().await;
    let key = granola.api_key();

    // Nobody, a member and an admin on the reads.
    let (status, _, _) = api.call(None, "GET", LIST, None).await;
    assert_eq!(status, 401);
    let own = api
        .check(Some(&api.tom), "GET", LIST, LIST, None, 200)
        .await;
    assert_eq!(own, json!([]), "a member sees no org connection");

    // A member may not connect.
    let body = granola_body(&key);
    let refused = api
        .check(Some(&api.tom), "POST", CONNECT, CONNECT, Some(&body), 403)
        .await;
    assert_eq!(refused["code"], "forbidden");

    // An admin connects Granola against the fake, and the secret never comes back.
    let connected = api
        .check(Some(&api.maya), "POST", CONNECT, CONNECT, Some(&body), 200)
        .await;
    assert!(!connected.to_string().contains(&key));
    assert_eq!(connected["provider"], "granola");
    assert_eq!(connected["status"], "active");
    assert_eq!(connected["external_account_id"], "workspace");
    assert_eq!(connected["config"], json!({"folder_id": ids::WRAPT_FOLDER}));
    assert_eq!(connected["configured_by_environment"], false);
    assert_eq!(connected["display_name"], GRANOLA_NAME);
    let id = connected["id"].as_str().unwrap().to_owned();

    let listed = api
        .check(Some(&api.maya), "GET", LIST, LIST, None, 200)
        .await;
    assert!(!listed.to_string().contains(&key));
    let ids: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&id.as_str()), "{listed}");
    // The GitHub installation the settings declare is flagged; the hand-made Granola is not.
    for c in listed.as_array().unwrap() {
        assert_eq!(
            c["configured_by_environment"],
            c["provider"] == "github",
            "{c}"
        );
    }
    // A member still sees nothing of it.
    let own = api
        .check(Some(&api.tom), "GET", LIST, LIST, None, 200)
        .await;
    assert_eq!(own, json!([]));

    // Reconnect with a new key.
    granola.rotate_key("grn_second_example");
    let reconnect_uri = format!("{LIST}/{id}:connect");
    let again = api
        .check(
            Some(&api.maya),
            "POST",
            ITEM_CONNECT,
            &reconnect_uri,
            Some(&json!({"secrets": {"api_key": "grn_second_example"}})),
            200,
        )
        .await;
    assert_eq!(again["status"], "active");
    api.check(
        Some(&api.tom),
        "POST",
        ITEM_CONNECT,
        &reconnect_uri,
        Some(&json!({})),
        404,
    )
    .await;

    // Validation errors carry the service's stable reason.
    let unknown = api
        .check(
            Some(&api.maya),
            "POST",
            CONNECT,
            CONNECT,
            Some(&json!({"provider": "nope", "scope_kind": "org"})),
            422,
        )
        .await;
    assert_eq!(unknown["reason"], "unknown_provider");
    let missing = api
        .check(
            Some(&api.maya),
            "POST",
            CONNECT,
            CONNECT,
            Some(&json!({
                "provider": "granola", "scope_kind": "org",
                "config": {"folder_id": ids::WRAPT_FOLDER},
            })),
            422,
        )
        .await;
    assert_eq!(missing["reason"], "missing_secret");
    let bad_config = api
        .check(
            Some(&api.maya),
            "POST",
            CONNECT,
            CONNECT,
            Some(&json!({
                "provider": "granola", "scope_kind": "org",
                "config": {"nope": 1}, "secrets": {"api_key": key},
            })),
            422,
        )
        .await;
    assert_eq!(bad_config["reason"], "invalid_config");
    api.check(
        Some(&api.maya),
        "POST",
        CONNECT,
        CONNECT,
        Some(&json!({"provider": "granola", "scope_kind": "org", "extra": 1})),
        400,
    )
    .await;

    // Granola refusing the key is a refused connection, not a stored one.
    let refused = api
        .check(
            Some(&api.maya),
            "POST",
            CONNECT,
            CONNECT,
            Some(&granola_body("grn_bad_example")),
            422,
        )
        .await;
    assert_eq!(refused["reason"], "provider_rejected");
    assert!(!refused.to_string().contains("grn_bad_example"));

    // Disconnect: a member cannot see it (404), an admin revokes it, an unknown id is 404.
    let disconnect_uri = format!("{LIST}/{id}:disconnect");
    api.check(
        Some(&api.tom),
        "POST",
        ITEM_DISCONNECT,
        &disconnect_uri,
        Some(&json!({})),
        404,
    )
    .await;
    let revoked = api
        .check(
            Some(&api.maya),
            "POST",
            ITEM_DISCONNECT,
            &disconnect_uri,
            Some(&json!({})),
            200,
        )
        .await;
    assert_eq!(revoked["status"], "revoked");
    api.check(
        Some(&api.maya),
        "POST",
        ITEM_DISCONNECT,
        &format!("{LIST}/{}:disconnect", uuid::Uuid::now_v7()),
        Some(&json!({})),
        404,
    )
    .await;
}

#[tokio::test]
async fn unconfigured_integrations_start_fine() {
    // No key, no GitHub App, no Google client, no Zoom app, no master key for Stripe: the app builds and serves.
    let api = Api::new(&[]).await;
    let catalog = api
        .check(Some(&api.maya), "GET", CATALOG, CATALOG, None, 200)
        .await;
    let entries = catalog.as_array().unwrap();
    assert_eq!(entries.len(), PROVIDERS.len(), "{catalog}");
    assert!(
        entries.iter().all(|e| e["configured"] == false),
        "{catalog}"
    );
    api.check(Some(&api.maya), "GET", LIST, LIST, None, 200)
        .await;

    // Connecting answers 409 with the stable reason. Granola is of Meetings, not of the core.
    if cfg!(feature = "bundled-plugins") {
        let body = granola_body("grn_example");
        let refused = api
            .check(Some(&api.maya), "POST", CONNECT, CONNECT, Some(&body), 409)
            .await;
        assert_eq!(refused["reason"], "integrations_key_missing");
    }

    // Configured connections are not ensured, and that is a warning, not an error.
    let platform = &api.t.app.platform;
    let cx = Ctx::system("test", api.t.clock.clone());
    let report = platform.integrations.ensure_configured(&cx).await.unwrap();
    assert!(report.skipped.is_empty() && report.connected.is_empty());

    // The domain traits answer "not configured".
    let outcome = platform
        .github_repo_access()
        .thread_token(
            &cx,
            &RepoTokenRequest {
                repositories: vec!["acme-example/api".to_owned()],
                purpose: "TH-1".to_owned(),
                block_public_writes: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(outcome, RepoTokenOutcome::NotConfigured);
    assert_eq!(
        platform
            .github_api()
            .pull_request(&cx, "acme-example/api", 7)
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn unloadable_github_key_is_unconfigured() {
    // A key file that does not exist and one that is not a key: each leaves
    // GitHub unconfigured, so the catalog says so and nothing is "ensured".
    let github = Github::start().await;
    let garbage = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(garbage.path(), "-----BEGIN PRIVATE KEY-----\nnot a key\n").unwrap();
    let garbage_path = garbage.path().display().to_string();
    let missing_path = "/nonexistent/wrapt-app-key.pem".to_owned();
    let key = master_key();
    for (label, key_path, api_url) in [
        ("missing file", missing_path, github.server.uri()),
        ("not a key", garbage_path, github.server.uri()),
    ] {
        let mut settings = github.settings(&key);
        for (k, v) in &mut settings {
            match k.as_str() {
                "WRAPT__INTEGRATIONS__GITHUB__PRIVATE_KEY_PATH" => v.clone_from(&key_path),
                "WRAPT__INTEGRATIONS__GITHUB__API_BASE_URL" => v.clone_from(&api_url),
                _ => {}
            }
        }
        let api = Api::new(&borrowed(&settings)).await;
        let platform = &api.t.app.platform;
        assert!(
            !platform.integrations.provider_configured("github"),
            "{label}: GitHub must not be reported as configured"
        );
        assert!(platform.integrations.config().github.is_none(), "{label}");
        let catalog = api
            .check(Some(&api.maya), "GET", CATALOG, CATALOG, None, 200)
            .await;
        let github_entry = catalog
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "github")
            .unwrap();
        assert_eq!(github_entry["configured"], false, "{label}: {catalog}");
        // Granola does not need the App.
        if cfg!(feature = "bundled-plugins") {
            let granola_entry = catalog
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["id"] == "granola")
                .unwrap();
            assert_eq!(granola_entry["configured"], true, "{label}");
        }
        let cx = Ctx::system("test", api.t.clock.clone());
        let report = platform.integrations.ensure_configured(&cx).await.unwrap();
        assert!(report.connected.is_empty(), "{label}: {report:?}");
        let outcome = platform
            .github_repo_access()
            .thread_token(
                &cx,
                &RepoTokenRequest {
                    repositories: vec!["acme-example/api".to_owned()],
                    purpose: "TH-1".to_owned(),
                    block_public_writes: false,
                },
            )
            .await
            .unwrap();
        assert_eq!(outcome, RepoTokenOutcome::NotConfigured, "{label}");
    }
}

#[tokio::test]
async fn connect_and_reconnect_config_accept_arbitrary_json_properties() {
    // A bare `object` schema generates `Record<string, never>` in the TypeScript
    // client, so `{ installation_id: "9001" }` would not compile. The `config` of both bodies
    // must allow additional properties.
    let (api, _github) = configured().await;
    let document = serde_json::to_value(wrapt_app::http::document(&api.t.app).unwrap()).unwrap();
    let schemas = &document["components"]["schemas"];
    let connect = &schemas["ConnectBody"]["properties"]["config"];
    assert_eq!(connect["additionalProperties"], json!(true), "{connect}");
    // The optional reconnect member is `config` or null; the object branch allows properties.
    let reconnect = schemas["ReconnectBody"]["properties"]["config"].to_string();
    assert!(
        reconnect.contains("\"additionalProperties\":true"),
        "{reconnect}"
    );
}

#[tokio::test]
async fn catalog_config_schema_is_a_json_object_with_arbitrary_properties() {
    // A bare `object` schema generates `Record<string, never>` in the
    // TypeScript client, but `config_schema` is a JSON Schema document.
    let (api, _github) = configured().await;
    let document = serde_json::to_value(wrapt_app::http::document(&api.t.app).unwrap()).unwrap();
    let field = &document["components"]["schemas"]["Descriptor"]["properties"]["config_schema"];
    assert_eq!(field["additionalProperties"], json!(true), "{field}");
}
