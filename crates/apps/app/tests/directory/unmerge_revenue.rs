//! Revenue's side of undoing a merge (ADR-0126 section 8, OD4 a, plan DR5c part 2): when a
//! Directory organization merge is undone, Revenue puts back the customer links, account-company
//! rows and Unmapped-queue candidates its own re-point moved, only the ones still as the merge
//! left them; a row edited, closed or deleted after the merge stays and is recorded as kept in
//! `revenue.merge_move.undo_outcome`. The consumer `revenue.directory_unmerged` and the reconciler
//! `revenue.directory_unmerged_reconcile` do it, idempotently by the log row. Needs
//! `WRAPT_TEST_DATABASE_URL`.

use uuid::Uuid;
use wrapt_plugins_api::PluginState;
use wrapt_revenue_api::RevenueMapping;

use crate::merge::{W, force_state};
use crate::merge_plugins::{
    SOURCE, current_company, key_of, linked_customer, redeliver, revenue_world, run_jobs,
    suggestion, trim_events_past,
};

type LinkRow = (
    String,
    Option<Uuid>,
    Option<String>,
    Option<String>,
    Option<String>,
);
type SuggestionRow = (
    Uuid,
    String,
    Option<Uuid>,
    Option<String>,
    String,
    Option<String>,
    String,
    String,
);

/// Everything Revenue keeps about the two companies, as sorted tuples: the open customer links,
/// the account-company rows and the candidates (versions, history rows and the display name of a
/// candidate are left out).
#[derive(Debug, PartialEq)]
struct State {
    links: Vec<LinkRow>,
    accounts: Vec<(String, Uuid, String)>,
    suggestions: Vec<SuggestionRow>,
}

async fn state(w: &W) -> State {
    let admin = w.t.test.admin();
    State {
        links: sqlx::query_as(
            "SELECT stripe_customer_id, company_id, company_key, company_method, \
               company_confidence::float8::text FROM revenue.customer_link \
             WHERE valid_to IS NULL ORDER BY stripe_customer_id",
        )
        .fetch_all(admin)
        .await
        .unwrap(),
        accounts: sqlx::query_as(
            "SELECT account_ref, company_id, company_key FROM revenue.account_company \
             ORDER BY account_ref",
        )
        .fetch_all(admin)
        .await
        .unwrap(),
        suggestions: sqlx::query_as(
            "SELECT id, stripe_customer_id, company_id, company_key, reason, score::float8::text, \
               status, created_at::text FROM revenue.link_suggestion ORDER BY id",
        )
        .fetch_all(admin)
        .await
        .unwrap(),
    }
}

/// `(table, row, outcome)` of the log of a merge, sorted.
async fn outcomes(w: &W, record: Uuid) -> Vec<(String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT table_name, row_id, undo_outcome FROM revenue.merge_move \
         WHERE merge_record_id = $1 ORDER BY table_name, row_id",
    )
    .bind(record)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap()
}

fn outcome(list: &[(String, String, Option<String>)], table: &str, row: &str) -> Option<String> {
    list.iter()
        .find(|(t, r, _)| t == table && r == row)
        .and_then(|(_, _, o)| o.clone())
}

async fn undone_rows(w: &W, record: Uuid) -> i64 {
    w.count(&format!(
        "SELECT count(*) FROM revenue.merge_move \
         WHERE merge_record_id = '{record}' AND undone_at IS NOT NULL"
    ))
    .await
}

struct Setup {
    loser: Uuid,
    survivor: Uuid,
    /// The link of a customer of the loser, the dropped candidate and the moved one.
    dropped: Uuid,
    moved: Uuid,
}

