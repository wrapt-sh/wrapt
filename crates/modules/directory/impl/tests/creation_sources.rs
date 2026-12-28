//! The creation sources an administrator switches on and off (ADR-0126 section 6), over the
//! Directory's real routes: every source starts off, only an administrator's own session changes
//! one, and only with the statement it was shown.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::Fx;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::auth::Authenticated;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_db::{Schema, Tx};
use wrapt_directory::{DirectoryHttp, DirectoryHttpDeps, ExtensionCatalog, PluginExtensions};
use wrapt_directory_api::{DirectoryError, DirectoryWrites, PluginLabel, PluginLabels};
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpApp, HttpConfig, HttpContext, layers};
use wrapt_testkit::manual_clock;

const GUESTS: &str = "alpha.guests";
const SOURCES: &str = "/api/v1/directory/sources";

/// The plugins `alpha`, with a source for people, and `beta`, which is off.
#[derive(Clone)]
struct Installed {
    /// The purpose `alpha` states for its source; an update of the plugin changes it.
    purpose: Arc<Mutex<String>>,
}

impl Installed {
    fn new() -> Self {
        Self {
            purpose: Arc::new(Mutex::new("Know whom we met".to_owned())),
        }
    }

    fn sources(&self, plugin: &str) -> Vec<PluginExtensions> {
        let purpose = self.purpose.lock().unwrap().clone();
        let entry = |id: &str, enabled: bool, provides: Value| PluginExtensions {
            plugin: id.to_owned(),
            enabled,
            provides: serde_json::from_value(provides).unwrap(),
        };
        let all = vec![
            entry(
                "alpha",
                true,
                json!({"sources": [{
                    "id": GUESTS, "creates": "person", "label": "Guests",
                    "description": "Everybody who comes to a visit becomes a person.",
                    "collects": ["Email", "Name, if given"], "purpose": purpose,
                    "lawful_basis": "legitimate_interest", "data_class": "crm.pii",
                    "backfill": true
                }]}),
            ),
            entry(
                "beta",
                false,
                json!({"sources": [{
                    "id": "beta.payers", "creates": "organization", "label": "Payers",
                    "description": "A paying customer becomes an organization.",
                    "collects": ["Company domain"], "purpose": "Know who pays",
                    "lawful_basis": "contract", "data_class": "revenue"
                }]}),
            ),
            // A plugin that adds something else has nothing to switch.
            entry(
                "gamma",
                true,
                json!({"sections": [{"id": "gamma.notes", "title": "Notes", "entities": ["person"]}]}),
            ),
        ];
        all.into_iter()
            .filter(|e| plugin.is_empty() || e.plugin == plugin)
            .collect()
    }
}

#[async_trait::async_trait]
impl ExtensionCatalog for Installed {
    async fn hold(&self, _: &mut Tx) -> Result<(), DirectoryError> {
        Ok(())
    }

    async fn installed(&self, _: &Ctx) -> Result<Vec<PluginExtensions>, DirectoryError> {
        Ok(self.sources(""))
    }
}

#[async_trait::async_trait]
impl PluginLabels for Installed {
    async fn labels(&self, ids: &[String]) -> Vec<PluginLabel> {
        ids.iter()
            .map(|id| PluginLabel {
                id: id.clone(),
                name: format!("Plugin {id}"),
                state: if id == "beta" { "disabled" } else { "enabled" }.to_owned(),
            })
            .collect()
    }
}

struct Api {
    fx: Fx,
    app: HttpApp,
    installed: Installed,
}

const ADMIN: &str = "admin";

