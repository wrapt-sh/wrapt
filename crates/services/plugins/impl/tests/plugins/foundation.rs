//! Foundation plugins in the state machine: cascade disable and remove, enable with its
//! requirements, enable with restore, `cascade_from`, and the purge order. The catalog holds a
//! fixture foundation `fnd` and the dependents `a` (requires `fnd`), `b` (requires `a`) and `c`
//! (names `fnd` optional). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::{BTreeMap, BTreeSet};

use support::{RecordingPurge, World};
use wrapt_plugins::CatalogEntry;
use wrapt_plugins_api::{
    CascadeRequest, PluginChangeRequest, PluginEnableRequest, PluginState, PluginsError,
    PluginsService,
};

pub(crate) fn entry(
    id: &str,
    requires: &[&str],
    optional: &[&str],
    foundation: bool,
) -> CatalogEntry {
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

/// `fnd`, `a`, `b` and `c`, all enabled.
pub(crate) async fn world() -> World {
    let w = World::with_entries(vec![
        entry("fnd", &[], &[], true),
        entry("a", &["fnd"], &[], false),
        entry("b", &["a"], &[], false),
        entry("c", &[], &["fnd"], false),
    ])
    .await;
    for id in ["fnd", "a", "b", "c"] {
        w.add_native(id, PluginState::Enabled).await;
    }
    w
}

fn ids(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

fn cascade(expected: &[&str]) -> PluginChangeRequest {
    PluginChangeRequest {
        cascade: Some(CascadeRequest {
            expected: ids(expected),
        }),
    }
}

fn enable_req(with_requirements: Option<&[&str]>, restore: Option<&[&str]>) -> PluginEnableRequest {
    PluginEnableRequest {
        with_requirements: with_requirements.map(ids),
        restore: restore.map(ids),
    }
}

#[tokio::test]
async fn disable_foundation_without_cascade_is_required_by() {
    let w = world().await;
    let e = w.plugins.disable(&w.admin(), "fnd").await.unwrap_err();
    assert_eq!(e, PluginsError::RequiredBy(ids(&["a", "b"])));
    assert_eq!(e.module_code(), Some("plugin_required_by"));
    for id in ["fnd", "a", "b", "c"] {
        assert_eq!(w.state_of(id).await, "enabled", "{id}");
    }
    assert!(w.audit_actions().await.is_empty());
}

#[tokio::test]
async fn disable_foundation_with_matching_cascade() {
    let w = world().await;
    let v = w
        .plugins
        .disable_with(&w.admin(), "fnd", &cascade(&["b", "a"]))
        .await
        .unwrap();
    assert_eq!(v.state, PluginState::Disabled);
    for id in ["fnd", "a", "b"] {
        assert_eq!(w.state_of(id).await, "disabled", "{id}");
    }
    assert_eq!(w.state_of("c").await, "enabled");
    assert_eq!(w.cascade_from_of("a").await.as_deref(), Some("fnd"));
    assert_eq!(w.cascade_from_of("b").await.as_deref(), Some("fnd"));
    assert_eq!(w.cascade_from_of("fnd").await, None);
    assert_eq!(w.cascade_from_of("c").await, None);
    assert_eq!(
        w.audit_actions().await,
        vec!["plugins.disable", "plugins.disable", "plugins.disable"]
    );
    let rows: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT details FROM audit.entry WHERE action = 'plugins.disable' ORDER BY id",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    let mut plugins: Vec<&str> = rows.iter().map(|d| d["plugin"].as_str().unwrap()).collect();
    plugins.sort_unstable();
    assert_eq!(plugins, ["a", "b", "fnd"]);
    for d in &rows {
        assert_eq!(d["cascade"], "fnd", "{d}");
        assert_eq!(d["to"], "disabled");
    }
    let view = w.plugins.get(&w.admin(), "a").await.unwrap();
    assert_eq!(view.cascade_from.as_deref(), Some("fnd"));
}

#[tokio::test]
async fn cascade_expected_mismatch_changes_nothing() {
    let w = world().await;
    for expected in [&["a"][..], &["a", "b", "c"], &[]] {
        let e = w
            .plugins
            .disable_with(&w.admin(), "fnd", &cascade(expected))
            .await
            .unwrap_err();
        assert_eq!(e, PluginsError::DependentsChanged(ids(&["a", "b"])));
        assert_eq!(e.module_code(), Some("plugin_dependents_changed"));
    }
    let e = w
        .plugins
        .remove_with(&w.admin(), "fnd", &cascade(&["a"]))
        .await
        .unwrap_err();
    assert_eq!(e, PluginsError::DependentsChanged(ids(&["a", "b"])));
    for id in ["fnd", "a", "b", "c"] {
        assert_eq!(w.state_of(id).await, "enabled", "{id}");
        assert_eq!(w.cascade_from_of(id).await, None);
    }
    assert!(w.audit_actions().await.is_empty());
}

#[tokio::test]
async fn cascade_on_non_foundation_is_422() {
    let w = world().await;
    for r in [
        w.plugins
            .disable_with(&w.admin(), "a", &cascade(&["b"]))
            .await,
        w.plugins
            .remove_with(&w.admin(), "a", &cascade(&["b"]))
            .await,
        w.plugins.disable_with(&w.admin(), "c", &cascade(&[])).await,
    ] {
        let e = r.unwrap_err();
        assert_eq!(e, PluginsError::CascadeUnsupported);
        assert_eq!(e.module_code(), Some("plugin_cascade_unsupported"));
    }
    for id in ["fnd", "a", "b", "c"] {
        assert_eq!(w.state_of(id).await, "enabled", "{id}");
    }
}

#[tokio::test]
async fn remove_foundation_with_cascade() {
    let w = world().await;
    let v = w
        .plugins
        .remove_with(&w.admin(), "fnd", &cascade(&["a", "b"]))
        .await
        .unwrap();
    assert_eq!(v.state, PluginState::Maintenance);
    assert_eq!(w.state_of("fnd").await, "maintenance");
    for id in ["a", "b"] {
        assert_eq!(w.state_of(id).await, "disabled", "{id}");
        assert_eq!(w.cascade_from_of(id).await.as_deref(), Some("fnd"));
    }
    assert_eq!(w.state_of("c").await, "enabled");
    assert_eq!(
        w.audit_actions().await,
        vec!["plugins.disable", "plugins.disable", "plugins.remove"]
    );
}

#[tokio::test]
async fn enable_with_requirements() {
    let w = world().await;
    w.plugins
        .disable_with(&w.admin(), "fnd", &cascade(&["a", "b"]))
        .await
        .unwrap();
    // `b` needs `a` and `fnd`, both off.
    let e = w.plugins.enable(&w.admin(), "b").await.unwrap_err();
    assert_eq!(e, PluginsError::RequiresDisabled(ids(&["a", "fnd"])));
    let v = w
        .plugins
        .enable_with(&w.admin(), "b", &enable_req(Some(&["fnd", "a"]), None))
        .await
        .unwrap();
    assert_eq!(v.state, PluginState::Enabled);
    for id in ["fnd", "a", "b"] {
        assert_eq!(w.state_of(id).await, "enabled", "{id}");
    }
    let actions = w.audit_actions().await;
    assert_eq!(actions.len(), 6, "three disables then three enables");
    assert!(actions[3..].iter().all(|a| a == "plugins.enable"));
    // Each enabled plugin left its cascade.
    assert_eq!(w.cascade_from_of("a").await, None);
    assert_eq!(w.cascade_from_of("b").await, None);
}

#[tokio::test]
async fn enable_with_stale_requirements_is_409() {
    let w = world().await;
    w.plugins
        .disable_with(&w.admin(), "fnd", &cascade(&["a", "b"]))
        .await
        .unwrap();
    for stale in [&["fnd"][..], &["fnd", "a", "c"], &[]] {
        let e = w
            .plugins
            .enable_with(&w.admin(), "b", &enable_req(Some(stale), None))
            .await
            .unwrap_err();
        assert_eq!(e, PluginsError::RequirementsChanged(ids(&["a", "fnd"])));
        assert_eq!(e.module_code(), Some("plugin_requirements_changed"));
    }
    for id in ["fnd", "a", "b"] {
        assert_eq!(w.state_of(id).await, "disabled", "{id}");
    }
    // A purged requirement stays purged.
    w.set_state("a", PluginState::Purged).await;
    let e = w
        .plugins
        .enable_with(&w.admin(), "b", &enable_req(Some(&["a", "fnd"]), None))
        .await
        .unwrap_err();
    assert_eq!(e, PluginsError::InvalidState("purged"));
    assert_eq!(w.state_of("fnd").await, "disabled");
}

#[tokio::test]
async fn enable_foundation_with_restore() {
    let w = world().await;
    w.plugins
        .disable_with(&w.admin(), "fnd", &cascade(&["a", "b"]))
        .await
        .unwrap();
    // `c` was never part of the cascade (and is enabled), so it cannot be restored; neither
    // can a plugin whose `cascade_from` is something else.
    let e = w
        .plugins
        .enable_with(&w.admin(), "fnd", &enable_req(None, Some(&["c"])))
        .await
        .unwrap_err();
    assert!(matches!(e, PluginsError::Invalid(_)), "{e:?}");
    assert_eq!(w.state_of("fnd").await, "disabled");
    // `b` alone fails its own requirement check (`a` stays off), and nothing changes.
    let e = w
        .plugins
        .enable_with(&w.admin(), "fnd", &enable_req(None, Some(&["b"])))
        .await
        .unwrap_err();
    assert_eq!(e, PluginsError::RequiresDisabled(ids(&["a"])));
    assert_eq!(w.state_of("fnd").await, "disabled");
    // `a` only: `fnd` and `a` come back, `b` stays disabled and keeps its cascade.
    w.plugins
        .enable_with(&w.admin(), "fnd", &enable_req(None, Some(&["a"])))
        .await
        .unwrap();
    assert_eq!(w.state_of("fnd").await, "enabled");
    assert_eq!(w.state_of("a").await, "enabled");
    assert_eq!(w.state_of("b").await, "disabled");
    assert_eq!(w.cascade_from_of("a").await, None);
    assert_eq!(w.cascade_from_of("b").await.as_deref(), Some("fnd"));
    // `b` can be switched back on by hand once its requirements are on.
    w.plugins.enable(&w.admin(), "b").await.unwrap();
    assert_eq!(w.state_of("b").await, "enabled");
}

#[tokio::test]
async fn enable_foundation_restores_a_chain_and_a_purged_one_stays_purged() {
    let w = world().await;
    w.plugins
        .remove_with(&w.admin(), "fnd", &cascade(&["a", "b"]))
        .await
        .unwrap();
    w.plugins
        .enable_with(&w.admin(), "fnd", &enable_req(None, Some(&["b", "a"])))
        .await
        .unwrap();
    for id in ["fnd", "a", "b"] {
        assert_eq!(w.state_of(id).await, "enabled", "{id}");
    }
    // Again, with `a` purged behind our back.
    w.plugins
        .disable_with(&w.admin(), "fnd", &cascade(&["a", "b"]))
        .await
        .unwrap();
    w.set_state("a", PluginState::Purged).await;
    let e = w
        .plugins
        .enable_with(&w.admin(), "fnd", &enable_req(None, Some(&["a"])))
        .await
        .unwrap_err();
    assert_eq!(e, PluginsError::InvalidState("purged"));
    assert_eq!(w.state_of("fnd").await, "disabled");
}

#[tokio::test]
async fn cascade_from_cleared_on_later_change() {
    let w = world().await;
    w.plugins
        .remove_with(&w.admin(), "fnd", &cascade(&["a", "b"]))
        .await
        .unwrap();
    assert_eq!(w.cascade_from_of("a").await.as_deref(), Some("fnd"));
    // A plain enable of the foundation restores nothing and clears nothing.
    w.plugins.enable(&w.admin(), "fnd").await.unwrap();
    assert_eq!(w.cascade_from_of("a").await.as_deref(), Some("fnd"));
    // The next change of a dependent clears its own marker only.
    w.plugins.enable(&w.admin(), "a").await.unwrap();
    assert_eq!(w.cascade_from_of("a").await, None);
    assert_eq!(w.cascade_from_of("b").await.as_deref(), Some("fnd"));
    w.plugins.remove(&w.admin(), "b").await.unwrap();
    assert_eq!(w.state_of("b").await, "maintenance");
    assert_eq!(w.cascade_from_of("b").await, None);
}

#[tokio::test]
async fn purge_foundation_refused_while_dependent_not_purged() {
    let w = world().await;
    w.purges.register(RecordingPurge::new("fnd"));
    w.plugins
        .remove_with(&w.admin(), "fnd", &cascade(&["a", "b"]))
        .await
        .unwrap();
    let e = w.plugins.purge(&w.admin(), "fnd", "fnd").await.unwrap_err();
    assert_eq!(e, PluginsError::DependentsNotPurged(ids(&["a", "b"])));
    assert_eq!(e.module_code(), Some("plugin_dependents_not_purged"));
    assert_eq!(w.state_of("fnd").await, "maintenance");
    // `c` only names it optional, so it never blocks. With the two dependents purged it goes.
    w.set_state("a", PluginState::Purged).await;
    let e = w.plugins.purge(&w.admin(), "fnd", "fnd").await.unwrap_err();
    assert_eq!(e, PluginsError::DependentsNotPurged(ids(&["b"])));
    w.set_state("b", PluginState::Purged).await;
    let v = w.plugins.purge(&w.admin(), "fnd", "fnd").await.unwrap();
    assert_eq!(v.state, PluginState::Purged);
}

#[tokio::test]
async fn concurrent_cascade_and_enable_serialize() {
    for _ in 0..4 {
        let w = world().await;
        w.set_state("a", PluginState::Disabled).await;
        w.set_state("b", PluginState::Disabled).await;
        let cx = w.admin();
        let (off, plain, chain) = (
            cascade(&[]),
            enable_req(None, None),
            enable_req(Some(&["a"]), None),
        );
        let (cascade_result, enable_a, enable_b) = tokio::join!(
            w.plugins.disable_with(&cx, "fnd", &off),
            w.plugins.enable_with(&cx, "a", &plain),
            w.plugins.enable_with(&cx, "b", &chain),
        );
        let state = |id: &'static str| {
            let w = &w;
            async move { w.state_of(id).await }
        };
        let (fnd, a, b) = (state("fnd").await, state("a").await, state("b").await);
        assert!(
            !(a == "enabled" && fnd != "enabled"),
            "a enabled while fnd is {fnd}: {cascade_result:?} {enable_a:?} {enable_b:?}"
        );
        assert!(
            !(b == "enabled" && (a != "enabled" || fnd != "enabled")),
            "b enabled without its requirements: {a} {fnd}"
        );
    }
}
