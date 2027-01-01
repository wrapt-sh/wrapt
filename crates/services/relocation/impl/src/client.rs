//! The protocol client of the source (plan D3): builds and MACs requests, verifies every answer's
//! MAC, and keeps writes exactly-once from its side.
//!
//! * [`connect`] does `hello` and `claim`. It verifies the target's `mac_t` **before** it believes
//!   anything in the answer: a server that does not hold the code cannot make it.
//! * [`ProtocolClient::write`] persists its pending write `(n, request hash)` through a
//!   [`SeqStore`] **before** it sends, and sends the identical request again after a timeout or a
//!   restart (the caller rebuilds the same request from its own state; a part is re-read from its
//!   store, so its bytes and hash are identical). A `sequence_conflict` is reconciled, never
//!   guessed.
//! * [`ProtocolClient::read`] uses a fresh nonce each time, and the answer's MAC covers it.
//!
//! The wire is behind [`Transport`] so the source's pipeline (Group E) and the tests can drive the
//! protocol in process, with lost requests and lost answers.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use serde::de::DeserializeOwned;
use uuid::Uuid;
use wrapt_relocation_api::protocol::{
    ClaimRequestV1, ClaimResponseV1, FEATURE_RUNNER_LINKS, FEATURE_SOURCE_PROOF,
    FEATURE_TARGET_KEY, HEADER_ANSWER_MAC, HEADER_MAC, HEADER_NONCE, HEADER_RECEIVE, HEADER_SEQ,
    HelloRequestV1, HelloResponseV1, ProtocolErrorV1, TargetFactsV1,
};
use wrapt_relocation_api::{PROTOCOL, Via};

use crate::crypto::{
    Binding, Ephemeral, Fingerprint, SessionKeys, SetupCode, b64_decode, b64_encode, hex_decode,
    hex_encode, random_bytes, request_mac, verify_answer_mac, verify_target_key,
};
use crate::wire::{claim_path, hello_path, hello_transcript_hash, request_hash};

/// The User-Agent of every request: generic, never personal data.
pub const USER_AGENT: &str = "wrapt-move/1";

/// One request on the wire.
#[derive(Debug, Clone)]
pub struct WireRequest {
    /// `GET`, `POST` or `PUT`.
    pub method: String,
    /// The path, with its `:verb` suffix.
    pub path: String,
    /// Headers, name and value.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Bytes,
}

/// One answer on the wire.
#[derive(Debug, Clone)]
pub struct WireResponse {
    /// The status.
    pub status: u16,
    /// Headers, lowercase name and value.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Bytes,
}

impl WireResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Why a client call did not give an answer.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The request did not get through, or no answer came back.
    #[error("the target could not be reached: {0}")]
    Transport(String),
    /// The target refused with a stable code (an unauthenticated refusal, or `hello`/`claim`).
    #[error("the target refused: {error}")]
    Refused {
        /// The status.
        status: u16,
        /// The code (`target_not_fresh`, `unknown_code`, `target_older`, ...).
        error: String,
        /// The sentence the target gave.
        detail: Option<String>,
    },
    /// The answer's MAC did not verify: it did not come from the target.
    #[error("an answer did not carry a valid MAC")]
    BadAnswerMac,
    /// The server that answered the hello does not hold the setup code.
    #[error("the server at this address does not hold the setup code")]
    NotTheTarget,
    /// A fingerprint was expected and the server that answered showed no target key (an
    /// earlier server, or one that stripped it). Nothing was claimed.
    #[error("the server at this address showed no fingerprint")]
    NoTargetKey,
    /// The server that answered signed with a key whose fingerprint is not the expected one, or
    /// its signature did not verify. Nothing was claimed.
    #[error("the server at this address does not have the expected fingerprint")]
    FingerprintMismatch,
    /// The target's last applied write is not the one the source expected.
    #[error("sequence conflict: the target's last write is {last}")]
    Conflict {
        /// The number of the last write the target applied.
        last: u64,
        /// The hash of that write (hex).
        last_hash: String,
    },
    /// The persisted pending write is another request than the one asked for.
    #[error("write {pending} is still pending and differs from this request")]
    PendingMismatch {
        /// The number of the pending write.
        pending: u64,
    },
    /// The sequence store failed.
    #[error("the sequence store failed: {0}")]
    Store(String),
    /// An answer could not be read.
    #[error("the answer is not valid: {0}")]
    Malformed(String),
}

