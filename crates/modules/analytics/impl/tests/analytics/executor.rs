//! The query executor and its cache (plan DT4 A9, D16): the per-query settings reach ClickHouse,
//! the agent pool of four makes the fifth caller wait and fail with `busy`, ClickHouse errors map
//! to the stable cases, cache keys change with versions, data classes and bounds, and the TTL
//! follows the range. The pool and error tests need no ClickHouse; the others need
//! `WRAPT_TEST_CLICKHOUSE_*` (they skip without it and fail under `CI`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_analytics::compile::unit_values::CountRow;
use wrapt_analytics::compile::{Compiled, resolve_range};
use wrapt_analytics::exec::cache::{KeyParts, Kind, key, ttl};
use wrapt_analytics::exec::{Caller, Executor, Limits, Pool, map_error};
use wrapt_analytics_api::{AnalyticsError, SpecDuration, TimeRange};
use wrapt_clickhouse::ClickHouseError;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::actor::{AgentInfo, AgentKind};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{AgentScope, DataClass, DataClassSet, Principal, PrincipalKind, Role};
use wrapt_core::time::ManualClock;
use wrapt_core::{Actor, Ctx, Timestamp};

fn ts(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn user() -> UserId {
    UserId::from_uuid(Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0001))
}

fn clock() -> Arc<ManualClock> {
    Arc::new(ManualClock::new(ts("2026-10-20T10:00:30Z")))
}

fn cx_of(kind: PrincipalKind) -> Ctx {
    let principal = Principal::new(user(), Role::Member, kind);
    Ctx::builder(
        Actor::User {
            user_id: principal.user_id,
        },
        principal,
        clock(),
    )
    .build()
    .unwrap()
}

fn agent_cx(kind: AgentKind) -> Ctx {
    let info = AgentInfo {
        kind,
        reference: match kind {
            AgentKind::Thread => "TH-1",
            AgentKind::LoopRun => "L-3/run-42",
            AgentKind::Ask => "ask:0192f000-0000-7000-8000-00000000a5c1",
        }
        .parse()
        .unwrap(),
        grant_id: GrantId::new(),
        provider: "codex".to_owned(),
    };
    let principal =
        Principal::new(user(), Role::Member, PrincipalKind::Agent).with_agent(AgentScope::new(
            info.grant_id,
            info.reference.clone(),
            "2030-01-01T00:00:00Z".parse().unwrap(),
        ));
    Ctx::builder(
        Actor::Agent {
            user_id: user(),
            agent: info,
        },
        principal,
        clock(),
    )
    .build()
    .unwrap()
}

// ---------------------------------------------------------------------------------------------
// Who gets which pool and limit.

