//! The plugins service's state machine (PL1b, ADR-0115, plan amendments A1, A4, A7): enable,
//! disable, remove and purge, the manifest flags, the requires closure, the typed purge
//! confirmation, the privacy safeguards, the purge contract and the audit event per change. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::Ordering;

use support::{RecordingPurge, World};
use wrapt_plugins_api::{PluginState, PluginsError, PluginsService, PurgeBlocker};

#[tokio::test]
async fn the_migrated_database_lists_every_plugin_enabled_with_manifest_flags() {
    let w = World::new().await;
    let list = w.plugins.list(&w.admin()).await.unwrap();
    assert_eq!(list.len(), 16);
    assert!(list.iter().all(|p| p.state == PluginState::Enabled));
    let shell = list.iter().find(|p| p.id == "shell").unwrap();
    assert!(shell.core && !shell.removable);
    assert_eq!(shell.name, "Shell");
    assert_eq!(shell.marketplace, "first-party");
    let ab = w.plugins.get(&w.admin(), "ab-tests").await.unwrap();
    assert_eq!(ab.requires, vec!["analytics".to_owned()]);
    assert_eq!(
        w.plugins.get(&w.admin(), "nope").await.unwrap_err(),
        PluginsError::NotFound
    );
}

/// Every database holds a row for each of our plugins. On a server built without one the row is
/// no plugin: nobody sees it or changes it, and it keeps its state for a build that has the plugin.
#[tokio::test]
async fn a_plugin_of_ours_that_is_not_in_the_build_is_neither_listed_nor_changed() {
    let mut w = World::new().await;
    let absent = ["meetings".to_owned(), "crm".to_owned()];
    w.catalog = w.catalog.clone().with_absent(absent);
    let plugins = w.rebuilt();
    let ids: Vec<String> = plugins
        .list(&w.admin())
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(ids.len(), 14, "{ids:?}");
    assert!(!ids.contains(&"meetings".to_owned()) && !ids.contains(&"crm".to_owned()));
    for refused in [
        plugins.get(&w.admin(), "meetings").await,
        plugins.disable(&w.admin(), "meetings").await,
        plugins.remove(&w.admin(), "meetings").await,
    ] {
        assert_eq!(refused.unwrap_err(), PluginsError::NotFound);
    }
    assert_eq!(w.state_of("meetings").await, "enabled");
    assert!(w.audit_actions().await.is_empty());
}

#[tokio::test]
async fn disable_then_enable_round_trips_and_audits_each_change() {
    let w = World::new().await;
    let off = w.plugins.disable(&w.admin(), "meetings").await.unwrap();
    assert_eq!(off.state, PluginState::Disabled);
    assert_eq!(w.state_of("meetings").await, "disabled");
    let on = w.plugins.enable(&w.admin(), "meetings").await.unwrap();
    assert_eq!(on.state, PluginState::Enabled);
    assert_eq!(
        w.audit_actions().await,
        vec!["plugins.disable", "plugins.enable"]
    );
    let d = w.audit_details("plugins.disable").await;
    assert_eq!(d["plugin"], "meetings");
    assert_eq!(d["from"], "enabled");
    assert_eq!(d["to"], "disabled");
}

#[tokio::test]
async fn repeating_a_transition_is_a_no_op_without_a_second_audit_event() {
    let w = World::new().await;
    w.plugins.enable(&w.admin(), "meetings").await.unwrap();
    assert!(w.audit_actions().await.is_empty());
    w.plugins.disable(&w.admin(), "meetings").await.unwrap();
    w.plugins.disable(&w.admin(), "meetings").await.unwrap();
    assert_eq!(w.audit_actions().await, vec!["plugins.disable"]);
}

#[tokio::test]
async fn remove_is_refused_unless_the_manifest_says_removable() {
    let w = World::new().await;
    w.add_fixture_fixed().await;
    // The synthetic fixture plugin is not removable in the fixture catalog.
    assert_eq!(
        w.plugins
            .remove(&w.admin(), support::FIXTURE_FIXED)
            .await
            .unwrap_err(),
        PluginsError::NotRemovable
    );
    assert_eq!(w.state_of(support::FIXTURE_FIXED).await, "enabled");
    let gone = w.plugins.remove(&w.admin(), "meetings").await.unwrap();
    assert_eq!(gone.state, PluginState::Maintenance);
    assert_eq!(w.audit_actions().await, vec!["plugins.remove"]);
}