/// How requests reach the target.
#[async_trait]
pub trait Transport: Send + Sync {
    /// Sends `request`; an error means no answer arrived (the request may still have been
    /// applied).
    ///
    /// # Errors
    /// [`ClientError::Transport`].
    async fn send(&self, request: WireRequest) -> Result<WireResponse, ClientError>;
}

/// The real transport: HTTP(S) to the address the administrator gave.
pub struct HttpTransport {
    base: String,
    client: reqwest::Client,
}

impl std::fmt::Debug for HttpTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpTransport")
            .field("base", &self.base)
            .finish()
    }
}

impl HttpTransport {
    /// A transport to `origin` (`https://server.example`, no path). `timeout` bounds each request.
    ///
    /// # Errors
    /// [`ClientError::Transport`] for an address that is not an origin or a client that cannot be
    /// built.
    pub fn new(origin: &str, timeout: Duration) -> Result<Self, ClientError> {
        Self::with_trust(origin, timeout, Via::Https)
    }

    /// As [`new`](Self::new), for a move that reaches its target `via`. Only
    /// [`Via::HomeNetwork`] changes the certificate check: the server's certificate may then have
    /// no public chain (a home server's own authority, OV4g plan D4), and only when the address
    /// is a private one; the move's MACs and sealed parts still authenticate everything.
    ///
    /// # Errors
    /// [`ClientError::Transport`] for an address that is not an origin, a home network address
    /// that is not private, or a client that cannot be built.
    pub fn with_trust(origin: &str, timeout: Duration, via: Via) -> Result<Self, ClientError> {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let _ = rustls::crypto::ring::default_provider().install_default();
        });
        let url = url::Url::parse(origin)
            .map_err(|_| ClientError::Transport("the address is not a URL".into()))?;
        if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
            return Err(ClientError::Transport(
                "the address is not an http(s) origin".into(),
            ));
        }
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            .user_agent(USER_AGENT);
        // A paired machine's server (`Via::Link`) is reached over HTTPS after the switch: its
        // certificate is trusted by the kind of its address (a home network address has no
        // public chain; a name must have one).
        if via == Via::Link && url.scheme() == "https" && is_home_network_host(&url) {
            builder = builder.danger_accept_invalid_certs(true);
        }
        if via == Via::HomeNetwork {
            if url.scheme() != "https" || !is_home_network_host(&url) {
                return Err(ClientError::Transport(
                    "a home network server needs a private https address".into(),
                ));
            }
            builder = builder.danger_accept_invalid_certs(true);
        }
        let client = builder
            .build()
            .map_err(|_| ClientError::Transport("the HTTP client could not be built".into()))?;
        Ok(Self {
            base: origin.trim_end_matches('/').to_owned(),
            client,
        })
    }
}

#[async_trait]
impl Transport for HttpTransport {
    async fn send(&self, request: WireRequest) -> Result<WireResponse, ClientError> {
        let method = reqwest::Method::from_bytes(request.method.as_bytes())
            .map_err(|_| ClientError::Transport("bad method".into()))?;
        let mut builder = self
            .client
            .request(method, format!("{}{}", self.base, request.path))
            .body(request.body);
        for (name, value) in request.headers {
            builder = builder.header(name, value);
        }
        let response = builder
            .send()
            .await
            .map_err(|e| ClientError::Transport(describe(&e)))?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .filter_map(|(n, v)| Some((n.as_str().to_owned(), v.to_str().ok()?.to_owned())))
            .collect();
        let body = response
            .bytes()
            .await
            .map_err(|e| ClientError::Transport(describe(&e)))?;
        Ok(WireResponse {
            status,
            headers,
            body,
        })
    }
}

/// A transport failure without the URL (it names the target's address and nothing else, but keep
/// the text short and free of anything but the kind).
fn describe(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "timed out".to_owned()
    } else if error.is_connect() {
        "connection failed".to_owned()
    } else {
        "request failed".to_owned()
    }
}

