//! Meetings' and Revenue's side of a merge the Directory performed (ADR-0126 section 8, DR5b):
//! each plugin applies `directory.*.merged` to its own rows, logs every moved row in its own
//! `merge_move` table (before-image and post-merge value, 90 days), and has a reconciler over the
//! Directory's merge records so a merge whose events retention trimmed past the plugin's cursor
//! (`events.consumer_gap`) still moves. Needs `WRAPT_TEST_DATABASE_URL`.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_plugins_api::PluginState;
use wrapt_privacy_api::{LegalHolds, PrivacyCtx, PrivacyHandler};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::merge::{W, force_state, world, world_with_files};
use crate::support::MAYA;

const VIA: &str = r#"{"kind":"test"}"#;

pub(crate) async fn key_of(w: &W, id: Uuid) -> String {
    sqlx::query_scalar("SELECT prefix || '-' || number FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

pub(crate) async fn run_jobs(w: &W) {
    wrapt_testkit::jobs::drain_until_idle(
        &w.t.app.jobs,
        &w.t.app.platform.db,
        wrapt_testkit::jobs::DrainOptions::new(),
    )
    .await
    .unwrap();
}

/// The consumer is behind: its events are published, then aged and trimmed past its cursor, and
/// `events.consumer_gap` records it.
pub(crate) async fn trim_events_past(w: &W, consumer: &str) {
    sqlx::query(
        "UPDATE events.outbox SET occurred_at = '2026-08-01 00:00:00+00' WHERE type LIKE 'directory.%'",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO events.consumer (name, last_feed_seq) VALUES ($1, 0) \
         ON CONFLICT (name) DO UPDATE SET last_feed_seq = 0",
    )
    .bind(consumer)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    wrapt_events::maintenance::maintain_for_gated(
        w.t.test.admin(),
        &wrapt_events::maintenance::PartitionsConfig::default(),
        "2026-10-19".parse().unwrap(),
        &[],
        &[consumer.to_owned()],
    )
    .await
    .unwrap();
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM events.consumer_gap WHERE consumer = '{consumer}'"
        ))
        .await,
        1,
        "the trim left a consumer gap"
    );
}

/// Sends the consumer back to the start and forgets what it handled, as a redelivery.
pub(crate) async fn redeliver(w: &W, consumer: &str, schema: &str) {
    sqlx::query("UPDATE events.consumer SET last_feed_seq = 0 WHERE name = $1")
        .bind(consumer)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM {schema}.processed_event WHERE consumer = $1"
    )))
    .bind(consumer)
    .execute(w.t.test.admin())
    .await
    .unwrap();
}

// ------------------------------------------------------------------------------------ Meetings

/// A meeting with one external participant whose person key is `person_ref`.
async fn meeting_with(w: &W, number: i64, person_ref: &str) -> (Uuid, Uuid) {
    let (meeting, participant) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO meetings.meeting (id, number, created_by, updated_by, created_via, \
           updated_via, title, created_from, project_id) \
         VALUES ($1, $2, $3, $3, $4::jsonb, $4::jsonb, 'Kestrel sync', 'calendar', $5)",
    )
    .bind(meeting)
    .bind(number)
    .bind(MAYA.as_uuid())
    .bind(VIA)
    .bind(DEFAULT_PROJECT_ID)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO meetings.participant (id, meeting_id, display_name, internal, person_ref) \
         VALUES ($1, $2, 'Wes Webonly', false, $3)",
    )
    .bind(participant)
    .bind(meeting)
    .bind(person_ref)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    (meeting, participant)
}

