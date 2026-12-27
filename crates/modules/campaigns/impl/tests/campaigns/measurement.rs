//! Measuring a campaign (CM3a): goal setting against the metric shape and the lookback, goal
//! progress, the retraction correction, pacing, pauses, the headline, secondary metrics,
//! guardrails, impact, the funnel, frozen readouts and the computed verdict.

use serde_json::json;
use sqlx::Row;
use wrapt_campaigns::ports::{
    ConversionFigures, DealFacts, ImpactFigures, RevenueState, SessionCounts, TouchedPerson,
};
use wrapt_campaigns_api::{
    CampaignsError, CloseCampaign, Decision, FunnelStageKey, GoalModel, GoalState,
    LifecycleCommand as C, Money, NewVerdict, OpenTasks, PacingLabel, SetGoal, StopCampaign,
    StopReason, TakeReadout, VerdictOverride, WaiveWindows, WindowKey, WindowState,
};
use wrapt_core::{Timestamp, time::Clock};

use crate::support::{Fx, agent_member, cmd, member, user};

const LAUNCH: &str = "2026-10-20T13:06:11Z";

#[allow(clippy::needless_pass_by_value)]
fn goal(v: serde_json::Value) -> SetGoal {
    let mut base = json!({"metric_key": "MET-1", "target": 100.0, "due_date": "2026-12-15"});
    base.as_object_mut()
        .unwrap()
        .extend(v.as_object().unwrap().clone());
    cmd(base)
}

fn person(key: &str, s: bool, i: bool, l: bool) -> TouchedPerson {
    TouchedPerson {
        person_key: Some(key.to_owned()),
        converted_at: "2026-10-25T10:00:00Z".parse().unwrap(),
        first_touch_at: "2026-10-21T10:00:00Z".parse().unwrap(),
        last_touch_at: "2026-10-24T10:00:00Z".parse().unwrap(),
        touch_count: 2,
        sourced: s,
        influenced: i,
        last_non_direct: l,
    }
}

fn usd(n: i64) -> Money {
    Money {
        amount_minor: n,
        currency: "USD".into(),
    }
}

#[tokio::test]
async fn goal_setting_checks_the_metric_shape_the_lookback_and_stores_the_curve() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Goal shape").await;
    fx.shape.reject("MET-2", "a count of events, not people");

    assert_eq!(
        fx.service
            .set_goal(&cx, &c.key, goal(json!({"metric_key": "MET-2"})), None)
            .await
            .unwrap_err(),
        CampaignsError::UnmeasuredMetric
    );
    for model in ["influenced", "last_non_direct", "first"] {
        assert_eq!(
            fx.service
                .set_goal(
                    &cx,
                    &c.key,
                    goal(json!({"metric_key": "MET-2", "model": model})),
                    None
                )
                .await
                .unwrap_err(),
            CampaignsError::UnmeasuredMetric,
            "{model}"
        );
    }
    // An observational goal is measured through attribution too, so the same shape check applies.
    assert_eq!(
        fx.service
            .set_goal(
                &cx,
                &c.key,
                goal(json!({"metric_key": "MET-2", "model": "observational"})),
                None,
            )
            .await
            .unwrap_err(),
        CampaignsError::UnmeasuredMetric
    );

    for bad in [0, 181, -5] {
        assert_eq!(
            fx.service
                .set_goal(&cx, &c.key, goal(json!({"lookback_days": bad})), None)
                .await
                .unwrap_err(),
            CampaignsError::LookbackOutOfRange,
            "{bad}"
        );
    }
    // The default comes from the setting; an explicit value and the curve are stored.
    let d = fx
        .service
        .set_goal(&cx, &c.key, goal(json!({})), None)
        .await
        .unwrap()
        .applied()
        .unwrap();
    assert_eq!(d.lookback_days, 90);
    fx.setting("campaigns.lookback_days", json!(45)).await;
    let d = fx
        .service
        .set_goal(&cx, &c.key, goal(json!({})), None)
        .await
        .unwrap()
        .applied()
        .unwrap();
    assert_eq!(d.lookback_days, 45);
    let e = fx
        .service
        .set_goal(
            &cx,
            &c.key,
            goal(json!({"lookback_days": 30, "curve": {"weekly_weights": [1.0, 2.0, 3.0]}})),
            None,
        )
        .await
        .unwrap()
        .applied()
        .unwrap();
    assert_eq!(e.lookback_days, 30);
    assert_eq!(e.curve.as_ref().unwrap().weekly_weights, [1.0, 2.0, 3.0]);
    let stored = fx.service.goals(&cx, &c.key).await.unwrap();
    assert_eq!(stored[0].lookback_days, 30);
    assert_eq!(stored[0].curve, e.curve);
}

