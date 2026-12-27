//! The CM3a jobs (plan decisions 10, 16 and 18): the durable launch annotation, the retitle after
//! an access change, `campaigns.readouts_due` and `campaigns.pacing`. The clock is the fake one.

use serde_json::json;
use wrapt_campaigns::{
    ANNOTATE_LAUNCH, GUARDRAIL_BREACHED, PACING, PACING_BEHIND, READOUT_DUE, READOUTS_DUE,
    UNMAPPED_ANSWER,
};
use wrapt_campaigns_api::{LifecycleCommand as C, TakeReadout, WindowKey};
use wrapt_core::Timestamp;

use crate::support::{Fx, cmd, member, patch, user};

const LAUNCH: &str = "2026-10-20T13:06:11Z";

fn of(fx: &Fx, type_id: &str) -> Vec<wrapt_shell_api::InboxDraft> {
    fx.inbox
        .drafts()
        .into_iter()
        .filter(|d| d.type_id == type_id)
        .collect()
}

// ---- campaigns.annotate_launch ----------------------------------------------------------------

#[tokio::test]
async fn a_failed_annotation_is_retried_and_the_id_is_stored_once_it_works() {
    let fx = Fx::new().await;
    let c = fx.live(&member(1), "Retry").await;
    fx.annotations
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    fx.run_jobs(false).await;
    assert_eq!(fx.annotation_id(&c.key).await, None);
    assert!(fx.annotations.ids.lock().unwrap().is_empty());
    fx.annotations
        .fail
        .store(false, std::sync::atomic::Ordering::SeqCst);
    fx.run_jobs(true).await;
    let stored = fx.annotation_id(&c.key).await.unwrap();
    assert_eq!(
        fx.annotations.ids.lock().unwrap().get(&c.key),
        Some(&stored)
    );
}

#[tokio::test]
async fn a_crash_between_creating_and_storing_recovers_without_a_second_annotation() {
    let fx = Fx::new().await;
    let c = fx.live(&member(1), "Crash").await;
    // The annotation was created, then the process died before the id was stored.
    let cx = fx.cx(member(1));
    let made = wrapt_campaigns::ports::Annotations::launch_annotation(
        fx.annotations.as_ref(),
        &cx,
        &c.key,
        "Crash",
        LAUNCH.parse().unwrap(),
        None,
        c.id.as_uuid(),
    )
    .await
    .unwrap();
    assert_eq!(fx.annotation_id(&c.key).await, None);
    fx.run_jobs(false).await;
    assert_eq!(fx.annotation_id(&c.key).await, Some(made));
    assert_eq!(fx.annotations.ids.lock().unwrap().len(), 1);
    // Running the job again finds the id stored and does nothing.
    let calls = fx.annotations.launch_calls.lock().unwrap().len();
    fx.enqueue(ANNOTATE_LAUNCH, &c.key).await;
    fx.run_jobs(false).await;
    assert_eq!(fx.annotations.launch_calls.lock().unwrap().len(), calls);
}

#[tokio::test]
async fn the_annotation_ends_with_the_campaign_when_that_is_after_the_launch() {
    let fx = Fx::new().await;
    let c = fx.live(&member(1), "Ends").await; // ends 2026-11-30
    fx.run_jobs(false).await;
    assert!(fx.annotation_id(&c.key).await.is_some());
    assert_eq!(
        fx.annotations.ends.lock().unwrap().clone(),
        [Some("2026-12-01T00:00:00Z".parse::<Timestamp>().unwrap())]
    );
}

#[tokio::test]
async fn an_access_change_retitles_the_annotations_after_the_tasks_are_narrowed() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Retitled").await;
    fx.run_jobs(false).await;
    assert!(fx.annotations.retitled.lock().unwrap().is_empty());
    fx.service
        .update(
            &fx.cx(owner),
            &c.key,
            patch(json!({"visibility": "restricted"})),
            None,
        )
        .await
        .unwrap();
    fx.run_jobs(false).await;
    assert_eq!(
        fx.annotations.retitled.lock().unwrap().clone(),
        [c.id.as_uuid()]
    );
}

// ---- campaigns.readouts_due -------------------------------------------------------------------

