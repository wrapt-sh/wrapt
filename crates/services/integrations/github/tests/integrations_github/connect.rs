//! Discovery, rediscovery and the read-only installation token (D14).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use secrecy::ExposeSecret;
use serde_json::{Map, Value, json};
use support::{Fixture, INSTALL_TOKEN, INSTALLATION, conn_info, repo};
use wiremock::matchers::{body_json, header, header_regex, method, path, query_param};
use wiremock::{Mock, ResponseTemplate};
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::dto::{ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    ConnectCtx, ConnectInput, Connector as _, CredentialKind, RefreshCtx,
};

const READ_ONLY: fn() -> Value = || {
    json!({"permissions": {
        "metadata": "read", "contents": "read", "pull_requests": "read", "checks": "read",
    }})
};

async fn mount_token(f: &Fixture) {
    Mock::given(method("POST"))
        .and(path(format!(
            "/app/installations/{INSTALLATION}/access_tokens"
        )))
        .and(header_regex(
            "authorization",
            r"^Bearer [\w-]+\.[\w-]+\.[\w-]+$",
        ))
        .and(body_json(READ_ONLY()))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "token": INSTALL_TOKEN,
            "expires_at": "2026-10-26T10:00:00Z",
        })))
        .mount(&f.server)
        .await;
}

fn input() -> ConnectInput {
    let mut config = Map::new();
    config.insert("installation_id".to_owned(), json!(INSTALLATION));
    ConnectInput {
        config,
        secrets: std::collections::BTreeMap::new(),
    }
}

#[tokio::test]
async fn discovery_records_installation_and_repositories() {
    let f = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path(format!("/app/installations/{INSTALLATION}")))
        .and(header_regex(
            "authorization",
            r"^Bearer [\w-]+\.[\w-]+\.[\w-]+$",
        ))
        .and(header("user-agent", "wrapt-integrations"))
        .and(header("accept", "application/vnd.github+json"))
        .and(header("x-github-api-version", "2022-11-28"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 9001,
            "account": {"login": "acme-example", "type": "Organization"},
            "suspended_at": null,
            "permissions": {"contents": "read", "metadata": "read"},
        })))
        .mount(&f.server)
        .await;
    mount_token(&f).await;
    let page2 = format!(
        "{}/installation/repositories?per_page=100&page=2",
        f.server.uri()
    );
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .and(query_param("page", "1"))
        .and(header("authorization", format!("Bearer {INSTALL_TOKEN}")))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("link", format!("<{page2}>; rel=\"next\"").as_str())
                .set_body_json(json!({"total_count": 2, "repositories": [
                    {"id": 11, "full_name": "acme-example/api", "private": true, "default_branch": "main", "extra": 1}
                ]})),
        )
        .mount(&f.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
        "total_count": 2, "repositories": [
            {"id": 12, "full_name": "acme-example/web", "private": false, "default_branch": "trunk"}
        ]})))
        .mount(&f.server)
        .await;

    let cx = f.system_cx();
    let ctx = ConnectCtx {
        cx: &cx,
        scope_kind: ScopeKind::Org,
        gate: f.gate.clone(),
        now: f.clock_now(),
    };
    let found = f.connector.connect().connect(&ctx, &input()).await.unwrap();
    assert_eq!(found.external_account_id, INSTALLATION);
    assert_eq!(found.display_name, "acme-example");
    assert_eq!(
        found.metadata["repositories"],
        json!([
            {"id": 11, "full_name": "acme-example/api", "private": true, "default_branch": "main"},
            {"id": 12, "full_name": "acme-example/web", "private": false, "default_branch": "trunk"},
        ])
    );
    assert_eq!(
        found.metadata["account"],
        json!({"login": "acme-example", "type": "Organization"})
    );
    assert_eq!(found.metadata["installation_id"], json!(INSTALLATION));
    // The read-only installation token comes back as the connection's first credential.
    assert_eq!(found.credentials.len(), 1);
    assert_eq!(found.credentials[0].kind, CredentialKind::AppInstallation);
    assert_eq!(found.credentials[0].secret.expose_secret(), INSTALL_TOKEN);
    assert_eq!(
        found.credentials[0].access_expires_at,
        Some("2026-10-26T10:00:00Z".parse::<Timestamp>().unwrap())
    );
    // Every call went through the gate on the installation's key.
    let admitted = f.gate.admitted.lock().unwrap().clone();
    assert!(admitted.len() >= 4);
    assert!(
        admitted
            .iter()
            .all(|(k, per_min)| k == "github:9001" && *per_min == 80)
    );
}

