//! [`PersonDirectory`] over the analytics service (DT5c D5): persons with their contact details
//! (Postgres, `analytics.person`), touches and the CRM person key (ClickHouse), and the hand-off
//! records of `analytics.identification`.
//!
//! The PII gate is `dc:analytics.pii` or the system principal. Without a configured ClickHouse
//! the touches and the CRM key are `None` (the "no ClickHouse means no data" rule of DT5b).

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use serde::Deserialize;
use sqlx::Row;
use uuid::Uuid;
use wrapt_analytics_api::{
    AnalyticsError, IDENTIFICATIONS_MAX, Identification, IdentifiedVia, PersonCard,
    PersonDirectory, Touch, canonical_email,
};
use wrapt_authz::Action;
use wrapt_core::principal::DataClass;
use wrapt_core::{Ctx, Timestamp};

use crate::identity::job::read_cursor;
use crate::project::ANALYTICS;
use crate::service::{Service, unavailable};
use crate::sessions::job::CURSOR_JOB as SESSIONS_CURSOR;
use crate::sessions::sql::ch_string_literal;

/// A hand-off record older than this is ready whatever the sessions cursor says.
const READY_AFTER_SECS: i64 = 2 * 60 * 60;

#[derive(Debug, clickhouse::Row, Deserialize)]
struct TouchRow {
    #[serde(with = "clickhouse::serde::uuid")]
    person_id: Uuid,
    email_hmac: String,
    f_channel: String,
    f_source: String,
    f_medium: String,
    f_campaign: String,
    f_landing: String,
    f_click: String,
    f_at: Option<i64>,
    l_channel: String,
    l_source: String,
    l_medium: String,
    l_campaign: String,
    l_landing: String,
    l_click: String,
    l_at: Option<i64>,
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct CrmKeyRow {
    email_hmac: String,
    person_key: String,
}

fn ts_ms(ms: i64) -> Timestamp {
    Timestamp::from_jiff(jiff::Timestamp::from_millisecond(ms).unwrap_or_default())
}

fn touch(
    at: Option<i64>,
    channel: String,
    source: String,
    medium: String,
    campaign: String,
    landing_path: String,
    click_id_type: String,
) -> Option<Touch> {
    // A person without a counted session keeps empty values.
    at.filter(|_| !channel.is_empty()).map(|at| Touch {
        channel,
        source,
        medium,
        campaign,
        landing_path,
        click_id_type,
        at: ts_ms(at),
    })
}

impl Service {
    pub(crate) fn pii(&self, cx: &Ctx) -> Result<(), AnalyticsError> {
        self.enabled(cx)?;
        let p = cx.principal();
        if p.is_system() || p.data_classes.contains(DataClass::AnalyticsPii) {
            Ok(())
        } else {
            Err(AnalyticsError::Forbidden)
        }
    }

