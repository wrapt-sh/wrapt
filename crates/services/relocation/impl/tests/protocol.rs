//! The move protocol, source client against target server in one process (plan D3):
//! the handshake and its refusals, exactly-once writes with a lost request, a lost answer, a
//! duplicate, a gap and a conflict (each also across a restart of the target), a commit that
//! unfences and answers its retries, discard, abort and the provider-test registry. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use bytes::Bytes;
use http_body_util::BodyExt;
use tower::ServiceExt;
use uuid::Uuid;
use wrapt_core::time::Clock;
use wrapt_db::Db;
use wrapt_relocation::client::{
    ClientError, Connected, HelloParams, MemorySeqStore, ProtocolClient, Reply, Retry, SeqStore,
    Transport, WireRequest, WireResponse, connect, connect_checked, connect_with_features,
};
use wrapt_relocation::crypto::{
    Fingerprint, Key32, Sealer, SetupCode, SetupKey, b64_encode, hex_encode, sha256, wrap_dk,
};
use wrapt_relocation::protocol::{
    HostError, SourceAnswer, SourceProbe, TargetParts, TargetServices, host_accept, host_discard,
    router,
};
use wrapt_relocation::target::{
    DiscardHooks, Freshness, PartStore, RecordingRestore, Reexec, ReexecReason, RestoreJob,
    RestorePipeline, SetupTokenRef, TargetHost, mark_interrupted, mark_ready,
};
use wrapt_relocation::wire::{part_path, receive_path};
use wrapt_relocation_api::protocol::{
    BeginBundleRequestV1, BeginBundleResponseV1, CommitRequestV1, ComputerV1, DiscardRequestV1,
    DiscardThen, DiskV1, FEATURE_COMPUTER, FileProviderV1, FinishBundleRequestV1, PartResponseV1,
    ProviderTestResultV1, ReceiveStatusV1, RunnerLinksV1, SignInSettingsV1, StateResponseV1,
    TargetFactsV1,
};
use wrapt_testkit::{TestDb, manual_clock};

const CODE: &str = "wsetup_test-code-0123456789";
const TARGET: &str = "https://new.example";

#[derive(Default)]
struct HostState {
    fresh: Option<String>,
    token_stale: bool,
    consumed: Vec<Uuid>,
    audits: Vec<String>,
    links: Option<RunnerLinksV1>,
    computer: Option<ComputerV1>,
}

struct Host {
    state: Mutex<HostState>,
    token: SetupTokenRef,
    embedded: BTreeMap<String, i64>,
}

impl Host {
    fn new() -> Arc<Self> {
        Self::with_hash(sha256(CODE.as_bytes()))
    }

    /// A host whose one live setup token has `hash`.
    fn with_hash(hash: [u8; 32]) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(HostState::default()),
            token: SetupTokenRef {
                id: Uuid::now_v7(),
                hash,
            },
            embedded: BTreeMap::from([("tasks".to_owned(), 10), ("identity".to_owned(), 20)]),
        })
    }
}

#[async_trait]
impl TargetHost for Host {
    fn origin(&self) -> String {
        TARGET.to_owned()
    }
    fn release(&self) -> String {
        "2.0.0".to_owned()
    }
    fn bucket_prefix(&self) -> String {
        "workplace".to_owned()
    }
    fn embedded_max(&self, schema: &str) -> Option<i64> {
        self.embedded.get(schema).copied()
    }
    async fn fresh(&self) -> Result<Freshness, String> {
        Ok(match self.state.lock().unwrap().fresh.clone() {
            Some(why) => Freshness::NotFresh(why),
            None => Freshness::Fresh,
        })
    }
    async fn setup_tokens(&self) -> Result<Vec<SetupTokenRef>, String> {
        Ok(vec![self.token])
    }
    async fn consume_setup_token(&self, id: Uuid) -> Result<bool, String> {
        let mut state = self.state.lock().unwrap();
        if state.token_stale {
            return Ok(false);
        }
        state.consumed.push(id);
        Ok(true)
    }
    async fn facts(&self) -> Result<TargetFactsV1, String> {
        Ok(TargetFactsV1 {
            file_providers: vec![FileProviderV1 {
                kind: "google".into(),
                slug: "google".into(),
                issuer: "https://accounts.example".into(),
                client_id: "client.example".into(),
            }],
            sign_in: SignInSettingsV1 {
                password: true,
                passkey: false,
                magic_link: false,
            },
            runner_links: None,
            computer: None,
        })
    }
    async fn runner_links(&self) -> Option<RunnerLinksV1> {
        self.state.lock().unwrap().links.clone()
    }
    async fn computer(&self) -> Option<ComputerV1> {
        self.state.lock().unwrap().computer.clone()
    }
    async fn audit(&self, action: &str, _details: serde_json::Value) {
        self.state.lock().unwrap().audits.push(action.to_owned());
    }
}

#[derive(Default, Clone)]
struct MemParts(Arc<Mutex<HashMap<String, Bytes>>>);

#[async_trait]
impl PartStore for MemParts {
    async fn put(&self, key: &str, bytes: Bytes) -> Result<(), String> {
        self.0.lock().unwrap().insert(key.to_owned(), bytes);
        Ok(())
    }
    async fn get(&self, key: &str) -> Result<Option<Bytes>, String> {
        Ok(self.0.lock().unwrap().get(key).cloned())
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>, String> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect())
    }
    async fn delete_prefix(&self, prefix: &str) -> Result<u64, String> {
        let mut all = self.0.lock().unwrap();
        let before = all.len();
        all.retain(|k, _| !k.starts_with(prefix));
        Ok((before - all.len()) as u64)
    }
}

#[derive(Default, Clone)]
struct Restarts(Arc<Mutex<Vec<ReexecReason>>>);

impl Reexec for Restarts {
    fn request(&self, why: ReexecReason) {
        self.0.lock().unwrap().push(why);
    }
}

struct CountingEmpty(Arc<AtomicUsize>);

#[async_trait]
impl DiscardHooks for CountingEmpty {
    async fn empty(&self, _receive_id: Uuid) -> Result<(), String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// How a [`ScriptedEmpty`] goes.
#[derive(Debug, Clone, Copy)]
enum Emptying {
    /// It takes this long.
    Takes(Duration),
    /// It waits until the test lets it go on.
    Held,
    Fails,
    Panics,
}

/// Each emptying goes as the next entry says, and the last one counts for all that follow.
#[derive(Clone)]
struct ScriptedEmpty {
    script: Arc<Mutex<Vec<Emptying>>>,
    started: Arc<AtomicUsize>,
    done: Arc<AtomicUsize>,
    go: Arc<tokio::sync::Notify>,
}

impl ScriptedEmpty {
    fn new(script: &[Emptying]) -> Self {
        Self {
            script: Arc::new(Mutex::new(script.to_vec())),
            started: Arc::default(),
            done: Arc::default(),
            go: Arc::default(),
        }
    }

    fn counts(&self) -> (usize, usize) {
        (
            self.started.load(Ordering::SeqCst),
            self.done.load(Ordering::SeqCst),
        )
    }

    async fn has_started(&self, times: usize) {
        for _ in 0..1000 {
            if self.counts().0 >= times {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the emptying did not start");
    }
}

#[async_trait]
impl DiscardHooks for ScriptedEmpty {
    async fn empty(&self, _receive_id: Uuid) -> Result<(), String> {
        let how = {
            let mut script = self.script.lock().unwrap();
            if script.len() > 1 {
                script.remove(0)
            } else {
                script[0]
            }
        };
        self.started.fetch_add(1, Ordering::SeqCst);
        match how {
            Emptying::Takes(time) => tokio::time::sleep(time).await,
            Emptying::Held => self.go.notified().await,
            Emptying::Fails => return Err("the disk is full".into()),
            Emptying::Panics => panic!("the emptying panicked, as the test wants"),
        }
        self.done.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// What a fault injector does with the next request that reaches it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    /// The request never reaches the target.
    DropRequest,
    /// The target applies it and the answer is lost.
    DropResponse,
}

/// Sends into an axum router in process, with scripted faults and an observed log of what
/// reached the target.
#[derive(Clone)]
struct Wire {
    router: Arc<Mutex<Router>>,
    faults: Arc<Mutex<Vec<Fault>>>,
    delivered: Arc<AtomicUsize>,
}

impl Wire {
    fn new(router: Router) -> Self {
        Self {
            router: Arc::new(Mutex::new(router)),
            faults: Arc::default(),
            delivered: Arc::default(),
        }
    }

    fn inject(&self, fault: Fault) {
        self.faults.lock().unwrap().push(fault);
    }

    fn replace(&self, router: Router) {
        *self.router.lock().unwrap() = router;
    }
}

#[async_trait]
impl Transport for Wire {
    async fn send(&self, request: WireRequest) -> Result<WireResponse, ClientError> {
        let fault = {
            let mut faults = self.faults.lock().unwrap();
            if faults.is_empty() {
                None
            } else {
                Some(faults.remove(0))
            }
        };
        if fault == Some(Fault::DropRequest) {
            return Err(ClientError::Transport("lost".into()));
        }
        let mut builder = axum::http::Request::builder()
            .method(request.method.as_str())
            .uri(&request.path);
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        let http_request = builder.body(Body::from(request.body)).unwrap();
        let router = self.router.lock().unwrap().clone();
        let response = router.oneshot(http_request).await.unwrap();
        self.delivered.fetch_add(1, Ordering::SeqCst);
        if fault == Some(Fault::DropResponse) {
            return Err(ClientError::Transport("lost".into()));
        }
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(n, v)| (n.as_str().to_owned(), v.to_str().unwrap().to_owned()))
            .collect();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        Ok(WireResponse {
            status,
            headers,
            body,
        })
    }
}

struct World {
    test: TestDb,
    host: Arc<Host>,
    parts: MemParts,
    restore: RecordingRestore,
    pipeline: Arc<dyn RestorePipeline>,
    restarts: Restarts,
    empties: Arc<AtomicUsize>,
    clock: Arc<wrapt_core::time::ManualClock>,
    sealer_key: [u8; 32],
    wire: Wire,
}

impl World {
    async fn new() -> Self {
        let restore = RecordingRestore::default();
        let pipeline: Arc<dyn RestorePipeline> = Arc::new(restore.clone());
        Self::with_pipeline(restore, pipeline).await
    }

    async fn with_pipeline(restore: RecordingRestore, pipeline: Arc<dyn RestorePipeline>) -> Self {
        Self::build(restore, pipeline, Host::new()).await
    }

    /// A target whose one live setup token has `hash`.
    async fn with_token_hash(hash: [u8; 32]) -> Self {
        let restore = RecordingRestore::default();
        let pipeline: Arc<dyn RestorePipeline> = Arc::new(restore.clone());
        Self::build(restore, pipeline, Host::with_hash(hash)).await
    }

    /// A target with the same setup token as [`World::new`] and the seal key `sealer_key`: a
    /// machine that read the published hash and is not the new server.
    async fn with_seal_key(sealer_key: [u8; 32]) -> Self {
        let restore = RecordingRestore::default();
        let pipeline: Arc<dyn RestorePipeline> = Arc::new(restore.clone());
        Self::build_sealed(restore, pipeline, Host::new(), sealer_key).await
    }

    async fn build(
        restore: RecordingRestore,
        pipeline: Arc<dyn RestorePipeline>,
        host: Arc<Host>,
    ) -> Self {
        Self::build_sealed(restore, pipeline, host, [3u8; 32]).await
    }

    async fn build_sealed(
        restore: RecordingRestore,
        pipeline: Arc<dyn RestorePipeline>,
        host: Arc<Host>,
        sealer_key: [u8; 32],
    ) -> Self {
        let test = TestDb::new().await.unwrap();
        let parts = MemParts::default();
        let restarts = Restarts::default();
        let empties = Arc::new(AtomicUsize::new(0));
        let clock = manual_clock();
        let services = Self::services(
            &test, &host, &parts, &pipeline, &restarts, &empties, &clock, sealer_key,
        );
        Self {
            wire: Wire::new(router(services)),
            test,
            host,
            parts,
            restore,
            pipeline,
            restarts,
            empties,
            clock,
            sealer_key,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn services(
        test: &TestDb,
        host: &Arc<Host>,
        parts: &MemParts,
        restore: &Arc<dyn RestorePipeline>,
        restarts: &Restarts,
        empties: &Arc<AtomicUsize>,
        clock: &Arc<wrapt_core::time::ManualClock>,
        sealer_key: [u8; 32],
    ) -> Arc<TargetServices> {
        let dyn_clock: Arc<dyn Clock> = clock.clone();
        TargetServices::new(TargetParts {
            db: test.db().clone(),
            clock: dyn_clock,
            sealer: Ok(Sealer::new(Key32::new(sealer_key))),
            host: host.clone(),
            parts: Arc::new(parts.clone()),
            restore: Arc::clone(restore),
            discard: Arc::new(CountingEmpty(empties.clone())),
            reexec: Arc::new(restarts.clone()),
        })
    }

    /// The target over `db` with another emptying.
    fn emptied_by(&self, discard: &ScriptedEmpty, db: Db) -> Arc<TargetServices> {
        let clock: Arc<dyn Clock> = self.clock.clone();
        TargetServices::new(TargetParts {
            db,
            clock,
            sealer: Ok(Sealer::new(Key32::new(self.sealer_key))),
            host: self.host.clone(),
            parts: Arc::new(self.parts.clone()),
            restore: Arc::clone(&self.pipeline),
            discard: Arc::new(discard.clone()),
            reexec: Arc::new(self.restarts.clone()),
        })
    }

    /// The target process restarts: a new `TargetServices` over the same database and store,
    /// with nothing in memory.
    fn restart_target(&self) {
        self.wire.replace(router(Self::services(
            &self.test,
            &self.host,
            &self.parts,
            &self.pipeline,
            &self.restarts,
            &self.empties,
            &self.clock,
            self.sealer_key,
        )));
    }

    fn params(&self) -> HelloParams {
        HelloParams {
            source_origin: "https://old.example".into(),
            source_release: "1.0.0".into(),
            migrations_max: BTreeMap::from([("tasks".to_owned(), 9), ("identity".to_owned(), 20)]),
            bucket_prefix: "workplace".into(),
        }
    }

    async fn connect(&self) -> Connected {
        connect(&self.wire, CODE, &self.params()).await.unwrap()
    }

    fn client(&self, connected: &Connected, seq: &MemorySeqStore) -> ProtocolClient {
        ProtocolClient::new(
            Arc::new(self.wire.clone()),
            connected.receive_id,
            connected.keys.clone(),
            Arc::new(seq.clone()),
        )
        .with_retry(Retry {
            attempts: 3,
            backoff: Duration::from_millis(1),
        })
    }

    async fn mode(&self) -> String {
        sqlx::query_scalar("SELECT mode FROM relocation.instance")
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    async fn receive_value<T>(&self, column: &str) -> T
    where
        T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT {column} FROM relocation.receive"
        )))
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }
}

fn json<T: serde::Serialize>(value: &T) -> Bytes {
    Bytes::from(serde_json::to_vec(value).unwrap())
}

fn bundle_id() -> String {
    "0193f1c2-0000-7000-8000-0000000000b1".to_owned()
}

async fn begin(client: &ProtocolClient, connected: &Connected, parts: u32) -> Reply {
    let dk = Key32::new([9; 32]);
    let wrapped = wrap_dk(&connected.keys.k_wrap, &bundle_id(), &dk).unwrap();
    client
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), "/bundles"),
            json(&BeginBundleRequestV1 {
                bundle_id: bundle_id(),
                part_count: parts,
                wrapped_dk: b64_encode(&wrapped),
            }),
            &[],
        )
        .await
        .unwrap()
}

