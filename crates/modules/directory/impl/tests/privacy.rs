//! The Directory's subject resolver (`expand`, ADR-0126 section 10) against a real database: it
//! adds the references and addresses of the people a subject names, and leaves a subject the
//! Directory does not know alone. The composition root does not register it (see
//! `privacy.rs`), so this is where it is proven.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use support::Fx;
use uuid::Uuid;
use wrapt_directory::DirectorySubjectResolver;
use wrapt_directory_api::{AssertionMethod, DirectoryWrites};
use wrapt_privacy_api::{SubjectIdentifiers, SubjectKind, SubjectResolver};

#[tokio::test]
async fn expand_adds_references_and_addresses_of_the_person() {
    let fx = Fx::new().await;
    let ada = fx.person(7, "Ada");
    let other = fx.person(8, "Bo");
    let mut tx = fx.begin().await;
    let w = Fx::crm();
    w.upsert_person(&mut tx, &ada).await.unwrap();
    w.upsert_person(&mut tx, &other).await.unwrap();
    for (entity, value) in [
        (ada.id, "ada@alpha.example"),
        (ada.id, "ada.second@alpha.example"),
        (other.id, "bo@alpha.example"),
    ] {
        w.assert_identifier(&mut tx, &fx.email(entity, value, AssertionMethod::Manual))
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();

    let resolver = DirectorySubjectResolver::new(fx.test.db().clone());
    let mut subject = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    subject.emails = vec!["Ada@Alpha.example".to_owned()];
    resolver.resolve(&fx.cx, &mut subject).await.unwrap();
    assert_eq!(subject.person_refs, ["P-7"]);
    assert_eq!(
        subject.emails,
        ["ada.second@alpha.example", "ada@alpha.example"]
    );

    // A reference finds the same person and her addresses.
    let mut by_ref = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    by_ref.person_refs = vec!["P-7".to_owned()];
    resolver.resolve(&fx.cx, &mut by_ref).await.unwrap();
    assert_eq!(by_ref.emails, subject.emails);
}

#[tokio::test]
async fn expand_leaves_an_unknown_subject_unchanged() {
    let fx = Fx::new().await;
    let resolver = DirectorySubjectResolver::new(fx.test.db().clone());
    let mut subject = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    subject.emails = vec!["nobody@alpha.example".to_owned()];
    let before = subject.normalized();
    resolver.resolve(&fx.cx, &mut subject).await.unwrap();
    assert_eq!(subject, before);
    // No identifiers at all: nothing is looked up.
    let mut empty = SubjectIdentifiers::new(SubjectKind::Visitor);
    resolver.resolve(&fx.cx, &mut empty).await.unwrap();
    assert!(empty.is_empty());
}

/// Merge snapshots expire 90 days after the merge itself (the merge time the CRM recorded), in
/// the Directory's own handler: an older one is deleted, a newer one stays, and a merge under a
/// legal hold stays.
#[tokio::test]
async fn expire_deletes_merge_snapshots_older_than_the_cutoff_by_merge_time() {
    use wrapt_directory::DirectoryPrivacyHandler;
    use wrapt_directory_api::{EntityKind, MergeMirror};
    use wrapt_privacy_api::{Cutoffs, LegalHolds, PrivacyCtx, PrivacyHandler};
    let fx = Fx::new().await;
    let w = Fx::crm();
    let mut ids = Vec::new();
    let mut tx = fx.begin().await;
    let mut held = None;
    for (n, at) in [
        (1, "2026-08-01T10:00:00Z"),
        (2, "2026-11-20T10:00:00Z"),
        (3, "2026-08-02T10:00:00Z"),
    ] {
        let loser = fx.person(n * 10, "Lo");
        let winner = fx.person(n * 10 + 1, "Wi");
        w.upsert_person(&mut tx, &winner).await.unwrap();
        w.upsert_person(&mut tx, &loser).await.unwrap();
        let id = Uuid::now_v7();
        w.mirror_merge(
            &mut tx,
            &MergeMirror {
                id,
                project_id: fx.project,
                entity: EntityKind::Person,
                from_id: loser.id,
                from_ref: None,
                into_id: winner.id,
                into_ref: None,
                snapshot: serde_json::json!({"from": {"n": 1}}),
                moved: serde_json::json!({}),
                choices: serde_json::json!({}),
                actor: fx.user,
                at: at.parse().unwrap(),
                undo_until: None,
                undone_at: None,
            },
        )
        .await
        .unwrap();
        if n == 3 {
            held = Some(winner.id);
        }
        ids.push(id);
    }
    tx.commit().await.unwrap();

    let now: wrapt_core::time::Timestamp = "2026-12-05T00:00:00Z".parse().unwrap();
    let cutoff: wrapt_core::time::Timestamp = "2026-09-06T00:00:00Z".parse().unwrap();
    let holds = LegalHolds::new([held.unwrap()]);
    let pcx = PrivacyCtx::system(
        "directory",
        wrapt_testkit::manual_clock(),
        holds.clone(),
        None,
    );
    let cutoffs = Cutoffs {
        now,
        before: [("directory.merge_record".to_owned(), cutoff)].into(),
        holds,
    };
    let report = DirectoryPrivacyHandler::new(fx.test.db().clone())
        .expire(&pcx, &cutoffs)
        .await
        .unwrap();
    assert_eq!(report.entries.len(), 1, "{report:?}");
    assert_eq!(report.entries[0].deleted, 1);
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM directory.merge_record ORDER BY id")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        left,
        vec![ids[1], ids[2]],
        "the old one is gone, the new and the held stay"
    );
}

/// The Directory's C15 erasure takes the merge and erasure lock exclusively, so it waits for a
/// purge transaction in flight (which holds it shared) and erases nothing until that commits.
#[tokio::test]
async fn the_directory_erasure_waits_for_a_purge_in_flight() {
    use wrapt_directory::DirectoryPrivacyHandler;
    use wrapt_privacy_api::{EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler};
    let fx = Fx::new().await;
    let ada = fx.person(7, "Ada");
    let w = Fx::crm();
    let mut tx = fx.begin().await;
    w.upsert_person(&mut tx, &ada).await.unwrap();
    w.assert_identifier(
        &mut tx,
        &fx.email(ada.id, "ada@alpha.example", AssertionMethod::Manual),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let erased = || {
        fx.count(
            "SELECT count(*) FROM directory.person WHERE status = 'erased' AND display_name IS NULL",
        )
    };

    // A purge transaction in flight holds the lock shared.
    let mut purging = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(wrapt_directory_api::MERGE_ERASURE_LOCK)
        .execute(&mut *purging)
        .await
        .unwrap();
    let handler = DirectoryPrivacyHandler::new(fx.test.db().clone());
    let pcx = PrivacyCtx::system(
        "directory",
        wrapt_testkit::manual_clock(),
        LegalHolds::default(),
        None,
    );
    let mut subject = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    subject.emails = vec!["ada@alpha.example".to_owned()];
    let erase = tokio::spawn(async move { handler.erase(&pcx, &subject, EraseMode::Delete).await });
    assert!(
        fx.lock_waited("advisory").await,
        "the erasure waits for the purge"
    );
    assert!(!erase.is_finished());
    assert_eq!(erased().await, 0, "nothing is erased while it waits");
    purging.commit().await.unwrap();
    erase.await.unwrap().unwrap();
    assert_eq!(erased().await, 1);
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.identifier_assertion")
            .await,
        0
    );
}
