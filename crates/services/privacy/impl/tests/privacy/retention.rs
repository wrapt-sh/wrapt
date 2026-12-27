//! Retention overrides and the sweeper (plan D5, D6, D8).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::{World, builder, job_rule, sweeper_rule};
use wrapt_core::time::Timestamp;
use wrapt_jobs::JobDraft;
use wrapt_privacy::{PrivacyAdminError, SCHEMA};
use wrapt_privacy_api::Phase;

async fn world() -> (World, [std::sync::Arc<support::fake::Fake>; 3]) {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let (b, beta) = b.module("beta", Phase::Source);
    let (b, gamma) = b.module("gamma", Phase::Derived);
    let b = b
        .rule("alpha", sweeper_rule("alpha.logs", 30))
        .rule("alpha", job_rule("alpha.ledger"))
        .rule("beta", sweeper_rule("beta.cache", 90));
    (b.build().await, [alpha, beta, gamma])
}

fn ago(ts: Timestamp, days: i64) -> Timestamp {
    Timestamp::from_jiff(
        ts.as_jiff()
            .checked_sub(jiff::SignedDuration::from_hours(24 * days))
            .unwrap(),
    )
}

#[tokio::test]
async fn the_rules_list_shows_defaults_enforcement_and_overrides() {
    let (w, _) = world().await;
    let rules = w.privacy.retention(&w.admin()).await.unwrap();
    let keys: Vec<&str> = rules.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys, ["alpha.logs", "alpha.ledger", "beta.cache"]);
    let logs = &rules[0];
    assert_eq!(logs.module, "alpha");
    assert_eq!(logs.default, "30 days");
    assert_eq!(logs.enforcement, "sweeper");
    assert!(logs.overridable);
    assert!(logs.override_.is_none());
    assert_eq!(logs.effective, "30 days");
    assert!(!rules[1].overridable);
    assert!(rules[1].enforcement.starts_with("job:"));
}

#[tokio::test]
async fn a_sweeper_rule_takes_an_audited_override_and_clearing_restores_the_default() {
    let (w, _) = world().await;
    let rule = w
        .privacy
        .set_override(&w.admin(), "alpha.logs", 7, "Shorter for the pilot")
        .await
        .unwrap();
    let o = rule.override_.unwrap();
    assert_eq!(
        (o.days, o.reason.as_str(), o.set_by),
        (7, "Shorter for the pilot", support::ADMIN.as_uuid())
    );
    assert_eq!(rule.effective, "7 days");
    let replaced = w
        .privacy
        .set_override(&w.admin(), "alpha.logs", 14, "Pilot extended")
        .await
        .unwrap();
    assert_eq!(replaced.override_.unwrap().days, 14);
    assert_eq!(
        w.count("SELECT count(*) FROM privacy.retention_override")
            .await,
        1
    );

    let cleared = w
        .privacy
        .clear_override(&w.admin(), "alpha.logs")
        .await
        .unwrap();
    assert!(cleared.override_.is_none());
    assert_eq!(cleared.effective, "30 days");
    assert_eq!(
        w.count("SELECT count(*) FROM privacy.retention_override")
            .await,
        0
    );
    let actions: Vec<String> = w
        .audit_actions("privacy.retention.%")
        .await
        .into_iter()
        .map(|a| a.1)
        .collect();
    assert_eq!(
        actions,
        [
            "privacy.retention.override_set",
            "privacy.retention.override_set",
            "privacy.retention.override_clear"
        ]
    );
    assert!(
        w.audit_actions("privacy.retention.%")
            .await
            .iter()
            .all(|a| a.0 == "security")
    );
}

#[tokio::test]
async fn overrides_are_refused_for_other_enforcement_unknown_rules_and_bad_input() {
    let (w, _) = world().await;
    assert_eq!(
        w.privacy
            .set_override(&w.admin(), "alpha.ledger", 7, "x")
            .await
            .unwrap_err(),
        PrivacyAdminError::NotOverridable
    );
    assert_eq!(
        w.privacy
            .set_override(&w.admin(), "nobody.nothing", 7, "x")
            .await
            .unwrap_err(),
        PrivacyAdminError::NotFound
    );
    assert_eq!(
        w.privacy
            .clear_override(&w.admin(), "nobody.nothing")
            .await
            .unwrap_err(),
        PrivacyAdminError::NotFound
    );
    for days in [0, 3_651] {
        assert!(matches!(
            w.privacy.set_override(&w.admin(), "alpha.logs", days, "x").await.unwrap_err(),
            PrivacyAdminError::Invalid { ref pointer, .. } if pointer == "/days"
        ));
    }
    assert!(matches!(
        w.privacy.set_override(&w.admin(), "alpha.logs", 7, "  ").await.unwrap_err(),
        PrivacyAdminError::Invalid { ref pointer, .. } if pointer == "/reason"
    ));
    assert_eq!(
        w.count("SELECT count(*) FROM privacy.retention_override")
            .await,
        0
    );
}

#[tokio::test]
async fn the_sweep_plans_one_row_and_one_job_per_handler_with_sweeper_cutoffs_only() {
    let (w, _) = world().await;
    let run = w.privacy.plan_sweep().await.unwrap();
    let rows: Vec<(String, String, serde_json::Value)> = sqlx::query_as(
        "SELECT module, status, cutoffs FROM privacy.sweep WHERE run_id = $1 ORDER BY module",
    )
    .bind(run)
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    let modules: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(modules, ["alpha", "beta", "gamma"]);
    assert!(rows.iter().all(|r| r.1 == "pending"));
    let alpha_cutoffs = rows[0].2["before"].as_object().unwrap();
    assert_eq!(
        alpha_cutoffs.keys().collect::<Vec<_>>(),
        ["alpha.logs"],
        "the job rule is not a sweeper rule"
    );
    assert!(rows[2].2["before"].as_object().unwrap().is_empty());
    assert_eq!(w.unique_keys("privacy.expire").await.len(), 3);
}

