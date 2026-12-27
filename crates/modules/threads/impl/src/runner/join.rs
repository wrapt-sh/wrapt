//! The join token (OV4d2): a one-time pairing token issued for a
//! **Wrapt-dials** join, where Wrapt on a computer without a stable address dials the new server
//! and proves the token with the `pair.v2-token` handshake.
//!
//! Wrapt must hold the token itself for that, from another request and possibly another process,
//! so it is stored **sealed** with `[threads] seat_key` (AES-256-GCM through
//! [`SeatSecrets::seal_bytes`], associated data `wrapt.threads.runner-join-token.v1:<token id>`:
//! a sealed value cannot be moved to another row). The sealed value is cleared by [`sweep`] once
//! the token expired or the pairing it made is confirmed or ended; a used token whose pairing is
//! still `pending` keeps it until it expires, because the machine may forget the pairing and need
//! a re-join. It is never logged, returned or audited, and the `Debug` of every type
//! here redacts it.
//!
//! The functions with `_alone` open their own transaction; they are for callers outside this
//! crate and the tests. The others take the caller's transaction.

use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_runner_pairing::PairingToken;
use wrapt_threads_api::ThreadsError;

use super::pairing_api::issue_token;
use crate::sandbox::system;
use crate::seats::SeatSecrets;
use crate::service::Failure;
use crate::{SCHEMA, ThreadsDeps};

/// The associated data prefix of a sealed join token; the token's id follows.
pub const AAD_PREFIX: &str = "wrapt.threads.runner-join-token.v1:";

fn aad(id: Uuid) -> Vec<u8> {
    format!("{AAD_PREFIX}{id}").into_bytes()
}

/// Wrapt's link key, when the link is available on this computer: the key loads (`seat_key` is
/// set and opens it) and the hub is running in this process. What every Wrapt-dials path (the
/// laptop Helm line, a server created from a laptop) checks before it issues anything.
///
/// # Errors
/// `PairingUnavailable` naming `seat_key` in plain words.
pub(crate) async fn available_link(
    deps: &ThreadsDeps,
) -> Result<super::link_key::WraptLinkKey, ThreadsError> {
    let key = super::link_key::load_or_create(deps).await?;
    if deps.pairing.link_hub().is_none() {
        return Err(ThreadsError::PairingUnavailable(
            "The link to runners is not running on this computer. It needs [threads] seat_key: \
             set it and restart."
                .to_owned(),
        ));
    }
    Ok(key)
}

/// A join token, issued. The token is shown once (in the cloud-init block, the quick-create link
/// or the Helm line) and never again.
#[derive(Debug)]
pub struct IssuedJoin {
    /// The token row's id.
    pub id: Uuid,
    /// The token (`Debug` is redacted).
    pub token: PairingToken,
    /// When it stops working.
    pub expires_at: Timestamp,
}

/// Issues a join token in the caller's transaction: OV4b's token ([`issue_token`]) plus the
/// sealed value, `join_state = waiting` and no address yet.
///
/// # Errors
/// `PairingUnavailable` naming `seat_key` when it is not set; `Conflict` for a name that is taken
/// or reserved.
pub(crate) async fn issue_join_token(
    tx: &mut Tx,
    seats: &dyn SeatSecrets,
    now: Timestamp,
    profile: Option<&str>,
    by: Uuid,
) -> Result<IssuedJoin, Failure> {
    if !seats.configured() {
        return Err(ThreadsError::PairingUnavailable(
            "Servers created from this computer need [threads] seat_key: it seals the one-time \
             token Wrapt keeps to connect to the new server. Set seat_key and restart."
                .to_owned(),
        )
        .into());
    }
    let issued = issue_token(tx, now, profile, false, by).await?;
    let sealed = seats.seal_bytes(&aad(issued.id), issued.token.as_str().as_bytes())?;
    sqlx::query(
        "UPDATE threads.runner_pairing_token
         SET join_sealed = $2, join_nonce = $3, join_key_id = $4, join_state = 'waiting',
             join_changed_at = $5
         WHERE id = $1",
    )
    .bind(issued.id)
    .bind(&sealed.ciphertext)
    .bind(&sealed.nonce)
    .bind(&sealed.key_id)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(IssuedJoin {
        id: issued.id,
        token: issued.token,
        expires_at: issued.expires_at,
    })
}