/// The address and the code of a setup link (`https://server.example/setup#token=wsetup_...`), or
/// of an address and a bare code.
///
/// # Errors
/// A sentence for the form when the link or the address is not usable.
pub fn parse_target(address: &str, code: Option<&str>) -> Result<(String, String), String> {
    let address = address.trim();
    let (origin_text, code) = match address.split_once("#token=") {
        Some((before, token)) => (before.to_owned(), token.trim().to_owned()),
        None => (
            address.to_owned(),
            code.map(str::trim).unwrap_or_default().to_owned(),
        ),
    };
    let url = url::Url::parse(&origin_text).map_err(|_| "That is not a web address.".to_owned())?;
    if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
        return Err("That is not a web address.".to_owned());
    }
    if code.is_empty() {
        return Err("Paste the whole setup link, or the address and the setup code.".to_owned());
    }
    let origin = url.origin().ascii_serialization();
    Ok((origin, code))
}

/// Where a transport to the target comes from: the address recorded on the attempt. The source
/// builds one per use (the moved server's commit loop, the driver); tests answer with an
/// in-process wire.
pub trait TransportFactory: Send + Sync {
    /// A transport to `address` (an origin).
    ///
    /// # Errors
    /// [`ClientError::Transport`] for an address that is not usable.
    fn transport(&self, address: &str) -> Result<Arc<dyn Transport>, ClientError>;

    /// A transport to `address` for a move that reaches its target `via` (OV4g): the same as
    /// [`transport`](Self::transport) unless the factory knows a way to trust a home network
    /// server's own certificate. Every caller that holds the attempt passes its `via`.
    ///
    /// # Errors
    /// [`ClientError::Transport`] for an address that is not usable.
    fn transport_via(&self, address: &str, via: Via) -> Result<Arc<dyn Transport>, ClientError> {
        let _ = via;
        self.transport(address)
    }
}

/// Whether `url` names a private address or a local name: a private, loopback or link-local IP
/// address, or a `.local`, `.home.arpa` or `.lan` name (OV4g plan D4).
#[must_use]
pub fn is_home_network_host(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        Some(url::Host::Ipv6(ip)) => {
            ip.is_loopback()
                || (ip.segments()[0] & 0xfe00) == 0xfc00
                || (ip.segments()[0] & 0xffc0) == 0xfe80
        }
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost"
                || name.ends_with(".local")
                || name.ends_with(".home.arpa")
                || name.ends_with(".lan")
        }
        None => false,
    }
}

/// The real factory: HTTP(S) with `timeout` per request.
#[derive(Debug, Clone, Copy)]
pub struct HttpTransports {
    /// The bound of one request.
    pub timeout: Duration,
}

impl Default for HttpTransports {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(60),
        }
    }
}

impl TransportFactory for HttpTransports {
    fn transport(&self, address: &str) -> Result<Arc<dyn Transport>, ClientError> {
        Ok(Arc::new(HttpTransport::new(address, self.timeout)?))
    }

    fn transport_via(&self, address: &str, via: Via) -> Result<Arc<dyn Transport>, ClientError> {
        Ok(Arc::new(HttpTransport::with_trust(
            address,
            self.timeout,
            via,
        )?))
    }
}

/// What the source sends in the hello.
#[derive(Debug, Clone)]
pub struct HelloParams {
    /// The source's public origin.
    pub source_origin: String,
    /// The source's release.
    pub source_release: String,
    /// The highest migration version of each schema of the source.
    pub migrations_max: BTreeMap<String, i64>,
    /// The source's `files.bucket_prefix`.
    pub bucket_prefix: String,
}

/// What a successful `hello` and `claim` give the source: the session, with the target's origin
/// pinned from the authenticated answer.
#[derive(Clone)]
pub struct Connected {
    /// The receive this session is.
    pub receive_id: Uuid,
    /// The target's origin, authenticated.
    pub target_origin: String,
    /// The target's release.
    pub target_release: String,
    /// The target's file-configured providers and sign-in settings.
    pub facts: TargetFactsV1,
    /// The session keys (the caller seals them at rest).
    pub keys: SessionKeys,
    /// The transcript hash of the hello.
    pub transcript: [u8; 32],
    /// The fingerprint of the target key that signed this transcript, when the source expected
    /// one (it is the expected one).
    pub target_fingerprint: Option<Fingerprint>,
}

impl std::fmt::Debug for Connected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connected")
            .field("receive_id", &self.receive_id)
            .field("target_origin", &self.target_origin)
            .finish_non_exhaustive()
    }
}

