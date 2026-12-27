//! Decision (e) in the CRUD and lifecycle paths: agents create drafts and edit descriptive
//! fields directly; every commitment (goal, target, budget, dates, owner, team, type, visibility,
//! slug, the not-trackable reason, every lifecycle action) is filed through the proposal gate and
//! changes nothing until a person approves; deleting and spend are never an agent's.

use serde_json::json;
use sqlx::Row;
use wrapt_campaigns_api::{CampaignsError, LifecycleCommand as C, WriteOutcome};

use crate::support::{Fx, admin, cmd, create, member, patch, user, version};

#[tokio::test]
async fn an_agent_with_a_direct_grant_creates_a_draft_and_edits_descriptive_fields() {
    let fx = Fx::new().await;
    let cx = fx.agent_cx(true);
    let c = fx
        .service
        .create(
            &cx,
            create(json!({"name": "Agent draft", "audience": "Developers"})),
        )
        .await
        .unwrap();
    assert_eq!(c.owner.id, crate::support::user(1));
    let u = fx
        .service
        .update(
            &cx,
            &c.key,
            patch(json!({"name": "Agent renamed", "channels": ["email"]})),
            version(&c),
        )
        .await
        .unwrap()
        .applied()
        .unwrap();
    assert_eq!((u.name.as_str(), u.version.get()), ("Agent renamed", 2));
}

