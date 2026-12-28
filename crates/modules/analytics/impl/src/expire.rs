//! `AnalyticsPrivacy::expire` (review M9, ADR-0068 "Postgres persons/identity links: until
//! erasure or 25 months after last activity"; the SV7 sweeper calls it, there is no module job).
//!
//! * **`analytics.identities`** (cutoff = now minus 25 months): persons whose `last_seen_at`
//!   (`first_seen` when it was never set) is older than the cutoff go with their identity links,
//!   account memberships and merge audit; identity links whose own activity is older go alone (an
//!   old device of an active person); memberships whose `last_seen` is older go; accounts without
//!   members and not updated since the cutoff go. The Directory forgets the identifiers of the
//!   deleted users and accounts in the same transaction. Anything under a legal hold (the person id, or
//!   the anonymous id's own person id) stays; accounts are companies and have no hold. Each page
//!   runs in one transaction under the namespace locks of the identity job, re-checks the age
//!   under the lock, deletes the Postgres rows and commits an `analytics.expiry_obligation` row
//!   in the same transaction ([`obligation`], plan `db-external-calls-analytics` D3). The
//!   ClickHouse `is_deleted` rows are written **after** the commit from that durable obligation,
//!   with no transaction open, and the obligation is deleted when they answered. A failure no
//!   longer rolls the Postgres deletes back (D3.5): the rows are gone from Postgres on time and
//!   the next sweep's drain, which starts every `expire` with ClickHouse, writes the tombstones
//!   of an obligation whose executor failed or died. While the Analytics purge fence is set an
//!   obligation is written parked and nothing is sent.
//! * **`analytics.erasure_tombstones`** (cutoff = now minus 60 days): tombstones older than the
//!   cutoff, and erasure requests whose ClickHouse deletes and purge are both done and which are
//!   older than the cutoff.

pub(crate) mod obligation;

pub use obligation::{ExpireGate, ExpireProbe};
use obligation::{Pending, Work};
use sqlx::Row;
use uuid::Uuid;
use wrapt_analytics_ingest::ids::person_id_for_anonymous;
use wrapt_clickhouse::ClickHouse;
use wrapt_core::Timestamp;
use wrapt_db::Tx;
use wrapt_privacy_api::{Cutoffs, ExpireReport, PrivacyCtx, PrivacyError};

use crate::SCHEMA;
use crate::dedupe::database;
use crate::identifiers;
use crate::identity::lock_namespaces;
use crate::privacy::{
    AnalyticsPrivacy, RULE_IDENTIFICATIONS, RULE_IDENTITIES, RULE_TOMBSTONES, authorize,
    store_error, unavailable,
};

/// Rows per page (and per transaction).
const PAGE: i64 = 1000;

/// A ClickHouse handle and the analytics database, when configured.
type Ch = Option<(ClickHouse, String)>;

impl AnalyticsPrivacy {
    /// `expire` with the test seam.
    ///
    /// # Errors
    /// As `expire`.
    #[doc(hidden)]
    pub async fn expire_with(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
        probe: &ExpireProbe,
    ) -> Result<ExpireReport, PrivacyError> {
        // Boxed: the expiry future sits near clippy's 16 KiB `large_futures` limit, and #492's
        // after-commit hooks made `Tx` larger, which tipped the test callers over it.
        Box::pin(self.expire_all(cx, cutoffs, probe)).await
    }

    pub(crate) async fn expire_all(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
        probe: &ExpireProbe,
    ) -> Result<ExpireReport, PrivacyError> {
        authorize(cx)?;
        let mut report = ExpireReport::new();
        if let Some(cutoff) = cutoffs.cutoff(RULE_IDENTITIES) {
            let held: std::collections::BTreeSet<Uuid> =
                cx.holds.iter().chain(cutoffs.holds.iter()).collect();
            self.expire_identities(cx, cutoff, &held, probe, &mut report)
                .await?;
        }
        if let Some(cutoff) = cutoffs.cutoff(RULE_IDENTIFICATIONS) {
            let held: Vec<Uuid> = cx.holds.iter().chain(cutoffs.holds.iter()).collect();
            self.expire_identifications(cx, cutoff, &held, &mut report)
                .await?;
        }
        if let Some(cutoff) = cutoffs.cutoff(RULE_TOMBSTONES) {
            self.expire_tombstones(cx, cutoff, &mut report).await?;
        }
        Ok(report)
    }

