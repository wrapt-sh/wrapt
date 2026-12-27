//! Notes' C15 privacy handler (SV7 G6, plan D3, D5, D6, D11 "notes"): a shared page's document,
//! title and derived rows are redacted through the system caller and a forced compaction, the
//! private space is purged in `Delete` mode, held pages are retained, the trash and agent-edit
//! rules run through `expire` (and no longer through `notes.housekeeping`), the files report
//! reaches `EraseReport.pending`, and find/export answer for the subject.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use uuid::Uuid;
use wrapt_core::time::Clock as _;
use wrapt_notes::collab::{DocOps, LoadOptions, load_document};
use wrapt_notes::{NotesPrivacy, privacy_entry};
use wrapt_notes_api::{Note, Space, SpaceKind, SpaceRole};
use wrapt_privacy_api::{
    Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, LegalHolds, PrivacyCtx,
    PrivacyError, PrivacyHandler, RowVisibility, SubjectIdentifiers, SubjectKind,
};

use crate::support::collab::{Collab, fast};
use crate::support::{ADMIN, Fx, user};

const NAME: &str = "Rowan Vale";
const EMAIL: &str = "rowan.vale@wrapt.example";
/// The subject: seeded user 2.
const SUBJECT: u128 = 2;
const OTHER: u128 = 3;

fn subject() -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![user(SUBJECT).as_uuid()];
    s.emails = vec![EMAIL.to_owned()];
    s.names = vec![NAME.to_owned()];
    s.handles = vec!["@rowan".to_owned()];
    s.normalized()
}

fn handler(fx: &Fx, collab: &Collab) -> NotesPrivacy {
    NotesPrivacy::new(fx.deps.clone(), DocOps::with_runtime(collab.rt.clone()))
}

fn pcx(fx: &Fx, holds: LegalHolds) -> PrivacyCtx {
    PrivacyCtx::system("notes", fx.clock.clone(), holds, None)
}

fn days(fx: &Fx, n: i64) {
    fx.clock.advance(jiff::SignedDuration::from_hours(24 * n));
}

fn entry_of(report: &EraseReport, store: &str, action: &EraseAction) -> u64 {
    report
        .entries
        .iter()
        .find(|e| e.store == store && &e.action == action)
        .map_or(0, |e| e.count)
}

fn held() -> EraseAction {
    EraseAction::Retained {
        reason: "legal hold".to_owned(),
    }
}

/// The sweeper's cutoffs for the Notes rules at their default retention as of the fixture clock.
fn cutoffs(fx: &Fx, holds: LegalHolds) -> Cutoffs {
    let entry = privacy_entry(
        Arc::new(NotesPrivacy::new(
            fx.deps.clone(),
            DocOps::queue_only(
                fx.deps.db.clone(),
                fx.deps.clock.clone(),
                std::time::Duration::from_secs(1),
            ),
        )),
        90,
    );
    let now = fx.clock.now();
    Cutoffs {
        now,
        before: entry
            .retention
            .iter()
            .filter(|r| matches!(r.enforcement, Enforcement::Sweeper))
            .filter_map(|r| r.default.cutoff_from(now).map(|c| (r.key.to_owned(), c)))
            .collect(),
        holds,
    }
}

async fn expire(fx: &Fx, collab: &Collab, holds: LegalHolds) -> wrapt_privacy_api::ExpireReport {
    let cutoffs = cutoffs(fx, holds);
    handler(fx, collab)
        .expire(&pcx(fx, cutoffs.holds.clone()), &cutoffs)
        .await
        .unwrap()
}

/// Every stored byte of the page's document (snapshot state and update rows), lower case.
async fn raw_document(fx: &Fx, note: Uuid) -> String {
    let mut out = Vec::new();
    let state: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT state FROM notes.doc_snapshot WHERE note_id = $1")
            .bind(note)
            .fetch_optional(fx.test.admin())
            .await
            .unwrap();
    if let Some(state) = state.filter(|s| !s.is_empty()) {
        out.extend(zstd::bulk::decompress(&state, 64 * 1024 * 1024).unwrap());
    }
    let updates: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT update FROM notes.doc_update WHERE note_id = $1 ORDER BY seq")
            .bind(note)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    for u in updates {
        out.extend(u);
    }
    String::from_utf8_lossy(&out).to_lowercase()
}

