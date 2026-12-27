//! The shell's retention rules, run through the C15 handler's `expire` (plan D14, SV7 D5):
//! exactly the expired rows go.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use wrapt_db::Tx;

use support::{Fx, SUGGESTED, raise_for, user};
use uuid::Uuid;
use wrapt_events::Visibility;
use wrapt_privacy_api::{
    Cutoffs, Enforcement, ExpireReport, LegalHolds, PrivacyCtx, PrivacyHandler,
};
use wrapt_shell::{ShellPrivacy, privacy_entry};
use wrapt_shell_api::NewComment;

/// The sweeper's cutoffs: every shell rule at its default retention as of `now`, or all at `at`.
fn cutoffs(fx: &Fx, at: Option<wrapt_core::Timestamp>) -> Cutoffs {
    cutoffs_with(fx, at, 90)
}

/// Like [`cutoffs`], with the inbox occurrence setting at `occurrence_days` (0 keeps).
fn cutoffs_with(fx: &Fx, at: Option<wrapt_core::Timestamp>, occurrence_days: u32) -> Cutoffs {
    let entry = privacy_entry(
        Arc::new(ShellPrivacy::new(fx.deps.clone())),
        occurrence_days,
    );
    let now = fx.now();
    Cutoffs {
        now,
        before: entry
            .retention
            .iter()
            .filter(|r| matches!(r.enforcement, Enforcement::Sweeper))
            .filter_map(|r| {
                at.or_else(|| r.default.cutoff_from(now))
                    .map(|c| (r.key.to_owned(), c))
            })
            .collect(),
        holds: LegalHolds::empty(),
    }
}

async fn expire(fx: &Fx, cutoffs: &Cutoffs) -> ExpireReport {
    let cx = PrivacyCtx::system("shell", fx.deps.clock.clone(), cutoffs.holds.clone(), None);
    ShellPrivacy::new(fx.deps.clone())
        .expire(&cx, cutoffs)
        .await
        .unwrap()
}

fn deleted(report: &ExpireReport, rule: &str) -> u64 {
    report
        .entries
        .iter()
        .filter(|e| e.rule == rule)
        .map(|e| e.deleted)
        .sum()
}

/// What the old `shell.retention` job did: every rule at its default.
async fn run_job(fx: &Fx) {
    expire(fx, &cutoffs(fx, None)).await;
}

fn ago(fx: &Fx, days: i64) -> wrapt_core::Timestamp {
    fx.in_hours(-24 * days)
}

async fn age_item(fx: &Fx, id: &str, state: &str, days: i64) {
    sqlx::query("UPDATE shell.inbox_item SET state = $2, updated_at = $3 WHERE id = $1::uuid")
        .bind(id)
        .bind(state)
        .bind(ago(fx, days))
        .execute(fx.test.admin())
        .await
        .unwrap();
}