async fn put(client: &ProtocolClient, connected: &Connected, index: u32, bytes: &[u8]) -> Reply {
    client
        .write(
            "PUT",
            &part_path(&connected.receive_id.to_string(), &bundle_id(), index),
            Bytes::copy_from_slice(bytes),
            &[],
        )
        .await
        .unwrap()
}

async fn finish(client: &ProtocolClient, connected: &Connected, parts: u32) -> Reply {
    client
        .write(
            "POST",
            &receive_path(
                &connected.receive_id.to_string(),
                &format!("/bundles/{}:finish", bundle_id()),
            ),
            json(&FinishBundleRequestV1 { part_count: parts }),
            &[],
        )
        .await
        .unwrap()
}

async fn status(client: &ProtocolClient, connected: &Connected) -> ReceiveStatusV1 {
    client
        .read(&receive_path(&connected.receive_id.to_string(), ""))
        .await
        .unwrap()
        .json()
        .unwrap()
}

/// What the restore pipeline does when it finishes: `restoring → verifying → ready`.
async fn make_ready(w: &World, connected: &Connected) -> String {
    let manifest = sha256(b"manifest");
    let ready = connected.keys.ready_mac(&bundle_id(), &manifest);
    let clock: Arc<dyn Clock> = w.clock.clone();
    wrapt_relocation::target::advance(
        w.test.db(),
        &clock,
        connected.receive_id,
        wrapt_relocation::state::ReceiveEvent::Restored,
    )
    .await
    .unwrap();
    mark_ready(w.test.db(), &clock, connected.receive_id, &manifest, &ready)
        .await
        .unwrap();
    hex_encode(&ready)
}

async fn commit(client: &ProtocolClient, connected: &Connected, ready_mac: &str) -> Reply {
    client
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), ":commit"),
            json(&CommitRequestV1 {
                bundle_id: bundle_id(),
                ready_mac: ready_mac.to_owned(),
            }),
            &[],
        )
        .await
        .unwrap()
}

// ---- the handshake ----

#[tokio::test]
async fn hello_states_the_runner_direction_and_an_older_answer_counts_as_none() {
    let w = World::new().await;
    // A target that does not say: the field is absent and the answer still verifies.
    let connected = w.connect().await;
    assert_eq!(connected.facts.runner_links, None);

    let w = World::new().await;
    w.host.state.lock().unwrap().links = Some(RunnerLinksV1 {
        direction: "runner_dials".to_owned(),
        address: Some("https://wrapt.example".to_owned()),
    });
    let connected = w.connect().await;
    let links = connected.facts.runner_links.expect("the target said");
    assert!(links.runners_dial());
    assert_eq!(links.address.as_deref(), Some("https://wrapt.example"));
}

#[tokio::test]
async fn hello_states_the_computer_to_a_source_that_asks() {
    let w = World::new().await;
    let mac = ComputerV1 {
        platform: "aarch64-apple-darwin".to_owned(),
        protocol: 0,
        plugins: Some(DiskV1 { id: 1, free: 5 }),
        files: Some(DiskV1 { id: 1, free: 5 }),
        database: Some(DiskV1 { id: 2, free: 7 }),
    };
    w.host.state.lock().unwrap().computer = Some(mac.clone());
    let asks = [FEATURE_COMPUTER];
    let connected = connect_with_features(&w.wire, CODE, &w.params(), &asks)
        .await
        .unwrap();
    assert_eq!(connected.facts.computer.as_ref(), Some(&mac));

    // An earlier source gets the answer that it can verify.
    let w = World::new().await;
    w.host.state.lock().unwrap().computer = Some(mac);
    assert_eq!(w.connect().await.facts.computer, None);
}

#[tokio::test]
async fn a_valid_hello_and_claim_fence_the_target_and_ask_for_a_restart() {
    let w = World::new().await;
    let connected = w.connect().await;
    assert_eq!(connected.target_origin, TARGET);
    assert_eq!(connected.target_release, "2.0.0");
    assert_eq!(connected.facts.file_providers[0].slug, "google");
    assert!(connected.facts.sign_in.password);
    assert_eq!(w.mode().await, "receiving");
    assert_eq!(w.receive_value::<String>("state").await, "claimed");
    assert_eq!(
        w.receive_value::<String>("source_origin").await,
        "https://old.example"
    );
    assert_eq!(
        w.restarts.0.lock().unwrap().as_slice(),
        [ReexecReason::Claimed]
    );
    assert_eq!(w.host.state.lock().unwrap().consumed, vec![w.host.token.id]);
    assert!(
        w.host
            .state
            .lock()
            .unwrap()
            .audits
            .contains(&"move.claimed".to_owned())
    );
    // The session keys are sealed at rest: nothing in the row is the key.
    let sealed: Vec<u8> = w.receive_value("session_keys_sealed").await;
    assert!(
        !sealed
            .windows(32)
            .any(|win| win == connected.keys.k_auth_s.expose())
    );
}

// ---- what the published hash alone allows (2026-12-14, plan T1) ----

/// Length-prefixed fields, as the protocol frames what it MACs, signs and seals.
fn framed(parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for p in parts {
        out.extend_from_slice(&(p.len() as u64).to_be_bytes());
        out.extend_from_slice(p);
    }
    out
}

/// A move key's seed, its public key and the hash a server Move creates is armed with:
/// `SHA-256(0xFF ‖ "wrapt-move.v1/move-key" ‖ public key)`.
fn move_key(seed: [u8; 32]) -> (ring::signature::Ed25519KeyPair, [u8; 32], [u8; 32]) {
    use ring::signature::KeyPair as _;
    let pair = ring::signature::Ed25519KeyPair::from_seed_unchecked(&seed).unwrap();
    let public: [u8; 32] = pair.public_key().as_ref().try_into().unwrap();
    let mut preimage = vec![0xFF];
    preimage.extend_from_slice(b"wrapt-move.v1/move-key");
    preimage.extend_from_slice(&public);
    (pair, public, sha256(&preimage))
}

/// The text a source keeps for a move key.
fn move_key_text(seed: [u8; 32]) -> String {
    format!("wmovekey_{}", b64_encode(&seed))
}

/// A proof sealed for the target under the session's `k_wrap`, bound to the transcript.
fn sealed_proof(k_wrap: &Key32, transcript: &[u8; 32], plaintext: &[u8]) -> String {
    let aad = framed(&[b"wrapt-move.v1/claim-proof", transcript]);
    b64_encode(&wrapt_relocation::crypto::seal_to_peer(k_wrap, &aad, plaintext).unwrap())
}

/// A kind 2 proof: the public key and a signature of the transcript.
fn key_proof(pair: &ring::signature::Ed25519KeyPair, signed: &[u8; 32]) -> Vec<u8> {
    use ring::signature::KeyPair as _;
    let sig = pair.sign(&framed(&[b"wrapt-move.v1/claim-proof-sig", signed]));
    let mut out = vec![2u8];
    out.extend_from_slice(pair.public_key().as_ref());
    out.extend_from_slice(sig.as_ref());
    out
}

