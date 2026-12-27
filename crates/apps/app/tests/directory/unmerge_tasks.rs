//! Tasks' side of undoing a merge (ADR-0126 section 8, OD4 a, plan DR5c part 2): when a Directory
//! merge is undone, Tasks puts back the ref-typed custom fields and the deal `source_ref`s its own
//! re-point moved, only the ones still as the merge left them; a field edited after the merge, or
//! of a task deleted after it, stays and is recorded as kept in `tasks.merge_move.undo_outcome`.
//! The unit of the log is one field: a later edit of another field of the same task (the version
//! moved on) does not stop the restore. The consumer `tasks.directory_unmerged` and the
//! reconciler `tasks.directory_unmerged_reconcile` do it, idempotently by the log row. Needs
//! `WRAPT_TEST_DATABASE_URL`.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_plugins_api::PluginState;

use crate::merge::{W, force_state, world};
use crate::merge_plugins::{redeliver, run_jobs, trim_events_past};

fn body<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

async fn key_of(w: &W, id: Uuid) -> String {
    sqlx::query_scalar("SELECT prefix || '-' || number FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

/// A `sales` task with a company and a contact field; its key.
async fn sales_task(w: &W, company: &str, contact: Option<&str>) -> String {
    let mut custom = json!({ "company": company });
    if let Some(contact) = contact {
        custom["contact"] = json!(contact);
    }
    let input: wrapt_tasks_api::CreateTask = body(json!({
        "title": "Follow-up: Kestrel Robotics",
        "type": "sales",
        "custom": custom,
    }));
    wrapt_app::modules::tasks::service(&w.t.app.platform)
        .create(&w.admin, input)
        .await
        .unwrap()
        .key
}

fn number(key: &str) -> i64 {
    key.trim_start_matches("T-").parse().unwrap()
}

/// `(task key, custom, source_ref)` of the tasks, sorted: versions and update times are left out.
async fn state(w: &W, keys: &[&String]) -> Vec<(String, String, Option<String>)> {
    let numbers: Vec<i64> = keys.iter().map(|k| number(k)).collect();
    let mut rows: Vec<(i64, String, Option<String>)> = sqlx::query_as(
        "SELECT number, custom::text, source_ref FROM tasks.task WHERE number = ANY($1)",
    )
    .bind(&numbers)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    rows.sort();
    rows.into_iter()
        .map(|(n, c, s)| (format!("T-{n}"), c, s))
        .collect()
}

async fn set_custom(w: &W, task: &str, field: &str, value: &str) {
    sqlx::query(
        "UPDATE tasks.task SET custom = jsonb_set(custom, ARRAY[$2], to_jsonb($3::text)), \
           version = version + 1 WHERE number = $1",
    )
    .bind(number(task))
    .bind(field)
    .bind(value)
    .execute(w.t.test.admin())
    .await
    .unwrap();
}

/// The log of a merge: `(task key, field, outcome)`, sorted.
async fn outcomes(w: &W, record: Uuid) -> Vec<(String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT task_key, field, undo_outcome FROM tasks.merge_move \
         WHERE merge_record_id = $1 ORDER BY task_key, field",
    )
    .bind(record)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap()
}

fn outcome(list: &[(String, String, Option<String>)], task: &str, field: &str) -> Option<String> {
    list.iter()
        .find(|(t, f, _)| t == task && f == field)
        .and_then(|(_, _, o)| o.clone())
}

async fn undone_rows(w: &W, record: Uuid) -> i64 {
    w.count(&format!(
        "SELECT count(*) FROM tasks.merge_move \
         WHERE merge_record_id = '{record}' AND undone_at IS NOT NULL"
    ))
    .await
}

/// Two companies and two people, and the tasks that name them.
struct Setup {
    loser: Uuid,
    survivor: Uuid,
    survivor_key: String,
    person_loser: Uuid,
    person_survivor: Uuid,
    person_loser_key: String,
    person_survivor_key: String,
    /// Names the loser company and the loser person.
    moved: String,
    /// Names the loser company only.
    company_only: String,
    /// Names the survivor: the merge never visits it.
    untouched: String,
}

async fn setup(w: &W, tag: &str) -> Setup {
    let (survivor_key, survivor) = w
        .company(&format!("Kestrel {tag}"), &format!("kestrel-{tag}.example"))
        .await;
    let (loser_key, loser) = w
        .company(
            &format!("Kestrel {tag} Ltd"),
            &format!("kestrel-ltd-{tag}.example"),
        )
        .await;
    let (_, person_survivor) = w
        .person("Sam Survivor", &format!("sam@{tag}-tasks.example"))
        .await;
    let person_loser = w
        .web_person("web-analytics", &format!("wes@{tag}-tasks.example"))
        .await;
    let person_loser_key = key_of(w, person_loser).await;
    let person_survivor_key = key_of(w, person_survivor).await;
    let moved = sales_task(w, &loser_key, Some(&person_loser_key)).await;
    let company_only = sales_task(w, &loser_key, None).await;
    let untouched = sales_task(w, &survivor_key, Some(&person_survivor_key)).await;
    Setup {
        loser,
        survivor,
        survivor_key,
        person_loser,
        person_survivor,
        person_loser_key,
        person_survivor_key,
        moved,
        company_only,
        untouched,
    }
}

impl Setup {
    fn tasks(&self) -> [&String; 3] {
        [&self.moved, &self.company_only, &self.untouched]
    }

    async fn state(&self, w: &W) -> Vec<(String, String, Option<String>)> {
        state(w, &self.tasks()).await
    }

    /// Merges the loser company into the survivor, and the loser person into the survivor
    /// person; the two merge records.
    async fn merge(&self, w: &W) -> (Uuid, Uuid) {
        let company = w
            .merges()
            .merge_organization(&w.admin, self.loser, self.survivor)
            .await
            .unwrap()
            .merge_record;
        let person = w
            .merges()
            .merge_person(&w.admin, self.person_loser, self.person_survivor)
            .await
            .unwrap()
            .merge_record;
        w.drain().await;
        run_jobs(w).await;
        (company, person)
    }
}

/// Undoes the merge and lets Tasks restore.
async fn unmerge(w: &W, record: Uuid) {
    w.merges().unmerge(&w.admin, record).await.unwrap();
    w.drain().await;
    run_jobs(w).await;
}

/// A company and a person merge, undone: every task field of both records is as before the merge,
/// and every log row is marked restored.
#[tokio::test]
async fn unmerge_round_trip_tasks() {
    let w = world().await;
    let s = setup(&w, "rt").await;
    let before = s.state(&w).await;

    let (company, person) = s.merge(&w).await;
    let merged = s.state(&w).await;
    assert_ne!(merged, before);
    assert!(merged[0].1.contains(&s.survivor_key) || merged[1].1.contains(&s.survivor_key));
    let updates = w.events("tasks.task.updated").await;

    unmerge(&w, company).await;
    unmerge(&w, person).await;
    assert_eq!(s.state(&w).await, before);
    assert!(
        w.events("tasks.task.updated").await > updates,
        "the restore announces its updates"
    );
    for record in [company, person] {
        let log = outcomes(&w, record).await;
        assert!(!log.is_empty());
        assert!(
            log.iter().all(|(.., o)| o.as_deref() == Some("restored")),
            "{log:?}"
        );
        assert_eq!(
            undone_rows(&w, record).await,
            i64::try_from(log.len()).unwrap()
        );
    }
}

/// A field edited after the merge keeps the later value and is recorded as kept
/// (`kept_changed`); a field of the same task the merge moved and nobody touched is restored.
#[tokio::test]
async fn tasks_undo_keeps_edit_made_after_merge() {
    let w = world().await;
    let s = setup(&w, "ed").await;
    let (company, person) = s.merge(&w).await;

    // After the merge: the company of one task is set to another company, and the contact of the
    // same task is not touched; the company of the other task is not touched either.
    set_custom(&w, &s.moved, "company", "C-999").await;
    let edited = state(&w, &[&s.moved]).await;

    unmerge(&w, company).await;
    unmerge(&w, person).await;

    let after = state(&w, &[&s.moved]).await;
    let custom: Value = serde_json::from_str(&after[0].1).unwrap();
    assert_eq!(custom["company"], "C-999", "the later edit stays");
    assert_eq!(
        custom["contact"],
        s.person_loser_key.as_str(),
        "the untouched contact is restored"
    );
    assert_ne!(after, edited);
    let log = outcomes(&w, company).await;
    assert_eq!(
        outcome(&log, &s.moved, "custom.company").as_deref(),
        Some("kept_changed"),
        "{log:?}"
    );
    assert_eq!(
        outcome(&log, &s.company_only, "custom.company").as_deref(),
        Some("restored"),
        "{log:?}"
    );
    let plog = outcomes(&w, person).await;
    assert_eq!(
        outcome(&plog, &s.moved, "custom.contact").as_deref(),
        Some("restored"),
        "{plog:?}"
    );
    // The task the merge never visited is left alone.
    assert_eq!(
        state(&w, &[&s.untouched]).await[0].1,
        format!(
            r#"{{"company": "{}", "contact": "{}"}}"#,
            s.survivor_key, s.person_survivor_key
        )
    );
}

/// An edit of another field of the task after the merge (its version moves on) does not stop the
/// restore: the log's unit is one field, compared by value.
#[tokio::test]
async fn tasks_undo_restores_after_an_unrelated_edit() {
    let w = world().await;
    let s = setup(&w, "un").await;
    let before = s.state(&w).await;
    let (company, person) = s.merge(&w).await;
    let service = wrapt_app::modules::tasks::service(&w.t.app.platform);
    service
        .update(
            &w.admin,
            &s.moved,
            body(json!({"title": "Renamed after the merge"})),
            None,
        )
        .await
        .unwrap();

    unmerge(&w, company).await;
    unmerge(&w, person).await;
    assert_eq!(s.state(&w).await, before);
    let log = outcomes(&w, company).await;
    assert!(
        log.iter().all(|(.., o)| o.as_deref() == Some("restored")),
        "{log:?}"
    );
}

/// A task trashed or gone after the merge is not brought back to life: its rows are recorded as
/// kept (`kept_deleted`).
#[tokio::test]
async fn tasks_undo_keeps_row_deleted_after_merge() {
    let w = world().await;
    let s = setup(&w, "de").await;
    let (company, person) = s.merge(&w).await;
    let trashed = number(&s.moved);
    sqlx::query("UPDATE tasks.task SET deleted_at = now() WHERE number = $1")
        .bind(trashed)
        .execute(w.t.test.admin())
        .await
        .unwrap();

    unmerge(&w, company).await;
    unmerge(&w, person).await;

    let log = outcomes(&w, company).await;
    assert_eq!(
        outcome(&log, &s.moved, "custom.company").as_deref(),
        Some("kept_deleted"),
        "{log:?}"
    );
    let plog = outcomes(&w, person).await;
    assert_eq!(
        outcome(&plog, &s.moved, "custom.contact").as_deref(),
        Some("kept_deleted"),
        "{plog:?}"
    );
    let custom: String =
        sqlx::query_scalar("SELECT custom::text FROM tasks.task WHERE number = $1")
            .bind(trashed)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert!(custom.contains(&s.survivor_key), "{custom}");
    // The live task of the same merge was restored.
    assert_eq!(
        outcome(&log, &s.company_only, "custom.company").as_deref(),
        Some("restored"),
        "{log:?}"
    );
}

/// A task purged after the merge (its row is gone): the undo records it as kept and fails nothing.
#[tokio::test]
async fn tasks_undo_keeps_a_purged_task() {
    let w = world().await;
    let s = setup(&w, "pu").await;
    let (company, person) = s.merge(&w).await;
    sqlx::query(
        "DELETE FROM tasks.subscription WHERE task_id IN (SELECT id FROM tasks.task WHERE number = $1)",
    )
    .bind(number(&s.moved))
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query("DELETE FROM tasks.task WHERE number = $1")
        .bind(number(&s.moved))
        .execute(w.t.test.admin())
        .await
        .unwrap();
    w.merges().unmerge(&w.admin, company).await.unwrap();
    w.merges().unmerge(&w.admin, person).await.unwrap();
    let report = w.drain().await;
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    run_jobs(&w).await;
    let log = outcomes(&w, company).await;
    assert_eq!(
        outcome(&log, &s.moved, "custom.company").as_deref(),
        Some("kept_deleted"),
        "{log:?}"
    );
}

/// Tasks is off through the undo and the events are trimmed past its cursor: when it is enabled
/// again the reconciler restores.
#[tokio::test]
async fn tasks_unmerge_after_events_expired() {
    let w = world().await;
    let s = setup(&w, "ex").await;
    let before = s.state(&w).await;
    let (company, person) = s.merge(&w).await;
    force_state(&w.t, "tasks", PluginState::Disabled).await;
    w.merges().unmerge(&w.admin, company).await.unwrap();
    w.merges().unmerge(&w.admin, person).await.unwrap();
    let report = w.drain().await;
    assert_eq!(
        report
            .handled
            .get("tasks.directory_unmerged")
            .copied()
            .unwrap_or(0),
        0,
        "{report:?}"
    );
    trim_events_past(&w, "tasks.directory_unmerged").await;
    assert_eq!(w.events("directory.organization.unmerged").await, 0);

    force_state(&w.t, "tasks", PluginState::Enabled).await;
    let p = &w.t.app.platform;
    wrapt_app::modules::tasks::request_directory_unmerged(p, p.clock.now())
        .await
        .unwrap();
    assert_eq!(
        w.count("SELECT count(*) FROM jobs.job WHERE kind = 'tasks.directory_unmerged_reconcile'")
            .await,
        1,
        "the enable step queues a reconciliation"
    );
    assert_eq!(undone_rows(&w, company).await, 0);
    let progress = wrapt_app::modules::tasks::directory_unmerged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 2, "{progress:?}");
    run_jobs(&w).await;
    assert_eq!(s.state(&w).await, before);
    let again = wrapt_app::modules::tasks::directory_unmerged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(again.applied, 0, "{again:?}");
}

