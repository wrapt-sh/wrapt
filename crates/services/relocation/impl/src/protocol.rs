//! The protocol server of `wrapt-move.v1` (plan D3): the target's routes under `/api/move/v1`.
//!
//! * `hello` and `claim` (anonymous, rate limited by the host's auth class): the handshake. A
//!   server that does not hold the setup code cannot make a valid answer, and an unknown code
//!   gets the same answer, after the same work, as any other refusal of its kind. The handshake
//!   key is the token's hash, which a server a move creates gets through published values, so a
//!   `claim` is recorded only with the source's proof of the code itself
//!   ([`crate::crypto::verify_claim_proof`]); a `hello` from a source that does not announce the
//!   proof is refused (`source_older`).
//! * Everything under `receives/{id}` is authenticated by the session keys. **Writes** carry a
//!   sequence number and are recorded **exactly once, in the transaction of their effect** (review
//!   M2): the next number is applied; the same number with the same hash returns the recorded
//!   answer again (a lost response); anything else is a `sequence_conflict` that tells the source
//!   what the last applied write was. **Reads** carry a fresh nonce. Every answer carries
//!   `HMAC(k_auth_t, status, number or nonce, SHA-256(body))`.
//! * A receive that is over (`committed`, `released`, `aborted`) records nothing new: it answers an
//!   exact replay of its last write (so a lost commit acknowledgement is answered for 35 days) and
//!   refuses everything else with a MAC'd `committed`, `discarded` or `aborted`.
//!
//! What only the app knows (identity, storage, the binary), the restore and the emptying are
//! behind [`TargetHost`], [`RestorePipeline`] and [`DiscardHooks`] (see [`crate::target`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use axum::routing::{any, get, post};
use bytes::Bytes;
use sqlx::Row;
use tokio_util::task::TaskTracker;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_relocation_api::protocol::{
    BeginBundleRequestV1, BeginBundleResponseV1, ClaimRequestV1, ClaimResponseV1, CommitRequestV1,
    DiscardRequestV1, DiscardThen, FailureV1, FinishBundleRequestV1, HEADER_ANSWER_MAC, HEADER_MAC,
    HEADER_NONCE, HEADER_RECEIVE, HEADER_SEQ, HelloRequestV1, HelloResponseV1, PartResponseV1,
    ProtocolErrorV1, ProviderTestRequestV1, ProviderTestResultV1, PublicStatusV1, ReceiveStatusV1,
    StateResponseV1, TargetKeyV1,
};
use wrapt_relocation_api::protocol::{
    FEATURE_COMPUTER, FEATURE_RUNNER_LINKS, FEATURE_SOURCE_PROOF,
};
use wrapt_relocation_api::{FailureReason, PROTOCOL, ReceiveState, Step};

use crate::crypto::{
    Binding, Ephemeral, Key32, Sealer, SessionKeys, SetupKey, answer_mac, b64_decode, b64_encode,
    ct_eq, hex_decode, hex_encode, random_bytes, sha256, verify_claim_proof, verify_request_mac,
};
use crate::state::{ReceiveEvent, receive_next};
use crate::target::{
    DiscardHooks, Freshness, PartStore, ReceiveRow, Reexec, ReexecReason, RestoreJob,
    RestorePipeline, TargetHost, lock_receive, notify_mode, open_data_key, open_session_keys,
};
use crate::wire::{hello_transcript_hash, part_key, receive_prefix, request_hash};
use crate::{RelocationError, SCHEMA};

/// How long a hello waits for its claim: the target keeps the session keys in memory this long.
pub const HELLO_TTL: Duration = Duration::from_secs(600);
/// The most hellos waiting for a claim at once.
const MAX_PENDING_HELLOS: usize = 16;
/// The largest body of anything but a part.
pub const SMALL_BODY_LIMIT: usize = 64 * 1024;
/// The largest body of a part upload: 8 MiB of ciphertext plus its tag and slack.
pub const PART_BODY_LIMIT: usize = 8 * 1024 * 1024 + 64 * 1024;
/// The most parts a bundle may announce.
const MAX_PARTS: u32 = 1_000_000;

struct PendingHello {
    keys: SessionKeys,
    transcript: [u8; 32],
    token_id: Uuid,
    /// The matched token's hash: what the claim's proof is checked against.
    token_hash: [u8; 32],
    source_origin: String,
    source_release: String,
    at: Instant,
}

/// Everything the protocol routes need. Cheap to clone behind an [`Arc`].
pub struct TargetServices {
    db: Db,
    clock: Arc<dyn Clock>,
    sealer: Result<Sealer, String>,
    host: Arc<dyn TargetHost>,
    parts: Arc<dyn PartStore>,
    restore: Arc<dyn RestorePipeline>,
    discard: Arc<dyn DiscardHooks>,
    reexec: Arc<dyn Reexec>,
    hellos: Mutex<HashMap<Uuid, PendingHello>>,
    /// The running restore of each receive, so a discard can stop it before it empties.
    runs: Mutex<HashMap<Uuid, Run>>,
    /// Held by the task that empties this server, for as long as it lives.
    emptying: Arc<tokio::sync::Mutex<()>>,
}

/// A restore that was started, as one of `tasks` with all that it started itself
/// ([`RestoreJob::tasks`]).
#[derive(Clone)]
struct Run {
    restore: tokio::task::AbortHandle,
    tasks: TaskTracker,
}

/// How long a discard waits for a cancelled restore to wind down before it gives up (the discard
/// is then not recorded and can be sent again).
const RESTORE_STOP_WAIT: Duration = Duration::from_secs(30);

/// How long emptying this server may take before it is given up, so that one that hangs does not
/// hold the receive for ever. The next request starts over; what is deleted stays deleted
/// ([`retire`]).
const EMPTY_LIMIT: Duration = Duration::from_secs(60 * 60);

impl std::fmt::Debug for TargetServices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TargetServices").finish_non_exhaustive()
    }
}

/// The parts [`TargetServices::new`] is built from.
pub struct TargetParts {
    /// The database (the `relocation` schema is reached through [`Tx`]).
    pub db: Db,
    /// The clock.
    pub clock: Arc<dyn Clock>,
    /// The seal key, or why there is none (a self-hosted server without `relocation.seal_key`).
    pub sealer: Result<Sealer, String>,
    /// What only the app knows.
    pub host: Arc<dyn TargetHost>,
    /// The staged parts.
    pub parts: Arc<dyn PartStore>,
    /// Group D2's restore.
    pub restore: Arc<dyn RestorePipeline>,
    /// Group D2's emptying.
    pub discard: Arc<dyn DiscardHooks>,
    /// The restart seam.
    pub reexec: Arc<dyn Reexec>,
}

impl TargetServices {
    /// The services over `parts`.
    #[must_use]
    pub fn new(parts: TargetParts) -> Arc<Self> {
        Arc::new(Self {
            db: parts.db,
            clock: parts.clock,
            sealer: parts.sealer,
            host: parts.host,
            parts: parts.parts,
            restore: parts.restore,
            discard: parts.discard,
            reexec: parts.reexec,
            hellos: Mutex::new(HashMap::new()),
            runs: Mutex::new(HashMap::new()),
            emptying: Arc::default(),
        })
    }

    /// Starts the restore of `job` in the background and keeps its handle.
    fn start_restore(&self, job: RestoreJob) {
        let id = job.receive_id;
        let tasks = job.tasks.clone();
        let restore = Arc::clone(&self.restore);
        let task = tasks.spawn(async move { restore.run(job).await });
        let run = Run {
            restore: task.abort_handle(),
            tasks,
        };
        let old = self
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, run);
        if let Some(old) = old {
            old.restore.abort();
        }
    }

    /// Cancels the restore of `id`, if one runs in this process, and waits until it is gone: its
    /// future is dropped (the child processes it started are killed with it), and what it had begun
    /// to write is finished. A discard calls this before it empties, so the old run cannot write
    /// into the emptied target.
    async fn stop_restore(&self, id: Uuid) -> Result<(), RelocationError> {
        let runs = || {
            self.runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        let Some(run) = runs().get(&id).cloned() else {
            return Ok(());
        };
        run.restore.abort();
        run.tasks.close();
        match tokio::time::timeout(RESTORE_STOP_WAIT, run.tasks.wait()).await {
            Ok(()) => {
                runs().remove(&id);
                Ok(())
            }
            // It stays known: the next request has to wait for it too.
            Err(_) => Err(RelocationError::Invalid(
                "the running restore did not stop in time".into(),
            )),
        }
    }

    /// The database.
    #[must_use]
    pub fn db(&self) -> &Db {
        &self.db
    }

    /// The clock.
    #[must_use]
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// The restart seam.
    #[must_use]
    pub fn reexec(&self) -> &Arc<dyn Reexec> {
        &self.reexec
    }

    /// What only the app knows.
    #[must_use]
    pub fn host(&self) -> &Arc<dyn TargetHost> {
        &self.host
    }

    /// The seal key's sealer, or why there is none.
    ///
    /// # Errors
    /// The refusal text (`run wrapt server upgrade`).
    pub fn sealer(&self) -> Result<&Sealer, &str> {
        self.sealer.as_ref().map_err(String::as_str)
    }

    fn cx(&self) -> Ctx {
        Ctx::system("relocation.target", Arc::clone(&self.clock))
    }
}

