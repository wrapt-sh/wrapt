//! The demo dataset in Notes (OS6f, ADR-0120 section 7). Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_notes_api::{NotePatch, NotesError};

use crate::support::pages::create;
use crate::support::{ADMIN, Fx};

const COUNT: u32 = 4;

async fn tags(f: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM notes.demo_record")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn live_pages(f: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM notes.note WHERE deleted_at IS NULL")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn key_of(f: &Fx, slug: &str) -> String {
    sqlx::query_scalar("SELECT entity_key FROM notes.demo_record WHERE slug = $1")
        .bind(slug)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn id_of(f: &Fx, key: &str) -> uuid::Uuid {
    sqlx::query_scalar("SELECT id FROM notes.note WHERE number = $1")
        .bind(key.trim_start_matches("N-").parse::<i64>().unwrap())
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn trashed(f: &Fx, key: &str) -> bool {
    sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM notes.note WHERE number = $1")
        .bind(key.trim_start_matches("N-").parse::<i64>().unwrap())
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn apply_creates_the_documented_pages_all_tagged_in_the_first_project() {
    let f = Fx::new().await;
    let cx = f.cx_of(ADMIN).await;
    assert_eq!(wrapt_notes::apply_demo(&f.deps, &cx).await.unwrap(), COUNT);
    assert_eq!(tags(&f).await, i64::from(COUNT));
    assert_eq!(live_pages(&f).await, i64::from(COUNT));
    let outside: i64 =
        sqlx::query_scalar("SELECT count(*) FROM notes.note WHERE project_id IS DISTINCT FROM $1")
            .bind(wrapt_projects_api::DEFAULT_PROJECT_ID)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(outside, 0);
    let welcome = key_of(&f, "welcome").await;
    let child: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM notes.note c JOIN notes.note p ON p.id = c.parent_id WHERE p.number = $1",
    )
    .bind(welcome.trim_start_matches("N-").parse::<i64>().unwrap())
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert!(child >= 1, "the welcome page has a child");
    assert_eq!(
        wrapt_notes::demo_status(&f.deps).await.unwrap(),
        u64::from(COUNT)
    );
}

#[tokio::test]
async fn a_second_apply_creates_nothing() {
    let f = Fx::new().await;
    let cx = f.cx_of(ADMIN).await;
    wrapt_notes::apply_demo(&f.deps, &cx).await.unwrap();
    assert_eq!(wrapt_notes::apply_demo(&f.deps, &cx).await.unwrap(), 0);
    assert_eq!(tags(&f).await, i64::from(COUNT));
    assert_eq!(live_pages(&f).await, i64::from(COUNT));
}

#[tokio::test]
async fn two_concurrent_applies_create_each_slug_once() {
    let f = Fx::new().await;
    let (a, b) = (f.cx_of(ADMIN).await, f.cx_of(ADMIN).await);
    let (x, y) = tokio::join!(
        wrapt_notes::apply_demo(&f.deps, &a),
        wrapt_notes::apply_demo(&f.deps, &b)
    );
    assert_eq!(x.unwrap() + y.unwrap(), COUNT);
    assert_eq!(tags(&f).await, i64::from(COUNT));
    assert_eq!(live_pages(&f).await, i64::from(COUNT));
}

#[tokio::test]
async fn remove_leaves_no_live_demo_page_and_no_tag() {
    let f = Fx::new().await;
    let cx = f.cx_of(ADMIN).await;
    wrapt_notes::apply_demo(&f.deps, &cx).await.unwrap();
    let out = wrapt_notes::remove_demo(&f.deps, &cx).await.unwrap();
    assert_eq!((out.removed, out.kept), (COUNT, 0));
    assert_eq!(tags(&f).await, 0);
    assert_eq!(live_pages(&f).await, 0);
    // A re-apply after removal creates fresh pages in the same space.
    assert_eq!(wrapt_notes::apply_demo(&f.deps, &cx).await.unwrap(), COUNT);
    assert_eq!(live_pages(&f).await, i64::from(COUNT));
}

#[tokio::test]
async fn a_page_a_person_edited_is_kept_with_its_parents_and_its_tag_dropped() {
    let f = Fx::new().await;
    let cx = f.cx_of(ADMIN).await;
    wrapt_notes::apply_demo(&f.deps, &cx).await.unwrap();
    let key = key_of(&f, "getting-started").await;
    let page = f.service.get(&cx, &key).await.unwrap();
    f.service
        .update(
            &cx,
            &key,
            NotePatch {
                title: Some("My own title".into()),
                ..Default::default()
            },
            Some(page.version),
        )
        .await
        .unwrap();
    let out = wrapt_notes::remove_demo(&f.deps, &cx).await.unwrap();
    // The edited page stays; so does its parent, whose trash would take the edited page along.
    assert_eq!(out.kept, 2);
    assert_eq!(out.removed, COUNT - 2);
    assert_eq!(tags(&f).await, 0);
    assert!(!trashed(&f, &key).await);
    assert!(!trashed(&f, &key_of_welcome_after(&f).await).await);
}

async fn key_of_welcome_after(f: &Fx) -> String {
    sqlx::query_scalar("SELECT 'N-' || number FROM notes.note WHERE title = 'Welcome'")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_page_created_by_a_person_is_untouched() {
    let f = Fx::new().await;
    let cx = f.cx_of(ADMIN).await;
    let space = f.workspace("My own space").await;
    let mine = f.note(2, &space, "My page").await;
    wrapt_notes::apply_demo(&f.deps, &cx).await.unwrap();
    wrapt_notes::remove_demo(&f.deps, &cx).await.unwrap();
    assert!(!trashed(&f, &mine.key).await);
    assert_eq!(live_pages(&f).await, 1);
}

#[tokio::test]
async fn a_demo_page_with_a_person_made_child_is_kept() {
    let f = Fx::new().await;
    let cx = f.cx_of(ADMIN).await;
    wrapt_notes::apply_demo(&f.deps, &cx).await.unwrap();
    let welcome = f
        .service
        .get(&cx, &key_of(&f, "welcome").await)
        .await
        .unwrap();
    let space = f
        .service
        .list_spaces(&cx)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.id == welcome.space.id)
        .unwrap();
    let child = f
        .service
        .create(&cx, create(&space, Some(&welcome), "Added by a person"))
        .await
        .unwrap();
    let out = wrapt_notes::remove_demo(&f.deps, &cx).await.unwrap();
    assert_eq!(out.kept, 1);
    assert_eq!(out.removed, COUNT - 1);
    assert!(!trashed(&f, &welcome.key).await);
    assert!(!trashed(&f, &child.key).await);
    assert_eq!(tags(&f).await, 0);
}

#[tokio::test]
async fn an_edit_before_the_projection_keeps_the_page() {
    let f = Fx::new().await;
    let cx = f.cx_of(ADMIN).await;
    wrapt_notes::apply_demo(&f.deps, &cx).await.unwrap();
    let key = key_of(&f, "welcome").await;
    let id = id_of(&f, &key).await;
    let before = f.version_of(id).await.0;
    // A collaborative flush: the sequence moves, the version does not (no projection yet).
    let update = f.append_update(id, "A line a person added.").await;
    f.write_update(id, 2, &update, false).await;
    assert_eq!(f.version_of(id).await.0, before);
    let out = wrapt_notes::remove_demo(&f.deps, &cx).await.unwrap();
    assert_eq!(out.kept, 1);
    assert!(!trashed(&f, &key).await);
    assert_eq!(tags(&f).await, 0);
}

#[tokio::test]
async fn an_edit_between_the_check_and_the_removal_keeps_the_page() {
    let f = Fx::new().await;
    let cx = f.cx_of(ADMIN).await;
    wrapt_notes::apply_demo(&f.deps, &cx).await.unwrap();
    // The leaf page is first in reverse creation order; hold its document barrier while a flush
    // is in progress, as the collaboration writer does.
    let key = key_of(&f, "glossary").await;
    let id = id_of(&f, &key).await;
    let update = f.append_update(id, "A late line.").await;
    let mut tx = f.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('notes.doc:' || $1, 0))")
        .bind(id.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let (deps, cx2) = (f.deps.clone(), f.cx_of(ADMIN).await);
    let removal = tokio::spawn(async move { wrapt_notes::remove_demo(&deps, &cx2).await });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    sqlx::query(
        "INSERT INTO notes.doc_update (note_id, update, actor_ids, created_at) \
         VALUES ($1, $2, ARRAY[$3]::uuid[], now())",
    )
    .bind(id)
    .bind(update)
    .bind(crate::support::user(2).as_uuid())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let out = removal.await.unwrap().unwrap();
    assert!(out.kept >= 1, "{out:?}");
    assert!(!trashed(&f, &key).await);
}

#[tokio::test]
async fn a_fenced_module_answers_unavailable() {
    let f = Fx::new().await;
    let cx = f.cx_of(ADMIN).await;
    sqlx::query("UPDATE notes.purge_fence SET purging_since = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert_eq!(
        wrapt_notes::apply_demo(&f.deps, &cx).await,
        Err(NotesError::Unavailable)
    );
    assert_eq!(
        wrapt_notes::remove_demo(&f.deps, &cx).await.map(|_| ()),
        Err(NotesError::Unavailable)
    );
    assert_eq!(
        wrapt_notes::demo_status(&f.deps).await,
        Err(NotesError::Unavailable)
    );
}

/// A person edit lands right after the first page committed (a deferred trigger stands in), before
/// the seeder tags it.
#[tokio::test]
async fn an_edit_right_after_the_create_is_not_adopted_by_the_tag() {
    let f = Fx::new().await;
    let cx = f.cx_of(ADMIN).await;
    sqlx::raw_sql(
        "CREATE FUNCTION notes.test_person_edit() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN \
           IF (SELECT count(*) FROM notes.note) = 1 THEN \
             UPDATE notes.note SET version = version + 1 WHERE id = NEW.id; \
           END IF; \
           RETURN NULL; \
         END $$; \
         CREATE CONSTRAINT TRIGGER test_person_edit AFTER INSERT ON notes.note \
           DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION notes.test_person_edit()",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    wrapt_notes::apply_demo(&f.deps, &cx).await.unwrap();
    let edited: String = sqlx::query_scalar(
        "SELECT d.entity_key FROM notes.demo_record d ORDER BY d.created_at LIMIT 1",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    let out = wrapt_notes::remove_demo(&f.deps, &cx).await.unwrap();
    assert!(out.kept >= 1, "{out:?}");
    assert!(!trashed(&f, &edited).await, "the edit is not deleted");
    assert_eq!(tags(&f).await, 0);
}
