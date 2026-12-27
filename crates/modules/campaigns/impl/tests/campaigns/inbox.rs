//! The daily date reminders (CMP-FR-10): a planned campaign past its start and a live one past
//! its end raise `campaigns.date_passed` for the owner through the Inbox; nothing about the
//! campaign changes. The clock is the fake one.

use serde_json::json;
use sqlx::Row;
use wrapt_campaigns::{DATE_PASSED, DATE_REMINDERS};

use crate::support::{Fx, member};

async fn outbox(fx: &Fx) -> i64 {
    sqlx::query("SELECT count(*) AS n FROM events.outbox")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
        .get("n")
}

async fn run_reminders(fx: &Fx) {
    let cx = wrapt_core::Ctx::system("campaigns.tests", fx.clock.clone());
    let mut tx = wrapt_db::Tx::begin(fx.test.db(), wrapt_campaigns::SCHEMA, &cx)
        .await
        .unwrap();
    fx.jobs
        .enqueue(
            &mut tx,
            wrapt_jobs::JobDraft::new(DATE_REMINDERS, &json!({})),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let report = fx.run_jobs(false).await;
    assert_eq!(report.discarded, 0, "{report:?}");
}

#[tokio::test]
async fn a_planned_campaign_past_its_start_and_a_live_one_past_its_end_remind_their_owner() {
    let fx = Fx::new().await;
    let owner = member(1);
    // `planned` is dated 2026-11-01 to 2026-11-30 and the clock starts in October 2026.
    let planned = fx.planned(&owner, "Not started yet").await;
    let live = fx.live(&owner, "Running").await;
    let before = {
        let mut rows = Vec::new();
        for c in [&planned, &live] {
            rows.push(
                fx.service
                    .campaign(&fx.cx(owner.clone()), &c.key)
                    .await
                    .unwrap(),
            );
        }
        rows
    };

    // Nothing is overdue yet.
    run_reminders(&fx).await;
    assert!(fx.inbox.drafts().is_empty());

    // Two days past the start of both: the planned one reminds (start). The live one is not past
    // its end.
    fx.days(60);
    let events_before = outbox(&fx).await;
    run_reminders(&fx).await;
    let drafts = fx.inbox.drafts();
    let kinds: Vec<_> = drafts
        .iter()
        .map(|d| d.dedupe_key.clone().unwrap())
        .collect();
    assert_eq!(drafts.len(), 2, "{kinds:?}");
    assert!(drafts.iter().all(|d| d.type_id == DATE_PASSED));
    assert!(
        kinds.iter().any(|k| k.ends_with(":start")) && kinds.iter().any(|k| k.ends_with(":end")),
        "{kinds:?}"
    );
    let start = drafts
        .iter()
        .find(|d| d.dedupe_key.as_deref().unwrap().ends_with(":start"))
        .unwrap();
    assert_eq!(start.recipients, vec![owner.user_id]);
    assert_eq!(start.subject_ref.as_ref().unwrap().to_string(), planned.key);
    assert_eq!(
        start.title,
        format!("The start date of {} has passed", planned.key)
    );

    // Reminding changed nothing.
    for (c, was) in [&planned, &live].into_iter().zip(&before) {
        let now = fx
            .service
            .campaign(&fx.cx(owner.clone()), &c.key)
            .await
            .unwrap();
        assert_eq!((now.status, now.version), (was.status, was.version));
    }
    assert_eq!(outbox(&fx).await, events_before);
}

#[tokio::test]
async fn a_campaign_that_moved_on_or_has_no_date_reminds_nobody() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Open ended").await;
    // An open-ended live campaign has no end date to pass; a draft has no reminder at all.
    fx.draft(&owner, "Just a draft").await;
    fx.service
        .update(
            &fx.cx(owner.clone()),
            &c.key,
            crate::support::patch(json!({"end": null})),
            None,
        )
        .await
        .unwrap();
    fx.days(400);
    run_reminders(&fx).await;
    assert!(fx.inbox.drafts().is_empty(), "{:?}", fx.inbox.drafts());
}

#[tokio::test]
async fn the_reminders_stay_quiet_while_the_module_is_off() {
    let fx = Fx::new().await;
    fx.planned(&member(1), "Late").await;
    fx.days(60);
    fx.gate(false).await;
    run_reminders(&fx).await;
    assert!(fx.inbox.drafts().is_empty());
    fx.gate(true).await;
    run_reminders(&fx).await;
    assert_eq!(fx.inbox.drafts().len(), 1);
}