async fn setup() -> (W, Setup) {
    let (w, loser, survivor) = revenue_world().await;
    let (loser_key, survivor_key) = (key_of(&w, loser).await, key_of(&w, survivor).await);
    linked_customer(&w, "cus_one", loser).await;
    // A customer of the survivor: the merge never visits it.
    linked_customer(&w, "cus_four", survivor).await;
    sqlx::query(
        "INSERT INTO revenue.account_company (account_ref, company_id, company_key) \
         VALUES ('quince:ws_1', $1, $2), ('quince:ws_2', $3, $4)",
    )
    .bind(loser)
    .bind(&loser_key)
    .bind(survivor)
    .bind(&survivor_key)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let dropped = suggestion(&w, "cus_two", loser).await;
    suggestion(&w, "cus_two", survivor).await;
    let moved = suggestion(&w, "cus_three", loser).await;
    (
        w,
        Setup {
            loser,
            survivor,
            dropped,
            moved,
        },
    )
}

impl Setup {
    /// Merges the loser into the survivor and lets Revenue apply it; the merge record.
    async fn merge(&self, w: &W) -> Uuid {
        let record = w
            .merges()
            .merge_organization(&w.admin, self.loser, self.survivor)
            .await
            .unwrap()
            .merge_record;
        w.drain().await;
        run_jobs(w).await;
        record
    }
}

/// Undoes the merge and lets Revenue restore.
async fn unmerge(w: &W, record: Uuid) {
    w.merges().unmerge(&w.admin, record).await.unwrap();
    w.drain().await;
    run_jobs(w).await;
}

/// A merge undone: every Revenue row of the two companies is as before the merge, every log row is
/// marked restored, and the customer's mapping is announced again.
#[tokio::test]
async fn unmerge_round_trip_revenue() {
    let (w, s) = setup().await;
    let before = state(&w).await;
    let record = s.merge(&w).await;
    assert_ne!(state(&w).await, before);
    assert_eq!(current_company(&w, "cus_one").await, s.survivor);
    let mapped = w.events("revenue.customer.mapped").await;

    unmerge(&w, record).await;
    assert_eq!(state(&w).await, before);
    assert_eq!(current_company(&w, "cus_one").await, s.loser);
    assert!(
        w.events("revenue.customer.mapped").await > mapped,
        "the restore announces the mapping"
    );
    let log = outcomes(&w, record).await;
    assert_eq!(log.len(), 4, "{log:?}");
    assert!(
        log.iter().all(|(.., o)| o.as_deref() == Some("restored")),
        "{log:?}"
    );
    assert_eq!(undone_rows(&w, record).await, 4);
    // The link history is kept: the original row, the merge's row and the restored one.
    assert_eq!(
        w.count("SELECT count(*) FROM revenue.customer_link WHERE stripe_customer_id = 'cus_one'")
            .await,
        3
    );
    // The restored candidate keeps a display name.
    let names: i64 = w
        .count(
            "SELECT count(*) FROM revenue.link_suggestion \
             WHERE company_name IS NOT NULL AND char_length(company_name) > 0",
        )
        .await;
    assert_eq!(names, 3);
}

