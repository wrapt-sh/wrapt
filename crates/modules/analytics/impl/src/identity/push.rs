//! The ClickHouse projection of the identity graph (plan DT3 D20, ADR-0062 "Storage").
//!
//! Postgres is the system of record; every row has a `seq` from `analytics.identity_seq` and the
//! projection is "every row with `seq` above `analytics.identity_state.pushed_seq`", inserted with
//! `version = seq`. A push that failed after the Postgres commit is therefore repaired by the next
//! run, and a replayed push inserts the same key and version again, which `ReplacingMergeTree`
//! collapses: idempotent. Emails and names never leave Postgres; ClickHouse gets the domain, the
//! SHA-256 and the HMAC-SHA256 under `[analytics] email_pepper` (ADR-0082).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use futures_core::future::BoxFuture;
use serde::{Serialize, Serializer};
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;
use wrapt_analytics_api::{AnalyticsError, email_hmac};
use wrapt_analytics_ingest::ids::person_id_for_anonymous;
use wrapt_clickhouse::ClickHouse;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;

use super::job::IdentityDeps;
use super::{hex, normalise_email};
use super::{push_claim, touch};
use crate::service::unavailable;

/// `FixedString(64)`: 64 bytes, no length prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fixed64(pub [u8; 64]);

impl Fixed64 {
    /// An empty (all zero) value, the "unset" form.
    pub const EMPTY: Self = Self([0; 64]);

    /// 64 lower-case hex characters.
    #[must_use]
    pub fn from_hex(text: &str) -> Self {
        let mut out = [0u8; 64];
        let bytes = text.as_bytes();
        let n = bytes.len().min(64);
        out[..n].copy_from_slice(&bytes[..n]);
        Self(out)
    }
}

impl Serialize for Fixed64 {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeTuple;
        let mut t = s.serialize_tuple(64)?;
        for b in &self.0 {
            t.serialize_element(b)?;
        }
        t.end()
    }
}

mod uuid_col {
    pub(super) use clickhouse::serde::uuid::serialize;
}

/// `analytics.persons`.
#[derive(Debug, Clone, clickhouse::Row, Serialize)]
pub struct PersonRow {
    /// Namespace.
    pub namespace: String,
    /// Person id.
    #[serde(with = "uuid_col")]
    pub person_id: Uuid,
    /// User id.
    pub user_id: String,
    /// Non-PII traits as JSON text.
    pub properties: String,
    /// Email domain.
    pub email_domain: String,
    /// SHA-256 of the normalised email, hex.
    pub email_sha256: Fixed64,
    /// HMAC-SHA256 of the normalised email under the pepper, hex.
    pub email_hmac: Fixed64,
    /// First seen, ms.
    pub first_seen: i64,
    /// First touch channel (filled by sessions, DT3b run 2).
    pub first_touch_channel: String,
    /// First touch source.
    pub first_touch_source: String,
    /// First touch campaign.
    pub first_touch_campaign: String,
    /// The `seq`.
    pub version: u64,
    /// Deleted.
    pub is_deleted: u8,
}

/// `analytics.person_overrides` (without `updated_at`, which has a default).
#[derive(Debug, Clone, clickhouse::Row, Serialize)]
pub struct OverrideRow {
    /// The anonymous or merged person.
    #[serde(with = "uuid_col")]
    pub old_person_id: Uuid,
    /// The canonical person.
    #[serde(with = "uuid_col")]
    pub person_id: Uuid,
    /// The link sequence.
    pub version: u64,
    /// Deleted.
    pub is_deleted: u8,
}

/// `analytics.identity_links`.
#[derive(Debug, Clone, clickhouse::Row, Serialize)]
pub struct LinkRow {
    /// Namespace.
    pub namespace: String,
    /// Anonymous id.
    pub anonymous_id: String,
    /// The anonymous id's own person.
    #[serde(with = "uuid_col")]
    pub anon_person_id: Uuid,
    /// The canonical person.
    #[serde(with = "uuid_col")]
    pub person_id: Uuid,
    /// First seen, ms.
    pub first_seen: i64,
    /// The link sequence.
    pub version: u64,
    /// Deleted.
    pub is_deleted: u8,
}

/// `analytics.accounts`.
#[derive(Debug, Clone, clickhouse::Row, Serialize)]
pub struct AccountRow {
    /// Namespace.
    pub namespace: String,
    /// Account id.
    pub account_id: String,
    /// Name.
    pub name: String,
    /// Traits as JSON text.
    pub properties: String,
    /// Created, ms.
    pub created_at: i64,
    /// The `seq`.
    pub version: u64,
    /// Deleted.
    pub is_deleted: u8,
}

