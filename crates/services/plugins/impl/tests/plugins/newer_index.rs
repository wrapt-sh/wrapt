//! An index that is newer than this Wrapt: what it does not know is named and left out, and
//! everything else is offered, planned, installed and updated next to it. Local git fixtures and a
//! real database. Needs `WRAPT_TEST_DATABASE_URL`, `git` and `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use sqlx::Row;
use support::World;
use support::market::{Fixture, Release, Released};
use wrapt_plugins_api::{
    InstallOutcome, InstallRequest, MarketplacePluginList, MarketplacesService, PlanRequest,
    PluginInstallService, PluginState, PluginsError, PluginsService, UpgradeRequest,
};

use crate::official::{OFFICIAL, code, new_repository, offered, refresh, signed_with, started};

/// Releases of one plugin in a repository of their own.
fn releases(fx: &Fixture, id: &str, versions: &[&str]) -> Vec<Released> {
    let repository = new_repository();
    let release = |v: &&str| fx.release(Release::content(id, v).repo(&repository));
    versions.iter().map(release).collect()
}

fn entry(fx: &Fixture, versions: &[Released]) -> Value {
    fx.entry(&versions.iter().collect::<Vec<_>>())
}

async fn plugins(w: &World) -> MarketplacePluginList {
    w.plugins
        .marketplace_plugins(&w.member(), OFFICIAL)
        .await
        .unwrap()
}

/// `plugin version`, or only the plugin, for everything that was left out.
fn left_out(list: &MarketplacePluginList) -> Vec<String> {
    let all = list.left_out.iter();
    all.map(|l| match &l.version {
        Some(v) => format!("{} {v}", l.plugin),
        None => l.plugin.clone(),
    })
    .collect()
}

pub(crate) async fn install(
    w: &World,
    id: &str,
    version: Option<&str>,
) -> Result<String, PluginsError> {
    let version = version.map(str::to_owned);
    let request = PlanRequest {
        marketplace: OFFICIAL.into(),
        id: id.into(),
        version: version.clone(),
    };
    let plan = w.plugins.plugin_plan(&w.admin(), request).await?;
    let request = InstallRequest {
        marketplace: OFFICIAL.into(),
        id: id.into(),
        version,
        approve: Some(plan.plan_digest),
        projects: Vec::new(),
    };
    done(w.plugins.plugin_install(&w.admin(), request).await)
}

async fn update(w: &World, id: &str, version: Option<&str>) -> Result<String, PluginsError> {
    let request = |approve: Option<String>| UpgradeRequest {
        version: version.map(str::to_owned),
        approve,
    };
    let admin = w.admin();
    let first = w.plugins.plugin_upgrade(&admin, id, request(None)).await;
    let result = match first {
        // The refusal carries the plan, which is approved here.
        Err(PluginsError::Refused {
            code: "permission_review_required",
            details: Some(plan),
            ..
        }) => {
            let digest = plan["plan_digest"].as_str().map(str::to_owned);
            let again = request(digest);
            w.plugins.plugin_upgrade(&admin, id, again).await
        }
        other => other,
    };
    done(result)
}

