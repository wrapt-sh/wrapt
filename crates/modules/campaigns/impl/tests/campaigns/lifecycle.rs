//! The lifecycle through the service: guards, idempotency, one event each, the closed-campaign
//! guard, readout windows at close, reopen and verdict correction.

use serde_json::json;
use sqlx::Row;
use wrapt_campaigns_api::{
    CampaignStatus as S, CampaignsError, CloseCampaign, CorrectVerdict, Decision, GuardKind,
    LifecycleCommand as C, NewVerdict, OpenTasks, PauseCampaign, ReopenCampaign, StopCampaign,
    StopReason, WaiveWindows, WindowKey,
};

use crate::support::{Fx, admin, create, member, patch, user};

fn guard(g: GuardKind) -> CampaignsError {
    CampaignsError::GuardFailed { guard: g }
}

fn stop(reason: StopReason, tasks: OpenTasks) -> C {
    C::Stop(StopCampaign {
        reason,
        note: Some("Because".into()),
        open_tasks: tasks,
    })
}

fn verdict(waive: Option<&str>) -> CloseCampaign {
    CloseCampaign {
        verdict: NewVerdict {
            met: Some(true),
            decision: Decision::Scale,
            learn: "Webinars with a demo convert".into(),
            cost_per_result: None,
            override_: None,
            waive: waive.map(|r| WaiveWindows { reason: r.into() }),
        },
    }
}

async fn act(
    fx: &Fx,
    who: wrapt_core::principal::Principal,
    key: &str,
    c: C,
) -> Result<wrapt_campaigns_api::Campaign, CampaignsError> {
    fx.service
        .act(&fx.cx(who), key, c, None)
        .await
        .map(|o| o.applied().unwrap())
}

#[tokio::test]
async fn planning_needs_an_owner_dates_and_channels() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Bare").await;
    assert_eq!(
        act(&fx, member(1), &c.key, C::Plan).await.unwrap_err(),
        guard(GuardKind::Dates)
    );
    fx.service
        .update(
            &fx.cx(member(1)),
            &c.key,
            patch(json!({"start": "2026-11-01"})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        act(&fx, member(1), &c.key, C::Plan).await.unwrap_err(),
        guard(GuardKind::Channels)
    );
    fx.service
        .update(
            &fx.cx(member(1)),
            &c.key,
            patch(json!({"channels": ["email"]})),
            None,
        )
        .await
        .unwrap();
    let planned = act(&fx, member(1), &c.key, C::Plan).await.unwrap();
    assert_eq!(planned.status, S::Planned);
    assert_eq!(planned.allowed_actions, ["launch"]);
}

