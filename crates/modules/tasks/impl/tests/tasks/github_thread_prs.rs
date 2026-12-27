//! `tasks.thread_prs` (plan D6): `threads.pr.linked` links the pull request to the
//! tasks the thread works on, as an explicit closing link of source `thread`.
use crate::support::{github::G, member};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::refs::Ref;
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_tasks::SCHEMA;
use wrapt_tasks_api::Task;

const REPO: &str = "acme-example/app";

/// A thread entity (`TH-n`, graph row only) that `works_on` the given tasks.
async fn thread_working_on(g: &G, number: i64, tasks: &[&Task]) -> Uuid {
    let admin = g.fx.test.admin();
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO graph.prefix (prefix, module, entity_type, autodetect) VALUES ('TH','threads','thread',true) ON CONFLICT DO NOTHING")
        .execute(admin)
        .await
        .unwrap();
    sqlx::query("INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility) VALUES ($1,'TH',$2,'threads','thread','Fictional session','org')")
        .bind(id)
        .bind(number)
        .execute(admin)
        .await
        .unwrap();
    for task in tasks {
        sqlx::query("INSERT INTO graph.link (id, from_id, to_id, kind, source, created_by, created_via) VALUES ($1,$2,$3,'works_on','user',$4,'{\"type\":\"user\"}')")
            .bind(Uuid::now_v7())
            .bind(id)
            .bind(task.id.as_uuid())
            .bind(crate::support::user(1).as_uuid())
            .execute(admin)
            .await
            .unwrap();
    }
    id
}

fn linked_payload(number: i64) -> Value {
    json!({
        "pr_id": Uuid::now_v7(),
        "repo": REPO,
        "number": number,
        "url": format!("https://github.com/{REPO}/pull/{number}"),
        "head_branch": "maya/widget",
        "state": "open",
        "by": crate::support::user(1).to_string(),
    })
}

async fn emit_linked(g: &G, thread: Uuid, number: i64) -> wrapt_events::EventId {
    let cx = g.fx.cx(member(1));
    let mut tx = Tx::begin(g.fx.test.db(), SCHEMA, &cx).await.unwrap();
    let draft = EventDraft::new(
        "threads.pr.linked",
        Subject {
            reference: "TH-1".parse::<Ref>().unwrap(),
            id: thread,
            version: None,
        },
        &linked_payload(number),
        AclSnapshot::org(),
    )
    .unwrap();
    let id = g.events.emit_platform(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
    id
}

fn plain(over: &Value) -> Value {
    let mut item = G::item("pr_opened", &[], &json!({"title": "Add widget"}));
    for (k, v) in over.as_object().cloned().unwrap_or_default() {
        item[k] = v;
    }
    item
}

async fn rows(g: &G, task: &Task) -> Vec<(i32, String, bool, bool)> {
    sqlx::query("SELECT number,source,closing,explicit FROM tasks.code_link WHERE task_id=$1 AND removed_at IS NULL ORDER BY number")
        .bind(task.id.as_uuid())
        .fetch_all(g.fx.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get("number"), r.get("source"), r.get("closing"), r.get("explicit")))
        .collect()
}

#[test]
fn the_consumer_listens_to_pr_linked_only() {
    let spec = wrapt_tasks::thread_prs_consumer(wrapt_tasks::LateTasks::new());
    assert_eq!(spec.name, "tasks.thread_prs");
    assert!(matches!(
        spec.filter,
        wrapt_events::EventFilter::Types(ref t) if t == &["threads.pr.linked"]
    ));
}

#[test]
fn the_threads_payload_parses_with_tasks_minimal_view() {
    let sent = wrapt_threads_api::PrLinkedV1 {
        pr_id: Uuid::now_v7(),
        repo: REPO.into(),
        number: 418,
        url: "https://github.com/acme-example/app/pull/418".into(),
        head_branch: Some("maya/widget".into()),
        state: wrapt_threads_api::PrState::Open,
        by: Some(Uuid::now_v7()),
    };
    let parsed =
        wrapt_tasks::github::threads::PrLinked::from_value(serde_json::to_value(&sent).unwrap())
            .unwrap();
    assert_eq!((parsed.repo.as_str(), parsed.number), (REPO, 418));
}

