//! Analytics as a removable plugin over a real ClickHouse and object store (PL7 Analytics plan
//! T1, the cases that need the warehouse and the archive buckets): the A/B C15 handler finds,
//! exports and erases exposures through the privileged identity path in `disabled`,
//! `maintenance` and after a purge (nothing left, Blocker B2); a purge empties the `PURGE_TABLES`
//! of ClickHouse, keeps `consent_records` and `erased_subjects`, drops an orphan
//! `events_compact_<week>` staging table (M3), empties the raw and PII archive buckets, replays an
//! archive-only consent batch into `consent_records` before it deletes the object (B3) and
//! fails, keeping the object, when replay cannot complete; a second purge is a no-op.
//! Needs `WRAPT_TEST_DATABASE_URL`, `WRAPT_TEST_CLICKHOUSE_*` and `WRAPT_TEST_S3_*`
//! (the tests skip without them, and fail under `CI`), like `analytics_reconciler.rs`.
//!
//! Written before the implementation: `plugins.purge("analytics")` answers
//! `plugin_purge_unsupported` today. Fictional data only (`.example` namespaces).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use support::analytics_world::{self, Parts, World, at, consent, event};
use support::{MAYA, TestApp, session_cx};
use uuid::Uuid;
use wrapt_analytics_ingest::archive::{self, Stream};
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_plugins_api::{PluginState, PluginsError, PluginsService};
use wrapt_privacy_api::{
    EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};

const PLUGIN: &str = "analytics";
const NS: &str = "acme.example";
/// 2026-10-01T00:00:00Z.
const BASE: i64 = 1_790_812_800_000;

fn admin(t: &TestApp) -> Ctx {
    session_cx(t, MAYA, Role::Admin, 0)
}

async fn force_state(t: &TestApp, state: PluginState) {
    sqlx::query("UPDATE plugins.plugin SET state = $1 WHERE id = 'analytics'")
        .bind(state.as_str())
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app
        .platform
        .plugin_gate
        .refresh(&t.app.platform.plugins)
        .await
        .unwrap();
}

async fn purge(t: &TestApp) -> Result<wrapt_plugins_api::PluginView, PluginsError> {
    force_state(t, PluginState::Maintenance).await;
    t.app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
}

async fn purge_ok(t: &TestApp) {
    let view = purge(t)
        .await
        .unwrap_or_else(|e| panic!("the purge failed: {e:?}"));
    assert_eq!(view.state, PluginState::Purged);
}

fn dbs(w: &World) -> (String, String) {
    (
        w.db.clone(),
        w.handle.databases().get("experiments").unwrap().to_owned(),
    )
}

async fn expose(w: &World, key: &str, unit_type: &str, unit: &str, ts_ms: i64) {
    let (a, _) = dbs(w);
    w.handle
        .execute(&format!(
            "INSERT INTO `{a}`.experiment_exposures (namespace, property_id, experiment_key, \
             phase, variation_key, unit_type, unit_id, timestamp, uuid, environment, is_internal) \
             VALUES ('{NS}', 7, '{key}', 1, 'B', '{unit_type}', '{unit}', \
             fromUnixTimestamp64Milli({ts_ms}, 'UTC'), generateUUIDv4(), 'production', 0)"
        ))
        .await
        .unwrap();
}

async fn units(w: &World) -> Vec<String> {
    let (_, x) = dbs(w);
    w.handle
        .client()
        .query_raw(&format!(
            "SELECT concat(experiment_key, '|', unit_type, '|', unit_id) \
             FROM `{x}`.exposures_first GROUP BY experiment_key, unit_type, unit_id ORDER BY 1"
        ))
        .fetch_all::<String>()
        .await
        .unwrap()
}

fn pcx(w: &World) -> PrivacyCtx {
    PrivacyCtx::system(
        "ab",
        w.t.app.platform.clock.clone(),
        LegalHolds::empty(),
        Some(Uuid::now_v7()),
    )
}

fn visitor(id: &str) -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Visitor);
    s.visitor_ids.push(id.into());
    s
}

fn user(id: Uuid) -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids.push(id);
    s
}

