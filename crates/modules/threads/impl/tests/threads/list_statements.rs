//! PF-02: the thread list costs the same number of statements whatever the page size, and each
//! row reads exactly as the single-thread detail's summary does.

use serde_json::json;
use wrapt_threads::create_loop_run;
use wrapt_threads_api::{BucketSharing, ListThreads, ThreadStatus, ThreadSummary};

use super::loop_runs::spec;
use crate::support::*;

/// Seeds `n` threads of one owner: a mix of leased and queued, Claude and Codex, task-linked and
/// loop-run ones. Every mix has all kinds, so only the count differs between sizes.
async fn seed(fx: &Fx, n: usize) {
    fx.accept_pooled().await;
    fx.seat(
        "claude-seat-01",
        BucketSharing::Personal,
        Some(1),
        2,
        pooling::TOKEN_A,
    )
    .await;
    // A Codex account too, cooling, so the Codex threads queue rather than being refused
    // (OS5b-1), at every size alike.
    let codex = fx
        .bucket(
            "codex-seat-01",
            wrapt_threads_api::BucketProvider::Openai,
            BucketSharing::Personal,
            Some(1),
            1,
        )
        .await;
    fx.pool_service()
        .set_credential(
            &fx.admin_cx(),
            codex.id,
            wrapt_threads_api::SetCredential {
                credential_type: wrapt_threads_api::CredentialType::CodexAuthJson,
                secret: pooling::CODEX_JSON.to_owned(),
            },
        )
        .await
        .unwrap();
    sqlx::query(
        "UPDATE threads.capacity_bucket SET status = 'cooling', cooling_until = $2 WHERE id = $1",
    )
    .bind(codex.id.as_uuid())
    .bind(plus(fx.now(), 3600))
    .execute(fx.test.admin())
    .await
    .unwrap();
    let project = fx.pproject("App", &[("acme/app", "main")]).await;
    for i in 0..n {
        let mut body = json!({"goal": format!("thread {i}"), "project": project});
        if i % 4 == 1 {
            let number = i64::try_from(100 + i).unwrap();
            fx.entity("T", number, &format!("Task {i}"), "org", &[], None)
                .await;
            body["task"] = json!(format!("T-{number}"));
        }
        if i % 5 == 2 {
            body["agent"] = json!("codex");
        }
        fx.service
            .create(&fx.cx(member(1)), input(body))
            .await
            .unwrap();
    }
    // Loop runs, one of them with a reference the graph does not know.
    let runs = (n / 10).max(2);
    for i in 0..runs {
        create_loop_run(&fx.deps, &fx.system_cx(), spec(&format!("L-6/run-{i}")))
            .await
            .unwrap();
    }
}

async fn list_with(fx: &Fx, cx: wrapt_core::Ctx) -> (Vec<ThreadSummary>, Vec<String>) {
    let capture = wrapt_testkit::statements::capture();
    let page = fx
        .service
        .list(
            &cx,
            ListThreads {
                limit: Some(200),
                ..ListThreads::default()
            },
        )
        .await
        .unwrap();
    (page.items, capture.finish())
}

#[tokio::test]
async fn the_list_costs_the_same_statements_at_5_and_50_threads() {
    let mut counts = Vec::new();
    for n in [5, 50] {
        let fx = Fx::with_pool().await;
        seed(&fx, n).await;
        let (items, statements) = list_with(&fx, fx.cx(member(1))).await;
        assert!(items.iter().any(|t| t.status == ThreadStatus::Queued));
        assert!(items.iter().any(|t| t.task.is_some()));
        assert!(items.iter().any(|t| t.loop_run.is_some()));
        counts.push(statements.len());
        if counts.len() == 2 {
            assert_eq!(counts[0], counts[1], "{statements:#?}");
        }
    }
}

