//! Purging old trash (plan D4): the `notes.trash` sweeper rule (`NotesPrivacy::expire`) erases a page's attachments through the
//! files eraser, then deletes its rows, graph entity and the page, leaves first; a failure in
//! either step leaves the page and the next run finishes it; reruns are no-ops.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_notes_api::{Note, NotesError};

use crate::support::Fx;

const EDITOR: u128 = 2;

async fn count(fx: &Fx, sql: &str, id: Uuid) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

fn days(fx: &Fx, n: i64) {
    fx.clock.advance(jiff::SignedDuration::from_hours(24 * n));
}

async fn rows_left(fx: &Fx, note: &Note) -> i64 {
    let id = note.id.as_uuid();
    let mut total = 0;
    for table in [
        "notes.note WHERE id",
        "notes.doc_update WHERE note_id",
        "notes.projection WHERE note_id",
        "notes.projection_history WHERE note_id",
    ] {
        total += count(fx, &format!("SELECT count(*) FROM {table} = $1"), id).await;
    }
    total
}

#[tokio::test]
async fn old_trash_is_purged_leaves_first_with_attachments_erased_first() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let root = fx.note(EDITOR, &space, "Root").await;
    let child = fx.child(EDITOR, &space, Some(&root), "Child").await;
    let keep = fx.note(EDITOR, &space, "Keep").await;
    let cx = fx.cx_of(EDITOR).await;
    fx.service.trash(&cx, &root.key).await.unwrap();

    // Younger than 30 days: nothing happens. (The child's `notes.child_block` job, enqueued when
    // it was created, finds the child trashed and completes without a document change.)
    days(&fx, 29);
    fx.run_housekeeping().await;
    assert_eq!(fx.sweep().await.total_deleted(), 0);
    assert!(fx.eraser.erased().is_empty());
    assert_eq!(rows_left(&fx, &root).await, 4);

    days(&fx, 2);
    // `notes.housekeeping` leaves the trash to the sweeper.
    let report = fx.run_housekeeping().await;
    assert_eq!(report.retried, 0, "{report:?}");
    assert!(fx.eraser.erased().is_empty());
    assert_eq!(fx.sweep().await.total_deleted(), 2);
    // The attachments of each page were erased, the leaf before its parent.
    assert_eq!(
        fx.eraser.erased(),
        vec![child.id.as_uuid(), root.id.as_uuid()]
    );
    for page in [&root, &child] {
        assert_eq!(rows_left(&fx, page).await, 0, "{}", page.key);
        // The graph entity is purged: the key stays reserved, the title is gone.
        let (state, title): (String, String) =
            sqlx::query_as("SELECT state, title FROM graph.entity WHERE id = $1")
                .bind(page.id.as_uuid())
                .fetch_one(fx.test.admin())
                .await
                .unwrap();
        assert_eq!((state.as_str(), title.as_str()), ("purged", ""));
    }
    // The page that was never trashed is untouched.
    assert_eq!(rows_left(&fx, &keep).await, 4);
    let purged = fx.events_of("notes.note.purged").await;
    assert_eq!(purged.len(), 2);
    assert_eq!(purged[0]["subject_ref"], child.key);
    assert_eq!(purged[1]["subject_ref"], root.key);

    // A rerun is a no-op.
    assert_eq!(fx.sweep().await.total_deleted(), 0);
    assert_eq!(fx.eraser.erased().len(), 2);
    assert_eq!(fx.events_of("notes.note.purged").await.len(), 2);
}