/// Rows edited after the merge keep the later value and are recorded as kept (`kept_changed`): the
/// customer's link moved to a third company, an account moved on, a candidate dismissed. The
/// dropped candidate nobody touched is restored.
#[tokio::test]
async fn revenue_undo_keeps_edit_made_after_merge() {
    let (w, s) = setup().await;
    let record = s.merge(&w).await;
    let (_, other) = w.company("Other Robotics", "other-robotics.example").await;
    let other_key = key_of(&w, other).await;
    // The current link of cus_one is closed and a new one opened for a third company.
    sqlx::query(
        "UPDATE revenue.customer_link SET valid_to = now() \
         WHERE stripe_customer_id = 'cus_one' AND valid_to IS NULL",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO revenue.customer_link (id, source_id, stripe_customer_id, company_id, \
           company_key, company_method, company_confidence, created_via) \
         VALUES ($1, $2, 'cus_one', $3, $4, 'manual', 1.0, 'test')",
    )
    .bind(Uuid::now_v7())
    .bind(SOURCE)
    .bind(other)
    .bind(&other_key)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE revenue.account_company SET company_id = $1, company_key = $2 \
         WHERE account_ref = 'quince:ws_1'",
    )
    .bind(other)
    .bind(&other_key)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE revenue.link_suggestion SET status = 'dismissed' WHERE id = $1")
        .bind(s.moved)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let edited = state(&w).await;

    unmerge(&w, record).await;
    let after = state(&w).await;
    assert_eq!(
        current_company(&w, "cus_one").await,
        other,
        "the later link stays"
    );
    assert_eq!(
        after.accounts, edited.accounts,
        "the later account row stays"
    );
    assert!(
        after
            .suggestions
            .iter()
            .any(|r| r.0 == s.moved && r.6 == "dismissed" && r.2 == Some(s.survivor)),
        "the dismissed candidate stays where it is: {:?}",
        after.suggestions
    );
    let log = outcomes(&w, record).await;
    assert_eq!(log.iter().filter(|(t, ..)| t == "customer_link").count(), 1);
    for (table, row) in [
        ("customer_link", None),
        ("account_company", Some("quince:ws_1".to_owned())),
        ("link_suggestion", Some(s.moved.to_string())),
    ] {
        let found = log
            .iter()
            .find(|(t, r, _)| t == table && row.as_ref().is_none_or(|x| x == r))
            .unwrap();
        assert_eq!(found.2.as_deref(), Some("kept_changed"), "{log:?}");
    }
    assert_eq!(
        outcome(&log, "link_suggestion", &s.dropped.to_string()).as_deref(),
        Some("restored"),
        "{log:?}"
    );
    assert!(
        after
            .suggestions
            .iter()
            .any(|r| r.0 == s.dropped && r.2 == Some(s.loser)),
        "the dropped candidate is back"
    );
}

/// Rows deleted or closed after the merge are not brought back (`kept_deleted`).
#[tokio::test]
async fn revenue_undo_keeps_row_deleted_after_merge() {
    let (w, s) = setup().await;
    let record = s.merge(&w).await;
    // The merge's link is closed with nothing opened in its place; the account row and the moved
    // candidate are deleted.
    sqlx::query(
        "UPDATE revenue.customer_link SET valid_to = now() \
         WHERE stripe_customer_id = 'cus_one' AND valid_to IS NULL",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query("DELETE FROM revenue.account_company WHERE account_ref = 'quince:ws_1'")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    sqlx::query("DELETE FROM revenue.link_suggestion WHERE id = $1")
        .bind(s.moved)
        .execute(w.t.test.admin())
        .await
        .unwrap();

    unmerge(&w, record).await;
    let log = outcomes(&w, record).await;
    for (table, row) in [
        ("account_company", "quince:ws_1".to_owned()),
        ("link_suggestion", s.moved.to_string()),
    ] {
        assert_eq!(
            outcome(&log, table, &row).as_deref(),
            Some("kept_deleted"),
            "{log:?}"
        );
    }
    let link = log.iter().find(|(t, ..)| t == "customer_link").unwrap();
    assert_eq!(link.2.as_deref(), Some("kept_deleted"), "{log:?}");
    assert_eq!(
        w.count(
            "SELECT count(*) FROM revenue.customer_link \
             WHERE stripe_customer_id = 'cus_one' AND valid_to IS NULL"
        )
        .await,
        0,
        "no link comes back"
    );
    assert_eq!(
        w.count("SELECT count(*) FROM revenue.account_company WHERE account_ref = 'quince:ws_1'")
            .await,
        0
    );
    assert_eq!(
        outcome(&log, "link_suggestion", &s.dropped.to_string()).as_deref(),
        Some("restored"),
        "{log:?}"
    );
}

/// Revenue is off through the undo and the events are trimmed past its cursor: when it is enabled
/// again the reconciler restores.
#[tokio::test]
async fn revenue_unmerge_after_events_expired() {
    let (w, s) = setup().await;
    let before = state(&w).await;
    let record = s.merge(&w).await;
    force_state(&w.t, "revenue", PluginState::Disabled).await;
    w.merges().unmerge(&w.admin, record).await.unwrap();
    let report = w.drain().await;
    assert_eq!(
        report
            .handled
            .get("revenue.directory_unmerged")
            .copied()
            .unwrap_or(0),
        0,
        "{report:?}"
    );
    trim_events_past(&w, "revenue.directory_unmerged").await;
    assert_eq!(w.events("directory.organization.unmerged").await, 0);

    force_state(&w.t, "revenue", PluginState::Enabled).await;
    let p = &w.t.app.platform;
    wrapt_app::modules::revenue::request_directory_unmerged(p, p.clock.now())
        .await
        .unwrap();
    assert_eq!(
        w.count(
            "SELECT count(*) FROM jobs.job WHERE kind = 'revenue.directory_unmerged_reconcile'"
        )
        .await,
        1,
        "the enable step queues a reconciliation"
    );
    assert_eq!(undone_rows(&w, record).await, 0);
    let progress = wrapt_app::modules::revenue::directory_unmerged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 1, "{progress:?}");
    run_jobs(&w).await;
    assert_eq!(state(&w).await, before);
    let again = wrapt_app::modules::revenue::directory_unmerged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(again.applied, 0, "{again:?}");
}

