//! PJ1b T7: an Inbox item carries the project of the event that made it, or the one `raise` was
//! given, and the DTO names it only to recipients who are members of it (ADR-0112).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::Value;
use support::http::Api;
use support::{ASSIGNED, EV_ASSIGNED, Fx, Payload, SUGGESTED, draft, principal, user};
use uuid::Uuid;
use wrapt_core::principal::{PrincipalKind, ProjectSet};

async fn project_of(fx: &Fx, n: u128) -> Vec<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT project_id FROM shell.inbox_item WHERE recipient_id = $1 ORDER BY created_at, id",
    )
    .bind(user(n).as_uuid())
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn an_event_in_a_project_makes_an_item_in_that_project() {
    let fx = Fx::new().await;
    let project = fx.projects.add("halcyon", "Halcyon");
    let subject = fx.entity("T-205").await;
    fx.emit_in_project(
        EV_ASSIGNED,
        &subject,
        &Payload::to(&[user(2)], "Assigned"),
        project,
    )
    .await;
    fx.drain().await;
    assert_eq!(project_of(&fx, 2).await, vec![Some(project)]);
}

#[tokio::test]
async fn an_event_without_a_project_makes_an_item_without_one() {
    let fx = Fx::new().await;
    let subject = fx.entity("T-206").await;
    fx.emit(EV_ASSIGNED, &subject, &Payload::to(&[user(2)], "Assigned"))
        .await;
    fx.drain().await;
    assert_eq!(project_of(&fx, 2).await, vec![None]);
}

#[tokio::test]
async fn raise_takes_an_explicit_project_and_defaults_to_none() {
    let fx = Fx::new().await;
    let project = fx.projects.add("halcyon", "Halcyon");
    let svc = wrapt_shell::inbox_service(fx.deps.clone());
    let mut with = draft(SUGGESTED, &[user(2)], None, "With a project");
    with.project_id = Some(project);
    svc.raise(&fx.system_ctx(), with).await.unwrap();
    svc.raise(
        &fx.system_ctx(),
        draft(SUGGESTED, &[user(2)], None, "Without"),
    )
    .await
    .unwrap();
    assert_eq!(project_of(&fx, 2).await, vec![Some(project), None]);
}

#[tokio::test]
async fn the_dto_names_the_project_to_members_only() {
    let fx = Fx::new().await;
    let a = fx.projects.add("halcyon", "Halcyon");
    let b = fx.projects.add("borealis", "Borealis");
    let svc = wrapt_shell::inbox_service(fx.deps.clone());
    let mut in_a = draft(ASSIGNED, &[user(2)], None, "In Halcyon");
    in_a.project_id = Some(a);
    svc.raise(&fx.system_ctx(), in_a).await.unwrap();
    svc.raise(
        &fx.system_ctx(),
        draft(SUGGESTED, &[user(2)], None, "No project"),
    )
    .await
    .unwrap();

    let as_pat = |projects: ProjectSet| {
        let mut p = principal(2).with_projects(projects);
        p.kind = PrincipalKind::Pat;
        p
    };
    let api = Api::with_principals(
        fx.deps.clone(),
        fx.clock.clone(),
        vec![
            ("member", as_pat(ProjectSet::list([a]))),
            ("outsider", as_pat(ProjectSet::list([b]))),
            ("admin", as_pat(ProjectSet::All)),
            ("off", as_pat(ProjectSet::Unscoped)),
        ],
    );
    let project_of_item = |body: &Value, title: &str| -> Option<Value> {
        body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["title"] == title)
            .unwrap()
            .get("project")
            .cloned()
    };
    // an outsider's list has no such item at all (see the visibility test below)
    let want = serde_json::json!({"id": a, "slug": "halcyon", "name": "Halcyon"});
    for token in ["member", "admin", "off"] {
        let r = api.list(token, "").await;
        assert_eq!(r.status, 200, "{token}");
        assert_eq!(project_of_item(&r.body, "In Halcyon"), Some(want.clone()));
        assert_eq!(project_of_item(&r.body, "No project"), None);
    }
    let r = api.list("outsider", "").await;
    assert_eq!(r.status, 200);
    assert_eq!(support::http::titles(&r), ["No project"]);
    assert!(!r.body.to_string().contains("alcyon"), "{}", r.body);
}

