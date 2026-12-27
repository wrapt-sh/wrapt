//! Regenerate and retry (CC2a G4.8, plan D9, D13): a deliberate regeneration is a new processing
//! generation even when the input is unchanged, a replayed request starts nothing, a stage retry
//! restarts from the stage, and only the meeting owner or an admin who can see the meeting may.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::{Actor, Ctx};
use wrapt_meetings::{regenerate, retry};
use wrapt_meetings_api::MeetingsError;

use super::support::ai::{growth_insights, no_topics};
use super::support::notes::NoteSpec;
use super::support::{Fx, user};

const INSIGHTS: &str = "meetings.insights";

fn growth() -> NoteSpec {
    NoteSpec::growth("not_aaa", "evt-1")
}

fn as_user(f: &Fx, id: UserId, role: Role) -> Ctx {
    let principal = Principal::new(id, role, PrincipalKind::Session);
    Ctx::builder(Actor::User { user_id: id }, principal, f.clock.clone())
        .build()
        .unwrap()
}

fn owner(f: &Fx) -> Ctx {
    as_user(f, user(1), Role::Member)
}

fn item(text: &str, who: &str, evidence: &str) -> Value {
    json!({
        "text": text, "owner": {"participant": who, "basis": "self_commitment"},
        "due": null, "evidence": [evidence], "kind_hint": null, "refs": [], "owner_side": "internal"
    })
}

fn answer(items: Vec<Value>) -> Value {
    let mut out = growth_insights();
    out["action_items"] = Value::Array(items);
    out
}

async fn generations(f: &Fx, meeting: Uuid) -> i64 {
    f.scalar_i64(
        "SELECT count(*) FROM meetings.process_run WHERE meeting_id = $1",
        meeting,
    )
    .await
}

#[tokio::test]
async fn two_regenerations_of_unchanged_input_both_run_and_a_replay_starts_nothing() {
    let f = Fx::new().await;
    let meeting = f.process(&growth(), growth_insights()).await;
    assert_eq!(f.calls_of(INSIGHTS).len(), 1);

    f.script_run(
        answer(vec![item("Ship the pricing page now", "p2", "s0002")]),
        no_topics(),
    );
    let first = regenerate(&f.deps, &owner(&f), "M-1", "req-1")
        .await
        .unwrap();
    assert!(first.started);
    assert_eq!(first.generation, 2);
    f.drain_jobs().await;
    assert_eq!(f.calls_of(INSIGHTS).len(), 2, "same transcript, a new run");

    // The same request again: the same generation, nothing new.
    let replay = regenerate(&f.deps, &owner(&f), "M-1", "req-1")
        .await
        .unwrap();
    assert!(!replay.started);
    assert_eq!(replay.generation, 2);
    f.drain_jobs().await;
    assert_eq!(f.calls_of(INSIGHTS).len(), 2);
    assert_eq!(generations(&f, meeting).await, 2);

    // A different request with a different scripted output runs again.
    f.script_run(
        answer(vec![item("Ship the pricing page today", "p2", "s0002")]),
        no_topics(),
    );
    let second = regenerate(&f.deps, &owner(&f), "M-1", "req-2")
        .await
        .unwrap();
    assert!(second.started);
    assert_eq!(second.generation, 3);
    f.drain_jobs().await;
    assert_eq!(f.calls_of(INSIGHTS).len(), 3);
    assert_eq!(f.insights_state(meeting).await, "done");
    let texts: Vec<String> = f.actions(meeting).await.into_iter().map(|a| a.0).collect();
    assert!(
        texts.contains(&"Ship the pricing page today".to_owned()),
        "{texts:?}"
    );
}