/// The document as the loader reads it (snapshot plus updates), as Markdown.
async fn loaded_markdown(fx: &Fx, note: Uuid) -> String {
    let loaded = load_document(&fx.deps.db, note, &LoadOptions::default())
        .await
        .unwrap();
    wrapt_doc_format::project(&wrapt_doc_format::yjs::read_doc(&loaded.doc)).markdown
}

async fn count(fx: &Fx, sql: &str, id: Uuid) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn titles(fx: &Fx, id: Uuid) -> (String, String) {
    let page: String = sqlx::query_scalar("SELECT title FROM notes.note WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    let graph: String = sqlx::query_scalar("SELECT title FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    (page, graph)
}

fn text() -> String {
    format!("Ask {NAME} at {EMAIL} today.\n\nThe second block stays.")
}

fn assert_clean(s: &str) {
    let lower = s.to_lowercase();
    for needle in ["rowan", "wrapt.example"] {
        assert!(!lower.contains(needle), "{needle} is still in: {s}");
    }
}

/// Seeds the derived and collaboration rows a page can hold about the subject.
async fn seed_rows(fx: &Fx, note: Uuid) {
    sqlx::query(
        "INSERT INTO notes.version (id, note_id, kind, doc_seq, state, authors, created_at, created_by)
         VALUES ($1, $2, 'agent_before', 1, 'x'::bytea, '[]'::jsonb, $3, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(note)
    .bind(fx.clock.now())
    .bind(user(ADMIN).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO notes.doc_request (id, note_id, kind, body, caller, created_at, deadline, result, finished_at)
         VALUES ($1, $2, 'apply_ops', $3, '{}'::jsonb, $4, $4, '{}'::jsonb, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(note)
    .bind(serde_json::json!({"ops": [{"markdown": format!("{NAME} wrote this")}]}))
    .bind(fx.clock.now())
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn agent_edit(fx: &Fx, note: Uuid, age_days: i64) -> Uuid {
    let id = Uuid::now_v7();
    let at = fx
        .clock
        .now()
        .as_jiff()
        .checked_sub(jiff::SignedDuration::from_hours(24 * age_days))
        .unwrap();
    sqlx::query(
        "INSERT INTO notes.agent_edit (id, note_id, actor, source_ref, ops, before, after_hashes,
             inserted, doc_seq_before, doc_seq_after, summary, created_at)
         VALUES ($1, $2, '{}'::jsonb, 'TH-1', $3, $4, '{}'::jsonb, $5, 1, 2, '{}'::jsonb, $6)",
    )
    .bind(id)
    .bind(note)
    .bind(serde_json::json!([{"op": "append", "markdown": format!("Hello {NAME}")}]))
    .bind(serde_json::json!({"blocks": [{"text": EMAIL}]}))
    .bind(vec![format!("{NAME} again")])
    .bind(wrapt_core::time::Timestamp::from_jiff(at))
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

async fn private_space(fx: &Fx, by: u128) -> Space {
    let cx = fx.cx_of(by).await;
    fx.service
        .list_spaces(&cx)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.kind == SpaceKind::Private)
        .expect("a private space")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shared_page_is_redacted_in_the_document_the_title_and_the_derived_rows() {
    let fx = Fx::new().await;
    let collab = Collab::leader(&fx.deps, fast()).await;
    let space = fx.workspace("Product").await;
    let page = fx
        .page_with(OTHER, &space, &format!("Call {NAME} back"), &text())
        .await;
    let quiet = fx
        .page_with(OTHER, &space, "Nothing personal", "No names here.")
        .await;
    let id = page.id.as_uuid();
    seed_rows(&fx, id).await;
    let edit = agent_edit(&fx, id, 1).await;
    // The page's text is in the document now, in the projection and in the raw update rows.
    assert!(raw_document(&fx, id).await.contains("rowan"));
    days(&fx, 60);

    let h = handler(&fx, &collab);
    let report = h
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject(),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();
    assert!(report.entries.len() >= 4, "{report:?}");

    // The document read from snapshot and updates has no match; the raw bytes neither.
    assert_clean(&loaded_markdown(&fx, id).await);
    assert_clean(&raw_document(&fx, id).await);
    assert!(
        loaded_markdown(&fx, id)
            .await
            .contains("The second block stays.")
    );
    // The projection and the titles are redacted.
    let (_, markdown, plain) = fx.projection(id).await;
    assert_clean(&markdown);
    assert_clean(&plain);
    let (title, graph) = titles(&fx, id).await;
    assert_eq!(
        (title.as_str(), graph.as_str()),
        ("Call [erased] back", "Call [erased] back")
    );
    // The derived and request rows are gone.
    for table in ["version", "doc_request"] {
        let n = count(
            &fx,
            &format!("SELECT count(*) FROM notes.{table} WHERE note_id = $1"),
            id,
        )
        .await;
        assert_eq!(n, 0, "{table}");
    }
    // The history keeps only the base of the current version: the redacted text, so a later
    // whole-page write can still be applied.
    let history: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT markdown FROM notes.projection_history WHERE note_id = $1")
            .bind(id)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(history.len(), 1);
    assert_clean(&String::from_utf8(zstd::decode_all(history[0].as_slice()).unwrap()).unwrap());
    // The agent edit's JSON is redacted, not deleted.
    let (ops, before, inserted): (serde_json::Value, serde_json::Value, Vec<String>) =
        sqlx::query_as("SELECT ops, before, inserted FROM notes.agent_edit WHERE id = $1")
            .bind(edit)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_clean(&format!("{ops}{before}{inserted:?}"));
    // The page nobody mentioned is untouched, and a second run changes nothing.
    assert_eq!(
        loaded_markdown(&fx, quiet.id.as_uuid()).await.trim(),
        "No names here."
    );
    let again = h
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject(),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0, "{again:?}");
    // No event carries the old text.
    let events: Vec<String> = sqlx::query_scalar("SELECT to_jsonb(o)::text FROM events.outbox o")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    for e in events {
        assert!(!e.to_lowercase().contains("rowan.vale"), "{e}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_in_a_restricted_space_is_redacted_by_the_system_caller() {
    let fx = Fx::new().await;
    let collab = Collab::leader(&fx.deps, fast()).await;
    let space = fx.restricted(OTHER, "Board").await;
    let page = fx
        .page_with(OTHER, &space, &format!("{NAME} review"), &text())
        .await;
    let id = page.id.as_uuid();
    days(&fx, 60);
    // The subject is no member of the space: no person of theirs could have edited it.
    handler(&fx, &collab)
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject(),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();
    assert_clean(&loaded_markdown(&fx, id).await);
    assert_clean(&raw_document(&fx, id).await);
    assert_eq!(titles(&fx, id).await.0, "[erased] review");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_redacted_for_one_subject_can_be_redacted_again_for_another() {
    // Found by the SV7 end-to-end restore proof: the first erasure deleted every
    // `projection_history` row of the page, including the base of its current version, so the
    // next `ReplaceAll` (a second erasure, or a restore replaying two) was refused with a
    // conflict, again and again.
    let fx = Fx::new().await;
    let collab = Collab::leader(&fx.deps, fast()).await;
    let space = fx.workspace("Sales").await;
    let page = fx
        .page_with(
            OTHER,
            &space,
            "Renewal",
            &format!(
                "{}\n\nJuno Park (juno.park@client.example) is the buyer.",
                text()
            ),
        )
        .await;
    let id = page.id.as_uuid();
    days(&fx, 60);
    let h = handler(&fx, &collab);
    h.erase(
        &pcx(&fx, LegalHolds::empty()),
        &subject(),
        EraseMode::Pseudonymize,
    )
    .await
    .unwrap();
    let mut second = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    second.emails = vec!["juno.park@client.example".to_owned()];
    second.names = vec!["Juno Park".to_owned()];
    let report = h
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &second.normalized(),
            EraseMode::Delete,
        )
        .await
        .unwrap();
    assert_eq!(
        entry_of(&report, "notes.doc_snapshot", &EraseAction::Redacted),
        1
    );
    let markdown = loaded_markdown(&fx, id).await.to_lowercase();
    for needle in ["rowan", "wrapt.example", "juno", "client.example"] {
        assert!(
            !markdown.contains(needle),
            "{needle} is still in: {markdown}"
        );
    }
    assert!(markdown.contains("the second block stays"));
    // No older text survives in the history: it holds at most the current, redacted version.
    let history: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT markdown FROM notes.projection_history WHERE note_id = $1")
            .bind(id)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert!(history.len() <= 1, "{} history rows", history.len());
    for packed in history {
        let text = String::from_utf8(zstd::decode_all(packed.as_slice()).unwrap())
            .unwrap()
            .to_lowercase();
        assert!(!text.contains("rowan") && !text.contains("juno"), "{text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trashed_page_is_redacted_too() {
    let fx = Fx::new().await;
    let collab = Collab::leader(&fx.deps, fast()).await;
    let space = fx.workspace("Product").await;
    let page = fx
        .page_with(OTHER, &space, &format!("{NAME} draft"), &text())
        .await;
    let id = page.id.as_uuid();
    fx.service
        .trash(&fx.cx_of(OTHER).await, &page.key)
        .await
        .unwrap();
    days(&fx, 5);
    handler(&fx, &collab)
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject(),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();
    assert_clean(&raw_document(&fx, id).await);
    let (_, markdown, plain) = fx.projection(id).await;
    assert_clean(&markdown);
    assert_clean(&plain);
    assert_eq!(titles(&fx, id).await.0, "[erased] draft");
    // Restoring brings the redacted text back.
    fx.service
        .restore(&fx.cx_of(OTHER).await, &page.key)
        .await
        .unwrap();
    assert!(
        loaded_markdown(&fx, id)
            .await
            .contains("The second block stays.")
    );
    assert_clean(&loaded_markdown(&fx, id).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_mode_purges_the_private_space_with_its_files_and_removes_memberships() {
    let fx = Fx::new().await;
    let collab = Collab::leader(&fx.deps, fast()).await;
    let private = private_space(&fx, SUBJECT).await;
    let root = fx.page_with(SUBJECT, &private, "My notes", &text()).await;
    let child = fx
        .child(SUBJECT, &private, Some(&root), "Trashed one")
        .await;
    fx.service
        .trash(&fx.cx_of(SUBJECT).await, &child.key)
        .await
        .unwrap();
    let board = fx.restricted(OTHER, "Board").await;
    fx.member(&board, OTHER, SUBJECT, SpaceRole::Editor).await;
    let shared = fx.workspace("Product").await;
    let kept = fx.page_with(OTHER, &shared, "Plan", "Plain text.").await;
    fx.eraser
        .pending
        .store(3, std::sync::atomic::Ordering::SeqCst);

    let report = handler(&fx, &collab)
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject(),
            EraseMode::Delete,
        )
        .await
        .unwrap();
    // Both pages (the live one and the one in the trash, whatever its age) are gone, leaves
    // first, with their files erased through the eraser.
    assert_eq!(
        entry_of(&report, "notes.note", &EraseAction::Deleted),
        2,
        "{report:?}"
    );
    assert_eq!(
        fx.eraser.erased(),
        vec![child.id.as_uuid(), root.id.as_uuid()]
    );
    for page in [&root, &child] {
        assert_eq!(
            count(
                &fx,
                "SELECT count(*) FROM notes.note WHERE id = $1",
                page.id.as_uuid()
            )
            .await,
            0
        );
    }
    // The unfinished store deletions are reported as pending (Review M4).
    let pending: u64 = report.pending.iter().map(|p| p.count).sum();
    assert_eq!(pending, 6, "{report:?}");
    assert!(report.pending.iter().all(|p| p.store == "files.object"));
    // The memberships are gone; others' pages are untouched.
    let members: i64 =
        sqlx::query_scalar("SELECT count(*) FROM notes.space_member WHERE user_id = $1")
            .bind(user(SUBJECT).as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(members, 0);
    assert_eq!(
        entry_of(&report, "notes.space_member", &EraseAction::Deleted),
        1
    );
    assert_eq!(
        loaded_markdown(&fx, kept.id.as_uuid()).await.trim(),
        "Plain text."
    );
    // A rerun finds nothing to do.
    let again = handler(&fx, &collab)
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject(),
            EraseMode::Delete,
        )
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0, "{again:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn pseudonymize_mode_keeps_the_private_space_but_redacts_it() {
    let fx = Fx::new().await;
    let collab = Collab::leader(&fx.deps, fast()).await;
    let private = private_space(&fx, SUBJECT).await;
    let page = fx.page_with(SUBJECT, &private, "My notes", &text()).await;
    days(&fx, 60);
    handler(&fx, &collab)
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject(),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM notes.note WHERE id = $1",
            page.id.as_uuid()
        )
        .await,
        1
    );
    assert_clean(&raw_document(&fx, page.id.as_uuid()).await);
    assert_clean(&loaded_markdown(&fx, page.id.as_uuid()).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_page_is_retained_and_reported() {
    let fx = Fx::new().await;
    let collab = Collab::leader(&fx.deps, fast()).await;
    let space = fx.workspace("Product").await;
    let page = fx
        .page_with(OTHER, &space, &format!("{NAME} dispute"), &text())
        .await;
    let id = page.id.as_uuid();
    let free = fx
        .page_with(OTHER, &space, &format!("{NAME} free"), &text())
        .await;
    days(&fx, 60);
    let report = handler(&fx, &collab)
        .erase(
            &pcx(&fx, LegalHolds::new([id])),
            &subject(),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();
    assert_eq!(entry_of(&report, "notes.note", &held()), 1, "{report:?}");
    // The held page is untouched; the other one is redacted.
    assert!(loaded_markdown(&fx, id).await.contains(NAME));
    assert_eq!(titles(&fx, id).await.0, format!("{NAME} dispute"));
    assert_clean(&loaded_markdown(&fx, free.id.as_uuid()).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_page_in_the_private_space_survives_delete_mode() {
    let fx = Fx::new().await;
    let collab = Collab::leader(&fx.deps, fast()).await;
    let private = private_space(&fx, SUBJECT).await;
    let kept = fx.page_with(SUBJECT, &private, "Evidence", "Plain.").await;
    let gone = fx.page_with(SUBJECT, &private, "Scratch", "Plain.").await;
    let report = handler(&fx, &collab)
        .erase(
            &pcx(&fx, LegalHolds::new([kept.id.as_uuid()])),
            &subject(),
            EraseMode::Delete,
        )
        .await
        .unwrap();
    assert_eq!(
        entry_of(&report, "notes.note", &EraseAction::Deleted),
        1,
        "{report:?}"
    );
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM notes.note WHERE id = $1",
            kept.id.as_uuid()
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM notes.note WHERE id = $1",
            gone.id.as_uuid()
        )
        .await,
        0
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn expire_runs_the_trash_and_agent_edit_rules_and_skips_held_pages() {
    let fx = Fx::new().await;
    let collab = Collab::leader(&fx.deps, fast()).await;
    let space = fx.workspace("Product").await;
    let held_page = fx.note(OTHER, &space, "Held").await;
    let free = fx.note(OTHER, &space, "Free").await;
    let cx = fx.cx_of(OTHER).await;
    fx.service.trash(&cx, &held_page.key).await.unwrap();
    fx.service.trash(&cx, &free.key).await.unwrap();
    let held_edit = agent_edit(&fx, held_page.id.as_uuid(), 0).await;
    let live = fx.note(OTHER, &space, "Live").await;
    let live_edit = agent_edit(&fx, live.id.as_uuid(), 0).await;
    days(&fx, 91);
    let holds = LegalHolds::new([held_page.id.as_uuid()]);

    // `notes.housekeeping` no longer purges the trash or the agent edits.
    let report = fx.run_housekeeping().await;
    assert_eq!(report.retried, 0, "{report:?}");
    assert!(fx.eraser.erased().is_empty());
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM notes.note WHERE id = $1",
            free.id.as_uuid()
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM notes.agent_edit WHERE id = $1",
            live_edit
        )
        .await,
        1
    );

    let done = expire(&fx, &collab, holds).await;
    let deleted = |rule: &str| {
        done.entries
            .iter()
            .filter(|e| e.rule == rule)
            .map(|e| e.deleted)
            .sum::<u64>()
    };
    assert_eq!(deleted("notes.trash"), 1, "{done:?}");
    assert_eq!(deleted("notes.agent_edit"), 1, "{done:?}");
    assert_eq!(fx.eraser.erased(), vec![free.id.as_uuid()]);
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM notes.note WHERE id = $1",
            held_page.id.as_uuid()
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM notes.note WHERE id = $1",
            free.id.as_uuid()
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM notes.agent_edit WHERE id = $1",
            held_edit
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM notes.agent_edit WHERE id = $1",
            live_edit
        )
        .await,
        0
    );

    // Released, the held page goes at the next sweep.
    let done = expire(&fx, &collab, LegalHolds::empty()).await;
    assert!(done.total_deleted() >= 1, "{done:?}");
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM notes.note WHERE id = $1",
            held_page.id.as_uuid()
        )
        .await,
        0
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn find_and_export_answer_for_the_subject_and_refuse_everyone_else() {
    let fx = Fx::new().await;
    let collab = Collab::leader(&fx.deps, fast()).await;
    let private = private_space(&fx, SUBJECT).await;
    let mine = fx
        .page_with(SUBJECT, &private, "My notes", "Private words.")
        .await;
    let space = fx.workspace("Product").await;
    let shared = fx
        .page_with(SUBJECT, &space, "Shared plan", "Shared words.")
        .await;
    let _other = fx.page_with(OTHER, &space, "Not theirs", "Nothing.").await;
    let h = handler(&fx, &collab);
    let cx = pcx(&fx, LegalHolds::empty());

    let found = h.find(&cx, &subject()).await.unwrap();
    assert!(
        found
            .iter()
            .any(|f| f.store == "notes.note" && f.relation == "created_by" && f.count == 2)
    );
    assert!(
        found
            .iter()
            .any(|f| f.store == "notes.space" && f.relation == "private_owner")
    );

    let bundle = h.export(&cx, &subject()).await.unwrap();
    assert_eq!(bundle.module, "notes");
    let rows = &bundle
        .sections
        .iter()
        .find(|s| s.store == "notes.note")
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 2, "{bundle:?}");
    let private_row = rows.iter().find(|r| r.data["ref"] == mine.key).unwrap();
    assert!(
        private_row.data["markdown"]
            .as_str()
            .unwrap()
            .contains("Private words.")
    );
    let acl = private_row.acl.as_ref().unwrap();
    assert_eq!(acl.visibility, RowVisibility::Restricted);
    assert_eq!(acl.principals, vec![user(SUBJECT).as_uuid()]);
    let shared_row = rows.iter().find(|r| r.data["ref"] == shared.key).unwrap();
    assert!(
        shared_row.data.get("markdown").is_none(),
        "shared content is not exported"
    );
    assert_eq!(
        shared_row.acl.as_ref().unwrap().visibility,
        RowVisibility::Org
    );

    // A caller that is not the system is refused by every operation.
    let person = PrivacyCtx {
        ctx: fx.cx_of(ADMIN).await,
        holds: LegalHolds::empty(),
        request: None,
    };
    assert_eq!(
        h.find(&person, &subject()).await.unwrap_err(),
        PrivacyError::Forbidden
    );
    assert_eq!(
        h.export(&person, &subject()).await.unwrap_err(),
        PrivacyError::Forbidden
    );
    assert_eq!(
        h.erase(&person, &subject(), EraseMode::Delete)
            .await
            .unwrap_err(),
        PrivacyError::Forbidden
    );
    let c = cutoffs(&fx, LegalHolds::empty());
    assert_eq!(
        h.expire(&person, &c).await.unwrap_err(),
        PrivacyError::Forbidden
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_entry_lists_every_notes_table() {
    let fx = Fx::new().await;
    let collab = Collab::leader(&fx.deps, fast()).await;
    let entry = privacy_entry(Arc::new(handler(&fx, &collab)), 90);
    let listed: std::collections::BTreeSet<&str> = entry
        .categories
        .iter()
        .flat_map(|c| c.stores.iter().copied())
        .chain(entry.not_personal.iter().copied())
        .collect();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT 'notes.' || table_name FROM information_schema.tables
         WHERE table_schema = 'notes' AND table_type = 'BASE TABLE'
           AND table_name NOT LIKE '\\_%'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    for table in tables {
        assert!(
            listed.contains(table.as_str()),
            "{table} is not in the entry"
        );
    }
    let rules: Vec<&str> = entry.retention.iter().map(|r| r.key).collect();
    assert!(
        rules.contains(&"notes.trash")
            && rules.contains(&"notes.agent_edit")
            && rules.contains(&"notes.version")
    );
}

/// Review M2: a name that only an old version and an old projection hold (the update rows are
/// long compacted, the current text is clean) is still found, erased and gone from the history.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_survives_only_in_the_history_stores_is_found_and_erased() {
    let fx = Fx::new().await;
    let collab = Collab::leader(&fx.deps, fast()).await;
    let space = fx.workspace("Product").await;
    let h = handler(&fx, &collab);
    let cx = pcx(&fx, LegalHolds::empty());

    // A donor page supplies the Yjs state that names the subject; it is erased right away.
    let donor = fx.page_with(OTHER, &space, "Donor", &text()).await;
    let loaded = load_document(&fx.deps.db, donor.id.as_uuid(), &LoadOptions::default())
        .await
        .unwrap();
    let old_state = zstd::encode_all(
        wrapt_doc_format::yjs::encode_state(&loaded.doc).as_slice(),
        3,
    )
    .unwrap();
    h.erase(&cx, &subject(), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert!(h.find(&cx, &subject()).await.unwrap().is_empty());

    // The page's current text is clean; only its history rows name the subject.
    let page = fx.page_with(OTHER, &space, "Plan", "No names here.").await;
    let id = page.id.as_uuid();
    sqlx::query(
        "INSERT INTO notes.version (id, note_id, kind, doc_seq, state, authors, created_at, created_by)
         VALUES ($1, $2, 'agent_before', 1, $3, '[]'::jsonb, $4, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(&old_state)
    .bind(fx.clock.now())
    .bind(user(ADMIN).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO notes.projection_history (note_id, doc_seq, markdown, block_index, created_at)
         VALUES ($1, 0, $2, '[]'::jsonb, $3)",
    )
    .bind(id)
    .bind(zstd::encode_all(text().as_bytes(), 3).unwrap())
    .bind(fx.clock.now())
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert_clean(&loaded_markdown(&fx, id).await);

    let found = h.find(&cx, &subject()).await.unwrap();
    assert!(
        found
            .iter()
            .any(|f| f.store == "notes.note" && f.relation == "text" && f.count == 1),
        "{found:?}"
    );
    h.erase(&cx, &subject(), EraseMode::Pseudonymize)
        .await
        .unwrap();

    let versions: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT state FROM notes.version WHERE note_id = $1")
            .bind(id)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert!(versions.is_empty());
    let history: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT markdown FROM notes.projection_history WHERE note_id = $1")
            .bind(id)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    for packed in history {
        assert_clean(&String::from_utf8(zstd::decode_all(packed.as_slice()).unwrap()).unwrap());
    }
    assert_clean(&raw_document(&fx, id).await);
    assert!(h.find(&cx, &subject()).await.unwrap().is_empty());
}

#[allow(dead_code)]
fn unused(_: Note) {}

// ---- `notes.version`: page versions expire after 90 days ----

const VERSION_RULE: &str = "notes.version";

/// A page version (an agent before-image) created `age_days` before the fixture clock.
async fn version(fx: &Fx, note: Uuid, age_days: i64) -> Uuid {
    let id = Uuid::now_v7();
    let at = fx
        .clock
        .now()
        .as_jiff()
        .checked_sub(jiff::SignedDuration::from_hours(24 * age_days))
        .unwrap();
    sqlx::query(
        "INSERT INTO notes.version (id, note_id, kind, doc_seq, state, authors, created_at, created_by)
         VALUES ($1, $2, 'agent_before', 1, $3, '[]'::jsonb, $4, $5)",
    )
    .bind(id)
    .bind(note)
    .bind(vec![0_u8, 1, 2])
    .bind(wrapt_core::time::Timestamp::from_jiff(at))
    .bind(user(OTHER).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

/// `expire` with the `notes.version` rule at `days` (`None`: the rule is off, as at 0 days).
async fn expire_versions(fx: &Fx, collab: &Collab, holds: LegalHolds, days: Option<i64>) {
    let mut cutoffs = cutoffs(fx, holds);
    cutoffs.before.remove(VERSION_RULE);
    if let Some(days) = days {
        let at = fx
            .clock
            .now()
            .as_jiff()
            .checked_sub(jiff::SignedDuration::from_hours(24 * days))
            .unwrap();
        cutoffs.before.insert(
            VERSION_RULE.to_owned(),
            wrapt_core::time::Timestamp::from_jiff(at),
        );
    }
    handler(fx, collab)
        .expire(&pcx(fx, cutoffs.holds.clone()), &cutoffs)
        .await
        .unwrap();
}

async fn version_exists(fx: &Fx, id: Uuid) -> bool {
    count(fx, "SELECT count(*) FROM notes.version WHERE id = $1", id).await == 1
}

#[tokio::test(flavor = "multi_thread")]
async fn expire_deletes_old_versions_and_keeps_young_and_held_ones() {
    let fx = Fx::new().await;
    let collab = Collab::leader(&fx.deps, fast()).await;
    let space = fx.workspace("Product").await;
    let page = fx.note(OTHER, &space, "Plain").await;
    let held_page = fx.note(OTHER, &space, "Held").await;
    let (old, young) = (
        version(&fx, page.id.as_uuid(), 100).await,
        version(&fx, page.id.as_uuid(), 10).await,
    );
    let held_old = version(&fx, held_page.id.as_uuid(), 100).await;

    expire_versions(
        &fx,
        &collab,
        LegalHolds::new([held_page.id.as_uuid()]),
        Some(90),
    )
    .await;

    assert!(!version_exists(&fx, old).await, "the old version goes");
    assert!(version_exists(&fx, young).await, "a young version stays");
    assert!(
        version_exists(&fx, held_old).await,
        "a held page's version stays"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn expire_at_zero_days_keeps_every_version() {
    let fx = Fx::new().await;
    let collab = Collab::leader(&fx.deps, fast()).await;
    let space = fx.workspace("Product").await;
    let page = fx.note(OTHER, &space, "Plain").await;
    let old = version(&fx, page.id.as_uuid(), 4000).await;

    expire_versions(&fx, &collab, LegalHolds::empty(), None).await;

    assert!(version_exists(&fx, old).await);
}

/// Page shares (NTS-FR-91): the subject's bundle names the shares and not the pages of others,
/// and an erasure takes the subject's access away and leaves the pages.
#[tokio::test(flavor = "multi_thread")]
async fn shares_are_found_exported_by_reference_and_erased_with_the_access() {
    let fx = Fx::new().await;
    let collab = Collab::leader(&fx.deps, fast()).await;
    let theirs = private_space(&fx, OTHER).await;
    let page = fx
        .page_with(OTHER, &theirs, "Nightjar offer", "Osprey words.")
        .await;
    let below = fx
        .child(OTHER, &theirs, Some(&page), "Nightjar appendix")
        .await;
    fx.share(OTHER, &page, SUBJECT, "editor").await;
    let mine = private_space(&fx, SUBJECT).await;
    let given = fx.note(SUBJECT, &mine, "Given").await;
    fx.share(SUBJECT, &given, 4, "viewer").await;
    // A sub-page the subject made in somebody else's private page: theirs to find, not to copy.
    let made = fx
        .service
        .create(
            &fx.cx_of(SUBJECT).await,
            crate::support::pages::create(&theirs, Some(&page), "Made there"),
        )
        .await
        .unwrap();

    let h = handler(&fx, &collab);
    let cx = pcx(&fx, LegalHolds::empty());
    let found = h.find(&cx, &subject()).await.unwrap();
    for relation in ["shared_with", "shared_by"] {
        assert!(
            found
                .iter()
                .any(|f| f.store == "notes.page_share" && f.relation == relation && f.count == 1),
            "{relation}: {found:?}"
        );
    }
    let bundle = h.export(&cx, &subject()).await.unwrap();
    let shares = bundle
        .sections
        .iter()
        .find(|s| s.store == "notes.page_share")
        .unwrap();
    let rows: Vec<(&str, &str)> = shares
        .rows
        .iter()
        .map(|r| {
            (
                r.data["ref"].as_str().unwrap(),
                r.data["relation"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            (page.key.as_str(), "shared with"),
            (given.key.as_str(), "shared by")
        ]
    );
    let text = format!("{bundle:?}");
    for hidden in ["Nightjar", "Osprey"] {
        assert!(!text.contains(hidden), "{hidden} in {text}");
    }

    let before = fx.caller(SUBJECT).await;
    let report = h.erase(&cx, &subject(), EraseMode::Delete).await.unwrap();
    assert_eq!(
        entry_of(&report, "notes.page_share", &EraseAction::Deleted),
        1,
        "{report:?}"
    );
    for key in [&page.key, &below.key, &made.key] {
        assert_eq!(before.get(&format!("/api/v1/notes/{key}")).await.0, 404);
    }
    // The other person keeps the pages; the subject's own went with their share.
    assert_eq!(fx.caller(OTHER).await.shared().await, Vec::<String>::new());
    assert_eq!(
        loaded_markdown(&fx, page.id.as_uuid()).await.trim(),
        "Osprey words."
    );
    assert_eq!(fx.caller(4).await.shared().await, Vec::<String>::new());
    fx.assert_acls().await;
}
