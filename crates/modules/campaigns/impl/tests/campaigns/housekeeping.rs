//! The `campaigns.ad_spend_day` and `campaigns.ad_reach_window` sweeper rules of the privacy handler
//! (retention plan D4, D8): superseded versions of imported ad days and reach windows expire a year
//! after they were superseded; the current version of a day or window is never touched, however
//! old, and a row that belongs to a held campaign stays. Fictional data only.

use uuid::Uuid;
use wrapt_campaigns::CampaignsPrivacy;
use wrapt_core::Timestamp;
use wrapt_core::time::Clock;
use wrapt_privacy_api::{Cutoffs, ExpireReport, LegalHolds, PrivacyCtx, PrivacyHandler, Retention};

use crate::support::{Fx, member, user};

const SPEND_DAY_RULE: &str = "campaigns.ad_spend_day";
const REACH_WINDOW_RULE: &str = "campaigns.ad_reach_window";

/// How many rows one expiry deleted per rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Housekept {
    spend_days: u64,
    reach_windows: u64,
}

fn deleted(report: &ExpireReport, rule: &str) -> u64 {
    report
        .entries
        .iter()
        .filter(|e| e.rule == rule)
        .map(|e| e.deleted)
        .sum()
}

/// One sweep of the two rules with the cutoffs the sweeper would hand over: `now` minus the days,
/// no cutoff at all for 0 days (keep); `held` is the legal-hold snapshot.
async fn retain(fx: &Fx, held: &[Uuid], spend_day_days: u32, reach_window_days: u32) -> Housekept {
    let now = fx.clock.now();
    let mut before = std::collections::BTreeMap::new();
    for (rule, days) in [
        (SPEND_DAY_RULE, spend_day_days),
        (REACH_WINDOW_RULE, reach_window_days),
    ] {
        if let Some(at) = Retention::days_or_keep(days).cutoff_from(now) {
            before.insert(rule.to_owned(), at);
        }
    }
    let holds = LegalHolds::new(held.iter().copied());
    let cutoffs = Cutoffs {
        now,
        before,
        holds: holds.clone(),
    };
    let cx = PrivacyCtx::system("campaigns", fx.clock.clone(), holds, None);
    let report = CampaignsPrivacy::new(&fx.deps)
        .expire(&cx, &cutoffs)
        .await
        .unwrap();
    Housekept {
        spend_days: deleted(&report, SPEND_DAY_RULE),
        reach_windows: deleted(&report, REACH_WINDOW_RULE),
    }
}

fn days_ago(fx: &Fx, days: i64) -> Timestamp {
    Timestamp::from_microsecond(fx.clock.now().as_microsecond() - days * 86_400_000_000).unwrap()
}

async fn object(fx: &Fx) -> Uuid {
    let (account, object) = (Uuid::now_v7(), Uuid::now_v7());
    let admin = fx.test.admin();
    sqlx::query(
        "INSERT INTO campaigns.ad_account (id, connection_ref, platform, platform_account_id, name, \
         currency, timezone, created_at, updated_at) \
         VALUES ($1, $2, 'meta', 'act_77', 'Example account', 'USD', 'UTC', now(), now())",
    )
    .bind(account)
    .bind(Uuid::now_v7())
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO campaigns.platform_object (id, ad_account_id, platform_object_id, kind, name, \
         first_seen_at, last_seen_at) VALUES ($1, $2, '7001', 'campaign', 'Spring', now(), now())",
    )
    .bind(object)
    .bind(account)
    .execute(admin)
    .await
    .unwrap();
    object
}