#[tokio::test]
async fn a_removed_plugin_can_be_enabled_again_and_a_purged_one_cannot() {
    let w = World::new().await;
    w.plugins.remove(&w.admin(), "meetings").await.unwrap();
    assert_eq!(
        w.plugins
            .enable(&w.admin(), "meetings")
            .await
            .unwrap()
            .state,
        PluginState::Enabled
    );
    w.set_state("meetings", PluginState::Purged).await;
    let cx = w.admin();
    for r in [
        w.plugins.enable(&cx, "meetings").await,
        w.plugins.disable(&cx, "meetings").await,
        w.plugins.remove(&cx, "meetings").await,
    ] {
        assert_eq!(r.unwrap_err(), PluginsError::InvalidState("purged"));
    }
}

#[tokio::test]
async fn a_core_plugin_refuses_every_change() {
    let w = World::new().await;
    let cx = w.admin();
    for id in ["shell", "loops", "threads"] {
        for r in [
            w.plugins.enable(&cx, id).await,
            w.plugins.disable(&cx, id).await,
            w.plugins.remove(&cx, id).await,
            w.plugins.purge(&cx, id, id).await,
        ] {
            assert_eq!(r.unwrap_err(), PluginsError::CoreImmutable, "{id}");
        }
        assert_eq!(w.state_of(id).await, "enabled");
    }
    assert!(w.audit_actions().await.is_empty());
}

#[tokio::test]
async fn disable_and_remove_are_refused_while_an_enabled_plugin_requires_it() {
    let w = World::new().await;
    // analytics is required by web-analytics, product-analytics, revenue and ab-tests.
    let e = w
        .plugins
        .disable(&w.admin(), "analytics")
        .await
        .unwrap_err();
    assert_eq!(
        e,
        PluginsError::RequiredBy(vec![
            "ab-tests".to_owned(),
            "product-analytics".to_owned(),
            "revenue".to_owned(),
            "web-analytics".to_owned()
        ])
    );
    assert_eq!(
        w.plugins.remove(&w.admin(), "analytics").await.unwrap_err(),
        e
    );
    assert_eq!(w.state_of("analytics").await, "enabled");
    // A disabled dependent no longer blocks.
    for dep in ["ab-tests", "product-analytics", "revenue", "web-analytics"] {
        w.plugins.disable(&w.admin(), dep).await.unwrap();
    }
    w.plugins.disable(&w.admin(), "analytics").await.unwrap();
}

#[tokio::test]
async fn enable_needs_the_whole_requires_closure_enabled() {
    let w = World::new().await;
    // A7: disable ab-tests and analytics (with the plugins that require analytics), then enabling
    // ab-tests is refused. Tasks is optional for ab-tests (PL7 Tasks), so it does not count.
    w.plugins.disable(&w.admin(), "ab-tests").await.unwrap();
    w.plugins.disable(&w.admin(), "tasks").await.unwrap();
    w.plugins
        .disable(&w.admin(), "product-analytics")
        .await
        .unwrap();
    w.plugins.disable(&w.admin(), "revenue").await.unwrap();
    w.plugins
        .disable(&w.admin(), "web-analytics")
        .await
        .unwrap();
    w.plugins.disable(&w.admin(), "analytics").await.unwrap();
    assert_eq!(
        w.plugins.enable(&w.admin(), "ab-tests").await.unwrap_err(),
        PluginsError::RequiresDisabled(vec!["analytics".to_owned()])
    );
    assert_eq!(w.state_of("ab-tests").await, "disabled");
    w.plugins.enable(&w.admin(), "analytics").await.unwrap();
    w.plugins.enable(&w.admin(), "ab-tests").await.unwrap();
}

#[tokio::test]
async fn conflicting_transitions_serialize_on_database_state() {
    let w = World::new().await;
    // Disabling a dependent and the plugin it requires at once: exactly one order wins, and the
    // invariant (no enabled plugin requires a disabled one) holds either way.
    let cx = w.admin();
    let (a, b) = tokio::join!(
        w.plugins.disable(&cx, "analytics"),
        w.plugins.disable(&cx, "ab-tests"),
    );
    let ab = w.state_of("ab-tests").await;
    let analytics = w.state_of("analytics").await;
    assert!(
        !(ab == "enabled" && analytics == "disabled"),
        "ab-tests enabled while analytics is disabled: {a:?} {b:?}"
    );
}