#[tokio::test]
async fn an_agent_create_with_a_goal_a_budget_or_seed_tasks_is_refused() {
    let fx = Fx::new().await;
    let cx = fx.agent_cx(true);
    for body in [
        json!({"name": "A", "goal": {"metric_key": "MET-1", "target": 1.0, "due_date": "2026-12-31"}}),
        json!({"name": "B", "budget_planned": {"amount_minor": 100, "currency": "USD"}}),
        json!({"name": "C", "seed_tasks": true}),
    ] {
        assert_eq!(
            fx.service.create(&cx, create(body)).await.unwrap_err(),
            CampaignsError::CommitmentInCreate
        );
    }
    // A human may.
    fx.service
        .create(
            &fx.cx(member(1)),
            create(json!({"name": "Human", "budget_planned": {"amount_minor": 100, "currency": "USD"}})),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn an_agent_without_a_direct_grant_writes_nothing() {
    let fx = Fx::new().await;
    let cx = fx.agent_cx(false);
    assert_eq!(
        fx.service
            .create(&cx, create(json!({"name": "Held"})))
            .await
            .unwrap_err(),
        CampaignsError::Forbidden
    );
    let c = fx.draft(&member(1), "Human made").await;
    assert_eq!(
        fx.service
            .update(&cx, &c.key, patch(json!({"name": "x"})), version(&c))
            .await
            .unwrap_err(),
        CampaignsError::Forbidden
    );
}

#[tokio::test]
async fn an_agent_update_names_the_version_it_overwrites() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Needs if-match").await;
    assert_eq!(
        fx.service
            .update(
                &fx.agent_cx(true),
                &c.key,
                patch(json!({"name": "x"})),
                None
            )
            .await
            .unwrap_err(),
        CampaignsError::PreconditionRequired
    );
}

/// A snapshot of what a campaign is, to prove a held write changed nothing.
async fn row_state(fx: &Fx, key: &str) -> (i64, String, i64) {
    let n: i64 = key.trim_start_matches("MC-").parse().unwrap();
    let r = sqlx::query(
        "SELECT version, status, (SELECT count(*) FROM campaigns.goal g WHERE g.campaign_id = c.id) AS goals \
         FROM campaigns.campaign c WHERE number = $1",
    )
    .bind(n)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    (r.get("version"), r.get("status"), r.get("goals"))
}

#[tokio::test]
async fn every_commitment_patch_of_an_agent_is_proposed_and_nothing_changes() {
    let fx = Fx::new().await;
    let c = fx.planned(&member(1), "Committed").await;
    let cx = fx.agent_cx(true);
    let before = row_state(&fx, &c.key).await;
    let bodies = [
        json!({"budget_planned": {"amount_minor": 9, "currency": "USD"}}),
        json!({"budget_planned": null}),
        json!({"start": "2026-11-03"}),
        json!({"end": "2026-12-03"}),
        json!({"visibility": "restricted"}),
        json!({"owner": user(2).as_uuid()}),
        json!({"team": [user(2).as_uuid()]}),
        json!({"slug": "another-slug"}),
        json!({"not_trackable_reason": null}),
        // A mixed patch is held as a whole.
        json!({"name": "Renamed", "budget_planned": {"amount_minor": 1, "currency": "USD"}}),
    ];
    for (n, body) in bodies.iter().enumerate() {
        let out = fx
            .service
            .update(&cx, &c.key, patch(body.clone()), version(&c))
            .await
            .unwrap();
        let WriteOutcome::Proposed(p) = out else {
            panic!("applied: {body}");
        };
        assert_eq!(p.key, format!("PC-{}", n + 1));
    }
    assert_eq!(row_state(&fx, &c.key).await, before);
    let after = fx
        .service
        .campaign(&fx.cx(member(1)), &c.key)
        .await
        .unwrap();
    assert_eq!(
        (after.name.as_str(), after.version),
        (c.name.as_str(), c.version)
    );
    // What was filed: the kind, the target, the version it overwrites and a floor of review.
    let filed = fx.gate.filed();
    assert_eq!(filed.len(), bodies.len());
    assert_eq!(filed[0].kind, "campaigns.commitment");
    assert_eq!(filed[0].target_ref.as_ref().unwrap().to_string(), c.key);
    assert!(filed[0].review_required);
    assert_eq!(filed[0].payload["base_version"], json!(c.version));
    assert_eq!(
        filed[0].payload["patch"]["budget_planned"]["amount_minor"],
        9
    );
}

#[tokio::test]
async fn an_agents_goal_is_proposed_and_the_goal_history_is_untouched() {
    let fx = Fx::new().await;
    let c = fx.live(&member(1), "Goal held").await;
    let cx = fx.agent_cx(true);
    let before = row_state(&fx, &c.key).await;
    let out = fx
        .service
        .set_goal(
            &cx,
            &c.key,
            cmd(json!({"metric_key": "MET-1", "target": 500.0, "due_date": "2026-12-20", "reason": "Raise the bar"})),
            version(&c),
        )
        .await
        .unwrap();
    assert!(matches!(out, WriteOutcome::Proposed(_)));
    assert_eq!(row_state(&fx, &c.key).await, before);
    let filed = fx.gate.filed();
    assert_eq!(filed[0].payload["goal"]["target"], 500.0);
    // Without the reason a launched campaign needs, the proposal is refused up front.
    assert_eq!(
        fx.service
            .set_goal(
                &cx,
                &c.key,
                cmd(json!({"metric_key": "MET-1", "target": 5.0, "due_date": "2026-12-20"})),
                version(&c),
            )
            .await
            .unwrap_err(),
        CampaignsError::GoalReasonRequired
    );
    assert_eq!(
        fx.service
            .set_goal(
                &cx,
                &c.key,
                cmd(json!({"metric_key": "MET-404", "target": 5.0, "due_date": "2026-12-20"})),
                version(&c),
            )
            .await
            .unwrap_err(),
        CampaignsError::UnknownMetric
    );
    assert_eq!(fx.gate.filed().len(), 1);
}

#[tokio::test]
async fn every_lifecycle_action_of_an_agent_is_proposed_and_the_status_stays() {
    let fx = Fx::new().await;
    let cx = fx.agent_cx(true);
    let owner = member(1);
    // (state the campaign is in, action)
    let planned = fx.planned(&owner, "Plan").await;
    let draft = fx.draft(&owner, "Draft").await;
    let live = fx.live(&owner, "Live").await;
    let paused = fx.live(&owner, "Paused").await;
    fx.force_status(&paused.key, "paused").await;
    let stopped = fx.live(&owner, "Stopped").await;
    fx.force_status(&stopped.key, "stopped").await;
    let measuring = fx.live(&owner, "Measuring").await;
    fx.force_status(&measuring.key, "measuring").await;
    let closed = fx.live(&owner, "Closed").await;
    fx.force_status(&closed.key, "closed").await;
    let stop_it = C::Stop(cmd(
        json!({"reason": "budget", "note": "Out of money", "open_tasks": "keep"}),
    ));
    let close_it = C::Close(cmd(
        json!({"verdict": {"met": true, "decision": "scale", "learn": "It worked"}}),
    ));
    let cases: Vec<(&wrapt_campaigns_api::Campaign, C)> = vec![
        (&draft, C::Plan),
        (&planned, C::Launch),
        (&live, C::Pause(Default::default())),
        (&paused, C::Resume),
        (&live, stop_it),
        (&live, C::Complete),
        (&stopped, C::Measure),
        (&measuring, close_it),
        (&stopped, C::Reopen(cmd(json!({"reason": "Restart"})))),
        (
            &closed,
            C::CorrectVerdict(cmd(json!({"learn": "Better", "reason": "Typo"}))),
        ),
    ];
    for (c, command) in cases {
        let action = command.action();
        let before = row_state(&fx, &c.key).await;
        let v = fx
            .service
            .campaign(&fx.cx(owner.clone()), &c.key)
            .await
            .unwrap()
            .version;
        let out = fx
            .service
            .act(&cx, &c.key, command, Some(v))
            .await
            .unwrap_or_else(|e| panic!("{action}: {e}"));
        assert!(matches!(out, WriteOutcome::Proposed(_)), "{action}");
        assert_eq!(row_state(&fx, &c.key).await, before, "{action}");
    }
    let kinds: Vec<String> = fx.gate.filed().into_iter().map(|d| d.kind).collect();
    assert_eq!(kinds.len(), 10);
    // A launch is its own kind (plan decision D1); the other actions stay transitions.
    assert_eq!(kinds.iter().filter(|k| *k == "campaigns.launch").count(), 1);
    assert_eq!(
        kinds
            .iter()
            .filter(|k| *k == "campaigns.transition")
            .count(),
        9
    );
    let actions: Vec<String> = fx
        .gate
        .filed()
        .into_iter()
        .map(|d| match d.payload["action"].as_str() {
            Some(a) => a.to_owned(),
            None => {
                assert_eq!(d.kind, "campaigns.launch");
                "launch".to_owned()
            }
        })
        .collect();
    assert_eq!(
        actions,
        [
            "plan",
            "launch",
            "pause",
            "resume",
            "stop",
            "complete",
            "measure",
            "close",
            "reopen",
            "correct_verdict"
        ]
    );
    // Not proposable when the action is illegal or already done; a proposal needs the version.
    assert!(matches!(
        fx.service
            .act(&cx, &draft.key, C::Complete, version(&draft))
            .await
            .unwrap_err(),
        CampaignsError::InvalidTransition { .. }
    ));
    assert_eq!(
        fx.service
            .act(&cx, &closed.key, C::Plan, version(&closed))
            .await
            .unwrap_err(),
        CampaignsError::Closed
    );
    assert_eq!(
        fx.service
            .act(&cx, &live.key, C::Launch, None)
            .await
            .unwrap_err(),
        CampaignsError::PreconditionRequired
    );
    assert_eq!(fx.gate.filed().len(), 10);
}

#[tokio::test]
async fn a_repeated_action_that_already_happened_files_nothing() {
    let fx = Fx::new().await;
    let live = fx.live(&member(1), "Already live").await;
    let out = fx
        .service
        .act(&fx.agent_cx(true), &live.key, C::Launch, version(&live))
        .await
        .unwrap();
    assert!(matches!(out, WriteOutcome::Applied(_)));
    assert!(fx.gate.filed().is_empty());
}

#[tokio::test]
async fn the_same_calls_by_a_person_apply_directly() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.planned(&owner, "Human").await;
    let u = fx
        .service
        .update(
            &cx,
            &c.key,
            patch(json!({"budget_planned": {"amount_minor": 9, "currency": "USD"}})),
            version(&c),
        )
        .await
        .unwrap()
        .applied()
        .unwrap();
    assert_eq!(u.version.get(), c.version.get() + 1);
    let g = fx
        .service
        .set_goal(
            &cx,
            &c.key,
            cmd(json!({"metric_key": "MET-1", "target": 200.0, "due_date": "2026-12-20"})),
            None,
        )
        .await
        .unwrap();
    assert!(g.applied().is_some());
    let l = fx
        .service
        .act(&cx, &c.key, C::Launch, None)
        .await
        .unwrap()
        .applied()
        .unwrap();
    assert_eq!(l.status, wrapt_campaigns_api::CampaignStatus::Live);
    assert!(fx.gate.filed().is_empty());
}