async fn processed(fx: &Fx, days: i64) {
    sqlx::query(
        "INSERT INTO shell.processed_event (consumer, event_id, processed_at) VALUES ('c', $1, $2)",
    )
    .bind(Uuid::now_v7())
    .bind(ago(fx, days))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn ids(fx: &Fx) -> Vec<String> {
    sqlx::query_scalar("SELECT id::text FROM shell.inbox_item")
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

struct World {
    old_done: String,
    old_resolved: String,
    young_done: String,
    old_open: String,
    old_snoozed: String,
}

async fn world(fx: &Fx) -> World {
    let mut out = Vec::new();
    for i in 0..5 {
        out.push(raise_for(fx, 2, SUGGESTED, None, &format!("item {i}")).await);
    }
    age_item(fx, &out[0], "done", 181).await;
    age_item(fx, &out[1], "resolved", 181).await;
    age_item(fx, &out[2], "done", 179).await;
    age_item(fx, &out[3], "open", 400).await;
    sqlx::query(
        "UPDATE shell.inbox_item SET snoozed_until = now() + interval '1 day' WHERE id = $1::uuid",
    )
    .bind(&out[4])
    .execute(fx.test.admin())
    .await
    .unwrap();
    age_item(fx, &out[4], "snoozed", 400).await;
    processed(fx, 91).await;
    processed(fx, 89).await;
    World {
        old_done: out[0].clone(),
        old_resolved: out[1].clone(),
        young_done: out[2].clone(),
        old_open: out[3].clone(),
        old_snoozed: out[4].clone(),
    }
}

async fn processed_count(fx: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM shell.processed_event WHERE consumer = 'c'")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_job_deletes_exactly_the_expired_rows() {
    let fx = Fx::new().await;
    let w = world(&fx).await;
    run_job(&fx).await;
    let left = ids(&fx).await;
    assert!(!left.contains(&w.old_done));
    assert!(!left.contains(&w.old_resolved));
    assert!(left.contains(&w.young_done));
    assert!(left.contains(&w.old_open), "open items never expire");
    assert!(left.contains(&w.old_snoozed), "snoozed items never expire");
    assert_eq!(left.len(), 3);
    assert_eq!(
        processed_count(&fx).await,
        1,
        "only the 89 days old row stays"
    );
    assert_eq!(
        fx.occurrences().await,
        5,
        "the occurrences of the items are young: they stay"
    );
    let nulled: i64 =
        sqlx::query_scalar("SELECT count(*) FROM shell.inbox_occurrence WHERE item_id IS NULL")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(nulled, 2);
}

#[tokio::test]
async fn the_job_is_idempotent() {
    let fx = Fx::new().await;
    world(&fx).await;
    run_job(&fx).await;
    run_job(&fx).await;
    assert_eq!(ids(&fx).await.len(), 3);
    assert_eq!(fx.occurrences().await, 5);
}

#[tokio::test]
async fn the_job_deletes_comments_of_purged_subjects() {
    let fx = Fx::comments().await;
    let gone = fx
        .entity_in("G-1", "shell", Visibility::Org, &[], None)
        .await;
    let kept = fx
        .entity_in("K-1", "shell", Visibility::Org, &[], None)
        .await;
    let svc = fx.comments_svc();
    for s in [&gone, &kept] {
        svc.create(
            &fx.ctx(1),
            NewComment {
                subject: s.reference.clone(),
                parent_id: None,
                body_md: "hello".to_owned(),
                anchor: None,
            },
        )
        .await
        .unwrap();
    }
    let mut tx = Tx::begin(&fx.deps.db, wrapt_shell::SCHEMA, &fx.ctx(1))
        .await
        .unwrap();
    fx.deps.graph.delete(&mut tx, gone.id).await.unwrap();
    fx.deps.graph.purge(&mut tx, gone.id).await.unwrap();
    tx.commit().await.unwrap();
    run_job(&fx).await;
    assert_eq!(fx.comment_rows().await, 1);
}

#[tokio::test]
async fn expire_runs_the_retention_with_given_cutoffs() {
    let fx = Fx::new().await;
    let w = world(&fx).await;
    let report = expire(&fx, &cutoffs(&fx, Some(fx.now()))).await;
    // cutoffs "now": every done and resolved item and every processed event goes.
    assert_eq!(deleted(&report, "shell.inbox_done"), 3);
    assert_eq!(deleted(&report, "shell.processed_event"), 2);
    let left = ids(&fx).await;
    assert!(left.contains(&w.old_open) && left.contains(&w.old_snoozed));
    assert_eq!(left.len(), 2);
}

#[tokio::test]
async fn a_rule_without_a_cutoff_keeps_its_rows() {
    let fx = Fx::new().await;
    world(&fx).await;
    let mut c = cutoffs(&fx, Some(fx.now()));
    c.before.remove("shell.inbox_done");
    let report = expire(&fx, &c).await;
    assert_eq!(deleted(&report, "shell.processed_event"), 2);
    assert!(report.entries.iter().all(|e| e.rule != "shell.inbox_done"));
    assert_eq!(ids(&fx).await.len(), 5);
}

async fn put_delivery(fx: &Fx, key: &str, status: &str, hours_ago: i64) {
    let at = fx.in_hours(-hours_ago);
    let finished = status != "pending";
    sqlx::query(
        "INSERT INTO shell.delivery (id, user_id, channel, key, item_ids, status, reason, content, \
         created_at, updated_at, sent_at, finished_at) VALUES ($1, $2, 'email_immediate', $3, '{}', \
         $4, $5, $6, $7, $7, $8, $9)",
    )
    .bind(Uuid::now_v7())
    .bind(user(2).as_uuid())
    .bind(key)
    .bind(status)
    .bind(if status == "skipped" { Some("gone") } else { None })
    .bind(if finished { None } else { Some(serde_json::json!({"frozen": true})) })
    .bind(at)
    .bind((status == "sent").then_some(at))
    .bind(finished.then_some(at))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn delivery_row(fx: &Fx, key: &str) -> Option<(String, Option<String>, bool, bool)> {
    sqlx::query_as(
        "SELECT status, reason, content IS NULL, finished_at IS NOT NULL FROM shell.delivery \
         WHERE key = $1",
    )
    .bind(key)
    .fetch_optional(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn deliveries_are_purged_after_90_days_and_stale_pending_ones_are_abandoned() {
    let fx = Fx::new().await;
    put_delivery(&fx, "k:old", "sent", 91 * 24).await;
    put_delivery(&fx, "k:old-skipped", "skipped", 91 * 24).await;
    put_delivery(&fx, "k:young", "sent", 89 * 24).await;
    put_delivery(&fx, "k:stale", "pending", 49).await;
    put_delivery(&fx, "k:fresh", "pending", 47).await;
    let c = cutoffs(&fx, None);
    let report = expire(&fx, &c).await;
    assert_eq!(deleted(&report, "shell.delivery"), 2);
    assert_eq!(deleted(&report, "shell.delivery_stale"), 1);
    assert!(delivery_row(&fx, "k:old").await.is_none());
    assert!(delivery_row(&fx, "k:old-skipped").await.is_none());
    assert_eq!(delivery_row(&fx, "k:young").await.unwrap().0, "sent");
    let stale = delivery_row(&fx, "k:stale").await.unwrap();
    assert_eq!(
        stale,
        (
            "failed".to_owned(),
            Some("abandoned".to_owned()),
            true,
            true
        )
    );
    let fresh = delivery_row(&fx, "k:fresh").await.unwrap();
    assert_eq!(fresh, ("pending".to_owned(), None, false, false));
    // The abandoned row is finished now, so a rerun changes nothing.
    let again = expire(&fx, &c).await;
    assert_eq!(again.total_deleted(), 0);
}

#[tokio::test]
async fn the_job_applies_the_delivery_policy() {
    let fx = Fx::new().await;
    put_delivery(&fx, "k:old", "sent", 91 * 24).await;
    put_delivery(&fx, "k:stale", "pending", 49).await;
    run_job(&fx).await;
    assert!(delivery_row(&fx, "k:old").await.is_none());
    assert_eq!(delivery_row(&fx, "k:stale").await.unwrap().0, "failed");
}

async fn proposal_exists(fx: &Fx, id: Uuid) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM shell.proposal WHERE id = $1)")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn assert_pc_state(fx: &Fx, id: Uuid, state: &str) {
    let (actual, title, chip): (String, String, Option<String>) =
        sqlx::query_as("SELECT state, title, chip_state FROM graph.entity WHERE id = $1")
            .bind(id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(actual, state);
    if state == "purged" {
        assert!(
            title.is_empty() && chip.is_none(),
            "purge removes chip metadata"
        );
    }
}

#[tokio::test]
async fn proposal_retention_removes_exactly_expired_rows_cascades_transitions_and_purges_pc() {
    use serde_json::json;
    use support::review::{ReviewFx, draft};
    let fx = ReviewFx::new().await;
    let target = fx.target(json!({"name":"A"})).await;
    let mut gone = Vec::new();
    let mut kept = Vec::new();
    // Test rows age by creation; ordinary rows age by their latest update.
    for (n, (test, created_days, updated_days, expired)) in [
        (true, 8, 1, true),
        (true, 7, 1, true),
        (true, 6, 800, false),
        (false, 800, 731, true),
        (false, 800, 729, false),
        (false, 800, 1, false),
    ]
    .into_iter()
    .enumerate()
    {
        let proposal = fx
            .service()
            .submit(
                &fx.ctx(1),
                draft(
                    Some(&target),
                    &format!("retention-{n}"),
                    &format!("field{n}"),
                    json!("B"),
                ),
            )
            .await
            .unwrap()
            .proposal;
        let reply = fx
            .api()
            .decide_proposal(
                "u1",
                &proposal.key.to_string(),
                "reject",
                json!({"reason_code":"wrong"}),
                Some(1),
            )
            .await;
        assert_eq!(reply.status, 200);
        sqlx::query(
            "UPDATE shell.proposal SET test = $2, created_at = $3, updated_at = $4 WHERE id = $1",
        )
        .bind(proposal.id.as_uuid())
        .bind(test)
        .bind(ago(&fx, created_days))
        .bind(ago(&fx, updated_days))
        .execute(fx.test.admin())
        .await
        .unwrap();
        if expired {
            gone.push(proposal.id.as_uuid());
        } else {
            kept.push(proposal.id.as_uuid());
        }
    }
    // Every durable operation is protected, for test and ordinary proposals alike.
    for test in [false, true] {
        for (op, state) in [
            ("apply", "approved"),
            ("retry", "failed"),
            ("revert", "applied"),
        ] {
            let idem = format!("in-flight-{test}-{op}");
            let proposal = fx
                .service()
                .submit(&fx.ctx(1), draft(Some(&target), &idem, &idem, json!("B")))
                .await
                .unwrap()
                .proposal;
            sqlx::query("UPDATE shell.proposal SET test = $2, state = $3, op = $4, created_at = $5, updated_at = $5 WHERE id = $1")
                .bind(proposal.id.as_uuid()).bind(test).bind(state).bind(op).bind(ago(&fx, 1000))
                .execute(fx.test.admin()).await.unwrap();
            kept.push(proposal.id.as_uuid());
        }
    }
    run_job(&fx).await;
    for id in &gone {
        assert!(!proposal_exists(&fx, *id).await, "expired proposal {id}");
        assert_pc_state(&fx, *id, "purged").await;
        let transitions: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM shell.proposal_transition WHERE proposal_id = $1",
        )
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        assert_eq!(transitions, 0, "proposal transitions cascade");
    }
    for id in &kept {
        assert!(
            proposal_exists(&fx, *id).await,
            "young or in-flight proposal {id}"
        );
        assert_pc_state(&fx, *id, "active").await;
    }
    assert_pc_state(&fx, target.id, "active").await;
    run_job(&fx).await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.proposal")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        count,
        i64::try_from(kept.len()).unwrap(),
        "rerunning retention changes nothing"
    );
}

#[tokio::test]
async fn proposal_retention_uses_two_calendar_years_and_includes_the_cutoff() {
    use serde_json::json;
    use support::review::{ReviewFx, draft};
    let fx = ReviewFx::new().await;
    // A leap day lies within these two years: 730 days would remove a younger row.
    fx.clock.set("2028-03-01T12:00:00Z".parse().unwrap());
    let target = fx.target(json!({"name":"A"})).await;
    let mut ids = Vec::new();
    for (n, updated) in ["2026-03-01T12:00:00Z", "2026-03-01T12:00:00.000001Z"]
        .into_iter()
        .enumerate()
    {
        let proposal = fx
            .service()
            .submit(
                &fx.ctx(1),
                draft(
                    Some(&target),
                    &format!("year-{n}"),
                    &format!("field{n}"),
                    json!("B"),
                ),
            )
            .await
            .unwrap()
            .proposal;
        sqlx::query("UPDATE shell.proposal SET updated_at = $2 WHERE id = $1")
            .bind(proposal.id.as_uuid())
            .bind(updated.parse::<wrapt_core::Timestamp>().unwrap())
            .execute(fx.test.admin())
            .await
            .unwrap();
        ids.push(proposal.id.as_uuid());
    }
    run_job(&fx).await;
    assert!(!proposal_exists(&fx, ids[0]).await, "exactly two years old");
    assert!(
        proposal_exists(&fx, ids[1]).await,
        "one microsecond younger"
    );
    assert_pc_state(&fx, ids[0], "purged").await;
    assert_pc_state(&fx, ids[1], "active").await;
}

#[tokio::test]
async fn proposal_retention_drains_more_than_one_200_row_batch() {
    use serde_json::json;
    use support::review::{ReviewFx, draft};
    let fx = ReviewFx::new().await;
    let target = fx.target(json!({"name":"A"})).await;
    let service = fx.service();
    let mut ids = Vec::new();
    for n in 0..201 {
        let proposal = service
            .submit(
                &fx.ctx(1),
                draft(
                    Some(&target),
                    &format!("batch-{n}"),
                    &format!("field{n}"),
                    json!("B"),
                ),
            )
            .await
            .unwrap()
            .proposal;
        ids.push(proposal.id.as_uuid());
    }
    sqlx::query("UPDATE shell.proposal SET test = true, created_at = $1")
        .bind(ago(&fx, 8))
        .execute(fx.test.admin())
        .await
        .unwrap();
    run_job(&fx).await;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.proposal")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(left, 0);
    let purged: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM graph.entity WHERE id = ANY($1) AND state = 'purged'",
    )
    .bind(&ids)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(purged, 201);
}

#[tokio::test]
async fn proposal_retention_rolls_back_the_row_when_pc_purge_fails() {
    use serde_json::json;
    use support::review::{ReviewFx, draft};
    let fx = ReviewFx::new().await;
    let target = fx.target(json!({"name":"A"})).await;
    let proposal = fx
        .service()
        .submit(
            &fx.ctx(1),
            draft(Some(&target), "atomic", "name", json!("B")),
        )
        .await
        .unwrap()
        .proposal;
    sqlx::query("UPDATE shell.proposal SET test = true, created_at = $2 WHERE id = $1")
        .bind(proposal.id.as_uuid())
        .bind(ago(&fx, 8))
        .execute(fx.test.admin())
        .await
        .unwrap();
    // A graph failure after delete must roll that delete and the proposal removal back.
    sqlx::raw_sql(
        "ALTER TABLE graph.entity ADD CONSTRAINT fixture_reject_purge CHECK (state <> 'purged')",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let result = wrapt_shell::purge_expired(
        &fx.deps,
        &fx.system_ctx(),
        wrapt_shell::Cutoffs::policy(fx.now()),
        &LegalHolds::empty(),
    )
    .await;
    assert!(result.is_err(), "a failed graph purge fails retention");
    assert!(proposal_exists(&fx, proposal.id.as_uuid()).await);
    assert_pc_state(&fx, proposal.id.as_uuid(), "active").await;
}

#[tokio::test]
async fn held_proposals_and_proposals_of_held_targets_are_not_purged() {
    use serde_json::json;
    use support::review::{ReviewFx, draft};
    let fx = ReviewFx::new().await;
    let target = fx.target(json!({"name":"A"})).await;
    let held_target = fx.target(json!({"name":"B"})).await;
    let mut ids = Vec::new();
    for (n, on) in [&target, &target, &held_target].into_iter().enumerate() {
        let proposal = fx
            .service()
            .submit(
                &fx.ctx(1),
                draft(
                    Some(on),
                    &format!("held-{n}"),
                    &format!("field{n}"),
                    json!("B"),
                ),
            )
            .await
            .unwrap()
            .proposal;
        ids.push(proposal.id.as_uuid());
    }
    sqlx::query("UPDATE shell.proposal SET test = true, created_at = $1")
        .bind(ago(&fx, 8))
        .execute(fx.test.admin())
        .await
        .unwrap();
    let mut c = cutoffs(&fx, None);
    c.holds = LegalHolds::new([ids[1], held_target.id]);
    let report = expire(&fx, &c).await;
    assert_eq!(deleted(&report, "shell.test_proposal"), 1);
    assert!(!proposal_exists(&fx, ids[0]).await);
    assert!(proposal_exists(&fx, ids[1]).await, "the proposal is held");
    assert!(proposal_exists(&fx, ids[2]).await, "its target is held");
}

#[tokio::test]
async fn push_subscriptions_idle_for_ninety_days_go_and_recent_ones_stay() {
    use wrapt_shell::push::{
        NewSubscription, active_key, list_subscriptions, record_success, upsert,
    };
    let fx = Fx::new().await;
    let key = active_key(&fx.deps).await.unwrap().public_key;
    let new = |name: &str| NewSubscription {
        endpoint: format!("https://push.example/{name}"),
        p256dh: vec![4; 65],
        auth: vec![7; 16],
        user_agent: None,
        vapid_public_key: key.clone(),
    };
    upsert(&fx.deps, user(2), new("idle")).await.unwrap();
    let wrapt_shell::push::Upserted::Created(used) =
        upsert(&fx.deps, user(2), new("used")).await.unwrap()
    else {
        panic!("created");
    };
    fx.clock.advance(jiff::SignedDuration::from_hours(24 * 89));
    record_success(&fx.deps, used).await.unwrap();
    fx.clock.advance(jiff::SignedDuration::from_hours(24 * 2));
    let report = expire(&fx, &cutoffs(&fx, None)).await;
    assert_eq!(deleted(&report, "shell.push_subscription"), 1);
    let left = list_subscriptions(&fx.deps, user(2)).await.unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, used);
}

// ------------------------------------------------------------ detached inbox occurrences (D4)

const OCCURRENCE_RULE: &str = "shell.inbox_occurrence";

/// Inserts an occurrence of `recipient` at `days` ago, detached (no item) or attached to `item`.
async fn put_occurrence(fx: &Fx, days: i64, item: Option<Uuid>, subject: Option<Uuid>) -> Uuid {
    let event_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO shell.inbox_occurrence (event_id, recipient_id, type_id, subject_id, item_id, at) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(event_id)
    .bind(user(2).as_uuid())
    .bind(support::ASSIGNED)
    .bind(subject)
    .bind(item)
    .bind(ago(fx, days))
    .execute(fx.test.admin())
    .await
    .unwrap();
    event_id
}

async fn occurrence_ids(fx: &Fx) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT event_id FROM shell.inbox_occurrence")
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

/// Puts an event of `days` ago in the outbox's default partition: the oldest event still in the
/// replayable feed, which sets the replay bound one day before it.
async fn put_outbox_event(fx: &Fx, days: i64) {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO events.outbox (id, occurred_at, type, schema_version, module, actor, \
         subject_ref, subject_id, payload, acl, correlation_id) VALUES ($1, $2, \
         'tasks.task.assigned', 1, 'tasks', '{}', 'T-1', $1, '{}', '{}', $1)",
    )
    .bind(id)
    .bind(ago(fx, days))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn an_old_detached_occurrence_below_the_replay_bound_goes() {
    let fx = Fx::new().await;
    let old = put_occurrence(&fx, 120, None, None).await;
    let report = expire(&fx, &cutoffs(&fx, None)).await;
    assert!(!occurrence_ids(&fx).await.contains(&old));
    assert_eq!(deleted(&report, OCCURRENCE_RULE), 1);
}

#[tokio::test]
async fn an_old_attached_occurrence_stays() {
    let fx = Fx::new().await;
    let item = raise_for(&fx, 2, SUGGESTED, None, "kept item").await;
    let attached = put_occurrence(&fx, 400, Some(item.parse().unwrap()), None).await;
    expire(&fx, &cutoffs(&fx, None)).await;
    assert!(occurrence_ids(&fx).await.contains(&attached));
}

#[tokio::test]
async fn a_young_detached_occurrence_stays() {
    let fx = Fx::new().await;
    let young = put_occurrence(&fx, 89, None, None).await;
    expire(&fx, &cutoffs(&fx, None)).await;
    assert!(occurrence_ids(&fx).await.contains(&young));
}

#[tokio::test]
async fn a_detached_occurrence_newer_than_the_replay_bound_stays() {
    let fx = Fx::new().await;
    // an event of 100 days ago is still in the feed: the bound is a day before it
    put_outbox_event(&fx, 100).await;
    let in_feed = put_occurrence(&fx, 100, None, None).await;
    let before_feed = put_occurrence(&fx, 120, None, None).await;
    expire(&fx, &cutoffs(&fx, None)).await;
    let left = occurrence_ids(&fx).await;
    assert!(
        left.contains(&in_feed),
        "its event can still be redelivered"
    );
    assert!(
        !left.contains(&before_feed),
        "its event left the feed, so it cannot"
    );
}

#[tokio::test]
async fn an_unknown_replay_bound_deletes_nothing() {
    let fx = Fx::new().await;
    // a partition whose bound the bound query does not understand makes the bound unknown
    sqlx::query(
        "CREATE TABLE events.outbox_unreadable PARTITION OF events.outbox \
         FOR VALUES FROM (MINVALUE) TO ('1999-01-01 00:00:00+00')",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let old = put_occurrence(&fx, 400, None, None).await;
    let report = expire(&fx, &cutoffs(&fx, None)).await;
    assert!(occurrence_ids(&fx).await.contains(&old));
    assert_eq!(deleted(&report, OCCURRENCE_RULE), 0);
}

#[tokio::test]
async fn zero_days_keeps_every_detached_occurrence() {
    let fx = Fx::new().await;
    let old = put_occurrence(&fx, 400, None, None).await;
    let c = cutoffs_with(&fx, None, 0);
    assert_eq!(c.cutoff(OCCURRENCE_RULE), None, "0 days is Indefinite");
    expire(&fx, &c).await;
    assert!(occurrence_ids(&fx).await.contains(&old));
}

#[tokio::test]
async fn legal_holds_do_not_keep_a_ledger_occurrence() {
    // the rule is hold-exempt: an occurrence is a replay ledger, and the event itself (not this
    // row) is the evidence about the subject
    let fx = Fx::new().await;
    let subject = fx.entity("T-300").await;
    let old = put_occurrence(&fx, 120, None, Some(subject.id)).await;
    let mut c = cutoffs(&fx, None);
    c.holds = LegalHolds::new([subject.id]);
    expire(&fx, &c).await;
    assert!(!occurrence_ids(&fx).await.contains(&old));
}

#[tokio::test]
async fn a_redelivered_event_is_still_deduplicated_while_it_is_in_the_feed() {
    let fx = Fx::new().await;
    let subject = fx.entity("T-301").await;
    fx.emit(
        support::EV_ASSIGNED,
        &subject,
        &support::Payload::to(&[user(2)], "Assigned: replay me"),
    )
    .await;
    fx.drain().await;
    assert_eq!(fx.item_count().await, 1);
    // 200 days later: the item is done and 181 days old, so it is deleted and its occurrence
    // detached; the event (200 days old) is still in the outbox, so the occurrence is kept
    fx.clock.set(fx.in_hours(24 * 200));
    let id = ids(&fx).await.remove(0);
    age_item(&fx, &id, "done", 181).await;
    run_job(&fx).await;
    assert_eq!(fx.item_count().await, 0);
    assert_eq!(
        fx.occurrences().await,
        1,
        "kept: the event is still in the feed"
    );
    // the shell's own ledger forgot the event (processed_event goes after 90 days) ...
    sqlx::query("DELETE FROM shell.processed_event WHERE consumer = 'inbox.items'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    // ... and the feed redelivers it: the occurrence stops a second item
    fx.replay("inbox.items").await;
    assert_eq!(fx.item_count().await, 0, "no duplicate item");
}
