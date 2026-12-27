//! Readout windows: taken only when due, waived with a reason, and seen by the close guard
//! (amendment A5).

use serde_json::json;
use sqlx::Row;
use wrapt_campaigns_api::{
    CampaignsError, CloseCampaign, Decision, LifecycleCommand as C, NewVerdict, OpenTasks,
    StopCampaign, StopReason, TakeReadout, WaiveReadout, WaiveWindows, WindowKey, WindowState,
};

use crate::support::{Fx, cmd, member};

fn waive(reason: &str) -> WaiveReadout {
    WaiveReadout {
        reason: reason.into(),
    }
}

fn state(ws: &[wrapt_campaigns_api::ReadoutWindow], key: WindowKey) -> WindowState {
    ws.iter().find(|w| w.key == key).unwrap().state
}

#[tokio::test]
async fn a_window_is_taken_only_from_its_due_day_and_only_once() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    // Launched 2026-10-20: launch_30 is due 2026-11-19.
    let c = fx.live(&owner, "Readouts").await;
    let ws = fx.service.readouts(&cx, &c.key).await.unwrap();
    assert_eq!(ws.len(), 2, "only the launch windows exist while live");
    assert_eq!(ws[0].due_date.to_string(), "2026-11-19");
    assert_eq!(state(&ws, WindowKey::Launch30), WindowState::Scheduled);

    let premature = fx
        .service
        .take_readout(&cx, &c.key, WindowKey::Launch30, TakeReadout::default())
        .await;
    assert_eq!(premature.unwrap_err(), CampaignsError::WindowNotReady);
    fx.days(29); // 2026-11-18: the day before
    assert_eq!(
        fx.service
            .take_readout(&cx, &c.key, WindowKey::Launch30, TakeReadout::default())
            .await
            .unwrap_err(),
        CampaignsError::WindowNotReady
    );
    fx.days(1); // 2026-11-19: the due day is ready
    let text = json!({"type": "doc", "content": []});
    let r = fx
        .service
        .take_readout(&cx, &c.key, WindowKey::Launch30, cmd(json!({"text": text})))
        .await
        .unwrap();
    assert_eq!(r.window, WindowKey::Launch30);
    assert_eq!(r.text, Some(text));
    assert_eq!(r.author.name, "Fictional person");
    let ws = fx.service.readouts(&cx, &c.key).await.unwrap();
    assert_eq!(state(&ws, WindowKey::Launch30), WindowState::Taken);
    assert_eq!(ws[0].readout_id, Some(r.id));
    assert_eq!(
        fx.service
            .take_readout(&cx, &c.key, WindowKey::Launch30, TakeReadout::default())
            .await
            .unwrap_err(),
        CampaignsError::WindowNotReady
    );
    assert_eq!(fx.event_count("campaigns.readout.recorded").await, 1);
    // A window the campaign has no dates for does not exist yet.
    assert_eq!(
        fx.service
            .take_readout(&cx, &c.key, WindowKey::Stop30, TakeReadout::default())
            .await
            .unwrap_err(),
        CampaignsError::WindowNotReady
    );
}

#[tokio::test]
async fn a_waiver_needs_a_reason_and_marks_the_window_waived() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Waivers").await;
    for reason in ["", "   "] {
        assert!(matches!(
            fx.service
                .waive_readout(&cx, &c.key, WindowKey::Launch90, waive(reason))
                .await,
            Err(CampaignsError::Invalid(_))
        ));
    }
    let w = fx
        .service
        .waive_readout(&cx, &c.key, WindowKey::Launch90, waive("Event cancelled"))
        .await
        .unwrap();
    assert_eq!(w.kind, wrapt_campaigns_api::ReadoutKind::Waiver);
    let ws = fx.service.readouts(&cx, &c.key).await.unwrap();
    let win = ws.iter().find(|w| w.key == WindowKey::Launch90).unwrap();
    assert_eq!(win.state, WindowState::Waived);
    let waiver = win.waiver.as_ref().unwrap();
    assert_eq!(waiver.reason, "Event cancelled");
    assert_eq!(waiver.by.name, "Fictional person");
    assert_eq!(
        fx.service
            .waive_readout(&cx, &c.key, WindowKey::Launch90, waive("again"))
            .await
            .unwrap_err(),
        CampaignsError::Conflict
    );
    let payload: serde_json::Value =
        fx.events("campaigns.readout.recorded").await[0].get("payload");
    assert_eq!(payload["kind"], "waiver");
    assert!(!payload.to_string().contains("Event cancelled"));
}

