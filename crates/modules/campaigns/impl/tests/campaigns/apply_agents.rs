//! The proposal handlers of the agent write tools: `campaigns.plan` (a saga, amendment A1),
//! `campaigns.launch` (decision D1) and `campaigns.spend` (decision D7), driven directly with
//! hand-built proposal views as `apply.rs` does for the first two kinds.

#![allow(clippy::needless_pass_by_value)]

use std::sync::Arc;

use serde_json::{Value, json};
use wrapt_campaigns_api::{Campaign, CampaignStatus, CampaignsError};
use wrapt_core::actor::AgentKind;
use wrapt_core::{Actor, Ctx, ErrorCode};
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, ApplyHandler, Attempt, DiffDoc, Operation, PolicyFloor,
    ProposalClass, ProposalId, ProposalState, ProposalView, RevertCall, Settled, Target, Validated,
};

use crate::support::{Fx, admin, agent, member, user};

fn handler(fx: &Fx, kind: &str) -> Arc<dyn ApplyHandler> {
    wrapt_campaigns::apply_handlers(&fx.late)
        .into_iter()
        .find(|h| h.kind() == kind)
        .unwrap()
}

fn thread() -> Actor {
    agent(1, AgentKind::Thread, true).0
}

fn view(kind: &str, class: ProposalClass, c: Option<&Campaign>, payload: Value) -> ProposalView {
    ProposalView {
        id: ProposalId::new(),
        key: "PC-7".parse().unwrap(),
        kind: kind.into(),
        class,
        state: ProposalState::Pending,
        target: c.map(|c| Target {
            reference: c.key.parse().unwrap(),
            id: c.id.as_uuid(),
        }),
        base_version: c.map(|c| c.version),
        payload,
        edits: None,
        validated: None,
        applied: None,
        created_by: user(1),
        proposer: thread(),
    }
}

fn plan_view(plan: Value) -> ProposalView {
    view(
        "campaigns.plan",
        ProposalClass::EntityCreate,
        None,
        json!({ "plan": plan }),
    )
}

fn launch_view(c: &Campaign) -> ProposalView {
    view(
        "campaigns.launch",
        ProposalClass::EntityPatch,
        Some(c),
        json!({"base_version": c.version}),
    )
}

fn spend_view(c: &Campaign, entry: Value) -> ProposalView {
    view(
        "campaigns.spend",
        ProposalClass::EntityPatch,
        Some(c),
        json!({ "entry": entry }),
    )
}

async fn apply(
    h: &Arc<dyn ApplyHandler>,
    cx: &Ctx,
    v: &ProposalView,
    n: u64,
) -> Result<Applied, ApplyError> {
    h.apply(
        cx,
        &ApplyCall {
            view: v,
            edits: None,
            attempt: Attempt(n),
        },
    )
    .await
}

async fn validate(
    h: &Arc<dyn ApplyHandler>,
    cx: &Ctx,
    v: &ProposalView,
) -> Result<Validated, ApplyError> {
    h.validate(cx, v, None).await
}

fn code(error: ApplyError) -> ErrorCode {
    match error {
        ApplyError::Refused { code, .. } => code,
        other => panic!("not refused: {other:?}"),
    }
}

async fn reload(fx: &Fx, key: &str) -> Campaign {
    fx.service
        .campaign(&fx.cx(admin(9)), key)
        .await
        .unwrap_or_else(|_| panic!())
}

