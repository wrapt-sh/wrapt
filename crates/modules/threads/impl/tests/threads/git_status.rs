//! Live git status (program threads-composer, TC8): the `git.status` event threadd sends in the
//! ordinary batch is stored as `threads.thread.git`, served as `Thread.git`, and announced by a
//! `threads.thread.updated {changes: {git}}` that carries per-repo totals only, and only when the
//! totals change.

use serde_json::{Value, json};
use sqlx::Row;
use wrapt_core::Timestamp;
use wrapt_threads::sandbox;
use wrapt_threads_api::GitFileStatus;
use wrapt_threads_api::internal::{EventBatchAck, NewEvent};

use super::stream::{batch, ev, live};
use super::support::*;

const T0: i64 = 1_800_000_000;

/// A `git.status` event reported at `T0 + at` seconds.
fn report(at: i64, repos: Value) -> NewEvent {
    let mut e = ev("git.status", json!({}));
    e.data["repos"] = repos;
    e.at = Timestamp::from_jiff(jiff::Timestamp::from_second(T0 + at).unwrap());
    e
}

/// One repo of a report: its totals are the sum of the listed files.
fn repo(files: &[(&str, i64, i64, &str)], ahead: i64) -> Value {
    let adds: i64 = files.iter().map(|f| f.1).sum();
    let dels: i64 = files.iter().map(|f| f.2).sum();
    json!({
        "repo": "acme/app", "branch": "feature-x", "ahead": ahead,
        "files_changed": files.len(), "additions": adds, "deletions": dels,
        "files": files.iter().map(|f| json!({
            "path": f.0, "additions": f.1, "deletions": f.2, "status": f.3
        })).collect::<Vec<_>>(),
        "more": 0
    })
}

/// Sets the capabilities the fixture machine announced.
async fn announce(fx: &Fx, capabilities: &[&str]) {
    sqlx::query("UPDATE threads.sandbox SET machine = $1")
        .bind(json!({"id": "m-fictional-1", "capabilities": capabilities}))
        .execute(fx.test.admin())
        .await
        .unwrap();
}

/// A live `TH-1` on a machine that announced `git_status_v1`.
async fn ready(fx: &Fx) {
    live(fx).await;
    announce(fx, &["git_status_v1"]).await;
}

async fn send(fx: &Fx, generation: u64, events: Vec<NewEvent>) -> EventBatchAck {
    sandbox::ingest(&fx.deps, "th-1", &batch(generation, events))
        .await
        .unwrap()
}

/// The `threads.thread.updated` payloads that carry a `git` change, in outbox order.
async fn updates(fx: &Fx) -> Vec<Value> {
    fx.events("threads.thread.updated")
        .await
        .iter()
        .map(|r| r.get::<Value, _>("payload"))
        .filter(|p| p["changes"].get("git").is_some())
        .collect()
}