/// One version of a day: `superseded` is how many days ago a newer version replaced it, `None`
/// for the current version.
async fn day(fx: &Fx, object: Uuid, date: &str, version: i64, superseded: Option<i64>) {
    sqlx::query(
        "INSERT INTO campaigns.ad_spend_day (id, platform_object_id, date, version, amount_minor, \
         currency, superseded_at, created_at) VALUES ($1, $2, $3::date, $4, 100, 'USD', $5, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(object)
    .bind(date)
    .bind(version)
    .bind(superseded.map(|d| days_ago(fx, d)))
    .bind(days_ago(fx, 800))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn window(fx: &Fx, object: Uuid, from: &str, version: i64, superseded: Option<i64>) {
    sqlx::query(
        "INSERT INTO campaigns.ad_reach_window (id, platform_object_id, window_from, window_to, \
         version, reach, superseded_at, created_at) \
         VALUES ($1, $2, $3::date, $3::date + 6, $4, 500, $5, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(object)
    .bind(from)
    .bind(version)
    .bind(superseded.map(|d| days_ago(fx, d)))
    .bind(days_ago(fx, 800))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn versions(fx: &Fx, table: &str) -> Vec<(String, i64)> {
    let key = if table == "ad_spend_day" {
        "date::text"
    } else {
        "window_from::text"
    };
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {key}, version FROM campaigns.{table} ORDER BY 1, 2"
    )))
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

/// Superseded long ago (two of them), superseded recently, and a current row that is old.
async fn fixture(fx: &Fx) {
    let o = object(fx).await;
    // 2026-01-01: v1 and v2 superseded long ago, v3 current and old.
    day(fx, o, "2026-01-01", 1, Some(500)).await;
    day(fx, o, "2026-01-01", 2, Some(400)).await;
    day(fx, o, "2026-01-01", 3, None).await;
    // 2026-01-02: v1 superseded 10 days ago, v2 current.
    day(fx, o, "2026-01-02", 1, Some(10)).await;
    day(fx, o, "2026-01-02", 2, None).await;
    // 2026-01-03: v1 superseded just under the horizon.
    day(fx, o, "2026-01-03", 1, Some(364)).await;
    day(fx, o, "2026-01-03", 2, None).await;
    window(fx, o, "2026-01-01", 1, Some(500)).await;
    window(fx, o, "2026-01-01", 2, None).await;
    window(fx, o, "2026-01-08", 1, Some(10)).await;
    window(fx, o, "2026-01-08", 2, None).await;
}

#[tokio::test]
async fn versions_superseded_over_a_year_ago_go_and_current_rows_stay() {
    let fx = Fx::new().await;
    fixture(&fx).await;

    let done = retain(&fx, &[], 365, 365).await;

    assert_eq!(
        done,
        Housekept {
            spend_days: 2,
            reach_windows: 1
        }
    );
    let d = |date: &str, v| (date.to_owned(), v);
    assert_eq!(
        versions(&fx, "ad_spend_day").await,
        [
            d("2026-01-01", 3),
            d("2026-01-02", 1),
            d("2026-01-02", 2),
            d("2026-01-03", 1),
            d("2026-01-03", 2)
        ]
    );
    assert_eq!(
        versions(&fx, "ad_reach_window").await,
        [d("2026-01-01", 2), d("2026-01-08", 1), d("2026-01-08", 2)]
    );
    // A second sweep changes nothing.
    assert_eq!(retain(&fx, &[], 365, 365).await, Housekept::default());
    assert_eq!(versions(&fx, "ad_spend_day").await.len(), 5);
    assert_eq!(versions(&fx, "ad_reach_window").await.len(), 3);
}

#[tokio::test]
async fn zero_days_keeps_everything() {
    let fx = Fx::new().await;
    fixture(&fx).await;
    let done = retain(&fx, &[], 0, 0).await;
    assert_eq!(done, Housekept::default());
    assert_eq!(versions(&fx, "ad_spend_day").await.len(), 7);
    assert_eq!(versions(&fx, "ad_reach_window").await.len(), 4);
}

#[tokio::test]
async fn the_horizons_are_separate_for_days_and_windows() {
    let fx = Fx::new().await;
    fixture(&fx).await;
    // Windows keep (0), days use 30: the day superseded 364 days ago goes as well.
    let done = retain(&fx, &[], 30, 0).await;
    assert_eq!(done.spend_days, 3);
    assert_eq!(done.reach_windows, 0);
    assert_eq!(versions(&fx, "ad_reach_window").await.len(), 4);
}

async fn campaign_id(fx: &Fx, name: &str) -> Uuid {
    let c = fx.draft(&member(1), name).await;
    c.id.as_uuid()
}

async fn map(fx: &Fx, object: Uuid, campaign: Uuid) {
    sqlx::query(
        "INSERT INTO campaigns.ad_mapping (id, platform_object_id, campaign_id, how, created_by, \
         created_at, updated_at) VALUES ($1, $2, $3, 'manual', $4, now(), now())",
    )
    .bind(Uuid::now_v7())
    .bind(object)
    .bind(campaign)
    .bind(user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
}

/// A superseded and a current version of one day and of one window of `object`.
async fn versions_of(fx: &Fx, object: Uuid) {
    day(fx, object, "2026-01-01", 1, Some(500)).await;
    day(fx, object, "2026-01-01", 2, None).await;
    window(fx, object, "2026-01-01", 1, Some(500)).await;
    window(fx, object, "2026-01-01", 2, None).await;
}

async fn left(fx: &Fx, table: &str, object: Uuid) -> Vec<i64> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT version FROM campaigns.{table} WHERE platform_object_id = $1 ORDER BY 1"
    )))
    .bind(object)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn superseded_rows_of_a_held_campaign_stay_while_other_superseded_rows_go() {
    let fx = Fx::new().await;
    let held = campaign_id(&fx, "Held").await;
    let free = campaign_id(&fx, "Free").await;
    let (held_object, free_object) = (object(&fx).await, object_in(&fx, "7002").await);
    let unmapped_object = object_in(&fx, "7003").await;
    // An ad set follows its parent's mapping.
    let child_object = object_in(&fx, "7004").await;
    sqlx::query(
        "UPDATE campaigns.platform_object SET parent_id = $1, kind = 'adset' WHERE id = $2",
    )
    .bind(held_object)
    .bind(child_object)
    .execute(fx.test.admin())
    .await
    .unwrap();
    map(&fx, held_object, held).await;
    map(&fx, free_object, free).await;
    for o in [held_object, free_object, unmapped_object, child_object] {
        versions_of(&fx, o).await;
    }

    let done = retain(&fx, &[held], 365, 365).await;

    assert_eq!(
        done,
        Housekept {
            spend_days: 2,
            reach_windows: 2
        }
    );
    for table in ["ad_spend_day", "ad_reach_window"] {
        assert_eq!(left(&fx, table, held_object).await, [1, 2], "{table}");
        assert_eq!(left(&fx, table, child_object).await, [1, 2], "{table}");
        assert_eq!(left(&fx, table, free_object).await, [2], "{table}");
        assert_eq!(left(&fx, table, unmapped_object).await, [2], "{table}");
    }

    // Released, the held campaign's superseded rows go at the next sweep; current rows never do.
    let done = retain(&fx, &[], 365, 365).await;
    assert_eq!(
        done,
        Housekept {
            spend_days: 2,
            reach_windows: 2
        }
    );
    for table in ["ad_spend_day", "ad_reach_window"] {
        assert_eq!(left(&fx, table, held_object).await, [2], "{table}");
    }
}

