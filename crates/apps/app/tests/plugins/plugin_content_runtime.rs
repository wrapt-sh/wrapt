//! PL6 T5 and T6 in the composed app: a content plugin installed from a (local, fictional) git
//! marketplace registers its loop templates and onboarding steps while it is enabled, and the
//! registrations are gone once it is disabled. Needs `WRAPT_TEST_DATABASE_URL`, `git` and
//! `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::market;
use crate::support;

use market::{Fixture, IndexOpts, Release};
use serde_json::{Value, json};
use support::{
    MAYA, TestApp, app_with, body_json, get_with, http_app, load_fixture_people, send, session_cx,
    sign_in,
};
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_plugins_api::{
    AddMarketplace, InstallRequest, MarketplacesService, PlanRequest, PluginInstallService,
    PluginsService,
};

const MARKET: &str = "example-market";
/// The app under test is core 0.1.0.
const CORE: &str = ">=0.1.0, <2";

const TEMPLATE: &str = r#"id = "pack_digest"
rev = 1
name = "Pack digest"
description = "Writes a digest note."
class = "workflow"

[trigger]
cron = "0 8 * * 1"
timezone = "UTC"
catch_up = "none"

[writes]
tools = ["notes.create"]

[output]
policy = "direct"
task_mode = "suggest"

[requires]
modules = ["notes"]
"#;

fn admin(t: &TestApp) -> Ctx {
    session_cx(t, MAYA, Role::Admin, 0)
}

async fn set_setting(t: &TestApp, key: &str, value: Value) {
    sqlx::query(
        "INSERT INTO settings.value (key, value, version, updated_by, updated_at) \
         VALUES ($1, $2, 1, $3, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(key)
    .bind(value)
    .bind(json!({"type": "user", "user_id": MAYA}))
    .execute(t.test.admin())
    .await
    .unwrap();
}

/// Installs the plugin `id` (a template pack with one loop template, plus a harness block when
/// `harness` is given) from a local marketplace.
async fn install(t: &TestApp, store: &std::path::Path, release: Release, id: &str) {
    set_setting(t, "plugins.allow_local_sources", json!(true)).await;
    set_setting(t, "plugins.store_dir", json!(store.to_str().unwrap())).await;
    t.app.platform.settings.load().await.unwrap();
    let fx = Fixture::new();
    let released = fx.release(release);
    let opts = IndexOpts::signed(MARKET, &fx.key);
    fx.publish(&opts, vec![fx.entry(&[&released])]);
    let plugins = &t.app.platform.plugins;
    plugins
        .marketplace_add(
            &admin(t),
            AddMarketplace {
                url: fx.market_url(),
                ref_name: None,
                subdir: None,
                approved_fingerprints: vec![fx.key.fingerprint.clone()],
                accept_unsigned: false,
            },
        )
        .await
        .unwrap();
    let plan = plugins
        .plugin_plan(
            &admin(t),
            PlanRequest {
                marketplace: MARKET.into(),
                id: id.into(),
                version: None,
            },
        )
        .await
        .unwrap();
    plugins
        .plugin_install(
            &admin(t),
            InstallRequest {
                marketplace: MARKET.into(),
                id: id.into(),
                version: None,
                approve: Some(plan.plan_digest),
                projects: Vec::new(),
            },
        )
        .await
        .unwrap();
}

fn pack(id: &str) -> Release {
    Release::content(id, "1.0.0")
        .kind("template-pack")
        .content_block(json!({"skills": [], "agent_config": [], "hooks": [], "mcp_servers": [], "templates": ["templates/**/*"], "tokens": []}))
        .file("templates/loops/pack_digest.toml", TEMPLATE)
        .repo("r-pack")
        .compat(CORE)
}

async fn get(t: &TestApp, cookie: &str, path: &str) -> Value {
    let res = send(&http_app(t), get_with(path, cookie), None).await;
    assert_eq!(res.status(), 200, "{path}");
    body_json(res).await
}

fn ids(list: &Value, key: &str) -> Vec<String> {
    let items = list.get("items").unwrap_or(list);
    items
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v[key].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn an_installed_template_pack_lists_its_loop_template_until_it_is_disabled() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let store = tempfile::tempdir().unwrap();
    let cookie = sign_in(&http_app(&t), MAYA).await;
    let templates = || get(&t, &cookie, "/api/v1/loop-templates");
    let want = "plugin:acme-pack/pack_digest";

    let before = ids(&templates().await, "id");
    assert!(!before.iter().any(|i| i == want));
    // Every shipped template needs a plugin of ours.
    assert_eq!(
        before.iter().any(|i| i == "weekly_digest"),
        cfg!(feature = "bundled-plugins")
    );

    install(&t, store.path(), pack("acme-pack"), "acme-pack").await;
    let listed = templates().await;
    assert!(ids(&listed, "id").iter().any(|i| i == want), "{listed}");
    // The shipped list is still all there, once each. The plugins' templates are one list for the
    // whole process, so those of other tests come and go.
    for id in before.iter().filter(|i| !i.starts_with("plugin:")) {
        assert_eq!(ids(&listed, "id").iter().filter(|i| *i == id).count(), 1);
    }

    t.app
        .platform
        .plugins
        .disable(&admin(&t), "acme-pack")
        .await
        .unwrap();
    assert!(!ids(&templates().await, "id").iter().any(|i| i == want));

    t.app
        .platform
        .plugins
        .enable(&admin(&t), "acme-pack")
        .await
        .unwrap();
    assert!(ids(&templates().await, "id").iter().any(|i| i == want));
}

#[tokio::test]
async fn the_start_up_sync_rebuilds_the_registrations_from_the_registry() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let store = tempfile::tempdir().unwrap();
    let cookie = sign_in(&http_app(&t), MAYA).await;
    install(&t, store.path(), pack("sync-pack"), "sync-pack").await;
    // A restart: the in-memory registry is lost, the installed content is not.
    wrapt_loops::unregister_plugin_templates("sync-pack");
    let want = "plugin:sync-pack/pack_digest";
    let list = get(&t, &cookie, "/api/v1/loop-templates").await;
    assert!(!ids(&list, "id").iter().any(|i| i == want));
    t.app.platform.sync_content().await;
    let list = get(&t, &cookie, "/api/v1/loop-templates").await;
    assert!(ids(&list, "id").iter().any(|i| i == want), "{list}");
}

