//! The way back (OV4g plan D8): a Wrapt on a server moves to a computer.
//!
//! A computer has no address a server can reach, so the computer opens the connection and the
//! server runs the move protocol `wrapt-move.v1` as the client over it. Nothing in the protocol
//! changes: the bundle, the parts, the resume and the commit are OV4f's.
//!
//! * **The computer** ([`Dials`], [`run_dialer`]) keeps the address of the server and the
//!   rendezvous it dials with (`HMAC(K, "wrapt-move.v1 reverse")`, `K = SHA-256` of its setup
//!   code), opens `GET <server>/api/move/v1/reverse` with `Upgrade: wrapt-move`, and on the
//!   upgraded connection serves the move router as an HTTP/1.1 server. It dials again every 5
//!   seconds after a drop: before a claim (10 minutes at most), while it receives and after the
//!   commit until the source says the commit is **settled**, at most 30 days.
//! * **The server** ([`Waits`], [`ReverseRoute`], [`ReverseHub`]) stores the rendezvous hashed and
//!   the pasted code sealed (it proves the code in `claim`) when the administrator pastes it,
//!   matches an incoming
//!   rendezvous in constant time, and hands the upgraded connection to the hub. The hub is the
//!   [`Transport`] of the move: every request goes over the current connection; with none, it
//!   waits for the next dial and then fails as unreachable, which the source's retry and resume
//!   already handle. The computer of a cancelled move never gets to the hub: each of its dials is
//!   only used to tell it to let go, whatever other computer is awaited or connected by then.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::extract::{Request, State};
use axum::http::header::{CONNECTION, UPGRADE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use sqlx::Row;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_relocation_api::Via;
use wrapt_relocation_api::protocol::{HEADER_REVERSE_RENDEZVOUS, REVERSE_PATH, REVERSE_UPGRADE};

use crate::client::{
    ClientError, Transport, TransportFactory, USER_AGENT, WireRequest, WireResponse,
};
use crate::crypto::{Sealed, Sealer, SetupCode, b64_decode, b64_encode, ct_eq, sha256};
use crate::source::Attempts;
use crate::{RelocationError, SCHEMA};

/// How long a server waits for the computer's first dial after the administrator pasted the code.
pub const WAIT_MINUTES: i64 = 15;
/// How long a computer dials before a server claims it.
pub const PENDING_MINUTES: i64 = 10;
/// How long after the commit a computer gives up (the source's fallback is gone by then).
pub const GIVE_UP_DAYS: i64 = 30;
/// The sealing purpose of the pasted code a wait keeps.
const CODE_PURPOSE: &str = "reverse-code";
/// The sealing purpose of what a wait kept before the source proved its code: `K` only.
const OLD_KEY_PURPOSE: &str = "reverse-key";
/// What a wait made before the update says: it holds `K`, which cannot prove the code.
pub const OLD_WAIT: &str =
    "Wrapt was updated while it waited for the computer. Paste the computer's code again.";

fn cx(clock: &Arc<dyn Clock>) -> Ctx {
    Ctx::system("relocation.reverse", Arc::clone(clock))
}

fn plus_minutes(at: Timestamp, minutes: i64) -> Timestamp {
    Timestamp::from_microsecond(at.as_microsecond() + minutes * 60_000_000).unwrap_or(at)
}

fn plus_days(at: Timestamp, days: i64) -> Timestamp {
    Timestamp::from_microsecond(at.as_microsecond() + days * 86_400_000_000).unwrap_or(at)
}

// ====================================================================== the server's waits

/// Where a wait stands, as the administrator's page reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitState {
    /// Waiting for the computer's first dial.
    Waiting,
    /// The wait ran out before the computer dialed.
    Expired,
    /// The computer dialed; the move is being connected.
    Connecting,
    /// Connected: the move is a draft and goes on over the computer's connection.
    Connected,
    /// The computer dialed but the move could not be connected.
    Failed,
    /// Over.
    Closed,
}

impl WaitState {
    /// The wire word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Expired => "expired",
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Failed => "failed",
            Self::Closed => "closed",
        }
    }
}

/// A wait as the page shows it.
#[derive(Debug, Clone)]
pub struct WaitView {
    /// The wait.
    pub id: Uuid,
    /// Where it stands.
    pub state: WaitState,
    /// When it stops waiting for the first dial.
    pub expires_at: Timestamp,
    /// A plain sentence about why it failed.
    pub error: Option<String>,
}

/// What an incoming rendezvous matched.
#[derive(Debug, Clone)]
pub enum Lookup {
    /// Nothing the server knows (or knew): answered with a plain 404, nothing is written.
    Unknown,
    /// A wait that ran out: answered `410 move_reverse_expired`.
    Expired,
    /// A live wait, or the wait of a move that goes on.
    Live(Matched),
}

/// A live match.
#[derive(Debug, Clone)]
pub struct Matched {
    /// The wait.
    pub id: Uuid,
    /// It has not been claimed yet: this dial starts the move.
    pub first: bool,
    /// The cancelled attempt whose computer this is and that it has to be told about.
    pub cancelled: Option<Uuid>,
}

/// What the claim of a wait needs.
pub struct ClaimedWait {
    /// The wait.
    pub id: Uuid,
    /// The administrator who pasted the code.
    pub created_by: Option<Uuid>,
    /// The computer's code, which the claim proves.
    pub code: SetupCode,
}

/// What the first dial's claim of a wait found.
pub enum WaitClaim {
    /// This dial claimed the wait: it starts the move.
    Claimed(ClaimedWait),
    /// Another dial claimed it first, or it ran out: this dial only attaches its connection.
    Taken,
    /// The wait was made before the source proved its code (it kept `K` only). It failed with
    /// [`OLD_WAIT`]; the dial is turned away like an unknown one, so the computer goes on dialing
    /// until the administrator pastes the code again.
    Outdated,
}

