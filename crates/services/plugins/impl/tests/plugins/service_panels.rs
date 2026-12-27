//! PL8-2 (D1) at the plugins service: the panels of an enabled service plugin in availability,
//! the approved events, collections and tools in the admin service view, and the panel origins
//! the server serves in `frame-src`. Needs `WRAPT_TEST_DATABASE_URL`, `git` and
//! `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::service::{Sw, perms};
use wrapt_plugins_api::{
    DataCollectionView, PanelRef, PluginServiceTier, PluginState, PluginsError, PluginsService,
};

fn one_panel(path: &str) -> Value {
    json!([{"id": "board", "title": "Board", "path": path}])
}

async fn availability(s: &Sw) -> Vec<wrapt_plugins_api::PluginAvailability> {
    s.w.plugins.availability(&s.w.admin()).await.unwrap()
}

fn find<'a>(
    list: &'a [wrapt_plugins_api::PluginAvailability],
    id: &str,
) -> &'a wrapt_plugins_api::PluginAvailability {
    list.iter().find(|a| a.id == id).unwrap()
}

#[tokio::test]
async fn availability_carries_panels_only_for_enabled_service_plugins_with_absolute_urls() {
    let mut s = Sw::start(perms(&[], &[])).await;
    // `acme-sync` (from start) declares no panels; its endpoint has no trailing slash.
    let (a, _) = s
        .add_plugin_panels(
            "acme-panels",
            perms(&[], &[]),
            vec![],
            json!([
                {"id": "board", "title": "Board", "path": "/board"},
                {"id": "deep", "title": "Deep", "path": "/ui/deep?x=1#frag"},
            ]),
            // a trailing slash on the endpoint must not double the slash
            Some(format!("{}/", s.svc.endpoint())),
        )
        .await;
    let _ = a;
    let list = availability(&s).await;
    let base = s.svc.endpoint();
    assert_eq!(
        find(&list, "acme-panels").panels,
        vec![
            PanelRef {
                id: "board".into(),
                title: "Board".into(),
                url: format!("{base}/board"),
            },
            PanelRef {
                id: "deep".into(),
                title: "Deep".into(),
                url: format!("{base}/ui/deep"),
            },
        ],
        "absolute, one slash, no query, no fragment"
    );
    assert!(find(&list, "acme-sync").panels.is_empty());
    // A native plugin has none.
    assert!(find(&list, "meetings").panels.is_empty());
    // An empty list is left out of the JSON.
    let json = serde_json::to_value(find(&list, "acme-sync")).unwrap();
    assert!(json.get("panels").is_none(), "{json}");
    let json = serde_json::to_value(find(&list, "acme-panels")).unwrap();
    assert_eq!(json["panels"][0]["id"], "board");
}

#[tokio::test]
async fn a_disabled_removed_or_purged_plugin_shows_no_panels() {
    let mut s = Sw::start(perms(&[], &[])).await;
    for id in ["acme-off", "acme-removed", "acme-purged"] {
        s.add_plugin_panels(id, perms(&[], &[]), vec![], one_panel("/p"), None)
            .await;
    }
    let cx = s.w.admin();
    s.w.plugins.disable(&cx, "acme-off").await.unwrap();
    s.w.plugins.remove(&cx, "acme-removed").await.unwrap();
    s.w.plugins.remove(&cx, "acme-purged").await.unwrap();
    s.w.plugins
        .purge(&cx, "acme-purged", "acme-purged")
        .await
        .unwrap();
    let list = availability(&s).await;
    let off = find(&list, "acme-off");
    assert_eq!(off.state, PluginState::Disabled);
    assert!(off.panels.is_empty());
    for id in ["acme-removed", "acme-purged"] {
        // present or absent, never with a panel
        assert!(
            list.iter()
                .filter(|a| a.id == id)
                .all(|a| a.panels.is_empty()),
            "{id}"
        );
    }
    // Enabled again, the panel is back.
    s.w.plugins.enable(&cx, "acme-off").await.unwrap();
    let list = availability(&s).await;
    assert_eq!(find(&list, "acme-off").panels.len(), 1);
}