/// The event delivered again and the reconciler after it restore once: no second link, no second
/// `revenue.customer.mapped`.
#[tokio::test]
async fn revenue_unmerge_is_idempotent() {
    let (w, s) = setup().await;
    let before = state(&w).await;
    let record = s.merge(&w).await;
    unmerge(&w, record).await;
    assert_eq!(state(&w).await, before);
    let mapped = w.events("revenue.customer.mapped").await;
    let log = outcomes(&w, record).await;
    let links = w
        .count("SELECT count(*) FROM revenue.customer_link WHERE stripe_customer_id = 'cus_one'")
        .await;

    redeliver(&w, "revenue.directory_unmerged", "revenue").await;
    let report = w.drain().await;
    assert_eq!(
        report.handled["revenue.directory_unmerged"], 1,
        "{report:?}"
    );
    run_jobs(&w).await;
    let p = &w.t.app.platform;
    let progress = wrapt_app::modules::revenue::directory_unmerged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 0, "{progress:?}");
    run_jobs(&w).await;

    assert_eq!(state(&w).await, before);
    assert_eq!(w.events("revenue.customer.mapped").await, mapped);
    assert_eq!(outcomes(&w, record).await, log);
    assert_eq!(
        w.count("SELECT count(*) FROM revenue.customer_link WHERE stripe_customer_id = 'cus_one'")
            .await,
        links
    );
}

/// Revenue is off through the merge and its undo: when it comes back, the consumer and the
/// reconciler apply nothing (the record is undone) and no row is logged.
#[tokio::test]
async fn revenue_merge_skips_an_undone_merge() {
    let (w, s) = setup().await;
    let before = state(&w).await;
    w.drain().await;
    force_state(&w.t, "revenue", PluginState::Disabled).await;
    let done = w
        .merges()
        .merge_organization(&w.admin, s.loser, s.survivor)
        .await
        .unwrap();
    w.merges()
        .unmerge(&w.admin, done.merge_record)
        .await
        .unwrap();
    w.drain().await;

    force_state(&w.t, "revenue", PluginState::Enabled).await;
    let report = w.drain().await;
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    run_jobs(&w).await;
    let p = &w.t.app.platform;
    let progress = wrapt_app::modules::revenue::directory_merged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 0, "{progress:?}");
    run_jobs(&w).await;
    assert_eq!(w.count("SELECT count(*) FROM revenue.merge_move").await, 0);
    assert_eq!(state(&w).await, before);
}

/// The log is gone (the plugin's purge or an erasure removed it): the undo succeeds, Revenue
/// restores nothing and nothing fails.
#[tokio::test]
async fn revenue_unmerge_with_purged_log_restores_nothing() {
    let (w, s) = setup().await;
    let record = s.merge(&w).await;
    let merged = state(&w).await;
    sqlx::query("DELETE FROM revenue.merge_move")
        .execute(w.t.test.admin())
        .await
        .unwrap();

    w.merges().unmerge(&w.admin, record).await.unwrap();
    let report = w.drain().await;
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    run_jobs(&w).await;
    let p = &w.t.app.platform;
    let progress = wrapt_app::modules::revenue::directory_unmerged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 0, "{progress:?}");
    assert_eq!(state(&w).await, merged);
    assert_eq!(w.count("SELECT count(*) FROM revenue.merge_move").await, 0);
}