/// Why a claim did not connect the move.
#[derive(Debug, Clone)]
pub struct ClaimFailure {
    /// The computer may dial again and the claim is tried again.
    pub retry: bool,
    /// A plain sentence for the administrator.
    pub message: String,
}

/// What starts the move when the computer first dials (the app's `move_connect`).
#[async_trait]
pub trait Claimer: Send + Sync {
    /// Runs `hello` and `claim` over the hub and keeps the draft attempt; returns its id.
    ///
    /// # Errors
    /// [`ClaimFailure`].
    async fn claim(&self, wait: ClaimedWait) -> Result<Uuid, ClaimFailure>;
}

/// The server's waits for a computer to dial.
#[derive(Clone)]
pub struct Waits {
    db: Db,
    clock: Arc<dyn Clock>,
    sealer: Result<Sealer, String>,
}

impl std::fmt::Debug for Waits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Waits").finish_non_exhaustive()
    }
}

impl Waits {
    /// The waits over `db`; `sealer` seals the setup key at rest.
    #[must_use]
    pub fn new(db: Db, clock: Arc<dyn Clock>, sealer: Result<Sealer, String>) -> Self {
        Self { db, clock, sealer }
    }

    fn sealer(&self) -> Result<&Sealer, RelocationError> {
        self.sealer
            .as_ref()
            .map_err(|e| RelocationError::Invalid(e.clone()))
    }

    async fn tx(&self) -> Result<Tx, RelocationError> {
        Ok(Tx::begin(&self.db, SCHEMA, &cx(&self.clock)).await?)
    }

