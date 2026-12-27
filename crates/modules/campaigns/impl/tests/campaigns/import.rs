//! The ad-spend import (CM6a, plan T3 and T4): staging and promotion of ad-report items into
//! versioned days and imported spend entries, the mapping rules, restatement, the failure states,
//! the request directory and the schedule. Items arrive as the integrations events do, through the
//! outbox and the `campaigns.ad_import` consumer; the clock is the fake one. Fictional data only.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_campaigns::SPEND_IMPORT_TICK;
use wrapt_campaigns_api::CampaignsError;
use wrapt_core::Ctx;
use wrapt_integrations_api::ads::FailureKind;
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::events::{AD_REPORT_DAY_SYNCED, AD_REPORT_RUN_COMPLETED};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::support::{Fx, admin, member, member_in};

pub(crate) const ACCT: &str = "act_1001";
pub(crate) const CONN: Uuid = Uuid::from_u128(0x0194_0000_0000_7000_8000_0000_0000_00c1);

pub(crate) fn date(s: &str) -> wrapt_core::Date {
    s.parse().unwrap()
}

/// One row of a run: `(object id, kind, parent, name, utm values, day, amount in minor units)`.
pub(crate) type Row5<'a> = (
    &'a str,
    &'a str,
    Option<&'a str>,
    &'a str,
    &'a [&'a str],
    &'a str,
    i64,
);

pub(crate) fn row<'a>(object: &'a str, day: &'a str, amount: i64, utm: &'a [&'a str]) -> Row5<'a> {
    (object, "campaign", None, object, utm, day, amount)
}

pub(crate) async fn account_in(
    fx: &Fx,
    project: Uuid,
    platform_account: &str,
    currency: &str,
    tz: &str,
    status: &str,
) -> Uuid {
    account_on(fx, project, "meta", platform_account, currency, tz, status).await
}

/// An account of any platform (the importer's items name `meta`; a test that wants another
/// platform relabels the account afterwards with [`relabel`]).
pub(crate) async fn account_on(
    fx: &Fx,
    project: Uuid,
    platform: &str,
    platform_account: &str,
    currency: &str,
    tz: &str,
    status: &str,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO campaigns.ad_account (id, project_id, connection_ref, platform, platform_account_id, \
         name, currency, timezone, status, created_at, updated_at) \
         VALUES ($1,$2,$3,$4,$5,'Acme Ads',$6,$7,$8,$9,$9)",
    )
    .bind(id)
    .bind(project)
    .bind(CONN)
    .bind(platform)
    .bind(platform_account)
    .bind(currency)
    .bind(tz)
    .bind(status)
    .bind(fx.clock.now_ts())
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

/// Moves an account that the importer filled as `meta` to `platform`.
pub(crate) async fn relabel(fx: &Fx, account: Uuid, platform: &str) {
    sqlx::query("UPDATE campaigns.ad_account SET platform = $2 WHERE id = $1")
        .bind(account)
        .bind(platform)
        .execute(fx.test.admin())
        .await
        .unwrap();
}

pub(crate) async fn account(fx: &Fx) -> Uuid {
    account_in(fx, DEFAULT_PROJECT_ID, ACCT, "USD", "UTC", "active").await
}

pub(crate) async fn run_of(fx: &Fx, account: Uuid, kind: &str, from: &str, to: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO campaigns.import_run (id, ad_account_id, kind, window_from, window_to, requested_at) \
         VALUES ($1,$2,$3,$4::date,$5::date,$6)",
    )
    .bind(id)
    .bind(account)
    .bind(kind)
    .bind(from)
    .bind(to)
    .bind(fx.clock.now_ts())
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

trait NowTs {
    fn now_ts(&self) -> wrapt_core::Timestamp;
}
impl NowTs for wrapt_core::time::ManualClock {
    fn now_ts(&self) -> wrapt_core::Timestamp {
        wrapt_core::time::Clock::now(self)
    }
}

pub(crate) async fn send_days(
    fx: &Fx,
    project: Option<Uuid>,
    run: Uuid,
    acct: &str,
    rows: &[Row5<'_>],
) {
    for (object, kind, parent, name, utm, day, amount) in rows {
        let payload = json!({
            "platform": "meta", "ad_account_id": acct, "object_kind": kind, "object_id": object,
            "object_name": name, "parent_object_id": parent, "date": day, "amount_minor": amount,
            "currency": "USD", "impressions": 1000, "clicks": 10, "utm_values": utm, "run_id": run,
        });
        fx.outbox_event_in(
            project,
            "integrations",
            AD_REPORT_DAY_SYNCED,
            &format!("meta:{acct}:{object}:{day}"),
            payload,
        )
        .await;
    }
}

/// A completion item of `run` over `from..=to`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn complete(
    fx: &Fx,
    project: Option<Uuid>,
    run: Uuid,
    acct: &str,
    from: &str,
    to: &str,
    outcome: &str,
    complete: bool,
    confirmed: bool,
) {
    complete_levels(
        fx,
        project,
        run,
        acct,
        (from, to),
        outcome,
        complete,
        confirmed,
        None,
    )
    .await;
}

/// As [`complete`], stating which levels the read covered (`None`: not stated, as before).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn complete_levels(
    fx: &Fx,
    project: Option<Uuid>,
    run: Uuid,
    acct: &str,
    (from, to): (&str, &str),
    outcome: &str,
    complete: bool,
    confirmed: bool,
    levels: Option<&[&str]>,
) {
    let mut payload = json!({
        "run_id": run, "kind": "report", "platform": "meta", "connection_id": CONN,
        "ad_account_id": acct, "window_from": from, "window_to": to, "outcome": outcome,
        "complete": complete, "access_confirmed": confirmed, "object_ids": [],
        "currency": "USD", "timezone": "UTC", "reach": [], "accounts": [],
    });
    if let Some(levels) = levels {
        payload["levels"] = json!(levels);
    }
    fx.outbox_event_in(
        project,
        "integrations",
        AD_REPORT_RUN_COMPLETED,
        &format!("meta:{acct}:run:{run}"),
        payload,
    )
    .await;
}

