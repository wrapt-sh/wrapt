//! Pull-request links (plan AG6a D15, D18, D20, G10): stored once per repo and number, announced
//! as `threads.pr.linked`, shown as a chat card and handed to the task linker.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_events::Event;
use wrapt_integrations_api::events::{
    GithubCheckSuiteSyncedV1, GithubHeadRepository, GithubPullRequestSyncedV1, GithubRepository,
    Origin, PullRequestState,
};
use wrapt_threads_api::{AddMember, LinkPr, MemberRole, PrChecks, PrState, PrStatus, ThreadsError};

use crate::support::*;

fn pr(number: i64) -> LinkPr {
    LinkPr {
        repo: "acme/app".to_owned(),
        number,
        url: format!("https://github.example/acme/app/pull/{number}"),
        head_branch: Some("t-205/fix-login".to_owned()),
    }
}

/// A thread of Ann's that works on T-205 (a `works_on` graph link).
async fn thread_on_task(fx: &Fx) -> String {
    let t = fx.start("work").await;
    let task = fx.entity("T", 205, "Fix login", "org", &[], None).await;
    fx.link(t.summary.id.as_uuid(), task, "works_on").await;
    t.summary.key
}

#[tokio::test]
async fn linking_a_pr_stores_emits_cards_the_chat_and_calls_the_task_linker() {
    let fx = Fx::new().await;
    let key = thread_on_task(&fx).await;
    let ann = fx.cx(member(1));

    let view = fx.service.link_pr(&ann, &key, pr(42)).await.unwrap();
    assert_eq!((view.repo.as_str(), view.number), ("acme/app", 42));
    assert_eq!(view.state, PrState::Open);
    assert_eq!(view.head_branch.as_deref(), Some("t-205/fix-login"));

    // Listed and in the thread's detail.
    let listed = fx.service.prs(&ann, &key).await.unwrap();
    assert_eq!(listed, vec![view.clone()]);
    let detail = fx.service.get(&ann, &key).await.unwrap();
    assert_eq!(detail.pull_requests, vec![view.clone()]);

    // The event carries the link and the ACL snapshot of the thread.
    let events = fx.events("threads.pr.linked").await;
    assert_eq!(events.len(), 1);
    let payload: Value = events[0].get("payload");
    assert_eq!(payload["repo"], "acme/app");
    assert_eq!(payload["number"], 42);
    assert_eq!(payload["state"], "open");
    assert_eq!(payload["pr_id"], json!(view.id));
    assert_eq!(payload["by"], json!(user(1)));

    // The chat card is a `system` event with exactly the contract's data, and it was published.
    let card: Value = sqlx::query_scalar(
        "SELECT payload FROM threads.event WHERE kind = 'system' AND payload->>'code' = 'pr.linked'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        card,
        json!({
            "code": "pr.linked",
            "text": "Pull request acme/app#42 linked",
            "repo": "acme/app",
            "number": 42,
            "url": "https://github.example/acme/app/pull/42",
            "state": "open",
        })
    );
    let published = fx.sink.outputs();
    assert!(
        published
            .iter()
            .any(|(k, _, e)| k == &key && e["data"]["code"] == "pr.linked"),
        "{published:?}"
    );

    // The task linker heard about the one task the thread works on.
    let calls = fx.linker.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, key);
    assert_eq!(calls[0].1, view);
    assert_eq!(calls[0].2, vec!["T-205".to_owned()]);
    fx.close().await;
}

#[tokio::test]
async fn linking_the_same_pr_twice_changes_nothing() {
    let fx = Fx::new().await;
    let key = thread_on_task(&fx).await;
    let ann = fx.cx(member(1));
    let first = fx.service.link_pr(&ann, &key, pr(42)).await.unwrap();
    let again = fx.service.link_pr(&ann, &key, pr(42)).await.unwrap();
    assert_eq!(first, again);
    assert_eq!(fx.service.prs(&ann, &key).await.unwrap().len(), 1);
    assert_eq!(fx.events("threads.pr.linked").await.len(), 1);
    let cards: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM threads.event WHERE payload->>'code' = 'pr.linked'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(cards, 1);
    assert_eq!(fx.linker.calls().len(), 1, "the linker is told once");
    // Another number is another link.
    fx.service.link_pr(&ann, &key, pr(43)).await.unwrap();
    assert_eq!(fx.service.prs(&ann, &key).await.unwrap().len(), 2);
    assert_eq!(fx.linker.calls().len(), 2);
    fx.close().await;
}

#[tokio::test]
async fn a_failing_task_linker_does_not_lose_the_link() {
    let fx = Fx::new().await;
    let key = thread_on_task(&fx).await;
    fx.linker
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let ann = fx.cx(member(1));
    fx.service.link_pr(&ann, &key, pr(42)).await.unwrap();
    assert_eq!(fx.service.prs(&ann, &key).await.unwrap().len(), 1);
    fx.close().await;
}

#[tokio::test]
async fn a_thread_without_a_task_links_no_task() {
    let fx = Fx::new().await;
    let key = fx.start("work").await.summary.key;
    fx.service
        .link_pr(&fx.cx(member(1)), &key, pr(7))
        .await
        .unwrap();
    let calls = fx.linker.calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].2.is_empty());
    fx.close().await;
}

