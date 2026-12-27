//! ClickHouse row structs, one per table the edge writes (DT2 migrations, ADR-0061).
//!
//! Every struct lists the table's columns **without a default, in table order** (the insert
//! client of `wrapt-clickhouse` sends plain `RowBinary` without validation, so the order is the
//! contract). `_inserted_at` has a server default and is never sent. The same structs are the
//! records of the archive (serde JSON): UUIDs are strings and `FixedString(2)` is a string there,
//! and the `RowBinary` shapes ClickHouse needs in a binary insert.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// `UUID` columns: two `u64` in `RowBinary`, a string in JSON.
pub(crate) mod uuid_col {
    use serde::{Deserialize, Deserializer, Serializer};
    use uuid::Uuid;

    pub(crate) fn serialize<S: Serializer>(uuid: &Uuid, s: S) -> Result<S::Ok, S::Error> {
        clickhouse::serde::uuid::serialize(uuid, s)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Uuid, D::Error> {
        if d.is_human_readable() {
            let text = String::deserialize(d)?;
            Uuid::parse_str(&text).map_err(serde::de::Error::custom)
        } else {
            clickhouse::serde::uuid::deserialize(d)
        }
    }
}

/// `FixedString(2)` country codes: two bytes in `RowBinary`, a string in JSON.
pub(crate) mod country_col {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(crate) fn serialize<S: Serializer>(code: &[u8; 2], s: S) -> Result<S::Ok, S::Error> {
        if s.is_human_readable() {
            String::from_utf8_lossy(code).serialize(s)
        } else {
            code.serialize(s)
        }
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 2], D::Error> {
        if d.is_human_readable() {
            let text = String::deserialize(d)?;
            <[u8; 2]>::try_from(text.as_bytes())
                .map_err(|_| serde::de::Error::custom("a country code is two bytes"))
        } else {
            <[u8; 2]>::deserialize(d)
        }
    }
}

/// `Enum8` values of `analytics.events` (DT2), as the `i8` the wire carries.
pub mod enums {
    /// `source`: web.
    pub const SOURCE_WEB: i8 = 1;
    /// `source`: app.
    pub const SOURCE_APP: i8 = 2;
    /// `source`: server.
    pub const SOURCE_SERVER: i8 = 3;
    /// `source`: cli.
    pub const SOURCE_CLI: i8 = 4;
    /// `source`: import.
    pub const SOURCE_IMPORT: i8 = 5;

    /// `id_mode`: cookie.
    pub const ID_MODE_COOKIE: i8 = 1;
    /// `id_mode`: cookieless.
    pub const ID_MODE_COOKIELESS: i8 = 2;
    /// `id_mode`: server.
    pub const ID_MODE_SERVER: i8 = 3;
    /// `id_mode`: import.
    pub const ID_MODE_IMPORT: i8 = 4;

    /// `consent_analytics`: unknown (also the value of the three ad signals when unset).
    pub const CONSENT_UNKNOWN: i8 = 0;
    /// `consent_*`: granted.
    pub const CONSENT_GRANTED: i8 = 1;
    /// `consent_*`: denied.
    pub const CONSENT_DENIED: i8 = 2;
    /// `consent_analytics`: not required.
    pub const CONSENT_NOT_REQUIRED: i8 = 3;
    /// `consent_analytics`: exempt (cookieless measurement).
    pub const CONSENT_EXEMPT: i8 = 4;