/// The protocol routes. Merge them into the normal server's router and the fenced server's.
pub fn router(services: Arc<TargetServices>) -> Router {
    Router::new()
        .route("/api/move/v1/hello", post(hello))
        .route("/api/move/v1/claim", post(claim))
        .route("/api/move/v1/status", get(status))
        .route("/api/move/v1/receives/{*rest}", any(receive))
        .with_state(services)
}

// ---- answers ----

fn json_response(status: u16, body: Vec<u8>, mac: Option<[u8; 32]>) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() =
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(mac) = mac
        && let Ok(value) = HeaderValue::from_str(&hex_encode(&mac))
    {
        headers.insert(HEADER_ANSWER_MAC, value);
    }
    response
}

fn error_body(code: &str, detail: Option<&str>) -> Vec<u8> {
    serde_json::to_vec(&ProtocolErrorV1 {
        error: code.to_owned(),
        detail: detail.map(str::to_owned),
    })
    .unwrap_or_default()
}

/// An unauthenticated refusal (the caller proved nothing, so there is nothing to MAC).
fn refuse(status: u16, code: &str, detail: &str) -> Response {
    json_response(status, error_body(code, Some(detail)), None)
}

fn internal(error: impl std::fmt::Display) -> Response {
    tracing::warn!(%error, "move protocol: an internal failure");
    refuse(500, "internal", "the move could not be served; try again")
}

fn to_json<T: serde::Serialize>(value: &T) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_default()
}

// ---- hello ----