    /// Starts waiting for the computer whose setup code is `code`: stores the rendezvous hashed
    /// and the code sealed (the claim proves it), for 15 minutes and one claim. An earlier wait
    /// that was never claimed is closed, and an ended wait for the same code (closed or failed,
    /// so never matched again) is deleted, so the same code can be pasted again.
    ///
    /// # Errors
    /// The seal key is missing, or a database failure.
    pub async fn create(
        &self,
        created_by: Uuid,
        code: &SetupCode,
    ) -> Result<(Uuid, Timestamp), RelocationError> {
        let sealer = self.sealer()?;
        let id = Uuid::now_v7();
        let sealed = sealer
            .seal(
                CODE_PURPOSE,
                "relocation.reverse_wait",
                &id.to_string(),
                code.text().as_bytes(),
            )
            .map_err(|e| RelocationError::Invalid(e.to_string()))?;
        let now = self.clock.now();
        let expires = plus_minutes(now, WAIT_MINUTES);
        let rendezvous_hash = sha256(&code.setup_key().rendezvous()).to_vec();
        let mut tx = self.tx().await?;
        sqlx::query(
            "UPDATE relocation.reverse_wait SET state = 'closed', updated_at = $1 \
             WHERE state IN ('waiting', 'claiming')",
        )
        .bind(now)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM relocation.reverse_wait \
             WHERE rendezvous_hash = $1 AND state IN ('closed', 'failed')",
        )
        .bind(&rendezvous_hash)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO relocation.reverse_wait (id, rendezvous_hash, key_sealed, key_nonce, \
             state, created_by, created_at, expires_at, updated_at) \
             VALUES ($1, $2, $3, $4, 'waiting', $5, $6, $7, $6)",
        )
        .bind(id)
        .bind(&rendezvous_hash)
        .bind(&sealed.ciphertext)
        .bind(&sealed.nonce)
        .bind(created_by)
        .bind(now)
        .bind(expires)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((id, expires))
    }

    /// What `rendezvous` (the 32 bytes a computer sent) matches. Every live row is compared, in
    /// constant time, whatever the first one says; nothing is written. The computer of a cancelled
    /// move is still let in while it has to be told.
    ///
    /// # Errors
    /// A database failure.
    pub async fn find(&self, rendezvous: &[u8]) -> Result<Lookup, RelocationError> {
        let wanted = sha256(rendezvous);
        let mut tx = self.tx().await?;
        let rows = sqlx::query(
            "SELECT w.id, w.rendezvous_hash, w.state, w.expires_at, \
                    CASE WHEN a.state = 'cancelled' AND a.target_release_pending \
                         THEN a.id END AS cancelled, \
                    (w.state = 'attached' AND a.id IS NOT NULL AND a.state <> 'cancelled' \
                     AND NOT EXISTS (SELECT 1 FROM relocation.attempt_event e \
                                     WHERE e.attempt_id = a.id AND e.kind = 'settled') \
                     AND NOT EXISTS (SELECT 1 FROM relocation.instance i \
                                     WHERE i.singleton AND i.fallback_deleted_at IS NOT NULL) \
                    ) AS attached_live \
             FROM relocation.reverse_wait w \
             LEFT JOIN relocation.attempt a ON a.id = w.attempt_id \
             WHERE w.state IN ('waiting', 'claiming', 'attached')",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        let now = self.clock.now();
        let mut found = Lookup::Unknown;
        for row in &rows {
            let hash: Vec<u8> = row.try_get("rendezvous_hash")?;
            if !ct_eq(&hash, &wanted) {
                continue;
            }
            let state: String = row.try_get("state")?;
            let expires: Timestamp = row.try_get("expires_at")?;
            let cancelled: Option<Uuid> = row.try_get("cancelled")?;
            let id: Uuid = row.try_get("id")?;
            let live = |first| {
                Lookup::Live(Matched {
                    id,
                    first,
                    cancelled,
                })
            };
            found = match state.as_str() {
                "waiting" if expires <= now => Lookup::Expired,
                "waiting" => live(true),
                "claiming" => live(false),
                "attached" if cancelled.is_some() || row.try_get::<bool, _>("attached_live")? => {
                    live(false)
                }
                _ => Lookup::Unknown,
            };
        }
        Ok(found)
    }

    /// The first dial claims the wait (once): `waiting` becomes `claiming`.
    /// [`WaitClaim::Taken`] when someone else claimed it first or it ran out;
    /// [`WaitClaim::Outdated`] for a wait made before the source proved its code (it kept `K`
    /// only), which fails with [`OLD_WAIT`].
    ///
    /// # Errors
    /// A database failure, or the seal key does not open the stored code.
    pub async fn claim(&self, id: Uuid) -> Result<WaitClaim, RelocationError> {
        let sealer = self.sealer()?;
        let now = self.clock.now();
        let mut tx = self.tx().await?;
        let row = sqlx::query(
            "UPDATE relocation.reverse_wait SET state = 'claiming', last_error = NULL, \
             updated_at = $2 WHERE id = $1 AND state = 'waiting' AND expires_at > $2 \
             RETURNING key_sealed, key_nonce, created_by",
        )
        .bind(id)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let Some(row) = row else {
            return Ok(WaitClaim::Taken);
        };
        let sealed = Sealed {
            ciphertext: row.try_get("key_sealed")?,
            nonce: row.try_get("key_nonce")?,
        };
        let row_id = id.to_string();
        let code = match sealer.open(CODE_PURPOSE, "relocation.reverse_wait", &row_id, &sealed) {
            Ok(bytes) => String::from_utf8(bytes)
                .map_err(|_| RelocationError::Invalid("the stored code is not valid".into()))?,
            Err(_)
                if sealer
                    .open(OLD_KEY_PURPOSE, "relocation.reverse_wait", &row_id, &sealed)
                    .is_ok() =>
            {
                self.release(
                    id,
                    &ClaimFailure {
                        retry: false,
                        message: OLD_WAIT.to_owned(),
                    },
                )
                .await?;
                return Ok(WaitClaim::Outdated);
            }
            Err(_) => return Err(RelocationError::Invalid("the seal key changed".into())),
        };
        Ok(WaitClaim::Claimed(ClaimedWait {
            id,
            created_by: row.try_get("created_by")?,
            code: SetupCode::parse(&code),
        }))
    }

    /// The claim connected the move: the wait stays `attached` to its attempt, so every later
    /// dial of the move is matched.
    ///
    /// # Errors
    /// A database failure.
    pub async fn attach(&self, id: Uuid, attempt: Uuid) -> Result<(), RelocationError> {
        let mut tx = self.tx().await?;
        sqlx::query(
            "UPDATE relocation.reverse_wait SET state = 'attached', attempt_id = $2, \
             last_error = NULL, updated_at = $3 WHERE id = $1",
        )
        .bind(id)
        .bind(attempt)
        .bind(self.clock.now())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The claim did not connect the move: the wait waits again (the computer dials again and
    /// the claim is retried) or, for a refusal that retrying cannot fix, fails.
    ///
    /// # Errors
    /// A database failure.
    pub async fn release(&self, id: Uuid, failure: &ClaimFailure) -> Result<(), RelocationError> {
        let mut tx = self.tx().await?;
        sqlx::query(
            "UPDATE relocation.reverse_wait SET state = $2, last_error = $3, updated_at = $4 \
             WHERE id = $1 AND state = 'claiming'",
        )
        .bind(id)
        .bind(if failure.retry { "waiting" } else { "failed" })
        .bind(&failure.message)
        .bind(self.clock.now())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The latest wait, as the page shows it; `None` when there was none or the move it started
    /// is over.
    ///
    /// # Errors
    /// A database failure.
    pub async fn view(&self) -> Result<Option<WaitView>, RelocationError> {
        let mut tx = self.tx().await?;
        let row = sqlx::query(
            "SELECT id, state, expires_at, last_error FROM relocation.reverse_wait \
             ORDER BY created_at DESC, id DESC LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let state: String = row.try_get("state")?;
        let expires_at: Timestamp = row.try_get("expires_at")?;
        let state = match state.as_str() {
            "waiting" if expires_at <= self.clock.now() => WaitState::Expired,
            "waiting" => WaitState::Waiting,
            "claiming" => WaitState::Connecting,
            "attached" => WaitState::Connected,
            "failed" => WaitState::Failed,
            _ => WaitState::Closed,
        };
        Ok(Some(WaitView {
            id: row.try_get("id")?,
            state,
            expires_at,
            error: row.try_get("last_error")?,
        }))
    }

    /// Settles the waits an exit interrupted in the middle of their claim. Claims run
    /// in the server process, so a `claiming` row found at start-up was cut short:
    ///
    /// * the claim got as far as the draft attempt: the wait is attached to it, and the
    ///   computer's next dial is matched as the move's own;
    /// * nothing was recorded and the wait is still within its time: it waits again, and the next
    ///   dial claims it (a computer that already holds the claim answers the new `hello` as not
    ///   fresh, which fails the wait with the computer's own sentence);
    /// * nothing was recorded and the wait ran out: it fails with a plain sentence.
    ///
    /// Returns how many waits were settled.
    ///
    /// # Errors
    /// A database failure.
    pub async fn recover_interrupted(&self) -> Result<usize, RelocationError> {
        let now = self.clock.now();
        let mut tx = self.tx().await?;
        let waits = sqlx::query(
            "SELECT id, created_at, expires_at FROM relocation.reverse_wait \
             WHERE state = 'claiming' ORDER BY created_at FOR UPDATE",
        )
        .fetch_all(&mut *tx)
        .await?;
        for wait in &waits {
            let id: Uuid = wait.try_get("id")?;
            let created: Timestamp = wait.try_get("created_at")?;
            let expires: Timestamp = wait.try_get("expires_at")?;
            // A move cannot start while another is open, so a way-back attempt made after the
            // wait began is the one this claim made.
            let attempt: Option<Uuid> = sqlx::query_scalar(
                "SELECT id FROM relocation.attempt WHERE via = 'reverse' \
                 AND state <> 'cancelled' AND created_at >= $1 \
                 ORDER BY created_at DESC, id DESC LIMIT 1",
            )
            .bind(created)
            .fetch_optional(&mut *tx)
            .await?;
            let (state, attempt, error) = match attempt {
                Some(attempt) => ("attached", Some(attempt), None),
                None if expires <= now => (
                    "failed",
                    None,
                    Some(
                        "The server restarted while the move was starting, and the wait ran out. Paste the code again."
                            .to_owned(),
                    ),
                ),
                None => ("waiting", None, None),
            };
            sqlx::query(
                "UPDATE relocation.reverse_wait SET state = $2, attempt_id = $3, \
                 last_error = $4, updated_at = $5 WHERE id = $1",
            )
            .bind(id)
            .bind(state)
            .bind(attempt)
            .bind(error)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(waits.len())
    }

    /// Closes the waits that have not been claimed (the administrator stopped waiting).
    ///
    /// # Errors
    /// A database failure.
    pub async fn close_open(&self) -> Result<(), RelocationError> {
        let mut tx = self.tx().await?;
        sqlx::query(
            "UPDATE relocation.reverse_wait SET state = 'closed', updated_at = $1 \
             WHERE state IN ('waiting', 'claiming')",
        )
        .bind(self.clock.now())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

// ====================================================================== the hub

/// One live connection of a computer: an HTTP/1.1 client over the upgraded stream.
struct Conn {
    id: u64,
    sender: tokio::sync::Mutex<hyper::client::conn::http1::SendRequest<Full<Bytes>>>,
}

/// The paces of the hub (a test shortens them).
#[derive(Debug, Clone, Copy)]
pub struct HubTuning {
    /// How long a request waits for the next dial when no connection is live (60 s).
    pub no_connection_wait: Duration,
    /// The bound of one request over a live connection (120 s: a part is 8 MiB).
    pub request_timeout: Duration,
}

impl Default for HubTuning {
    fn default() -> Self {
        Self {
            no_connection_wait: Duration::from_secs(60),
            request_timeout: Duration::from_secs(120),
        }
    }
}

/// The current connection of the computer a move goes to. One connection at a time: a new dial
/// replaces the old one. A move has one attempt at a time, so there is one slot.
pub struct ReverseHub {
    current: tokio::sync::watch::Sender<Option<Arc<Conn>>>,
    next: AtomicU64,
    tuning: HubTuning,
}

impl std::fmt::Debug for ReverseHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReverseHub").finish_non_exhaustive()
    }
}

impl Default for ReverseHub {
    fn default() -> Self {
        Self::new(HubTuning::default())
    }
}

impl ReverseHub {
    /// A hub with `tuning`.
    #[must_use]
    pub fn new(tuning: HubTuning) -> Self {
        let (current, _) = tokio::sync::watch::channel(None);
        Self {
            current,
            next: AtomicU64::new(1),
            tuning,
        }
    }

    /// Makes the upgraded stream `io` the current connection (the previous one is dropped).
    ///
    /// # Errors
    /// [`ClientError::Transport`] when the HTTP handshake over `io` fails.
    pub async fn attach<I>(&self, io: I) -> Result<(), ClientError>
    where
        I: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
    {
        let (sender, connection) = hyper::client::conn::http1::handshake::<_, Full<Bytes>>(io)
            .await
            .map_err(|_| ClientError::Transport("the connection could not be used".into()))?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let conn = Arc::new(Conn {
            id: self.next.fetch_add(1, Ordering::SeqCst),
            sender: tokio::sync::Mutex::new(sender),
        });
        self.current.send_replace(Some(conn));
        Ok(())
    }

    /// Whether a live connection is attached now.
    #[must_use]
    pub fn connected(&self) -> bool {
        self.current
            .borrow()
            .as_ref()
            .is_some_and(|conn| conn.alive())
    }

    /// Forgets the connection (the move is over): it ends, and a computer that is not done dials
    /// again.
    pub fn detach(&self) {
        self.current.send_replace(None);
    }

    /// The transport of the move over this hub.
    #[must_use]
    pub fn transport(self: &Arc<Self>) -> ReverseTransport {
        ReverseTransport {
            hub: Arc::clone(self),
        }
    }

    /// The live connection, or the next one that is attached within the wait.
    async fn live(&self) -> Option<Arc<Conn>> {
        let mut changes = self.current.subscribe();
        let deadline = tokio::time::Instant::now() + self.tuning.no_connection_wait;
        loop {
            let found = changes.borrow_and_update().clone();
            if let Some(conn) = found
                && conn.alive()
            {
                return Some(conn);
            }
            match tokio::time::timeout_at(deadline, changes.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) | Err(_) => return None,
            }
        }
    }

    fn drop_if(&self, id: u64) {
        self.current.send_if_modified(|current| {
            if current.as_ref().is_some_and(|conn| conn.id == id) {
                *current = None;
                true
            } else {
                false
            }
        });
    }
}

impl Conn {
    fn alive(&self) -> bool {
        // A request in flight holds the lock: the connection is in use, so it is open.
        self.sender
            .try_lock()
            .map_or(true, |sender| !sender.is_closed())
    }
}

/// The move's [`Transport`] over the hub: every request goes over the computer's current
/// connection.
#[derive(Clone)]
pub struct ReverseTransport {
    hub: Arc<ReverseHub>,
}

impl std::fmt::Debug for ReverseTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReverseTransport").finish_non_exhaustive()
    }
}

#[async_trait]
impl Transport for ReverseTransport {
    async fn send(&self, request: WireRequest) -> Result<WireResponse, ClientError> {
        let unreachable = || ClientError::Transport("the computer is not connected".into());
        let conn = self.hub.live().await.ok_or_else(unreachable)?;
        let mut builder = axum::http::Request::builder()
            .method(request.method.as_str())
            .uri(&request.path)
            .header("host", "wrapt-move.invalid")
            .header("user-agent", USER_AGENT);
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        let http = builder
            .body(Full::new(request.body))
            .map_err(|_| ClientError::Transport("bad request".into()))?;
        let attempt = async {
            let mut sender = conn.sender.lock().await;
            let response = sender.send_request(http).await.map_err(|_| ())?;
            let status = response.status().as_u16();
            let headers = response
                .headers()
                .iter()
                .filter_map(|(n, v)| Some((n.as_str().to_owned(), v.to_str().ok()?.to_owned())))
                .collect();
            let body = response
                .into_body()
                .collect()
                .await
                .map_err(|_| ())?
                .to_bytes();
            Ok::<_, ()>(WireResponse {
                status,
                headers,
                body,
            })
        };
        match tokio::time::timeout(self.hub.tuning.request_timeout, attempt).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(())) | Err(_) => {
                self.hub.drop_if(conn.id);
                Err(ClientError::Transport("the connection dropped".into()))
            }
        }
    }
}