/// [`issue_join_token`] in its own transaction.
///
/// # Errors
/// As [`issue_join_token`].
pub async fn issue_join_token_alone(
    deps: &ThreadsDeps,
    profile: Option<&str>,
    by: Uuid,
) -> Result<IssuedJoin, ThreadsError> {
    let cx = system(deps);
    let seats = deps.seats.clone();
    let profile = profile.map(str::to_owned);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (seats, profile) = (seats.clone(), profile.clone());
        let now = cx.now();
        Box::pin(
            async move { issue_join_token(tx, seats.as_ref(), now, profile.as_deref(), by).await },
        )
    })
    .await
    .map_err(ThreadsError::from)
}

/// A join token's row, with its sealed value.
#[derive(Clone)]
pub struct JoinRow {
    /// The token's id.
    pub id: Uuid,
    /// The profile name the token reserves.
    pub profile: Option<String>,
    /// Whether the token adopts a profile.
    pub adopt: bool,
    /// Who created it.
    pub created_by: Uuid,
    /// When it expires.
    pub expires_at: Timestamp,
    /// When a join used it.
    pub used_at: Option<Timestamp>,
    /// The pairing the join recorded.
    pub pairing_id: Option<Uuid>,
    /// The machine key fingerprint recorded with the pairing.
    pub key_fingerprint: Option<String>,
    /// `host[:port]` Wrapt dials.
    pub address: Option<String>,
    /// `waiting`, `unreachable`, `refused` or `joined` (NULL: not a join token).
    pub state: Option<String>,
    /// A short, non-secret reason for the state.
    pub detail: Option<String>,
    /// When the state last changed.
    pub changed_at: Option<Timestamp>,
    /// The sealed token (ciphertext), cleared by the sweep.
    pub sealed: Option<Vec<u8>>,
    /// The sealing nonce.
    pub nonce: Option<Vec<u8>>,
    /// Which key sealed it.
    pub key_id: Option<String>,
}

impl std::fmt::Debug for JoinRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinRow")
            .field("id", &self.id)
            .field("profile", &self.profile)
            .field("expires_at", &self.expires_at)
            .field("used_at", &self.used_at)
            .field("pairing_id", &self.pairing_id)
            .field("address", &self.address)
            .field("state", &self.state)
            .field("detail", &self.detail)
            .field("sealed", &self.sealed.as_ref().map(|_| "<redacted>"))
            .finish_non_exhaustive()
    }
}

pub(crate) const COLUMNS: &str = "id, profile, adopt, created_by, expires_at, used_at, pairing_id, \
    key_fingerprint, join_address, join_state, join_detail, join_changed_at, join_sealed, \
    join_nonce, join_key_id";

impl JoinRow {
    pub(crate) fn from_row(r: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row as _;
        Ok(Self {
            id: r.try_get("id")?,
            profile: r.try_get("profile")?,
            adopt: r.try_get("adopt")?,
            created_by: r.try_get("created_by")?,
            expires_at: r.try_get("expires_at")?,
            used_at: r.try_get("used_at")?,
            pairing_id: r.try_get("pairing_id")?,
            key_fingerprint: r.try_get("key_fingerprint")?,
            address: r.try_get("join_address")?,
            state: r.try_get("join_state")?,
            detail: r.try_get("join_detail")?,
            changed_at: r.try_get("join_changed_at")?,
            sealed: r.try_get("join_sealed")?,
            nonce: r.try_get("join_nonce")?,
            key_id: r.try_get("join_key_id")?,
        })
    }
}

/// One token's row by id.
///
/// # Errors
/// A database failure.
pub(crate) async fn row(tx: &mut Tx, id: Uuid) -> Result<Option<JoinRow>, Failure> {
    let q = format!(
        "SELECT {COLUMNS} FROM threads.runner_pairing_token WHERE id = $1 AND join_state IS NOT NULL"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(q))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(row.as_ref().map(JoinRow::from_row).transpose()?)
}

