//! The Revenue Inbox through the composed application (DT7c J3): a Stripe sync failure reaches the
//! org admins that hold `dc:revenue` (and nobody else) through the shell's real Inbox, once, and a
//! resumed source ends it. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{MAYA, TOM, build_on, config, grant_platform_roles, session_cx, sync_jobs};
use uuid::Uuid;
use wrapt_core::principal::{DataClass, Role};
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_identity::GrantTarget;
use wrapt_testkit::TestDb;

async fn emit(
    t: &support::TestApp,
    event_type: &str,
    key: &str,
    id: Uuid,
    payload: serde_json::Value,
) {
    let cx = wrapt_core::Ctx::system("revenue.inbox.tests", t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(&t.app.platform.db, wrapt_revenue::SCHEMA, &cx)
        .await
        .unwrap();
    let draft = EventDraft::new(
        event_type,
        Subject {
            reference: Ref::External(
                ExternalRef::new("revenue", &format!("source-{key}")).unwrap(),
            ),
            id,
            version: None,
        },
        &payload,
        AclSnapshot::org().with_classes(wrapt_core::principal::DataClassSet::from_iter([
            DataClass::Revenue,
        ])),
    )
    .unwrap();
    t.app.platform.events.emit(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
    wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
        .await
        .unwrap();
}

async fn open_items(t: &support::TestApp) -> Vec<(Uuid, String, String)> {
    sqlx::query_as(
        "SELECT recipient_id, title, state FROM shell.inbox_item WHERE type_id = 'revenue.sync_failed' ORDER BY recipient_id",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap()
    .into_iter()
    .collect()
}

#[tokio::test]
async fn sync_failures_reach_only_revenue_admins_and_end_when_the_source_resumes() {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, &[]);
    let t = build_on(test, cfg, wrapt_app::ProcessRole::Server, vec![]).await;
    sync_jobs(&t).await;
    support::load_fixture_people(&t).await;
    // Maya is an admin with the class; Tom has the class but is a member.
    let admin = session_cx(&t, MAYA, Role::Admin, 60);
    for user in [MAYA, TOM] {
        t.app
            .platform
            .identity
            .grant_data_class(
                &admin,
                GrantTarget::User(user),
                DataClass::Revenue,
                "fixture",
                None,
            )
            .await
            .unwrap();
    }
    let source = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency, reporting_timezone, project_id)
         VALUES ($1, 'toucan', 'Toucan billing', $2, 'acct_DT7cInbox', '2026-01-28', 'usd', 'UTC', '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(source)
    .bind(Uuid::now_v7())
    .execute(t.test.admin())
    .await
    .unwrap();

    let failed = serde_json::json!({
        "source_id": source, "key": "toucan", "kind": "credentials",
        "consecutive_failures": 1, "since": "2026-10-20T13:00:00Z"
    });
    emit(&t, "revenue.sync.failed", "toucan", source, failed.clone()).await;
    emit(&t, "revenue.sync.failed", "toucan", source, failed).await;
    let items = open_items(&t).await;
    assert_eq!(items.len(), 1, "one item for the one admin: {items:?}");
    assert_eq!(items[0].0, MAYA.as_uuid());
    assert!(items[0].1.contains("Toucan billing"), "{}", items[0].1);
    assert_eq!(items[0].2, "open");

    emit(
        &t,
        "revenue.source.resumed",
        "toucan",
        source,
        serde_json::json!({"source_id": source, "key": "toucan"}),
    )
    .await;
    let items = open_items(&t).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].2, "resolved", "{items:?}");
}