#[tokio::test]
async fn owner_and_collaborators_write_members_read_and_strangers_see_nothing() {
    let fx = Fx::new().await;
    let key = fx.start("work").await.summary.key;
    let ann = fx.cx(member(1));
    for (who, role) in [(2, MemberRole::Collaborator), (4, MemberRole::Viewer)] {
        fx.service
            .add_member(
                &ann,
                &key,
                AddMember {
                    user_id: user(who),
                    role,
                },
            )
            .await
            .unwrap();
    }
    fx.service
        .link_pr(&fx.cx(member(2)), &key, pr(1))
        .await
        .unwrap();
    // A viewer reads but cannot link.
    let viewer = fx.cx(member(4));
    assert_eq!(fx.service.prs(&viewer, &key).await.unwrap().len(), 1);
    assert_eq!(
        fx.service.link_pr(&viewer, &key, pr(2)).await.unwrap_err(),
        ThreadsError::Forbidden
    );
    // The thread is visible to the organisation: a stranger reads but cannot link.
    let stranger = fx.cx(member(5));
    assert_eq!(fx.service.prs(&stranger, &key).await.unwrap().len(), 1);
    assert_eq!(
        fx.service
            .link_pr(&stranger, &key, pr(3))
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    );
    // A private thread is invisible to them: 404 on both.
    fx.service
        .update(
            &ann,
            &key,
            wrapt_threads_api::ThreadPatch {
                private: Some(true),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        fx.service.prs(&stranger, &key).await.unwrap_err(),
        ThreadsError::NotFound
    );
    assert_eq!(
        fx.service
            .link_pr(&stranger, &key, pr(3))
            .await
            .unwrap_err(),
        ThreadsError::NotFound
    );
    // An agent cannot use the REST service path (only its MCP tool).
    let (actor, principal) = agent(1);
    let cx = wrapt_core::Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    assert_eq!(
        fx.service.link_pr(&cx, &key, pr(4)).await.unwrap_err(),
        ThreadsError::Forbidden
    );
    fx.close().await;
}

#[tokio::test]
async fn the_link_is_validated() {
    let fx = Fx::new().await;
    let key = fx.start("work").await.summary.key;
    let ann = fx.cx(member(1));
    let mut cases = Vec::new();
    cases.push(("/number", LinkPr { number: 0, ..pr(1) }));
    cases.push((
        "/repo",
        LinkPr {
            repo: "acme/other".to_owned(),
            ..pr(1)
        },
    ));
    cases.push((
        "/url",
        LinkPr {
            url: "javascript:alert(1)".to_owned(),
            ..pr(1)
        },
    ));
    cases.push((
        "/url",
        LinkPr {
            url: format!("https://github.example/{}", "a".repeat(2000)),
            ..pr(1)
        },
    ));
    for (pointer, bad) in cases {
        match fx.service.link_pr(&ann, &key, bad).await.unwrap_err() {
            ThreadsError::Invalid(errors) => {
                assert!(errors.iter().any(|e| e.pointer == pointer), "{pointer}");
            }
            other => panic!("{pointer}: {other:?}"),
        }
    }
    assert!(fx.service.prs(&ann, &key).await.unwrap().is_empty());
    fx.close().await;
}

#[tokio::test]
async fn the_prs_routes_link_and_list() {
    use crate::support::http::{Api, THREADS};
    let api = Api::new().await;
    api.create_ok("work").await;
    let tpl = format!("{THREADS}/{{key}}/prs");
    let uri = format!("{THREADS}/TH-1/prs");
    let body =
        json!({"repo": "acme/app", "number": 42, "url": "https://github.example/acme/app/pull/42"});
    let created = api
        .call("tok-ann", "POST", &tpl, &uri, &[], Some(body.clone()))
        .await;
    assert_eq!(created.status, 201, "{}", created.body);
    assert_eq!(created.body["number"], 42);
    assert_eq!(created.body["state"], "open");
    // The same link again is the same link.
    let again = api
        .call("tok-ann", "POST", &tpl, &uri, &[], Some(body.clone()))
        .await;
    assert_eq!(again.status, 201);
    assert_eq!(again.body["id"], created.body["id"]);
    let list = api.call("tok-bob", "GET", &tpl, &uri, &[], None).await;
    assert_eq!(list.status, 200, "{}", list.body);
    assert_eq!(list.body.as_array().unwrap().len(), 1);
    // A reader cannot link; an agent cannot use REST; a bad body is a validation problem.
    let denied = api
        .call("tok-bob", "POST", &tpl, &uri, &[], Some(body.clone()))
        .await;
    assert_eq!(denied.status, 403);
    let agent = api
        .call("tok-agent", "POST", &tpl, &uri, &[], Some(body))
        .await;
    assert_eq!(agent.status, 403);
    let bad = api
        .call(
            "tok-ann",
            "POST",
            &tpl,
            &uri,
            &[],
            Some(json!({"repo": "acme/app", "number": 0, "url": "https://github.example/x"})),
        )
        .await;
    assert_eq!(bad.status, 422, "{}", bad.body);
    // Each allowed link read GitHub once; only the new link's refresh job reads it once more.
    assert_eq!(api.fx.github_api.calls(), 2);
    api.fx.drain_jobs().await;
    assert_eq!(api.fx.github_api.calls(), 3);
    api.fx.close().await;
}

// ---- TC9a: live pull request state ----

fn at(minute: u32) -> Timestamp {
    format!("2026-12-04T10:{minute:02}:00Z").parse().unwrap()
}

/// A synced pull request of `acme/app` (head in the same repository), reconcile origin.
fn synced_pr(number: u64, head_ref: &str, minute: u32) -> GithubPullRequestSyncedV1 {
    GithubPullRequestSyncedV1 {
        connection_id: Uuid::from_u128(1),
        installation_id: 1,
        repository: GithubRepository {
            id: 77,
            full_name: "acme/app".to_owned(),
            default_branch: "main".to_owned(),
            private: true,
        },
        number,
        url: format!("https://github.example/acme/app/pull/{number}"),
        title: "Fix".to_owned(),
        body: String::new(),
        body_truncated: false,
        state: PullRequestState::Open,
        draft: false,
        merged: false,
        merged_at: None,
        closed_at: None,
        head_ref: head_ref.to_owned(),
        head_sha: format!("sha-{minute}"),
        head_repo: Some(GithubHeadRepository {
            id: 77,
            full_name: "acme/app".to_owned(),
        }),
        base_ref: "main".to_owned(),
        author_login: "ann-dev".to_owned(),
        updated_at: at(minute),
        action: None,
        origin: Origin::Reconcile,
        delivery_id: None,
        sender_login: None,
    }
}

fn event_of(pr: &GithubPullRequestSyncedV1) -> Event {
    serde_json::from_value(json!({
        "id": Uuid::now_v7(), "type": "integrations.github_pull_request.synced",
        "schema_version": 1, "occurred_at": "2026-12-04T10:00:00Z",
        "actor": {"type":"system","user_id":"00000000-0000-7000-8000-000000000001","component":"integrations"},
        "subject": {"ref":"GHC-1","id":"019a0000-0000-7000-8000-000000000007","version":1},
        "payload": pr, "facets": null, "causation_id": null,
        "correlation_id": "019a0000-0000-7000-8000-000000000003", "client_key": null,
        "traceparent": null,
        "acl": {"visibility":"org","principals":[],"data_class":null}, "feed_seq": 0
    }))
    .unwrap()
}

async fn apply(fx: &Fx, pr: &GithubPullRequestSyncedV1) {
    wrapt_threads::consumers::github_prs::handle(&fx.deps, &event_of(pr))
        .await
        .unwrap();
}

/// A thread that created its branch in `acme/app`: its key and its branch.
async fn branch_thread(fx: &Fx) -> (String, String) {
    let project = fx.pproject("App", &[("acme/app", "main")]).await;
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "x", "project": project})),
        )
        .await
        .unwrap();
    assert!(t.repos[0].created_branch);
    (t.summary.key, t.repos[0].branch.clone())
}

