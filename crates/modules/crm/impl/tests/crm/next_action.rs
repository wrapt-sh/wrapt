//! The write path's arguments to Tasks (CC4 E1, D8): the created task's fields and idempotency
//! key, the assignee chain, and what an agent may do. The real Tasks service is exercised in the
//! composed tests (`api_crm/next_action.rs`).

use serde_json::json;
use wrapt_core::actor::AgentKind;
use wrapt_crm_api::CrmError;
use wrapt_tasks_api::{CreateTask, Mode};

use crate::support::{Fx, Script, cmd, member, user};

fn set(request_id: &str) -> wrapt_crm_api::SetNextAction {
    cmd(json!({"kind": "meeting", "due": "2026-11-03", "request_id": request_id}))
}

fn created(script: &Script) -> Vec<CreateTask> {
    script.created.lock().unwrap().clone()
}

async fn fx_with_deal() -> (Fx, std::sync::Arc<Script>) {
    let script = std::sync::Arc::new(Script::default());
    let fx = Fx::with_tasks(script.tasks()).await;
    fx.service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({"name": "Kestrel Robotics", "deal": {}})),
        )
        .await
        .unwrap();
    (fx, script)
}

#[tokio::test]
async fn the_created_task_carries_the_d8_fields_and_the_idempotency_key() {
    let (fx, script) = fx_with_deal().await;
    fx.service
        .set_next_action(&fx.cx(member(1)), "D-1", set("req-9"))
        .await
        .unwrap();
    let all = created(&script);
    assert_eq!(all.len(), 1);
    let t = &all[0];
    assert_eq!(t.mode, Some(Mode::Create));
    assert_eq!(t.type_key, "sales");
    assert_eq!(t.title, "Meeting: Kestrel Robotics");
    assert_eq!(t.custom["company"], "C-1");
    assert_eq!(t.custom["next_action_kind"], "meeting");
    let source = t.source.as_ref().unwrap();
    assert_eq!(source.reference, "D-1");
    assert_eq!(source.meta, Some(json!({"next_action": "meeting"})));
    let deal_id: String = fx
        .scalar::<uuid::Uuid>("SELECT id FROM crm.deal WHERE number = 1")
        .await
        .to_string();
    assert_eq!(
        t.idempotency_key.as_deref(),
        Some(format!("crm:next_action:{deal_id}:req-9").as_str())
    );
    assert_eq!(t.assignee_id.map(|u| u.as_uuid()), Some(user(1).as_uuid()));
}

