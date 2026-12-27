//! PL6 T7 in the composed app: the registry adapter Threads reads (`RegistryHarness` over the
//! real plugins service) answers the enabled harness for a new thread, the pinned older version
//! after an upgrade, and nothing for a purged plugin.
//! Needs `WRAPT_TEST_DATABASE_URL`, `git` and `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::market;
use crate::support;

use std::sync::Arc;

use market::{Fixture, IndexOpts, Release};
use serde_json::{Value, json};
use support::{MAYA, TestApp, app_with, session_cx};
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_plugins_api::{
    AddMarketplace, InstallRequest, MarketplacesService, PlanRequest, PluginInstallService,
    PluginsService, UpgradeRequest,
};
use wrapt_threads::{HarnessSource, RegistryHarness};

const MARKET: &str = "example-market";
const CORE: &str = ">=0.1.0, <2";
const SKILL: &str = "---\nname: triage-notes\ndescription: Triage notes.\n---\n\nRead.\n";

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

fn harness(id: &str, version: &str) -> Release {
    Release::content(id, version)
        .kind("harness")
        .content_block(json!({"skills": ["skills/*"], "agent_config": [], "hooks": [], "mcp_servers": [], "templates": [], "tokens": []}))
        .harness_block(json!({"egress": [{"host": "api.acme.example"}]}))
        .file("skills/triage-notes/SKILL.md", &format!("{SKILL}v{version}\n"))
        .repo(&format!("r-{id}"))
        .compat(CORE)
}

#[tokio::test]
async fn the_registry_adapter_pins_across_an_upgrade_and_stops_at_a_purge() {
    let t = app_with(vec![]).await;
    let store = tempfile::tempdir().unwrap();
    set_setting(&t, "plugins.allow_local_sources", json!(true)).await;
    set_setting(
        &t,
        "plugins.store_dir",
        json!(store.path().to_str().unwrap()),
    )
    .await;
    t.app.platform.settings.load().await.unwrap();
    let fx = Fixture::new();
    let v1 = fx.release(harness("acme-harness", "1.0.0"));
    let v2 = fx.release(harness("acme-harness", "1.1.0"));
    let core = fx.release(harness("orbit-harness", "1.0.0"));
    let opts = IndexOpts::signed(MARKET, &fx.key);
    fx.publish(&opts, vec![fx.entry(&[&v1, &v2]), fx.entry(&[&core])]);
    let plugins = &t.app.platform.plugins;
    let cx = admin(&t);
    plugins
        .marketplace_add(
            &cx,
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
    let source = RegistryHarness::new(Arc::new(plugins.clone()));
    assert!(source.applicable(&cx, None).await.unwrap().is_empty());

    for (id, version) in [("acme-harness", "1.0.0"), ("orbit-harness", "1.0.0")] {
        let plan = plugins
            .plugin_plan(
                &cx,
                PlanRequest {
                    marketplace: MARKET.into(),
                    id: id.into(),
                    version: Some(version.into()),
                },
            )
            .await
            .unwrap();
        plugins
            .plugin_install(
                &cx,
                InstallRequest {
                    marketplace: MARKET.into(),
                    id: id.into(),
                    version: Some(version.into()),
                    approve: Some(plan.plan_digest),
                    projects: Vec::new(),
                },
            )
            .await
            .unwrap();
    }
    // Every enabled harness is delivered, in the order of the plugin ids.
    let now = source.applicable(&cx, None).await.unwrap();
    let ids: Vec<_> = now
        .iter()
        .map(|b| (b.plugin_id.as_str(), b.version.as_str()))
        .collect();
    assert_eq!(ids, [("acme-harness", "1.0.0"), ("orbit-harness", "1.0.0")]);
    assert_eq!(now[0].pieces.skills[0].name, "triage-notes");

    let plan = plugins
        .plugin_plan(
            &cx,
            PlanRequest {
                marketplace: MARKET.into(),
                id: "acme-harness".into(),
                version: Some("1.1.0".into()),
            },
        )
        .await
        .unwrap();
    plugins
        .plugin_upgrade(
            &cx,
            "acme-harness",
            UpgradeRequest {
                version: Some("1.1.0".into()),
                approve: Some(plan.plan_digest),
            },
        )
        .await
        .unwrap();
    // A new thread gets 1.1.0; a thread that pinned 1.0.0 still gets 1.0.0 with its own files.
    let now = source.applicable(&cx, None).await.unwrap();
    assert_eq!(now[0].plugin_id, "acme-harness");
    assert_eq!(now[0].version, "1.1.0");
    let pinned = source
        .pinned(&cx, "acme-harness", "1.0.0")
        .await
        .unwrap()
        .expect("the older version's files are kept");
    assert_eq!(pinned.sha256, v1.sha256);
    assert!(
        pinned.pieces.skills[0].files[0]
            .content
            .ends_with("v1.0.0\n")
    );
    assert_ne!(pinned.sha256, now[0].sha256);

    // Disable: no new thread gets it; the pin still resolves. Purge: nothing resolves.
    plugins.disable(&cx, "acme-harness").await.unwrap();
    let left = source.applicable(&cx, None).await.unwrap();
    assert!(left.iter().all(|b| b.plugin_id != "acme-harness"));
    assert!(
        source
            .pinned(&cx, "acme-harness", "1.0.0")
            .await
            .unwrap()
            .is_some()
    );
    plugins.remove(&cx, "acme-harness").await.unwrap();
    plugins
        .purge(&cx, "acme-harness", "acme-harness")
        .await
        .unwrap();
    assert!(
        source
            .pinned(&cx, "acme-harness", "1.0.0")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        source
            .pinned(&cx, "acme-harness", "1.1.0")
            .await
            .unwrap()
            .is_none()
    );
}