async fn relocation_is_idle(services: &TargetServices) -> Result<bool, RelocationError> {
    let mut tx = Tx::begin(&services.db, SCHEMA, &services.cx()).await?;
    let busy: bool = sqlx::query_scalar(
        "SELECT (SELECT mode <> 'normal' FROM relocation.instance) \
         OR EXISTS (SELECT 1 FROM relocation.attempt WHERE state <> 'cancelled') \
         OR EXISTS (SELECT 1 FROM relocation.receive WHERE state NOT IN ('released', 'aborted'))",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(!busy)
}

async fn hello(State(services): State<Arc<TargetServices>>, body: Bytes) -> Response {
    if body.len() > SMALL_BODY_LIMIT {
        return refuse(413, "too_large", "the request is too large");
    }
    let Ok(request) = serde_json::from_slice::<HelloRequestV1>(&body) else {
        return refuse(400, "bad_request", "the hello request is not valid");
    };
    if request.proto != PROTOCOL {
        return refuse(400, "unsupported_protocol", "the protocol is not supported");
    }
    // Before any code is looked at, so the answer says nothing about which codes exist: a source
    // that will not prove its code could claim with the token's hash alone.
    if !request.features.iter().any(|f| f == FEATURE_SOURCE_PROOF) {
        return refuse(
            409,
            "source_older",
            "the Wrapt you move from is older than this server: update it, then connect again",
        );
    }
    if let Err(reason) = services.sealer() {
        return refuse(503, "seal_key_missing", reason);
    }
    let idle = match relocation_is_idle(&services).await {
        Ok(idle) => idle,
        Err(error) => return internal(error),
    };
    if !idle {
        return refuse(
            409,
            "target_not_fresh",
            "this server already holds a move or a restore",
        );
    }
    match services.host.fresh().await {
        Ok(Freshness::Fresh) => {}
        Ok(Freshness::NotFresh(why)) => return refuse(409, "target_not_fresh", &why),
        Err(error) => return internal(error),
    }
    let tokens = match services.host.setup_tokens().await {
        Ok(tokens) => tokens,
        Err(error) => return internal(error),
    };
    // Every live token is compared, in constant time, whatever the code id looks like.
    let mut matched: Option<(Uuid, [u8; 32], SetupKey)> = None;
    for token in &tokens {
        let key = SetupKey::from_hash(token.hash);
        if ct_eq(key.code_id().as_bytes(), request.code_id.as_bytes()) && matched.is_none() {
            matched = Some((token.id, token.hash, key));
        }
    }
    // The same work happens whether or not the code is known: keys are made and derived either
    // way, so neither the answer nor its shape tells a stranger which codes exist.
    let (token_id, token_hash, key, known) = match matched {
        Some((id, hash, key)) => (id, hash, key, true),
        None => {
            let random = random_bytes::<32>().unwrap_or([0; 32]);
            (Uuid::nil(), random, SetupKey::from_hash(random), false)
        }
    };
    let built = build_hello(&services, &request, &body, &key).await;
    if !known {
        return refuse(
            403,
            "unknown_code",
            "the setup code is not known to this server",
        );
    }
    let (answer, keys, transcript) = match built {
        Ok(Ok(built)) => built,
        Ok(Err(response)) => return response,
        Err(error) => return internal(error),
    };
    {
        let mut pending = services
            .hellos
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        pending.retain(|_, hello| hello.at.elapsed() < HELLO_TTL);
        if pending.len() >= MAX_PENDING_HELLOS {
            return refuse(429, "too_many_requests", "too many connections are waiting");
        }
        let Ok(receive_id) = Uuid::parse_str(&answer.receive_id) else {
            return internal("receive id");
        };
        pending.insert(
            receive_id,
            PendingHello {
                keys,
                transcript,
                token_id,
                token_hash,
                source_origin: request.source_origin.clone(),
                source_release: request.source_release.clone(),
                at: Instant::now(),
            },
        );
    }
    json_response(200, to_json(&answer), None)
}

type HelloBuilt = Result<(HelloResponseV1, SessionKeys, [u8; 32]), Response>;

/// The version and prefix checks and the key derivation of a hello.
async fn build_hello(
    services: &TargetServices,
    request: &HelloRequestV1,
    raw: &[u8],
    key: &SetupKey,
) -> Result<HelloBuilt, RelocationError> {
    let eph = Ephemeral::generate().map_err(|e| RelocationError::Invalid(e.to_string()))?;
    let target_pub = eph.public();
    let nonce = random_bytes::<16>().map_err(|e| RelocationError::Invalid(e.to_string()))?;
    let facts = services
        .host
        .facts()
        .await
        .map_err(RelocationError::Invalid)?;
    for (schema, version) in &request.migrations_max {
        match services.host.embedded_max(schema) {
            Some(max) if *version <= max => {}
            _ => {
                return Ok(Err(refuse(
                    409,
                    "target_older",
                    &format!("this server is older than the source (schema {schema})"),
                )));
            }
        }
    }
    let prefix = services.host.bucket_prefix();
    if request.bucket_prefix != prefix {
        return Ok(Err(refuse(
            409,
            "bucket_prefix_mismatch",
            &format!(
                "set files.bucket_prefix to \"{}\" on this server: the source uses it and stored files name their bucket",
                request.bucket_prefix
            ),
        )));
    }
    let receive_id = Uuid::now_v7().to_string();
    // Only what the source asked for: an older one gets exactly the answer it verifies.
    let asked = |feature: &str| request.features.iter().any(|f| f == feature);
    let mut answer = HelloResponseV1 {
        receive_id,
        target_nonce: b64_encode(&nonce),
        target_eph_pub: b64_encode(&target_pub),
        target_origin: services.host.origin(),
        target_release: services.host.release(),
        file_providers: facts.file_providers,
        sign_in: facts.sign_in,
        fresh: true,
        runner_links: if asked(FEATURE_RUNNER_LINKS) {
            services.host.runner_links().await
        } else {
            None
        },
        computer: if asked(FEATURE_COMPUTER) {
            services.host.computer().await
        } else {
            None
        },
        target_key: None,
        mac_t: String::new(),
    };
    // Only for a source that asked (ADR-0125 R1): the key's public half joins the MAC'd answer
    // digest, and the signature, made once the transcript is known, sits outside it.
    let target_key = if request
        .features
        .iter()
        .any(|f| f == wrapt_relocation_api::protocol::FEATURE_TARGET_KEY)
    {
        let sealer = services
            .sealer()
            .map_err(|e| RelocationError::Invalid(e.to_owned()))?;
        let target_key = sealer
            .target_key(key)
            .map_err(|e| RelocationError::Invalid(e.to_string()))?;
        answer.target_key = Some(TargetKeyV1 {
            public: b64_encode(&target_key.public()),
            signature: String::new(),
        });
        Some(target_key)
    } else {
        None
    };
    let transcript =
        hello_transcript_hash(raw, &answer).map_err(|e| RelocationError::Invalid(e.to_string()))?;
    if let (Some(target_key), Some(field)) = (target_key, answer.target_key.as_mut()) {
        let signature = target_key
            .sign_hello(&transcript)
            .map_err(|e| RelocationError::Invalid(e.to_string()))?;
        field.signature = b64_encode(&signature);
    }
    let source_pub =
        b64_decode(&request.source_eph_pub).map_err(|e| RelocationError::Invalid(e.to_string()));
    let Ok(source_pub) = source_pub else {
        return Ok(Err(refuse(
            400,
            "bad_request",
            "the ephemeral key is not valid",
        )));
    };
    let Ok(keys) = eph.establish(&source_pub, key, &transcript) else {
        return Ok(Err(refuse(
            400,
            "bad_request",
            "the ephemeral key is not valid",
        )));
    };
    answer.mac_t = hex_encode(&key.hello_mac(&transcript));
    Ok(Ok((answer, keys, transcript)))
}

// ---- claim ----

async fn claim(State(services): State<Arc<TargetServices>>, body: Bytes) -> Response {
    if body.len() > SMALL_BODY_LIMIT {
        return refuse(413, "too_large", "the request is too large");
    }
    let Ok(request) = serde_json::from_slice::<ClaimRequestV1>(&body) else {
        return refuse(400, "bad_request", "the claim request is not valid");
    };
    let Ok(receive_id) = Uuid::parse_str(&request.receive_id) else {
        return refuse(400, "bad_request", "the receive id is not valid");
    };
    let Ok(sealer) = services.sealer() else {
        return refuse(503, "seal_key_missing", "run `wrapt server upgrade`");
    };
    let Ok(mac_s) = hex_decode(&request.mac_s) else {
        return refuse(403, "bad_mac", "the claim is not authentic");
    };
    // A claim whose answer was lost is sent again: the stored receive answers it, from the
    // database, so the retry also works after the restart a claim causes.
    match crate::target::load_receive(&services.db, &services.clock, receive_id).await {
        Ok(Some(row)) => {
            let Ok(keys) = open_session_keys(sealer, &row) else {
                return refuse(503, "seal_key_changed", "the move's seal key changed");
            };
            let Ok(transcript) = <[u8; 32]>::try_from(row.transcript_hash.as_slice()) else {
                return internal("transcript");
            };
            if keys.verify_claim_mac_s(&transcript, &mac_s).is_err() {
                return refuse(403, "bad_mac", "the claim is not authentic");
            }
            return claim_answer(&keys, &transcript);
        }
        Ok(None) => {}
        Err(error) => return internal(error),
    }
    let pending = {
        let mut hellos = services
            .hellos
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        hellos.retain(|_, hello| hello.at.elapsed() < HELLO_TTL);
        hellos.remove(&receive_id)
    };
    let Some(pending) = pending else {
        return refuse(
            404,
            "unknown_receive",
            "no hello is waiting for this claim; say hello again",
        );
    };
    if pending
        .keys
        .verify_claim_mac_s(&pending.transcript, &mac_s)
        .is_err()
    {
        return refuse(403, "bad_mac", "the claim is not authentic");
    }
    // The session keys prove only the token's hash, which may be published: the claim must
    // also prove the code (a copied code shown inside the session, or a move key's signature
    // of this transcript). Nothing is recorded and the token stays live otherwise.
    let proven = request
        .proof
        .as_deref()
        .and_then(|proof| b64_decode(proof).ok())
        .is_some_and(|sealed| {
            verify_claim_proof(
                &pending.token_hash,
                &pending.keys.k_wrap,
                &pending.transcript,
                &sealed,
            )
            .is_ok()
        });
    if !proven {
        return refuse(403, "bad_proof", "the claim does not prove the setup code");
    }
    match record_claim(&services, sealer, receive_id, &pending).await {
        Ok(()) => {}
        Err(ClaimError::Busy) => {
            return refuse(409, "target_not_fresh", "this server already holds a move");
        }
        Err(ClaimError::Stale) => {
            return refuse(
                409,
                "target_not_fresh",
                "this server is no longer fresh or the setup link is no longer valid; say hello again",
            );
        }
        Err(ClaimError::Internal(error)) => return internal(error),
    }
    services.reexec.request(ReexecReason::Claimed);
    claim_answer(&pending.keys, &pending.transcript)
}

fn claim_answer(keys: &SessionKeys, transcript: &[u8; 32]) -> Response {
    let body = to_json(&ClaimResponseV1 {
        mac_t: hex_encode(&keys.claim_mac_t(transcript)),
    });
    let mac = answer_mac(&keys.k_auth_t, 200, Binding::Seq(0), &body);
    json_response(200, body, Some(mac))
}

enum ClaimError {
    Busy,
    Stale,
    Internal(String),
}

impl From<RelocationError> for ClaimError {
    fn from(error: RelocationError) -> Self {
        Self::Internal(error.to_string())
    }
}

impl From<wrapt_db::DbError> for ClaimError {
    fn from(error: wrapt_db::DbError) -> Self {
        Self::Internal(error.to_string())
    }
}

impl From<sqlx::Error> for ClaimError {
    fn from(error: sqlx::Error) -> Self {
        Self::Internal(error.to_string())
    }
}

async fn record_claim(
    services: &TargetServices,
    sealer: &Sealer,
    receive_id: Uuid,
    pending: &PendingHello,
) -> Result<(), ClaimError> {
    // The setup token is burned first: a claimed target never offers its setup link again.
    // The same step proves the server is still fresh and the code still live: a hello can be
    // older than a completed setup.
    if !services
        .host
        .consume_setup_token(pending.token_id)
        .await
        .map_err(ClaimError::Internal)?
    {
        return Err(ClaimError::Stale);
    }
    let sealed = sealer
        .seal(
            "session-keys",
            "relocation.receive",
            &receive_id.to_string(),
            &pending.keys.to_bytes(),
        )
        .map_err(|e| ClaimError::Internal(e.to_string()))?;
    let mut tx = Tx::begin(&services.db, SCHEMA, &services.cx()).await?;
    let mode: String = sqlx::query_scalar("SELECT mode FROM relocation.instance FOR UPDATE")
        .fetch_one(&mut *tx)
        .await?;
    if mode != "normal" {
        return Err(ClaimError::Busy);
    }
    let inserted = sqlx::query(
        "INSERT INTO relocation.receive (id, state, source_origin, source_release, \
         session_keys_sealed, session_keys_nonce, transcript_hash, claimed_at, updated_at) \
         VALUES ($1, 'claimed', $2, $3, $4, $5, $6, $7, $7)",
    )
    .bind(receive_id)
    .bind(&pending.source_origin)
    .bind(&pending.source_release)
    .bind(&sealed.ciphertext)
    .bind(&sealed.nonce)
    .bind(pending.transcript.to_vec())
    // The service clock, like the dial's `started_at` that a receive is compared with.
    .bind(services.clock().now())
    .execute(&mut *tx)
    .await;
    match inserted {
        Ok(_) => {}
        Err(sqlx::Error::Database(db)) if db.is_unique_violation() => return Err(ClaimError::Busy),
        Err(error) => return Err(error.into()),
    }
    // A computer that dials its source (the way back) receives over that connection: the receive
    // says so, so every later process of this computer goes on dialing until the commit is settled.
    sqlx::query(
        "UPDATE relocation.receive SET via = 'reverse' WHERE id = $1 \
         AND EXISTS (SELECT 1 FROM relocation.reverse_dial WHERE state <> 'stopped')",
    )
    .bind(receive_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE relocation.instance SET mode = 'receiving', updated_at = now() WHERE singleton",
    )
    .execute(&mut *tx)
    .await?;
    notify_mode(&mut tx, "receiving").await?;
    tx.commit().await?;
    // The audit trail takes no addresses, so it names the host.
    let origin = url::Url::parse(&pending.source_origin).ok();
    let source = origin.as_ref().and_then(url::Url::host_str);
    services
        .host
        .audit(
            "move.claimed",
            serde_json::json!({"receive_id": receive_id, "source": source}),
        )
        .await;
    Ok(())
}

// ---- status (anonymous) ----

async fn status(State(services): State<Arc<TargetServices>>) -> Response {
    match crate::target::latest_receive(&services.db, &services.clock).await {
        Ok(row) => {
            // While the copy is deleted the move has not failed: somebody cancelled it or tries
            // again, and this server waits for a move again when it is empty.
            let state = row.map(|r| match r.failure_reason.as_deref() {
                Some(FailureReason::EMPTYING) if r.state == ReceiveState::Failed => {
                    ReceiveState::Claimed
                }
                _ => r.state,
            });
            let body = to_json(&PublicStatusV1 { state });
            json_response(200, body, None)
        }
        Err(error) => internal(error),
    }
}

// ---- the authenticated routes ----

/// What a request under `receives/{id}` asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Route {
    Status,
    BeginBundle,
    PutPart {
        bundle: String,
        index: u32,
    },
    Finish {
        bundle: String,
    },
    Discard,
    Commit,
    Abort,
    ProviderTests,
    ProviderTestResult {
        state: String,
    },
    LinksIssue,
    /// The source recorded the commit's acknowledgement (the way back, OV4g plan D8).
    Settled,
}

impl Route {
    fn is_write(&self) -> bool {
        !matches!(self, Self::Status | Self::ProviderTestResult { .. })
    }

    /// The two writes that empty this server (`clean_receive`). That can take longer than any
    /// request may, so they go on when their request has ended ([`outlive_request`]).
    fn empties(&self) -> bool {
        matches!(self, Self::Discard | Self::Abort)
    }

    /// What such a write makes of the receive, when its body is valid.
    fn emptying(&self, body: &Bytes) -> Option<ReceiveEvent> {
        match self {
            Self::Abort => Some(ReceiveEvent::Abort),
            Self::Discard => serde_json::from_slice::<DiscardRequestV1>(body)
                .ok()
                .map(|request| discard_event(request.then)),
            _ => None,
        }
    }

    fn body_limit(&self) -> usize {
        if matches!(self, Self::PutPart { .. }) {
            PART_BODY_LIMIT
        } else {
            SMALL_BODY_LIMIT
        }
    }
}