#[tokio::test]
async fn the_measurement_evaluates_from_launch_to_today_and_degrades_when_analytics_fails() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Progress").await;
    fx.evaluator.set(Some(40.0));
    let through: Timestamp = "2026-10-20T12:00:00Z".parse().unwrap();
    fx.evaluator.set_data_through(Some(through));
    fx.days(2);

    let m = fx.service.measurement(&cx, &c.key).await.unwrap();
    let g = m.goal.unwrap();
    assert_eq!((g.state, g.current), (GoalState::Measured, Some(40.0)));
    assert_eq!(
        (
            g.metric_key.as_str(),
            g.metric_name.as_str(),
            g.metric_version
        ),
        ("MET-1", "Qualified leads", Some(1))
    );
    assert_eq!(
        (g.model, g.target, g.lookback_days),
        (GoalModel::First, 100.0, 90)
    );
    assert_eq!(g.label, None);
    assert_eq!(m.data_through, Some(through));
    let call = fx.evaluator.calls.lock().unwrap().last().unwrap().clone();
    assert_eq!(call.slug, c.slug);
    assert_eq!(call.from.to_string(), LAUNCH);
    assert_eq!(call.to, fx.clock.now());
    assert_eq!((call.metric_version, call.lookback_days), (Some(1), 90));

    fx.evaluator
        .set_unmeasured(Some("not a person-level metric"));
    let g = fx
        .service
        .measurement(&cx, &c.key)
        .await
        .unwrap()
        .goal
        .unwrap();
    assert_eq!((g.state, g.current), (GoalState::Unmeasured, None));
    assert_eq!(
        g.unmeasured_reason.as_deref(),
        Some("not a person-level metric")
    );
    fx.evaluator.set_unmeasured(None);

    fx.evaluator
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    fx.touches
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let m = fx.service.measurement(&cx, &c.key).await.unwrap();
    let g = m.goal.unwrap();
    assert_eq!((g.state, g.current), (GoalState::Unmeasured, None));
    assert_eq!(g.unmeasured_reason.as_deref(), Some("unavailable"));
    assert_eq!(m.pacing, None);
}

#[tokio::test]
async fn an_observational_goal_is_labelled_not_attributed() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Observed").await;
    fx.service
        .set_goal(
            &cx,
            &c.key,
            goal(json!({"model": "observational", "reason": "Brand work"})),
            None,
        )
        .await
        .unwrap();
    fx.evaluator.set(Some(7.0));
    let g = fx
        .service
        .measurement(&cx, &c.key)
        .await
        .unwrap()
        .goal
        .unwrap();
    assert_eq!(g.label.as_deref(), Some("not attributed"));
    assert_eq!(g.current, Some(7.0));
}

#[tokio::test]
async fn a_retraction_comes_off_the_goal_value_and_the_views_reconcile() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Corrections").await;
    for k in ["P-1", "P-2"] {
        fx.keys.person(k);
    }
    *fx.touches.people.lock().unwrap() = vec![
        person("P-1", true, true, true),
        person("P-2", true, true, false),
        TouchedPerson {
            person_key: None,
            ..person("x", true, true, true)
        },
    ];
    fx.evaluator.set(Some(3.0));
    fx.evaluator.set_conversions(Some(ConversionFigures {
        events_all: 12,
        events_consented: 9,
        persons_converted: 8,
        persons_tracked: 6,
    }));

    let m = fx.service.measurement(&cx, &c.key).await.unwrap();
    assert_eq!(m.goal.as_ref().unwrap().current, Some(3.0));
    assert_eq!(m.corrections, 0);
    assert_eq!(
        (
            m.views.sourced,
            m.views.influenced,
            m.views.last_non_direct,
            m.views.no_crm_person
        ),
        (3, 3, 2, 1)
    );
    assert_eq!(
        m.views.note,
        "influenced counts are not additive across campaigns"
    );
    assert!(m.coverage.reconcilable);
    assert_eq!(m.coverage.label, None);
    assert_eq!(m.coverage.persons.attributed_here, 3);
    assert_eq!(m.coverage.persons.attributed_elsewhere, 3);
    assert_eq!(m.coverage.persons.converted_no_tracked_touch, 2);
    assert_eq!(
        (
            m.coverage.events.all_conversions,
            m.coverage.events.by_consented
        ),
        (12, 9)
    );

    fx.service
        .retract_lead(
            &cx,
            &c.key,
            cmd(json!({"person_key": "P-2", "basis": "touch", "reason": "Our colleague"})),
        )
        .await
        .unwrap();
    let m = fx.service.measurement(&cx, &c.key).await.unwrap();
    assert_eq!(
        m.goal.as_ref().unwrap().current,
        Some(2.0),
        "the retracted person comes off"
    );
    assert_eq!(m.corrections, 1);
    assert_eq!((m.views.sourced, m.views.influenced), (2, 2));
    assert!(
        m.coverage.reconcilable,
        "the aggregate before correction equals the list"
    );
    let headline = fx.headline(&cx, &c.key).await;
    assert_eq!(headline.goal.unwrap().current, Some(2.0));
    assert_eq!(
        headline.leads, 1,
        "only P-1 is a lead; the visitor with no CRM person is not"
    );

    // Without the membership read the retraction cannot be corrected: no value is claimed.
    fx.touches
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let m = fx.service.measurement(&cx, &c.key).await.unwrap();
    let g = m.goal.unwrap();
    assert_eq!((g.state, g.current), (GoalState::Unmeasured, None));
    assert_eq!(m.coverage.label.as_deref(), Some("coverage unknown"));
    assert_eq!(m.corrections, 0);
}

#[tokio::test]
async fn a_manual_link_is_shown_beside_the_model_figures_and_never_merged_into_them() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Also linked").await;
    for k in ["P-1", "P-2"] {
        fx.keys.person(k);
    }
    *fx.touches.people.lock().unwrap() = vec![person("P-1", true, true, false)];
    fx.evaluator.set(Some(1.0));
    for p in ["P-1", "P-2"] {
        fx.service
            .add_lead(
                &cx,
                &c.key,
                cmd(json!({"person_key": p, "evidence": {"text": "Seen"}})),
            )
            .await
            .unwrap();
    }
    let m = fx.service.measurement(&cx, &c.key).await.unwrap();
    assert_eq!((m.views.sourced, m.views.also_linked), (1, 1));
    assert_eq!(m.goal.unwrap().current, Some(1.0));
}