/// A whole successful run: its days, then an authoritative completion.
pub(crate) async fn read(fx: &Fx, run: Uuid, from: &str, to: &str, rows: &[Row5<'_>]) {
    send_days(fx, None, run, ACCT, rows).await;
    complete(fx, None, run, ACCT, from, to, "ok", true, true).await;
}

pub(crate) async fn discover(
    fx: &Fx,
    project: Option<Uuid>,
    accounts: Value,
    expires: Option<&str>,
) {
    let payload = json!({
        "run_id": Uuid::now_v7(), "kind": "discovery", "platform": "meta", "connection_id": CONN,
        "outcome": "ok", "complete": true, "access_confirmed": true, "object_ids": [],
        "reach": [], "accounts": accounts, "token_expires_at": expires,
    });
    fx.outbox_event_in(
        project,
        "integrations",
        AD_REPORT_RUN_COMPLETED,
        "meta:discovery",
        payload,
    )
    .await;
}

/// `(date, amount, source)` of the entries of a campaign, by date and amount.
pub(crate) async fn entries(fx: &Fx, key: &str) -> Vec<(String, i64, String)> {
    sqlx::query_as(
        "SELECT e.spent_on::text, e.amount_minor, e.source FROM campaigns.spend_entry e \
         JOIN campaigns.campaign c ON c.id = e.campaign_id WHERE c.number = $1 ORDER BY e.spent_on, e.amount_minor",
    )
    .bind(key.trim_start_matches("MC-").parse::<i64>().unwrap())
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

async fn history_len(fx: &Fx, key: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT coalesce(sum(jsonb_array_length(e.history)), 0)::bigint FROM campaigns.spend_entry e \
         JOIN campaigns.campaign c ON c.id = e.campaign_id WHERE c.number = $1 AND e.source = 'import'",
    )
    .bind(key.trim_start_matches("MC-").parse::<i64>().unwrap())
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

/// `(version, amount, superseded)` of an object's day, oldest first.
async fn versions(fx: &Fx, object: &str, day: &str) -> Vec<(i64, i64, bool)> {
    sqlx::query_as(
        "SELECT d.version, d.amount_minor, d.superseded_at IS NOT NULL FROM campaigns.ad_spend_day d \
         JOIN campaigns.platform_object o ON o.id = d.platform_object_id \
         WHERE o.platform_object_id = $1 AND d.date = $2::date ORDER BY d.version",
    )
    .bind(object)
    .bind(day)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

async fn status_of(fx: &Fx, account: Uuid) -> (String, String) {
    let r = sqlx::query("SELECT status, status_detail FROM campaigns.ad_account WHERE id = $1")
        .bind(account)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    (r.get("status"), r.get("status_detail"))
}

async fn run_status(fx: &Fx, run: Uuid) -> (String, Option<String>) {
    let r = sqlx::query("SELECT status, error_code FROM campaigns.import_run WHERE id = $1")
        .bind(run)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    (r.get("status"), r.get("error_code"))
}

pub(crate) async fn object_id(fx: &Fx, platform_object: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM campaigns.platform_object WHERE platform_object_id = $1")
        .bind(platform_object)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn count(fx: &Fx, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM campaigns.{table}"
    )))
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

pub(crate) fn system(fx: &Fx) -> Ctx {
    Ctx::system("campaigns.tests", fx.clock.clone())
}

// ---- promotion, versions and restatement -------------------------------------------------------

#[tokio::test]
async fn an_authoritative_run_creates_imported_entries_for_mapped_objects_and_a_replay_changes_nothing()
 {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Spring launch").await;
    let acct = account(&fx).await;
    let run = run_of(&fx, acct, "daily", "2026-11-01", "2026-11-02").await;
    read(
        &fx,
        run,
        "2026-11-01",
        "2026-11-02",
        &[
            row("c1", "2026-11-01", 1200, &["spring-launch"]),
            row("c1", "2026-11-02", 800, &["spring-launch"]),
            row("c2", "2026-11-01", 500, &["unknown"]),
        ],
    )
    .await;
    assert_eq!(run_status(&fx, run).await.0, "completed");
    assert_eq!(
        entries(&fx, &c.key).await,
        vec![
            ("2026-11-01".into(), 1200, "import".into()),
            ("2026-11-02".into(), 800, "import".into())
        ]
    );
    // The unmapped object's days are stored, not spend.
    assert_eq!(
        versions(&fx, "c2", "2026-11-01").await,
        vec![(1, 500, false)]
    );
    let total = fx
        .service
        .spend(&fx.cx(owner.clone()), &c.key)
        .await
        .unwrap()
        .total
        .unwrap();
    assert_eq!(total.amount_minor, 2000);
    assert_eq!(count(&fx, "ad_stage_day").await, 0, "the stage is cleared");

    // The same items again in a new run: no new version, no new entry, no history.
    let again = run_of(&fx, acct, "resync", "2026-11-01", "2026-11-02").await;
    read(
        &fx,
        again,
        "2026-11-01",
        "2026-11-02",
        &[
            row("c1", "2026-11-01", 1200, &["spring-launch"]),
            row("c1", "2026-11-02", 800, &["spring-launch"]),
            row("c2", "2026-11-01", 500, &["unknown"]),
        ],
    )
    .await;
    assert_eq!(
        versions(&fx, "c1", "2026-11-01").await,
        vec![(1, 1200, false)]
    );
    assert_eq!(entries(&fx, &c.key).await.len(), 2);
    assert_eq!(history_len(&fx, &c.key).await, 0);
    assert_eq!(fx.event_count("campaigns.spend.recorded").await, 2);
}

#[tokio::test]
async fn a_restatement_is_version_two_with_one_history_line_and_the_total_changes_once() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Spring launch").await;
    let acct = account(&fx).await;
    let first = run_of(&fx, acct, "daily", "2026-11-01", "2026-11-01").await;
    read(
        &fx,
        first,
        "2026-11-01",
        "2026-11-01",
        &[row("c1", "2026-11-01", 1000, &["spring-launch"])],
    )
    .await;
    let second = run_of(&fx, acct, "resync", "2026-11-01", "2026-11-01").await;
    read(
        &fx,
        second,
        "2026-11-01",
        "2026-11-01",
        &[row("c1", "2026-11-01", 1300, &["spring-launch"])],
    )
    .await;

    assert_eq!(
        versions(&fx, "c1", "2026-11-01").await,
        vec![(1, 1000, true), (2, 1300, false)]
    );
    assert_eq!(
        entries(&fx, &c.key).await,
        vec![("2026-11-01".into(), 1300, "import".into())]
    );
    assert_eq!(history_len(&fx, &c.key).await, 1);
    let line: Value = sqlx::query_scalar(
        "SELECT history -> 0 FROM campaigns.spend_entry WHERE source = 'import'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(line["from"]["amount_minor"], 1000);
    assert_eq!(line["to"]["amount_minor"], 1300);
    assert_eq!(line["to"]["import_run"], json!(second));
    let total = fx
        .service
        .spend(&fx.cx(owner), &c.key)
        .await
        .unwrap()
        .total
        .unwrap();
    assert_eq!(total.amount_minor, 1300, "one entry, counted once");
    assert_eq!(fx.event_count("campaigns.spend.updated").await, 1);
}

#[tokio::test]
async fn a_day_missing_without_an_authoritative_completion_changes_nothing() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Spring launch").await;
    let acct = account(&fx).await;
    let first = run_of(&fx, acct, "daily", "2026-11-01", "2026-11-02").await;
    read(
        &fx,
        first,
        "2026-11-01",
        "2026-11-02",
        &[
            row("c1", "2026-11-01", 1000, &["spring-launch"]),
            row("c1", "2026-11-02", 700, &["spring-launch"]),
        ],
    )
    .await;
    // Each of these runs reports only one day; none is both complete and confirmed.
    for (done, confirmed, outcome) in [
        (false, true, "ok"),
        (true, false, "ok"),
        (false, false, "partial"),
    ] {
        let run = run_of(&fx, acct, "resync", "2026-11-01", "2026-11-02").await;
        send_days(
            &fx,
            None,
            run,
            ACCT,
            &[row("c1", "2026-11-01", 9999, &["spring-launch"])],
        )
        .await;
        complete(
            &fx,
            None,
            run,
            ACCT,
            "2026-11-01",
            "2026-11-02",
            outcome,
            done,
            confirmed,
        )
        .await;
        assert_eq!(run_status(&fx, run).await.0, "failed");
    }
    assert_eq!(
        entries(&fx, &c.key).await,
        vec![
            ("2026-11-01".into(), 1000, "import".into()),
            ("2026-11-02".into(), 700, "import".into())
        ]
    );
    assert_eq!(
        versions(&fx, "c1", "2026-11-02").await,
        vec![(1, 700, false)]
    );
    assert_eq!(
        versions(&fx, "c1", "2026-11-01").await,
        vec![(1, 1000, false)]
    );
    assert_eq!(history_len(&fx, &c.key).await, 0);
    assert_eq!(
        count(&fx, "ad_stage_day").await,
        0,
        "failed runs drop their stage"
    );
}

#[tokio::test]
async fn an_authoritative_empty_day_restates_to_zero() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Spring launch").await;
    let acct = account(&fx).await;
    let first = run_of(&fx, acct, "daily", "2026-11-01", "2026-11-02").await;
    read(
        &fx,
        first,
        "2026-11-01",
        "2026-11-02",
        &[
            row("c1", "2026-11-01", 1000, &["spring-launch"]),
            row("c1", "2026-11-02", 700, &["spring-launch"]),
        ],
    )
    .await;
    // The platform now reports only the second day, over a window that covers both.
    let second = run_of(&fx, acct, "resync", "2026-11-01", "2026-11-02").await;
    read(
        &fx,
        second,
        "2026-11-01",
        "2026-11-02",
        &[row("c1", "2026-11-02", 700, &["spring-launch"])],
    )
    .await;
    assert_eq!(
        versions(&fx, "c1", "2026-11-01").await,
        vec![(1, 1000, true), (2, 0, false)]
    );
    assert_eq!(
        entries(&fx, &c.key).await,
        vec![
            ("2026-11-01".into(), 0, "import".into()),
            ("2026-11-02".into(), 700, "import".into())
        ]
    );
    assert_eq!(history_len(&fx, &c.key).await, 1);
    // A day outside the window is not touched by it.
    let third = run_of(&fx, acct, "resync", "2026-11-02", "2026-11-02").await;
    read(
        &fx,
        third,
        "2026-11-02",
        "2026-11-02",
        &[row("c1", "2026-11-02", 700, &["spring-launch"])],
    )
    .await;
    assert_eq!(versions(&fx, "c1", "2026-11-01").await.len(), 2);
}

#[tokio::test]
async fn an_account_in_another_currency_than_the_project_is_blocked_and_imports_nothing() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Spring launch").await;
    fx.set_project_currency(DEFAULT_PROJECT_ID, "EUR").await;
    let acct = account(&fx).await;
    let run = run_of(&fx, acct, "daily", "2026-11-01", "2026-11-01").await;
    read(
        &fx,
        run,
        "2026-11-01",
        "2026-11-01",
        &[row("c1", "2026-11-01", 1000, &["spring-launch"])],
    )
    .await;
    assert_eq!(status_of(&fx, acct).await.0, "blocked_currency");
    assert_eq!(
        run_status(&fx, run).await,
        ("failed".into(), Some("currency_mismatch".into()))
    );
    assert!(entries(&fx, &c.key).await.is_empty());
    assert_eq!(count(&fx, "ad_spend_day").await, 0);
    let drafts = fx.inbox.drafts();
    assert!(
        drafts
            .iter()
            .any(|d| d.type_id == "campaigns.ad_account_attention")
    );
    assert!(
        drafts.iter().all(|d| !d.title.contains("Acme")),
        "the title names no account"
    );

    // Switching an account on in the wrong currency does the same.
    let off = account_in(&fx, DEFAULT_PROJECT_ID, "act_2002", "USD", "UTC", "off").await;
    let status = wrapt_campaigns::testkit::switch_account_on(&fx.deps, &system(&fx), off, None)
        .await
        .unwrap();
    assert_eq!(status, "blocked_currency");
}

