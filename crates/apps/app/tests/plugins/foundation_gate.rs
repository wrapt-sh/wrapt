//! A foundation plugin at the runtime gate and in the projects registry (ADR-0126 section 1,
//! "The gate" and "Per project"). No first-party plugin is a foundation yet, so the cascade test
//! runs the real plugins service over a fixture catalog and the real gate; the per-project test
//! runs the composed app with one of its modules declared a foundation. Fictional ids. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::get;
use serde_json::json;
use tower::ServiceExt;
use wrapt_app::plugin_gate::PluginGate;
use wrapt_core::Ctx;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_plugins::{
    CatalogEntry, PluginCatalog, Plugins, PluginsDeps, PluginsPolicy, official_marketplace,
};
use wrapt_plugins_api::{
    CascadeRequest, CoreInputs, PluginChangeRequest, PluginPurges, PluginsService,
};
use wrapt_testkit::{TestDb, ctx_for, manual_clock};

fn entry(id: &str, requires: &[&str], optional: &[&str], foundation: bool) -> CatalogEntry {
    CatalogEntry {
        id: id.to_owned(),
        name: format!("Fixture {id}"),
        removable: true,
        core: false,
        requires: requires.iter().map(|s| (*s).to_owned()).collect(),
        ranges: BTreeMap::new(),
        key_prefixes: BTreeSet::new(),
        opt_in: false,
        manifest: None,
        foundation,
        optional: optional.iter().map(|s| (*s).to_owned()).collect(),
        native: true,
    }
}

struct NoSafeguards;

#[async_trait::async_trait]
impl wrapt_plugins_api::PurgeSafeguards for NoSafeguards {
    async fn blockers(
        &self,
        _cx: &Ctx,
        _plugin: &str,
    ) -> Result<Vec<wrapt_plugins_api::PurgeBlocker>, wrapt_plugins_api::PluginsError> {
        Ok(Vec::new())
    }
}

struct NoPrefs;

#[async_trait::async_trait]
impl wrapt_plugins_api::PluginPrefsStore for NoPrefs {
    async fn list(
        &self,
        _cx: &Ctx,
        _plugin: &str,
    ) -> Result<Vec<wrapt_plugins_api::PluginPref>, wrapt_plugins_api::PluginsError> {
        Ok(Vec::new())
    }
    async fn put(
        &self,
        _cx: &Ctx,
        _plugin: &str,
        _key: &str,
        _value: serde_json::Value,
    ) -> Result<wrapt_plugins_api::PluginPref, wrapt_plugins_api::PluginsError> {
        Err(wrapt_plugins_api::PluginsError::Internal)
    }
    async fn delete(
        &self,
        _cx: &Ctx,
        _plugin: &str,
        _key: &str,
    ) -> Result<(), wrapt_plugins_api::PluginsError> {
        Ok(())
    }
}

struct Policy(tempfile::TempDir);

impl PluginsPolicy for Policy {
    fn allow_local_sources(&self) -> bool {
        false
    }
    fn store_dir(&self) -> std::path::PathBuf {
        self.0.path().to_path_buf()
    }
    fn auto_approve_unwidened_upgrades(&self) -> bool {
        false
    }
    fn check_updates(&self) -> bool {
        false
    }
    fn core_version(&self) -> semver::Version {
        semver::Version::new(1, 0, 0)
    }
}

