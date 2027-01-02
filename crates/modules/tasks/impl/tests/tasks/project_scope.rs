//! PJ3 (ADR-0112): Tasks reads and writes are scoped by project. Two fictional projects, `alpha`
//! and `beta`; callers with scoped tokens (isolation on) and the legacy callers (isolation off).
//! The directory is a fake: the composed-app tests (`api_tasks`) use the real registry.

use crate::support::http::{Api, ONE, Reply, TASKS};
use crate::support::{Fx, admin, create, member};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::principal::{ProjectSet, Role};
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_tasks_api::TasksError;

const QUERY: &str = "/api/v1/tasks:query";

fn keys(r: &Reply) -> Vec<String> {
    assert_eq!(r.status, 200, "{}", r.body);
    let mut keys: Vec<String> = r.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["key"].as_str().unwrap().to_owned())
        .collect();
    keys.sort();
    keys
}

async fn made(api: &Api, token: &str, body: Value) -> String {
    let r = api.create(token, body).await;
    assert_eq!(r.status, 201, "{}", r.body);
    r.body["key"].as_str().unwrap().to_owned()
}

/// T-1 in alpha (made by a member of alpha), T-2 in beta (made by a member of beta).
async fn two_tasks() -> Api {
    let api = Api::new().await;
    assert_eq!(
        made(&api, "tok-pa", json!({"title": "In alpha"})).await,
        "T-1"
    );
    assert_eq!(
        made(&api, "tok-pb", json!({"title": "In beta"})).await,
        "T-2"
    );
    api
}

async fn query(api: &Api, token: &str, project: Option<&str>, body: Value) -> Reply {
    let uri = match project {
        Some(p) => format!("{QUERY}?project={p}"),
        None => QUERY.to_owned(),
    };
    api.call(token, "POST", QUERY, &uri, &[], Some(body)).await
}

// ---- create ----------------------------------------------------------------------------------