#[tokio::test]
async fn launching_needs_a_goal_a_slug_and_tracking_or_a_reason() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    // Planned, but with no goal.
    let c = fx
        .service
        .create(
            &cx,
            create(json!({"name": "No goal", "start": "2026-11-01", "channels": ["email"]})),
        )
        .await
        .unwrap();
    act(&fx, owner.clone(), &c.key, C::Plan).await.unwrap();
    assert_eq!(
        act(&fx, owner.clone(), &c.key, C::Launch)
            .await
            .unwrap_err(),
        guard(GuardKind::Goal)
    );
    // A goal, but nothing says how it is tracked.
    let d = fx
        .service
        .create(
            &cx,
            create(
                json!({"name": "Untracked", "start": "2026-11-01", "channels": ["email"],
                "goal": {"metric_key": "MET-2", "target": 10.0, "due_date": "2026-12-01"}}),
            ),
        )
        .await
        .unwrap();
    act(&fx, owner.clone(), &d.key, C::Plan).await.unwrap();
    assert_eq!(
        act(&fx, owner.clone(), &d.key, C::Launch)
            .await
            .unwrap_err(),
        guard(GuardKind::Tracking)
    );
    // A tracked link satisfies it (rows come from the links group; here inserted directly).
    sqlx::query(
        "INSERT INTO campaigns.tracked_link (id, campaign_id, code, destination_url, utm_source, utm_medium, \
         utm_campaign, utm_content, created_at, created_by) \
         VALUES ($1, $2, 'zz9999', 'https://example.com', 'x', 'y', 'untracked', 'zz9999', now(), $3)",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(d.id.as_uuid())
    .bind(user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let live = act(&fx, owner, &d.key, C::Launch).await.unwrap();
    assert_eq!(live.status, S::Live);
    assert!(live.launched_at.is_some());
    assert_eq!(live.allowed_actions, ["pause", "stop", "complete"]);
}

#[tokio::test]
async fn an_archived_link_does_not_count_as_tracking() {
    let fx = Fx::new().await;
    let owner = member(1);
    let d = fx
        .service
        .create(
            &fx.cx(owner.clone()),
            create(
                json!({"name": "Archived link", "start": "2026-11-01", "channels": ["email"],
                "goal": {"metric_key": "MET-2", "target": 10.0, "due_date": "2026-12-01"}}),
            ),
        )
        .await
        .unwrap();
    act(&fx, owner.clone(), &d.key, C::Plan).await.unwrap();
    sqlx::query(
        "INSERT INTO campaigns.tracked_link (id, campaign_id, code, destination_url, utm_source, utm_medium, \
         utm_campaign, utm_content, archived_at, created_at, created_by) \
         VALUES ($1, $2, 'ar0001', 'https://example.com', 'x', 'y', 'a', 'ar0001', now(), now(), $3)",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(d.id.as_uuid())
    .bind(user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        act(&fx, owner, &d.key, C::Launch).await.unwrap_err(),
        guard(GuardKind::Tracking)
    );
}

#[tokio::test]
async fn launch_pins_the_goal_metric_version_and_later_changes_do_not_repin() {
    let fx = Fx::new().await;
    let live = fx.live(&member(1), "Pinned").await;
    assert_eq!(live.goal.as_ref().unwrap().metric_version, Some(1));
    // The catalog moves on; pause and resume never repin.
    fx.catalog.set("MET-1", "Qualified leads", 5);
    act(
        &fx,
        member(1),
        &live.key,
        C::Pause(PauseCampaign { note: None }),
    )
    .await
    .unwrap();
    let resumed = act(&fx, member(1), &live.key, C::Resume).await.unwrap();
    assert_eq!(resumed.goal.unwrap().metric_version, Some(1));
}

#[tokio::test]
async fn launch_queues_the_annotation_job_in_its_transaction_and_the_job_annotates_once() {
    let fx = Fx::new().await;
    let live = fx.live(&member(1), "Annotated").await;
    // The old best-effort call after the commit is gone: only the queued job annotates.
    assert!(fx.annotations.launched.lock().unwrap().is_empty());
    assert_eq!(fx.jobs_of(wrapt_campaigns::ANNOTATE_LAUNCH).await.len(), 1);
    assert!(fx.annotations.launch_calls.lock().unwrap().is_empty());
    fx.run_jobs(false).await;
    let graph_id = live.id.as_uuid();
    assert_eq!(
        fx.annotations.launch_calls.lock().unwrap().clone(),
        [(live.key.clone(), graph_id)]
    );
    let stored = fx.annotation_id(&live.key).await;
    assert_eq!(
        stored,
        fx.annotations.ids.lock().unwrap().get(&live.key).copied()
    );
    assert!(stored.is_some());
    // A repeated launch queues nothing more.
    act(&fx, member(1), &live.key, C::Launch).await.unwrap();
    assert_eq!(fx.jobs_of(wrapt_campaigns::ANNOTATE_LAUNCH).await.len(), 1);
}

#[tokio::test]
async fn repeating_an_action_is_a_noop_without_a_second_event_or_version() {
    let fx = Fx::new().await;
    let c = fx.planned(&member(1), "Repeated").await;
    assert_eq!(
        fx.event_count("campaigns.campaign.updated").await,
        2,
        "the reason patch and the plan"
    );
    let before = fx.event_count("campaigns.campaign.updated").await;
    let again = act(&fx, member(1), &c.key, C::Plan).await.unwrap();
    assert_eq!((again.version, again.status), (c.version, S::Planned));
    assert_eq!(fx.event_count("campaigns.campaign.updated").await, before);
    let live = act(&fx, member(1), &c.key, C::Launch).await.unwrap();
    let live2 = act(&fx, member(1), &c.key, C::Launch).await.unwrap();
    assert_eq!(live.version, live2.version);
    assert_eq!(fx.event_count("campaigns.campaign.launched").await, 1);
    // Resume of a live campaign and a second pause are no-ops too.
    act(&fx, member(1), &c.key, C::Resume).await.unwrap();
    act(
        &fx,
        member(1),
        &c.key,
        C::Pause(PauseCampaign {
            note: Some("Holiday".into()),
        }),
    )
    .await
    .unwrap();
    let paused = act(
        &fx,
        member(1),
        &c.key,
        C::Pause(PauseCampaign { note: None }),
    )
    .await
    .unwrap();
    assert_eq!(
        paused.paused_note.as_deref(),
        Some("Holiday"),
        "the replay keeps the first note"
    );
    assert_eq!(fx.event_count("campaigns.campaign.paused").await, 1);
    assert_eq!(fx.event_count("campaigns.campaign.resumed").await, 0);
}

#[tokio::test]
async fn each_action_emits_exactly_one_event_of_its_own_type() {
    let fx = Fx::new().await;
    let c = fx.live(&member(1), "Eventful").await;
    let o = member(1);
    act(
        &fx,
        o.clone(),
        &c.key,
        C::Pause(PauseCampaign { note: None }),
    )
    .await
    .unwrap();
    act(&fx, o.clone(), &c.key, C::Resume).await.unwrap();
    act(&fx, o.clone(), &c.key, C::Complete).await.unwrap();
    act(&fx, o.clone(), &c.key, C::Measure).await.unwrap();
    let rows = sqlx::query(
        "SELECT type FROM events.outbox WHERE subject_ref = $1 AND type LIKE 'campaigns.campaign.%' ORDER BY occurred_at, id",
    )
    .bind(&c.key)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let types: Vec<String> = rows.iter().map(|r| r.get("type")).collect();
    assert_eq!(
        types,
        [
            "campaigns.campaign.created",
            "campaigns.campaign.updated", // reason for not tracking
            "campaigns.campaign.updated", // plan
            "campaigns.campaign.launched",
            "campaigns.campaign.paused",
            "campaigns.campaign.resumed",
            "campaigns.campaign.completed",
            "campaigns.campaign.measuring",
        ]
    );
}

#[tokio::test]
async fn illegal_transitions_are_refused_with_the_state_and_the_action() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Early").await;
    for command in [
        C::Launch,
        C::Pause(PauseCampaign::default()),
        C::Resume,
        C::Complete,
        C::Measure,
    ] {
        let action = command.action();
        assert_eq!(
            act(&fx, member(1), &c.key, command).await.unwrap_err(),
            CampaignsError::InvalidTransition {
                from: S::Draft,
                action
            }
        );
    }
    let live = fx.live(&member(1), "Mid-flight").await;
    assert!(matches!(
        act(&fx, member(1), &live.key, C::Plan).await.unwrap_err(),
        CampaignsError::InvalidTransition { from: S::Live, .. }
    ));
    assert!(matches!(
        act(&fx, member(1), &live.key, C::Measure)
            .await
            .unwrap_err(),
        CampaignsError::InvalidTransition { from: S::Live, .. }
    ));
    assert_eq!(fx.event_count("campaigns.campaign.launched").await, 1);
}

#[tokio::test]
async fn stopping_records_the_reason_and_the_cancel_flag_and_reopen_clears_them() {
    let fx = Fx::new().await;
    let c = fx.live(&member(1), "Stopped early").await;
    let stopped = act(
        &fx,
        member(1),
        &c.key,
        stop(StopReason::NotPerforming, OpenTasks::Cancel),
    )
    .await
    .unwrap();
    assert_eq!(stopped.status, S::Stopped);
    let info = stopped.stop.as_ref().unwrap();
    assert_eq!(
        (info.reason, info.note.as_deref(), info.by.id),
        (StopReason::NotPerforming, Some("Because"), user(1))
    );
    assert!(stopped.stopped_at.is_some());
    let flag: bool =
        sqlx::query_scalar("SELECT stop_cancel_pending FROM campaigns.campaign WHERE id = $1")
            .bind(c.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(flag);
    // A replay is a no-op; keep leaves the flag unset on a fresh stop.
    assert_eq!(
        act(
            &fx,
            member(1),
            &c.key,
            stop(StopReason::Budget, OpenTasks::Keep)
        )
        .await
        .unwrap()
        .version,
        stopped.version
    );
    assert_eq!(fx.event_count("campaigns.campaign.stopped").await, 1);
    let kept = fx.live(&member(1), "Stopped keep").await;
    act(
        &fx,
        member(1),
        &kept.key,
        stop(StopReason::Budget, OpenTasks::Keep),
    )
    .await
    .unwrap();
    let flag: bool =
        sqlx::query_scalar("SELECT stop_cancel_pending FROM campaigns.campaign WHERE id = $1")
            .bind(kept.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(!flag);
    // Only an administrator reopens, with a reason.
    assert_eq!(
        act(
            &fx,
            member(1),
            &c.key,
            C::Reopen(ReopenCampaign {
                reason: "Budget back".into()
            })
        )
        .await
        .unwrap_err(),
        CampaignsError::NotAdmin
    );
    assert!(matches!(
        act(
            &fx,
            admin(2),
            &c.key,
            C::Reopen(ReopenCampaign {
                reason: "  ".into()
            })
        )
        .await
        .unwrap_err(),
        CampaignsError::Invalid(_)
    ));
    let reopened = act(
        &fx,
        admin(2),
        &c.key,
        C::Reopen(ReopenCampaign {
            reason: "Budget back".into(),
        }),
    )
    .await
    .unwrap();
    assert_eq!(reopened.status, S::Live);
    assert!(reopened.stop.is_none() && reopened.stopped_at.is_none());
    let ev = fx.events("campaigns.campaign.reopened").await;
    assert_eq!(ev.len(), 1);
    let payload: serde_json::Value = ev[0].get("payload");
    assert_eq!(payload["reason"], "Budget back");
    // A live campaign cannot be reopened.
    assert!(matches!(
        act(
            &fx,
            admin(2),
            &c.key,
            C::Reopen(ReopenCampaign {
                reason: "Again".into()
            })
        )
        .await
        .unwrap_err(),
        CampaignsError::InvalidTransition { from: S::Live, .. }
    ));
}

#[tokio::test]
async fn a_pause_note_is_kept_until_resume_and_too_long_notes_are_refused() {
    let fx = Fx::new().await;
    let c = fx.live(&member(1), "Paused").await;
    let p = act(
        &fx,
        member(1),
        &c.key,
        C::Pause(PauseCampaign {
            note: Some("  Holiday  ".into()),
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        (p.status, p.paused_note.as_deref()),
        (S::Paused, Some("Holiday"))
    );
    assert_eq!(p.allowed_actions, ["resume", "stop"]);
    let r = act(&fx, member(1), &c.key, C::Resume).await.unwrap();
    assert_eq!((r.status, r.paused_note), (S::Live, None));
    assert!(matches!(
        act(
            &fx,
            member(1),
            &c.key,
            C::Pause(PauseCampaign {
                note: Some("x".repeat(2001))
            })
        )
        .await
        .unwrap_err(),
        CampaignsError::Invalid(_)
    ));
}

#[tokio::test]
async fn a_paused_campaign_can_be_stopped() {
    let fx = Fx::new().await;
    let c = fx.live(&member(1), "Pause then stop").await;
    act(&fx, member(1), &c.key, C::Pause(PauseCampaign::default()))
        .await
        .unwrap();
    let s = act(
        &fx,
        member(1),
        &c.key,
        stop(StopReason::OutOfCapacity, OpenTasks::Keep),
    )
    .await
    .unwrap();
    assert_eq!(s.status, S::Stopped);
    assert_eq!(s.paused_note, None);
}

/// A campaign that ran from 2026-11-01 (the fixture clock starts on 2026-10-20, so the test
/// moves it), stopped and measuring.
async fn measuring(fx: &Fx, name: &str) -> wrapt_campaigns_api::Campaign {
    fx.clock.set("2026-11-01T09:00:00Z".parse().unwrap());
    let c = fx.live(&member(1), name).await;
    fx.clock.set("2026-11-15T09:00:00Z".parse().unwrap());
    act(
        fx,
        member(1),
        &c.key,
        stop(StopReason::GoalMetEarly, OpenTasks::Keep),
    )
    .await
    .unwrap();
    act(fx, member(1), &c.key, C::Measure).await.unwrap()
}

#[tokio::test]
async fn closing_needs_every_window_taken_or_waived_with_a_reason() {
    let fx = Fx::new().await;
    let c = measuring(&fx, "Closing").await;
    assert_eq!(c.allowed_actions, ["close"]);
    // The windows are not due and none is taken: a close without a waiver is refused.
    assert_eq!(
        act(&fx, member(1), &c.key, C::Close(verdict(None)))
            .await
            .unwrap_err(),
        guard(GuardKind::Readouts)
    );
    assert_eq!(
        act(&fx, member(1), &c.key, C::Close(verdict(Some("   "))))
            .await
            .unwrap_err(),
        CampaignsError::Invalid(vec![wrapt_core::FieldError::new(
            "/verdict/waive/reason",
            "invalid_value",
            "The text is required and too long texts are refused."
        )])
    );
    assert_eq!(fx.event_count("campaigns.campaign.closed").await, 0);
    let closed = act(
        &fx,
        member(1),
        &c.key,
        C::Close(verdict(Some("The audience was too small"))),
    )
    .await
    .unwrap();
    assert_eq!(closed.status, S::Closed);
    assert!(closed.closed_at.is_some());
    let v = closed.verdict.as_ref().unwrap();
    assert_eq!(
        (v.met, v.decision, v.by.id),
        (true, Decision::Scale, user(1))
    );
    let w = v.waiver.as_ref().unwrap();
    assert_eq!(w.reason, "The audience was too small");
    assert_eq!(
        w.windows,
        [
            WindowKey::Launch30,
            WindowKey::Launch90,
            WindowKey::Stop30,
            WindowKey::Stop90
        ]
    );
    let waivers: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM campaigns.readout WHERE campaign_id = $1 AND kind = 'waiver'",
    )
    .bind(c.id.as_uuid())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(waivers, 4);
    let ev = fx.events("campaigns.campaign.closed").await;
    assert_eq!(ev.len(), 1);
    let payload: serde_json::Value = ev[0].get("payload");
    assert_eq!(payload["decision"], "scale");
    assert_eq!(payload["waived"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn taken_windows_need_no_waiver() {
    let fx = Fx::new().await;
    let c = measuring(&fx, "All taken").await;
    for w in ["launch_30", "launch_90", "stop_30", "stop_90"] {
        sqlx::query(
            "INSERT INTO campaigns.readout (id, campaign_id, window_key, kind, taken_at, author_id, created_at, base_date) \
             SELECT $1, c.id, $3, 'human', now(), $4, now(), \
                    (CASE WHEN $3 LIKE 'launch%' THEN c.launched_at ELSE c.stopped_at END AT TIME ZONE 'UTC')::date \
             FROM campaigns.campaign c WHERE c.id = $2",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(c.id.as_uuid())
        .bind(w)
        .bind(user(1).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    let closed = act(&fx, member(1), &c.key, C::Close(verdict(None)))
        .await
        .unwrap();
    assert!(closed.verdict.unwrap().waiver.is_none());
    assert_eq!(fx.event_count("campaigns.campaign.closed").await, 1);
    // A repeated close is an idempotent no-op.
    let again = act(&fx, member(1), &c.key, C::Close(verdict(None)))
        .await
        .unwrap();
    assert_eq!(again.version, closed.version);
    assert_eq!(fx.event_count("campaigns.campaign.closed").await, 1);
}

#[tokio::test]
async fn a_window_that_is_past_due_still_needs_a_readout_or_a_waiver() {
    let fx = Fx::new().await;
    let c = measuring(&fx, "Due but untaken").await;
    fx.clock.set("2027-06-01T09:00:00Z".parse().unwrap());
    assert_eq!(
        act(&fx, member(1), &c.key, C::Close(verdict(None)))
            .await
            .unwrap_err(),
        guard(GuardKind::Readouts)
    );
}

#[tokio::test]
async fn a_closed_campaign_refuses_everything_but_the_verdict_correction() {
    let fx = Fx::new().await;
    let c = measuring(&fx, "Sealed").await;
    let closed = act(&fx, member(1), &c.key, C::Close(verdict(Some("Too early"))))
        .await
        .unwrap();
    let cx = fx.cx(member(1));
    assert_eq!(
        fx.service
            .update(&cx, &c.key, patch(json!({"audience": "x"})), None)
            .await
            .unwrap_err(),
        CampaignsError::Closed
    );
    for command in [
        C::Plan,
        C::Launch,
        C::Resume,
        C::Measure,
        C::Complete,
        C::Pause(PauseCampaign::default()),
    ] {
        assert_eq!(
            act(&fx, member(1), &c.key, command).await.unwrap_err(),
            CampaignsError::Closed
        );
    }
    assert_eq!(
        act(
            &fx,
            admin(2),
            &c.key,
            C::Reopen(ReopenCampaign {
                reason: "no".into()
            })
        )
        .await
        .unwrap_err(),
        CampaignsError::Closed
    );
    // The owner and admins correct the learning; the team and viewers cannot.
    fx.service
        .update(&fx.cx(admin(2)), &c.key, patch(json!({})), None)
        .await
        .unwrap_err();
    let correct = |learn: &str| {
        C::CorrectVerdict(CorrectVerdict {
            learn: learn.into(),
            reason: "Wrong cohort".into(),
        })
    };
    let fixed = act(
        &fx,
        member(1),
        &c.key,
        correct("The webinar converts only with a demo"),
    )
    .await
    .unwrap();
    let v = fixed.verdict.unwrap();
    assert_eq!(v.learn, "The webinar converts only with a demo");
    assert_eq!(v.corrections.len(), 1);
    assert_eq!(v.corrections[0].was, "Webinars with a demo convert");
    assert_eq!(v.corrections[0].reason, "Wrong cohort");
    let again = act(&fx, admin(2), &c.key, correct("Second correction"))
        .await
        .unwrap();
    assert_eq!(again.verdict.unwrap().corrections.len(), 2);
    assert!(again.version > closed.version);
    assert_eq!(
        fx.event_count("campaigns.campaign.updated").await,
        2 + 2,
        "reason patch, plan, two corrections"
    );
    assert_eq!(
        act(&fx, member(5), &c.key, correct("Viewer"))
            .await
            .unwrap_err(),
        CampaignsError::Forbidden
    );
}

#[tokio::test]
async fn the_team_cannot_measure_or_correct_but_can_run_the_rest() {
    let fx = Fx::new().await;
    fx.clock.set("2026-11-01T09:00:00Z".parse().unwrap());
    let c = fx.live(&member(1), "Team run").await;
    fx.service
        .update(
            &fx.cx(member(1)),
            &c.key,
            patch(json!({"team": [user(2).as_uuid()]})),
            None,
        )
        .await
        .unwrap();
    act(&fx, member(2), &c.key, C::Pause(PauseCampaign::default()))
        .await
        .unwrap();
    act(&fx, member(2), &c.key, C::Resume).await.unwrap();
    act(
        &fx,
        member(2),
        &c.key,
        stop(StopReason::Other, OpenTasks::Keep),
    )
    .await
    .unwrap();
    assert_eq!(
        act(&fx, member(2), &c.key, C::Measure).await.unwrap_err(),
        CampaignsError::Forbidden
    );
    assert!(act(&fx, member(1), &c.key, C::Measure).await.is_ok());
    let admin_view = fx.service.campaign(&fx.cx(admin(4)), &c.key).await.unwrap();
    assert_eq!(admin_view.allowed_actions, ["close"]);
    let team_view = fx
        .service
        .campaign(&fx.cx(member(2)), &c.key)
        .await
        .unwrap();
    assert_eq!(team_view.allowed_actions, ["close"]);
    let viewer = fx
        .service
        .campaign(&fx.cx(member(5)), &c.key)
        .await
        .unwrap();
    assert!(viewer.allowed_actions.is_empty());
}

#[tokio::test]
async fn a_viewer_cannot_act_and_a_stale_if_match_is_refused() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Viewed").await;
    assert_eq!(
        act(&fx, member(5), &c.key, C::Plan).await.unwrap_err(),
        CampaignsError::Forbidden
    );
    let stale = wrapt_core::Version::try_from(9).ok();
    assert!(matches!(
        fx.service
            .act(&fx.cx(member(1)), &c.key, C::Plan, stale)
            .await
            .unwrap_err(),
        CampaignsError::VersionConflict { .. }
    ));
    assert_eq!(
        act(&fx, member(1), "MC-9999", C::Plan).await.unwrap_err(),
        CampaignsError::NotFound
    );
}

#[tokio::test]
async fn the_chip_state_of_the_graph_entity_follows_the_status() {
    let fx = Fx::new().await;
    let c = fx.live(&member(1), "Chipped").await;
    let chip: Option<String> =
        sqlx::query_scalar("SELECT chip_state FROM graph.entity WHERE id = $1")
            .bind(c.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(chip.as_deref(), Some("live"));
}