async fn thread_version(fx: &Fx, key: &str) -> i64 {
    sqlx::query_scalar("SELECT version FROM threads.thread WHERE number = $1")
        .bind(key.trim_start_matches("TH-").parse::<i64>().unwrap())
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn prs_of(fx: &Fx, key: &str) -> Vec<wrapt_threads_api::PrLinkView> {
    fx.service.prs(&fx.cx(member(1)), key).await.unwrap()
}

#[tokio::test]
async fn a_synced_event_moves_a_linked_pr_from_open_to_merged() {
    let fx = Fx::new().await;
    let key = fx.start("work").await.summary.key;
    let ann = fx.cx(member(1));
    fx.service.link_pr(&ann, &key, pr(42)).await.unwrap();
    let before = thread_version(&fx, &key).await;

    let mut merged = synced_pr(42, "t-205/fix-login", 5);
    merged.state = PullRequestState::Closed;
    merged.merged = true;
    apply(&fx, &merged).await;

    let listed = prs_of(&fx, &key).await;
    assert_eq!(listed[0].state, PrState::Merged);
    let detail = fx.service.get(&ann, &key).await.unwrap();
    assert_eq!(detail.pull_requests[0].state, PrState::Merged);
    let events = fx.events("threads.pr.state_changed").await;
    assert_eq!(events.len(), 1);
    let payload: Value = events[0].get("payload");
    assert_eq!(payload["state"], "merged");
    assert_eq!(payload["previous_state"], "open");
    assert_eq!(payload["number"], 42);
    assert_eq!(payload["repo"], "acme/app");
    assert!(thread_version(&fx, &key).await > before);

    // Closed without a merge is `closed`.
    let mut closed = synced_pr(42, "t-205/fix-login", 6);
    closed.state = PullRequestState::Closed;
    apply(&fx, &closed).await;
    assert_eq!(prs_of(&fx, &key).await[0].state, PrState::Closed);
    fx.close().await;
}

#[tokio::test]
async fn the_draft_flag_round_trips() {
    let fx = Fx::new().await;
    let key = fx.start("work").await.summary.key;
    let ann = fx.cx(member(1));
    fx.service.link_pr(&ann, &key, pr(42)).await.unwrap();
    let mut draft = synced_pr(42, "t-205/fix-login", 5);
    draft.draft = true;
    apply(&fx, &draft).await;
    assert!(prs_of(&fx, &key).await[0].draft);
    assert!(fx.service.get(&ann, &key).await.unwrap().pull_requests[0].draft);
    let ready = synced_pr(42, "t-205/fix-login", 6);
    apply(&fx, &ready).await;
    assert!(!prs_of(&fx, &key).await[0].draft);
    let events = fx.events("threads.pr.state_changed").await;
    assert_eq!(events.len(), 2);
    let payload: Value = events[1].get("payload");
    assert_eq!(payload["draft"], false);
    assert_eq!(payload["previous_draft"], true);
    fx.close().await;
}

#[tokio::test]
async fn a_pr_is_linked_automatically_by_its_head_branch() {
    let fx = Fx::new().await;
    let (key, branch) = branch_thread(&fx).await;
    let before = thread_version(&fx, &key).await;
    let mut pr = synced_pr(9, &branch, 5);
    pr.draft = true;
    apply(&fx, &pr).await;

    let links = prs_of(&fx, &key).await;
    assert_eq!(links.len(), 1);
    assert_eq!((links[0].repo.as_str(), links[0].number), ("acme/app", 9));
    assert_eq!(links[0].state, PrState::Open);
    assert!(links[0].draft);
    assert_eq!(links[0].head_branch.as_deref(), Some(branch.as_str()));
    let row = sqlx::query(
        "SELECT linked_by, head_sha, provider_updated_at FROM threads.pr_link WHERE number = 9",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(row.get::<Option<Uuid>, _>("linked_by"), None);
    assert_eq!(row.get::<String, _>("head_sha"), "sha-5");
    assert!(
        row.get::<Option<Timestamp>, _>("provider_updated_at")
            .is_some()
    );
    assert!(thread_version(&fx, &key).await > before);

    let events = fx.events("threads.pr.linked").await;
    assert_eq!(events.len(), 1);
    let payload: Value = events[0].get("payload");
    assert_eq!(payload["repo"], "acme/app");
    assert_eq!(payload["number"], 9);
    assert_eq!(payload["url"], "https://github.example/acme/app/pull/9");
    assert_eq!(payload["head_branch"], json!(branch));
    assert_eq!(payload["state"], "open");
    assert_eq!(payload["by"], Value::Null);
    let subject: String = events[0].get("subject_ref");
    assert_eq!(subject, key);
}

#[tokio::test]
async fn a_thread_on_an_existing_branch_is_not_linked_automatically() {
    let fx = Fx::new().await;
    let project = fx.pproject("App", &[("acme/app", "main")]).await;
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "x", "project": project, "branch": "feat/x"})),
        )
        .await
        .unwrap();
    assert!(!t.repos[0].created_branch);
    apply(&fx, &synced_pr(9, "feat/x", 5)).await;
    assert!(prs_of(&fx, &t.summary.key).await.is_empty());
    assert!(fx.events("threads.pr.linked").await.is_empty());
}

#[tokio::test]
async fn a_fork_or_a_pr_without_a_head_repo_is_not_linked() {
    let fx = Fx::new().await;
    let (key, branch) = branch_thread(&fx).await;
    let mut fork = synced_pr(9, &branch, 5);
    fork.head_repo = Some(GithubHeadRepository {
        id: 78,
        full_name: "stranger/app".to_owned(),
    });
    apply(&fx, &fork).await;
    let mut none = synced_pr(10, &branch, 5);
    none.head_repo = None;
    apply(&fx, &none).await;
    assert!(prs_of(&fx, &key).await.is_empty());
}

#[tokio::test]
async fn a_pr_of_another_repo_is_not_linked() {
    let fx = Fx::new().await;
    let (key, branch) = branch_thread(&fx).await;
    let mut docs = synced_pr(9, &branch, 5);
    docs.repository.full_name = "acme/docs".to_owned();
    docs.repository.id = 78;
    docs.head_repo = Some(GithubHeadRepository {
        id: 78,
        full_name: "acme/docs".to_owned(),
    });
    apply(&fx, &docs).await;
    assert!(prs_of(&fx, &key).await.is_empty());
}

#[tokio::test]
async fn two_reconcile_events_for_one_pr_both_apply() {
    let fx = Fx::new().await;
    let key = fx.start("work").await.summary.key;
    fx.service
        .link_pr(&fx.cx(member(1)), &key, pr(42))
        .await
        .unwrap();
    let mut first = synced_pr(42, "t-205/fix-login", 5);
    first.draft = true;
    apply(&fx, &first).await;
    let mut second = synced_pr(42, "t-205/fix-login", 6);
    second.state = PullRequestState::Closed;
    second.merged = true;
    apply(&fx, &second).await;
    let links = prs_of(&fx, &key).await;
    assert_eq!(links[0].state, PrState::Merged);
    assert!(!links[0].draft);
    assert_eq!(fx.events("threads.pr.state_changed").await.len(), 2);
    fx.close().await;
}

#[tokio::test]
async fn an_older_event_after_a_newer_one_changes_nothing() {
    let fx = Fx::new().await;
    let key = fx.start("work").await.summary.key;
    fx.service
        .link_pr(&fx.cx(member(1)), &key, pr(42))
        .await
        .unwrap();
    let mut newer = synced_pr(42, "t-205/fix-login", 9);
    newer.state = PullRequestState::Closed;
    newer.merged = true;
    apply(&fx, &newer).await;
    async fn sha(fx: &Fx) -> Option<String> {
        sqlx::query_scalar("SELECT head_sha FROM threads.pr_link")
            .fetch_one(fx.test.admin())
            .await
            .unwrap()
    }
    assert_eq!(sha(&fx).await.as_deref(), Some("sha-9"));
    let version = thread_version(&fx, &key).await;

    let mut older = synced_pr(42, "t-205/fix-login", 3);
    older.draft = true;
    apply(&fx, &older).await;
    let links = prs_of(&fx, &key).await;
    assert_eq!(links[0].state, PrState::Merged);
    assert!(!links[0].draft);
    assert_eq!(sha(&fx).await.as_deref(), Some("sha-9"));
    assert_eq!(fx.events("threads.pr.state_changed").await.len(), 1);
    assert_eq!(thread_version(&fx, &key).await, version);
    fx.close().await;
}

