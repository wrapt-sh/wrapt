//! The child page block (plan H5, ADR-0033 "Child page link"): creating a page under a parent
//! appends a `childPage` block to the parent's document as the system actor, once.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use wrapt_notes::collab::{Caller, DocOps, DocRequest};
use wrapt_notes_api::ContentFormat;

use crate::support::collab::{Collab, fast};
use crate::support::pages::create;
use crate::support::{Fx, user};

const MAYA: u128 = 2;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_child_page_gets_one_block_in_the_parents_document_written_by_the_system() {
    let fx = Fx::new().await;
    let mut collab = Collab::leader(&fx.deps, fast()).await;
    let service =
        wrapt_notes::service_with_ops(fx.deps.clone(), DocOps::with_runtime(collab.rt.clone()));
    let space = fx.workspace("Product").await;
    let parent = fx.page_with(MAYA, &space, "Plan", "# Intro\n\ntext").await;
    let cx = fx.cx_of(MAYA).await;
    let child = service
        .create(&cx, create(&space, Some(&parent), "Details"))
        .await
        .unwrap();
    // The block is the job's work, not the create transaction's.
    let before = service
        .content(&cx, &parent.key, ContentFormat::Markdown)
        .await
        .unwrap();
    assert!(!before.body.as_str().unwrap().contains(&child.key));

    let report = fx.drain().await;
    assert_eq!(report.completed, 1, "{report:?}");
    let after = service
        .content(&cx, &parent.key, ContentFormat::Markdown)
        .await
        .unwrap();
    let markdown = after.body.as_str().unwrap();
    assert_eq!(markdown.matches(&child.key).count(), 1, "{markdown}");
    assert!(markdown.contains("harness-subpage"), "{markdown}");
    assert!(after.doc_version > before.doc_version);
    let json = service
        .content(&cx, &parent.key, ContentFormat::Prosemirror)
        .await
        .unwrap();
    let nodes = json.body["content"].as_array().unwrap();
    let block = nodes.iter().find(|n| n["type"] == "childPage").unwrap();
    assert_eq!(block["attrs"]["note_id"], json!(child.key));
    assert!(block["attrs"]["id"].is_string(), "a fresh block id");

    // Written by the system actor.
    let last: (Value, Option<uuid::Uuid>) = sqlx::query_as(
        "SELECT to_jsonb(actor_ids), agent_edit_id FROM notes.doc_update
         WHERE note_id = $1 ORDER BY seq DESC LIMIT 1",
    )
    .bind(parent.id.as_uuid())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(last.1, None);
    assert_ne!(last.0, json!([user(MAYA).as_uuid()]));
    let events = fx.events_of("notes.note.edited").await;
    let event = events.last().unwrap();
    assert_eq!(event["actor"]["type"], "system");
    assert_eq!(event["subject_ref"], json!(parent.key));

    // Doing it again (a retried job, a second call) adds nothing.
    let system = wrapt_core::Ctx::system("notes.tests", fx.clock.clone());
    let caller = Caller::new(system.actor().clone(), system.principal().clone());
    let value = DocOps::with_runtime(collab.rt.clone())
        .call(
            parent.id.as_uuid(),
            DocRequest::AppendChildPage {
                child: child.key.clone(),
            },
            &caller,
        )
        .await
        .unwrap();
    assert_eq!(value, json!({"appended": false}));
    let again = service
        .content(&cx, &parent.key, ContentFormat::Markdown)
        .await
        .unwrap();
    assert_eq!(again.body.as_str().unwrap().matches(&child.key).count(), 1);
    assert_eq!(again.doc_version, after.doc_version);
    collab.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_top_level_page_enqueues_nothing_and_a_trashed_child_gets_no_block() {
    let fx = Fx::new().await;
    let mut collab = Collab::leader(&fx.deps, fast()).await;
    let service =
        wrapt_notes::service_with_ops(fx.deps.clone(), DocOps::with_runtime(collab.rt.clone()));
    let space = fx.workspace("Product").await;
    let cx = fx.cx_of(MAYA).await;
    let top = service
        .create(&cx, create(&space, None, "Top"))
        .await
        .unwrap();
    assert_eq!(fx.drain().await.completed, 0);
    let child = service
        .create(&cx, create(&space, Some(&top), "Gone soon"))
        .await
        .unwrap();
    service.trash(&cx, &child.key).await.unwrap();
    fx.drain().await;
    let body = service
        .content(&cx, &top.key, ContentFormat::Markdown)
        .await
        .unwrap();
    assert!(!body.body.as_str().unwrap().contains(&child.key));
    collab.stop().await;
}
