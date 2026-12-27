//! Manual pull-request links (plan D10): the service, then REST. A stub `GithubApi` answers
//! with fixture-shaped pull requests.
use crate::support::{
    github::G,
    http::{Api, ONE, TASKS},
    member, user,
};
use serde_json::{Value, json};
use sqlx::Row;
use wrapt_core::Version;
use wrapt_tasks_api::{
    CodeLink, CodeLinkKind, CodeLinkSource, CodeLinkState, LinkOrigin, LinkPullRequest, TasksError,
};

const REPO: &str = "acme-example/app";

fn plain(name: &str, over: &Value) -> Value {
    let mut item = G::item(name, &[], &json!({"title": "Add widget"}));
    for (k, v) in over.as_object().cloned().unwrap_or_default() {
        item[k] = v;
    }
    item
}

fn req(number: u64, closing: Option<bool>) -> LinkPullRequest {
    LinkPullRequest {
        repository: REPO.into(),
        number,
        closing,
        source: LinkOrigin::Api,
    }
}

async fn link(g: &G, key: &str, number: u64) -> Result<CodeLink, TasksError> {
    g.fx.service
        .link_pull_request(&g.fx.cx(member(1)), key, req(number, None), None)
        .await
}

async fn latest(g: &G, kind: &str) -> sqlx::postgres::PgRow {
    g.fx.events(kind).await.pop().unwrap()
}

#[tokio::test]
async fn linking_an_open_pull_request_moves_the_task_to_in_review_as_the_caller() {
    let g = G::new().await;
    let t = g.task("Add widget").await;
    g.fx.github.set(REPO, 418, plain("pr_opened", &json!({})));
    let link = link(&g, &t.key, 418).await.unwrap();
    assert_eq!(link.kind, CodeLinkKind::Pr);
    assert_eq!(link.provider, "github");
    assert_eq!(link.repository.full_name, REPO);
    assert_eq!(link.repository.id, 4242);
    assert_eq!(link.number, Some(418));
    assert_eq!(link.branch.as_deref(), Some("maya/widget"));
    assert_eq!(link.state, CodeLinkState::Open);
    assert!(link.closing);
    assert_eq!(link.source, CodeLinkSource::Api);
    assert_eq!(link.title.as_deref(), Some("Add widget"));
    assert_eq!(link.author.login.as_deref(), Some("maya-example"));
    assert!(link.author.user.is_none());
    assert_eq!(link.base_ref.as_deref(), Some("main"));
    assert_eq!(g.status(&t.key).await, "in_review");
    let row = g.only_link(&t).await;
    assert!(row.explicit && row.closing);
    assert_eq!(row.source, "api");
    // The activity names the caller, not an integration; the cause says the PR was linked.
    let status = g.payloads("tasks.task.status_changed").await;
    assert_eq!(status.len(), 1);
    assert_eq!(status[0]["to"], "in_review");
    assert_eq!(status[0]["cause"]["rule"], "in_review");
    assert_eq!(status[0]["cause"]["event"], "linked");
    assert_eq!(status[0]["cause"]["number"], 418);
    assert_eq!(status[0]["cause"]["by_user_id"], json!(user(1).to_string()));
    for kind in ["tasks.code_link.added", "tasks.task.status_changed"] {
        let actor: Value = latest(&g, kind).await.get("actor");
        assert_eq!(actor["type"], "user", "{kind}");
        assert_eq!(actor["user_id"], json!(user(1).to_string()), "{kind}");
    }
    let added = g.payloads("tasks.code_link.added").await;
    assert_eq!(added.len(), 1);
    assert_eq!(added[0]["link"]["source"], "api");
    assert_eq!(g.fx.github.calls(), [(REPO.to_owned(), 418)]);
}