#[tokio::test]
async fn a_linked_pr_reaches_every_task_the_thread_works_on() {
    let g = G::with_threads().await;
    let a = g.task("First").await;
    let b = g.task("Second").await;
    let c = g.task("Unrelated").await;
    let thread = thread_working_on(&g, 1, &[&a, &b]).await;
    g.fx.github.set(REPO, 418, plain(&json!({})));
    emit_linked(&g, thread, 418).await;
    g.drain().await;
    for task in [&a, &b] {
        assert_eq!(
            rows(&g, task).await,
            [(418, "thread".to_owned(), true, true)]
        );
        assert_eq!(g.status(&task.key).await, "in_review");
    }
    assert!(rows(&g, &c).await.is_empty());
    assert_eq!(g.status(&c.key).await, "todo");
    // The actor is the Threads component; the move says the PR was linked.
    let actors: Vec<Value> =
        g.fx.events("tasks.code_link.added")
            .await
            .iter()
            .map(|r| r.get("actor"))
            .collect();
    assert_eq!(actors.len(), 2);
    for actor in actors {
        assert_eq!(actor["type"], "system");
        assert_eq!(actor["component"], "threads");
    }
    let status = g.payloads("tasks.task.status_changed").await;
    assert_eq!(status.len(), 2);
    assert!(status.iter().all(|p| p["cause"]["event"] == "linked"));
}

#[tokio::test]
async fn an_unavailable_provider_is_retried_and_succeeds_later() {
    let g = G::with_threads().await;
    let a = g.task("Retry").await;
    let thread = thread_working_on(&g, 1, &[&a]).await;
    g.fx.github.set(REPO, 418, plain(&json!({})));
    g.fx.github.fail_next(2);
    emit_linked(&g, thread, 418).await;
    // Two failed attempts, then the third succeeds: nothing is parked.
    g.drain().await;
    assert_eq!(g.fx.github.calls().len(), 3);
    assert_eq!(rows(&g, &a).await.len(), 1);
    assert_eq!(g.status(&a.key).await, "in_review");
}

#[tokio::test]
async fn a_provider_that_stays_down_parks_the_event_without_linking_anything() {
    let g = G::with_threads().await;
    let a = g.task("Down").await;
    let thread = thread_working_on(&g, 1, &[&a]).await;
    g.fx.github.set(REPO, 418, plain(&json!({})));
    g.fx.github.unavailable();
    emit_linked(&g, thread, 418).await;
    let report = wrapt_testkit::events::drain(&g.events, g.fx.test.db())
        .await
        .unwrap();
    assert_eq!(report.parked["tasks.thread_prs"], 1, "{report:?}");
    assert!(rows(&g, &a).await.is_empty());
    assert_eq!(g.status(&a.key).await, "todo");
}

#[tokio::test]
async fn a_pull_request_the_app_cannot_see_is_skipped() {
    let g = G::with_threads().await;
    let a = g.task("Invisible").await;
    let thread = thread_working_on(&g, 1, &[&a]).await;
    emit_linked(&g, thread, 999).await;
    g.drain().await;
    assert!(rows(&g, &a).await.is_empty());
    assert_eq!(g.status(&a.key).await, "todo");
}

#[tokio::test]
async fn a_thread_without_tasks_links_nothing_and_a_replay_adds_nothing() {
    let g = G::with_threads().await;
    let a = g.task("Replay").await;
    let lonely = thread_working_on(&g, 2, &[]).await;
    g.fx.github.set(REPO, 418, plain(&json!({})));
    emit_linked(&g, lonely, 418).await;
    g.drain().await;
    assert!(rows(&g, &a).await.is_empty());
    let thread = thread_working_on(&g, 3, &[&a]).await;
    emit_linked(&g, thread, 418).await;
    g.drain().await;
    let world = g.world().await;
    // The same event again (the cursor goes back to the start), then a new event for the PR.
    wrapt_testkit::events::replay(&g.events, g.fx.test.db(), "tasks.thread_prs")
        .await
        .unwrap();
    emit_linked(&g, thread, 418).await;
    g.drain().await;
    assert_eq!(rows(&g, &a).await.len(), 1);
    assert_eq!(g.world().await["links"], world["links"]);
    assert_eq!(g.payloads("tasks.code_link.added").await.len(), 1);
}
