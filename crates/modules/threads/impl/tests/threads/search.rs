//! The Threads search provider (C12, plan D18): one document per live thread with the thread's
//! title, goal and result, its ACL snapshot, and a keyset backfill.

use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_search_api::{Part, Visibility};
use wrapt_threads_api::{AddMember, MemberRole, ThreadPatch};

use crate::support::*;

fn provider(fx: &Fx) -> std::sync::Arc<dyn wrapt_search_api::SearchProvider> {
    wrapt_threads::search_provider(fx.test.db().clone())
}

fn system(fx: &Fx) -> Ctx {
    Ctx::system("threads.search.tests", fx.clock.clone())
}

#[tokio::test]
async fn the_provider_declares_the_kind_prefix_and_the_events_that_change_a_document() {
    let fx = Fx::new().await;
    let p = provider(&fx);
    assert_eq!(p.module(), "threads");
    assert_eq!(p.kinds(), ["thread"]);
    assert_eq!(p.prefixes(), ["TH"]);
    let declared: Vec<&str> = wrapt_threads::module_events()
        .events
        .iter()
        .map(|e| e.event_type)
        .collect();
    for trigger in p.triggers() {
        assert!(declared.contains(trigger), "{trigger} is not an event");
    }
    for needed in [
        "threads.thread.created",
        "threads.thread.updated",
        "threads.thread.status_changed",
        "threads.thread.finished",
        "threads.thread.failed",
        "threads.thread.handed_over",
    ] {
        assert!(p.triggers().contains(&needed), "{needed}");
    }
}

#[tokio::test]
async fn the_main_document_has_title_goal_result_keywords_facets_and_affinity() {
    let fx = Fx::new().await;
    let t = fx
        .start("Migrate the billing tables to the new ledger")
        .await;
    sqlx::query(
        "UPDATE threads.thread SET result = 'Shipped the ledger migration' WHERE number = 1",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    fx.service
        .add_member(
            &fx.cx(member(1)),
            &t.summary.key,
            AddMember {
                user_id: user(2),
                role: MemberRole::Collaborator,
            },
        )
        .await
        .unwrap();
    let docs = provider(&fx)
        .documents(&system(&fx), t.summary.id.as_uuid())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(docs.reference.to_string(), "TH-1");
    assert_eq!(docs.kind, "thread");
    assert_eq!(docs.docs.len(), 1);
    let doc = &docs.docs[0];
    assert_eq!(doc.part, Part::Main);
    assert_eq!(doc.title, t.summary.title);
    assert!(doc.body.contains("billing tables"), "{}", doc.body);
    assert!(doc.body.contains("ledger migration"), "{}", doc.body);
    assert_eq!(doc.keywords, ["TH-1"]);
    assert_eq!(doc.facets["status"], "provisioning");
    assert_eq!(doc.facets["agent"], "claude");
    assert_eq!(doc.affinity, [user(1).as_uuid(), user(2).as_uuid()]);
    assert_eq!(doc.acl.visibility, Visibility::Org);
}

#[tokio::test]
async fn a_private_thread_is_restricted_to_its_members() {
    let fx = Fx::new().await;
    let t = fx.start("secret work").await;
    fx.service
        .update(
            &fx.cx(member(1)),
            &t.summary.key,
            ThreadPatch {
                private: Some(true),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let docs = provider(&fx)
        .documents(&system(&fx), t.summary.id.as_uuid())
        .await
        .unwrap()
        .unwrap();
    let acl = &docs.docs[0].acl;
    assert_eq!(acl.visibility, Visibility::Restricted);
    assert_eq!(acl.principals, [user(1).as_uuid()]);
}

#[tokio::test]
async fn a_class_carrying_thread_keeps_its_class_in_the_document() {
    let fx = Fx::new().await;
    fx.start("work").await;
    sqlx::query(
        "UPDATE threads.thread SET classes = '{revenue}', data_class = 'revenue' WHERE number = 1",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let id: Uuid = sqlx::query_scalar("SELECT id FROM threads.thread WHERE number = 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    let docs = provider(&fx)
        .documents(&system(&fx), id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        docs.docs[0].acl.data_classes,
        [wrapt_core::principal::DataClass::Revenue]
    );
}

#[tokio::test]
async fn deleted_and_unknown_threads_have_no_document_and_a_disabled_module_still_indexes() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    let p = provider(&fx);
    assert!(
        p.documents(&system(&fx), Uuid::now_v7())
            .await
            .unwrap()
            .is_none()
    );
    fx.gate(false).await;
    assert!(
        p.documents(&system(&fx), t.summary.id.as_uuid())
            .await
            .unwrap()
            .is_some(),
        "the indexer reconciles while the module is off"
    );
    sqlx::query("UPDATE threads.thread SET deleted_at = now() WHERE number = 1")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(
        p.documents(&system(&fx), t.summary.id.as_uuid())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn list_ids_pages_live_threads_and_refuses_another_kind() {
    let fx = Fx::new().await;
    for n in 0..5 {
        fx.service
            .create(
                &fx.cx(member(1)),
                input(json!({"goal": format!("goal {n}")})),
            )
            .await
            .unwrap();
    }
    sqlx::query("UPDATE threads.thread SET deleted_at = now() WHERE number = 2")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let mut live: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM threads.thread WHERE deleted_at IS NULL")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    live.sort_unstable();
    assert_eq!(live.len(), 4);
    let p = provider(&fx);
    let cx = system(&fx);
    let first = p.list_ids(&cx, "thread", None, 3).await.unwrap();
    assert_eq!(first, live[..3]);
    let second = p
        .list_ids(&cx, "thread", first.last().copied(), 3)
        .await
        .unwrap();
    assert_eq!(second, live[3..]);
    assert!(p.list_ids(&cx, "task", None, 3).await.unwrap().is_empty());
    assert!(p.list_ids(&cx, "thread", None, 0).await.unwrap().is_empty());
}
