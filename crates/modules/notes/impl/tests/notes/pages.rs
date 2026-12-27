//! Pages through the service (plan D3, D4, D16, D17): create with the first document update, the
//! projection and the graph entity, read with the visibility predicate, the DTO, patch with its
//! rules, the tree and the refusals (agents, the kill switch, roles).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::HasErrorCode;
use wrapt_core::Version;
use wrapt_notes_api::{
    AgentPolicy, AttachNote, CreateNote, MoveNote, NotePatch, NotesError, SpaceKind, SpaceRole,
};

use crate::support::pages::create;
use crate::support::{ADMIN, Fx, GUEST, agent, user};

const EDITOR: u128 = 2;
const VIEWER: u128 = 3;
const OUTSIDER: u128 = 4;

fn version(n: i64) -> Version {
    serde_json::from_value(json!(n)).unwrap()
}

async fn graph_row(fx: &Fx, id: Uuid) -> (String, Vec<Uuid>, String, String) {
    sqlx::query_as(
        "SELECT visibility, acl_principals, state, title FROM graph.entity WHERE id = $1",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn invalid_pointers(error: NotesError) -> Vec<String> {
    match error {
        NotesError::Invalid(errors) => errors.into_iter().map(|e| e.pointer).collect(),
        other => panic!("expected a validation error, got {other:?}"),
    }
}

// ---- create ----

#[tokio::test]
async fn an_empty_page_gets_the_first_update_row_the_projection_and_a_graph_entity() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let cx = fx.cx_of(EDITOR).await;
    let note = fx
        .service
        .create(
            &cx,
            CreateNote {
                title: None,
                ..create(&space, None, "ignored")
            },
        )
        .await
        .unwrap();
    assert_eq!(note.title, "Untitled");
    assert_eq!(note.key, format!("N-{}", note.number));
    assert_eq!(note.reference, note.key);
    assert_eq!(note.url, format!("/notes/{}", note.key));
    assert_eq!(note.version, version(1));
    assert_eq!(note.owner_id, user(EDITOR));
    assert!(!note.created_by_agent);
    assert_eq!(note.space.id, space.id);
    assert_eq!(note.parent, None);
    assert!(note.breadcrumbs.is_empty());

    // The first (and only) document update: written by the creator.
    let updates: Vec<(i64, Vec<Uuid>, i32)> = sqlx::query_as(
        "SELECT seq, actor_ids, octet_length(update) FROM notes.doc_update WHERE note_id = $1",
    )
    .bind(note.id.as_uuid())
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].1, vec![user(EDITOR).as_uuid()]);
    assert!(updates[0].2 > 0);

    // The projection reflects that update and carries a block id on the paragraph.
    let (doc_seq, markdown, doc_json): (i64, String, Value) = sqlx::query_as(
        "SELECT doc_seq, markdown, doc_json FROM notes.projection WHERE note_id = $1",
    )
    .bind(note.id.as_uuid())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(doc_seq, updates[0].0);
    assert_eq!(note.doc_version, doc_seq);
    assert_eq!(markdown.trim(), "");
    let paragraph = &doc_json["content"][0];
    assert_eq!(paragraph["type"], "paragraph");
    assert!(
        paragraph["attrs"]["id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    let history: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM notes.projection_history WHERE note_id = $1 AND doc_seq = $2",
    )
    .bind(note.id.as_uuid())
    .bind(doc_seq)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(history, 1);

    // The graph entity follows the page.
    let (visibility, principals, state, title) = graph_row(&fx, note.id.as_uuid()).await;
    assert_eq!((visibility.as_str(), state.as_str()), ("org", "active"));
    assert!(principals.is_empty());
    assert_eq!(title, "Untitled");
}