#[test]
fn callers_are_classified_by_how_they_authenticated() {
    let ex = Executor::new(None);
    let session = ex.caller(&cx_of(PrincipalKind::Session));
    assert_eq!(session, Caller::new(Pool::Ui, 15));
    for kind in [PrincipalKind::Pat, PrincipalKind::ServiceAccount] {
        assert_eq!(
            ex.caller(&cx_of(kind)),
            Caller::new(Pool::Ui, 30),
            "{kind:?}"
        );
    }
    for kind in [AgentKind::Thread, AgentKind::LoopRun] {
        assert_eq!(
            ex.caller(&agent_cx(kind)),
            Caller::new(Pool::Agent, 30),
            "{kind:?}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// The pools (a stub instead of ClickHouse, paused time).

async fn hold(ex: Arc<Executor>, caller: Caller, secs: u64) -> Result<(), AnalyticsError> {
    ex.guarded(caller, "test", |_run| async move {
        tokio::time::sleep(Duration::from_secs(secs)).await;
        Ok::<(), ClickHouseError>(())
    })
    .await
    .map(|_| ())
}

#[tokio::test(start_paused = true)]
async fn the_agent_pool_runs_four_and_the_fifth_is_busy() {
    let ex = Arc::new(Executor::new(None));
    let agent = Caller::new(Pool::Agent, 30);
    let holders: Vec<_> = (0..4)
        .map(|_| tokio::spawn(hold(ex.clone(), agent, 20)))
        .collect();
    tokio::task::yield_now().await;
    // The fifth waits the pool wait, then fails; the clock is paused, so this is instant.
    let started = tokio::time::Instant::now();
    let err = hold(ex.clone(), agent, 1).await.unwrap_err();
    assert_eq!(
        err,
        AnalyticsError::Busy {
            retry_after_secs: wrapt_analytics::exec::RETRY_AFTER_SECS
        }
    );
    assert_eq!(started.elapsed(), wrapt_analytics::exec::POOL_WAIT);
    // Everyone else has their own pool.
    hold(ex.clone(), Caller::new(Pool::Ui, 15), 1)
        .await
        .unwrap();
    // The four finish, and the slot is free again.
    for holder in holders {
        holder.await.unwrap().unwrap();
    }
    hold(ex.clone(), agent, 1).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_queued_agent_runs_when_a_slot_frees_within_the_wait() {
    let ex = Arc::new(Executor::new(None));
    let agent = Caller::new(Pool::Agent, 30);
    let holders: Vec<_> = (0..4)
        .map(|_| tokio::spawn(hold(ex.clone(), agent, 2)))
        .collect();
    tokio::task::yield_now().await;
    hold(ex.clone(), agent, 1).await.unwrap();
    for holder in holders {
        holder.await.unwrap().unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn the_ui_pool_has_sixteen_slots() {
    let ex = Arc::new(Executor::new(None));
    let ui = Caller::new(Pool::Ui, 15);
    let holders: Vec<_> = (0..16)
        .map(|_| tokio::spawn(hold(ex.clone(), ui, 10)))
        .collect();
    tokio::task::yield_now().await;
    let err = hold(ex.clone(), ui, 1).await.unwrap_err();
    assert!(matches!(err, AnalyticsError::Busy { .. }), "{err:?}");
    for holder in holders {
        holder.await.unwrap().unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn a_call_past_the_server_limit_plus_grace_is_a_timeout() {
    let ex = Arc::new(Executor::new(None));
    // The server limit is 15 s; the client-side timeout is a little above it.
    let slow = hold(ex.clone(), Caller::new(Pool::Ui, 15), 600).await;
    assert_eq!(slow.unwrap_err(), AnalyticsError::QueryTimeout);
    // Under the limit the result comes through.
    hold(ex.clone(), Caller::new(Pool::Ui, 15), 14)
        .await
        .unwrap();
}

#[tokio::test]
async fn without_a_clickhouse_handle_a_query_is_unavailable() {
    let ex = Executor::new(None);
    let compiled = Compiled {
        sql: "SELECT 1 AS units".into(),
        params: vec![],
    };
    let err = ex
        .rows::<CountRow>(Caller::new(Pool::Ui, 15), "test", &compiled)
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::Unavailable);
}

// ---------------------------------------------------------------------------------------------
// ClickHouse errors.

#[test]
fn clickhouse_errors_map_to_stable_cases() {
    let request = |text: &str| ClickHouseError::Request(text.to_owned());
    let timeout =
        request("Code: 159. DB::Exception: Timeout exceeded: elapsed 1 s. (TIMEOUT_EXCEEDED)");
    assert_eq!(map_error(&timeout), AnalyticsError::QueryTimeout);
    for text in [
        "Code: 241. DB::Exception: Memory limit (for query) exceeded. (MEMORY_LIMIT_EXCEEDED)",
        "Code: 396. DB::Exception: Limit for result exceeded. (TOO_MANY_ROWS_OR_BYTES)",
        "Code: 158. DB::Exception: Limit for rows to read exceeded. (TOO_MANY_ROWS)",
        "Code: 307. DB::Exception: Limit for bytes to read exceeded. (TOO_MANY_BYTES)",
    ] {
        assert_eq!(
            map_error(&request(text)),
            AnalyticsError::QueryTooLarge,
            "{text}"
        );
    }
    assert_eq!(
        map_error(&ClickHouseError::Timeout {
            url: "http://ch.example".into(),
            secs: 30
        }),
        AnalyticsError::QueryTimeout
    );
    assert_eq!(
        map_error(&ClickHouseError::Unreachable {
            url: "http://ch.example".into(),
            message: "refused".into()
        }),
        AnalyticsError::Unavailable
    );
    assert_eq!(
        map_error(&ClickHouseError::Config("bad".into())),
        AnalyticsError::Unavailable
    );
    assert_eq!(
        map_error(&request(
            "Code: 47. DB::Exception: Unknown identifier. (UNKNOWN_IDENTIFIER)"
        )),
        AnalyticsError::Internal
    );
}

// ---------------------------------------------------------------------------------------------
// Cache keys and TTLs.

fn parts<'a>(query: &'a Value, versions: &'a [(String, u32)]) -> KeyParts<'a> {
    KeyParts {
        kind: "metric",
        query,
        versions,
        classes: DataClassSet::empty(),
        from: ts("2026-10-01T00:00:00Z"),
        to: ts("2026-10-08T00:00:00Z"),
    }
}

#[test]
fn cache_keys_change_with_versions_classes_bounds_and_the_query() {
    let query = json!({"segments": ["country"], "grain": "day"});
    let v1 = vec![("MET-1".to_owned(), 1)];
    let base = key(&parts(&query, &v1));
    assert_eq!(base, key(&parts(&query, &v1)), "stable");

    let v2 = vec![("MET-1".to_owned(), 2)];
    assert_ne!(base, key(&parts(&query, &v2)), "a new version");

    let mut with_class = parts(&query, &v1);
    with_class.classes = DataClassSet::from_iter([DataClass::Revenue]);
    assert_ne!(base, key(&with_class), "data classes");
    let mut other_class = parts(&query, &v1);
    other_class.classes = DataClassSet::from_iter([DataClass::AnalyticsPii]);
    assert_ne!(key(&with_class), key(&other_class));

    let mut later = parts(&query, &v1);
    later.to = ts("2026-10-09T00:00:00Z");
    assert_ne!(base, key(&later), "the bounds");

    let other_query = json!({"segments": ["country"], "grain": "week"});
    assert_ne!(base, key(&parts(&other_query, &v1)), "the query");

    let mut other_kind = parts(&query, &v1);
    other_kind.kind = "evaluate";
    assert_ne!(base, key(&other_kind), "the kind");
}

#[test]
fn absolute_ranges_inside_one_minute_get_different_keys() {
    let query = json!({});
    let versions = vec![];
    let mut a = parts(&query, &versions);
    a.from = ts("2026-10-01T00:00:10Z");
    a.to = ts("2026-10-01T00:00:20Z");
    let mut b = parts(&query, &versions);
    b.from = ts("2026-10-01T00:00:30Z");
    b.to = ts("2026-10-01T00:00:40Z");
    assert_ne!(key(&a), key(&b), "two different sub-minute ranges");
    // Millisecond differences count too; the same bounds give the same key.
    let mut c = parts(&query, &versions);
    c.from = ts("2026-10-01T00:00:10.001Z");
    c.to = ts("2026-10-01T00:00:20Z");
    assert_ne!(key(&a), key(&c), "a millisecond");
    assert_eq!(key(&a), key(&a.clone()));
}

#[test]
fn a_relative_range_is_stable_within_the_minute_it_is_resolved_in() {
    let range = TimeRange::Last {
        last: "7d".parse::<SpecDuration>().unwrap(),
    };
    let query = json!({});
    let versions = vec![];
    let resolve = |now: &str| {
        let (from, to) = resolve_range(&range, ts(now), "/range").unwrap();
        let mut p = parts(&query, &versions);
        p.from = from;
        p.to = to;
        key(&p)
    };
    assert_eq!(
        resolve("2026-10-08T00:00:05Z"),
        resolve("2026-10-08T00:00:55Z")
    );
    assert_ne!(
        resolve("2026-10-08T00:00:55Z"),
        resolve("2026-10-08T00:01:05Z")
    );
}

/// DT5 D12: a minute-bounded range ending at the floored "now" is never served for six hours,
/// even right after midnight UTC when its end equals the start of today.
#[test]
fn a_range_ending_at_now_keeps_the_short_ttl_just_after_midnight() {
    let now = ts("2026-10-20T00:00:30Z");
    assert_eq!(
        ttl(Kind::Series, ts("2026-10-20T00:00:00Z"), now),
        Duration::from_secs(60)
    );
    // A range that ended a minute ago or earlier is closed.
    assert_eq!(
        ttl(Kind::Series, ts("2026-10-19T23:58:00Z"), now),
        Duration::from_secs(6 * 3600)
    );
}

#[test]
fn the_ttl_follows_the_range() {
    let now = ts("2026-10-20T10:00:30Z");
    // The range includes today: a minute.
    assert_eq!(
        ttl(Kind::Series, ts("2026-10-20T10:00:00Z"), now),
        Duration::from_secs(60)
    );
    assert_eq!(
        ttl(Kind::Series, ts("2026-10-20T00:00:01Z"), now),
        Duration::from_secs(60)
    );
    // A closed range: six hours (the end is the start of today or earlier).
    assert_eq!(
        ttl(Kind::Series, ts("2026-10-20T00:00:00Z"), now),
        Duration::from_secs(6 * 3600)
    );
    assert_eq!(
        ttl(Kind::Series, ts("2026-09-01T00:00:00Z"), now),
        Duration::from_secs(6 * 3600)
    );
    // Evaluations: fifteen minutes whatever the range.
    assert_eq!(
        ttl(Kind::Evaluation, ts("2026-09-01T00:00:00Z"), now),
        Duration::from_secs(15 * 60)
    );
}

#[tokio::test]
async fn the_cache_returns_what_was_put_until_it_expires() {
    let ex = Executor::new(None);
    let query = json!({"q": 1});
    let k = key(&parts(&query, &[]));
    assert!(ex.cache().get::<Value>(&k).await.is_none());
    ex.cache()
        .put(k, &json!({"series": [1, 2, 3]}), Duration::from_millis(150))
        .await;
    assert_eq!(
        ex.cache().get::<Value>(&k).await.unwrap(),
        json!({"series": [1, 2, 3]})
    );
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        ex.cache().get::<Value>(&k).await.is_none(),
        "per-entry expiry"
    );
}

// ---------------------------------------------------------------------------------------------
// Against ClickHouse.

fn handle(name: &str) -> Option<wrapt_clickhouse::ClickHouse> {
    let ch = TestClickHouse::require(name)?;
    let dbs = ch.databases(&["analytics", "dim"]);
    Some(ch.handle(dbs))
}

async fn logged_settings(ch: &wrapt_clickhouse::ClickHouse, query_id: &str) -> Value {
    ch.execute("SYSTEM FLUSH LOGS").await.unwrap();
    let json: String = ch
        .client()
        .query(
            "SELECT toJSONString(Settings) FROM system.query_log \
             WHERE query_id = ? AND type = 'QueryFinish' LIMIT 1",
        )
        .bind(query_id)
        .fetch_one()
        .await
        .unwrap();
    serde_json::from_str(&json).unwrap()
}

#[tokio::test]
async fn the_per_query_settings_arrive_at_clickhouse() {
    let Some(ch) = handle("analytics_exec_settings") else {
        return;
    };
    let ex = Executor::new(Some(ch.clone()));
    let compiled = Compiled {
        sql: "SELECT toUInt64({n:UInt64}) AS units".into(),
        params: vec![wrapt_analytics_api::SqlParam {
            name: "n".into(),
            value: wrapt_analytics_api::SqlValue::UInt64(7),
        }],
    };
    for (cx, secs) in [
        (cx_of(PrincipalKind::Session), "15"),
        (cx_of(PrincipalKind::Pat), "30"),
        (agent_cx(AgentKind::Thread), "30"),
    ] {
        let out = ex
            .rows::<CountRow>(ex.caller(&cx), "test", &compiled)
            .await
            .unwrap();
        assert_eq!(out.rows, vec![CountRow { units: 7 }]);
        // The id is a UUID (version 7) the caller can quote.
        let id: Uuid = out.query_id.parse().unwrap();
        assert_eq!(id.get_version_num(), 7);
        let settings = logged_settings(&ch, &out.query_id).await;
        let get = |name: &str| settings[name].as_str().map(str::to_owned);
        assert_eq!(get("readonly").as_deref(), Some("2"), "{settings}");
        assert_eq!(
            get("max_execution_time").as_deref(),
            Some(secs),
            "{settings}"
        );
        assert_eq!(get("max_memory_usage").as_deref(), Some("8000000000"));
        assert_eq!(get("max_result_rows").as_deref(), Some("100000"));
        assert_eq!(get("use_query_cache").as_deref(), Some("1"));
        // 60 s is also ClickHouse's default, which the log leaves out.
        assert!(matches!(
            get("query_cache_ttl").as_deref(),
            None | Some("60")
        ));
        assert_eq!(get("query_cache_share_between_users").as_deref(), Some("1"));
    }
}

#[tokio::test]
async fn a_server_timeout_maps_to_query_timeout() {
    let Some(ch) = handle("analytics_exec_timeout") else {
        return;
    };
    let limits = Limits {
        ui_secs: 1,
        ..Limits::default()
    };
    let ex = Executor::with_limits(Some(ch), limits);
    // Every row is hashed, so ClickHouse cannot answer from the row count alone (a bare
    // `count()` over `numbers(n)` can finish within the second on a fast runner), and the
    // query cache is off, so a retry cannot be served a finished result.
    let compiled = Compiled {
        sql: "SELECT sum(sipHash64(number)) AS units FROM numbers(100000000000)".into(),
        params: vec![],
    };
    let err = ex
        .rows_fresh::<CountRow>(ex.caller(&cx_of(PrincipalKind::Session)), "test", &compiled)
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::QueryTimeout);
}

#[tokio::test]
async fn a_result_over_the_row_limit_maps_to_query_too_large() {
    let Some(ch) = handle("analytics_exec_rows") else {
        return;
    };
    let limits = Limits {
        rows: 10,
        ..Limits::default()
    };
    let ex = Executor::with_limits(Some(ch), limits);
    let compiled = Compiled {
        sql: "SELECT toUInt64(number) AS units FROM numbers(1000)".into(),
        params: vec![],
    };
    let err = ex
        .rows::<CountRow>(ex.caller(&cx_of(PrincipalKind::Session)), "test", &compiled)
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::QueryTooLarge);
}