#[tokio::test]
async fn regenerating_keeps_accepted_dismissed_and_edited_items() {
    let f = Fx::new().await;
    let meeting = f.process(&growth(), growth_insights()).await;
    sqlx::query("UPDATE meetings.action_item SET state = 'accepted' WHERE meeting_id = $1 AND text LIKE 'Ship%'")
        .bind(meeting)
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE meetings.action_item SET edited_fields = ARRAY['title'] WHERE meeting_id = $1 AND text LIKE 'Update%'")
        .bind(meeting)
        .execute(f.test.admin())
        .await
        .unwrap();
    f.script_run(
        answer(vec![
            item("Ship the pricing page, reworded", "p2", "s0002"),
            item("Update the launch checklist, reworded", "p3", "s0003"),
        ]),
        no_topics(),
    );
    regenerate(&f.deps, &owner(&f), "M-1", "req-keep")
        .await
        .unwrap();
    f.drain_jobs().await;
    let actions = f.actions(meeting).await;
    assert_eq!(actions.len(), 2, "no duplicates: {actions:?}");
    assert_eq!(actions[0].0, "Ship the pricing page");
    assert_eq!(actions[0].1, "accepted");
    assert_eq!(actions[1].0, "Update the launch checklist");
    assert_eq!(f.tasks.update_count(), 0, "neither task was touched");
}

#[tokio::test]
async fn a_stage_retry_restarts_from_the_stage_without_calling_the_model_again() {
    let f = Fx::new().await;
    let meeting = f.process(&growth(), growth_insights()).await;
    let before = f.tasks.create_count();
    sqlx::query(
        "UPDATE meetings.action_item SET task_id = NULL, task_ref = NULL WHERE meeting_id = $1",
    )
    .bind(meeting)
    .execute(f.test.admin())
    .await
    .unwrap();
    let run = retry(&f.deps, &owner(&f), "M-1", "tasks").await.unwrap();
    assert!(run.started);
    assert_eq!(run.generation, 2);
    f.drain_jobs().await;
    assert_eq!(
        f.calls_of(INSIGHTS).len(),
        1,
        "the insights stage was not rerun"
    );
    assert_eq!(
        f.tasks.create_count(),
        before + 2,
        "the tasks stage ran again"
    );
    assert_eq!(f.insights_state(meeting).await, "done");
    assert_eq!(f.count("action_item").await, 2);

    // Restarting from the first stage calls the model again.
    f.script_run(growth_insights(), no_topics());
    retry(&f.deps, &owner(&f), "M-1", "insights").await.unwrap();
    f.drain_jobs().await;
    assert_eq!(f.calls_of(INSIGHTS).len(), 2);

    let bad = retry(&f.deps, &owner(&f), "M-1", "nonsense")
        .await
        .unwrap_err();
    assert!(matches!(bad, MeetingsError::Invalid(_)), "{bad:?}");
}

#[tokio::test]
async fn only_the_owner_or_an_admin_who_can_see_the_meeting_may_regenerate() {
    let f = Fx::new().await;
    let meeting = f.process(&growth(), growth_insights()).await;
    let member = as_user(&f, user(2), Role::Member);
    assert_eq!(
        regenerate(&f.deps, &member, "M-1", "r1").await.unwrap_err(),
        MeetingsError::Forbidden
    );
    assert_eq!(
        retry(&f.deps, &member, "M-1", "links").await.unwrap_err(),
        MeetingsError::Forbidden
    );
    assert_eq!(
        regenerate(&f.deps, &owner(&f), "M-77", "r1")
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );
    assert_eq!(generations(&f, meeting).await, 1, "nothing started");
    let admin = as_user(&f, user(3), Role::Admin);
    f.script_run(growth_insights(), no_topics());
    assert!(
        regenerate(&f.deps, &admin, "M-1", "r2")
            .await
            .unwrap()
            .started
    );

    // An admin who cannot see a private meeting gets no answer about it.
    sqlx::query("UPDATE meetings.meeting SET privacy = 'private', privacy_manual = true, visibility = 'restricted', acl_principals = $2, data_class = 'recordings.private' WHERE id = $1")
        .bind(meeting)
        .bind(vec![user(1).as_uuid(), user(2).as_uuid()])
        .execute(f.test.admin())
        .await
        .unwrap();
    let outsider = as_user(&f, user(4), Role::Admin);
    assert_eq!(
        regenerate(&f.deps, &outsider, "M-1", "r3")
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );
}