#[tokio::test]
async fn pacing_labels_follow_the_thresholds_and_the_curve() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Pacing").await;
    fx.days(28); // 2026-11-17: day 29 of 57
    let pace = |v: Option<f64>| {
        fx.evaluator.set(v);
        let (fx, cx, key) = (&fx, cx.clone(), c.key.clone());
        async move { fx.service.pacing(&cx, &key).await.unwrap().unwrap() }
    };
    let p = pace(None).await;
    assert_eq!(p.label, PacingLabel::NoData);
    let p = pace(Some(60.0)).await;
    assert_eq!(p.label, PacingLabel::Ahead);
    assert!(
        p.expected_today > 50.0 && p.expected_today < 52.0,
        "{}",
        p.expected_today
    );
    assert_eq!(p.forecast_label, "projection");
    assert_eq!(
        (p.thresholds.ahead_pct, p.thresholds.behind_pct),
        (110.0, 90.0)
    );
    assert_eq!(pace(Some(50.0)).await.label, PacingLabel::OnPace);
    assert_eq!(pace(Some(20.0)).await.label, PacingLabel::Behind);
    // The thresholds are settings.
    fx.setting("campaigns.pacing.behind_pct", json!(30)).await;
    assert_eq!(pace(Some(20.0)).await.label, PacingLabel::OnPace);
    // The pacing is also part of the measurement.
    let m = fx.service.measurement(&cx, &c.key).await.unwrap();
    assert_eq!(m.pacing.unwrap().current, 20.0);
}

#[tokio::test]
async fn pause_and_resume_write_a_period_that_pacing_leaves_out() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Paused pacing").await;
    fx.service
        .act(&cx, &c.key, C::Pause(Default::default()), None)
        .await
        .unwrap();
    let open: i64 =
        sqlx::query_scalar("SELECT count(*) FROM campaigns.pause_period WHERE resumed_at IS NULL")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(open, 1);
    fx.days(3);
    fx.service.act(&cx, &c.key, C::Resume, None).await.unwrap();
    let rows: Vec<(bool,)> =
        sqlx::query_as("SELECT resumed_at IS NOT NULL FROM campaigns.pause_period")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(rows, [(true,)]);
    fx.evaluator.set(Some(1.0));
    let p = fx.service.pacing(&cx, &c.key).await.unwrap().unwrap();
    assert_eq!(p.paused_days, 3);

    // Stopping a paused campaign closes its pause too.
    fx.service
        .act(&cx, &c.key, C::Pause(Default::default()), None)
        .await
        .unwrap();
    fx.service
        .act(
            &cx,
            &c.key,
            C::Stop(StopCampaign {
                reason: StopReason::Budget,
                note: None,
                open_tasks: OpenTasks::Keep,
            }),
            None,
        )
        .await
        .unwrap();
    let open: i64 =
        sqlx::query_scalar("SELECT count(*) FROM campaigns.pause_period WHERE resumed_at IS NULL")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(open, 0);
}

#[tokio::test]
async fn the_headline_carries_the_value_freshness_and_the_union_lead_count() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Headline").await;
    for k in ["P-1", "P-2", "P-3"] {
        fx.keys.person(k);
    }
    let through: Timestamp = "2026-10-20T12:30:00Z".parse().unwrap();
    fx.evaluator.set(Some(5.0));
    fx.evaluator.set_data_through(Some(through));
    *fx.touches.people.lock().unwrap() = vec![
        person("P-1", true, true, true),
        person("P-2", true, true, true),
    ];
    // P-2 is both an analytics person and linked by hand: one lead.
    for p in ["P-2", "P-3"] {
        fx.service
            .add_lead(
                &cx,
                &c.key,
                cmd(json!({"person_key": p, "evidence": {"text": "Seen"}})),
            )
            .await
            .unwrap();
    }
    let h = fx.headline(&cx, &c.key).await;
    assert_eq!(h.goal.unwrap().current, Some(5.0));
    assert_eq!(h.data_through, Some(through));
    assert_eq!(h.leads, 3);

    // If analytics fails the headline is links-only and never an error.
    fx.evaluator
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    fx.touches
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let h = fx.headline(&cx, &c.key).await;
    assert_eq!(h.goal.unwrap().current, None);
    assert_eq!(h.leads, 2);
    assert_eq!(h.data_through, None);
}

#[tokio::test]
async fn a_guardrail_breaches_and_recovers_without_touching_the_goal_or_the_verdict() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Guardrails").await;
    fx.service
        .set_goal(
            &cx,
            &c.key,
            goal(json!({
                "reason": "Add guards",
                "secondary": [{"metric_key": "MET-2", "metric_version": 3}],
                "guardrails": [
                    {"metric_key": "MET-2", "metric_version": 3, "direction": "up", "tolerance_pct": 10},
                    {"metric_key": "MET-1", "direction": "down"}
                ]
            })),
            None,
        )
        .await
        .unwrap();
    let launch: Timestamp = LAUNCH.parse().unwrap();
    let current = std::sync::Arc::new(std::sync::Mutex::new(85.0));
    let cur = current.clone();
    fx.evaluator.set_rate(move |key, version, from, _| {
        if key == "MET-1" {
            return Some(if from < launch { 10.0 } else { 10.5 });
        }
        assert_eq!(version, 3, "the pinned version is evaluated");
        Some(if from < launch {
            100.0
        } else {
            *cur.lock().unwrap()
        })
    });
    fx.evaluator.set(Some(1.0));
    fx.days(5);

    let m = fx.service.measurement(&cx, &c.key).await.unwrap();
    assert_eq!(m.secondary.len(), 1);
    assert_eq!(
        (
            m.secondary[0].name.as_str(),
            m.secondary[0].current,
            m.secondary[0].baseline
        ),
        ("Signups", Some(85.0), Some(100.0))
    );
    assert_eq!(m.guardrails.len(), 2);
    assert!(m.guardrails[0].breached, "85 against 100 at 10 percent");
    assert_eq!(m.guardrails[0].tolerance_pct, 10.0);
    assert!(
        !m.guardrails[1].breached,
        "10.5 against 10 down is within the default tolerance"
    );
    assert_eq!(
        m.guardrails[1].version, 1,
        "an unpinned entry takes the catalog version"
    );
    assert_eq!(m.goal.as_ref().unwrap().current, Some(1.0));

    *current.lock().unwrap() = 95.0;
    let m = fx.service.measurement(&cx, &c.key).await.unwrap();
    assert!(!m.guardrails[0].breached, "recovered");

    *current.lock().unwrap() = 85.0;
    fx.setting("campaigns.guardrail_tolerance_pct", json!(20))
        .await;
    let m = fx.service.measurement(&cx, &c.key).await.unwrap();
    assert!(
        m.guardrails[0].breached,
        "an entry's own tolerance wins over the setting"
    );
    assert!(!m.guardrails[1].breached);
}

