//! Contract test (plan D1): the integrations crate's payload types, serialized, parse with
//! Tasks' own minimal structs. A rename or removal upstream fails here.
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::events::{
    BranchAction, GithubBranchSyncedV1, GithubPullRequestSyncedV1, GithubRepository, Origin,
    PullRequestState,
};
use wrapt_tasks::github::payload::{BranchItem, Origin as TasksOrigin, PullRequestItem, PullState};

fn repository() -> GithubRepository {
    GithubRepository {
        id: 4242,
        full_name: "acme-example/app".into(),
        default_branch: "main".into(),
        private: false,
    }
}

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

#[test]
fn a_pull_request_item_parses_with_tasks_structs() {
    let upstream = GithubPullRequestSyncedV1 {
        connection_id: Uuid::now_v7(),
        installation_id: 4001,
        repository: repository(),
        number: 418,
        url: "https://github.example/acme-example/app/pull/418".into(),
        title: "T-1 Add widget".into(),
        body: "Fixes T-2".into(),
        body_truncated: false,
        state: PullRequestState::Closed,
        draft: false,
        merged: true,
        merged_at: Some(at("2026-10-27T10:30:00Z")),
        closed_at: Some(at("2026-10-27T10:30:00Z")),
        head_ref: "maya/widget".into(),
        head_sha: "abc".into(),
        head_repo: None,
        base_ref: "main".into(),
        author_login: "maya-example".into(),
        updated_at: at("2026-10-27T10:30:00Z"),
        action: Some("closed".into()),
        origin: Origin::Reconcile,
        delivery_id: Some("delivery-1".into()),
        sender_login: Some("mo-example".into()),
    };
    let item: PullRequestItem =
        serde_json::from_value(serde_json::to_value(&upstream).unwrap()).unwrap();
    assert_eq!(item.repository.id, 4242);
    assert_eq!(item.repository.full_name, "acme-example/app");
    assert_eq!(item.repository.default_branch, "main");
    assert_eq!(item.number, 418);
    assert_eq!(item.url, upstream.url);
    assert_eq!(item.title, upstream.title);
    assert_eq!(item.body, upstream.body);
    assert_eq!(item.state, PullState::Closed);
    assert!(item.merged && !item.draft);
    assert_eq!(item.merged_at, upstream.merged_at);
    assert_eq!(item.head_ref, "maya/widget");
    assert_eq!(item.base_ref, "main");
    assert_eq!(item.author_login.as_deref(), Some("maya-example"));
    assert_eq!(item.updated_at, upstream.updated_at);
    assert_eq!(item.action.as_deref(), Some("closed"));
    assert_eq!(item.origin, TasksOrigin::Reconcile);
    assert_eq!(item.delivery_id.as_deref(), Some("delivery-1"));
    assert_eq!(item.sender_login.as_deref(), Some("mo-example"));
}

#[test]
fn a_branch_item_parses_with_tasks_structs() {
    let upstream = GithubBranchSyncedV1 {
        connection_id: Uuid::now_v7(),
        installation_id: 4001,
        repository: repository(),
        branch: "maya/t-1-widget".into(),
        exists: false,
        head_sha: None,
        action: Some(BranchAction::Deleted),
        origin: Origin::Webhook,
        delivery_id: None,
        sender_login: Some("maya-example".into()),
    };
    let item: BranchItem =
        serde_json::from_value(serde_json::to_value(&upstream).unwrap()).unwrap();
    assert_eq!(item.repository.id, 4242);
    assert_eq!(item.branch, "maya/t-1-widget");
    assert!(!item.exists);
    assert_eq!(item.action.as_deref(), Some("deleted"));
    assert_eq!(item.origin, TasksOrigin::Webhook);
    assert_eq!(item.sender_login.as_deref(), Some("maya-example"));
}

#[test]
fn unknown_fields_are_ignored() {
    let mut value = serde_json::json!({
        "repository": {"id": 1, "full_name": "acme-example/app", "default_branch": "main", "future": 1},
        "branch": "b", "exists": true, "origin": "backfill", "something_new": [1, 2]
    });
    assert!(serde_json::from_value::<BranchItem>(value.clone()).is_ok());
    value["origin"] = serde_json::json!("not_an_origin");
    let item: BranchItem = serde_json::from_value(value).unwrap();
    assert_eq!(item.origin, TasksOrigin::Other);
}