/// The event delivered again and the reconciler after it restore once: the same fields, the same
/// versions, no second `tasks.task.updated`.
#[tokio::test]
async fn tasks_unmerge_is_idempotent() {
    let w = world().await;
    let s = setup(&w, "id").await;
    let before = s.state(&w).await;
    let (company, person) = s.merge(&w).await;
    unmerge(&w, company).await;
    unmerge(&w, person).await;
    assert_eq!(s.state(&w).await, before);
    let numbers: Vec<i64> = s.tasks().iter().map(|k| number(k)).collect();
    let versions = |w: &W| {
        let pool = w.t.test.admin().clone();
        let numbers = numbers.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT sum(version)::bigint FROM tasks.task WHERE number = ANY($1)",
            )
            .bind(&numbers)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let version = versions(&w).await;
    let updated = w.events("tasks.task.updated").await;
    let log = outcomes(&w, company).await;

    redeliver(&w, "tasks.directory_unmerged", "tasks").await;
    let report = w.drain().await;
    assert_eq!(report.handled["tasks.directory_unmerged"], 2, "{report:?}");
    run_jobs(&w).await;
    let p = &w.t.app.platform;
    let progress = wrapt_app::modules::tasks::directory_unmerged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 0, "{progress:?}");
    run_jobs(&w).await;

    assert_eq!(s.state(&w).await, before);
    assert_eq!(versions(&w).await, version);
    assert_eq!(w.events("tasks.task.updated").await, updated);
    assert_eq!(outcomes(&w, company).await, log);
}