#[tokio::test]
async fn impact_is_a_number_only_for_the_goals_pinned_metric_version() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Impact").await;
    let m = fx.service.measurement(&cx, &c.key).await.unwrap();
    assert!(m.impact.is_none(), "no launch annotation yet");
    let annotation = uuid::Uuid::now_v7();
    sqlx::query("UPDATE campaigns.campaign SET annotation_id = $2 WHERE number = $1")
        .bind(c.key.trim_start_matches("MC-").parse::<i64>().unwrap())
        .bind(annotation)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let figures = |version| ImpactFigures {
        metric_version: version,
        estimate: Some(4.5),
        ci_low: Some(1.0),
        ci_high: Some(8.0),
        status: "ok".into(),
        flags: vec!["confounded".into()],
    };
    *fx.impact.0.lock().unwrap() = Some(figures(Some(1)));
    let i = fx
        .service
        .measurement(&cx, &c.key)
        .await
        .unwrap()
        .impact
        .unwrap();
    assert_eq!(
        (i.annotation_id, i.status.as_str(), i.estimate),
        (annotation, "ok", Some(4.5))
    );
    assert_eq!(i.method, "pre/post (observational)");
    assert_eq!(i.flags, ["confounded"]);

    // The catalog certified a newer version and analytics estimated that one.
    *fx.impact.0.lock().unwrap() = Some(figures(Some(2)));
    let i = fx
        .service
        .measurement(&cx, &c.key)
        .await
        .unwrap()
        .impact
        .unwrap();
    assert_eq!(i.status, "version_mismatch");
    assert_eq!((i.estimate, i.ci_low, i.ci_high), (None, None, None));
}

fn deals(pipeline: &[i64], won: i64, revenue: RevenueState) -> DealFacts {
    DealFacts {
        qualified: i64::try_from(pipeline.len()).unwrap(),
        pipeline: vec![usd(pipeline.iter().sum())],
        won,
        revenue,
    }
}