fn parse_route(method: &Method, rest: &str) -> Option<(Uuid, Route)> {
    let end = rest.find(['/', ':']).unwrap_or(rest.len());
    let (id, tail) = rest.split_at(end);
    let id = Uuid::parse_str(id).ok()?;
    let route = match (method.as_str(), tail) {
        ("GET", "") => Route::Status,
        ("POST", ":commit") => Route::Commit,
        ("POST", ":settled") => Route::Settled,
        ("POST", ":discard") => Route::Discard,
        ("POST", ":abort") => Route::Abort,
        ("POST", "/bundles") => Route::BeginBundle,
        ("POST", "/provider-tests") => Route::ProviderTests,
        ("POST", "/links:issue") => Route::LinksIssue,
        ("GET", t) if t.starts_with("/provider-tests/") => Route::ProviderTestResult {
            state: t["/provider-tests/".len()..].to_owned(),
        },
        ("POST", t) if t.starts_with("/bundles/") && t.ends_with(":finish") => {
            let bundle = &t["/bundles/".len()..t.len() - ":finish".len()];
            Uuid::parse_str(bundle).ok()?;
            Route::Finish {
                bundle: bundle.to_owned(),
            }
        }
        ("PUT", t) if t.starts_with("/bundles/") => {
            let mut parts = t["/bundles/".len()..].split('/');
            let (bundle, word, index) = (parts.next()?, parts.next()?, parts.next()?);
            if word != "parts" || parts.next().is_some() {
                return None;
            }
            Uuid::parse_str(bundle).ok()?;
            Route::PutPart {
                bundle: bundle.to_owned(),
                index: index.parse().ok()?,
            }
        }
        _ => return None,
    };
    Some((id, route))
}

/// What a handler decided: the answer, and what to do once it is recorded.
struct Answer {
    status: u16,
    body: Vec<u8>,
    after: After,
}

enum After {
    Nothing,
    Restore(Box<RestoreJob>),
    Reexec(ReexecReason),
}

impl Answer {
    fn ok<T: serde::Serialize>(value: &T) -> Self {
        Self {
            status: 200,
            body: to_json(value),
            after: After::Nothing,
        }
    }

    fn state(state: ReceiveState, after: After) -> Self {
        Self {
            status: 200,
            body: to_json(&StateResponseV1 { state }),
            after,
        }
    }

    fn refused(status: u16, code: &str, detail: &str) -> Self {
        Self {
            status,
            body: error_body(code, Some(detail)),
            after: After::Nothing,
        }
    }
}

fn header_text<'a>(request: &'a Request, name: &str) -> Option<&'a str> {
    request.headers().get(name).and_then(|v| v.to_str().ok())
}

async fn receive(State(services): State<Arc<TargetServices>>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    let Some(rest) = path.strip_prefix("/api/move/v1/receives/") else {
        return refuse(404, "not_found", "no such route");
    };
    let Some((receive_id, route)) = parse_route(request.method(), rest) else {
        return refuse(404, "not_found", "no such route");
    };
    let Some(sealer) = services.sealer.as_ref().ok() else {
        return refuse(503, "seal_key_missing", "run `wrapt server upgrade`");
    };
    if header_text(&request, HEADER_RECEIVE) != Some(receive_id.to_string().as_str()) {
        return refuse(
            400,
            "bad_request",
            "the receive header does not match the path",
        );
    }
    let mac = header_text(&request, HEADER_MAC).and_then(|m| hex_decode(m).ok());
    let seq = header_text(&request, HEADER_SEQ).and_then(|s| s.parse::<u64>().ok());
    let nonce = header_text(&request, HEADER_NONCE).and_then(|n| b64_decode(n).ok());
    let method = request.method().as_str().to_owned();
    let limit = route.body_limit();
    let Ok(body) = axum::body::to_bytes(request.into_body(), limit).await else {
        return refuse(413, "too_large", "the request is too large");
    };
    let row = match crate::target::load_receive(&services.db, &services.clock, receive_id).await {
        Ok(Some(row)) => row,
        Ok(None) => return refuse(404, "unknown_receive", "no such receive"),
        Err(error) => return internal(error),
    };
    let Ok(keys) = open_session_keys(sealer, &row) else {
        return refuse(503, "seal_key_changed", "the move's seal key changed");
    };
    let Some(mac) = mac else {
        return refuse(403, "bad_mac", "the request is not authentic");
    };
    let binding_ok = if route.is_write() {
        seq.is_some_and(|n| {
            verify_request_mac(&keys.k_auth_s, &method, &path, Binding::Seq(n), &body, &mac).is_ok()
        })
    } else {
        nonce.as_ref().is_some_and(|nonce| {
            nonce.len() == 16
                && verify_request_mac(
                    &keys.k_auth_s,
                    &method,
                    &path,
                    Binding::Nonce(nonce),
                    &body,
                    &mac,
                )
                .is_ok()
        })
    };
    if !binding_ok {
        return refuse(403, "bad_mac", "the request is not authentic");
    }
    if row.state == ReceiveState::Committed
        && row.committed_at.is_some_and(|at| {
            services.clock.now().as_jiff().as_second() - at.as_jiff().as_second()
                > crate::target::COMMITTED_RETENTION_DAYS * 86_400
        })
    {
        return refuse(410, "expired", "this move was committed long ago");
    }
    if !route.is_write() {
        let Some(nonce) = nonce else {
            return refuse(403, "bad_mac", "the request is not authentic");
        };
        let answer = match read(&services, sealer, &row, &keys, &route).await {
            Ok(answer) => answer,
            Err(error) => return internal(error),
        };
        let mac = answer_mac(
            &keys.k_auth_t,
            answer.status,
            Binding::Nonce(&nonce),
            &answer.body,
        );
        return json_response(answer.status, answer.body, Some(mac));
    }
    let Some(n) = seq else {
        return refuse(403, "bad_mac", "the request is not authentic");
    };
    let hash = request_hash(&method, &path, n, &body);
    let written = if route.empties() {
        outlive_request(&services, receive_id, route, n, hash, body).await
    } else {
        write_and_act(&services, receive_id, &route, n, hash, &body).await
    };
    match written {
        Ok((status, body, recorded_keys)) => {
            let keys = recorded_keys.unwrap_or(keys);
            let mac = answer_mac(&keys.k_auth_t, status, Binding::Seq(n), &body);
            json_response(status, body, Some(mac))
        }
        Err(error) => internal(error),
    }
}

// ---- reads ----

async fn read(
    services: &TargetServices,
    sealer: &Sealer,
    row: &ReceiveRow,
    keys: &SessionKeys,
    route: &Route,
) -> Result<Answer, RelocationError> {
    let _ = (sealer, keys);
    match route {
        Route::Status => {
            // The sign-in configuration as it is now, so the switch checks the target as it is
            // then and not as it was at connect (plan D10).
            let target_facts = services.host.facts().await.ok();
            let failure = match (&row.failed_step, &row.failure_reason) {
                (Some(step), Some(reason)) if row.state == ReceiveState::Failed => {
                    Some(FailureV1 {
                        step: *step,
                        reason: reason.clone(),
                        detail: row.failure_detail.clone().unwrap_or_default(),
                    })
                }
                _ => None,
            };
            Ok(Answer::ok(&ReceiveStatusV1 {
                receive_id: row.id.to_string(),
                state: row.state,
                bundle_id: row.bundle_id.clone(),
                parts_received: row.parts_received,
                part_count: row.bundle_part_count,
                failure,
                ready_mac: (row.state == ReceiveState::Ready)
                    .then(|| row.ready_mac.as_deref().map(hex_encode))
                    .flatten(),
                target_facts,
            }))
        }
        Route::ProviderTestResult { state } => {
            let mut tx = Tx::begin(&services.db, SCHEMA, &services.cx()).await?;
            let found = sqlx::query(
                "SELECT status, detail FROM relocation.receive_provider_test \
                 WHERE receive_id = $1 AND state_hash = $2",
            )
            .bind(row.id)
            .bind(sha256(state.as_bytes()).to_vec())
            .fetch_optional(&mut *tx)
            .await?;
            tx.rollback().await?;
            Ok(match found {
                Some(found) => Answer::ok(&ProviderTestResultV1 {
                    state: state.clone(),
                    status: found.try_get("status")?,
                    detail: found.try_get("detail")?,
                }),
                None => Answer::refused(404, "unknown_test", "no such provider test"),
            })
        }
        _ => Ok(Answer::refused(404, "not_found", "no such route")),
    }
}

// ---- writes: exactly once ----

/// A recorded write: the status and the body of its answer, and the keys it must be MAC'd with
/// when they are not the session's.
type Written = (u16, Vec<u8>, Option<SessionKeys>);

/// [`write`], and then what its answer asks for: a restore or a restart.
async fn write_and_act(
    services: &TargetServices,
    receive_id: Uuid,
    route: &Route,
    n: u64,
    hash: [u8; 32],
    body: &Bytes,
) -> Result<Written, RelocationError> {
    let sealer = services
        .sealer()
        .map_err(|reason| RelocationError::Invalid(reason.to_owned()))?;
    let (answer, keys) = write(services, sealer, receive_id, route, n, hash, body).await?;
    match answer.after {
        After::Nothing => {}
        After::Restore(job) => services.start_restore(*job),
        After::Reexec(why) => services.reexec.request(why),
    }
    Ok((answer.status, answer.body, keys))
}

