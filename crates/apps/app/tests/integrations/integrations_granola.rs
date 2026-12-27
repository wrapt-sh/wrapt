//! The Granola connector through the composed app and the fake Granola API on loopback (CC1 G4,
//! ADR-0047): startup ensure, backfill, the poll, `GranolaNotes` and the catalog.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;

use serde_json::Value;
use sqlx::Row;
use support::integrations::{Api, borrowed, master_key};
use support::{TOM, session_cx};
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_core::time::Clock;
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::granola::GranolaNoteRead;
use wrapt_integrations_granola::fake::{FakeGranola, Fixtures, ids};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const SYNCED: &str = "integrations.granola_note.synced";
const CATALOG: &str = "/api/v1/integrations/catalog";

/// The summarised fixture notes of the Wrapt folder (subfolder included) inside the window.
fn harness_notes() -> BTreeSet<String> {
    [
        ids::WEEKLY_1,
        ids::WEEKLY_2,
        ids::NORTHWIND_1,
        ids::NORTHWIND_2,
        ids::PRIVATE_FIELDS_NOTE,
        ids::CONTOSO_1,
        ids::CONTOSO_DEMO_A,
        ids::CONTOSO_DEMO_B,
        ids::LONG_NOTE,
        ids::ADHOC_NOTE,
        ids::IOS_NOTE,
        ids::LATE_20,
        ids::LATE_40,
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

fn settings(fake: &FakeGranola, key: &str) -> Vec<(String, String)> {
    let pair = |k: &str, v: &str| (k.to_owned(), v.to_owned());
    vec![
        pair("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", key),
        pair(
            "WRAPT__INTEGRATIONS__GRANOLA__BASE_URL",
            fake.base_url().as_str(),
        ),
        pair("WRAPT__INTEGRATIONS__GRANOLA__API_KEY", &fake.api_key()),
        pair("WRAPT__INTEGRATIONS__GRANOLA__FOLDER_ID", ids::WRAPT_FOLDER),
    ]
}

/// The app on the fake's time, with the startup ensure run (it enqueues the backfill).
async fn configured(fake: &FakeGranola) -> Api {
    let api = Api::new(&borrowed(&settings(fake, &master_key()))).await;
    api.t.clock.set(fake.now());
    ensure(api).await
}

/// As [`configured`] on the app's own clock (the signed-in sessions stay valid for HTTP calls).
async fn configured_on_app_clock(fake: &FakeGranola) -> Api {
    ensure(Api::new(&borrowed(&settings(fake, &master_key()))).await).await
}

async fn ensure(api: Api) -> Api {
    let svc = &api.t.app.platform.integrations;
    svc.ensure_configured(&svc.system_cx()).await.unwrap();
    api
}

async fn drain(api: &Api) {
    drain_until_idle(
        &api.t.app.jobs,
        api.t.test.db(),
        DrainOptions::new().with_clock(api.t.clock.clone()),
    )
    .await
    .unwrap();
}

/// `(note_id, payload, acl)` of the synced events, oldest first.
async fn synced(api: &Api) -> Vec<(String, Value, Value)> {
    sqlx::query("SELECT payload, acl FROM events.outbox WHERE type = $1 ORDER BY id")
        .bind(SYNCED)
        .fetch_all(api.t.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| {
            let payload: Value = r.get("payload");
            (
                payload["note_id"].as_str().unwrap().to_owned(),
                payload,
                r.get("acl"),
            )
        })
        .collect()
}

#[tokio::test]
async fn configured_granola_connection_backfills_and_emits_events() {
    let fake = FakeGranola::start(Fixtures::load_default()).await;
    let api = Box::pin(configured(&fake)).await;
    let status: String =
        sqlx::query_scalar("SELECT status FROM integrations.connection WHERE provider = 'granola'")
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(status, "active");

    drain(&api).await;
    let events = synced(&api).await;
    let ids: BTreeSet<String> = events.iter().map(|(id, ..)| id.clone()).collect();
    assert_eq!(ids, harness_notes());
    assert_eq!(events.len(), ids.len(), "exactly one event per note");
    assert!(!ids.contains(self::ids::RESTRICTED_NOTE));
    for (_, payload, acl) in &events {
        assert_eq!(acl["visibility"], "org", "{acl}");
        let mut fields: Vec<&str> = payload
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        fields.sort_unstable();
        assert_eq!(
            fields,
            [
                "connection_id",
                "created_at",
                "deleted_at",
                "note_id",
                "updated_at"
            ]
        );
    }
}

#[tokio::test]
async fn poll_schedule_picks_up_a_new_note() {
    let fake = FakeGranola::start(Fixtures::load_default()).await;
    let api = Box::pin(configured(&fake)).await;
    drain(&api).await;
    let before = synced(&api).await.len();

    // Two minutes pass: the poll interval has elapsed. Granola gets a new note and an edit.
    let later = jiff::SignedDuration::from_secs(180);
    api.t.clock.advance(later);
    fake.set_now(Clock::now(&*api.t.clock));
    let mut fresh = fake.wire_note(ids::WEEKLY_2).unwrap();
    fresh["id"] = Value::String("not_polledadd00001".to_owned());
    fresh["created_at"] = Value::String(fake.now().to_string());
    fresh["updated_at"] = Value::String(fake.now().to_string());
    fake.add_note(fresh);
    fake.edit(ids::WEEKLY_1, fake.now());

    api.t.app.platform.integrations.run_poll().await.unwrap();
    drain(&api).await;
    let events = synced(&api).await;
    let new: Vec<&str> = events[before..]
        .iter()
        .map(|(id, ..)| id.as_str())
        .collect();
    assert_eq!(
        new.iter().copied().collect::<BTreeSet<_>>(),
        BTreeSet::from(["not_polledadd00001", ids::WEEKLY_1]),
        "{new:?}"
    );
    assert_eq!(new.len(), 2);
}

#[tokio::test]
async fn granola_notes_reads_full_note_as_system() {
    let fake = FakeGranola::start(Fixtures::load_default()).await;
    let api = Box::pin(configured(&fake)).await;
    let notes = api.t.app.platform.granola_notes();
    let system = Ctx::system("test", api.t.clock.clone());
    match notes.note(&system, ids::NORTHWIND_1).await.unwrap() {
        GranolaNoteRead::Found(note) => {
            assert_eq!(note.id, ids::NORTHWIND_1);
            assert!(!note.transcript.is_empty());
        }
        other => panic!("expected the note, got {other:?}"),
    }
    assert_eq!(
        notes.note(&system, ids::RESTRICTED_NOTE).await.unwrap(),
        GranolaNoteRead::NotFound
    );
    // A member is not the system.
    let member = session_cx(&api.t, TOM, Role::Member, 0);
    assert!(matches!(
        notes.note(&member, ids::NORTHWIND_1).await,
        Err(IntegrationsError::Forbidden)
    ));
}

#[tokio::test]
async fn granola_notes_not_configured_without_connection() {
    let api = Api::new(&[]).await;
    let system = Ctx::system("test", api.t.clock.clone());
    assert_eq!(
        api.t
            .app
            .platform
            .granola_notes()
            .note(&system, ids::NORTHWIND_1)
            .await
            .unwrap(),
        GranolaNoteRead::NotConfigured
    );
}

#[tokio::test]
async fn catalog_lists_granola() {
    let fake = FakeGranola::start(Fixtures::load_default()).await;
    let api = configured_on_app_clock(&fake).await;
    let catalog = api
        .check(Some(&api.maya), "GET", CATALOG, CATALOG, None, 200)
        .await;
    let entry = catalog
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "granola")
        .unwrap_or_else(|| panic!("no granola in {catalog}"));
    assert_eq!(entry["configured"], true);
    assert_eq!(
        entry["streams"],
        serde_json::json!(["granola_note", "granola_note_changes"])
    );

    // Without the section the connector is listed and configured all the same: an admin connects
    // with the workspace key as the connection's secret, and the base URL has a default.
    let key = master_key();
    let bare = Api::new(&[("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", key.as_str())]).await;
    let catalog = bare
        .check(Some(&bare.maya), "GET", CATALOG, CATALOG, None, 200)
        .await;
    let entry = catalog
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "granola")
        .unwrap();
    assert_eq!(entry["configured"], true);
}
