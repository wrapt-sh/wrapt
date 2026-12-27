//! Events, search consistency, inbox and MCP reads per project (ADR-0112, PJ4 T4): the change
//! event carries the meeting's project, the search copy equals `graph.entity`, MCP `meetings.*`
//! reads take the grant's project and nothing leaks into another project.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::{Principal, PrincipalKind, ProjectSet, Role, Scope, ScopeSet};
use wrapt_core::{Actor, id::UserId};
use wrapt_meetings_api::dto::PatchMeeting;

use super::mcp::Tools;
use super::project_reads::{action_in, member, two};
use super::support::ai::growth_insights;
use super::support::notes::NoteSpec;
use super::support::{Fx, user};

const ZOE: u128 = 1;
const SAM: u128 = 3;

/// A bound agent in `projects` with the Meetings read scopes.
fn agent_in(f: &Fx, n: u128, projects: &[Uuid]) -> Ctx {
    let scopes: ScopeSet = ["meetings:read", "search:read"]
        .iter()
        .map(|s| s.parse::<Scope>().unwrap())
        .collect();
    let principal = Principal::new(user(n), Role::Member, PrincipalKind::Agent)
        .with_scopes(scopes)
        .with_projects(ProjectSet::list(projects.iter().copied()));
    Ctx::builder(
        Actor::User {
            user_id: UserId::from_uuid(user(n).as_uuid()),
        },
        principal,
        f.clock.clone(),
    )
    .build()
    .unwrap()
}