    /// The cards of canonical persons (already resolved), in the order of `rows`.
    async fn cards(
        &self,
        cx: &Ctx,
        namespace: &str,
        rows: Vec<sqlx::postgres::PgRow>,
    ) -> Result<Vec<PersonCard>, AnalyticsError> {
        let mut cards: Vec<PersonCard> = Vec::new();
        for r in &rows {
            let traits: serde_json::Value = r.try_get("traits").map_err(unavailable)?;
            let first_seen: Timestamp = r.try_get("first_seen").map_err(unavailable)?;
            cards.push(PersonCard {
                person_id: r.try_get("person_id").map_err(unavailable)?,
                namespace: namespace.to_owned(),
                email: r.try_get("email").map_err(unavailable)?,
                name: r.try_get("name").map_err(unavailable)?,
                email_domain: r.try_get("email_domain").map_err(unavailable)?,
                company_hint: traits
                    .get("company")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                self_reported: traits
                    .get(crate::identity::job::HOW_HEARD_TRAIT)
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                crm_person_key: None,
                first_seen,
                first_touch: None,
                last_touch: None,
            });
        }
        let _ = cx;
        let Some(ch) = &self.deps.clickhouse else {
            return Ok(cards);
        };
        let Some(db) = ch.databases().get("analytics").map(str::to_owned) else {
            return Ok(cards);
        };
        if cards.is_empty() {
            return Ok(cards);
        }
        let map = |e: clickhouse::error::Error| unavailable(ch.map_error(&e));
        let ids = cards
            .iter()
            .map(|c| format!("'{}'", c.person_id))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT person_id, toString(email_hmac) AS email_hmac,
                    first_touch_channel AS f_channel, first_touch_source AS f_source,
                    first_touch_medium AS f_medium, first_touch_campaign AS f_campaign,
                    first_touch_landing AS f_landing, first_touch_click_id_type AS f_click,
                    toUnixTimestamp64Milli(first_touch_at) AS f_at,
                    last_touch_channel AS l_channel, last_touch_source AS l_source,
                    last_touch_medium AS l_medium, last_touch_campaign AS l_campaign,
                    last_touch_landing AS l_landing, last_touch_click_id_type AS l_click,
                    toUnixTimestamp64Milli(last_touch_at) AS l_at
               FROM `{db}`.persons FINAL
              WHERE namespace = {ns} AND is_deleted = 0 AND person_id IN ({ids})",
            ns = ch_string_literal(namespace),
        );
        let touches: Vec<TouchRow> = ch.client().query_raw(&sql).fetch_all().await.map_err(map)?;
        let by_person: BTreeMap<Uuid, TouchRow> =
            touches.into_iter().map(|t| (t.person_id, t)).collect();

        // The CRM person key of the person with this email's HMAC (ADR-0082).
        let hmacs: BTreeSet<&str> = by_person
            .values()
            .map(|t| t.email_hmac.as_str())
            .filter(|h| !h.is_empty() && h.bytes().any(|b| b != b'0'))
            .collect();
        let mut keys: BTreeMap<String, String> = BTreeMap::new();
        if let Some(dim) = ch.databases().get("dim").map(str::to_owned)
            && !hmacs.is_empty()
        {
            let list = hmacs
                .iter()
                .map(|h| ch_string_literal(h))
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT toString(email_hmac) AS email_hmac, person_key
                   FROM `{dim}`.person_email FINAL
                  WHERE is_deleted = 0 AND email_hmac IN ({list})
                  ORDER BY email_hmac, person_key"
            );
            let rows: Vec<CrmKeyRow> =
                ch.client().query_raw(&sql).fetch_all().await.map_err(map)?;
            for r in rows {
                keys.entry(r.email_hmac).or_insert(r.person_key);
            }
        }

        for card in &mut cards {
            if let Some(t) = by_person.get(&card.person_id) {
                card.crm_person_key = keys.get(&t.email_hmac).cloned();
                card.first_touch = touch(
                    t.f_at,
                    t.f_channel.clone(),
                    t.f_source.clone(),
                    t.f_medium.clone(),
                    t.f_campaign.clone(),
                    t.f_landing.clone(),
                    t.f_click.clone(),
                );
                card.last_touch = touch(
                    t.l_at,
                    t.l_channel.clone(),
                    t.l_source.clone(),
                    t.l_medium.clone(),
                    t.l_campaign.clone(),
                    t.l_landing.clone(),
                    t.l_click.clone(),
                );
            }
        }
        Ok(cards)
    }
}

const PERSON_COLUMNS: &str = "p.person_id, p.email, p.name, p.email_domain, p.traits, p.first_seen";