async fn person_ref_of(w: &W, participant: Uuid) -> String {
    sqlx::query_scalar("SELECT person_ref FROM meetings.participant WHERE id = $1")
        .bind(participant)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

/// Meetings is behind: its events were trimmed. The reconciler finds the merge in the Directory's
/// records and the repoint job moves the participant, once.
#[tokio::test]
async fn meetings_facet_moves_after_events_expired() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@expired-mtg.example").await;
    let loser = w
        .web_person("web-analytics", "wes@expired-mtg.example")
        .await;
    let (loser_key, survivor_key) = (key_of(&w, loser).await, key_of(&w, survivor).await);
    let (_, participant) = meeting_with(&w, 9101, &loser_key).await;
    // Meetings is off while the merge happens: its consumers are held and the events are
    // published, then trimmed past its cursor.
    force_state(&w.t, "meetings", PluginState::Disabled).await;
    let done = w
        .merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();
    w.drain().await;
    trim_events_past(&w, "meetings.crm_merged").await;
    force_state(&w.t, "meetings", PluginState::Enabled).await;
    assert_eq!(person_ref_of(&w, participant).await, loser_key);

    let p = &w.t.app.platform;
    let progress = wrapt_app::modules::meetings::directory_merged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 1, "{progress:?}");
    run_jobs(&w).await;
    assert_eq!(person_ref_of(&w, participant).await, survivor_key);
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM meetings.merge_move WHERE merge_record_id = '{}'",
            done.merge_record
        ))
        .await,
        1
    );
    let again = wrapt_app::modules::meetings::directory_merged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(again.applied, 0, "{again:?}");
    run_jobs(&w).await;
    assert_eq!(w.count("SELECT count(*) FROM meetings.merge_move").await, 1);
}

/// The same `directory.person.merged` twice and a reconciler pass after it: one move, one log.
#[tokio::test]
async fn meetings_merge_twice_with_a_reconciler_pass_moves_and_logs_once() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@twice-mtg.example").await;
    let loser = w.web_person("web-analytics", "wes@twice-mtg.example").await;
    let (loser_key, survivor_key) = (key_of(&w, loser).await, key_of(&w, survivor).await);
    let (meeting, participant) = meeting_with(&w, 9102, &loser_key).await;
    w.merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();
    w.drain().await;
    run_jobs(&w).await;
    assert_eq!(person_ref_of(&w, participant).await, survivor_key);
    let state = |w: &W| {
        let pool = w.t.test.admin().clone();
        async move {
            sqlx::query_as::<_, (i64, i64)>(
                "SELECT (SELECT count(*) FROM meetings.merge_move), \
                        (SELECT version FROM meetings.meeting WHERE id = $1)",
            )
            .bind(meeting)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let before = state(&w).await;
    assert_eq!(before.0, 1);

    redeliver(&w, "meetings.crm_merged", "meetings").await;
    w.drain().await;
    run_jobs(&w).await;
    wrapt_app::modules::meetings::directory_merged(&w.t.app.platform)
        .run(&w.cx, 0)
        .await
        .unwrap();
    run_jobs(&w).await;
    assert_eq!(state(&w).await, before, "nothing moved or logged twice");
    assert_eq!(person_ref_of(&w, participant).await, survivor_key);
}

// ------------------------------------------------------------------------------------ Revenue

pub(crate) const SOURCE: Uuid = Uuid::from_u128(0x0190_0000_0000_7000_8000_0000_0000_0001);

pub(crate) async fn revenue_source(w: &W) {
    sqlx::query(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, \
           api_version, currency, reporting_timezone, project_id) \
         VALUES ($1, 'quince', 'quince', $2, 'acct_merge_plugins', '2024-11-20.acacia', 'usd', 'UTC', $3)",
    )
    .bind(SOURCE)
    .bind(Uuid::from_u128(0x0190_0000_0000_7000_8000_0000_0001_0001))
    .bind(DEFAULT_PROJECT_ID)
    .execute(w.t.test.admin())
    .await
    .unwrap();
}

/// A customer (state row, current link to `company`).
pub(crate) async fn linked_customer(w: &W, customer: &str, company: Uuid) -> Uuid {
    let (id, key) = (Uuid::now_v7(), key_of(w, company).await);
    sqlx::query(
        "INSERT INTO revenue.customer_state (source_id, stripe_customer_id, mrr_cents, status, \
           currency, revision_at) VALUES ($1, $2, 12000, 'paying', 'usd', now())",
    )
    .bind(SOURCE)
    .bind(customer)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO revenue.customer_link (id, source_id, stripe_customer_id, company_id, \
           company_key, company_method, company_confidence, created_via) \
         VALUES ($1, $2, $3, $4, $5, 'manual', 1.0, 'test')",
    )
    .bind(id)
    .bind(SOURCE)
    .bind(customer)
    .bind(company)
    .bind(key)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    id
}