/// `analytics.account_members`.
#[derive(Debug, Clone, clickhouse::Row, Serialize)]
pub struct MemberRow {
    /// Namespace.
    pub namespace: String,
    /// Account id.
    pub account_id: String,
    /// Member person.
    #[serde(with = "uuid_col")]
    pub person_id: Uuid,
    /// First seen, ms.
    pub first_seen: i64,
    /// Last seen, ms.
    pub last_seen: i64,
    /// The `seq`.
    pub version: u64,
    /// Deleted.
    pub is_deleted: u8,
}

/// What one push inserted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PushReport {
    /// `persons` rows.
    pub persons: u64,
    /// `identity_links` rows.
    pub links: u64,
    /// `person_overrides` rows.
    pub overrides: u64,
    /// `accounts` rows.
    pub accounts: u64,
    /// `account_members` rows.
    pub members: u64,
}

fn ms(ts: Timestamp) -> i64 {
    ts.as_jiff().as_millisecond()
}

fn seq(row: &sqlx::postgres::PgRow) -> Result<u64, AnalyticsError> {
    let value: i64 = row.try_get("seq").map_err(unavailable)?;
    u64::try_from(value).map_err(unavailable)
}

/// `(sha256 hex, hmac hex)` of the canonical email; the HMAC (from `email_hmac`) is empty without
/// a pepper. Text that is not a valid email hashes trimmed and lower-cased and has no HMAC.
#[must_use]
pub fn email_digests(email: &str, pepper: Option<&[u8]>) -> (Fixed64, Fixed64) {
    let canonical = normalise_email(email);
    let sha = Fixed64::from_hex(&hex(&Sha256::digest(canonical.as_bytes())));
    let hmac = email_hmac(email, pepper).map_or(Fixed64::EMPTY, |h| Fixed64::from_hex(&h));
    (sha, hmac)
}

static WARNED: AtomicBool = AtomicBool::new(false);

/// A test gate: called with the claim id, awaited in place.
#[doc(hidden)]
pub type PushGate = Arc<dyn Fn(Uuid) -> BoxFuture<'static, ()> + Send + Sync>;

/// The test seam of [`push_pending_with`]: a window size and async gates at the three points a
/// test holds or kills a push.
#[doc(hidden)]
#[derive(Clone, Default)]
pub struct PushProbe {
    /// Rows per window; the default is [`push_claim::WINDOW`].
    pub window: Option<usize>,
    /// After the claim committed, before the first insert.
    pub before_insert: Option<PushGate>,
    /// After the inserts and the touch refresh, before the release repair.
    pub after_insert: Option<PushGate>,
    /// After the release repair, before the completion transaction.
    pub before_complete: Option<PushGate>,
}

impl std::fmt::Debug for PushProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushProbe").finish_non_exhaustive()
    }
}

async fn gate(probe: &Option<PushGate>, claim: Uuid) {
    if let Some(g) = probe {
        g(claim).await;
    }
}

impl PushReport {
    fn add(&mut self, other: Self) {
        self.persons += other.persons;
        self.links += other.links;
        self.overrides += other.overrides;
        self.accounts += other.accounts;
        self.members += other.members;
    }
}

/// The rows of one window, ready to insert.
struct Batch {
    persons: Vec<PersonRow>,
    overrides: Vec<OverrideRow>,
    links: Vec<LinkRow>,
    accounts: Vec<AccountRow>,
    members: Vec<MemberRow>,
}

impl Batch {
    /// The canonical persons the window writes: the persons, the link and override targets and
    /// the members, deduplicated.
    fn people(&self) -> Vec<Uuid> {
        let mut people: Vec<Uuid> = self
            .persons
            .iter()
            .map(|p| p.person_id)
            .chain(self.overrides.iter().map(|o| o.person_id))
            .chain(self.links.iter().map(|l| l.person_id))
            .chain(self.members.iter().map(|m| m.person_id))
            .collect();
        people.sort_unstable();
        people.dedup();
        people
    }

    fn report(&self) -> PushReport {
        PushReport {
            persons: self.persons.len() as u64,
            links: self.links.len() as u64,
            overrides: self.overrides.len() as u64,
            accounts: self.accounts.len() as u64,
            members: self.members.len() as u64,
        }
    }
}