#[tokio::test]
async fn a_deny_policy_is_kept_and_a_loop_run_proposes() {
    let fx = Fx::new().await;
    let c = fx.planned(&member(1), "Policies").await;
    // A token that denies campaign writes cannot even propose.
    let (actor, mut principal) =
        crate::support::agent(1, wrapt_core::actor::AgentKind::Thread, true);
    principal.agent = principal.agent.take().map(|a| {
        let policies = wrapt_core::principal::WritePolicies::new().with(
            wrapt_core::principal::PolicyKey::Scope("campaigns:write".parse().unwrap()),
            wrapt_core::principal::PolicyMode::Deny,
        );
        a.with_policies(policies)
    });
    let denied = wrapt_core::Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    assert_eq!(
        fx.service
            .update(
                &denied,
                &c.key,
                patch(json!({"start": "2026-11-04"})),
                version(&c)
            )
            .await
            .unwrap_err(),
        CampaignsError::Forbidden
    );
    assert_eq!(
        fx.service
            .act(&denied, &c.key, C::Launch, version(&c))
            .await
            .unwrap_err(),
        CampaignsError::Forbidden
    );
    assert!(fx.gate.filed().is_empty());
    // A loop run may not write directly (see below) but it can propose a commitment.
    let (actor, principal) = crate::support::agent(1, wrapt_core::actor::AgentKind::LoopRun, true);
    let loop_cx = wrapt_core::Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    assert!(matches!(
        fx.service
            .act(&loop_cx, &c.key, C::Launch, version(&c))
            .await
            .unwrap(),
        WriteOutcome::Proposed(_)
    ));
}