#[tokio::test]
async fn a_closed_campaign_is_frozen_its_restatements_are_stored_and_its_spend_is_untouched() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Spring launch").await;
    let acct = account(&fx).await;
    let first = run_of(&fx, acct, "daily", "2026-11-01", "2026-11-01").await;
    read(
        &fx,
        first,
        "2026-11-01",
        "2026-11-01",
        &[row("c1", "2026-11-01", 1000, &["spring-launch"])],
    )
    .await;
    fx.force_status(&c.key, "closed").await;
    let second = run_of(&fx, acct, "resync", "2026-11-01", "2026-11-01").await;
    read(
        &fx,
        second,
        "2026-11-01",
        "2026-11-01",
        &[row("c1", "2026-11-01", 1500, &["spring-launch"])],
    )
    .await;
    assert_eq!(
        versions(&fx, "c1", "2026-11-01").await,
        vec![(1, 1000, true), (2, 1500, false)]
    );
    let frozen: bool =
        sqlx::query_scalar("SELECT campaign_frozen FROM campaigns.ad_spend_day WHERE version = 2")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(frozen);
    assert_eq!(
        entries(&fx, &c.key).await,
        vec![("2026-11-01".into(), 1000, "import".into())]
    );
    assert_eq!(history_len(&fx, &c.key).await, 0);
    // Mapping to or from a closed campaign is refused.
    let object = object_id(&fx, "c1").await;
    let other = fx.live(&owner, "Other").await;
    let refused = wrapt_campaigns::testkit::map_object(
        &fx.deps,
        &fx.cx(owner.clone()),
        object,
        Some(&other.key),
    )
    .await;
    assert!(
        matches!(refused, Err(CampaignsError::Closed)),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_hand_entry_survives_every_import_and_two_objects_of_one_campaign_keep_two_entries() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Spring launch").await;
    fx.service
        .add_spend(
            &cx,
            &c.key,
            serde_json::from_value(json!({"date": "2026-11-01", "amount": {"amount_minor": 4242, "currency": "USD"}, "channel": "Print"}))
                .unwrap(),
        )
        .await
        .unwrap();
    let acct = account(&fx).await;
    let run = run_of(&fx, acct, "daily", "2026-11-01", "2026-11-01").await;
    read(
        &fx,
        run,
        "2026-11-01",
        "2026-11-01",
        &[
            row("c1", "2026-11-01", 1000, &["spring-launch"]),
            row("c2", "2026-11-01", 600, &["spring-launch"]),
        ],
    )
    .await;
    let again = run_of(&fx, acct, "resync", "2026-11-01", "2026-11-01").await;
    read(&fx, again, "2026-11-01", "2026-11-01", &[]).await;
    // c1 and c2 became 0 (authoritative empty); the hand entry is exactly as it was.
    let got = entries(&fx, &c.key).await;
    assert_eq!(
        got.iter().filter(|e| e.2 == "import").count(),
        2,
        "two objects, two entries: {got:?}"
    );
    let hand: Vec<_> = got.iter().filter(|e| e.2 == "manual").collect();
    assert_eq!(
        hand,
        vec![&("2026-11-01".to_owned(), 4242, "manual".to_owned())]
    );
}

#[tokio::test]
async fn a_campaign_is_its_total_minus_its_mapped_ad_sets_and_an_ad_set_mapping_overrides_it() {
    let fx = Fx::new().await;
    let owner = member(1);
    let spring = fx.live(&owner, "Spring launch").await;
    let summer = fx.live(&owner, "Summer sale").await;
    let acct = account(&fx).await;
    let run = run_of(&fx, acct, "daily", "2026-11-01", "2026-11-01").await;
    read(
        &fx,
        run,
        "2026-11-01",
        "2026-11-01",
        &[
            (
                "camp",
                "campaign",
                None,
                "Camp",
                &["spring-launch"],
                "2026-11-01",
                1000,
            ),
            (
                "setA",
                "adset",
                Some("camp"),
                "A",
                &["summer-sale"],
                "2026-11-01",
                300,
            ),
            ("setB", "adset", Some("camp"), "B", &[], "2026-11-01", 200),
        ],
    )
    .await;
    // Ad set A overrides its campaign (summer); B has no mapping and stays in the campaign.
    assert_eq!(
        entries(&fx, &spring.key).await,
        vec![("2026-11-01".into(), 700, "import".into())]
    );
    assert_eq!(
        entries(&fx, &summer.key).await,
        vec![("2026-11-01".into(), 300, "import".into())]
    );
    // A restatement of the ad set moves the campaign remainder with it.
    let again = run_of(&fx, acct, "resync", "2026-11-01", "2026-11-01").await;
    read(
        &fx,
        again,
        "2026-11-01",
        "2026-11-01",
        &[
            (
                "camp",
                "campaign",
                None,
                "Camp",
                &["spring-launch"],
                "2026-11-01",
                1000,
            ),
            (
                "setA",
                "adset",
                Some("camp"),
                "A",
                &["summer-sale"],
                "2026-11-01",
                400,
            ),
            ("setB", "adset", Some("camp"), "B", &[], "2026-11-01", 200),
        ],
    )
    .await;
    assert_eq!(
        entries(&fx, &spring.key).await,
        vec![("2026-11-01".into(), 600, "import".into())]
    );
    assert_eq!(
        entries(&fx, &summer.key).await,
        vec![("2026-11-01".into(), 400, "import".into())]
    );
}

#[tokio::test]
async fn an_ambiguous_object_is_queued_and_never_mapped_by_similarity() {
    let fx = Fx::new().await;
    let owner = member(1);
    let a = fx.live(&owner, "Spring launch").await;
    let b = fx.live(&owner, "Summer sale").await;
    let acct = account(&fx).await;
    let run = run_of(&fx, acct, "daily", "2026-11-01", "2026-11-01").await;
    read(
        &fx,
        run,
        "2026-11-01",
        "2026-11-01",
        &[
            row("both", "2026-11-01", 100, &["spring-launch", "summer-sale"]),
            row("near", "2026-11-01", 200, &["spring-launc"]),
            (
                "named",
                "campaign",
                None,
                "MC-1 push",
                &[],
                "2026-11-01",
                300,
            ),
        ],
    )
    .await;
    let state = |o: &'static str| {
        let fx = &fx;
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT mapping_state FROM campaigns.platform_object WHERE platform_object_id = $1",
            )
            .bind(o)
            .fetch_one(fx.test.admin())
            .await
            .unwrap()
        }
    };
    assert_eq!(state("both").await, "ambiguous");
    assert_eq!(state("near").await, "unmapped");
    assert_eq!(
        state("named").await,
        "unmapped",
        "the naming rule is off by default"
    );
    assert!(entries(&fx, &a.key).await.is_empty() && entries(&fx, &b.key).await.is_empty());

    // With the naming rule on, the exact key maps at the next promotion.
    fx.setting("campaigns.import_naming_rule", json!(true))
        .await;
    let again = run_of(&fx, acct, "resync", "2026-11-01", "2026-11-01").await;
    read(
        &fx,
        again,
        "2026-11-01",
        "2026-11-01",
        &[(
            "named",
            "campaign",
            None,
            "MC-1 push",
            &[],
            "2026-11-01",
            300,
        )],
    )
    .await;
    assert_eq!(state("named").await, "mapped");
    assert_eq!(
        entries(&fx, &a.key).await,
        vec![("2026-11-01".into(), 300, "import".into())]
    );
}

#[tokio::test]
async fn a_manual_mapping_beats_the_rules_and_a_remap_moves_the_rows_with_edit_rights_on_both() {
    let fx = Fx::new().await;
    let owner = member(1);
    let from = fx.live(&owner, "Spring launch").await;
    let to = fx.live(&owner, "Summer sale").await;
    let acct = account(&fx).await;
    let run = run_of(&fx, acct, "daily", "2026-11-01", "2026-11-01").await;
    read(
        &fx,
        run,
        "2026-11-01",
        "2026-11-01",
        &[row("c1", "2026-11-01", 1000, &["spring-launch"])],
    )
    .await;
    assert_eq!(entries(&fx, &from.key).await.len(), 1);
    let object = object_id(&fx, "c1").await;

    // Another member who owns neither campaign may not move it.
    let stranger = fx.cx(member(2));
    let refused =
        wrapt_campaigns::testkit::map_object(&fx.deps, &stranger, object, Some(&to.key)).await;
    assert!(refused.is_err(), "{refused:?}");

    wrapt_campaigns::testkit::map_object(&fx.deps, &fx.cx(owner.clone()), object, Some(&to.key))
        .await
        .unwrap();
    assert!(entries(&fx, &from.key).await.is_empty());
    assert_eq!(
        entries(&fx, &to.key).await,
        vec![("2026-11-01".into(), 1000, "import".into())]
    );
    // The entry is the same row (its history shows the move).
    assert_eq!(history_len(&fx, &to.key).await, 1);

    // The rules never take it back: the next run still has the UTM value of the first campaign.
    let again = run_of(&fx, acct, "resync", "2026-11-01", "2026-11-01").await;
    read(
        &fx,
        again,
        "2026-11-01",
        "2026-11-01",
        &[row("c1", "2026-11-01", 1000, &["spring-launch"])],
    )
    .await;
    assert_eq!(entries(&fx, &to.key).await.len(), 1);
    assert!(entries(&fx, &from.key).await.is_empty());
    let how: String = sqlx::query_scalar("SELECT how FROM campaigns.ad_mapping")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(how, "manual");

    // Clearing the mapping removes the imported entry; hand entries are not involved.
    wrapt_campaigns::testkit::map_object(&fx.deps, &fx.cx(owner), object, None)
        .await
        .unwrap();
    assert!(entries(&fx, &to.key).await.is_empty());
}