/// What a holder of the target's token hash alone can do: K is the hash, so it says `hello`
/// (announcing every feature), checks the target's MAC, derives the session keys and sends a
/// `claim` with a valid `mac_s` and whatever proof `proof` makes up from the session's `k_wrap`
/// and transcript. Returns the claim's status and error code.
async fn claim_with_the_hash_only(
    w: &World,
    proof: impl FnOnce(&Key32, &[u8; 32]) -> Option<String>,
) -> (u16, String) {
    use wrapt_relocation::crypto::{Ephemeral, hex_decode, random_bytes};
    use wrapt_relocation_api::protocol::{HelloRequestV1, HelloResponseV1};
    let k = SetupKey::from_hash(w.host.token.hash);
    let eph = Ephemeral::generate().unwrap();
    let params = w.params();
    let hello = serde_json::to_vec(&HelloRequestV1 {
        proto: wrapt_relocation_api::PROTOCOL.to_owned(),
        code_id: k.code_id(),
        source_nonce: b64_encode(&random_bytes::<16>().unwrap()),
        source_eph_pub: b64_encode(&eph.public()),
        source_origin: params.source_origin,
        source_release: params.source_release,
        migrations_max: params.migrations_max,
        bucket_prefix: params.bucket_prefix,
        features: vec!["runner_links".to_owned(), "source_proof".to_owned()],
    })
    .unwrap();
    let response = w
        .wire
        .send(WireRequest {
            method: "POST".into(),
            path: wrapt_relocation::wire::hello_path(),
            headers: vec![],
            body: Bytes::from(hello.clone()),
        })
        .await
        .unwrap();
    assert_eq!(response.status, 200, "the hash alone is enough for hello");
    let answer: HelloResponseV1 = serde_json::from_slice(&response.body).unwrap();
    let transcript = wrapt_relocation::wire::hello_transcript_hash(&hello, &answer).unwrap();
    // The hash even authenticates the target's answer.
    k.verify_hello_mac(&transcript, &hex_decode(&answer.mac_t).unwrap())
        .unwrap();
    let keys = eph
        .establish(
            &wrapt_relocation::crypto::b64_decode(&answer.target_eph_pub).unwrap(),
            &k,
            &transcript,
        )
        .unwrap();
    let mut claim = serde_json::json!({
        "receive_id": answer.receive_id,
        "mac_s": hex_encode(&keys.claim_mac_s(&transcript)),
    });
    if let Some(proof) = proof(&keys.k_wrap, &transcript) {
        claim["proof"] = proof.into();
    }
    let response = w
        .wire
        .send(WireRequest {
            method: "POST".into(),
            path: wrapt_relocation::wire::claim_path(),
            headers: vec![],
            body: Bytes::from(serde_json::to_vec(&claim).unwrap()),
        })
        .await
        .unwrap();
    let error = serde_json::from_slice::<serde_json::Value>(&response.body)
        .ok()
        .and_then(|v| v["error"].as_str().map(str::to_owned))
        .unwrap_or_default();
    (response.status, error)
}