#[tokio::test]
async fn a_failing_erasure_fails_the_job_and_leaves_the_page_until_it_succeeds() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.note(EDITOR, &space, "Page").await;
    fx.service
        .trash(&fx.cx_of(EDITOR).await, &page.key)
        .await
        .unwrap();
    days(&fx, 31);
    fx.eraser
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(
        fx.try_sweep().await.is_err(),
        "the sweep fails and is retried"
    );
    assert_eq!(rows_left(&fx, &page).await, 4, "nothing was deleted");
    assert!(fx.events_of("notes.note.purged").await.is_empty());
    // The claim was committed before the erase: the page is hidden and cannot be restored.
    let cx = fx.cx_of(EDITOR).await;
    assert!(claimed(&fx, page.id.as_uuid()).await);
    assert_eq!(
        fx.service.restore(&cx, &page.key).await.unwrap_err(),
        NotesError::NotFound
    );
    assert!(fx.service.trash_list(&cx).await.unwrap().is_empty());

    fx.eraser
        .fail
        .store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(fx.sweep().await.total_deleted(), 1);
    assert_eq!(rows_left(&fx, &page).await, 0);
    assert_eq!(fx.eraser.erased(), vec![page.id.as_uuid()]);
}

#[tokio::test]
async fn a_failure_after_the_erasure_leaves_the_page_claimed_and_a_rerun_finishes_it() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.note(EDITOR, &space, "Page").await;
    let cx = fx.cx_of(EDITOR).await;
    fx.service.trash(&cx, &page.key).await.unwrap();
    days(&fx, 31);
    // After the erasure, the page's graph entity is put in a state the graph refuses to purge
    // from, so the finish step fails and rolls back.
    let sql = format!(
        "UPDATE graph.entity SET state = 'active' WHERE id = '{}'",
        page.id.as_uuid()
    );
    *fx.eraser.after_sql.lock().unwrap() = Some((fx.test.admin().clone(), sql));
    assert!(
        fx.try_sweep().await.is_err(),
        "the sweep fails and is retried"
    );
    assert_eq!(rows_left(&fx, &page).await, 4, "the page is still there");
    assert!(fx.eraser.erased().contains(&page.id.as_uuid()));
    assert!(fx.events_of("notes.note.purged").await.is_empty());
    // Its files are gone, so the page is claimed: it cannot come back and is not in the trash.
    assert!(claimed(&fx, page.id.as_uuid()).await);
    assert_eq!(
        fx.service.restore(&cx, &page.key).await.unwrap_err(),
        NotesError::NotFound
    );
    assert!(fx.service.trash_list(&cx).await.unwrap().is_empty());

    // The rerun finds the claimed page first, erases again (idempotent) and finishes.
    *fx.eraser.after_sql.lock().unwrap() = None;
    sqlx::query("UPDATE graph.entity SET state = 'deleted' WHERE id = $1")
        .bind(page.id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let before = erase_calls(&fx, &page);
    assert_eq!(fx.sweep().await.total_deleted(), 1);
    assert_eq!(rows_left(&fx, &page).await, 0);
    assert!(erase_calls(&fx, &page) > before, "the erasure was repeated");
    assert_eq!(fx.events_of("notes.note.purged").await.len(), 1);
}

fn erase_calls(fx: &Fx, page: &Note) -> usize {
    fx.eraser
        .erased()
        .iter()
        .filter(|id| **id == page.id.as_uuid())
        .count()
}

/// Whether the page row exists and carries a purge claim. Reads the row as JSON so that it
/// reports `false` (not a SQL error) on a schema without the column.
async fn claimed(fx: &Fx, id: Uuid) -> bool {
    count(
        fx,
        "SELECT count(*) FROM notes.note n WHERE n.id = $1 AND to_jsonb(n)->>'purge_claimed_at' IS NOT NULL",
        id,
    )
    .await
        == 1
}

fn set_hook<F, Fut>(fx: &Fx, f: F)
where
    F: Fn(Vec<Uuid>) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    *fx.eraser.hook.lock().unwrap() = Some(std::sync::Arc::new(move |ids| Box::pin(f(ids))));
}

