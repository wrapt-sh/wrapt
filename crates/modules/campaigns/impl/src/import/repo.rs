//! The import's SQL: accounts, runs, objects, staged and versioned days, reach windows and the
//! imported spend entries. Every function runs in the caller's transaction.

use std::collections::HashMap;

use uuid::Uuid;
use wrapt_core::{Date, Timestamp};
use wrapt_db::Tx;

use crate::service::Failure;

/// One `campaigns.ad_account` row.
#[derive(Debug, Clone, sqlx::FromRow)]
#[allow(dead_code)] // columns the REST handlers read (a later task)
pub(crate) struct AccountRow {
    pub(crate) id: Uuid,
    pub(crate) project_id: Option<Uuid>,
    pub(crate) connection_ref: Uuid,
    pub(crate) platform: String,
    pub(crate) platform_account_id: String,
    pub(crate) name: String,
    pub(crate) currency: String,
    pub(crate) timezone: String,
    pub(crate) status: String,
    pub(crate) status_detail: String,
    pub(crate) backfill_from: Option<Date>,
    pub(crate) backfill_cursor: Option<Date>,
    pub(crate) last_success_at: Option<Timestamp>,
    pub(crate) token_expires_at: Option<Timestamp>,
}

pub(crate) const ACCOUNT_COLUMNS: &str = "id, project_id, connection_ref, platform, platform_account_id, name, \
    currency, timezone, status, status_detail, backfill_from, backfill_cursor, last_success_at, token_expires_at";

/// One `campaigns.import_run` row.
#[derive(Debug, Clone, sqlx::FromRow)]
#[allow(dead_code)] // columns the REST handlers read (a later task)
pub(crate) struct RunRow {
    pub(crate) id: Uuid,
    pub(crate) ad_account_id: Uuid,
    pub(crate) kind: String,
    pub(crate) status: String,
    pub(crate) window_from: Date,
    pub(crate) window_to: Date,
    pub(crate) local_date: Option<Date>,
    pub(crate) requested_at: Timestamp,
    pub(crate) started_at: Option<Timestamp>,
}

const RUN_COLUMNS: &str =
    "id, ad_account_id, kind, status, window_from, window_to, local_date, requested_at, started_at";

/// One `campaigns.platform_object` row.
#[derive(Debug, Clone, sqlx::FromRow)]
#[allow(dead_code)] // columns the REST handlers read (a later task)
pub(crate) struct ObjectRow {
    pub(crate) id: Uuid,
    pub(crate) ad_account_id: Uuid,
    pub(crate) platform_object_id: String,
    pub(crate) kind: String,
    pub(crate) name: String,
    pub(crate) parent_id: Option<Uuid>,
    pub(crate) utm_values: Vec<String>,
    pub(crate) mapping_state: String,
}

const OBJECT_COLUMNS: &str =
    "id, ad_account_id, platform_object_id, kind, name, parent_id, utm_values, mapping_state";

/// One staged day with its object.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct StageRow {
    pub(crate) platform_object_id: Uuid,
    pub(crate) date: Date,
    pub(crate) amount_minor: i64,
    pub(crate) currency: String,
    pub(crate) impressions: i64,
    pub(crate) clicks: i64,
}

/// The current version of an object's day.
#[derive(Debug, Clone, sqlx::FromRow)]
#[allow(dead_code)] // columns the REST handlers read (a later task)
pub(crate) struct DayRow {
    pub(crate) id: Uuid,
    pub(crate) platform_object_id: Uuid,
    pub(crate) date: Date,
    pub(crate) version: i64,
    pub(crate) amount_minor: i64,
    pub(crate) currency: String,
    pub(crate) impressions: i64,
    pub(crate) clicks: i64,
    pub(crate) campaign_frozen: bool,
    pub(crate) spend_entry_id: Option<Uuid>,
}

const DAY_COLUMNS: &str = "id, platform_object_id, date, version, amount_minor, currency, impressions, \
    clicks, campaign_frozen, spend_entry_id";

pub(crate) async fn account_by_id(
    tx: &mut Tx,
    id: Uuid,
    lock: bool,
) -> Result<Option<AccountRow>, Failure> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ACCOUNT_COLUMNS} FROM campaigns.ad_account WHERE id = $1{}",
        if lock { " FOR UPDATE" } else { "" }
    )))
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?)
}

