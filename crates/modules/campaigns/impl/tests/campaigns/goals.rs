//! Goals: every set appends a version, a reason is required after launch, the metric must be in
//! the catalog, and the catalog version is pinned while the campaign is live (amendment A7).

use serde_json::json;
use sqlx::Row;
use wrapt_campaigns_api::{CampaignsError, LifecycleCommand as C, SetGoal};

use crate::support::{Fx, agent_member, cmd, member, user};

fn goal(metric: &str, target: f64, reason: Option<&str>) -> SetGoal {
    cmd(json!({"metric_key": metric, "target": target, "due_date": "2026-12-20", "reason": reason}))
}

#[tokio::test]
async fn every_set_appends_a_version_and_the_history_reads_newest_first() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Goals").await;
    assert!(fx.service.goals(&cx, &c.key).await.unwrap().is_empty());

    let first = fx
        .service
        .set_goal(&cx, &c.key, goal("MET-1", 100.0, None), None)
        .await
        .unwrap()
        .applied()
        .unwrap();
    assert_eq!(
        (first.version, first.metric_name.as_str()),
        (1, "Qualified leads")
    );
    assert_eq!(first.metric_version, None, "not pinned before launch");
    let second = fx
        .service
        .set_goal(&cx, &c.key, goal("MET-2", 250.0, None), None)
        .await
        .unwrap()
        .applied()
        .unwrap();
    assert_eq!(second.version, 2);

    let history = fx.service.goals(&cx, &c.key).await.unwrap();
    assert_eq!(
        history
            .iter()
            .map(|g| (g.version, g.metric_key.as_str()))
            .collect::<Vec<_>>(),
        [(2, "MET-2"), (1, "MET-1")]
    );
    let now = fx.service.campaign(&cx, &c.key).await.unwrap();
    assert_eq!(now.goal.unwrap().version, 2, "the latest is current");

    assert_eq!(fx.event_count("campaigns.goal.set").await, 1);
    assert_eq!(fx.event_count("campaigns.goal.changed").await, 1);
    let changed: serde_json::Value = fx.events("campaigns.goal.changed").await[0].get("payload");
    assert_eq!(changed["version"], 2);
    assert_eq!(changed["changes"]["metric_key"]["to"], "MET-2");
}

#[tokio::test]
async fn after_launch_a_reason_is_required() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let live = fx.live(&owner, "Live goals").await;
    for reason in [None, Some("   ")] {
        assert_eq!(
            fx.service
                .set_goal(&cx, &live.key, goal("MET-1", 500.0, reason), None)
                .await
                .unwrap_err(),
            CampaignsError::GoalReasonRequired
        );
    }
    let ok = fx
        .service
        .set_goal(
            &cx,
            &live.key,
            goal("MET-1", 500.0, Some("Raised after the keynote")),
            None,
        )
        .await
        .unwrap()
        .applied()
        .unwrap();
    assert_eq!(ok.reason.as_deref(), Some("Raised after the keynote"));
    // Before launch no reason is needed.
    let draft = fx.draft(&owner, "Draft goals").await;
    assert!(
        fx.service
            .set_goal(&cx, &draft.key, goal("MET-1", 5.0, None), None)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn an_unknown_metric_is_refused_and_nothing_is_written() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Unknown metric").await;
    assert_eq!(
        fx.service
            .set_goal(&cx, &c.key, goal("MET-99", 1.0, None), None)
            .await
            .unwrap_err(),
        CampaignsError::UnknownMetric
    );
    assert!(fx.service.goals(&cx, &c.key).await.unwrap().is_empty());
    assert_eq!(fx.event_count("campaigns.goal.set").await, 0);
}

#[tokio::test]
async fn the_catalog_version_is_pinned_when_accepted_live_and_never_repinned() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    // The goal set in draft is pinned at launch (catalog version 1).
    let live = fx.live(&owner, "Pins").await;
    let v1 = fx.service.goals(&cx, &live.key).await.unwrap();
    assert_eq!(v1[0].metric_version, Some(1));

    // The catalog moves on; a goal accepted while live pins the new version, the old keeps its.
    fx.catalog.set("MET-1", "Qualified leads", 2);
    fx.service
        .set_goal(&cx, &live.key, goal("MET-1", 300.0, Some("Retarget")), None)
        .await
        .unwrap();
    let pins = |h: &[wrapt_campaigns_api::Goal]| {
        h.iter()
            .map(|g| (g.version, g.metric_version))
            .collect::<Vec<_>>()
    };
    let history = fx.service.goals(&cx, &live.key).await.unwrap();
    assert_eq!(pins(&history), [(2, Some(2)), (1, Some(1))]);

    // Pause, resume, and a further catalog change never repin.
    fx.catalog.set("MET-1", "Qualified leads", 3);
    for c in [C::Pause(Default::default()), C::Resume] {
        fx.service.act(&cx, &live.key, c, None).await.unwrap();
    }
    let again = fx.service.goals(&cx, &live.key).await.unwrap();
    assert_eq!(pins(&again), [(2, Some(2)), (1, Some(1))]);
    let row = sqlx::query("SELECT count(*) AS n FROM campaigns.goal WHERE metric_version = 3")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(row.get::<i64, _>("n"), 0);
}

#[tokio::test]
async fn only_editors_set_goals_and_an_agent_needs_a_proposal() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Rights").await;
    assert_eq!(
        fx.service
            .set_goal(&fx.cx(member(2)), &c.key, goal("MET-1", 1.0, None), None)
            .await
            .unwrap_err(),
        CampaignsError::Forbidden
    );
    let (agent_cx, _) = agent_member(&fx, 1, true);
    assert_eq!(
        fx.service
            .set_goal(&agent_cx, &c.key, goal("MET-1", 1.0, None), None)
            .await
            .unwrap_err(),
        CampaignsError::PreconditionRequired
    );
    let _ = user(1);
}

#[tokio::test]
async fn an_omitted_model_defaults_to_first_touch() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Default model").await;
    let g = fx
        .service
        .set_goal(&cx, &c.key, goal("MET-1", 100.0, None), None)
        .await
        .unwrap()
        .applied()
        .unwrap();
    assert_eq!(g.model, wrapt_campaigns_api::GoalModel::First);
}

#[tokio::test]
async fn a_goal_change_advances_the_campaign_version_so_an_older_if_match_fails() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.planned(&owner, "Goal version").await;
    fx.service
        .set_goal(
            &cx,
            &c.key,
            goal("MET-2", 50.0, None),
            crate::support::version(&c),
        )
        .await
        .unwrap()
        .applied()
        .unwrap();
    let now = fx.service.campaign(&cx, &c.key).await.unwrap();
    assert_eq!(now.version.get(), c.version.get() + 1);
    // The version the editor read before the goal changed no longer matches.
    assert!(matches!(
        fx.service
            .update(
                &cx,
                &c.key,
                crate::support::patch(json!({"audience": "Stale"})),
                crate::support::version(&c),
            )
            .await,
        Err(CampaignsError::VersionConflict { .. })
    ));
    assert!(matches!(
        fx.service
            .set_goal(
                &cx,
                &c.key,
                goal("MET-1", 5.0, None),
                crate::support::version(&c)
            )
            .await,
        Err(CampaignsError::VersionConflict { .. })
    ));
}