/// The target is as it was: not fenced, no receive, the setup token not burned, no restart.
async fn assert_untouched(w: &World) {
    assert_eq!(w.mode().await, "normal");
    let receives: i64 = sqlx::query_scalar("SELECT count(*) FROM relocation.receive")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(receives, 0);
    assert!(w.host.state.lock().unwrap().consumed.is_empty());
    assert!(w.restarts.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_holder_of_a_copied_codes_hash_alone_cannot_claim_the_target() {
    let w = World::new().await;
    // No proof at all.
    assert_eq!(
        claim_with_the_hash_only(&w, |_, _| None).await,
        (403, "bad_proof".to_owned())
    );
    assert_untouched(&w).await;
    // A code that is not the one the hash is of.
    assert_eq!(
        claim_with_the_hash_only(&w, |k_wrap, t| {
            let mut plain = vec![1u8];
            plain.extend_from_slice(b"wsetup_a-guess");
            Some(sealed_proof(k_wrap, t, &plain))
        })
        .await,
        (403, "bad_proof".to_owned())
    );
    assert_untouched(&w).await;
    // The source that holds the code still connects.
    connect(&w.wire, CODE, &w.params()).await.unwrap();
    assert_eq!(w.mode().await, "receiving");
}

#[tokio::test]
async fn a_holder_of_a_move_keys_published_hash_alone_cannot_claim_the_server_move_created() {
    let seed = [0x42; 32];
    let (pair, public, hash) = move_key(seed);
    let w = World::with_token_hash(hash).await;
    // No proof at all.
    assert_eq!(
        claim_with_the_hash_only(&w, |_, _| None).await,
        (403, "bad_proof".to_owned())
    );
    // The hash's own preimage shown as a code: it is not text, so it is not a code.
    assert_eq!(
        claim_with_the_hash_only(&w, |k_wrap, t| {
            let mut plain = vec![1u8, 0xFF];
            plain.extend_from_slice(b"wrapt-move.v1/move-key");
            plain.extend_from_slice(&public);
            Some(sealed_proof(k_wrap, t, &plain))
        })
        .await,
        (403, "bad_proof".to_owned())
    );
    // The attacker's own key, correctly signed: not the key the hash is of.
    let (own, _, _) = move_key([0x07; 32]);
    assert_eq!(
        claim_with_the_hash_only(&w, |k_wrap, t| Some(sealed_proof(
            k_wrap,
            t,
            &key_proof(&own, t)
        )))
        .await,
        (403, "bad_proof".to_owned())
    );
    // The right key's signature of another session's transcript (a replayed proof).
    assert_eq!(
        claim_with_the_hash_only(&w, |k_wrap, t| Some(sealed_proof(
            k_wrap,
            t,
            &key_proof(&pair, &[0x55; 32])
        )))
        .await,
        (403, "bad_proof".to_owned())
    );
    assert_untouched(&w).await;
    // The source that holds the key still connects.
    connect(&w.wire, &move_key_text(seed), &w.params())
        .await
        .unwrap();
    assert_eq!(w.mode().await, "receiving");
}

/// A hello as a source before the proof sends it: no `source_proof` feature.
async fn hello_without_the_proof_feature(w: &World, code: &str) -> (u16, String) {
    use wrapt_relocation::crypto::{Ephemeral, random_bytes};
    use wrapt_relocation_api::protocol::HelloRequestV1;
    let params = w.params();
    let hello = serde_json::to_vec(&HelloRequestV1 {
        proto: wrapt_relocation_api::PROTOCOL.to_owned(),
        code_id: SetupKey::from_token(code).code_id(),
        source_nonce: b64_encode(&random_bytes::<16>().unwrap()),
        source_eph_pub: b64_encode(&Ephemeral::generate().unwrap().public()),
        source_origin: params.source_origin,
        source_release: params.source_release,
        migrations_max: params.migrations_max,
        bucket_prefix: params.bucket_prefix,
        features: vec!["runner_links".to_owned()],
    })
    .unwrap();
    let response = w
        .wire
        .send(WireRequest {
            method: "POST".into(),
            path: wrapt_relocation::wire::hello_path(),
            headers: vec![],
            body: Bytes::from(hello),
        })
        .await
        .unwrap();
    let error = serde_json::from_slice::<serde_json::Value>(&response.body).unwrap()["error"]
        .as_str()
        .unwrap()
        .to_owned();
    (response.status, error)
}

#[tokio::test]
async fn a_source_that_does_not_announce_the_proof_is_refused_whatever_its_code() {
    let w = World::new().await;
    let known = hello_without_the_proof_feature(&w, CODE).await;
    let unknown = hello_without_the_proof_feature(&w, "wsetup_not-a-code-it-knows").await;
    assert_eq!(known, (409, "source_older".to_owned()));
    assert_eq!(
        known, unknown,
        "the answer says nothing about which codes exist"
    );
    assert_untouched(&w).await;
    // A current source, even one that asks for no other feature, announces it.
    wrapt_relocation::client::connect_with_features(&w.wire, CODE, &w.params(), &[])
        .await
        .unwrap();
    assert_eq!(w.mode().await, "receiving");
}

/// A target as releases before the proof answer (plan T6): built from the protocol's
/// primitives, it ignores features it does not know and the claim's `proof`, and checks only
/// what it checked then.
struct EarlierTarget {
    hash: [u8; 32],
    pending: Mutex<Option<(String, wrapt_relocation::crypto::SessionKeys, [u8; 32])>>,
}

#[async_trait]
impl Transport for EarlierTarget {
    async fn send(&self, request: WireRequest) -> Result<WireResponse, ClientError> {
        use wrapt_relocation::crypto::{Ephemeral, b64_decode, hex_decode, random_bytes};
        use wrapt_relocation_api::protocol::{ClaimResponseV1, HelloRequestV1, HelloResponseV1};
        #[derive(serde::Deserialize)]
        struct EarlierClaim {
            receive_id: String,
            mac_s: String,
        }
        let key = SetupKey::from_hash(self.hash);
        let ok = |body: Vec<u8>| WireResponse {
            status: 200,
            headers: vec![],
            body: Bytes::from(body),
        };
        if request.path == wrapt_relocation::wire::hello_path() {
            let hello: HelloRequestV1 = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(hello.code_id, key.code_id());
            let eph = Ephemeral::generate().unwrap();
            let mut answer = HelloResponseV1 {
                receive_id: Uuid::now_v7().to_string(),
                target_nonce: b64_encode(&random_bytes::<16>().unwrap()),
                target_eph_pub: b64_encode(&eph.public()),
                target_origin: TARGET.to_owned(),
                target_release: "0.9.0".to_owned(),
                file_providers: vec![],
                sign_in: SignInSettingsV1 {
                    password: true,
                    passkey: false,
                    magic_link: false,
                },
                fresh: true,
                runner_links: None,
                computer: None,
                target_key: None,
                mac_t: String::new(),
            };
            let transcript =
                wrapt_relocation::wire::hello_transcript_hash(&request.body, &answer).unwrap();
            let keys = eph
                .establish(
                    &b64_decode(&hello.source_eph_pub).unwrap(),
                    &key,
                    &transcript,
                )
                .unwrap();
            answer.mac_t = hex_encode(&key.hello_mac(&transcript));
            *self.pending.lock().unwrap() = Some((answer.receive_id.clone(), keys, transcript));
            return Ok(ok(serde_json::to_vec(&answer).unwrap()));
        }
        // The claim: the fields it knew, `mac_s` checked, nothing else.
        let claim: EarlierClaim = serde_json::from_slice(&request.body).unwrap();
        let (receive_id, keys, transcript) = self.pending.lock().unwrap().take().unwrap();
        assert_eq!(claim.receive_id, receive_id);
        keys.verify_claim_mac_s(&transcript, &hex_decode(&claim.mac_s).unwrap())
            .expect("the claim MAC agrees");
        let body = serde_json::to_vec(&ClaimResponseV1 {
            mac_t: hex_encode(&keys.claim_mac_t(&transcript)),
        })
        .unwrap();
        Ok(ok(body))
    }
}

#[tokio::test]
async fn a_current_source_still_connects_to_an_earlier_target_with_either_kind_of_code() {
    let params = HelloParams {
        source_origin: "https://old.example".into(),
        source_release: "1.0.0".into(),
        migrations_max: BTreeMap::new(),
        bucket_prefix: "workplace".into(),
    };
    let key = move_key_text([0x42; 32]);
    for (code, hash) in [
        (CODE.to_owned(), sha256(CODE.as_bytes())),
        (key.clone(), move_key([0x42; 32]).2),
    ] {
        let earlier = EarlierTarget {
            hash,
            pending: Mutex::new(None),
        };
        let connected = connect(&earlier, &code, &params)
            .await
            .expect("the transcript and the MACs agree");
        assert_eq!(connected.target_release, "0.9.0");
    }
}

#[tokio::test]
async fn hello_refuses_a_target_that_is_not_fresh() {
    let w = World::new().await;
    w.host.state.lock().unwrap().fresh = Some("an administrator exists".into());
    let err = connect(&w.wire, CODE, &w.params()).await.unwrap_err();
    assert!(
        matches!(&err, ClientError::Refused { error, .. } if error == "target_not_fresh"),
        "{err}"
    );
    assert_eq!(w.mode().await, "normal");
}

#[tokio::test]
async fn a_claim_whose_setup_code_went_stale_after_hello_is_refused_and_records_nothing() {
    let w = World::new().await;
    w.host.state.lock().unwrap().token_stale = true;
    let err = connect(&w.wire, CODE, &w.params()).await.unwrap_err();
    assert!(
        matches!(&err, ClientError::Refused { error, .. } if error == "target_not_fresh"),
        "{err}"
    );
    assert_eq!(w.mode().await, "normal");
    let receives: i64 = sqlx::query_scalar("SELECT count(*) FROM relocation.receive")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(receives, 0);
    assert!(w.restarts.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn hello_refuses_a_target_that_already_holds_a_receive() {
    let w = World::new().await;
    w.connect().await;
    let err = connect(&w.wire, CODE, &w.params()).await.unwrap_err();
    assert!(
        matches!(&err, ClientError::Refused { error, .. } if error == "target_not_fresh"),
        "{err}"
    );
}

#[tokio::test]
async fn an_unknown_code_gets_one_uniform_answer() {
    let w = World::new().await;
    let mut answers = Vec::new();
    for code in ["wsetup_wrong-one", "wsetup_wrong-two-longer-than-the-first"] {
        let err = connect(&w.wire, code, &w.params()).await.unwrap_err();
        match err {
            ClientError::Refused {
                status,
                error,
                detail,
            } => answers.push((status, error, detail)),
            other => panic!("{other}"),
        }
    }
    assert_eq!(answers[0], answers[1]);
    assert_eq!(answers[0].1, "unknown_code");
    // Nothing about the real code, the version or the prefix leaks into it.
    let text = format!("{:?}", answers[0]);
    assert!(
        !text.contains("workplace") && !text.contains("older"),
        "{text}"
    );
    assert_eq!(w.mode().await, "normal");
}

#[tokio::test]
async fn hello_refuses_an_older_target_and_a_different_bucket_prefix() {
    let w = World::new().await;
    let mut params = w.params();
    params.migrations_max.insert("tasks".into(), 11);
    let err = connect(&w.wire, CODE, &params).await.unwrap_err();
    assert!(
        matches!(&err, ClientError::Refused { error, .. } if error == "target_older"),
        "{err}"
    );
    let mut params = w.params();
    params.migrations_max.insert("brand_new_schema".into(), 1);
    let err = connect(&w.wire, CODE, &params).await.unwrap_err();
    assert!(
        matches!(&err, ClientError::Refused { error, .. } if error == "target_older"),
        "{err}"
    );
    let mut params = w.params();
    params.bucket_prefix = "acme".into();
    let err = connect(&w.wire, CODE, &params).await.unwrap_err();
    match err {
        ClientError::Refused { error, detail, .. } => {
            assert_eq!(error, "bucket_prefix_mismatch");
            assert!(detail.unwrap().contains("files.bucket_prefix"));
        }
        other => panic!("{other}"),
    }
    assert_eq!(w.mode().await, "normal");
}

/// A target that does not hold the code cannot answer a hello: the source stops before it
/// believes anything the answer says.
#[tokio::test]
async fn a_server_that_does_not_hold_the_code_is_not_believed() {
    struct Impostor(Wire);
    #[async_trait]
    impl Transport for Impostor {
        async fn send(&self, request: WireRequest) -> Result<WireResponse, ClientError> {
            let mut response = self.0.send(request).await?;
            // The same answer with another origin: its MAC no longer verifies.
            let mut value: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
            if value.get("target_origin").is_some() {
                value["target_origin"] = "https://evil.example".into();
                response.body = Bytes::from(serde_json::to_vec(&value).unwrap());
            }
            Ok(response)
        }
    }
    let w = World::new().await;
    let err = connect(&Impostor(w.wire.clone()), CODE, &w.params())
        .await
        .unwrap_err();
    assert!(matches!(err, ClientError::NotTheTarget), "{err}");
}

#[tokio::test]
async fn a_claim_whose_answer_was_lost_is_answered_again_also_after_a_restart() {
    let w = World::new().await;
    let connected = w.connect().await;
    w.restart_target();
    // The same claim again, as a source that never got the answer would send it. It needs no
    // proof: only the party that ran this handshake holds its keys, and it proved the code when
    // the receive was recorded (also how a claim made before an update is answered).
    let claim = serde_json::to_vec(&wrapt_relocation_api::protocol::ClaimRequestV1 {
        receive_id: connected.receive_id.to_string(),
        mac_s: hex_encode(&connected.keys.claim_mac_s(&connected.transcript)),
        proof: None,
    })
    .unwrap();
    let response = w
        .wire
        .send(WireRequest {
            method: "POST".into(),
            path: wrapt_relocation::wire::claim_path(),
            headers: vec![],
            body: Bytes::from(claim),
        })
        .await
        .unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(w.mode().await, "receiving");
}

#[tokio::test]
async fn status_is_public_and_shows_the_phase_only() {
    let w = World::new().await;
    let raw = |wire: Wire| async move {
        let r = wire
            .send(WireRequest {
                method: "GET".into(),
                path: wrapt_relocation::wire::status_path(),
                headers: vec![],
                body: Bytes::new(),
            })
            .await
            .unwrap();
        String::from_utf8(r.body.to_vec()).unwrap()
    };
    assert_eq!(raw(w.wire.clone()).await, r#"{"state":null}"#);
    w.connect().await;
    assert_eq!(raw(w.wire.clone()).await, r#"{"state":"claimed"}"#);
}

// ---- exactly-once writes ----

#[tokio::test]
async fn a_bundle_arrives_part_by_part_and_finish_starts_the_restore_once() {
    let w = World::new().await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    let began: BeginBundleResponseV1 = begin(&client, &connected, 2).await.json().unwrap();
    assert!(began.have.is_empty());
    let part: PartResponseV1 = put(&client, &connected, 0, b"part zero")
        .await
        .json()
        .unwrap();
    assert_eq!(part.parts_received, 1);
    // A part that is still missing keeps `finish` from starting anything.
    let early = finish(&client, &connected, 2).await;
    assert_eq!(early.status, 409);
    assert_eq!(early.error_code().as_deref(), Some("parts_missing"));
    put(&client, &connected, 1, b"part one").await;
    // The same part again with the same bytes is fine; different bytes are refused.
    let again = put(&client, &connected, 1, b"part one").await;
    assert!(again.is_ok());
    let clash = put(&client, &connected, 1, b"other").await;
    assert_eq!(clash.error_code().as_deref(), Some("part_conflict"));
    let done = finish(&client, &connected, 2).await;
    assert_eq!(
        done.json::<StateResponseV1>().unwrap().state.as_str(),
        "restoring"
    );
    for _ in 0..100 {
        if !w.restore.calls().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let calls = w.restore.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].bundle_id, bundle_id());
    assert_eq!(calls[0].part_count, 2);
    assert!(calls[0].dk.ct_eq(&Key32::new([9; 32])));
    assert_eq!(w.receive_value::<String>("state").await, "restoring");
    // Staged unchanged under the documented key.
    assert_eq!(
        w.parts
            .get(&format!(
                "receives/{}/bundles/{}/0",
                connected.receive_id,
                bundle_id()
            ))
            .await
            .unwrap()
            .unwrap()
            .as_ref(),
        b"part zero"
    );
    let st = status(&client, &connected).await;
    assert_eq!(st.state.as_str(), "restoring");
    assert_eq!(st.parts_received, 2);
}

#[tokio::test]
async fn a_lost_request_is_sent_again_and_applied_once() {
    let w = World::new().await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    begin(&client, &connected, 1).await;
    w.wire.inject(Fault::DropRequest);
    let part = put(&client, &connected, 0, b"zero").await;
    assert!(part.is_ok());
    assert_eq!(seq.get().acked, 2);
    assert_eq!(w.receive_value::<i64>("last_write_seq").await, 2);
}

#[tokio::test]
async fn a_lost_answer_returns_the_recorded_answer_and_does_not_apply_twice() {
    let w = World::new().await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    begin(&client, &connected, 1).await;
    put(&client, &connected, 0, b"zero").await;
    let before = w.wire.delivered.load(Ordering::SeqCst);
    w.wire.inject(Fault::DropResponse);
    let done = finish(&client, &connected, 1).await;
    // Delivered twice, applied once: one restore, one recorded answer.
    assert_eq!(w.wire.delivered.load(Ordering::SeqCst) - before, 2);
    assert_eq!(
        done.json::<StateResponseV1>().unwrap().state.as_str(),
        "restoring"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(w.restore.calls().len(), 1);
    assert_eq!(w.receive_value::<i64>("last_write_seq").await, 3);
}

#[tokio::test]
async fn a_lost_answer_across_a_restart_of_the_target_is_still_answered_from_the_database() {
    let w = World::new().await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    begin(&client, &connected, 1).await;
    // The write is applied, the answer is lost and the target restarts before the retry.
    let dk_path = part_path(&connected.receive_id.to_string(), &bundle_id(), 0);
    w.wire.inject(Fault::DropResponse);
    let client_one_try = client.with_retry(Retry {
        attempts: 1,
        backoff: Duration::from_millis(1),
    });
    let lost = client_one_try
        .write("PUT", &dk_path, Bytes::from_static(b"zero"), &[])
        .await;
    assert!(matches!(lost, Err(ClientError::Transport(_))));
    assert_eq!(seq.get().pending.unwrap().0, 2);
    w.restart_target();
    // The source restarts too: it rebuilds the identical request from its own state and the
    // persisted pending write.
    let resumed = w.client(&connected, &seq);
    let reply = resumed
        .write("PUT", &dk_path, Bytes::from_static(b"zero"), &[])
        .await
        .unwrap();
    assert!(reply.is_ok());
    assert_eq!(seq.get().acked, 2);
    assert_eq!(w.receive_value::<i64>("last_write_seq").await, 2);
    assert_eq!(w.receive_value::<i32>("parts_received").await, 1);
}

#[tokio::test]
async fn a_duplicate_is_answered_with_the_same_answer() {
    let w = World::new().await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    let dk = Key32::new([9; 32]);
    let wrapped = wrap_dk(&connected.keys.k_wrap, &bundle_id(), &dk).unwrap();
    let body = json(&BeginBundleRequestV1 {
        bundle_id: bundle_id(),
        part_count: 1,
        wrapped_dk: b64_encode(&wrapped),
    });
    let path = receive_path(&connected.receive_id.to_string(), "/bundles");
    let first = client
        .write("POST", &path, body.clone(), &[])
        .await
        .unwrap();
    // Reset the source's bookkeeping to before the write: the same number, the same request.
    let seq_again = MemorySeqStore::default();
    let again = w.client(&connected, &seq_again);
    let second = again.write("POST", &path, body, &[]).await.unwrap();
    assert_eq!(first.status, second.status);
    assert_eq!(first.body, second.body);
    assert_eq!(w.receive_value::<i64>("last_write_seq").await, 1);
}

#[tokio::test]
async fn a_gap_and_another_request_with_a_used_number_are_sequence_conflicts_with_the_last_write() {
    let w = World::new().await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    begin(&client, &connected, 1).await;
    // A gap: the source believes it is at 4.
    let ahead = MemorySeqStore::default();
    ahead.ack(4).await.unwrap();
    let gapped = w.client(&connected, &ahead);
    let err = gapped
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), ":abort"),
            Bytes::new(),
            &[],
        )
        .await
        .unwrap_err();
    match err {
        ClientError::Conflict { last, .. } => assert_eq!(last, 1),
        other => panic!("{other}"),
    }
    // Another request with a used number (a replayed or forged one) is refused too.
    let behind = MemorySeqStore::default();
    let stale = w.client(&connected, &behind);
    let err = stale
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), ":abort"),
            Bytes::new(),
            &[],
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, ClientError::Conflict { last: 1, .. }),
        "{err}"
    );
    // Nothing was applied: the receive is still receiving.
    assert_eq!(w.receive_value::<String>("state").await, "receiving");
    // A conflict that shows the source's own pending write took effect is reconciled.
    let adopt = MemorySeqStore::default();
    let c = w.client(&connected, &adopt);
    c.adopt_last(1).await.unwrap();
    assert_eq!(adopt.get().acked, 1);
}

