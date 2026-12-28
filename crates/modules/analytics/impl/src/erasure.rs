//! Erasure (plan DT3 D23, ADR-0061 "Erasure", ADR-0068, ADR-0019): [`AnalyticsPrivacy::erase`] and
//! the two jobs that finish it.
//!
//! 1. `erase` expands the subject ([`IdentityService::expand_subject`]'s walk), and in **one
//!    Postgres transaction** takes [`lock_namespaces`] for the expanded namespaces (the lock the
//!    identity job takes, review M6), writes tombstones for every user id, anonymous id, email and
//!    person id, deletes the identity rows, and records the request in `analytics.erasure_request`
//!    with the person ids (a re-run reads them back: the links that led to them are gone). After
//!    the commit the person ids go into ClickHouse `erased_subjects`, which blocks the exposure
//!    view, the reconciler and imports for 60 days. The ClickHouse deletes are **not immediate**:
//!    they are reported `pending` (until the request's creation plus 30 days) until the weekly job
//!    has run, so SV7 keeps the request open. Consent records stay (`Retained`, ADR-0068).
//! 2. `analytics.erasure_delete` (weekly) runs the lightweight deletes on `events`, `sessions`,
//!    `experiment_exposures` and `identify_pii_queue`, and writes `is_deleted` rows (a new
//!    `version` from `identity_seq`) for `persons`, `person_overrides`, `identity_links` and
//!    `account_members`, then marks the requests.
//! 3. `analytics.erasure_purge` (weekly; ADR-0061 said monthly, see its DT3b note) physically
//!    removes what the lightweight deletes only masked: `ALTER TABLE … APPLY DELETED MASK` on
//!    every partition that still holds masked rows older than 14 days (it rewrites the parts
//!    without the masked rows; a merge would do the same eventually, this bounds it), and
//!    `ALTER TABLE … DELETE` for the `is_deleted` versions of the identity tables, then marks the
//!    requests.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use futures_core::future::BoxFuture;
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;
use wrapt_analytics_api::{AnalyticsError, ExpandedSubject, SubjectIdentifiers, email_hmac};
use wrapt_analytics_ingest::ids::{person_id_for_anonymous, person_id_for_user};
use wrapt_clickhouse::ClickHouse;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, StaticSchedule};
use wrapt_privacy_api::{
    EraseAction, EraseReport, PrivacyCtx, PrivacyError, SubjectIdentifiers as C15Subject,
};

use crate::ENABLED;
use crate::SCHEMA;
use crate::dedupe::{database, job, schedule};
use crate::identity::{TombstoneKind, insert_tombstone, lock_namespaces};
use crate::privacy::{AnalyticsPrivacy, authorize, store_error, unavailable};
use crate::service::{AnalyticsDeps, unavailable as service_error};

/// The kind of the weekly delete job.
pub const ERASURE_DELETE_KIND: &str = "analytics.erasure_delete";
/// The kind of the weekly purge job.
pub const ERASURE_PURGE_KIND: &str = "analytics.erasure_purge";
/// How long ClickHouse deletes may stay pending before SV7 gives up waiting (ADR-0068).
pub const PENDING_DAYS: i64 = 30;
/// A lightweight-deleted row is left to the merges for this long before the purge forces it.
pub const PURGE_AFTER_DAYS: i64 = 14;
/// Person ids per ClickHouse statement.
const CHUNK: usize = 500;

/// The ClickHouse tables with `person_id` whose rows are removed by lightweight `DELETE`.
pub(crate) const DELETE_TABLES: [&str; 4] = [
    "events",
    "sessions",
    "experiment_exposures",
    "identify_pii_queue",
];

/// The store name of a ClickHouse table in registry entries, findings and reports.
pub(crate) fn ch_store(table: &str) -> String {
    format!("clickhouse:analytics.{table}")
}

/// `'id','id'` for a ClickHouse `IN (...)` list. Ids are UUIDs, so nothing needs escaping.
pub(crate) fn uuid_list<'a>(ids: impl IntoIterator<Item = &'a Uuid>) -> String {
    ids.into_iter()
        .map(|id| format!("'{id}'"))
        .collect::<Vec<_>>()
        .join(",")
}

/// A ClickHouse string literal.
pub(crate) fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
}

fn secs(ts: Timestamp) -> i64 {
    ts.as_jiff().as_second()
}

fn plus_days(ts: Timestamp, days: i64) -> Timestamp {
    Timestamp::from_jiff(
        ts.as_jiff()
            .checked_add(jiff::SignedDuration::from_hours(24 * days))
            .unwrap_or(ts.as_jiff()),
    )
}

/// How an erasure attempt under the locks ended.
enum Locked {
    Done(Outcome),
    /// An expired CRM sync claim was recovered: the erasure starts over.
    Retry,
}

/// What the Postgres half of an erasure did.
struct Outcome {
    request: Uuid,
    persons: BTreeSet<Uuid>,
    anonymous_ids: BTreeSet<String>,
    created: Timestamp,
    clickhouse_done: bool,
    /// The CRM keys recorded on the request (D20): HMACs of the subject's emails and `P-n` keys.
    email_hmacs: BTreeSet<String>,
    person_keys: BTreeSet<String>,
    persons_deleted: u64,
    links_deleted: u64,
    members_deleted: u64,
    merges_deleted: u64,
    identifications_deleted: u64,
}

/// The request id when SV7 gave none: a stable digest of the person ids.
fn derived_request(persons: &BTreeSet<Uuid>) -> Uuid {
    let mut hash = Sha256::new();
    hash.update(b"harness/analytics/erasure/");
    for p in persons {
        hash.update(p.as_bytes());
    }
    let digest = hash.finalize();
    Uuid::from_slice(&digest[..16]).unwrap_or_default()
}