#[tokio::test]
async fn ab_privacy_find_export_and_erase_work_in_every_state_and_leave_nothing_after_a_purge() {
    let Some(w) = analytics_world::world_with_files("analytics_plugin_ab_privacy").await else {
        return;
    };
    let t = &w.t;
    let ada = Uuid::from_u128(0x0190_b0a1_0000_7000_8000_0000_0000_00a1);
    let bob = Uuid::from_u128(0x0190_b0a1_0000_7000_8000_0000_0000_00b2);
    expose(&w, "AB-1", "visitor", "v-1", BASE + 1_000).await;
    expose(&w, "AB-1", "visitor", "v-2", BASE + 2_000).await;
    expose(&w, "AB-1", "user", &ada.to_string(), BASE + 3_000).await;
    expose(&w, "AB-2", "user", &bob.to_string(), BASE + 4_000).await;
    assert_eq!(units(&w).await.len(), 4);
    let handler = wrapt_app::ab_privacy(&t.app.platform);

    // `disabled`: find and export through the expander (a user id) and erase a visitor.
    force_state(t, PluginState::Disabled).await;
    let found = handler.find(&pcx(&w), &user(ada)).await.unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    let bundle = handler.export(&pcx(&w), &user(ada)).await.unwrap();
    assert_eq!(bundle.sections[0].rows.len(), 1);
    handler
        .erase(&pcx(&w), &visitor("v-1"), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(units(&w).await.len(), 3);

    // `maintenance`: the same, through the privileged path, not behind the plugin gate.
    force_state(t, PluginState::Maintenance).await;
    handler
        .erase(&pcx(&w), &user(ada), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(units(&w).await.len(), 2);

    // After the purge the exposures are gone with the rest and the handler still answers.
    purge_ok(t).await;
    assert!(units(&w).await.is_empty(), "no retained exposure");
    assert!(handler.find(&pcx(&w), &user(bob)).await.unwrap().is_empty());
    assert!(
        handler
            .find(&pcx(&w), &visitor("v-2"))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(handler.export(&pcx(&w), &user(bob)).await.is_ok());
    handler
        .erase(&pcx(&w), &user(bob), EraseMode::Delete)
        .await
        .expect("erasure stays available in a purged plugin");
}

#[tokio::test]
async fn a_purge_empties_clickhouse_keeps_the_consent_ledger_and_is_idempotent() {
    let Some(w) = analytics_world::world_with_files("analytics_plugin_ch_purge").await else {
        return;
    };
    let t = &w.t;
    w.ch_events(&[event(1, 7, 1, "2026-10-27T09:00:00Z", 1)])
        .await;
    w.ch_consent(&[consent(2, 7, 1, "2026-10-27T09:00:00Z", 1)])
        .await;
    expose(&w, "AB-1", "visitor", "v-9", BASE + 1_000).await;
    assert_eq!(w.event_rows().await, 1);

    purge_ok(t).await;
    assert_eq!(w.event_rows().await, 0, "events truncated");
    assert!(units(&w).await.is_empty(), "exposures truncated");
    assert_eq!(
        w.consent_rows().await,
        1,
        "the consent ledger is kept (ADR-0019)"
    );
    // Idempotent: again from maintenance, nothing to do and the same final state.
    purge_ok(t).await;
    assert_eq!(w.consent_rows().await, 1);
    assert_eq!(w.event_rows().await, 0);
}

#[tokio::test]
async fn an_orphan_compaction_staging_table_is_dropped_and_caught_by_the_final_check() {
    let Some(w) = analytics_world::world_with_files("analytics_plugin_compaction").await else {
        return;
    };
    let t = &w.t;
    let a = w.db.clone();
    w.handle
        .execute(&format!(
            "CREATE TABLE `{a}`.`events_compact_20260831` AS `{a}`.events"
        ))
        .await
        .unwrap();
    w.ch_events(&[event(1, 7, 1, "2026-08-31T09:00:00Z", 1)])
        .await;
    w.handle
        .execute(&format!(
            "INSERT INTO `{a}`.`events_compact_20260831` SELECT * FROM `{a}`.events"
        ))
        .await
        .unwrap();
    let staged = |w: &World| {
        let a = w.db.clone();
        let h = w.handle.clone();
        async move {
            h.client()
                .query_raw(&format!(
                    "SELECT count() FROM system.tables WHERE database = '{a}' \
                     AND name LIKE 'events_compact_%'"
                ))
                .fetch_one::<u64>()
                .await
                .unwrap()
        }
    };
    assert_eq!(staged(&w).await, 1);
    purge_ok(t).await;
    assert_eq!(staged(&w).await, 0, "the staging table is dropped");
    // The read-contract view and the data tables stay.
    assert!(
        w.ch_u64("SELECT count() FROM system.tables WHERE database = '{db}' AND name = 'events'")
            .await
            >= 1
    );
}

#[tokio::test]
async fn the_archive_buckets_are_emptied_and_an_archive_only_consent_batch_is_replayed_first() {
    let Some(w) = analytics_world::world_with_files("analytics_plugin_archive").await else {
        return;
    };
    let t = &w.t;
    // A batch whose consent record exists only in the raw archive (no ClickHouse row yet).
    let parts = Parts {
        events: vec![],
        consent: vec![consent(5, 7, 5, "2026-10-27T09:00:00Z", 5)],
        pii: vec![],
    };
    let _entry = w
        .batch(&analytics_world::pod(1), "2026-10-27T09:01:00Z", 5, &parts)
        .await;
    assert_eq!(w.consent_rows().await, 0, "archive-only");
    assert!(!w.store.list_keys(&w.raw, "").await.unwrap().is_empty());

    purge_ok(t).await;
    assert_eq!(
        w.consent_rows().await,
        1,
        "the consent was replayed into consent_records before the object was deleted"
    );
    assert!(
        w.store.list_keys(&w.raw, "").await.unwrap().is_empty(),
        "raw bucket empty"
    );
    assert!(
        w.store.list_keys(&w.pii, "").await.unwrap().is_empty(),
        "pii bucket empty"
    );
}

#[tokio::test]
async fn a_purge_fails_and_keeps_the_object_when_the_consent_replay_cannot_complete() {
    let Some(w) = analytics_world::world_with_files("analytics_plugin_archive_fail").await else {
        return;
    };
    let t = &w.t;
    let key = archive::object_key(
        Stream::Events,
        at("2026-10-27T09:01:00Z").as_jiff(),
        &analytics_world::pod(1),
        analytics_world::uuid(9),
    );
    // An object the replay cannot decode: the consent evidence in it cannot be proven safe.
    w.put(&w.raw, &key, b"not an archive object".to_vec()).await;
    let err = purge(t).await.unwrap_err();
    assert!(matches!(err, PluginsError::PurgeFailed), "{err:?}");
    assert!(
        w.store.list_keys(&w.raw, "").await.unwrap().contains(&key),
        "nothing was deleted"
    );
    let state: String =
        sqlx::query_scalar("SELECT state FROM plugins.plugin WHERE id = 'analytics'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(state, "maintenance");
}