#[tokio::test]
async fn replaying_the_same_event_changes_nothing() {
    let fx = Fx::new().await;
    let (key, branch) = branch_thread(&fx).await;
    let event = event_of(&synced_pr(9, &branch, 5));
    for _ in 0..2 {
        wrapt_threads::consumers::github_prs::handle(&fx.deps, &event)
            .await
            .unwrap();
    }
    assert_eq!(prs_of(&fx, &key).await.len(), 1);
    assert_eq!(fx.events("threads.pr.linked").await.len(), 1);
    assert!(fx.events("threads.pr.state_changed").await.is_empty());
}

#[tokio::test]
async fn the_manual_link_reads_github_once_and_stores_its_state() {
    let fx = Fx::new().await;
    let key = fx.start("work").await.summary.key;
    let ann = fx.cx(member(1));
    let mut live = synced_pr(42, "t-205/fix-login", 9);
    live.draft = true;
    fx.github_api.script(live);
    let view = fx.service.link_pr(&ann, &key, pr(42)).await.unwrap();
    assert_eq!(fx.github_api.calls(), 1);
    assert_eq!(view.state, PrState::Open);
    assert!(view.draft);
    let row = sqlx::query("SELECT head_sha, provider_updated_at FROM threads.pr_link")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("head_sha"), "sha-9");
    assert_eq!(
        row.get::<Option<Timestamp>, _>("provider_updated_at"),
        Some(at(9))
    );
    // An older synced event changes nothing afterwards.
    let mut older = synced_pr(42, "t-205/fix-login", 3);
    older.state = PullRequestState::Closed;
    apply(&fx, &older).await;
    assert_eq!(prs_of(&fx, &key).await[0].state, PrState::Open);
    fx.close().await;
}

#[tokio::test]
async fn the_manual_link_is_made_even_when_github_knows_nothing() {
    for failing in [false, true] {
        let fx = Fx::new().await;
        let key = fx.start("work").await.summary.key;
        fx.github_api
            .fail
            .store(failing, std::sync::atomic::Ordering::SeqCst);
        let view = fx
            .service
            .link_pr(&fx.cx(member(1)), &key, pr(42))
            .await
            .unwrap();
        assert_eq!(fx.github_api.calls(), 1);
        assert_eq!(view.state, PrState::Open);
        assert!(!view.draft);
        let stamp: Option<Timestamp> =
            sqlx::query_scalar("SELECT provider_updated_at FROM threads.pr_link")
                .fetch_one(fx.test.admin())
                .await
                .unwrap();
        assert_eq!(stamp, None);
        fx.close().await;
    }
}

/// A backfill (the open pull requests listed when GitHub is connected) updates the links that
/// exist, but links nothing new: Tasks applies its manual-link rule to every `threads.pr.linked`,
/// which could move a task on connect, and ADR-0035 links backfill items without rules.
#[tokio::test]
async fn a_backfill_updates_links_but_links_nothing_new() {
    let fx = Fx::new().await;
    let (key, branch) = branch_thread(&fx).await;
    let mut open = synced_pr(9, &branch, 5);
    open.origin = Origin::Backfill;
    apply(&fx, &open).await;
    assert!(prs_of(&fx, &key).await.is_empty());
    assert!(fx.events("threads.pr.linked").await.is_empty());

    // A link that exists still follows the backfilled state.
    let other = fx.start("work").await.summary.key;
    fx.service
        .link_pr(&fx.cx(member(1)), &other, pr(42))
        .await
        .unwrap();
    let mut merged = synced_pr(42, "t-205/fix-login", 6);
    merged.origin = Origin::Backfill;
    merged.state = PullRequestState::Closed;
    merged.merged = true;
    apply(&fx, &merged).await;
    assert_eq!(prs_of(&fx, &other).await[0].state, PrState::Merged);
    fx.close().await;
}

/// The consumer starts at the head of the log (a first run must not replay old pull requests
/// into links, and so into task moves) and parks an event that keeps failing.
#[test]
fn the_consumer_starts_at_the_head_and_parks_failures() {
    let spec = wrapt_threads::consumers::github_prs::consumer(&wrapt_threads::LateThreads::new());
    assert_eq!(spec.start, wrapt_events::StartFrom::Head);
    assert_eq!(spec.on_failure, wrapt_events::OnFailure::Park);
}

#[tokio::test]
async fn a_refused_or_invalid_link_never_reads_github() {
    let fx = Fx::new().await;
    let key = fx.start("work").await.summary.key;
    let ann = fx.cx(member(1));
    fx.service
        .add_member(
            &ann,
            &key,
            AddMember {
                user_id: user(4),
                role: MemberRole::Viewer,
            },
        )
        .await
        .unwrap();
    // A viewer and a stranger may not link.
    for who in [4, 5] {
        assert_eq!(
            fx.service
                .link_pr(&fx.cx(member(who)), &key, pr(2))
                .await
                .unwrap_err(),
            ThreadsError::Forbidden
        );
    }
    // Invalid input, even from the owner.
    for bad in [
        LinkPr { number: 0, ..pr(1) },
        LinkPr {
            repo: "acme/other".to_owned(),
            ..pr(1)
        },
        LinkPr {
            url: "javascript:alert(1)".to_owned(),
            ..pr(1)
        },
    ] {
        assert!(matches!(
            fx.service.link_pr(&ann, &key, bad).await.unwrap_err(),
            ThreadsError::Invalid(_)
        ));
    }
    // A thread they cannot see.
    fx.service
        .update(
            &ann,
            &key,
            wrapt_threads_api::ThreadPatch {
                private: Some(true),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .link_pr(&fx.cx(member(5)), &key, pr(3))
            .await
            .unwrap_err(),
        ThreadsError::NotFound
    );
    assert_eq!(
        fx.github_api.calls(),
        0,
        "GitHub is read only for an allowed, valid link"
    );
    fx.service.link_pr(&ann, &key, pr(1)).await.unwrap();
    assert_eq!(fx.github_api.calls(), 1);
    fx.close().await;
}

/// A manual link reads GitHub before its transaction, so an event consumed
/// between that read and the commit finds no link. The refresh after the commit reads GitHub again
/// and applies the newer state with the same guard.
#[tokio::test]
async fn an_event_consumed_while_a_link_is_made_is_not_lost() {
    let fx = Fx::new().await;
    let key = fx.start("work").await.summary.key;
    let ann = fx.cx(member(1));
    // The link reads the pull request open (10:05); it is merged at 10:07, just after that read.
    fx.github_api.script(synced_pr(42, "t-205/fix-login", 5));
    let mut merged = synced_pr(42, "t-205/fix-login", 7);
    merged.state = PullRequestState::Closed;
    merged.merged = true;
    *fx.github_api.then.lock().unwrap() = Some(merged.clone());
    // The merge event is consumed before the link commits: it finds no link to update.
    apply(&fx, &merged).await;
    let view = fx.service.link_pr(&ann, &key, pr(42)).await.unwrap();
    assert_eq!(view.state, PrState::Open, "the link stores what it read");
    fx.drain_jobs().await;
    let link = &prs_of(&fx, &key).await[0];
    assert_eq!(link.state, PrState::Merged);
    let stamp: Option<Timestamp> =
        sqlx::query_scalar("SELECT provider_updated_at FROM threads.pr_link")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(stamp, Some(at(7)));
    // GitHub is read once by the link and once by the refresh.
    assert_eq!(fx.github_api.calls(), 2);
    fx.close().await;
}

// ---- TC9a: review fixes ----

/// The threads of one task share the generated branch name, so a late event for a
/// pull request that closed before a thread was created does not link it to that thread.
#[tokio::test]
async fn a_pr_closed_before_the_thread_was_created_is_not_linked() {
    let fx = Fx::new().await;
    let (key, branch) = branch_thread(&fx).await;
    let mut old = synced_pr(9, &branch, 5);
    old.state = PullRequestState::Closed;
    old.merged = true;
    old.closed_at = Some("2020-01-01T00:00:00Z".parse().unwrap());
    apply(&fx, &old).await;
    assert!(prs_of(&fx, &key).await.is_empty());
    assert!(fx.events("threads.pr.linked").await.is_empty());

    // Closed after the thread was created: linked.
    let mut merged = synced_pr(10, &branch, 6);
    merged.state = PullRequestState::Closed;
    merged.merged = true;
    merged.closed_at = Some("2100-01-01T00:00:00Z".parse().unwrap());
    apply(&fx, &merged).await;
    let links = prs_of(&fx, &key).await;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].state, PrState::Merged);
}