#[tokio::test]
async fn a_page_from_markdown_has_its_blocks_projected_with_ids() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let cx = fx.cx_of(EDITOR).await;
    let note = fx
        .service
        .create(
            &cx,
            CreateNote {
                markdown: Some(
                    "# Plan\n\nIntro text.\n\n- one\n- two\n\n## Details\n\nMore text.\n"
                        .to_owned(),
                ),
                ..create(&space, None, "With body")
            },
        )
        .await
        .unwrap();
    let (markdown, outline, plain, doc_json): (String, Value, String, Value) = sqlx::query_as(
        "SELECT markdown, outline, plain_text, doc_json FROM notes.projection WHERE note_id = $1",
    )
    .bind(note.id.as_uuid())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(markdown.contains("# Plan"));
    assert!(markdown.contains("- one"));
    assert_eq!(outline.as_array().unwrap().len(), 2);
    assert_eq!(outline[0]["text"], "Plan");
    assert!(plain.contains("Intro text."));
    // Every top-level block has an id.
    for block in doc_json["content"].as_array().unwrap() {
        assert!(
            block["attrs"]["id"].as_str().is_some(),
            "a block without an id: {block}"
        );
    }
    // The stored update loads back into the same text.
    let loaded = wrapt_notes::collab::load_document(
        &fx.deps.db,
        note.id.as_uuid(),
        &wrapt_notes::collab::LoadOptions::default(),
    )
    .await
    .unwrap();
    let node = wrapt_doc_format::yjs::read_doc(&loaded.doc);
    assert_eq!(wrapt_doc_format::project(&node).markdown, markdown);
}