#[tokio::test]
async fn the_funnel_has_cost_per_stage_pipeline_per_spend_and_unavailable_stages() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Funnel").await;
    fx.keys.person("P-1");
    fx.service
        .add_lead(
            &cx,
            &c.key,
            cmd(json!({"person_key": "P-1", "evidence": {"text": "Seen"}})),
        )
        .await
        .unwrap();
    let link = fx
        .service
        .add_link(
            &cx,
            &c.key,
            cmd(
                json!({"destination_url": "https://wrapt.example/x", "utm_source": "news",
                "utm_medium": "email", "code": "nl-1", "channel": "Email", "placement": "Header"}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(link.link.code, "nl-1");

    // No spend: costs are absent with a reason, never zero.
    *fx.funnel.sessions.lock().unwrap() = SessionCounts {
        total: 200,
        per_code: [("nl-1".to_owned(), 150)].into(),
        engaged: Some(80),
        data_through: Some("2026-10-20T12:00:00Z".parse().unwrap()),
    };
    *fx.funnel.deals.lock().unwrap() = deals(&[1000, 3000], 1, RevenueState::Absent);
    let f = fx.service.funnel(&cx, &c.key).await.unwrap();
    let keys: Vec<_> = f.stages.iter().map(|s| s.key).collect();
    assert_eq!(
        keys,
        [
            FunnelStageKey::Spend,
            FunnelStageKey::Reach,
            FunnelStageKey::Engagement,
            FunnelStageKey::Leads,
            FunnelStageKey::Qualified,
            FunnelStageKey::Pipeline,
            FunnelStageKey::Won
        ]
    );
    let stage =
        |f: &wrapt_campaigns_api::Funnel, k| f.stages.iter().find(|s| s.key == k).unwrap().clone();
    assert!(!stage(&f, FunnelStageKey::Spend).available);
    assert_eq!(
        stage(&f, FunnelStageKey::Reach).cost_reason.as_deref(),
        Some("no_spend")
    );
    assert_eq!(stage(&f, FunnelStageKey::Leads).count, Some(1));
    assert_eq!(f.pipeline_per_spend.reason.as_deref(), Some("no_spend"));
    assert_eq!(f.per_link.len(), 1);
    assert_eq!(
        (f.per_link[0].code.as_str(), f.per_link[0].sessions),
        ("nl-1", 150)
    );
    assert_eq!(f.per_link[0].label, "Email · Header");
    assert_eq!(f.data_through.unwrap().to_string(), "2026-10-20T12:00:00Z");

    // One currency of spend: cost per stage and pipeline per spend.
    fx.service
        .add_spend(
            &cx,
            &c.key,
            cmd(json!({"date": "2026-10-20", "amount": {"amount_minor": 2000, "currency": "USD"}})),
        )
        .await
        .unwrap();
    let f = fx.service.funnel(&cx, &c.key).await.unwrap();
    assert_eq!(stage(&f, FunnelStageKey::Reach).cost_per, Some(usd(10)));
    assert_eq!(stage(&f, FunnelStageKey::Leads).cost_per, Some(usd(2000)));
    assert_eq!(
        stage(&f, FunnelStageKey::Qualified).cost_per,
        Some(usd(1000))
    );
    assert_eq!(stage(&f, FunnelStageKey::Pipeline).cost_per, None);
    assert_eq!(
        stage(&f, FunnelStageKey::Pipeline).amount,
        Some(vec![usd(4000)])
    );
    assert_eq!(f.pipeline_per_spend.ratio, Some(2.0));
    assert_eq!(f.pipeline_per_spend.currency.as_deref(), Some("USD"));
    // Two pipelines with equal deal counts differ in ratio.
    *fx.funnel.deals.lock().unwrap() = deals(&[1000, 1000], 1, RevenueState::Absent);
    let g = fx.service.funnel(&cx, &c.key).await.unwrap();
    assert_eq!(
        stage(&g, FunnelStageKey::Qualified).count,
        stage(&f, FunnelStageKey::Qualified).count
    );
    assert_eq!(g.pipeline_per_spend.ratio, Some(1.0));
    // Won without a nonzero count has no cost.
    *fx.funnel.deals.lock().unwrap() = deals(&[1000], 0, RevenueState::Absent);
    let h = fx.service.funnel(&cx, &c.key).await.unwrap();
    assert_eq!(
        stage(&h, FunnelStageKey::Won).cost_reason.as_deref(),
        Some("no_results")
    );

    // A row in another currency (written past the checks) is left out: the cost stays.
    sqlx::query(
        "INSERT INTO campaigns.spend_entry (id, campaign_id, spent_on, amount_minor, currency, created_by, created_at, updated_at) \
         VALUES (gen_random_uuid(), $1, '2026-10-20', 500, 'EUR', $2, now(), now())",
    )
    .bind(c.id.as_uuid())
    .bind(user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let f = fx.service.funnel(&cx, &c.key).await.unwrap();
    let reach = stage(&f, FunnelStageKey::Reach);
    assert_eq!(reach.cost_reason, None);
    assert!(reach.cost_per.as_ref().is_some_and(|m| m.currency == "USD"));

    // Engagement the read cannot give is said so, and a failing source never fails the read.
    fx.funnel.sessions.lock().unwrap().engaged = None;
    let f = fx.service.funnel(&cx, &c.key).await.unwrap();
    assert!(!stage(&f, FunnelStageKey::Engagement).available);
    fx.funnel
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let f = fx.service.funnel(&cx, &c.key).await.unwrap();
    for k in [
        FunnelStageKey::Reach,
        FunnelStageKey::Qualified,
        FunnelStageKey::Won,
    ] {
        assert!(!stage(&f, k).available, "{k:?}");
    }
    assert!(stage(&f, FunnelStageKey::Leads).available);
}

#[tokio::test]
async fn the_won_stage_shows_revenue_only_when_the_source_says_it_is_known() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Revenue").await;
    let won = |f: &wrapt_campaigns_api::Funnel| {
        f.stages
            .iter()
            .find(|s| s.key == FunnelStageKey::Won)
            .unwrap()
            .clone()
    };
    *fx.funnel.deals.lock().unwrap() = deals(
        &[100],
        2,
        RevenueState::Known {
            won_value: vec![usd(9000)],
            mrr: vec![usd(300)],
        },
    );
    let f = fx.service.funnel(&cx, &c.key).await.unwrap();
    assert_eq!(
        (won(&f).count, won(&f).amount),
        (Some(2), Some(vec![usd(9000)]))
    );
    for state in [RevenueState::Hidden, RevenueState::Absent] {
        *fx.funnel.deals.lock().unwrap() = deals(&[100], 2, state);
        let f = fx.service.funnel(&cx, &c.key).await.unwrap();
        assert_eq!(
            (won(&f).count, won(&f).amount),
            (Some(2), None),
            "counts only"
        );
    }
}

async fn take(fx: &Fx, cx: &wrapt_core::Ctx, key: &str) -> wrapt_campaigns_api::Readout {
    fx.service
        .take_readout(cx, key, WindowKey::Launch30, TakeReadout::default())
        .await
        .unwrap()
}

#[tokio::test]
async fn taking_a_window_freezes_the_numbers_and_a_later_change_does_not_move_them() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Freeze").await;
    fx.keys.person("P-1");
    *fx.touches.people.lock().unwrap() = vec![person("P-1", true, true, true)];
    fx.evaluator.set(Some(120.0));
    fx.evaluator
        .set_data_through(Some("2026-11-18T00:00:00Z".parse().unwrap()));
    fx.service
        .add_spend(
            &cx,
            &c.key,
            cmd(json!({"date": "2026-11-01", "amount": {"amount_minor": 5000, "currency": "USD"}})),
        )
        .await
        .unwrap();
    fx.days(30);
    let r = take(&fx, &cx, &c.key).await;
    let n = r.numbers.clone().unwrap();
    assert_eq!(n["goal"]["current"], 120.0);
    assert_eq!(n["goal"]["metric_version"], 1);
    assert_eq!(n["views"]["sourced"], 1);
    assert_eq!(n["spend"][0]["amount_minor"], 5000);
    assert_eq!(n["metric_versions"]["goal"]["metric_key"], "MET-1");
    assert!(n["funnel"]["stages"].is_array());
    assert!(n["pacing"].is_object() && n["coverage"].is_object());
    assert_eq!(r.data_through.unwrap().to_string(), "2026-11-18T00:00:00Z");
    // The draft verdict is the goal over the window's own range.
    let v = r.draft_verdict.clone().unwrap();
    assert_eq!(v["met"], true);
    assert_eq!(v["computed"]["value"], 120.0);
    let call = fx.evaluator.calls.lock().unwrap().last().unwrap().clone();
    assert_eq!(
        call.to.to_string(),
        "2026-11-19T13:06:11Z",
        "launch plus thirty days"
    );

    // The catalog and the data move on; the readout does not.
    fx.catalog.set("MET-1", "Qualified leads", 4);
    fx.evaluator.set(Some(1.0));
    let ws = fx.service.readouts(&cx, &c.key).await.unwrap();
    let w = ws.iter().find(|w| w.key == WindowKey::Launch30).unwrap();
    assert_eq!(w.state, WindowState::Taken);
    assert_eq!(w.numbers.as_ref().unwrap(), &n);
    assert_eq!(w.draft_verdict.as_ref().unwrap(), &v);
    assert_eq!(w.data_through, r.data_through);
    let stored: serde_json::Value = sqlx::query("SELECT numbers FROM campaigns.readout")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
        .get("numbers");
    assert_eq!(stored, n);
}

#[tokio::test]
async fn a_draft_stores_numbers_without_taking_the_window_and_an_agent_still_cannot_take() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Drafts").await;
    fx.evaluator.set(Some(10.0));
    fx.days(30);
    let text = json!({"type": "doc", "content": [{"type": "paragraph"}]});
    let (agent, _) = agent_member(&fx, 1, true);
    let d = fx
        .service
        .draft_readout(
            &agent,
            &c.key,
            cmd(json!({"window": "launch_30", "text": text})),
        )
        .await
        .unwrap();
    assert_eq!(d.kind, wrapt_campaigns_api::ReadoutKind::AgentDraft);
    assert_eq!(d.numbers.as_ref().unwrap()["goal"]["current"], 10.0);
    let ws = fx.service.readouts(&cx, &c.key).await.unwrap();
    assert_eq!(
        ws.iter()
            .find(|w| w.key == WindowKey::Launch30)
            .unwrap()
            .state,
        WindowState::Ready,
        "a draft never takes the window"
    );
    assert_eq!(
        fx.service
            .take_readout(&agent, &c.key, WindowKey::Launch30, TakeReadout::default())
            .await
            .unwrap_err(),
        CampaignsError::AgentUnsupported
    );
    assert_eq!(
        fx.service
            .waive_readout(
                &agent,
                &c.key,
                WindowKey::Launch30,
                cmd(json!({"reason": "x"}))
            )
            .await
            .unwrap_err(),
        CampaignsError::AgentUnsupported
    );
    let (review, _) = agent_member(&fx, 1, false);
    assert_eq!(
        fx.service
            .draft_readout(
                &review,
                &c.key,
                cmd(json!({"window": "launch_30", "text": text}))
            )
            .await
            .unwrap_err(),
        CampaignsError::Forbidden
    );
    let logged: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM campaigns.agent_action WHERE action = 'draft_readout' AND outcome = 'applied'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(logged, 1);

    // A person takes the window by adopting the draft: its text, numbers and draft verdict.
    fx.evaluator.set(Some(999.0));
    let taken = fx
        .service
        .take_readout(
            &cx,
            &c.key,
            WindowKey::Launch30,
            cmd(json!({"from_draft": d.id})),
        )
        .await
        .unwrap();
    assert_eq!(taken.kind, wrapt_campaigns_api::ReadoutKind::Human);
    assert_eq!(taken.text, Some(text));
    assert_eq!(taken.numbers, d.numbers);
    assert_eq!(taken.draft_verdict, d.draft_verdict);
    let again = fx
        .service
        .take_readout(
            &cx,
            &c.key,
            WindowKey::Launch30,
            cmd(json!({"from_draft": d.id})),
        )
        .await;
    assert_eq!(again.unwrap_err(), CampaignsError::WindowNotReady);

    // A draft of another window, or one that does not exist, cannot be adopted.
    let other = fx
        .service
        .draft_readout(
            &cx,
            &c.key,
            cmd(json!({"window": "launch_90", "text": {"type": "doc"}})),
        )
        .await
        .unwrap();
    fx.days(60);
    for id in [uuid::Uuid::now_v7(), other.id] {
        let r = fx
            .service
            .take_readout(
                &cx,
                &c.key,
                WindowKey::Launch90,
                cmd(json!({"from_draft": id})),
            )
            .await;
        if id == other.id {
            assert!(r.is_ok(), "its own window's draft is adopted");
        } else {
            assert!(matches!(r.unwrap_err(), CampaignsError::Invalid(_)));
        }
    }
}