impl AnalyticsPrivacy {
    /// The analytics identifiers of a C15 subject (see the module documentation of
    /// [`crate::privacy`] for the mapping).
    pub(crate) async fn subject_of(
        &self,
        cx: &PrivacyCtx,
        s: &C15Subject,
    ) -> Result<SubjectIdentifiers, PrivacyError> {
        let mut out = crate::privacy_subject::from_subject(s);
        if s.user_ids.is_empty() && s.visitor_ids.is_empty() {
            return Ok(out);
        }
        let mut tx = Tx::begin(&self.service.deps.db, SCHEMA, &cx.ctx)
            .await
            .map_err(unavailable)?;
        let namespaces: Vec<String> = sqlx::query_scalar(
            "SELECT namespace FROM analytics.property UNION SELECT namespace FROM analytics.person
              UNION SELECT namespace FROM analytics.identity_link",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(store_error)?;
        drop(tx);
        for ns in namespaces {
            if !s.user_ids.is_empty() {
                out.user_ids.entry(ns.clone()).or_insert_with(|| {
                    s.user_ids
                        .iter()
                        .map(|u| u.hyphenated().to_string())
                        .collect()
                });
            }
            if !s.visitor_ids.is_empty() {
                out.anonymous_ids
                    .entry(ns)
                    .or_insert_with(|| s.visitor_ids.clone());
            }
        }
        Ok(out)
    }

    /// The CRM keys of a subject (D20): the HMAC of each email (none without a pepper) and the
    /// `P-n` references.
    pub(crate) fn crm_keys<'a>(
        &self,
        emails: impl IntoIterator<Item = &'a str>,
        refs: &[String],
    ) -> (BTreeSet<String>, BTreeSet<String>) {
        let hmacs = emails
            .into_iter()
            .filter_map(|e| email_hmac(e, self.email_pepper.as_deref()))
            .collect();
        let keys = refs
            .iter()
            .map(|r| r.trim().to_owned())
            .filter(|r| !r.is_empty())
            .collect();
        (hmacs, keys)
    }

    /// Steps 1 and 2 of [`AnalyticsPrivacy::erase`]: one transaction under the namespace locks.
    async fn erase_postgres(
        &self,
        cx: &PrivacyCtx,
        subject: &SubjectIdentifiers,
    ) -> Result<Outcome, PrivacyError> {
        let deps = &self.service.deps;
        let now = cx.ctx.now();
        // The locks depend on what the walk finds, and the walk must run under them: start with
        // none, and when the walk reaches a namespace that is not locked, redo it with more.
        let mut locked: BTreeSet<String> = BTreeSet::new();
        let mut takeovers = 0usize;
        loop {
            let mut tx = Tx::begin(&deps.db, SCHEMA, &cx.ctx)
                .await
                .map_err(unavailable)?;
            crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
            lock_namespaces(&mut tx, locked.iter().map(String::as_str))
                .await
                .map_err(unavailable)?;
            let expanded: ExpandedSubject = self
                .service
                .walk(&mut tx, subject)
                .await
                .map_err(|_| unavailable("the identity walk failed"))?;
            if !expanded.namespaces.is_subset(&locked) {
                locked.extend(expanded.namespaces);
                tx.rollback().await.map_err(unavailable)?;
                continue;
            }
            match self.erase_locked(cx, tx, expanded, subject, now).await? {
                Locked::Done(outcome) => return Ok(outcome),
                // An expired CRM sync claim was recovered with no transaction open: start over.
                Locked::Retry => {
                    takeovers += 1;
                    if takeovers > crate::crm_sync::claim::ERASURE_TAKEOVERS {
                        return Err(unavailable("the CRM sync claim keeps changing"));
                    }
                }
            }
        }
    }