async fn insert_all<T>(
    ch: &ClickHouse,
    database: &str,
    claim: Uuid,
    table: &str,
    rows: &[T],
    deadline: Instant,
) -> Result<(), AnalyticsError>
where
    T: clickhouse::Row + Serialize + for<'a> clickhouse::Row<Value<'a> = T>,
{
    if rows.is_empty() {
        return Ok(());
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(unavailable("the identity push is past its budget"));
    }
    let client = ch.insert_client().with_database(database).with_setting(
        "query_id",
        format!("{}{table}", push_claim::query_prefix(claim)),
    );
    let work = async {
        let mut insert = client.insert::<T>(table).await?;
        for row in rows {
            insert.write(row).await?;
        }
        insert.end().await
    };
    match tokio::time::timeout(remaining.min(ch.timeout()), work).await {
        Ok(done) => done.map_err(|e| unavailable(ch.map_error(&e))),
        Err(_) => Err(unavailable(format!("the {table} insert timed out"))),
    }
}

/// The five inserts and the touch refresh of a claimed window, with no transaction open. No
/// statement starts after `deadline`.
async fn write_external(
    ch: &ClickHouse,
    database: &str,
    claim: Uuid,
    batch: &Batch,
    deadline: Instant,
) -> Result<(), AnalyticsError> {
    // Overrides last: the dictionary only sees a link once its other rows exist.
    insert_all(ch, database, claim, "persons", &batch.persons, deadline).await?;
    insert_all(ch, database, claim, "accounts", &batch.accounts, deadline).await?;
    insert_all(
        ch,
        database,
        claim,
        "account_members",
        &batch.members,
        deadline,
    )
    .await?;
    insert_all(
        ch,
        database,
        claim,
        "identity_links",
        &batch.links,
        deadline,
    )
    .await?;
    insert_all(
        ch,
        database,
        claim,
        "person_overrides",
        &batch.overrides,
        deadline,
    )
    .await?;
    // First touch comes from the sessions: re-derive it for every person this push touched or
    // merged into (WEB-FR-33).
    let touched = batch.people();
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(unavailable("the identity push is past its budget"));
    }
    let tagged = ch.tagged(&format!("{}touch-", push_claim::query_prefix(claim)));
    match tokio::time::timeout(
        remaining,
        touch::refresh_persons(&tagged, database, &touched),
    )
    .await
    {
        Ok(done) => done,
        Err(_) => Err(unavailable("the touch refresh timed out")),
    }
}

/// Pushes every row above `pushed_seq` in bounded windows and advances it. Returns what was
/// inserted; without ClickHouse nothing happens. A push that finds another push's live claim
/// returns what it pushed so far, without error.
///
/// # Errors
/// A store or ClickHouse failure; the state is advanced only after a window's inserts.
pub async fn push_pending(deps: &IdentityDeps, cx: &Ctx) -> Result<PushReport, AnalyticsError> {
    push_pending_with(deps, cx, &PushProbe::default()).await
}

/// [`push_pending`] with the test seam.
///
/// # Errors
/// As [`push_pending`].
#[doc(hidden)]
pub async fn push_pending_with(
    deps: &IdentityDeps,
    cx: &Ctx,
    probe: &PushProbe,
) -> Result<PushReport, AnalyticsError> {
    let Some(ch) = &deps.base.clickhouse else {
        return Ok(PushReport::default());
    };
    let Some(database) = ch.databases().get("analytics").map(str::to_owned) else {
        tracing::warn!("no analytics database is registered; no identity push");
        return Ok(PushReport::default());
    };
    if deps.email_pepper.as_ref().is_none_or(Vec::is_empty) && !WARNED.swap(true, Ordering::Relaxed)
    {
        tracing::warn!(
            "[analytics] email_pepper is not set: ClickHouse persons get an empty email_hmac (ADR-0082)"
        );
    }
    let mut total = PushReport::default();
    for _ in 0..push_claim::MAX_WINDOWS {
        match push_window(deps, cx, ch, &database, probe).await? {
            Window::Pushed(report) => total.add(report),
            Window::Busy | Window::Idle => break,
        }
    }
    Ok(total)
}

enum Window {
    Pushed(PushReport),
    /// Another push holds a live claim.
    Busy,
    /// Nothing above `pushed_seq`.
    Idle,
}