#[tokio::test]
async fn the_service_view_lists_the_approved_events_collections_panels_and_tools() {
    let p = json!({
        "scopes": ["notes:read"],
        "data_classes": ["internal"],
        "events_publish": ["acme_sync.synced"],
        "events_consume": [],
        "data_collections": [
            {"name": "state", "data_class": "internal"},
            {"name": "people", "data_class": "internal"},
        ],
        "mcp_tools": ["acme_sync.run"],
    });
    let s = Sw::start(p).await;
    // Before any tools refresh served anything the list is empty.
    let view =
        s.w.plugins
            .service_health(&s.w.admin(), "acme-sync")
            .await
            .unwrap();
    assert_eq!(view.events_publish, ["acme_sync.synced"]);
    assert!(view.events_consume.is_empty());
    assert_eq!(
        view.data_collections,
        vec![
            DataCollectionView {
                name: "state".into(),
                data_class: "internal".into()
            },
            DataCollectionView {
                name: "people".into(),
                data_class: "internal".into()
            },
        ]
    );
    assert!(view.panels.is_empty());
    s.svc.behave(|b| {
        b.tools = vec![json!({
            "name": "acme-sync.run",
            "description": "Runs.",
            "inputSchema": {"type": "object"},
        })];
    });
    s.w.plugins
        .refresh_tools(&s.w.admin(), "acme-sync")
        .await
        .unwrap();
    let view =
        s.w.plugins
            .service_health(&s.w.admin(), "acme-sync")
            .await
            .unwrap();
    assert_eq!(view.tools, ["acme-sync.run"]);
    // Admin only, as before.
    assert_eq!(
        s.w.plugins
            .service_health(&s.cx_of("acme-sync"), "acme-sync")
            .await
            .unwrap_err(),
        PluginsError::Forbidden
    );
}

#[tokio::test]
async fn the_service_view_names_the_panels_with_absolute_urls() {
    let mut s = Sw::start(perms(&[], &[])).await;
    s.add_plugin_panels(
        "acme-panels",
        perms(&[], &[]),
        vec![],
        one_panel("/board"),
        None,
    )
    .await;
    let view =
        s.w.plugins
            .service_health(&s.w.admin(), "acme-panels")
            .await
            .unwrap();
    assert_eq!(view.panels.len(), 1);
    assert!(view.panels[0].url.ends_with("/board"));
    assert!(view.panels[0].url.starts_with("http://"));
}

#[tokio::test]
async fn panel_origins_are_the_exact_distinct_sorted_origins_of_enabled_plugins_with_panels() {
    let mut s = Sw::start(perms(&[], &[])).await;
    // No plugin declares a panel yet.
    assert_eq!(
        s.w.plugins.panel_origins().await.unwrap(),
        Vec::<String>::new()
    );
    let base = s.svc.endpoint();
    // Two plugins on the same origin (one with a trailing slash and a path), one on another, one
    // with no panels, one disabled.
    s.add_plugin_panels(
        "acme-one",
        perms(&[], &[]),
        vec![],
        one_panel("/a"),
        Some(format!("{base}/")),
    )
    .await;
    s.add_plugin_panels(
        "acme-two",
        perms(&[], &[]),
        vec![],
        one_panel("/b"),
        Some(format!("{base}/nested/path")),
    )
    .await;
    let (other, _) = s
        .add_plugin_panels("acme-three", perms(&[], &[]), vec![], one_panel("/c"), None)
        .await;
    let _ = other;
    s.add_plugin_panels("acme-off", perms(&[], &[]), vec![], one_panel("/d"), None)
        .await;
    s.add_plugin_panels("acme-nopanel", perms(&[], &[]), vec![], json!([]), None)
        .await;
    s.w.plugins.disable(&s.w.admin(), "acme-off").await.unwrap();

    let origins = s.w.plugins.panel_origins().await.unwrap();
    let third = availability(&s)
        .await
        .into_iter()
        .find(|a| a.id == "acme-three")
        .unwrap()
        .panels[0]
        .url
        .clone();
    let third_origin = third.trim_end_matches("/c").to_owned();
    let mut want = vec![base.clone(), third_origin];
    want.sort();
    want.dedup();
    assert_eq!(origins, want, "distinct, sorted, no path, no wildcard");
    assert_eq!(origins.len(), 2);
    for o in &origins {
        assert!(!o.contains('*') && o.matches('/').count() == 2, "{o}");
    }
}