/// Every address is the one computer at the other end.
impl TransportFactory for ReverseTransport {
    fn transport(&self, _address: &str) -> Result<Arc<dyn Transport>, ClientError> {
        Ok(Arc::new(self.clone()))
    }
}

/// A [`TransportFactory`] that sends `Via::Reverse` over the hub and everything else over `inner`.
pub struct ReverseTransports {
    inner: Arc<dyn TransportFactory>,
    hub: Arc<ReverseHub>,
}

impl ReverseTransports {
    /// `inner` for every address, the hub for the way back.
    #[must_use]
    pub fn new(inner: Arc<dyn TransportFactory>, hub: Arc<ReverseHub>) -> Self {
        Self { inner, hub }
    }
}

impl TransportFactory for ReverseTransports {
    fn transport(&self, address: &str) -> Result<Arc<dyn Transport>, ClientError> {
        self.inner.transport(address)
    }

    fn transport_via(&self, address: &str, via: Via) -> Result<Arc<dyn Transport>, ClientError> {
        if via == Via::Reverse {
            return Ok(Arc::new(self.hub.transport()));
        }
        self.inner.transport_via(address, via)
    }
}

// ====================================================================== the route

/// What the reverse route needs: the waits, the hub and, on a server that can start a move, what
/// starts it.
pub struct ReverseRoute {
    waits: Waits,
    hub: Arc<ReverseHub>,
    claimer: Option<Arc<dyn Claimer>>,
}