#[tokio::test]
async fn an_unbound_gate_answers_unavailable_and_changes_nothing() {
    let fx = Fx::new().await;
    let c = fx.planned(&member(1), "No gate").await;
    let mut deps = fx.deps.clone();
    deps.gate = wrapt_campaigns::Late::new();
    let service = wrapt_campaigns::service(deps);
    assert_eq!(
        service
            .act(&fx.agent_cx(true), &c.key, C::Launch, version(&c))
            .await
            .unwrap_err(),
        CampaignsError::Unavailable
    );
}

#[tokio::test]
async fn a_stale_version_is_refused_before_anything_is_filed() {
    let fx = Fx::new().await;
    let c = fx.planned(&member(1), "Stale").await;
    let stale = wrapt_core::Version::try_from(c.version.get() - 1).unwrap();
    assert!(matches!(
        fx.service
            .update(
                &fx.agent_cx(true),
                &c.key,
                patch(json!({"start": "2026-11-04"})),
                Some(stale)
            )
            .await
            .unwrap_err(),
        CampaignsError::VersionConflict { .. }
    ));
    assert!(fx.gate.filed().is_empty());
}

#[tokio::test]
async fn an_agent_that_cannot_read_or_edit_the_campaign_cannot_propose() {
    let fx = Fx::new().await;
    let c = fx
        .service
        .create(
            &fx.cx(member(2)),
            create(json!({"name": "Private", "visibility": "restricted"})),
        )
        .await
        .unwrap();
    // The agent acts for user 1, who is not on the access list: a 404, not a 202.
    assert_eq!(
        fx.service
            .act(&fx.agent_cx(true), &c.key, C::Plan, version(&c))
            .await
            .unwrap_err(),
        CampaignsError::NotFound
    );
    let open = fx.draft(&member(2), "Open but not mine").await;
    assert_eq!(
        fx.service
            .act(&fx.agent_cx(true), &open.key, C::Plan, version(&open))
            .await
            .unwrap_err(),
        CampaignsError::Forbidden
    );
    assert!(fx.gate.filed().is_empty());
}