#[tokio::test]
async fn a_draft_starts_work_and_a_merged_pull_request_finishes_it() {
    let g = G::new().await;
    let a = g.task("Draft").await;
    let b = g.task("Merged").await;
    let c = g.task("Closed").await;
    g.fx.github
        .set(REPO, 1, plain("pr_opened_draft", &json!({})));
    g.fx.github.set(REPO, 2, plain("pr_merged", &json!({})));
    g.fx.github.set(REPO, 3, plain("pr_closed", &json!({})));
    link(&g, &a.key, 1).await.unwrap();
    link(&g, &b.key, 2).await.unwrap();
    link(&g, &c.key, 3).await.unwrap();
    assert_eq!(g.status(&a.key).await, "in_progress");
    assert_eq!(g.status(&b.key).await, "done");
    // A pull request closed without merge never moves a task and raises no notice.
    assert_eq!(g.status(&c.key).await, "todo");
    let causes: Vec<Value> = g
        .payloads("tasks.task.status_changed")
        .await
        .into_iter()
        .map(|p| p["cause"].clone())
        .collect();
    assert_eq!(causes.len(), 2);
    assert!(
        causes
            .iter()
            .any(|c| c["rule"] == "started" && c["event"] == "linked")
    );
    assert!(
        causes
            .iter()
            .any(|c| c["rule"] == "done" && c["event"] == "linked")
    );
    assert_eq!(g.only_link(&c).await.state, "closed");
}

#[tokio::test]
async fn a_new_link_never_takes_facts_older_than_the_stored_ones() {
    let g = G::new().await;
    let a = g.task("First").await;
    let b = g.task("Second").await;
    g.fx.github.set(REPO, 418, plain("pr_opened", &json!({})));
    link(&g, &a.key, 418).await.unwrap();
    // A newer delivery says the pull request was merged.
    let mut merged = G::item("pr_merged", &[&a.key], &json!({}));
    merged["number"] = json!(418);
    merged["updated_at"] = json!("2026-10-27T11:00:00Z");
    g.emit(&merged).await;
    g.drain().await;
    assert_eq!(g.only_link(&a).await.state, "merged");
    // GitHub's read is older than that (a cached answer): the new row takes the newer facts.
    let linked = link(&g, &b.key, 418).await.unwrap();
    assert_eq!(linked.state, CodeLinkState::Merged);
    assert_eq!(g.only_link(&b).await.state, "merged");
    assert_eq!(
        g.status(&b.key).await,
        "done",
        "never In review from a stale open"
    );
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT provider_updated_at::text FROM tasks.code_link WHERE task_id=$1",
    )
    .bind(b.id.as_uuid())
    .fetch_one(g.fx.test.admin())
    .await
    .unwrap();
    assert!(stored.unwrap().starts_with("2026-10-27 11:00:00"));
}

#[tokio::test]
async fn a_merged_pull_request_does_not_finish_a_task_with_another_open_closing_pull_request() {
    let g = G::new().await;
    let t = g.task("Two PRs").await;
    g.fx.github.set(REPO, 10, plain("pr_opened", &json!({})));
    g.fx.github.set(REPO, 11, plain("pr_merged", &json!({})));
    link(&g, &t.key, 10).await.unwrap();
    assert_eq!(g.status(&t.key).await, "in_review");
    link(&g, &t.key, 11).await.unwrap();
    assert_eq!(g.status(&t.key).await, "in_review");
    assert_eq!(g.links(&t).await.len(), 2);
}

#[tokio::test]
async fn a_pull_request_the_app_cannot_see_is_refused() {
    let g = G::new().await;
    let t = g.task("Hidden").await;
    let err = link(&g, &t.key, 999).await.unwrap_err();
    assert_eq!(err, TasksError::PullRequestNotFound);
    assert_eq!(
        err.to_string(),
        "The Wrapt GitHub App cannot see that pull request."
    );
    assert!(g.links(&t).await.is_empty());
    assert_eq!(g.status(&t.key).await, "todo");
}

#[tokio::test]
async fn an_unavailable_provider_is_a_503_and_changes_nothing() {
    let g = G::new().await;
    let t = g.task("Offline").await;
    g.fx.github.set(REPO, 418, plain("pr_opened", &json!({})));
    g.fx.github.unavailable();
    assert_eq!(
        link(&g, &t.key, 418).await.unwrap_err(),
        TasksError::ProviderUnavailable
    );
    assert!(g.links(&t).await.is_empty());
    assert_eq!(g.status(&t.key).await, "todo");
}

#[tokio::test]
async fn the_provider_is_read_only_after_the_caller_may_write() {
    let g = G::new().await;
    let t = g.task("Guarded").await;
    g.fx.github.set(REPO, 418, plain("pr_opened", &json!({})));
    let err =
        g.fx.service
            .link_pull_request(
                &g.fx.cx(crate::support::guest(3)),
                &t.key,
                req(418, None),
                None,
            )
            .await
            .unwrap_err();
    assert!(
        matches!(err, TasksError::NotFound | TasksError::Forbidden),
        "{err:?}"
    );
    assert!(g.fx.github.calls().is_empty());
    assert!(g.links(&t).await.is_empty());
}