#[tokio::test]
async fn an_agent_creates_a_suggestion_with_a_hint_and_never_updates() {
    let (fx, script) = fx_with_deal().await;
    // The pipeline lead is the last resort, and an agent is not "the caller".
    sqlx::query("UPDATE crm.pipeline SET lead_user_id = $1")
        .bind(user(5).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let agent = fx.agent_cx(AgentKind::Thread, false);
    let deal = fx
        .service
        .set_next_action(&agent, "D-1", set("a1"))
        .await
        .unwrap();
    let all = created(&script);
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].mode, Some(Mode::Suggest));
    assert_eq!(all[0].assignee_id, None, "a suggestion is not assigned");
    assert_eq!(
        all[0].assignee_hint.map(|u| u.as_uuid()),
        Some(user(5).as_uuid())
    );
    // The write path projects the snapshot at once: the row is a suggestion. (Reading it back
    // needs the task in the graph, which the stand-in does not provide.)
    assert!(deal.next_action.is_none());
    let suggested: bool = fx
        .scalar("SELECT suggested FROM crm.linked_task WHERE task_key = 'T-1'")
        .await;
    assert!(suggested);
    let shown: Option<String> = fx
        .scalar("SELECT next_action_key FROM crm.deal WHERE number = 1")
        .await;
    assert_eq!(shown.as_deref(), Some("T-1"));
    // A second set by an agent suggests again; it never edits the existing task.
    fx.service
        .set_next_action(&agent, "D-1", set("a2"))
        .await
        .unwrap();
    assert_eq!(created(&script).len(), 2);
    assert!(script.updated.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_person_whose_task_is_not_readable_gets_a_new_one_and_other_errors_surface() {
    let (fx, script) = fx_with_deal().await;
    let cx = fx.cx(member(1));
    fx.service
        .set_next_action(&cx, "D-1", set("r1"))
        .await
        .unwrap();
    // The task vanished for the caller (restricted or deleted): a new one is created.
    script.tasks.lock().unwrap().clear();
    fx.service
        .set_next_action(&cx, "D-1", set("r2"))
        .await
        .unwrap();
    assert_eq!(created(&script).len(), 2);
    // Unknown deals are 404 and Tasks being unavailable is `Unavailable`.
    assert_eq!(
        fx.service
            .set_next_action(&cx, "D-9", set("r3"))
            .await
            .unwrap_err(),
        CrmError::NotFound
    );
    let off = Fx::new().await;
    off.service
        .create_company(
            &off.cx(member(1)),
            cmd(json!({"name": "Kestrel", "deal": {}})),
        )
        .await
        .unwrap();
    assert_eq!(
        off.service
            .set_next_action(&off.cx(member(1)), "D-1", set("r4"))
            .await
            .unwrap_err(),
        CrmError::Unavailable
    );
    // The module gate comes first.
    off.gate(false).await;
    assert_eq!(
        off.service
            .set_next_action(&off.cx(member(1)), "D-1", set("r5"))
            .await
            .unwrap_err(),
        CrmError::Disabled
    );
}

fn set_on(request_id: &str, due: &str) -> wrapt_crm_api::SetNextAction {
    cmd(json!({"kind": "follow_up", "due": due, "request_id": request_id}))
}

#[tokio::test]
async fn a_completed_task_the_projection_has_not_seen_yet_is_not_edited() {
    let (fx, script) = fx_with_deal().await;
    let cx = fx.cx(member(1));
    fx.service
        .set_next_action(&cx, "D-1", set_on("r1", "2026-11-03"))
        .await
        .unwrap();
    // Tasks completes T-1; the `crm.tasks` consumer has not run, so CRM still links it as open.
    {
        let mut tasks = script.tasks.lock().unwrap();
        let task = tasks.get_mut("T-1").unwrap();
        script.finish(task);
    }
    fx.service
        .set_next_action(&cx, "D-1", set_on("r2", "2026-11-10"))
        .await
        .unwrap();
    // A new task carries the new next action; the completed one was not touched.
    assert_eq!(created(&script).len(), 2);
    assert!(script.updated.lock().unwrap().is_empty());
    {
        let tasks = script.tasks.lock().unwrap();
        assert_eq!(
            tasks["T-1"].due_date.map(|d| d.to_string()).as_deref(),
            Some("2026-11-03")
        );
        assert_eq!(tasks["T-1"].status, wrapt_tasks_api::TaskStatus::Done);
    }
    let linked: Vec<String> =
        sqlx::query_scalar("SELECT task_key FROM crm.linked_task ORDER BY task_key")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(linked, ["T-1", "T-2"]);
}

#[tokio::test]
async fn an_update_carries_the_fetched_version_and_a_lost_race_creates_a_new_task() {
    let (fx, script) = fx_with_deal().await;
    let cx = fx.cx(member(1));
    fx.service
        .set_next_action(&cx, "D-1", set_on("r1", "2026-11-03"))
        .await
        .unwrap();
    // A plain update is guarded by the version it fetched.
    fx.service
        .set_next_action(&cx, "D-1", set_on("r2", "2026-11-04"))
        .await
        .unwrap();
    assert_eq!(script.updated.lock().unwrap().len(), 1);
    assert_eq!(
        *script.expected.lock().unwrap(),
        [Some(wrapt_core::Version::INITIAL)]
    );
    // Tasks completes the task between the read and the write: the update conflicts and the
    // next action goes to a new task.
    script
        .conflict_updates
        .store(1, std::sync::atomic::Ordering::SeqCst);
    fx.service
        .set_next_action(&cx, "D-1", set_on("r3", "2026-11-05"))
        .await
        .unwrap();
    assert_eq!(created(&script).len(), 2);
    let linked: Vec<String> =
        sqlx::query_scalar("SELECT task_key FROM crm.linked_task ORDER BY task_key")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(linked, ["T-1", "T-2"]);
}

#[tokio::test]
async fn a_follow_up_description_is_appended_to_the_existing_next_action_task() {
    // CC5a review M4: the update path keeps the task's text and adds the signal context once.
    let (fx, script) = fx_with_deal().await;
    let cx = fx.cx(member(1));
    let with = |request_id: &str, text: &str| -> wrapt_crm_api::SetNextAction {
        cmd(json!({
            "kind": "follow_up", "due": "2026-11-03", "request_id": request_id,
            "description": text,
        }))
    };
    fx.service
        .set_next_action(&cx, "D-1", with("r1", "Call about pricing."))
        .await
        .unwrap();
    let follow = "Follow-up on a web signal: /r/C-1";
    fx.service
        .set_next_action(&cx, "D-1", with("r2", follow))
        .await
        .unwrap();
    let description = || script.tasks.lock().unwrap()["T-1"].description_md.clone();
    assert_eq!(created(&script).len(), 1);
    assert_eq!(description(), format!("Call about pricing.\n\n{follow}"));
    // The same request again appends nothing.
    fx.service
        .set_next_action(&cx, "D-1", with("r2", follow))
        .await
        .unwrap();
    assert_eq!(description(), format!("Call about pricing.\n\n{follow}"));
    // An empty description in the task takes the paragraph alone.
    script
        .tasks
        .lock()
        .unwrap()
        .get_mut("T-1")
        .unwrap()
        .description_md = String::new();
    fx.service
        .set_next_action(&cx, "D-1", with("r3", follow))
        .await
        .unwrap();
    assert_eq!(description(), follow);
}

#[tokio::test]
async fn the_created_task_belongs_to_the_deals_project_with_isolation_on() {
    use crate::support::{admin_all, member_in};
    let script = std::sync::Arc::new(Script::default());
    let fx = Fx::with_tasks(script.tasks()).await;
    let (a, b) = fx.two_projects().await;
    fx.project_created(a, "halcyon", "USD").await;
    fx.project_created(b, "meridian", "USD").await;
    fx.drain().await;
    let both = member_in(1, &[a, b]);
    fx.service
        .create_company(
            &fx.cx(both.clone()),
            cmd(json!({"name": "Kestrel Robotics", "project": "meridian", "deal": {}})),
        )
        .await
        .unwrap();
    // A workspace admin and a two-project member: the task goes to the deal's project.
    for who in [admin_all(9), both.clone()] {
        fx.service
            .set_next_action(
                &fx.cx(who),
                "D-1",
                set(&format!("req-{}", script.created.lock().unwrap().len())),
            )
            .await
            .unwrap();
    }
    // The agent path carries it too.
    let agent = fx.agent_cx(AgentKind::Thread, false);
    let _ = fx.service.set_next_action(&agent, "D-1", set("ag-1")).await;
    let all = created(&script);
    assert!(all.len() >= 2, "created {}", all.len());
    for t in &all {
        assert_eq!(
            t.project.as_deref(),
            Some(b.to_string().as_str()),
            "{:?}",
            t.mode
        );
    }
}