    /// Hand-off records older than the cutoff, except those of persons under a hold.
    async fn expire_identifications(
        &self,
        cx: &PrivacyCtx,
        cutoff: Timestamp,
        held: &[Uuid],
        report: &mut ExpireReport,
    ) -> Result<(), PrivacyError> {
        let mut tx = Tx::begin(&self.service.deps.db, SCHEMA, &cx.ctx)
            .await
            .map_err(unavailable)?;
        crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
        let n = sqlx::query(
            "DELETE FROM analytics.identification
              WHERE created_at < $1 AND NOT (person_id = ANY($2))",
        )
        .bind(cutoff)
        .bind(held)
        .execute(&mut *tx)
        .await
        .map_err(store_error)?
        .rows_affected();
        tx.commit().await.map_err(unavailable)?;
        report.add(RULE_IDENTIFICATIONS, "analytics.identification", n);
        Ok(())
    }

    async fn expire_tombstones(
        &self,
        cx: &PrivacyCtx,
        cutoff: Timestamp,
        report: &mut ExpireReport,
    ) -> Result<(), PrivacyError> {
        let mut tx = Tx::begin(&self.service.deps.db, SCHEMA, &cx.ctx)
            .await
            .map_err(unavailable)?;
        crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
        let tombstones =
            sqlx::query("DELETE FROM analytics.erasure_tombstone WHERE erased_at < $1")
                .bind(cutoff)
                .execute(&mut *tx)
                .await
                .map_err(store_error)?
                .rows_affected();
        let requests = sqlx::query(
            "DELETE FROM analytics.erasure_request
              WHERE created_at < $1 AND clickhouse_done_at IS NOT NULL AND purge_done_at IS NOT NULL",
        )
        .bind(cutoff)
        .execute(&mut *tx)
        .await
        .map_err(store_error)?
        .rows_affected();
        tx.commit().await.map_err(unavailable)?;
        report.add(RULE_TOMBSTONES, "analytics.erasure_tombstone", tombstones);
        report.add(RULE_TOMBSTONES, "analytics.erasure_request", requests);
        Ok(())
    }

    async fn expire_identities(
        &self,
        cx: &PrivacyCtx,
        cutoff: Timestamp,
        held: &std::collections::BTreeSet<Uuid>,
        probe: &ExpireProbe,
        report: &mut ExpireReport,
    ) -> Result<(), PrivacyError> {
        let ch: Ch = match &self.service.deps.clickhouse {
            Some(ch) => {
                ch.ping()
                    .await
                    .map_err(|_| unavailable("the analytics ClickHouse is not reachable"))?;
                database(ch, "expiry").map(|db| (ch.clone(), db))
            }
            None => None,
        };
        // An obligation whose executor failed or died is written first (nothing while the purge
        // fence is set).
        if let Some((ch, database)) = &ch {
            obligation::drain(&self.service.deps.db, &cx.ctx, ch, database, probe).await?;
        }
        let mut counts = [0u64; 5];
        let persons = self
            .expire_persons(cx, cutoff, held, &ch, probe, &mut counts)
            .await?;
        counts[0] = persons;
        counts[2] += self.expire_links(cx, cutoff, held, &ch, probe).await?;
        counts[3] += self.expire_members(cx, cutoff, held, &ch, probe).await?;
        counts[4] += self.expire_accounts(cx, cutoff, &ch, probe).await?;
        for (store, n) in [
            ("analytics.person", counts[0]),
            ("analytics.person_merge", counts[1]),
            ("analytics.identity_link", counts[2]),
            ("analytics.account_member", counts[3]),
            ("analytics.account", counts[4]),
        ] {
            report.add(RULE_IDENTITIES, store, n);
        }
        Ok(())
    }

    /// Runs the obligation a page committed (nothing when it was parked or no ClickHouse is
    /// configured): the `is_deleted` rows, with no transaction open.
    async fn settle(
        &self,
        pending: Option<Pending>,
        ch: &Ch,
        cx: &PrivacyCtx,
        probe: &ExpireProbe,
    ) -> Result<(), PrivacyError> {
        if let (Some(pending), Some((ch, database))) = (pending, ch) {
            pending
                .execute(&self.service.deps.db, &cx.ctx, ch, database, probe)
                .await?;
        }
        Ok(())
    }