#[tokio::test]
async fn create_validates_its_input() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let blank = fx
        .note_err(
            EDITOR,
            CreateNote {
                title: Some("   ".to_owned()),
                ..create(&space, None, "x")
            },
        )
        .await;
    assert_eq!(invalid_pointers(blank).await, ["/title"]);
    let long = fx
        .note_err(
            EDITOR,
            CreateNote {
                title: Some("x".repeat(256)),
                ..create(&space, None, "x")
            },
        )
        .await;
    assert_eq!(invalid_pointers(long).await, ["/title"]);
    let big = fx
        .note_err(
            EDITOR,
            CreateNote {
                markdown: Some("a".repeat(1024 * 1024 + 1)),
                ..create(&space, None, "x")
            },
        )
        .await;
    assert_eq!(invalid_pointers(big).await, ["/markdown"]);
    let many = fx
        .note_err(
            EDITOR,
            CreateNote {
                attach_to: (1..=21).map(|n| format!("N-{n}")).collect(),
                ..create(&space, None, "x")
            },
        )
        .await;
    assert_eq!(invalid_pointers(many).await, ["/attach_to"]);
    let both = fx
        .note_err(
            EDITOR,
            CreateNote {
                after: Some("N-1".to_owned()),
                before: Some("N-2".to_owned()),
                ..create(&space, None, "x")
            },
        )
        .await;
    assert_eq!(invalid_pointers(both).await, ["/before"]);
    // Nothing was created.
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.note")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn the_page_acl_follows_the_kind_of_the_space() {
    let fx = Fx::new().await;
    let workspace = fx.workspace("Product").await;
    let team = fx.restricted(EDITOR, "Team").await;
    let cx = fx.cx_of(EDITOR).await;
    let private = fx
        .service
        .list_spaces(&cx)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.kind == SpaceKind::Private)
        .unwrap();

    let open = fx.note(EDITOR, &workspace, "Open").await;
    let shared = fx.note(EDITOR, &team, "Shared").await;
    let own = fx.note(EDITOR, &private, "Own").await;
    let row = |id: Uuid| {
        let pool = fx.test.admin().clone();
        async move {
            sqlx::query_as::<_, (String, Vec<Uuid>)>(
                "SELECT visibility, acl_principals FROM notes.note WHERE id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(row(open.id.as_uuid()).await, ("org".to_owned(), vec![]));
    assert_eq!(
        row(shared.id.as_uuid()).await,
        ("restricted".to_owned(), vec![team.id.as_uuid()])
    );
    assert_eq!(
        row(own.id.as_uuid()).await,
        ("restricted".to_owned(), vec![user(EDITOR).as_uuid()])
    );
    // The graph entity carries the same ACL.
    for note in [&open, &shared, &own] {
        let (visibility, principals, _, _) = graph_row(&fx, note.id.as_uuid()).await;
        let (want_visibility, want_principals) = row(note.id.as_uuid()).await;
        assert_eq!((visibility, principals), (want_visibility, want_principals));
    }
}

#[tokio::test]
async fn create_needs_a_role_of_editor_or_more_in_the_space() {
    let fx = Fx::new().await;
    let team = fx.restricted(EDITOR, "Team").await;
    fx.member(&team, EDITOR, VIEWER, SpaceRole::Viewer).await;
    let viewer = fx
        .note_err(VIEWER, create(&team, None, "Not allowed"))
        .await;
    assert_eq!(viewer, NotesError::Forbidden);
    // Not a member: the space does not exist for them.
    let outsider = fx
        .note_err(OUTSIDER, create(&team, None, "Not allowed"))
        .await;
    assert_eq!(outsider, NotesError::NotFound);
    // A guest has no role in a workspace space.
    let workspace = fx.workspace("Product").await;
    let guest = fx.note_err(GUEST, create(&workspace, None, "No")).await;
    assert_eq!(guest, NotesError::NotFound);
    // A workspace whose default role is viewer.
    let cx = fx.cx_of(ADMIN).await;
    fx.service
        .update_space(
            &cx,
            workspace.id,
            wrapt_notes_api::SpacePatch {
                default_role: Some(SpaceRole::Viewer),
                ..wrapt_notes_api::SpacePatch::default()
            },
            None,
        )
        .await
        .unwrap();
    let read_only = fx
        .note_err(EDITOR, create(&workspace, None, "Read only"))
        .await;
    assert_eq!(read_only, NotesError::Forbidden);
}

#[tokio::test]
async fn the_parent_must_be_a_live_page_of_the_same_space() {
    let fx = Fx::new().await;
    let a = fx.workspace("A").await;
    let b = fx.workspace("B").await;
    let in_a = fx.note(EDITOR, &a, "In A").await;
    let wrong_space = fx.note_err(EDITOR, create(&b, Some(&in_a), "Child")).await;
    assert_eq!(invalid_pointers(wrong_space).await, ["/parent"]);
    let unknown = fx
        .note_err(
            EDITOR,
            CreateNote {
                parent: Some("N-99999".to_owned()),
                ..create(&a, None, "Child")
            },
        )
        .await;
    assert_eq!(invalid_pointers(unknown).await, ["/parent"]);
    let junk = fx
        .note_err(
            EDITOR,
            CreateNote {
                parent: Some("nonsense".to_owned()),
                ..create(&a, None, "Child")
            },
        )
        .await;
    assert_eq!(invalid_pointers(junk).await, ["/parent"]);
    // By key or by id.
    let by_id = fx
        .service
        .create(
            &fx.cx_of(EDITOR).await,
            CreateNote {
                parent: Some(in_a.id.as_uuid().to_string()),
                ..create(&a, None, "Child")
            },
        )
        .await
        .unwrap();
    assert_eq!(by_id.parent.as_deref(), Some(in_a.key.as_str()));
}

#[tokio::test]
async fn attaching_on_create_creates_viewer_links_and_hides_unreadable_targets() {
    let fx = Fx::new().await;
    let workspace = fx.workspace("Product").await;
    let team = fx.restricted(ADMIN, "Team").await;
    let open = fx.note(EDITOR, &workspace, "Open target").await;
    let secret = fx.note(ADMIN, &team, "Secret target").await;
    let cx = fx.cx_of(EDITOR).await;

    let note = fx
        .service
        .create(
            &cx,
            CreateNote {
                attach_to: vec![open.key.clone(), open.key.clone()],
                ..create(&workspace, None, "Attached")
            },
        )
        .await
        .unwrap();
    assert_eq!(note.attached.len(), 1);
    assert_eq!(note.attached[0].reference, open.key);
    assert_eq!(note.attached[0].title.as_deref(), Some("Open target"));
    let links: Vec<(String, String)> =
        sqlx::query_as("SELECT kind, source FROM graph.link WHERE from_id = $1 AND to_id = $2")
            .bind(note.id.as_uuid())
            .bind(open.id.as_uuid())
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(links, [("attached".to_owned(), "user".to_owned())]);
    assert_eq!(fx.events_of("notes.note.attached").await.len(), 1);

    // An unreadable target and an unknown one are the same refusal, and nothing is created.
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.note")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    let hidden = fx
        .note_err(
            EDITOR,
            CreateNote {
                attach_to: vec![secret.key.clone()],
                ..create(&workspace, None, "Nope")
            },
        )
        .await;
    let unknown = fx
        .note_err(
            EDITOR,
            CreateNote {
                attach_to: vec!["N-99999".to_owned()],
                ..create(&workspace, None, "Nope")
            },
        )
        .await;
    let garbage = fx
        .note_err(
            EDITOR,
            CreateNote {
                attach_to: vec!["not a reference".to_owned()],
                ..create(&workspace, None, "Nope")
            },
        )
        .await;
    assert_eq!(hidden, unknown);
    assert_eq!(hidden, garbage);
    assert!(matches!(hidden, NotesError::Invalid(_)));
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.note")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(before, after);
}

#[tokio::test]
async fn creating_places_the_page_last_unless_anchored() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let a = fx.note(EDITOR, &space, "A").await;
    let b = fx.note(EDITOR, &space, "B").await;
    let c = fx.note(EDITOR, &space, "C").await;
    let cx = fx.cx_of(EDITOR).await;
    let after_a = fx
        .service
        .create(
            &cx,
            CreateNote {
                after: Some(a.key.clone()),
                ..create(&space, None, "After A")
            },
        )
        .await
        .unwrap();
    let before_a = fx
        .service
        .create(
            &cx,
            CreateNote {
                before: Some(a.key.clone()),
                ..create(&space, None, "Before A")
            },
        )
        .await
        .unwrap();
    let order: Vec<String> = fx
        .outline(EDITOR, &space)
        .await
        .into_iter()
        .map(|n| n.1)
        .collect();
    assert_eq!(
        order,
        ["Before A", "A", "After A", "B", "C"],
        "{:?} {:?} {:?} {:?} {:?}",
        a.key,
        b.key,
        c.key,
        after_a.key,
        before_a.key
    );
    // An anchor from another parent group is refused.
    let child = fx.child(EDITOR, &space, Some(&a), "Child of A").await;
    let wrong = fx
        .note_err(
            EDITOR,
            CreateNote {
                after: Some(child.key.clone()),
                ..create(&space, None, "Bad anchor")
            },
        )
        .await;
    assert_eq!(invalid_pointers(wrong).await, ["/after"]);
}

#[tokio::test]
async fn concurrent_creates_in_one_sibling_group_get_distinct_ranks() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let cx = fx.cx_of(EDITOR).await;
    let results = futures_util::future::join_all((0..8).map(|n| {
        let (service, cx, input) = (
            fx.service.clone(),
            cx.clone(),
            create(&space, None, &format!("Page {n}")),
        );
        async move { service.create(&cx, input).await }
    }))
    .await;
    for r in &results {
        assert!(r.is_ok(), "{r:?}");
    }
    let ranks: Vec<String> =
        sqlx::query_scalar("SELECT rank FROM notes.note WHERE space_id = $1 ORDER BY rank")
            .bind(space.id.as_uuid())
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(ranks.len(), 8);
    let mut unique = ranks.clone();
    unique.dedup();
    assert_eq!(unique.len(), 8, "{ranks:?}");
}

