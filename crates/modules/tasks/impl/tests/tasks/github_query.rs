//! `has_pr` and `pr_state` (plan D12): ADR-0031 queries over the live pull-request links.
use crate::support::{
    github::G,
    http::Api as App,
    member,
    query::{keys, ok, query},
};
use serde_json::{Value, json};
use wrapt_tasks_api::{LinkOrigin, LinkPullRequest, Task};

const REPO: &str = "acme-example/app";

async fn task(app: &App, title: &str) -> Task {
    crate::support::query::create(app, json!({"title": title, "type": "dev"})).await
}

async fn link(app: &App, key: &str, number: u64, fixture: &str) -> wrapt_tasks_api::CodeLink {
    let mut item = G::item(fixture, &[], &json!({}));
    item["number"] = json!(number);
    app.fx.github.set(REPO, number, item);
    app.fx
        .service
        .link_pull_request(
            &app.fx.cx(member(1)),
            key,
            LinkPullRequest {
                repository: REPO.into(),
                number,
                closing: None,
                source: LinkOrigin::Api,
            },
            None,
        )
        .await
        .unwrap()
}

async fn find(app: &App, token: &str, field: &str, op: &str, value: Value) -> Vec<String> {
    let mut found = keys(
        &ok(
            app,
            token,
            json!({"filter": json!({"field": field, "op": op, "value": value}), "limit": 100}),
        )
        .await,
    );
    found.sort();
    found
}

fn sorted(tasks: &[&Task]) -> Vec<String> {
    let mut found: Vec<String> = tasks.iter().map(|t| t.key.clone()).collect();
    found.sort();
    found
}

struct World {
    app: App,
    none: Task,
    open: Task,
    merged_and_closed: Task,
    draft_and_open: Task,
}

async fn world() -> World {
    let app = App::new().await;
    let none = task(&app, "No pull request").await;
    let open = task(&app, "One open").await;
    let merged_and_closed = task(&app, "Merged and closed").await;
    let draft_and_open = task(&app, "Draft and open").await;
    link(&app, &open.key, 1, "pr_opened").await;
    link(&app, &merged_and_closed.key, 2, "pr_merged").await;
    link(&app, &merged_and_closed.key, 3, "pr_closed").await;
    link(&app, &draft_and_open.key, 4, "pr_opened_draft").await;
    link(&app, &draft_and_open.key, 5, "pr_opened").await;
    World {
        app,
        none,
        open,
        merged_and_closed,
        draft_and_open,
    }
}

#[tokio::test]
async fn has_pr_matches_tasks_with_a_live_pull_request() {
    let w = world().await;
    assert_eq!(
        find(&w.app, "tok-ann", "has_pr", "eq", json!(true)).await,
        sorted(&[&w.open, &w.merged_and_closed, &w.draft_and_open])
    );
    assert_eq!(
        find(&w.app, "tok-ann", "has_pr", "eq", json!(false)).await,
        sorted(&[&w.none])
    );
}

#[tokio::test]
async fn pr_state_is_a_set_of_the_states_of_the_tasks_pull_requests() {
    let w = world().await;
    assert_eq!(
        find(
            &w.app,
            "tok-ann",
            "pr_state",
            "contains_any",
            json!(["open"])
        )
        .await,
        sorted(&[&w.open, &w.draft_and_open])
    );
    assert_eq!(
        find(
            &w.app,
            "tok-ann",
            "pr_state",
            "contains_any",
            json!(["merged", "closed"])
        )
        .await,
        sorted(&[&w.merged_and_closed])
    );
    assert_eq!(
        find(
            &w.app,
            "tok-ann",
            "pr_state",
            "contains_any",
            json!(["draft"])
        )
        .await,
        sorted(&[&w.draft_and_open])
    );
    // "No open pull request" includes the tasks that have none.
    assert_eq!(
        find(
            &w.app,
            "tok-ann",
            "pr_state",
            "contains_none",
            json!(["open"])
        )
        .await,
        sorted(&[&w.none, &w.merged_and_closed])
    );
    assert_eq!(
        find(&w.app, "tok-ann", "pr_state", "is_empty", Value::Null).await,
        sorted(&[&w.none])
    );
}