async fn campaign_count(fx: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM campaigns.campaign")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

fn full_plan() -> Value {
    json!({
        "name": "Autumn webinar",
        "type": "webinar",
        "start": "2027-03-01",
        "end": "2027-03-31",
        "audience": "Developers",
        "channels": ["linkedin", "email"],
        "budget_planned": {"amount_minor": 250_000, "currency": "USD"},
        "goal": {"metric_key": "MET-1", "target": 120.0, "due_date": "2027-04-15"},
        "tasks": [
            {"title": "Book the speaker"},
            {"title": "Write the invitation", "due_date": "2027-02-20"},
            {"title": "Prepare the slides"}
        ],
        "links": [
            {"destination_url": "https://www.example.com/webinar",
             "utm_source": "linkedin", "utm_medium": "social"}
        ],
        "messages": [{"channel": "linkedin", "text": "Join us for a live session."}],
        "measurement_plan": "Count registrations per channel for 30 days."
    })
}

// ---- registration -----------------------------------------------------------------------------

#[tokio::test]
async fn six_kinds_are_registered_and_the_plan_is_an_entity_create() {
    let fx = Fx::new().await;
    let mut kinds: Vec<_> = wrapt_campaigns::apply_handlers(&fx.late)
        .iter()
        .map(|h| (h.kind(), h.class()))
        .collect();
    kinds.sort_by_key(|k| k.0);
    assert_eq!(
        kinds,
        [
            ("campaigns.access_grant", ProposalClass::EntityPatch),
            ("campaigns.commitment", ProposalClass::EntityPatch),
            ("campaigns.launch", ProposalClass::EntityPatch),
            ("campaigns.plan", ProposalClass::EntityCreate),
            ("campaigns.spend", ProposalClass::EntityPatch),
            ("campaigns.transition", ProposalClass::EntityPatch),
        ]
    );
}

// ---- campaigns.plan ---------------------------------------------------------------------------

#[tokio::test]
async fn a_plan_creates_the_draft_its_goal_links_and_tasks_and_floors_at_review() {
    let fx = Fx::new().await;
    let h = handler(&fx, "campaigns.plan");
    let cx = fx.cx(member(1));
    let v = plan_view(full_plan());
    let ok = validate(&h, &cx, &v).await.unwrap();
    assert_eq!(ok.policy_floor, Some(PolicyFloor::Review));
    assert!(ok.acl.is_some());
    assert_eq!(campaign_count(&fx).await, 0, "validate writes nothing");

    let applied = apply(&h, &cx, &v, 1).await.unwrap();
    let key = applied.created_ref.as_ref().unwrap().to_string();
    assert!(key.starts_with("MC-"));
    let c = reload(&fx, &key).await;
    assert_eq!(c.status, CampaignStatus::Draft);
    assert_eq!(c.name, "Autumn webinar");
    assert_eq!(c.goal.as_ref().map(|g| g.target), Some(120.0));
    assert_eq!(
        c.budget_planned.as_ref().map(|m| m.amount_minor),
        Some(250_000)
    );
    assert_eq!(c.owner.id, user(1));
    // The messages and the measurement plan are kept in the description.
    let description = c.description.as_ref().unwrap().to_string();
    assert!(description.contains("Join us for a live session."));
    assert!(description.contains("Count registrations per channel"));
    let links = fx.service.links(&cx, &key).await.unwrap();
    assert_eq!(links.len(), 1);
    // Tasks: stable keys, the campaign as source.
    let created = fx.tasks.created();
    assert_eq!(created.len(), 3);
    for (n, body) in created.iter().enumerate() {
        assert_eq!(body["idempotency_key"], json!(format!("plan:PC-7:{n}")));
        assert_eq!(body["source"]["ref"], json!(key));
    }
    assert_eq!(applied.inverse["tasks"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn a_crash_after_the_first_step_is_retried_without_duplicates() {
    let fx = Fx::new().await;
    let h = handler(&fx, "campaigns.plan");
    let cx = fx.cx(member(1));
    let v = plan_view(full_plan());
    // One task is made, then Tasks fails: the proposal is not applied.
    fx.tasks.fail_create_after(1);
    let first = apply(&h, &cx, &v, 1).await.unwrap_err();
    assert!(!first.is_certain(), "{first:?}");
    assert_eq!(campaign_count(&fx).await, 1);
    assert_eq!(fx.tasks.created().len(), 1);
    // The reconciler finds nothing recorded and fences the attempt.
    assert_eq!(
        h.settle(v.id, Operation::Apply, Attempt(1)).await.unwrap(),
        Settled::NotApplied
    );
    fx.tasks.heal_create();
    let applied = apply(&h, &cx, &v, 2).await.unwrap();
    // One campaign, three tasks in all, each key once.
    assert_eq!(campaign_count(&fx).await, 1);
    let mut keys: Vec<String> = fx
        .tasks
        .created()
        .iter()
        .map(|b| b["idempotency_key"].as_str().unwrap().to_owned())
        .collect();
    keys.sort();
    assert_eq!(keys, ["plan:PC-7:0", "plan:PC-7:1", "plan:PC-7:2"]);
    assert_eq!(applied.inverse["tasks"].as_array().unwrap().len(), 3);
    assert_eq!(fx.event_count("campaigns.campaign.created").await, 1);
}

#[tokio::test]
async fn a_crash_before_any_task_is_retried_and_an_old_attempt_is_fenced() {
    let fx = Fx::new().await;
    let h = handler(&fx, "campaigns.plan");
    let cx = fx.cx(member(1));
    let v = plan_view(full_plan());
    fx.tasks.fail_create(true);
    assert!(!apply(&h, &cx, &v, 1).await.unwrap_err().is_certain());
    assert_eq!(fx.tasks.created().len(), 0);
    h.settle(v.id, Operation::Apply, Attempt(1)).await.unwrap();
    // The same generation is fenced; the next one resumes.
    assert_eq!(apply(&h, &cx, &v, 1).await.unwrap_err(), ApplyError::Fenced);
    fx.tasks.fail_create(false);
    apply(&h, &cx, &v, 2).await.unwrap();
    assert_eq!(campaign_count(&fx).await, 1);
    assert_eq!(fx.tasks.created().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fenced_attempt_makes_no_further_effect_and_never_records_the_result() {
    let fx = Fx::new().await;
    let h = handler(&fx, "campaigns.plan");
    let cx = fx.cx(member(1));
    let v = plan_view(full_plan());
    // Attempt 1 has committed the draft and is inside Tasks, which is slow.
    let hold = fx.tasks.hold_next_create();
    let first = {
        let (h, cx, v) = (h.clone(), cx.clone(), v.clone());
        tokio::spawn(async move { apply(&h, &cx, &v, 1).await })
    };
    hold.entered().await;
    // The reconciler settles while the saga is in the gap: nothing is recorded, so it fences.
    assert_eq!(
        h.settle(v.id, Operation::Apply, Attempt(1)).await.unwrap(),
        Settled::NotApplied
    );
    hold.release();
    // The fenced attempt makes at most the task already in flight and records nothing.
    assert_eq!(first.await.unwrap().unwrap_err(), ApplyError::Fenced);
    assert!(fx.tasks.created().len() <= 1, "{:?}", fx.tasks.created());
    assert_eq!(
        h.settle(v.id, Operation::Apply, Attempt(1)).await.unwrap(),
        Settled::NotApplied
    );
    // The next attempt completes the saga and its result is the recorded one.
    let applied = apply(&h, &cx, &v, 2).await.unwrap();
    assert_eq!(applied.inverse["tasks"].as_array().unwrap().len(), 3);
    assert_eq!(campaign_count(&fx).await, 1);
    assert_eq!(
        h.settle(v.id, Operation::Apply, Attempt(2)).await.unwrap(),
        Settled::Applied(applied)
    );
}

#[tokio::test]
async fn applying_twice_makes_one_campaign_and_returns_the_first_result() {
    let fx = Fx::new().await;
    let h = handler(&fx, "campaigns.plan");
    let v = plan_view(full_plan());
    let first = apply(&h, &fx.cx(member(1)), &v, 1).await.unwrap();
    let again = apply(&h, &fx.cx(member(2)), &v, 1).await.unwrap();
    assert_eq!(first, again);
    assert_eq!(campaign_count(&fx).await, 1);
    assert_eq!(fx.tasks.created().len(), 3);
    assert_eq!(
        h.settle(v.id, Operation::Apply, Attempt(1)).await.unwrap(),
        Settled::Applied(first)
    );
}

#[tokio::test]
async fn a_plan_is_refused_for_an_unknown_metric_person_size_and_past_dates() {
    let fx = Fx::new().await;
    let h = handler(&fx, "campaigns.plan");
    let cx = fx.cx(member(1));
    let tweak = |f: &dyn Fn(&mut Value)| {
        let mut p = full_plan();
        f(&mut p);
        plan_view(p)
    };
    let cases = [
        tweak(&|p| p["goal"]["metric_key"] = json!("MET-404")),
        tweak(&|p| p["owner"] = json!(user(900).as_uuid())),
        tweak(&|p| p["tasks"][0]["assignee_id"] = json!(user(900).as_uuid())),
        tweak(&|p| {
            p["tasks"] = Value::Array((0..31).map(|i| json!({"title": format!("T{i}")})).collect());
        }),
        tweak(&|p| p["start"] = json!("2020-01-01")),
        tweak(&|p| p["goal"]["due_date"] = json!("2020-01-01")),
        tweak(&|p| p["tasks"][1]["due_date"] = json!("2020-01-01")),
        tweak(&|p| p["end"] = json!("2027-02-01")),
        tweak(&|p| p["name"] = json!("  ")),
        tweak(&|p| p["tasks"][0]["description"] = json!("x".repeat(4001))),
    ];
    for (i, v) in cases.iter().enumerate() {
        assert_eq!(
            code(validate(&h, &cx, v).await.unwrap_err()),
            ErrorCode::ValidationFailed,
            "validate {i}"
        );
        assert_eq!(
            code(apply(&h, &cx, v, 1).await.unwrap_err()),
            ErrorCode::ValidationFailed,
            "apply {i}"
        );
    }
    assert_eq!(campaign_count(&fx).await, 0);
    assert_eq!(fx.tasks.created().len(), 0);
}

#[tokio::test]
async fn a_plan_is_never_reverted() {
    let fx = Fx::new().await;
    let h = handler(&fx, "campaigns.plan");
    let cx = fx.cx(member(1));
    let v = plan_view(full_plan());
    let applied = apply(&h, &cx, &v, 1).await.unwrap();
    let error = h
        .revert(
            &cx,
            &RevertCall {
                view: &v,
                applied: &applied,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error, ApplyError::Unsupported);
    assert_eq!(campaign_count(&fx).await, 1);
}

#[tokio::test]
async fn the_plan_preview_has_one_field_per_section_and_redacts_free_text() {
    let fx = Fx::new().await;
    let h = handler(&fx, "campaigns.plan");
    let cx = fx.cx(member(1));
    let mut plan = full_plan();
    plan["messages"][0]["text"] = json!("Write to jane.rowan@orchard.example for a seat");
    let DiffDoc::EntityCreate {
        entity_kind,
        fields,
    } = h.render_diff(&cx, &plan_view(plan)).await.unwrap()
    else {
        panic!("not an entity create")
    };
    assert_eq!(entity_kind, "campaign");
    let section = |label: &str| {
        fields
            .iter()
            .find(|f| f.label == label)
            .unwrap_or_else(|| panic!("no {label}"))
    };
    for label in ["Channels", "Messages", "Tasks", "Links", "Measurement plan"] {
        assert_eq!(section(label).value_type, "sections", "{label}");
    }
    assert_eq!(section("Channels").value.as_array().unwrap().len(), 2);
    assert_eq!(section("Tasks").value.as_array().unwrap().len(), 3);
    assert_eq!(section("Tasks").value[1]["body"], json!("due 2027-02-20"));
    assert_eq!(section("Links").value.as_array().unwrap().len(), 1);
    assert_eq!(
        section("Measurement plan").value.as_array().unwrap().len(),
        1
    );
    let shown = section("Messages").value.to_string();
    assert!(
        shown.contains("[email]") && !shown.contains("orchard.example"),
        "{shown}"
    );
    // An empty section is still shown.
    let bare = plan_view(json!({"name": "Bare"}));
    let DiffDoc::EntityCreate { fields, .. } = h.render_diff(&cx, &bare).await.unwrap() else {
        panic!()
    };
    for label in ["Channels", "Messages", "Tasks", "Links", "Measurement plan"] {
        let f = fields.iter().find(|f| f.label == label).unwrap();
        assert_eq!(f.value, json!([]), "{label}");
    }
}

// ---- campaigns.launch -------------------------------------------------------------------------

#[tokio::test]
async fn a_launch_validates_with_the_review_floor_and_previews_the_checklist() {
    let fx = Fx::new().await;
    let c = fx.planned(&member(1), "Checklist").await;
    let h = handler(&fx, "campaigns.launch");
    let cx = fx.cx(member(1));
    let v = launch_view(&c);
    let ok = validate(&h, &cx, &v).await.unwrap();
    assert_eq!(ok.policy_floor, Some(PolicyFloor::Review));
    assert_eq!(ok.fields, ["status"]);
    assert_eq!(ok.version, Some(c.version));
    let DiffDoc::EntityPatch { rows } = h.render_diff(&cx, &v).await.unwrap() else {
        panic!()
    };
    let fields: Vec<&str> = rows.iter().map(|r| r.field.as_str()).collect();
    assert_eq!(
        fields,
        [
            "status",
            "owner",
            "team",
            "start",
            "end",
            "goal",
            "links",
            "budget_planned"
        ]
    );
    assert_eq!(rows[0].before, json!("planned"));
    assert_eq!(rows[0].after, json!("live"));
    assert_eq!(rows[1].after, json!([user(1).as_uuid()]));
    assert!(rows[5].after.as_str().unwrap().contains("MET-1"));
    assert!(
        rows[6]
            .after
            .as_str()
            .unwrap()
            .contains("Printed flyers only")
    );
}

#[tokio::test]
async fn a_launch_moves_planned_to_live_once_with_the_annotation() {
    let fx = Fx::new().await;
    let c = fx.planned(&member(1), "Go live").await;
    let h = handler(&fx, "campaigns.launch");
    let cx = fx.cx(member(1));
    let v = launch_view(&c);
    let applied = apply(&h, &cx, &v, 1).await.unwrap();
    assert_eq!(reload(&fx, &c.key).await.status, CampaignStatus::Live);
    assert_eq!(applied.inverse["from_status"], json!("planned"));
    assert_eq!(fx.event_count("campaigns.campaign.launched").await, 1);
    // The annotation job is queued in the launch transaction; a replay does not repeat it.
    assert_eq!(fx.jobs_of(wrapt_campaigns::ANNOTATE_LAUNCH).await.len(), 1);
    assert_eq!(apply(&h, &cx, &v, 1).await.unwrap(), applied);
    assert_eq!(fx.jobs_of(wrapt_campaigns::ANNOTATE_LAUNCH).await.len(), 1);
    let error = h
        .revert(
            &cx,
            &RevertCall {
                view: &v,
                applied: &applied,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error, ApplyError::Unsupported);
}

#[tokio::test]
async fn a_launch_is_stale_when_the_campaign_moved_and_refused_unless_planned() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let h = handler(&fx, "campaigns.launch");
    let c = fx.planned(&owner, "Moved").await;
    let v = launch_view(&c);
    fx.service
        .update(
            &cx,
            &c.key,
            crate::support::patch(json!({"name": "Moved again"})),
            None,
        )
        .await
        .unwrap();
    match apply(&h, &cx, &v, 1).await.unwrap_err() {
        ApplyError::Stale { current } => assert!(current["version"].as_i64().unwrap() > 1),
        other => panic!("{other:?}"),
    }
    assert_eq!(reload(&fx, &c.key).await.status, CampaignStatus::Planned);
    // A draft, and a live campaign, are not launched by this kind.
    let draft = fx.draft(&owner, "Draft").await;
    assert_eq!(
        code(validate(&h, &cx, &launch_view(&draft)).await.unwrap_err()),
        ErrorCode::Conflict
    );
    let live = fx.live(&owner, "Live").await;
    assert_eq!(
        code(validate(&h, &cx, &launch_view(&live)).await.unwrap_err()),
        ErrorCode::Conflict
    );
    // The guards of the direct path still run.
    let bare = fx.draft(&owner, "No goal").await;
    assert!(apply(&h, &cx, &launch_view(&bare), 1).await.is_err());
    let _ = CampaignsError::Closed;
}

// ---- campaigns.spend --------------------------------------------------------------------------

fn usd(minor: i64) -> Value {
    json!({"date": "2026-11-02", "amount": {"amount_minor": minor, "currency": "USD"},
           "channel": "LinkedIn", "note": "Sponsored posts"})
}

#[tokio::test]
async fn a_spend_proposal_floors_at_review_and_records_a_manual_entry_per_currency() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Spend").await;
    let h = handler(&fx, "campaigns.spend");
    let first = spend_view(&c, usd(12_000));
    assert_eq!(
        validate(&h, &cx, &first).await.unwrap().policy_floor,
        Some(PolicyFloor::Review)
    );
    apply(&h, &cx, &first, 1).await.unwrap();
    let second_usd = spend_view(&c, usd(3_000));
    apply(&h, &cx, &second_usd, 1).await.unwrap();
    let s = fx.service.spend(&cx, &c.key).await.unwrap();
    assert_eq!(s.items.len(), 2);
    assert_eq!(
        s.total.map(|m| (m.amount_minor, m.currency)),
        Some((15_000, "USD".to_owned()))
    );
    // A manual entry, with the event of a person's entry.
    assert_eq!(fx.event_count("campaigns.spend.recorded").await, 2);
}

#[tokio::test]
async fn a_spend_proposal_in_another_currency_is_refused_at_validation_and_after_a_change() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Currency").await;
    let h = handler(&fx, "campaigns.spend");
    let eur = spend_view(
        &c,
        json!({"date": "2026-11-03", "amount": {"amount_minor": 9_000, "currency": "EUR"}}),
    );
    assert_eq!(
        code(validate(&h, &cx, &eur).await.unwrap_err()),
        ErrorCode::ValidationFailed
    );
    // A proposal made in USD and approved after the company changed to EUR applies nothing.
    let usd_view = spend_view(&c, usd(5_000));
    validate(&h, &cx, &usd_view).await.unwrap();
    fx.set_project_currency(wrapt_projects_api::DEFAULT_PROJECT_ID, "EUR")
        .await;
    assert_eq!(
        code(apply(&h, &cx, &usd_view, 1).await.unwrap_err()),
        ErrorCode::ValidationFailed
    );
    assert_eq!(fx.service.spend(&cx, &c.key).await.unwrap().items.len(), 0);
    assert_eq!(fx.event_count("campaigns.spend.recorded").await, 0);
    apply(&h, &cx, &eur, 1).await.unwrap();
    assert_eq!(fx.service.spend(&cx, &c.key).await.unwrap().items.len(), 1);
}

#[tokio::test]
async fn a_spend_apply_replays_without_a_second_entry_and_is_never_reverted() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Replay").await;
    let h = handler(&fx, "campaigns.spend");
    let v = spend_view(&c, usd(500));
    let first = apply(&h, &cx, &v, 2).await.unwrap();
    assert_eq!(apply(&h, &fx.cx(member(2)), &v, 1).await.unwrap(), first);
    assert_eq!(fx.service.spend(&cx, &c.key).await.unwrap().items.len(), 1);
    assert_eq!(
        h.settle(v.id, Operation::Apply, Attempt(2)).await.unwrap(),
        Settled::Applied(first.clone())
    );
    let error = h
        .revert(
            &cx,
            &RevertCall {
                view: &v,
                applied: &first,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error, ApplyError::Unsupported);
}

#[tokio::test]
async fn a_spend_proposal_is_refused_for_bad_entries_and_what_the_caller_cannot_change() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Refuse").await;
    let h = handler(&fx, "campaigns.spend");
    let bad = spend_view(
        &c,
        json!({"date": "2026-11-02", "amount": {"amount_minor": -1, "currency": "USD"}}),
    );
    assert_eq!(
        code(validate(&h, &cx, &bad).await.unwrap_err()),
        ErrorCode::ValidationFailed
    );
    assert_eq!(
        code(apply(&h, &cx, &bad, 1).await.unwrap_err()),
        ErrorCode::ValidationFailed
    );
    // Readable by everyone, changeable by the owner and the team only.
    assert_eq!(
        code(
            validate(&h, &fx.cx(member(2)), &spend_view(&c, usd(1)))
                .await
                .unwrap_err()
        ),
        ErrorCode::Forbidden
    );
    assert_eq!(fx.service.spend(&cx, &c.key).await.unwrap().items.len(), 0);
}
