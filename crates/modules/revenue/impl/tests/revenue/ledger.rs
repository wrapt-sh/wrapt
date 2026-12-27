//! The movement ledger diff and customer state (plan DT7c D14, task G1). Needs
//! `WRAPT_TEST_CLICKHOUSE_*` (the tests skip without it, and fail under `CI`). The marts are the
//! fixture marts of `marts.rs`; a "build" here is a build database plus its Postgres row.

use serde_json::Value;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_revenue::raw::SourceRef;
use wrapt_revenue::{AfterPublish, LedgerDiff, PublishTarget, Publisher};

use crate::archive::world;
use crate::marts;
use crate::support::World;

const RECORDED: &str = "revenue.movement.recorded";
const RESTATED: &str = "revenue.movement.restated";
const CHANGED: &str = "revenue.customer.mrr_changed";

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

/// A Postgres build row and its database with the fixture marts at scale 1.
async fn make_build(w: &World, number: i64) -> PublishTarget {
    let c = w.ch.as_ref().unwrap();
    let db = marts::build_db(c, number);
    marts::create(&c.handle, &db).await;
    marts::fill(&c.handle, &db, 1).await;
    sqlx::query(
        "INSERT INTO revenue.build (id, number, database, kind, status, trigger, data_through, started_at, models_ok, tests_passed, tests_warned)
         VALUES ($1, $2, $3, 'incremental', 'published', 'dirty', $4, $4, 40, 18, 0)",
    )
    .bind(Uuid::now_v7())
    .bind(number)
    .bind(&db)
    .bind(at("2026-10-20T12:00:00Z"))
    .execute(w.test.admin())
    .await
    .unwrap();
    Publisher::new(w.deps.clone()).target(number).await.unwrap()
}

async fn mutate(w: &World, build: &PublishTarget, sql: &str) {
    let c = w.ch.as_ref().unwrap();
    let sql = sql.replace("${db}", &format!("`{}`", build.database));
    marts::exec(&c.handle, &format!("{sql} SETTINGS mutations_sync = 2")).await;
}

async fn run(w: &World, build: &PublishTarget) {
    LedgerDiff::default().run(&w.deps, build).await.unwrap();
}

async fn events(w: &World, kind: &str) -> Vec<Value> {
    w.events_of(kind).await
}

async fn count(w: &World, kind: &str) -> usize {
    events(w, kind).await.len()
}

async fn setup(w: &World) -> SourceRef {
    w.bare_source("demo").await
}

/// Links a fixture customer in Postgres.
async fn link(w: &World, source: &SourceRef, customer: &str, account: &str, company: &str) {
    sqlx::query(
        "INSERT INTO revenue.customer_link (id, source_id, stripe_customer_id, account_ref, account_method, company_id, company_key, company_method)
         VALUES ($1, $2, $3, $4, 'manual', $5, 'C-9', 'manual')",
    )
    .bind(Uuid::now_v7())
    .bind(source.id)
    .bind(customer)
    .bind(account)
    .bind(company.parse::<Uuid>().unwrap())
    .execute(w.test.admin())
    .await
    .unwrap();
}

async fn ledger_states(w: &World) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT stripe_customer_id || '|' || kind || '|' || mrr_delta_cents || '|' || state FROM revenue.movement_ledger ORDER BY stripe_customer_id, effective_at, movement_id",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn the_first_build_restates_everything_and_records_nothing() {
    let w = world!("ledger_first");
    setup(&w).await;
    let b1 = make_build(&w, 1).await;
    // A movement inside the 7-day window is still history on a fresh install.
    marts::add_customer(&w.ch.as_ref().unwrap().handle, &b1.database, "D", 2500).await;
    marts::add_event(
        &w.ch.as_ref().unwrap().handle,
        &b1.database,
        &marts::Ev {
            c: "D",
            reason: "new",
            delta: 2500,
            after: 2500,
            state: "cycle_state",
            ts: "2026-10-19 09:00:00",
            invoice: "in_DT7cD1",
            line: "il_D1",
        },
    )
    .await;
    run(&w, &b1).await;

    assert_eq!(count(&w, RECORDED).await, 0);
    let restated = events(&w, RESTATED).await;
    assert_eq!(
        restated.len(),
        9,
        "the eight fixture movements and the new one"
    );
    assert!(restated.iter().all(|e| e["change"] == "added"));
    assert_eq!(ledger_states(&w).await.len(), 9);
    let state: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT stripe_customer_id, mrr_cents, status FROM revenue.customer_state ORDER BY stripe_customer_id",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert_eq!(
        state,
        vec![
            ("cus_DT7cFixA".to_owned(), 0, "churned".to_owned()),
            ("cus_DT7cFixB".to_owned(), 4000, "paying".to_owned()),
            ("cus_DT7cFixC".to_owned(), 6000, "past_due".to_owned()),
            ("cus_DT7cFixD".to_owned(), 2500, "paying".to_owned()),
        ]
    );
    assert_eq!(count(&w, CHANGED).await, 4);
}

