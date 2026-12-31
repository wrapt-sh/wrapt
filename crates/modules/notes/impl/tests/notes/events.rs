//! The Notes page events and their activity (plan D17): every event type is emitted inside the
//! writing transaction with the page's reference, the version after the change, the right ACL
//! and the space facets; payloads stay small and carry no body text; the describer turns the
//! history events into timeline entries, and edits by one actor coalesce.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Subject, Visibility};
use wrapt_notes_api::{AttachNote, CreateNote, EditAuthor, NoteEditedV1, NotePatch, NotesError};
use wrapt_testkit::events::drain;

use crate::support::pages::{create, to_space};
use crate::support::{Fx, user};

const EDITOR: u128 = 2;
const OTHER: u128 = 3;

/// The page events of the lifecycle, in order, with the page and the attached target.
async fn lifecycle(fx: &Fx) -> (wrapt_notes_api::Note, wrapt_notes_api::Note) {
    let open = fx.workspace("Open").await;
    let team = fx.restricted(EDITOR, "Team").await;
    let page = fx.note(EDITOR, &open, "Page").await;
    let other = fx.note(EDITOR, &open, "Other").await;
    let cx = fx.cx_of(EDITOR).await;
    fx.service
        .update(
            &cx,
            &page.key,
            NotePatch {
                title: Some("Quarterly plan".to_owned()),
                ..NotePatch::default()
            },
            None,
        )
        .await
        .unwrap();
    fx.service
        .attach(
            &cx,
            &page.key,
            AttachNote {
                target: other.key.clone(),
            },
        )
        .await
        .unwrap();
    fx.service
        .detach(
            &cx,
            &page.key,
            AttachNote {
                target: other.key.clone(),
            },
        )
        .await
        .unwrap();
    fx.move_to(EDITOR, &page, to_space(&team, true))
        .await
        .unwrap();
    fx.service.trash(&cx, &page.key).await.unwrap();
    fx.service.restore(&cx, &page.key).await.unwrap();
    (page, other)
}

#[tokio::test]
async fn every_page_event_is_emitted_with_subject_version_acl_and_facets() {
    let fx = Fx::new().await;
    let (page, _) = lifecycle(&fx).await;
    let team: Uuid = sqlx::query_scalar("SELECT id FROM notes.space WHERE name = 'Team'")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    for event_type in [
        "notes.note.created",
        "notes.note.updated",
        "notes.note.renamed",
        "notes.note.moved",
        "notes.note.trashed",
        "notes.note.restored",
        "notes.note.attached",
        "notes.note.detached",
    ] {
        let events = fx.events_of(event_type).await;
        let page_events: Vec<&Value> = events
            .iter()
            .filter(|e| e["subject_ref"] == page.key.as_str())
            .collect();
        assert_eq!(page_events.len(), 1, "{event_type}");
        let e = page_events[0];
        assert_eq!(e["module"], "notes");
        assert_eq!(e["schema_version"], 1);
        assert_eq!(e["subject_id"], json!(page.id.as_uuid()));
        assert!(e["subject_version"].as_i64().unwrap() > 0, "{event_type}");
        assert_eq!(e["actor"]["user_id"], json!(user(EDITOR).as_uuid()));
        assert!(e["facets"]["space_id"].is_string(), "{event_type}");
        assert!(e["facets"]["space_kind"].is_string(), "{event_type}");
    }
    // Versions follow the page: later events carry later versions.
    let version_of = |events: &[Value]| {
        events
            .iter()
            .find(|e| e["subject_ref"] == page.key.as_str())
            .map(|e| e["subject_version"].as_i64().unwrap())
            .unwrap()
    };
    let created = version_of(&fx.events_of("notes.note.created").await);
    let renamed = version_of(&fx.events_of("notes.note.renamed").await);
    let moved = version_of(&fx.events_of("notes.note.moved").await);
    let trashed = version_of(&fx.events_of("notes.note.trashed").await);
    let restored = version_of(&fx.events_of("notes.note.restored").await);
    assert_eq!(created, 1);
    assert!(created < renamed && renamed < moved && moved < trashed && trashed < restored);
    // The page's own ACL: org while it was in the open space; restricted after the move.
    let created_events = fx.events_of("notes.note.created").await;
    let created = created_events
        .iter()
        .find(|e| e["subject_ref"] == page.key.as_str())
        .unwrap();
    assert_eq!(created["acl"]["visibility"], "org");
    assert_eq!(created["facets"]["space_kind"], "workspace");
    let trashed = fx.events_of("notes.note.trashed").await;
    assert_eq!(trashed[0]["acl"]["visibility"], "restricted");
    assert_eq!(trashed[0]["acl"]["principals"], json!([team]));
    assert_eq!(trashed[0]["facets"]["space_kind"], "restricted");
    // Created carries the snapshot without a body.
    let payload = &created["payload"];
    assert_eq!(payload["title"], "Page");
    assert_eq!(payload["created_by_agent"], false);
    assert!(payload.get("markdown").is_none() && payload.get("body").is_none());
}