#[tokio::test]
async fn the_sequence_rules_hold_across_a_restart_of_the_target() {
    let w = World::new().await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    begin(&client, &connected, 1).await;
    w.restart_target();
    // The next write continues the sequence; a duplicate of the last one is answered.
    put(&client, &connected, 0, b"zero").await;
    w.restart_target();
    let seq_again = MemorySeqStore::default();
    seq_again.ack(1).await.unwrap();
    let c = w.client(&connected, &seq_again);
    let replay = put(&c, &connected, 0, b"zero").await;
    assert!(replay.is_ok());
    assert_eq!(w.receive_value::<i64>("last_write_seq").await, 2);
    // A gap after a restart is a conflict, not a guess.
    let ahead = MemorySeqStore::default();
    ahead.ack(7).await.unwrap();
    let err = w
        .client(&connected, &ahead)
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), ":abort"),
            Bytes::new(),
            &[],
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, ClientError::Conflict { last: 2, .. }),
        "{err}"
    );
}

#[tokio::test]
async fn a_pending_write_that_is_another_request_is_not_sent() {
    let w = World::new().await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    seq.set_pending(1, [7; 32]).await.unwrap();
    let client = w.client(&connected, &seq);
    let err = client
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), ":abort"),
            Bytes::new(),
            &[],
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, ClientError::PendingMismatch { pending: 1 }),
        "{err}"
    );
    assert_eq!(w.receive_value::<i64>("last_write_seq").await, 0);
}

// ---- authentication ----

#[tokio::test]
async fn a_request_with_a_bad_mac_is_refused_and_a_replayed_read_is_not_fresh() {
    let w = World::new().await;
    let connected = w.connect().await;
    let path = receive_path(&connected.receive_id.to_string(), ":discard");
    let forged = w
        .wire
        .send(WireRequest {
            method: "POST".into(),
            path,
            headers: vec![
                (
                    "x-wrapt-move-receive".into(),
                    connected.receive_id.to_string(),
                ),
                ("x-wrapt-move-seq".into(), "1".into()),
                ("x-wrapt-move-mac".into(), hex_encode(&[0u8; 32])),
            ],
            body: json(&DiscardRequestV1 {
                then: DiscardThen::Release,
            }),
        })
        .await
        .unwrap();
    assert_eq!(forged.status, 403);
    assert_eq!(w.mode().await, "receiving");
    // A read answer is bound to its nonce: replaying a recorded answer for another nonce fails.
    struct Replay {
        wire: Wire,
        recorded: Mutex<Option<WireResponse>>,
    }
    #[async_trait]
    impl Transport for Replay {
        async fn send(&self, request: WireRequest) -> Result<WireResponse, ClientError> {
            let old = self.recorded.lock().unwrap().clone();
            if let Some(old) = old {
                return Ok(old);
            }
            let fresh = self.wire.send(request).await?;
            *self.recorded.lock().unwrap() = Some(fresh.clone());
            Ok(fresh)
        }
    }
    let replay = Arc::new(Replay {
        wire: w.wire.clone(),
        recorded: Mutex::new(None),
    });
    let client = ProtocolClient::new(
        replay,
        connected.receive_id,
        connected.keys.clone(),
        Arc::new(MemorySeqStore::default()),
    );
    let path = receive_path(&connected.receive_id.to_string(), "");
    assert!(client.read(&path).await.is_ok());
    assert!(matches!(
        client.read(&path).await,
        Err(ClientError::BadAnswerMac)
    ));
}

// ---- commit, discard, abort ----

#[tokio::test]
async fn commit_with_a_wrong_ready_mac_is_refused_and_one_before_ready_is_not_ready() {
    let w = World::new().await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    begin(&client, &connected, 1).await;
    let early = commit(&client, &connected, &hex_encode(&[1u8; 32])).await;
    assert_eq!(early.error_code().as_deref(), Some("not_ready"));
    put(&client, &connected, 0, b"zero").await;
    finish(&client, &connected, 1).await;
    make_ready(&w, &connected).await;
    let wrong = commit(&client, &connected, &hex_encode(&[1u8; 32])).await;
    assert_eq!(wrong.status, 403);
    assert_eq!(wrong.error_code().as_deref(), Some("bad_ready_mac"));
    assert_eq!(w.mode().await, "receiving");
    assert_eq!(w.receive_value::<String>("state").await, "ready");
}

#[tokio::test]
async fn commit_unfences_and_a_retry_answers_committed_also_after_a_restart() {
    let w = World::new().await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    begin(&client, &connected, 1).await;
    put(&client, &connected, 0, b"zero").await;
    finish(&client, &connected, 1).await;
    let ready = make_ready(&w, &connected).await;
    let ready_status = status(&client, &connected).await;
    assert_eq!(ready_status.ready_mac.as_deref(), Some(ready.as_str()));
    // The commit is applied and its answer is lost.
    w.wire.inject(Fault::DropResponse);
    let one_try = w.client(&connected, &seq).with_retry(Retry {
        attempts: 1,
        backoff: Duration::from_millis(1),
    });
    let path = receive_path(&connected.receive_id.to_string(), ":commit");
    let body = json(&CommitRequestV1 {
        bundle_id: bundle_id(),
        ready_mac: ready.clone(),
    });
    assert!(
        one_try
            .write("POST", &path, body.clone(), &[])
            .await
            .is_err()
    );
    assert_eq!(w.mode().await, "normal");
    assert_eq!(w.receive_value::<String>("state").await, "committed");
    assert!(
        w.restarts
            .0
            .lock()
            .unwrap()
            .contains(&ReexecReason::Committed)
    );
    assert!(
        w.parts.0.lock().unwrap().is_empty(),
        "staged parts are deleted at commit"
    );
    let imported: bool = sqlx::query_scalar("SELECT imported_keys_active FROM relocation.instance")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert!(!imported, "no key was imported in this test");
    // The target restarts into the normal server; the retry still gets its MAC'd answer.
    w.restart_target();
    let retry = w.client(&connected, &seq);
    let reply = retry.write("POST", &path, body, &[]).await.unwrap();
    assert_eq!(
        reply.json::<StateResponseV1>().unwrap().state.as_str(),
        "committed"
    );
    // Any other write is refused as `committed` without touching the recorded answer.
    let other = MemorySeqStore::default();
    other.ack(seq.get().acked).await.unwrap();
    let late = w
        .client(&connected, &other)
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), ":abort"),
            Bytes::new(),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(late.error_code().as_deref(), Some("committed"));
    let again = retry
        .write(
            "POST",
            &path,
            json(&CommitRequestV1 {
                bundle_id: bundle_id(),
                ready_mac: ready,
            }),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(again.error_code().as_deref(), Some("committed"));
    // The answer also shows after 35 days: past that the receive says it expired.
    w.clock.advance(jiff::SignedDuration::from_hours(36 * 24));
    let expired = w
        .client(&connected, &MemorySeqStore::default())
        .read(&receive_path(&connected.receive_id.to_string(), ""))
        .await;
    assert!(
        matches!(expired, Err(ClientError::Refused { status: 410, .. })),
        "{expired:?}"
    );
}

#[tokio::test]
async fn settled_is_the_one_write_a_committed_receive_still_takes_and_a_ready_one_refuses() {
    let w = World::new().await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    begin(&client, &connected, 1).await;
    put(&client, &connected, 0, b"zero").await;
    finish(&client, &connected, 1).await;
    let ready = make_ready(&w, &connected).await;
    let settled = receive_path(&connected.receive_id.to_string(), ":settled");

    // Before the commit nothing is settled: the write is refused, and nothing is recorded.
    let early = client
        .write("POST", &settled, Bytes::new(), &[])
        .await
        .unwrap();
    assert_eq!(early.error_code().as_deref(), Some("not_ready"));
    assert!(!w.receive_value::<bool>("settled_at IS NOT NULL").await);

    let committed = commit(&client, &connected, &ready).await;
    assert_eq!(
        committed.json::<StateResponseV1>().unwrap().state.as_str(),
        "committed"
    );
    assert!(!w.receive_value::<bool>("settled_at IS NOT NULL").await);

    // After it, the source says it recorded the acknowledgement: MAC'd and sequenced like every
    // write, answered `committed`, and the receive remembers it.
    let reply = client
        .write("POST", &settled, Bytes::new(), &[])
        .await
        .unwrap();
    assert_eq!(
        reply.json::<StateResponseV1>().unwrap().state.as_str(),
        "committed"
    );
    assert!(w.receive_value::<bool>("settled_at IS NOT NULL").await);
    // Also after a restart of the target; and saying it again is harmless.
    w.restart_target();
    let again = w
        .client(&connected, &seq)
        .write("POST", &settled, Bytes::new(), &[])
        .await
        .unwrap();
    assert!(again.is_ok(), "{:?}", again.error_code());
    // Any other write is still refused as `committed`.
    let other = w
        .client(&connected, &seq)
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), ":abort"),
            Bytes::new(),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(other.error_code().as_deref(), Some("committed"));
}

#[tokio::test]
async fn discard_then_retry_empties_and_goes_back_to_claimed_and_a_replayed_discard_is_refused() {
    let w = World::new().await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    begin(&client, &connected, 1).await;
    put(&client, &connected, 0, b"zero").await;
    sqlx::query(
        "INSERT INTO relocation.key (name, value_sealed, value_nonce, receive_id, created_at) \
         VALUES ('seat_key', '\\x00', '\\x00', $1, now())",
    )
    .bind(connected.receive_id)
    .execute(w.test.admin())
    .await
    .unwrap();
    let path = receive_path(&connected.receive_id.to_string(), ":discard");
    let reply = client
        .write(
            "POST",
            &path,
            json(&DiscardRequestV1 {
                then: DiscardThen::Retry,
            }),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        reply.json::<StateResponseV1>().unwrap().state.as_str(),
        "claimed"
    );
    assert_eq!(w.empties.load(Ordering::SeqCst), 1);
    assert!(w.parts.0.lock().unwrap().is_empty());
    let keys: i64 = sqlx::query_scalar("SELECT count(*) FROM relocation.key")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(keys, 0);
    assert_eq!(w.mode().await, "receiving", "a retry stays fenced");
    // A new bundle can follow in the same session.
    begin(&client, &connected, 1).await;
    // A discard that is sent again after later writes is a replay: refused, nothing happens.
    let replay = MemorySeqStore::default();
    let err = w
        .client(&connected, &replay)
        .write(
            "POST",
            &path,
            json(&DiscardRequestV1 {
                then: DiscardThen::Release,
            }),
            &[],
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ClientError::Conflict { .. }), "{err}");
    assert_eq!(w.receive_value::<String>("state").await, "receiving");
    assert_eq!(w.empties.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_failed_receive_can_be_discarded_for_a_retry_and_the_status_carries_the_current_facts() {
    let w = World::new().await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    begin(&client, &connected, 1).await;
    put(&client, &connected, 0, b"zero").await;
    // The restore failed (a key check, say): the receive is `failed` with its step.
    let clock: Arc<dyn Clock> = w.clock.clone();
    wrapt_relocation::target::advance(
        w.test.db(),
        &clock,
        connected.receive_id,
        wrapt_relocation::state::ReceiveEvent::Finish,
    )
    .await
    .unwrap();
    wrapt_relocation::target::fail_with(
        w.test.db(),
        &clock,
        connected.receive_id,
        wrapt_relocation_api::Step::Verifying,
        &wrapt_relocation_api::FailureReason::new("key_mismatch"),
        "seat_key",
    )
    .await
    .unwrap();
    let failed = status(&client, &connected).await;
    assert_eq!(failed.state.as_str(), "failed");
    assert_eq!(failed.failure.unwrap().reason, "key_mismatch");
    // The status also says what the target's sign-in configuration is now (the switch reads it).
    let facts = failed.target_facts.expect("the status carries the facts");
    assert!(facts.sign_in.password && !facts.sign_in.passkey);

    // A retry from `failed` discards: the failure columns clear with the state change.
    let reply = client
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), ":discard"),
            json(&DiscardRequestV1 {
                then: DiscardThen::Retry,
            }),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        reply.json::<StateResponseV1>().unwrap().state.as_str(),
        "claimed",
        "{:?}",
        reply.error_code()
    );
    let after = status(&client, &connected).await;
    assert_eq!(after.state.as_str(), "claimed");
    assert!(after.failure.is_none());
}