    /// `schema_status`: planned.
    pub const SCHEMA_PLANNED: i8 = 1;
    /// `schema_status`: unplanned.
    pub const SCHEMA_UNPLANNED: i8 = 2;
    /// `schema_status`: violation.
    pub const SCHEMA_VIOLATION: i8 = 3;
}

/// One row of `analytics.events` (ADR-0061). `DateTime64(3)` values are milliseconds since the
/// epoch; `properties` is a JSON document as text (ADR-0060 "JSON as string").
#[derive(Debug, Clone, PartialEq, clickhouse::Row, Serialize, Deserialize)]
pub struct EventRow {
    /// Client UUIDv7, the dedupe key.
    #[serde(with = "uuid_col")]
    pub uuid: Uuid,
    /// The property (`UInt16`, B14).
    pub property_id: u16,
    /// The identity namespace.
    pub namespace: String,
    /// The event name.
    pub event: String,
    /// Event time, ms.
    pub timestamp: i64,
    /// Receive time, ms.
    pub received_at: i64,
    /// The ingest batch that carried the row.
    #[serde(with = "uuid_col")]
    pub batch_id: Uuid,
    /// See [`enums`] (`SOURCE_*`).
    pub source: i8,
    /// The environment.
    pub environment: String,
    /// Anonymous id.
    pub anonymous_id: String,
    /// User id.
    pub user_id: String,
    /// Person id (ADR-0062, [`crate::ids`]).
    #[serde(with = "uuid_col")]
    pub person_id: Uuid,
    /// Account (group) id.
    pub account_id: String,
    /// Session id.
    pub session_id: String,
    /// Cookieless visitor hash.
    pub visitor_hash: u64,
    /// See [`enums`] (`ID_MODE_*`).
    pub id_mode: i8,
    /// See [`enums`] (`CONSENT_*`).
    pub consent_analytics: i8,
    /// See [`enums`].
    pub consent_ad_storage: i8,
    /// See [`enums`].
    pub consent_ad_user_data: i8,
    /// See [`enums`].
    pub consent_ad_personalization: i8,
    /// Page host.
    pub host: String,
    /// Page path.
    pub path: String,
    /// Query string without click IDs and PII parameters.
    pub url_query: String,
    /// Referrer URL.
    pub referrer: String,
    /// Referrer domain without `www.`.
    pub referrer_domain: String,
    /// Referrer class.
    pub referrer_class: String,
    /// `utm_source`.
    pub utm_source: String,
    /// `utm_medium`.
    pub utm_medium: String,
    /// `utm_campaign`.
    pub utm_campaign: String,
    /// `utm_term`.
    pub utm_term: String,
    /// `utm_content`.
    pub utm_content: String,
    /// The click-ID parameter name.
    pub click_id_type: String,
    /// The click ID.
    pub click_id: String,
    /// ISO country code (`ZZ` when unknown).
    #[serde(with = "country_col")]
    pub country: [u8; 2],
    /// Region.
    pub region: String,
    /// City.
    pub city: String,
    /// Autonomous system number.
    pub asn: u32,
    /// Browser.
    pub browser: String,
    /// Browser version.
    pub browser_version: String,
    /// Operating system.
    pub os: String,
    /// Device type.
    pub device_type: String,
    /// Screen width.
    pub screen_width: u16,
    /// Locale.
    pub locale: String,
    /// App version (`release`).
    pub app_version: String,
    /// SDK library.
    pub lib: String,
    /// SDK library version.
    pub lib_version: String,
    /// Bot verdict.
    pub is_bot: u8,
    /// Bot reason.
    pub bot_reason: String,
    /// Internal traffic.
    pub is_internal: u8,
    /// See [`enums`] (`SCHEMA_*`).
    pub schema_status: i8,
    /// Why the event is a `violation`: `<rule>:<property>` (ADR-0061 "As built (DT6b)"); empty
    /// otherwise.
    #[serde(default)]
    pub schema_reason: String,
    /// Event properties as JSON text.
    pub properties: String,
}

/// One row of `analytics.consent_records` (ADR-0068 evidence), with the `uuid` and `batch_id` of
/// the DT3a receipts migration.
#[derive(Debug, Clone, PartialEq, clickhouse::Row, Serialize, Deserialize)]
pub struct ConsentRecordRow {
    /// The property.
    pub property_id: u16,
    /// Anonymous id the choice belongs to.
    pub anonymous_id: String,
    /// Cookieless visitor hash, or 0.
    pub visitor_hash: u64,
    /// Region (country or `CC-SUB`).
    pub region: String,
    /// Consent mode in force.
    pub mode: String,
    /// Policy version in force.
    pub policy_version: u32,
    /// Signals before the choice, JSON text.
    pub signals_before: String,
    /// Signals after the choice, JSON text.
    pub signals_after: String,
    /// Where the choice was made.
    pub source: String,
    /// Banner version.
    pub banner_version: String,
    /// Time of the choice, ms.
    pub timestamp: i64,
    /// The message UUID (replays deduplicate by it on read).
    #[serde(with = "uuid_col")]
    pub uuid: Uuid,
    /// The ingest batch.
    #[serde(with = "uuid_col")]
    pub batch_id: Uuid,
}

/// One row of `analytics.identify_pii_queue` (identify traits, 7 days), with `uuid` and
/// `batch_id`.
#[derive(Debug, Clone, PartialEq, clickhouse::Row, Serialize, Deserialize)]
pub struct IdentifyPiiRow {
    /// The identity namespace.
    pub namespace: String,
    /// The person.
    #[serde(with = "uuid_col")]
    pub person_id: Uuid,
    /// User id.
    pub user_id: String,
    /// Anonymous id.
    pub anonymous_id: String,
    /// Traits as JSON text.
    pub traits: String,
    /// Receive time, ms.
    pub received_at: i64,
    /// The message UUID.
    #[serde(with = "uuid_col")]
    pub uuid: Uuid,
    /// The ingest batch.
    #[serde(with = "uuid_col")]
    pub batch_id: Uuid,
}

/// One row of `analytics.forward_context` (ADR-0064: the raw user agent, 8 days).
#[derive(Debug, Clone, PartialEq, clickhouse::Row, Serialize, Deserialize)]
pub struct ForwardContextRow {
    /// The event UUID.
    #[serde(with = "uuid_col")]
    pub uuid: Uuid,
    /// The property.
    pub property_id: u16,
    /// The raw user agent.
    pub user_agent: String,
}

/// One row of `analytics.ingest_counters` (DT6b I4, PA-FR-55): what one edge pod counted for one
/// property, counter and reason in one minute. `SummingMergeTree` adds the rows of a key.
#[derive(Debug, Clone, PartialEq, Eq, clickhouse::Row, Serialize, Deserialize)]
pub struct IngestCounterRow {
    /// The minute, seconds since the epoch (`DateTime('UTC')`).
    pub minute: u32,
    /// The pod incarnation that counted.
    pub pod: String,
    /// The property.
    pub property_id: u16,
    /// The counter: `received`, `accepted`, `rejected`, `dropped`, `pii_removed`,
    /// `registry_pii`, `schema_planned`, `schema_unplanned`, `schema_violation`, `bot` or
    /// `rate_limited`.
    pub counter: String,
    /// The refusal, drop, personal-data kind or violated rule; empty when the counter has none.
    pub reason: String,
    /// The count.
    pub value: u64,
}