impl Api {
    async fn new() -> Self {
        let fx = Fx::new().await;
        let installed = Installed::new();
        let db = fx.test.db().clone();
        let events = wrapt_events::Events::builder().build().unwrap();
        let graph = wrapt_graph::Graph::new(wrapt_graph::GraphRegistry::builder().build().unwrap());
        let routes = wrapt_directory::routes(DirectoryHttp::new(DirectoryHttpDeps {
            db: db.clone(),
            access_module: "crm".to_owned(),
            plugins: Arc::new(installed.clone()),
            extensions: Arc::new(installed.clone()),
            sections: Vec::new(),
            merges: Arc::new(wrapt_directory::DirectoryMerger::new(
                db,
                graph,
                events.clone(),
                "crm".to_owned(),
                None,
            )),
            events,
            projects: None,
        }));
        let parts = routes.split().unwrap();
        let user = UserId::from_uuid(fx.user);
        let who = |principal: Principal| Authenticated {
            principal: Arc::new(principal),
            credential_id: Uuid::now_v7(),
            access_fingerprint: "fp-fictional".to_owned(),
            csrf_token: Some("csrf-fictional".to_owned()),
        };
        let mut plugin = Principal::new(user, Role::Admin, PrincipalKind::Session);
        plugin.plugin_id = Some("alpha".to_owned());
        let auth = [
            (ADMIN, Role::Admin, PrincipalKind::Session),
            ("member", Role::Member, PrincipalKind::Session),
            ("pat", Role::Admin, PrincipalKind::Pat),
            ("service", Role::Admin, PrincipalKind::ServiceAccount),
            ("agent", Role::Admin, PrincipalKind::Agent),
        ]
        .into_iter()
        .fold(StaticAuthenticator::new(), |auth, (name, role, kind)| {
            auth.with_token(name, who(Principal::new(user, role, kind)))
        })
        .with_token("plugin", who(plugin));
        let cx = HttpContext::new(
            HttpConfig::new("https://wrapt.example"),
            Arc::new(auth),
            manual_clock(),
        );
        let app = layers::apply(parts.router, &parts.routes, Arc::new(cx));
        Self { fx, app, installed }
    }

