//! The Loops `SearchProvider`: the document of a loop, deleted and unknown ones, the ACL
//! mapping and paging by id.

use uuid::Uuid;
use wrapt_loops_api::SaveDraft;
use wrapt_search_api::{Part, SearchProvider, Visibility};

use super::support::{Fx, member, sandbox_def, user};

fn provider(f: &Fx) -> std::sync::Arc<dyn SearchProvider> {
    wrapt_loops::search_provider(f.test.db().clone())
}

#[tokio::test]
async fn the_provider_declares_what_it_indexes() {
    let f = Fx::new().await;
    let p = provider(&f);
    assert_eq!(p.module(), "loops");
    assert_eq!(p.kinds(), ["loop"]);
    assert_eq!(p.prefixes(), ["L"]);
    let triggers = p.triggers();
    assert!(triggers.contains(&"loops.loop.created"));
    assert!(triggers.contains(&"loops.loop.version_published"));
    assert!(
        triggers.iter().all(|t| !t.starts_with("loops.run.")),
        "runs are not indexed"
    );
}

#[tokio::test]
async fn a_loop_is_one_main_document_with_instructions_as_body() {
    let f = Fx::new().await;
    let made = f
        .create("Triage the inbox", sandbox_def("Read every message twice."))
        .await;
    let cx = f.cx(member(2));
    let docs = provider(&f)
        .documents(&cx, made.loop_.id.as_uuid())
        .await
        .unwrap()
        .expect("documents");
    assert_eq!(docs.reference.to_string(), "L-1");
    assert_eq!(docs.kind, "loop");
    assert_eq!(docs.docs.len(), 1);
    let doc = &docs.docs[0];
    assert_eq!(doc.part, Part::Main);
    assert_eq!(doc.title, "Triage the inbox");
    assert_eq!(doc.body, "Read every message twice.");
    assert_eq!(doc.facets["status"], "draft");
    assert_eq!(doc.facets["class"], "sandbox");
    assert_eq!(doc.facets["owner"], user(1).as_uuid().to_string());
    assert_eq!(doc.acl.visibility, Visibility::Org);
    assert_eq!(doc.affinity, [user(1).as_uuid()]);
}

#[tokio::test]
async fn publishing_and_drafting_move_the_document() {
    let f = Fx::new().await;
    let made = f.create("Fictional", sandbox_def("Published words.")).await;
    f.publish("L-1").await;
    f.service
        .save_draft(
            &f.cx(member(1)),
            "L-1",
            SaveDraft {
                definition: sandbox_def("Draft words."),
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap();
    let docs = provider(&f)
        .documents(&f.cx(member(1)), made.loop_.id.as_uuid())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(docs.docs[0].facets["status"], "active");
    // The body is the published version's; a draft is not searchable text yet.
    assert_eq!(docs.docs[0].body, "Published words.");
    assert!(docs.source_version > 1);
}

#[tokio::test]
async fn deleted_and_unknown_loops_have_no_documents_and_archived_ones_are_indexed() {
    let f = Fx::new().await;
    let made = f.create("Fictional", sandbox_def("x")).await;
    let p = provider(&f);
    let cx = f.cx(member(1));
    assert!(p.documents(&cx, Uuid::now_v7()).await.unwrap().is_none());
    f.publish("L-1").await;
    f.service.archive(&cx, "L-1", None).await.unwrap();
    let docs = p
        .documents(&cx, made.loop_.id.as_uuid())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(docs.docs[0].facets["status"], "archived");
    sqlx::query("UPDATE loops.loop SET deleted_at = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert!(
        p.documents(&cx, made.loop_.id.as_uuid())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn list_ids_pages_by_id_ascending() {
    let f = Fx::new().await;
    let mut ids = Vec::new();
    for n in 1..=5 {
        ids.push(
            f.create(&format!("Loop {n}"), sandbox_def("x"))
                .await
                .loop_
                .id
                .as_uuid(),
        );
    }
    ids.sort_unstable();
    let p = provider(&f);
    let cx = f.cx(member(1));
    let first = p.list_ids(&cx, "loop", None, 3).await.unwrap();
    assert_eq!(first, ids[..3]);
    let second = p
        .list_ids(&cx, "loop", first.last().copied(), 3)
        .await
        .unwrap();
    assert_eq!(second, ids[3..]);
    assert!(
        p.list_ids(&cx, "loop", second.last().copied(), 3)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        p.list_ids(&cx, "widget", None, 10)
            .await
            .unwrap()
            .is_empty()
    );
}
