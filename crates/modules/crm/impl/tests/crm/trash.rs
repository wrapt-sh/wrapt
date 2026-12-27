//! The deal and company trash (ADR-0019 "soft-deleted entities, 30 days"): a deal or company that
//! sat in the trash past the horizon is hard-deleted with what hangs off it, through the privacy
//! sweeper's `crm.trash` rule so legal holds apply. Fictional data only.

use std::sync::Arc;

use serde_json::json;
use uuid::Uuid;
use wrapt_crm::CrmPrivacyHandler;
use wrapt_crm_api::MergeCompany;
use wrapt_privacy_api::{Cutoffs, ExpireReport, LegalHolds, PrivacyCtx, PrivacyHandler};

use crate::support::{Fx, admin, cmd, pii_admin, pii_member};

const RULE: &str = "crm.trash";

/// The merge and erasure lock key (`MERGE_ERASURE_LOCK` in `service/merge.rs`).
const MERGE_ERASURE_LOCK: i64 = 0x4352_4d5f_4d45_5247;

fn purged(report: &ExpireReport, store: &str) -> u64 {
    report
        .entries
        .iter()
        .filter(|e| e.rule == RULE && e.store == store)
        .map(|e| e.deleted)
        .sum()
}

async fn id_of(fx: &Fx, table: &str, number: i64) -> Uuid {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT id FROM crm.{table} WHERE number = $1"
    )))
    .bind(number)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn rows(fx: &Fx, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM crm.{table}"
    )))
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

/// Rows left in `crm.<table>` with the id.
async fn exists(fx: &Fx, table: &str, id: Uuid) -> bool {
    let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM crm.{table} WHERE id = $1"
    )))
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    n > 0
}

/// A company with a deal; returns their ids.
async fn pair(fx: &Fx, name: &str, domain: &str) -> (Uuid, Uuid) {
    let made = fx
        .service
        .create_company(
            &fx.cx(pii_member(1)),
            cmd(json!({"name": name, "domains": [domain], "deal": {}})),
        )
        .await
        .unwrap();
    let company = id_of(
        fx,
        "company",
        made.key.trim_start_matches("C-").parse().unwrap(),
    )
    .await;
    let deal = sqlx::query_scalar("SELECT id FROM crm.deal WHERE company_id = $1 ORDER BY number")
        .bind(company)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    (company, deal)
}

/// A company with no deal.
async fn company(fx: &Fx, name: &str, domain: &str) -> Uuid {
    let made = fx
        .service
        .create_company(
            &fx.cx(pii_member(1)),
            cmd(json!({"name": name, "domains": [domain]})),
        )
        .await
        .unwrap();
    id_of(
        fx,
        "company",
        made.key.trim_start_matches("C-").parse().unwrap(),
    )
    .await
}

async fn person(fx: &Fx, name: &str, email: &str) -> Uuid {
    let made = fx
        .service
        .ensure_person(
            &fx.cx(pii_member(1)),
            cmd(json!({"full_name": name, "email": email})),
        )
        .await
        .unwrap();
    id_of(
        fx,
        "person",
        made.person.key.trim_start_matches("P-").parse().unwrap(),
    )
    .await
}

/// Trashes the row as the service's delete does, `days` before the fixture clock.
async fn trash(fx: &Fx, table: &str, id: Uuid, days: i64) {
    let now = fx.system_cx().now();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE crm.{table} SET deleted_at = $2::timestamptz - make_interval(days => $3::int) WHERE id = $1"
    )))
    .bind(id)
    .bind(now)
    .bind(i32::try_from(days).unwrap())
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE graph.entity SET state = 'deleted' WHERE id = $1 AND state = 'active'")
        .bind(id)
        .execute(fx.test.admin())
        .await
        .unwrap();
}