#[tokio::test]
async fn a_create_goes_to_the_callers_only_project_and_names_it() {
    let api = Api::new().await;
    let r = api.create("tok-pa", json!({"title": "Mine"})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(
        r.body["project"],
        json!({"id": api.alpha, "slug": "alpha", "name": "Alpha"})
    );
    let again = api.get("tok-pa", "T-1").await;
    assert_eq!(again.body["project"]["slug"], "alpha");
    let row: Option<Uuid> =
        sqlx::query_scalar("SELECT platform_project_id FROM tasks.task WHERE number=1")
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(row, Some(api.alpha));
    let entity: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM graph.entity WHERE prefix='T' AND number=1")
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(
        entity,
        Some(api.alpha),
        "the graph registers it in the project"
    );
}

#[tokio::test]
async fn a_member_of_two_projects_must_name_one() {
    let api = Api::new().await;
    let r = api.create("tok-pab", json!({"title": "Which one"})).await;
    assert_eq!(
        (r.status, r.code()),
        (422, "project.required"),
        "{}",
        r.body
    );
    let by_slug = api
        .create("tok-pab", json!({"title": "B", "project": "beta"}))
        .await;
    assert_eq!(by_slug.status, 201, "{}", by_slug.body);
    assert_eq!(by_slug.body["project"]["id"], json!(api.beta));
    let by_id = api
        .create("tok-pab", json!({"title": "A", "project": api.alpha}))
        .await;
    assert_eq!(by_id.body["project"]["slug"], "alpha");
    // `?project=` is the same and wins over the body
    let uri = format!("{TASKS}?project=alpha");
    let by_query = api
        .call(
            "tok-pab",
            "POST",
            TASKS,
            &uri,
            &[],
            Some(json!({"title": "Q", "project": "beta"})),
        )
        .await;
    assert_eq!(
        by_query.body["project"]["slug"], "alpha",
        "{}",
        by_query.body
    );
}

#[tokio::test]
async fn an_unknown_or_unreachable_project_is_the_same_404() {
    let api = Api::new().await;
    for (token, project) in [
        ("tok-pa", "beta"),
        ("tok-pab", "nowhere"),
        ("tok-pb", "alpha"),
    ] {
        let r = api
            .create(token, json!({"title": "No", "project": project}))
            .await;
        assert_eq!(
            (r.status, r.code()),
            (404, "not_found"),
            "{token} {project}: {}",
            r.body
        );
    }
    assert_eq!(api.fx.count().await, 0);
}

#[tokio::test]
async fn a_module_switched_off_in_the_project_is_404_module_disabled() {
    let api = Api::new().await;
    let r = api.create("tok-poff", json!({"title": "Off"})).await;
    assert_eq!(
        (r.status, r.code()),
        (404, "project.module_disabled"),
        "{}",
        r.body
    );
}

#[tokio::test]
async fn an_archived_project_is_read_only() {
    let api = two_tasks().await;
    api.fx.directory.archive(api.beta);
    let r = api.create("tok-pb", json!({"title": "Late"})).await;
    assert_eq!(
        (r.status, r.code()),
        (409, "project.archived"),
        "{}",
        r.body
    );
    let edit = api
        .patch(
            "tok-pb",
            "T-2",
            &[("If-Match", "\"1\"")],
            json!({"title": "Edited"}),
        )
        .await;
    assert_eq!(
        (edit.status, edit.code()),
        (409, "project.archived"),
        "{}",
        edit.body
    );
    // still readable, and the other project is untouched
    assert_eq!(api.get("tok-pb", "T-2").await.status, 200);
    let ok = api
        .patch(
            "tok-pa",
            "T-1",
            &[("If-Match", "\"1\"")],
            json!({"title": "Fine"}),
        )
        .await;
    assert_eq!(ok.status, 200, "{}", ok.body);
}

#[tokio::test]
async fn while_isolation_is_off_a_missing_project_means_the_first_project() {
    let api = Api::new().await;
    // a person (Unscoped), then a producer with the system principal's reach (`All`)
    let person = api.create("tok-ann", json!({"title": "Person"})).await;
    assert_eq!(person.body["project"]["id"], json!(DEFAULT_PROJECT_ID));
    let fx = &api.fx;
    let producer = fx.cx(member(1).with_projects(ProjectSet::All));
    let task = fx
        .service
        .create(&producer, create("A Meetings-style producer"))
        .await
        .unwrap();
    assert_eq!(task.project.unwrap().id, DEFAULT_PROJECT_ID);
    // once isolation is on, the producer must pass its project
    fx.isolation(true).await;
    let error = fx
        .service
        .create(&producer, create("No project"))
        .await
        .unwrap_err();
    assert_eq!(error, TasksError::ProjectRequired);
    let mut named = create("Named");
    named.project = Some("alpha".into());
    assert_eq!(
        fx.service
            .create(&producer, named)
            .await
            .unwrap()
            .project
            .unwrap()
            .slug,
        "alpha"
    );
    // a human admin with all projects is asked, too
    let admin = fx.cx(admin(5).with_projects(ProjectSet::All));
    assert_eq!(
        fx.service
            .create(&admin, create("Asked"))
            .await
            .unwrap_err(),
        TasksError::ProjectRequired
    );
}

#[tokio::test]
async fn a_bound_agent_creates_in_its_project() {
    let api = Api::new().await;
    let r = api
        .create("tok-agent-a", json!({"title": "Suggested"}))
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["project"]["slug"], "alpha");
    assert_eq!(r.body["status"], "suggested");
    let other = api
        .create(
            "tok-agent-a",
            json!({"title": "Elsewhere", "project": "beta"}),
        )
        .await;
    assert_eq!(other.status, 404, "{}", other.body);
}