#[tokio::test]
async fn a_ready_window_is_announced_to_the_owner_once() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Due").await; // launched 2026-10-20
    fx.run_daily(READOUTS_DUE).await;
    assert!(of(&fx, READOUT_DUE).is_empty(), "nothing is ready yet");

    fx.days(30);
    let report = fx.run_daily(READOUTS_DUE).await;
    assert_eq!(report.discarded, 0, "{report:?}");
    let drafts = of(&fx, READOUT_DUE);
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].recipients, [user(1)]);
    assert_eq!(drafts[0].subject_ref.as_ref().unwrap().to_string(), c.key);
    assert!(drafts[0].title.contains(&c.key));
    assert!(
        !drafts[0].title.contains("Due"),
        "titles never carry the name"
    );
    assert_eq!(
        drafts[0].dedupe_key.as_deref(),
        Some(&*format!("readout_due:{}:launch_30", c.id.as_uuid()))
    );

    // Neither a second run nor the next day raises it again.
    fx.run_daily(READOUTS_DUE).await;
    fx.days(1);
    fx.run_daily(READOUTS_DUE).await;
    assert_eq!(of(&fx, READOUT_DUE).len(), 1);

    // The next window is a new reason.
    fx.days(60);
    fx.run_daily(READOUTS_DUE).await;
    assert_eq!(of(&fx, READOUT_DUE).len(), 2);
}

#[tokio::test]
async fn a_taken_window_is_never_announced() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Taken").await;
    fx.days(30);
    fx.service
        .take_readout(
            &fx.cx(owner),
            &c.key,
            WindowKey::Launch30,
            TakeReadout::default(),
        )
        .await
        .unwrap();
    fx.run_daily(READOUTS_DUE).await;
    assert!(of(&fx, READOUT_DUE).is_empty());
}

#[tokio::test]
async fn the_daily_run_tells_live_owners_once_per_day_while_answers_wait_unmapped() {
    let fx = Fx::new().await;
    let a = fx.live(&member(1), "One").await;
    let _b = fx.live(&member(2), "Two").await;
    fx.keys.person("P-1");
    fx.run_daily(READOUTS_DUE).await;
    assert!(of(&fx, UNMAPPED_ANSWER).is_empty(), "the queue is empty");
    fx.touch("P-1", None, None, Some("a podcast nobody mapped"))
        .await;
    fx.run_daily(READOUTS_DUE).await;
    let drafts = of(&fx, UNMAPPED_ANSWER);
    let mut owners: Vec<_> = drafts.iter().map(|d| d.recipients[0]).collect();
    owners.sort_by_key(wrapt_core::id::UserId::as_uuid);
    assert_eq!(owners, [user(1), user(2)]);
    assert!(drafts.iter().all(|d| d.subject_ref.is_none()));
    assert!(
        !drafts.iter().any(|d| d.title.contains("podcast")),
        "an answer is free text and stays out of the title"
    );
    // Same dedupe key each day: an open item is updated, not piled up.
    fx.run_daily(READOUTS_DUE).await;
    let again = of(&fx, UNMAPPED_ANSWER);
    assert_eq!(again.len(), 4);
    assert_eq!(drafts[0].dedupe_key, again[2].dedupe_key);
    let _ = a;
}

// ---- campaigns.pacing -------------------------------------------------------------------------

fn resolved(fx: &Fx, type_id: &str) -> usize {
    fx.inbox
        .resolved
        .lock()
        .unwrap()
        .iter()
        .filter(|(t, _)| t == type_id)
        .count()
}

#[tokio::test]
async fn behind_is_raised_on_the_transition_only_and_cleared_on_recovery() {
    let fx = Fx::new().await;
    let c = fx.live(&member(1), "Pace").await;
    fx.days(28); // day 29 of 57: about 51 expected
    fx.evaluator.set(Some(20.0));
    let report = fx.run_daily(PACING).await;
    assert_eq!(report.discarded, 0, "{report:?}");
    let drafts = of(&fx, PACING_BEHIND);
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].recipients, [user(1)]);
    assert_eq!(drafts[0].subject_ref.as_ref().unwrap().to_string(), c.key);

    // Still behind the next days: nothing more.
    fx.run_daily(PACING).await;
    fx.days(1);
    fx.run_daily(PACING).await;
    assert_eq!(of(&fx, PACING_BEHIND).len(), 1);
    assert_eq!(resolved(&fx, PACING_BEHIND), 0);

    // A failing analytics read is unknown, not a recovery.
    fx.evaluator
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    fx.run_daily(PACING).await;
    assert_eq!(resolved(&fx, PACING_BEHIND), 0);
    fx.evaluator
        .fail
        .store(false, std::sync::atomic::Ordering::SeqCst);

    // Back on pace clears it; slipping again is a new transition.
    fx.evaluator.set(Some(55.0));
    fx.run_daily(PACING).await;
    assert_eq!(resolved(&fx, PACING_BEHIND), 1);
    fx.evaluator.set(Some(20.0));
    fx.run_daily(PACING).await;
    assert_eq!(of(&fx, PACING_BEHIND).len(), 2);
}