    async fn erase_locked(
        &self,
        cx: &PrivacyCtx,
        mut tx: Tx,
        expanded: ExpandedSubject,
        subject: &SubjectIdentifiers,
        now: Timestamp,
    ) -> Result<Locked, PrivacyError> {
        // D20: the sync must not write the erased keys back. Taking the cursor row lock waits for
        // a run of an older release (it holds the row for its whole run) and queues every new
        // claim behind this erasure; a run or cleanup of this release holds a claim row instead
        // (plan `db-external-calls-analytics` D1.7), which is read next.
        sqlx::query("SET LOCAL statement_timeout = '120s'")
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        crate::crm_sync::lock_cursor(&mut tx, now)
            .await
            .map_err(|_| unavailable("the CRM sync lock failed"))?;
        // A live claim: keep the transaction and the lock (new claims queue behind it, so the
        // erasure is not starved) and look again, until the claim is gone or the budget ends. No
        // holder needs the cursor lock after its claim transaction, so this cannot form a cycle.
        let deadline = tokio::time::Instant::now() + crate::crm_sync::claim::ERASURE_BUDGET;
        loop {
            let expired = crate::crm_sync::claim::peek(&mut tx)
                .await
                .map_err(|_| unavailable("the CRM sync claim lookup failed"))?;
            match expired {
                None => break,
                Some(true) => {
                    // The holder is dead. Without ClickHouse in this process it cannot be settled
                    // (and no sync ran here): the row does not hold the erasure back.
                    let Some(ch) = self.service.deps.clickhouse.clone() else {
                        break;
                    };
                    tx.rollback().await.map_err(unavailable)?;
                    crate::crm_sync::claim::recover_expired(
                        &self.service.deps.db,
                        &ch,
                        &cx.ctx,
                        crate::sessions::lock::LeaseTiming::default(),
                    )
                    .await
                    .map_err(|_| unavailable("the CRM sync claim could not be recovered"))?;
                    return Ok(Locked::Retry);
                }
                Some(false) => {
                    if tokio::time::Instant::now() >= deadline {
                        return Err(unavailable("the CRM sync is in flight"));
                    }
                    tokio::time::sleep(crate::crm_sync::claim::ERASURE_POLL).await;
                }
            }
        }
        let mut persons = expanded.person_ids.clone();
        let stored = match cx.request {
            Some(request) => sqlx::query(
                "SELECT person_ids, created_at, clickhouse_done_at FROM analytics.erasure_request
                  WHERE request_id = $1 FOR UPDATE",
            )
            .bind(request)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?,
            None => None,
        };
        let mut previous: Option<(BTreeSet<Uuid>, Timestamp, bool)> = None;
        if let Some(row) = &stored {
            let ids: Vec<Uuid> = row.try_get("person_ids").map_err(unavailable)?;
            let created: Timestamp = row.try_get("created_at").map_err(unavailable)?;
            let done: Option<Timestamp> = row.try_get("clickhouse_done_at").map_err(unavailable)?;
            persons.extend(ids.iter().copied());
            previous = Some((ids.into_iter().collect(), created, done.is_some()));
        }
        let request = cx.request.unwrap_or_else(|| derived_request(&persons));

        // Tombstones first: they stop the identity job whatever happens next.
        for (ns, users) in &expanded.user_ids {
            for user in users {
                insert_tombstone(&mut tx, TombstoneKind::UserId, ns, user, now)
                    .await
                    .map_err(unavailable)?;
                let pid = person_id_for_user(ns, user).to_string();
                insert_tombstone(&mut tx, TombstoneKind::PersonId, ns, &pid, now)
                    .await
                    .map_err(unavailable)?;
            }
        }
        let mut anonymous_ids = BTreeSet::new();
        for (ns, anons) in &expanded.anonymous_ids {
            for anon in anons {
                anonymous_ids.insert(anon.clone());
                insert_tombstone(&mut tx, TombstoneKind::AnonymousId, ns, anon, now)
                    .await
                    .map_err(unavailable)?;
                let pid = person_id_for_anonymous(ns, anon).to_string();
                insert_tombstone(&mut tx, TombstoneKind::PersonId, ns, &pid, now)
                    .await
                    .map_err(unavailable)?;
            }
        }
        for email in &expanded.emails {
            insert_tombstone(&mut tx, TombstoneKind::Email, "", email, now)
                .await
                .map_err(unavailable)?;
        }

        // The identity rows. Accounts are companies and stay.
        let ids: Vec<Uuid> = persons.iter().copied().collect();
        let link_ns: Vec<String> = expanded
            .anonymous_ids
            .iter()
            .flat_map(|(ns, anons)| anons.iter().map(|_| ns.clone()))
            .collect();
        let link_ids: Vec<String> = expanded
            .anonymous_ids
            .values()
            .flat_map(|anons| anons.iter().cloned())
            .collect();
        let persons_deleted = sqlx::query("DELETE FROM analytics.person WHERE person_id = ANY($1)")
            .bind(&ids)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
        let users: Vec<String> = (expanded.user_ids.iter())
            .flat_map(|(ns, users)| users.iter().map(|u| crate::identifiers::value(ns, u)))
            .collect();
        self.forget_identifiers(&mut tx, crate::identifiers::USER, &users)
            .await?;
        let links_deleted = sqlx::query(
            "DELETE FROM analytics.identity_link
              WHERE person_id = ANY($1)
                 OR (namespace, anonymous_id) IN (SELECT * FROM unnest($2::text[], $3::text[]))",
        )
        .bind(&ids)
        .bind(&link_ns)
        .bind(&link_ids)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        let members_deleted =
            sqlx::query("DELETE FROM analytics.account_member WHERE person_id = ANY($1)")
                .bind(&ids)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
        let merges_deleted = sqlx::query(
            "DELETE FROM analytics.person_merge WHERE from_person = ANY($1) OR to_person = ANY($1)",
        )
        .bind(&ids)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        // The hand-off records of Web Analytics (DT5c D4): keyed by the person.
        let identifications_deleted =
            sqlx::query("DELETE FROM analytics.identification WHERE person_id = ANY($1)")
                .bind(&ids)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();

        // The request ledger. A larger person set than before reopens the ClickHouse work.
        let (created, clickhouse_done) = match &previous {
            Some((before, created, done)) if *before == persons => (*created, *done),
            Some((_, created, _)) => {
                sqlx::query(
                    "UPDATE analytics.erasure_request
                        SET person_ids = $2, clickhouse_done_at = NULL, purge_done_at = NULL
                      WHERE request_id = $1",
                )
                .bind(request)
                .bind(&ids)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                (*created, false)
            }
            None => {
                sqlx::query(
                    "INSERT INTO analytics.erasure_request (request_id, person_ids, created_at)
                     VALUES ($1, $2, $3)
                     ON CONFLICT (request_id) DO UPDATE SET person_ids = EXCLUDED.person_ids",
                )
                .bind(request)
                .bind(&ids)
                .bind(now)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                (now, false)
            }
        };
        // D20: the subject's CRM keys, merged into what an earlier run of the request recorded. A
        // key that is new reopens the physical removal.
        let (new_hmacs, new_keys) = self.crm_keys(
            expanded
                .emails
                .iter()
                .map(String::as_str)
                .chain(subject.emails.iter().map(String::as_str)),
            &subject.crm_person_refs,
        );
        let recorded = sqlx::query(
            "UPDATE analytics.erasure_request SET
                    purge_done_at = CASE WHEN EXISTS (SELECT 1 FROM unnest($2::text[]) k WHERE k <> ALL (email_hmacs))
                                           OR EXISTS (SELECT 1 FROM unnest($3::text[]) k WHERE k <> ALL (person_keys))
                                         THEN NULL ELSE purge_done_at END,
                    email_hmacs = ARRAY(SELECT DISTINCT k FROM unnest(email_hmacs || $2::text[]) k ORDER BY k),
                    person_keys = ARRAY(SELECT DISTINCT k FROM unnest(person_keys || $3::text[]) k ORDER BY k)
              WHERE request_id = $1
          RETURNING email_hmacs, person_keys",
        )
        .bind(request)
        .bind(new_hmacs.iter().cloned().collect::<Vec<_>>())
        .bind(new_keys.iter().cloned().collect::<Vec<_>>())
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let email_hmacs: BTreeSet<String> = recorded
            .try_get::<Vec<String>, _>("email_hmacs")
            .map_err(unavailable)?
            .into_iter()
            .collect();
        let person_keys: BTreeSet<String> = recorded
            .try_get::<Vec<String>, _>("person_keys")
            .map_err(unavailable)?
            .into_iter()
            .collect();
        // The rows go in the same step, before the commit: a ClickHouse that fails rolls the
        // request back, and the sync cannot write the keys back: no claim of this release
        // existed when the lookup above ended and none can start while this transaction holds
        // the cursor row (D20; an older release's run is excluded by the row lock itself).
        if let Some(ch) = &self.service.deps.clickhouse
            && let Some(dim) = ch.databases().get("dim")
        {
            tombstone_person_email(ch, dim, &email_hmacs, &person_keys, now).await?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(Locked::Done(Outcome {
            request,
            persons,
            anonymous_ids,
            created,
            clickhouse_done,
            email_hmacs,
            person_keys,
            persons_deleted,
            links_deleted,
            members_deleted,
            merges_deleted,
            identifications_deleted,
        }))
    }

    /// `erase`: see the module documentation.
    pub(crate) async fn erase_subject(
        &self,
        cx: &PrivacyCtx,
        s: &C15Subject,
    ) -> Result<EraseReport, PrivacyError> {
        authorize(cx)?;
        let mut report = EraseReport::new();
        let subject = self.subject_of(cx, s).await?;
        if subject.emails.is_empty()
            && subject.user_ids.is_empty()
            && subject.anonymous_ids.is_empty()
        {
            // Names, handles, Stripe ids and unresolved CRM references identify no analytics
            // person; nothing is held under them.
            return Ok(report);
        }
        // A configured ClickHouse that is down fails the run before anything is committed.
        let clickhouse = match &self.service.deps.clickhouse {
            Some(ch) => {
                ch.ping()
                    .await
                    .map_err(|_| unavailable("the analytics ClickHouse is not reachable"))?;
                database(ch, "erasure").map(|db| (ch.clone(), db))
            }
            None => None,
        };
        let done = self.erase_postgres(cx, &subject).await?;
        report.add(
            "analytics.person",
            EraseAction::Deleted,
            done.persons_deleted,
        );
        report.add(
            "analytics.identity_link",
            EraseAction::Deleted,
            done.links_deleted,
        );
        report.add(
            "analytics.account_member",
            EraseAction::Deleted,
            done.members_deleted,
        );
        report.add(
            "analytics.person_merge",
            EraseAction::Deleted,
            done.merges_deleted,
        );
        report.add(
            "analytics.identification",
            EraseAction::Deleted,
            done.identifications_deleted,
        );
        let Some((ch, db)) = clickhouse else {
            return Ok(report);
        };
        block_replays(&ch, &db, &done.persons, cx.ctx.now()).await?;
        let consent = consent_records(&ch, &db, &done.anonymous_ids).await?;
        report.add(
            ch_store("consent_records"),
            EraseAction::Retained {
                reason:
                    "proof of consent, kept for the legal obligation of ADR-0068 (GDPR Art. 7(1))"
                        .to_owned(),
            },
            consent,
        );
        if let Some(dim) = ch.databases().get("dim") {
            // The rows are tombstoned already; they leave the disk with the weekly purge.
            let rows =
                person_email_rows(&ch, dim, &done.email_hmacs, &done.person_keys, false).await?;
            report.add_pending(
                "clickhouse:dim.person_email",
                rows,
                Some(plus_days(done.created, PENDING_DAYS)),
            );
        }
        if !done.clickhouse_done {
            let until = Some(plus_days(done.created, PENDING_DAYS));
            for (store, count) in pending_counts(&ch, &db, &done.persons).await? {
                report.add_pending(store, count, until);
            }
        }
        tracing::info!(
            counter = "analytics.erasure",
            request = %done.request,
            persons = done.persons.len(),
            "analytics erasure recorded"
        );
        Ok(report)
    }
}

/// `'a','b'` for a ClickHouse `IN (...)` list of strings.
fn string_list<'a>(items: impl IntoIterator<Item = &'a String>) -> String {
    items
        .into_iter()
        .map(|i| literal(i))
        .collect::<Vec<_>>()
        .join(",")
}