/// An ad set `setA` under the mapped campaign object `camp` (UTM `summer-sale`), one day.
async fn adset_under_campaign(fx: &Fx, acct: Uuid) {
    let run = run_of(fx, acct, "daily", "2026-11-01", "2026-11-01").await;
    read(
        fx,
        run,
        "2026-11-01",
        "2026-11-01",
        &[
            (
                "camp",
                "campaign",
                None,
                "Camp",
                &["summer-sale"],
                "2026-11-01",
                1000,
            ),
            ("setA", "adset", Some("camp"), "A", &[], "2026-11-01", 300),
        ],
    )
    .await;
}

// CM6a fix B2: an ad-set mapping changes its parent campaign's remainder, so it needs edit rights
// on the parent's campaign too.
#[tokio::test]
async fn an_ad_set_mapping_needs_edit_rights_on_the_parent_campaign_it_takes_spend_from() {
    let fx = Fx::new().await;
    let (mine, theirs) = (member(1), member(2));
    let dest = fx.live(&mine, "Spring launch").await;
    let parent = fx.live(&theirs, "Summer sale").await;
    let acct = account(&fx).await;
    adset_under_campaign(&fx, acct).await;
    assert_eq!(
        entries(&fx, &parent.key).await,
        vec![("2026-11-01".into(), 1000, "import".into())]
    );
    let adset = object_id(&fx, "setA").await;
    let refused = wrapt_campaigns::testkit::map_object(
        &fx.deps,
        &fx.cx(mine.clone()),
        adset,
        Some(&dest.key),
    )
    .await;
    assert!(
        matches!(refused, Err(CampaignsError::Forbidden)),
        "{refused:?}"
    );
    // Nothing moved: the parent keeps its whole total, the destination has nothing, no mapping.
    assert_eq!(
        entries(&fx, &parent.key).await,
        vec![("2026-11-01".into(), 1000, "import".into())]
    );
    assert!(entries(&fx, &dest.key).await.is_empty());
    assert_eq!(count(&fx, "ad_mapping").await, 1, "only the campaign's");
    // The parent's owner may do it for a destination they can edit too.
    let theirs_dest = fx.live(&theirs, "Autumn").await;
    wrapt_campaigns::testkit::map_object(&fx.deps, &fx.cx(theirs), adset, Some(&theirs_dest.key))
        .await
        .unwrap();
    assert_eq!(
        entries(&fx, &parent.key).await,
        vec![("2026-11-01".into(), 700, "import".into())]
    );
}

#[tokio::test]
async fn an_ad_set_mapping_is_refused_while_the_parent_campaign_is_closed() {
    let fx = Fx::new().await;
    let owner = member(1);
    let dest = fx.live(&owner, "Spring launch").await;
    let parent = fx.live(&owner, "Summer sale").await;
    let acct = account(&fx).await;
    adset_under_campaign(&fx, acct).await;
    fx.force_status(&parent.key, "closed").await;
    let adset = object_id(&fx, "setA").await;
    let refused =
        wrapt_campaigns::testkit::map_object(&fx.deps, &fx.cx(owner), adset, Some(&dest.key)).await;
    assert!(
        matches!(refused, Err(CampaignsError::Closed)),
        "{refused:?}"
    );
    assert!(entries(&fx, &dest.key).await.is_empty());
    assert_eq!(
        entries(&fx, &parent.key).await,
        vec![("2026-11-01".into(), 1000, "import".into())]
    );
}

// CM6a fix M4: promotion locks the campaigns it writes before it checks their status, so a close
// that commits while the promotion runs wins: the entry is untouched and the day is stored frozen.
#[tokio::test]
async fn a_close_committed_during_promotion_wins_and_the_entry_is_untouched() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Spring launch").await;
    let acct = account(&fx).await;
    let first = run_of(&fx, acct, "daily", "2026-11-01", "2026-11-01").await;
    read(
        &fx,
        first,
        "2026-11-01",
        "2026-11-01",
        &[row("c1", "2026-11-01", 1000, &["spring-launch"])],
    )
    .await;
    let second = run_of(&fx, acct, "resync", "2026-11-01", "2026-11-01").await;
    // A close is under way in another connection: its row lock is held, nothing is committed.
    let mut closing = fx.test.admin().begin().await.unwrap();
    sqlx::query("UPDATE campaigns.campaign SET status = 'closed' WHERE number = $1")
        .bind(c.key.trim_start_matches("MC-").parse::<i64>().unwrap())
        .execute(&mut *closing)
        .await
        .unwrap();
    let finished = AtomicBool::new(false);
    let promotion = async {
        read(
            &fx,
            second,
            "2026-11-01",
            "2026-11-01",
            &[row("c1", "2026-11-01", 1500, &["spring-launch"])],
        )
        .await;
        finished.store(true, Ordering::SeqCst);
    };
    let commit = async {
        tokio::time::sleep(std::time::Duration::from_millis(700)).await;
        assert!(
            !finished.load(Ordering::SeqCst),
            "the promotion must wait for the campaign's row lock, not decide on a stale status"
        );
        closing.commit().await.unwrap();
    };
    tokio::join!(promotion, commit);
    assert_eq!(
        entries(&fx, &c.key).await,
        vec![("2026-11-01".into(), 1000, "import".into())],
        "the entry is untouched"
    );
    assert_eq!(
        versions(&fx, "c1", "2026-11-01").await,
        vec![(1, 1000, true), (2, 1500, false)]
    );
    let frozen: bool =
        sqlx::query_scalar("SELECT campaign_frozen FROM campaigns.ad_spend_day WHERE version = 2")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(frozen, "the day is stored campaign_frozen");
}

// CM6a fix M3: a read that covered only the campaign level never restates ad-set days to zero.
#[tokio::test]
async fn a_campaign_only_read_does_not_zero_the_days_of_a_mapped_ad_set() {
    let fx = Fx::new().await;
    let owner = member(1);
    let spring = fx.live(&owner, "Spring launch").await;
    let summer = fx.live(&owner, "Summer sale").await;
    let acct = account(&fx).await;
    let camp: Row5<'_> = (
        "camp",
        "campaign",
        None,
        "Camp",
        &["spring-launch"],
        "2026-11-01",
        1000,
    );
    let set_a: Row5<'_> = (
        "setA",
        "adset",
        Some("camp"),
        "A",
        &["summer-sale"],
        "2026-11-01",
        300,
    );
    let first = run_of(&fx, acct, "daily", "2026-11-01", "2026-11-01").await;
    read(&fx, first, "2026-11-01", "2026-11-01", &[camp, set_a]).await;
    assert_eq!(
        entries(&fx, &summer.key).await,
        vec![("2026-11-01".into(), 300, "import".into())]
    );
    // The connection's ad-set level is switched off: the next complete read has campaigns only.
    let second = run_of(&fx, acct, "resync", "2026-11-01", "2026-11-01").await;
    send_days(&fx, None, second, ACCT, &[camp]).await;
    complete_levels(
        &fx,
        None,
        second,
        ACCT,
        ("2026-11-01", "2026-11-01"),
        "ok",
        true,
        true,
        Some(&["campaign"]),
    )
    .await;
    assert_eq!(
        versions(&fx, "setA", "2026-11-01").await,
        vec![(1, 300, false)],
        "the ad set was not read, so it is not restated"
    );
    assert_eq!(
        entries(&fx, &summer.key).await,
        vec![("2026-11-01".into(), 300, "import".into())]
    );
    assert_eq!(
        entries(&fx, &spring.key).await,
        vec![("2026-11-01".into(), 700, "import".into())]
    );
    // A read that did cover the ad-set level and finds it gone does restate it.
    let third = run_of(&fx, acct, "resync", "2026-11-01", "2026-11-01").await;
    send_days(&fx, None, third, ACCT, &[camp]).await;
    complete_levels(
        &fx,
        None,
        third,
        ACCT,
        ("2026-11-01", "2026-11-01"),
        "ok",
        true,
        true,
        Some(&["campaign", "adset"]),
    )
    .await;
    assert_eq!(
        versions(&fx, "setA", "2026-11-01").await,
        vec![(1, 300, true), (2, 0, false)]
    );
}

// ---- failures ---------------------------------------------------------------------------------