/// [`row`] in its own transaction.
///
/// # Errors
/// `Unavailable`.
pub async fn row_alone(deps: &ThreadsDeps, id: Uuid) -> Result<Option<JoinRow>, ThreadsError> {
    let cx = system(deps);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move { row(tx, id).await })
    })
    .await
    .map_err(ThreadsError::from)
}

/// Opens a row's sealed token. A value that does not open (another associated data, a changed
/// `seat_key`) or does not parse as a token is `None`, with one `error` log that never carries
/// the value.
#[must_use]
pub fn open_join_token(deps: &ThreadsDeps, row: &JoinRow) -> Option<PairingToken> {
    let (sealed, nonce) = (row.sealed.as_deref()?, row.nonce.as_deref()?);
    let opened = deps
        .seats
        .open_bytes(&aad(row.id), sealed, nonce)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|text| PairingToken::parse(&text).ok());
    if opened.is_none() {
        tracing::error!(
            token = %row.id,
            "a sealed join token does not open with the configured [threads] seat_key; it is left alone"
        );
    }
    opened
}

/// Clears the sealed value of tokens that can no longer need it: those that **expired**, and
/// used ones whose pairing is not `pending` any more (confirmed, cancelled, replaced, or gone).
/// A used token whose pairing is still `pending` keeps it until it expires. Returns
/// the number of rows cleared.
///
/// # Errors
/// `Unavailable`.
pub async fn sweep(deps: &ThreadsDeps) -> Result<u64, ThreadsError> {
    let cx = system(deps);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let now = cx.now();
        Box::pin(async move {
            let done = sqlx::query(
                "UPDATE threads.runner_pairing_token t
                 SET join_sealed = NULL, join_nonce = NULL, join_key_id = NULL
                 WHERE t.join_sealed IS NOT NULL
                   AND (t.expires_at <= $1
                        OR (t.used_at IS NOT NULL AND NOT EXISTS (
                              SELECT 1 FROM threads.runner_pairing p
                              WHERE p.id = t.pairing_id AND p.state = 'pending')))",
            )
            .bind(now)
            .execute(&mut **tx)
            .await?;
            Ok::<_, Failure>(done.rows_affected())
        })
    })
    .await
    .map_err(ThreadsError::from)
}

/// What an administrator sees of a join (the `RunnerJoin` of the API, mapped by the route).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinView {
    /// The token's id.
    pub token_id: Uuid,
    /// The profile name the token reserves.
    pub profile: Option<String>,
    /// `host[:port]` Wrapt dials, once known.
    pub address: Option<String>,
    /// `waiting`, `unreachable`, `refused`, `joined` or (an unused token past its expiry)
    /// `expired`.
    pub state: String,
    /// A short, non-secret reason.
    pub detail: Option<String>,
    /// When the state last changed.
    pub changed_at: Option<Timestamp>,
    /// When the token expires.
    pub expires_at: Timestamp,
    /// Whether a join used the token.
    pub used: bool,
}

fn view_of(row: JoinRow, now: Timestamp) -> JoinView {
    let used = row.used_at.is_some();
    let expired = !used && now.as_jiff() >= row.expires_at.as_jiff();
    JoinView {
        token_id: row.id,
        profile: row.profile,
        address: row.address,
        state: if expired {
            "expired".to_owned()
        } else {
            row.state.unwrap_or_else(|| "waiting".to_owned())
        },
        detail: row.detail,
        changed_at: row.changed_at,
        expires_at: row.expires_at,
        used,
    }
}

/// A join token's view, or `None` for an unknown token or one that is not a join token.
///
/// # Errors
/// A database failure.
pub(crate) async fn join_of(
    tx: &mut Tx,
    id: Uuid,
    now: Timestamp,
) -> Result<Option<JoinView>, Failure> {
    Ok(row(tx, id).await?.map(|row| view_of(row, now)))
}

/// [`join_of`] in its own transaction.
///
/// # Errors
/// `Unavailable`.
pub async fn join_of_alone(deps: &ThreadsDeps, id: Uuid) -> Result<Option<JoinView>, ThreadsError> {
    let cx = system(deps);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let now = cx.now();
        Box::pin(async move { join_of(tx, id, now).await })
    })
    .await
    .map_err(ThreadsError::from)
}