async fn stopped_and_measuring(fx: &Fx, cx: &wrapt_core::Ctx, key: &str) {
    fx.service
        .act(
            cx,
            key,
            C::Stop(StopCampaign {
                reason: StopReason::GoalMetEarly,
                note: None,
                open_tasks: OpenTasks::Keep,
            }),
            None,
        )
        .await
        .unwrap();
    fx.service.act(cx, key, C::Measure, None).await.unwrap();
}

fn close(met: Option<bool>, override_reason: Option<&str>) -> C {
    C::Close(CloseCampaign {
        verdict: NewVerdict {
            met,
            decision: Decision::Scale,
            learn: "It worked".into(),
            cost_per_result: None,
            override_: override_reason.map(|r| VerdictOverride {
                to: Decision::Iterate,
                reason: r.into(),
            }),
            waive: Some(WaiveWindows {
                reason: "Not needed".into(),
            }),
        },
    })
}

#[tokio::test]
async fn closing_computes_the_verdict_over_the_launch_window_even_after_an_early_stop() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Verdict").await;
    fx.days(5);
    stopped_and_measuring(&fx, &cx, &c.key).await;
    fx.days(40); // conversions kept arriving after the stop
    fx.evaluator.set(Some(150.0));
    fx.evaluator
        .set_data_through(Some("2026-12-01T00:00:00Z".parse().unwrap()));
    let closed = fx
        .service
        .act(&cx, &c.key, close(None, None), None)
        .await
        .unwrap()
        .applied()
        .unwrap();
    let v = closed.verdict.unwrap();
    assert!(
        v.met,
        "the computed value decides when the closer omits met"
    );
    let computed = v.computed.unwrap();
    assert_eq!(
        (computed.value, computed.target, computed.met),
        (150.0, 100.0, true)
    );
    assert_eq!(computed.metric_version, Some(1));
    assert_eq!(
        computed.data_through.unwrap().to_string(),
        "2026-12-01T00:00:00Z"
    );
    assert!(v.override_.is_none());
    let call = fx.evaluator.calls.lock().unwrap().last().unwrap().clone();
    assert_eq!(call.from.to_string(), LAUNCH);
    assert_eq!(
        call.to.to_string(),
        "2026-11-19T13:06:11Z",
        "launch plus 30 days, not the stop"
    );
    let payload: serde_json::Value = fx.events("campaigns.campaign.closed").await[0].get("payload");
    assert_eq!(payload["met"], true);
}