#[tokio::test]
async fn agent_writes_leave_an_audit_row_with_the_outcome() {
    let fx = Fx::new().await;
    let cx = fx.agent_cx(true);
    let c = fx
        .service
        .create(&cx, create(json!({"name": "Audited"})))
        .await
        .unwrap();
    fx.service
        .update(
            &cx,
            &c.key,
            patch(json!({"audience": "Founders"})),
            version(&c),
        )
        .await
        .unwrap();
    let held = fx
        .service
        .update(
            &cx,
            &c.key,
            patch(json!({"start": "2026-11-05"})),
            Some(wrapt_core::Version::try_from(c.version.get() + 1).unwrap()),
        )
        .await
        .unwrap();
    assert!(matches!(held, WriteOutcome::Proposed(_)));
    let _ = fx.service.delete(&cx, &c.key, None).await;
    // A person's writes are not audited here.
    fx.service
        .update(
            &fx.cx(member(1)),
            &c.key,
            patch(json!({"audience": "Everyone"})),
            None,
        )
        .await
        .unwrap();
    let rows = sqlx::query(
        "SELECT action, outcome, proposal_key, on_behalf_of, actor FROM campaigns.agent_action ORDER BY created_at, id",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let got: Vec<(String, String, Option<String>)> = rows
        .iter()
        .map(|r| (r.get("action"), r.get("outcome"), r.get("proposal_key")))
        .collect();
    assert_eq!(
        got,
        vec![
            ("create".to_owned(), "applied".to_owned(), None),
            ("update".to_owned(), "applied".to_owned(), None),
            (
                "update".to_owned(),
                "proposed".to_owned(),
                Some("PC-1".to_owned())
            ),
            ("delete".to_owned(), "refused".to_owned(), None),
        ]
    );
    let on_behalf: uuid::Uuid = rows[0].get("on_behalf_of");
    assert_eq!(on_behalf, user(1).as_uuid());
    let actor: serde_json::Value = rows[0].get("actor");
    assert_eq!(actor["type"], "agent");
}

#[tokio::test]
async fn an_agent_never_deletes_even_acting_for_an_administrator() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Protected").await;
    assert_eq!(
        fx.service
            .delete(&fx.agent_cx(true), &c.key, None)
            .await
            .unwrap_err(),
        CampaignsError::AgentUnsupported
    );
    // An agent whose principal carries the admin role is still refused.
    let (actor, mut principal) =
        crate::support::agent(2, wrapt_core::actor::AgentKind::Thread, true);
    principal.role = wrapt_core::principal::Role::Admin;
    let cx = wrapt_core::Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    assert_eq!(
        fx.service.delete(&cx, &c.key, None).await.unwrap_err(),
        CampaignsError::AgentUnsupported
    );
    assert!(fx.service.campaign(&fx.cx(admin(2)), &c.key).await.is_ok());
}

#[tokio::test]
async fn a_loop_run_writes_the_direct_classes_but_its_commitments_are_proposals() {
    // Plan amendment A2: a loop run with a direct grant may write the direct classes; the
    // commitment classes stay proposals.
    let fx = Fx::new().await;
    let (actor, principal) = crate::support::agent(1, wrapt_core::actor::AgentKind::LoopRun, true);
    let cx = wrapt_core::Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    let c = fx
        .service
        .create(&cx, create(json!({"name": "Loop"})))
        .await
        .unwrap();
    let held = fx
        .service
        .update(
            &cx,
            &c.key,
            patch(json!({"start": "2026-12-01"})),
            version(&c),
        )
        .await
        .unwrap();
    assert!(matches!(held, WriteOutcome::Proposed(_)));
    // A loop run without a direct grant writes nothing directly.
    let (actor, principal) = crate::support::agent(1, wrapt_core::actor::AgentKind::LoopRun, false);
    let cx = wrapt_core::Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    assert_eq!(
        fx.service
            .create(&cx, create(json!({"name": "Loop two"})))
            .await
            .unwrap_err(),
        CampaignsError::Forbidden
    );
}