#[tokio::test]
async fn a_new_recent_movement_is_recorded_once_with_the_full_payload() {
    let w = world!("ledger_recorded");
    let source = setup(&w).await;
    link(&w, &source, "cus_DT7cFixB", "quince:ws_b", marts::COMPANY_A).await;
    run(&w, &make_build(&w, 1).await).await;
    let before = (count(&w, RESTATED).await, count(&w, CHANGED).await);

    let b2 = make_build(&w, 2).await;
    let c = &w.ch.as_ref().unwrap().handle;
    marts::add_event(
        c,
        &b2.database,
        &marts::Ev {
            c: "B",
            reason: "expansion",
            delta: 1000,
            after: 5000,
            state: "cycle_state",
            ts: "2026-10-18 12:00:00",
            invoice: "in_DT7cB9",
            line: "il_B9",
        },
    )
    .await;
    mutate(&w, &b2, "ALTER TABLE ${db}.customer_snapshot UPDATE current_mrr = 5000 WHERE customer_id = 'cus_DT7cFixB'").await;
    run(&w, &b2).await;

    let recorded = events(&w, RECORDED).await;
    assert_eq!(recorded.len(), 1);
    let e = &recorded[0];
    assert_eq!(e["source_id"], source.id.to_string());
    assert_eq!(e["stripe_customer_id"], "cus_DT7cFixB");
    assert_eq!(e["account_ref"], "quince:ws_b");
    assert_eq!(e["company_ref"], marts::COMPANY_A);
    assert_eq!(e["movement_type"], "expansion");
    assert_eq!(e["mrr_delta_cents"], 1000);
    assert_eq!(e["mrr_before_cents"], 4000);
    assert_eq!(e["mrr_after_cents"], 5000);
    assert_eq!(e["currency"], "usd");
    assert_eq!(e["effective_at"], "2026-10-18T12:00:00Z");
    assert_eq!(e["billing_interval"], "quarter");
    assert_eq!(e["inferred"], false);
    assert_eq!(e["l8_threshold_cents"], -20000);
    assert!(e["movement_id"].as_str().unwrap().starts_with("mv_"));
    assert_eq!(
        e["revision_at"]
            .as_str()
            .unwrap()
            .parse::<Timestamp>()
            .unwrap(),
        w.clock_now()
    );
    // Nothing else was restated; the customer state change is announced.
    assert_eq!(count(&w, RESTATED).await, before.0);
    let changed = events(&w, CHANGED).await;
    assert_eq!(changed.len(), before.1 + 1);
    let last = changed.last().unwrap();
    assert_eq!(last["stripe_customer_id"], "cus_DT7cFixB");
    assert_eq!(last["mrr_before_cents"], 4000);
    assert_eq!(last["mrr_after_cents"], 5000);
    assert_eq!(last["company_ref"], marts::COMPANY_A);
}

#[tokio::test]
async fn an_old_movement_found_later_is_restated_as_added() {
    let w = world!("ledger_added");
    setup(&w).await;
    run(&w, &make_build(&w, 1).await).await;
    let b2 = make_build(&w, 2).await;
    marts::add_customer(&w.ch.as_ref().unwrap().handle, &b2.database, "D", 700).await;
    marts::add_event(
        &w.ch.as_ref().unwrap().handle,
        &b2.database,
        &marts::Ev {
            c: "D",
            reason: "new",
            delta: 700,
            after: 700,
            state: "cycle_state",
            ts: "2026-04-01 10:00:00",
            invoice: "in_DT7cD2",
            line: "il_D2",
        },
    )
    .await;
    run(&w, &b2).await;
    assert_eq!(count(&w, RECORDED).await, 0);
    let restated = events(&w, RESTATED).await;
    assert_eq!(restated.len(), 9);
    assert_eq!(restated.last().unwrap()["change"], "added");
    assert_eq!(
        restated.last().unwrap()["stripe_customer_id"],
        "cus_DT7cFixD"
    );
}