pub(crate) async fn suggestion(w: &W, customer: &str, company: Uuid) -> Uuid {
    let (id, key) = (Uuid::now_v7(), key_of(w, company).await);
    sqlx::query(
        "INSERT INTO revenue.link_suggestion (id, source_id, stripe_customer_id, company_id, \
           company_key, company_name, reason, score) \
         VALUES ($1, $2, $3, $4, $5, 'Kestrel Example', 'name_match', 0.5)",
    )
    .bind(id)
    .bind(SOURCE)
    .bind(customer)
    .bind(company)
    .bind(key)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    id
}

pub(crate) async fn revenue_world() -> (W, Uuid, Uuid) {
    let w = world_with_files().await;
    force_state(&w.t, "revenue", PluginState::Enabled).await;
    let (_, survivor) = w.company("Kestrel Robotics", "kestrel.example").await;
    let (_, loser) = w
        .company("Kestrel Robotics Ltd", "kestrel-ltd.example")
        .await;
    revenue_source(&w).await;
    (w, loser, survivor)
}

pub(crate) async fn current_company(w: &W, customer: &str) -> Uuid {
    sqlx::query_scalar(
        "SELECT company_id FROM revenue.customer_link \
         WHERE stripe_customer_id = $1 AND valid_to IS NULL",
    )
    .bind(customer)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap()
}

type Move = (String, String, String, Value, Option<Value>);

async fn moves(w: &W, record: Uuid) -> Vec<Move> {
    sqlx::query_as(
        "SELECT table_name, row_id, action, before, after FROM revenue.merge_move \
         WHERE merge_record_id = $1 ORDER BY table_name, action, row_id",
    )
    .bind(record)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap()
}