/// Sets the address Wrapt dials and resets the state to `waiting`, for a join token that is
/// unused and unexpired. Returns whether a row changed (`false`: unknown, not a join token, used
/// or expired).
///
/// # Errors
/// A database failure.
pub(crate) async fn set_address(
    tx: &mut Tx,
    id: Uuid,
    address: &str,
    now: Timestamp,
) -> Result<bool, Failure> {
    let done = sqlx::query(
        "UPDATE threads.runner_pairing_token
         SET join_address = $2, join_state = 'waiting', join_detail = NULL, join_changed_at = $3
         WHERE id = $1 AND join_state IS NOT NULL AND used_at IS NULL AND expires_at > $3",
    )
    .bind(id)
    .bind(address)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// [`set_address`] in its own transaction.
///
/// # Errors
/// `Unavailable`.
pub async fn set_address_alone(
    deps: &ThreadsDeps,
    id: Uuid,
    address: &str,
) -> Result<bool, ThreadsError> {
    let cx = system(deps);
    let address = address.to_owned();
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (address, now) = (address.clone(), cx.now());
        Box::pin(async move { set_address(tx, id, &address, now).await })
    })
    .await
    .map_err(ThreadsError::from)
}

/// A token the joiner works on.
#[derive(Debug, Clone)]
pub(crate) struct Candidate {
    pub(crate) row: JoinRow,
    /// Used by a join already: the machine is joined again with the recorded pairing id.
    pub(crate) rejoin: bool,
}

/// The tokens to join now (plan D5): **fresh** (sealed, address set, unused, unexpired) and
/// **re-join** (used by a join, the pairing still `pending` and `wrapt_dials`, its link not
/// `connected`, token unexpired, sealed value present, address set).
///
/// # Errors
/// A database failure.
pub(crate) async fn candidates(deps: &ThreadsDeps) -> Result<Vec<Candidate>, Failure> {
    let cx = system(deps);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let now = cx.now();
        Box::pin(async move {
            let q = format!(
                "SELECT {COLUMNS} FROM threads.runner_pairing_token t
                 WHERE t.join_sealed IS NOT NULL AND t.join_address IS NOT NULL
                   AND t.expires_at > $1
                   AND (t.used_at IS NULL
                        OR (t.pairing_id IS NOT NULL AND EXISTS (
                              SELECT 1 FROM threads.runner_pairing p
                              WHERE p.id = t.pairing_id AND p.state = 'pending'
                                AND p.link_direction = 'wrapt_dials'
                                AND COALESCE(p.link_state, '') <> 'connected')))
                 ORDER BY t.created_at"
            );
            let rows = sqlx::query(sqlx::AssertSqlSafe(q))
                .bind(now)
                .fetch_all(&mut **tx)
                .await?;
            let mut out = Vec::with_capacity(rows.len());
            for r in &rows {
                let row = JoinRow::from_row(r)?;
                out.push(Candidate {
                    rejoin: row.used_at.is_some(),
                    row,
                });
            }
            Ok::<_, Failure>(out)
        })
    })
    .await
}

/// Writes the join state of an **unused** token (the joiner's transitions): a no-op when the row
/// already holds this state and detail, or has been used meanwhile. Returns whether it changed.
///
/// # Errors
/// A database failure.
pub(crate) async fn write_join_state(
    deps: &ThreadsDeps,
    id: Uuid,
    state: &str,
    detail: Option<&str>,
) -> Result<bool, Failure> {
    let cx = system(deps);
    let (state, detail, now) = (state.to_owned(), detail.map(str::to_owned), cx.now());
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (state, detail) = (state.clone(), detail.clone());
        Box::pin(async move {
            let done = sqlx::query(
                "UPDATE threads.runner_pairing_token
                 SET join_state = $2, join_detail = $3, join_changed_at = $4
                 WHERE id = $1 AND used_at IS NULL AND join_state IS NOT NULL
                   AND (join_state IS DISTINCT FROM $2 OR join_detail IS DISTINCT FROM $3)",
            )
            .bind(id)
            .bind(&state)
            .bind(&detail)
            .bind(now)
            .execute(&mut **tx)
            .await?;
            Ok::<_, Failure>(done.rows_affected() > 0)
        })
    })
    .await
}