impl std::fmt::Debug for ReverseRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReverseRoute").finish_non_exhaustive()
    }
}

impl ReverseRoute {
    /// The route. A server that moved has no `claimer`: it only matches the wait of the move it
    /// already has.
    #[must_use]
    pub fn new(waits: Waits, hub: Arc<ReverseHub>, claimer: Option<Arc<dyn Claimer>>) -> Arc<Self> {
        Arc::new(Self {
            waits,
            hub,
            claimer,
        })
    }

    /// The hub the route hands connections to.
    #[must_use]
    pub fn hub(&self) -> &Arc<ReverseHub> {
        &self.hub
    }

    /// Tells the computer of the cancelled `attempt` to let go, over its own connection `io`, which
    /// then ends. A computer that did not hear it dials again.
    async fn release_computer(&self, attempt: Uuid, io: Upgraded) {
        let own = Arc::new(ReverseHub::new(HubTuning {
            no_connection_wait: Duration::ZERO,
            ..self.hub.tuning
        }));
        let told = async {
            own.attach(io).await.map_err(|e| e.to_string())?;
            let waits = &self.waits;
            let attempts =
                Attempts::new(waits.db.clone(), waits.clock.clone(), waits.sealer.clone());
            let row = attempts.get(attempt).await.map_err(|e| e.to_string())?;
            crate::release::tell(&attempts, &own.transport(), &row.ok_or("no such attempt")?).await
        };
        if let Err(reason) = told.await {
            tracing::info!(%reason, "move: the computer has not confirmed the release yet");
        }
    }
}

/// `GET /api/move/v1/reverse`: internal, outside the OpenAPI document.
pub fn reverse_router(route: Arc<ReverseRoute>) -> Router {
    Router::new()
        .route(REVERSE_PATH, get(dial))
        .with_state(route)
}

fn plain(status: StatusCode, code: &str) -> Response {
    let mut response = (status, format!("{{\"error\":\"{code}\"}}")).into_response();
    let headers = response.headers_mut();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    response
}

