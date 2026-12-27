//! The fixture's storage functions for the collection-query columns (ADR-0004 D16): every new
//! column round-trips, updates go through `finish_update`, archiving stamps `archived_at`.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_core::time::{Date, Timestamp};
use wrapt_core::{Version, VersionConflict};
use wrapt_db::{DbError, Tx};
use wrapt_fixture_widgets::{
    NewWidget, WidgetId, WidgetPatch, archive, get_by_id, get_by_number, insert, insert_full,
    update,
};
use wrapt_testkit::{TestDb, manual_clock, user_ctx};

fn v(n: i64) -> Version {
    Version::try_from(n).unwrap()
}

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

async fn begin(test: &TestDb) -> Tx {
    let cx = user_ctx(manual_clock());
    Tx::begin(test.db(), wrapt_fixture_widgets::SCHEMA, &cx)
        .await
        .unwrap()
}

fn full() -> NewWidget {
    NewWidget {
        title: "Calibrate gyroscope".into(),
        note: Some("Use the blue jig".into()),
        due_on: Some("2026-11-05".parse::<Date>().unwrap()),
        created_at: ts("2026-10-21T09:30:15.123456Z"),
        number: Some(12),
        status: "doing".into(),
        priority: Some(3),
        labels: vec!["hardware".into(), "q4".into()],
        assignee: Some(Uuid::from_u128(0xA11CE)),
        gadget_id: Some(Uuid::from_u128(0x6AD6E7)),
        visibility: "restricted".into(),
        acl_principals: vec![Uuid::from_u128(0xB0B), Uuid::from_u128(0xCA701)],
        data_class: Some("pii".into()),
    }
}

#[tokio::test]
async fn insert_full_round_trips_every_column() {
    let test = TestDb::new().await.unwrap();
    let mut tx = begin(&test).await;
    let new = full();
    let id = insert_full(&mut tx, new.clone()).await.unwrap();
    let row = get_by_id(&mut tx, id).await.unwrap();
    assert_eq!(row.id, id);
    assert_eq!(row.version, v(1));
    assert_eq!(row.title, new.title);
    assert_eq!(row.note, new.note);
    assert_eq!(row.due_on, new.due_on);
    assert_eq!(row.created_at, new.created_at);
    assert_eq!(row.number, Some(12));
    assert_eq!(row.status, "doing");
    assert_eq!(row.priority, Some(3));
    assert_eq!(row.labels, new.labels);
    assert_eq!(row.assignee, new.assignee);
    assert_eq!(row.gadget_id, new.gadget_id);
    assert_eq!(row.archived_at, None);
    assert_eq!(row.deleted_at, None);
    assert_eq!(row.visibility, "restricted");
    assert_eq!(row.acl_principals, new.acl_principals);
    assert_eq!(row.data_class.as_deref(), Some("pii"));
}

#[tokio::test]
async fn the_old_insert_keeps_its_defaults() {
    let test = TestDb::new().await.unwrap();
    let mut tx = begin(&test).await;
    let id = insert(&mut tx, "Plain", None, ts("2026-10-21T09:30:15Z"))
        .await
        .unwrap();
    let row = get_by_id(&mut tx, id).await.unwrap();
    assert_eq!(row.number, None);
    assert_eq!(row.status, "todo");
    assert_eq!(row.priority, None);
    assert!(row.labels.is_empty());
    assert_eq!(row.assignee, None);
    assert_eq!(row.gadget_id, None);
    assert_eq!(row.visibility, "org");
    assert!(row.acl_principals.is_empty());
    assert_eq!(row.data_class, None);
}