#[tokio::test]
async fn expire_gets_default_cutoffs_the_override_and_a_fresh_hold_snapshot() {
    let (w, [alpha, beta, gamma]) = world().await;
    let (entity, entity_ref) = w.entity().await;
    w.privacy
        .place_hold(&w.admin(), &entity_ref.to_string(), "Fictional dispute")
        .await
        .unwrap();
    w.privacy
        .set_override(&w.admin(), "beta.cache", 10, "Shorter")
        .await
        .unwrap();
    let now = w.now();
    w.privacy.plan_sweep().await.unwrap();
    // The hold is released after planning: the snapshot is taken when the job runs.
    let hold = w.privacy.holds(&w.admin()).await.unwrap()[0].id;
    w.privacy
        .release_hold(&w.admin(), hold, "Dispute settled")
        .await
        .unwrap();
    w.drain().await;

    let a = alpha.expire_cutoffs();
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].cutoff("alpha.logs"), Some(ago(now, 30)));
    assert_eq!(a[0].cutoff("alpha.ledger"), None);
    assert_eq!(a[0].now, now);
    assert!(
        !a[0].holds.is_held(entity),
        "a fresh snapshot is taken when the job runs"
    );
    assert_eq!(
        beta.expire_cutoffs()[0].cutoff("beta.cache"),
        Some(ago(now, 10))
    );
    assert!(gamma.expire_cutoffs()[0].before.is_empty());

    // A hold that is active at run time is passed on.
    w.privacy
        .place_hold(&w.admin(), &entity_ref.to_string(), "Again")
        .await
        .unwrap();
    w.privacy.plan_sweep().await.unwrap();
    w.drain().await;
    assert!(alpha.expire_cutoffs()[1].holds.is_held(entity));
}

#[tokio::test]
async fn the_sweep_records_status_report_and_deletions_per_category() {
    let (w, [alpha, beta, _]) = world().await;
    alpha.expires("alpha.logs", "alpha.log", 5);
    beta.expires("beta.cache", "beta.cache", 7);
    let run = w.privacy.plan_sweep().await.unwrap();
    w.drain().await;
    let rows = w.privacy.sweeps(&w.admin(), 10).await.unwrap();
    assert_eq!(rows.len(), 3);
    assert!(
        rows.iter()
            .all(|r| r.run_id == run && r.status == "done" && r.finished_at.is_some())
    );
    let alpha_row = rows.iter().find(|r| r.module == "alpha").unwrap();
    assert_eq!(alpha_row.report["entries"][0]["rule"], "alpha.logs");
    assert_eq!(alpha_row.report["entries"][0]["deleted"], 5);
    assert_eq!(
        w.privacy.metrics().snapshot().sweep_deleted.get("contact"),
        Some(&12)
    );
}

#[tokio::test]
async fn an_unavailable_handler_retries_and_a_persistent_failure_is_recorded() {
    let (w, [alpha, beta, _]) = world().await;
    alpha.fail_expire(1);
    beta.fail_expire(50);
    w.privacy.plan_sweep().await.unwrap();
    let report = w.drain().await;
    assert_eq!(report.discarded, 1, "{report:?}");
    let rows = w.privacy.sweeps(&w.admin(), 10).await.unwrap();
    let status = |m: &str| rows.iter().find(|r| r.module == m).unwrap().status.clone();
    assert_eq!(status("alpha"), "done");
    assert_eq!(status("beta"), "failed");
    assert!(
        rows.iter()
            .find(|r| r.module == "beta")
            .unwrap()
            .error
            .is_some()
    );
    assert_eq!(alpha.expire_calls(), 2);
    assert_eq!(beta.expire_calls(), 5);
}

#[tokio::test]
async fn the_sweep_and_expire_jobs_run_from_the_queue() {
    let (w, [alpha, ..]) = world().await;
    let cx = w.system();
    let mut tx = wrapt_db::Tx::begin(&w.db, SCHEMA, &cx).await.unwrap();
    w.jobs
        .enqueue(&mut tx, JobDraft::new("privacy.sweep", &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    w.drain().await;
    assert_eq!(alpha.expire_calls(), 1);
    assert_eq!(
        w.count("SELECT count(*) FROM privacy.sweep WHERE status = 'done'")
            .await,
        3
    );
}

#[tokio::test]
async fn the_schedules_are_registered_with_the_planned_cron() {
    let (w, _) = world().await;
    let rows: Vec<(String, String, String, String)> =
        sqlx::query_as("SELECT name, cron, misfire, overlap FROM jobs.schedule WHERE name LIKE 'privacy.%' ORDER BY name")
            .fetch_all(w.test.admin())
            .await
            .unwrap();
    assert_eq!(
        rows,
        vec![
            (
                "privacy.deadlines".to_owned(),
                "5 * * * *".to_owned(),
                "skip".to_owned(),
                "skip".to_owned()
            ),
            (
                "privacy.sweep".to_owned(),
                "15 4 * * *".to_owned(),
                "run_once".to_owned(),
                "skip".to_owned()
            ),
        ]
    );
}