async fn dial(State(route): State<Arc<ReverseRoute>>, mut request: Request) -> Response {
    let rendezvous = request
        .headers()
        .get(HEADER_REVERSE_RENDEZVOUS)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| b64_decode(v).ok())
        .filter(|v| v.len() == 32);
    let Some(rendezvous) = rendezvous else {
        return plain(StatusCode::NOT_FOUND, "not_found");
    };
    let matched = match route.waits.find(&rendezvous).await {
        Ok(Lookup::Live(matched)) => matched,
        Ok(Lookup::Expired) => return plain(StatusCode::GONE, "move_reverse_expired"),
        Ok(Lookup::Unknown) => return plain(StatusCode::NOT_FOUND, "not_found"),
        Err(error) => {
            tracing::warn!(%error, "move: a reverse dial could not be matched");
            return plain(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
        }
    };
    let wants_upgrade = request
        .headers()
        .get(UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case(REVERSE_UPGRADE));
    if !wants_upgrade {
        let mut response = plain(StatusCode::UPGRADE_REQUIRED, "upgrade_required");
        response
            .headers_mut()
            .insert(UPGRADE, HeaderValue::from_static(REVERSE_UPGRADE));
        return response;
    }
    // The first dial claims the wait; a dial that lost the race only attaches its connection.
    let claimed = match (&route.claimer, matched.first) {
        (Some(_), true) => match route.waits.claim(matched.id).await {
            Ok(WaitClaim::Claimed(claimed)) => Some(claimed),
            Ok(WaitClaim::Taken) => None,
            // Not upgraded: the computer goes on dialing until the code is pasted again.
            Ok(WaitClaim::Outdated) => return plain(StatusCode::NOT_FOUND, "not_found"),
            Err(error) => {
                tracing::warn!(%error, "move: a reverse dial could not be claimed");
                return plain(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
            }
        },
        // A server that moved cannot start a move: an unclaimed wait is unknown to it.
        (None, true) => return plain(StatusCode::NOT_FOUND, "not_found"),
        _ => None,
    };
    let upgraded = hyper::upgrade::on(&mut request);
    let task = Arc::clone(&route);
    tokio::spawn(async move {
        let io = match upgraded.await {
            Ok(io) => io,
            Err(error) => {
                tracing::debug!(%error, "a reverse upgrade failed");
                if let Some(claimed) = claimed {
                    let failure = ClaimFailure {
                        retry: true,
                        message:
                            "The connection from the computer was lost. Wait for it to dial again."
                                .to_owned(),
                    };
                    let _ = task.waits.release(claimed.id, &failure).await;
                }
                return;
            }
        };
        if let Some(attempt) = matched.cancelled {
            task.release_computer(attempt, io).await;
            return;
        }
        if let Err(error) = task.hub.attach(io).await {
            tracing::debug!(%error, "a reverse connection could not be used");
            if let Some(claimed) = claimed {
                let failure = ClaimFailure {
                    retry: true,
                    message: "The connection from the computer could not be used.".to_owned(),
                };
                let _ = task.waits.release(claimed.id, &failure).await;
            }
            return;
        }
        // A cancel drops the connection it finds; this one may have come just after that.
        if let Ok(Lookup::Live(now)) = task.waits.find(&rendezvous).await
            && now.cancelled.is_some()
        {
            task.hub.detach();
        }
        if let (Some(claimed), Some(claimer)) = (claimed, task.claimer.clone()) {
            let id = claimed.id;
            match claimer.claim(claimed).await {
                Ok(attempt) => {
                    if let Err(error) = task.waits.attach(id, attempt).await {
                        tracing::warn!(%error, "move: a reverse wait could not be attached");
                    }
                }
                Err(failure) => {
                    if let Err(error) = task.waits.release(id, &failure).await {
                        tracing::warn!(%error, "move: a reverse wait could not be released");
                    }
                }
            }
        }
    });
    let mut response = StatusCode::SWITCHING_PROTOCOLS.into_response();
    let headers = response.headers_mut();
    headers.insert(UPGRADE, HeaderValue::from_static(REVERSE_UPGRADE));
    headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
    response
}

// ====================================================================== the computer's dials

/// Where a computer's dialer stands, as the setup entry shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialState {
    /// Opening the connection to the server.
    Dialing,
    /// Connected; the server has not started the move yet.
    Connected,
    /// The move is arriving.
    Receiving,
    /// The copy is restored and verified; the server switches over.
    Ready,
    /// The move committed on this computer.
    Committed,
    /// Not dialing any more.
    Stopped,
}

impl DialState {
    /// The wire word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dialing => "dialing",
            Self::Connected => "connected",
            Self::Receiving => "receiving",
            Self::Ready => "ready",
            Self::Committed => "committed",
            Self::Stopped => "stopped",
        }
    }
}

/// The dialer as the setup entry shows it.
#[derive(Debug, Clone)]
pub struct DialView {
    /// Where it stands.
    pub state: DialState,
    /// The server's origin.
    pub source_address: String,
    /// A plain sentence about the last thing that went wrong.
    pub last_error: Option<String>,
    /// When the code was issued.
    pub started_at: Timestamp,
}

/// The dial the computer keeps.
#[derive(Debug, Clone)]
pub struct DialRow {
    /// The dial.
    pub id: Uuid,
    /// The server's origin.
    pub source_address: String,
    /// The rendezvous.
    pub rendezvous: [u8; 32],
    /// When it started.
    pub started_at: Timestamp,
}

/// Why a dialer could not start.
#[derive(Debug)]
pub enum StartError {
    /// Another dialer is active.
    Active,
    /// Anything else.
    Other(RelocationError),
}

impl From<RelocationError> for StartError {
    fn from(error: RelocationError) -> Self {
        Self::Other(error)
    }
}

/// The computer's dial rows.
#[derive(Clone)]
pub struct Dials {
    db: Db,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for Dials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dials").finish_non_exhaustive()
    }
}

/// Whether `address` is a server a computer may dial: `https`, or `http` on a loopback name (one
/// computer, development and tests).
#[must_use]
pub fn dialable(address: &str) -> Option<String> {
    let url = url::Url::parse(address.trim()).ok()?;
    let host_ok = match url.host()? {
        url::Host::Domain(name) => name.eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
    };
    match url.scheme() {
        "https" => Some(url.origin().ascii_serialization()),
        "http" if host_ok => Some(url.origin().ascii_serialization()),
        _ => None,
    }
}

impl Dials {
    /// The dial rows over `db`.
    #[must_use]
    pub fn new(db: Db, clock: Arc<dyn Clock>) -> Self {
        Self { db, clock }
    }

    async fn tx(&self) -> Result<Tx, RelocationError> {
        Ok(Tx::begin(&self.db, SCHEMA, &cx(&self.clock)).await?)
    }

    /// Records the server to dial and the rendezvous.
    ///
    /// # Errors
    /// [`StartError::Active`] while another dialer is active.
    pub async fn start(
        &self,
        source_address: &str,
        rendezvous: [u8; 32],
    ) -> Result<Uuid, StartError> {
        let id = Uuid::now_v7();
        let now = self.clock.now();
        let mut tx = self.tx().await?;
        let inserted = sqlx::query(
            "INSERT INTO relocation.reverse_dial \
             (id, source_address, rendezvous, state, started_at, updated_at) \
             VALUES ($1, $2, $3, 'dialing', $4, $4)",
        )
        .bind(id)
        .bind(source_address)
        .bind(rendezvous.to_vec())
        .bind(now)
        .execute(&mut *tx)
        .await;
        match inserted {
            Ok(_) => {}
            Err(sqlx::Error::Database(db)) if db.is_unique_violation() => {
                return Err(StartError::Active);
            }
            Err(error) => return Err(RelocationError::from(error).into()),
        }
        tx.commit().await.map_err(RelocationError::from)?;
        Ok(id)
    }