#[tokio::test]
async fn a_different_met_needs_an_override_reason_and_an_unmeasured_goal_needs_met() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Override").await;
    stopped_and_measuring(&fx, &cx, &c.key).await;
    fx.days(40);
    fx.evaluator.set(Some(150.0));
    assert_eq!(
        fx.service
            .act(&cx, &c.key, close(Some(false), None), None)
            .await
            .unwrap_err(),
        CampaignsError::OverrideReasonRequired
    );
    let closed = fx
        .service
        .act(
            &cx,
            &c.key,
            close(Some(false), Some("The leads were low quality")),
            None,
        )
        .await
        .unwrap()
        .applied()
        .unwrap();
    let v = closed.verdict.unwrap();
    assert!(!v.met, "the closer's met stands with a reason");
    assert!(
        v.computed.unwrap().met,
        "and the computed one is kept beside it"
    );
    assert_eq!(v.override_.unwrap().reason, "The leads were low quality");

    let fx = Fx::new().await;
    let c = fx.live(&owner, "Unmeasured close").await;
    let cx = fx.cx(owner.clone());
    stopped_and_measuring(&fx, &cx, &c.key).await;
    fx.days(40);
    fx.evaluator
        .set_unmeasured(Some("not a person-level metric"));
    assert!(matches!(
        fx.service
            .act(&cx, &c.key, close(None, None), None)
            .await
            .unwrap_err(),
        CampaignsError::Invalid(_)
    ));
    let closed = fx
        .service
        .act(&cx, &c.key, close(Some(true), None), None)
        .await
        .unwrap()
        .applied()
        .unwrap();
    let v = closed.verdict.unwrap();
    assert!(v.met);
    assert!(v.computed.is_none());
}

#[tokio::test]
async fn a_goal_measured_down_is_met_at_or_below_the_target() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Down").await;
    fx.service
        .set_goal(
            &cx,
            &c.key,
            goal(json!({"direction": "down", "target": 50.0, "reason": "Cost goal"})),
            None,
        )
        .await
        .unwrap();
    stopped_and_measuring(&fx, &cx, &c.key).await;
    fx.days(40);
    fx.evaluator.set(Some(50.0));
    let closed = fx
        .service
        .act(&cx, &c.key, close(None, None), None)
        .await
        .unwrap()
        .applied()
        .unwrap();
    assert!(closed.verdict.unwrap().met, "equal to the target is met");
}