    async fn send(
        &self,
        who: &str,
        method: &str,
        path: &str,
        if_match: Option<&str>,
        body: Option<Value>,
    ) -> (u16, Value, Option<String>) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {who}"))
            .header(header::ORIGIN, "https://wrapt.example")
            .header("x-csrf-token", "csrf-fictional");
        if let Some(tag) = if_match {
            request = request.header(header::IF_MATCH, tag);
        }
        let body = match body {
            Some(value) => {
                request = request.header(header::CONTENT_TYPE, "application/merge-patch+json");
                Body::from(serde_json::to_vec(&value).unwrap())
            }
            None => Body::empty(),
        };
        let response = tower::ServiceExt::oneshot(self.app.clone(), request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let tag = response
            .headers()
            .get(header::ETAG)
            .map(|v| v.to_str().unwrap().to_owned());
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, body, tag)
    }

    async fn list(&self) -> Vec<Value> {
        let (status, body, _) = self.send(ADMIN, "GET", SOURCES, None, None).await;
        assert_eq!(status, 200, "{body}");
        body["items"].as_array().unwrap().clone()
    }

    async fn source(&self, id: &str) -> Value {
        self.list()
            .await
            .into_iter()
            .find(|s| s["id"] == id)
            .unwrap()
    }

    async fn patch(
        &self,
        who: &str,
        id: &str,
        if_match: Option<&str>,
        body: Value,
    ) -> (u16, Value, Option<String>) {
        self.send(
            who,
            "PATCH",
            &format!("{SOURCES}/{id}"),
            if_match,
            Some(body),
        )
        .await
    }

    /// Switches a source on as the screen does: with the version and the statement it shows.
    async fn switch_on(&self, id: &str) -> Value {
        let shown = self.source(id).await;
        let (status, body, _) = self
            .patch(
                ADMIN,
                id,
                Some(&format!("\"{}\"", shown["version"])),
                json!({"enabled": true, "statement_version": shown["statement_version"]}),
            )
            .await;
        assert_eq!(status, 200, "{body}");
        body
    }

    async fn audited(&self) -> Vec<(String, Value)> {
        sqlx::query_as(
            "SELECT action, details FROM audit.entry WHERE action LIKE 'directory.%' ORDER BY occurred_at, id",
        )
        .fetch_all(self.fx.test.admin())
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn sources_default_off() {
    let api = Api::new().await;
    let sources = api.list().await;
    let ids: Vec<&str> = sources.iter().map(|s| s["id"].as_str().unwrap()).collect();
    assert_eq!(ids, [GUESTS, "beta.payers"]);
    let guests = &sources[0];
    let version = guests["statement_version"].as_str().unwrap();
    assert_eq!(version.len(), 16);
    assert_eq!(
        guests,
        &json!({
            "id": GUESTS, "plugin": "alpha", "plugin_name": "Plugin alpha",
            "creates": "person", "label": "Guests",
            "description": "Everybody who comes to a visit becomes a person.",
            "collects": ["Email", "Name, if given"], "purpose": "Know whom we met",
            "lawful_basis": "legitimate_interest", "data_class": "crm.pii",
            "statement_version": version, "enabled": false, "state": "off", "version": 1,
            "changed_by": null, "changed_at": null,
        })
    );
    // The plugin that is off is listed, and says so.
    assert_eq!(sources[1]["enabled"], false);
    assert_eq!(sources[1]["state"], "unavailable");
    assert_eq!(
        api.fx
            .count("SELECT count(*) FROM directory.creation_source WHERE enabled")
            .await,
        0
    );
}

#[tokio::test]
async fn an_administrator_switches_a_source_on_and_off_and_both_are_recorded() {
    let api = Api::new().await;
    let on = api.switch_on(GUESTS).await;
    assert_eq!(on["enabled"], true);
    assert_eq!(on["state"], "on");
    assert_eq!(on["version"], 2);
    assert_eq!(on["changed_by"], json!(api.fx.user));
    assert!(on["changed_at"].is_string(), "{on}");
    assert_eq!(api.source(GUESTS).await, on);

    // The same again changes nothing and records nothing.
    let again = api.switch_on(GUESTS).await;
    assert_eq!(again["version"], 2);

    // Switching off needs no statement: nothing starts.
    let (status, off, tag) = api
        .patch(ADMIN, GUESTS, Some("\"2\""), json!({"enabled": false}))
        .await;
    assert_eq!(status, 200, "{off}");
    assert_eq!(
        (&off["enabled"], &off["state"]),
        (&json!(false), &json!("off"))
    );
    assert_eq!(tag.as_deref(), Some("\"3\""));

    let details = json!({"source": GUESTS, "statement_version": on["statement_version"]});
    assert_eq!(
        api.audited().await,
        [
            ("directory.source.enabled".to_owned(), details.clone()),
            ("directory.source.disabled".to_owned(), details),
        ]
    );
}

#[tokio::test]
async fn agent_and_service_account_refused() {
    let api = Api::new().await;
    let version = api.source(GUESTS).await["statement_version"].clone();
    for who in ["member", "pat", "service", "agent", "plugin"] {
        let (status, body, _) = api.send(who, "GET", SOURCES, None, None).await;
        assert_eq!(status, 403, "{who} reads the sources: {body}");
        let (status, body, _) = api
            .patch(
                who,
                GUESTS,
                Some("\"1\""),
                json!({"enabled": true, "statement_version": version}),
            )
            .await;
        assert_eq!(status, 403, "{who} switches a source on: {body}");
    }
    assert_eq!(api.source(GUESTS).await["enabled"], false);
    assert!(api.audited().await.is_empty());
}

/// What an administrator confirms is the statement on the screen. When a plugin's update changed
/// it meanwhile, nothing is switched on.
#[tokio::test]
async fn statement_version_must_match() {
    let api = Api::new().await;
    let shown = api.source(GUESTS).await;
    "Invite them again".clone_into(&mut api.installed.purpose.lock().unwrap());
    let body = json!({"enabled": true, "statement_version": shown["statement_version"]});
    let (status, problem, _) = api.patch(ADMIN, GUESTS, Some("\"1\""), body).await;
    assert_eq!(status, 409, "{problem}");
    assert_eq!(problem["reason"], "statement_changed");
    // No statement at all is no confirmation.
    let (status, problem, _) = api
        .patch(ADMIN, GUESTS, Some("\"1\""), json!({"enabled": true}))
        .await;
    assert_eq!(status, 422, "{problem}");
    assert_eq!(api.source(GUESTS).await["enabled"], false);
}

/// An update that changes what a source collects or why stops a source that is on: what the
/// administrator confirmed is not what it would do now. It starts again when the new statement is
/// confirmed.
#[tokio::test]
async fn a_changed_statement_waits_for_a_new_confirmation() {
    let api = Api::new().await;
    api.switch_on(GUESTS).await;
    "Invite them again".clone_into(&mut api.installed.purpose.lock().unwrap());
    let paused = api.source(GUESTS).await;
    assert_eq!(paused["enabled"], true);
    assert_eq!(paused["state"], "needs_confirmation");
    let on = api.switch_on(GUESTS).await;
    assert_eq!(on["state"], "on");
    assert_eq!(on["version"], 3);
    assert_eq!(on["statement_version"], paused["statement_version"]);
    let actions: Vec<String> = api.audited().await.into_iter().map(|(a, _)| a).collect();
    assert_eq!(actions, ["directory.source.enabled"; 2]);
}

#[tokio::test]
async fn patch_needs_if_match() {
    let api = Api::new().await;
    let version = api.source(GUESTS).await["statement_version"].clone();
    let body = json!({"enabled": true, "statement_version": version});
    for tag in [None, Some("*")] {
        let (status, problem, _) = api.patch(ADMIN, GUESTS, tag, body.clone()).await;
        assert_eq!(status, 428, "{tag:?}: {problem}");
    }
    let (status, problem, _) = api.patch(ADMIN, GUESTS, Some("\"7\""), body.clone()).await;
    assert_eq!(status, 412, "{problem}");
    assert_eq!(problem["current_version"], 1);
    api.switch_on(GUESTS).await;
    // Another administrator's older screen.
    let (status, problem, _) = api
        .patch(ADMIN, GUESTS, Some("\"1\""), json!({"enabled": false}))
        .await;
    assert_eq!(status, 412, "{problem}");
    assert_eq!(api.source(GUESTS).await["enabled"], true);
}

#[tokio::test]
async fn an_unknown_source_and_one_of_a_plugin_that_is_off_are_refused() {
    let api = Api::new().await;
    let (status, problem, _) = api
        .patch(
            ADMIN,
            "alpha.nothing",
            Some("\"1\""),
            json!({"enabled": false}),
        )
        .await;
    assert_eq!(status, 404, "{problem}");
    let shown = api.source("beta.payers").await;
    let (status, problem, _) = api
        .patch(
            ADMIN,
            "beta.payers",
            Some("\"1\""),
            json!({"enabled": true, "statement_version": shown["statement_version"]}),
        )
        .await;
    assert_eq!(status, 409, "{problem}");
    assert_eq!(problem["reason"], "plugin_not_enabled");
    // One that was on when its plugin was switched off keeps its state and can be switched off.
    sqlx::query(
        "INSERT INTO directory.creation_source (id, enabled, statement_version, changed_by) \
         VALUES ('beta.payers', true, $1, $2)",
    )
    .bind(shown["statement_version"].as_str().unwrap())
    .bind(api.fx.user)
    .execute(api.fx.test.admin())
    .await
    .unwrap();
    let kept = api.source("beta.payers").await;
    assert_eq!(
        (&kept["enabled"], &kept["state"]),
        (&json!(true), &json!("unavailable"))
    );
    let (status, body, _) = api
        .patch(
            ADMIN,
            "beta.payers",
            Some("\"1\""),
            json!({"enabled": false}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
}

/// The switch belongs to the Directory alone: a plugin's own role can neither read nor change it.
#[tokio::test]
async fn caller_cannot_change_sources() {
    let api = Api::new().await;
    api.switch_on(GUESTS).await;
    for sql in [
        "SELECT count(*) FROM directory.creation_source",
        "UPDATE directory.creation_source SET enabled = false",
        "INSERT INTO directory.creation_source (id, enabled) VALUES ('crm.mine', true)",
    ] {
        let mut tx = Tx::begin(api.fx.test.db(), Schema::new("crm"), &api.fx.cx)
            .await
            .unwrap();
        let error = sqlx::query(sql).execute(&mut *tx).await.expect_err(sql);
        let code = error.as_database_error().and_then(sqlx::error::DatabaseError::code);
        assert_eq!(code.as_deref(), Some("42501"), "{sql}: {error}");
    }
    assert_eq!(api.source(GUESTS).await["enabled"], true);
}

/// A purge of the Directory in progress refuses the change.
#[tokio::test]
async fn nothing_is_switched_on_while_the_directory_is_purged() {
    let api = Api::new().await;
    let shown = api.source(GUESTS).await;
    sqlx::query("UPDATE directory.purge_fence SET purging_since = now()")
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    let (status, problem, _) = api
        .patch(
            ADMIN,
            GUESTS,
            Some("\"1\""),
            json!({"enabled": true, "statement_version": shown["statement_version"]}),
        )
        .await;
    assert_eq!(status, 503, "{problem}");
}

/// A purge forgets that the plugin's sources were on: installed again, it asks again. The
/// switches of other plugins stay.
#[tokio::test]
async fn a_purged_plugin_starts_with_its_sources_off() {
    let api = Api::new().await;
    api.switch_on(GUESTS).await;
    sqlx::query("INSERT INTO directory.creation_source (id, enabled) VALUES ('alphabet.x', true)")
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    let mut tx = api.fx.begin().await;
    Fx::writer("alpha").purge_source(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(api.source(GUESTS).await["state"], "off");
    let kept = "SELECT count(*) FROM directory.creation_source WHERE id = 'alphabet.x' AND enabled";
    assert_eq!(api.fx.count(kept).await, 1);
}
