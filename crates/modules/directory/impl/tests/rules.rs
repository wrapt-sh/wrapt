//! Domain rules and match overrides in the Directory (plan DR4 task 7): written, replaced and
//! deleted inside the caller's transaction, copied as a whole with `copy_rules`, which records
//! that the copy is complete, and part of readiness.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use support::Fx;
use uuid::Uuid;
use wrapt_directory_api::{
    DirectoryReads, DirectoryWrites, DomainRule, DomainRuleKind, MatchOverride, RuleSet,
};

fn rule(fx: &Fx, pattern: &str, kind: DomainRuleKind) -> DomainRule {
    DomainRule {
        pattern: pattern.to_owned(),
        project_id: None,
        kind,
        source: "manual".to_owned(),
        created_at: "2026-10-20T13:06:11Z".parse().unwrap(),
        created_by: Some(fx.user),
    }
}

fn over(fx: &Fx, key: &str, target: Option<&str>) -> MatchOverride {
    MatchOverride {
        id: Uuid::now_v7(),
        project_id: fx.project,
        subject_kind: "domain".to_owned(),
        subject_key: key.to_owned(),
        target_ref: target.map(str::to_owned),
        created_by: fx.user,
        created_at: "2026-10-20T13:06:11Z".parse().unwrap(),
    }
}

#[tokio::test]
async fn rules_are_upserted_replaced_and_deleted() {
    let fx = Fx::new().await;
    let w = Fx::crm();
    let mut tx = fx.begin().await;
    w.upsert_domain_rule(
        &mut tx,
        &rule(&fx, "mail.example", DomainRuleKind::FreeMail),
    )
    .await
    .unwrap();
    // Again with another kind: one row.
    w.upsert_domain_rule(
        &mut tx,
        &rule(&fx, "mail.example", DomainRuleKind::Disposable),
    )
    .await
    .unwrap();
    let a = over(&fx, "a.example", Some("C-1"));
    w.upsert_match_override(&mut tx, &a).await.unwrap();
    // The same subject under another id replaces the row (the subject is unique).
    let b = over(&fx, "a.example", None);
    w.upsert_match_override(&mut tx, &b).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.domain_rule").await,
        1
    );
    let kind: String = sqlx::query_scalar("SELECT kind FROM directory.domain_rule")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(kind, "disposable");
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM directory.match_override")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(ids, [b.id]);

    let mut tx = fx.begin().await;
    w.delete_domain_rule(&mut tx, "mail.example").await.unwrap();
    w.delete_match_override(&mut tx, b.id).await.unwrap();
    // Deleting what is not there is not an error.
    w.delete_match_override(&mut tx, Uuid::now_v7())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.domain_rule").await,
        0
    );
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.match_override")
            .await,
        0
    );

    // A rolled-back transaction leaves nothing.
    let mut tx = fx.begin().await;
    w.upsert_domain_rule(&mut tx, &rule(&fx, "gone.example", DomainRuleKind::Ignored))
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.domain_rule").await,
        0
    );
}

#[tokio::test]
async fn copy_rules_makes_the_rules_exact_and_records_it() {
    let fx = Fx::new().await;
    let w = Fx::crm();
    let r = fx.reader();
    let mut tx = fx.begin().await;
    assert!(w.rules_copy_needed(&mut tx).await.unwrap());
    w.upsert_domain_rule(
        &mut tx,
        &rule(&fx, "stray.example", DomainRuleKind::Ignored),
    )
    .await
    .unwrap();
    w.upsert_match_override(&mut tx, &over(&fx, "stray.example", None))
        .await
        .unwrap();
    let set = RuleSet {
        domain_rules: vec![
            rule(&fx, "gmail.example", DomainRuleKind::FreeMail),
            rule(&fx, "zoom.example", DomainRuleKind::Ignored),
        ],
        overrides: vec![over(&fx, "moved.example", Some("C-2"))],
    };
    w.copy_rules(&mut tx, &set).await.unwrap();
    assert!(!w.rules_copy_needed(&mut tx).await.unwrap());
    tx.commit().await.unwrap();
    let patterns: Vec<String> =
        sqlx::query_scalar("SELECT pattern FROM directory.domain_rule ORDER BY pattern")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(patterns, ["gmail.example", "zoom.example"]);
    let keys: Vec<String> = sqlx::query_scalar("SELECT subject_key FROM directory.match_override")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(keys, ["moved.example"]);
    // Twice is the same.
    let mut tx = fx.begin().await;
    w.copy_rules(&mut tx, &set).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.domain_rule").await,
        2
    );
    assert!(r.readiness(&fx.cx).await.unwrap().rules_copied_at.is_some());

    // A full drift run that found something after the copy asks for it again.
    sqlx::query(
        "UPDATE directory.sync_state SET last_drift_full_at = rules_copied_at + interval '1 minute', \
         last_drift_count = 3",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let mut tx = fx.begin().await;
    assert!(w.rules_copy_needed(&mut tx).await.unwrap());
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn readiness_waits_for_the_rules_copy() {
    let fx = Fx::new().await;
    let r = fx.reader();
    sqlx::query(
        "UPDATE directory.sync_state SET backfill_completed_at = now(), last_drift_full_at = now(), \
         last_drift_count = 0",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let before = r.readiness(&fx.cx).await.unwrap();
    assert!(!before.ready, "the rules are not copied");
    assert!(before.rules_copied_at.is_none());
    sqlx::query("UPDATE directory.sync_state SET rules_copied_at = now()")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(r.readiness(&fx.cx).await.unwrap().ready);
}

#[tokio::test]
async fn purging_the_source_removes_its_overrides_and_keeps_the_domain_rules() {
    let fx = Fx::new().await;
    let w = Fx::crm();
    let mut tx = fx.begin().await;
    w.copy_rules(
        &mut tx,
        &RuleSet {
            domain_rules: vec![rule(&fx, "gmail.example", DomainRuleKind::FreeMail)],
            overrides: vec![over(&fx, "moved.example", None)],
        },
    )
    .await
    .unwrap();
    w.purge_source(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    // The domain rules classify domains and stay for every creator; the overrides can name
    // addresses and go.
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.domain_rule").await,
        1
    );
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.match_override")
            .await,
        0
    );
    let again: bool =
        sqlx::query_scalar("SELECT rules_copied_at IS NULL FROM directory.sync_state")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(again, "a purged source must be copied again");
}
