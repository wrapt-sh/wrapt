//! Real worker attempts on the fixture's manual clock, without a scheduler firing other jobs.
use super::*;
use wrapt_core::time::Clock as _;
use wrapt_jobs::{Generation, JobDraft, Jobs};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

pub async fn run(f: &Fx, kind: &str) {
    let report = run_report(f, kind).await;
    assert_eq!(
        (report.completed, report.retried, report.discarded),
        (1, 0, 0),
        "{report:?}"
    );
    assert!(report.pending.is_empty(), "{report:?}");
}

/// Runs one job of `kind` to the end and returns the drain report without judging it.
pub async fn run_report(f: &Fx, kind: &str) -> wrapt_testkit::jobs::DrainReport {
    let mut builder = Jobs::builder(f.clock.clone());
    for (spec, handler) in [
        wrapt_tasks::suggestions_job(f.deps.clone()),
        wrapt_tasks::due_job(f.deps.clone()),
        wrapt_tasks::housekeeping_job(f.deps.clone()),
        wrapt_tasks::project_backfill_job(&f.deps),
    ] {
        builder = builder.job_kind(spec, handler);
    }
    let jobs = builder.build().unwrap();
    let cx = Ctx::system("tasks.tests.jobs", f.clock.clone());
    jobs.sync(f.test.db(), &cx, Generation(1)).await.unwrap();
    let mut tx = wrapt_db::Tx::begin(f.test.db(), SCHEMA, &cx).await.unwrap();
    jobs.enqueue(&mut tx, JobDraft::new(kind, &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    drain_until_idle(
        &jobs,
        f.test.db(),
        DrainOptions::new().with_clock(f.clock.clone()),
    )
    .await
    .unwrap()
}

/// The sweeper's cutoffs for the Tasks rules at their default retention as of the fixture clock.
pub fn cutoffs(f: &Fx, holds: wrapt_privacy_api::LegalHolds) -> wrapt_privacy_api::Cutoffs {
    use wrapt_privacy_api::Enforcement;
    let entry =
        wrapt_tasks::privacy_entry(Arc::new(wrapt_tasks::TasksPrivacy::new(f.deps.clone())));
    let now = f.clock.now();
    wrapt_privacy_api::Cutoffs {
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

/// What the sweeper does for Tasks: `expire` with the default cutoffs and `holds`.
pub async fn expire(
    f: &Fx,
    holds: wrapt_privacy_api::LegalHolds,
) -> wrapt_privacy_api::ExpireReport {
    use wrapt_privacy_api::PrivacyHandler;
    let cutoffs = cutoffs(f, holds);
    let cx = wrapt_privacy_api::PrivacyCtx::system(
        "tasks",
        f.clock.clone(),
        cutoffs.holds.clone(),
        None,
    );
    wrapt_tasks::TasksPrivacy::new(f.deps.clone())
        .expire(&cx, &cutoffs)
        .await
        .unwrap()
}

pub async fn suggestion(
    f: &Fx,
    hint: Option<UserId>,
    owner: Option<UserId>,
) -> wrapt_tasks_api::Task {
    let source = f
        .service
        .create(&f.cx(member(1)), create("Fictional source"))
        .await
        .unwrap();
    let cx = Ctx::system("tasks.tests.producer", f.clock.clone());
    f.service
        .create(
            &cx,
            serde_json::from_value(json!({
                "title":"Fictional suggestion", "mode":"suggest", "assignee_hint":hint,
                "source":{"ref":source.key,"owner":owner}
            }))
            .unwrap(),
        )
        .await
        .unwrap()
}

pub async fn archive_days(f: &Fx, days: u32) {
    sqlx::query("INSERT INTO settings.value (key,value,version,updated_by,updated_at) VALUES ('tasks.archive_after_days',$1,1,$2,$3) ON CONFLICT (key) DO UPDATE SET value=EXCLUDED.value,version=settings.value.version+1")
        .bind(json!(days)).bind(json!({"type":"user","user_id":user(1)})).bind(f.cx(member(1)).now()).execute(f.test.admin()).await.unwrap();
    f.deps.settings.load().await.unwrap();
}
