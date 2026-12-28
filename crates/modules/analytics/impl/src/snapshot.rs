//! Builds the ingestion snapshot (plan DT3 D2): everything the edge needs, read in one
//! transaction. Browser keys that expired, revoked write keys and old salts are not part of it.

use std::collections::BTreeMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sqlx::Row;
use sqlx::types::Json;
use wrapt_analytics_api::{
    AnalyticsError, CollectSnapshot, ConsentMode, HostEntry, PropertyKind, SNAPSHOT_SCHEMA_VERSION,
    SnapshotBrowserKey, SnapshotConsentPolicy, SnapshotPeakRate, SnapshotProperty, SnapshotSalt,
};
use wrapt_core::{Ctx, Timestamp};

use crate::service::{Service, unavailable};
use crate::{ENABLED, SCHEMA, keys, regions};

impl Service {
    /// Builds the snapshot as of the context's clock. The caller authorizes (the internal route
    /// checks the service account); only the kill switch is checked here. A collector goes on with
    /// the snapshot it has while the switch is off, so once a purge has begun it gets one that
    /// tells it to stop, whatever the switch says.
    ///
    /// # Errors
    /// [`AnalyticsError::Disabled`] or a store failure.
    pub async fn collect_snapshot(&self, cx: &Ctx) -> Result<CollectSnapshot, AnalyticsError> {
        let now = cx.now();
        let mut tx = wrapt_db::Tx::begin(&self.deps.db, SCHEMA, cx)
            .await
            .map_err(unavailable)?;
        let stopped = crate::fence::collectors_stop(&mut tx)
            .await
            .map_err(unavailable)?;
        if !stopped && !self.deps.settings.is_on(&ENABLED, cx.principal()) {
            return Err(AnalyticsError::Disabled);
        }
        let rows = sqlx::query(
            "SELECT id, slug, kind, namespace, timezone, cookie_domain FROM analytics.property
             ORDER BY id",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;

        let mut hosts: BTreeMap<i16, Vec<HostEntry>> = BTreeMap::new();
        for r in sqlx::query(
            "SELECT property_id, host, environment FROM analytics.property_host ORDER BY host",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?
        {
            hosts
                .entry(r.try_get("property_id").map_err(unavailable)?)
                .or_default()
                .push(HostEntry {
                    host: r.try_get("host").map_err(unavailable)?,
                    environment: r.try_get("environment").map_err(unavailable)?,
                });
        }
        let mut browser: BTreeMap<i16, Vec<SnapshotBrowserKey>> = BTreeMap::new();
        for r in sqlx::query(
            "SELECT property_id, key, expires_at FROM analytics.browser_key
             WHERE expires_at IS NULL OR expires_at > $1 ORDER BY created_at, key",
        )
        .bind(now)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?
        {
            browser
                .entry(r.try_get("property_id").map_err(unavailable)?)
                .or_default()
                .push(SnapshotBrowserKey {
                    key: r.try_get("key").map_err(unavailable)?,
                    expires_at: r.try_get("expires_at").map_err(unavailable)?,
                });
        }
        let mut writes: BTreeMap<i16, Vec<String>> = BTreeMap::new();
        for r in sqlx::query(
            "SELECT property_id, hash FROM analytics.write_key WHERE revoked_at IS NULL
             ORDER BY created_at, id",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?
        {
            let hash: Vec<u8> = r.try_get("hash").map_err(unavailable)?;
            writes
                .entry(r.try_get("property_id").map_err(unavailable)?)
                .or_default()
                .push(keys::hex(&hash));
        }
        let mut networks: BTreeMap<i16, Vec<String>> = BTreeMap::new();
        for r in sqlx::query(
            "SELECT property_id, cidr::text AS cidr FROM analytics.internal_network ORDER BY cidr",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?
        {
            networks
                .entry(r.try_get("property_id").map_err(unavailable)?)
                .or_default()
                .push(r.try_get("cidr").map_err(unavailable)?);
        }
        let mut policies: BTreeMap<i16, SnapshotConsentPolicy> = BTreeMap::new();
        for r in sqlx::query(
            "SELECT DISTINCT ON (property_id) property_id, version, default_mode, modes
             FROM analytics.consent_policy ORDER BY property_id, version DESC",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?
        {
            let mode: String = r.try_get("default_mode").map_err(unavailable)?;
            let modes: Json<BTreeMap<String, ConsentMode>> =
                r.try_get("modes").map_err(unavailable)?;
            let version: i32 = r.try_get("version").map_err(unavailable)?;
            policies.insert(
                r.try_get("property_id").map_err(unavailable)?,
                SnapshotConsentPolicy {
                    version: u32::try_from(version).map_err(unavailable)?,
                    default_mode: ConsentMode::parse(&mode).ok_or(AnalyticsError::Internal)?,
                    modes: regions::expand(&modes.0),
                },
            );
        }
        let mut salts = Vec::new();
        for r in sqlx::query(
            "SELECT property_id, day::text AS day, salt FROM analytics.daily_salt
             ORDER BY property_id, day",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?
        {
            let property_id: i16 = r.try_get("property_id").map_err(unavailable)?;
            let salt: Vec<u8> = r.try_get("salt").map_err(unavailable)?;
            salts.push(SnapshotSalt {
                property_id: u16::try_from(property_id).map_err(unavailable)?,
                day: r.try_get("day").map_err(unavailable)?,
                salt: STANDARD.encode(salt),
            });
        }
        let mut peak_rates = Vec::new();
        for r in sqlx::query(
            "SELECT property_id, events_per_second FROM analytics.peak_rate ORDER BY property_id",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?
        {
            let property_id: i16 = r.try_get("property_id").map_err(unavailable)?;
            peak_rates.push(SnapshotPeakRate {
                property_id: u16::try_from(property_id).map_err(unavailable)?,
                events_per_second: r.try_get("events_per_second").map_err(unavailable)?,
            });
        }

        let mut properties = Vec::with_capacity(rows.len());
        for r in rows {
            let id: i16 = r.try_get("id").map_err(unavailable)?;
            let kind: String = r.try_get("kind").map_err(unavailable)?;
            properties.push(SnapshotProperty {
                id: u16::try_from(id).map_err(unavailable)?,
                slug: r.try_get("slug").map_err(unavailable)?,
                kind: PropertyKind::parse(&kind).ok_or(AnalyticsError::Internal)?,
                namespace: r.try_get("namespace").map_err(unavailable)?,
                timezone: r.try_get("timezone").map_err(unavailable)?,
                cookie_domain: r.try_get("cookie_domain").map_err(unavailable)?,
                hosts: hosts.remove(&id).unwrap_or_default(),
                browser_keys: browser.remove(&id).unwrap_or_default(),
                write_key_hashes: writes.remove(&id).unwrap_or_default(),
                internal_networks: networks.remove(&id).unwrap_or_default(),
                consent_policy: policies.remove(&id).ok_or(AnalyticsError::Internal)?,
            });
        }
        let registry = crate::registry::snapshot::registries(&mut tx).await?;
        Ok(CollectSnapshot {
            schema_version: SNAPSHOT_SCHEMA_VERSION,
            generated_at: now,
            properties,
            salts,
            peak_rates,
            // No destination tables exist before GO2.
            forward_goals: Vec::new(),
            registry,
            // The edge stops accepting once a purge has set the fence (plan decision 2).
            accepting: !stopped,
        })
    }
}

/// The `ETag` of a snapshot: the SHA-256 of its JSON without `generated_at`, so an unchanged
/// configuration keeps its tag and the edge's conditional request answers `304`.
///
/// # Errors
/// [`AnalyticsError::Internal`] when the document cannot be serialized.
pub fn etag(snapshot: &CollectSnapshot) -> Result<String, AnalyticsError> {
    let mut stable = snapshot.clone();
    stable.generated_at = Timestamp::from_microsecond(0).map_err(unavailable)?;
    let bytes = serde_json::to_vec(&stable).map_err(unavailable)?;
    Ok(format!("\"{}\"", keys::hex(&keys::hash_bytes(&bytes))))
}