#[async_trait]
impl PersonDirectory for Service {
    async fn persons(
        &self,
        cx: &Ctx,
        namespace: &str,
        ids: &[Uuid],
    ) -> Result<Vec<PersonCard>, AnalyticsError> {
        self.pii(cx)?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = self.begin(cx).await?;
        self.authorize_namespace(cx, &mut tx, ANALYTICS, Action::Read, namespace)
            .await?;
        // A merged person is answered by its survivor, once.
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {PERSON_COLUMNS}
               FROM analytics.person AS p
              WHERE p.namespace = $1 AND p.merged_into IS NULL
                AND p.person_id IN (SELECT COALESCE(m.merged_into, m.person_id)
                                      FROM analytics.person AS m
                                     WHERE m.namespace = $1 AND m.person_id = ANY($2))
              ORDER BY p.person_id"
        )))
        .bind(namespace)
        .bind(ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        drop(tx);
        self.cards(cx, namespace, rows).await
    }

    async fn person_by_email(
        &self,
        cx: &Ctx,
        namespace: &str,
        email: &str,
    ) -> Result<Option<PersonCard>, AnalyticsError> {
        self.pii(cx)?;
        let Some(canonical) = canonical_email(email) else {
            return Ok(None);
        };
        let mut tx = self.begin(cx).await?;
        match self
            .authorize_namespace(cx, &mut tx, ANALYTICS, Action::Read, namespace)
            .await
        {
            Ok(()) => {}
            Err(AnalyticsError::NotFound) => return Ok(None),
            Err(other) => return Err(other),
        }
        // A real user wins over the email-only person of the same address.
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {PERSON_COLUMNS}
               FROM analytics.person AS p
              WHERE p.namespace = $1 AND p.email = $2 AND p.merged_into IS NULL
              ORDER BY (p.user_id LIKE 'email:%'), p.seq DESC
              LIMIT 1"
        )))
        .bind(namespace)
        .bind(&canonical)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        drop(tx);
        Ok(self.cards(cx, namespace, rows).await?.into_iter().next())
    }

    async fn identifications(
        &self,
        cx: &Ctx,
        after_seq: i64,
        limit: u32,
    ) -> Result<Vec<Identification>, AnalyticsError> {
        self.enabled(cx)?;
        if !cx.principal().is_system() {
            return Err(AnalyticsError::Forbidden);
        }
        let limit = i64::from(limit.clamp(1, IDENTIFICATIONS_MAX));
        let mut tx = self.begin(cx).await?;
        let cursor = read_cursor(&mut tx, SESSIONS_CURSOR).await?;
        let rows = sqlx::query(
            "SELECT seq, event_uuid, namespace, person_id, via, occurred_at, ingested_at
               FROM analytics.identification
              WHERE seq > $1
              ORDER BY seq
              LIMIT $2",
        )
        .bind(after_seq)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        drop(tx);
        let old_before = cx.now().as_jiff().as_second() - READY_AFTER_SECS;
        let mut out = Vec::new();
        for r in rows {
            let ingested: Timestamp = r.try_get("ingested_at").map_err(unavailable)?;
            let behind_cursor = cursor.is_some_and(|c| ingested <= c);
            let old = ingested.as_jiff().as_second() < old_before;
            if !(behind_cursor || old) {
                // The contiguous ready prefix: nothing after an unready record.
                break;
            }
            let via: String = r.try_get("via").map_err(unavailable)?;
            out.push(Identification {
                seq: r.try_get("seq").map_err(unavailable)?,
                event_uuid: r.try_get("event_uuid").map_err(unavailable)?,
                namespace: r.try_get("namespace").map_err(unavailable)?,
                person_id: r.try_get("person_id").map_err(unavailable)?,
                via: if via == "signup" {
                    IdentifiedVia::Signup
                } else {
                    IdentifiedVia::Form
                },
                occurred_at: r.try_get("occurred_at").map_err(unavailable)?,
            });
        }
        Ok(out)
    }
}

/// The person directory over the analytics handles, for the composition root.
#[must_use]
pub fn person_directory(
    deps: crate::service::AnalyticsDeps,
) -> std::sync::Arc<dyn PersonDirectory> {
    std::sync::Arc::new(crate::service::service(deps))
}