async fn get_status(router: &Router, path: &str) -> (StatusCode, serde_json::Value) {
    let res = router
        .clone()
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

/// Fixture foundation `fnd`, its dependent `dep` (requires it) and `opt` (uses it when there). The
/// gate knows each as a module namespace of the same name.
#[tokio::test]
async fn foundation_cascade_gate() {
    let test = TestDb::new().await.unwrap();
    sqlx::raw_sql(
        "GRANT USAGE ON SCHEMA audit TO harness_plugins; \
         GRANT INSERT ON audit.entry TO harness_plugins",
    )
    .execute(test.admin())
    .await
    .unwrap();
    for id in ["fnd", "dep", "opt"] {
        sqlx::query(
            "INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version, state) \
             VALUES ($1, 'first-party', 'native', 'module', '0.0.0', 'enabled')",
        )
        .bind(id)
        .execute(test.admin())
        .await
        .unwrap();
    }
    let gate = PluginGate::with_owners(
        ["fnd", "dep", "opt"]
            .iter()
            .map(|m| ((*m).to_owned(), (*m).to_owned()))
            .collect(),
    );
    let plugins = Plugins::new(PluginsDeps {
        db: test.db().clone(),
        catalog: PluginCatalog::new(vec![
            entry("fnd", &[], &[], true),
            entry("dep", &["fnd"], &[], false),
            entry("opt", &[], &["fnd"], false),
        ]),
        official: official_marketplace().unwrap(),
        safeguards: Arc::new(NoSafeguards),
        purges: PluginPurges::default(),
        prefs: Arc::new(NoPrefs),
        policy: Arc::new(Policy(tempfile::tempdir().unwrap())),
        on_change: None,
        service: None,
        template_validator: None,
        sinks: Vec::new(),
        core: CoreInputs::default(),
    });
    gate.refresh(&plugins).await.unwrap();

    let routes = |origin: &str| {
        gate.guard_axum(Router::new().route("/ping", get(|| async { "ok" })), origin)
    };
    let dep_routes = routes("dep");
    let opt_routes = routes("opt");
    let all_available = |gate: &PluginGate| {
        for m in ["dep", "opt"] {
            assert!(gate.name_enabled(&format!("{m}.tool")), "{m} tool");
            assert!(gate.job_runs(&format!("{m}.job")), "{m} job");
            assert!(gate.consumer_runs(&format!("{m}.consumer")), "{m} consumer");
        }
    };
    all_available(&gate);
    assert_eq!(get_status(&dep_routes, "/ping").await.0, StatusCode::OK);

    // Disable the foundation with its dependent named; the optional user is not in the cascade.
    let clock = manual_clock();
    let admin = ctx_for(
        Principal::new(
            wrapt_core::id::UserId::from_uuid(uuid::Uuid::from_u128(
                0x0192_bbbb_0000_7000_8000_0000_0000_0001,
            )),
            Role::Admin,
            PrincipalKind::Session,
        )
        .with_auth_time(wrapt_core::time::Clock::now(&*clock)),
        clock,
    );
    plugins
        .disable_with(
            &admin,
            "fnd",
            &PluginChangeRequest {
                cascade: Some(CascadeRequest {
                    expected: vec!["dep".to_owned()],
                }),
            },
        )
        .await
        .unwrap();
    // One refresh reads the foundation and its dependent together.
    gate.refresh(&plugins).await.unwrap();

    // The foundation and the dependent are gated like any disabled plugin.
    // The route exists, so the 404 is the guard's (its body, `plugin_unavailable`, is rendered by
    // the app's problem layer, which `plugin_gating` covers).
    let (status, _) = get_status(&dep_routes, "/ping").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!gate.name_enabled("dep.tool"));
    assert!(!gate.job_runs("dep.job"));
    assert!(!gate.consumer_runs("dep.consumer"));
    assert!(!gate.module_enabled("fnd"));
    assert!(gate.disabled_modules().contains(&"dep".to_owned()));
    // The optional user stays available.
    assert_eq!(get_status(&opt_routes, "/ping").await.0, StatusCode::OK);
    assert!(gate.name_enabled("opt.tool"));
    assert!(gate.job_runs("opt.job"));
    assert!(gate.consumer_runs("opt.consumer"));
    assert!(!gate.disabled_modules().contains(&"opt".to_owned()));
}