async fn acl_project_of_updated(f: &Fx) -> Vec<Option<String>> {
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT acl FROM events.outbox WHERE type = 'meetings.meeting.updated' ORDER BY id",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    rows.iter()
        .map(|a| a["project_id"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn a_change_event_carries_the_meetings_project() {
    let t = two().await;
    let sam = member(&t.f, SAM, &[t.alpha, t.beta]);
    for key in ["M-1", "M-2"] {
        t.f.svc
            .update_meeting(
                &sam,
                key,
                PatchMeeting {
                    title: Some(format!("Renamed {key}")),
                    ..PatchMeeting::default()
                },
                None,
            )
            .await
            .unwrap();
    }
    assert_eq!(
        acl_project_of_updated(&t.f).await,
        [Some(t.alpha.to_string()), Some(t.beta.to_string())]
    );
}

#[tokio::test]
async fn the_search_copy_of_a_meetings_project_is_the_graph_entitys() {
    let t = two().await;
    let pairs: Vec<(Option<Uuid>, Option<Uuid>)> = sqlx::query_as(
        "SELECT m.project_id, e.project_id FROM meetings.meeting m \
         JOIN graph.entity e ON e.id = m.id ORDER BY m.number",
    )
    .fetch_all(t.f.test.admin())
    .await
    .unwrap();
    assert_eq!(
        pairs,
        [(Some(t.alpha), Some(t.alpha)), (Some(t.beta), Some(t.beta))]
    );
}

#[tokio::test]
async fn the_read_tools_declare_a_project_argument() {
    let tools = Tools::new(&two().await.f);
    for name in [
        "meetings.search",
        "meetings.list",
        "meetings.list_decisions",
        "meetings.list_action_items",
    ] {
        let spec = tools.spec(name);
        assert!(
            (spec.input)().as_value()["properties"]["project"].is_object(),
            "{name}"
        );
    }
}

#[tokio::test]
async fn list_reads_the_named_project_and_a_stranger_is_refused() {
    let t = two().await;
    let tools = Tools::new(&t.f);
    let sam = agent_in(&t.f, SAM, &[t.alpha, t.beta]);
    let beta = tools
        .call(
            "meetings.list",
            &sam,
            json!({"project": "beta", "when": "past"}),
        )
        .await
        .unwrap();
    let text = beta.to_string();
    assert!(
        text.contains("Beta sync") && !text.contains("Alpha sync"),
        "{text}"
    );
    let zoe = agent_in(&t.f, ZOE, &[t.alpha]);
    let err = tools
        .call("meetings.list", &zoe, json!({"project": "beta"}))
        .await
        .unwrap_err();
    assert_eq!(err.code, wrapt_core::ErrorCode::NotFound);
    let own = tools.call("meetings.list", &zoe, json!({})).await.unwrap();
    let text = own.to_string();
    assert!(
        text.contains("Alpha sync") && !text.contains("Beta sync"),
        "{text}"
    );
}

#[tokio::test]
async fn action_items_and_decisions_read_the_named_project() {
    let t = two().await;
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM meetings.meeting ORDER BY number")
        .fetch_all(t.f.test.admin())
        .await
        .unwrap();
    action_in(&t.f, ids[0], "Send the alpha deck").await;
    action_in(&t.f, ids[1], "Send the beta deck").await;
    let tools = Tools::new(&t.f);
    let sam = agent_in(&t.f, SAM, &[t.alpha, t.beta]);
    let out = tools
        .call(
            "meetings.list_action_items",
            &sam,
            json!({"project": "alpha"}),
        )
        .await
        .unwrap()
        .to_string();
    assert!(
        out.contains("alpha deck") && !out.contains("beta deck"),
        "{out}"
    );
    tools
        .call("meetings.list_decisions", &sam, json!({"project": "beta"}))
        .await
        .unwrap();
    let zoe = agent_in(&t.f, ZOE, &[t.alpha]);
    let err = tools
        .call("meetings.list_decisions", &zoe, json!({"project": "beta"}))
        .await
        .unwrap_err();
    assert_eq!(err.code, wrapt_core::ErrorCode::NotFound);
}

#[tokio::test]
async fn search_forwards_the_project_to_the_search_service() {
    let t = two().await;
    let tools = Tools::new(&t.f);
    let sam = agent_in(&t.f, SAM, &[t.alpha, t.beta]);
    tools
        .call(
            "meetings.search",
            &sam,
            json!({"query": "sync", "project": "alpha"}),
        )
        .await
        .unwrap();
    let asked = tools.search.asked.lock().unwrap().clone();
    assert_eq!(asked[0].project.as_deref(), Some("alpha"));
    tools
        .call("meetings.search", &sam, json!({"query": "sync"}))
        .await
        .unwrap();
    let asked = tools.search.asked.lock().unwrap().clone();
    assert_eq!(asked[1].project, None);
}

// ---- action items to tasks (FU1, plan decisions 6 and 12) ---------------------------------------------

/// Puts `meeting` in `project` and sends one confident item, which a non-series meeting only
/// suggests.
async fn suggest_in(f: &Fx, meeting: Uuid, project: Option<Uuid>) {
    sqlx::query("UPDATE meetings.meeting SET project_id = $2 WHERE id = $1")
        .bind(meeting)
        .bind(project)
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO meetings.action_item (id, meeting_id, text, suggested_owner_user_id, \
           owner_basis, owner_confidence, owner_side) \
         VALUES ($1, $2, 'Send the beta invoice', $3, 'self_commitment', 0.95, 'internal')",
    )
    .bind(Uuid::now_v7())
    .bind(meeting)
    .bind(user(2).as_uuid())
    .execute(f.test.admin())
    .await
    .unwrap();
    wrapt_meetings::suggest_tasks(&f.deps, meeting)
        .await
        .unwrap();
}

#[tokio::test]
async fn an_action_item_on_a_meeting_in_project_b_creates_its_task_in_b() {
    use wrapt_meetings::{TASKS_PROJECT_WIRED, task_target};
    let f = Fx::new().await;
    let beta = super::project_reads::project(&f, "beta", false).await;
    f.projects.isolation(true);
    let meeting = f
        .process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    suggest_in(&f, meeting, Some(beta)).await;
    assert_eq!(
        task_target(&f.deps, meeting).await.unwrap().project,
        Some(beta)
    );
    let sent = f.tasks.created_titled("Send the beta invoice");
    assert_eq!(sent.project, Some(beta.to_string()));
    let wired = std::hint::black_box(TASKS_PROJECT_WIRED);
    assert!(wired);
}

#[tokio::test]
async fn two_meetings_in_two_projects_never_cross() {
    let f = Fx::new().await;
    let alpha = super::project_reads::project(&f, "alpha", false).await;
    let beta = super::project_reads::project(&f, "beta", false).await;
    f.projects.isolation(true);
    let a = f
        .process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    let b = f
        .process(&NoteSpec::growth("not_bbb", "evt-2"), growth_insights())
        .await;
    suggest_in(&f, a, Some(alpha)).await;
    suggest_in(&f, b, Some(beta)).await;
    let sent: Vec<_> = f
        .tasks
        .created()
        .into_iter()
        .filter(|c| c.title == "Send the beta invoice")
        .collect();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].project, Some(alpha.to_string()));
    assert_eq!(sent[1].project, Some(beta.to_string()));
}

#[tokio::test]
async fn isolation_off_sends_the_default_project() {
    let f = Fx::new().await;
    let default = wrapt_projects_api::DEFAULT_PROJECT_ID;
    let meeting = f
        .process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    suggest_in(&f, meeting, Some(default)).await;
    let sent = f.tasks.created_titled("Send the beta invoice");
    assert_eq!(sent.project, Some(default.to_string()));
}

#[tokio::test]
async fn an_archived_project_creates_no_task_and_is_not_retried() {
    use wrapt_tasks_api::TasksError;
    let f = Fx::new().await;
    let beta = super::project_reads::project(&f, "beta", true).await;
    f.projects.isolation(true);
    let meeting = f
        .process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    f.tasks
        .create_errors
        .lock()
        .unwrap()
        .push_back(TasksError::ProjectArchived);
    let before = f.tasks.tasks();
    // Tasks refuses with `project.archived`: the step finishes (no availability failure, no retry)
    // and the item stays unlinked.
    suggest_in(&f, meeting, Some(beta)).await;
    let linked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.action_item WHERE meeting_id = $1 \
         AND text = 'Send the beta invoice' AND task_id IS NOT NULL",
    )
    .bind(meeting)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(linked, 0);
    assert_eq!(f.tasks.tasks(), before, "the refused create made no task");
}
