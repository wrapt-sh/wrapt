//! The AI service on the C15 trait (ADR-0019, SV7 G3): find and export by user id, erasure
//! retained, the 30-day call-record rule that keeps unfinished batches.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::json;
use uuid::Uuid;
use wrapt_ai::{AiPrivacy, privacy_entry};
use wrapt_core::time::{Clock, Timestamp};
use wrapt_privacy_api::{
    Cutoffs, EraseAction, EraseMode, LegalHolds, PrivacyCtx, PrivacyError, PrivacyHandler,
    SubjectIdentifiers, SubjectKind,
};
use wrapt_testkit::{TestDb, manual_clock, user_ctx};

const DAY: i64 = 24 * 3600;

fn ago(now: Timestamp, days: i64) -> Timestamp {
    Timestamp::from_jiff(
        now.as_jiff()
            .checked_sub(jiff::SignedDuration::from_secs(days * DAY))
            .unwrap(),
    )
}

struct World {
    test: TestDb,
    clock: Arc<wrapt_core::time::ManualClock>,
    privacy: AiPrivacy,
}

async fn world() -> World {
    let test = TestDb::new().await.unwrap();
    let clock = manual_clock();
    let privacy = AiPrivacy::new(test.db().clone());
    World {
        test,
        clock,
        privacy,
    }
}

fn pcx(w: &World) -> PrivacyCtx {
    PrivacyCtx::system("ai", w.clock.clone(), LegalHolds::empty(), None)
}

fn subject(id: Uuid) -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![id];
    s
}

async fn call(
    w: &World,
    behalf: Uuid,
    actor: Uuid,
    created: Timestamp,
    batch: Option<&str>,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO ai.call (id, created_at, route, prompt_id, prompt_version, model, provider, lane, kind, \
         actor, on_behalf_of, subject_ref, input_refs, data_classes, outcome, batch_id) \
         VALUES ($1,$2,'tasks.answer','tasks.answer',1,'opus','anthropic','interactive','call',$3,$4,'T-1',$5,$6,'succeeded',$7)",
    )
    .bind(id)
    .bind(created)
    .bind(json!({"type": "user", "user_id": actor}))
    .bind(behalf)
    .bind(vec!["T-1".to_owned()])
    .bind(Vec::<String>::new())
    .bind(batch)
    .execute(w.test.admin())
    .await
    .unwrap();
    id
}

async fn batch(w: &World, id: &str, behalf: Uuid, created: Timestamp, collected: bool) {
    sqlx::query(
        "INSERT INTO ai.batch (id, route, prompt_version, model, actor, on_behalf_of, item_count, created_at, collected_at) \
         VALUES ($1,'tasks.answer',1,'opus',$2,$3,1,$4,$5)",
    )
    .bind(id)
    .bind(json!({"type": "user", "user_id": behalf}))
    .bind(behalf)
    .bind(created)
    .bind(collected.then_some(created))
    .execute(w.test.admin())
    .await
    .unwrap();
}

async fn item(w: &World, batch: &str, custom: &str, call: Option<Uuid>) {
    sqlx::query(
        "INSERT INTO ai.batch_item (batch_id, custom_id, input_refs, data_classes, state, ai_call_id) \
         VALUES ($1,$2,$3,$4,'collected',$5)",
    )
    .bind(batch)
    .bind(custom)
    .bind(Vec::<String>::new())
    .bind(Vec::<String>::new())
    .bind(call)
    .execute(w.test.admin())
    .await
    .unwrap();
}