fn refusal(response: &WireResponse) -> ClientError {
    match serde_json::from_slice::<ProtocolErrorV1>(&response.body) {
        Ok(body) => ClientError::Refused {
            status: response.status,
            error: body.error,
            detail: body.detail,
        },
        Err(_) => ClientError::Refused {
            status: response.status,
            error: "unexpected_answer".to_owned(),
            detail: None,
        },
    }
}

/// `hello` then `claim` with the setup `code`: a copied code (`wsetup_...`) or the move key of a
/// server the source created (`wmovekey_...`).
///
/// # Errors
/// [`ClientError::Refused`] with the target's code (`target_not_fresh`, `unknown_code`,
/// `target_older`, `source_older`, `bucket_prefix_mismatch`, `bad_proof`, ...);
/// [`ClientError::NotTheTarget`] when the answer's MAC does not verify;
/// [`ClientError::Transport`].
pub async fn connect(
    transport: &dyn Transport,
    code: &str,
    params: &HelloParams,
) -> Result<Connected, ClientError> {
    connect_with_features(transport, code, params, &[FEATURE_RUNNER_LINKS]).await
}

/// [`connect`] announcing only `features` (an older source announces none) besides
/// [`FEATURE_SOURCE_PROOF`], which every current source announces.
///
/// # Errors
/// As [`connect`].
pub async fn connect_with_features(
    transport: &dyn Transport,
    code: &str,
    params: &HelloParams,
    features: &[&str],
) -> Result<Connected, ClientError> {
    connect_with_code(transport, &SetupCode::parse(code), params, features).await
}

/// [`connect_with_features`] with the code already parsed (the way back keeps the pasted code
/// sealed while it waits for the computer to dial). The claim carries the code's proof
/// ([`SetupCode::prove`]): the handshake key `K` alone is not enough for a current target.
///
/// # Errors
/// As [`connect`].
pub async fn connect_with_code(
    transport: &dyn Transport,
    code: &SetupCode,
    params: &HelloParams,
    features: &[&str],
) -> Result<Connected, ClientError> {
    connect_checked(transport, code, params, features, None).await
}