    /// The dial that is not stopped, if any.
    ///
    /// # Errors
    /// A database failure.
    pub async fn active(&self) -> Result<Option<DialRow>, RelocationError> {
        let mut tx = self.tx().await?;
        let row = sqlx::query(
            "SELECT id, source_address, rendezvous, started_at FROM relocation.reverse_dial \
             WHERE state <> 'stopped'",
        )
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        row.map(|row| {
            let rendezvous: Vec<u8> = row.try_get("rendezvous")?;
            Ok(DialRow {
                id: row.try_get("id")?,
                source_address: row.try_get("source_address")?,
                rendezvous: <[u8; 32]>::try_from(rendezvous.as_slice()).map_err(|_| {
                    RelocationError::Invalid("a stored rendezvous is invalid".into())
                })?,
                started_at: row.try_get("started_at")?,
            })
        })
        .transpose()
    }

    async fn set(&self, id: Uuid, state: &str, error: Option<&str>) -> Result<(), RelocationError> {
        let mut tx = self.tx().await?;
        sqlx::query(
            "UPDATE relocation.reverse_dial SET state = $2, last_error = $3, updated_at = $4, \
             stopped_at = CASE WHEN $2 = 'stopped' THEN $4 ELSE stopped_at END \
             WHERE id = $1 AND state <> 'stopped'",
        )
        .bind(id)
        .bind(state)
        .bind(error)
        .bind(self.clock.now())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Stops the active dialer (the person asked, or it gave up). `reason` is a plain sentence
    /// or `None` for a stop the person asked for.
    ///
    /// # Errors
    /// A database failure.
    pub async fn stop(&self, reason: Option<&str>) -> Result<(), RelocationError> {
        if let Some(dial) = self.active().await? {
            self.set(dial.id, "stopped", reason).await?;
        }
        Ok(())
    }

    /// The dialer as the setup entry shows it: the latest row, with the receive it carries.
    ///
    /// # Errors
    /// A database failure.
    pub async fn view(&self) -> Result<Option<DialView>, RelocationError> {
        let mut tx = self.tx().await?;
        let row = sqlx::query(
            "SELECT source_address, state, last_error, started_at FROM relocation.reverse_dial \
             ORDER BY started_at DESC, id DESC LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let receive: Option<String> = sqlx::query_scalar(
            "SELECT r.state FROM relocation.receive r WHERE r.claimed_at >= \
             (SELECT d.started_at FROM relocation.reverse_dial d \
              ORDER BY d.started_at DESC, d.id DESC LIMIT 1) \
             ORDER BY r.claimed_at DESC LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let stored: String = row.try_get("state")?;
        let state = match (receive.as_deref(), stored.as_str()) {
            (Some("committed"), _) => DialState::Committed,
            (_, "stopped") => DialState::Stopped,
            (Some("ready"), _) => DialState::Ready,
            (Some("claimed" | "receiving" | "restoring" | "verifying"), _) => DialState::Receiving,
            (_, "connected") => DialState::Connected,
            _ => DialState::Dialing,
        };
        Ok(Some(DialView {
            state,
            source_address: row.try_get("source_address")?,
            last_error: row.try_get("last_error")?,
            started_at: row.try_get("started_at")?,
        }))
    }

    /// Why the dialer should stop now, if it should: what this dial's receive says (a receive of an
    /// earlier, cancelled move-back is not about it).
    async fn stop_reason(&self, dial: &DialRow) -> Result<Option<String>, RelocationError> {
        let mut tx = self.tx().await?;
        let row = sqlx::query(
            "SELECT state, settled_at, committed_at FROM relocation.receive \
             WHERE claimed_at >= $1 ORDER BY claimed_at DESC LIMIT 1",
        )
        .bind(dial.started_at)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let now = self.clock.now();
        let Some(row) = row else {
            return Ok((now >= plus_minutes(dial.started_at, PENDING_MINUTES))
                .then(|| "No server started the move within 10 minutes. Start again.".to_owned()));
        };
        let state: String = row.try_get("state")?;
        let settled: Option<Timestamp> = row.try_get("settled_at")?;
        let committed: Option<Timestamp> = row.try_get("committed_at")?;
        if settled.is_some() {
            return Ok(Some("The server confirmed the move.".to_owned()));
        }
        if state == "committed" && committed.is_some_and(|at| now >= plus_days(at, GIVE_UP_DAYS)) {
            return Ok(Some(
                "The server did not confirm the move in 30 days.".to_owned(),
            ));
        }
        if matches!(state.as_str(), "released" | "aborted") {
            return Ok(Some("The move was released.".to_owned()));
        }
        Ok(None)
    }

    /// Whether this dial has a receive (an older move's receive is not about it).
    async fn has_receive(&self, dial: &DialRow) -> Result<bool, RelocationError> {
        let mut tx = self.tx().await?;
        let any: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM relocation.receive WHERE claimed_at >= $1)",
        )
        .bind(dial.started_at)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(any)
    }
}

/// The paces of the dialer (a test shortens them).
#[derive(Debug, Clone, Copy)]
pub struct DialTuning {
    /// The wait before dialing again (5 s).
    pub redial: Duration,
    /// How often a live connection checks whether it should stop (1 s).
    pub poll: Duration,
    /// How long a dial may take to be answered (15 s).
    pub dial_timeout: Duration,
    /// How long a closing connection may finish its request (5 s).
    pub drain: Duration,
}

impl Default for DialTuning {
    fn default() -> Self {
        Self {
            redial: Duration::from_secs(5),
            poll: Duration::from_secs(1),
            dial_timeout: Duration::from_secs(15),
            drain: Duration::from_secs(5),
        }
    }
}

/// Why one dial did not give a connection.
enum DialError {
    /// The server does not know the rendezvous.
    Unknown,
    /// The server's wait ran out.
    Expired,
    /// Anything else, as a plain sentence.
    Other(String),
}