/// Tasks is off through the merge and its undo: when it comes back, the consumer and the
/// reconciler apply nothing (the record is undone) and no row is logged.
#[tokio::test]
async fn tasks_merge_skips_an_undone_merge() {
    let w = world().await;
    let s = setup(&w, "sk").await;
    let before = s.state(&w).await;
    w.drain().await;
    force_state(&w.t, "tasks", PluginState::Disabled).await;
    let done = w
        .merges()
        .merge_organization(&w.admin, s.loser, s.survivor)
        .await
        .unwrap();
    w.merges()
        .unmerge(&w.admin, done.merge_record)
        .await
        .unwrap();
    w.drain().await;

    force_state(&w.t, "tasks", PluginState::Enabled).await;
    let report = w.drain().await;
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    run_jobs(&w).await;
    let p = &w.t.app.platform;
    let progress = wrapt_app::modules::tasks::directory_merged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 0, "{progress:?}");
    run_jobs(&w).await;
    assert_eq!(w.count("SELECT count(*) FROM tasks.merge_move").await, 0);
    assert_eq!(s.state(&w).await, before);
}

/// The log is gone (the plugin's purge or an erasure removed it): the undo succeeds, Tasks
/// restores nothing and nothing fails.
#[tokio::test]
async fn tasks_unmerge_with_purged_log_restores_nothing() {
    let w = world().await;
    let s = setup(&w, "pg").await;
    let (company, person) = s.merge(&w).await;
    let merged = s.state(&w).await;
    sqlx::query("DELETE FROM tasks.merge_move")
        .execute(w.t.test.admin())
        .await
        .unwrap();

    w.merges().unmerge(&w.admin, company).await.unwrap();
    w.merges().unmerge(&w.admin, person).await.unwrap();
    let report = w.drain().await;
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    run_jobs(&w).await;
    let p = &w.t.app.platform;
    let progress = wrapt_app::modules::tasks::directory_unmerged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 0, "{progress:?}");
    assert_eq!(s.state(&w).await, merged);
    assert_eq!(w.count("SELECT count(*) FROM tasks.merge_move").await, 0);
}

