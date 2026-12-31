//! Projects FU2 T4: the resumable backfill of `shell.proposal.project_id` (ADR-0112).
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support::review::*;
use crate::support::{principal, user};
use serde_json::json;
use uuid::Uuid;
use wrapt_core::principal::{PrincipalKind, ProjectSet};
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_shell::ProposalProjectBackfill;

fn job(fx: &ReviewFx, batch: usize) -> ProposalProjectBackfill {
    ProposalProjectBackfill::new(fx.deps.db.clone(), fx.deps.graph.clone()).with_batch(batch)
}

/// A legacy proposal (no project); `target` makes it an update, otherwise it is a pending create.
async fn legacy(fx: &ReviewFx, number: i64, target: Option<Uuid>, graph_row: bool) -> Uuid {
    let id = Uuid::now_v7();
    let class = if target.is_some() {
        "entity_patch"
    } else {
        "entity_create"
    };
    sqlx::query(
        "INSERT INTO shell.proposal (id, number, kind, class, target_ref, target_id, \
         target_module, base_version, payload, rationale_md, sources, confidence, source_ref, \
         source_id, proposer, created_by, submitted, idempotency_key, state, reviewers, \
         expires_at, visibility, acl_principals, data_class, created_at, updated_at, fields, \
         field_classes, policy_outcome, guards, test) \
         VALUES ($1,$2,'crm.field',$3,NULL,$4,'crm',NULL,'{}',NULL,'[]',NULL, \
                 'user',NULL,'{}',$5,'{}',$6,'pending','{}',now()+interval '1 day','org', \
                 '{}',NULL,now(),now(),'{}','{}',NULL,NULL,false)",
    )
    .bind(id)
    .bind(number)
    .bind(class)
    .bind(target)
    .bind(user(1).as_uuid())
    .bind(format!("legacy-{number}"))
    .execute(fx.test.admin())
    .await
    .unwrap();
    if graph_row {
        sqlx::query(
            "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, \
             visibility) VALUES ($1, 'PC', $2, 'review', 'proposal', 'Legacy proposal', 'org')",
        )
        .bind(id)
        .bind(number)
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    id
}

async fn project_of(fx: &ReviewFx, id: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("SELECT project_id FROM shell.proposal WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}
async fn graph_project_of(fx: &ReviewFx, id: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("SELECT project_id FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}
async fn updated_at(fx: &ReviewFx) -> Vec<(Uuid, String)> {
    sqlx::query_as(
        "SELECT id, updated_at::text FROM graph.entity WHERE module = 'review' ORDER BY id",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn t4_legacy_proposals_take_their_targets_project_and_their_graph_row_follows() {
    let fx = ReviewFx::new().await;
    let b = fx.add_project("borealis", "Borealis").await;
    let in_b = fx.target_in_project(json!({"name":"A"}), Some(b)).await;
    let no_project = fx.target(json!({"name":"B"})).await;
    let update = legacy(&fx, 9001, Some(in_b.id), true).await;
    let null_target = legacy(&fx, 9002, Some(no_project.id), true).await;
    let orphan_create = legacy(&fx, 9003, None, true).await;
    let unknown_target = legacy(&fx, 9004, Some(Uuid::now_v7()), false).await;
    let job = job(&fx, 5000);
    assert_eq!(job.remaining(&fx.system_ctx()).await.unwrap(), 4);

    job.backfill(&fx.system_ctx(), || false).await.unwrap();

    assert_eq!(project_of(&fx, update).await, Some(b));
    assert_eq!(graph_project_of(&fx, update).await, Some(b));
    for orphan in [null_target, orphan_create] {
        assert_eq!(project_of(&fx, orphan).await, Some(DEFAULT_PROJECT_ID));
        assert_eq!(
            graph_project_of(&fx, orphan).await,
            Some(DEFAULT_PROJECT_ID)
        );
    }
    assert_eq!(
        project_of(&fx, unknown_target).await,
        Some(DEFAULT_PROJECT_ID)
    );
    assert_eq!(job.remaining(&fx.system_ctx()).await.unwrap(), 0);
}

#[tokio::test]
async fn t4_a_rerun_writes_nothing() {
    let fx = ReviewFx::new().await;
    let b = fx.add_project("borealis", "Borealis").await;
    let t = fx.target_in_project(json!({"name":"A"}), Some(b)).await;
    legacy(&fx, 9001, Some(t.id), true).await;
    legacy(&fx, 9002, None, true).await;
    let job = job(&fx, 5000);
    assert_eq!(job.backfill(&fx.system_ctx(), || false).await.unwrap(), 2);
    let before = updated_at(&fx).await;
    assert_eq!(job.backfill(&fx.system_ctx(), || false).await.unwrap(), 0);
    assert_eq!(job.backfill_batch(&fx.system_ctx()).await.unwrap(), 0);
    assert_eq!(updated_at(&fx).await, before, "no graph row was touched");
}

#[tokio::test]
async fn t4_a_stopped_run_resumes_at_the_batch_boundary() {
    let fx = ReviewFx::new().await;
    let mut ids = Vec::new();
    for n in 0..5 {
        ids.push(legacy(&fx, 9100 + n, None, true).await);
    }
    let job = job(&fx, 2);
    let cx = fx.system_ctx();
    assert_eq!(job.backfill_batch(&cx).await.unwrap(), 2);
    assert_eq!(job.remaining(&cx).await.unwrap(), 3);
    // the first two by id are written, the rest still wait
    ids.sort();
    for (i, id) in ids.iter().enumerate() {
        let expected = (i < 2).then_some(DEFAULT_PROJECT_ID);
        assert_eq!(project_of(&fx, *id).await, expected, "row {i}");
    }
    // cancelled before the first step: nothing is written
    assert_eq!(job.backfill(&cx, || true).await.unwrap(), 0);
    assert_eq!(job.remaining(&cx).await.unwrap(), 3);
    // continued by calling it again
    assert_eq!(job.backfill(&cx, || false).await.unwrap(), 3);
    assert_eq!(job.remaining(&cx).await.unwrap(), 0);
    for id in ids {
        assert_eq!(project_of(&fx, id).await, Some(DEFAULT_PROJECT_ID));
        assert_eq!(graph_project_of(&fx, id).await, Some(DEFAULT_PROJECT_ID));
    }
}

const ITEM: &str = "INSERT INTO shell.inbox_item (id, recipient_id, type_id, class, severity, \
     subject_ref, subject_id, source_ref, source_event_id, actor, title, body_md, group_key, \
     dedupe_key, primary_action, lifecycle, state, due_at, overflow, created_at, updated_at) \
     VALUES ($1, $2, 'tasks.assigned', 'assignment', 'info', NULL, NULL, $3, NULL, \
     '{}'::jsonb, $4, '', NULL, NULL, 'open', 'event', 'open', NULL, false, now(), now())";

#[tokio::test]
async fn t4_subjectless_review_items_take_the_proposals_project_and_stop_leaking() {
    let fx = ReviewFx::new().await;
    let a = fx.add_project("halcyon", "Halcyon").await;
    let b = fx.add_project("borealis", "Borealis").await;
    let t = fx.target_in_project(json!({"name":"A"}), Some(a)).await;
    legacy(&fx, 9001, Some(t.id), true).await;
    for (title, source) in [("Review in Halcyon", "PC-9001"), ("Other", "PC-4242")] {
        sqlx::query(ITEM)
            .bind(Uuid::now_v7())
            .bind(user(2).as_uuid())
            .bind(source)
            .bind(title)
            .execute(fx.test.admin())
            .await
            .unwrap();
    }
    let as_pat = |projects: Vec<Uuid>| {
        let mut p = principal(2).with_projects(ProjectSet::list(projects));
        p.kind = PrincipalKind::Pat;
        p
    };
    let api = crate::support::http::Api::with_principals(
        fx.deps.clone(),
        fx.clock.clone(),
        vec![("a", as_pat(vec![a])), ("b", as_pat(vec![b]))],
    );
    // legacy null items are visible to everyone, as before
    assert_eq!(
        crate::support::http::titles(&api.list("b", "").await).len(),
        2
    );

    let job = job(&fx, 5000);
    let cx = fx.system_ctx();
    // the proposal still has no project: the item is not assignable, only the proposal counts
    assert_eq!(job.remaining(&cx).await.unwrap(), 1);
    job.backfill_batch(&cx).await.unwrap();
    assert_eq!(
        job.remaining(&cx).await.unwrap(),
        1,
        "the item is assignable now"
    );
    job.backfill(&cx, || false).await.unwrap();
    assert_eq!(job.remaining(&cx).await.unwrap(), 0);

    let item_project: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM shell.inbox_item WHERE source_ref = 'PC-9001'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(item_project, Some(a));
    let unknown: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM shell.inbox_item WHERE source_ref = 'PC-4242'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(unknown, None, "no proposal, nothing to copy");
    let mut a_titles = crate::support::http::titles(&api.list("a", "").await);
    a_titles.sort();
    assert_eq!(a_titles, ["Other", "Review in Halcyon"]);
    // a member removed from Halcyon no longer sees the review item
    assert_eq!(
        crate::support::http::titles(&api.list("b", "").await),
        ["Other"]
    );
}

#[tokio::test]
async fn t4_a_purged_tombstone_with_no_proposal_row_is_covered() {
    let fx = ReviewFx::new().await;
    sqlx::query(
        "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility, \
         state) VALUES ($1, 'PC', 9500, 'review', 'proposal', 'Purged', 'org', 'purged')",
    )
    .bind(Uuid::now_v7())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let cx = fx.system_ctx();
    let graph = &fx.deps.graph;
    assert_eq!(
        graph
            .count_unscoped_in(&fx.deps.db, wrapt_shell::SCHEMA, &cx, "review")
            .await
            .unwrap(),
        1
    );
    job(&fx, 5000).backfill(&cx, || false).await.unwrap();
    assert_eq!(
        graph
            .count_unscoped_in(&fx.deps.db, wrapt_shell::SCHEMA, &cx, "review")
            .await
            .unwrap(),
        0
    );
}