/// [`connect_with_code`] that, with `expect`, also asks for the target key
/// ([`FEATURE_TARGET_KEY`]) and checks it before the claim (ADR-0125 R1): after `mac_t`, the
/// answer must carry a key whose signature of this transcript verifies and whose fingerprint is
/// `expect`. Otherwise nothing more is sent. The caller decides from its own state whether to
/// expect a fingerprint, never from the answer.
///
/// # Errors
/// As [`connect`]; with `expect`, [`ClientError::NoTargetKey`] for an answer without a key and
/// [`ClientError::FingerprintMismatch`] for a bad signature or another fingerprint.
pub async fn connect_checked(
    transport: &dyn Transport,
    code: &SetupCode,
    params: &HelloParams,
    features: &[&str],
    expect: Option<&Fingerprint>,
) -> Result<Connected, ClientError> {
    let k = code.setup_key();
    let eph = Ephemeral::generate().map_err(|e| ClientError::Malformed(e.to_string()))?;
    let nonce = random_bytes::<16>().map_err(|e| ClientError::Malformed(e.to_string()))?;
    let request = HelloRequestV1 {
        proto: PROTOCOL.to_owned(),
        code_id: k.code_id(),
        source_nonce: b64_encode(&nonce),
        source_eph_pub: b64_encode(&eph.public()),
        source_origin: params.source_origin.clone(),
        source_release: params.source_release.clone(),
        migrations_max: params.migrations_max.clone(),
        bucket_prefix: params.bucket_prefix.clone(),
        features: features
            .iter()
            .copied()
            .filter(|f| *f != FEATURE_SOURCE_PROOF && *f != FEATURE_TARGET_KEY)
            .chain([FEATURE_SOURCE_PROOF])
            .chain(expect.map(|_| FEATURE_TARGET_KEY))
            .map(str::to_owned)
            .collect(),
    };
    let body = serde_json::to_vec(&request).map_err(|e| ClientError::Malformed(e.to_string()))?;
    let response = transport
        .send(WireRequest {
            method: "POST".into(),
            path: hello_path(),
            headers: vec![("content-type".into(), "application/json".into())],
            body: Bytes::from(body.clone()),
        })
        .await?;
    if response.status != 200 {
        return Err(refusal(&response));
    }
    let answer: HelloResponseV1 = serde_json::from_slice(&response.body)
        .map_err(|_| ClientError::Malformed("the hello answer".into()))?;
    // Before anything else: the answer must prove the target holds the code.
    let transcript =
        hello_transcript_hash(&body, &answer).map_err(|_| ClientError::NotTheTarget)?;
    let mac_t = hex_decode(&answer.mac_t).map_err(|_| ClientError::NotTheTarget)?;
    k.verify_hello_mac(&transcript, &mac_t)
        .map_err(|_| ClientError::NotTheTarget)?;
    let target_pub = b64_decode(&answer.target_eph_pub).map_err(|_| ClientError::NotTheTarget)?;
    let keys = eph
        .establish(&target_pub, &k, &transcript)
        .map_err(|_| ClientError::NotTheTarget)?;
    let receive_id = Uuid::parse_str(&answer.receive_id)
        .map_err(|_| ClientError::Malformed("the receive id".into()))?;
    // The fingerprint, before anything of the claim is built or sent.
    let target_fingerprint = match expect {
        None => None,
        Some(expected) => {
            let shown = answer.target_key.as_ref().ok_or(ClientError::NoTargetKey)?;
            let public = b64_decode(&shown.public).map_err(|_| ClientError::FingerprintMismatch)?;
            let signature =
                b64_decode(&shown.signature).map_err(|_| ClientError::FingerprintMismatch)?;
            let fingerprint = verify_target_key(&public, &signature, &transcript)
                .map_err(|_| ClientError::FingerprintMismatch)?;
            if !fingerprint.matches(expected) {
                return Err(ClientError::FingerprintMismatch);
            }
            Some(fingerprint)
        }
    };
    let proof = code
        .prove(&keys.k_wrap, &transcript)
        .map_err(|e| ClientError::Malformed(e.to_string()))?;
    let claim = serde_json::to_vec(&ClaimRequestV1 {
        receive_id: answer.receive_id.clone(),
        mac_s: hex_encode(&keys.claim_mac_s(&transcript)),
        proof: Some(b64_encode(&proof)),
    })
    .map_err(|e| ClientError::Malformed(e.to_string()))?;
    let response = transport
        .send(WireRequest {
            method: "POST".into(),
            path: claim_path(),
            headers: vec![("content-type".into(), "application/json".into())],
            body: Bytes::from(claim),
        })
        .await?;
    if response.status != 200 {
        return Err(refusal(&response));
    }
    let claimed: ClaimResponseV1 = serde_json::from_slice(&response.body)
        .map_err(|_| ClientError::Malformed("the claim answer".into()))?;
    let mac = hex_decode(&claimed.mac_t).map_err(|_| ClientError::BadAnswerMac)?;
    keys.verify_claim_mac_t(&transcript, &mac)
        .map_err(|_| ClientError::BadAnswerMac)?;
    Ok(Connected {
        receive_id,
        target_origin: answer.target_origin,
        target_release: answer.target_release,
        facts: TargetFactsV1 {
            file_providers: answer.file_providers,
            sign_in: answer.sign_in,
            runner_links: answer.runner_links,
            computer: answer.computer,
        },
        keys,
        transcript,
        target_fingerprint,
    })
}

// ---- the session ----

/// Where the source's write sequence lives (Group E keeps it on the attempt row).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SeqState {
    /// The number of the last write the target answered.
    pub acked: u64,
    /// The write sent and not yet answered: its number and request hash.
    pub pending: Option<(u64, [u8; 32])>,
}

/// Persists the write sequence. [`set_pending`](Self::set_pending) must be durable before it
/// returns: it is what lets a restarted source send the identical request again.
#[async_trait]
pub trait SeqStore: Send + Sync {
    /// The state.
    ///
    /// # Errors
    /// A message without personal data.
    async fn load(&self) -> Result<SeqState, String>;
    /// Records the write about to be sent.
    ///
    /// # Errors
    /// A message without personal data.
    async fn set_pending(&self, n: u64, hash: [u8; 32]) -> Result<(), String>;
    /// Records that write `n` was answered (or, for [`ProtocolClient::adopt_last`], applied): the
    /// last acknowledged number becomes `n` and nothing is pending.
    ///
    /// # Errors
    /// A message without personal data.
    async fn ack(&self, n: u64) -> Result<(), String>;
}