type OpenLink = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<Uuid>,
    Option<String>,
    Option<String>,
);

/// The open link of a customer: the account side, the company and the methods and confidences.
async fn open_link(w: &W, customer: &str) -> OpenLink {
    sqlx::query_as(
        "SELECT account_ref, account_method, account_confidence::float8::text, company_id, \
           company_method, company_confidence::float8::text FROM revenue.customer_link \
         WHERE stripe_customer_id = $1 AND valid_to IS NULL",
    )
    .bind(customer)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap()
}

/// Merges `loser` into `survivor` and lets Revenue apply it; the merge record.
async fn merge_pair(w: &W, loser: Uuid, survivor: Uuid) -> Uuid {
    let record = w
        .merges()
        .merge_organization(&w.admin, loser, survivor)
        .await
        .unwrap()
        .merge_record;
    w.drain().await;
    run_jobs(w).await;
    record
}

/// A customer linked to A (with an account side), A merged into B and B into C.
async fn chain() -> (W, [Uuid; 3], [Uuid; 2], OpenLink) {
    let (w, a, b) = revenue_world().await;
    let (_, c) = w.company("Kestrel Group", "kestrel-group.example").await;
    linked_customer(&w, "cus_chain", a).await;
    sqlx::query(
        "UPDATE revenue.customer_link SET account_ref = 'quince:ws_9', \
           account_method = 'product_trait', account_confidence = 0.9 \
         WHERE stripe_customer_id = 'cus_chain'",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let before = open_link(&w, "cus_chain").await;
    let first = merge_pair(&w, a, b).await;
    let second = merge_pair(&w, b, c).await;
    assert_eq!(current_company(&w, "cus_chain").await, c);
    (w, [a, b, c], [first, second], before)
}

/// A -> B then B -> C, undone latest first: the second undo recognises the link the first one
/// opened as the restoration of the link its own merge made, so the customer is back on A with the
/// account side, method and confidence it had before the first merge.
#[tokio::test]
async fn revenue_undo_unwinds_a_merge_chain() {
    let (w, [a, b, _], [first, second], before) = chain().await;

    unmerge(&w, second).await;
    assert_eq!(current_company(&w, "cus_chain").await, b);
    unmerge(&w, first).await;
    assert_eq!(current_company(&w, "cus_chain").await, a);
    assert_eq!(open_link(&w, "cus_chain").await, before);
    let log = outcomes(&w, first).await;
    let link: Vec<_> = log.iter().filter(|(t, ..)| t == "customer_link").collect();
    assert_eq!(link.len(), 1, "{log:?}");
    assert_eq!(link[0].2.as_deref(), Some("restored"), "{log:?}");
}

/// The same chain, but the customer is relinked by hand to another organization after the first
/// undo: the second undo keeps the manual link and records it as kept.
#[tokio::test]
async fn revenue_undo_keeps_a_manual_relink_in_a_chain() {
    let (w, _, [first, second], _) = chain().await;
    let (other_key, other) = w.company("Other Robotics", "other-robotics.example").await;

    unmerge(&w, second).await;
    wrapt_app::revenue_service(&w.t.app.platform)
        .link_customer(
            &w.admin,
            "quince",
            "cus_chain",
            wrapt_revenue_api::LinkCustomer {
                account_ref: None,
                company_key: Some(other_key),
            },
        )
        .await
        .unwrap();
    assert_eq!(current_company(&w, "cus_chain").await, other);
    unmerge(&w, first).await;
    assert_eq!(
        current_company(&w, "cus_chain").await,
        other,
        "the manual link stays"
    );
    let log = outcomes(&w, first).await;
    let link: Vec<_> = log.iter().filter(|(t, ..)| t == "customer_link").collect();
    assert_eq!(link.len(), 1, "{log:?}");
    assert_eq!(link[0].2.as_deref(), Some("kept_changed"), "{log:?}");
}