/// `WHERE` conditions that match `dim.person_email` rows of these keys, one per chunk of at most
/// [`CHUNK`] keys.
fn person_email_conditions(hmacs: &BTreeSet<String>, keys: &BTreeSet<String>) -> Vec<String> {
    let hmacs: Vec<&String> = hmacs.iter().collect();
    let keys: Vec<&String> = keys.iter().collect();
    let mut out: Vec<String> = hmacs
        .chunks(CHUNK)
        .map(|c| format!("email_hmac IN ({})", string_list(c.iter().copied())))
        .collect();
    out.extend(
        keys.chunks(CHUNK)
            .map(|c| format!("person_key IN ({})", string_list(c.iter().copied()))),
    );
    out
}

/// D20: `is_deleted` rows for the live `dim.person_email` rows of the subject's keys, each with
/// a version above the row's own and the clock's, so they win over the sync's rows.
pub(crate) async fn tombstone_person_email(
    ch: &ClickHouse,
    dim: &str,
    hmacs: &BTreeSet<String>,
    keys: &BTreeSet<String>,
    now: Timestamp,
) -> Result<(), PrivacyError> {
    let micros = now.as_jiff().as_microsecond().max(0);
    for condition in person_email_conditions(hmacs, keys) {
        ch.execute(&format!(
            "INSERT INTO `{dim}`.person_email (email_hmac, person_id, person_key, version, is_deleted)
             SELECT email_hmac, argMax(person_id, version), argMax(person_key, version),
                    greatest(toUInt64({micros}), max(version) + 1), toUInt8(1)
               FROM `{dim}`.person_email WHERE {condition}
              GROUP BY email_hmac HAVING argMax(is_deleted, version) = 0"
        ))
        .await
        .map_err(unavailable)?;
    }
    Ok(())
}

/// The `dim.person_email` rows of the keys: the live ones (`FINAL`) or every physical row.
pub(crate) async fn person_email_rows(
    ch: &ClickHouse,
    dim: &str,
    hmacs: &BTreeSet<String>,
    keys: &BTreeSet<String>,
    live_only: bool,
) -> Result<u64, PrivacyError> {
    let mut total = 0;
    for condition in person_email_conditions(hmacs, keys) {
        let sql = if live_only {
            format!(
                "SELECT count() FROM `{dim}`.person_email FINAL WHERE is_deleted = 0 AND {condition}"
            )
        } else {
            format!("SELECT count() FROM `{dim}`.person_email WHERE {condition}")
        };
        total += scalar(ch, &sql).await?;
    }
    Ok(total)
}