/// GitHub's `updated_at` has one-second resolution; a second event of the same second
/// with another state still applies.
#[tokio::test]
async fn an_event_of_the_same_second_with_another_state_applies() {
    let fx = Fx::new().await;
    let key = fx.start("work").await.summary.key;
    fx.service
        .link_pr(&fx.cx(member(1)), &key, pr(42))
        .await
        .unwrap();
    let mut draft = synced_pr(42, "t-205/fix-login", 5);
    draft.draft = true;
    apply(&fx, &draft).await;
    assert!(prs_of(&fx, &key).await[0].draft);
    let ready = synced_pr(42, "t-205/fix-login", 5);
    apply(&fx, &ready).await;
    assert!(!prs_of(&fx, &key).await[0].draft);
    assert_eq!(fx.events("threads.pr.state_changed").await.len(), 2);
    // The same state again (a reconcile item of that second) announces nothing.
    apply(&fx, &ready).await;
    assert_eq!(fx.events("threads.pr.state_changed").await.len(), 2);
    fx.close().await;
}

/// A manual link stores the head branch GitHub named, even when the caller gave none.
#[tokio::test]
async fn a_manual_link_stores_the_head_branch_github_names() {
    let fx = Fx::new().await;
    let key = fx.start("work").await.summary.key;
    fx.github_api.script(synced_pr(42, "feat/from-github", 9));
    let mut input = pr(42);
    input.head_branch = None;
    let view = fx
        .service
        .link_pr(&fx.cx(member(1)), &key, input)
        .await
        .unwrap();
    assert_eq!(view.head_branch.as_deref(), Some("feat/from-github"));
    let payload: Value = fx.events("threads.pr.linked").await[0].get("payload");
    assert_eq!(payload["head_branch"], "feat/from-github");
    fx.close().await;
}

/// Following GitHub moves the thread's version but not its `updated_*` columns, which
/// the list, search and the sweeps read.
#[tokio::test]
async fn following_github_moves_the_version_only() {
    let fx = Fx::new().await;
    let (key, branch) = branch_thread(&fx).await;
    async fn stamps(fx: &Fx, key: &str) -> (i64, Timestamp, Uuid) {
        let row = sqlx::query(
            "SELECT version, updated_at, updated_by FROM threads.thread WHERE number = $1",
        )
        .bind(key.trim_start_matches("TH-").parse::<i64>().unwrap())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        (
            row.get("version"),
            row.get("updated_at"),
            row.get("updated_by"),
        )
    }
    let before = stamps(&fx, &key).await;
    apply(&fx, &synced_pr(9, &branch, 5)).await;
    let mut merged = synced_pr(9, &branch, 6);
    merged.state = PullRequestState::Closed;
    merged.merged = true;
    apply(&fx, &merged).await;
    let after = stamps(&fx, &key).await;
    assert_eq!(after.0, before.0 + 2, "linked, then merged");
    assert_eq!((after.1, after.2), (before.1, before.2));
}

/// The events the consumer emits carry the synced event as their cause and its
/// correlation id (ADR-0006).
#[tokio::test]
async fn the_consumer_events_carry_their_cause() {
    let fx = Fx::new().await;
    let (_, branch) = branch_thread(&fx).await;
    let opened = event_of(&synced_pr(9, &branch, 5));
    wrapt_threads::consumers::github_prs::handle(&fx.deps, &opened)
        .await
        .unwrap();
    let mut merged = synced_pr(9, &branch, 6);
    merged.state = PullRequestState::Closed;
    merged.merged = true;
    let merged = event_of(&merged);
    wrapt_threads::consumers::github_prs::handle(&fx.deps, &merged)
        .await
        .unwrap();
    for (kind, cause) in [
        ("threads.pr.linked", &opened),
        ("threads.pr.state_changed", &merged),
    ] {
        let events = fx.events(kind).await;
        assert_eq!(events.len(), 1, "{kind}");
        assert_eq!(
            events[0].get::<Option<Uuid>, _>("causation_id"),
            Some(cause.id.as_uuid()),
            "{kind}"
        );
        assert_eq!(
            events[0].get::<Uuid, _>("correlation_id"),
            cause.correlation_id.as_uuid(),
            "{kind}"
        );
    }
}

// ---------------------------------------------------------------- TC9b: check suites

/// A check suite of `acme/app` on `head_sha`, updated at `minute`.
fn suite(
    id: u64,
    head_sha: &str,
    status: &str,
    conclusion: Option<&str>,
    runs: u64,
    minute: u32,
) -> GithubCheckSuiteSyncedV1 {
    GithubCheckSuiteSyncedV1 {
        connection_id: Uuid::from_u128(1),
        installation_id: Some(1),
        repository: GithubRepository {
            id: 77,
            full_name: "acme/app".to_owned(),
            default_branch: "main".to_owned(),
            private: true,
        },
        head_sha: head_sha.to_owned(),
        suite_id: id,
        app: Some("github-actions".to_owned()),
        status: status.to_owned(),
        conclusion: conclusion.map(str::to_owned),
        latest_check_runs_count: runs,
        updated_at: at(minute),
        origin: Origin::Webhook,
        delivery_id: Some("d-1".to_owned()),
    }
}

fn passed(id: u64, head_sha: &str, minute: u32) -> GithubCheckSuiteSyncedV1 {
    suite(id, head_sha, "completed", Some("success"), 3, minute)
}

fn failed(id: u64, head_sha: &str, minute: u32) -> GithubCheckSuiteSyncedV1 {
    suite(id, head_sha, "completed", Some("failure"), 3, minute)
}

