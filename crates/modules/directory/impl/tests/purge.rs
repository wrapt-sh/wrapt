//! The Directory's purge order lists every table of the schema (ADR-0126 section 11), so a new
//! table cannot be forgotten by the purge.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use support::Fx;

#[tokio::test]
async fn delete_order_covers_every_table_but_the_fence() {
    let fx = Fx::new().await;
    let mut tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'directory' AND table_name NOT LIKE '\\_%' \
           AND table_name <> 'purge_fence'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    tables.sort();
    let mut listed: Vec<String> = wrapt_directory::DELETE_ORDER
        .iter()
        .map(|t| (*t).to_owned())
        .collect();
    listed.sort();
    assert_eq!(tables, listed);
    // Children come before the parents they reference.
    let at = |t: &str| {
        wrapt_directory::DELETE_ORDER
            .iter()
            .position(|x| *x == t)
            .unwrap()
    };
    assert!(at("identifier_assertion") < at("identifier"));
    assert!(at("relation_assertion") < at("relation"));
}

/// The purge deletes the one `sync_state` row with the other rows. A Directory enabled again reads
/// the missing row as the row the migration seeds (nothing copied, no drift run), and its writers
/// create the row again, so the copy from the CRM starts from the beginning and is recorded.
#[tokio::test]
async fn a_purged_sync_state_reads_as_the_seeded_row_and_is_written_again() {
    use wrapt_directory_api::{DirectoryReads, DirectoryWrites, Readiness, RuleSet};
    let fx = Fx::new().await;
    sqlx::query("DELETE FROM directory.sync_state")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let r = fx.reader();
    assert_eq!(
        r.readiness(&fx.cx).await.unwrap(),
        Readiness {
            ready: false,
            backfill_completed_at: None,
            rules_copied_at: None,
            last_drift_full_at: None,
            last_drift_count: None,
        }
    );
    let w = Fx::crm();
    let mut tx = fx.begin().await;
    assert!(w.backfill_needed(&mut tx).await.unwrap(), "the copy runs");
    assert!(w.rules_copy_needed(&mut tx).await.unwrap(), "the rules too");
    w.mark_backfill_complete(&mut tx).await.unwrap();
    w.copy_rules(&mut tx, &RuleSet::default()).await.unwrap();
    assert!(!w.backfill_needed(&mut tx).await.unwrap());
    assert!(!w.rules_copy_needed(&mut tx).await.unwrap());
    tx.commit().await.unwrap();
    let after = r.readiness(&fx.cx).await.unwrap();
    assert!(
        after.backfill_completed_at.is_some(),
        "the copy is recorded"
    );
    assert!(
        after.rules_copied_at.is_some(),
        "the rules copy is recorded"
    );
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.sync_state").await,
        1
    );
}

/// `purge_source` takes the merge and erasure lock shared before it changes a row, so it waits
/// for a running erasure (which holds it exclusively) and changes nothing meanwhile.
#[tokio::test]
async fn purge_source_waits_for_an_exclusive_erasure_lock() {
    use wrapt_directory_api::{AssertionMethod, DirectoryWrites};
    let fx = Fx::new().await;
    let ada = fx.person(1, "Ada");
    let crm = Fx::crm();
    let mut tx = fx.begin().await;
    crm.upsert_person(&mut tx, &ada).await.unwrap();
    crm.assert_identifier(
        &mut tx,
        &fx.email(ada.id, "ada@alpha.example", AssertionMethod::Manual),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let assertions = || fx.count("SELECT count(*) FROM directory.identifier_assertion");

    // An erasure in flight holds the lock exclusively.
    let mut erasing = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(wrapt_directory_api::MERGE_ERASURE_LOCK)
        .execute(&mut *erasing)
        .await
        .unwrap();
    let mut tx = fx.begin().await;
    let purge = tokio::spawn(async move {
        let done = crm.purge_source(&mut tx).await;
        tx.commit().await.unwrap();
        done
    });
    assert!(
        fx.lock_waited("advisory").await,
        "purge_source waits for the erasure lock"
    );
    assert!(!purge.is_finished());
    assert_eq!(assertions().await, 1, "nothing is purged while it waits");
    erasing.commit().await.unwrap();
    purge.await.unwrap().unwrap();
    assert_eq!(assertions().await, 0);
    assert_eq!(fx.count("SELECT count(*) FROM directory.person").await, 0);
}