/// The version that is installed now.
fn done(result: Result<InstallOutcome, PluginsError>) -> Result<String, PluginsError> {
    match result? {
        InstallOutcome::Installed { plugin } => Ok(plugin.version),
        other @ InstallOutcome::NeedsAdminBuild { .. } => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_plugin_is_installed_and_updated_next_to_things_this_wrapt_does_not_know() {
    let (w, fx) = started().await;
    let theme = releases(&fx, "acme-theme", &["1.0.0", "1.1.0", "1.2.0"]);
    let icons = releases(&fx, "acme-icons", &["1.0.0"]);
    let opts = signed_with(&fx.key).top("colour", json!("green")).top(
        "marketplace",
        json!({"id": OFFICIAL, "name": "Wrapt", "motto": "More"}),
    );
    let publish = |versions: &[Released]| {
        let (mut theme, mut icons) = (entry(&fx, versions), entry(&fx, &icons));
        let newest = theme["versions"].as_array_mut().unwrap().last_mut();
        newest.unwrap()["needs_gpu"] = json!(true);
        icons["kind"] = json!("hologram");
        fx.publish(&opts, vec![icons, theme]);
    };
    publish(&theme[..2]);
    assert_eq!(refresh(&w).await.unwrap().plugin_count, 1);
    let list = plugins(&w).await;
    assert_eq!(offered(&w).await, ["acme-theme"]);
    assert_eq!(list.items[0].latest_version.as_deref(), Some("1.0.0"));
    assert_eq!(left_out(&list), ["acme-icons", "acme-theme 1.1.0"]);
    assert_eq!(install(&w, "acme-theme", None).await.unwrap(), "1.0.0");

    // Now 1.1.0 is one it knows, and 1.2.0 is not.
    publish(&theme);
    refresh(&w).await.unwrap();
    assert_eq!(
        left_out(&plugins(&w).await),
        ["acme-icons", "acme-theme 1.2.0"]
    );
    assert_eq!(update(&w, "acme-theme", None).await.unwrap(), "1.1.0");
}

#[tokio::test]
async fn what_needs_a_newer_wrapt_is_not_installed_by_name_either() {
    let (w, fx) = started().await;
    let theme = releases(&fx, "acme-theme", &["1.0.0", "1.1.0"]);
    let icons = releases(&fx, "acme-icons", &["1.0.0", "1.1.0"]);
    let (mut theme, mut icons) = (entry(&fx, &theme), entry(&fx, &icons));
    let opts = signed_with(&fx.key);
    fx.publish(&opts, vec![icons.clone(), theme.clone()]);
    refresh(&w).await.unwrap();
    install(&w, "acme-icons", Some("1.0.0")).await.unwrap();
    install(&w, "acme-theme", Some("1.0.0")).await.unwrap();

    theme["versions"][1]["needs_gpu"] = json!(true);
    icons["tier"] = json!("wasm");
    fx.publish(&opts, vec![icons, theme]);
    refresh(&w).await.unwrap();
    for (id, version) in [
        ("acme-theme", Some("1.1.0")),
        ("acme-icons", None),
        ("acme-icons", Some("1.1.0")),
    ] {
        let e = update(&w, id, version).await.unwrap_err();
        assert_eq!(code(&e), "version_needs_newer_wrapt", "{id} {version:?}");
    }
    let e = install(&w, "acme-icons", None).await.unwrap_err();
    assert_eq!(code(&e), "version_needs_newer_wrapt");

    // What is installed stays and keeps running.
    for id in ["acme-theme", "acme-icons"] {
        let plugin = w.plugins.get(&w.admin(), id).await.unwrap();
        assert_eq!(plugin.version, "1.0.0");
        assert_eq!(plugin.state, PluginState::Enabled);
    }
}

/// The next Wrapt may know what this one does not, so nothing of the index is thrown away.
#[tokio::test]
async fn the_index_is_stored_as_it_came() {
    let (w, fx) = started().await;
    let theme = releases(&fx, "acme-theme", &["1.0.0", "1.1.0"]);
    let mut theme = entry(&fx, &theme);
    theme["versions"][1]["needs_gpu"] = json!(true);
    let opts = signed_with(&fx.key).top("colour", json!("green"));
    fx.publish(&opts, vec![theme]);
    let file = std::fs::read_to_string(fx.market_repo.join("wrapt-marketplace.json")).unwrap();
    let m = refresh(&w).await.unwrap();
    let row = sqlx::query("SELECT index, index_sha256 FROM plugins.marketplace WHERE id = $1")
        .bind(OFFICIAL)
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    let stored: Value = row.get("index");
    assert_eq!(stored, serde_json::from_str::<Value>(&file).unwrap());
    assert_eq!(row.get::<String, _>("index_sha256"), fx.index_sha256());

    // The next Wrapt, for which the field is nothing new, reads the same row.
    sqlx::query(
        "UPDATE plugins.marketplace SET index = index #- '{plugins,0,versions,1,needs_gpu}' \
         WHERE id = $1",
    )
    .bind(OFFICIAL)
    .execute(w.test.admin())
    .await
    .unwrap();
    let list = plugins(&w).await;
    assert_eq!(list.items[0].latest_version.as_deref(), Some("1.1.0"));
    assert_eq!(list.left_out, []);
    let again = w.plugins.marketplace_get(&w.admin(), OFFICIAL).await;
    assert_eq!(again.unwrap().refreshed_at, m.refreshed_at);
}

#[tokio::test]
async fn a_test_version_is_for_those_who_name_it() {
    let (w, fx) = started().await;
    let all = ["1.0.0", "1.1.0-rc.1", "1.1.0-rc.2", "1.1.0"];
    let all = releases(&fx, "acme-theme", &all);
    let opts = signed_with(&fx.key);
    fx.publish(&opts, vec![entry(&fx, &all[1..2])]);
    refresh(&w).await.unwrap();
    assert_eq!(plugins(&w).await.items[0].latest_version, None);
    let e = install(&w, "acme-theme", None).await.unwrap_err();
    assert_eq!(code(&e), "only_test_versions");

    fx.publish(&opts, vec![entry(&fx, &all[..3])]);
    refresh(&w).await.unwrap();
    let latest = plugins(&w).await.items[0].latest_version.clone();
    assert_eq!(latest.as_deref(), Some("1.0.0"));
    let named = install(&w, "acme-theme", Some("1.1.0-rc.1")).await;
    assert_eq!(named.unwrap(), "1.1.0-rc.1");
    // Another test version is there, and it is not offered: only the one that ends the tests is.
    let e = update(&w, "acme-theme", None).await.unwrap_err();
    assert!(
        matches!(e, PluginsError::InvalidState("up_to_date")),
        "{e:?}"
    );
    fx.publish(&opts, vec![entry(&fx, &all)]);
    refresh(&w).await.unwrap();
    assert_eq!(update(&w, "acme-theme", None).await.unwrap(), "1.1.0");
}