/// The customer link, the account company, the candidate that is dropped (the customer already has
/// one for the survivor) and the one that moves are each logged with the columns the merge changed.
#[tokio::test]
async fn revenue_merge_move_logs_before_images() {
    let (w, loser, survivor) = revenue_world().await;
    let (loser_key, survivor_key) = (key_of(&w, loser).await, key_of(&w, survivor).await);
    let link = linked_customer(&w, "cus_one", loser).await;
    sqlx::query(
        "INSERT INTO revenue.account_company (account_ref, company_id, company_key) \
         VALUES ('quince:ws_1', $1, $2)",
    )
    .bind(loser)
    .bind(&loser_key)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let dropped = suggestion(&w, "cus_two", loser).await;
    suggestion(&w, "cus_two", survivor).await;
    let moved = suggestion(&w, "cus_three", loser).await;
    let done = w
        .merges()
        .merge_organization(&w.admin, loser, survivor)
        .await
        .unwrap();
    w.drain().await;

    assert_eq!(current_company(&w, "cus_one").await, survivor);
    let new_link: Uuid = sqlx::query_scalar(
        "SELECT id FROM revenue.customer_link \
         WHERE stripe_customer_id = 'cus_one' AND valid_to IS NULL",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    let after = json!({"company_id": survivor, "company_key": survivor_key});
    let mut moved_after = after.clone();
    moved_after["link_id"] = json!(new_link);
    let log = moves(&w, done.merge_record).await;
    assert_eq!(log.len(), 4, "{log:?}");
    let find = |table: &str, action: &str| -> &Move {
        log.iter()
            .find(|m| m.0 == table && m.2 == action)
            .unwrap_or_else(|| panic!("{table} {action}: {log:?}"))
    };
    let l = find("account_company", "repointed");
    assert_eq!(l.1, "quince:ws_1");
    assert_eq!(l.3, json!({"company_id": loser, "company_key": loser_key}));
    assert_eq!(l.4.as_ref(), Some(&after));
    let l = find("customer_link", "repointed");
    assert_eq!(l.1, link.to_string(), "the closed row");
    assert_eq!(
        l.3,
        json!({"company_id": loser, "company_key": loser_key, "current": true})
    );
    assert_eq!(l.4.as_ref(), Some(&moved_after));
    let l = log
        .iter()
        .find(|m| m.0 == "link_suggestion" && m.2 == "deleted")
        .unwrap();
    assert_eq!(l.1, dropped.to_string());
    assert_eq!(l.3["company_id"], json!(loser));
    assert_eq!(l.3["status"], "open");
    assert!(l.3.get("company_name").is_none(), "no names in the log");
    assert_eq!(l.4, None);
    let l = log
        .iter()
        .find(|m| m.0 == "link_suggestion" && m.2 == "repointed")
        .unwrap();
    assert_eq!(l.1, moved.to_string());
    assert_eq!(l.3, json!({"company_id": loser, "company_key": loser_key}));
    assert_eq!(l.4.as_ref(), Some(&after));
    // The customers the rows name are on the row, for the customer's erasure.
    let named: i64 = w
        .count(
            "SELECT count(*) FROM revenue.merge_move WHERE table_name <> 'account_company' \
             AND stripe_customer_id IS NOT NULL AND source_id IS NOT NULL",
        )
        .await;
    assert_eq!(named, 3);
}

/// Revenue's events are trimmed past its cursor; the reconciler applies the move once.
#[tokio::test]
async fn revenue_facet_moves_after_events_expired() {
    let (w, loser, survivor) = revenue_world().await;
    linked_customer(&w, "cus_one", loser).await;
    force_state(&w.t, "revenue", PluginState::Disabled).await;
    let done = w
        .merges()
        .merge_organization(&w.admin, loser, survivor)
        .await
        .unwrap();
    w.drain().await;
    trim_events_past(&w, "revenue.crm_merged").await;
    force_state(&w.t, "revenue", PluginState::Enabled).await;
    assert_eq!(current_company(&w, "cus_one").await, loser);

    let p = &w.t.app.platform;
    let progress = wrapt_app::modules::revenue::directory_merged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 1, "{progress:?}");
    assert_eq!(current_company(&w, "cus_one").await, survivor);
    assert_eq!(moves(&w, done.merge_record).await.len(), 1);
    let again = wrapt_app::modules::revenue::directory_merged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(again.applied, 0, "{again:?}");
    assert_eq!(moves(&w, done.merge_record).await.len(), 1);
    assert_eq!(
        w.count("SELECT count(*) FROM revenue.customer_link WHERE stripe_customer_id = 'cus_one'")
            .await,
        2,
        "the closed row and the new one, once"
    );
}

/// The same `directory.organization.merged` twice and a reconciler pass after it: one move, one
/// log, one `revenue.customer.mapped`.
#[tokio::test]
async fn revenue_merge_twice_with_a_reconciler_pass_moves_and_logs_once() {
    let (w, loser, survivor) = revenue_world().await;
    linked_customer(&w, "cus_one", loser).await;
    w.merges()
        .merge_organization(&w.admin, loser, survivor)
        .await
        .unwrap();
    w.drain().await;
    let mapped = w.events("revenue.customer.mapped").await;
    assert_eq!(mapped, 1);
    assert_eq!(w.count("SELECT count(*) FROM revenue.merge_move").await, 1);

    redeliver(&w, "revenue.crm_merged", "revenue").await;
    w.drain().await;
    wrapt_app::modules::revenue::directory_merged(&w.t.app.platform)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(w.count("SELECT count(*) FROM revenue.merge_move").await, 1);
    assert_eq!(w.events("revenue.customer.mapped").await, mapped);
    assert_eq!(
        w.count("SELECT count(*) FROM revenue.customer_link WHERE stripe_customer_id = 'cus_one'")
            .await,
        2
    );
}