/// [`write_and_act`] in a task of its own: the request only waits for it. When the request ends
/// first, the work goes on and records its answer, and the same request, sent again, gets that.
///
/// The same request cannot start the work a second time: while it runs, another one waits until it
/// is done or until its own limit. (Another process, `move discard`, meets the row that the work's
/// transaction holds.) When the work fails, panics or takes too long, or this process stops, the
/// transaction is rolled back and both locks are free: no answer is recorded, and the next request
/// starts over. What is left of the copy cannot be committed any more ([`retire`]).
async fn outlive_request(
    services: &Arc<TargetServices>,
    receive_id: Uuid,
    route: Route,
    n: u64,
    hash: [u8; 32],
    body: Bytes,
) -> Result<Written, RelocationError> {
    let only = Arc::clone(&services.emptying).lock_owned().await;
    let services = Arc::clone(services);
    let work = tokio::spawn(async move {
        let _only = only;
        let work = write_and_act(&services, receive_id, &route, n, hash, &body);
        let written = tokio::time::timeout(EMPTY_LIMIT, work)
            .await
            .unwrap_or_else(|_| {
                Err(RelocationError::Invalid(
                    "emptying this server took too long".into(),
                ))
            });
        if let Err(error) = &written {
            // Perhaps nobody waits for the answer any more.
            tracing::warn!(%error, "move: this server was not emptied");
        }
        written
    });
    work.await.unwrap_or_else(|gone| {
        Err(RelocationError::Invalid(format!(
            "emptying this server broke off: {gone}"
        )))
    })
}

/// The one write path: lock the receive, decide from the sequence, apply and record in one
/// transaction. Returns the answer and, for a commit, the keys the answer must be MAC'd with
/// (`k_auth_t` survives the commit, so these equal the old ones).
async fn write(
    services: &TargetServices,
    sealer: &Sealer,
    receive_id: Uuid,
    route: &Route,
    n: u64,
    hash: [u8; 32],
    body: &Bytes,
) -> Result<(Answer, Option<SessionKeys>), RelocationError> {
    let mut tx = Tx::begin(&services.db, SCHEMA, &services.cx()).await?;
    let Some(mut row) = lock_receive(&mut tx, receive_id).await? else {
        return Ok((
            Answer::refused(404, "unknown_receive", "no such receive"),
            None,
        ));
    };
    let keys = open_session_keys(sealer, &row)?;
    let same_as_last = row.last_write_hash.as_deref() == Some(hash.as_slice());
    // An exact replay of the last write: the recorded answer, again (a lost response).
    if n == row.last_write_seq && n > 0 && same_as_last {
        tx.rollback().await?;
        let status = row.last_write_status.unwrap_or(200);
        let body = row.last_write_response.clone().unwrap_or_default();
        return Ok((
            Answer {
                status,
                body,
                after: After::Nothing,
            },
            None,
        ));
    }
    // The one write a committed receive still takes: the source says it recorded the commit's
    // acknowledgement, so the computer stops dialing (OV4g plan D8). Recorded exactly
    // once like every write; its replay is answered above.
    if matches!(route, Route::Settled)
        && row.state == ReceiveState::Committed
        && n == row.last_write_seq + 1
    {
        sqlx::query(
            "UPDATE relocation.receive SET settled_at = COALESCE(settled_at, now()), \
             updated_at = now() WHERE id = $1",
        )
        .bind(receive_id)
        .execute(&mut *tx)
        .await?;
        let answer = Answer::state(ReceiveState::Committed, After::Nothing);
        record_write(&mut tx, receive_id, n, hash, &answer).await?;
        tx.commit().await?;
        return Ok((answer, None));
    }
    // A receive that is over records nothing new; it says what it is.
    if row.state.is_terminal() {
        tx.rollback().await?;
        let code = match row.state {
            ReceiveState::Committed => "committed",
            ReceiveState::Aborted => "aborted",
            _ => "discarded",
        };
        return Ok((
            Answer::refused(409, code, "this move is over on this server"),
            None,
        ));
    }
    if n != row.last_write_seq + 1 {
        tx.rollback().await?;
        let body = serde_json::to_vec(&serde_json::json!({
            "error": "sequence_conflict",
            "last": row.last_write_seq,
            "last_hash": row.last_write_hash.as_deref().map(hex_encode).unwrap_or_default(),
        }))
        .unwrap_or_default();
        return Ok((
            Answer {
                status: 409,
                body,
                after: After::Nothing,
            },
            None,
        ));
    }
    if let Some(event) = route.emptying(body)
        && receive_next(row.state, event).is_ok()
        && retire(&mut tx, &row).await?
    {
        tx.commit().await?;
        // Everything is asked again under the next lock: another request may come in between.
        return Box::pin(write(services, sealer, receive_id, route, n, hash, body)).await;
    }
    let answer = apply(services, sealer, &mut tx, &mut row, &keys, route, body).await?;
    record_write(&mut tx, receive_id, n, hash, &answer).await?;
    tx.commit().await?;
    Ok((answer, None))
}