/// Physically deletes the `dim.person_email` rows of the keys (the purge, D20).
async fn purge_person_email(
    ch: &ClickHouse,
    dim: &str,
    hmacs: &BTreeSet<String>,
    keys: &BTreeSet<String>,
) -> Result<(), AnalyticsError> {
    for condition in person_email_conditions(hmacs, keys) {
        exec(
            ch,
            &format!(
                "ALTER TABLE `{dim}`.person_email DELETE WHERE {condition} SETTINGS mutations_sync = 2"
            ),
        )
        .await?;
    }
    Ok(())
}

/// The CRM keys recorded on these requests.
async fn request_keys(
    deps: &AnalyticsDeps,
    cx: &Ctx,
    requests: &[Uuid],
) -> Result<(BTreeSet<String>, BTreeSet<String>), AnalyticsError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
        .await
        .map_err(service_error)?;
    let rows = sqlx::query(
        "SELECT email_hmacs, person_keys FROM analytics.erasure_request WHERE request_id = ANY($1)",
    )
    .bind(requests)
    .fetch_all(&mut *tx)
    .await
    .map_err(service_error)?;
    let mut hmacs = BTreeSet::new();
    let mut keys = BTreeSet::new();
    for row in rows {
        hmacs.extend(
            row.try_get::<Vec<String>, _>("email_hmacs")
                .map_err(service_error)?,
        );
        keys.extend(
            row.try_get::<Vec<String>, _>("person_keys")
                .map_err(service_error)?,
        );
    }
    Ok((hmacs, keys))
}

/// Inserts the person ids that `erased_subjects` does not hold yet (a re-run keeps the original
/// `erased_at`, so the 60 days run from the first erasure) and reloads the dictionary so the
/// exposure view sees them at once; a failed reload only delays that to the dictionary's refresh.
async fn block_replays(
    ch: &ClickHouse,
    db: &str,
    persons: &BTreeSet<Uuid>,
    now: Timestamp,
) -> Result<(), PrivacyError> {
    let all: Vec<Uuid> = persons.iter().copied().collect();
    for chunk in all.chunks(CHUNK) {
        let sql = format!(
            "SELECT toString(person_id) FROM `{db}`.erased_subjects WHERE person_id IN ({})",
            uuid_list(chunk)
        );
        let known: Vec<String> = ch
            .client()
            .query_raw(&sql)
            .fetch_all::<String>()
            .await
            .map_err(|e| unavailable(ch.map_error(&e)))?;
        let missing: Vec<&Uuid> = chunk
            .iter()
            .filter(|p| !known.contains(&p.to_string()))
            .collect();
        if missing.is_empty() {
            continue;
        }
        let values = missing
            .iter()
            .map(|p| format!("('{p}', toDateTime({}, 'UTC'))", secs(now)))
            .collect::<Vec<_>>()
            .join(",");
        ch.execute(&format!(
            "INSERT INTO `{db}`.erased_subjects (person_id, erased_at) VALUES {values}"
        ))
        .await
        .map_err(unavailable)?;
    }
    if let Err(e) = ch
        .execute(&format!(
            "SYSTEM RELOAD DICTIONARY `{db}`.erased_subjects_dict"
        ))
        .await
    {
        tracing::debug!(error = %e, "the erased_subjects dictionary was not reloaded");
    }
    Ok(())
}

async fn scalar(ch: &ClickHouse, sql: &str) -> Result<u64, PrivacyError> {
    ch.client()
        .query_raw(sql)
        .fetch_one::<u64>()
        .await
        .map_err(|e| unavailable(ch.map_error(&e)))
}

/// Consent records of the anonymous ids (kept, ADR-0068).
pub(crate) async fn consent_records(
    ch: &ClickHouse,
    db: &str,
    anonymous_ids: &BTreeSet<String>,
) -> Result<u64, PrivacyError> {
    let mut total = 0;
    let all: Vec<&String> = anonymous_ids.iter().collect();
    for chunk in all.chunks(CHUNK) {
        let list = chunk
            .iter()
            .map(|a| literal(a))
            .collect::<Vec<_>>()
            .join(",");
        total += scalar(
            ch,
            &format!("SELECT count() FROM `{db}`.consent_records WHERE anonymous_id IN ({list})"),
        )
        .await?;
    }
    Ok(total)
}

/// The ClickHouse rows still to delete, per store, for the person ids.
async fn pending_counts(
    ch: &ClickHouse,
    db: &str,
    persons: &BTreeSet<Uuid>,
) -> Result<Vec<(String, u64)>, PrivacyError> {
    let all: Vec<Uuid> = persons.iter().copied().collect();
    let mut totals: BTreeMap<String, u64> = BTreeMap::new();
    for chunk in all.chunks(CHUNK) {
        let ids = uuid_list(chunk);
        let queries = [
            (
                "events",
                format!("SELECT count() FROM `{db}`.events WHERE person_id IN ({ids})"),
            ),
            (
                "sessions",
                format!("SELECT count() FROM `{db}`.sessions WHERE person_id IN ({ids})"),
            ),
            (
                "experiment_exposures",
                format!(
                    "SELECT count() FROM `{db}`.experiment_exposures WHERE person_id IN ({ids})"
                ),
            ),
            (
                "identify_pii_queue",
                format!("SELECT count() FROM `{db}`.identify_pii_queue WHERE person_id IN ({ids})"),
            ),
            (
                "persons",
                format!(
                    "SELECT count() FROM `{db}`.persons FINAL WHERE person_id IN ({ids}) AND is_deleted = 0"
                ),
            ),
            (
                "person_overrides",
                format!(
                    "SELECT count() FROM `{db}`.person_overrides FINAL WHERE (old_person_id IN ({ids}) OR person_id IN ({ids})) AND is_deleted = 0"
                ),
            ),
            (
                "identity_links",
                format!(
                    "SELECT count() FROM `{db}`.identity_links FINAL WHERE (anon_person_id IN ({ids}) OR person_id IN ({ids})) AND is_deleted = 0"
                ),
            ),
            (
                "account_members",
                format!(
                    "SELECT count() FROM `{db}`.account_members FINAL WHERE person_id IN ({ids}) AND is_deleted = 0"
                ),
            ),
        ];
        for (table, sql) in queries {
            *totals.entry(ch_store(table)).or_default() += scalar(ch, &sql).await?;
        }
    }
    Ok(totals.into_iter().collect())
}

// -- the weekly delete -------------------------------------------------------------------------