#[tokio::test]
async fn the_close_guard_sees_taken_and_waived_windows() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Close guard").await;
    let stop = C::Stop(StopCampaign {
        reason: StopReason::Budget,
        note: None,
        open_tasks: OpenTasks::Keep,
    });
    fx.service.act(&cx, &c.key, stop, None).await.unwrap();
    fx.service.act(&cx, &c.key, C::Measure, None).await.unwrap();
    let close = |waive: Option<&str>| {
        C::Close(CloseCampaign {
            verdict: NewVerdict {
                met: Some(false),
                decision: Decision::Iterate,
                learn: "Too early to tell".into(),
                cost_per_result: None,
                override_: None,
                waive: waive.map(|r| WaiveWindows { reason: r.into() }),
            },
        })
    };
    // Four windows exist; none is taken: closing needs the waiver.
    assert_eq!(fx.service.readouts(&cx, &c.key).await.unwrap().len(), 4);
    assert!(matches!(
        fx.service.act(&cx, &c.key, close(None), None).await,
        Err(CampaignsError::GuardFailed { .. })
    ));
    // Taking one and waiving the others by hand satisfies it without a closing waiver.
    fx.days(30);
    fx.service
        .take_readout(&cx, &c.key, WindowKey::Launch30, TakeReadout::default())
        .await
        .unwrap();
    for w in [WindowKey::Launch90, WindowKey::Stop30, WindowKey::Stop90] {
        fx.service
            .waive_readout(&cx, &c.key, w, waive("Not worth measuring"))
            .await
            .unwrap();
    }
    assert!(fx.service.act(&cx, &c.key, close(None), None).await.is_ok());
}

#[tokio::test]
async fn an_agent_can_neither_take_nor_waive_a_readout() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Agent readouts").await;
    fx.days(30);
    let agent = fx.agent_cx(true);
    assert_eq!(
        fx.service
            .take_readout(&agent, &c.key, WindowKey::Launch30, TakeReadout::default())
            .await
            .unwrap_err(),
        CampaignsError::AgentUnsupported
    );
    assert_eq!(
        fx.service
            .waive_readout(&agent, &c.key, WindowKey::Launch30, waive("Not needed"))
            .await
            .unwrap_err(),
        CampaignsError::AgentUnsupported
    );
    let ws = fx.service.readouts(&fx.cx(owner), &c.key).await.unwrap();
    assert_eq!(state(&ws, WindowKey::Launch30), WindowState::Ready);
    assert_eq!(fx.event_count("campaigns.readout.recorded").await, 0);
}

async fn readout_rows(fx: &Fx, key: &str) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT r.window_key, r.base_date::text FROM campaigns.readout r \
         JOIN campaigns.campaign c ON c.id = r.campaign_id WHERE c.number = $1 \
         ORDER BY r.taken_at, r.base_date, r.window_key",
    )
    .bind(key.trim_start_matches("MC-").parse::<i64>().unwrap())
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn nothing_is_taken_or_waived_before_the_campaign_has_launched() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    // Planned for 2026-11-01; by the time the clock reaches 2026-12-20 its start-based windows
    // would be due, but it has not launched.
    let c = fx.planned(&owner, "Prelaunch").await;
    fx.days(60);
    let ws = fx.service.readouts(&cx, &c.key).await.unwrap();
    assert_eq!(state(&ws, WindowKey::Launch30), WindowState::Scheduled);
    assert_eq!(
        fx.service
            .take_readout(&cx, &c.key, WindowKey::Launch30, TakeReadout::default())
            .await
            .unwrap_err(),
        CampaignsError::WindowNotReady
    );
    assert_eq!(
        fx.service
            .waive_readout(&cx, &c.key, WindowKey::Launch90, waive("Planned away"))
            .await
            .unwrap_err(),
        CampaignsError::WindowNotReady
    );
    assert!(readout_rows(&fx, &c.key).await.is_empty());
    // Launching later counts the windows from the launch.
    fx.service.act(&cx, &c.key, C::Launch, None).await.unwrap();
    let ws = fx.service.readouts(&cx, &c.key).await.unwrap();
    assert_eq!(state(&ws, WindowKey::Launch30), WindowState::Scheduled);
    assert_eq!(ws[0].due_date.to_string(), "2027-01-18");
}