#[tokio::test]
async fn an_event_is_only_emitted_when_its_transaction_commits() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let before = fx.events_of("notes.note.created").await.len();
    // A refused create (bad attach target) rolls back everything, events included.
    let error = fx
        .note_err(
            EDITOR,
            CreateNote {
                attach_to: vec!["N-99999".to_owned()],
                ..create(&space, None, "Rolled back")
            },
        )
        .await;
    assert!(matches!(error, NotesError::Invalid(_)));
    assert_eq!(fx.events_of("notes.note.created").await.len(), before);
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.doc_update")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn maximum_size_inputs_keep_every_payload_under_64_kb() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let team = fx.restricted(EDITOR, "Team").await;
    let long = "𝔛".repeat(255); // four bytes a character
    let targets: Vec<wrapt_notes_api::Note> = {
        let mut v = Vec::new();
        for n in 0..20 {
            v.push(fx.note(EDITOR, &space, &format!("Target {n}")).await);
        }
        v
    };
    let cx = fx.cx_of(EDITOR).await;
    let page = fx
        .service
        .create(
            &cx,
            CreateNote {
                title: Some(long.clone()),
                icon: Some("x".repeat(64)),
                attach_to: targets.iter().map(|t| t.key.clone()).collect(),
                ..create(&space, None, "unused")
            },
        )
        .await
        .unwrap();
    fx.service
        .update(
            &cx,
            &page.key,
            NotePatch {
                title: Some("𝔜".repeat(255)),
                icon: Some(Some("y".repeat(64))),
                agent_policy: Some(Some(wrapt_notes_api::AgentPolicy::ReadOnly)),
            },
            None,
        )
        .await
        .unwrap();
    fx.move_to(EDITOR, &page, to_space(&team, true))
        .await
        .unwrap();
    fx.service.trash(&cx, &page.key).await.unwrap();
    fx.service.restore(&cx, &page.key).await.unwrap();
    let sizes: Vec<(String, i32)> = sqlx::query_as(
        "SELECT type, octet_length(payload::text) FROM events.outbox WHERE type LIKE 'notes.note.%'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert!(sizes.len() > 20);
    for (event_type, size) in sizes {
        assert!(size < 64 * 1024, "{event_type}: {size}");
    }
}

#[tokio::test]
async fn the_history_events_become_activity_entries_with_references_not_titles() {
    let fx = Fx::new().await;
    let (page, other) = lifecycle(&fx).await;
    drain(&fx.events, fx.test.db()).await.unwrap();
    let rows: Vec<(String, String, Vec<Uuid>, Value)> = sqlx::query_as(
        "SELECT kind, summary, related_ids, data FROM events.activity
         WHERE subject_id = $1 AND kind NOT IN ('linked', 'unlinked') ORDER BY occurred_at, id",
    )
    .bind(page.id.as_uuid())
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let kinds: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "created", "renamed", "attached", "detached", "moved", "trashed", "restored"
        ]
    );
    for (_, summary, ..) in &rows {
        assert!(summary.contains(&format!("[[{}]]", page.key)), "{summary}");
        assert!(
            !summary.contains("Quarterly") && !summary.contains("Page"),
            "{summary}"
        );
    }
    let attached = &rows[2];
    assert!(attached.1.contains(&format!("[[{}]]", other.key)));
    assert_eq!(
        attached.2,
        vec![other.id.as_uuid()],
        "on the target's timeline too"
    );
    assert_eq!(rows[1].3["from"], "Page");
    assert_eq!(rows[1].3["to"], "Quarterly plan");
    // `updated` is not history.
    let updated: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.activity WHERE kind = 'updated' AND subject_id = $1",
    )
    .bind(page.id.as_uuid())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(updated, 0);
    // The target's timeline shows the attach.
    let on_target: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.activity WHERE $1 = ANY(related_ids) AND kind = 'attached'",
    )
    .bind(other.id.as_uuid())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(on_target, 1);
}