/// A [`SeqStore`] in memory (tests).
#[derive(Debug, Clone, Default)]
pub struct MemorySeqStore {
    state: Arc<Mutex<SeqState>>,
}

impl MemorySeqStore {
    /// The state now.
    #[must_use]
    pub fn get(&self) -> SeqState {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl SeqStore for MemorySeqStore {
    async fn load(&self) -> Result<SeqState, String> {
        Ok(self.get())
    }
    async fn set_pending(&self, n: u64, hash: [u8; 32]) -> Result<(), String> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pending = Some((n, hash));
        Ok(())
    }
    async fn ack(&self, n: u64) -> Result<(), String> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.acked = n;
        state.pending = None;
        Ok(())
    }
}

/// A verified answer.
#[derive(Debug, Clone)]
pub struct Reply {
    /// The status the target gave (a refusal is an answer too).
    pub status: u16,
    /// The body, whose MAC verified.
    pub body: Bytes,
}

impl Reply {
    /// Whether the status is 2xx.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The body as `T`.
    ///
    /// # Errors
    /// [`ClientError::Malformed`].
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, ClientError> {
        serde_json::from_slice(&self.body)
            .map_err(|_| ClientError::Malformed("the answer body".into()))
    }

    /// The refusal code of a non-2xx answer (`aborted`, `discarded`, `committed`, `not_ready`, ...).
    #[must_use]
    pub fn error_code(&self) -> Option<String> {
        serde_json::from_slice::<ProtocolErrorV1>(&self.body)
            .ok()
            .map(|e| e.error)
    }
}

/// How hard the client tries before it gives up on one call.
#[derive(Debug, Clone, Copy)]
pub struct Retry {
    /// How many times a request is sent before the call fails (at least 1).
    pub attempts: u32,
    /// The wait between sends.
    pub backoff: Duration,
}

impl Default for Retry {
    fn default() -> Self {
        Self {
            attempts: 3,
            backoff: Duration::from_millis(500),
        }
    }
}

/// The session of one receive: signs requests, verifies answers and sequences writes.
pub struct ProtocolClient {
    transport: Arc<dyn Transport>,
    receive_id: Uuid,
    keys: SessionKeys,
    seq: Arc<dyn SeqStore>,
    retry: Retry,
}

impl std::fmt::Debug for ProtocolClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProtocolClient")
            .field("receive_id", &self.receive_id)
            .finish_non_exhaustive()
    }
}

impl ProtocolClient {
    /// A session over `transport`.
    #[must_use]
    pub fn new(
        transport: Arc<dyn Transport>,
        receive_id: Uuid,
        keys: SessionKeys,
        seq: Arc<dyn SeqStore>,
    ) -> Self {
        Self {
            transport,
            receive_id,
            keys,
            seq,
            retry: Retry::default(),
        }
    }

    /// With another retry policy.
    #[must_use]
    pub fn with_retry(mut self, retry: Retry) -> Self {
        self.retry = retry;
        self
    }

    /// The receive.
    #[must_use]
    pub fn receive_id(&self) -> Uuid {
        self.receive_id
    }

    fn verify(&self, response: &WireResponse, binding: Binding<'_>) -> Result<(), ClientError> {
        let mac = response
            .header(HEADER_ANSWER_MAC)
            .and_then(|m| hex_decode(m).ok())
            .ok_or(ClientError::BadAnswerMac)?;
        verify_answer_mac(
            &self.keys.k_auth_t,
            response.status,
            binding,
            &response.body,
            &mac,
        )
        .map_err(|_| ClientError::BadAnswerMac)
    }

    /// Sends until an answer arrives or the attempts are used up. An answer that is a transient
    /// server failure (5xx without a MAC) counts as no answer.
    async fn send_until_answered(
        &self,
        request: &WireRequest,
    ) -> Result<WireResponse, ClientError> {
        let mut last = ClientError::Transport("no attempt was made".into());
        for attempt in 0..self.retry.attempts.max(1) {
            if attempt > 0 {
                tokio::time::sleep(self.retry.backoff).await;
            }
            match self.transport.send(request.clone()).await {
                Ok(response)
                    if response.status >= 500 && response.header(HEADER_ANSWER_MAC).is_none() =>
                {
                    last =
                        ClientError::Transport(format!("the target answered {}", response.status));
                }
                Ok(response) => return Ok(response),
                Err(error) => last = error,
            }
        }
        Err(last)
    }