#[tokio::test]
async fn the_host_can_discard_a_failed_receive_and_the_server_is_fresh_again() {
    let w = World::new().await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    begin(&client, &connected, 1).await;
    put(&client, &connected, 0, b"zero").await;
    let clock: Arc<dyn Clock> = w.clock.clone();
    wrapt_relocation::target::advance(
        w.test.db(),
        &clock,
        connected.receive_id,
        wrapt_relocation::state::ReceiveEvent::Finish,
    )
    .await
    .unwrap();
    wrapt_relocation::target::fail_with(
        w.test.db(),
        &clock,
        connected.receive_id,
        wrapt_relocation_api::Step::Verifying,
        &wrapt_relocation_api::FailureReason::new("key_mismatch"),
        "seat_key",
    )
    .await
    .unwrap();
    assert_eq!(w.receive_value::<String>("state").await, "failed");
    let services = World::services(
        &w.test,
        &w.host,
        &w.parts,
        &w.pipeline,
        &w.restarts,
        &w.empties,
        &w.clock,
        w.sealer_key,
    );
    host_discard(&services).await.unwrap();
    assert_eq!(w.receive_value::<String>("state").await, "released");
    assert_eq!(w.mode().await, "normal");
    assert_eq!(w.empties.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_emptying_may_take_longer_than_a_transaction_may_be_idle() {
    let w = World::new().await;
    w.connect().await;
    let pool = Db::pool_options(2, Duration::from_secs(10))
        .connect_with(
            w.test
                .connect_options()
                .options([("idle_in_transaction_session_timeout", "300")]),
        )
        .await
        .unwrap();
    let slow = ScriptedEmpty::new(&[Emptying::Takes(Duration::from_secs(1))]);
    let services = w.emptied_by(&slow, Db::from_pool(pool, w.test.db().statement_timeout()));
    host_discard(&services).await.unwrap();
    assert_eq!(w.receive_value::<String>("state").await, "released");
    assert_eq!(w.mode().await, "normal");
}

/// Sends the release of a cancelled move, the same request each time.
async fn release(client: &ProtocolClient, connected: &Connected) -> Result<Reply, ClientError> {
    client
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), ":discard"),
            json(&DiscardRequestV1 {
                then: DiscardThen::Release,
            }),
            &[],
        )
        .await
}

fn once() -> Retry {
    Retry {
        attempts: 1,
        backoff: Duration::from_millis(1),
    }
}

#[tokio::test]
async fn an_emptying_goes_on_without_its_request_and_the_same_request_gets_its_answer() {
    let w = World::new().await;
    let connected = w.connect().await;
    let held = ScriptedEmpty::new(&[Emptying::Held]);
    w.wire
        .replace(router(w.emptied_by(&held, w.test.db().clone())));
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq).with_retry(once());
    // The limit of a request ends it, again and again, while the server is emptied.
    for _ in 0..3 {
        let cut = tokio::time::timeout(Duration::from_millis(300), release(&client, &connected));
        assert!(cut.await.is_err(), "the request ended by its limit");
        held.has_started(1).await;
    }
    assert_eq!(w.receive_value::<String>("state").await, "claimed");
    // One more waits when the work is done.
    let (reply, ()) = tokio::join!(release(&client, &connected), async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        held.go.notify_one();
    });
    let reply = reply.unwrap();
    assert_eq!(
        reply.json::<StateResponseV1>().unwrap().state.as_str(),
        "released",
        "{:?}",
        reply.error_code()
    );
    assert_eq!(held.counts(), (1, 1), "the server was emptied once");
    assert_eq!(w.mode().await, "normal");
    assert_eq!(
        *w.restarts.0.lock().unwrap(),
        [ReexecReason::Claimed, ReexecReason::Released],
        "the work asks for the restart, once"
    );
}

#[tokio::test]
async fn an_emptying_that_fails_or_panics_holds_nothing_and_the_next_request_starts_over() {
    let w = World::new().await;
    let connected = w.connect().await;
    let script = [
        Emptying::Fails,
        Emptying::Panics,
        Emptying::Takes(Duration::ZERO),
    ];
    let broken = ScriptedEmpty::new(&script);
    w.wire
        .replace(router(w.emptied_by(&broken, w.test.db().clone())));
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq).with_retry(once());
    for times in 1..=2 {
        let error = release(&client, &connected).await.unwrap_err();
        assert!(matches!(error, ClientError::Transport(_)), "{error}");
        assert_eq!(broken.counts(), (times, 0));
        // Nothing is recorded and nobody holds the receive.
        let state: String = sqlx::query_scalar(
            "SELECT state FROM relocation.receive WHERE id = $1 FOR UPDATE NOWAIT",
        )
        .bind(connected.receive_id)
        .fetch_one(w.test.admin())
        .await
        .unwrap();
        assert_eq!(state, "claimed");
    }
    assert_eq!(*w.restarts.0.lock().unwrap(), [ReexecReason::Claimed]);
    release(&client, &connected).await.unwrap();
    assert_eq!(broken.counts(), (3, 1));
    assert_eq!(w.receive_value::<String>("state").await, "released");
}

#[tokio::test]
async fn a_server_that_stops_while_it_is_emptied_starts_over_when_it_is_asked_again() {
    let w = Arc::new(World::new().await);
    let (connected, seq, ready) = ready_copy(&w).await;
    let held = ScriptedEmpty::new(&[Emptying::Held, Emptying::Takes(Duration::ZERO)]);
    // The first process: a runtime of its own with its own connections, which stops in the middle.
    let options = w.test.connect_options();
    let first = {
        let (w, held) = (Arc::clone(&w), held.clone());
        let client = w.client(&connected, &seq).with_retry(once());
        let receive_id = connected.receive_id;
        move || {
            let process = tokio::runtime::Runtime::new().unwrap();
            process.block_on(async {
                let pool = Db::pool_options(2, Duration::from_secs(10))
                    .connect_with(options)
                    .await
                    .unwrap();
                let db = Db::from_pool(pool, w.test.db().statement_timeout());
                w.wire.replace(router(w.emptied_by(&held, db)));
                let request = async {
                    client
                        .write(
                            "POST",
                            &receive_path(&receive_id.to_string(), ":discard"),
                            json(&DiscardRequestV1 {
                                then: DiscardThen::Release,
                            }),
                            &[],
                        )
                        .await
                };
                tokio::select! {
                    _ = request => panic!("the emptying is held"),
                    () = held.has_started(1) => {}
                }
            });
            process.shutdown_background();
        }
    };
    tokio::task::spawn_blocking(first).await.unwrap();
    // The next start, asked again.
    let services = w.emptied_by(&held, w.test.db().clone());
    w.wire.replace(router(services.clone()));
    w.is_never_taken_into_use(&services, &connected, &seq, &ready)
        .await;
    let client = w.client(&connected, &seq);
    release(&client, &connected).await.unwrap();
    assert_eq!(held.counts(), (2, 1));
    assert_eq!(w.receive_value::<String>("state").await, "released");
    assert_eq!(w.mode().await, "normal");
}

/// A server with a verified copy that waits for the switch, and the proof the commit sends.
async fn ready_copy(w: &World) -> (Connected, MemorySeqStore, String) {
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    begin(&client, &connected, 1).await;
    put(&client, &connected, 0, b"zero").await;
    finish(&client, &connected, 1).await;
    let ready = make_ready(w, &connected).await;
    (connected, seq, ready)
}

/// A later request of the old server that replaces one which got no answer.
async fn another(w: &World, connected: &Connected, seq: &MemorySeqStore) -> ProtocolClient {
    seq.ack(seq.get().acked).await.unwrap();
    w.client(connected, seq).with_retry(once())
}

/// The old server is gone.
struct Gone;

#[async_trait]
impl SourceProbe for Gone {
    async fn probe(&self, _origin: &str) -> SourceAnswer {
        SourceAnswer::Unreachable
    }
}

impl World {
    /// Parts of the copy may be deleted: nobody gets it into use any more, whatever they try.
    async fn is_never_taken_into_use(
        &self,
        services: &TargetServices,
        connected: &Connected,
        seq: &MemorySeqStore,
        ready: &str,
    ) {
        let clock: Arc<dyn Clock> = self.clock.clone();
        let marked = mark_interrupted(self.test.db(), &clock).await.unwrap();
        assert_eq!(marked, None, "the start of the server changes nothing");
        let late = commit(&another(self, connected, seq).await, connected, ready).await;
        assert_eq!(
            (late.status, late.error_code().as_deref()),
            (409, Some("not_ready"))
        );
        let accepted = host_accept(services, &Gone, true).await;
        assert!(
            matches!(accepted, Err(HostError::NotReady(_))),
            "{accepted:?}"
        );
        assert_eq!(self.mode().await, "receiving");
    }
}

/// The ways in which a server is told to empty itself.
#[derive(Debug, Clone, Copy)]
enum Way {
    Discard(DiscardThen),
    Abort,
    /// `move discard` on the server.
    Host,
}

impl Way {
    /// `Err` when the server was not emptied.
    async fn go(
        self,
        w: &World,
        services: &TargetServices,
        connected: &Connected,
        seq: &MemorySeqStore,
    ) -> Result<(), String> {
        let (action, body) = match self {
            Self::Host => return host_discard(services).await.map_err(|e| e.to_string()),
            Self::Discard(then) => (":discard", json(&DiscardRequestV1 { then })),
            Self::Abort => (":abort", Bytes::new()),
        };
        let path = receive_path(&connected.receive_id.to_string(), action);
        let client = another(w, connected, seq).await;
        let reply = client.write("POST", &path, body, &[]).await;
        let reply = match reply {
            // The refused commit took the number.
            Err(ClientError::Conflict { last, .. }) => {
                client.adopt_last(last).await.unwrap();
                let body = match self {
                    Self::Discard(then) => json(&DiscardRequestV1 { then }),
                    _ => Bytes::new(),
                };
                client.write("POST", &path, body, &[]).await
            }
            other => other,
        };
        match reply.map_err(|e| e.to_string())? {
            reply if reply.is_ok() => Ok(()),
            reply => Err(format!("{:?}", reply.error_code())),
        }
    }
}