#[tokio::test]
async fn no_notes_transaction_is_open_while_files_are_erased() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.note(EDITOR, &space, "Page").await;
    fx.service
        .trash(&fx.cx_of(EDITOR).await, &page.key)
        .await
        .unwrap();
    days(&fx, 31);
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (pool, sink, id) = (fx.test.admin().clone(), seen.clone(), page.id.as_uuid());
    set_hook(&fx, move |_| {
        let (pool, sink) = (pool.clone(), sink.clone());
        async move {
            let open: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE datname = current_database() AND state = 'idle in transaction'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            let claimed: bool = sqlx::query_scalar(
                "SELECT to_jsonb(n)->>'purge_claimed_at' IS NOT NULL FROM notes.note n WHERE n.id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
            sink.lock().unwrap().push((open, claimed));
        }
    });
    assert_eq!(fx.sweep().await.total_deleted(), 1);
    assert_eq!(
        *seen.lock().unwrap(),
        vec![(0, true)],
        "no open transaction, and the claim is committed and visible to another connection"
    );
}

#[tokio::test]
async fn restore_either_wins_before_the_claim_or_is_refused_after_it() {
    // Order 1: a restore before the sweep. The page is due under a short retention but still
    // inside the 30-day restore window, so the restore succeeds and the sweep finds nothing.
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.note(EDITOR, &space, "Page").await;
    let cx = fx.cx_of(EDITOR).await;
    fx.service.trash(&cx, &page.key).await.unwrap();
    days(&fx, 10);
    fx.service.restore(&cx, &page.key).await.unwrap();
    fx.sweep_trash_after(5).await;
    assert!(fx.eraser.erased().is_empty());
    assert!(fx.events_of("notes.note.purged").await.is_empty());
    assert_eq!(rows_left(&fx, &page).await, 4);

    // Order 2: the restore is issued from inside the erase, after the claim is committed.
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.note(EDITOR, &space, "Page").await;
    let cx = fx.cx_of(EDITOR).await;
    fx.service.trash(&cx, &page.key).await.unwrap();
    days(&fx, 10);
    let cx = fx.cx_of(EDITOR).await;
    let outcome = std::sync::Arc::new(std::sync::Mutex::new(None));
    let (service, sink, key) = (fx.service.clone(), outcome.clone(), page.key.clone());
    set_hook(&fx, move |_| {
        let (service, sink, key, cx) = (service.clone(), sink.clone(), key.clone(), cx.clone());
        async move {
            // On a purge that still holds its locks the restore would wait: bound it.
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(3),
                service.restore(&cx, &key),
            )
            .await
            .map(|r| r.map(|_| ()));
            *sink.lock().unwrap() = Some(result);
        }
    });
    fx.sweep_trash_after(5).await;
    let outcome = outcome.lock().unwrap().take().expect("the hook ran");
    assert_eq!(
        outcome.expect("the restore did not wait for the purge"),
        Err(NotesError::NotFound)
    );
    assert_eq!(rows_left(&fx, &page).await, 0);
    assert_eq!(fx.events_of("notes.note.purged").await.len(), 1);
}

#[tokio::test]
async fn a_row_with_a_claim_cannot_be_restored_by_an_older_release() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.note(EDITOR, &space, "Page").await;
    fx.service
        .trash(&fx.cx_of(EDITOR).await, &page.key)
        .await
        .unwrap();
    sqlx::query("UPDATE notes.note SET purge_claimed_at = now() WHERE id = $1")
        .bind(page.id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    // The restore statement of the release before the claim existed, verbatim.
    let err = sqlx::query(
        "UPDATE notes.note SET deleted_at = NULL, trash_batch = NULL, version = version + 1
         WHERE id = $1",
    )
    .bind(page.id.as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap_err();
    let db = err.as_database_error().expect("a database error");
    assert_eq!(db.code().as_deref(), Some("23514"), "{err}");
    assert_eq!(db.constraint(), Some("note_purge_claim_check"));
    assert!(claimed(&fx, page.id.as_uuid()).await);
}

#[tokio::test]
async fn restore_of_a_batch_with_a_claimed_leaf_is_refused() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let root = fx.note(EDITOR, &space, "Root").await;
    let child = fx.child(EDITOR, &space, Some(&root), "Child").await;
    let cx = fx.cx_of(EDITOR).await;
    fx.service.trash(&cx, &root.key).await.unwrap();
    sqlx::query("UPDATE notes.note SET purge_claimed_at = now() WHERE id = $1")
        .bind(child.id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        fx.service.restore(&cx, &root.key).await.unwrap_err(),
        NotesError::Conflict(
            "A page of this group is being deleted permanently; try again shortly.".into()
        )
    );
    // The claimed leaf is not listed; the group root still is.
    assert_eq!(fx.service.trash_list(&cx).await.unwrap().len(), 1);
    assert_eq!(
        fx.service.restore(&cx, &child.key).await.unwrap_err(),
        NotesError::NotFound
    );
}