/// What one run of [`run_erasure_delete`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeleteReport {
    /// Open requests handled (and marked).
    pub requests: u64,
    /// Person ids covered.
    pub persons: u64,
    /// An identity push is in flight: nothing was deleted or marked; run again shortly.
    pub busy: bool,
}

async fn open_requests(
    deps: &AnalyticsDeps,
    cx: &Ctx,
    sql: &'static str,
    cutoff: Option<Timestamp>,
) -> Result<Vec<(Uuid, Vec<Uuid>)>, AnalyticsError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
        .await
        .map_err(service_error)?;
    let mut query = sqlx::query(sql);
    if let Some(cutoff) = cutoff {
        query = query.bind(cutoff);
    }
    let rows = query.fetch_all(&mut *tx).await.map_err(service_error)?;
    rows.iter()
        .map(|r| {
            Ok((
                r.try_get("request_id").map_err(service_error)?,
                r.try_get("person_ids").map_err(service_error)?,
            ))
        })
        .collect()
}

async fn mark(
    deps: &AnalyticsDeps,
    cx: &Ctx,
    sql: &'static str,
    requests: &[Uuid],
) -> Result<(), AnalyticsError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
        .await
        .map_err(service_error)?;
    sqlx::query(sql)
        .bind(requests)
        .bind(cx.now())
        .execute(&mut *tx)
        .await
        .map_err(service_error)?;
    tx.commit().await.map_err(service_error)
}

async fn exec(ch: &ClickHouse, sql: &str) -> Result<(), AnalyticsError> {
    ch.execute(sql).await.map_err(service_error)
}

/// The weekly delete: for every open request the lightweight deletes and the `is_deleted` rows.
///
/// # Errors
/// A store or ClickHouse failure; the requests stay open and the next run repeats the (idempotent)
/// statements. While an identity push is in flight the report says `busy` and nothing is done.
pub async fn run_erasure_delete(
    deps: &AnalyticsDeps,
    cx: &Ctx,
) -> Result<DeleteReport, AnalyticsError> {
    let mut report = DeleteReport::default();
    let Some(ch) = &deps.clickhouse else {
        return Ok(report);
    };
    let Some(db) = database(ch, "the erasure delete") else {
        return Ok(report);
    };
    let open = open_requests(
        deps,
        cx,
        "SELECT request_id, person_ids FROM analytics.erasure_request
          WHERE clickhouse_done_at IS NULL ORDER BY created_at",
        None,
    )
    .await?;
    if open.is_empty() {
        return Ok(report);
    }
    // The barrier (plan D1.7): no identity push batch that read Postgres before these erasures
    // may still be in flight, or it could land a person this run has no row to tombstone.
    if crate::identity::push_claim::barrier(&deps.db, ch, &db, cx).await?
        == crate::identity::push_claim::Barrier::Busy
    {
        tracing::info!("an identity push is in flight; the erasure delete waits");
        report.busy = true;
        return Ok(report);
    }
    let persons: BTreeSet<Uuid> = open
        .iter()
        .flat_map(|(_, ids)| ids.iter().copied())
        .collect();
    // One version above every row written so far: the identity job and compaction draw theirs
    // from the same sequence.
    let version: i64 = {
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
            .await
            .map_err(service_error)?;
        crate::fence::exempt(&mut tx).await.map_err(service_error)?;
        sqlx::query_scalar("SELECT nextval('analytics.identity_seq')")
            .fetch_one(&mut *tx)
            .await
            .map_err(service_error)?
    };
    let all: Vec<Uuid> = persons.iter().copied().collect();
    for chunk in all.chunks(CHUNK) {
        for statement in delete_statements(&db, chunk, version) {
            exec(ch, &statement).await?;
        }
    }
    let ids: Vec<Uuid> = open.iter().map(|(id, _)| *id).collect();
    mark(
        deps,
        cx,
        "UPDATE analytics.erasure_request SET clickhouse_done_at = $2
          WHERE request_id = ANY($1) AND clickhouse_done_at IS NULL",
        &ids,
    )
    .await?;
    report.requests = ids.len() as u64;
    report.persons = persons.len() as u64;
    tracing::info!(
        counter = "analytics.erasure_delete",
        requests = report.requests,
        persons = report.persons,
        "analytics erasure deletes ran"
    );
    Ok(report)
}

/// The statements of the weekly job for one chunk of person ids.
fn delete_statements(db: &str, chunk: &[Uuid], version: i64) -> Vec<String> {
    let ids = uuid_list(chunk);
    let hashes = chunk
        .iter()
        .map(|id| format!("cityHash64(toUUID('{id}'))"))
        .collect::<Vec<_>>()
        .join(",");
    let mut statements = vec![
        // The sort key starts with cityHash64(person_id): the first predicate prunes granules.
        format!(
            "DELETE FROM `{db}`.events WHERE cityHash64(person_id) IN ({hashes}) AND person_id IN ({ids})"
        ),
        format!("DELETE FROM `{db}`.sessions WHERE person_id IN ({ids})"),
        format!("DELETE FROM `{db}`.experiment_exposures WHERE person_id IN ({ids})"),
        format!("DELETE FROM `{db}`.identify_pii_queue WHERE person_id IN ({ids})"),
    ];
    statements.extend(identity_tombstones(db, chunk, version));
    statements
}

/// The `is_deleted` rows for the identity tables of ClickHouse (`persons`, `person_overrides`,
/// `identity_links`, `account_members`) of these person ids, each with `version`. An id is
/// matched as the person, as the anonymous id's own person and as the target of an override.
pub(crate) fn identity_tombstones(db: &str, chunk: &[Uuid], version: i64) -> Vec<String> {
    let ids = uuid_list(chunk);
    let tombstone = format!("toUInt64({version}) AS version, toUInt8(1) AS is_deleted");
    vec![
        format!(
            "INSERT INTO `{db}`.persons
             SELECT * REPLACE ({tombstone}) FROM (SELECT * FROM `{db}`.persons FINAL
              WHERE person_id IN ({ids}) AND is_deleted = 0)"
        ),
        // The dictionary refreshes on `updated_at`: a tombstone must move it.
        format!(
            "INSERT INTO `{db}`.person_overrides (old_person_id, person_id, version, is_deleted, updated_at)
             SELECT old_person_id, person_id, toUInt64({version}), toUInt8(1), now64(3)
               FROM `{db}`.person_overrides FINAL
              WHERE (old_person_id IN ({ids}) OR person_id IN ({ids})) AND is_deleted = 0"
        ),
        format!(
            "INSERT INTO `{db}`.identity_links
             SELECT * REPLACE ({tombstone}) FROM (SELECT * FROM `{db}`.identity_links FINAL
              WHERE (anon_person_id IN ({ids}) OR person_id IN ({ids})) AND is_deleted = 0)"
        ),
        format!(
            "INSERT INTO `{db}`.account_members
             SELECT * REPLACE ({tombstone}) FROM (SELECT * FROM `{db}`.account_members FINAL
              WHERE person_id IN ({ids}) AND is_deleted = 0)"
        ),
    ]
}