async fn count(w: &World, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

fn cutoffs(w: &World, days: Option<i64>) -> Cutoffs {
    Cutoffs {
        now: w.clock.now(),
        before: days
            .into_iter()
            .map(|d| ("ai.call_records".to_owned(), ago(w.clock.now(), d)))
            .collect(),
        holds: LegalHolds::empty(),
    }
}

#[tokio::test]
async fn find_and_export_match_on_behalf_of_and_actor_and_hold_no_bodies() {
    let w = world().await;
    let (maya, tom) = (Uuid::now_v7(), Uuid::now_v7());
    let now = w.clock.now();
    call(&w, maya, maya, now, None).await;
    call(&w, tom, maya, now, None).await; // maya's agent acted for tom
    call(&w, tom, tom, now, None).await;
    batch(&w, "batch_1", maya, now, false).await;
    let found = w.privacy.find(&pcx(&w), &subject(maya)).await.unwrap();
    let n = |store: &str, relation: &str| {
        found
            .iter()
            .find(|f| f.store == store && f.relation == relation)
            .map_or(0, |f| f.count)
    };
    assert_eq!(n("ai.call", "on_behalf_of"), 1);
    assert_eq!(n("ai.call", "actor"), 1);
    assert_eq!(n("ai.batch", "on_behalf_of"), 1);
    let bundle = w.privacy.export(&pcx(&w), &subject(maya)).await.unwrap();
    assert_eq!(bundle.module, "ai");
    assert_eq!(bundle.row_count(), 3);
    let calls = bundle
        .sections
        .iter()
        .find(|s| s.store == "ai.call")
        .unwrap();
    assert!(calls.rows.iter().all(|r| r.acl.is_none()));
    let first = &calls.rows[0].data;
    for key in ["route", "model", "status", "created_at"] {
        assert!(first.get(key).is_some(), "{key}");
    }
    let text = bundle
        .sections
        .iter()
        .map(|s| format!("{s:?}"))
        .collect::<String>();
    assert!(!text.contains("actor") && !text.contains("request_id"));
    let none = w
        .privacy
        .export(&pcx(&w), &subject(Uuid::now_v7()))
        .await
        .unwrap();
    assert_eq!(none.row_count(), 0);
}

#[tokio::test]
async fn erase_retains_the_records_and_says_why() {
    let w = world().await;
    let maya = Uuid::now_v7();
    call(&w, maya, maya, w.clock.now(), None).await;
    for mode in [EraseMode::Delete, EraseMode::Pseudonymize] {
        let report = w
            .privacy
            .erase(&pcx(&w), &subject(maya), mode)
            .await
            .unwrap();
        assert_eq!(report.total_changed(), 0);
        assert_eq!(report.total_retained(), 1);
        assert!(matches!(
            &report.entries[0].action,
            EraseAction::Retained { reason } if reason.contains("expire after 30 days")
        ));
    }
    assert_eq!(count(&w, "ai.call").await, 1);
}

#[tokio::test]
async fn expire_deletes_old_calls_and_finished_batches_but_keeps_unfinished_ones() {
    let w = world().await;
    let u = Uuid::now_v7();
    let now = w.clock.now();
    let old = ago(now, 40);
    let recent = ago(now, 5);
    let plain_old = call(&w, u, u, old, None).await;
    let plain_new = call(&w, u, u, recent, None).await;
    // a finished old batch with its call and item
    batch(&w, "done", u, old, true).await;
    let done_call = call(&w, u, u, old, Some("done")).await;
    item(&w, "done", "c1", Some(done_call)).await;
    // an old batch still being collected: its calls and items stay
    batch(&w, "open", u, old, false).await;
    let open_call = call(&w, u, u, old, Some("open")).await;
    item(&w, "open", "c1", Some(open_call)).await;
    // a recent finished batch stays
    batch(&w, "fresh", u, recent, true).await;

    // no cutoff for the rule: nothing happens
    let none = w
        .privacy
        .expire(&pcx(&w), &cutoffs(&w, None))
        .await
        .unwrap();
    assert_eq!(none.total_deleted(), 0);
    assert_eq!(count(&w, "ai.call").await, 4);

    let report = w
        .privacy
        .expire(&pcx(&w), &cutoffs(&w, Some(30)))
        .await
        .unwrap();
    // plain_old and done_call, the finished batch and its item
    assert_eq!(report.total_deleted(), 4, "{report:?}");
    let left: BTreeSet<Uuid> = sqlx::query_scalar("SELECT id FROM ai.call")
        .fetch_all(w.test.admin())
        .await
        .unwrap()
        .into_iter()
        .collect();
    assert_eq!(left, BTreeSet::from([plain_new, open_call]));
    assert!(!left.contains(&plain_old));
    let batches: BTreeSet<String> = sqlx::query_scalar("SELECT id FROM ai.batch")
        .fetch_all(w.test.admin())
        .await
        .unwrap()
        .into_iter()
        .collect();
    assert_eq!(
        batches,
        BTreeSet::from(["open".to_owned(), "fresh".to_owned()])
    );
    assert_eq!(count(&w, "ai.batch_item").await, 1);
    // idempotent
    let again = w
        .privacy
        .expire(&pcx(&w), &cutoffs(&w, Some(30)))
        .await
        .unwrap();
    assert_eq!(again.total_deleted(), 0);
}

#[tokio::test]
async fn only_the_system_may_call_the_handler() {
    let w = world().await;
    let member = PrivacyCtx {
        ctx: user_ctx(w.clock.clone()),
        holds: LegalHolds::empty(),
        request: None,
    };
    let s = subject(Uuid::now_v7());
    assert_eq!(
        w.privacy.find(&member, &s).await,
        Err(PrivacyError::Forbidden)
    );
    assert_eq!(
        w.privacy.export(&member, &s).await.err(),
        Some(PrivacyError::Forbidden)
    );
    assert_eq!(
        w.privacy.erase(&member, &s, EraseMode::Delete).await.err(),
        Some(PrivacyError::Forbidden)
    );
    assert_eq!(
        w.privacy
            .expire(&member, &cutoffs(&w, Some(30)))
            .await
            .err(),
        Some(PrivacyError::Forbidden)
    );
}

#[tokio::test]
async fn the_entry_lists_every_table_and_one_sweeper_rule() {
    let w = world().await;
    let entry = privacy_entry(Arc::new(AiPrivacy::new(w.test.db().clone())), 30);
    assert_eq!(entry.module, "ai");
    let listed: BTreeSet<String> = entry
        .categories
        .iter()
        .flat_map(|c| c.stores.iter())
        .chain(entry.not_personal.iter())
        .filter(|s| s.starts_with("ai."))
        .map(|s| (*s).to_owned())
        .collect();
    let tables: BTreeSet<String> = sqlx::query_scalar(
        "SELECT 'ai.' || table_name FROM information_schema.tables \
         WHERE table_schema = 'ai' AND table_type = 'BASE TABLE' AND table_name <> '_sqlx_migrations'",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap()
    .into_iter()
    .collect();
    assert_eq!(listed, tables);
    let rules: Vec<(&str, bool)> = entry
        .retention
        .iter()
        .map(|r| (r.key, r.enforcement.overridable()))
        .collect();
    assert_eq!(rules, [("ai.call_records", true), ("ai.llm_logs", false)]);
}

#[allow(clippy::too_many_arguments)]
async fn call_with(
    w: &World,
    created: Timestamp,
    route: &str,
    model: &str,
    actor_type: &str,
    outcome: &str,
    tokens: (i64, i64),
) -> Uuid {
    let id = Uuid::now_v7();
    let u = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO ai.call (id, created_at, route, prompt_id, prompt_version, model, provider, lane, kind, \
         actor, on_behalf_of, input_refs, data_classes, outcome, input_tokens, output_tokens, \
         cache_read_tokens, cache_creation_tokens, web_search_requests, latency_ms) \
         VALUES ($1,$2,$3,'p',1,$4,'anthropic','interactive','call',$5,$6,$7,$7,$8,$9,$10,1,2,3,100)",
    )
    .bind(id)
    .bind(created)
    .bind(route)
    .bind(model)
    .bind(json!({"type": actor_type, "user_id": u}))
    .bind(u)
    .bind(Vec::<String>::new())
    .bind(outcome)
    .bind(tokens.0)
    .bind(tokens.1)
    .execute(w.test.admin())
    .await
    .unwrap();
    id
}

/// `n` days before the clock's midnight, plus `hours`: a fixed point inside that UTC day.
fn day_at(w: &World, days_back: i64, hours: i64) -> Timestamp {
    let now = w.clock.now().as_jiff();
    let midnight = now
        .to_zoned(jiff::tz::TimeZone::UTC)
        .start_of_day()
        .unwrap()
        .timestamp();
    Timestamp::from_jiff(
        midnight
            .checked_sub(jiff::SignedDuration::from_secs(days_back * DAY))
            .unwrap()
            .checked_add(jiff::SignedDuration::from_secs(hours * 3600))
            .unwrap(),
    )
}

type DayRow = (String, String, String, String, i64, i64, i64, i64, i64, i64);

async fn days(w: &World) -> Vec<DayRow> {
    sqlx::query_as(
        "SELECT day::text, route, model, actor_type, calls, failed, input_tokens, output_tokens, \
                cache_read_tokens, web_search_requests FROM ai.call_day ORDER BY day, route, model, actor_type",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn expire_writes_the_daily_totals_before_deleting_the_calls() {
    let w = world().await;
    let t = day_at(&w, 40, 3);
    call_with(&w, t, "a.route", "opus", "user", "succeeded", (10, 5)).await;
    call_with(&w, t, "a.route", "opus", "user", "succeeded", (20, 7)).await;
    call_with(&w, t, "a.route", "opus", "user", "rate_limited", (0, 0)).await;
    call_with(&w, t, "a.route", "opus", "agent", "succeeded", (1, 1)).await;
    call_with(&w, t, "b.route", "haiku", "user", "pending", (4, 4)).await;
    let t2 = day_at(&w, 39, 23);
    call_with(&w, t2, "a.route", "opus", "user", "succeeded", (100, 1)).await;
    let report = w
        .privacy
        .expire(&pcx(&w), &cutoffs(&w, Some(30)))
        .await
        .unwrap();
    assert_eq!(count(&w, "ai.call").await, 0, "{report:?}");
    assert_eq!(count(&w, "ai.call_day_done").await, 2);
    let rows = days(&w).await;
    let find = |route: &str, actor: &str, day_ix: usize| {
        let mut ds: Vec<&DayRow> = rows
            .iter()
            .filter(|r| r.1 == route && r.3 == actor)
            .collect();
        ds.sort_by(|a, b| a.0.cmp(&b.0));
        ds[day_ix].clone()
    };
    let user = find("a.route", "user", 0);
    // calls, failed, input, output, cache read, web searches
    assert_eq!(
        (user.4, user.5, user.6, user.7, user.8, user.9),
        (3, 1, 30, 12, 3, 9)
    );
    let agent = find("a.route", "agent", 0);
    assert_eq!((agent.4, agent.5, agent.6), (1, 0, 1));
    let pending = find("b.route", "user", 0);
    assert_eq!((pending.4, pending.5), (1, 0));
    let next = find("a.route", "user", 1);
    assert_eq!((next.4, next.6), (1, 100));
    assert_eq!(rows.len(), 4);
    // a second expire changes nothing and does not count again
    w.privacy
        .expire(&pcx(&w), &cutoffs(&w, Some(30)))
        .await
        .unwrap();
    assert_eq!(days(&w).await, rows);
}

#[tokio::test]
async fn the_delete_step_never_deletes_a_call_of_an_unsummarised_day() {
    let w = world().await;
    let old = day_at(&w, 40, 3);
    let id = call_with(&w, old, "a.route", "opus", "user", "succeeded", (1, 1)).await;
    let cutoff = ago(w.clock.now(), 30);
    let n = w
        .privacy
        .delete_summarised_calls(&pcx(&w), cutoff)
        .await
        .unwrap();
    assert_eq!(n, 0);
    assert_eq!(count(&w, "ai.call").await, 1);
    // once the day has its ledger row the call goes
    sqlx::query(
        "INSERT INTO ai.call_day_done (day, summarised_at) \
         VALUES ((SELECT (created_at AT TIME ZONE 'UTC')::date FROM ai.call WHERE id = $1), $2)",
    )
    .bind(id)
    .bind(w.clock.now())
    .execute(w.test.admin())
    .await
    .unwrap();
    let n = w
        .privacy
        .delete_summarised_calls(&pcx(&w), cutoff)
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn young_calls_and_the_partial_cutoff_day_stay_until_their_day_is_whole() {
    let w = world().await;
    let cutoff = ago(w.clock.now(), 30);
    let cutoff_day_start = day_at(&w, 30, 0);
    // the cutoff's own UTC day: one call before the cutoff instant (when the cutoff is not at
    // midnight) and one after it
    let before = Timestamp::from_jiff(
        cutoff
            .as_jiff()
            .checked_sub(jiff::SignedDuration::from_secs(1))
            .unwrap(),
    );
    let partial = if before > cutoff_day_start {
        before
    } else {
        cutoff_day_start
    };
    let in_partial_day =
        call_with(&w, partial, "a.route", "opus", "user", "succeeded", (1, 1)).await;
    let young = call_with(
        &w,
        day_at(&w, 5, 1),
        "a.route",
        "opus",
        "user",
        "succeeded",
        (1, 1),
    )
    .await;
    let whole = call_with(
        &w,
        day_at(&w, 31, 12),
        "a.route",
        "opus",
        "user",
        "succeeded",
        (1, 1),
    )
    .await;
    w.privacy
        .expire(&pcx(&w), &cutoffs(&w, Some(30)))
        .await
        .unwrap();
    let left: BTreeSet<Uuid> = sqlx::query_scalar("SELECT id FROM ai.call")
        .fetch_all(w.test.admin())
        .await
        .unwrap()
        .into_iter()
        .collect();
    assert!(!left.contains(&whole));
    assert!(left.contains(&young));
    assert!(left.contains(&in_partial_day));
    assert_eq!(count(&w, "ai.call_day_done").await, 1);
}

#[tokio::test]
async fn batch_referenced_calls_stay_but_are_already_counted() {
    let w = world().await;
    let u = Uuid::now_v7();
    let old = day_at(&w, 40, 3);
    batch(&w, "open", u, old, false).await;
    let kept = call(&w, u, u, old, Some("open")).await;
    item(&w, "open", "c1", Some(kept)).await;
    let gone = call(&w, u, u, old, None).await;
    w.privacy
        .expire(&pcx(&w), &cutoffs(&w, Some(30)))
        .await
        .unwrap();
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM ai.call")
        .fetch_all(w.test.admin())
        .await
        .unwrap();
    assert_eq!(left, vec![kept]);
    assert!(!left.contains(&gone));
    let total: i64 = sqlx::query_scalar("SELECT sum(calls)::bigint FROM ai.call_day")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(total, 2);
    w.privacy
        .expire(&pcx(&w), &cutoffs(&w, Some(30)))
        .await
        .unwrap();
    let total: i64 = sqlx::query_scalar("SELECT sum(calls)::bigint FROM ai.call_day")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(total, 2);
}

#[tokio::test]
async fn keeping_forever_deletes_and_summarises_nothing() {
    let w = world().await;
    call_with(
        &w,
        day_at(&w, 400, 3),
        "a.route",
        "opus",
        "user",
        "succeeded",
        (1, 1),
    )
    .await;
    let report = w
        .privacy
        .expire(&pcx(&w), &cutoffs(&w, None))
        .await
        .unwrap();
    assert_eq!(report.total_deleted(), 0);
    assert_eq!(count(&w, "ai.call").await, 1);
    assert_eq!(count(&w, "ai.call_day").await, 0);
    assert_eq!(count(&w, "ai.call_day_done").await, 0);
    let entry = privacy_entry(Arc::new(AiPrivacy::new(w.test.db().clone())), 0);
    let rule = entry
        .retention
        .iter()
        .find(|r| r.key == "ai.call_records")
        .unwrap();
    assert_eq!(rule.default, wrapt_privacy_api::Retention::Indefinite);
}