pub(crate) async fn account_by_platform(
    tx: &mut Tx,
    project: Uuid,
    platform: &str,
    platform_account_id: &str,
    lock: bool,
) -> Result<Option<AccountRow>, Failure> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ACCOUNT_COLUMNS} FROM campaigns.ad_account \
         WHERE coalesce(project_id, '00000000-0000-0000-0000-000000000000'::uuid) = $1 \
         AND platform = $2 AND platform_account_id = $3{}",
        if lock { " FOR UPDATE" } else { "" }
    )))
    .bind(project)
    .bind(platform)
    .bind(platform_account_id)
    .fetch_optional(&mut **tx)
    .await?)
}

/// Every account, oldest first, for the tick.
pub(crate) async fn all_accounts(tx: &mut Tx) -> Result<Vec<AccountRow>, Failure> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ACCOUNT_COLUMNS} FROM campaigns.ad_account ORDER BY created_at, id"
    )))
    .fetch_all(&mut **tx)
    .await?)
}

pub(crate) async fn set_status(
    tx: &mut Tx,
    id: Uuid,
    status: &str,
    detail: &str,
    now: Timestamp,
) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE campaigns.ad_account SET status = $2, status_detail = $3, updated_at = $4 WHERE id = $1",
    )
    .bind(id)
    .bind(status)
    .bind(detail)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn run_by_id(
    tx: &mut Tx,
    id: Uuid,
    lock: bool,
) -> Result<Option<RunRow>, Failure> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM campaigns.import_run WHERE id = $1{}",
        if lock { " FOR UPDATE" } else { "" }
    )))
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?)
}

/// The runs of an account that are requested or running, oldest first.
pub(crate) async fn open_runs(tx: &mut Tx, account: Uuid) -> Result<Vec<RunRow>, Failure> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM campaigns.import_run \
         WHERE ad_account_id = $1 AND status IN ('requested', 'running') ORDER BY requested_at, id"
    )))
    .bind(account)
    .fetch_all(&mut **tx)
    .await?)
}

/// Creates a requested run unless the account already has an open one of this kind; returns its
/// id when created.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_run(
    tx: &mut Tx,
    account: Uuid,
    kind: &str,
    from: Date,
    to: Date,
    local_date: Option<Date>,
    requested_by: Option<Uuid>,
    now: Timestamp,
) -> Result<Option<Uuid>, Failure> {
    let id = Uuid::now_v7();
    let n = sqlx::query(
        "INSERT INTO campaigns.import_run (id, ad_account_id, kind, window_from, window_to, local_date, \
         requested_by, requested_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8) \
         ON CONFLICT (ad_account_id, kind) WHERE status IN ('requested', 'running') DO NOTHING",
    )
    .bind(id)
    .bind(account)
    .bind(kind)
    .bind(from)
    .bind(to)
    .bind(local_date)
    .bind(requested_by)
    .bind(now)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok((n == 1).then_some(id))
}

pub(crate) async fn mark_running(tx: &mut Tx, run: Uuid, now: Timestamp) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE campaigns.import_run SET status = 'running', started_at = coalesce(started_at, $2) \
         WHERE id = $1 AND status IN ('requested', 'running')",
    )
    .bind(run)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Counts of a finished run.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Counts {
    pub(crate) days_read: i64,
    pub(crate) days_changed: i64,
    pub(crate) entries_written: i64,
}

pub(crate) async fn finish_run(
    tx: &mut Tx,
    run: Uuid,
    status: &str,
    error_code: Option<&str>,
    counts: Counts,
    now: Timestamp,
) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE campaigns.import_run SET status = $2, error_code = $3, days_read = $4, days_changed = $5, \
         entries_written = $6, finished_at = $7, started_at = coalesce(started_at, $7) WHERE id = $1",
    )
    .bind(run)
    .bind(status)
    .bind(error_code)
    .bind(counts.days_read)
    .bind(counts.days_changed)
    .bind(counts.entries_written)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Finds or creates the object `platform_object_id` of an account, refreshing what the platform