/// The 90-day rule: older rows go, a row of a held merged company stays until the hold is lifted.
#[tokio::test]
async fn revenue_merge_move_rows_expire_after_90_days_and_held_rows_stay() {
    let (w, loser, survivor) = revenue_world().await;
    let held = Uuid::now_v7();
    let now = w.t.app.platform.clock.now();
    let aged = |days: i64| {
        wrapt_core::Timestamp::from_jiff(
            now.as_jiff() - jiff::SignedDuration::from_hours(24 * days),
        )
    };
    for (record, entities, age) in [
        (Uuid::now_v7(), vec![loser, survivor], aged(100)),
        (Uuid::now_v7(), vec![held, survivor], aged(100)),
        (Uuid::now_v7(), vec![loser, survivor], aged(10)),
    ] {
        sqlx::query(
            "INSERT INTO revenue.merge_move \
               (merge_record_id, table_name, row_id, entity_ids, action, before, at) \
             VALUES ($1, 'account_company', 'quince:ws_1', $2, 'repointed', '{}', $3)",
        )
        .bind(record)
        .bind(&entities)
        .bind(age)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    }
    let p = &w.t.app.platform;
    let handler = wrapt_revenue::RevenuePrivacy::new(wrapt_app::modules::revenue::revenue_deps(p));
    let cutoff = wrapt_core::Timestamp::from_jiff(
        p.clock.now().as_jiff() - jiff::SignedDuration::from_hours(24 * 90),
    );
    let mut cutoffs = wrapt_privacy_api::Cutoffs {
        now: p.clock.now(),
        before: [("revenue.merge_move".to_owned(), cutoff)].into(),
        holds: LegalHolds::new([held]),
    };
    let cx = PrivacyCtx::system("revenue", p.clock.clone(), cutoffs.holds.clone(), None);
    let report = handler.expire(&cx, &cutoffs).await.unwrap();
    let line = report
        .entries
        .iter()
        .find(|e| e.rule == "revenue.merge_move")
        .expect("the rule is reported");
    assert_eq!(line.deleted, 1);
    assert_eq!(w.count("SELECT count(*) FROM revenue.merge_move").await, 2);
    cutoffs.holds = LegalHolds::empty();
    handler.expire(&cx, &cutoffs).await.unwrap();
    assert_eq!(w.count("SELECT count(*) FROM revenue.merge_move").await, 1);
}

// ----------------------------------------------------------------------------------- Campaigns

/// A draft campaign.
pub(crate) async fn campaign(w: &W, number: i64) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO campaigns.campaign (id, number, slug, name, type, owner_id, created_at, \
           created_by, created_via, updated_at, updated_by, updated_via, project_id) \
         VALUES ($1, $2, $3, 'Merge plugins', 'other', $4, now(), $4, $5::jsonb, now(), $4, \
           $5::jsonb, $6)",
    )
    .bind(id)
    .bind(number)
    .bind(format!("merge-plugins-{number}"))
    .bind(MAYA.as_uuid())
    .bind(VIA)
    .bind(DEFAULT_PROJECT_ID)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    id
}

/// An active lead link of `person_key` on `campaign`.
pub(crate) async fn lead(w: &W, campaign: Uuid, person_key: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO campaigns.lead_link (id, campaign_id, person_key, basis, models, created_at) \
         VALUES ($1, $2, $3, 'touch', '{sourced}', now())",
    )
    .bind(id)
    .bind(campaign)
    .bind(person_key)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    id
}