    /// Persons older than the cutoff, with their links, memberships and merge audit.
    /// Returns the persons deleted; `counts` receives merges `[1]`, links `[2]` and members `[3]`.
    async fn expire_persons(
        &self,
        cx: &PrivacyCtx,
        cutoff: Timestamp,
        held: &std::collections::BTreeSet<Uuid>,
        ch: &Ch,
        probe: &ExpireProbe,
        counts: &mut [u64; 5],
    ) -> Result<u64, PrivacyError> {
        let deps = &self.service.deps;
        let mut deleted = 0;
        let mut after = Uuid::nil();
        loop {
            let mut tx = Tx::begin(&deps.db, SCHEMA, &cx.ctx)
                .await
                .map_err(unavailable)?;
            crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
            let rows = sqlx::query(
                "SELECT person_id, namespace FROM analytics.person
                  WHERE person_id > $1 AND COALESCE(last_seen_at, first_seen) < $2
                  ORDER BY person_id LIMIT $3",
            )
            .bind(after)
            .bind(cutoff)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(store_error)?;
            let Some(last) = rows.last() else {
                return Ok(deleted);
            };
            after = last.try_get("person_id").map_err(store_error)?;
            let full = i64::try_from(rows.len()).unwrap_or(0) == PAGE;
            let mut candidates = Vec::new();
            let mut namespaces = Vec::new();
            for row in &rows {
                let id: Uuid = row.try_get("person_id").map_err(store_error)?;
                if !held.contains(&id) {
                    candidates.push(id);
                    namespaces.push(row.try_get::<String, _>("namespace").map_err(store_error)?);
                }
            }
            if !candidates.is_empty() {
                lock_namespaces(&mut tx, namespaces.iter().map(String::as_str))
                    .await
                    .map_err(unavailable)?;
                // Re-checked under the lock: the identity job may have seen the person again.
                let deleted_rows: Vec<(Uuid, String, String)> = sqlx::query_as(
                    "DELETE FROM analytics.person
                      WHERE person_id = ANY($1) AND COALESCE(last_seen_at, first_seen) < $2
                  RETURNING person_id, namespace, user_id",
                )
                .bind(&candidates)
                .bind(cutoff)
                .fetch_all(&mut *tx)
                .await
                .map_err(store_error)?;
                let users: Vec<String> = deleted_rows
                    .iter()
                    .map(|(_, ns, user)| identifiers::value(ns, user))
                    .collect();
                self.forget_identifiers(&mut tx, identifiers::USER, &users)
                    .await?;
                let gone: Vec<Uuid> = deleted_rows.into_iter().map(|(id, _, _)| id).collect();
                let links = sqlx::query(
                    "DELETE FROM analytics.identity_link WHERE person_id = ANY($1)
                  RETURNING namespace, anonymous_id",
                )
                .bind(&gone)
                .fetch_all(&mut *tx)
                .await
                .map_err(store_error)?;
                let members =
                    sqlx::query("DELETE FROM analytics.account_member WHERE person_id = ANY($1)")
                        .bind(&gone)
                        .execute(&mut *tx)
                        .await
                        .map_err(store_error)?
                        .rows_affected();
                let merges = sqlx::query(
                    "DELETE FROM analytics.person_merge WHERE from_person = ANY($1) OR to_person = ANY($1)",
                )
                .bind(&gone)
                .execute(&mut *tx)
                .await
                .map_err(store_error)?
                .rows_affected();
                let pending = if ch.is_some() && !gone.is_empty() {
                    let mut ids = gone.clone();
                    for link in &links {
                        let ns: String = link.try_get("namespace").map_err(store_error)?;
                        let anon: String = link.try_get("anonymous_id").map_err(store_error)?;
                        ids.push(person_id_for_anonymous(&ns, &anon));
                    }
                    Some(obligation::record(&mut tx, Work::Persons(ids), probe.timing).await?)
                } else {
                    None
                };
                tx.commit().await.map_err(unavailable)?;
                deleted += gone.len() as u64;
                counts[1] += merges;
                counts[2] += links.len() as u64;
                counts[3] += members;
                self.settle(pending, ch, cx, probe).await?;
            }
            if !full {
                return Ok(deleted);
            }
        }
    }