#[tokio::test]
async fn purge_needs_maintenance_a_typed_confirmation_and_a_handler() {
    let w = World::new().await;
    let handler = RecordingPurge::new("meetings");
    w.purges.register(handler.clone());

    assert_eq!(
        w.plugins
            .purge(&w.admin(), "meetings", "meetings")
            .await
            .unwrap_err(),
        PluginsError::NotInMaintenance
    );
    w.plugins.remove(&w.admin(), "meetings").await.unwrap();
    let e = w
        .plugins
        .purge(&w.admin(), "meetings", "meeting")
        .await
        .unwrap_err();
    match e {
        PluginsError::Invalid(errors) => assert_eq!(errors[0].pointer, "/confirm"),
        other => panic!("{other:?}"),
    }
    assert_eq!(handler.calls.load(Ordering::SeqCst), 0);

    let purged = w
        .plugins
        .purge(&w.admin(), "meetings", "meetings")
        .await
        .unwrap();
    assert_eq!(purged.state, PluginState::Purged);
    assert_eq!(handler.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        w.audit_actions().await,
        vec!["plugins.remove", "plugins.purge"]
    );
    // A second purge is not possible: the plugin is purged.
    assert_eq!(
        w.plugins
            .purge(&w.admin(), "meetings", "meetings")
            .await
            .unwrap_err(),
        PluginsError::NotInMaintenance
    );
}