pub(crate) async fn lead_person(w: &W, lead: Uuid) -> String {
    sqlx::query_scalar("SELECT person_key FROM campaigns.lead_link WHERE id = $1")
        .bind(lead)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

/// Campaigns is behind: the merge's events were trimmed before it read them. The reconciler finds
/// the merge in the Directory's records, moves the lead link and records the redirect, once.
#[tokio::test]
async fn campaigns_facet_moves_after_events_expired() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@expired-cmp.example").await;
    let loser = w
        .web_person("web-analytics", "wes@expired-cmp.example")
        .await;
    let (loser_key, survivor_key) = (key_of(&w, loser).await, key_of(&w, survivor).await);
    let lead = lead(&w, campaign(&w, 9301).await, &loser_key).await;
    // The consumers are held while the Directory is off: the events are published, then aged and
    // trimmed past the consumers' cursors.
    let done = w
        .merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();
    force_state(&w.t, "directory", PluginState::Disabled).await;
    w.drain().await;
    trim_events_past(&w, "campaigns.merged").await;
    force_state(&w.t, "directory", PluginState::Enabled).await;
    assert_eq!(lead_person(&w, lead).await, loser_key);

    let p = &w.t.app.platform;
    let progress = wrapt_app::modules::campaigns::directory_merged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 1, "{progress:?}");
    assert_eq!(lead_person(&w, lead).await, survivor_key);
    let moved: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_name, action FROM campaigns.merge_move WHERE merge_record_id = $1 \
         ORDER BY table_name",
    )
    .bind(done.merge_record)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        moved,
        vec![
            ("lead_link".to_owned(), "moved".to_owned()),
            ("person_redirect".to_owned(), "redirected".to_owned()),
        ]
    );
    let redirect: String =
        sqlx::query_scalar("SELECT winner_key FROM campaigns.person_redirect WHERE loser_key = $1")
            .bind(&loser_key)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(redirect, survivor_key);
    let again = wrapt_app::modules::campaigns::directory_merged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(again.applied, 0, "{again:?}");
    assert_eq!(
        w.count("SELECT count(*) FROM campaigns.merge_move").await,
        2
    );
}