#[tokio::test]
async fn a_harness_onboarding_item_is_a_checklist_step_until_the_plugin_is_disabled() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let store = tempfile::tempdir().unwrap();
    let cookie = sign_in(&http_app(&t), MAYA).await;
    let release = Release::content("acme-harness", "1.0.0")
        .kind("harness")
        .content_block(json!({"skills": [], "agent_config": [], "hooks": [], "mcp_servers": [], "templates": [], "tokens": []}))
        .harness_block(json!({
            "onboarding": [
                {"id": "intro", "title": "Meet Acme", "description": "Read the Acme intro.", "kind": "self_report"},
                {"id": "google", "title": "Not Google", "description": "Core wins.", "kind": "self_report"}
            ]
        }))
        .repo("r-harness")
        .compat(CORE);
    install(&t, store.path(), release, "acme-harness").await;
    let steps = get(&t, &cookie, "/api/v1/onboarding").await;
    let found = ids(&steps["steps"], "id");
    assert!(found.contains(&"acme-harness.intro".to_owned()), "{steps}");
    // `google` is a step of the core, so the harness's item of that id is dropped. The step is
    // for meetings, so it is offered only where there is Meetings.
    let google = found.iter().filter(|i| *i == "google").count();
    assert_eq!(google, usize::from(cfg!(feature = "bundled-plugins")));
    assert!(!found.contains(&"acme-harness.google".to_owned()));
    let intro = steps["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "acme-harness.intro")
        .unwrap();
    assert_eq!(intro["owner"], "acme-harness");
    assert_eq!(intro["kind"], "self_report");

    t.app
        .platform
        .plugins
        .disable(&admin(&t), "acme-harness")
        .await
        .unwrap();
    let steps = get(&t, &cookie, "/api/v1/onboarding").await;
    let found = ids(&steps["steps"], "id");
    assert!(!found.contains(&"acme-harness.intro".to_owned()));
}

#[tokio::test]
async fn a_plugin_self_report_step_can_be_ticked_and_made_required() {
    let api = support::integrations::Api::new(&[]).await;
    let store = tempfile::tempdir().unwrap();
    let release = Release::content("acme-harness", "1.0.0")
        .kind("harness")
        .content_block(json!({"skills": [], "agent_config": [], "hooks": [], "mcp_servers": [], "templates": [], "tokens": []}))
        .harness_block(json!({
            "onboarding": [
                {"id": "intro", "title": "Meet Acme", "description": "Read the Acme intro.", "kind": "self_report"}
            ]
        }))
        .repo("r-harness")
        .compat(CORE);
    install(&api.t, store.path(), release, "acme-harness").await;
    let id = "acme-harness.intro";

    // The person ticks it; the row is stored and the step reads as done.
    let tick = format!("/api/v1/onboarding/steps/{id}:tick");
    let view = api
        .check(
            Some(&api.tom),
            "POST",
            "/api/v1/onboarding/steps/{id}:tick",
            &tick,
            Some(&json!({})),
            200,
        )
        .await;
    let step = view["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap();
    assert_eq!(step["status"], "done");
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM shell.onboarding_tick WHERE step_id = $1")
            .bind(id)
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(rows, 1);

    // An admin makes it required for the instance.
    let uri = format!("/api/v1/admin/onboarding/steps/{id}");
    let updated = api
        .check(
            Some(&api.maya),
            "PATCH",
            "/api/v1/admin/onboarding/steps/{id}",
            &uri,
            Some(&json!({"policy": "required"})),
            200,
        )
        .await;
    assert_eq!(updated["id"], id);
    assert_eq!(updated["policy"], "required");
}