#[tokio::test]
async fn a_readout_counts_only_for_the_dates_it_was_taken_under() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Moving launch").await; // launched 2026-10-20
    fx.days(30);
    fx.service
        .take_readout(&cx, &c.key, WindowKey::Launch30, TakeReadout::default())
        .await
        .unwrap();
    let ws = fx.service.readouts(&cx, &c.key).await.unwrap();
    assert_eq!(state(&ws, WindowKey::Launch30), WindowState::Taken);
    assert_eq!(
        readout_rows(&fx, &c.key).await,
        [("launch_30".to_owned(), "2026-10-20".to_owned())]
    );
    // The launch date moves (a relaunch): the readout no longer satisfies the new interval,
    // and stays in history.
    sqlx::query("UPDATE campaigns.campaign SET launched_at = launched_at + interval '15 days' WHERE number = 1")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let ws = fx.service.readouts(&cx, &c.key).await.unwrap();
    assert_eq!(state(&ws, WindowKey::Launch30), WindowState::Scheduled);
    assert_eq!(ws[0].due_date.to_string(), "2026-12-04");
    assert!(ws[0].readout_id.is_none());
    fx.days(15);
    fx.service
        .take_readout(&cx, &c.key, WindowKey::Launch30, TakeReadout::default())
        .await
        .unwrap();
    assert_eq!(
        readout_rows(&fx, &c.key).await,
        [
            ("launch_30".to_owned(), "2026-10-20".to_owned()),
            ("launch_30".to_owned(), "2026-11-04".to_owned()),
        ]
    );
    let ws = fx.service.readouts(&cx, &c.key).await.unwrap();
    assert_eq!(state(&ws, WindowKey::Launch30), WindowState::Taken);
}

#[tokio::test]
async fn a_reopened_and_stopped_again_campaign_does_not_reuse_its_old_stop_readouts() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let admin_cx = fx.cx(crate::support::admin(2));
    let c = fx.live(&owner, "Stop twice").await;
    let stop = || {
        C::Stop(StopCampaign {
            reason: StopReason::Budget,
            note: None,
            open_tasks: OpenTasks::Keep,
        })
    };
    fx.service.act(&cx, &c.key, stop(), None).await.unwrap(); // stopped 2026-10-20
    fx.days(30);
    fx.service
        .take_readout(&cx, &c.key, WindowKey::Stop30, TakeReadout::default())
        .await
        .unwrap();
    fx.service
        .act(
            &admin_cx,
            &c.key,
            C::Reopen(wrapt_campaigns_api::ReopenCampaign {
                reason: "Budget back".into(),
            }),
            None,
        )
        .await
        .unwrap();
    fx.days(5);
    fx.service.act(&cx, &c.key, stop(), None).await.unwrap(); // stopped again, 2026-11-24
    let ws = fx.service.readouts(&cx, &c.key).await.unwrap();
    assert_eq!(
        state(&ws, WindowKey::Stop30),
        WindowState::Scheduled,
        "the old stop readout belongs to the old stop"
    );
    let rows = readout_rows(&fx, &c.key).await;
    assert!(
        rows.iter()
            .any(|(k, b)| k == "stop_30" && b == "2026-10-20")
    );
    // Measuring again and closing needs the readouts again.
    fx.service.act(&cx, &c.key, C::Measure, None).await.unwrap();
    assert!(matches!(
        fx.service
            .act(
                &cx,
                &c.key,
                C::Close(CloseCampaign {
                    verdict: NewVerdict {
                        met: Some(false),
                        decision: Decision::Iterate,
                        learn: "Again".into(),
                        cost_per_result: None,
                        override_: None,
                        waive: None,
                    },
                }),
                None,
            )
            .await,
        Err(CampaignsError::GuardFailed { .. })
    ));
}