#[tokio::test]
async fn get_by_number_finds_the_widget_and_numbers_are_unique() {
    let test = TestDb::new().await.unwrap();
    let mut tx = begin(&test).await;
    let id = insert_full(&mut tx, full()).await.unwrap();
    assert_eq!(get_by_number(&mut tx, 12).await.unwrap().id, id);
    assert!(matches!(
        get_by_number(&mut tx, 13).await,
        Err(DbError::NotFound)
    ));
    let duplicate = insert_full(&mut tx, full()).await.unwrap_err();
    assert!(
        matches!(duplicate, DbError::Conflict { .. }),
        "{duplicate:?}"
    );
}

#[tokio::test]
async fn the_check_constraints_reject_unknown_status_and_visibility() {
    let test = TestDb::new().await.unwrap();
    let mut tx = begin(&test).await;
    let bad = NewWidget {
        status: "blocked".into(),
        ..full()
    };
    assert!(insert_full(&mut tx, bad).await.is_err());
    let mut tx = begin(&test).await;
    let bad = NewWidget {
        visibility: "secret".into(),
        ..full()
    };
    assert!(insert_full(&mut tx, bad).await.is_err());
}

#[tokio::test]
async fn update_patches_fields_bumps_the_version_and_checks_expected() {
    let test = TestDb::new().await.unwrap();
    let mut tx = begin(&test).await;
    let id = insert_full(&mut tx, full()).await.unwrap();

    let patch = WidgetPatch {
        title: Some("Calibrate gyroscope v2".into()),
        note: Some(None),
        due_on: Some(None),
        status: Some("done".into()),
        priority: Some(Some(1)),
        labels: Some(vec!["done".into()]),
        assignee: Some(None),
        gadget_id: Some(None),
        visibility: Some("org".into()),
        acl_principals: Some(vec![]),
        data_class: Some(None),
    };
    assert_eq!(update(&mut tx, id, Some(v(1)), patch).await.unwrap(), v(2));
    let row = get_by_id(&mut tx, id).await.unwrap();
    assert_eq!(row.version, v(2));
    assert_eq!(row.title, "Calibrate gyroscope v2");
    assert_eq!(row.note, None);
    assert_eq!(row.due_on, None);
    assert_eq!(row.status, "done");
    assert_eq!(row.priority, Some(1));
    assert_eq!(row.labels, ["done"]);
    assert_eq!(row.assignee, None);
    assert_eq!(row.gadget_id, None);
    assert_eq!(row.visibility, "org");
    assert!(row.acl_principals.is_empty());
    assert_eq!(row.data_class, None);
    assert_eq!(row.number, Some(12), "untouched columns stay");

    // An empty patch changes nothing but still bumps the version.
    assert_eq!(
        update(&mut tx, id, None, WidgetPatch::default())
            .await
            .unwrap(),
        v(3)
    );
    assert_eq!(
        get_by_id(&mut tx, id).await.unwrap().title,
        "Calibrate gyroscope v2"
    );

    let stale = update(&mut tx, id, Some(v(1)), WidgetPatch::default())
        .await
        .unwrap_err();
    assert!(
        matches!(&stale, DbError::VersionConflict(VersionConflict { expected, actual })
            if (expected, actual) == (&v(1), &v(3))),
        "{stale:?}"
    );
    assert!(matches!(
        update(&mut tx, WidgetId::new(), None, WidgetPatch::default()).await,
        Err(DbError::NotFound)
    ));
}

#[tokio::test]
async fn archive_stamps_archived_at_once_and_checks_the_version() {
    let test = TestDb::new().await.unwrap();
    let mut tx = begin(&test).await;
    let id = insert_full(&mut tx, full()).await.unwrap();
    assert_eq!(archive(&mut tx, id, Some(v(1))).await.unwrap(), v(2));
    let row = get_by_id(&mut tx, id).await.unwrap();
    assert!(row.archived_at.is_some());
    assert_eq!(row.deleted_at, None);
    assert!(matches!(
        archive(&mut tx, id, Some(v(1))).await,
        Err(DbError::VersionConflict(_))
    ));
    assert!(matches!(
        archive(&mut tx, WidgetId::new(), None).await,
        Err(DbError::NotFound)
    ));
}