async fn dial_once(dial: &DialRow, tuning: DialTuning) -> Result<reqwest::Upgraded, DialError> {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
    let unreachable = || DialError::Other("Could not reach the server.".to_owned());
    let client = reqwest::Client::builder()
        .http1_only()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(tuning.dial_timeout)
        .user_agent(USER_AGENT)
        .build()
        .map_err(|_| unreachable())?;
    let url = format!(
        "{}{REVERSE_PATH}",
        dial.source_address.trim_end_matches('/')
    );
    let sent = tokio::time::timeout(
        tuning.dial_timeout,
        client
            .get(url)
            .header(reqwest::header::CONNECTION, "upgrade")
            .header(reqwest::header::UPGRADE, REVERSE_UPGRADE)
            .header(HEADER_REVERSE_RENDEZVOUS, b64_encode(&dial.rendezvous))
            .send(),
    )
    .await;
    let Ok(Ok(response)) = sent else {
        return Err(unreachable());
    };
    match response.status().as_u16() {
        101 => response.upgrade().await.map_err(|_| unreachable()),
        404 => Err(DialError::Unknown),
        410 => Err(DialError::Expired),
        other => Err(DialError::Other(format!("The server answered {other}."))),
    }
}

/// Runs the active dialer until it stops or `token` is cancelled, serving `router` (the move
/// protocol) over every connection it makes. Returns when there is no active dialer, so a caller
/// parks until a new one starts.
///
/// # Errors
/// A database failure that ends this run; the caller starts it again.
pub async fn run_dialer(
    dials: &Dials,
    router: Router,
    token: &CancellationToken,
    tuning: DialTuning,
) -> Result<(), RelocationError> {
    loop {
        let Some(dial) = dials.active().await? else {
            return Ok(());
        };
        if let Some(reason) = dials.stop_reason(&dial).await? {
            dials.set(dial.id, "stopped", Some(&reason)).await?;
            return Ok(());
        }
        match dial_once(&dial, tuning).await {
            Ok(upgraded) => {
                dials.set(dial.id, "connected", None).await?;
                let ended = serve_connection(
                    dials,
                    &dial,
                    TokioIo::new(upgraded),
                    router.clone(),
                    token,
                    tuning,
                )
                .await;
                if token.is_cancelled() {
                    return Ok(());
                }
                match ended {
                    Ended::Stop(reason) => {
                        dials.set(dial.id, "stopped", Some(&reason)).await?;
                        return Ok(());
                    }
                    Ended::Dropped => {
                        dials
                            .set(
                                dial.id,
                                "dialing",
                                Some("The connection to the server dropped. Dialing again."),
                            )
                            .await?;
                    }
                }
            }
            Err(DialError::Unknown) => {
                // Before the move starts the server has not been given the code yet: keep
                // dialing. Once a move started here, a server that does not know it any more
                // (its copy was deleted) will never ask again.
                if dials.has_receive(&dial).await? {
                    dials
                        .set(
                            dial.id,
                            "stopped",
                            Some("The server no longer knows this move."),
                        )
                        .await?;
                    return Ok(());
                }
                dials
                    .set(
                        dial.id,
                        "dialing",
                        Some("The server is not waiting for this code yet. Paste the code on the server."),
                    )
                    .await?;
            }
            Err(DialError::Expired) => {
                dials
                    .set(
                        dial.id,
                        "stopped",
                        Some("The server stopped waiting for this code. Start again."),
                    )
                    .await?;
                return Ok(());
            }
            Err(DialError::Other(message)) => {
                dials.set(dial.id, "dialing", Some(&message)).await?;
            }
        }
        tokio::select! {
            () = token.cancelled() => return Ok(()),
            () = tokio::time::sleep(tuning.redial) => {}
        }
    }
}

/// How a served connection ended.
enum Ended {
    /// The connection dropped: dial again.
    Dropped,
    /// The dialer has to stop, with the plain reason.
    Stop(String),
}

/// Serves `router` as an HTTP/1.1 server over `io` until it drops, the dialer has to stop, or
/// `token` is cancelled (then the request being answered is finished first).
async fn serve_connection<I>(
    dials: &Dials,
    dial: &DialRow,
    io: I,
    router: Router,
    token: &CancellationToken,
    tuning: DialTuning,
) -> Ended
where
    I: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let service = TowerToHyperService::new(router);
    let connection = hyper::server::conn::http1::Builder::new().serve_connection(io, service);
    tokio::pin!(connection);
    let mut stop = None;
    loop {
        tokio::select! {
            _ = connection.as_mut() => return stop.map_or(Ended::Dropped, Ended::Stop),
            () = token.cancelled() => {
                connection.as_mut().graceful_shutdown();
                let _ = tokio::time::timeout(tuning.drain, connection.as_mut()).await;
                return Ended::Dropped;
            }
            () = tokio::time::sleep(tuning.poll), if stop.is_none() => {
                match dials.stop_reason(dial).await {
                    Ok(Some(reason)) => {
                        stop = Some(reason);
                        connection.as_mut().graceful_shutdown();
                        let _ = tokio::time::timeout(tuning.drain, connection.as_mut()).await;
                        return stop.map_or(Ended::Dropped, Ended::Stop);
                    }
                    Ok(None) => {}
                    Err(error) => tracing::warn!(%error, "move: the dialer could not check its state"),
                }
                // The person stopped it, or another process did.
                if dials.active().await.ok().flatten().is_none_or(|row| row.id != dial.id) {
                    connection.as_mut().graceful_shutdown();
                    let _ = tokio::time::timeout(tuning.drain, connection.as_mut()).await;
                    return Ended::Stop("Stopped.".to_owned());
                }
            }
        }
    }
}

/// Wakes the task that runs the dialer when a dial row is written, so it can park until then.
#[derive(Debug, Default)]
pub struct DialKick(tokio::sync::Notify);

impl DialKick {
    /// Wakes the dialer task: a dial row was written.
    pub fn kick(&self) {
        self.0.notify_one();
    }

    /// Waits for a kick.
    pub async fn kicked(&self) {
        self.0.notified().await;
    }
}