/// says about it. The parent is created as a placeholder campaign when it was not seen yet.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn upsert_object(
    tx: &mut Tx,
    account: Uuid,
    platform_object_id: &str,
    kind: &str,
    name: &str,
    parent_platform_id: Option<&str>,
    utm: &[String],
    now: Timestamp,
) -> Result<ObjectRow, Failure> {
    let parent = match parent_platform_id.filter(|p| *p != platform_object_id) {
        Some(p) => Some(ensure_object(tx, account, p, "campaign", now).await?),
        None => None,
    };
    sqlx::query(
        "INSERT INTO campaigns.platform_object (id, ad_account_id, platform_object_id, kind, name, \
         parent_id, utm_values, first_seen_at, last_seen_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$8) \
         ON CONFLICT (ad_account_id, platform_object_id) DO UPDATE SET kind = EXCLUDED.kind, \
         name = EXCLUDED.name, parent_id = coalesce(EXCLUDED.parent_id, campaigns.platform_object.parent_id), \
         utm_values = EXCLUDED.utm_values, last_seen_at = EXCLUDED.last_seen_at",
    )
    .bind(Uuid::now_v7())
    .bind(account)
    .bind(platform_object_id)
    .bind(kind)
    .bind(name.chars().take(500).collect::<String>())
    .bind(parent)
    .bind(utm)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    object_by_platform(tx, account, platform_object_id)
        .await?
        .ok_or_else(|| Failure::Error(crate::service::unavailable("object")))
}

async fn ensure_object(
    tx: &mut Tx,
    account: Uuid,
    platform_object_id: &str,
    kind: &str,
    now: Timestamp,
) -> Result<Uuid, Failure> {
    sqlx::query(
        "INSERT INTO campaigns.platform_object (id, ad_account_id, platform_object_id, kind, \
         first_seen_at, last_seen_at) VALUES ($1,$2,$3,$4,$5,$5) \
         ON CONFLICT (ad_account_id, platform_object_id) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(account)
    .bind(platform_object_id)
    .bind(kind)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    let id: Uuid = sqlx::query_scalar(
        "SELECT id FROM campaigns.platform_object WHERE ad_account_id = $1 AND platform_object_id = $2",
    )
    .bind(account)
    .bind(platform_object_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(id)
}

pub(crate) async fn object_by_platform(
    tx: &mut Tx,
    account: Uuid,
    platform_object_id: &str,
) -> Result<Option<ObjectRow>, Failure> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {OBJECT_COLUMNS} FROM campaigns.platform_object \
         WHERE ad_account_id = $1 AND platform_object_id = $2"
    )))
    .bind(account)
    .bind(platform_object_id)
    .fetch_optional(&mut **tx)
    .await?)
}

pub(crate) async fn object_by_id(tx: &mut Tx, id: Uuid) -> Result<Option<ObjectRow>, Failure> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {OBJECT_COLUMNS} FROM campaigns.platform_object WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?)
}

/// The objects of an account the rules may still decide: not mapped, not ignored.
pub(crate) async fn free_objects(tx: &mut Tx, account: Uuid) -> Result<Vec<ObjectRow>, Failure> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {OBJECT_COLUMNS} FROM campaigns.platform_object \
         WHERE ad_account_id = $1 AND mapping_state IN ('unmapped', 'ambiguous') ORDER BY id"
    )))
    .bind(account)
    .fetch_all(&mut **tx)
    .await?)
}

/// `object -> campaign` of every mapped object of the account.
pub(crate) async fn mappings_of(
    tx: &mut Tx,
    account: Uuid,
) -> Result<HashMap<Uuid, Uuid>, Failure> {
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT m.platform_object_id, m.campaign_id FROM campaigns.ad_mapping m \
         JOIN campaigns.platform_object o ON o.id = m.platform_object_id WHERE o.ad_account_id = $1",
    )
    .bind(account)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.into_iter().collect())
}