fn suite_event(suite: &GithubCheckSuiteSyncedV1) -> Event {
    let mut event = event_of(&synced_pr(1, "x", 0));
    event.event_type = "integrations.github_check_suite.synced".to_owned();
    event.payload = serde_json::to_value(suite).unwrap();
    event
}

async fn apply_suite(fx: &Fx, suite: &GithubCheckSuiteSyncedV1) {
    wrapt_threads::consumers::github_check_suites::handle(&fx.deps, &suite_event(suite))
        .await
        .unwrap();
}

/// A thread of Ann's with pull request #42 linked by hand; GitHub names its head `sha-9`. The
/// read of the head's check suites is queued, not run.
async fn linked(fx: &Fx) -> String {
    let key = fx.start("work").await.summary.key;
    fx.github_api.script(synced_pr(42, "t-205/fix-login", 9));
    fx.service
        .link_pr(&fx.cx(member(1)), &key, pr(42))
        .await
        .unwrap();
    key
}

async fn chip(fx: &Fx, key: &str) -> (PrStatus, PrChecks) {
    let pr = prs_of(fx, key).await.remove(0);
    (pr.status, pr.checks)
}

fn counts(total: u32, failed: u32, pending: u32) -> PrChecks {
    PrChecks {
        total,
        failed,
        pending,
    }
}