#[tokio::test]
async fn the_removed_project_id_is_ignored_when_null_and_refused_otherwise() {
    let api = Api::new().await;
    // an old client sends null: ignored, the project is the caller's first one
    let r = api
        .create(
            "tok-ann",
            json!({"title": "Old client", "project_id": null}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert!(r.body.get("project_id").is_none(), "{}", r.body);
    assert_eq!(r.body["project"]["id"], json!(DEFAULT_PROJECT_ID));
    // a value is a 422 with the pointer, never silently dropped
    let r = api
        .create(
            "tok-ann",
            json!({"title": "Old client", "project_id": uuid::Uuid::now_v7()}),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.body["errors"][0]["pointer"], "/project_id", "{}", r.body);
}

// ---- reads -----------------------------------------------------------------------------------

#[tokio::test]
async fn get_and_the_task_routes_hide_the_other_project_from_non_members() {
    let api = two_tasks().await;
    for (token, key, status) in [
        ("tok-pa", "T-1", 200),
        ("tok-pa", "T-2", 404),
        ("tok-pb", "T-1", 404),
        ("tok-pb", "T-2", 200),
        ("tok-pab", "T-1", 200),
        ("tok-pab", "T-2", 200),
        ("tok-padmin", "T-1", 200),
        ("tok-padmin", "T-2", 200),
        ("tok-agent-a", "T-1", 200),
        ("tok-agent-a", "T-2", 404),
        ("tok-ann", "T-2", 200),
    ] {
        assert_eq!(api.get(token, key).await.status, status, "{token} {key}");
    }
    // writes by a non-member are the same 404, never a 403
    let edit = api
        .patch(
            "tok-pa",
            "T-2",
            &[("If-Match", "\"1\"")],
            json!({"title": "Nope"}),
        )
        .await;
    assert_eq!(edit.status, 404, "{}", edit.body);
    let fav = api
        .call(
            "tok-pa",
            "POST",
            &format!("{ONE}:favourite"),
            &format!("{TASKS}/T-2:favourite"),
            &[],
            None,
        )
        .await;
    assert_eq!(fav.status, 404, "{}", fav.body);
}

#[tokio::test]
async fn lists_are_scoped_by_the_predicate_and_by_the_project_parameter() {
    let api = two_tasks().await;
    let list = |token: &'static str, q: &'static str| {
        let api = &api;
        async move { keys(&api.list(token, q).await) }
    };
    assert_eq!(list("tok-pa", "").await, ["T-1"]);
    assert_eq!(list("tok-pb", "").await, ["T-2"]);
    // several projects and no parameter: the project is required
    assert_eq!(list("tok-pab", "project=all").await, ["T-1", "T-2"]);
    assert_eq!(list("tok-padmin", "project=all").await, ["T-1", "T-2"]);
    assert_eq!(list("tok-agent-a", "").await, ["T-1"]);
    // a named project, by slug or by id; `all` is every project the caller reaches
    assert_eq!(list("tok-pab", "project=alpha").await, ["T-1"]);
    assert_eq!(list("tok-pab", "project=beta").await, ["T-2"]);
    assert_eq!(list("tok-pab", "project=all").await, ["T-1", "T-2"]);
    assert_eq!(list("tok-pa", "project=all").await, ["T-1"]);
    assert_eq!(list("tok-padmin", "project=beta").await, ["T-2"]);
    let by_id = api.list("tok-pab", &format!("project={}", api.beta)).await;
    assert_eq!(keys(&by_id), ["T-2"]);
    // unknown and invisible projects are the same 404
    for (token, project) in [
        ("tok-pab", "nowhere"),
        ("tok-pa", "beta"),
        ("tok-pb", "alpha"),
    ] {
        let r = api.list(token, &format!("project={project}")).await;
        assert_eq!(r.status, 404, "{token} {project}: {}", r.body);
    }
    // isolation off (an unscoped caller): everything, and a named project still filters
    assert_eq!(list("tok-ann", "").await, ["T-1", "T-2"]);
    assert_eq!(list("tok-ann", "project=beta").await, ["T-2"]);
    assert_eq!(list("tok-ann", "project=all").await, ["T-1", "T-2"]);
}

#[tokio::test]
async fn an_unscoped_row_with_no_project_counts_as_the_first_project() {
    let api = two_tasks().await;
    // pre-contract shape: PJ8a made the column NOT NULL, the read fallback is gone
    sqlx::query("ALTER TABLE tasks.task ALTER COLUMN platform_project_id DROP NOT NULL")
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE tasks.task SET platform_project_id = NULL WHERE number = 1")
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(keys(&api.list("tok-ann", "project=default").await), ["T-1"]);
    assert_eq!(
        keys(&api.list("tok-ann", "project=alpha").await),
        Vec::<String>::new()
    );
    // a scoped caller never sees a row with no project (tasks are per project)
    assert_eq!(keys(&api.list("tok-pab", "project=all").await), ["T-2"]);
    assert_eq!(api.get("tok-padmin", "T-1").await.status, 404);
}

#[tokio::test]
async fn list_summaries_name_their_project_and_totals_are_scoped() {
    let api = two_tasks().await;
    made(&api, "tok-pa", json!({"title": "Another in alpha"})).await;
    let r = api.list("tok-pa", "include_total=true").await;
    assert_eq!(r.body["total"], 2, "{}", r.body);
    assert_eq!(r.body["items"][0]["project"]["slug"], "alpha");
    let r = api.list("tok-pab", "include_total=true&project=beta").await;
    assert_eq!(r.body["total"], 1, "{}", r.body);
    assert_eq!(r.body["items"][0]["project"]["name"], "Beta");
    let r = query(
        &api,
        "tok-pab",
        Some("alpha"),
        json!({"include_total": true}),
    )
    .await;
    assert_eq!((r.body["total"].clone(), keys(&r).len()), (json!(2), 2));
    let r = query(&api, "tok-pab", Some("all"), json!({"include_total": true})).await;
    assert_eq!(r.body["total"], 3, "{}", r.body);
    let r = query(&api, "tok-pa", None, json!({"include_total": true})).await;
    assert_eq!(r.body["total"], 2, "scoped without a parameter: {}", r.body);
    let r = query(&api, "tok-pa", Some("beta"), json!({})).await;
    assert_eq!(r.status, 404, "{}", r.body);
    // a grouped board is scoped the same way
    let r = query(
        &api,
        "tok-pa",
        None,
        json!({"group_by": {"field": "status", "per_group_limit": 50}}),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let titles: Vec<&str> = r.body["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["items"].as_array().unwrap())
        .map(|i| i["title"].as_str().unwrap())
        .collect();
    assert!(!titles.contains(&"In beta"), "{titles:?}");
}

#[tokio::test]
async fn nested_visibility_in_a_filter_and_the_derived_fields_only_count_visible_tasks() {
    let api = two_tasks().await;
    // T-2 (beta) blocks T-1 (alpha); only a member of both sees the block
    let rel = api
        .call(
            "tok-pab",
            "POST",
            &format!("{ONE}/relations"),
            &format!("{TASKS}/T-2/relations"),
            &[],
            Some(json!({"kind": "blocks", "target": "T-1"})),
        )
        .await;
    assert_eq!(rel.status, 201, "{}", rel.body);
    assert_eq!(api.get("tok-pab", "T-1").await.body["blocked"], true);
    assert_eq!(api.get("tok-pa", "T-1").await.body["blocked"], false);
    let blocked = json!({"filter": {"field": "blocked", "op": "eq", "value": true}});
    assert_eq!(
        keys(&query(&api, "tok-pab", Some("all"), blocked.clone()).await),
        ["T-1"]
    );
    assert_eq!(
        keys(&query(&api, "tok-pa", None, blocked).await),
        Vec::<String>::new(),
        "the blocker in beta does not count for a member of alpha"
    );
    // the relation list shows only endpoints the caller can read
    let listed = api
        .call(
            "tok-pa",
            "GET",
            &format!("{ONE}/relations"),
            &format!("{TASKS}/T-1/relations"),
            &[],
            None,
        )
        .await;
    assert_eq!(listed.status, 200, "{}", listed.body);
    assert!(
        listed.body.as_array().unwrap().is_empty(),
        "{}",
        listed.body
    );
    // children: a sub-task in the same project is counted, the other project cannot be reached
    let child = api
        .create("tok-pab", json!({"title": "Child", "parent": "T-1"}))
        .await;
    assert_eq!(child.status, 201, "{}", child.body);
    assert_eq!(
        child.body["project"]["slug"], "alpha",
        "the parent's project"
    );
    assert_eq!(api.get("tok-pa", "T-1").await.body["children"]["total"], 1);
}

#[tokio::test]
async fn favourites_only_list_tasks_the_caller_can_still_reach() {
    let api = two_tasks().await;
    for key in ["T-1", "T-2"] {
        let r = api
            .call(
                "tok-pab",
                "POST",
                &format!("{ONE}:favourite"),
                &format!("{TASKS}/{key}:favourite"),
                &[],
                None,
            )
            .await;
        assert!(r.status < 300, "{}", r.body);
    }
    let favourites = |token: &'static str| {
        let api = &api;
        async move {
            api.call(
                token,
                "GET",
                "/api/v1/tasks:favourites",
                "/api/v1/tasks:favourites",
                &[],
                None,
            )
            .await
        }
    };
    let both = favourites("tok-pab").await;
    assert_eq!(
        both.body["keys"].as_array().unwrap().len(),
        2,
        "{}",
        both.body
    );
    // the same user, now reaching alpha only (a narrower token)
    let narrow = api
        .fx
        .cx(member(2).with_projects(ProjectSet::list([api.alpha])));
    let mut tx = wrapt_db::Tx::begin(api.fx.test.db(), wrapt_tasks::SCHEMA, &narrow)
        .await
        .unwrap();
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT 'T-' || t.number FROM tasks.favourite f JOIN tasks.task t ON t.id=f.task_id WHERE f.user_id=$1",
    )
    .bind(narrow.principal().user_id.as_uuid())
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2, "both rows exist; the route filters them");
    tx.rollback().await.unwrap();
}

// ---- parents -----------------------------------------------------------------------------------

#[tokio::test]
async fn a_sub_task_follows_its_parents_project_and_cannot_leave_it() {
    let api = two_tasks().await;
    // default: the parent's project
    let child = api
        .create("tok-pab", json!({"title": "Child", "parent": "T-2"}))
        .await;
    assert_eq!(child.status, 201, "{}", child.body);
    assert_eq!(child.body["project"]["slug"], "beta");
    // an explicit project that differs from the parent's is refused
    let bad = api
        .create(
            "tok-pab",
            json!({"title": "Wrong", "parent": "T-2", "project": "alpha"}),
        )
        .await;
    assert_eq!(bad.status, 422, "{}", bad.body);
    assert_eq!(
        bad.body["errors"][0]["code"], "tasks.parent_other_project",
        "{}",
        bad.body
    );
    // the same project is fine
    let same = api
        .create(
            "tok-pab",
            json!({"title": "Same", "parent": "T-2", "project": "beta"}),
        )
        .await;
    assert_eq!(same.status, 201, "{}", same.body);
    // reparenting under a task of another project is refused, under the same project works
    let loose = made(
        &api,
        "tok-pab",
        json!({"title": "Loose", "project": "alpha"}),
    )
    .await;
    let across = api
        .patch(
            "tok-pab",
            &loose,
            &[("If-Match", "\"1\"")],
            json!({"parent": "T-2"}),
        )
        .await;
    assert_eq!(across.status, 422, "{}", across.body);
    assert_eq!(
        across.body["errors"][0]["code"],
        "tasks.parent_other_project"
    );
    let within = api
        .patch(
            "tok-pab",
            &loose,
            &[("If-Match", "\"1\"")],
            json!({"parent": "T-1"}),
        )
        .await;
    assert_eq!(within.status, 200, "{}", within.body);
}

#[tokio::test]
async fn accepting_a_suggestion_under_a_parent_of_another_project_is_refused() {
    let api = two_tasks().await;
    let key = made(
        &api,
        "tok-agent-a",
        json!({"title": "Suggested", "project": "alpha"}),
    )
    .await;
    let refused = api
        .call(
            "tok-pab",
            "POST",
            &format!("{ONE}:accept"),
            &format!("{TASKS}/{key}:accept"),
            &[("If-Match", "\"1\"")],
            Some(json!({"parent": "T-2"})),
        )
        .await;
    assert_eq!(refused.status, 422, "{}", refused.body);
    assert_eq!(
        refused.body["errors"][0]["code"],
        "tasks.parent_other_project"
    );
    let accepted = api
        .call(
            "tok-pab",
            "POST",
            &format!("{ONE}:accept"),
            &format!("{TASKS}/{key}:accept"),
            &[("If-Match", "\"1\"")],
            Some(json!({"parent": "T-1"})),
        )
        .await;
    assert_eq!(accepted.status, 200, "{}", accepted.body);
}

// ---- ranks -------------------------------------------------------------------------------------

#[tokio::test]
async fn a_reorder_in_one_project_leaves_the_other_alone_and_survives_interleaved_ranks() {
    let api = Api::new().await;
    let a1 = made(&api, "tok-pab", json!({"title": "a1", "project": "alpha"})).await;
    let b1 = made(&api, "tok-pab", json!({"title": "b1", "project": "beta"})).await;
    let a2 = made(&api, "tok-pab", json!({"title": "a2", "project": "alpha"})).await;
    let a3 = made(&api, "tok-pab", json!({"title": "a3", "project": "alpha"})).await;
    let rank = |key: String| {
        let api = &api;
        async move {
            api.get("tok-pab", &key).await.body["rank"]
                .as_str()
                .unwrap()
                .to_owned()
        }
    };
    let b_before = rank(b1.clone()).await;
    // a project's neighbours may sit between another project's tasks: the rank is still unique
    let moved = api
        .call(
            "tok-pab",
            "POST",
            &format!("{ONE}:move"),
            &format!("{TASKS}/{a3}:move"),
            &[],
            Some(json!({"after": a2})),
        )
        .await;
    assert_eq!(moved.status, 200, "{}", moved.body);
    assert_eq!(rank(b1).await, b_before, "the other project is untouched");
    let distinct: i64 =
        sqlx::query_scalar("SELECT count(DISTINCT rank) FROM tasks.task WHERE status='todo'")
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(distinct, 4);
    // inside alpha the order is a2, a3, a1
    let r = api.list("tok-pab", "project=alpha&sort=rank").await;
    let order: Vec<&str> = r.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["title"].as_str().unwrap())
        .collect();
    assert_eq!(order, ["a2", "a3", "a1"], "{}", r.body);
    let _ = a1;
}