#[tokio::test]
async fn discovery_rejects_a_bad_installation_id_and_a_missing_installation() {
    let f = Fixture::new().await;
    let cx = f.system_cx();
    let ctx = ConnectCtx {
        cx: &cx,
        scope_kind: ScopeKind::Org,
        gate: f.gate.clone(),
        now: f.clock_now(),
    };
    let mut bad = input();
    bad.config
        .insert("installation_id".to_owned(), json!("not-a-number"));
    let err = f.connector.connect().connect(&ctx, &bad).await.unwrap_err();
    assert!(matches!(
        err,
        wrapt_integrations_api::sdk::ConnectorError::Permanent { .. }
    ));

    Mock::given(method("GET"))
        .and(path(format!("/app/installations/{INSTALLATION}")))
        .respond_with(ResponseTemplate::new(404))
        .mount(&f.server)
        .await;
    let err = f
        .connector
        .connect()
        .connect(&ctx, &input())
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        wrapt_integrations_api::sdk::ConnectorError::InvalidGrant(_)
    ));

    // The installation id may also arrive as a JSON number.
    let mut numeric = input();
    numeric
        .config
        .insert("installation_id".to_owned(), json!(9001));
    let err = f
        .connector
        .connect()
        .connect(&ctx, &numeric)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        wrapt_integrations_api::sdk::ConnectorError::InvalidGrant(_)
    ));
}

#[tokio::test]
async fn rediscover_reports_suspension_and_refreshes_repositories() {
    let f = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path(format!("/app/installations/{INSTALLATION}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 9001,
            "account": {"login": "acme-example", "type": "Organization"},
            "suspended_at": "2026-10-25T08:00:00Z",
        })))
        .up_to_n_times(1)
        .mount(&f.server)
        .await;
    let cx = f.conn_ctx();
    let got = f.connector.connect().rediscover(&cx).await.unwrap();
    assert_eq!(got.status, Status::Paused);
    // A suspended installation cannot list repositories: the stored ones are kept.
    assert_eq!(got.metadata["repositories"].as_array().unwrap().len(), 2);

    Mock::given(method("GET"))
        .and(path(format!("/app/installations/{INSTALLATION}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 9001,
            "account": {"login": "acme-example", "type": "Organization"},
            "suspended_at": null,
        })))
        .mount(&f.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
        "total_count": 1, "repositories": [
            {"id": 11, "full_name": "acme-example/api", "private": true, "default_branch": "main"}
        ]})))
        .mount(&f.server)
        .await;
    let got = f.connector.connect().rediscover(&cx).await.unwrap();
    assert_eq!(got.status, Status::Active);
    assert_eq!(got.metadata["repositories"].as_array().unwrap().len(), 1);

    // The installation is gone.
    f.server.reset().await;
    Mock::given(method("GET"))
        .and(path(format!("/app/installations/{INSTALLATION}")))
        .respond_with(ResponseTemplate::new(404))
        .mount(&f.server)
        .await;
    let err = f.connector.connect().rediscover(&cx).await.unwrap_err();
    assert!(matches!(
        err,
        wrapt_integrations_api::sdk::ConnectorError::Revoked(_)
    ));
}

#[tokio::test]
async fn installation_token_refresher_mints_read_only() {
    let f = Fixture::new().await;
    mount_token(&f).await;
    let info = conn_info(f.conn_id, INSTALLATION, &[repo(11, "acme-example/api")]);
    let refresher = f.connector.refresher().expect("the connector refreshes");
    let issued = refresher
        .refresh(
            &RefreshCtx {
                connection: &info,
                kind: CredentialKind::AppInstallation,
                gate: f.gate.clone(),
                now: f.clock_now(),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(issued.token.expose_secret(), INSTALL_TOKEN);
    assert_eq!(
        issued.expires_at,
        Some("2026-10-26T10:00:00Z".parse::<Timestamp>().unwrap())
    );
    assert!(issued.refresh_token.is_none());
    // The body matched `READ_ONLY` exactly (the mock only answers that body): no write
    // permission, no `workflows`, no repository list.
    let requests = f.server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let body = String::from_utf8(requests[0].body.clone()).unwrap();
    assert!(
        !body.contains("workflows") && !body.contains("write"),
        "{body}"
    );
}

#[tokio::test]
async fn the_unconfigured_connector_lists_github_and_refuses_to_connect() {
    let f = Fixture::new().await;
    let stand_in = wrapt_integrations_github::unconfigured();
    assert_eq!(stand_in.descriptor(), f.connector.connector().descriptor());
    assert_eq!(stand_in.descriptor().id, "github");
    let cx = f.system_cx();
    let ctx = ConnectCtx {
        cx: &cx,
        scope_kind: ScopeKind::Org,
        gate: f.gate.clone(),
        now: f.clock_now(),
    };
    let error = stand_in
        .connect()
        .connect(&ctx, &input())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, wrapt_integrations_api::sdk::ConnectorError::Permanent { code, .. } if code == "not_configured"),
        "{error:?}"
    );
    assert!(
        f.gate.admitted.lock().unwrap().is_empty(),
        "no call is made"
    );
}