/// A `projects.module_state` row for a foundation is ignored, and the module list omits it.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn foundation_module_state_ignored() {
    use wrapt_identity::ProjectsProvider;
    use wrapt_projects_api::{DEFAULT_PROJECT_ID, ProjectsError, ProjectsService};

    let t = support::app_with(vec![]).await;
    support::load_fixture_people(&t).await;
    let platform = &t.app.platform;
    let cx = Ctx::system("test", platform.clock.clone());
    platform
        .settings
        .write_guarded(
            &cx,
            wrapt_settings::GuardedWrite::for_key("projects.isolation").unwrap(),
            json!(true),
        )
        .await
        .unwrap();
    platform.identity.evict_cached_all();
    let projects = &platform.projects;
    // `crm` stands in for a foundation: the rule is the registry's, whatever the module is.
    projects.set_foundations(vec!["crm".to_owned()]);

    for module in ["crm", "tasks"] {
        sqlx::query(
            "INSERT INTO projects.module_state (project_id, module, enabled) VALUES ($1, $2, false)",
        )
        .bind(DEFAULT_PROJECT_ID)
        .bind(module)
        .execute(t.test.admin())
        .await
        .unwrap();
    }

    // What a principal carries: the non-foundation's switch counts, the foundation's does not.
    let view = projects.projects_for(support::MAYA).await.unwrap();
    let off: Vec<&str> = view.off.iter().map(|o| o.module.as_str()).collect();
    assert_eq!(off, ["tasks"], "{view:?}");

    let admin = support::session_cx(&t, support::MAYA, Role::Admin, 0);
    let listed = projects.list(&admin, true).await.unwrap();
    let default = listed
        .iter()
        .find(|v| v.project.id.as_uuid() == DEFAULT_PROJECT_ID)
        .unwrap();
    assert_eq!(default.modules_off, ["tasks"]);

    // The Admin -> Projects module list does not show the foundation; the other switch is there.
    let modules = projects.modules(&admin, default.project.id).await.unwrap();
    assert!(modules.iter().all(|m| m.module != "crm"), "{modules:?}");
    let tasks = modules.iter().find(|m| m.module == "tasks").unwrap();
    assert!(!tasks.enabled);
    assert!(!projects.switchable_modules().contains(&"crm".to_owned()));

    // A foundation cannot be switched; a non-foundation still can, both ways.
    let e = projects
        .set_module(&admin, default.project.id, "crm", false)
        .await
        .unwrap_err();
    assert_eq!(e, ProjectsError::ModuleNotSwitchable);
    let notes = projects
        .set_module(&admin, default.project.id, "notes", false)
        .await
        .unwrap();
    assert!(!notes.enabled);
    let view = projects.projects_for(support::MAYA).await.unwrap();
    let mut off: Vec<&str> = view.off.iter().map(|o| o.module.as_str()).collect();
    off.sort_unstable();
    assert_eq!(off, ["notes", "tasks"]);
    projects
        .set_module(&admin, default.project.id, "notes", true)
        .await
        .unwrap();
}

/// The four contacts of the next tests, as `graph.entity` rows: known to the CRM, to Web, to both,
/// and not told their openers yet. Their keys.
async fn contacts(t: &support::TestApp) -> [String; 4] {
    let cx = wrapt_core::Ctx::system("test", t.app.platform.clock.clone());
    let graph = &t.app.platform.graph;
    graph.sync_registry(&t.app.platform.db, &cx).await.unwrap();
    let mut keys = Vec::new();
    for (n, openers) in [
        Some(vec!["crm/crm/"]),
        Some(vec!["web-analytics/web/crm.pii"]),
        Some(vec!["crm/crm/", "web-analytics/web/crm.pii"]),
        None,
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query(
            "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, chip_state, \
             visibility, project_id, openers) \
             VALUES ($1, 'P', $2, 'directory', 'person', 'Mira Okafor', 'active', 'org', $3, $4)",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(i64::try_from(n).unwrap() + 901)
        .bind(wrapt_projects_api::DEFAULT_PROJECT_ID)
        .bind(openers.map(|v| v.into_iter().map(str::to_owned).collect::<Vec<_>>()))
        .execute(t.test.admin())
        .await
        .unwrap();
        keys.push(format!("P-{}", n + 901));
    }
    keys.try_into().unwrap()
}

/// `/refs` of the four contacts for a signed-in administrator: `(state, url)`.
async fn refs(
    http: &wrapt_http::HttpApp,
    cookie: &str,
    keys: &[String; 4],
) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    for key in keys {
        let res = support::send(
            http,
            support::get_with(&format!("/api/v1/refs/{key}"), cookie),
            None,
        )
        .await;
        let body = support::body_json(res).await;
        out.push((
            body["state"].as_str().unwrap_or_default().to_owned(),
            body["url"].as_str().map(str::to_owned),
        ));
    }
    out
}

struct World {
    t: support::TestApp,
    http: wrapt_http::HttpApp,
    cookie: String,
    keys: [String; 4],
}

async fn contact_world() -> World {
    let t = support::app_not_compared().await;
    support::load_fixture_people(&t).await;
    sqlx::query(
        "INSERT INTO identity.\"grant\" (id, principal_kind, principal_id, data_class, reason, \
         granted_by, granted_at) \
         VALUES (gen_random_uuid(), 'user', $1, 'crm.pii', 'Support of contacts', $1, now())",
    )
    .bind(support::MAYA.as_uuid())
    .execute(t.test.admin())
    .await
    .unwrap();
    let keys = contacts(&t).await;
    let http = support::http_app(&t);
    let cookie = support::sign_in(&http, support::MAYA).await;
    World {
        t,
        http,
        cookie,
        keys,
    }
}