#[tokio::test]
async fn members_may_link_and_agents_follow_the_relation_rules() {
    let g = G::new().await;
    let t = g.task("Agents").await;
    g.fx.github.set(REPO, 418, plain("pr_opened", &json!({})));
    let direct = g.fx.agent_cx(true);
    let review = g.fx.agent_cx(false);
    let version = g.fx.service.get(&direct, &t.key).await.unwrap().version;
    let call = |cx: wrapt_core::Ctx, expected: Option<Version>| {
        let g = &g;
        let key = t.key.clone();
        async move {
            g.fx.service
                .link_pull_request(&cx, &key, req(418, None), expected)
                .await
        }
    };
    assert_eq!(
        call(direct.clone(), None).await.unwrap_err(),
        TasksError::PreconditionRequired
    );
    assert_eq!(
        call(review, Some(version)).await.unwrap_err(),
        TasksError::Forbidden
    );
    assert!(g.links(&t).await.is_empty());
    let linked = call(direct, Some(version)).await.unwrap();
    assert_eq!(linked.number, Some(418));
    assert_eq!(g.status(&t.key).await, "in_review");
    let actor: Value = latest(&g, "tasks.code_link.added").await.get("actor");
    assert_eq!(actor["type"], "agent");
}

#[tokio::test]
async fn a_stale_version_is_refused() {
    let g = G::new().await;
    let t = g.task("Versions").await;
    g.fx.github.set(REPO, 418, plain("pr_opened", &json!({})));
    let err =
        g.fx.service
            .link_pull_request(
                &g.fx.cx(member(1)),
                &t.key,
                req(418, None),
                Some(Version::try_from(99).unwrap()),
            )
            .await
            .unwrap_err();
    assert!(matches!(err, TasksError::VersionConflict { .. }), "{err:?}");
    assert!(g.links(&t).await.is_empty());
}

#[tokio::test]
async fn a_link_that_is_not_closing_never_moves_the_task_and_stays_so() {
    let g = G::new().await;
    let t = g.task("Related only").await;
    g.fx.github.set(REPO, 418, plain("pr_opened", &json!({})));
    let linked =
        g.fx.service
            .link_pull_request(&g.fx.cx(member(1)), &t.key, req(418, Some(false)), None)
            .await
            .unwrap();
    assert!(!linked.closing);
    assert_eq!(g.status(&t.key).await, "todo");
    // A later webhook item with the key in the title, then the merge: the choice stands.
    g.send("pr_opened", &[&t.key], json!({})).await;
    g.send("pr_merged", &[&t.key], json!({})).await;
    assert_eq!(g.status(&t.key).await, "todo");
    let row = g.only_link(&t).await;
    assert_eq!(
        (
            row.closing,
            row.explicit,
            row.source.as_str(),
            row.state.as_str()
        ),
        (false, true, "api", "merged")
    );
}

#[tokio::test]
async fn unlinking_leaves_a_tombstone_that_later_items_do_not_revive() {
    let g = G::new().await;
    let t = g.task("Unlink").await;
    g.fx.github.set(REPO, 418, plain("pr_opened", &json!({})));
    let linked = link(&g, &t.key, 418).await.unwrap();
    assert_eq!(g.status(&t.key).await, "in_review");
    g.fx.service
        .unlink_code(&g.fx.cx(member(1)), &t.key, linked.id, None)
        .await
        .unwrap();
    // No status move, a removed event with the reason, a tombstone row.
    assert_eq!(g.status(&t.key).await, "in_review");
    let removed = g.payloads("tasks.code_link.removed").await;
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0]["reason"], "unlinked");
    assert_eq!(removed[0]["link_id"], json!(linked.id.to_string()));
    let row = g.only_link(&t).await;
    assert_eq!(row.removed.as_deref(), Some("unlinked"));
    assert!(
        g.fx.service
            .code_links(&g.fx.cx(member(1)), &t.key)
            .await
            .unwrap()
            .is_empty()
    );
    // A later webhook item that names the key neither revives nor re-creates it.
    g.send("pr_merged", &[&t.key], json!({})).await;
    let rows = g.links(&t).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].removed.as_deref(), Some("unlinked"));
    assert_eq!(g.payloads("tasks.code_link.added").await.len(), 1);
    assert_eq!(g.status(&t.key).await, "in_review");
    // A second unlink of the same link, and an unknown link, are 404s.
    for id in [linked.id, uuid::Uuid::now_v7()] {
        let err =
            g.fx.service
                .unlink_code(&g.fx.cx(member(1)), &t.key, id, None)
                .await
                .unwrap_err();
        assert_eq!(err, TasksError::NotFound);
    }
}