#[tokio::test]
async fn each_row_of_the_derived_status() {
    let fx = Fx::new().await;
    let key = linked(&fx).await;
    // No suite reported: open.
    assert_eq!(chip(&fx, &key).await, (PrStatus::Open, counts(0, 0, 0)));
    // A suite that has not finished: pending.
    apply_suite(&fx, &suite(1, "sha-9", "in_progress", None, 3, 10)).await;
    assert_eq!(
        chip(&fx, &key).await,
        (PrStatus::ChecksPending, counts(1, 0, 1))
    );
    // It passed, but the head's suites were not all read yet: still pending, never ready.
    apply_suite(&fx, &passed(1, "sha-9", 11)).await;
    assert_eq!(
        chip(&fx, &key).await,
        (PrStatus::ChecksPending, counts(1, 0, 0))
    );
    // Once every suite of the head was read: ready.
    fx.github_api
        .script_suites("acme/app", "sha-9", vec![passed(1, "sha-9", 11)]);
    fx.drain_jobs().await;
    assert_eq!(chip(&fx, &key).await, (PrStatus::Ready, counts(1, 0, 0)));
    // A failed suite: checks failed, with the counts the chip says ("1 of 2 checks failed").
    apply_suite(&fx, &failed(2, "sha-9", 12)).await;
    assert_eq!(
        chip(&fx, &key).await,
        (PrStatus::ChecksFailed, counts(2, 1, 0))
    );
    // The pull request's own state comes first: draft, then closed, then merged.
    let mut draft = synced_pr(42, "t-205/fix-login", 9);
    draft.draft = true;
    draft.updated_at = at(13);
    apply(&fx, &draft).await;
    assert_eq!(chip(&fx, &key).await.0, PrStatus::Draft);
    let mut closed = draft.clone();
    closed.state = PullRequestState::Closed;
    closed.updated_at = at(14);
    apply(&fx, &closed).await;
    assert_eq!(chip(&fx, &key).await.0, PrStatus::Closed);
    let mut merged = closed.clone();
    merged.merged = true;
    merged.updated_at = at(15);
    apply(&fx, &merged).await;
    assert_eq!(chip(&fx, &key).await.0, PrStatus::Merged);
    // The thread's detail shows the same.
    let detail = fx.service.get(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(detail.pull_requests[0].status, PrStatus::Merged);
    fx.close().await;
}

#[tokio::test]
async fn mixed_suites_give_checks_failed() {
    let fx = Fx::new().await;
    let key = linked(&fx).await;
    fx.drain_jobs().await;
    apply_suite(&fx, &passed(1, "sha-9", 10)).await;
    apply_suite(&fx, &failed(2, "sha-9", 10)).await;
    assert_eq!(
        chip(&fx, &key).await,
        (PrStatus::ChecksFailed, counts(2, 1, 0))
    );
    fx.close().await;
}

#[tokio::test]
async fn a_same_sha_rerun_moves_from_failed_to_pending_to_passed() {
    let fx = Fx::new().await;
    let key = linked(&fx).await;
    fx.drain_jobs().await;
    apply_suite(&fx, &failed(1, "sha-9", 10)).await;
    assert_eq!(chip(&fx, &key).await.0, PrStatus::ChecksFailed);
    apply_suite(&fx, &suite(1, "sha-9", "queued", None, 3, 11)).await;
    assert_eq!(
        chip(&fx, &key).await,
        (PrStatus::ChecksPending, counts(1, 0, 1))
    );
    apply_suite(&fx, &passed(1, "sha-9", 12)).await;
    assert_eq!(chip(&fx, &key).await, (PrStatus::Ready, counts(1, 0, 0)));
    fx.close().await;
}

#[tokio::test]
async fn an_older_suite_event_is_ignored() {
    let fx = Fx::new().await;
    let key = linked(&fx).await;
    fx.drain_jobs().await;
    apply_suite(&fx, &passed(1, "sha-9", 12)).await;
    apply_suite(&fx, &failed(1, "sha-9", 10)).await;
    assert_eq!(chip(&fx, &key).await.0, PrStatus::Ready);
    // At one provider second, a finished suite is not undone by a running one.
    apply_suite(&fx, &suite(1, "sha-9", "in_progress", None, 3, 12)).await;
    assert_eq!(chip(&fx, &key).await.0, PrStatus::Ready);
    fx.close().await;
}

#[tokio::test]
async fn a_suite_with_no_runs_is_ignored() {
    let fx = Fx::new().await;
    let key = linked(&fx).await;
    fx.drain_jobs().await;
    apply_suite(&fx, &passed(1, "sha-9", 10)).await;
    // Some apps leave a suite without runs queued for ever.
    apply_suite(&fx, &suite(2, "sha-9", "queued", None, 0, 11)).await;
    assert_eq!(chip(&fx, &key).await, (PrStatus::Ready, counts(1, 0, 0)));
    fx.close().await;
}

#[tokio::test]
async fn a_suite_of_another_commit_or_repo_changes_nothing() {
    let fx = Fx::new().await;
    let key = linked(&fx).await;
    fx.drain_jobs().await;
    apply_suite(&fx, &failed(1, "sha-other", 10)).await;
    let mut elsewhere = failed(2, "sha-9", 10);
    elsewhere.repository.full_name = "acme/web".to_owned();
    apply_suite(&fx, &elsewhere).await;
    assert_eq!(chip(&fx, &key).await, (PrStatus::Open, counts(0, 0, 0)));
    fx.close().await;
}

#[tokio::test]
async fn a_new_head_drops_the_old_suites() {
    let fx = Fx::new().await;
    let key = linked(&fx).await;
    fx.drain_jobs().await;
    apply_suite(&fx, &failed(1, "sha-9", 10)).await;
    assert_eq!(chip(&fx, &key).await.0, PrStatus::ChecksFailed);
    // A push moves the head to sha-12.
    apply(&fx, &synced_pr(42, "t-205/fix-login", 12)).await;
    assert_eq!(chip(&fx, &key).await, (PrStatus::Open, counts(0, 0, 0)));
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.pr_check_suite")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(left, 0, "the old head's suites are gone");
    // A late event of the old head changes nothing.
    apply_suite(&fx, &failed(3, "sha-9", 13)).await;
    assert_eq!(chip(&fx, &key).await.0, PrStatus::Open);
    fx.close().await;
}

/// Revision 4: suites that ran before the link are read from GitHub, and the head is never ready
/// before that read.
#[tokio::test]
async fn a_failed_suite_that_predates_the_link_fails_once_hydrated() {
    let fx = Fx::new().await;
    fx.github_api
        .script_suites("acme/app", "sha-9", vec![failed(1, "sha-9", 5)]);
    let key = linked(&fx).await;
    // A passing suite reported between the link and the read: pending, never ready.
    apply_suite(&fx, &passed(2, "sha-9", 10)).await;
    assert_eq!(
        chip(&fx, &key).await,
        (PrStatus::ChecksPending, counts(1, 0, 0))
    );
    fx.drain_jobs().await;
    assert!(fx.github_api.suite_reads() >= 1);
    assert_eq!(
        chip(&fx, &key).await,
        (PrStatus::ChecksFailed, counts(2, 1, 0))
    );
    let hydrated: Option<String> =
        sqlx::query_scalar("SELECT checks_hydrated_sha FROM threads.pr_link")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(hydrated.as_deref(), Some("sha-9"));
    fx.close().await;
}

/// The read does not undo a newer suite the consumer applied between GitHub's answer and the
/// read's transaction (the same `updated_at` guard).
#[tokio::test]
async fn the_read_keeps_a_newer_suite() {
    let fx = Fx::new().await;
    fx.github_api.script_suites(
        "acme/app",
        "sha-9",
        vec![suite(1, "sha-9", "in_progress", None, 3, 5)],
    );
    let key = linked(&fx).await;
    apply_suite(&fx, &passed(1, "sha-9", 10)).await;
    fx.drain_jobs().await;
    assert_eq!(chip(&fx, &key).await, (PrStatus::Ready, counts(1, 0, 0)));
    fx.close().await;
}

/// Revision 4: a new head is read again, and the pull request is not ready until it has been.
#[tokio::test]
async fn a_new_head_is_read_again_and_not_ready_before() {
    let fx = Fx::new().await;
    fx.github_api
        .script_suites("acme/app", "sha-9", vec![passed(1, "sha-9", 5)]);
    let key = linked(&fx).await;
    fx.drain_jobs().await;
    assert_eq!(chip(&fx, &key).await.0, PrStatus::Ready);
    let reads = fx.github_api.suite_reads();
    apply(&fx, &synced_pr(42, "t-205/fix-login", 12)).await;
    apply_suite(&fx, &passed(2, "sha-12", 13)).await;
    assert_eq!(chip(&fx, &key).await.0, PrStatus::ChecksPending);
    fx.github_api
        .script_suites("acme/app", "sha-12", vec![passed(2, "sha-12", 13)]);
    fx.drain_jobs().await;
    assert_eq!(fx.github_api.suite_reads(), reads + 1);
    assert_eq!(chip(&fx, &key).await, (PrStatus::Ready, counts(1, 0, 0)));
    fx.close().await;
}

/// A head whose read keeps failing stays unhydrated: never ready.
#[tokio::test]
async fn a_failed_read_leaves_the_head_unhydrated() {
    let fx = Fx::new().await;
    fx.github_api
        .suites_fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let key = linked(&fx).await;
    apply_suite(&fx, &passed(1, "sha-9", 10)).await;
    fx.drain_jobs().await;
    assert!(fx.github_api.suite_reads() >= 1);
    assert_eq!(chip(&fx, &key).await.0, PrStatus::ChecksPending);
    fx.close().await;
}

/// A link stores the pull request's base
/// branch, for the popover's `head → base` and "Merged into <base>", and follows it.
#[tokio::test]
async fn a_link_stores_and_follows_the_base_branch() {
    let fx = Fx::new().await;
    let key = fx.start("work").await.summary.key;
    let mut live = synced_pr(42, "t-205/fix-login", 9);
    live.base_ref = "release/1.2".to_owned();
    fx.github_api.script(live);
    let view = fx
        .service
        .link_pr(&fx.cx(member(1)), &key, pr(42))
        .await
        .unwrap();
    assert_eq!(view.base_ref.as_deref(), Some("release/1.2"));
    apply(&fx, &synced_pr(42, "t-205/fix-login", 12)).await;
    assert_eq!(prs_of(&fx, &key).await[0].base_ref.as_deref(), Some("main"));
    // A pull request linked by its branch has it too.
    let (other, branch) = branch_thread(&fx).await;
    let mut opened = synced_pr(9, &branch, 5);
    opened.base_ref = "staging".to_owned();
    apply(&fx, &opened).await;
    assert_eq!(
        prs_of(&fx, &other).await[0].base_ref.as_deref(),
        Some("staging")
    );
    fx.close().await;
}

/// A head that moves away and back is not hydrated again until it is read
/// again; its earlier suites were dropped with the move.
#[tokio::test]
async fn a_head_that_moves_back_is_not_hydrated_until_read_again() {
    let fx = Fx::new().await;
    fx.github_api
        .script_suites("acme/app", "sha-9", vec![failed(1, "sha-9", 5)]);
    let key = linked(&fx).await;
    fx.drain_jobs().await;
    assert_eq!(chip(&fx, &key).await.0, PrStatus::ChecksFailed);
    apply(&fx, &synced_pr(42, "t-205/fix-login", 12)).await;
    let mut back = synced_pr(42, "t-205/fix-login", 13);
    back.head_sha = "sha-9".to_owned();
    apply(&fx, &back).await;
    apply_suite(&fx, &passed(2, "sha-9", 14)).await;
    assert_eq!(chip(&fx, &key).await.0, PrStatus::ChecksPending);
    fx.drain_jobs().await;
    assert_eq!(
        chip(&fx, &key).await,
        (PrStatus::ChecksFailed, counts(2, 1, 0))
    );
    fx.close().await;
}

/// The view reads each link and its head's suites in one statement, so a head
/// that moves between two reads can never pair one head's hydration with another's suites.
#[tokio::test]
async fn the_view_reads_links_and_suites_in_one_statement() {
    let fx = Fx::new().await;
    let key = linked(&fx).await;
    fx.drain_jobs().await;
    apply_suite(&fx, &passed(1, "sha-9", 10)).await;
    let capture = wrapt_testkit::statements::capture();
    let links = fx.service.prs(&fx.cx(member(1)), &key).await.unwrap();
    let statements = capture.finish();
    assert_eq!(links[0].status, PrStatus::Ready);
    let reads: Vec<&String> = statements
        .iter()
        .filter(|s| s.contains("pr_link") || s.contains("pr_check_suite"))
        .collect();
    assert_eq!(reads.len(), 1, "{reads:#?}");
    assert!(reads[0].contains("pr_check_suite"), "{reads:#?}");
    fx.close().await;
}

/// A head left unhydrated (its read gave up, or the link predates TC9b) is read again when a
/// suite of it is reported, so it can become ready.
#[tokio::test]
async fn a_suite_of_an_unhydrated_head_reads_it_again() {
    let fx = Fx::new().await;
    fx.github_api
        .suites_fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let key = linked(&fx).await;
    fx.drain_jobs().await;
    fx.github_api
        .suites_fail
        .store(false, std::sync::atomic::Ordering::SeqCst);
    fx.github_api
        .script_suites("acme/app", "sha-9", vec![passed(1, "sha-9", 10)]);
    apply_suite(&fx, &passed(1, "sha-9", 10)).await;
    assert_eq!(chip(&fx, &key).await.0, PrStatus::ChecksPending);
    fx.drain_jobs().await;
    assert_eq!(chip(&fx, &key).await.0, PrStatus::Ready);
    fx.close().await;
}

/// A repository no connection covers has nothing to read: the head is hydrated with what the
/// events bring.
#[tokio::test]
async fn a_head_github_knows_nothing_of_is_hydrated_empty() {
    let fx = Fx::new().await;
    let key = linked(&fx).await;
    fx.drain_jobs().await;
    assert_eq!(chip(&fx, &key).await.0, PrStatus::Open);
    apply_suite(&fx, &passed(1, "sha-9", 10)).await;
    assert_eq!(chip(&fx, &key).await.0, PrStatus::Ready);
    fx.close().await;
}

/// A pull request linked by its branch is read too.
#[tokio::test]
async fn an_automatic_link_reads_the_head_suites() {
    let fx = Fx::new().await;
    let (key, branch) = branch_thread(&fx).await;
    fx.github_api
        .script_suites("acme/app", "sha-5", vec![failed(1, "sha-5", 4)]);
    apply(&fx, &synced_pr(9, &branch, 5)).await;
    fx.drain_jobs().await;
    assert_eq!(
        chip(&fx, &key).await,
        (PrStatus::ChecksFailed, counts(1, 1, 0))
    );
    fx.close().await;
}

/// A change of the chip moves the thread's version and emits `threads.pr.checks_changed`, caused
/// by the synced event; a suite that changes nothing the chip shows emits nothing.
#[tokio::test]
async fn a_chip_change_is_announced_once() {
    let fx = Fx::new().await;
    let key = linked(&fx).await;
    fx.drain_jobs().await;
    let before = thread_version(&fx, &key).await;
    let first = suite_event(&failed(1, "sha-9", 10));
    wrapt_threads::consumers::github_check_suites::handle(&fx.deps, &first)
        .await
        .unwrap();
    // A replay of the same event, and an older one, change nothing.
    wrapt_threads::consumers::github_check_suites::handle(&fx.deps, &first)
        .await
        .unwrap();
    apply_suite(&fx, &passed(1, "sha-9", 9)).await;
    assert_eq!(thread_version(&fx, &key).await, before + 1);
    let events = fx.events("threads.pr.checks_changed").await;
    assert_eq!(events.len(), 1);
    let payload: Value = events[0].get("payload");
    assert_eq!(payload["status"], "checks_failed");
    assert_eq!(payload["previous_status"], "open");
    assert_eq!(payload["head_sha"], "sha-9");
    assert_eq!(
        payload["checks"],
        json!({"total": 1, "failed": 1, "pending": 0})
    );
    assert_eq!(
        events[0].get::<Option<Uuid>, _>("causation_id"),
        Some(first.id.as_uuid())
    );
    fx.close().await;
}

/// The consumer starts at the head of the log and parks an event that keeps failing, as
/// `threads.github_prs` does.
#[test]
fn the_check_suite_consumer_starts_at_the_head_and_parks_failures() {
    let spec =
        wrapt_threads::consumers::github_check_suites::consumer(&wrapt_threads::LateThreads::new());
    assert_eq!(spec.start, wrapt_events::StartFrom::Head);
    assert_eq!(spec.on_failure, wrapt_events::OnFailure::Park);
}

/// A consumer that cannot queue the read of a head's check suites (no jobs handle bound yet)
/// fails retryably instead of recording the event as applied with the head never read: for a suite
/// of an unhydrated head, a head that moved and an automatic link. A retry once the handle is bound
/// applies the event.
#[tokio::test]
async fn a_consumer_with_no_jobs_handle_retries_rather_than_skip_the_read() {
    let fx = Fx::new().await;
    let mut unbound = fx.deps.clone();
    unbound.jobs = wrapt_jobs::LateJobs::new();
    let retryable = wrapt_events::HandlerError::retryable("the threads store is unavailable");

    // A suite of a head that was never read.
    let key = linked(&fx).await;
    let event = suite_event(&failed(1, "sha-9", 10));
    assert_eq!(
        wrapt_threads::consumers::github_check_suites::handle(&unbound, &event).await,
        Err(retryable.clone())
    );
    assert_eq!(chip(&fx, &key).await, (PrStatus::Open, counts(0, 0, 0)));
    wrapt_threads::consumers::github_check_suites::handle(&fx.deps, &event)
        .await
        .unwrap();
    assert_eq!(
        chip(&fx, &key).await,
        (PrStatus::ChecksFailed, counts(1, 1, 0))
    );

    // A new head.
    let moved = event_of(&synced_pr(42, "t-205/fix-login", 12));
    assert_eq!(
        wrapt_threads::consumers::github_prs::handle(&unbound, &moved).await,
        Err(retryable.clone())
    );
    assert_eq!(
        chip(&fx, &key).await,
        (PrStatus::ChecksFailed, counts(1, 1, 0))
    );
    wrapt_threads::consumers::github_prs::handle(&fx.deps, &moved)
        .await
        .unwrap();
    // The new head's suites are not read yet.
    assert_eq!(chip(&fx, &key).await, (PrStatus::Open, counts(0, 0, 0)));

    // An automatic link.
    let (auto, branch) = branch_thread(&fx).await;
    let opened = event_of(&synced_pr(9, &branch, 5));
    assert_eq!(
        wrapt_threads::consumers::github_prs::handle(&unbound, &opened).await,
        Err(retryable)
    );
    assert!(prs_of(&fx, &auto).await.is_empty());
    wrapt_threads::consumers::github_prs::handle(&fx.deps, &opened)
        .await
        .unwrap();
    assert_eq!(prs_of(&fx, &auto).await.len(), 1);
    fx.close().await;
}

/// A suite read without an App installation (a personal token) carries no installation
/// id; the consumer applies it all the same, whether the field is `null` or absent.
#[tokio::test]
async fn a_suite_without_an_installation_is_applied() {
    let fx = Fx::new().await;
    let key = linked(&fx).await;
    let mut event = suite_event(&GithubCheckSuiteSyncedV1 {
        installation_id: None,
        ..failed(1, "sha-9", 10)
    });
    event
        .payload
        .as_object_mut()
        .unwrap()
        .remove("installation_id");
    wrapt_threads::consumers::github_check_suites::handle(&fx.deps, &event)
        .await
        .unwrap();
    assert_eq!(
        chip(&fx, &key).await,
        (PrStatus::ChecksFailed, counts(1, 1, 0))
    );
    fx.close().await;
}