fn at(url: String) -> (String, Option<String>) {
    ("active".to_owned(), Some(url))
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn contacts_stay_while_the_crm_is_disabled() {
    use wrapt_plugins_api::PluginState::{Disabled, Enabled};
    let w = contact_world().await;
    let gate = &w.t.app.platform.plugin_gate;
    gate.contacts_compared();
    let gone = ("unavailable".to_owned(), None);
    let page = |k: &str| at(format!("/crm/people/{k}"));
    let panel = |k: &str| at(format!("/?peek={k}"));
    let [a, b, ab, untold] = w.keys.each_ref().map(String::as_str);
    let on = vec![page(a), panel(b), page(ab), page(untold)];
    assert_eq!(refs(&w.http, &w.cookie, &w.keys).await, on);
    // the same signed-in session, at once
    gate.set("crm", Disabled);
    assert_eq!(
        refs(&w.http, &w.cookie, &w.keys).await,
        [gone.clone(), panel(b), panel(ab), gone.clone()]
    );
    gate.set("web-analytics", Disabled);
    assert_eq!(
        refs(&w.http, &w.cookie, &w.keys).await,
        vec![gone.clone(); 4]
    );
    gate.set("crm", Enabled);
    assert_eq!(
        refs(&w.http, &w.cookie, &w.keys).await,
        [page(a), gone, page(ab), page(untold)]
    );
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn contacts_go_when_the_directory_is_disabled() {
    let w = contact_world().await;
    let gate = &w.t.app.platform.plugin_gate;
    gate.contacts_compared();
    gate.set("directory", wrapt_plugins_api::PluginState::Disabled);
    assert_eq!(
        refs(&w.http, &w.cookie, &w.keys).await,
        vec![("unavailable".to_owned(), None); 4]
    );
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn before_the_comparison_contacts_follow_the_crm() {
    use wrapt_plugins_api::PluginState::Disabled;
    let w = contact_world().await;
    // a process of its own that has not compared anything
    let gate = &w.t.app.platform.plugin_gate;
    assert_eq!(gate.sources_off(), None);
    let page = |k: &String| at(format!("/crm/people/{k}"));
    let all: Vec<_> = w.keys.iter().map(page).collect();
    assert_eq!(refs(&w.http, &w.cookie, &w.keys).await, all);
    gate.set("web-analytics", Disabled);
    assert_eq!(refs(&w.http, &w.cookie, &w.keys).await, all);
    gate.set("crm", Disabled);
    assert_eq!(
        refs(&w.http, &w.cookie, &w.keys).await,
        vec![("unavailable".to_owned(), None); 4]
    );
    // once compared, the same session follows the openers
    gate.contacts_compared();
    let off = gate.sources_off().unwrap();
    assert!(off.iter().any(|p| p == "crm") && off.iter().any(|p| p == "web-analytics"));
    gate.set("web-analytics", wrapt_plugins_api::PluginState::Enabled);
    let states: Vec<_> = refs(&w.http, &w.cookie, &w.keys)
        .await
        .into_iter()
        .map(|(state, _)| state)
        .collect();
    assert_eq!(states, ["unavailable", "active", "active", "unavailable"]);
}

/// The plugins that are off are part of what a cached credential says, so a change of one drops
/// it; a change that leaves the answer as it was does not run the hook.
#[tokio::test]
async fn a_change_of_a_plugin_ends_the_cached_principal() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wrapt_plugins_api::PluginState::{Disabled, Enabled, Maintenance};
    let gate = PluginGate::with_owners(vec![("web".to_owned(), "web-analytics".to_owned())]);
    let runs = Arc::new(AtomicUsize::new(0));
    let count = runs.clone();
    gate.on_sources(Arc::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
    }));
    let runs = || runs.load(Ordering::SeqCst);
    // not compared yet: nothing any principal says can change
    gate.set("web-analytics", Disabled);
    assert_eq!((gate.sources_off(), runs()), (None, 0));
    gate.contacts_compared();
    assert_eq!(gate.sources_off().unwrap(), ["web-analytics"]);
    assert_eq!(runs(), 1);
    gate.set("web-analytics", Maintenance);
    let after = runs();
    gate.set("web-analytics", Enabled);
    assert_eq!(gate.sources_off().unwrap(), Vec::<String>::new());
    assert_eq!(runs(), after + 1);
    // the periodic refresh, and a plugin that no manifest of this build names
    let started = gate.begin_refresh();
    gate.install(started, vec![("web-analytics".to_owned(), Enabled)]);
    assert_eq!(runs(), after + 1, "nothing changed");
    let started = gate.begin_refresh();
    gate.install(started, vec![("acme-notes".to_owned(), Disabled)]);
    assert_eq!(gate.sources_off().unwrap(), ["acme-notes"]);
    assert_eq!(runs(), after + 2);
}