async fn stored_git(fx: &Fx) -> Option<Value> {
    sqlx::query_scalar("SELECT git FROM threads.thread WHERE number = 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn dirty(fx: &Fx) -> bool {
    sqlx::query_scalar("SELECT dirty FROM threads.sandbox")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn served(fx: &Fx) -> Option<wrapt_threads_api::ThreadGit> {
    fx.service.get(&fx.cx(member(1)), "TH-1").await.unwrap().git
}

async fn count(fx: &Fx, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_report_is_stored_served_and_never_written_to_the_event_log() {
    let fx = Fx::new().await;
    ready(&fx).await;
    assert_eq!(served(&fx).await, None);
    let seq = count(&fx, "SELECT last_seq FROM threads.thread").await;
    let events = count(&fx, "SELECT count(*) FROM threads.event").await;
    let ack = send(
        &fx,
        1,
        vec![report(
            0,
            json!([repo(&[("src/a.rs", 10, 2, "modified")], 0)]),
        )],
    )
    .await;
    assert_eq!(ack.assigned.len(), 1);
    assert_eq!(ack.assigned[0].seq, None);
    assert_eq!(count(&fx, "SELECT last_seq FROM threads.thread").await, seq);
    assert_eq!(
        count(&fx, "SELECT count(*) FROM threads.event").await,
        events
    );
    assert_eq!(
        count(&fx, "SELECT count(*) FROM threads.event_receipt").await,
        0
    );
    assert!(stored_git(&fx).await.is_some());
    let git = served(&fx).await.expect("served");
    assert_eq!(git.repos.len(), 1);
    assert_eq!(git.repos[0].repo, "acme/app");
    assert_eq!(git.repos[0].branch.as_deref(), Some("feature-x"));
    assert_eq!(git.repos[0].files[0].path, "src/a.rs");
    assert_eq!(git.repos[0].files[0].status, GitFileStatus::Modified);
    assert_eq!((git.repos[0].additions, git.repos[0].deletions), (10, 2));
    assert!(fx.sink.seqs().is_empty());
}

#[tokio::test]
async fn the_first_report_emits_the_totals_without_files() {
    let fx = Fx::new().await;
    ready(&fx).await;
    send(
        &fx,
        1,
        vec![report(
            0,
            json!([repo(&[("src/a.rs", 10, 2, "modified")], 1)]),
        )],
    )
    .await;
    let u = updates(&fx).await;
    assert_eq!(u.len(), 1);
    let changes = u[0]["changes"].as_object().unwrap();
    assert_eq!(changes.keys().collect::<Vec<_>>(), ["git"]);
    assert_eq!(changes["git"]["from"], Value::Null);
    assert_eq!(
        changes["git"]["to"],
        json!([{"repo": "acme/app", "branch": "feature-x", "ahead": 1,
                "files_changed": 1, "additions": 10, "deletions": 2}])
    );
    let text = u[0].to_string();
    assert!(!text.contains("\"files\""), "{text}");
    assert!(!text.contains("\"more\""), "{text}");
    assert!(!text.contains("src/a.rs"), "{text}");
}

#[tokio::test]
async fn an_unchanged_report_emits_nothing_and_keeps_the_version_but_moves_its_time() {
    let fx = Fx::new().await;
    ready(&fx).await;
    let r = || json!([repo(&[("src/a.rs", 10, 2, "modified")], 0)]);
    send(&fx, 1, vec![report(0, r())]).await;
    let stored = stored_git(&fx).await.unwrap();
    let version = count(&fx, "SELECT version FROM threads.thread").await;
    send(&fx, 1, vec![report(30, r())]).await;
    assert_eq!(updates(&fx).await.len(), 1);
    let now = stored_git(&fx).await.unwrap();
    assert_eq!(now["repos"], stored["repos"]);
    assert_ne!(
        now["reported_at"], stored["reported_at"],
        "the newer time is kept, so a delayed older report is recognised"
    );
    assert_eq!(
        count(&fx, "SELECT version FROM threads.thread").await,
        version
    );
}

#[tokio::test]
async fn a_delayed_report_older_than_an_unchanged_one_is_ignored() {
    // A at 0, A again at 20, then a delayed B taken at 10.
    let fx = Fx::new().await;
    ready(&fx).await;
    let a = || json!([repo(&[("src/a.rs", 10, 2, "modified")], 0)]);
    send(&fx, 1, vec![report(0, a())]).await;
    send(&fx, 1, vec![report(20, a())]).await;
    send(&fx, 1, vec![report(10, json!([repo(&[], 0)]))]).await;
    assert_eq!(served(&fx).await.unwrap().repos[0].files_changed, 1);
    assert!(dirty(&fx).await);
    assert_eq!(updates(&fx).await.len(), 1);
}

#[tokio::test]
async fn a_change_of_files_with_the_same_totals_updates_the_view_and_emits_nothing() {
    let fx = Fx::new().await;
    ready(&fx).await;
    send(
        &fx,
        1,
        vec![report(
            0,
            json!([repo(&[("src/a.rs", 10, 2, "modified")], 0)]),
        )],
    )
    .await;
    send(
        &fx,
        1,
        vec![report(
            30,
            json!([repo(&[("src/b.rs", 10, 2, "modified")], 0)]),
        )],
    )
    .await;
    assert_eq!(updates(&fx).await.len(), 1);
    let git = served(&fx).await.unwrap();
    assert_eq!(git.repos[0].files[0].path, "src/b.rs");
}

#[tokio::test]
async fn a_changed_report_carries_the_old_totals_in_from() {
    let fx = Fx::new().await;
    ready(&fx).await;
    send(
        &fx,
        1,
        vec![report(
            0,
            json!([repo(&[("src/a.rs", 10, 2, "modified")], 0)]),
        )],
    )
    .await;
    send(
        &fx,
        1,
        vec![report(
            30,
            json!([repo(
                &[("src/a.rs", 10, 2, "modified"), ("src/c.rs", 4, 0, "added")],
                0
            )]),
        )],
    )
    .await;
    let u = updates(&fx).await;
    assert_eq!(u.len(), 2);
    let change = &u[1]["changes"]["git"];
    assert_eq!(change["from"][0]["files_changed"], 1);
    assert_eq!(change["to"][0]["files_changed"], 2);
    assert_eq!(change["to"][0]["additions"], 14);
}

#[tokio::test]
async fn sandbox_dirty_follows_the_report() {
    let fx = Fx::new().await;
    ready(&fx).await;
    assert!(!dirty(&fx).await);
    send(
        &fx,
        1,
        vec![report(
            0,
            json!([repo(&[("src/a.rs", 1, 0, "modified")], 0)]),
        )],
    )
    .await;
    assert!(dirty(&fx).await);
    send(&fx, 1, vec![report(10, json!([repo(&[], 0)]))]).await;
    assert!(!dirty(&fx).await);
    send(&fx, 1, vec![report(20, json!([repo(&[], 2)]))]).await;
    assert!(dirty(&fx).await, "unpushed commits count");
}

#[tokio::test]
async fn a_stale_generation_report_and_an_older_report_change_nothing() {
    let fx = Fx::new().await;
    ready(&fx).await;
    send(
        &fx,
        1,
        vec![report(
            100,
            json!([repo(&[("src/a.rs", 1, 0, "modified")], 0)]),
        )],
    )
    .await;
    // An out-of-order retry, older than the stored report.
    send(&fx, 1, vec![report(50, json!([repo(&[], 0)]))]).await;
    assert_eq!(served(&fx).await.unwrap().repos[0].files_changed, 1);
    // A late batch of an earlier generation.
    fx.service
        .suspend(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    let ack = send(&fx, 1, vec![report(200, json!([repo(&[], 0)]))]).await;
    assert!(ack.stale);
    assert_eq!(ack.assigned[0].seq, None);
    assert_eq!(updates(&fx).await.len(), 1);
    announce(&fx, &["git_status_v1"]).await;
    assert_eq!(served(&fx).await.unwrap().repos[0].files_changed, 1);
}

#[tokio::test]
async fn a_new_generation_replaces_the_report_even_when_its_clock_is_behind() {
    // After a resume on a machine whose clock is behind, the new
    // generation's report still replaces the old one; times are compared within a generation.
    let fx = Fx::new().await;
    ready(&fx).await;
    send(
        &fx,
        1,
        vec![report(
            100,
            json!([repo(&[("src/a.rs", 1, 0, "modified")], 0)]),
        )],
    )
    .await;
    sqlx::query("UPDATE threads.sandbox SET generation = 2")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let ack = send(&fx, 2, vec![report(50, json!([repo(&[], 0)]))]).await;
    assert!(!ack.stale);
    assert_eq!(served(&fx).await.unwrap().repos[0].files_changed, 0);
    assert!(!dirty(&fx).await);
    // Within generation 2 an older time is still out of order.
    send(
        &fx,
        2,
        vec![report(
            40,
            json!([repo(&[("src/a.rs", 1, 0, "modified")], 0)]),
        )],
    )
    .await;
    assert_eq!(served(&fx).await.unwrap().repos[0].files_changed, 0);
}

#[tokio::test]
async fn an_overlong_repo_or_branch_name_is_malformed_and_the_largest_valid_report_emits() {
    // Names are bounded, so the totals event always fits its 64 KB
    // payload and a report never fails its batch.
    let fx = Fx::new().await;
    ready(&fx).await;
    let named = |repo_name: String, branch: String| {
        json!({
            "repo": repo_name, "branch": branch, "ahead": i64::MAX,
            "files_changed": i64::MAX, "additions": i64::MAX, "deletions": i64::MAX,
            "files": [], "more": i64::MAX
        })
    };
    let long = "b".repeat(201);
    let ack = send(
        &fx,
        1,
        vec![report(0, json!([named("acme/app".into(), long)]))],
    )
    .await;
    assert_eq!(ack.assigned.len(), 1);
    assert!(
        stored_git(&fx).await.is_none(),
        "an overlong branch is malformed"
    );
    let largest: Vec<Value> = (0..50)
        .map(|i| named(format!("{i:0>200}"), format!("{i:0>200}")))
        .collect();
    send(&fx, 1, vec![report(10, Value::Array(largest.clone()))]).await;
    let smaller: Vec<Value> = (0..50)
        .map(|i| named(format!("{i:0>199}"), format!("{i:0>199}")))
        .collect();
    send(&fx, 1, vec![report(20, Value::Array(smaller))]).await;
    let u = updates(&fx).await;
    assert_eq!(
        u.len(),
        2,
        "both the first and the changed totals were emitted"
    );
}

#[tokio::test]
async fn files_over_the_cap_are_cut_to_two_hundred_and_counted_in_more() {
    let fx = Fx::new().await;
    ready(&fx).await;
    let files: Vec<Value> = (0..250)
        .map(|i| json!({"path": format!("src/f{i}.rs"), "additions": 1, "deletions": 0, "status": "added"}))
        .collect();
    let big = json!([{
        "repo": "acme/app", "branch": null, "ahead": 0,
        "files_changed": 250, "additions": 250, "deletions": 0,
        "files": files, "more": 0
    }]);
    send(&fx, 1, vec![report(0, big)]).await;
    let git = served(&fx).await.unwrap();
    assert_eq!(git.repos[0].files.len(), 200);
    assert_eq!(git.repos[0].more, 50);
    assert_eq!(git.repos[0].branch, None);
    assert_eq!(git.repos[0].files_changed, 250);
}

#[tokio::test]
async fn a_malformed_report_never_fails_its_batch() {
    let fx = Fx::new().await;
    ready(&fx).await;
    let bad: Vec<NewEvent> =
        vec![
            ev("git.status", json!({"repos": "nope"})),
            report(
                0,
                json!([{"repo": "acme/app", "branch": null, "ahead": 0,
                    "files_changed": -1, "additions": 0, "deletions": 0,
                    "files": [], "more": 0}]),
            ),
            report(
                0,
                json!((0..51)
                .map(|i| json!({
                    "repo": format!("acme/r{i}"), "branch": null, "ahead": 0,
                    "files_changed": 0, "additions": 0, "deletions": 0, "files": [], "more": 0
                }))
                .collect::<Vec<_>>()),
            ),
            report(
                0,
                json!([{"repo": "acme/app", "branch": null, "ahead": 0,
                    "files_changed": 1, "additions": 0, "deletions": 0,
                    "files": [{"path": "p".repeat(5000), "additions": 0,
                               "deletions": 0, "status": "added"}],
                    "more": 0}]),
            ),
        ];
    let mut events = vec![ev(
        "message.agent",
        json!({"msg_id": "m1", "text": "hello"}),
    )];
    events.extend(bad);
    let ack = send(&fx, 1, events).await;
    assert_eq!(ack.assigned.len(), 5);
    assert_eq!(ack.assigned[0].seq, Some(1));
    assert!(ack.assigned[1..].iter().all(|a| a.seq.is_none()));
    assert_eq!(stored_git(&fx).await, None);
    assert!(updates(&fx).await.is_empty());
}

#[tokio::test]
async fn only_the_last_report_of_a_batch_counts() {
    let fx = Fx::new().await;
    ready(&fx).await;
    send(
        &fx,
        1,
        vec![
            report(0, json!([repo(&[("src/a.rs", 1, 0, "modified")], 0)])),
            report(
                5,
                json!([repo(
                    &[("src/a.rs", 1, 0, "modified"), ("src/b.rs", 2, 0, "added")],
                    0
                )]),
            ),
        ],
    )
    .await;
    assert_eq!(updates(&fx).await.len(), 1);
    assert_eq!(served(&fx).await.unwrap().repos[0].files_changed, 2);
}

#[tokio::test]
async fn the_report_is_hidden_when_the_machine_cannot_keep_it_current() {
    let fx = Fx::new().await;
    ready(&fx).await;
    send(
        &fx,
        1,
        vec![report(
            0,
            json!([repo(&[("src/a.rs", 1, 0, "modified")], 0)]),
        )],
    )
    .await;
    assert!(served(&fx).await.is_some());
    announce(&fx, &[]).await;
    assert!(stored_git(&fx).await.is_some());
    assert_eq!(served(&fx).await, None);
}
