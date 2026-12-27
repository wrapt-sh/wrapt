//! The Tasks RegistrySource against real rows and graph consistency, without a service.

use futures_util::TryStreamExt;
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::{Ctx, principal::DataClass};
use wrapt_db::Tx;
use wrapt_graph::{Acl, EntityState, Graph, GraphRegistry, MismatchField, NewEntity};
use wrapt_tasks_api::PREFIX;
use wrapt_testkit::{TestDb, manual_clock};

async fn fixture() -> (TestDb, Graph, Ctx) {
    let test = TestDb::new().await.unwrap();
    let graph = Graph::new(
        GraphRegistry::builder()
            .module(wrapt_tasks::module_graph())
            .build()
            .unwrap(),
    );
    let cx = Ctx::system("tasks.source_test", manual_clock());
    graph.sync_registry(test.db(), &cx).await.unwrap();
    (test, graph, cx)
}

async fn insert(test: &TestDb, graph: &Graph, cx: &Ctx, acl: Acl) -> Uuid {
    let mut tx = Tx::begin(test.db(), wrapt_tasks::SCHEMA, cx).await.unwrap();
    let id = Uuid::now_v7();
    let key = graph
        .register_entity(
            &mut tx,
            NewEntity {
                id,
                prefix: PREFIX,
                title: "Fictional work".into(),
                chip_state: Some("todo".into()),
                acl: acl.clone(),
            },
        )
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO tasks.task (id, number, title, type_key, status, rank, origin_channel,
         visibility, acl_principals, data_class, created_at, updated_at, created_by, updated_by, created_via, updated_via, platform_project_id)
         VALUES ($1, $2, 'Fictional work', 'dev', 'todo', $3, 'api', $4, $5, $6, $7, $7, $8, $8, $9, $9,
         '01930000-0000-7000-8000-00000000de01')",
    ).bind(id).bind(i64::try_from(key.number()).unwrap()).bind(format!("a{}", key.number()))
        .bind(acl.visibility.as_str()).bind(acl.principals).bind(acl.data_class.map(DataClass::as_str))
        .bind(cx.now()).bind(cx.actor().user_id().as_uuid()).bind(serde_json::to_value(cx.actor()).unwrap())
        .execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    id
}

#[tokio::test]
async fn registered_rows_are_consistent_and_project_title_chip_acl_and_state() {
    let (test, graph, cx) = fixture().await;
    let acl = Acl {
        visibility: Visibility::Restricted,
        principals: vec![cx.actor().user_id().as_uuid()],
        data_class: Some(DataClass::CrmPii),
    };
    let id = insert(&test, &graph, &cx, acl.clone()).await;
    let source = wrapt_tasks::registry_source(test.db().clone());
    assert_eq!(source.module(), "tasks");
    let rows: Vec<_> = source.registry_rows(None).try_collect().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, id);
    assert_eq!(rows[0].title, "Fictional work");
    assert_eq!(rows[0].chip_state.as_deref(), Some("todo"));
    assert_eq!(rows[0].acl, acl);
    assert_eq!(rows[0].state, EntityState::Active);
    let report = graph
        .check_consistency(test.db(), &cx, std::slice::from_ref(&source))
        .await
        .unwrap();
    assert!(
        report.module("tasks").unwrap().is_consistent(),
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

    let mut tx = Tx::begin(test.db(), wrapt_tasks::SCHEMA, &cx)
        .await
        .unwrap();
    sqlx::query("UPDATE tasks.task SET archived_at = $2 WHERE id = $1")
        .bind(id)
        .bind(cx.now())
        .execute(&mut *tx)
        .await
        .unwrap();
    graph.archive(&mut tx, id).await.unwrap();
    tx.commit().await.unwrap();
    let rows: Vec<_> = source.registry_rows(None).try_collect().await.unwrap();
    assert_eq!(rows[0].state, EntityState::Archived);

    let mut tx = Tx::begin(test.db(), wrapt_tasks::SCHEMA, &cx)
        .await
        .unwrap();
    sqlx::query("UPDATE tasks.task SET deleted_at = $2 WHERE id = $1")
        .bind(id)
        .bind(cx.now())
        .execute(&mut *tx)
        .await
        .unwrap();
    graph.delete(&mut tx, id).await.unwrap();
    tx.commit().await.unwrap();
    let rows: Vec<_> = source.registry_rows(None).try_collect().await.unwrap();
    assert_eq!(
        rows[0].state,
        EntityState::Deleted,
        "trash wins over archive"
    );
    let report = graph
        .check_consistency(test.db(), &cx, &[source])
        .await
        .unwrap();
    assert!(
        report.module("tasks").unwrap().is_consistent(),
        "{report:?}"
    );
}

#[tokio::test]
async fn direct_row_changes_are_reported_as_registry_drift() {
    let (test, graph, cx) = fixture().await;
    let id = insert(&test, &graph, &cx, Acl::org()).await;
    sqlx::query("UPDATE tasks.task SET title = 'Changed fictional work', status = 'in_review', visibility = 'restricted', archived_at = now() WHERE id = $1")
        .bind(id).execute(test.admin()).await.unwrap();
    let report = graph
        .check_consistency(
            test.db(),
            &cx,
            &[wrapt_tasks::registry_source(test.db().clone())],
        )
        .await
        .unwrap();
    let module = report.module("tasks").unwrap();
    assert_eq!(module.mismatched.len(), 1);
    assert_eq!(module.mismatched[0].id, id);
    let fields = &module.mismatched[0].fields;
    for expected in [
        MismatchField::Title,
        MismatchField::Chip,
        MismatchField::Acl,
        MismatchField::State,
    ] {
        assert!(fields.contains(&expected), "{fields:?}");
    }
}