/// A timeline item of the company, optionally of a deal and linking a person.
async fn item(fx: &Fx, company: Uuid, deal: Option<Uuid>, person: Option<Uuid>, tag: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO crm.timeline_item (id, company_id, deal_id, person_id, occurred_at, kind, source_module, subject_ref, visibility_ref, visibility_entity_id, dedupe_key, payload, updated_at) VALUES ($1, $2, $3, $4, now(), 'meeting.held', 'meetings', NULL, 'C-1', $2, $5, '{}', now())")
        .bind(id)
        .bind(company)
        .bind(deal)
        .bind(person)
        .bind(format!("meeting.held:{tag}"))
        .execute(fx.test.admin())
        .await
        .unwrap();
    id
}

fn merge(into: &str) -> MergeCompany {
    cmd(json!({"into": into}))
}

async fn graph_state(fx: &Fx, id: Uuid) -> String {
    sqlx::query_scalar("SELECT state FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

fn cutoffs(fx: &Fx, holds: LegalHolds, with_rule: bool) -> Cutoffs {
    let now = fx.system_cx().now();
    let mut before = std::collections::BTreeMap::new();
    if with_rule {
        let cut = now.as_jiff() - jiff::SignedDuration::from_hours(24 * 30);
        before.insert(RULE.to_owned(), wrapt_core::Timestamp::from_jiff(cut));
    }
    Cutoffs { now, before, holds }
}

async fn run_with(
    handler: &CrmPrivacyHandler,
    fx: &Fx,
    holds: LegalHolds,
    with_rule: bool,
) -> ExpireReport {
    let pcx = PrivacyCtx::system("crm", fx.clock.clone(), holds.clone(), None);
    handler
        .expire(&pcx, &cutoffs(fx, holds, with_rule))
        .await
        .unwrap()
}

fn handler(fx: &Fx) -> CrmPrivacyHandler {
    CrmPrivacyHandler::new(wrapt_crm::privacy(fx.deps.clone()))
}

#[tokio::test]
async fn a_deal_and_a_company_trashed_past_the_horizon_go_with_what_hangs_off_them() {
    let fx = Fx::new().await;
    let (c1, d1) = pair(&fx, "Kestrel Robotics", "kestrel.example").await;
    let (c2, d2) = pair(&fx, "Kestrel Robotics Ltd", "kestrel-ltd.example").await;
    let keeper = person(&fx, "Jonas Example", "jonas@kestrel.example").await;
    fx.service
        .add_contact(
            &fx.cx(pii_member(1)),
            "C-1",
            cmd(json!({"person": "P-1", "title": "CTO"})),
        )
        .await
        .unwrap();
    fx.service
        .merge_company(&fx.cx(admin(1)), "C-2", merge("C-1"), None)
        .await
        .unwrap();
    // Rows of the other children the purge deletes.
    let admin_pool = fx.test.admin();
    for (entity, key) in [
        (d1, "test_a"),
        (d2, "test_a"),
        (c1, "test_b"),
        (c2, "test_b"),
    ] {
        sqlx::query("INSERT INTO crm.field_source (entity_id, field_key, source_kind, applied_at, applied_by) VALUES ($1, $2, 'user', now(), '{}')")
            .bind(entity)
            .bind(key)
            .execute(admin_pool)
            .await
            .unwrap();
    }
    for (deal, company, tag) in [(d1, c1, "a"), (d2, c1, "b")] {
        sqlx::query("INSERT INTO crm.linked_task (task_id, task_key, company_id, deal_id, via, status, task_version, set_at, updated_at) VALUES ($1, $2, $3, $4, 'source', 'todo', 1, now(), now())")
            .bind(Uuid::now_v7())
            .bind(format!("T-{tag}"))
            .bind(company)
            .bind(deal)
            .execute(admin_pool)
            .await
            .unwrap();
    }
    for deal in [d1, d2] {
        sqlx::query("INSERT INTO crm.deal_price (deal_id, source_key, stripe_price_id, stripe_product_id, product_name, currency, billing_scheme, price_type, snapshot_hash, snapshotted_at) VALUES ($1, 'stripe-main', $2, 'prod_x', 'Pro', 'usd', 'per_unit', 'recurring', 'h', now())")
            .bind(deal)
            .bind(format!("price_{deal}"))
            .execute(admin_pool)
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO crm.company_summary (company_id, refreshed_at) VALUES ($1, now()) ON CONFLICT DO NOTHING")
        .bind(c1)
        .execute(admin_pool)
        .await
        .unwrap();
    item(&fx, c1, Some(d1), None, "deal").await;
    // Every child table has rows to lose.
    for table in [
        "timeline_item",
        "field_source",
        "linked_task",
        "deal_stage_entry",
        "deal_price",
        "company_domain",
        "affiliation",
        "company_summary",
        "merge_record",
    ] {
        assert!(rows(&fx, table).await > 0, "{table} has rows");
    }
    assert_eq!(fx.count("deal").await, 2);
    assert_eq!(fx.count("company").await, 2);
    trash(&fx, "deal", d1, 31).await;
    trash(&fx, "company", c1, 31).await;

    let report = fx.sweep_trash(LegalHolds::empty()).await;

    assert_eq!(purged(&report, "crm.deal"), 1);
    assert_eq!(purged(&report, "crm.company"), 1);
    for table in [
        "deal",
        "company",
        "timeline_item",
        "linked_task",
        "deal_stage_entry",
        "deal_price",
        "company_domain",
        "affiliation",
        "company_summary",
        "merge_record",
    ] {
        assert_eq!(rows(&fx, table).await, 0, "{table}");
    }
    // Only the live person's field sources remain.
    let others: i64 =
        sqlx::query_scalar("SELECT count(*) FROM crm.field_source WHERE entity_id <> $1")
            .bind(keeper)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(others, 0, "field_source");
    assert_eq!(graph_state(&fx, d1).await, "purged");
    assert_eq!(graph_state(&fx, c1).await, "purged");
    // The person the company linked is not the trash's to delete.
    assert!(exists(&fx, "person", keeper).await);
}

#[tokio::test]
async fn younger_trash_and_live_records_stay() {
    let fx = Fx::new().await;
    let (young_c, young_d) = pair(&fx, "Tessellate AI", "tessellate.example").await;
    let (live_c, live_d) = pair(&fx, "Heron Freight", "heron.example").await;
    trash(&fx, "deal", young_d, 29).await;
    trash(&fx, "company", young_c, 29).await;

    let report = fx.sweep_trash(LegalHolds::empty()).await;

    assert_eq!(
        purged(&report, "crm.deal") + purged(&report, "crm.company"),
        0
    );
    for (table, id) in [
        ("deal", young_d),
        ("company", young_c),
        ("deal", live_d),
        ("company", live_c),
    ] {
        assert!(exists(&fx, table, id).await, "{table} {id}");
    }
}

#[tokio::test]
async fn a_held_deal_stays_and_keeps_its_company() {
    let fx = Fx::new().await;
    let (held_c, held_d) = pair(&fx, "Kestrel Robotics", "kestrel.example").await;
    let (free_c, free_d) = pair(&fx, "Tessellate AI", "tessellate.example").await;
    for (c, d) in [(held_c, held_d), (free_c, free_d)] {
        trash(&fx, "deal", d, 31).await;
        trash(&fx, "company", c, 31).await;
    }

    let report = fx.sweep_trash(LegalHolds::new([held_d])).await;

    assert_eq!(purged(&report, "crm.deal"), 1);
    assert_eq!(purged(&report, "crm.company"), 1);
    assert!(exists(&fx, "deal", held_d).await);
    assert!(
        exists(&fx, "company", held_c).await,
        "a held deal keeps its company"
    );
    assert!(!exists(&fx, "deal", free_d).await);
    assert!(!exists(&fx, "company", free_c).await);
}

#[tokio::test]
async fn a_held_company_stays_with_its_deals() {
    let fx = Fx::new().await;
    let (held_c, held_d) = pair(&fx, "Kestrel Robotics", "kestrel.example").await;
    // A live, held company with a trashed deal: the deal's purge deletes part of its record.
    let (live_c, live_d) = pair(&fx, "Heron Freight", "heron.example").await;
    trash(&fx, "deal", held_d, 31).await;
    trash(&fx, "company", held_c, 31).await;
    trash(&fx, "deal", live_d, 31).await;

    let report = fx.sweep_trash(LegalHolds::new([held_c, live_c])).await;

    assert_eq!(
        purged(&report, "crm.deal") + purged(&report, "crm.company"),
        0
    );
    for (table, id) in [
        ("deal", held_d),
        ("company", held_c),
        ("deal", live_d),
        ("company", live_c),
    ] {
        assert!(exists(&fx, table, id).await, "{table} {id}");
    }
}

#[tokio::test]
async fn a_hold_on_a_merged_away_deal_or_company_keeps_its_survivor() {
    let fx = Fx::new().await;
    let (c1, d1) = pair(&fx, "Kestrel Robotics", "kestrel.example").await;
    let (c2, d2) = pair(&fx, "Kestrel Robotics Ltd", "kestrel-ltd.example").await;
    fx.service
        .merge_company(&fx.cx(admin(1)), "C-2", merge("C-1"), None)
        .await
        .unwrap();
    trash(&fx, "deal", d1, 31).await;
    trash(&fx, "company", c1, 31).await;

    // The merged-away deal is held.
    fx.sweep_trash(LegalHolds::new([d2])).await;
    assert!(exists(&fx, "deal", d1).await && exists(&fx, "company", c1).await);
    // The merged-away company is held.
    fx.sweep_trash(LegalHolds::new([c2])).await;
    assert!(exists(&fx, "deal", d1).await && exists(&fx, "company", c1).await);
    // Released.
    let report = fx.sweep_trash(LegalHolds::empty()).await;
    assert_eq!(purged(&report, "crm.deal"), 1);
    assert_eq!(purged(&report, "crm.company"), 1);
    assert!(!exists(&fx, "company", c1).await && !exists(&fx, "company", c2).await);
}

#[tokio::test]
async fn a_company_with_a_held_affiliated_person_stays() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    let direct = company(&fx, "Kestrel Robotics", "kestrel.example").await;
    let via_merge = company(&fx, "Tessellate AI", "tessellate.example").await;
    let held = person(&fx, "Hal Example", "hal@kestrel.example").await;
    let survivor = person(&fx, "Sue Example", "sue@tessellate.example").await;
    let loser = person(&fx, "Sue E. Example", "sue.e@elsewhere.example").await;
    fx.service
        .add_contact(&cx, "C-1", cmd(json!({"person": "P-1"})))
        .await
        .unwrap();
    fx.service
        .add_contact(&cx, "C-2", cmd(json!({"person": "P-2"})))
        .await
        .unwrap();
    fx.service
        .merge_person(
            &fx.cx(pii_admin(1)),
            "P-3",
            cmd(json!({"into": "P-2"})),
            None,
        )
        .await
        .unwrap();
    for c in [direct, via_merge] {
        trash(&fx, "company", c, 31).await;
    }

    // The held people are live (not in the trash); the hold is on the affiliated person of the
    // first company and on a person merged into the affiliated one of the second.
    let report = fx.sweep_trash(LegalHolds::new([held, loser])).await;
    assert_eq!(purged(&report, "crm.company"), 0);
    assert!(exists(&fx, "company", direct).await);
    assert!(exists(&fx, "company", via_merge).await);
    let report = fx.sweep_trash(LegalHolds::new([held])).await;
    assert_eq!(
        purged(&report, "crm.company"),
        1,
        "only the merged one is free"
    );
    assert!(exists(&fx, "company", direct).await);
    assert!(!exists(&fx, "company", via_merge).await);
    let report = fx.sweep_trash(LegalHolds::empty()).await;
    assert_eq!(purged(&report, "crm.company"), 1);
    assert!(!exists(&fx, "company", direct).await);
    assert!(exists(&fx, "person", held).await && exists(&fx, "person", survivor).await);
}

#[tokio::test]
async fn a_deal_or_company_whose_timeline_links_a_held_person_stays() {
    let fx = Fx::new().await;
    let (deal_c, deal_d) = pair(&fx, "Kestrel Robotics", "kestrel.example").await;
    let bare = company(&fx, "Tessellate AI", "tessellate.example").await;
    let (free_c, free_d) = pair(&fx, "Heron Freight", "heron.example").await;
    let held = person(&fx, "Hal Example", "hal@kestrel.example").await;
    item(&fx, deal_c, Some(deal_d), Some(held), "on-deal").await;
    item(&fx, bare, None, Some(held), "on-company").await;
    trash(&fx, "deal", deal_d, 31).await;
    trash(&fx, "company", deal_c, 31).await;
    trash(&fx, "company", bare, 31).await;
    trash(&fx, "deal", free_d, 31).await;
    trash(&fx, "company", free_c, 31).await;

    let report = fx.sweep_trash(LegalHolds::new([held])).await;

    assert_eq!(purged(&report, "crm.deal"), 1);
    assert_eq!(purged(&report, "crm.company"), 1);
    assert!(exists(&fx, "deal", deal_d).await);
    assert!(
        exists(&fx, "company", deal_c).await,
        "the deal keeps its company"
    );
    assert!(exists(&fx, "company", bare).await);
    assert!(!exists(&fx, "deal", free_d).await);
    assert!(!exists(&fx, "company", free_c).await);
}

#[tokio::test]
async fn a_released_hold_lets_them_go_on_the_next_run() {
    let fx = Fx::new().await;
    let (c, d) = pair(&fx, "Kestrel Robotics", "kestrel.example").await;
    trash(&fx, "deal", d, 31).await;
    trash(&fx, "company", c, 31).await;

    let held = fx.sweep_trash(LegalHolds::new([d])).await;
    assert_eq!(purged(&held, "crm.deal") + purged(&held, "crm.company"), 0);
    assert!(exists(&fx, "deal", d).await && exists(&fx, "company", c).await);

    let released = fx.sweep_trash(LegalHolds::empty()).await;
    assert_eq!(purged(&released, "crm.deal"), 1);
    assert_eq!(purged(&released, "crm.company"), 1);
    assert!(!exists(&fx, "deal", d).await && !exists(&fx, "company", c).await);

    let again = fx.sweep_trash(LegalHolds::empty()).await;
    assert_eq!(
        purged(&again, "crm.deal") + purged(&again, "crm.company"),
        0
    );
}

#[tokio::test]
async fn without_a_cutoff_nothing_goes() {
    let fx = Fx::new().await;
    let (c, d) = pair(&fx, "Kestrel Robotics", "kestrel.example").await;
    trash(&fx, "deal", d, 400).await;
    trash(&fx, "company", c, 400).await;

    let report = run_with(&handler(&fx), &fx, LegalHolds::empty(), false).await;

    assert!(report.entries.iter().all(|e| e.rule != RULE));
    assert!(exists(&fx, "deal", d).await && exists(&fx, "company", c).await);
}

/// A probe that says every module is off.
struct AllOff;

impl wrapt_plugins_api::ModuleProbe for AllOff {
    fn enabled(&self, _: &str) -> bool {
        false
    }
}

#[tokio::test]
async fn the_trash_runs_while_the_plugin_is_off_and_pauses_while_the_crm_is_switched_off() {
    let fx = Fx::new().await;
    let (c, d) = pair(&fx, "Kestrel Robotics", "kestrel.example").await;
    trash(&fx, "deal", d, 31).await;
    trash(&fx, "company", c, 31).await;
    // Switched off by the admin setting: the sweep pauses quietly.
    fx.gate(false).await;
    let paused = fx.sweep_trash(LegalHolds::empty()).await;
    assert!(paused.entries.iter().all(|e| e.rule != RULE));
    assert!(exists(&fx, "deal", d).await && exists(&fx, "company", c).await);
    fx.gate(true).await;

    // The plugin is off (retention mode): the purge still runs.
    let off = CrmPrivacyHandler::new(wrapt_crm::privacy(wrapt_crm::CrmDeps {
        availability: Arc::new(AllOff),
        ..fx.deps.clone()
    }));
    let report = run_with(&off, &fx, LegalHolds::empty(), true).await;

    assert_eq!(purged(&report, "crm.deal"), 1);
    assert_eq!(purged(&report, "crm.company"), 1);
    assert!(!exists(&fx, "deal", d).await && !exists(&fx, "company", c).await);
}

#[tokio::test]
async fn housekeeping_no_longer_purges_the_trash() {
    let fx = Fx::new().await;
    let (c, d) = pair(&fx, "Kestrel Robotics", "kestrel.example").await;
    trash(&fx, "deal", d, 31).await;
    trash(&fx, "company", c, 31).await;
    sqlx::query("INSERT INTO crm.tool_request (actor_key, idempotency_key, tool, request_hash, result, created_at) VALUES ('u', 'old', 'crm.test', 'h', '{}', $1::timestamptz - interval '40 days')")
        .bind(fx.system_cx().now())
        .execute(fx.test.admin())
        .await
        .unwrap();

    fx.run_job("crm.housekeeping").await;

    assert!(exists(&fx, "deal", d).await && exists(&fx, "company", c).await);
    assert_eq!(
        rows(&fx, "tool_request").await,
        0,
        "housekeeping still clears old requests"
    );
}

#[tokio::test]
async fn the_entry_carries_the_trash_rule_as_a_sweeper_rule() {
    use wrapt_privacy_api::{Category, Enforcement, Retention};
    let fx = Fx::new().await;
    let entry = wrapt_crm::privacy_entry(Arc::new(handler(&fx)));
    let rule = entry
        .retention
        .iter()
        .find(|r| r.key == wrapt_crm::TRASH_RULE)
        .expect("the rule");
    assert_eq!(rule.key, "crm.trash");
    assert_eq!(rule.enforcement, Enforcement::Sweeper);
    assert_eq!(rule.default, Retention::Days(30));
    assert_eq!(rule.category, Category::Work);
    assert!(rule.hold_exempt_reason.is_none(), "holds apply");
}

/// A merge takes the merge/erasure lock shared and moves timeline items without
/// locking the deal row. The purge takes it exclusively, so it waits for the merge and then sees
/// what the merge linked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_merge_that_links_a_held_person_while_the_purge_waits_keeps_the_deal() {
    let fx = Fx::new().await;
    let (c, d) = pair(&fx, "Kestrel Robotics", "kestrel.example").await;
    let held = person(&fx, "Hal Example", "hal@kestrel.example").await;
    let linked = item(&fx, c, Some(d), None, "to-move").await;
    trash(&fx, "deal", d, 31).await;
    trash(&fx, "company", c, 31).await;

    // A transaction that holds the shared side, as a merge does.
    let mut merging = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(MERGE_ERASURE_LOCK)
        .execute(&mut *merging)
        .await
        .unwrap();

    let sweep = {
        let handler = Arc::new(handler(&fx));
        let holds = LegalHolds::new([held]);
        let pcx = PrivacyCtx::system("crm", fx.clock.clone(), holds.clone(), None);
        let cutoffs = cutoffs(&fx, holds, true);
        tokio::spawn(async move { handler.expire(&pcx, &cutoffs).await })
    };
    // Wait until the purge queues behind the merge (an ungranted advisory lock).
    let mut queued = false;
    for _ in 0..50 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        if waiting > 0 {
            queued = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let moved = async {
        sqlx::query("UPDATE crm.timeline_item SET person_id = $2 WHERE id = $1")
            .bind(linked)
            .bind(held)
            .execute(&mut *merging)
            .await
            .unwrap();
        merging.commit().await.unwrap();
    };
    moved.await;
    let report = sweep.await.unwrap().unwrap();

    assert!(queued, "the purge waits for the shared holder");
    assert_eq!(
        purged(&report, "crm.deal") + purged(&report, "crm.company"),
        0
    );
    assert!(
        exists(&fx, "deal", d).await,
        "the deal now links a held person"
    );
    assert!(exists(&fx, "company", c).await);
}

/// Inserts a timeline item in the open transaction, as an ordinary timeline writer does: no
/// merge/erasure lock, only the foreign-key `FOR KEY SHARE` on the company row.
async fn insert_item_in(
    tx: &mut sqlx::PgConnection,
    company: Uuid,
    deal: Option<Uuid>,
    person: Uuid,
    tag: &str,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO crm.timeline_item (id, company_id, deal_id, person_id, occurred_at, kind, source_module, subject_ref, visibility_ref, visibility_entity_id, dedupe_key, payload, updated_at) VALUES ($1, $2, $3, $4, now(), 'meeting.held', 'meetings', NULL, 'C-1', $2, $5, '{}', now())")
        .bind(id)
        .bind(company)
        .bind(deal)
        .bind(person)
        .bind(format!("meeting.held:{tag}"))
        .execute(&mut *tx)
        .await
        .unwrap();
    id
}

/// Starts the sweep with the person held and waits (bounded) until a backend waits on a lock.
async fn sweep_until_it_waits(
    fx: &Fx,
    held: Uuid,
) -> (
    tokio::task::JoinHandle<Result<ExpireReport, wrapt_privacy_api::PrivacyError>>,
    bool,
) {
    let handler = Arc::new(handler(fx));
    let holds = LegalHolds::new([held]);
    let pcx = PrivacyCtx::system("crm", fx.clock.clone(), holds.clone(), None);
    let cutoffs = cutoffs(fx, holds, true);
    let sweep = tokio::spawn(async move { handler.expire(&pcx, &cutoffs).await });
    // Row locks wait on `transactionid`, which `pg_locks.database` does not show.
    let mut queued = false;
    for _ in 0..50 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        if waiting > 0 {
            queued = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    (sweep, queued)
}

/// An ordinary timeline writer takes no merge/erasure lock; its insert
/// holds `FOR KEY SHARE` on the company row. The purge must wait for it and then see the item.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_timeline_item_for_a_held_person_written_while_the_company_purge_waits_keeps_the_company()
{
    let fx = Fx::new().await;
    let c = company(&fx, "Kestrel Robotics", "kestrel.example").await;
    let held = person(&fx, "Hal Example", "hal@kestrel.example").await;
    trash(&fx, "company", c, 31).await;

    let mut writer = fx.test.admin().begin().await.unwrap();
    let new_item = insert_item_in(&mut writer, c, None, held, "late").await;

    let (sweep, queued) = sweep_until_it_waits(&fx, held).await;
    writer.commit().await.unwrap();
    let report = sweep.await.unwrap().unwrap();

    assert!(queued, "the purge waits for the in-flight timeline writer");
    assert_eq!(purged(&report, "crm.company"), 0);
    assert!(
        exists(&fx, "company", c).await,
        "the item links a held person"
    );
    assert!(exists(&fx, "timeline_item", new_item).await);
}

/// The same for a deal: `timeline_item.deal_id` has no foreign key, so the writer locks only the
/// deal's company row, never the deal row.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_timeline_item_for_a_held_person_written_while_the_deal_purge_waits_keeps_the_deal() {
    let fx = Fx::new().await;
    let (c, d) = pair(&fx, "Kestrel Robotics", "kestrel.example").await;
    let held = person(&fx, "Hal Example", "hal@kestrel.example").await;
    trash(&fx, "deal", d, 31).await;
    trash(&fx, "company", c, 31).await;

    let mut writer = fx.test.admin().begin().await.unwrap();
    let new_item = insert_item_in(&mut writer, c, Some(d), held, "late").await;

    let (sweep, queued) = sweep_until_it_waits(&fx, held).await;
    writer.commit().await.unwrap();
    let report = sweep.await.unwrap().unwrap();

    assert!(queued, "the purge waits for the in-flight timeline writer");
    assert_eq!(
        purged(&report, "crm.deal") + purged(&report, "crm.company"),
        0
    );
    assert!(exists(&fx, "deal", d).await, "the item links a held person");
    assert!(exists(&fx, "company", c).await);
    assert!(exists(&fx, "timeline_item", new_item).await);
}