/// The claim transaction (plan D1.3): the fence, `identity_state FOR UPDATE`, then the claim row.
async fn claim_window(
    deps: &IdentityDeps,
    cx: &Ctx,
    ch: &ClickHouse,
    database: &str,
    window: usize,
) -> Result<Result<(push_claim::Claim, Batch), Window>, AnalyticsError> {
    let pepper = deps.email_pepper.as_deref();
    for attempt in 0..2 {
        let mut tx = crate::fence::begin_write(&deps.base.db, cx).await?;
        let pushed = push_claim::lock_state(&mut tx).await?;
        let existing = push_claim::rows(&mut tx).await?;
        if !existing.is_empty() {
            let expired = existing.iter().all(|c| c.expired);
            tx.rollback().await.map_err(unavailable)?;
            if !expired || attempt == 1 {
                return Ok(Err(Window::Busy));
            }
            push_claim::recover_expired(&deps.base.db, ch, database, cx).await?;
            continue;
        }
        let Some(upper) = push_claim::window_upper(&mut tx, pushed, window)
            .await?
            .filter(|u| *u > pushed)
        else {
            tx.rollback().await.map_err(unavailable)?;
            return Ok(Err(Window::Idle));
        };
        let batch = read_window(&mut tx, pushed, upper, pepper).await?;
        let claim = push_claim::Claim {
            id: Uuid::now_v7(),
            lower: pushed,
            upper,
            persons: batch.people(),
        };
        push_claim::insert(&mut tx, &claim).await?;
        tx.commit().await.map_err(unavailable)?;
        return Ok(Ok((claim, batch)));
    }
    Ok(Err(Window::Busy))
}

async fn push_window(
    deps: &IdentityDeps,
    cx: &Ctx,
    ch: &ClickHouse,
    database: &str,
    probe: &PushProbe,
) -> Result<Window, AnalyticsError> {
    let db = &deps.base.db;
    let window = probe.window.unwrap_or(push_claim::WINDOW);
    let (claim, batch) = match claim_window(deps, cx, ch, database, window).await? {
        Ok(claimed) => claimed,
        Err(outcome) => return Ok(outcome),
    };
    // From here no transaction is open. The pusher stops sending `LEASE_GRACE` before the lease
    // ends. A failure settles the claim at once; while a query of it still runs the claim stays.
    let deadline = Instant::now() + push_claim::PUSH_BUDGET;
    gate(&probe.before_insert, claim.id).await;
    if let Err(e) = write_external(ch, database, claim.id, &batch, deadline).await {
        push_claim::settle_failed(db, ch, database, cx, &claim).await;
        return Err(e);
    }
    gate(&probe.after_insert, claim.id).await;
    // Every insert answered: the release repair, then the completion. A failing repair keeps the
    // claim for the recovery.
    push_claim::repair(db, ch, database, cx, claim.id, &claim.persons).await?;
    gate(&probe.before_complete, claim.id).await;
    if !push_claim::complete(db, cx, &claim).await? {
        tracing::warn!(claim = %claim.id, "an identity push claim was settled while its pusher ran; the window is pushed again");
    }
    Ok(Window::Pushed(batch.report()))
}