#[tokio::test]
async fn the_dsl_text_forms_resolve_to_the_same_tasks() {
    let w = world().await;
    for (q, expected) in [
        (
            "q=has_pr%3Atrue",
            sorted(&[&w.open, &w.merged_and_closed, &w.draft_and_open]),
        ),
        ("q=has_pr%3Afalse", sorted(&[&w.none])),
        ("q=pr_state%3Aopen", sorted(&[&w.open, &w.draft_and_open])),
        (
            "q=pr_state%3Amerged%2Cclosed",
            sorted(&[&w.merged_and_closed]),
        ),
        (
            "q=-pr_state%3Aopen",
            sorted(&[&w.none, &w.merged_and_closed]),
        ),
    ] {
        let r = w.app.list("tok-ann", q).await;
        assert_eq!(r.status, 200, "{q}: {}", r.body);
        let mut found = keys(&r.body);
        found.sort();
        assert_eq!(found, expected, "{q}");
    }
}

#[tokio::test]
async fn removed_links_and_branches_are_ignored() {
    let w = world().await;
    let only = link(&w.app, &w.none.key, 6, "pr_opened").await;
    assert_eq!(
        find(&w.app, "tok-ann", "has_pr", "eq", json!(false)).await,
        Vec::<String>::new()
    );
    w.app
        .fx
        .service
        .unlink_code(&w.app.fx.cx(member(1)), &w.none.key, only.id, None)
        .await
        .unwrap();
    assert_eq!(
        find(&w.app, "tok-ann", "has_pr", "eq", json!(false)).await,
        sorted(&[&w.none])
    );
    assert_eq!(
        find(&w.app, "tok-ann", "pr_state", "is_empty", Value::Null).await,
        sorted(&[&w.none])
    );
    // A tombstone of the only open pull request leaves the other open ones in place.
    assert_eq!(
        find(
            &w.app,
            "tok-ann",
            "pr_state",
            "contains_any",
            json!(["open"])
        )
        .await,
        sorted(&[&w.open, &w.draft_and_open])
    );
    // A branch link is not a pull request.
    sqlx::query("INSERT INTO tasks.code_link (id,task_id,repo_id,repo_full_name,kind,branch,url,state,closing,source,created_at,updated_at) VALUES ($1,$2,4242,$3,'branch','maya/branch-only','https://github.example/acme-example/app/tree/maya/branch-only','active',true,'branch_name',now(),now())")
        .bind(uuid::Uuid::now_v7())
        .bind(w.none.id.as_uuid())
        .bind(REPO)
        .execute(w.app.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        find(&w.app, "tok-ann", "has_pr", "eq", json!(false)).await,
        sorted(&[&w.none])
    );
}

#[tokio::test]
async fn a_private_task_the_caller_cannot_see_is_not_returned() {
    let w = world().await;
    let private = crate::support::query::create(
        &w.app,
        json!({"title": "Private with a pull request", "type": "dev", "visibility": "restricted"}),
    )
    .await;
    link(&w.app, &private.key, 7, "pr_opened").await;
    let ann = find(&w.app, "tok-ann", "has_pr", "eq", json!(true)).await;
    assert!(ann.contains(&private.key));
    let bob = query(
        &w.app,
        "tok-bob",
        json!({"filter": json!({"field": "has_pr", "op": "eq", "value": true}), "limit": 100}),
    )
    .await;
    assert_eq!(bob.status, 200, "{}", bob.body);
    let bob = keys(&bob.body);
    assert!(!bob.contains(&private.key), "{bob:?}");
    assert!(bob.contains(&w.open.key));
    let hidden = find(
        &w.app,
        "tok-bob",
        "pr_state",
        "contains_any",
        json!(["open"]),
    )
    .await;
    assert!(!hidden.contains(&private.key));
}