// ---- get and the DTO ----

#[tokio::test]
async fn get_by_key_or_id_with_breadcrumbs_policy_and_version() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let root = fx.note(EDITOR, &space, "Root").await;
    let mid = fx.child(EDITOR, &space, Some(&root), "Middle").await;
    let leaf = fx.child(EDITOR, &space, Some(&mid), "Leaf").await;
    let cx = fx.cx_of(VIEWER).await;

    let by_key = fx.service.get(&cx, &leaf.key).await.unwrap();
    let by_id = fx
        .service
        .get(&cx, &leaf.id.as_uuid().to_string())
        .await
        .unwrap();
    assert_eq!(by_key, by_id);
    assert_eq!(by_key.parent.as_deref(), Some(mid.key.as_str()));
    let crumbs: Vec<(&str, &str)> = by_key
        .breadcrumbs
        .iter()
        .map(|b| (b.key.as_str(), b.title.as_str()))
        .collect();
    assert_eq!(
        crumbs,
        [(root.key.as_str(), "Root"), (mid.key.as_str(), "Middle")]
    );
    assert_eq!(by_key.space.name.as_deref(), Some("Product"));
    assert_eq!(by_key.space.kind, SpaceKind::Workspace);
    assert_eq!(by_key.agent_policy, None);
    assert_eq!(by_key.effective_agent_policy, AgentPolicy::Direct);
    assert!(by_key.doc_version > 0);

    // The policy in force: the nearest ancestor's own, else the space's.
    let admin = fx.cx_of(ADMIN).await;
    fx.service
        .update(
            &admin,
            &root.key,
            NotePatch {
                agent_policy: Some(Some(AgentPolicy::Review)),
                ..NotePatch::default()
            },
            None,
        )
        .await
        .unwrap();
    let inherited = fx.service.get(&cx, &leaf.key).await.unwrap();
    assert_eq!(inherited.agent_policy, None);
    assert_eq!(inherited.effective_agent_policy, AgentPolicy::Review);
    fx.service
        .update(
            &admin,
            &mid.key,
            NotePatch {
                agent_policy: Some(Some(AgentPolicy::ReadOnly)),
                ..NotePatch::default()
            },
            None,
        )
        .await
        .unwrap();
    let nearest = fx.service.get(&cx, &leaf.key).await.unwrap();
    assert_eq!(nearest.effective_agent_policy, AgentPolicy::ReadOnly);
}