#[tokio::test]
async fn a_guardrail_breach_is_raised_once_per_start_and_cleared_when_it_recovers() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Guard").await;
    fx.service
        .set_goal(
            &cx,
            &c.key,
            cmd(json!({
                "metric_key": "MET-1", "target": 100.0, "due_date": "2026-12-15",
                "reason": "Add a guard",
                "guardrails": [{"metric_key": "MET-2", "metric_version": 3, "direction": "up", "tolerance_pct": 10}]
            })),
            None,
        )
        .await
        .unwrap();
    let launch: Timestamp = LAUNCH.parse().unwrap();
    let current = std::sync::Arc::new(std::sync::Mutex::new(85.0));
    let cur = current.clone();
    fx.evaluator.set_rate(move |_, _, from, _| {
        Some(if from < launch {
            100.0
        } else {
            *cur.lock().unwrap()
        })
    });
    fx.evaluator.set(Some(50.0));
    fx.days(5);
    fx.run_daily(PACING).await;
    let drafts = of(&fx, GUARDRAIL_BREACHED);
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].recipients, [user(1)]);
    assert!(drafts[0].title.contains("MET-2"));
    fx.days(1);
    fx.run_daily(PACING).await;
    assert_eq!(of(&fx, GUARDRAIL_BREACHED).len(), 1);

    *current.lock().unwrap() = 99.0;
    fx.run_daily(PACING).await;
    assert_eq!(resolved(&fx, GUARDRAIL_BREACHED), 1);
    *current.lock().unwrap() = 80.0;
    fx.run_daily(PACING).await;
    assert_eq!(of(&fx, GUARDRAIL_BREACHED).len(), 2, "a new start");
}

#[tokio::test]
async fn the_daily_jobs_do_nothing_while_the_module_is_off_and_ignore_campaigns_without_a_goal() {
    let fx = Fx::new().await;
    let c = fx.live(&member(1), "Off").await;
    fx.days(28);
    fx.evaluator.set(Some(20.0));
    fx.gate(false).await;
    fx.run_daily(PACING).await;
    fx.run_daily(READOUTS_DUE).await;
    assert!(fx.inbox.drafts().is_empty());
    fx.gate(true).await;
    // A draft campaign is never looked at, and a campaign that ended is not paced.
    fx.draft(&member(1), "Idle").await;
    fx.service
        .act(&fx.cx(member(1)), &c.key, C::Complete, None)
        .await
        .unwrap();
    fx.run_daily(PACING).await;
    assert!(of(&fx, PACING_BEHIND).is_empty());
}

#[test]
fn the_schedules_run_daily_in_utc_after_seven() {
    for (s, kind) in [
        (wrapt_campaigns::readouts_due_schedule(), READOUTS_DUE),
        (wrapt_campaigns::pacing_schedule(), PACING),
    ] {
        assert_eq!(s.kind, kind);
        assert_eq!(s.timezone, "UTC");
        assert!(s.cron.ends_with("7 * * *"), "{}", s.cron);
    }
}

#[tokio::test]
async fn a_guardrail_whose_lookup_fails_keeps_its_breach_until_it_is_measured_again() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Guard unknown").await;
    fx.service
        .set_goal(
            &cx,
            &c.key,
            cmd(json!({
                "metric_key": "MET-1", "target": 100.0, "due_date": "2026-12-15",
                "reason": "Add a guard",
                "guardrails": [{"metric_key": "MET-2", "metric_version": 3, "direction": "up", "tolerance_pct": 10}]
            })),
            None,
        )
        .await
        .unwrap();
    let launch: Timestamp = LAUNCH.parse().unwrap();
    fx.evaluator
        .set_rate(move |_, _, from, _| Some(if from < launch { 100.0 } else { 80.0 }));
    fx.evaluator.set(Some(50.0));
    fx.days(5);
    fx.run_daily(PACING).await;
    assert_eq!(of(&fx, GUARDRAIL_BREACHED).len(), 1);

    // The catalog stops answering for the metric: unknown, not recovered.
    fx.catalog.remove("MET-2");
    let m = fx.service.measurement(&cx, &c.key).await.unwrap();
    assert_eq!(m.guardrails.len(), 1, "the guardrail stays configured");
    assert_eq!(
        (m.guardrails[0].current, m.guardrails[0].breached),
        (None, false)
    );
    fx.days(1);
    fx.run_daily(PACING).await;
    assert_eq!(resolved(&fx, GUARDRAIL_BREACHED), 0);
    assert_eq!(of(&fx, GUARDRAIL_BREACHED).len(), 1);

    // Measured again and fine: now it clears.
    fx.catalog.set("MET-2", "Signups", 3);
    fx.evaluator.set_rate(|_, _, _, _| Some(100.0));
    fx.run_daily(PACING).await;
    assert_eq!(resolved(&fx, GUARDRAIL_BREACHED), 1);
}