    /// A sequenced write. Persists `(n, hash)` before it sends; sends the identical request again
    /// until an answer arrives; verifies the answer's MAC against `n`.
    ///
    /// A MAC'd answer of any status is an answer: the target recorded the write and the sequence
    /// moved on, so the caller looks at [`Reply::status`] (`not_ready`, `aborted`, ...).
    ///
    /// # Errors
    /// [`ClientError::Transport`] when no answer came (the write stays pending and the next call
    /// with the same request sends it again); [`ClientError::PendingMismatch`] when the pending
    /// write is another request; [`ClientError::Conflict`] after a `sequence_conflict`;
    /// [`ClientError::BadAnswerMac`].
    pub async fn write(
        &self,
        method: &str,
        path: &str,
        body: Bytes,
        extra_headers: &[(String, String)],
    ) -> Result<Reply, ClientError> {
        let state = self.seq.load().await.map_err(ClientError::Store)?;
        let (n, hash) = match state.pending {
            Some((n, hash)) => {
                let wanted = request_hash(method, path, n, &body);
                if wanted != hash {
                    return Err(ClientError::PendingMismatch { pending: n });
                }
                (n, hash)
            }
            None => {
                let n = state.acked + 1;
                let hash = request_hash(method, path, n, &body);
                self.seq
                    .set_pending(n, hash)
                    .await
                    .map_err(ClientError::Store)?;
                (n, hash)
            }
        };
        let mac = request_mac(&self.keys.k_auth_s, method, path, Binding::Seq(n), &body);
        let mut headers = vec![
            (HEADER_RECEIVE.to_owned(), self.receive_id.to_string()),
            (HEADER_SEQ.to_owned(), n.to_string()),
            (HEADER_MAC.to_owned(), hex_encode(&mac)),
        ];
        headers.extend(extra_headers.iter().cloned());
        let request = WireRequest {
            method: method.to_owned(),
            path: path.to_owned(),
            headers,
            body,
        };
        let response = self.send_until_answered(&request).await?;
        if response.header(HEADER_ANSWER_MAC).is_none() {
            return Err(refusal(&response));
        }
        self.verify(&response, Binding::Seq(n))?;
        if response.status == 409
            && let Ok(conflict) = serde_json::from_slice::<ConflictBody>(&response.body)
            && conflict.error == "sequence_conflict"
        {
            if conflict.last == n && conflict.last_hash == hex_encode(&hash) {
                // Our write took effect and its answer was lost for good.
                self.seq.ack(n).await.map_err(ClientError::Store)?;
            }
            return Err(ClientError::Conflict {
                last: conflict.last,
                last_hash: conflict.last_hash,
            });
        }
        self.seq.ack(n).await.map_err(ClientError::Store)?;
        Ok(Reply {
            status: response.status,
            body: response.body,
        })
    }

    /// Adopts the target's last applied write after a [`ClientError::Conflict`] that proves the
    /// pending write took effect: the sequence moves to `last`.
    ///
    /// # Errors
    /// [`ClientError::Store`].
    pub async fn adopt_last(&self, last: u64) -> Result<(), ClientError> {
        self.seq.ack(last).await.map_err(ClientError::Store)
    }

    /// A read with a fresh nonce; the answer's MAC covers it, so a replayed answer is refused.
    ///
    /// # Errors
    /// [`ClientError::Transport`], [`ClientError::BadAnswerMac`].
    pub async fn read(&self, path: &str) -> Result<Reply, ClientError> {
        let nonce = random_bytes::<16>().map_err(|e| ClientError::Malformed(e.to_string()))?;
        let mac = request_mac(
            &self.keys.k_auth_s,
            "GET",
            path,
            Binding::Nonce(&nonce),
            &[],
        );
        let request = WireRequest {
            method: "GET".to_owned(),
            path: path.to_owned(),
            headers: vec![
                (HEADER_RECEIVE.to_owned(), self.receive_id.to_string()),
                (HEADER_NONCE.to_owned(), b64_encode(&nonce)),
                (HEADER_MAC.to_owned(), hex_encode(&mac)),
            ],
            body: Bytes::new(),
        };
        let response = self.send_until_answered(&request).await?;
        if response.header(HEADER_ANSWER_MAC).is_none() {
            return Err(refusal(&response));
        }
        self.verify(&response, Binding::Nonce(&nonce))?;
        Ok(Reply {
            status: response.status,
            body: response.body,
        })
    }
}

