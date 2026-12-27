//! The configuration services (plan DT7c D17, D12a): seat settings, price and MRR overrides,
//! exclusions, saved segments and the methodology. Every write runs in one transaction with its
//! `revenue_dict` push (and the dirty flag the build tick reads, [`enqueue_push`]), its event and
//! its audit row. Rows are soft-deleted; `version` is the row's `ETag`.

use std::collections::BTreeMap;

use async_trait::async_trait;
use clickhouse::Row;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_authz::{Action, is_system};
use wrapt_core::principal::Role;
use wrapt_core::{Ctx, FieldError, Timestamp};
use wrapt_db::Tx;
use wrapt_events::audit::{self, AuditCategory, AuditDraft, AuditOutcome};
use wrapt_revenue_api::{
    ConfigQuery, CreateExclusion, CreateMrrOverride, CreatePriceOverride, CreateSegment, Exclusion,
    ExclusionList, ExclusionPatch, Methodology, MethodologyChange, MethodologyChangedV1,
    MrrOverride, MrrOverrideList, MrrOverridePatch, OverrideChange, OverrideChangedV1,
    OverrideCreatedV1, OverrideDeletedV1, OverrideKind, PriceOverride, PriceOverrideList,
    PriceOverridePatch, RecordMethodologyChange, RevenueConfig, RevenueError, SeatSettings,
    SeatSettingsPatch, Segment, SegmentFilter, SegmentList, SegmentPatch, SourceList,
};

use crate::access::Need;
use crate::dict::{DictTable, enqueue_push};
use crate::events::emit;
use crate::mapping::raw_client;
use crate::methodology::{vars, vars_hash};
use crate::project::{ChildTable, KeyScope, source_id_by_key};
use crate::service::{Service, SourceRow, source_summary, unavailable};

const KINDS: [&str; 4] = ["paid_seat", "free_seat", "metered", "other"];
const INTERVALS: [&str; 3] = ["month", "quarter", "year"];

fn invalid(pointer: &str, code: &str, message: &str) -> RevenueError {
    RevenueError::Invalid(vec![FieldError::new(pointer, code, message)])
}

/// A text of `min..=max` characters after trimming.
fn text(pointer: &str, value: &str, min: usize, max: usize) -> Result<String, RevenueError> {
    let value = value.trim();
    let n = value.chars().count();
    if n < min || n > max {
        return Err(invalid(
            pointer,
            "invalid_length",
            &format!("Must be {min} to {max} characters."),
        ));
    }
    Ok(value.to_owned())
}

fn check_version(current: i64, expected: Option<i64>) -> Result<(), RevenueError> {
    match expected {
        Some(version) if version != current => Err(RevenueError::VersionConflict),
        _ => Ok(()),
    }
}

fn user_of(cx: &Ctx) -> Option<Uuid> {
    if is_system(cx.principal()) {
        None
    } else {
        Some(cx.principal().user_id.as_uuid())
    }
}

fn is_unique(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(sqlx::error::DatabaseError::is_unique_violation)
}

/// One audit row for an admin write: ids, the source key and field names, never content.
async fn record(tx: &mut Tx, action: &str, details: Value) -> Result<(), RevenueError> {
    audit::record(
        tx,
        AuditDraft::new(AuditCategory::Security, action, AuditOutcome::Success).details(details),
    )
    .await
    .map_err(unavailable)?;
    Ok(())
}

/// A change of one field: `{from, to}` as text.
fn change(from: Option<String>, to: Option<String>) -> OverrideChange {
    OverrideChange { from, to }
}

#[derive(FromRow)]
struct Src {
    id: Uuid,
    currency: String,
    /// The warehouse identity: the ClickHouse `source_id` of the source's rows.
    warehouse_id: String,
}