/// Records write `n` and its answer, in the transaction of its effect.
async fn record_write(
    tx: &mut Tx,
    receive_id: Uuid,
    n: u64,
    hash: [u8; 32],
    answer: &Answer,
) -> Result<(), RelocationError> {
    sqlx::query(
        "UPDATE relocation.receive SET last_write_seq = $2, last_write_hash = $3, \
         last_write_status = $4, last_write_response = $5, updated_at = now() WHERE id = $1",
    )
    .bind(receive_id)
    .bind(i64::try_from(n).unwrap_or(i64::MAX))
    .bind(hash.to_vec())
    .bind(i32::from(answer.status))
    .bind(&answer.body)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn set_state(tx: &mut Tx, id: Uuid, next: ReceiveState) -> Result<(), RelocationError> {
    sqlx::query(
        "UPDATE relocation.receive SET state = $2, updated_at = now(), version = version + 1 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(next.as_str())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn apply(
    services: &TargetServices,
    sealer: &Sealer,
    tx: &mut Tx,
    row: &mut ReceiveRow,
    keys: &SessionKeys,
    route: &Route,
    body: &Bytes,
) -> Result<Answer, RelocationError> {
    match route {
        Route::BeginBundle => begin_bundle(services, sealer, tx, row, keys, body).await,
        Route::PutPart { bundle, index } => put_part(services, tx, row, bundle, *index, body).await,
        Route::Finish { bundle } => finish(services, sealer, tx, row, keys, bundle, body).await,
        Route::Discard => discard(services, tx, row, body).await,
        Route::Commit => commit(services, sealer, tx, row, keys, body).await,
        Route::Abort => abort(services, tx, row).await,
        Route::ProviderTests => provider_tests(services, sealer, tx, row, keys, body).await,
        Route::LinksIssue => links_issue(services, sealer, tx, row, keys, body).await,
        // Only a committed receive is settled, and `write` answers that before it gets here.
        Route::Settled => Ok(Answer::refused(
            409,
            "not_ready",
            "the move is not committed yet",
        )),
        Route::Status | Route::ProviderTestResult { .. } => {
            Ok(Answer::refused(404, "not_found", "no such route"))
        }
    }
}

fn refusal_of(error: &crate::state::Refusal) -> Answer {
    Answer::refused(409, "not_ready", &error.to_string())
}

async fn begin_bundle(
    services: &TargetServices,
    sealer: &Sealer,
    tx: &mut Tx,
    row: &mut ReceiveRow,
    keys: &SessionKeys,
    body: &Bytes,
) -> Result<Answer, RelocationError> {
    let Ok(request) = serde_json::from_slice::<BeginBundleRequestV1>(body) else {
        return Ok(Answer::refused(
            400,
            "bad_request",
            "the bundle request is not valid",
        ));
    };
    let Ok(bundle) = Uuid::parse_str(&request.bundle_id) else {
        return Ok(Answer::refused(
            400,
            "bad_request",
            "the bundle id is not valid",
        ));
    };
    if request.part_count == 0 || request.part_count > MAX_PARTS {
        return Ok(Answer::refused(
            400,
            "bad_request",
            "the part count is not valid",
        ));
    }
    let Ok(wrapped) = b64_decode(&request.wrapped_dk) else {
        return Ok(Answer::refused(
            400,
            "bad_request",
            "the bundle key is not valid",
        ));
    };
    if crate::crypto::unwrap_dk(&keys.k_wrap, &request.bundle_id, &wrapped).is_err() {
        return Ok(Answer::refused(
            403,
            "bad_dk",
            "the bundle key does not open",
        ));
    }
    let resume = row.state == ReceiveState::Receiving
        && row.bundle_id.as_deref() == Some(request.bundle_id.as_str());
    if !resume {
        if let Err(error) = receive_next(row.state, ReceiveEvent::BundleBegun) {
            return Ok(refusal_of(&error));
        }
        let sealed = sealer
            .seal(
                "wrapped-dk",
                "relocation.receive",
                &row.id.to_string(),
                &wrapped,
            )
            .map_err(|e| RelocationError::Invalid(e.to_string()))?;
        sqlx::query(
            "UPDATE relocation.receive SET state = 'receiving', bundle_id = $2, \
             bundle_part_count = $3, parts_received = 0, wrapped_dk_sealed = $4, \
             wrapped_dk_nonce = $5, updated_at = now(), version = version + 1 WHERE id = $1",
        )
        .bind(row.id)
        .bind(bundle)
        .bind(i32::try_from(request.part_count).unwrap_or(i32::MAX))
        .bind(&sealed.ciphertext)
        .bind(&sealed.nonce)
        .execute(&mut **tx)
        .await?;
    }
    let prefix = format!("receives/{}/bundles/{}/", row.id, request.bundle_id);
    let have = staged_indexes(services, &prefix).await?;
    Ok(Answer::ok(&BeginBundleResponseV1 {
        bundle_id: request.bundle_id,
        have,
    }))
}

async fn staged_indexes(
    services: &TargetServices,
    prefix: &str,
) -> Result<Vec<u32>, RelocationError> {
    let keys = services
        .parts
        .list(prefix)
        .await
        .map_err(RelocationError::Invalid)?;
    let mut have: Vec<u32> = keys
        .iter()
        .filter_map(|k| k.strip_prefix(prefix).and_then(|i| i.parse().ok()))
        .collect();
    have.sort_unstable();
    have.dedup();
    Ok(have)
}

async fn put_part(
    services: &TargetServices,
    tx: &mut Tx,
    row: &mut ReceiveRow,
    bundle: &str,
    index: u32,
    body: &Bytes,
) -> Result<Answer, RelocationError> {
    if row.state != ReceiveState::Receiving || row.bundle_id.as_deref() != Some(bundle) {
        return Ok(Answer::refused(
            409,
            "not_ready",
            "this bundle is not being received",
        ));
    }
    if row.bundle_part_count.is_none_or(|count| index >= count) {
        return Ok(Answer::refused(
            400,
            "bad_request",
            "the part index is out of range",
        ));
    }
    let key = part_key(&row.id.to_string(), bundle, index);
    match services
        .parts
        .get(&key)
        .await
        .map_err(RelocationError::Invalid)?
    {
        // The same part again (a resumed upload): fine when the bytes are the same.
        Some(existing) if existing == *body => {}
        Some(_) => {
            return Ok(Answer::refused(
                409,
                "part_conflict",
                "a different part is already stored",
            ));
        }
        None => {
            services
                .parts
                .put(&key, body.clone())
                .await
                .map_err(RelocationError::Invalid)?;
        }
    }
    let prefix = format!("receives/{}/bundles/{bundle}/", row.id);
    let held = u32::try_from(staged_indexes(services, &prefix).await?.len()).unwrap_or(u32::MAX);
    sqlx::query("UPDATE relocation.receive SET parts_received = $2 WHERE id = $1")
        .bind(row.id)
        .bind(i32::try_from(held).unwrap_or(i32::MAX))
        .execute(&mut **tx)
        .await?;
    Ok(Answer::ok(&PartResponseV1 {
        index,
        parts_received: held,
    }))
}

async fn finish(
    services: &TargetServices,
    sealer: &Sealer,
    tx: &mut Tx,
    row: &mut ReceiveRow,
    keys: &SessionKeys,
    bundle: &str,
    body: &Bytes,
) -> Result<Answer, RelocationError> {
    let Ok(request) = serde_json::from_slice::<FinishBundleRequestV1>(body) else {
        return Ok(Answer::refused(
            400,
            "bad_request",
            "the finish request is not valid",
        ));
    };
    if row.state != ReceiveState::Receiving || row.bundle_id.as_deref() != Some(bundle) {
        return Ok(Answer::refused(
            409,
            "not_ready",
            "this bundle is not being received",
        ));
    }
    if row.bundle_part_count != Some(request.part_count) {
        return Ok(Answer::refused(
            400,
            "bad_request",
            "the part count differs from the bundle's",
        ));
    }
    let prefix = format!("receives/{}/bundles/{bundle}/", row.id);
    let have = staged_indexes(services, &prefix).await?;
    if let Some(missing) = (0..request.part_count).find(|i| have.binary_search(i).is_err()) {
        return Ok(Answer::refused(
            409,
            "parts_missing",
            &format!("part {missing} has not arrived"),
        ));
    }
    let dk = open_data_key(sealer, row, keys)?;
    set_state(tx, row.id, receive_next(row.state, ReceiveEvent::Finish)?).await?;
    Ok(Answer {
        status: 200,
        body: to_json(&StateResponseV1 {
            state: ReceiveState::Restoring,
        }),
        after: After::Restore(Box::new(RestoreJob {
            receive_id: row.id,
            bundle_id: bundle.to_owned(),
            part_count: request.part_count,
            session: keys.clone(),
            dk,
            db: services.db.clone(),
            clock: Arc::clone(&services.clock),
            tasks: TaskTracker::new(),
        })),
    })
}

/// The copy is about to be deleted: from now on nobody can take it into use. The deletion may be
/// cut off in the middle, and what it deleted does not come back with the transaction of
/// [`clean_receive`], so this is committed before. Nothing leads from `failed` to a commit, only to
/// another emptying.
///
/// `false` when there is nothing to do: a receive that restored nothing yet has no copy, and one
/// that failed cannot be committed.
async fn retire(tx: &mut Tx, row: &ReceiveRow) -> Result<bool, RelocationError> {
    let step = match row.state {
        ReceiveState::Restoring => Step::Restoring,
        ReceiveState::Verifying | ReceiveState::Ready => Step::Verifying,
        _ => return Ok(false),
    };
    sqlx::query(
        "UPDATE relocation.receive SET state = $2, failed_step = $3, failure_reason = $4, \
         failure_detail = 'The new server was told to delete the copy.', ready_mac = NULL, \
         updated_at = now(), version = version + 1 WHERE id = $1",
    )
    .bind(row.id)
    .bind(ReceiveState::Failed.as_str())
    .bind(step.as_str())
    .bind(FailureReason::EMPTYING)
    .execute(&mut **tx)
    .await?;
    Ok(true)
}

/// Deletes what a receive staged: parts, imported keys, links and provider tests, and forgets the
/// bundle. After the emptying hook of Group D2 has run.
async fn clean_receive(
    services: &TargetServices,
    tx: &mut Tx,
    row: &ReceiveRow,
) -> Result<(), RelocationError> {
    // This transaction holds the receive and waits meanwhile, longer than the pool's idle limit
    // on a slow machine. The emptying has a limit of its own ([`EMPTY_LIMIT`]).
    sqlx::query("SET LOCAL idle_in_transaction_session_timeout = 0")
        .execute(&mut **tx)
        .await?;
    services.stop_restore(row.id).await?;
    services
        .discard
        .empty(row.id)
        .await
        .map_err(RelocationError::Invalid)?;
    services
        .parts
        .delete_prefix(&receive_prefix(&row.id.to_string()))
        .await
        .map_err(RelocationError::Invalid)?;
    for sql in [
        "DELETE FROM relocation.key WHERE receive_id = $1",
        "DELETE FROM relocation.link WHERE receive_id = $1",
        "DELETE FROM relocation.receive_provider_test WHERE receive_id = $1",
    ] {
        sqlx::query(sql).bind(row.id).execute(&mut **tx).await?;
    }
    sqlx::query(
        "UPDATE relocation.receive SET bundle_id = NULL, bundle_part_count = NULL, \
         parts_received = 0, wrapped_dk_sealed = NULL, wrapped_dk_nonce = NULL, \
         manifest_hash = NULL, manifest = NULL, ready_mac = NULL, failed_step = NULL, failure_reason = NULL, \
         failure_detail = NULL WHERE id = $1",
    )
    .bind(row.id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn back_to_fresh(tx: &mut Tx) -> Result<(), RelocationError> {
    sqlx::query(
        "UPDATE relocation.instance SET mode = 'normal', imported_keys_active = false, \
         updated_at = now() WHERE singleton",
    )
    .execute(&mut **tx)
    .await?;
    notify_mode(tx, "normal").await
}

fn discard_event(then: DiscardThen) -> ReceiveEvent {
    match then {
        DiscardThen::Retry => ReceiveEvent::DiscardRetry,
        DiscardThen::Release => ReceiveEvent::DiscardRelease,
    }
}

async fn discard(
    services: &TargetServices,
    tx: &mut Tx,
    row: &mut ReceiveRow,
    body: &Bytes,
) -> Result<Answer, RelocationError> {
    let Ok(request) = serde_json::from_slice::<DiscardRequestV1>(body) else {
        return Ok(Answer::refused(
            400,
            "bad_request",
            "the discard request is not valid",
        ));
    };
    let next = match receive_next(row.state, discard_event(request.then)) {
        Ok(next) => next,
        Err(error) => return Ok(refusal_of(&error)),
    };
    // The state moves first: the failure columns clear in `clean_receive`, and a `failed` receive
    // must keep its failed step until it is no longer `failed`.
    set_state(tx, row.id, next).await?;
    clean_receive(services, tx, row).await?;
    let after = if next == ReceiveState::Released {
        back_to_fresh(tx).await?;
        After::Reexec(ReexecReason::Released)
    } else {
        After::Nothing
    };
    services
        .host
        .audit(
            "move.discarded",
            serde_json::json!({"receive_id": row.id, "then": next.as_str()}),
        )
        .await;
    Ok(Answer::state(next, after))
}

async fn abort(
    services: &TargetServices,
    tx: &mut Tx,
    row: &mut ReceiveRow,
) -> Result<Answer, RelocationError> {
    let next = match receive_next(row.state, ReceiveEvent::Abort) {
        Ok(next) => next,
        Err(error) => {
            let code = if row.state == ReceiveState::Committed {
                "committed"
            } else {
                "not_ready"
            };
            return Ok(Answer::refused(409, code, &error.to_string()));
        }
    };
    set_state(tx, row.id, next).await?;
    clean_receive(services, tx, row).await?;
    back_to_fresh(tx).await?;
    services
        .host
        .audit(
            "move.discarded",
            serde_json::json!({"receive_id": row.id, "then": "aborted"}),
        )
        .await;
    Ok(Answer::state(next, After::Reexec(ReexecReason::Released)))
}

async fn commit(
    services: &TargetServices,
    sealer: &Sealer,
    tx: &mut Tx,
    row: &mut ReceiveRow,
    keys: &SessionKeys,
    body: &Bytes,
) -> Result<Answer, RelocationError> {
    let Ok(request) = serde_json::from_slice::<CommitRequestV1>(body) else {
        return Ok(Answer::refused(
            400,
            "bad_request",
            "the commit request is not valid",
        ));
    };
    let next = match receive_next(row.state, ReceiveEvent::Commit) {
        Ok(next) => next,
        Err(error) => return Ok(refusal_of(&error)),
    };
    let ready = hex_decode(&request.ready_mac).unwrap_or_default();
    let stored = row.ready_mac.clone().unwrap_or_default();
    if row.bundle_id.as_deref() != Some(request.bundle_id.as_str()) || !ct_eq(&stored, &ready) {
        return Ok(Answer::refused(
            403,
            "bad_ready_mac",
            "the commit does not match the verified copy",
        ));
    }
    commit_in(services, sealer, tx, row, keys, next, "source").await?;
    Ok(Answer::state(next, After::Reexec(ReexecReason::Committed)))
}

/// The commit itself, shared with `move accept` (the operator's commit): state, staged parts,
/// the wrap and confirm halves of the session keys, the mode.
pub(crate) async fn commit_in(
    services: &TargetServices,
    sealer: &Sealer,
    tx: &mut Tx,
    row: &ReceiveRow,
    keys: &SessionKeys,
    next: ReceiveState,
    by: &str,
) -> Result<(), RelocationError> {
    services
        .parts
        .delete_prefix(&receive_prefix(&row.id.to_string()))
        .await
        .map_err(RelocationError::Invalid)?;
    // `k_auth` stays to answer commit retries for 35 days; the halves that wrap and confirm go.
    let kept = SessionKeys {
        k_auth_s: keys.k_auth_s.clone(),
        k_auth_t: keys.k_auth_t.clone(),
        k_wrap: Key32::new([0; 32]),
        k_confirm: Key32::new([0; 32]),
    };
    let sealed = sealer
        .seal(
            "session-keys",
            "relocation.receive",
            &row.id.to_string(),
            &kept.to_bytes(),
        )
        .map_err(|e| RelocationError::Invalid(e.to_string()))?;
    sqlx::query(
        "UPDATE relocation.receive SET state = $2, committed_at = $5, \
         session_keys_sealed = $3, session_keys_nonce = $4, wrapped_dk_sealed = NULL, \
         wrapped_dk_nonce = NULL, updated_at = now(), version = version + 1 WHERE id = $1",
    )
    .bind(row.id)
    .bind(next.as_str())
    .bind(&sealed.ciphertext)
    .bind(&sealed.nonce)
    .bind(services.clock.now())
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE relocation.instance SET mode = 'normal', \
         imported_keys_active = EXISTS (SELECT 1 FROM relocation.key), updated_at = now() \
         WHERE singleton",
    )
    .execute(&mut **tx)
    .await?;
    notify_mode(tx, "normal").await?;
    services
        .host
        .audit(
            "move.committed",
            serde_json::json!({"receive_id": row.id, "by": by}),
        )
        .await;
    Ok(())
}

/// One link as the sealed answer carries it.
async fn links_issue(
    services: &TargetServices,
    sealer: &Sealer,
    tx: &mut Tx,
    row: &mut ReceiveRow,
    keys: &SessionKeys,
    body: &Bytes,
) -> Result<Answer, RelocationError> {
    use wrapt_relocation_api::protocol::{LinkV1, LinksIssueRequestV1, LinksIssueResponseV1};
    let Ok(request) = serde_json::from_slice::<LinksIssueRequestV1>(body) else {
        return Ok(Answer::refused(
            400,
            "bad_request",
            "the links request is not valid",
        ));
    };
    if row.state != ReceiveState::Ready {
        return Ok(Answer::refused(
            409,
            "not_ready",
            "links are issued once the copy is ready",
        ));
    }
    let manifest: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT manifest FROM relocation.receive WHERE id = $1")
            .bind(row.id)
            .fetch_one(&mut **tx)
            .await?;
    let users: Vec<Uuid> = manifest
        .as_ref()
        .and_then(|m| m.get("one_time_link_users"))
        .and_then(|u| u.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|v| v.as_str().and_then(|s| Uuid::parse_str(s).ok()))
                .collect()
        })
        .unwrap_or_default();
    let now = services.clock.now();
    /// A stored link: id, person, sealed text, nonce, expiry.
    type StoredLink = (Uuid, Uuid, Vec<u8>, Vec<u8>, Timestamp);
    let existing: Vec<StoredLink> = sqlx::query_as(
        "SELECT id, user_id, link_sealed, link_nonce, expires_at FROM relocation.link \
         WHERE receive_id = $1 AND revoked_at IS NULL ORDER BY issued_at, id",
    )
    .bind(row.id)
    .fetch_all(&mut **tx)
    .await?;
    let valid = |at: &Timestamp| at.as_jiff() > now.as_jiff();
    let complete = users.iter().all(|u| {
        existing
            .iter()
            .any(|(_, who, _, _, at)| who == u && valid(at))
    });
    let mut links: Vec<LinkV1> = Vec::new();
    if !request.refresh && complete {
        for (id, who, sealed, nonce, at) in &existing {
            let plain = sealer
                .open(
                    "link",
                    "relocation.link",
                    &id.to_string(),
                    &crate::crypto::Sealed {
                        ciphertext: sealed.clone(),
                        nonce: nonce.clone(),
                    },
                )
                .map_err(|_| RelocationError::Invalid("the move's seal key changed".into()))?;
            if users.contains(who) && valid(at) {
                links.push(LinkV1 {
                    user_id: who.to_string(),
                    url: String::from_utf8(plain)
                        .map_err(|_| RelocationError::Invalid("a link is unreadable".into()))?,
                    expires_at: at.to_string(),
                });
            }
        }
    } else {
        // Refresh (or the first issue): the earlier links stop working, new ones are made.
        let old: Vec<Uuid> = existing.iter().map(|(id, ..)| *id).collect();
        services
            .host
            .revoke_move_links(&old)
            .await
            .map_err(RelocationError::Invalid)?;
        sqlx::query(
            "UPDATE relocation.link SET revoked_at = now() \
             WHERE receive_id = $1 AND revoked_at IS NULL",
        )
        .bind(row.id)
        .execute(&mut **tx)
        .await?;
        let issued = services
            .host
            .issue_move_links(&users)
            .await
            .map_err(RelocationError::Invalid)?;
        for link in issued {
            let sealed = sealer
                .seal(
                    "link",
                    "relocation.link",
                    &link.id.to_string(),
                    link.url.as_bytes(),
                )
                .map_err(|e| RelocationError::Invalid(e.to_string()))?;
            sqlx::query(
                "INSERT INTO relocation.link \
                 (id, receive_id, user_id, link_sealed, link_nonce, issued_at, expires_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(link.id)
            .bind(row.id)
            .bind(link.user_id)
            .bind(&sealed.ciphertext)
            .bind(&sealed.nonce)
            .bind(now)
            .bind(link.expires_at)
            .execute(&mut **tx)
            .await?;
            links.push(LinkV1 {
                user_id: link.user_id.to_string(),
                url: link.url.clone(),
                expires_at: link.expires_at.to_string(),
            });
        }
    }
    let valid_until = links.iter().map(|l| l.expires_at.clone()).min();
    let plain = serde_json::to_vec(&links)
        .map_err(|_| RelocationError::Invalid("the links cannot be written".into()))?;
    let sealed = crate::crypto::seal_to_peer(
        &keys.k_wrap,
        &crate::wire::links_aad(&row.id.to_string()),
        &plain,
    )
    .map_err(|e| RelocationError::Invalid(e.to_string()))?;
    Ok(Answer::ok(&LinksIssueResponseV1 {
        sealed_links: b64_encode(&sealed),
        valid_until,
    }))
}

async fn provider_tests(
    services: &TargetServices,
    sealer: &Sealer,
    tx: &mut Tx,
    row: &mut ReceiveRow,
    keys: &SessionKeys,
    body: &Bytes,
) -> Result<Answer, RelocationError> {
    let Ok(request) = serde_json::from_slice::<ProviderTestRequestV1>(body) else {
        return Ok(Answer::refused(
            400,
            "bad_request",
            "the provider test is not valid",
        ));
    };
    let facts = services
        .host
        .facts()
        .await
        .map_err(RelocationError::Invalid)?;
    if !facts
        .file_providers
        .iter()
        .any(|p| p.slug == request.provider_slug)
    {
        return Ok(Answer::refused(
            422,
            "unknown_provider",
            "this server has no file-configured provider with that slug",
        ));
    }
    let Ok(verifier) = crate::checks::open_provider_test_verifier(&keys.k_wrap, &request) else {
        return Ok(Answer::refused(
            403,
            "bad_verifier",
            "the verifier does not open",
        ));
    };
    let state_hash = sha256(request.state.as_bytes());
    let sealed = sealer
        .seal(
            "provider-test",
            "relocation.receive_provider_test",
            &format!("{}/{}", row.id, hex_encode(&state_hash)),
            verifier.as_bytes(),
        )
        .map_err(|e| RelocationError::Invalid(e.to_string()))?;
    sqlx::query(
        "INSERT INTO relocation.receive_provider_test \
         (receive_id, state_hash, provider_slug, verifier_sealed, verifier_nonce, created_at) \
         VALUES ($1, $2, $3, $4, $5, now()) \
         ON CONFLICT (receive_id, state_hash) DO UPDATE SET \
           provider_slug = EXCLUDED.provider_slug, verifier_sealed = EXCLUDED.verifier_sealed, \
           verifier_nonce = EXCLUDED.verifier_nonce, status = 'pending', detail = NULL, \
           created_at = now(), tested_at = NULL",
    )
    .bind(row.id)
    .bind(state_hash.to_vec())
    .bind(&request.provider_slug)
    .bind(&sealed.ciphertext)
    .bind(&sealed.nonce)
    .execute(&mut **tx)
    .await?;
    Ok(Answer::ok(&serde_json::json!({})))
}

// ---- helpers the relay and the host commands share ----

/// A registered provider test, as the relay route reads it.
#[derive(Debug, Clone)]
pub struct RegisteredTest {
    /// The receive it belongs to.
    pub receive_id: Uuid,
    /// The target's provider slug.
    pub provider_slug: String,
    /// The PKCE verifier.
    pub verifier: String,
}

/// The pending provider test registered for `state`, if one exists and is younger than ten
/// minutes. The verifier is opened with `sealer`.
///
/// # Errors
/// A database failure.
pub async fn registered_test(
    db: &Db,
    clock: &Arc<dyn Clock>,
    sealer: &Sealer,
    state: &str,
) -> Result<Option<RegisteredTest>, RelocationError> {
    let cx = Ctx::system("relocation.target", Arc::clone(clock));
    let mut tx = Tx::begin(db, SCHEMA, &cx).await?;
    let hash = sha256(state.as_bytes());
    let found = sqlx::query(
        "SELECT receive_id, provider_slug, verifier_sealed, verifier_nonce \
         FROM relocation.receive_provider_test \
         WHERE state_hash = $1 AND status = 'pending' AND created_at > now() - interval '10 minutes'",
    )
    .bind(hash.to_vec())
    .fetch_optional(&mut *tx)
    .await?;
    tx.rollback().await?;
    let Some(found) = found else {
        return Ok(None);
    };
    let receive_id: Uuid = found.try_get("receive_id")?;
    let sealed = crate::crypto::Sealed {
        ciphertext: found.try_get("verifier_sealed")?,
        nonce: found.try_get("verifier_nonce")?,
    };
    let verifier = sealer
        .open(
            "provider-test",
            "relocation.receive_provider_test",
            &format!("{receive_id}/{}", hex_encode(&hash)),
            &sealed,
        )
        .map_err(|_| RelocationError::Invalid("the move's seal key changed".into()))?;
    Ok(Some(RegisteredTest {
        receive_id,
        provider_slug: found.try_get("provider_slug")?,
        verifier: String::from_utf8(verifier)
            .map_err(|_| RelocationError::Invalid("the verifier is unreadable".into()))?,
    }))
}

/// Records what the target's own exchange found for the test of `state` (single use: a recorded
/// test is not pending any more).
///
/// # Errors
/// A database failure.
pub async fn record_test_result(
    db: &Db,
    clock: &Arc<dyn Clock>,
    state: &str,
    passed: bool,
    detail: Option<&str>,
) -> Result<(), RelocationError> {
    let cx = Ctx::system("relocation.target", Arc::clone(clock));
    let mut tx = Tx::begin(db, SCHEMA, &cx).await?;
    sqlx::query(
        "UPDATE relocation.receive_provider_test SET status = $2, detail = $3, tested_at = now() \
         WHERE state_hash = $1 AND status = 'pending'",
    )
    .bind(sha256(state.as_bytes()).to_vec())
    .bind(if passed { "passed" } else { "failed" })
    .bind(detail)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

// ---- the host's own commands: `move discard` and `move accept` ----

/// What a source answers when the operator of a waiting target asks it (plan D11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceAnswer {
    /// `410 moved`, with the address it says it moved to.
    Moved {
        /// The `moved_to` of the answer, if it gave one.
        to: Option<String>,
    },
    /// Any other answer: the source serves (or is moving, which is not gone).
    Serving,
    /// No answer.
    Unreachable,
}

/// Asks the source, at the origin recorded at claim, what it is doing.
#[async_trait::async_trait]
pub trait SourceProbe: Send + Sync {
    /// The source's public answer at `origin`.
    async fn probe(&self, origin: &str) -> SourceAnswer;
}

/// Why a host command did not do what it was asked.
#[derive(Debug, thiserror::Error)]
pub enum HostError {
    /// No receive is open on this server.
    #[error("no move is in progress on this server")]
    NoReceive,
    /// The receive is not ready, so it cannot be accepted.
    #[error("the copy is not ready (it is {0}); only a ready copy can be accepted")]
    NotReady(String),
    /// The source still answers normally: committing would make two writable servers.
    #[error("the old server at {0} still serves: accepting would leave two writable servers")]
    SourceServes(String),
    /// The source says it moved, but to another address.
    #[error("the old server says it moved to {0}, not to this server")]
    MovedElsewhere(String),
    /// The source did not answer.
    #[error("the old server at {0} did not answer; pass --source-gone if it is gone for good")]
    Unreachable(String),
    /// The seal key changed or is missing.
    #[error("{0}")]
    Seal(String),
    /// Something failed; no personal data.
    #[error(transparent)]
    Other(#[from] RelocationError),
}

impl From<wrapt_db::DbError> for HostError {
    fn from(error: wrapt_db::DbError) -> Self {
        Self::Other(RelocationError::from(error))
    }
}

async fn open_receive_id(services: &TargetServices) -> Result<Uuid, HostError> {
    crate::target::open_receive(&services.db, &services.clock)
        .await?
        .map(|r| r.id)
        .ok_or(HostError::NoReceive)
}

/// `wrapt-server move discard`: discards and releases a receive that is not committed. The
/// server returns to a fresh instance (the running fenced server notices and restarts); a later
/// commit for the receive answers `discarded`.
///
/// # Errors
/// [`HostError::NoReceive`] when nothing is open, or a failure of the emptying.
pub async fn host_discard(services: &TargetServices) -> Result<(), HostError> {
    let id = open_receive_id(services).await?;
    let (mut tx, row, next) = loop {
        let mut tx = Tx::begin(&services.db, SCHEMA, &services.cx()).await?;
        let Some(row) = lock_receive(&mut tx, id).await? else {
            return Err(HostError::NoReceive);
        };
        let next =
            receive_next(row.state, ReceiveEvent::DiscardRelease).map_err(RelocationError::from)?;
        if !retire(&mut tx, &row).await? {
            break (tx, row, next);
        }
        tx.commit().await.map_err(RelocationError::from)?;
    };
    // The state moves first: a `failed` receive keeps its failed step until it is no longer
    // `failed` (the table's check), and `clean_receive` clears the failure columns.
    set_state(&mut tx, row.id, next).await?;
    clean_receive(services, &mut tx, &row).await?;
    back_to_fresh(&mut tx).await?;
    tx.commit().await.map_err(RelocationError::from)?;
    services
        .host
        .audit(
            "move.discarded",
            serde_json::json!({"receive_id": id, "by": "host"}),
        )
        .await;
    Ok(())
}

/// `wrapt-server move accept [--source-gone]`: commits a `ready` receive on the operator's word
/// that the source is gone, checked against the source's own public answer (plan D11).
///
/// # Errors
/// [`HostError`]: nothing open, not ready, the source serves, it moved elsewhere, it is
/// unreachable (without `source_gone`).
pub async fn host_accept(
    services: &TargetServices,
    probe: &dyn SourceProbe,
    source_gone: bool,
) -> Result<(), HostError> {
    let Ok(sealer) = services.sealer() else {
        return Err(HostError::Seal("the move's seal key is missing".into()));
    };
    let id = open_receive_id(services).await?;
    let row = crate::target::load_receive(&services.db, &services.clock, id)
        .await?
        .ok_or(HostError::NoReceive)?;
    if row.state != ReceiveState::Ready {
        return Err(HostError::NotReady(row.state.as_str().to_owned()));
    }
    let own = services.host.origin();
    match probe.probe(&row.source_origin).await {
        SourceAnswer::Moved { to: Some(to) } if to.trim_end_matches('/') == own => {}
        SourceAnswer::Moved { to } => {
            return Err(HostError::MovedElsewhere(to.unwrap_or_default()));
        }
        SourceAnswer::Serving => return Err(HostError::SourceServes(row.source_origin)),
        SourceAnswer::Unreachable if source_gone => {}
        SourceAnswer::Unreachable => return Err(HostError::Unreachable(row.source_origin)),
    }
    let mut tx = Tx::begin(&services.db, SCHEMA, &services.cx()).await?;
    let Some(locked) = lock_receive(&mut tx, id).await? else {
        return Err(HostError::NoReceive);
    };
    let next = receive_next(locked.state, ReceiveEvent::Commit)
        .map_err(|e| HostError::NotReady(e.from.to_owned()))?;
    let keys = open_session_keys(sealer, &locked)?;
    commit_in(
        services,
        sealer,
        &mut tx,
        &locked,
        &keys,
        next,
        "host_accept",
    )
    .await?;
    tx.commit().await.map_err(RelocationError::from)?;
    Ok(())
}