pub(crate) async fn set_mapping(
    tx: &mut Tx,
    object: Uuid,
    campaign: Uuid,
    how: &str,
    by: Option<Uuid>,
    now: Timestamp,
) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO campaigns.ad_mapping (id, platform_object_id, campaign_id, how, created_by, created_at, updated_at) \
         VALUES ($1,$2,$3,$4,$5,$6,$6) ON CONFLICT (platform_object_id) DO UPDATE SET \
         campaign_id = EXCLUDED.campaign_id, how = EXCLUDED.how, created_by = EXCLUDED.created_by, updated_at = EXCLUDED.updated_at",
    )
    .bind(Uuid::now_v7())
    .bind(object)
    .bind(campaign)
    .bind(how)
    .bind(by)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    sqlx::query("UPDATE campaigns.platform_object SET mapping_state = 'mapped', ignore_reason = NULL WHERE id = $1")
        .bind(object)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(crate) async fn clear_mapping(tx: &mut Tx, object: Uuid, state: &str) -> Result<(), Failure> {
    sqlx::query("DELETE FROM campaigns.ad_mapping WHERE platform_object_id = $1")
        .bind(object)
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE campaigns.platform_object SET mapping_state = $2 WHERE id = $1 AND mapping_state <> 'ignored'")
        .bind(object)
        .bind(state)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn stage_day(
    tx: &mut Tx,
    run: Uuid,
    object: Uuid,
    date: Date,
    amount_minor: i64,
    currency: &str,
    impressions: i64,
    clicks: i64,
    now: Timestamp,
) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO campaigns.ad_stage_day (import_run_id, platform_object_id, date, amount_minor, currency, \
         impressions, clicks, staged_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8) \
         ON CONFLICT (import_run_id, platform_object_id, date) DO UPDATE SET amount_minor = EXCLUDED.amount_minor, \
         currency = EXCLUDED.currency, impressions = EXCLUDED.impressions, clicks = EXCLUDED.clicks, staged_at = EXCLUDED.staged_at",
    )
    .bind(run)
    .bind(object)
    .bind(date)
    .bind(amount_minor)
    .bind(currency)
    .bind(impressions)
    .bind(clicks)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn staged_for_run(tx: &mut Tx, run: Uuid) -> Result<Vec<StageRow>, Failure> {
    Ok(sqlx::query_as(
        "SELECT platform_object_id, date, amount_minor, currency, impressions, clicks \
         FROM campaigns.ad_stage_day WHERE import_run_id = $1 ORDER BY platform_object_id, date",
    )
    .bind(run)
    .fetch_all(&mut **tx)
    .await?)
}

/// Ends every open run of an account as failed with `code` and drops their staged rows (the
/// account was switched off: nothing in flight may land later).
pub(crate) async fn cancel_open_runs(
    tx: &mut Tx,
    account: Uuid,
    code: &str,
    now: Timestamp,
) -> Result<(), Failure> {
    sqlx::query(
        "DELETE FROM campaigns.ad_stage_day WHERE import_run_id IN \
         (SELECT id FROM campaigns.import_run WHERE ad_account_id = $1 \
          AND status IN ('requested', 'running'))",
    )
    .bind(account)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE campaigns.import_run SET status = 'failed', error_code = $2, finished_at = $3, \
         started_at = coalesce(started_at, $3) WHERE ad_account_id = $1 \
         AND status IN ('requested', 'running')",
    )
    .bind(account)
    .bind(code)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn delete_stage(tx: &mut Tx, run: Uuid) -> Result<(), Failure> {
    sqlx::query("DELETE FROM campaigns.ad_stage_day WHERE import_run_id = $1")
        .bind(run)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(crate) async fn current_day(
    tx: &mut Tx,
    object: Uuid,
    date: Date,
) -> Result<Option<DayRow>, Failure> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {DAY_COLUMNS} FROM campaigns.ad_spend_day \
         WHERE platform_object_id = $1 AND date = $2 AND superseded_at IS NULL"
    )))
    .bind(object)
    .bind(date)
    .fetch_optional(&mut **tx)
    .await?)
}

