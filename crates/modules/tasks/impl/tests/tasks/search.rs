//! Tasks search documents, ACLs, lifecycle and keyset backfill.
use crate::support::{Fx, create, member, user};
use uuid::Uuid;
use wrapt_core::{Ctx, principal::DataClass};
use wrapt_search_api::{Part, Visibility};
use wrapt_tasks_api::{Priority, TaskVisibility};

#[tokio::test]
async fn provider_declares_all_task_events_and_no_relation_events() {
    let fx = Fx::new().await;
    let p = wrapt_tasks::search_provider(fx.test.db().clone());
    assert_eq!(p.module(), "tasks");
    assert_eq!(p.kinds(), ["task"]);
    assert_eq!(p.prefixes(), ["T"]);
    let events = wrapt_tasks::module_events();
    let expected: Vec<_> = events
        .events
        .iter()
        .filter(|e| e.event_type.starts_with("tasks.task."))
        .map(|e| &*e.event_type)
        .collect();
    assert_eq!(p.triggers(), expected);
}

#[tokio::test]
async fn main_document_copies_fields_acl_affinity_and_truncates_on_a_character_boundary() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = create("Fictional search document");
    input.description_md = Some(format!("{}🦀tail", "a".repeat(16 * 1024 - 1)));
    input.priority = Some(Priority::High);
    input.assignee_id = Some(user(2));
    input.visibility = Some(TaskVisibility::Restricted);
    input.principals = vec![user(2).as_uuid()];
    let task = fx.service.create(&cx, input).await.unwrap();
    sqlx::query("UPDATE tasks.task SET data_class='crm.pii' WHERE id=$1")
        .bind(task.id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let system = Ctx::system("tasks.search.tests", fx.clock.clone());
    let docs = wrapt_tasks::search_provider(fx.test.db().clone())
        .documents(&system, task.id.as_uuid())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(docs.reference.to_string(), task.key);
    assert_eq!(docs.kind, "task");
    assert_eq!(docs.source_version, task.version.get());
    assert_eq!(docs.updated_at, task.updated_at);
    assert_eq!(docs.docs.len(), 1);
    let doc = &docs.docs[0];
    assert_eq!(doc.part, Part::Main);
    assert_eq!(doc.title, task.title);
    assert_eq!(doc.body, "a".repeat(16 * 1024 - 1));
    assert_eq!(doc.keywords, [task.key]);
    assert_eq!(doc.facets["type"], "dev");
    assert_eq!(doc.facets["status"], "todo");
    assert_eq!(doc.facets["priority"], "high");
    assert_eq!(doc.affinity, [user(1).as_uuid(), user(2).as_uuid()]);
    assert_eq!(doc.acl.visibility, Visibility::Restricted);
    assert_eq!(doc.acl.principals, task.principals);
    assert_eq!(doc.acl.data_classes, [DataClass::CrmPii]);
    assert!(doc.anchor.is_none() && doc.subtitle.is_none());
}

#[tokio::test]
async fn deleted_archived_and_unknown_are_absent_and_unarchive_indexes_again_even_when_disabled() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx
        .service
        .create(&cx, create("Fictional lifecycle"))
        .await
        .unwrap();
    let p = wrapt_tasks::search_provider(fx.test.db().clone());
    assert!(p.documents(&cx, Uuid::now_v7()).await.unwrap().is_none());
    fx.service.archive(&cx, &task.key, None).await.unwrap();
    assert!(p.documents(&cx, task.id.as_uuid()).await.unwrap().is_none());
    let live = fx.service.unarchive(&cx, &task.key, None).await.unwrap();
    fx.gate(false).await;
    assert_eq!(
        p.documents(&cx, task.id.as_uuid())
            .await
            .unwrap()
            .unwrap()
            .source_version,
        live.version.get()
    );
    fx.gate(true).await;
    fx.service.delete(&cx, &task.key, None).await.unwrap();
    assert!(p.documents(&cx, task.id.as_uuid()).await.unwrap().is_none());
}

#[tokio::test]
async fn list_ids_pages_only_live_unarchived_tasks_and_refuses_another_kind() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut ids = Vec::new();
    for n in 0..6 {
        ids.push(
            fx.service
                .create(&cx, create(&format!("Fictional page {n}")))
                .await
                .unwrap()
                .id
                .as_uuid(),
        );
    }
    fx.service.archive(&cx, "T-2", None).await.unwrap();
    fx.service.delete(&cx, "T-4", None).await.unwrap();
    ids.remove(3);
    ids.remove(1);
    ids.sort_unstable();
    let p = wrapt_tasks::search_provider(fx.test.db().clone());
    let first = p.list_ids(&cx, "task", None, 2).await.unwrap();
    assert_eq!(first, ids[..2]);
    let second = p
        .list_ids(&cx, "task", first.last().copied(), 2)
        .await
        .unwrap();
    assert_eq!(second, ids[2..]);
    assert!(
        p.list_ids(&cx, "task", second.last().copied(), 2)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(p.list_ids(&cx, "sample", None, 2).await.unwrap().is_empty());
    assert!(p.list_ids(&cx, "task", None, 0).await.unwrap().is_empty());
}