#[tokio::test]
async fn a_run_that_fails_after_an_early_page_leaves_current_spend_and_history_unchanged() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Spring launch").await;
    let acct = account(&fx).await;
    let first = run_of(&fx, acct, "daily", "2026-11-01", "2026-11-01").await;
    read(
        &fx,
        first,
        "2026-11-01",
        "2026-11-01",
        &[row("c1", "2026-11-01", 1000, &["spring-launch"])],
    )
    .await;
    // A later run revises the day on an early page, then the platform fails.
    let second = run_of(&fx, acct, "resync", "2026-11-01", "2026-11-01").await;
    send_days(
        &fx,
        None,
        second,
        ACCT,
        &[row("c1", "2026-11-01", 5000, &["spring-launch"])],
    )
    .await;
    assert_eq!(
        count(&fx, "ad_stage_day").await,
        1,
        "the page is staged only"
    );
    assert_eq!(
        entries(&fx, &c.key).await,
        vec![("2026-11-01".into(), 1000, "import".into())]
    );
    // The connector reports a schema error; no completion item ever comes.
    let directory = wrapt_campaigns::ad_import_directory(fx.deps.clone());
    directory
        .report_failure(
            &system(&fx),
            second,
            FailureKind::SchemaError,
            "unexpected shape",
        )
        .await
        .unwrap();
    assert_eq!(
        run_status(&fx, second).await,
        ("failed".into(), Some("schema_error".into()))
    );
    assert_eq!(count(&fx, "ad_stage_day").await, 0);
    assert_eq!(
        entries(&fx, &c.key).await,
        vec![("2026-11-01".into(), 1000, "import".into())]
    );
    assert_eq!(
        versions(&fx, "c1", "2026-11-01").await,
        vec![(1, 1000, false)]
    );
    assert_eq!(history_len(&fx, &c.key).await, 0);
}

#[tokio::test]
async fn items_of_an_account_that_is_off_or_unknown_are_dropped_without_storing() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Spring launch").await;
    let off = account_in(&fx, DEFAULT_PROJECT_ID, ACCT, "USD", "UTC", "off").await;
    let run = run_of(&fx, off, "daily", "2026-11-01", "2026-11-01").await;
    read(
        &fx,
        run,
        "2026-11-01",
        "2026-11-01",
        &[row("c1", "2026-11-01", 1000, &["spring-launch"])],
    )
    .await;
    // A run for an account nobody has.
    let ghost = Uuid::now_v7();
    send_days(
        &fx,
        None,
        ghost,
        "act_unknown",
        &[row("c9", "2026-11-01", 1, &[])],
    )
    .await;
    for table in ["platform_object", "ad_stage_day", "ad_spend_day"] {
        assert_eq!(count(&fx, table).await, 0, "{table}");
    }
    assert!(entries(&fx, &c.key).await.is_empty());
}

#[tokio::test]
async fn discovery_creates_off_accounts_per_project_and_a_replay_creates_none() {
    let fx = Fx::new().await;
    let (halcyon, meridian) = fx.two_projects().await;
    let facts = json!([{"platform_account_id": ACCT, "name": "Acme Ads", "currency": "USD", "timezone": "Europe/Berlin", "status": "active"}]);
    discover(
        &fx,
        Some(halcyon),
        facts.clone(),
        Some("2027-01-01T00:00:00Z"),
    )
    .await;
    discover(&fx, Some(meridian), facts.clone(), None).await;
    discover(&fx, Some(halcyon), facts, Some("2027-02-01T00:00:00Z")).await;
    type Found = (Option<Uuid>, String, String, String, Option<String>);
    let rows: Vec<Found> = sqlx::query_as(
        "SELECT project_id, status, currency, timezone, token_expires_at::text FROM campaigns.ad_account ORDER BY project_id",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        rows.len(),
        2,
        "one account per project and platform account"
    );
    assert!(
        rows.iter()
            .all(|r| r.1 == "off" && r.2 == "USD" && r.3 == "Europe/Berlin")
    );
    let h = rows.iter().find(|r| r.0 == Some(halcyon)).unwrap();
    assert!(
        h.4.as_deref().unwrap().starts_with("2027-02-01"),
        "the later token expiry is kept"
    );
}

#[tokio::test]
async fn two_projects_with_identical_campaign_slugs_stay_apart() {
    let fx = Fx::new().await;
    let (halcyon, meridian) = fx.two_projects().await;
    let both = member_in(1, &[halcyon, meridian]);
    let mk = |project: &'static str| {
        let (fx, both) = (&fx, both.clone());
        async move {
            fx.service
                .create(
                    &fx.cx(both),
                    crate::support::create(json!({"name": "Spring launch", "project": project})),
                )
                .await
                .unwrap()
        }
    };
    let (a, b) = (mk("halcyon").await, mk("meridian").await);
    // The same slug in two projects: the service numbers a clash, so make the second one identical.
    sqlx::query("UPDATE campaigns.campaign SET slug = $1 WHERE number = $2")
        .bind(&a.slug)
        .bind(b.key.trim_start_matches("MC-").parse::<i64>().unwrap())
        .execute(fx.test.admin())
        .await
        .unwrap();
    for key in [&a.key, &b.key] {
        fx.force_status(key, "live").await;
    }
    let acct_a = account_in(&fx, halcyon, ACCT, "USD", "UTC", "active").await;
    let acct_b = account_in(&fx, meridian, ACCT, "USD", "UTC", "active").await;
    let run_a = run_of(&fx, acct_a, "daily", "2026-11-01", "2026-11-01").await;
    let run_b = run_of(&fx, acct_b, "daily", "2026-11-01", "2026-11-01").await;
    // Each project's items name that project's run; only that project's campaign is credited.
    send_days(
        &fx,
        Some(halcyon),
        run_a,
        ACCT,
        &[row("c1", "2026-11-01", 1000, &["spring-launch"])],
    )
    .await;
    complete(
        &fx,
        Some(halcyon),
        run_a,
        ACCT,
        "2026-11-01",
        "2026-11-01",
        "ok",
        true,
        true,
    )
    .await;
    send_days(
        &fx,
        Some(meridian),
        run_b,
        ACCT,
        &[row("c1", "2026-11-01", 77, &["spring-launch"])],
    )
    .await;
    complete(
        &fx,
        Some(meridian),
        run_b,
        ACCT,
        "2026-11-01",
        "2026-11-01",
        "ok",
        true,
        true,
    )
    .await;
    assert_eq!(
        entries(&fx, &a.key).await,
        vec![("2026-11-01".into(), 1000, "import".into())]
    );
    assert_eq!(
        entries(&fx, &b.key).await,
        vec![("2026-11-01".into(), 77, "import".into())]
    );
    // A completion stamped with the wrong project is not applied to the other project's run.
    let stray = run_of(&fx, acct_a, "resync", "2026-11-01", "2026-11-01").await;
    send_days(
        &fx,
        Some(meridian),
        stray,
        ACCT,
        &[row("c1", "2026-11-01", 5, &["spring-launch"])],
    )
    .await;
    complete(
        &fx,
        Some(meridian),
        stray,
        ACCT,
        "2026-11-01",
        "2026-11-01",
        "ok",
        true,
        true,
    )
    .await;
    assert_eq!(run_status(&fx, stray).await.0, "requested");
    assert_eq!(
        entries(&fx, &b.key).await,
        vec![("2026-11-01".into(), 77, "import".into())]
    );
}

#[tokio::test]
async fn a_token_failure_sets_needs_reauth_for_that_account_while_another_connection_continues() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Spring launch").await;
    let a1 = account(&fx).await;
    let a2 = account_in(&fx, DEFAULT_PROJECT_ID, "act_2002", "USD", "UTC", "active").await;
    sqlx::query("UPDATE campaigns.ad_account SET connection_ref = $2 WHERE id = $1")
        .bind(a2)
        .bind(Uuid::from_u128(0x0194_0000_0000_7000_8000_0000_0000_00c2))
        .execute(fx.test.admin())
        .await
        .unwrap();
    let r1 = run_of(&fx, a1, "daily", "2026-11-01", "2026-11-01").await;
    let r2 = run_of(&fx, a2, "daily", "2026-11-01", "2026-11-01").await;
    let directory = wrapt_campaigns::ad_import_directory(fx.deps.clone());
    // The plan lists the active accounts of each connection.
    let plan = directory
        .plan(&system(&fx), "meta_ads", ConnectionId::from_uuid(CONN))
        .await
        .unwrap();
    assert_eq!(plan.iter().map(|r| r.run_id).collect::<Vec<_>>(), vec![r1]);
    assert_eq!(
        run_status(&fx, r1).await.0,
        "running",
        "handed out, picked up"
    );

    directory
        .report_failure(&system(&fx), r1, FailureKind::TokenInvalid, "code 190")
        .await
        .unwrap();
    assert_eq!(
        status_of(&fx, a1).await,
        ("needs_reauth".into(), "code 190".into())
    );
    assert_eq!(status_of(&fx, a2).await.0, "active");
    // The other connection is still handed its run and completes it.
    let other = directory
        .plan(
            &system(&fx),
            "meta_ads",
            ConnectionId::from_uuid(Uuid::from_u128(0x0194_0000_0000_7000_8000_0000_0000_00c2)),
        )
        .await
        .unwrap();
    assert_eq!(other.iter().map(|r| r.run_id).collect::<Vec<_>>(), vec![r2]);
    send_days(
        &fx,
        None,
        r2,
        "act_2002",
        &[row("c1", "2026-11-01", 400, &["spring-launch"])],
    )
    .await;
    complete(
        &fx,
        None,
        r2,
        "act_2002",
        "2026-11-01",
        "2026-11-01",
        "ok",
        true,
        true,
    )
    .await;
    assert_eq!(
        entries(&fx, &c.key).await,
        vec![("2026-11-01".into(), 400, "import".into())]
    );
    // The failed account is not handed out again, and an item for it is dropped.
    assert!(
        directory
            .plan(&system(&fx), "meta_ads", ConnectionId::from_uuid(CONN))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        fx.inbox
            .drafts()
            .iter()
            .any(|d| d.type_id == "campaigns.ad_account_attention")
    );
    // The throttled report leaves the run requested; a person cannot call the directory.
    let again = run_of(&fx, a2, "resync", "2026-11-01", "2026-11-01").await;
    directory
        .report_failure(&system(&fx), again, FailureKind::Throttled, "")
        .await
        .unwrap();
    assert_eq!(run_status(&fx, again).await.0, "requested");
    assert!(
        directory
            .plan(&fx.cx(member(1)), "meta_ads", ConnectionId::from_uuid(CONN))
            .await
            .is_err()
    );
    // A discovery that arrives later for a readable account resumes it.
    discover(
        &fx,
        None,
        json!([{"platform_account_id": ACCT, "name": "Acme Ads", "currency": "USD", "timezone": "UTC", "status": "active"}]),
        None,
    )
    .await;
    assert_eq!(status_of(&fx, a1).await.0, "active");
    assert!(
        fx.inbox
            .resolved
            .lock()
            .unwrap()
            .iter()
            .any(|(t, _)| t == "campaigns.ad_account_attention"),
        "the attention item is resolved on recovery"
    );
}