#[tokio::test]
async fn a_link_of_another_task_cannot_be_unlinked_through_this_one() {
    let g = G::new().await;
    let a = g.task("A").await;
    let b = g.task("B").await;
    g.fx.github.set(REPO, 418, plain("pr_opened", &json!({})));
    let linked = link(&g, &a.key, 418).await.unwrap();
    let err =
        g.fx.service
            .unlink_code(&g.fx.cx(member(1)), &b.key, linked.id, None)
            .await
            .unwrap_err();
    assert_eq!(err, TasksError::NotFound);
    assert_eq!(g.only_link(&a).await.removed, None);
}

#[tokio::test]
async fn linking_again_after_an_unlink_revives_the_link() {
    let g = G::new().await;
    let t = g.task("Relink").await;
    g.fx.github.set(REPO, 418, plain("pr_opened", &json!({})));
    let first = link(&g, &t.key, 418).await.unwrap();
    g.fx.service
        .unlink_code(&g.fx.cx(member(1)), &t.key, first.id, None)
        .await
        .unwrap();
    let again = link(&g, &t.key, 418).await.unwrap();
    assert_eq!(again.id, first.id);
    let rows = g.links(&t).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].removed, None);
    assert!(rows[0].explicit && rows[0].closing);
    assert_eq!(g.payloads("tasks.code_link.added").await.len(), 2);
}

#[tokio::test]
async fn a_detected_link_becomes_explicit_when_linked_by_hand() {
    let g = G::new().await;
    let t = g.task("Detected").await;
    g.send("pr_opened_draft", &[&t.key], json!({})).await;
    let before = g.only_link(&t).await;
    assert!(!before.explicit);
    assert_eq!(before.source, "title");
    g.fx.github.set(
        REPO,
        418,
        plain(
            "pr_opened",
            &json!({"title": "No key here", "updated_at": "2026-10-27T10:05:00Z"}),
        ),
    );
    let linked = link(&g, &t.key, 418).await.unwrap();
    assert_eq!(linked.source, CodeLinkSource::Api);
    assert_eq!(linked.state, CodeLinkState::Open);
    let after = g.only_link(&t).await;
    assert!(after.explicit && after.closing);
    assert_eq!(after.source, "api");
    // The draft already started the task; the manual link of the now-open PR moves it on.
    assert_eq!(g.status(&t.key).await, "in_review");
    let changed = g.payloads("tasks.code_link.state_changed").await;
    assert_eq!(changed.last().unwrap()["to"], "open");
    // The title no longer names the key, yet the explicit link survives later items.
    g.send(
        "pr_edited_without_key",
        &[&t.key],
        json!({"updated_at": "2026-10-27T11:00:00Z"}),
    )
    .await;
    assert_eq!(g.only_link(&t).await.removed, None);
}

#[tokio::test]
async fn an_existing_explicit_choice_survives_a_repeat_link_without_closing() {
    let g = G::new().await;
    let t = g.task("Keep choice").await;
    g.fx.github.set(REPO, 418, plain("pr_opened", &json!({})));
    g.fx.service
        .link_pull_request(&g.fx.cx(member(1)), &t.key, req(418, Some(false)), None)
        .await
        .unwrap();
    // The Threads hand-off repeats the link without a choice: closing stays false.
    let again = link(&g, &t.key, 418).await.unwrap();
    assert!(!again.closing);
    assert_eq!(g.status(&t.key).await, "todo");
}