#[tokio::test]
async fn purge_forced_claims_a_live_page_hides_it_and_resumes_after_a_crash() {
    use wrapt_privacy_api::{EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler};
    let fx = Fx::new().await;
    let private = fx
        .service
        .list_spaces(&fx.cx_of(EDITOR).await)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.kind == wrapt_notes_api::SpaceKind::Private)
        .expect("a private space");
    let page = fx.note(EDITOR, &private, "My notes").await;
    let handler = wrapt_notes::NotesPrivacy::new(
        fx.deps.clone(),
        wrapt_notes::collab::DocOps::queue_only(
            fx.deps.db.clone(),
            fx.deps.clock.clone(),
            std::time::Duration::from_secs(1),
        ),
    );
    let mut subject =
        wrapt_privacy_api::SubjectIdentifiers::new(wrapt_privacy_api::SubjectKind::Staff);
    subject.user_ids = vec![crate::support::user(EDITOR).as_uuid()];
    let subject = subject.normalized();
    let erase = || async {
        handler
            .erase(
                &PrivacyCtx::system("notes", fx.clock.clone(), LegalHolds::empty(), None),
                &subject,
                EraseMode::Delete,
            )
            .await
    };

    fx.eraser
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(erase().await.is_err(), "the erasure of the files failed");
    // The page is claimed and hidden: not live, not found by its owner, not restorable.
    let cx = fx.cx_of(EDITOR).await;
    assert!(claimed(&fx, page.id.as_uuid()).await);
    assert_eq!(
        fx.service.get(&cx, &page.key).await.unwrap_err(),
        NotesError::NotFound
    );
    let (deleted, batch): (bool, Option<Uuid>) =
        sqlx::query_as("SELECT deleted_at IS NOT NULL, trash_batch FROM notes.note WHERE id = $1")
            .bind(page.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!((deleted, batch), (true, Some(page.id.as_uuid())));
    assert_eq!(
        fx.service.restore(&cx, &page.key).await.unwrap_err(),
        NotesError::NotFound
    );

    fx.eraser
        .fail
        .store(false, std::sync::atomic::Ordering::SeqCst);
    erase().await.unwrap();
    assert_eq!(rows_left(&fx, &page).await, 0);
    assert_eq!(fx.events_of("notes.note.purged").await.len(), 1);
}

#[tokio::test]
async fn purge_forced_claim_of_a_live_page_notifies_open_sessions_on_commit() {
    use wrapt_privacy_api::{EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler};
    let fx = Fx::new().await;
    let private = fx
        .service
        .list_spaces(&fx.cx_of(EDITOR).await)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.kind == wrapt_notes_api::SpaceKind::Private)
        .expect("a private space");
    let page = fx.note(EDITOR, &private, "My notes").await;
    let handler = wrapt_notes::NotesPrivacy::new(
        fx.deps.clone(),
        wrapt_notes::collab::DocOps::queue_only(
            fx.deps.db.clone(),
            fx.deps.clock.clone(),
            std::time::Duration::from_secs(1),
        ),
    );
    let mut subject =
        wrapt_privacy_api::SubjectIdentifiers::new(wrapt_privacy_api::SubjectKind::Staff);
    subject.user_ids = vec![crate::support::user(EDITOR).as_uuid()];
    let subject = subject.normalized();

    // Listen after the page exists, so only the claim can notify. The files erasure fails, so
    // the claim is the only transaction that committed.
    let mut listen = sqlx::postgres::PgListener::connect_with(fx.test.admin())
        .await
        .unwrap();
    listen.listen("notes_access").await.unwrap();
    fx.eraser
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let result = handler
        .erase(
            &PrivacyCtx::system("notes", fx.clock.clone(), LegalHolds::empty(), None),
            &subject,
            EraseMode::Delete,
        )
        .await;
    assert!(result.is_err());
    assert!(claimed(&fx, page.id.as_uuid()).await);
    let got = tokio::time::timeout(std::time::Duration::from_millis(700), listen.recv())
        .await
        .ok()
        .map(|n| n.unwrap().payload().to_owned());
    assert_eq!(got, Some(format!("note:{}", page.id.as_uuid())));
}