#[tokio::test]
async fn one_inaccessible_account_does_not_stop_the_account_beside_it() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Spring launch").await;
    let gone = account_in(&fx, DEFAULT_PROJECT_ID, "act_gone", "USD", "UTC", "active").await;
    let fine = account(&fx).await;
    let r_gone = run_of(&fx, gone, "daily", "2026-11-01", "2026-11-01").await;
    let r_fine = run_of(&fx, fine, "daily", "2026-11-01", "2026-11-01").await;
    complete(
        &fx,
        None,
        r_gone,
        "act_gone",
        "2026-11-01",
        "2026-11-01",
        "account_unavailable",
        false,
        false,
    )
    .await;
    read(
        &fx,
        r_fine,
        "2026-11-01",
        "2026-11-01",
        &[row("c1", "2026-11-01", 900, &["spring-launch"])],
    )
    .await;
    assert_eq!(status_of(&fx, gone).await.0, "unavailable");
    assert_eq!(status_of(&fx, fine).await.0, "active");
    assert_eq!(
        run_status(&fx, r_gone).await,
        ("failed".into(), Some("account_unavailable".into()))
    );
    assert_eq!(
        entries(&fx, &c.key).await,
        vec![("2026-11-01".into(), 900, "import".into())]
    );
    // `needs_setup` is its own state.
    let setup = account_in(&fx, DEFAULT_PROJECT_ID, "act_dev", "USD", "UTC", "active").await;
    let r = run_of(&fx, setup, "daily", "2026-11-01", "2026-11-01").await;
    complete(
        &fx,
        None,
        r,
        "act_dev",
        "2026-11-01",
        "2026-11-01",
        "needs_setup",
        false,
        false,
    )
    .await;
    assert_eq!(status_of(&fx, setup).await.0, "needs_setup");
}