#[tokio::test]
async fn a_copy_that_is_partly_deleted_is_never_taken_into_use() {
    for (way, state) in [
        (Way::Discard(DiscardThen::Retry), "claimed"),
        (Way::Discard(DiscardThen::Release), "released"),
        (Way::Abort, "aborted"),
        (Way::Host, "released"),
    ] {
        let w = World::new().await;
        let (connected, seq, ready) = ready_copy(&w).await;
        // The first emptying breaks off in the middle.
        let broken = ScriptedEmpty::new(&[Emptying::Fails, Emptying::Takes(Duration::ZERO)]);
        let services = w.emptied_by(&broken, w.test.db().clone());
        w.wire.replace(router(services.clone()));
        way.go(&w, &services, &connected, &seq).await.unwrap_err();
        assert_eq!(broken.counts(), (1, 0), "{way:?}");
        w.is_never_taken_into_use(&services, &connected, &seq, &ready)
            .await;

        way.go(&w, &services, &connected, &seq).await.unwrap();
        assert_eq!(broken.counts(), (2, 1), "{way:?}");
        assert_eq!(w.receive_value::<String>("state").await, state);
        // And the next move finds an empty server.
        if state == "claimed" {
            let client = another(&w, &connected, &seq).await;
            assert!(begin(&client, &connected, 1).await.is_ok());
        } else {
            assert_eq!(w.mode().await, "normal");
            assert!(connect(&w.wire, CODE, &w.params()).await.is_ok());
        }
    }
}

#[tokio::test]
async fn a_commit_that_arrives_while_a_ready_copy_is_deleted_is_refused() {
    let w = World::new().await;
    let (connected, seq, ready) = ready_copy(&w).await;
    let held = ScriptedEmpty::new(&[Emptying::Held]);
    w.wire
        .replace(router(w.emptied_by(&held, w.test.db().clone())));
    let first = w.client(&connected, &seq).with_retry(once());
    // The same old server, which forgot the release: its commit has the same number.
    let other = MemorySeqStore::default();
    other.ack(seq.get().acked).await.unwrap();
    let second = w.client(&connected, &other).with_retry(once());
    let (released, late, ()) = tokio::join!(
        release(&first, &connected),
        async {
            held.has_started(1).await;
            second
                .write(
                    "POST",
                    &receive_path(&connected.receive_id.to_string(), ":commit"),
                    json(&CommitRequestV1 {
                        bundle_id: bundle_id(),
                        ready_mac: ready.clone(),
                    }),
                    &[],
                )
                .await
        },
        async {
            held.has_started(1).await;
            // Already now it cannot be committed, and the proof is gone.
            assert_eq!(w.receive_value::<String>("state").await, "failed");
            assert_eq!(w.receive_value::<Option<Vec<u8>>>("ready_mac").await, None);
            // The old server hears why. The page of this server does not speak of a failure to
            // somebody who just cancelled or tries again.
            let now = status(&first, &connected).await;
            assert_eq!(now.ready_mac, None);
            assert_eq!(now.failure.unwrap().reason, "emptying");
            let asked = WireRequest {
                method: "GET".to_owned(),
                path: "/api/move/v1/status".to_owned(),
                headers: Vec::new(),
                body: Bytes::new(),
            };
            let public = w.wire.send(asked).await.unwrap();
            assert_eq!(public.body, r#"{"state":"claimed"}"#);
            tokio::time::sleep(Duration::from_millis(300)).await;
            held.go.notify_one();
        }
    );
    assert!(released.unwrap().is_ok());
    let late = late.unwrap();
    assert_eq!(late.error_code().as_deref(), Some("discarded"));
    assert_eq!(w.receive_value::<String>("state").await, "released");
}

#[tokio::test]
async fn a_request_that_asks_for_nothing_valid_leaves_a_ready_copy_as_it_is() {
    let w = World::new().await;
    let (connected, seq, ready) = ready_copy(&w).await;
    let client = w.client(&connected, &seq);
    let path = receive_path(&connected.receive_id.to_string(), ":discard");
    let wrong = client
        .write("POST", &path, Bytes::from_static(b"{}"), &[])
        .await
        .unwrap();
    assert_eq!(wrong.error_code().as_deref(), Some("bad_request"));
    assert!(commit(&client, &connected, &ready).await.is_ok());
}

#[tokio::test]
async fn discard_then_release_makes_a_fresh_instance_and_a_later_commit_gets_discarded() {
    let w = World::new().await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    let reply = client
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), ":discard"),
            json(&DiscardRequestV1 {
                then: DiscardThen::Release,
            }),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        reply.json::<StateResponseV1>().unwrap().state.as_str(),
        "released"
    );
    assert_eq!(w.mode().await, "normal");
    assert!(
        w.restarts
            .0
            .lock()
            .unwrap()
            .contains(&ReexecReason::Released)
    );
    let late = commit(&client, &connected, &hex_encode(&[1u8; 32])).await;
    assert_eq!(late.error_code().as_deref(), Some("discarded"));
    // The target is a fresh instance again: it takes a new hello (a new setup token).
    assert!(connect(&w.wire, CODE, &w.params()).await.is_ok());
}

#[tokio::test]
async fn abort_releases_and_a_later_commit_gets_aborted_but_a_committed_receive_cannot_abort() {
    let w = World::new().await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    begin(&client, &connected, 1).await;
    let reply = client
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), ":abort"),
            Bytes::new(),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        reply.json::<StateResponseV1>().unwrap().state.as_str(),
        "aborted"
    );
    assert_eq!(w.mode().await, "normal");
    let late = commit(&client, &connected, &hex_encode(&[1u8; 32])).await;
    assert_eq!(late.error_code().as_deref(), Some("aborted"));
    // A second receive that commits cannot be aborted any more.
    let second = w.connect().await;
    let seq2 = MemorySeqStore::default();
    let c2 = w.client(&second, &seq2);
    begin(&c2, &second, 1).await;
    put(&c2, &second, 0, b"zero").await;
    finish(&c2, &second, 1).await;
    let ready = make_ready(&w, &second).await;
    commit(&c2, &second, &ready).await;
    let abort = c2
        .write(
            "POST",
            &receive_path(&second.receive_id.to_string(), ":abort"),
            Bytes::new(),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(abort.error_code().as_deref(), Some("committed"));
    assert_eq!(
        w.receive_value_of(second.receive_id, "state").await,
        "committed"
    );
}

impl World {
    async fn receive_value_of(&self, id: Uuid, column: &str) -> String {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT {column} FROM relocation.receive WHERE id = $1"
        )))
        .bind(id)
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }
}

// ---- provider tests ----

#[tokio::test]
async fn a_provider_test_is_registered_sealed_and_its_result_read_back_mac_d() {
    let w = World::new().await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    let request = wrapt_relocation::checks::provider_test_request(
        &connected.keys.k_wrap,
        "google",
        "state-123",
        "verifier-abc",
    )
    .unwrap();
    let path = receive_path(&connected.receive_id.to_string(), "/provider-tests");
    let reply = client
        .write("POST", &path, json(&request), &[])
        .await
        .unwrap();
    assert!(reply.is_ok(), "{:?}", reply.error_code());
    let stored: Vec<u8> =
        sqlx::query_scalar("SELECT verifier_sealed FROM relocation.receive_provider_test")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert!(!stored.windows(12).any(|win| win == b"verifier-abc"));
    // The relay finds it by state and records the result.
    let clock: Arc<dyn Clock> = w.clock.clone();
    let sealer = Sealer::new(Key32::new(w.sealer_key));
    let found =
        wrapt_relocation::protocol::registered_test(w.test.db(), &clock, &sealer, "state-123")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(found.provider_slug, "google");
    assert_eq!(found.verifier, "verifier-abc");
    assert!(
        wrapt_relocation::protocol::registered_test(w.test.db(), &clock, &sealer, "other")
            .await
            .unwrap()
            .is_none()
    );
    wrapt_relocation::protocol::record_test_result(w.test.db(), &clock, "state-123", true, None)
        .await
        .unwrap();
    let result: ProviderTestResultV1 = client
        .read(&receive_path(
            &connected.receive_id.to_string(),
            "/provider-tests/state-123",
        ))
        .await
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(result.status, "passed");
    // A provider the target does not configure is refused.
    let unknown = wrapt_relocation::checks::provider_test_request(
        &connected.keys.k_wrap,
        "okta",
        "state-9",
        "v",
    )
    .unwrap();
    let refused = client
        .write("POST", &path, json(&unknown), &[])
        .await
        .unwrap();
    assert_eq!(refused.error_code().as_deref(), Some("unknown_provider"));
}

#[test]
fn the_setup_link_and_the_address_with_a_code_are_both_accepted() {
    use wrapt_relocation::client::parse_target;
    let (origin, code) =
        parse_target("https://server.example/setup#token=wsetup_abc", None).unwrap();
    assert_eq!(
        (origin.as_str(), code.as_str()),
        ("https://server.example", "wsetup_abc")
    );
    let (origin, code) = parse_target("http://192.0.2.5:8080", Some(" wsetup_abc ")).unwrap();
    assert_eq!(
        (origin.as_str(), code.as_str()),
        ("http://192.0.2.5:8080", "wsetup_abc")
    );
    assert!(parse_target("not a link", Some("x")).is_err());
    assert!(parse_target("https://server.example", None).is_err());
    let _ = SetupKey::from_token("x");
}

// ---- discard stops the restore it deletes ----

/// A restore that waits until the test lets it go, then makes a late write (counted), as a
/// restore that is still copying objects would.
struct GatedRestore {
    started: Arc<tokio::sync::Notify>,
    go: Arc<tokio::sync::Notify>,
    late_writes: Arc<AtomicUsize>,
}

#[async_trait]
impl RestorePipeline for GatedRestore {
    async fn run(&self, job: RestoreJob) {
        self.started.notify_one();
        self.go.notified().await;
        self.late_writes.fetch_add(1, Ordering::SeqCst);
        let _ = job
            .advance(wrapt_relocation::state::ReceiveEvent::Restored)
            .await;
    }
}

async fn restoring_world() -> (
    World,
    Connected,
    MemorySeqStore,
    Arc<tokio::sync::Notify>,
    Arc<AtomicUsize>,
) {
    let started = Arc::new(tokio::sync::Notify::new());
    let go = Arc::new(tokio::sync::Notify::new());
    let late = Arc::new(AtomicUsize::new(0));
    let pipeline = Arc::new(GatedRestore {
        started: started.clone(),
        go: go.clone(),
        late_writes: late.clone(),
    });
    let w = World::with_pipeline(RecordingRestore::default(), pipeline).await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    begin(&client, &connected, 1).await;
    put(&client, &connected, 0, b"zero").await;
    let done = finish(&client, &connected, 1).await;
    assert_eq!(
        done.json::<StateResponseV1>().unwrap().state.as_str(),
        "restoring"
    );
    tokio::time::timeout(Duration::from_secs(10), started.notified())
        .await
        .expect("the restore started");
    (w, connected, seq, go, late)
}

async fn discard_while_restoring(then: DiscardThen) {
    let (w, connected, seq, go, late) = restoring_world().await;
    let client = w.client(&connected, &seq);
    let reply = client
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), ":discard"),
            json(&DiscardRequestV1 { then }),
            &[],
        )
        .await
        .unwrap();
    let expected = match then {
        DiscardThen::Retry => "claimed",
        DiscardThen::Release => "released",
    };
    assert_eq!(
        reply.json::<StateResponseV1>().unwrap().state.as_str(),
        expected,
        "{:?}",
        reply.error_code()
    );
    // The old restore is let go after the discard: it must not be running any more.
    go.notify_one();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        late.load(Ordering::SeqCst),
        0,
        "the restore went on writing after the discard emptied the target"
    );
    assert_eq!(w.receive_value::<String>("state").await, expected);
    assert_eq!(w.empties.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_discard_for_a_retry_stops_the_running_restore_before_it_empties() {
    discard_while_restoring(DiscardThen::Retry).await;
}

#[tokio::test]
async fn a_discard_for_a_release_stops_the_running_restore_before_it_empties() {
    discard_while_restoring(DiscardThen::Release).await;
}

#[tokio::test]
async fn an_abort_stops_the_running_restore_before_it_empties() {
    let (w, connected, seq, go, late) = restoring_world().await;
    let client = w.client(&connected, &seq);
    let reply = client
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), ":abort"),
            Bytes::new(),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        reply.json::<StateResponseV1>().unwrap().state.as_str(),
        "aborted",
        "{:?}",
        reply.error_code()
    );
    go.notify_one();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(late.load(Ordering::SeqCst), 0);
}