/// The same `directory.person.merged` twice and a reconciler pass after it: one move, one log.
#[tokio::test]
async fn campaigns_merge_twice_with_a_reconciler_pass_moves_and_logs_once() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@twice-cmp.example").await;
    let loser = w.web_person("web-analytics", "wes@twice-cmp.example").await;
    let (loser_key, survivor_key) = (key_of(&w, loser).await, key_of(&w, survivor).await);
    let lead = lead(&w, campaign(&w, 9302).await, &loser_key).await;
    w.merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();
    w.drain().await;
    assert_eq!(lead_person(&w, lead).await, survivor_key);
    let state = |w: &W| {
        let pool = w.t.test.admin().clone();
        async move {
            sqlx::query_as::<_, (i64, i64)>(
                "SELECT (SELECT count(*) FROM campaigns.merge_move), \
                        (SELECT count(*) FROM campaigns.lead_link)",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let before = state(&w).await;
    assert_eq!(before.0, 2);

    for consumer in ["campaigns.merged", "campaigns.partner_merge"] {
        redeliver(&w, consumer, "campaigns").await;
    }
    w.drain().await;
    wrapt_app::modules::campaigns::directory_merged(&w.t.app.platform)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(state(&w).await, before, "nothing moved or logged twice");
    assert_eq!(lead_person(&w, lead).await, survivor_key);
}

/// The 90-day rule: older rows go, a row of a held campaign stays until the hold is lifted.
#[tokio::test]
async fn campaigns_merge_move_rows_expire_after_90_days_and_held_rows_stay() {
    let w = world().await;
    let (free, held) = (campaign(&w, 9303).await, campaign(&w, 9304).await);
    let now = w.t.app.platform.clock.now();
    let aged = |days: i64| {
        wrapt_core::Timestamp::from_jiff(
            now.as_jiff() - jiff::SignedDuration::from_hours(24 * days),
        )
    };
    for (campaign, age) in [(free, aged(100)), (held, aged(100)), (free, aged(10))] {
        sqlx::query(
            "INSERT INTO campaigns.merge_move \
               (merge_record_id, table_name, row_id, campaign_id, action, before, at) \
             VALUES ($1, 'lead_link', $2, $3, 'moved', '{}', $4)",
        )
        .bind(Uuid::now_v7())
        .bind(Uuid::now_v7().to_string())
        .bind(campaign)
        .bind(age)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    }
    let p = &w.t.app.platform;
    let handler = wrapt_app::modules::campaigns::privacy(p);
    let cutoff = wrapt_core::Timestamp::from_jiff(
        p.clock.now().as_jiff() - jiff::SignedDuration::from_hours(24 * 90),
    );
    let mut cutoffs = wrapt_privacy_api::Cutoffs {
        now: p.clock.now(),
        before: [("campaigns.merge_move".to_owned(), cutoff)].into(),
        holds: LegalHolds::new([held]),
    };
    let cx = PrivacyCtx::system("campaigns", p.clock.clone(), cutoffs.holds.clone(), None);
    let report = handler.expire(&cx, &cutoffs).await.unwrap();
    let line = report
        .entries
        .iter()
        .find(|e| e.rule == "campaigns.merge_move")
        .expect("the rule is reported");
    assert_eq!(line.deleted, 1);
    assert_eq!(
        w.count("SELECT count(*) FROM campaigns.merge_move").await,
        2
    );
    cutoffs.holds = LegalHolds::empty();
    handler.expire(&cx, &cutoffs).await.unwrap();
    assert_eq!(
        w.count("SELECT count(*) FROM campaigns.merge_move").await,
        1
    );
}

// --------------------------------------------------------------------------------------- Tasks

/// A `sales` task whose company field holds `company_key`; its key.
async fn sales_task(w: &W, company_key: &str) -> String {
    let input: wrapt_tasks_api::CreateTask = serde_json::from_value(json!({
        "title": "Follow-up: Kestrel Robotics",
        "type": "sales",
        "custom": {"company": company_key},
    }))
    .unwrap();
    wrapt_app::modules::tasks::service(&w.t.app.platform)
        .create(&w.admin, input)
        .await
        .unwrap()
        .key
}

async fn task_company(w: &W, key: &str) -> String {
    sqlx::query_scalar(
        "SELECT custom->>'company' FROM tasks.task WHERE id = \
         (SELECT id FROM graph.entity WHERE prefix = 'T' AND number = $1)",
    )
    .bind(key.trim_start_matches("T-").parse::<i64>().unwrap())
    .fetch_one(w.t.test.admin())
    .await
    .unwrap()
}

async fn task_updates(w: &W) -> i64 {
    w.events("tasks.task.updated").await
}

/// Tasks' events are trimmed before it read them: the reconciler finds the organization merge in
/// the Directory's records and moves the company field once, logging it.
#[tokio::test]
async fn tasks_facet_moves_after_events_expired() {
    let w = world().await;
    let (_, survivor) = w.company("Kestrel Robotics", "kestrel-tasks.example").await;
    let (_, loser) = w
        .company("Kestrel Robotics Ltd", "kestrel-ltd-tasks.example")
        .await;
    let (loser_key, survivor_key) = (key_of(&w, loser).await, key_of(&w, survivor).await);
    let task = sales_task(&w, &loser_key).await;
    let done = w
        .merges()
        .merge_organization(&w.admin, loser, survivor)
        .await
        .unwrap();
    // Tasks' consumer never waits for a gate, so the state before it ran is restored by hand: the
    // field names the loser again, no row is logged, and the events are trimmed past its cursor.
    w.drain().await;
    sqlx::query(
        "UPDATE tasks.task SET custom = jsonb_set(custom, '{company}', to_jsonb($1::text)) \
         WHERE custom->>'company' = $2",
    )
    .bind(&loser_key)
    .bind(&survivor_key)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query("DELETE FROM tasks.merge_move")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let before = task_updates(&w).await;
    trim_events_past(&w, "tasks.crm_merged").await;
    assert_eq!(task_company(&w, &task).await, loser_key);

    let p = &w.t.app.platform;
    let progress = wrapt_app::modules::tasks::directory_merged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 1, "{progress:?}");
    assert_eq!(task_company(&w, &task).await, survivor_key);
    let moved: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT task_key, field, before_value, after_value FROM tasks.merge_move \
         WHERE merge_record_id = $1",
    )
    .bind(done.merge_record)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        moved,
        vec![(
            task.clone(),
            "custom.company".to_owned(),
            loser_key,
            survivor_key
        )]
    );
    let again = wrapt_app::modules::tasks::directory_merged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(again.applied, 0, "{again:?}");
    assert_eq!(w.count("SELECT count(*) FROM tasks.merge_move").await, 1);
    assert_eq!(task_updates(&w).await, before + 1, "one update, once");
}