/// A company merge that folds a deal into another: the task created from the folded deal follows
/// it to the surviving deal, and the undo (which brings the deal back through the CRM) puts its
/// `source_ref` back. The row of the deal is logged under the merge record of the company merge.
#[tokio::test]
async fn tasks_undo_restores_a_deal_source_ref() {
    let w = world().await;
    let (survivor_key, survivor) = w.company("Kestrel Deals", "kestrel-deals.example").await;
    let (loser_key, loser) = w
        .company("Kestrel Deals Ltd", "kestrel-deals-ltd.example")
        .await;
    let mut deals = Vec::new();
    for key in [&loser_key, &survivor_key] {
        let deal = w
            .crm
            .create_deal(&w.cx, body(json!({"company": key})))
            .await
            .unwrap();
        deals.push((deal.key.clone(), deal.pipeline.clone()));
    }
    let (loser_deal, survivor_deal) = (deals[0].0.clone(), deals[1].0.clone());
    let pipeline = deals[0].1.clone();
    // A task created from each deal.
    let from_folded = sales_task(&w, &survivor_key, None).await;
    let from_winner = sales_task(&w, &survivor_key, None).await;
    for (task, deal) in [(&from_folded, &survivor_deal), (&from_winner, &loser_deal)] {
        sqlx::query("UPDATE tasks.task SET source_ref = $2 WHERE number = $1")
            .bind(number(task))
            .bind(deal)
            .execute(w.t.test.admin())
            .await
            .unwrap();
    }
    let before = state(&w, &[&from_folded, &from_winner]).await;

    w.crm
        .merge_company(
            &w.admin,
            &loser_key,
            body(json!({
                "into": survivor_key,
                "fields": {"website": "loser", "source": "loser"},
                // The loser's deal wins the pipeline: the survivor's deal is the one folded.
                "deal_survivors": [{"pipeline": pipeline, "deal": loser_deal}],
            })),
            None,
        )
        .await
        .unwrap();
    w.drain().await;
    run_jobs(&w).await;
    let merged = state(&w, &[&from_folded, &from_winner]).await;
    assert_ne!(merged, before);
    let moved_to: Option<String> =
        sqlx::query_scalar("SELECT source_ref FROM tasks.task WHERE number = $1")
            .bind(number(&from_folded))
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(moved_to.as_deref(), Some(loser_deal.as_str()));
    let record: Uuid = sqlx::query_scalar(
        "SELECT id FROM crm.merge_record WHERE entity = 'company' AND from_id = $1",
    )
    .bind(loser)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    let log = outcomes(&w, record).await;
    assert_eq!(
        outcome(&log, &from_folded, "source_ref"),
        None,
        "logged, not yet undone: {log:?}"
    );
    assert!(
        log.iter()
            .any(|(t, f, _)| *t == from_folded && f == "source_ref")
    );

    unmerge(&w, record).await;
    assert_eq!(state(&w, &[&from_folded, &from_winner]).await, before);
    let log = outcomes(&w, record).await;
    assert_eq!(
        outcome(&log, &from_folded, "source_ref").as_deref(),
        Some("restored"),
        "{log:?}"
    );
    let _ = survivor;
}