#[tokio::test]
async fn regeneration_and_retries_are_refused_while_the_meeting_awaits_classification() {
    let f = Fx::new().await;
    f.presence.connect(true);
    f.put_and_sync_now(&growth()).await;
    let meeting = f.meeting_of_note("not_aaa").await;
    assert_eq!(f.insights_state(meeting).await, "awaiting_classification");
    assert_eq!(f.ai.calls().len(), 0, "no model call before classification");
    let transcripts = f
        .scalar_i64(
            "SELECT count(*) FROM meetings.transcript WHERE meeting_id = $1 AND is_current",
            meeting,
        )
        .await;
    assert_eq!(transcripts, 1, "the transcript is stored and waiting");

    let regen = regenerate(&f.deps, &owner(&f), "M-1", "r1").await;
    assert!(
        matches!(regen, Err(MeetingsError::Conflict(_))),
        "{regen:?}"
    );
    for stage in ["insights", "topics", "links", "tasks", "publish"] {
        let r = retry(&f.deps, &owner(&f), "M-1", stage).await;
        assert!(
            matches!(r, Err(MeetingsError::Conflict(_))),
            "{stage}: {r:?}"
        );
    }
    f.drain_jobs_now().await;
    assert_eq!(f.insights_state(meeting).await, "awaiting_classification");
    assert_eq!(f.ai.calls().len(), 0, "the model saw nothing");
    assert_eq!(generations(&f, meeting).await, 0, "no run started");
}

#[tokio::test]
async fn regeneration_leaves_entities_the_audience_can_no_longer_see_out_of_the_model_context() {
    let f = Fx::new().await;
    let cx = f.cx();
    let mut tx = wrapt_db::Tx::begin(&f.deps.db, wrapt_meetings::SCHEMA, &cx)
        .await
        .unwrap();
    let mk = |title: &'static str| wrapt_meetings::NewMeeting {
        title: title.to_owned(),
        created_from: wrapt_meetings::CreatedFrom::Granola,
        source_event_id: None,
        acl: wrapt_graph::Acl::org(),
        project_id: None,
    };
    let (kept, kept_key) =
        wrapt_meetings::create_meeting(&f.deps.graph, &mut tx, &cx, mk("Public neighbour"))
            .await
            .unwrap();
    let (turned, turned_key) =
        wrapt_meetings::create_meeting(&f.deps.graph, &mut tx, &cx, mk("Pricing neighbour"))
            .await
            .unwrap();
    tx.commit().await.unwrap();
    // A standard meeting of another project passes the audience check but must not
    // reach the model's context of a meeting in this one.
    let other = super::project_reads::project(&f, "elsewhere", false).await;
    let mut tx = wrapt_db::Tx::begin(&f.deps.db, wrapt_meetings::SCHEMA, &cx)
        .await
        .unwrap();
    let (_, foreign_key) = wrapt_meetings::create_meeting(
        &f.deps.graph,
        &mut tx,
        &cx,
        wrapt_meetings::NewMeeting {
            title: "Foreign project neighbour".to_owned(),
            created_from: wrapt_meetings::CreatedFrom::Granola,
            source_event_id: None,
            acl: wrapt_graph::Acl::org(),
            project_id: Some(other),
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut first = growth_insights();
    first["mentions"] = json!([
        {"ref": kept_key.to_string(), "evidence": ["s0001"]},
        {"ref": turned_key.to_string(), "evidence": ["s0002"]},
        {"ref": foreign_key.to_string(), "evidence": ["s0003"]}
    ]);
    let meeting = f.process(&growth(), first.clone()).await;
    let number: i64 = f.meeting(meeting).await.get("number");
    let key = format!("M-{number}");
    let secret = "Confidential Contoso acquisition";
    sqlx::query(
        "UPDATE graph.entity SET visibility = 'restricted', acl_principals = $2, title = $3 \
         WHERE id = $1",
    )
    .bind(turned.as_uuid())
    .bind(vec![user(3).as_uuid()])
    .bind(secret)
    .execute(f.test.admin())
    .await
    .unwrap();
    let _ = kept;

    f.script_run(first, no_topics());
    regenerate(&f.deps, &owner(&f), &key, "r1").await.unwrap();
    f.drain_jobs().await;
    let calls = f.calls_of(INSIGHTS);
    assert_eq!(calls.len(), 2);
    let context = calls[1]["context"].to_string();
    assert!(
        context.contains("Public neighbour"),
        "an entity the audience can see stays in the context: {context}"
    );
    assert!(
        !context.contains(secret) && !context.contains(&turned_key.to_string()),
        "a newly restricted entity is not sent to the model: {context}"
    );
    assert!(
        !context.contains("Foreign project neighbour")
            && !context.contains(&foreign_key.to_string()),
        "an entity of another project is not sent to the model: {context}"
    );
}