#[tokio::test]
async fn unreadable_missing_and_trashed_pages_are_the_same_not_found() {
    let fx = Fx::new().await;
    let team = fx.restricted(EDITOR, "Team").await;
    let space = fx.workspace("Product").await;
    let secret = fx.note(EDITOR, &team, "Secret").await;
    let trashed = fx.note(EDITOR, &space, "Trashed").await;
    fx.service
        .trash(&fx.cx_of(EDITOR).await, &trashed.key)
        .await
        .unwrap();
    let cx = fx.cx_of(OUTSIDER).await;
    for key in [
        secret.key.as_str(),
        "N-99999",
        trashed.key.as_str(),
        "garbage",
        "T-1",
        "",
    ] {
        assert_eq!(
            fx.service.get(&cx, key).await.unwrap_err(),
            NotesError::NotFound,
            "{key}"
        );
    }
    // A guest sees no workspace page either.
    let open = fx.note(EDITOR, &space, "Open").await;
    assert_eq!(
        fx.service
            .get(&fx.cx_of(GUEST).await, &open.key)
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
    // Removing a member makes the page unreadable at once, whatever their cached principal says.
    fx.member(&team, EDITOR, VIEWER, SpaceRole::Viewer).await;
    let viewer = fx.cx_of(VIEWER).await;
    fx.service.get(&viewer, &secret.key).await.unwrap();
    fx.service
        .remove_member(&fx.cx_of(EDITOR).await, team.id, user(VIEWER))
        .await
        .unwrap();
    assert_eq!(
        fx.service.get(&viewer, &secret.key).await.unwrap_err(),
        NotesError::NotFound
    );
}

// ---- patch ----

#[tokio::test]
async fn patching_changes_the_page_bumps_the_version_and_emits_both_events() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let note = fx.note(EDITOR, &space, "Old title").await;
    let cx = fx.cx_of(EDITOR).await;
    let updated = fx
        .service
        .update(
            &cx,
            &note.key,
            NotePatch {
                title: Some("  New title ".to_owned()),
                icon: Some(Some("📘".to_owned())),
                agent_policy: None,
            },
            Some(note.version),
        )
        .await
        .unwrap();
    assert_eq!(updated.title, "New title");
    assert_eq!(updated.icon.as_deref(), Some("📘"));
    assert_eq!(updated.version, note.version.next().unwrap());
    assert_eq!(updated.updated_by.user_id, user(EDITOR));

    let (.., title) = graph_row(&fx, note.id.as_uuid()).await;
    assert_eq!(title, "New title");
    let events = fx.events_of("notes.note.updated").await;
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0]["payload"]["changes"]["title"]["from"],
        "Old title"
    );
    assert_eq!(events[0]["payload"]["changes"]["title"]["to"], "New title");
    assert_eq!(events[0]["payload"]["changes"]["icon"]["to"], "📘");
    assert_eq!(events[0]["subject_ref"], note.key);
    assert_eq!(events[0]["subject_version"], updated.version.get());
    let renamed = fx.events_of("notes.note.renamed").await;
    assert_eq!(renamed.len(), 1);
    assert_eq!(renamed[0]["payload"]["from"], "Old title");
    assert_eq!(renamed[0]["payload"]["to"], "New title");

    // An icon-only patch is not a rename, and clearing works.
    fx.service
        .update(
            &cx,
            &note.key,
            NotePatch {
                icon: Some(None),
                ..NotePatch::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(fx.events_of("notes.note.renamed").await.len(), 1);
    assert_eq!(fx.events_of("notes.note.updated").await.len(), 2);
    assert_eq!(fx.service.get(&cx, &note.key).await.unwrap().icon, None);
}

#[tokio::test]
async fn a_patch_that_changes_nothing_does_not_bump_or_emit() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let note = fx.note(EDITOR, &space, "Same").await;
    let cx = fx.cx_of(EDITOR).await;
    let same = fx
        .service
        .update(
            &cx,
            &note.key,
            NotePatch {
                title: Some("Same".to_owned()),
                ..NotePatch::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(same.version, note.version);
    assert!(fx.events_of("notes.note.updated").await.is_empty());
}

#[tokio::test]
async fn a_stale_if_match_is_a_version_conflict_and_people_may_omit_it() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let note = fx.note(EDITOR, &space, "Page").await;
    let cx = fx.cx_of(EDITOR).await;
    fx.service
        .update(
            &cx,
            &note.key,
            NotePatch {
                title: Some("First".to_owned()),
                ..NotePatch::default()
            },
            Some(note.version),
        )
        .await
        .unwrap();
    let stale = fx
        .service
        .update(
            &cx,
            &note.key,
            NotePatch {
                title: Some("Second".to_owned()),
                ..NotePatch::default()
            },
            Some(note.version),
        )
        .await
        .unwrap_err();
    assert_eq!(
        stale,
        NotesError::VersionConflict {
            current: note.version.next().unwrap()
        }
    );
    assert_eq!(stale.error_code(), wrapt_core::ErrorCode::VersionConflict);
    // Without a version a person's patch just applies.
    let applied = fx
        .service
        .update(
            &cx,
            &note.key,
            NotePatch {
                title: Some("Third".to_owned()),
                ..NotePatch::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(applied.title, "Third");
}

#[tokio::test]
async fn the_agent_policy_needs_a_space_admin_or_the_page_owner() {
    let fx = Fx::new().await;
    let team = fx.restricted(ADMIN, "Team").await;
    fx.member(&team, ADMIN, EDITOR, SpaceRole::Editor).await;
    fx.member(&team, ADMIN, VIEWER, SpaceRole::Editor).await;
    let owned = fx.note(EDITOR, &team, "Owned by the editor").await;
    let patch = || NotePatch {
        agent_policy: Some(Some(AgentPolicy::ReadOnly)),
        ..NotePatch::default()
    };
    // Another editor may rename but not set the policy.
    let other = fx.cx_of(VIEWER).await;
    assert_eq!(
        fx.service
            .update(&other, &owned.key, patch(), None)
            .await
            .unwrap_err(),
        NotesError::Forbidden
    );
    fx.service
        .update(
            &other,
            &owned.key,
            NotePatch {
                title: Some("Renamed by another editor".to_owned()),
                ..NotePatch::default()
            },
            None,
        )
        .await
        .unwrap();
    // The owner may.
    let set = fx
        .service
        .update(&fx.cx_of(EDITOR).await, &owned.key, patch(), None)
        .await
        .unwrap();
    assert_eq!(set.agent_policy, Some(AgentPolicy::ReadOnly));
    // And so may a space admin; null inherits again.
    let cleared = fx
        .service
        .update(
            &fx.cx_of(ADMIN).await,
            &owned.key,
            NotePatch {
                agent_policy: Some(None),
                ..NotePatch::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(cleared.agent_policy, None);
}

#[tokio::test]
async fn patch_needs_write_and_hides_pages_from_outsiders() {
    let fx = Fx::new().await;
    let team = fx.restricted(EDITOR, "Team").await;
    fx.member(&team, EDITOR, VIEWER, SpaceRole::Viewer).await;
    let note = fx.note(EDITOR, &team, "Page").await;
    let patch = || NotePatch {
        title: Some("Changed".to_owned()),
        ..NotePatch::default()
    };
    assert_eq!(
        fx.service
            .update(&fx.cx_of(VIEWER).await, &note.key, patch(), None)
            .await
            .unwrap_err(),
        NotesError::Forbidden
    );
    assert_eq!(
        fx.service
            .update(&fx.cx_of(OUTSIDER).await, &note.key, patch(), None)
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
    let invalid = fx
        .service
        .update(
            &fx.cx_of(EDITOR).await,
            &note.key,
            NotePatch {
                title: Some(String::new()),
                ..NotePatch::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(invalid_pointers(invalid).await, ["/title"]);
}

// ---- tree ----

#[tokio::test]
async fn the_tree_lists_live_readable_pages_sorted_with_child_counts() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let a = fx.note(EDITOR, &space, "A").await;
    let b = fx.note(EDITOR, &space, "B").await;
    let a1 = fx.child(EDITOR, &space, Some(&a), "A1").await;
    let a2 = fx.child(EDITOR, &space, Some(&a), "A2").await;
    let gone = fx.child(EDITOR, &space, Some(&a), "Gone").await;
    fx.service
        .trash(&fx.cx_of(EDITOR).await, &gone.key)
        .await
        .unwrap();
    let cx = fx.cx_of(VIEWER).await;
    let tree = fx.service.tree(&cx, space.id).await.unwrap();
    let rows: Vec<(&str, Option<&str>, i64)> = tree
        .iter()
        .map(|n| (n.title.as_str(), n.parent.as_deref(), n.child_count))
        .collect();
    assert_eq!(
        rows,
        [
            ("A", None, 2),
            ("B", None, 0),
            ("A1", Some(a.key.as_str()), 0),
            ("A2", Some(a.key.as_str()), 0),
        ]
    );
    assert!(tree.iter().all(|n| !n.rank.is_empty()));
    let _ = (b, a1, a2);

    // The tree of a space the caller cannot see is a plain not found.
    let team = fx.restricted(EDITOR, "Team").await;
    assert_eq!(
        fx.service.tree(&cx, team.id).await.unwrap_err(),
        NotesError::NotFound
    );
}

// ---- refusals ----

#[tokio::test]
async fn agents_cannot_make_any_page_mutation_but_can_read() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let note = fx.note(ADMIN, &space, "Page").await;
    let other = fx.note(ADMIN, &space, "Other").await;
    let cx = fx.agent_cx(ADMIN);
    let refused = [
        fx.service
            .create(&cx, create(&space, None, "Agent page"))
            .await
            .map(|_| ()),
        fx.service
            .update(
                &cx,
                &note.key,
                NotePatch {
                    title: Some("Agent".to_owned()),
                    ..NotePatch::default()
                },
                Some(note.version),
            )
            .await
            .map(|_| ()),
        fx.service
            .move_note(&cx, &note.key, MoveNote::default())
            .await
            .map(|_| ()),
        fx.service.trash(&cx, &note.key).await,
        fx.service.restore(&cx, &note.key).await.map(|_| ()),
        fx.service
            .attach(
                &cx,
                &note.key,
                AttachNote {
                    target: other.key.clone(),
                },
            )
            .await
            .map(|_| ()),
        fx.service
            .detach(
                &cx,
                &note.key,
                AttachNote {
                    target: other.key.clone(),
                },
            )
            .await
            .map(|_| ()),
    ];
    for result in refused {
        assert_eq!(result.unwrap_err(), NotesError::NotForAgents);
    }
    assert_eq!(
        NotesError::NotForAgents.error_code(),
        wrapt_core::ErrorCode::Forbidden
    );
    // Reads are fine.
    assert_eq!(fx.service.get(&cx, &note.key).await.unwrap().title, "Page");
    assert_eq!(fx.service.tree(&cx, space.id).await.unwrap().len(), 2);
    let _ = agent(ADMIN);
}

#[tokio::test]
async fn the_kill_switch_turns_every_page_method_off() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let note = fx.note(ADMIN, &space, "Page").await;
    let other = fx.note(ADMIN, &space, "Other").await;
    fx.gate(false).await;
    let cx = fx.cx_of(ADMIN).await;
    let results = [
        fx.service.get(&cx, &note.key).await.map(|_| ()),
        fx.service
            .create(&cx, create(&space, None, "Off"))
            .await
            .map(|_| ()),
        fx.service
            .update(&cx, &note.key, NotePatch::default(), None)
            .await
            .map(|_| ()),
        fx.service
            .move_note(&cx, &note.key, MoveNote::default())
            .await
            .map(|_| ()),
        fx.service.trash(&cx, &note.key).await,
        fx.service.restore(&cx, &note.key).await.map(|_| ()),
        fx.service
            .attach(
                &cx,
                &note.key,
                AttachNote {
                    target: other.key.clone(),
                },
            )
            .await
            .map(|_| ()),
        fx.service.tree(&cx, space.id).await.map(|_| ()),
        fx.service.list_attached(&cx, &other.key).await.map(|_| ()),
        fx.service.trash_list(&cx).await.map(|_| ()),
    ];
    for result in results {
        assert_eq!(result.unwrap_err(), NotesError::Disabled);
    }
}

// ---- ancestor metadata follows the caller's grants ----

#[tokio::test]
async fn a_resource_limited_agent_sees_no_ungranted_ancestor_keys_or_titles() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let root = fx.note(ADMIN, &space, "Secret roadmap").await;
    let mid = fx.child(ADMIN, &space, Some(&root), "Secret plans").await;
    let leaf = fx.child(ADMIN, &space, Some(&mid), "Granted page").await;

    let limited = fx.agent_cx_limited(EDITOR, &[(leaf.id.as_uuid(), &leaf.key)]);
    let seen = fx.service.get(&limited, &leaf.key).await.unwrap();
    assert_eq!(seen.parent, None, "the ungranted parent key leaked");
    assert!(
        seen.breadcrumbs.is_empty(),
        "ungranted ancestors leaked: {:?}",
        seen.breadcrumbs
    );
    let json = serde_json::to_string(&seen).unwrap();
    assert!(!json.contains("Secret"), "{json}");

    // A caller with the full space sees every ancestor.
    let full = fx
        .service
        .get(&fx.cx_of(EDITOR).await, &leaf.key)
        .await
        .unwrap();
    assert_eq!(full.parent.as_deref(), Some(mid.key.as_str()));
    let crumbs: Vec<_> = full.breadcrumbs.iter().map(|b| b.key.clone()).collect();
    assert_eq!(crumbs, vec![root.key.clone(), mid.key.clone()]);

    // A grant of the leaf and its middle ancestor shows exactly the granted parent.
    let both = fx.agent_cx_limited(
        EDITOR,
        &[(leaf.id.as_uuid(), &leaf.key), (mid.id.as_uuid(), &mid.key)],
    );
    let seen = fx.service.get(&both, &leaf.key).await.unwrap();
    assert_eq!(seen.parent.as_deref(), Some(mid.key.as_str()));
    let crumbs: Vec<_> = seen.breadcrumbs.iter().map(|b| b.key.clone()).collect();
    assert_eq!(crumbs, vec![mid.key.clone()]);
}