// -- the weekly purge --------------------------------------------------------------------------

/// What one run of [`run_erasure_purge`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PurgeReport {
    /// Requests whose physical removal this run completed.
    pub requests: u64,
    /// `(table, partition id)` of every `APPLY DELETED MASK` run, ordered.
    pub partitions: Vec<(String, String)>,
    /// The `APPLY DELETED MASK` statements.
    pub statements: Vec<String>,
}

/// The weekly purge, driven by the requests whose ClickHouse delete finished at least
/// [`PURGE_AFTER_DAYS`] ago: every partition that holds lightweight-deleted rows gets its mask
/// applied (whatever the part's modification time: a later delete of another subject in the same
/// part must not hide the earlier subject's rows), and the `is_deleted` versions of the identity
/// tables are deleted for good. A request is marked purged only after a check that no active part
/// still has masked rows and no identity row of its persons remains; otherwise it stays open for
/// the next run.
///
/// # Errors
/// A store or ClickHouse failure; the requests stay open and the next run repeats the statements.
pub async fn run_erasure_purge(
    deps: &AnalyticsDeps,
    cx: &Ctx,
) -> Result<PurgeReport, AnalyticsError> {
    let mut report = PurgeReport::default();
    let Some(ch) = &deps.clickhouse else {
        return Ok(report);
    };
    let Some(db) = database(ch, "the erasure purge") else {
        return Ok(report);
    };
    let cutoff = plus_days(cx.now(), -PURGE_AFTER_DAYS);
    let open = open_requests(
        deps,
        cx,
        "SELECT request_id, person_ids FROM analytics.erasure_request
          WHERE clickhouse_done_at IS NOT NULL AND purge_done_at IS NULL AND clickhouse_done_at < $1
          ORDER BY created_at",
        Some(cutoff),
    )
    .await?;
    if open.is_empty() {
        return Ok(report);
    }
    for table in DELETE_TABLES {
        let sql = format!(
            "SELECT DISTINCT partition_id FROM system.parts
              WHERE database = {} AND `table` = {} AND active AND has_lightweight_delete
              ORDER BY partition_id",
            literal(&db),
            literal(table)
        );
        let partitions: Vec<String> = ch
            .client()
            .query_raw(&sql)
            .fetch_all::<String>()
            .await
            .map_err(|e| service_error(ch.map_error(&e)))?;
        for partition in partitions {
            let statement = format!(
                "ALTER TABLE `{db}`.`{table}` APPLY DELETED MASK IN PARTITION ID {} SETTINGS mutations_sync = 2",
                literal(&partition)
            );
            exec(ch, &statement).await?;
            report.statements.push(statement);
            report.partitions.push((table.to_owned(), partition));
        }
    }
    // The is_deleted versions of the identity tables carry ids and, in `persons`, the user id:
    // they go too.
    let persons: BTreeSet<Uuid> = open
        .iter()
        .flat_map(|(_, ids)| ids.iter().copied())
        .collect();
    let all: Vec<Uuid> = persons.iter().copied().collect();
    for chunk in all.chunks(CHUNK) {
        let ids = uuid_list(chunk);
        for statement in [
            format!(
                "ALTER TABLE `{db}`.persons DELETE WHERE person_id IN ({ids}) SETTINGS mutations_sync = 2"
            ),
            format!(
                "ALTER TABLE `{db}`.person_overrides DELETE WHERE old_person_id IN ({ids}) OR person_id IN ({ids}) SETTINGS mutations_sync = 2"
            ),
            format!(
                "ALTER TABLE `{db}`.identity_links DELETE WHERE anon_person_id IN ({ids}) OR person_id IN ({ids}) SETTINGS mutations_sync = 2"
            ),
            format!(
                "ALTER TABLE `{db}`.account_members DELETE WHERE person_id IN ({ids}) SETTINGS mutations_sync = 2"
            ),
        ] {
            exec(ch, &statement).await?;
        }
    }
    // The CRM keys of the requests (D20) leave `dim.person_email` for good.
    let request_ids: Vec<Uuid> = open.iter().map(|(id, _)| *id).collect();
    let (email_hmacs, person_keys) = request_keys(deps, cx, &request_ids).await?;
    let dim = ch.databases().get("dim").map(str::to_owned);
    if let Some(dim) = &dim {
        purge_person_email(ch, dim, &email_hmacs, &person_keys).await?;
    }
    // The erased keys leave the override dictionary with their rows.
    crate::compaction::reload_override_dictionary(ch, &db).await?;
    // Confirm before closing: nothing masked is left in any part, no identity row of the persons.
    let masked = format!(
        "SELECT count() FROM system.parts WHERE database = {} AND `table` IN ({}) AND active
            AND has_lightweight_delete",
        literal(&db),
        DELETE_TABLES
            .iter()
            .map(|t| literal(t))
            .collect::<Vec<_>>()
            .join(",")
    );
    let mut remaining: u64 = ch
        .client()
        .query_raw(&masked)
        .fetch_one::<u64>()
        .await
        .map_err(|e| service_error(ch.map_error(&e)))?;
    for chunk in all.chunks(CHUNK) {
        let ids = uuid_list(chunk);
        let sql = format!(
            "SELECT count() FROM (
                SELECT 1 FROM `{db}`.persons WHERE person_id IN ({ids})
                UNION ALL SELECT 1 FROM `{db}`.person_overrides
                    WHERE old_person_id IN ({ids}) OR person_id IN ({ids})
                UNION ALL SELECT 1 FROM `{db}`.identity_links
                    WHERE anon_person_id IN ({ids}) OR person_id IN ({ids})
                UNION ALL SELECT 1 FROM `{db}`.account_members WHERE person_id IN ({ids}))"
        );
        remaining += ch
            .client()
            .query_raw(&sql)
            .fetch_one::<u64>()
            .await
            .map_err(|e| service_error(ch.map_error(&e)))?;
    }
    if let Some(dim) = &dim {
        remaining += person_email_rows(ch, dim, &email_hmacs, &person_keys, false)
            .await
            .map_err(|_| service_error("the person_email check failed"))?;
    }
    if remaining > 0 {
        tracing::warn!(
            counter = "analytics.erasure_purge_incomplete",
            remaining,
            "analytics erasure purge left masked or deleted rows; the requests stay open"
        );
        return Ok(report);
    }
    let ids: Vec<Uuid> = open.iter().map(|(id, _)| *id).collect();
    mark(
        deps,
        cx,
        "UPDATE analytics.erasure_request SET purge_done_at = $2
          WHERE request_id = ANY($1) AND purge_done_at IS NULL",
        &ids,
    )
    .await?;
    report.requests = ids.len() as u64;
    tracing::info!(
        counter = "analytics.erasure_purge",
        requests = report.requests,
        partitions = report.partitions.len(),
        "analytics erasure purge ran"
    );
    Ok(report)
}