    /// Identity links whose own activity is older than the cutoff (a device of a person who is
    /// still active). Returns the links deleted.
    async fn expire_links(
        &self,
        cx: &PrivacyCtx,
        cutoff: Timestamp,
        held: &std::collections::BTreeSet<Uuid>,
        ch: &Ch,
        probe: &ExpireProbe,
    ) -> Result<u64, PrivacyError> {
        let deps = &self.service.deps;
        let mut deleted = 0;
        let (mut after_ns, mut after_id) = (String::new(), String::new());
        loop {
            let mut tx = Tx::begin(&deps.db, SCHEMA, &cx.ctx)
                .await
                .map_err(unavailable)?;
            crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
            let rows = sqlx::query(
                "SELECT namespace, anonymous_id, person_id FROM analytics.identity_link
                  WHERE (namespace, anonymous_id) > ($1, $2)
                    AND COALESCE(last_seen_at, first_seen) < $3
                  ORDER BY namespace, anonymous_id LIMIT $4",
            )
            .bind(&after_ns)
            .bind(&after_id)
            .bind(cutoff)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(store_error)?;
            let Some(last) = rows.last() else {
                return Ok(deleted);
            };
            after_ns = last.try_get("namespace").map_err(store_error)?;
            after_id = last.try_get("anonymous_id").map_err(store_error)?;
            let full = i64::try_from(rows.len()).unwrap_or(0) == PAGE;
            let mut namespaces = Vec::new();
            let mut anon_ns = Vec::new();
            let mut anon_ids = Vec::new();
            for row in &rows {
                let ns: String = row.try_get("namespace").map_err(store_error)?;
                let anon: String = row.try_get("anonymous_id").map_err(store_error)?;
                let person: Uuid = row.try_get("person_id").map_err(store_error)?;
                if held.contains(&person) || held.contains(&person_id_for_anonymous(&ns, &anon)) {
                    continue;
                }
                namespaces.push(ns.clone());
                anon_ns.push(ns);
                anon_ids.push(anon);
            }
            if !anon_ids.is_empty() {
                lock_namespaces(&mut tx, namespaces.iter().map(String::as_str))
                    .await
                    .map_err(unavailable)?;
                let gone = sqlx::query(
                    "DELETE FROM analytics.identity_link l
                      USING unnest($1::text[], $2::text[]) AS t(ns, anon)
                      WHERE l.namespace = t.ns AND l.anonymous_id = t.anon
                        AND COALESCE(l.last_seen_at, l.first_seen) < $3
                  RETURNING l.namespace, l.anonymous_id",
                )
                .bind(&anon_ns)
                .bind(&anon_ids)
                .bind(cutoff)
                .fetch_all(&mut *tx)
                .await
                .map_err(store_error)?;
                let pending = if ch.is_some() && !gone.is_empty() {
                    let mut ids = Vec::with_capacity(gone.len());
                    for row in &gone {
                        let ns: String = row.try_get("namespace").map_err(store_error)?;
                        let anon: String = row.try_get("anonymous_id").map_err(store_error)?;
                        ids.push(person_id_for_anonymous(&ns, &anon));
                    }
                    Some(obligation::record(&mut tx, Work::Persons(ids), probe.timing).await?)
                } else {
                    None
                };
                tx.commit().await.map_err(unavailable)?;
                deleted += gone.len() as u64;
                self.settle(pending, ch, cx, probe).await?;
            }
            if !full {
                return Ok(deleted);
            }
        }
    }

    /// Memberships whose `last_seen` is older than the cutoff.
    async fn expire_members(
        &self,
        cx: &PrivacyCtx,
        cutoff: Timestamp,
        held: &std::collections::BTreeSet<Uuid>,
        ch: &Ch,
        probe: &ExpireProbe,
    ) -> Result<u64, PrivacyError> {
        let deps = &self.service.deps;
        let mut deleted = 0;
        let mut after = (String::new(), String::new(), Uuid::nil());
        loop {
            let mut tx = Tx::begin(&deps.db, SCHEMA, &cx.ctx)
                .await
                .map_err(unavailable)?;
            crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
            let rows = sqlx::query(
                "SELECT namespace, account_id, person_id FROM analytics.account_member
                  WHERE (namespace, account_id, person_id) > ($1, $2, $3) AND last_seen < $4
                  ORDER BY namespace, account_id, person_id LIMIT $5",
            )
            .bind(&after.0)
            .bind(&after.1)
            .bind(after.2)
            .bind(cutoff)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(store_error)?;
            let Some(last) = rows.last() else {
                return Ok(deleted);
            };
            after = (
                last.try_get("namespace").map_err(store_error)?,
                last.try_get("account_id").map_err(store_error)?,
                last.try_get("person_id").map_err(store_error)?,
            );
            let full = i64::try_from(rows.len()).unwrap_or(0) == PAGE;
            let mut keys: Vec<(String, String, Uuid)> = Vec::new();
            for row in &rows {
                let person: Uuid = row.try_get("person_id").map_err(store_error)?;
                if !held.contains(&person) {
                    keys.push((
                        row.try_get("namespace").map_err(store_error)?,
                        row.try_get("account_id").map_err(store_error)?,
                        person,
                    ));
                }
            }
            if !keys.is_empty() {
                lock_namespaces(&mut tx, keys.iter().map(|k| k.0.as_str()))
                    .await
                    .map_err(unavailable)?;
                let ns: Vec<&str> = keys.iter().map(|k| k.0.as_str()).collect();
                let accounts: Vec<&str> = keys.iter().map(|k| k.1.as_str()).collect();
                let people: Vec<Uuid> = keys.iter().map(|k| k.2).collect();
                let gone = sqlx::query(
                    "DELETE FROM analytics.account_member m
                      USING unnest($1::text[], $2::text[], $3::uuid[]) AS t(ns, acct, person)
                      WHERE m.namespace = t.ns AND m.account_id = t.acct AND m.person_id = t.person
                        AND m.last_seen < $4
                  RETURNING m.namespace, m.account_id, m.person_id",
                )
                .bind(&ns)
                .bind(&accounts)
                .bind(&people)
                .bind(cutoff)
                .fetch_all(&mut *tx)
                .await
                .map_err(store_error)?;
                let pending = if ch.is_some() && !gone.is_empty() {
                    let mut tuples = Vec::new();
                    for row in &gone {
                        let ns: String = row.try_get("namespace").map_err(store_error)?;
                        let account: String = row.try_get("account_id").map_err(store_error)?;
                        let person: Uuid = row.try_get("person_id").map_err(store_error)?;
                        tuples.push((ns, account, person));
                    }
                    Some(obligation::record(&mut tx, Work::Members(tuples), probe.timing).await?)
                } else {
                    None
                };
                tx.commit().await.map_err(unavailable)?;
                deleted += gone.len() as u64;
                self.settle(pending, ch, cx, probe).await?;
            }
            if !full {
                return Ok(deleted);
            }
        }
    }