/// The rows of the window `(lower, upper]`, read inside the claim transaction.
async fn read_window(
    tx: &mut Tx,
    lower: i64,
    upper: i64,
    pepper: Option<&[u8]>,
) -> Result<Batch, AnalyticsError> {
    let mut persons = Vec::new();
    let mut overrides = Vec::new();
    for row in sqlx::query(
        "SELECT person_id, namespace, user_id, email, email_domain, traits::text AS traits,
                merged_into, first_seen, seq
           FROM analytics.person WHERE seq > $1 AND seq <= $2 ORDER BY seq",
    )
    .bind(lower)
    .bind(upper)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?
    {
        let person_id: Uuid = row.try_get("person_id").map_err(unavailable)?;
        let email: Option<String> = row.try_get("email").map_err(unavailable)?;
        let (sha, hmac) = email
            .as_deref()
            .map_or((Fixed64::EMPTY, Fixed64::EMPTY), |e| {
                email_digests(e, pepper)
            });
        let version = seq(&row)?;
        let merged_into: Option<Uuid> = row.try_get("merged_into").map_err(unavailable)?;
        if let Some(target) = merged_into {
            overrides.push(OverrideRow {
                old_person_id: person_id,
                person_id: target,
                version,
                is_deleted: 0,
            });
        }
        persons.push(PersonRow {
            namespace: row.try_get("namespace").map_err(unavailable)?,
            person_id,
            user_id: row.try_get("user_id").map_err(unavailable)?,
            properties: without_reserved(row.try_get("traits").map_err(unavailable)?),
            email_domain: row
                .try_get::<Option<String>, _>("email_domain")
                .map_err(unavailable)?
                .unwrap_or_default(),
            email_sha256: sha,
            email_hmac: hmac,
            first_seen: ms(row.try_get("first_seen").map_err(unavailable)?),
            // Derived from the sessions right after the insert (`touch::refresh_persons`).
            first_touch_channel: String::new(),
            first_touch_source: String::new(),
            first_touch_campaign: String::new(),
            version,
            is_deleted: 0,
        });
    }

    let mut links = Vec::new();
    for row in sqlx::query(
        "SELECT namespace, anonymous_id, person_id, first_seen, compacted_at, seq
           FROM analytics.identity_link WHERE seq > $1 AND seq <= $2 ORDER BY seq",
    )
    .bind(lower)
    .bind(upper)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?
    {
        let namespace: String = row.try_get("namespace").map_err(unavailable)?;
        let anonymous_id: String = row.try_get("anonymous_id").map_err(unavailable)?;
        let person_id: Uuid = row.try_get("person_id").map_err(unavailable)?;
        let version = seq(&row)?;
        let anon_person_id = person_id_for_anonymous(&namespace, &anonymous_id);
        let compacted: Option<Timestamp> = row.try_get("compacted_at").map_err(unavailable)?;
        if compacted.is_none() {
            overrides.push(OverrideRow {
                old_person_id: anon_person_id,
                person_id,
                version,
                is_deleted: 0,
            });
        }
        links.push(LinkRow {
            namespace,
            anonymous_id,
            anon_person_id,
            person_id,
            first_seen: ms(row.try_get("first_seen").map_err(unavailable)?),
            version,
            is_deleted: 0,
        });
    }

    let mut accounts = Vec::new();
    for row in sqlx::query(
        "SELECT namespace, account_id, name, traits::text AS traits, created_at, seq
           FROM analytics.account WHERE seq > $1 AND seq <= $2 ORDER BY seq",
    )
    .bind(lower)
    .bind(upper)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?
    {
        accounts.push(AccountRow {
            namespace: row.try_get("namespace").map_err(unavailable)?,
            account_id: row.try_get("account_id").map_err(unavailable)?,
            name: row
                .try_get::<Option<String>, _>("name")
                .map_err(unavailable)?
                .unwrap_or_default(),
            properties: row.try_get("traits").map_err(unavailable)?,
            created_at: ms(row.try_get("created_at").map_err(unavailable)?),
            version: seq(&row)?,
            is_deleted: 0,
        });
    }

    let mut members = Vec::new();
    for row in sqlx::query(
        "SELECT namespace, account_id, person_id, first_seen, last_seen, seq
           FROM analytics.account_member WHERE seq > $1 AND seq <= $2 ORDER BY seq",
    )
    .bind(lower)
    .bind(upper)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?
    {
        members.push(MemberRow {
            namespace: row.try_get("namespace").map_err(unavailable)?,
            account_id: row.try_get("account_id").map_err(unavailable)?,
            person_id: row.try_get("person_id").map_err(unavailable)?,
            first_seen: ms(row.try_get("first_seen").map_err(unavailable)?),
            last_seen: ms(row.try_get("last_seen").map_err(unavailable)?),
            version: seq(&row)?,
            is_deleted: 0,
        });
    }

    Ok(Batch {
        persons,
        overrides,
        links,
        accounts,
        members,
    })
}

/// The person traits as JSON text without the reserved personal-text keys: `$hx_how_heard` stays
/// in Postgres and never reaches ClickHouse (plan CM3a decision 17).
fn without_reserved(text: String) -> String {
    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(serde_json::Value::Object(mut map)) => {
            if map.remove(super::job::HOW_HEARD_TRAIT).is_some() {
                serde_json::Value::Object(map).to_string()
            } else {
                text
            }
        }
        _ => text,
    }
}

#[cfg(test)]
mod reserved_tests {
    use super::without_reserved;

    #[test]
    fn the_how_heard_trait_never_reaches_clickhouse_properties() {
        let out = without_reserved(r#"{"plan":"team","$hx_how_heard":"a podcast"}"#.to_owned());
        assert_eq!(out, r#"{"plan":"team"}"#);
        assert!(!out.contains("hx_how_heard"));
        // Without the key the text is untouched.
        let same = r#"{"plan": "team"}"#;
        assert_eq!(without_reserved(same.to_owned()), same);
    }
}
