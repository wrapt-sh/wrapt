//! The Meetings RegistrySource and the meeting-creating repo function, against real rows and
//! graph consistency, without a service.

use futures_util::TryStreamExt;
use wrapt_authz::Visibility;
use wrapt_core::{Ctx, principal::DataClass};
use wrapt_db::Tx;
use wrapt_graph::{Acl, EntityState, Graph, GraphRegistry, MismatchField};
use wrapt_meetings::{CreatedFrom, NewMeeting, create_meeting};
use wrapt_testkit::{TestDb, manual_clock};

async fn fixture() -> (TestDb, Graph, Ctx) {
    let test = TestDb::new().await.unwrap();
    let graph = Graph::new(
        GraphRegistry::builder()
            .module(wrapt_meetings::module_graph())
            .build()
            .unwrap(),
    );
    let cx = Ctx::system("meetings.source_test", manual_clock());
    graph.sync_registry(test.db(), &cx).await.unwrap();
    (test, graph, cx)
}

async fn insert(test: &TestDb, graph: &Graph, cx: &Ctx, event: Option<&str>, acl: Acl) -> String {
    let mut tx = Tx::begin(test.db(), wrapt_meetings::SCHEMA, cx)
        .await
        .unwrap();
    let (_, key) = create_meeting(
        graph,
        &mut tx,
        cx,
        NewMeeting {
            title: "Fictional growth sync".into(),
            created_from: CreatedFrom::Granola,
            source_event_id: event.map(str::to_owned),
            acl,
            project_id: None,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    key.to_string()
}

#[tokio::test]
async fn a_meeting_registers_m1_with_title_chip_and_acl() {
    let (test, graph, cx) = fixture().await;
    let acl = Acl {
        visibility: Visibility::Restricted,
        principals: vec![cx.actor().user_id().as_uuid()],
        data_class: Some(DataClass::RecordingsPrivate),
    };
    let key = insert(&test, &graph, &cx, Some("evt-1"), acl.clone()).await;
    assert_eq!(key, "M-1");
    let source = wrapt_meetings::registry_source(test.db().clone());
    assert_eq!(source.module(), "meetings");
    let rows: Vec<_> = source.registry_rows(None).try_collect().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title, "Fictional growth sync");
    assert_eq!(rows[0].chip_state.as_deref(), Some("awaiting_notes"));
    assert_eq!(rows[0].acl, acl);
    assert_eq!(rows[0].state, EntityState::Active);
    let report = graph
        .check_consistency(test.db(), &cx, std::slice::from_ref(&source))
        .await
        .unwrap();
    assert!(
        report.module("meetings").unwrap().is_consistent(),
        "{report:?}"
    );
    assert!(
        source
            .registry_rows(Some("2099-01-01T00:00:00Z".parse().unwrap()))
            .try_collect::<Vec<_>>()
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn the_key_and_the_row_commit_together_and_roll_back_together() {
    let (test, graph, cx) = fixture().await;
    let mut tx = Tx::begin(test.db(), wrapt_meetings::SCHEMA, &cx)
        .await
        .unwrap();
    create_meeting(
        &graph,
        &mut tx,
        &cx,
        NewMeeting {
            title: "Rolled back".into(),
            created_from: CreatedFrom::Granola,
            source_event_id: None,
            acl: Acl::org(),
            project_id: None,
        },
    )
    .await
    .unwrap();
    tx.rollback().await.unwrap();
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM meetings.meeting")
        .fetch_one(test.admin())
        .await
        .unwrap();
    let entities: i64 =
        sqlx::query_scalar("SELECT count(*) FROM graph.entity WHERE module = 'meetings'")
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert_eq!((rows, entities), (0, 0));
}

#[tokio::test]
async fn a_merged_meeting_is_archived_and_drift_is_reported() {
    let (test, graph, cx) = fixture().await;
    insert(&test, &graph, &cx, Some("evt-1"), Acl::org()).await;
    insert(&test, &graph, &cx, Some("evt-2"), Acl::org()).await;
    sqlx::query("UPDATE meetings.meeting SET merged_into = (SELECT id FROM meetings.meeting WHERE number = 1) WHERE number = 2")
        .execute(test.admin()).await.unwrap();
    let source = wrapt_meetings::registry_source(test.db().clone());
    let rows: Vec<_> = source.registry_rows(None).try_collect().await.unwrap();
    assert_eq!(rows[1].state, EntityState::Archived);
    assert_eq!(rows[1].chip_state.as_deref(), Some("merged"));
    // A direct row change that the graph did not see is registry drift.
    sqlx::query(
        "UPDATE meetings.meeting SET title = 'Changed', visibility = 'restricted' WHERE number = 1",
    )
    .execute(test.admin())
    .await
    .unwrap();
    let report = graph
        .check_consistency(test.db(), &cx, &[source])
        .await
        .unwrap();
    let module = report.module("meetings").unwrap();
    let first = module
        .mismatched
        .iter()
        .find(|m| m.fields.contains(&MismatchField::Title))
        .unwrap();
    assert!(first.fields.contains(&MismatchField::Acl));
}