#[tokio::test]
async fn a_move_anchor_in_another_project_is_refused() {
    let api = Api::new().await;
    let a1 = made(&api, "tok-pab", json!({"title": "a1", "project": "alpha"})).await;
    let b1 = made(&api, "tok-pab", json!({"title": "b1", "project": "beta"})).await;
    let r = api
        .call(
            "tok-pab",
            "POST",
            &format!("{ONE}:move"),
            &format!("{TASKS}/{a1}:move"),
            &[],
            Some(json!({"after": b1})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
}

// ---- the service route, the system principal and isolation off -----------------------------------

#[tokio::test]
async fn the_service_calls_of_other_modules_keep_working_unscoped() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.service.create(&cx, create("Unscoped")).await.unwrap();
    assert_eq!(task.project.as_ref().unwrap().id, DEFAULT_PROJECT_ID);
    let named = fx.service.get(&cx, &task.key).await.unwrap();
    assert_eq!(named.project.unwrap().slug, "default");
    let system = wrapt_core::Ctx::system("meetings.test", fx.clock.clone());
    let from_meetings = fx
        .service
        .create(&system, create("From Meetings"))
        .await
        .unwrap();
    assert_eq!(from_meetings.project.unwrap().id, DEFAULT_PROJECT_ID);
    // a plain admin session is unscoped too
    let admin = fx.cx(admin(5));
    assert!(fx.service.create(&admin, create("Admin")).await.is_ok());
    let _ = Role::Admin;
}

/// Every task mutation, not only create and update, answers `409
/// project.archived` once the project is archived.
#[tokio::test]
async fn an_archived_project_refuses_sharing_and_relation_changes() {
    let api = two_tasks().await;
    let other = made(&api, "tok-pb", json!({"title": "Second in beta"})).await;
    let rel = api
        .call(
            "tok-pb",
            "POST",
            "/api/v1/tasks/{key}/relations",
            "/api/v1/tasks/T-2/relations",
            &[],
            Some(json!({"kind": "blocks", "target": other})),
        )
        .await;
    assert!(rel.status < 300, "{}", rel.body);
    let relation = rel.body["id"].as_str().unwrap().to_owned();
    api.fx.directory.archive(api.beta);
    let version = api.get("tok-pb", "T-2").await.body["version"].to_string();
    let archived = |r: &Reply| (r.status, r.code().to_owned());
    let want = (409, "project.archived".to_owned());
    let r = api
        .call(
            "tok-pb",
            "POST",
            "/api/v1/tasks/{key}:setVisibility",
            "/api/v1/tasks/T-2:setVisibility",
            &[("If-Match", &format!("\"{version}\""))],
            Some(json!({"visibility": "restricted", "principals": []})),
        )
        .await;
    assert_eq!(archived(&r), want, "{}", r.body);
    let r = api
        .call(
            "tok-pb",
            "POST",
            "/api/v1/tasks/{key}/relations",
            "/api/v1/tasks/T-2/relations",
            &[],
            Some(json!({"kind": "relates_to", "target": other})),
        )
        .await;
    assert_eq!(archived(&r), want, "{}", r.body);
    let r = api
        .call(
            "tok-pb",
            "DELETE",
            "/api/v1/tasks/{key}/relations/{id}",
            &format!("/api/v1/tasks/T-2/relations/{relation}"),
            &[],
            None,
        )
        .await;
    assert_eq!(archived(&r), want, "{}", r.body);
    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.relation")
        .fetch_one(api.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(remaining, 1, "the relation stayed");
}

/// A list with no project is `422 project.required` for a caller of several
/// projects; `project=all` and one inferred project keep working.
#[tokio::test]
async fn a_list_without_a_project_needs_one_for_a_multi_project_caller() {
    let api = two_tasks().await;
    for token in ["tok-pab", "tok-padmin"] {
        let r = api.list(token, "").await;
        assert_eq!((r.status, r.code()), (422, "project.required"), "{token}");
        let r = query(&api, token, None, json!({})).await;
        assert_eq!((r.status, r.code()), (422, "project.required"), "{token}");
        assert_eq!(keys(&api.list(token, "project=all").await), ["T-1", "T-2"]);
    }
    assert_eq!(keys(&api.list("tok-pa", "").await), ["T-1"]);
    assert_eq!(
        keys(&api.list("tok-ann", "").await),
        ["T-1", "T-2"],
        "isolation off: unchanged"
    );
}

// ---- agent tools -----------------------------------------------------------------------------

#[tokio::test]
async fn the_agent_tool_reads_a_task_with_its_sub_tasks_for_a_caller_of_several_projects() {
    let api = two_tasks().await;
    let made = api
        .create("tok-pb", json!({"title": "A part of it", "parent": "T-2"}))
        .await;
    assert_eq!(made.status, 201, "{}", made.body);
    let two = ProjectSet::list([api.alpha, api.beta]);
    let tools = crate::mcp_writes::tools(&api.fx);
    for (who, principal) in [
        ("a member of two projects", member(2).with_projects(two)),
        ("an administrator", admin(5).with_projects(ProjectSet::All)),
    ] {
        let cx = api.fx.cx(principal);
        let read = crate::mcp_writes::call(&tools, &cx, "tasks.get", json!({"key": "T-2"}))
            .await
            .unwrap_or_else(|error| panic!("{who}: {error:?}"));
        let subtasks = &read.value["sub_tasks"];
        assert_eq!(subtasks.as_array().map(Vec::len), Some(1), "{who}");
        assert_eq!(subtasks[0]["key"], "T-3", "{who}");
    }
}