#[tokio::test]
async fn each_listed_row_equals_the_detail_summary() {
    let fx = Fx::with_pool().await;
    seed(&fx, 12).await;
    for cx in [fx.cx(member(1)), fx.cx(admin(1))] {
        let (items, _) = list_with(&fx, cx.clone()).await;
        assert!(items.len() >= 14, "{}", items.len());
        assert!(
            items.iter().any(|t| t.queue_position.is_some()),
            "a queued row"
        );
        for item in &items {
            let got = fx.service.get(&cx, &item.key).await.unwrap();
            assert_eq!(
                serde_json::to_value(item).unwrap(),
                serde_json::to_value(&got.summary).unwrap(),
                "{}",
                item.key
            );
        }
    }
}

#[tokio::test]
async fn a_thread_with_a_large_goal_lists_the_same_summary_as_its_detail() {
    let fx = Fx::with_pool().await;
    fx.seat(
        "claude-seat-01",
        BucketSharing::Personal,
        Some(1),
        1,
        pooling::TOKEN_A,
    )
    .await;
    let big = format!("{} end", "goal text ".repeat(9_000));
    let created = fx
        .service
        .create(&fx.cx(member(1)), input(json!({"goal": big})))
        .await
        .unwrap();
    let cx = fx.cx(member(1));
    let (items, _) = list_with(&fx, cx.clone()).await;
    let item = items
        .iter()
        .find(|t| t.key == created.summary.key)
        .expect("listed");
    let got = fx.service.get(&cx, &item.key).await.unwrap();
    assert_eq!(
        serde_json::to_value(item).unwrap(),
        serde_json::to_value(&got.summary).unwrap()
    );
    assert_eq!(got.goal, big);
}

#[tokio::test]
async fn the_agent_filter_and_the_pending_count_add_no_statement() {
    use serde_json::json as j;
    use wrapt_threads_api::{CountThreads, ThreadAgent};
    let fx = Fx::new().await;
    let id = uuid::Uuid::now_v7();
    super::stream::live(&fx).await;
    wrapt_threads::sandbox::ingest(
        &fx.deps,
        "th-1",
        &super::stream::batch(1, vec![super::stream::ev("turn.started", j!({}))]),
    )
    .await
    .unwrap();
    // A first list warms the statement callsite: a capture that races another test's first
    // query can otherwise record nothing (tracing caches the callsite's interest).
    list_with(&fx, fx.cx(member(1))).await;
    let plain = list_with(&fx, fx.cx(member(1))).await.1.len();
    assert!(plain > 0, "the capture recorded the list");
    // A pending approval changes the row, not the statements.
    wrapt_threads::sandbox::ingest(
        &fx.deps,
        "th-1",
        &super::stream::batch(
            1,
            vec![
                super::stream::ev(
                    "approval.requested",
                    j!({"approval_id": id, "call_id": "c_1", "kind": "tool", "details": {"tool": "bash"}}),
                ),
            ],
        ),
    )
    .await
    .unwrap();
    let (items, with_pending) = list_with(&fx, fx.cx(member(1))).await;
    assert_eq!(items[0].pending_approvals, 1);
    assert_eq!(with_pending.len(), plain, "{with_pending:#?}");
    // The agent filter is a predicate of the same statement.
    let capture = wrapt_testkit::statements::capture();
    let page = fx
        .service
        .list(
            &fx.cx(member(1)),
            ListThreads {
                agent: vec![ThreadAgent::Claude, ThreadAgent::Codex],
                limit: Some(200),
                ..ListThreads::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(capture.finish().len(), plain);
    // The counts are one statement with or without the agent filter.
    let mut counted = Vec::new();
    for (agent, mine) in [(vec![], 1), (vec![ThreadAgent::Codex], 0)] {
        let capture = wrapt_testkit::statements::capture();
        let counts = fx
            .service
            .counts(
                &fx.cx(member(1)),
                CountThreads {
                    agent,
                    ..CountThreads::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(counts.mine, mine);
        counted.push(capture.finish().len());
    }
    assert_eq!(counted[0], counted[1]);
}