/// A restore with a file under way: writing it goes on when the restore is stopped.
struct WritingRestore {
    started: Arc<tokio::sync::Notify>,
    go: Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>>,
    written: Arc<AtomicUsize>,
}

#[async_trait]
impl RestorePipeline for WritingRestore {
    async fn run(&self, job: RestoreJob) {
        let go = self.go.lock().unwrap().take().unwrap();
        let written = self.written.clone();
        let file = job.tasks.spawn_blocking(move || {
            let _ = go.recv();
            written.fetch_add(1, Ordering::SeqCst);
        });
        self.started.notify_one();
        let _ = file.await;
        std::future::pending::<()>().await;
    }
}

async fn discard_while_a_file_is_written(then: DiscardThen) {
    let started = Arc::new(tokio::sync::Notify::new());
    let written = Arc::new(AtomicUsize::new(0));
    let (go, waits) = std::sync::mpsc::channel();
    let pipeline = Arc::new(WritingRestore {
        started: started.clone(),
        go: Arc::new(Mutex::new(Some(waits))),
        written: written.clone(),
    });
    let w = World::with_pipeline(RecordingRestore::default(), pipeline).await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    begin(&client, &connected, 1).await;
    put(&client, &connected, 0, b"zero").await;
    finish(&client, &connected, 1).await;
    started.notified().await;

    let path = receive_path(&connected.receive_id.to_string(), ":discard");
    let discard = client.write("POST", &path, json(&DiscardRequestV1 { then }), &[]);
    let meanwhile = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        // Nothing is deleted while something may still arrive.
        let before = w.empties.load(Ordering::SeqCst);
        go.send(()).unwrap();
        assert_eq!(before, 0, "the server was emptied while a file was written");
    };
    let (reply, ()) = tokio::join!(discard, meanwhile);
    assert_eq!(reply.unwrap().status, 200);
    assert_eq!(written.load(Ordering::SeqCst), 1);
    assert_eq!(w.empties.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_server_is_emptied_for_a_retry_after_the_last_file_is_written() {
    discard_while_a_file_is_written(DiscardThen::Retry).await;
}

#[tokio::test]
async fn a_server_is_emptied_for_a_release_after_the_last_file_is_written() {
    discard_while_a_file_is_written(DiscardThen::Release).await;
}

#[tokio::test]
async fn a_progress_write_of_a_superseded_run_does_not_change_the_receive() {
    let w = World::new().await;
    let connected = w.connect().await;
    let seq = MemorySeqStore::default();
    let client = w.client(&connected, &seq);
    begin(&client, &connected, 1).await;
    put(&client, &connected, 0, b"zero").await;
    finish(&client, &connected, 1).await;
    for _ in 0..100 {
        if !w.restore.calls().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let old = w.restore.calls().remove(0);
    // Discard for a retry, then a new bundle reaches `restoring` again.
    client
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), ":discard"),
            json(&DiscardRequestV1 {
                then: DiscardThen::Retry,
            }),
            &[],
        )
        .await
        .unwrap();
    let second = "0193f1c2-0000-7000-8000-0000000000b2";
    let wrapped = wrap_dk(&connected.keys.k_wrap, second, &Key32::new([9; 32])).unwrap();
    client
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), "/bundles"),
            json(&BeginBundleRequestV1 {
                bundle_id: second.to_owned(),
                part_count: 1,
                wrapped_dk: b64_encode(&wrapped),
            }),
            &[],
        )
        .await
        .unwrap();
    client
        .write(
            "PUT",
            &part_path(&connected.receive_id.to_string(), second, 0),
            Bytes::from_static(b"zero"),
            &[],
        )
        .await
        .unwrap();
    let done = client
        .write(
            "POST",
            &receive_path(
                &connected.receive_id.to_string(),
                &format!("/bundles/{second}:finish"),
            ),
            json(&FinishBundleRequestV1 { part_count: 1 }),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        done.json::<StateResponseV1>().unwrap().state.as_str(),
        "restoring"
    );
    // The old run reports into the new attempt: all of it is refused, nothing changes.
    assert!(
        old.fail(
            wrapt_relocation_api::Step::Restoring,
            &wrapt_relocation_api::FailureReason::new("restore_failed"),
            "late",
        )
        .await
        .is_err()
    );
    assert!(
        old.advance(wrapt_relocation::state::ReceiveEvent::Restored)
            .await
            .is_err()
    );
    assert!(old.store_manifest(&serde_json::json!({})).await.is_err());
    assert_eq!(w.receive_value::<String>("state").await, "restoring");
    assert_eq!(w.receive_value::<Option<String>>("failed_step").await, None);
}

// ---- the target key (plan 2026-12-18-move-home-fingerprint T2, ADR-0125 R1) ----

/// The fingerprint the target of [`World::new`] prints for [`CODE`]: its seal key and `K`.
fn printed(sealer_key: [u8; 32]) -> Fingerprint {
    Sealer::new(Key32::new(sealer_key))
        .target_key(&SetupKey::from_token(CODE))
        .unwrap()
        .fingerprint()
}

async fn receives(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM relocation.receive")
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

/// What reached the target, and the hello answer changed on its way back.
struct Tamper {
    inner: Wire,
    edit: Box<dyn Fn(&mut serde_json::Value) + Send + Sync>,
    paths: Mutex<Vec<String>>,
}

impl Tamper {
    fn new(inner: &Wire, edit: impl Fn(&mut serde_json::Value) + Send + Sync + 'static) -> Self {
        Self {
            inner: inner.clone(),
            edit: Box::new(edit),
            paths: Mutex::default(),
        }
    }

    fn claimed(&self) -> bool {
        self.paths
            .lock()
            .unwrap()
            .iter()
            .any(|p| *p == wrapt_relocation::wire::claim_path())
    }
}

#[async_trait]
impl Transport for Tamper {
    async fn send(&self, request: WireRequest) -> Result<WireResponse, ClientError> {
        self.paths.lock().unwrap().push(request.path.clone());
        let hello = request.path == wrapt_relocation::wire::hello_path();
        let mut response = self.inner.send(request).await?;
        if hello && response.status == 200 {
            let mut value: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
            (self.edit)(&mut value);
            response.body = Bytes::from(serde_json::to_vec(&value).unwrap());
        }
        Ok(response)
    }
}

#[tokio::test]
async fn a_target_signs_the_transcript_only_when_asked_and_its_fingerprint_connects() {
    let w = World::new().await;
    // Without an expected fingerprint the hello does not ask, and the answer has no key.
    let seen = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let keep = seen.clone();
    let plain = Tamper::new(&w.wire, move |v| keep.lock().unwrap().push(v.clone()));
    let connected = connect(&plain, CODE, &w.params()).await.unwrap();
    assert!(connected.target_fingerprint.is_none());
    assert!(seen.lock().unwrap()[0].get("target_key").is_none());

    let w = World::new().await;
    let expected = printed(w.sealer_key);
    let seen = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let keep = seen.clone();
    let asked = Tamper::new(&w.wire, move |v| keep.lock().unwrap().push(v.clone()));
    let connected = connect_checked(
        &asked,
        &SetupCode::parse(CODE),
        &w.params(),
        &[],
        Some(&expected),
    )
    .await
    .expect("the target shows the fingerprint it printed");
    assert!(connected.target_fingerprint.unwrap().matches(&expected));
    let answer = seen.lock().unwrap()[0].clone();
    assert!(answer["target_key"]["public"].is_string(), "{answer}");
    assert!(answer["target_key"]["signature"].is_string(), "{answer}");
    assert_eq!(receives(&w).await, 1, "claimed");
}

#[tokio::test]
async fn an_impostor_with_the_published_hash_is_refused_before_the_claim() {
    let impostor = World::with_seal_key([9u8; 32]).await;
    let expected = printed([3u8; 32]);
    let watched = Tamper::new(&impostor.wire, |_| {});
    let err = connect_checked(
        &watched,
        &SetupCode::parse(CODE),
        &impostor.params(),
        &[],
        Some(&expected),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ClientError::FingerprintMismatch), "{err:?}");
    assert!(!watched.claimed(), "no claim was sent");
    assert_eq!(receives(&impostor).await, 0);
    assert!(impostor.host.state.lock().unwrap().consumed.is_empty());
}

#[tokio::test]
async fn an_earlier_target_shows_no_key_and_is_refused_before_the_claim() {
    let earlier = EarlierTarget {
        hash: sha256(CODE.as_bytes()),
        pending: Mutex::new(None),
    };
    let params = HelloParams {
        source_origin: "https://old.example".into(),
        source_release: "1.0.0".into(),
        migrations_max: BTreeMap::new(),
        bucket_prefix: "workplace".into(),
    };
    let err = connect_checked(
        &earlier,
        &SetupCode::parse(CODE),
        &params,
        &[],
        Some(&printed([3u8; 32])),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ClientError::NoTargetKey), "{err:?}");
    assert!(
        earlier.pending.lock().unwrap().is_some(),
        "the claim was never sent"
    );
}

#[tokio::test]
async fn a_changed_key_or_signature_is_refused_before_the_claim() {
    let expected = printed([3u8; 32]);
    // Another server's key in place of the real one: the MAC'd digest covers it.
    let other = Sealer::new(Key32::new([9u8; 32]))
        .target_key(&SetupKey::from_token(CODE))
        .unwrap();
    let other_public = b64_encode(&other.public());
    let other_signature = b64_encode(&other.sign_hello(&[0u8; 32]).unwrap());
    // The real key's signature of another transcript: the signature sits outside the MAC.
    let real = Sealer::new(Key32::new([3u8; 32]))
        .target_key(&SetupKey::from_token(CODE))
        .unwrap();
    let stale = b64_encode(&real.sign_hello(&[1u8; 32]).unwrap());
    type Edit = Box<dyn Fn(&mut serde_json::Value) + Send + Sync>;
    let cases: Vec<(&str, Edit)> = vec![
        (
            "swapped key",
            Box::new(move |v: &mut serde_json::Value| {
                v["target_key"]["public"] = other_public.clone().into();
                v["target_key"]["signature"] = other_signature.clone().into();
            }),
        ),
        (
            "stale signature",
            Box::new(move |v: &mut serde_json::Value| {
                v["target_key"]["signature"] = stale.clone().into();
            }),
        ),
        (
            "stripped key",
            Box::new(|v: &mut serde_json::Value| {
                v.as_object_mut().unwrap().remove("target_key");
            }),
        ),
    ];
    for (name, edit) in cases {
        let w = World::new().await;
        let tampered = Tamper {
            inner: w.wire.clone(),
            edit,
            paths: Mutex::default(),
        };
        let err = connect_checked(
            &tampered,
            &SetupCode::parse(CODE),
            &w.params(),
            &[],
            Some(&expected),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                err,
                ClientError::FingerprintMismatch | ClientError::NotTheTarget
            ),
            "{name}: {err:?}"
        );
        assert!(!tampered.claimed(), "{name}: no claim was sent");
        assert_eq!(receives(&w).await, 0, "{name}");
    }
}