#[tokio::test]
async fn an_amended_old_movement_is_restated_as_corrected() {
    let w = world!("ledger_corrected");
    setup(&w).await;
    run(&w, &make_build(&w, 1).await).await;
    let b2 = make_build(&w, 2).await;
    mutate(&w, &b2, "ALTER TABLE ${db}.subscription_mrr_events UPDATE mrr_delta = -2500, customer_mrr_after = 6500 WHERE customer_id = 'cus_DT7cFixC' AND reason = 'contraction'").await;
    let revision_before: Timestamp = sqlx::query_scalar(
        "SELECT revision_at FROM revenue.movement_ledger WHERE stripe_customer_id = 'cus_DT7cFixC' AND kind = 'contraction'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    run(&w, &b2).await;
    let restated = events(&w, RESTATED).await;
    let corrected: Vec<&Value> = restated
        .iter()
        .filter(|e| e["change"] == "corrected")
        .collect();
    assert_eq!(corrected.len(), 1);
    assert_eq!(corrected[0]["mrr_delta_cents"], -2500);
    assert_eq!(corrected[0]["mrr_after_cents"], 6500);
    assert_eq!(count(&w, RECORDED).await, 0);
    // The revision moves forward even though the test clock did not.
    let revision: Timestamp = sqlx::query_scalar(
        "SELECT revision_at FROM revenue.movement_ledger WHERE stripe_customer_id = 'cus_DT7cFixC' AND kind = 'contraction'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert!(revision > revision_before, "{revision} > {revision_before}");
    assert_eq!(
        corrected[0]["revision_at"]
            .as_str()
            .unwrap()
            .parse::<Timestamp>()
            .unwrap(),
        revision
    );
}

#[tokio::test]
async fn inferred_churn_removed_by_a_late_invoice_is_retracted_and_can_return() {
    let w = world!("ledger_retracted");
    setup(&w).await;
    run(&w, &make_build(&w, 1).await).await;

    let b2 = make_build(&w, 2).await;
    mutate(&w, &b2, "ALTER TABLE ${db}.subscription_mrr_events DELETE WHERE customer_id = 'cus_DT7cFixA' AND reason = 'churn'").await;
    run(&w, &b2).await;
    let retracted: Vec<Value> = events(&w, RESTATED)
        .await
        .into_iter()
        .filter(|e| e["change"] == "retracted")
        .collect();
    assert_eq!(retracted.len(), 1);
    assert_eq!(retracted[0]["stripe_customer_id"], "cus_DT7cFixA");
    assert_eq!(retracted[0]["movement_type"], "churn");
    assert_eq!(retracted[0]["mrr_delta_cents"], 0);
    assert_eq!(
        retracted[0]["mrr_after_cents"],
        retracted[0]["mrr_before_cents"]
    );
    assert_eq!(retracted[0]["inferred"], true);
    assert!(
        ledger_states(&w)
            .await
            .contains(&"cus_DT7cFixA|churn|-7000|retracted".to_owned())
    );

    // The same cause comes back in a later build: a correction, never a second alert.
    let b3 = make_build(&w, 3).await;
    run(&w, &b3).await;
    let restated = events(&w, RESTATED).await;
    assert_eq!(restated.last().unwrap()["change"], "corrected");
    assert_eq!(restated.last().unwrap()["mrr_delta_cents"], -7000);
    assert!(
        ledger_states(&w)
            .await
            .contains(&"cus_DT7cFixA|churn|-7000|live".to_owned())
    );
    assert_eq!(count(&w, RECORDED).await, 0);
}

#[tokio::test]
async fn a_relabel_within_the_window_is_a_correction_not_a_second_recorded() {
    let w = world!("ledger_relabel");
    setup(&w).await;
    run(&w, &make_build(&w, 1).await).await;

    let b2 = make_build(&w, 2).await;
    let c = &w.ch.as_ref().unwrap().handle;
    marts::add_event(
        c,
        &b2.database,
        &marts::Ev {
            c: "B",
            reason: "contraction",
            delta: -1000,
            after: 3000,
            state: "cycle_state",
            ts: "2026-10-18 12:00:00",
            invoice: "in_DT7cB8",
            line: "il_B8",
        },
    )
    .await;
    run(&w, &b2).await;
    assert_eq!(count(&w, RECORDED).await, 1);

    let b3 = make_build(&w, 3).await;
    marts::add_event(
        c,
        &b3.database,
        &marts::Ev {
            c: "B",
            reason: "churn",
            delta: -4000,
            after: 0,
            state: "cycle_state",
            ts: "2026-10-18 12:00:00",
            invoice: "in_DT7cB8",
            line: "il_B8",
        },
    )
    .await;
    let before = count(&w, RESTATED).await;
    run(&w, &b3).await;
    assert_eq!(count(&w, RECORDED).await, 1, "no second recorded");
    let restated = events(&w, RESTATED).await;
    assert_eq!(restated.len(), before + 1);
    let last = restated.last().unwrap();
    assert_eq!(last["change"], "corrected");
    assert_eq!(last["movement_type"], "churn");
    assert_eq!(last["mrr_delta_cents"], -4000);
    assert_eq!(
        last["movement_id"],
        events(&w, RECORDED).await[0]["movement_id"],
        "the identity does not change with the label"
    );
}

#[tokio::test]
async fn an_unchanged_rebuild_emits_nothing_and_a_rerun_is_idempotent() {
    let w = world!("ledger_idempotent");
    setup(&w).await;
    let b1 = make_build(&w, 1).await;
    run(&w, &b1).await;
    let totals = |w: &World| {
        let w = w.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM events.outbox WHERE type LIKE 'revenue.movement.%' OR type = 'revenue.customer.mrr_changed'",
            )
            .fetch_one(&w)
            .await
            .unwrap()
        }
    };
    let after_first = totals(&w).await;
    assert_eq!(after_first, 8 + 3);
    run(&w, &b1).await;
    assert_eq!(totals(&w).await, after_first, "the same build twice");
    run(&w, &make_build(&w, 2).await).await;
    assert_eq!(totals(&w).await, after_first, "an unchanged rebuild");
}