#[tokio::test]
async fn a_day_promoted_into_a_held_campaigns_spend_entry_stays_even_when_its_mapping_moved() {
    let fx = Fx::new().await;
    let held = campaign_id(&fx, "Held").await;
    let free = campaign_id(&fx, "Free").await;
    let object = object(&fx).await;
    // The object is mapped to the unheld campaign now, but its superseded day was promoted into
    // the held campaign's spend entry earlier.
    map(&fx, object, free).await;
    versions_of(&fx, object).await;
    let entry = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO campaigns.spend_entry (id, campaign_id, spent_on, amount_minor, currency, \
         source, created_by, created_at, updated_at) \
         VALUES ($1, $2, '2026-01-01', 100, 'USD', 'import', $3, now(), now())",
    )
    .bind(entry)
    .bind(held)
    .bind(user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE campaigns.ad_spend_day SET spend_entry_id = $1 \
         WHERE platform_object_id = $2 AND version = 1",
    )
    .bind(entry)
    .bind(object)
    .execute(fx.test.admin())
    .await
    .unwrap();

    let done = retain(&fx, &[held], 365, 365).await;

    assert_eq!(
        done,
        Housekept {
            spend_days: 0,
            // Reach windows have no spend entry: the mapping (unheld) decides.
            reach_windows: 1
        }
    );
    assert_eq!(left(&fx, "ad_spend_day", object).await, [1, 2]);
}

/// A second platform object under the same account.
async fn object_in(fx: &Fx, platform_id: &str) -> Uuid {
    let object = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO campaigns.platform_object (id, ad_account_id, platform_object_id, kind, name, \
         first_seen_at, last_seen_at) SELECT $1, id, $2, 'campaign', 'Other', now(), now() \
         FROM campaigns.ad_account LIMIT 1",
    )
    .bind(object)
    .bind(platform_id)
    .execute(fx.test.admin())
    .await
    .unwrap();
    object
}