#[tokio::test]
async fn reach_is_stored_per_window_versioned_and_never_summed() {
    let fx = Fx::new().await;
    let owner = member(1);
    fx.live(&owner, "Spring launch").await;
    let acct = account(&fx).await;
    for (kind, reach) in [("daily", 5000_i64), ("resync", 5000), ("resync", 5600)] {
        let run = run_of(&fx, acct, kind, "2026-11-01", "2026-11-30").await;
        send_days(
            &fx,
            None,
            run,
            ACCT,
            &[row("c1", "2026-11-01", 1000, &["spring-launch"])],
        )
        .await;
        let payload = json!({
            "run_id": run, "kind": "report", "platform": "meta", "connection_id": CONN, "ad_account_id": ACCT,
            "window_from": "2026-11-01", "window_to": "2026-11-30", "outcome": "ok", "complete": true,
            "access_confirmed": true, "object_ids": ["c1"], "reach": [
                {"object_id": "c1", "from": "2026-11-01", "to": "2026-11-30", "reach": reach, "approximate": false}],
            "accounts": [],
        });
        fx.outbox_event_in(
            None,
            "integrations",
            AD_REPORT_RUN_COMPLETED,
            "meta:run",
            payload,
        )
        .await;
    }
    let rows: Vec<(i64, i64, bool)> = sqlx::query_as(
        "SELECT version, reach, superseded_at IS NOT NULL FROM campaigns.ad_reach_window ORDER BY version",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(rows, vec![(1, 5000, true), (2, 5600, false)]);
}

#[tokio::test]
async fn nothing_is_written_while_the_purge_fence_is_set_and_the_items_apply_after_it_clears() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Spring launch").await;
    let acct = account(&fx).await;
    let run = run_of(&fx, acct, "daily", "2026-11-01", "2026-11-01").await;
    sqlx::query("UPDATE campaigns.purge_fence SET purging_since = now()")
        .execute(fx.test.admin())
        .await
        .unwrap();
    read(
        &fx,
        run,
        "2026-11-01",
        "2026-11-01",
        &[row("c1", "2026-11-01", 1000, &["spring-launch"])],
    )
    .await;
    assert_eq!(count(&fx, "ad_stage_day").await, 0);
    assert_eq!(count(&fx, "platform_object").await, 0);
    assert!(entries(&fx, &c.key).await.is_empty());
    // The directory hands out nothing and the tick snoozes under the fence.
    let directory = wrapt_campaigns::ad_import_directory(fx.deps.clone());
    assert!(
        directory
            .plan(&system(&fx), "meta_ads", ConnectionId::from_uuid(CONN))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(run_status(&fx, run).await.0, "requested");
    fx.run_daily(SPEND_IMPORT_TICK).await;
    assert_eq!(
        count(&fx, "import_run").await,
        1,
        "the tick created no run under the fence"
    );

    wrapt_campaigns::clear_purge_fence_before(
        &fx.deps,
        &system(&fx),
        "2030-01-01T00:00:00Z".parse().unwrap(),
    )
    .await
    .unwrap();
    wrapt_testkit::events::drain(&fx.events, fx.test.db())
        .await
        .unwrap();
    assert_eq!(
        entries(&fx, &c.key).await,
        vec![("2026-11-01".into(), 1000, "import".into())]
    );
}

// ---- the schedule -----------------------------------------------------------------------------

async fn runs(fx: &Fx, account: Uuid, kind: &str) -> Vec<(String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT window_from::text, window_to::text, local_date::text FROM campaigns.import_run \
         WHERE ad_account_id = $1 AND kind = $2 ORDER BY window_from, requested_at",
    )
    .bind(account)
    .bind(kind)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

fn set_clock(fx: &Fx, at: &str) {
    fx.clock.set(at.parse().unwrap());
}

#[tokio::test]
async fn the_daily_run_is_requested_at_six_in_each_accounts_own_timezone_once_per_local_date() {
    let fx = Fx::new().await;
    // 13:06 UTC: 09:06 in New York, 22:06 in Tokyo, 02:06 (next day) in Auckland, 03:06 in Honolulu.
    set_clock(&fx, "2026-10-20T13:06:00Z");
    let ny = account_in(
        &fx,
        DEFAULT_PROJECT_ID,
        "act_ny",
        "USD",
        "America/New_York",
        "active",
    )
    .await;
    let tokyo = account_in(
        &fx,
        DEFAULT_PROJECT_ID,
        "act_tk",
        "USD",
        "Asia/Tokyo",
        "active",
    )
    .await;
    let auckland = account_in(
        &fx,
        DEFAULT_PROJECT_ID,
        "act_au",
        "USD",
        "Pacific/Auckland",
        "active",
    )
    .await;
    let honolulu = account_in(
        &fx,
        DEFAULT_PROJECT_ID,
        "act_hn",
        "USD",
        "Pacific/Honolulu",
        "active",
    )
    .await;
    let off = account_in(&fx, DEFAULT_PROJECT_ID, "act_off", "USD", "UTC", "off").await;
    fx.run_daily(SPEND_IMPORT_TICK).await;
    // The window is the last 30 days ending yesterday, in the account's own dates.
    assert_eq!(
        runs(&fx, ny, "daily").await,
        vec![(
            "2026-09-20".into(),
            "2026-10-19".into(),
            Some("2026-10-20".into())
        )]
    );
    assert_eq!(
        runs(&fx, tokyo, "daily").await,
        vec![(
            "2026-09-20".into(),
            "2026-10-19".into(),
            Some("2026-10-20".into())
        )]
    );
    assert!(
        runs(&fx, auckland, "daily").await.is_empty(),
        "02:06 local is before six"
    );
    assert!(
        runs(&fx, honolulu, "daily").await.is_empty(),
        "03:06 local is before six"
    );
    assert!(
        runs(&fx, off, "daily").await.is_empty(),
        "an off account is never requested"
    );

    // A second tick the same local date makes no second run, even after the first finished.
    sqlx::query("UPDATE campaigns.import_run SET status = 'completed'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.run_daily(SPEND_IMPORT_TICK).await;
    assert_eq!(runs(&fx, ny, "daily").await.len(), 1);

    // Seven hours later Auckland is past six on its date; New York is still on the same date.
    set_clock(&fx, "2026-10-20T19:10:00Z");
    fx.run_daily(SPEND_IMPORT_TICK).await;
    assert_eq!(runs(&fx, ny, "daily").await.len(), 1);
    assert_eq!(
        runs(&fx, auckland, "daily").await,
        vec![(
            "2026-09-21".into(),
            "2026-10-20".into(),
            Some("2026-10-21".into())
        )]
    );
    // The next local date gives New York its next run.
    set_clock(&fx, "2026-10-21T13:06:00Z");
    fx.run_daily(SPEND_IMPORT_TICK).await;
    assert_eq!(runs(&fx, ny, "daily").await.len(), 2);
}

#[tokio::test]
async fn the_ninety_day_re_read_runs_on_the_first_of_the_month_and_catches_up_a_missed_month() {
    let fx = Fx::new().await;
    set_clock(&fx, "2026-10-20T13:06:00Z");
    let acct = account(&fx).await;
    fx.run_daily(SPEND_IMPORT_TICK).await;
    assert!(
        runs(&fx, acct, "monthly").await.is_empty(),
        "a new account waits for the first of a month"
    );
    sqlx::query("UPDATE campaigns.import_run SET status = 'completed'")
        .execute(fx.test.admin())
        .await
        .unwrap();

    set_clock(&fx, "2026-11-01T07:00:00Z");
    fx.run_daily(SPEND_IMPORT_TICK).await;
    assert_eq!(
        runs(&fx, acct, "monthly").await,
        vec![(
            "2026-08-03".into(),
            "2026-10-31".into(),
            Some("2026-11-01".into())
        )]
    );
    sqlx::query("UPDATE campaigns.import_run SET status = 'completed'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    // Later the same month: no second one.
    set_clock(&fx, "2026-11-02T07:00:00Z");
    fx.run_daily(SPEND_IMPORT_TICK).await;
    assert_eq!(runs(&fx, acct, "monthly").await.len(), 1);
    // The job missed the first of December; the first tick of the month after still re-reads.
    sqlx::query("UPDATE campaigns.import_run SET status = 'completed'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    set_clock(&fx, "2026-12-03T07:00:00Z");
    fx.run_daily(SPEND_IMPORT_TICK).await;
    assert_eq!(runs(&fx, acct, "monthly").await.len(), 2);
}

#[tokio::test]
async fn backfill_goes_back_in_steps_of_thirty_days_and_stops_at_twelve_months() {
    let fx = Fx::new().await;
    set_clock(&fx, "2026-10-20T13:06:00Z");
    let owner = member(1);
    fx.live(&owner, "Spring launch").await;
    let acct = account_in(&fx, DEFAULT_PROJECT_ID, ACCT, "USD", "UTC", "off").await;
    // The admin asks for 2025-01-01, which is older than twelve months: the floor is 2025-10-20.
    let status = wrapt_campaigns::testkit::switch_account_on(
        &fx.deps,
        &system(&fx),
        acct,
        Some(date("2025-01-01")),
    )
    .await
    .unwrap();
    assert_eq!(status, "active");
    let cursor = |fx: &Fx| {
        let fx = fx.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, Option<String>>(
                "SELECT backfill_cursor::text FROM campaigns.ad_account",
            )
            .fetch_one(&fx)
            .await
            .unwrap()
        }
    };
    assert_eq!(cursor(&fx).await.as_deref(), Some("2026-09-20"));
    assert_eq!(
        runs(&fx, acct, "backfill").await,
        vec![("2026-08-21".into(), "2026-09-19".into(), None)]
    );

    // A completed step moves the cursor and requests the next one, until the floor.
    let mut steps = 1;
    loop {
        let open: Uuid = sqlx::query_scalar(
            "SELECT id FROM campaigns.import_run WHERE kind = 'backfill' AND status = 'requested'",
        )
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        let (from, to): (String, String) = sqlx::query_as(
            "SELECT window_from::text, window_to::text FROM campaigns.import_run WHERE id = $1",
        )
        .bind(open)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        complete(&fx, None, open, ACCT, &from, &to, "ok", true, true).await;
        assert_eq!(run_status(&fx, open).await.0, "completed");
        assert_eq!(cursor(&fx).await.as_deref(), Some(from.as_str()));
        let next: i64 = sqlx::query_scalar("SELECT count(*) FROM campaigns.import_run WHERE kind = 'backfill' AND status = 'requested'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
        if next == 0 {
            break;
        }
        steps += 1;
        assert!(steps < 20, "the backfill must stop");
    }
    let all = runs(&fx, acct, "backfill").await;
    assert_eq!(
        all.first().unwrap().0,
        "2025-10-20",
        "capped at twelve months: {all:?}"
    );
    assert!(all.iter().all(|(f, t, _)| date(f) <= date(t)));
    assert_eq!(all.len(), steps);
}

#[tokio::test]
async fn a_new_mapping_requests_a_read_from_the_campaigns_older_start() {
    let fx = Fx::new().await;
    set_clock(&fx, "2026-10-20T13:06:00Z");
    let owner = member(1);
    let early = fx.live(&owner, "Early bird").await;
    let other = fx.live(&owner, "Other").await;
    sqlx::query("UPDATE campaigns.campaign SET start_date = '2026-03-10' WHERE number = $1")
        .bind(early.key.trim_start_matches("MC-").parse::<i64>().unwrap())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let acct = account(&fx).await;
    let run = run_of(&fx, acct, "daily", "2026-09-20", "2026-10-19").await;
    read(
        &fx,
        run,
        "2026-09-20",
        "2026-10-19",
        &[row("c1", "2026-10-01", 1000, &["unrelated"])],
    )
    .await;
    let object = object_id(&fx, "c1").await;
    wrapt_campaigns::testkit::map_object(&fx.deps, &fx.cx(owner.clone()), object, Some(&early.key))
        .await
        .unwrap();
    // The quarter starts 2026-10-01; minus 90 days is 2026-07-03; the campaign starts earlier.
    assert_eq!(
        runs(&fx, acct, "remap").await,
        vec![("2026-03-10".into(), "2026-10-19".into(), None)]
    );
    let directory = wrapt_campaigns::ad_import_directory(fx.deps.clone());
    let plan = directory
        .plan(&system(&fx), "meta_ads", ConnectionId::from_uuid(CONN))
        .await
        .unwrap();
    let remap = plan
        .iter()
        .find(|r| r.kind == wrapt_integrations_api::ads::AdRequestKind::Remap)
        .unwrap();
    assert_eq!(remap.window_from, date("2026-03-10"));
    assert_eq!(
        remap.want_reach.len(),
        1,
        "the mapped object's reach is wanted"
    );

    // A second mapping widens the same request instead of duplicating it; it never goes past twelve months.
    sqlx::query("UPDATE campaigns.campaign SET start_date = '2024-01-01' WHERE number = $1")
        .bind(other.key.trim_start_matches("MC-").parse::<i64>().unwrap())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let object2 = {
        let r = run_of(&fx, acct, "resync", "2026-10-01", "2026-10-01").await;
        read(
            &fx,
            r,
            "2026-10-01",
            "2026-10-01",
            &[row("c2", "2026-10-01", 5, &["x"])],
        )
        .await;
        object_id(&fx, "c2").await
    };
    wrapt_campaigns::testkit::map_object(&fx.deps, &fx.cx(owner), object2, Some(&other.key))
        .await
        .unwrap();
    // The first remap is being read and keeps its window; the older days get a resync of their own.
    assert_eq!(
        runs(&fx, acct, "remap").await,
        vec![("2026-03-10".into(), "2026-10-19".into(), None)]
    );
    assert!(runs(&fx, acct, "resync").await.contains(&(
        "2025-10-20".into(),
        "2026-03-09".into(),
        None
    )));
}

#[tokio::test]
async fn a_request_nobody_picks_up_for_thirty_six_hours_makes_the_account_need_setup() {
    let fx = Fx::new().await;
    set_clock(&fx, "2026-10-20T13:06:00Z");
    let acct = account(&fx).await;
    fx.run_daily(SPEND_IMPORT_TICK).await;
    assert_eq!(runs(&fx, acct, "daily").await.len(), 1);
    set_clock(&fx, "2026-10-22T02:00:00Z");
    fx.run_daily(SPEND_IMPORT_TICK).await;
    assert_eq!(
        status_of(&fx, acct).await,
        ("needs_setup".into(), "connector not running".into())
    );
    assert!(
        fx.inbox
            .drafts()
            .iter()
            .any(|d| d.type_id == "campaigns.ad_account_attention")
    );
    // Nothing stored was touched; the connector's discovery clears it when it runs again.
    discover(
        &fx,
        None,
        json!([{"platform_account_id": ACCT, "name": "Acme Ads", "currency": "USD", "timezone": "UTC", "status": "active"}]),
        None,
    )
    .await;
    assert_eq!(status_of(&fx, acct).await.0, "active");
}

#[tokio::test]
async fn staged_rows_older_than_forty_eight_hours_are_dropped_and_the_stuck_run_fails() {
    let fx = Fx::new().await;
    set_clock(&fx, "2026-10-20T13:06:00Z");
    let owner = member(1);
    fx.live(&owner, "Spring launch").await;
    let acct = account(&fx).await;
    let run = run_of(&fx, acct, "resync", "2026-11-01", "2026-11-01").await;
    send_days(
        &fx,
        None,
        run,
        ACCT,
        &[row("c1", "2026-11-01", 1000, &["spring-launch"])],
    )
    .await;
    assert_eq!(count(&fx, "ad_stage_day").await, 1);
    set_clock(&fx, "2026-10-22T14:00:00Z");
    fx.run_daily(SPEND_IMPORT_TICK).await;
    assert_eq!(count(&fx, "ad_stage_day").await, 0);
    assert_eq!(
        run_status(&fx, run).await,
        ("failed".into(), Some("timeout".into()))
    );
    assert_eq!(count(&fx, "ad_spend_day").await, 0);
}

#[tokio::test]
async fn token_expiry_is_warned_at_fourteen_and_three_days() {
    let fx = Fx::new().await;
    set_clock(&fx, "2026-10-20T13:06:00Z");
    let acct = account(&fx).await;
    let warned = |fx: &Fx| {
        fx.inbox
            .drafts()
            .iter()
            .filter(|d| d.type_id == "campaigns.ad_token_expiring")
            .map(|d| d.dedupe_key.clone().unwrap())
            .collect::<Vec<_>>()
    };
    sqlx::query("UPDATE campaigns.ad_account SET token_expires_at = '2026-12-31T00:00:00Z'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.run_daily(SPEND_IMPORT_TICK).await;
    assert!(warned(&fx).is_empty(), "far from expiry");
    sqlx::query("UPDATE campaigns.ad_account SET token_expires_at = '2026-11-01T00:00:00Z'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.run_daily(SPEND_IMPORT_TICK).await;
    assert_eq!(warned(&fx), vec![format!("ad_token_expiring:{acct}:14")]);
    sqlx::query("UPDATE campaigns.ad_account SET token_expires_at = '2026-10-22T00:00:00Z'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.run_daily(SPEND_IMPORT_TICK).await;
    assert_eq!(
        warned(&fx).last().unwrap(),
        &format!("ad_token_expiring:{acct}:3")
    );
    let titles: Vec<String> = fx.inbox.drafts().iter().map(|d| d.title.clone()).collect();
    assert!(titles.iter().all(|t| !t.contains("Acme")));
}

#[tokio::test]
async fn the_registered_names_match_the_manifest() {
    let manifest: Value = serde_json::from_str(
        &std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../wrapt-plugin.json"))
            .unwrap(),
    )
    .unwrap();
    let list = |k: &str| -> Vec<String> {
        manifest["permissions"][k]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect()
    };
    for ev in [AD_REPORT_DAY_SYNCED, AD_REPORT_RUN_COMPLETED] {
        assert!(list("events_consume").contains(&ev.to_owned()), "{ev}");
    }
    assert!(list("jobs").contains(&wrapt_campaigns::SPEND_IMPORT_TICK.to_owned()));
    let settings: Vec<String> = wrapt_campaigns::settings()
        .iter()
        .map(|s| s.key().to_owned())
        .collect();
    assert!(settings.contains(&"campaigns.import_naming_rule".to_owned()));
    for key in &settings {
        assert!(list("settings").contains(key), "{key}");
    }
    assert_eq!(
        wrapt_campaigns::spend_import_tick_schedule().kind,
        SPEND_IMPORT_TICK
    );
    let _ = admin(1);
}

// CM6a fix M6: reach is read over the mapped campaign's own dates, not the spend-refresh window.
#[tokio::test]
async fn reach_is_requested_over_the_mapped_campaigns_dates_not_the_runs_window() {
    let fx = Fx::new().await;
    set_clock(&fx, "2026-10-20T12:00:00Z");
    let owner = member(1);
    let dated = fx.live(&owner, "Spring launch").await;
    let open_ended = fx.live(&owner, "Summer sale").await;
    let undated = fx.live(&owner, "Autumn").await;
    for (c, start, end) in [
        (&dated, Some("2026-09-01"), Some("2026-10-15")),
        (&open_ended, Some("2026-10-05"), None),
        (&undated, None, None),
    ] {
        sqlx::query(
            "UPDATE campaigns.campaign SET start_date = $2::date, end_date = $3::date WHERE number = $1",
        )
        .bind(c.key.trim_start_matches("MC-").parse::<i64>().unwrap())
        .bind(start)
        .bind(end)
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    let acct = account(&fx).await;
    // A daily run: the last 30 days, ending yesterday.
    let run = run_of(&fx, acct, "daily", "2026-09-20", "2026-10-19").await;
    read(
        &fx,
        run,
        "2026-09-20",
        "2026-10-19",
        &[
            row("c1", "2026-10-01", 100, &["spring-launch"]),
            row("c2", "2026-10-06", 100, &["summer-sale"]),
            row("c3", "2026-10-06", 100, &["autumn"]),
        ],
    )
    .await;
    // The run is complete; ask for a fresh daily read and look at what Campaigns wants of it.
    let next = run_of(&fx, acct, "resync", "2026-09-20", "2026-10-19").await;
    let directory = wrapt_campaigns::ad_import_directory(fx.deps.clone());
    let plan = directory
        .plan(&system(&fx), "meta_ads", ConnectionId::from_uuid(CONN))
        .await
        .unwrap();
    let request = plan.iter().find(|r| r.run_id == next).unwrap();
    let mut got: Vec<(String, String, String)> = request
        .want_reach
        .iter()
        .map(|w| (w.object_id.clone(), w.from.to_string(), w.to.to_string()))
        .collect();
    got.sort();
    assert_eq!(
        got,
        vec![
            (
                "c1".to_owned(),
                "2026-09-01".to_owned(),
                "2026-10-15".to_owned()
            ),
            // No end date: up to yesterday. The campaign without a start gets no reach request.
            (
                "c2".to_owned(),
                "2026-10-05".to_owned(),
                "2026-10-19".to_owned()
            ),
        ]
    );
}

// CM6c: a LinkedIn item set (platform `linkedin`, UTC days, approximate reach over a window shorter
// than the mapped campaign) is handled by the same path as Meta's, with no Meta-only branch.
#[tokio::test]
async fn a_linkedin_run_stores_days_and_a_clamped_approximate_reach_window() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Spring launch").await;
    let acct = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO campaigns.ad_account (id, project_id, connection_ref, platform, platform_account_id, \
         name, currency, timezone, status, created_at, updated_at) \
         VALUES ($1,$2,$3,'linkedin','5100000001',$4,'USD','UTC','active',$5,$5)",
    )
    .bind(acct)
    .bind(DEFAULT_PROJECT_ID)
    .bind(CONN)
    .bind("Acme LinkedIn")
    .bind(fx.clock.now_ts())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let run = run_of(&fx, acct, "daily", "2026-11-01", "2026-11-30").await;
    fx.outbox_event_in(
        None,
        "integrations",
        AD_REPORT_DAY_SYNCED,
        "linkedin:5100000001:7100000001:2026-11-02",
        json!({
            "platform": "linkedin", "ad_account_id": "5100000001", "object_kind": "campaign",
            "object_id": "7100000001", "object_name": "Spring launch", "parent_object_id": null,
            "date": "2026-11-02", "amount_minor": 1992, "currency": "USD", "impressions": 1000,
            "clicks": 10, "utm_values": ["spring-launch"], "run_id": run,
        }),
    )
    .await;
    fx.outbox_event_in(
        None,
        "integrations",
        AD_REPORT_RUN_COMPLETED,
        &format!("linkedin:5100000001:run:{run}"),
        json!({
            "run_id": run, "kind": "report", "platform": "linkedin", "connection_id": CONN,
            "ad_account_id": "5100000001", "window_from": "2026-11-01", "window_to": "2026-11-30",
            "outcome": "ok", "complete": true, "access_confirmed": true,
            "object_ids": ["7100000001"], "levels": ["campaign"], "currency": "USD", "timezone": "UTC",
            "reach": [{"object_id": "7100000001", "from": "2026-09-01", "to": "2026-11-28",
                       "reach": 4200, "approximate": true}],
            "accounts": [],
        }),
    )
    .await;
    assert_eq!(entries(&fx, &c.key).await.len(), 1);
    let reach: Vec<(String, String, i64, bool)> = sqlx::query_as(
        "SELECT window_from::text, window_to::text, reach, approximate FROM campaigns.ad_reach_window",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        reach,
        vec![("2026-09-01".to_owned(), "2026-11-28".to_owned(), 4200, true)],
        "the window is stored with its own dates, not the run's"
    );
}