/// Emits `notes.note.edited` the way the projection job will (Group F), inside a Notes transaction.
async fn emit_edited(
    fx: &Fx,
    page: &wrapt_notes_api::Note,
    authors: Vec<EditAuthor>,
    blocks: i64,
    version: i64,
) {
    let cx = fx.cx_of(EDITOR).await;
    let mut tx = Tx::begin(fx.test.db(), wrapt_notes::SCHEMA, &cx)
        .await
        .unwrap();
    let payload = NoteEditedV1 {
        authors,
        blocks_changed: blocks,
        doc_version: version,
        agent_edit_id: None,
    };
    let draft = EventDraft::new(
        "notes.note.edited",
        Subject {
            reference: page.key.parse().unwrap(),
            id: page.id.as_uuid(),
            version: Some(page.version),
        },
        &payload,
        AclSnapshot::org(),
    )
    .unwrap();
    fx.events.emit(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn edits_by_one_actor_within_five_minutes_coalesce_and_merge_their_authors() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.note(EDITOR, &space, "Page").await;
    let maya = EditAuthor {
        user_id: user(EDITOR).as_uuid(),
        agent: None,
    };
    let claude = EditAuthor {
        user_id: user(OTHER).as_uuid(),
        agent: Some("TH-1".to_owned()),
    };
    emit_edited(&fx, &page, vec![maya.clone()], 2, 10).await;
    emit_edited(&fx, &page, vec![claude.clone()], 3, 12).await;
    emit_edited(&fx, &page, vec![maya.clone()], 1, 15).await;
    drain(&fx.events, fx.test.db()).await.unwrap();
    let rows: Vec<(String, String, Value)> = sqlx::query_as(
        "SELECT kind, summary, data FROM events.activity WHERE subject_id = $1 AND kind = 'edited'",
    )
    .bind(page.id.as_uuid())
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 1, "one coalesced entry: {rows:?}");
    let (_, summary, data) = &rows[0];
    assert!(
        summary.contains(&format!("[[{}]]", page.key)) && summary.contains("3 edits"),
        "{summary}"
    );
    let authors: Vec<EditAuthor> = serde_json::from_value(data["authors"].clone()).unwrap();
    assert_eq!(
        authors,
        vec![maya, claude],
        "authors merged without duplicates"
    );
    assert_eq!(data["blocks_changed"], 6);
    assert_eq!(data["doc_version"], 15);
    assert_eq!(data["edits"], 3);
    assert!(data["from"].is_string() && data["to"].is_string());
}

#[tokio::test]
async fn edits_by_different_actors_stay_separate_entries() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.note(EDITOR, &space, "Page").await;
    emit_edited(&fx, &page, vec![], 1, 5).await;
    let other = fx.cx_of(OTHER).await;
    let mut tx = Tx::begin(fx.test.db(), wrapt_notes::SCHEMA, &other)
        .await
        .unwrap();
    let draft = EventDraft::new(
        "notes.note.edited",
        Subject {
            reference: page.key.parse().unwrap(),
            id: page.id.as_uuid(),
            version: Some(page.version),
        },
        &NoteEditedV1 {
            authors: vec![],
            blocks_changed: 1,
            doc_version: 6,
            agent_edit_id: None,
        },
        AclSnapshot {
            project_id: None,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            besides_contacts: None,
            data_classes: Vec::new(),
            visibility: Visibility::Org,
            principals: vec![],
            data_class: None,
        },
    )
    .unwrap();
    fx.events.emit(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
    drain(&fx.events, fx.test.db()).await.unwrap();
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.activity WHERE subject_id = $1 AND kind = 'edited'",
    )
    .bind(page.id.as_uuid())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(count, 2);
}

#[test]
fn the_catalog_marks_the_history_events_as_activity() {
    let events = wrapt_events::Events::builder()
        .module(wrapt_notes::module_events())
        .build()
        .unwrap();
    let catalog = events.catalog();
    let marked: Vec<&str> = catalog
        .iter()
        .filter(|e| e.activity)
        .map(|e| &*e.event_type)
        .collect();
    let mut want = vec![
        "notes.note.created",
        "notes.note.renamed",
        "notes.note.edited",
        "notes.edit.reverted",
        "notes.note.moved",
        "notes.note.trashed",
        "notes.note.restored",
        "notes.note.attached",
        "notes.note.detached",
    ];
    want.sort_unstable();
    let mut got = marked;
    got.sort_unstable();
    assert_eq!(got, want);
}