    /// Accounts without members that were not updated since the cutoff.
    async fn expire_accounts(
        &self,
        cx: &PrivacyCtx,
        cutoff: Timestamp,
        ch: &Ch,
        probe: &ExpireProbe,
    ) -> Result<u64, PrivacyError> {
        let deps = &self.service.deps;
        let mut deleted = 0;
        loop {
            let mut tx = Tx::begin(&deps.db, SCHEMA, &cx.ctx)
                .await
                .map_err(unavailable)?;
            crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
            let namespaces: Vec<String> = sqlx::query_scalar(
                "SELECT DISTINCT namespace FROM analytics.account a
                  WHERE updated_at < $1
                    AND NOT EXISTS (SELECT 1 FROM analytics.account_member m
                                     WHERE m.namespace = a.namespace AND m.account_id = a.account_id)",
            )
            .bind(cutoff)
            .fetch_all(&mut *tx)
            .await
            .map_err(store_error)?;
            if namespaces.is_empty() {
                return Ok(deleted);
            }
            lock_namespaces(&mut tx, namespaces.iter().map(String::as_str))
                .await
                .map_err(unavailable)?;
            let gone = sqlx::query(
                "DELETE FROM analytics.account a
                  WHERE (a.namespace, a.account_id) IN (
                        SELECT namespace, account_id FROM analytics.account x
                         WHERE x.updated_at < $1
                           AND NOT EXISTS (SELECT 1 FROM analytics.account_member m
                                            WHERE m.namespace = x.namespace AND m.account_id = x.account_id)
                         ORDER BY namespace, account_id LIMIT $2)
                  RETURNING a.namespace, a.account_id",
            )
            .bind(cutoff)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(store_error)?;
            if gone.is_empty() {
                return Ok(deleted);
            }
            let mut pairs = Vec::new();
            for row in &gone {
                let ns: String = row.try_get("namespace").map_err(store_error)?;
                let account: String = row.try_get("account_id").map_err(store_error)?;
                pairs.push((ns, account));
            }
            let accounts: Vec<String> = (pairs.iter())
                .map(|(ns, account)| identifiers::value(ns, account))
                .collect();
            self.forget_identifiers(&mut tx, identifiers::ACCOUNT, &accounts)
                .await?;
            let pending = if ch.is_some() {
                Some(obligation::record(&mut tx, Work::Accounts(pairs), probe.timing).await?)
            } else {
                None
            };
            tx.commit().await.map_err(unavailable)?;
            deleted += gone.len() as u64;
            self.settle(pending, ch, cx, probe).await?;
            if i64::try_from(gone.len()).unwrap_or(0) < PAGE {
                return Ok(deleted);
            }
        }
    }
}

async fn next_version(tx: &mut Tx) -> Result<i64, PrivacyError> {
    sqlx::query_scalar("SELECT nextval('analytics.identity_seq')")
        .fetch_one(&mut **tx)
        .await
        .map_err(store_error)
}