fn won_amount(n: &serde_json::Value) -> Option<serde_json::Value> {
    n["funnel"]["stages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["key"] == "won")
        .and_then(|s| s.get("amount").cloned())
        .filter(|a| !a.is_null())
}

#[tokio::test]
async fn a_frozen_readout_shows_revenue_only_to_a_reader_who_holds_the_class_now() {
    use wrapt_core::principal::{DataClass, DataClassSet};
    let fx = Fx::new().await;
    let owner = member(1);
    let rich = member(1).with_data_classes(DataClassSet::from_iter([DataClass::Revenue]));
    let (cx, rich_cx) = (fx.cx(owner.clone()), fx.cx(rich));
    let c = fx.live(&owner, "Frozen revenue").await;
    *fx.funnel.deals.lock().unwrap() = deals(
        &[100],
        2,
        RevenueState::Known {
            won_value: vec![usd(9000)],
            mrr: vec![],
        },
    );
    fx.days(30);
    // A draft by someone with the class carries the amount; adopting it as a reader without
    // the class must not hand it back.
    let d = fx
        .service
        .draft_readout(
            &rich_cx,
            &c.key,
            cmd(json!({"window": "launch_30", "text": {"type": "doc"}})),
        )
        .await
        .unwrap();
    assert!(won_amount(&d.numbers.clone().unwrap()).is_some());
    let taken = fx
        .service
        .take_readout(
            &cx,
            &c.key,
            WindowKey::Launch30,
            cmd(json!({"from_draft": d.id})),
        )
        .await
        .unwrap();
    assert_eq!(won_amount(&taken.numbers.clone().unwrap()), None);
    assert_eq!(
        taken.numbers.as_ref().unwrap()["funnel"]["stages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["key"] == "won")
            .unwrap()["count"],
        2,
        "counts stay"
    );
    for (who, shown) in [(&cx, false), (&rich_cx, true)] {
        let ws = fx.service.readouts(who, &c.key).await.unwrap();
        let w = ws.iter().find(|w| w.key == WindowKey::Launch30).unwrap();
        assert_eq!(won_amount(w.numbers.as_ref().unwrap()).is_some(), shown);
    }
}

#[tokio::test]
async fn a_window_snapshot_counts_every_figure_over_the_window_not_through_today() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Window span").await;
    fx.evaluator.set(Some(80.0));
    fx.days(60);
    fx.evaluator.calls.lock().unwrap().clear();
    fx.funnel.session_calls.lock().unwrap().clear();
    take(&fx, &cx, &c.key).await;
    let end: Timestamp = "2026-11-19T13:06:11Z".parse().unwrap();
    let calls = fx.evaluator.calls.lock().unwrap().clone();
    assert!(!calls.is_empty());
    assert!(
        calls.iter().all(|g| g.to == end),
        "goal progress, views and the verdict all end at launch plus 30 days: {:?}",
        calls.iter().map(|g| g.to.to_string()).collect::<Vec<_>>()
    );
    let sessions = fx.funnel.session_calls.lock().unwrap().clone();
    assert!(!sessions.is_empty() && sessions.iter().all(|(_, to)| *to == end));
}

async fn insert_touch_row(fx: &Fx, campaign: &wrapt_campaigns_api::Campaign, person: &str) {
    sqlx::query(
        "INSERT INTO campaigns.lead_link (id, campaign_id, person_key, basis, models, created_at, first_touch_at, last_touch_at) \
         VALUES ($1, $2, $3, 'touch', '{sourced}', now(), now(), now())",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(campaign.id.as_uuid())
    .bind(person)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_stored_touch_outside_the_lookback_is_not_sourced_and_the_list_reconciles_with_the_totals()
 {
    use wrapt_campaigns_api::{LeadModel, LeadsQuery};
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Outside window").await;
    for k in ["P-1", "P-9"] {
        fx.keys.person(k);
    }
    // P-9 was sourced by an earlier read; the membership read no longer reports them.
    insert_touch_row(&fx, &c, "P-9").await;
    *fx.touches.people.lock().unwrap() = vec![person("P-1", true, true, true)];
    fx.evaluator.set(Some(1.0));
    let sourced = fx
        .service
        .leads(
            &cx,
            &c.key,
            LeadsQuery {
                model: Some(LeadModel::Sourced),
                ..LeadsQuery::default()
            },
        )
        .await
        .unwrap();
    let keys: Vec<&str> = sourced
        .items
        .iter()
        .map(|l| l.person_key.as_str())
        .collect();
    assert_eq!(
        keys,
        ["P-1"],
        "the old touch is evidence, not a model figure"
    );
    let m = fx.service.measurement(&cx, &c.key).await.unwrap();
    assert_eq!(m.views.sourced, 1);
    let all = fx
        .service
        .leads(&cx, &c.key, LeadsQuery::default())
        .await
        .unwrap();
    let p9 = all.items.iter().find(|l| l.person_key == "P-9").unwrap();
    assert!(p9.models.is_empty(), "no model: {:?}", p9.models);
}

#[tokio::test]
async fn the_funnel_finds_the_companies_of_automatic_leads_through_the_crm() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Funnel companies").await;
    for k in ["P-1", "P-2"] {
        fx.keys.person(k);
    }
    fx.keys.company("C-6");
    fx.keys
        .brief("P-1", "Ana Ortiz", Some(("C-5", "Orchard Labs")));
    // P-1 is an analytics-only member (no stored row); P-2 is linked by hand with a company.
    *fx.touches.people.lock().unwrap() = vec![person("P-1", true, true, true)];
    fx.evaluator.set(Some(1.0));
    fx.service
        .add_lead(
            &cx,
            &c.key,
            cmd(json!({"person_key": "P-2", "company_key": "C-6", "evidence": {"text": "Met"}})),
        )
        .await
        .unwrap();
    fx.service.funnel(&cx, &c.key).await.unwrap();
    let asked = fx.funnel.deal_calls.lock().unwrap().last().unwrap().clone();
    assert_eq!(asked, ["C-5", "C-6"]);
}

#[tokio::test]
async fn without_the_membership_read_a_retraction_cannot_be_corrected_so_nothing_is_computed() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "No membership").await;
    for k in ["P-1", "P-2"] {
        fx.keys.person(k);
    }
    *fx.touches.people.lock().unwrap() = vec![
        person("P-1", true, true, true),
        person("P-2", true, true, true),
    ];
    fx.evaluator.set(Some(150.0));
    fx.service
        .retract_lead(
            &cx,
            &c.key,
            cmd(json!({"person_key": "P-2", "basis": "touch", "reason": "Our colleague"})),
        )
        .await
        .unwrap();
    fx.touches
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let g = fx
        .service
        .measurement(&cx, &c.key)
        .await
        .unwrap()
        .goal
        .unwrap();
    assert_eq!((g.state, g.current), (GoalState::Unmeasured, None));
    fx.days(30);
    let d = fx
        .service
        .draft_readout(
            &cx,
            &c.key,
            cmd(json!({"window": "launch_30", "text": {"type": "doc"}})),
        )
        .await
        .unwrap();
    assert_eq!(d.draft_verdict, None, "the caller must say met");
}

#[tokio::test]
async fn a_funnel_without_a_per_link_split_shows_none_instead_of_zeros() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Split").await;
    fx.service
        .add_link(
            &cx,
            &c.key,
            cmd(
                json!({"destination_url": "https://wrapt.example/x", "utm_source": "news",
                "utm_medium": "email", "code": "nl-1"}),
            ),
        )
        .await
        .unwrap();
    *fx.funnel.sessions.lock().unwrap() = SessionCounts {
        total: 50,
        ..SessionCounts::default()
    };
    let f = fx.service.funnel(&cx, &c.key).await.unwrap();
    assert!(f.per_link.is_empty(), "no split, no rows: {:?}", f.per_link);
    fx.funnel
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let f = fx.service.funnel(&cx, &c.key).await.unwrap();
    assert!(f.per_link.is_empty());
}
