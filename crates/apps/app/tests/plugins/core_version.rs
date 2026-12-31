//! The version a plugin is made for is compared with the version of the release (ADR-0135), not with
//! the one in `Cargo.toml`, which stays the same. Needs `WRAPT_TEST_DATABASE_URL`, `git` and
//! `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::market;
use crate::support;

use market::{Fixture, IndexOpts, Release};
use serde_json::json;
use support::{MAYA, build_on, config, grant_platform_roles, load_fixture_people, session_cx};
use wrapt_app::ProcessRole;
use wrapt_core::principal::Role;
use wrapt_plugins_api::{AddMarketplace, MarketplacesService, PlanRequest, PluginInstallService};
use wrapt_testkit::TestDb;

const MARKET: &str = "example-market";

#[tokio::test]
async fn a_plugin_for_this_release_can_be_planned_and_one_for_another_is_refused() {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, &[("WRAPT__RELEASE__VERSION", "0.7.0-rc.1")]);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    let store = tempfile::tempdir().unwrap();
    for (key, value) in [
        ("plugins.allow_local_sources", json!(true)),
        ("plugins.store_dir", json!(store.path().to_str().unwrap())),
    ] {
        sqlx::query(
            "INSERT INTO settings.value (key, value, version, updated_by, updated_at) \
             VALUES ($1, $2, 1, $3, now())",
        )
        .bind(key)
        .bind(value)
        .bind(json!({"type": "user", "user_id": MAYA}))
        .execute(t.test.admin())
        .await
        .unwrap();
    }
    t.app.platform.settings.load().await.unwrap();

    // `old` fits the version in Cargo.toml (0.1.0), which is not the release.
    let fx = Fixture::new();
    let pack = |id: &str, range: &str| {
        fx.release(
            Release::content(id, "1.0.0")
                .kind("template-pack")
                .content_block(json!({"skills": [], "agent_config": [], "hooks": [],
                    "mcp_servers": [], "templates": ["templates/**/*"], "tokens": []}))
                .file("templates/notes/meeting.json", "{\"title\": \"Meeting\"}\n")
                .repo(&format!("r-{id}"))
                .compat(range),
        )
    };
    let (fitting, old) = (pack("fitting", ">=0.7, <0.8"), pack("old", ">=0.1, <0.2"));
    fx.publish(
        &IndexOpts::signed(MARKET, &fx.key),
        vec![fx.entry(&[&fitting]), fx.entry(&[&old])],
    );
    let admin = session_cx(&t, MAYA, Role::Admin, 0);
    let plugins = &t.app.platform.plugins;
    plugins
        .marketplace_add(
            &admin,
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
    let plan = |id: &str| PlanRequest {
        marketplace: MARKET.into(),
        id: id.into(),
        version: None,
    };
    plugins.plugin_plan(&admin, plan("fitting")).await.unwrap();
    let refused = plugins.plugin_plan(&admin, plan("old")).await.unwrap_err();
    assert!(
        format!("{refused:?}").contains("version_incompatible"),
        "{refused:?}"
    );
}