#[tokio::test]
async fn code_links_lists_live_rows_pull_requests_first_newest_first_with_mapped_authors() {
    let g = G::new().await;
    g.set_people(json!({"people": {"maya-example": "@user2"}}))
        .await;
    let t = g.task("Listing").await;
    g.fx.github.set(
        REPO,
        1,
        plain("pr_opened", &json!({"updated_at": "2026-10-27T10:00:00Z"})),
    );
    g.fx.github.set(
        REPO,
        2,
        plain(
            "pr_opened",
            &json!({"author_login": "stranger-example", "head_ref": "stranger/other"}),
        ),
    );
    link(&g, &t.key, 1).await.unwrap();
    g.fx.clock.advance(jiff::SignedDuration::from_secs(60));
    link(&g, &t.key, 2).await.unwrap();
    g.send("branch_created", &[&t.key], json!({})).await;
    let all =
        g.fx.service
            .code_links(&g.fx.cx(member(1)), &t.key)
            .await
            .unwrap();
    let shape: Vec<(CodeLinkKind, Option<i64>)> = all.iter().map(|l| (l.kind, l.number)).collect();
    assert_eq!(
        shape,
        [
            (CodeLinkKind::Pr, Some(2)),
            (CodeLinkKind::Pr, Some(1)),
            (CodeLinkKind::Branch, None)
        ]
    );
    let mapped = &all[1].author;
    assert_eq!(mapped.login.as_deref(), Some("maya-example"));
    let person = mapped.user.as_ref().unwrap();
    assert_eq!(person.id, user(2));
    assert_eq!(person.name, "Fictional person");
    assert_eq!(all[0].author.login.as_deref(), Some("stranger-example"));
    assert!(all[0].author.user.is_none());
    assert_eq!(all[2].state, CodeLinkState::Active);
    // Reading needs Read only; an unreadable task is not found.
    let guest =
        g.fx.service
            .code_links(&g.fx.cx(crate::support::guest(3)), &t.key)
            .await;
    assert!(guest.is_err() || guest.unwrap().len() == 3);
}