/// An item assigned to project A must not leave the server for a recipient who does not reach A:
/// not its title and body in the list, not in the counts, and no action reaches it (ADR-0112).
#[tokio::test]
async fn an_item_of_a_project_the_recipient_does_not_reach_is_invisible() {
    let fx = Fx::new().await;
    let a = fx.projects.add("halcyon", "Halcyon");
    let b = fx.projects.add("borealis", "Borealis");
    let svc = wrapt_shell::inbox_service(fx.deps.clone());
    let mut in_a = draft(ASSIGNED, &[user(2)], None, "In Halcyon");
    in_a.project_id = Some(a);
    svc.raise(&fx.system_ctx(), in_a).await.unwrap();
    svc.raise(
        &fx.system_ctx(),
        draft(SUGGESTED, &[user(2)], None, "Personal"),
    )
    .await
    .unwrap();
    let in_a_id: Uuid = sqlx::query_scalar("SELECT id FROM shell.inbox_item WHERE project_id = $1")
        .bind(a)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();

    let as_pat = |projects: ProjectSet| {
        let mut p = principal(2).with_projects(projects);
        p.kind = PrincipalKind::Pat;
        p
    };
    let api = Api::with_principals(
        fx.deps.clone(),
        fx.clock.clone(),
        vec![
            ("member", as_pat(ProjectSet::list([a]))),
            // a token narrowed to B, and a recipient removed from every project
            ("narrowed", as_pat(ProjectSet::list([b]))),
            ("removed", as_pat(ProjectSet::list([]))),
            ("admin", as_pat(ProjectSet::All)),
            ("off", as_pat(ProjectSet::Unscoped)),
        ],
    );
    for token in ["member", "admin", "off"] {
        let r = api.list(token, "").await;
        let mut titles = support::http::titles(&r);
        titles.sort();
        assert_eq!(titles, ["In Halcyon", "Personal"], "{token}");
        assert_eq!(api.counts(token).await.body["all"], 2, "{token}");
    }
    for token in ["narrowed", "removed"] {
        let r = api.list(token, "").await;
        assert_eq!(r.status, 200, "{token}");
        assert_eq!(support::http::titles(&r), ["Personal"], "{token}");
        assert!(
            !r.body.to_string().contains("Halcyon"),
            "{token}: {}",
            r.body
        );
        assert_eq!(api.counts(token).await.body["all"], 1, "{token}");
        let done = api.act(token, &in_a_id.to_string(), "done", None).await;
        assert_eq!(done.status, 404, "{token}: {}", done.body);
    }
    let state: String = sqlx::query_scalar("SELECT state FROM shell.inbox_item WHERE id = $1")
        .bind(in_a_id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "open", "the refused action changed nothing");
}

#[tokio::test]
async fn the_backfill_copies_the_subjects_project_and_is_idempotent_and_resumable() {
    let fx = Fx::new().await;
    // graph.entity.project_id references the registry, whose Default project always exists
    let p = wrapt_projects_api::DEFAULT_PROJECT_ID;
    let in_p = fx.entity("T-1").await;
    let lone = fx.entity("T-2").await;
    sqlx::query("UPDATE graph.entity SET project_id = $2 WHERE id = $1")
        .bind(in_p.id)
        .bind(p)
        .execute(fx.test.admin())
        .await
        .unwrap();
    // legacy rows: raised without a project, about a subject that has one and one that has none
    support::raise_for(&fx, 2, SUGGESTED, Some(&in_p), "legacy in project").await;
    support::raise_for(&fx, 2, SUGGESTED, Some(&lone), "legacy no project").await;
    support::raise_for(&fx, 2, SUGGESTED, None, "no subject").await;
    assert_eq!(project_of(&fx, 2).await, vec![None, None, None]);

    let job = wrapt_shell::InboxProjectBackfill::new(fx.deps.db.clone(), fx.deps.graph.clone());
    let cx = fx.system_ctx();
    assert_eq!(job.remaining(&cx).await.unwrap(), 1, "one assignable row");
    // resumable: a batch after the last subject finds nothing
    let max = in_p.id.max(lone.id);
    assert_eq!(job.backfill_batch(&cx, Some(max)).await.unwrap().last, None);
    let (written, resume) = job.backfill(&cx, None, || false).await.unwrap();
    assert_eq!((written, resume), (1, None));
    assert_eq!(
        project_of(&fx, 2).await,
        vec![Some(p), None, None],
        "only the item whose subject has a project"
    );
    assert_eq!(job.remaining(&cx).await.unwrap(), 0);
    let (again, _) = job.backfill(&cx, None, || false).await.unwrap();
    assert_eq!(again, 0, "a rerun writes nothing");
    // an early stop reports where to resume
    let (_, resume) = job.backfill(&cx, None, || true).await.unwrap();
    assert_eq!(
        resume, None,
        "cancelled before the first batch: still the start"
    );
}