impl ProtocolClient {
    /// `POST links:issue` (a sequenced write, only in `ready`): the one-time links the target
    /// issues, with its own origin; `refresh` revokes the earlier ones first. The answer is
    /// sealed under `k_wrap`; the links are returned in the clear to the caller, which shows them
    /// and never stores them unsealed.
    ///
    /// # Errors
    /// [`ClientError::Refused`] for a refusal (`not_ready`, ...), [`ClientError::Malformed`]
    /// for an answer that does not open; the write errors of [`ProtocolClient::write`].
    pub async fn issue_links(
        &self,
        refresh: bool,
    ) -> Result<Vec<wrapt_relocation_api::protocol::LinkV1>, ClientError> {
        use wrapt_relocation_api::protocol::{LinksIssueRequestV1, LinksIssueResponseV1};
        let body = serde_json::to_vec(&LinksIssueRequestV1 { refresh })
            .map_err(|_| ClientError::Malformed("the links request".into()))?;
        let path = crate::wire::links_path(&self.receive_id.to_string());
        let reply = self.write("POST", &path, Bytes::from(body), &[]).await?;
        if !reply.is_ok() {
            return Err(ClientError::Refused {
                status: reply.status,
                error: reply.error_code().unwrap_or_else(|| "refused".into()),
                detail: None,
            });
        }
        let answer: LinksIssueResponseV1 = reply.json()?;
        let sealed = crate::crypto::b64_decode(&answer.sealed_links)
            .map_err(|_| ClientError::Malformed("the sealed links".into()))?;
        let plain = crate::crypto::open_from_peer(
            &self.keys.k_wrap,
            &crate::wire::links_aad(&self.receive_id.to_string()),
            &sealed,
        )
        .map_err(|_| ClientError::Malformed("the links do not open".into()))?;
        serde_json::from_slice(&plain).map_err(|_| ClientError::Malformed("the links".into()))
    }
}

#[derive(serde::Deserialize)]
struct ConflictBody {
    error: String,
    last: u64,
    last_hash: String,
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod home_network_tests {
    use super::*;

    fn private(text: &str) -> bool {
        is_home_network_host(&url::Url::parse(text).unwrap())
    }

    #[test]
    fn private_addresses_and_local_names_are_home_network_hosts() {
        for yes in [
            "https://192.168.1.20",
            "https://10.0.0.5:8443",
            "https://172.16.4.2",
            "https://127.0.0.1:9",
            "https://169.254.1.1",
            "https://[::1]",
            "https://[fd12:3456::1]",
            "https://wrapt.local",
            "https://Wrapt.Local.",
            "https://wrapt.home.arpa:8443",
            "https://box.lan",
            "https://localhost:8080",
        ] {
            assert!(private(yes), "{yes}");
        }
        for no in [
            "https://203.0.113.10",
            "https://wrapt.example.com",
            "https://example.local.example.com",
            "https://[2001:db8::1]",
            "https://notlocal",
        ] {
            assert!(!private(no), "{no}");
        }
    }

    #[test]
    fn only_a_home_network_transport_to_a_private_https_address_is_built() {
        let t = Duration::from_secs(1);
        assert!(HttpTransport::with_trust("https://192.168.1.20", t, Via::HomeNetwork).is_ok());
        assert!(
            HttpTransport::with_trust("https://wrapt.example.com", t, Via::HomeNetwork).is_err()
        );
        assert!(HttpTransport::with_trust("http://192.168.1.20", t, Via::HomeNetwork).is_err());
        // Every other way keeps the usual check and takes any address.
        assert!(HttpTransport::with_trust("https://wrapt.example.com", t, Via::Https).is_ok());
        assert!(HttpTransport::with_trust("https://wrapt.example.com", t, Via::Reverse).is_ok());
    }
}