/// The same `directory.organization.merged` twice and a reconciler pass after it: one move, one
/// log, one `tasks.task.updated`; the CRM's v1 `crm.company.merged` the CRM emits for the same
/// merge changes nothing in Tasks (no deals).
#[tokio::test]
async fn tasks_merge_twice_with_a_reconciler_pass_moves_and_logs_once() {
    let w = world().await;
    let (_, survivor) = w.company("Kestrel Robotics", "kestrel-twice.example").await;
    let (_, loser) = w
        .company("Kestrel Robotics Ltd", "kestrel-ltd-twice.example")
        .await;
    let (loser_key, survivor_key) = (key_of(&w, loser).await, key_of(&w, survivor).await);
    let task = sales_task(&w, &loser_key).await;
    w.merges()
        .merge_organization(&w.admin, loser, survivor)
        .await
        .unwrap();
    w.drain().await;
    assert_eq!(task_company(&w, &task).await, survivor_key);
    assert_eq!(w.count("SELECT count(*) FROM tasks.merge_move").await, 1);
    let updates = task_updates(&w).await;
    assert_eq!(updates, 1);

    redeliver(&w, "tasks.crm_merged", "tasks").await;
    w.drain().await;
    wrapt_app::modules::tasks::directory_merged(&w.t.app.platform)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(w.count("SELECT count(*) FROM tasks.merge_move").await, 1);
    assert_eq!(task_updates(&w).await, updates);
    assert_eq!(task_company(&w, &task).await, survivor_key);
}

/// The 90-day rule: older rows go, a row of a held task stays until the hold is lifted.
#[tokio::test]
async fn tasks_merge_move_rows_expire_after_90_days_and_held_rows_stay() {
    let w = world().await;
    let held = Uuid::now_v7();
    let now = w.t.app.platform.clock.now();
    let aged = |days: i64| {
        wrapt_core::Timestamp::from_jiff(
            now.as_jiff() - jiff::SignedDuration::from_hours(24 * days),
        )
    };
    for (task, age) in [
        (Uuid::now_v7(), aged(100)),
        (held, aged(100)),
        (Uuid::now_v7(), aged(10)),
    ] {
        sqlx::query(
            "INSERT INTO tasks.merge_move \
               (merge_record_id, task_id, field, task_key, before_value, after_value, at) \
             VALUES ($1, $2, 'custom.company', 'T-1', 'C-1', 'C-2', $3)",
        )
        .bind(Uuid::now_v7())
        .bind(task)
        .bind(age)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    }
    let p = &w.t.app.platform;
    let handler = wrapt_app::modules::tasks::privacy(p);
    let cutoff = wrapt_core::Timestamp::from_jiff(
        p.clock.now().as_jiff() - jiff::SignedDuration::from_hours(24 * 90),
    );
    let mut cutoffs = wrapt_privacy_api::Cutoffs {
        now: p.clock.now(),
        before: [("tasks.merge_move".to_owned(), cutoff)].into(),
        holds: LegalHolds::new([held]),
    };
    let cx = PrivacyCtx::system("tasks", p.clock.clone(), cutoffs.holds.clone(), None);
    let report = handler.expire(&cx, &cutoffs).await.unwrap();
    let line = report
        .entries
        .iter()
        .find(|e| e.rule == "tasks.merge_move")
        .expect("the rule is reported");
    assert_eq!(line.deleted, 1);
    assert_eq!(w.count("SELECT count(*) FROM tasks.merge_move").await, 2);
    cutoffs.holds = LegalHolds::empty();
    handler.expire(&cx, &cutoffs).await.unwrap();
    assert_eq!(w.count("SELECT count(*) FROM tasks.merge_move").await, 1);
}