/// The current days of the account's objects of the given kinds (`campaign`, `adset`) inside
/// `from..=to`.
pub(crate) async fn current_days_in(
    tx: &mut Tx,
    account: Uuid,
    from: Date,
    to: Date,
    kinds: &[String],
) -> Result<Vec<DayRow>, Failure> {
    Ok(sqlx::query_as(
        "SELECT d.id, d.platform_object_id, d.date, d.version, d.amount_minor, d.currency, d.impressions, \
         d.clicks, d.campaign_frozen, d.spend_entry_id FROM campaigns.ad_spend_day d \
         JOIN campaigns.platform_object o ON o.id = d.platform_object_id \
         WHERE o.ad_account_id = $1 AND d.superseded_at IS NULL AND d.date BETWEEN $2 AND $3 \
         AND o.kind = ANY($4) ORDER BY d.platform_object_id, d.date",
    )
    .bind(account)
    .bind(from)
    .bind(to)
    .bind(kinds)
    .fetch_all(&mut **tx)
    .await?)
}

/// Every current day of one object.
pub(crate) async fn current_days_of(tx: &mut Tx, object: Uuid) -> Result<Vec<DayRow>, Failure> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {DAY_COLUMNS} FROM campaigns.ad_spend_day \
         WHERE platform_object_id = $1 AND superseded_at IS NULL ORDER BY date"
    )))
    .bind(object)
    .fetch_all(&mut **tx)
    .await?)
}

/// Current days of the account on the given dates (for the remainders).
pub(crate) async fn current_days_on(
    tx: &mut Tx,
    account: Uuid,
    dates: &[Date],
) -> Result<Vec<(DayRow, String, Option<Uuid>)>, Failure> {
    let dates: Vec<String> = dates.iter().map(ToString::to_string).collect();
    use sqlx::Row;
    let rows = sqlx::query(
        "SELECT d.id, d.platform_object_id, d.date, d.version, d.amount_minor, d.currency, d.impressions, \
         d.clicks, d.campaign_frozen, d.spend_entry_id, o.kind AS object_kind, o.parent_id AS object_parent \
         FROM campaigns.ad_spend_day d JOIN campaigns.platform_object o ON o.id = d.platform_object_id \
         WHERE o.ad_account_id = $1 AND d.superseded_at IS NULL AND d.date = ANY($2::text[]::date[]) \
         ORDER BY d.platform_object_id, d.date",
    )
    .bind(account)
    .bind(&dates)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| {
            Ok((
                DayRow {
                    id: r.try_get("id")?,
                    platform_object_id: r.try_get("platform_object_id")?,
                    date: r.try_get("date")?,
                    version: r.try_get("version")?,
                    amount_minor: r.try_get("amount_minor")?,
                    currency: r.try_get("currency")?,
                    impressions: r.try_get("impressions")?,
                    clicks: r.try_get("clicks")?,
                    campaign_frozen: r.try_get("campaign_frozen")?,
                    spend_entry_id: r.try_get("spend_entry_id")?,
                },
                r.try_get("object_kind")?,
                r.try_get("object_parent")?,
            ))
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Failure::from)
}

/// Writes a day: version 1, or version n+1 superseding the current one.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn write_day_version(
    tx: &mut Tx,
    object: Uuid,
    date: Date,
    next_version: i64,
    amount_minor: i64,
    currency: &str,
    impressions: i64,
    clicks: i64,
    run: Uuid,
    frozen: bool,
    now: Timestamp,
) -> Result<(), Failure> {
    if next_version > 1 {
        sqlx::query(
            "UPDATE campaigns.ad_spend_day SET superseded_at = $3 \
             WHERE platform_object_id = $1 AND date = $2 AND superseded_at IS NULL",
        )
        .bind(object)
        .bind(date)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO campaigns.ad_spend_day (id, platform_object_id, date, version, amount_minor, currency, \
         impressions, clicks, import_run_id, campaign_frozen, spend_entry_id, created_at) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10, \
         (SELECT spend_entry_id FROM campaigns.ad_spend_day WHERE platform_object_id = $2 AND date = $3 \
          AND version = $4 - 1), $11)",
    )
    .bind(Uuid::now_v7())
    .bind(object)
    .bind(date)
    .bind(next_version)
    .bind(amount_minor)
    .bind(currency)
    .bind(impressions)
    .bind(clicks)
    .bind(run)
    .bind(frozen)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn set_day_entry(
    tx: &mut Tx,
    day: Uuid,
    entry: Option<Uuid>,
) -> Result<(), Failure> {
    sqlx::query("UPDATE campaigns.ad_spend_day SET spend_entry_id = $2 WHERE id = $1")
        .bind(day)
        .bind(entry)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// An imported entry, found by its day key.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct EntryRow {
    pub(crate) id: Uuid,
    pub(crate) campaign_id: Uuid,
    pub(crate) amount_minor: i64,
    pub(crate) currency: String,
    pub(crate) history: serde_json::Value,
    pub(crate) version: wrapt_core::Version,
}