// -- registration ------------------------------------------------------------------------------

type Run = for<'a> fn(&'a AnalyticsDeps, &'a Ctx) -> BoxFuture<'a, Result<(), AnalyticsError>>;

/// How long the delete job waits when an identity push is in flight.
const BUSY_SNOOZE: Duration = Duration::from_secs(15);

/// The delete job: [`Maintenance`](crate::dedupe::Maintenance) except that a busy run (an identity
/// push is in flight) snoozes without using the attempt.
struct DeleteJob {
    deps: AnalyticsDeps,
}

impl JobHandler for DeleteJob {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system("analytics", self.deps.clock.clone());
            if !self.deps.settings.is_on(&ENABLED, cx.principal()) {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run_erasure_delete(&self.deps, &cx) => match result {
                    Ok(report) if report.busy => Err(JobError::snooze(BUSY_SNOOZE)),
                    Ok(report) => {
                        tracing::debug!(?report, "analytics erasure delete run");
                        Ok(())
                    }
                    Err(e) => {
                        tracing::error!(kind = ERASURE_DELETE_KIND, error = %e, "an analytics maintenance run failed");
                        Err(JobError::retryable("the maintenance run failed"))
                    }
                },
            }
        })
    }
}

/// `analytics.erasure_delete`.
#[must_use]
pub fn erasure_delete_job(deps: AnalyticsDeps) -> (JobSpec, std::sync::Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: ERASURE_DELETE_KIND,
            queue: "maintenance",
            max_attempts: 1,
            timeout: Duration::from_secs(60 * 60),
            critical: false,
        },
        std::sync::Arc::new(DeleteJob { deps }),
    )
}

/// Weekly, Sunday 03:00 UTC.
#[must_use]
pub fn erasure_delete_schedule() -> StaticSchedule {
    schedule(ERASURE_DELETE_KIND, "0 3 * * 0")
}

/// `analytics.erasure_purge`.
#[must_use]
pub fn erasure_purge_job(deps: AnalyticsDeps) -> (JobSpec, std::sync::Arc<dyn JobHandler>) {
    let run: Run = |d, cx| {
        Box::pin(async move {
            let report = run_erasure_purge(d, cx).await?;
            tracing::debug!(?report, "analytics erasure purge run");
            Ok(())
        })
    };
    job(
        deps,
        ERASURE_PURGE_KIND,
        Duration::from_secs(2 * 60 * 60),
        run,
    )
}

/// Weekly, Sundays at 04:00 UTC, after the delete: masked rows become eligible 14 days after the
/// delete, so physical removal ends by day 28 (ADR-0061 "within 30 days"; deviation from "monthly").
#[must_use]
pub fn erasure_purge_schedule() -> StaticSchedule {
    schedule(ERASURE_PURGE_KIND, "0 4 * * 0")
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_jobs::{Misfire, Overlap};

    #[test]
    fn the_delete_and_the_purge_are_weekly_on_the_maintenance_queue_without_overlap() {
        // Weekly purge: delete by day 7, masked rows eligible at day 21, removed by day 28 (ADR-0061
        // "physical removal within 30 days"; a monthly purge could reach day ~50).
        for (s, cron) in [
            (erasure_delete_schedule(), "0 3 * * 0"),
            (erasure_purge_schedule(), "0 4 * * 0"),
        ] {
            assert_eq!((s.cron, s.timezone, s.queue), (cron, "UTC", None));
            assert!(matches!(s.misfire, Misfire::Skip));
            assert!(matches!(s.overlap, Overlap::Skip));
        }
    }

    #[test]
    fn literals_escape_quotes_and_backslashes() {
        assert_eq!(literal(r"a'b\c"), r"'a\'b\\c'");
    }

    #[test]
    fn the_delete_statements_prune_events_by_the_sort_key_and_tombstone_the_identity_tables() {
        let id = Uuid::from_u128(7);
        let statements = delete_statements("db", &[id], 42);
        assert!(statements[0].starts_with(
            "DELETE FROM `db`.events WHERE cityHash64(person_id) IN (cityHash64(toUUID("
        ));
        assert!(statements[0].contains(&format!("AND person_id IN ('{id}')")));
        assert_eq!(
            statements
                .iter()
                .filter(|s| s.contains("toUInt64(42)"))
                .count(),
            4,
            "{statements:?}"
        );
    }

    #[test]
    fn a_derived_request_id_is_stable() {
        let a = BTreeSet::from([Uuid::from_u128(1), Uuid::from_u128(2)]);
        assert_eq!(derived_request(&a), derived_request(&a));
        assert_ne!(
            derived_request(&a),
            derived_request(&BTreeSet::from([Uuid::from_u128(1)]))
        );
    }
}