/// The source named `key` in the project `scope` selects (the key is unique per project).
async fn source_row(tx: &mut Tx, key: &str, scope: &KeyScope) -> Result<Src, RevenueError> {
    let id = source_id_by_key(tx, key, scope).await?;
    sqlx::query_as("SELECT id, currency, warehouse_id FROM revenue.source WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?
        .ok_or(RevenueError::NotFound)
}

/// The id of the source a list is limited to, when one is named.
async fn source_filter(
    tx: &mut Tx,
    q: &ConfigQuery,
    scope: &KeyScope,
) -> Result<Option<Uuid>, RevenueError> {
    match q.source.as_deref() {
        Some(key) => Ok(Some(source_row(tx, key, scope).await?.id)),
        None => Ok(None),
    }
}

// ---- seat settings ----

#[derive(FromRow)]
struct SeatRow {
    source: String,
    seat_metadata_key: String,
    unlimited_free_threshold: i64,
    version: i64,
    updated_at: Timestamp,
}

impl SeatRow {
    fn into_dto(self) -> SeatSettings {
        SeatSettings {
            source: self.source,
            seat_metadata_key: self.seat_metadata_key,
            unlimited_free_threshold: self.unlimited_free_threshold,
            version: self.version,
            updated_at: self.updated_at,
        }
    }
}

macro_rules! seat_query {
    ($tail:literal) => {
        concat!(
            "SELECT s.key AS source, t.seat_metadata_key, t.unlimited_free_threshold, t.version, t.updated_at
             FROM revenue.seat_setting t JOIN revenue.source s ON s.id = t.source_id WHERE s.id = $1 ",
            $tail
        )
    };
}

// ---- price overrides ----

#[derive(FromRow)]
struct PriceRow {
    id: Uuid,
    source: String,
    source_id: Uuid,
    price_id: String,
    override_category: String,
    override_kind: String,
    override_unlimited: Option<bool>,
    version: i64,
    created_at: Timestamp,
    updated_at: Timestamp,
}

impl PriceRow {
    fn into_dto(self) -> PriceOverride {
        PriceOverride {
            id: self.id,
            source: self.source,
            price_id: self.price_id,
            override_category: self.override_category,
            override_kind: self.override_kind,
            override_unlimited: self.override_unlimited,
            version: self.version,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

macro_rules! price_query {
    ($tail:literal) => {
        concat!(
            "SELECT t.id, s.key AS source, t.source_id, t.price_id, t.override_category, t.override_kind,
                    t.override_unlimited, t.version, t.created_at, t.updated_at
             FROM revenue.price_override t JOIN revenue.source s ON s.id = t.source_id
             WHERE t.deleted_at IS NULL ",
            $tail
        )
    };
}

fn price_kind(pointer: &str, kind: &str) -> Result<(), RevenueError> {
    if kind.is_empty() || KINDS.contains(&kind) {
        Ok(())
    } else {
        Err(invalid(pointer, "unknown_kind", "Unknown line kind."))
    }
}

// ---- MRR overrides ----

#[derive(FromRow)]
struct MrrRow {
    id: Uuid,
    source: String,
    source_id: Uuid,
    stripe_subscription_id: String,
    stripe_customer_id: String,
    mrr_cents: i64,
    currency: String,
    effective_from: Timestamp,
    effective_to: Option<Timestamp>,
    reason: String,
    evidence: Option<String>,
    created_via: String,
    version: i64,
    created_at: Timestamp,
    updated_at: Timestamp,
}

impl MrrRow {
    fn into_dto(self) -> MrrOverride {
        MrrOverride {
            id: self.id,
            source: self.source,
            stripe_subscription_id: self.stripe_subscription_id,
            stripe_customer_id: self.stripe_customer_id,
            mrr_cents: self.mrr_cents,
            currency: self.currency,
            effective_from: self.effective_from,
            effective_to: self.effective_to,
            reason: self.reason,
            evidence: self.evidence,
            created_via: self.created_via,
            version: self.version,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

macro_rules! mrr_query {
    ($tail:literal) => {
        concat!(
            "SELECT t.id, s.key AS source, t.source_id, t.stripe_subscription_id, t.stripe_customer_id,
                    t.mrr_cents, t.currency, t.effective_from, t.effective_to, t.reason, t.evidence,
                    t.created_via, t.version, t.created_at, t.updated_at
             FROM revenue.mrr_override t JOIN revenue.source s ON s.id = t.source_id
             WHERE t.deleted_at IS NULL ",
            $tail
        )
    };
}

#[derive(Row, Deserialize)]
struct SubscriptionRow {
    customer_id: String,
    deleted: u8,
}

fn mrr_event(row: &MrrRow) -> OverrideCreatedV1 {
    OverrideCreatedV1 {
        kind: OverrideKind::Mrr,
        source_id: row.source_id,
        price_id: None,
        stripe_subscription_id: Some(row.stripe_subscription_id.clone()),
        stripe_customer_id: Some(row.stripe_customer_id.clone()),
        mrr_cents: Some(row.mrr_cents),
        currency: Some(row.currency.clone()),
        effective_from: Some(row.effective_from),
        effective_to: row.effective_to,
        override_category: None,
        override_kind: None,
        override_unlimited: None,
    }
}

// ---- exclusions ----

#[derive(FromRow)]
struct ExclusionRow {
    id: Uuid,
    source: String,
    source_id: Uuid,
    pattern: String,
    note: Option<String>,
    version: i64,
    created_at: Timestamp,
    updated_at: Timestamp,
}

impl ExclusionRow {
    fn into_dto(self) -> Exclusion {
        Exclusion {
            id: self.id,
            source: self.source,
            pattern: self.pattern,
            note: self.note,
            version: self.version,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

macro_rules! exclusion_query {
    ($tail:literal) => {
        concat!(
            "SELECT t.id, s.key AS source, t.source_id, t.pattern, t.note, t.version, t.created_at, t.updated_at
             FROM revenue.exclusion t JOIN revenue.source s ON s.id = t.source_id
             WHERE t.deleted_at IS NULL ",
            $tail
        )
    };
}

// ---- segments ----

#[derive(FromRow)]
struct SegmentRow {
    id: Uuid,
    name: String,
    filter: Value,
    owner_id: Uuid,
    version: i64,
    created_at: Timestamp,
    updated_at: Timestamp,
}

impl SegmentRow {
    fn into_dto(self, me: Option<Uuid>) -> Segment {
        Segment {
            id: self.id,
            name: self.name,
            filter: serde_json::from_value(self.filter).unwrap_or_default(),
            mine: me == Some(self.owner_id),
            version: self.version,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

macro_rules! segment_query {
    ($tail:literal) => {
        concat!(
            "SELECT id, name, filter, owner_id, version, created_at, updated_at
             FROM revenue.segment WHERE deleted_at IS NULL ",
            $tail
        )
    };
}

/// The loaded segment of `id`, locked.
async fn segment_row(tx: &mut Tx, id: Uuid) -> Result<SegmentRow, RevenueError> {
    sqlx::query_as(segment_query!("AND id = $1 FOR UPDATE"))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?
        .ok_or(RevenueError::NotFound)
}

fn check_filter(filter: &SegmentFilter) -> Result<(), RevenueError> {
    let mut errors = Vec::new();
    if let Some(interval) = filter.interval.as_deref()
        && !INTERVALS.contains(&interval)
    {
        errors.push(FieldError::new(
            "/filter/interval",
            "unknown_interval",
            "Use month, quarter or year.",
        ));
    }
    if let Some(cohort) = filter.cohort.as_deref()
        && cohort.parse::<jiff::civil::Date>().is_err()
    {
        errors.push(FieldError::new(
            "/filter/cohort",
            "invalid_date",
            "Use a day, YYYY-MM-DD.",
        ));
    }
    for (pointer, value) in [
        ("/filter/seats_min", filter.seats_min),
        ("/filter/seats_max", filter.seats_max),
        ("/filter/mrr_min", filter.mrr_min),
        ("/filter/mrr_max", filter.mrr_max),
    ] {
        if value.is_some_and(|v| v < 0) {
            errors.push(FieldError::new(pointer, "negative", "Must be at least 0."));
        }
    }
    for (pointer, min, max) in [
        ("/filter/seats_max", filter.seats_min, filter.seats_max),
        ("/filter/mrr_max", filter.mrr_min, filter.mrr_max),
    ] {
        if let (Some(min), Some(max)) = (min, max)
            && min > max
        {
            errors.push(FieldError::new(
                pointer,
                "below_minimum",
                "Must not be below the minimum.",
            ));
        }
    }
    if filter
        .plan
        .as_ref()
        .is_some_and(|p| p.chars().count() > 200)
    {
        errors.push(FieldError::new(
            "/filter/plan",
            "invalid_length",
            "At most 200 characters.",
        ));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(RevenueError::Invalid(errors))
    }
}

impl Service {
    /// The segment of a `segment=<id>` read parameter (`NotFound` for an unknown or malformed
    /// id).
    pub(crate) async fn segment_filter(
        &self,
        cx: &Ctx,
        id: &str,
    ) -> Result<SegmentFilter, RevenueError> {
        let id: Uuid = id.parse().map_err(|_| RevenueError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let filter: Option<Value> = sqlx::query_scalar(
            "SELECT filter FROM revenue.segment WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let _ = tx.rollback().await;
        let filter: SegmentFilter =
            serde_json::from_value(filter.ok_or(RevenueError::NotFound)?).unwrap_or_default();
        self.segment_allowed(cx, &filter).await?;
        Ok(filter)
    }

    /// Takes the transaction-scoped lock that orders writers of one subscription's overrides.
    async fn lock_subscription(
        tx: &mut Tx,
        source_id: Uuid,
        subscription: &str,
    ) -> Result<(), RevenueError> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("revenue.mrr_override:{source_id}:{subscription}"))
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    /// `OverlappingOverride` when a live override of the subscription (other than `except`)
    /// covers part of `[from, to)`.
    async fn check_no_overlap(
        tx: &mut Tx,
        source_id: Uuid,
        subscription: &str,
        from: Timestamp,
        to: Option<Timestamp>,
        except: Option<Uuid>,
    ) -> Result<(), RevenueError> {
        let clash: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM revenue.mrr_override
                WHERE source_id = $1 AND stripe_subscription_id = $2 AND deleted_at IS NULL
                  AND ($5::uuid IS NULL OR id <> $5)
                  AND effective_from < COALESCE($4::timestamptz, 'infinity'::timestamptz)
                  AND (effective_to IS NULL OR effective_to > $3))",
        )
        .bind(source_id)
        .bind(subscription)
        .bind(from)
        .bind(to)
        .bind(except)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        if clash {
            Err(RevenueError::OverlappingOverride)
        } else {
            Ok(())
        }
    }

    /// The customer of a subscription Stripe reported for the source, from `revenue_raw`.
    async fn subscription_customer(
        &self,
        warehouse_id: &str,
        subscription: &str,
    ) -> Result<String, RevenueError> {
        let client = raw_client(&self.deps).ok_or_else(|| unavailable("no analytics store"))?;
        let latest: Option<SubscriptionRow> = client
            .query(
                "SELECT customer_id, deleted FROM stripe_subscriptions
                 WHERE source_id = ? AND id = ? ORDER BY _fetched_at DESC LIMIT 1",
            )
            .bind(warehouse_id)
            .bind(subscription)
            .fetch_optional()
            .await
            .map_err(unavailable)?;
        match latest {
            Some(row) if row.deleted == 0 && !row.customer_id.is_empty() => Ok(row.customer_id),
            _ => Err(invalid(
                "/stripe_subscription_id",
                "unknown_subscription",
                "Stripe has not reported this subscription for the source.",
            )),
        }
    }
}

impl Service {
    /// Creates an MRR override recording how it came about (`api`, or `proposal` when a person
    /// approved an agent's proposal).
    pub(crate) async fn create_mrr_override_via(
        &self,
        cx: &Ctx,
        input: CreateMrrOverride,
        via: &str,
        dry_run: bool,
    ) -> Result<Option<MrrOverride>, RevenueError> {
        self.admin_people_only(cx)?;
        self.authorize_source_key(cx, Action::Write, &input.source)
            .await?;
        let subscription = text(
            "/stripe_subscription_id",
            &input.stripe_subscription_id,
            1,
            200,
        )?;
        let reason = text("/reason", &input.reason, 1, 500)?;
        let evidence = input
            .evidence
            .as_deref()
            .map(|e| text("/evidence", e, 0, 2000))
            .transpose()?
            .filter(|e| !e.is_empty());
        let mut errors = Vec::new();
        if input.mrr_cents < 0 {
            errors.push(FieldError::new(
                "/mrr_cents",
                "negative",
                "Must be at least 0.",
            ));
        }
        if input
            .effective_to
            .is_some_and(|to| to <= input.effective_from)
        {
            errors.push(FieldError::new(
                "/effective_to",
                "before_start",
                "Must be after effective_from.",
            ));
        }
        if input
            .currency
            .as_ref()
            .is_some_and(|c| c.trim().chars().count() != 3)
        {
            errors.push(FieldError::new(
                "/currency",
                "invalid_currency",
                "Use a three-letter currency code.",
            ));
        }
        if !errors.is_empty() {
            return Err(RevenueError::Invalid(errors));
        }
        // The source and the subscription are read before the transaction that locks.
        let mut tx = self.begin(cx).await?;
        let source = source_row(&mut tx, &input.source, &KeyScope::visible(cx)).await?;
        let _ = tx.rollback().await;
        let customer = self
            .subscription_customer(&source.warehouse_id, &subscription)
            .await?;
        let currency = input.currency.as_deref().map_or_else(
            || source.currency.clone(),
            |c| c.trim().to_ascii_lowercase(),
        );
        let mut tx = self.begin_w(cx).await?;
        Self::lock_subscription(&mut tx, source.id, &subscription).await?;
        Self::check_no_overlap(
            &mut tx,
            source.id,
            &subscription,
            input.effective_from,
            input.effective_to,
            None,
        )
        .await?;
        if dry_run {
            return Ok(None);
        }
        let id = Uuid::now_v7();
        let now = self.deps.clock.now();
        sqlx::query(
            "INSERT INTO revenue.mrr_override
                (id, source_id, stripe_subscription_id, stripe_customer_id, mrr_cents, currency,
                 effective_from, effective_to, reason, evidence, created_at, updated_at, created_by,
                 created_via)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $11, $12, $13)",
        )
        .bind(id)
        .bind(source.id)
        .bind(&subscription)
        .bind(&customer)
        .bind(input.mrr_cents)
        .bind(&currency)
        .bind(input.effective_from)
        .bind(input.effective_to)
        .bind(&reason)
        .bind(evidence.as_deref())
        .bind(now)
        .bind(user_of(cx))
        .bind(via)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        let row: MrrRow = sqlx::query_as(mrr_query!("AND t.id = $1"))
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
        enqueue_push(&self.deps, &mut tx, DictTable::MrrOverrides).await?;
        emit(
            &self.deps.events,
            &mut tx,
            "revenue.override.created",
            "override",
            &id.to_string(),
            id,
            &mrr_event(&row),
        )
        .await?;
        record(
            &mut tx,
            "revenue.mrr_override.created",
            json!({"id": id, "source": input.source}),
        )
        .await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(Some(row.into_dto()))
    }

    /// An MRR override approved from a proposal, written with its marker; an override already
    /// written for the marker is returned instead (the apply may run twice).
    pub(crate) async fn create_mrr_override_proposed(
        &self,
        cx: &Ctx,
        input: CreateMrrOverride,
        marker: &str,
    ) -> Result<MrrOverride, RevenueError> {
        self.admin_people_only(cx)?;
        if let Some(done) = self.override_of_marker(marker).await? {
            return Ok(done);
        }
        self.create_mrr_override_via(cx, input, "proposal", false)
            .await?
            .ok_or(RevenueError::Unavailable)
    }

    /// Checks everything the create would check, writing nothing.
    pub(crate) async fn preflight_mrr_override(
        &self,
        cx: &Ctx,
        input: CreateMrrOverride,
    ) -> Result<(), RevenueError> {
        self.admin_people_only(cx)?;
        self.create_mrr_override_via(cx, input, "proposal", true)
            .await
            .map(|_| ())
    }

    /// The name to show for the customer of a subscription (its Stripe name or email domain), or
    /// the subscription id when Stripe has not reported it.
    pub(crate) async fn subscription_customer_name(
        &self,
        cx: &Ctx,
        source: &str,
        subscription: &str,
    ) -> String {
        let Ok(found) = self.source_for(cx, source, &KeyScope::visible(cx)).await else {
            return subscription.to_owned();
        };
        let warehouse_id = &found.link.warehouse_id;
        match self.subscription_customer(warehouse_id, subscription).await {
            Ok(customer) => self
                .display_name(warehouse_id, &customer)
                .await
                .unwrap_or(customer),
            Err(_) => subscription.to_owned(),
        }
    }

    /// The live override a proposal's marker is in the evidence of.
    pub(crate) async fn override_of_marker(
        &self,
        marker: &str,
    ) -> Result<Option<MrrOverride>, RevenueError> {
        let mut tx = self
            .begin(&Ctx::system("revenue.proposal", self.deps.clock.clone()))
            .await?;
        let row: Option<MrrRow> = sqlx::query_as(mrr_query!(
            "AND t.created_via = 'proposal' AND right(t.evidence, length($1)) = $1"
        ))
        .bind(marker)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let _ = tx.rollback().await;
        Ok(row.map(MrrRow::into_dto))
    }
}

impl Service {
    /// The seat settings of a source; `project` names the project of the key (the `project` query
    /// parameter; see [`KeyScope`] for what none means).
    ///
    /// # Errors
    /// `NotFound` for an unknown or hidden source, `SourceKeyAmbiguous`, or a store failure.
    pub async fn seat_settings_in_project(
        &self,
        cx: &Ctx,
        source: &str,
        project: Option<&str>,
    ) -> Result<SeatSettings, RevenueError> {
        self.check(cx, Need::Read)?;
        let scope = self.key_scope(cx, project).await?;
        self.check_source_visible_in(cx, source, &scope).await?;
        let mut tx = self.begin(cx).await?;
        let id = source_id_by_key(&mut tx, source, &scope).await?;
        let row: Option<SeatRow> = sqlx::query_as(seat_query!(""))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?;
        let _ = tx.rollback().await;
        row.map(SeatRow::into_dto).ok_or(RevenueError::NotFound)
    }

    /// Changes the seat settings by merge patch; `project` as for
    /// [`Self::seat_settings_in_project`].
    ///
    /// # Errors
    /// As [`Self::seat_settings_in_project`], and the version and validation errors of the patch.
    pub async fn patch_seat_settings_in_project(
        &self,
        cx: &Ctx,
        source: &str,
        project: Option<&str>,
        patch: SeatSettingsPatch,
        expected: Option<i64>,
    ) -> Result<SeatSettings, RevenueError> {
        self.admin_people_only(cx)?;
        let scope = self.key_scope(cx, project).await?;
        self.authorize_source_key_in(cx, Action::Write, source, &scope)
            .await?;
        let Some(expected) = expected else {
            return Err(RevenueError::PreconditionRequired);
        };
        let key = patch
            .seat_metadata_key
            .as_deref()
            .map(|k| text("/seat_metadata_key", k, 1, 100))
            .transpose()?;
        if patch.unlimited_free_threshold.is_some_and(|n| n < 0) {
            return Err(invalid(
                "/unlimited_free_threshold",
                "negative",
                "Must be at least 0.",
            ));
        }
        let mut tx = self.begin_w(cx).await?;
        let source_id = source_id_by_key(&mut tx, source, &scope).await?;
        let current: SeatRow = sqlx::query_as(seat_query!("FOR UPDATE OF t"))
            .bind(source_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?
            .ok_or(RevenueError::NotFound)?;
        check_version(current.version, Some(expected))?;
        let new_key = key.unwrap_or_else(|| current.seat_metadata_key.clone());
        let new_threshold = patch
            .unlimited_free_threshold
            .unwrap_or(current.unlimited_free_threshold);
        if new_key == current.seat_metadata_key && new_threshold == current.unlimited_free_threshold
        {
            let _ = tx.rollback().await;
            return Ok(current.into_dto());
        }
        let row: SeatRow = sqlx::query_as(
            "WITH u AS (
                UPDATE revenue.seat_setting t
                SET seat_metadata_key = $2, unlimited_free_threshold = $3, version = t.version + 1,
                    updated_at = $4, updated_by = $5
                FROM revenue.source s WHERE s.id = t.source_id AND s.id = $1
                RETURNING s.key AS source, t.seat_metadata_key, t.unlimited_free_threshold, t.version, t.updated_at)
             SELECT * FROM u",
        )
        .bind(source_id)
        .bind(&new_key)
        .bind(new_threshold)
        .bind(self.deps.clock.now())
        .bind(user_of(cx))
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        enqueue_push(&self.deps, &mut tx, DictTable::SeatSettings).await?;
        let mut fields = Vec::new();
        if new_key != current.seat_metadata_key {
            fields.push("seat_metadata_key");
        }
        if new_threshold != current.unlimited_free_threshold {
            fields.push("unlimited_free_threshold");
        }
        record(
            &mut tx,
            "revenue.seat_settings.updated",
            json!({"source": source, "fields": fields}),
        )
        .await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(row.into_dto())
    }
}

#[async_trait]
impl RevenueConfig for Service {
    async fn list_sources(
        &self,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<SourceList, RevenueError> {
        self.check(cx, Need::Admin)?;
        let term = self.list_term(cx, project).await?;
        let mut tx = self.begin(cx).await?;
        let rows: Vec<SourceRow> = sqlx::query_as(source_summary!("ORDER BY key"))
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
        let _ = tx.rollback().await;
        // ADR-0112: the sources of the projects the caller reaches (all, while isolation is off).
        let mut items = rows
            .into_iter()
            .filter(|s| term.allows(s.project_id))
            .map(SourceRow::into_summary)
            .collect::<Result<Vec<_>, _>>()?;
        self.attach_projects(cx, &mut items).await?;
        Ok(SourceList { items })
    }

    async fn seat_settings(&self, cx: &Ctx, source: &str) -> Result<SeatSettings, RevenueError> {
        self.seat_settings_in_project(cx, source, None).await
    }

    async fn patch_seat_settings(
        &self,
        cx: &Ctx,
        source: &str,
        patch: SeatSettingsPatch,
        expected: Option<i64>,
    ) -> Result<SeatSettings, RevenueError> {
        self.patch_seat_settings_in_project(cx, source, None, patch, expected)
            .await
    }

    async fn list_price_overrides(
        &self,
        cx: &Ctx,
        q: &ConfigQuery,
    ) -> Result<PriceOverrideList, RevenueError> {
        self.check(cx, Need::Read)?;
        let scope = self.key_scope(cx, q.project.as_deref()).await?;
        let allowed = self
            .allowed_source_ids(cx, q.source.as_deref(), q.project.as_deref(), &scope)
            .await?;
        let mut tx = self.begin(cx).await?;
        let source = source_filter(&mut tx, q, &scope).await?;
        let rows: Vec<PriceRow> = sqlx::query_as(price_query!(
            "AND ($1::uuid IS NULL OR t.source_id = $1) ORDER BY s.key, t.price_id"
        ))
        .bind(source)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let _ = tx.rollback().await;
        Ok(PriceOverrideList {
            items: rows
                .into_iter()
                .filter(|r| allowed.as_ref().is_none_or(|k| k.contains(&r.source_id)))
                .map(PriceRow::into_dto)
                .collect(),
        })
    }

    async fn price_override(&self, cx: &Ctx, id: Uuid) -> Result<PriceOverride, RevenueError> {
        self.check(cx, Need::Read)?;
        self.authorize_child(cx, Action::Read, ChildTable::PriceOverride, id)
            .await?;
        let mut tx = self.begin(cx).await?;
        let row: Option<PriceRow> = sqlx::query_as(price_query!("AND t.id = $1"))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?;
        let _ = tx.rollback().await;
        row.map(PriceRow::into_dto).ok_or(RevenueError::NotFound)
    }

    async fn create_price_override(
        &self,
        cx: &Ctx,
        input: CreatePriceOverride,
    ) -> Result<PriceOverride, RevenueError> {
        self.admin_people_only(cx)?;
        self.authorize_source_key(cx, Action::Write, &input.source)
            .await?;
        let price_id = text("/price_id", &input.price_id, 1, 200)?;
        let category = text(
            "/override_category",
            input.override_category.as_deref().unwrap_or_default(),
            0,
            100,
        )?;
        let kind = input.override_kind.clone().unwrap_or_default();
        price_kind("/override_kind", &kind)?;
        let mut tx = self.begin_w(cx).await?;
        let source = source_row(&mut tx, &input.source, &KeyScope::visible(cx)).await?;
        let id = Uuid::now_v7();
        let now = self.deps.clock.now();
        let inserted = sqlx::query(
            "INSERT INTO revenue.price_override
                (id, source_id, price_id, override_category, override_kind, override_unlimited,
                 created_at, updated_at, created_by, updated_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $7, $8, $8)",
        )
        .bind(id)
        .bind(source.id)
        .bind(&price_id)
        .bind(&category)
        .bind(&kind)
        .bind(input.override_unlimited)
        .bind(now)
        .bind(user_of(cx))
        .execute(&mut *tx)
        .await;
        match inserted {
            Ok(_) => {}
            Err(e) if is_unique(&e) => return Err(RevenueError::OverlappingOverride),
            Err(e) => return Err(unavailable(e)),
        }
        enqueue_push(&self.deps, &mut tx, DictTable::PriceOverrides).await?;
        emit(
            &self.deps.events,
            &mut tx,
            "revenue.override.created",
            "override",
            &id.to_string(),
            id,
            &OverrideCreatedV1 {
                kind: OverrideKind::Price,
                source_id: source.id,
                price_id: Some(price_id),
                stripe_subscription_id: None,
                stripe_customer_id: None,
                mrr_cents: None,
                currency: None,
                effective_from: None,
                effective_to: None,
                override_category: Some(category),
                override_kind: Some(kind),
                override_unlimited: input.override_unlimited,
            },
        )
        .await?;
        record(
            &mut tx,
            "revenue.price_override.created",
            json!({"id": id, "source": input.source}),
        )
        .await?;
        let row: PriceRow = sqlx::query_as(price_query!("AND t.id = $1"))
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(row.into_dto())
    }

    async fn patch_price_override(
        &self,
        cx: &Ctx,
        id: Uuid,
        patch: PriceOverridePatch,
        expected: Option<i64>,
    ) -> Result<PriceOverride, RevenueError> {
        self.admin_people_only(cx)?;
        self.authorize_child(cx, Action::Write, ChildTable::PriceOverride, id)
            .await?;
        let mut tx = self.begin_w(cx).await?;
        let current: PriceRow = sqlx::query_as(price_query!("AND t.id = $1 FOR UPDATE OF t"))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?
            .ok_or(RevenueError::NotFound)?;
        check_version(current.version, expected)?;
        let category = match &patch.override_category {
            Some(value) => text(
                "/override_category",
                value.as_deref().unwrap_or_default(),
                0,
                100,
            )?,
            None => current.override_category.clone(),
        };
        let kind = match &patch.override_kind {
            Some(value) => value.clone().unwrap_or_default(),
            None => current.override_kind.clone(),
        };
        price_kind("/override_kind", &kind)?;
        let unlimited = match patch.override_unlimited {
            Some(value) => value,
            None => current.override_unlimited,
        };
        let mut changes = BTreeMap::new();
        if category != current.override_category {
            changes.insert(
                "override_category".to_owned(),
                change(
                    Some(current.override_category.clone()),
                    Some(category.clone()),
                ),
            );
        }
        if kind != current.override_kind {
            changes.insert(
                "override_kind".to_owned(),
                change(Some(current.override_kind.clone()), Some(kind.clone())),
            );
        }
        if unlimited != current.override_unlimited {
            changes.insert(
                "override_unlimited".to_owned(),
                change(
                    current.override_unlimited.map(|b| b.to_string()),
                    unlimited.map(|b| b.to_string()),
                ),
            );
        }
        if changes.is_empty() {
            let _ = tx.rollback().await;
            return Ok(current.into_dto());
        }
        sqlx::query(
            "UPDATE revenue.price_override
             SET override_category = $2, override_kind = $3, override_unlimited = $4,
                 version = version + 1, updated_at = $5, updated_by = $6
             WHERE id = $1",
        )
        .bind(id)
        .bind(&category)
        .bind(&kind)
        .bind(unlimited)
        .bind(self.deps.clock.now())
        .bind(user_of(cx))
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        enqueue_push(&self.deps, &mut tx, DictTable::PriceOverrides).await?;
        let fields: Vec<&String> = changes.keys().collect();
        let audit_fields = json!({"id": id, "source": current.source, "fields": fields});
        emit(
            &self.deps.events,
            &mut tx,
            "revenue.override.changed",
            "override",
            &id.to_string(),
            id,
            &OverrideChangedV1 {
                kind: OverrideKind::Price,
                source_id: current.source_id,
                price_id: Some(current.price_id.clone()),
                stripe_subscription_id: None,
                changes,
            },
        )
        .await?;
        record(&mut tx, "revenue.price_override.updated", audit_fields).await?;
        let row: PriceRow = sqlx::query_as(price_query!("AND t.id = $1"))
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(row.into_dto())
    }

    async fn delete_price_override(
        &self,
        cx: &Ctx,
        id: Uuid,
        expected: Option<i64>,
    ) -> Result<(), RevenueError> {
        self.admin_people_only(cx)?;
        self.authorize_child(cx, Action::Write, ChildTable::PriceOverride, id)
            .await?;
        let mut tx = self.begin_w(cx).await?;
        let current: PriceRow = sqlx::query_as(price_query!("AND t.id = $1 FOR UPDATE OF t"))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?
            .ok_or(RevenueError::NotFound)?;
        check_version(current.version, expected)?;
        sqlx::query(
            "UPDATE revenue.price_override SET deleted_at = $2, updated_at = $2, updated_by = $3,
                    version = version + 1 WHERE id = $1",
        )
        .bind(id)
        .bind(self.deps.clock.now())
        .bind(user_of(cx))
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        enqueue_push(&self.deps, &mut tx, DictTable::PriceOverrides).await?;
        emit(
            &self.deps.events,
            &mut tx,
            "revenue.override.deleted",
            "override",
            &id.to_string(),
            id,
            &OverrideDeletedV1 {
                kind: OverrideKind::Price,
                source_id: current.source_id,
                price_id: Some(current.price_id),
                stripe_subscription_id: None,
            },
        )
        .await?;
        record(
            &mut tx,
            "revenue.price_override.deleted",
            json!({"id": id, "source": current.source}),
        )
        .await?;
        tx.commit().await.map_err(unavailable)
    }

    async fn list_mrr_overrides(
        &self,
        cx: &Ctx,
        q: &ConfigQuery,
    ) -> Result<MrrOverrideList, RevenueError> {
        self.check(cx, Need::Read)?;
        let scope = self.key_scope(cx, q.project.as_deref()).await?;
        let allowed = self
            .allowed_source_ids(cx, q.source.as_deref(), q.project.as_deref(), &scope)
            .await?;
        let mut tx = self.begin(cx).await?;
        let source = source_filter(&mut tx, q, &scope).await?;
        let rows: Vec<MrrRow> = sqlx::query_as(mrr_query!(
            "AND ($1::uuid IS NULL OR t.source_id = $1)
             AND ($2::text IS NULL OR t.stripe_subscription_id = $2)
             ORDER BY s.key, t.stripe_subscription_id, t.effective_from"
        ))
        .bind(source)
        .bind(q.subscription.as_deref())
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let _ = tx.rollback().await;
        Ok(MrrOverrideList {
            items: rows
                .into_iter()
                .filter(|r| allowed.as_ref().is_none_or(|k| k.contains(&r.source_id)))
                .map(MrrRow::into_dto)
                .collect(),
        })
    }

    async fn mrr_override(&self, cx: &Ctx, id: Uuid) -> Result<MrrOverride, RevenueError> {
        self.check(cx, Need::Read)?;
        self.authorize_child(cx, Action::Read, ChildTable::MrrOverride, id)
            .await?;
        let mut tx = self.begin(cx).await?;
        let row: Option<MrrRow> = sqlx::query_as(mrr_query!("AND t.id = $1"))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?;
        let _ = tx.rollback().await;
        row.map(MrrRow::into_dto).ok_or(RevenueError::NotFound)
    }

    async fn create_mrr_override(
        &self,
        cx: &Ctx,
        input: CreateMrrOverride,
    ) -> Result<MrrOverride, RevenueError> {
        self.create_mrr_override_via(cx, input, "api", false)
            .await?
            .ok_or(RevenueError::Unavailable)
    }

    async fn patch_mrr_override(
        &self,
        cx: &Ctx,
        id: Uuid,
        patch: MrrOverridePatch,
        expected: Option<i64>,
    ) -> Result<MrrOverride, RevenueError> {
        self.admin_people_only(cx)?;
        self.authorize_child(cx, Action::Write, ChildTable::MrrOverride, id)
            .await?;
        let mut tx = self.begin_w(cx).await?;
        // The subscription is fixed, so the lock can be taken before the row is locked.
        let head: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT source_id, stripe_subscription_id FROM revenue.mrr_override
             WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let (source_id, subscription) = head.ok_or(RevenueError::NotFound)?;
        Self::lock_subscription(&mut tx, source_id, &subscription).await?;
        let current: MrrRow = sqlx::query_as(mrr_query!("AND t.id = $1 FOR UPDATE OF t"))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?
            .ok_or(RevenueError::NotFound)?;
        check_version(current.version, expected)?;
        let mrr_cents = patch.mrr_cents.unwrap_or(current.mrr_cents);
        let from = patch.effective_from.unwrap_or(current.effective_from);
        let to = match patch.effective_to {
            Some(value) => value,
            None => current.effective_to,
        };
        let reason = match &patch.reason {
            Some(r) => text("/reason", r, 1, 500)?,
            None => current.reason.clone(),
        };
        let evidence = match &patch.evidence {
            Some(value) => value
                .as_deref()
                .map(|e| text("/evidence", e, 0, 2000))
                .transpose()?
                .filter(|e| !e.is_empty()),
            None => current.evidence.clone(),
        };
        let mut errors = Vec::new();
        if mrr_cents < 0 {
            errors.push(FieldError::new(
                "/mrr_cents",
                "negative",
                "Must be at least 0.",
            ));
        }
        if to.is_some_and(|to| to <= from) {
            errors.push(FieldError::new(
                "/effective_to",
                "before_start",
                "Must be after effective_from.",
            ));
        }
        if !errors.is_empty() {
            return Err(RevenueError::Invalid(errors));
        }
        let mut changes = BTreeMap::new();
        let shown = |t: Option<Timestamp>| t.map(|t| t.to_string());
        if mrr_cents != current.mrr_cents {
            changes.insert(
                "mrr_cents".to_owned(),
                change(
                    Some(current.mrr_cents.to_string()),
                    Some(mrr_cents.to_string()),
                ),
            );
        }
        if from != current.effective_from {
            changes.insert(
                "effective_from".to_owned(),
                change(shown(Some(current.effective_from)), shown(Some(from))),
            );
        }
        if to != current.effective_to {
            changes.insert(
                "effective_to".to_owned(),
                change(shown(current.effective_to), shown(to)),
            );
        }
        if reason != current.reason {
            changes.insert("reason".to_owned(), change(None, None));
        }
        let evidence_changed = evidence != current.evidence;
        if changes.is_empty() && !evidence_changed {
            let _ = tx.rollback().await;
            return Ok(current.into_dto());
        }
        if from != current.effective_from || to != current.effective_to {
            Self::check_no_overlap(&mut tx, source_id, &subscription, from, to, Some(id)).await?;
        }
        sqlx::query(
            "UPDATE revenue.mrr_override
             SET mrr_cents = $2, effective_from = $3, effective_to = $4, reason = $5, evidence = $6,
                 version = version + 1, updated_at = $7
             WHERE id = $1",
        )
        .bind(id)
        .bind(mrr_cents)
        .bind(from)
        .bind(to)
        .bind(&reason)
        .bind(evidence.as_deref())
        .bind(self.deps.clock.now())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        enqueue_push(&self.deps, &mut tx, DictTable::MrrOverrides).await?;
        let mut fields: Vec<String> = changes.keys().cloned().collect();
        if evidence_changed {
            fields.push("evidence".to_owned());
        }
        emit(
            &self.deps.events,
            &mut tx,
            "revenue.override.changed",
            "override",
            &id.to_string(),
            id,
            &OverrideChangedV1 {
                kind: OverrideKind::Mrr,
                source_id,
                price_id: None,
                stripe_subscription_id: Some(subscription),
                changes,
            },
        )
        .await?;
        record(
            &mut tx,
            "revenue.mrr_override.updated",
            json!({"id": id, "source": current.source, "fields": fields}),
        )
        .await?;
        let row: MrrRow = sqlx::query_as(mrr_query!("AND t.id = $1"))
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(row.into_dto())
    }

    async fn delete_mrr_override(
        &self,
        cx: &Ctx,
        id: Uuid,
        expected: Option<i64>,
    ) -> Result<(), RevenueError> {
        self.admin_people_only(cx)?;
        self.authorize_child(cx, Action::Write, ChildTable::MrrOverride, id)
            .await?;
        let mut tx = self.begin_w(cx).await?;
        let current: MrrRow = sqlx::query_as(mrr_query!("AND t.id = $1 FOR UPDATE OF t"))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?
            .ok_or(RevenueError::NotFound)?;
        check_version(current.version, expected)?;
        sqlx::query(
            "UPDATE revenue.mrr_override SET deleted_at = $2, updated_at = $2, version = version + 1
             WHERE id = $1",
        )
        .bind(id)
        .bind(self.deps.clock.now())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        enqueue_push(&self.deps, &mut tx, DictTable::MrrOverrides).await?;
        emit(
            &self.deps.events,
            &mut tx,
            "revenue.override.deleted",
            "override",
            &id.to_string(),
            id,
            &OverrideDeletedV1 {
                kind: OverrideKind::Mrr,
                source_id: current.source_id,
                price_id: None,
                stripe_subscription_id: Some(current.stripe_subscription_id),
            },
        )
        .await?;
        record(
            &mut tx,
            "revenue.mrr_override.deleted",
            json!({"id": id, "source": current.source}),
        )
        .await?;
        tx.commit().await.map_err(unavailable)
    }

    async fn list_exclusions(
        &self,
        cx: &Ctx,
        q: &ConfigQuery,
    ) -> Result<ExclusionList, RevenueError> {
        self.check(cx, Need::Read)?;
        let scope = self.key_scope(cx, q.project.as_deref()).await?;
        let allowed = self
            .allowed_source_ids(cx, q.source.as_deref(), q.project.as_deref(), &scope)
            .await?;
        let mut tx = self.begin(cx).await?;
        let source = source_filter(&mut tx, q, &scope).await?;
        let rows: Vec<ExclusionRow> = sqlx::query_as(exclusion_query!(
            "AND ($1::uuid IS NULL OR t.source_id = $1) ORDER BY s.key, t.pattern"
        ))
        .bind(source)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let _ = tx.rollback().await;
        Ok(ExclusionList {
            items: rows
                .into_iter()
                .filter(|r| allowed.as_ref().is_none_or(|k| k.contains(&r.source_id)))
                .map(ExclusionRow::into_dto)
                .collect(),
        })
    }

    async fn create_exclusion(
        &self,
        cx: &Ctx,
        input: CreateExclusion,
    ) -> Result<Exclusion, RevenueError> {
        self.admin_people_only(cx)?;
        self.authorize_source_key(cx, Action::Write, &input.source)
            .await?;
        let pattern = text("/pattern", &input.pattern, 1, 200)?;
        let note = input
            .note
            .as_deref()
            .map(|n| text("/note", n, 0, 500))
            .transpose()?
            .filter(|n| !n.is_empty());
        let mut tx = self.begin_w(cx).await?;
        let source = source_row(&mut tx, &input.source, &KeyScope::visible(cx)).await?;
        let id = Uuid::now_v7();
        let now = self.deps.clock.now();
        let inserted = sqlx::query(
            "INSERT INTO revenue.exclusion (id, source_id, pattern, note, created_at, updated_at, created_by)
             VALUES ($1, $2, $3, $4, $5, $5, $6)",
        )
        .bind(id)
        .bind(source.id)
        .bind(&pattern)
        .bind(note.as_deref())
        .bind(now)
        .bind(user_of(cx))
        .execute(&mut *tx)
        .await;
        match inserted {
            Ok(_) => {}
            Err(e) if is_unique(&e) => return Err(RevenueError::AlreadyExists),
            Err(e) => return Err(unavailable(e)),
        }
        enqueue_push(&self.deps, &mut tx, DictTable::Exclusions).await?;
        record(
            &mut tx,
            "revenue.exclusion.created",
            json!({"id": id, "source": input.source}),
        )
        .await?;
        let row: ExclusionRow = sqlx::query_as(exclusion_query!("AND t.id = $1"))
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(row.into_dto())
    }

    async fn patch_exclusion(
        &self,
        cx: &Ctx,
        id: Uuid,
        patch: ExclusionPatch,
        expected: Option<i64>,
    ) -> Result<Exclusion, RevenueError> {
        self.admin_people_only(cx)?;
        self.authorize_child(cx, Action::Write, ChildTable::Exclusion, id)
            .await?;
        let mut tx = self.begin_w(cx).await?;
        let current: ExclusionRow =
            sqlx::query_as(exclusion_query!("AND t.id = $1 FOR UPDATE OF t"))
                .bind(id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(unavailable)?
                .ok_or(RevenueError::NotFound)?;
        check_version(current.version, expected)?;
        let pattern = match &patch.pattern {
            Some(p) => text("/pattern", p, 1, 200)?,
            None => current.pattern.clone(),
        };
        let note = match &patch.note {
            Some(value) => value
                .as_deref()
                .map(|n| text("/note", n, 0, 500))
                .transpose()?
                .filter(|n| !n.is_empty()),
            None => current.note.clone(),
        };
        if pattern == current.pattern && note == current.note {
            let _ = tx.rollback().await;
            return Ok(current.into_dto());
        }
        let updated = sqlx::query(
            "UPDATE revenue.exclusion SET pattern = $2, note = $3, version = version + 1, updated_at = $4
             WHERE id = $1",
        )
        .bind(id)
        .bind(&pattern)
        .bind(note.as_deref())
        .bind(self.deps.clock.now())
        .execute(&mut *tx)
        .await;
        match updated {
            Ok(_) => {}
            Err(e) if is_unique(&e) => return Err(RevenueError::AlreadyExists),
            Err(e) => return Err(unavailable(e)),
        }
        enqueue_push(&self.deps, &mut tx, DictTable::Exclusions).await?;
        record(
            &mut tx,
            "revenue.exclusion.updated",
            json!({"id": id, "source": current.source}),
        )
        .await?;
        let row: ExclusionRow = sqlx::query_as(exclusion_query!("AND t.id = $1"))
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(row.into_dto())
    }

    async fn delete_exclusion(
        &self,
        cx: &Ctx,
        id: Uuid,
        expected: Option<i64>,
    ) -> Result<(), RevenueError> {
        self.admin_people_only(cx)?;
        self.authorize_child(cx, Action::Write, ChildTable::Exclusion, id)
            .await?;
        let mut tx = self.begin_w(cx).await?;
        let current: ExclusionRow =
            sqlx::query_as(exclusion_query!("AND t.id = $1 FOR UPDATE OF t"))
                .bind(id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(unavailable)?
                .ok_or(RevenueError::NotFound)?;
        check_version(current.version, expected)?;
        sqlx::query(
            "UPDATE revenue.exclusion SET deleted_at = $2, updated_at = $2, version = version + 1
             WHERE id = $1",
        )
        .bind(id)
        .bind(self.deps.clock.now())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        enqueue_push(&self.deps, &mut tx, DictTable::Exclusions).await?;
        record(
            &mut tx,
            "revenue.exclusion.deleted",
            json!({"id": id, "source": current.source}),
        )
        .await?;
        tx.commit().await.map_err(unavailable)
    }

    async fn list_segments(&self, cx: &Ctx) -> Result<SegmentList, RevenueError> {
        self.check(cx, Need::Read)?;
        let mut tx = self.begin(cx).await?;
        let rows: Vec<SegmentRow> = sqlx::query_as(segment_query!("ORDER BY name, id"))
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
        let _ = tx.rollback().await;
        let me = user_of(cx);
        let mut items = Vec::new();
        for row in rows {
            let filter: SegmentFilter =
                serde_json::from_value(row.filter.clone()).unwrap_or_default();
            // A segment that names a source of a project the caller does not reach is hidden.
            if self.segment_allowed(cx, &filter).await.is_ok() {
                items.push(row.into_dto(me));
            }
        }
        Ok(SegmentList { items })
    }

    async fn create_segment(
        &self,
        cx: &Ctx,
        input: CreateSegment,
    ) -> Result<Segment, RevenueError> {
        self.check(cx, Need::Write)?;
        let name = text("/name", &input.name, 1, 100)?;
        check_filter(&input.filter)?;
        let owner = user_of(cx).ok_or(RevenueError::Forbidden)?;
        let mut tx = self.begin_w(cx).await?;
        if let Some(key) = input.filter.source.as_deref()
            && key != "all"
            && (source_row(&mut tx, key, &KeyScope::visible(cx))
                .await
                .is_err()
                || self.segment_allowed(cx, &input.filter).await.is_err())
        {
            return Err(invalid(
                "/filter/source",
                "unknown_source",
                "Unknown source.",
            ));
        }
        let id = Uuid::now_v7();
        let now = self.deps.clock.now();
        sqlx::query(
            "INSERT INTO revenue.segment (id, name, filter, owner_id, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $5)",
        )
        .bind(id)
        .bind(&name)
        .bind(serde_json::to_value(&input.filter).map_err(unavailable)?)
        .bind(owner)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        record(&mut tx, "revenue.segment.created", json!({"id": id})).await?;
        let row = segment_row(&mut tx, id).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(row.into_dto(Some(owner)))
    }

    async fn patch_segment(
        &self,
        cx: &Ctx,
        id: Uuid,
        patch: SegmentPatch,
        expected: Option<i64>,
    ) -> Result<Segment, RevenueError> {
        self.check(cx, Need::Write)?;
        let mut tx = self.begin_w(cx).await?;
        let current = segment_row(&mut tx, id).await?;
        self.segment_allowed(
            cx,
            &serde_json::from_value(current.filter.clone()).unwrap_or_default(),
        )
        .await?;
        self.may_change_segment(cx, &current)?;
        check_version(current.version, expected)?;
        let name = match &patch.name {
            Some(n) => text("/name", n, 1, 100)?,
            None => current.name.clone(),
        };
        let filter = match patch.filter {
            Some(f) => {
                check_filter(&f)?;
                f
            }
            None => serde_json::from_value(current.filter.clone()).unwrap_or_default(),
        };
        sqlx::query(
            "UPDATE revenue.segment SET name = $2, filter = $3, version = version + 1, updated_at = $4
             WHERE id = $1",
        )
        .bind(id)
        .bind(&name)
        .bind(serde_json::to_value(&filter).map_err(unavailable)?)
        .bind(self.deps.clock.now())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        record(&mut tx, "revenue.segment.updated", json!({"id": id})).await?;
        let row = segment_row(&mut tx, id).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(row.into_dto(user_of(cx)))
    }

    async fn delete_segment(
        &self,
        cx: &Ctx,
        id: Uuid,
        expected: Option<i64>,
    ) -> Result<(), RevenueError> {
        self.check(cx, Need::Write)?;
        let mut tx = self.begin_w(cx).await?;
        let current = segment_row(&mut tx, id).await?;
        self.segment_allowed(
            cx,
            &serde_json::from_value(current.filter.clone()).unwrap_or_default(),
        )
        .await?;
        self.may_change_segment(cx, &current)?;
        check_version(current.version, expected)?;
        sqlx::query(
            "UPDATE revenue.segment SET deleted_at = $2, updated_at = $2, version = version + 1 WHERE id = $1",
        )
        .bind(id)
        .bind(self.deps.clock.now())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        record(&mut tx, "revenue.segment.deleted", json!({"id": id})).await?;
        tx.commit().await.map_err(unavailable)
    }

    async fn methodology(&self, cx: &Ctx) -> Result<Methodology, RevenueError> {
        self.check(cx, Need::Read)?;
        let variables = vars(wrapt_revenue_dbt::DBT_PROJECT_YML);
        let mut tx = self.begin(cx).await?;
        let rows: Vec<(Uuid, String, Value, Option<String>, Timestamp)> = sqlx::query_as(
            "SELECT id, summary, details, dbt_vars_hash, created_at FROM revenue.methodology_change
             ORDER BY created_at DESC, id DESC LIMIT 200",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let _ = tx.rollback().await;
        Ok(Methodology {
            vars_hash: vars_hash(&variables),
            vars: variables,
            critical_tests: wrapt_revenue_dbt::CRITICAL_TESTS
                .iter()
                .map(|t| (*t).to_owned())
                .collect(),
            changes: rows
                .into_iter()
                .map(
                    |(id, summary, details, dbt_vars_hash, created_at)| MethodologyChange {
                        id,
                        summary,
                        details,
                        dbt_vars_hash,
                        created_at,
                    },
                )
                .collect(),
        })
    }

    async fn record_methodology_change(
        &self,
        cx: &Ctx,
        input: RecordMethodologyChange,
    ) -> Result<MethodologyChange, RevenueError> {
        self.check(cx, Need::Admin)?;
        let summary = text("/summary", &input.summary, 1, 300)?;
        let details = input.details.unwrap_or_else(|| json!({}));
        if !details.is_object() {
            return Err(invalid("/details", "invalid_type", "Must be an object."));
        }
        let hash = vars_hash(&vars(wrapt_revenue_dbt::DBT_PROJECT_YML));
        let id = Uuid::now_v7();
        let now = self.deps.clock.now();
        let mut tx = self.begin_w(cx).await?;
        sqlx::query(
            "INSERT INTO revenue.methodology_change (id, summary, details, dbt_vars_hash, created_by, created_at)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id)
        .bind(&summary)
        .bind(&details)
        .bind(&hash)
        .bind(user_of(cx))
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        emit(
            &self.deps.events,
            &mut tx,
            "revenue.methodology.changed",
            "methodology",
            &id.to_string(),
            id,
            &MethodologyChangedV1 {
                change_id: id,
                summary: summary.clone(),
                dbt_vars_hash: Some(hash.clone()),
            },
        )
        .await?;
        record(&mut tx, "revenue.methodology.changed", json!({"id": id})).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(MethodologyChange {
            id,
            summary,
            details,
            dbt_vars_hash: Some(hash),
            created_at: now,
        })
    }
}

impl Service {
    /// A segment is changed by its creator or an org admin.
    fn may_change_segment(&self, cx: &Ctx, row: &SegmentRow) -> Result<(), RevenueError> {
        let principal = cx.principal();
        if is_system(principal)
            || principal.role == Role::Admin
            || user_of(cx) == Some(row.owner_id)
        {
            Ok(())
        } else {
            Err(RevenueError::Forbidden)
        }
    }
}

/// Regression pin (plan OS7e T5): the methodology `vars_hash` of the dbt project must not change
/// when OS7e neutralises comments and descriptions. Computed on the text before the edit.
#[cfg(test)]
mod dbt_vars_pin {
    use crate::methodology::{vars, vars_hash};

    const FROZEN_VARS_HASH: &str =
        "8f7b65ca35a94b8460ac83bc4bdd446c5a70b92e3d5153b43ac0392adb1eb760";

    #[test]
    fn the_dbt_vars_hash_is_frozen() {
        let hash = vars_hash(&vars(wrapt_revenue_dbt::DBT_PROJECT_YML));
        assert_eq!(hash, FROZEN_VARS_HASH);
    }
}