pub(crate) fn day_key(object: Uuid, date: Date) -> String {
    format!("{object}:{date}")
}

pub(crate) async fn entry_by_key(tx: &mut Tx, key: &str) -> Result<Option<EntryRow>, Failure> {
    Ok(sqlx::query_as(
        "SELECT id, campaign_id, amount_minor, currency, history, version FROM campaigns.spend_entry \
         WHERE ad_spend_day_key = $1 FOR UPDATE",
    )
    .bind(key)
    .fetch_optional(&mut **tx)
    .await?)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_import_entry(
    tx: &mut Tx,
    id: Uuid,
    campaign: Uuid,
    date: Date,
    amount_minor: i64,
    currency: &str,
    channel: &str,
    run: Option<Uuid>,
    key: &str,
    now: Timestamp,
) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO campaigns.spend_entry (id, campaign_id, spent_on, amount_minor, currency, channel, source, \
         import_run, history, version, created_by, created_at, updated_at, ad_spend_day_key) \
         VALUES ($1,$2,$3,$4,$5,$6,'import',$7,'[]',1,$8,$9,$9,$10)",
    )
    .bind(id)
    .bind(campaign)
    .bind(date)
    .bind(amount_minor)
    .bind(currency)
    .bind(channel)
    .bind(run)
    .bind(wrapt_core::principal::SYSTEM_USER_ID.as_uuid())
    .bind(now)
    .bind(key)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn update_import_entry(
    tx: &mut Tx,
    id: Uuid,
    campaign: Uuid,
    amount_minor: i64,
    history: &serde_json::Value,
    version: wrapt_core::Version,
    run: Option<Uuid>,
    now: Timestamp,
) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE campaigns.spend_entry SET campaign_id = $2, amount_minor = $3, history = $4, version = $5, \
         import_run = coalesce($6, import_run), updated_at = $7 WHERE id = $1",
    )
    .bind(id)
    .bind(campaign)
    .bind(amount_minor)
    .bind(history)
    .bind(version)
    .bind(run)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn delete_entry(tx: &mut Tx, id: Uuid) -> Result<(), Failure> {
    sqlx::query("DELETE FROM campaigns.spend_entry WHERE id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The current reach window of an object, when it has the same range.
pub(crate) async fn current_reach(
    tx: &mut Tx,
    object: Uuid,
    from: Date,
    to: Date,
) -> Result<Option<(i64, i64, bool)>, Failure> {
    Ok(sqlx::query_as(
        "SELECT version, reach, approximate FROM campaigns.ad_reach_window \
         WHERE platform_object_id = $1 AND window_from = $2 AND window_to = $3 AND superseded_at IS NULL",
    )
    .bind(object)
    .bind(from)
    .bind(to)
    .fetch_optional(&mut **tx)
    .await?)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn write_reach(
    tx: &mut Tx,
    object: Uuid,
    from: Date,
    to: Date,
    version: i64,
    reach: i64,
    approximate: bool,
    run: Uuid,
    now: Timestamp,
) -> Result<(), Failure> {
    if version > 1 {
        sqlx::query(
            "UPDATE campaigns.ad_reach_window SET superseded_at = $4 WHERE platform_object_id = $1 \
             AND window_from = $2 AND window_to = $3 AND superseded_at IS NULL",
        )
        .bind(object)
        .bind(from)
        .bind(to)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO campaigns.ad_reach_window (id, platform_object_id, window_from, window_to, version, reach, \
         approximate, import_run_id, created_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
    )
    .bind(Uuid::now_v7())
    .bind(object)
    .bind(from)
    .bind(to)
    .bind(version)
    .bind(reach)
    .bind(approximate)
    .bind(run)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