#[tokio::test]
async fn unlinking_the_flagged_closed_pull_request_clears_the_notice_flag() {
    let g = G::new().await;
    let t = g.task("Settle").await;
    g.send("pr_opened", &[&t.key], json!({})).await;
    g.send("pr_closed", &[&t.key], json!({})).await;
    let flagged: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.code_link WHERE attention")
        .fetch_one(g.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(flagged, 1);
    assert!(
        g.payloads("tasks.code_link.attention_cleared")
            .await
            .is_empty()
    );
    let id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM tasks.code_link WHERE task_id=$1")
        .bind(t.id.as_uuid())
        .fetch_one(g.fx.test.admin())
        .await
        .unwrap();
    g.fx.service
        .unlink_code(&g.fx.cx(member(1)), &t.key, id, None)
        .await
        .unwrap();
    let flagged: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.code_link WHERE attention")
        .fetch_one(g.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(flagged, 0);
    let cleared = g.payloads("tasks.code_link.attention_cleared").await;
    assert_eq!(cleared.len(), 1);
    assert_eq!(cleared[0]["reason"], "unlinked");
}

#[tokio::test]
async fn linking_an_open_pull_request_over_a_flagged_closed_one_clears_the_flag() {
    let g = G::new().await;
    let t = g.task("Settle on link").await;
    g.send("pr_opened", &[&t.key], json!({})).await;
    g.send("pr_closed", &[&t.key], json!({})).await;
    g.fx.github.set(REPO, 77, plain("pr_opened", &json!({})));
    link(&g, &t.key, 77).await.unwrap();
    let flagged: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.code_link WHERE attention")
        .fetch_one(g.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(flagged, 0);
    assert_eq!(
        g.payloads("tasks.code_link.attention_cleared").await.len(),
        1
    );
}

#[tokio::test]
async fn manual_links_a_consumer_item_and_a_move_on_one_task_finish_without_deadlock() {
    let g = G::new().await;
    let t = g.task("Race").await;
    g.fx.github.set(REPO, 1, plain("pr_opened", &json!({})));
    g.fx.github.set(REPO, 2, plain("pr_merged", &json!({})));
    g.emit(&G::item("pr_opened", &[&t.key], &json!({"number": 3})))
        .await;
    let cx = g.fx.cx(member(1));
    let mv = serde_json::from_value(json!({"status": "in_progress"})).unwrap();
    let (one, two, moved, ()) = tokio::join!(
        link(&g, &t.key, 1),
        link(&g, &t.key, 2),
        g.fx.service.move_task(&cx, &t.key, mv, None),
        g.drain(),
    );
    one.unwrap();
    two.unwrap();
    moved.unwrap();
    assert_eq!(g.links(&t).await.len(), 3);
    let status = g.status(&t.key).await;
    assert!(
        ["in_progress", "in_review", "done"].contains(&status.as_str()),
        "{status}"
    );
}

// ---- REST ----------------------------------------------------------------------------------

fn template() -> String {
    format!("{ONE}/code-links")
}

async fn post(
    api: &Api,
    token: &str,
    key: &str,
    headers: &[(&str, &str)],
    body: Value,
) -> crate::support::http::Reply {
    api.call(
        token,
        "POST",
        &template(),
        &format!("{TASKS}/{key}/code-links"),
        headers,
        Some(body),
    )
    .await
}

async fn list(api: &Api, token: &str, key: &str) -> crate::support::http::Reply {
    api.call(
        token,
        "GET",
        &template(),
        &format!("{TASKS}/{key}/code-links"),
        &[],
        None,
    )
    .await
}

fn url(number: u64) -> String {
    format!("https://github.com/{REPO}/pull/{number}")
}

#[tokio::test]
async fn rest_links_lists_and_unlinks_by_url() {
    let api = Api::new().await;
    let task = api.create_ok("Rest").await;
    let key = task["key"].as_str().unwrap().to_owned();
    api.fx.github.set(REPO, 418, plain("pr_opened", &json!({})));
    let created = post(
        &api,
        "tok-ann",
        &key,
        &[],
        json!({"url": format!("{}/files?x=1", url(418))}),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.body);
    assert_eq!(created.body["number"], 418);
    assert_eq!(created.body["state"], "open");
    assert_eq!(created.body["closing"], true);
    assert_eq!(created.body["source"], "api");
    assert_eq!(created.body["repository"]["full_name"], REPO);
    assert_eq!(created.body["author"]["login"], "maya-example");
    assert!(created.body["author"]["user"].is_null());
    let after = api.get("tok-ann", &key).await;
    assert_eq!(after.body["status"], "in_review");
    let listed = list(&api, "tok-bob", &key).await;
    assert_eq!(listed.status, 200, "{}", listed.body);
    assert_eq!(listed.body.as_array().unwrap().len(), 1);
    let id = created.body["id"].as_str().unwrap();
    let removed = api
        .call(
            "tok-ann",
            "DELETE",
            &format!("{ONE}/code-links/{{id}}"),
            &format!("{TASKS}/{key}/code-links/{id}"),
            &[],
            None,
        )
        .await;
    assert_eq!(removed.status, 204, "{}", removed.body);
    assert!(
        list(&api, "tok-ann", &key)
            .await
            .body
            .as_array()
            .unwrap()
            .is_empty()
    );
    let gone = api
        .call(
            "tok-ann",
            "DELETE",
            &format!("{ONE}/code-links/{{id}}"),
            &format!("{TASKS}/{key}/code-links/{id}"),
            &[],
            None,
        )
        .await;
    assert_eq!((gone.status, gone.code()), (404, "not_found"));
}

fn field_code(reply: &crate::support::http::Reply) -> &str {
    reply.body["errors"][0]["code"].as_str().unwrap_or("")
}

#[tokio::test]
async fn rest_errors_are_stable_problems() {
    let api = Api::new().await;
    let task = api.create_ok("Errors").await;
    let key = task["key"].as_str().unwrap().to_owned();
    let bad = post(&api, "tok-ann", &key, &[], json!({"url": "T-205"})).await;
    assert_eq!(
        (bad.status, bad.code(), field_code(&bad)),
        (422, "validation_failed", "invalid_url")
    );
    assert_eq!(bad.body["errors"][0]["pointer"], "/url");
    let missing = post(&api, "tok-ann", &key, &[], json!({"url": url(999)})).await;
    assert_eq!(missing.status, 422, "{}", missing.body);
    assert_eq!(field_code(&missing), "pull_request_not_found");
    assert_eq!(
        missing.body["errors"][0]["message"],
        "The Wrapt GitHub App cannot see that pull request."
    );
    api.fx.github.set(REPO, 418, plain("pr_opened", &json!({})));
    api.fx.github.unavailable();
    let offline = post(&api, "tok-ann", &key, &[], json!({"url": url(418)})).await;
    assert_eq!(
        (offline.status, offline.code()),
        (503, "service_unavailable")
    );
    api.fx.github.available();
    let stale = post(
        &api,
        "tok-ann",
        &key,
        &[("If-Match", "\"99\"")],
        json!({"url": url(418)}),
    )
    .await;
    assert_eq!((stale.status, stale.code()), (412, "version_conflict"));
    let unknown_field = post(&api, "tok-ann", &key, &[], json!({"url": url(418), "x": 1})).await;
    assert_eq!(unknown_field.status, 400, "{}", unknown_field.body);
    let read_only = post(&api, "tok-ann-tasks", &key, &[], json!({"url": url(418)})).await;
    assert_eq!(read_only.status, 403);
    let guest = post(&api, "tok-guest", &key, &[], json!({"url": url(418)})).await;
    assert!(matches!(guest.status, 403 | 404), "{}", guest.status);
    let no_task = post(&api, "tok-ann", "T-404", &[], json!({"url": url(418)})).await;
    assert_eq!(no_task.status, 404);
    assert!(api.fx.github.calls().iter().all(|(_, n)| *n != 0));
}

#[tokio::test]
async fn rest_agents_need_a_version_and_a_direct_policy() {
    let api = Api::new().await;
    let task = api.create_ok("Agents").await;
    let key = task["key"].as_str().unwrap().to_owned();
    api.fx.github.set(REPO, 418, plain("pr_opened", &json!({})));
    let body = json!({"url": url(418), "closing": false});
    let no_version = post(&api, "tok-agent", &key, &[], body.clone()).await;
    assert_eq!(no_version.status, 428, "{}", no_version.body);
    let review = post(
        &api,
        "tok-review",
        &key,
        &[("If-Match", "\"1\"")],
        body.clone(),
    )
    .await;
    assert_eq!(review.status, 403, "{}", review.body);
    let ok = post(&api, "tok-agent", &key, &[("If-Match", "\"1\"")], body).await;
    assert_eq!(ok.status, 201, "{}", ok.body);
    assert_eq!(ok.body["closing"], false);
}

#[tokio::test]
async fn rest_post_replays_with_the_same_idempotency_key() {
    let api = Api::with_idempotency().await;
    let task = api.create_ok("Idempotent").await;
    let key = task["key"].as_str().unwrap().to_owned();
    api.fx.github.set(REPO, 418, plain("pr_opened", &json!({})));
    let headers = [("Idempotency-Key", "fictional-link-1")];
    let first = post(&api, "tok-ann", &key, &headers, json!({"url": url(418)})).await;
    let second = post(&api, "tok-ann", &key, &headers, json!({"url": url(418)})).await;
    assert_eq!(first.status, 201, "{}", first.body);
    assert_eq!(second.status, 201, "{}", second.body);
    assert_eq!(first.body, second.body);
    assert_eq!(api.fx.events("tasks.code_link.added").await.len(), 1);
    assert_eq!(api.fx.github.calls().len(), 1);
    let changed = post(&api, "tok-ann", &key, &headers, json!({"url": url(419)})).await;
    assert_eq!(
        (changed.status, changed.code()),
        (422, "idempotency_key_reused")
    );
}

#[tokio::test]
async fn the_reader_names_an_own_connection_author_and_it_beats_the_admin_mapping() {
    let g = G::new().await;
    g.set_people(json!({"people": {"maya-example": "@user5"}}))
        .await;
    g.fx.github.set_user("Maya-Example", user(4).into());
    let t = g.task("Listing").await;
    g.fx.github.set(REPO, 1, plain("pr_opened", &json!({})));
    link(&g, &t.key, 1).await.unwrap();
    let all =
        g.fx.service
            .code_links(&g.fx.cx(member(1)), &t.key)
            .await
            .unwrap();
    let person = all[0].author.user.as_ref().unwrap();
    assert_eq!(person.id, user(4));
    assert_eq!(person.name, "Fictional person");
    assert_eq!(
        g.fx.github.user_calls().len(),
        2,
        "link and list: one call each"
    );
}

#[tokio::test]
async fn the_reader_falls_back_to_the_admin_mapping_when_the_mapping_read_fails() {
    let g = G::new().await;
    g.set_people(json!({"people": {"maya-example": "@user2"}}))
        .await;
    g.fx.github.set_user("maya-example", user(4).into());
    let t = g.task("Listing").await;
    g.fx.github.set(REPO, 1, plain("pr_opened", &json!({})));
    link(&g, &t.key, 1).await.unwrap();
    g.fx.github.fail_users_next(1);
    let all =
        g.fx.service
            .code_links(&g.fx.cx(member(1)), &t.key)
            .await
            .unwrap();
    assert_eq!(all[0].author.user.as_ref().unwrap().id, user(2));
}