#[tokio::test]
async fn small_transactions_cover_everything_and_a_partial_run_resumes() {
    let w = world!("ledger_chunks");
    setup(&w).await;
    let b1 = make_build(&w, 1).await;
    LedgerDiff::with_chunk(2).run(&w.deps, &b1).await.unwrap();
    assert_eq!(ledger_states(&w).await.len(), 8);
    assert_eq!(count(&w, RESTATED).await, 8);
    assert_eq!(count(&w, CHANGED).await, 3);
    LedgerDiff::with_chunk(2).run(&w.deps, &b1).await.unwrap();
    assert_eq!(count(&w, RESTATED).await, 8);
}

#[tokio::test]
async fn the_customer_revision_advances_by_a_microsecond_when_the_clock_stands_still() {
    let w = world!("ledger_revision");
    setup(&w).await;
    run(&w, &make_build(&w, 1).await).await;
    let revision = |w: &World| {
        let pool = w.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, Timestamp>(
                "SELECT revision_at FROM revenue.customer_state WHERE stripe_customer_id = 'cus_DT7cFixB'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let first = revision(&w).await;
    assert_eq!(first, w.clock_now());
    let b2 = make_build(&w, 2).await;
    mutate(&w, &b2, "ALTER TABLE ${db}.customer_snapshot UPDATE current_mrr = 4500 WHERE customer_id = 'cus_DT7cFixB'").await;
    run(&w, &b2).await;
    let second = revision(&w).await;
    assert_eq!(
        second.as_jiff(),
        first.as_jiff() + jiff::SignedDuration::from_micros(1)
    );
    let changed = events(&w, CHANGED).await;
    assert_eq!(
        changed.last().unwrap()["revision_at"]
            .as_str()
            .unwrap()
            .parse::<Timestamp>()
            .unwrap(),
        second
    );
}

#[tokio::test]
async fn a_mapping_change_advances_the_customer_revision_and_never_goes_back() {
    let w = world!("ledger_mapping_revision");
    let source = setup(&w).await;
    run(&w, &make_build(&w, 1).await).await;
    let state = |w: &World| {
        let pool = w.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, Timestamp>(
                "SELECT revision_at FROM revenue.customer_state WHERE stripe_customer_id = 'cus_DT7cFixC'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let published = state(&w).await;
    let mut tx = wrapt_db::Tx::begin(&w.deps.db, wrapt_revenue::SCHEMA, &w.system_cx())
        .await
        .unwrap();
    let first =
        wrapt_revenue::bump_customer_revision(&mut tx, source.id, "cus_DT7cFixC", w.clock_now())
            .await
            .unwrap();
    let second =
        wrapt_revenue::bump_customer_revision(&mut tx, source.id, "cus_DT7cFixC", w.clock_now())
            .await
            .unwrap();
    // A customer with no state yet takes the time of the change.
    let unknown =
        wrapt_revenue::bump_customer_revision(&mut tx, source.id, "cus_DT7cNone", w.clock_now())
            .await
            .unwrap();
    tx.commit().await.unwrap();
    let micro = jiff::SignedDuration::from_micros(1);
    assert_eq!(first.as_jiff(), published.as_jiff() + micro);
    assert_eq!(second.as_jiff(), first.as_jiff() + micro);
    assert_eq!(unknown, w.clock_now());
    assert_eq!(state(&w).await, second);
}

#[tokio::test]
async fn a_customer_that_leaves_the_build_has_its_state_cleared_once() {
    let w = world!("ledger_m7");
    setup(&w).await;
    run(&w, &make_build(&w, 1).await).await;
    let mrr_of = |w: &World| {
        let pool = w.test.admin().clone();
        async move {
            sqlx::query_as::<_, (i64, String, Timestamp)>(
                "SELECT mrr_cents, status, revision_at FROM revenue.customer_state WHERE stripe_customer_id = 'cus_DT7cFixC'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let (before, _, revision_before) = mrr_of(&w).await;
    assert!(before > 0);
    let changed_before = count(&w, CHANGED).await;
    // The customer is excluded: it disappears from the next build.
    let b2 = make_build(&w, 2).await;
    mutate(
        &w,
        &b2,
        "ALTER TABLE ${db}.customer_snapshot DELETE WHERE customer_id = 'cus_DT7cFixC'",
    )
    .await;
    mutate(
        &w,
        &b2,
        "ALTER TABLE ${db}.subscription_mrr_events DELETE WHERE customer_id = 'cus_DT7cFixC'",
    )
    .await;
    run(&w, &b2).await;
    let (mrr, status, revision) = mrr_of(&w).await;
    assert_eq!(mrr, 0, "the stale CRM revenue is cleared");
    assert_eq!(status, "churned");
    assert!(revision > revision_before);
    let changed = events(&w, CHANGED).await;
    assert_eq!(changed.len(), changed_before + 1, "one clearing event");
    let last = changed
        .iter()
        .find(|e| e["stripe_customer_id"] == "cus_DT7cFixC" && e["mrr_after_cents"] == 0)
        .expect("a clearing event for the customer");
    assert_eq!(last["mrr_before_cents"], before);
    // A repeat run emits nothing more.
    run(&w, &b2).await;
    assert_eq!(count(&w, CHANGED).await, changed_before + 1);
}

#[tokio::test]
async fn movements_find_their_source_by_warehouse_id_not_by_key() {
    let w = world!("ledger_warehouse");
    // The marts name the source `demo`; its public key is something else, and another source has
    // the key `demo` in a project of its own (and a warehouse identity of its own).
    let insert = |key: &'static str, wh: &'static str, project: String| {
        let pool = w.test.admin().clone();
        async move {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency,
                    reporting_timezone, project_id, warehouse_id)
                 VALUES ($1, $2, $2, $3, $4, '2024-11-20.acacia', 'usd', 'UTC', $5, $6)",
            )
            .bind(id)
            .bind(key)
            .bind(Uuid::now_v7())
            .bind(format!("acct_DT7cLw{wh}"))
            .bind(project.parse::<Uuid>().unwrap())
            .bind(wh)
            .execute(&pool)
            .await
            .unwrap();
            id
        }
    };
    let owner = insert(
        "label",
        "demo",
        "01930000-0000-7000-8000-00000000de01".to_owned(),
    )
    .await;
    let beta = Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, 'beta', 'beta')")
        .bind(beta)
        .execute(w.test.admin())
        .await
        .unwrap();
    let other = insert("demo", "demo_other", beta.to_string()).await;
    run(&w, &make_build(&w, 1).await).await;
    let sources: Vec<Uuid> =
        sqlx::query_scalar("SELECT DISTINCT source_id FROM revenue.movement_ledger")
            .fetch_all(w.test.admin())
            .await
            .unwrap();
    assert_eq!(
        sources,
        [owner],
        "the marts' source_id is the warehouse identity"
    );
    let states: Vec<Uuid> =
        sqlx::query_scalar("SELECT DISTINCT source_id FROM revenue.customer_state")
            .fetch_all(w.test.admin())
            .await
            .unwrap();
    assert_eq!(states, [owner]);
    assert!(!sources.contains(&other));
    for e in events(&w, RESTATED).await {
        assert_eq!(e["source_id"], owner.to_string());
    }
}