#[tokio::test]
async fn purge_without_a_registered_handler_is_refused_and_a_failing_handler_keeps_maintenance() {
    let w = World::new().await;
    w.plugins.remove(&w.admin(), "analytics").await.unwrap_err(); // not removable, and others require it
    w.plugins.remove(&w.admin(), "meetings").await.unwrap();
    assert_eq!(
        w.plugins
            .purge(&w.admin(), "meetings", "meetings")
            .await
            .unwrap_err(),
        PluginsError::PurgeUnsupported
    );
    let handler = RecordingPurge::new("meetings");
    handler.fail.store(true, Ordering::SeqCst);
    w.purges.register(handler.clone());
    assert_eq!(
        w.plugins
            .purge(&w.admin(), "meetings", "meetings")
            .await
            .unwrap_err(),
        PluginsError::PurgeFailed
    );
    assert_eq!(w.state_of("meetings").await, "maintenance");
    // The handler is idempotent and the purge may be retried.
    handler.fail.store(false, Ordering::SeqCst);
    w.plugins
        .purge(&w.admin(), "meetings", "meetings")
        .await
        .unwrap();
    assert_eq!(w.state_of("meetings").await, "purged");
    assert_eq!(handler.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn purge_is_refused_for_an_open_privacy_request_a_legal_hold_or_pending_deletions() {
    let w = World::new().await;
    let handler = RecordingPurge::new("meetings");
    w.purges.register(handler.clone());
    w.plugins.remove(&w.admin(), "meetings").await.unwrap();

    for (blocker, code) in [
        (
            PurgeBlocker::OpenPrivacyRequest { count: 1 },
            "privacy_request_open",
        ),
        (PurgeBlocker::LegalHold { count: 2 }, "plugin_legal_hold"),
        (
            PurgeBlocker::PendingExternalDeletion {
                store: "files".to_owned(),
                count: 3,
            },
            "plugin_external_deletion_pending",
        ),
        (
            PurgeBlocker::SafeguardsUnavailable,
            "plugin_purge_safeguards_unavailable",
        ),
    ] {
        *w.safeguards.blockers.lock().unwrap() = vec![blocker.clone()];
        let e = w
            .plugins
            .purge(&w.admin(), "meetings", "meetings")
            .await
            .unwrap_err();
        assert_eq!(e, PluginsError::PurgeBlocked(vec![blocker]));
        assert_eq!(e.module_code(), Some(code));
        assert_eq!(
            handler.calls.load(Ordering::SeqCst),
            0,
            "no deletion while blocked"
        );
        assert_eq!(w.state_of("meetings").await, "maintenance");
    }
    // Held data refuses; a delayed object deletion refuses, then allows once it cleared.
    w.safeguards.blockers.lock().unwrap().clear();
    w.plugins
        .purge(&w.admin(), "meetings", "meetings")
        .await
        .unwrap();
    assert_eq!(w.state_of("meetings").await, "purged");
    assert_eq!(handler.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_failed_check_writes_nothing() {
    let w = World::new().await;
    w.add_fixture_fixed().await;
    let _ = w.plugins.remove(&w.admin(), support::FIXTURE_FIXED).await;
    let _ = w.plugins.disable(&w.admin(), "analytics").await;
    assert!(w.audit_actions().await.is_empty());
}

// Installed manifests feed the lifecycle (PL3b D14) ------------------------------------------------

mod installed {
    use super::*;
    use support::market::{Fixture, Release};

    #[tokio::test]
    async fn an_installed_content_plugin_uses_its_stored_manifest_for_removal() {
        let w = World::new().await;
        let fx = Fixture::new();
        let theme = fx.release(Release::content("acme-theme", "1.0.0"));
        w.install_fixture(&theme).await;
        let view = w.plugins.get(&w.admin(), "acme-theme").await.unwrap();
        assert!(view.removable && !view.core);
        assert_eq!(view.marketplace, "fixture-market");
        assert_eq!(view.tier, "content");
        let removed = w.plugins.remove(&w.admin(), "acme-theme").await.unwrap();
        assert_eq!(removed.state, PluginState::Maintenance);
        assert_eq!(w.state_of("acme-theme").await, "maintenance");
    }

    #[tokio::test]
    async fn a_content_plugin_that_is_not_removable_in_its_manifest_is_refused() {
        let w = World::new().await;
        let fx = Fixture::new();
        let mut r = Release::content("acme-fixed", "1.0.0");
        r.removable = false;
        w.install_fixture(&fx.release(r)).await;
        assert_eq!(
            w.plugins
                .remove(&w.admin(), "acme-fixed")
                .await
                .unwrap_err(),
            PluginsError::NotRemovable
        );
    }

    #[tokio::test]
    async fn the_stored_requires_block_disabling_and_removing_the_dependency() {
        let w = World::new().await;
        let fx = Fixture::new();
        w.install_fixture(&fx.release(Release::content("acme-theme", "1.0.0")))
            .await;
        w.install_fixture(
            &fx.release(
                Release::content("acme-child", "1.0.0")
                    .repo("child")
                    .requires("acme-theme", "^1.0"),
            ),
        )
        .await;
        for service in [w.plugins.clone(), w.rebuilt()] {
            // The same answer from a service rebuilt from the database: nothing is in memory.
            assert_eq!(
                service.disable(&w.admin(), "acme-theme").await.unwrap_err(),
                PluginsError::RequiredBy(vec!["acme-child".to_owned()])
            );
            assert_eq!(
                service.remove(&w.admin(), "acme-theme").await.unwrap_err(),
                PluginsError::RequiredBy(vec!["acme-child".to_owned()])
            );
            let child = service.get(&w.admin(), "acme-child").await.unwrap();
            assert_eq!(child.requires, vec!["acme-theme".to_owned()]);
        }
        // Once the child is disabled the dependency may go, and enabling the child again needs
        // the dependency enabled.
        w.plugins.disable(&w.admin(), "acme-child").await.unwrap();
        w.plugins.disable(&w.admin(), "acme-theme").await.unwrap();
        assert_eq!(
            w.rebuilt()
                .enable(&w.admin(), "acme-child")
                .await
                .unwrap_err(),
            PluginsError::RequiresDisabled(vec!["acme-theme".to_owned()])
        );
    }

    #[tokio::test]
    async fn purging_a_content_plugin_deletes_its_directory_and_keeps_a_shared_one() {
        let w = World::new().await;
        let fx = Fixture::new();
        let mine = fx.release(Release::content("acme-theme", "1.0.0"));
        w.install_fixture(&mine).await;
        let dir = w.policy.store.path().join("by-hash").join(&mine.sha256);
        assert!(dir.is_dir());
        w.plugins.remove(&w.admin(), "acme-theme").await.unwrap();
        w.plugins
            .purge(&w.admin(), "acme-theme", "acme-theme")
            .await
            .unwrap();
        assert!(!dir.exists(), "the stored files are gone");
        assert_eq!(w.state_of("acme-theme").await, "purged");

        // A second plugin whose version records the same bytes keeps the directory.
        let other = fx.release(Release::content("acme-twin", "1.0.0").repo("twin"));
        w.install_fixture(&other).await;
        let shared = w.policy.store.path().join("by-hash").join(&other.sha256);
        sqlx::query(
            "INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version) \
             VALUES ('acme-sibling', 'fixture-market', 'content', 'skin', '1.0.0')",
        )
        .execute(w.test.admin())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO plugins.plugin_version (plugin_id, version, sha256) \
             VALUES ('acme-sibling', '1.0.0', $1)",
        )
        .bind(&other.sha256)
        .execute(w.test.admin())
        .await
        .unwrap();
        w.plugins.remove(&w.admin(), "acme-twin").await.unwrap();
        w.plugins
            .purge(&w.admin(), "acme-twin", "acme-twin")
            .await
            .unwrap();
        assert!(
            shared.is_dir(),
            "another plugin's version still uses these bytes"
        );
    }

    #[tokio::test]
    async fn a_native_plugin_without_a_handler_is_still_unsupported_for_purge() {
        let w = World::new().await;
        w.set_state("crm", PluginState::Maintenance).await;
        assert_eq!(
            w.plugins.purge(&w.admin(), "crm", "crm").await.unwrap_err(),
            PluginsError::PurgeUnsupported
        );
    }
}