#[tokio::test]
async fn a_claimed_page_is_finished_before_new_work_and_whatever_its_age() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let first = fx.note(EDITOR, &space, "First").await;
    let second = fx.note(EDITOR, &space, "Second").await;
    let cx = fx.cx_of(EDITOR).await;
    fx.service.trash(&cx, &first.key).await.unwrap();
    fx.service.trash(&cx, &second.key).await.unwrap();
    days(&fx, 31);
    // Trashed just now: not due by age, but claimed.
    let young = fx.note(EDITOR, &space, "Young").await;
    let cx = fx.cx_of(EDITOR).await;
    fx.service.trash(&cx, &young.key).await.unwrap();
    sqlx::query("UPDATE notes.note SET purge_claimed_at = now() WHERE id = $1")
        .bind(young.id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(fx.sweep().await.total_deleted(), 3);
    let erased = fx.eraser.erased();
    assert_eq!(erased.len(), 3);
    assert_eq!(erased[0], young.id.as_uuid(), "the claimed page goes first");
    assert_eq!(rows_left(&fx, &young).await, 0);
}

#[tokio::test]
async fn a_held_page_is_not_claimed() {
    use wrapt_privacy_api::{Cutoffs, LegalHolds, PrivacyCtx, PrivacyHandler};
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.note(EDITOR, &space, "Page").await;
    fx.service
        .trash(&fx.cx_of(EDITOR).await, &page.key)
        .await
        .unwrap();
    days(&fx, 31);
    let handler = wrapt_notes::NotesPrivacy::new(
        fx.deps.clone(),
        wrapt_notes::collab::DocOps::queue_only(
            fx.deps.db.clone(),
            fx.deps.clock.clone(),
            std::time::Duration::from_secs(1),
        ),
    );
    let now = wrapt_core::time::Clock::now(fx.clock.as_ref());
    let holds = LegalHolds::new([page.id.as_uuid()]);
    let cutoffs = Cutoffs {
        now,
        before: [(
            "notes.trash".to_owned(),
            wrapt_core::time::Timestamp::from_jiff(
                now.as_jiff()
                    .checked_sub(jiff::SignedDuration::from_hours(24 * 30))
                    .unwrap(),
            ),
        )]
        .into(),
        holds: holds.clone(),
    };
    let cx = PrivacyCtx::system("notes", fx.clock.clone(), holds, None);
    handler.expire(&cx, &cutoffs).await.unwrap();
    assert!(fx.eraser.erased().is_empty());
    assert!(!claimed(&fx, page.id.as_uuid()).await);
    assert_eq!(rows_left(&fx, &page).await, 4);
}

#[tokio::test]
async fn a_restored_page_is_not_purged() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.note(EDITOR, &space, "Page").await;
    let cx = fx.cx_of(EDITOR).await;
    fx.service.trash(&cx, &page.key).await.unwrap();
    days(&fx, 20);
    let cx = fx.cx_of(EDITOR).await;
    fx.service.restore(&cx, &page.key).await.unwrap();
    days(&fx, 20);
    fx.sweep().await;
    assert!(fx.eraser.erased().is_empty());
    assert_eq!(rows_left(&fx, &page).await, 4);
}
