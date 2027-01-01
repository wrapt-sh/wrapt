#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
};
use wrapt_threads_api::{SandboxDesiredState as D, SandboxState as S, internal::*};

#[derive(Clone)]
pub struct Recorded {
    pub method: Method,
    pub path: String,
    pub query: String,
    pub key: Option<String>,
    pub body: Value,
    /// The `Wrapt-Runner-Proof` header, when the request carried one (OV4b).
    pub proof: Option<String>,
}
impl Recorded {
    /// The path and query exactly as the client sent them: what a proof covers.
    pub fn path_and_query(&self) -> String {
        if self.query.is_empty() {
            self.path.clone()
        } else {
            format!("{}?{}", self.path, self.query)
        }
    }
}
impl std::fmt::Debug for Recorded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recorded")
            .field("method", &self.method)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}
pub struct Scripted {
    pub method: Method,
    pub suffix: String,
    pub status: StatusCode,
    pub body: Value,
    pub gate: Option<Arc<tokio::sync::Semaphore>>,
}
#[derive(Default)]
pub struct Data {
    pub commands: BTreeMap<String, SandboxCommand>,
    pub requests: Vec<Recorded>,
    /// Keyed like the core's `api.idempotency`: by key alone, since every request here comes
    /// from the control plane's one service account (principal).
    cache: BTreeMap<String, (String, Value, StatusCode, Value)>,
    reports: BTreeMap<String, StateAck>,
    pub failures: VecDeque<(String, InternalErrorCode)>,
    pub ssh_status: Option<StatusCode>,
    pub fence: u64,
    pub credential: uuid::Uuid,
    pub scripted: VecDeque<Scripted>,
    /// profile -> (owner, epoch): the fenced lease the poll renews.
    pub leases: BTreeMap<String, (String, u64)>,
    /// profile -> another live owner: a poll naming the profile gets `409 runner_owned`.
    pub held: BTreeMap<String, String>,
    /// Profiles whose announce is answered `409 runner_identity_changed`.
    pub identity_conflict: std::collections::BTreeSet<String>,
    /// Unpaired profiles (OV4e): the announce is answered `409 runner_retired`; a poll that names
    /// one leaves it out of the epochs and the commands and lists it in `retired`.
    pub retired: std::collections::BTreeSet<String>,
    /// The control plane's token was revoked (the unpair signed its account out): every request
    /// is answered `401`, as the bearer layer answers a revoked token.
    pub token_revoked: bool,
    /// Answer `401 runner_proof_invalid` to a request whose `Wrapt-Runner-Proof` time is more
    /// than 300 s from this process's real clock, as the core's verifier does (D3). The answer
    /// carries hyper's `Date`, which is the real clock too.
    pub check_proof_time: bool,
    pub announces: Vec<(String, RunnerAnnounce)>,
    /// `:release` calls: (profile, body).
    pub releases: Vec<(String, RunnerRelease)>,
    /// What the next `:release` calls that say when the lock was taken are answered: released, and
    /// how long to wait. Without one the core releases nothing. A released profile has no other
    /// live owner any more.
    pub release_answers: VecDeque<(bool, Option<u64>)>,
    /// What the core's clock shows in its `:release` answers.
    pub release_now: jiff::Timestamp,
    /// profile -> the backend identity the core recorded: an announce that carries another is
    /// answered `409 runner_identity_changed`. A profile without an entry accepts any.
    pub recorded_identity: BTreeMap<String, String>,
    /// `:rebind` calls: (profile, body, the owner of the profile's lease at that moment).
    pub rebinds: Vec<(String, Value, Option<String>)>,
    /// Answer every `:rebind` with `409 runner_identity_changed` and change nothing.
    pub refuse_rebind: bool,
    /// Answer a completed request replayed with the same key like the real idempotency layer:
    /// `409 conflict` with the completed status and no original body (ADR-0004).
    pub replay_conflict: bool,
    /// Answers every sandbox whatever profile the poll named (a misbehaving core).
    pub ignore_runner_filter: bool,
    /// `GET /sandbox/runners/{name}`.
    pub profiles: BTreeMap<String, RunnerProfileView>,
    /// `<profile>/<secret>` -> value, served by the runner secret route.
    pub secrets: BTreeMap<String, String>,
    /// profile -> N: the secret route answers `409 runner_owned` to the next N calls (the
    /// previous incarnation's lease is still protected), then serves.
    pub owned_for: BTreeMap<String, u32>,
    /// Profiles the account is not (or no longer) bound to: a poll naming one, its announce and
    /// its profile read answer `403 runner_not_bound` naming it (OV4b).
    pub unbound: std::collections::BTreeSet<String>,
    /// The runner-pairing routes (OV4b).
    pub pairing: PairingScript,
    /// Tunnel identities (OV4c D9): `Some` serves them signed by this CA for the sandbox's
    /// thread; `None` answers `503 tunnel_unavailable`.
    pub tunnel_ca: Option<Arc<wrapt_tunnel_api::TunnelCa>>,
    /// The first N identity calls are answered `409 conflict` with `completed_status` 200 (the
    /// response of a completed call was lost), whatever their key.
    pub tunnel_replays: u32,
    /// `Idempotency-Key`s the identity route has completed: a key seen again is answered like
    /// the real idempotency layer does (`409 conflict`, `completed_status` 200).
    tunnel_keys: std::collections::BTreeSet<String>,
}
/// What the fake core answers on `/api/internal/runner-pairing/v1/*`.
#[derive(Default)]
pub struct PairingScript {
    pub pairing_id: String,
    /// The OpenSSH key line the status signatures verify against (set by a claim, or by a test).
    pub key: Option<String>,
    pub claims: Vec<wrapt_runner_pairing::ClaimRequest>,
    pub statuses: Vec<wrapt_runner_pairing::StatusRequest>,
    pub status: StatusAnswer,
    /// The first claim is recorded and answered after this long (its response is "lost").
    pub first_claim_delay: Option<std::time::Duration>,
    /// Every claim is answered `401 pairing_token_invalid` (a spent or expired token).
    pub refuse_claims: bool,
    /// The link (OV4c) the claim's answer carries.
    pub claim_link: Option<wrapt_threads_api::internal::PairingClaimLink>,
    claims_seen: u32,
}
#[derive(Default, Clone)]
pub enum StatusAnswer {
    #[default]
    Pending,
    Unknown,
    Cancelled,
    Replaced,
    Confirmed(wrapt_runner_pairing::StatusResponse),
}
#[derive(Clone)]
pub struct FakeCore {
    pub data: Arc<Mutex<Data>>,
    pub url: String,
    task: Arc<tokio::task::JoinHandle<()>>,
}
impl Drop for FakeCore {
    fn drop(&mut self) {
        if Arc::strong_count(&self.task) == 1 {
            self.task.abort();
        }
    }
}
impl FakeCore {
    pub async fn start(command: SandboxCommand) -> Self {
        let data = Arc::new(Mutex::new(Data::default()));
        data.lock()
            .unwrap()
            .commands
            .insert(command.sandbox.clone(), command);
        let app = Router::new().fallback(handler).with_state(data.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = Arc::new(tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        }));
        Self { data, url, task }
    }
    pub fn command(&self) -> SandboxCommand {
        self.data
            .lock()
            .unwrap()
            .commands
            .values()
            .next()
            .unwrap()
            .clone()
    }
    pub fn set(&self, c: SandboxCommand) {
        self.data
            .lock()
            .unwrap()
            .commands
            .insert(c.sandbox.clone(), c);
    }
    pub fn desired(&self, desired: D) -> SandboxCommand {
        let mut c = self.command();
        c.generation += 1;
        c.desired = desired;
        c.attempt = 1;
        if let Some(b) = c.binding.as_mut() {
            b.generation = c.generation;
        }
        self.set(c.clone());
        c
    }
    pub fn records(&self) -> Vec<Recorded> {
        self.data.lock().unwrap().requests.clone()
    }
    pub fn states(&self) -> Vec<StateReport> {
        self.records()
            .iter()
            .filter(|r| r.path.ends_with("/state"))
            .map(|r| serde_json::from_value(r.body.clone()).unwrap())
            .collect()
    }
    pub fn fail(&self, suffix: &str, code: InternalErrorCode) {
        self.data
            .lock()
            .unwrap()
            .failures
            .push_back((suffix.into(), code));
    }
    pub fn respond(&self, method: Method, suffix: &str, status: u16, body: Value) {
        self.respond_gated(method, suffix, status, body, None);
    }
    pub fn respond_gated(
        &self,
        method: Method,
        suffix: &str,
        status: u16,
        body: Value,
        gate: Option<Arc<tokio::sync::Semaphore>>,
    ) {
        self.data.lock().unwrap().scripted.push_back(Scripted {
            method,
            suffix: suffix.into(),
            status: StatusCode::from_u16(status).unwrap(),
            body,
            gate,
        });
    }
}
fn problem(code: InternalErrorCode) -> Response {
    (
        StatusCode::from_u16(code.status()).unwrap(),
        Json(InternalProblem::new(code, None)),
    )
        .into_response()
}
fn not_bound(profile: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(InternalProblem::new(InternalErrorCode::RunnerNotBound, None).with_profile(profile)),
    )
        .into_response()
}
fn pairing_problem(code: PairingErrorCode) -> Response {
    (
        StatusCode::from_u16(code.status()).unwrap(),
        Json(PairingProblem::new(code, None)),
    )
        .into_response()
}
async fn pairing_route(shared: &Arc<Mutex<Data>>, route: &str, body: Value) -> Response {
    use wrapt_runner_pairing::{ClaimRequest, StatusRequest, verify_claim, verify_status};
    #[allow(clippy::disallowed_methods)]
    let now = std::time::SystemTime::now();
    match route {
        "claim" => {
            let Ok(request) = serde_json::from_value::<ClaimRequest>(body) else {
                return pairing_problem(PairingErrorCode::InvalidRequest);
            };
            if verify_claim(&request, now).is_err() {
                return pairing_problem(PairingErrorCode::PairingTokenInvalid);
            }
            let (delay, id, link) = {
                let mut d = shared.lock().unwrap();
                let p = &mut d.pairing;
                if p.refuse_claims {
                    drop(d);
                    return pairing_problem(PairingErrorCode::PairingTokenInvalid);
                }
                p.key = Some(request.machine_key.clone());
                p.claims.push(request);
                p.claims_seen += 1;
                let delay = if p.claims_seen == 1 {
                    p.first_claim_delay
                } else {
                    None
                };
                (delay, p.pairing_id.clone(), p.claim_link.clone())
            };
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
            Json(PairingClaimResponse {
                pairing_id: id,
                state: "pending".into(),
                link,
            })
            .into_response()
        }
        "status" => {
            let Ok(request) = serde_json::from_value::<StatusRequest>(body) else {
                return pairing_problem(PairingErrorCode::InvalidRequest);
            };
            let (answer, key) = {
                let mut d = shared.lock().unwrap();
                d.pairing.statuses.push(request.clone());
                (d.pairing.status.clone(), d.pairing.key.clone())
            };
            if matches!(answer, StatusAnswer::Unknown) {
                return pairing_problem(PairingErrorCode::UnknownPairing);
            }
            let Some(key) = key else {
                return pairing_problem(PairingErrorCode::PairingSignatureInvalid);
            };
            if verify_status(&request, &key, now).is_err() {
                return pairing_problem(PairingErrorCode::PairingSignatureInvalid);
            }
            let state = |state| wrapt_runner_pairing::StatusResponse {
                state,
                profile: None,
                token: None,
                core_url: None,
                thread_core_url: None,
                thread_console_addr: None,
            };
            use wrapt_runner_pairing::PairingState as P;
            let response = match answer {
                StatusAnswer::Pending | StatusAnswer::Unknown => state(P::Pending),
                StatusAnswer::Cancelled => state(P::Cancelled),
                StatusAnswer::Replaced => state(P::Replaced),
                StatusAnswer::Confirmed(r) => r,
            };
            let mut reply = Json(response).into_response();
            reply
                .headers_mut()
                .insert("cache-control", "no-store".parse().unwrap());
            reply
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}
fn reply(status: StatusCode, body: Value) -> Response {
    if status == StatusCode::NO_CONTENT {
        status.into_response()
    } else {
        (status, Json(body)).into_response()
    }
}
#[allow(clippy::disallowed_methods)] // the real clock: the check mirrors the core's verifier
async fn handler(State(shared): State<Arc<Mutex<Data>>>, request: Request<Body>) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let query = request.uri().query().unwrap_or_default().to_string();
    let key = request
        .headers()
        .get(IDEMPOTENCY_KEY)
        .map(|v| v.to_str().unwrap().to_string());
    let proof = request
        .headers()
        .get("wrapt-runner-proof")
        .map(|v| v.to_str().unwrap().to_string());
    let body = to_bytes(request.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let body: Value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    };
    if let Some(route) = path.strip_prefix("/api/internal/runner-pairing/v1/") {
        return pairing_route(&shared, route, body).await;
    }
    let scripted = {
        let mut d = shared.lock().unwrap();
        let stale_proof = d.check_proof_time
            && proof.as_deref().is_none_or(|header| {
                let t = header
                    .split(' ')
                    .find_map(|part| part.strip_prefix("t="))
                    .and_then(|t| t.parse::<i64>().ok());
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs()
                    .cast_signed();
                t.is_none_or(|t| (now - t).abs() > 300)
            });
        d.requests.push(Recorded {
            method: method.clone(),
            path: path.clone(),
            query: query.clone(),
            key: key.clone(),
            body: body.clone(),
            proof,
        });
        if stale_proof {
            return problem(InternalErrorCode::RunnerProofInvalid);
        }
        let index = d
            .scripted
            .iter()
            .position(|s| s.method == method && path.ends_with(&s.suffix));
        index.and_then(|i| d.scripted.remove(i))
    };
    if let Some(scripted) = scripted {
        if let Some(gate) = scripted.gate {
            gate.acquire().await.unwrap().forget();
        }
        return reply(scripted.status, scripted.body);
    }
    let mut d = shared.lock().unwrap();
    if d.token_revoked {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if d.failures.front().is_some_and(|(p, _)| path.ends_with(p)) {
        let (_, code) = d.failures.pop_front().unwrap();
        return problem(code);
    }
    if path == paths::full(paths::TUNNEL_IDENTITIES) {
        if d.tunnel_replays > 0 {
            d.tunnel_replays -= 1;
            return reply(
                StatusCode::CONFLICT,
                serde_json::json!({"code": "conflict", "completed_status": 200}),
            );
        }
        if let Some(k) = key.as_ref()
            && !d.tunnel_keys.insert(k.clone())
        {
            return reply(
                StatusCode::CONFLICT,
                serde_json::json!({"code": "conflict", "completed_status": 200}),
            );
        }
        let Some(ca) = d.tunnel_ca.clone() else {
            return problem(InternalErrorCode::TunnelUnavailable);
        };
        let request: TunnelIdentityRequest = serde_json::from_value(body.clone()).unwrap();
        let thread = d
            .commands
            .get(&request.sandbox)
            .map_or_else(|| "TH-1".to_owned(), |c| c.thread.clone());
        let identity =
            wrapt_tunnel_api::TunnelIdentity::new(request.sandbox, thread, request.machine)
                .unwrap();
        let issued = ca
            .issue_client(&identity, "2026-10-26T12:00:00Z".parse().unwrap())
            .unwrap();
        return Json(TunnelIdentityResponse {
            ca_pem: ca.cert_pem(),
            cert_pem: issued.cert_pem,
            key_pem: issued.key_pem,
        })
        .into_response();
    }
    if path == "/api/internal/console/ssh-ca" {
        return match d.ssh_status {
            Some(s) => s.into_response(),
            None => {
                Json(serde_json::json!({"public_key":"ssh-ed25519 fictional-ca"})).into_response()
            }
        };
    }
    if let Some(name) = path.strip_prefix("/api/internal/sandbox/runners/") {
        let bare = name.strip_suffix(":announce").unwrap_or(name);
        if d.unbound.contains(bare) {
            return not_bound(bare);
        }
        if let Some((profile, secret)) = name.split_once("/secrets/") {
            if d.retired.contains(profile) {
                return problem(InternalErrorCode::RunnerRetired);
            }
            // The real route never takes a lease: it only reads the holder.
            let owner = reqwest::Url::parse(&format!("http://core.example/?{query}"))
                .unwrap()
                .query_pairs()
                .find(|(k, _)| k == "owner")
                .map_or_else(|| "legacy:service".to_owned(), |(_, v)| v.into_owned());
            if let Some(holder) = d.held.get(profile)
                && *holder != owner
            {
                return problem(InternalErrorCode::RunnerOwned);
            }
            if let Some(left) = d.owned_for.get_mut(profile)
                && *left > 0
            {
                *left -= 1;
                return problem(InternalErrorCode::RunnerOwned);
            }
            let referenced = d.profiles.get(profile).is_some_and(|v| {
                v.secret_refs
                    .as_object()
                    .is_some_and(|o| o.values().any(|r| r == &format!("store:{secret}")))
            });
            return match d.secrets.get(&format!("{profile}/{secret}")) {
                Some(value) if referenced => {
                    Json(serde_json::json!({"value": value})).into_response()
                }
                _ => problem(InternalErrorCode::NotFound),
            };
        }
        if let Some(name) = name.strip_suffix(":release") {
            let release: RunnerRelease = serde_json::from_value(body.clone()).unwrap();
            let (released, wait_ms) = match release.locked_at {
                Some(_) => d.release_answers.pop_front().unwrap_or_default(),
                None => Default::default(),
            };
            d.releases.push((name.into(), release));
            if released {
                d.held.remove(name);
            }
            let now = d.release_now.into();
            return Json(RunnerReleased {
                now,
                released,
                wait_ms,
            })
            .into_response();
        }
        if let Some(name) = name.strip_suffix(":rebind") {
            let holder = d.leases.get(name).map(|(owner, _)| owner.clone());
            d.rebinds.push((name.into(), body.clone(), holder.clone()));
            let from = body["from"].as_str().unwrap_or_default();
            let to = body["to"].as_str().unwrap_or_default();
            let incarnation = body["incarnation"].as_str().unwrap_or_default();
            if d.refuse_rebind
                || holder.as_deref() != Some(incarnation)
                || d.recorded_identity.get(name).map(String::as_str) != Some(from)
            {
                return problem(InternalErrorCode::RunnerIdentityChanged);
            }
            d.recorded_identity.insert(name.into(), to.into());
            let epoch = d.leases.get(name).map(|(_, e)| *e);
            return Json(RunnerProfileView {
                name: name.into(),
                kind: "host".into(),
                config: serde_json::json!({}),
                secret_refs: serde_json::json!({}),
                capabilities: serde_json::json!({}),
                backend_identity: Some(to.into()),
                enabled: true,
                implicit: true,
                cross_thread: "shared".into(),
                acknowledgement_missing: false,
                epoch,
                version: 1,
            })
            .into_response();
        }
        if let Some(name) = name.strip_suffix(":announce") {
            let announce: RunnerAnnounce = serde_json::from_value(body.clone()).unwrap();
            d.announces.push((name.into(), announce.clone()));
            if d.replay_conflict
                && let Some(k) = key.as_ref()
                && d.cache.contains_key(k)
            {
                return reply(
                    StatusCode::CONFLICT,
                    serde_json::json!({"code": "conflict", "completed_status": 200}),
                );
            }
            if d.retired.contains(name) {
                return problem(InternalErrorCode::RunnerRetired);
            }
            if d.identity_conflict.contains(name)
                || d.recorded_identity
                    .get(name)
                    .is_some_and(|recorded| *recorded != announce.backend_identity)
            {
                return problem(InternalErrorCode::RunnerIdentityChanged);
            }
            let epoch = d.leases.get(name).map(|(_, e)| *e);
            if let Some(k) = key.as_ref() {
                d.cache.insert(
                    k.clone(),
                    (path.clone(), body.clone(), StatusCode::OK, Value::Null),
                );
            }
            return Json(RunnerProfileView {
                name: name.into(),
                kind: announce.kind,
                config: serde_json::json!({}),
                secret_refs: serde_json::json!({}),
                capabilities: announce.capabilities,
                backend_identity: Some(announce.backend_identity),
                enabled: true,
                implicit: true,
                cross_thread: "shared".into(),
                acknowledgement_missing: false,
                epoch,
                version: 1,
            })
            .into_response();
        }
        if d.retired.contains(name) {
            return problem(InternalErrorCode::RunnerRetired);
        }
        return match d.profiles.get(name) {
            Some(view) => Json(view.clone()).into_response(),
            None => problem(InternalErrorCode::NotFound),
        };
    }
    if path == paths::full(paths::COMMANDS) {
        let pairs: Vec<(String, String)> =
            reqwest::Url::parse(&format!("http://core.example/?{query}"))
                .unwrap()
                .query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
        let get = |key: &str| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        let runners: Vec<String> = get("runner")
            .map(|r| r.split(',').map(str::to_owned).collect())
            .unwrap_or_else(|| vec!["default".into()]);
        if let Some(name) = runners.iter().find(|r| d.unbound.contains(*r)) {
            return not_bound(name);
        }
        let retired: Vec<String> = runners
            .iter()
            .filter(|r| d.retired.contains(*r))
            .cloned()
            .collect();
        let runners: Vec<String> = runners
            .into_iter()
            .filter(|r| !d.retired.contains(r))
            .collect();
        let mut epochs = BTreeMap::new();
        let mut changed = false;
        if let Some(owner) = get("owner") {
            if runners
                .iter()
                .any(|r| d.held.get(r).is_some_and(|holder| *holder != owner))
            {
                return problem(InternalErrorCode::RunnerOwned);
            }
            for runner in &runners {
                let epoch = match d.leases.get(runner) {
                    Some((held_by, epoch)) if *held_by == owner => *epoch,
                    other => {
                        changed = true;
                        other.map_or(1, |(_, epoch)| epoch + 1)
                    }
                };
                d.leases.insert(runner.clone(), (owner.clone(), epoch));
                epochs.insert(runner.clone(), epoch);
            }
        }
        let commands = d
            .commands
            .values()
            .filter(|c| !wrapt_sandbox::control::planner::converged(c))
            .filter(|c| {
                d.ignore_runner_filter
                    || runners
                        .iter()
                        .any(|r| r == c.runner.as_deref().unwrap_or("default"))
            })
            .cloned()
            .collect::<Vec<_>>();
        let cursor = serde_json::to_string(&commands).unwrap();
        if retired.is_empty()
            && !changed
            && (commands.is_empty() || get("after").is_some_and(|after| after == cursor))
        {
            return StatusCode::NO_CONTENT.into_response();
        }
        return Json(CommandsResponse {
            epochs,
            commands,
            cursor,
            retired,
        })
        .into_response();
    }
    if method == Method::POST {
        let Some(key) = key.as_ref() else {
            return problem(InternalErrorCode::IdempotencyKeyRequired);
        };
        // The core's idempotency layer (wrapt-http) rejects a key that is not 1 to 64 visible
        // ASCII characters before any handler runs.
        if !(1..=64).contains(&key.len()) || !key.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
            return reply(
                StatusCode::BAD_REQUEST,
                serde_json::json!({
                    "code": "malformed_request",
                    "detail": "Idempotency-Key must be one value of 1 to 64 visible ASCII characters."
                }),
            );
        }
        if let Some((old_path, old, status, value)) = d.cache.get(key) {
            // wrapt-http: the same key with another path or body is 422 idempotency_key_reused.
            if old_path != &path || old != &body {
                return reply(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    serde_json::json!({"code": "idempotency_key_reused"}),
                );
            }
            if d.replay_conflict {
                return reply(
                    StatusCode::CONFLICT,
                    serde_json::json!({"code": "conflict", "completed_status": status.as_u16()}),
                );
            }
            return reply(*status, value.clone());
        }
    }
    let suffix = path
        .strip_prefix("/api/internal/sandbox/")
        .unwrap_or_default();
    let id = if suffix.starts_with("credentials/") {
        body["sandbox"].as_str().unwrap_or_default()
    } else {
        suffix.split('/').next().unwrap_or_default()
    };
    let Some(mut c) = d.commands.get(id).cloned() else {
        return problem(InternalErrorCode::NotFound);
    };
    // The real routes of one sandbox authorize the account for that sandbox's profile first
    // (`authorize_sandbox`), so a profile this account lost answers `runner_not_bound` here too:
    // a worker that reads the sandbox cannot act on a command of an unbound profile.
    if d.unbound.contains(c.runner.as_deref().unwrap_or("default")) {
        return not_bound(c.runner.as_deref().unwrap_or("default"));
    }
    if let Some(epoch) = body.get("epoch").and_then(Value::as_u64)
        && d.leases
            .get(c.runner.as_deref().unwrap_or("default"))
            .is_some_and(|(_, current)| epoch < *current)
    {
        return problem(InternalErrorCode::StaleEpoch);
    }
    let generation = body.get("generation").and_then(Value::as_u64).or_else(|| {
        query
            .split('&')
            .find_map(|s| s.strip_prefix("generation=").and_then(|v| v.parse().ok()))
    });
    let state_key = path.ends_with("/state").then(|| {
        let r: StateReport = serde_json::from_value(body.clone()).unwrap();
        format!(
            "{id}|{}|{}|{}|{}",
            r.generation,
            r.transition.as_str(),
            r.attempt,
            r.state
        )
    });
    if let Some(k) = state_key.as_ref()
        && let Some(ack) = d.reports.get(k)
    {
        let mut a = ack.clone();
        a.duplicate = true;
        return Json(a).into_response();
    }
    if !path.ends_with("/events") && generation.is_some_and(|g| g != c.generation) {
        return problem(InternalErrorCode::StaleGeneration);
    }
    if (path.ends_with("/limits") && body["lease_fence"].as_u64() != Some(d.fence))
        || (path.ends_with(":writeBack")
            && (body["fence"].as_u64() != Some(d.fence)
                || !path.ends_with(&format!("/{}:writeBack", d.credential))))
    {
        return problem(InternalErrorCode::LeaseMoved);
    }
    let (status, value) = if suffix == id {
        c.binding = None;
        (StatusCode::OK, serde_json::to_value(c.clone()).unwrap())
    } else if path.ends_with("/binding") {
        let mut b = c.binding.clone().unwrap_or_else(super::fixtures::binding);
        b.generation = c.generation;
        (StatusCode::OK, serde_json::to_value(b).unwrap())
    } else if path.ends_with("/state") {
        let r: StateReport = serde_json::from_value(body.clone()).unwrap();
        c.state = r.state;
        c.attempt = r.attempt;
        if let Some(m) = r.machine {
            c.machine = Some(m);
        }
        if matches!(
            r.state,
            S::SuspendedHot | S::SuspendedCold | S::Terminated | S::Failed
        ) || (r.transition == Transition::Terminate && r.error.is_none())
        {
            c.machine = None;
        }
        if let Some(w) = r.workspace_ref {
            c.workspace_ref = Some(w);
        }
        if let Some(s) = r.snapshot_ref {
            c.snapshot_ref = Some(s);
        }
        if r.error.is_none() {
            if r.transition == Transition::DeleteWorkspace {
                c.workspace_ref = None;
            }
            if r.transition == Transition::DeleteSnapshot {
                c.snapshot_ref = None;
            }
        }
        if matches!(r.state, S::SuspendedHot | S::SuspendedCold) && c.desired == D::Running {
            c.desired = D::Suspended;
            c.generation += 1;
        }
        let a = StateAck {
            generation: c.generation,
            desired: c.desired,
            duplicate: false,
        };
        d.commands.insert(id.into(), c);
        d.reports.insert(state_key.unwrap(), a.clone());
        (StatusCode::OK, serde_json::to_value(a).unwrap())
    } else if path.ends_with("/seat") {
        let query_url = reqwest::Url::parse(&format!("http://core.example/?{query}")).unwrap();
        let fence = query_url
            .query_pairs()
            .find(|(k, _)| k == "fence")
            .and_then(|(_, v)| v.parse::<u64>().ok());
        if fence != Some(d.fence) {
            return problem(InternalErrorCode::LeaseMoved);
        }
        (
            StatusCode::OK,
            serde_json::to_value(SeatDelivery {
                lease_id: wrapt_threads_api::LeaseId::from_uuid(uuid::Uuid::nil()),
                fence: d.fence,
                credential_id: wrapt_threads_api::CredentialId::from_uuid(d.credential),
                credential_type: wrapt_threads_api::CredentialType::ClaudeOauthToken,
                secret: SeatSecret::new("fictional-seat"),
                login_revision: 1,
            })
            .unwrap(),
        )
    } else if path.ends_with("/credentials") {
        (
            StatusCode::OK,
            serde_json::to_value(SandboxCredentials {
                agent: AgentCredential {
                    grant_id: "fictional-grant".into(),
                    token: SeatSecret::new("fictional-agent-token"),
                    expires_at: "2026-10-26T12:30:00Z".parse().unwrap(),
                    refresh_after: "2026-10-26T12:15:00Z".parse().unwrap(),
                },
                github: None,
                github_denied: vec![],
                github_public_read_only: Vec::new(),
                credentials: Default::default(),
            })
            .unwrap(),
        )
    } else if path.ends_with(":writeBack") {
        let _: WriteBack = serde_json::from_value(body.clone()).unwrap();
        (
            StatusCode::OK,
            serde_json::to_value(WriteBackAck {
                credential_id: wrapt_threads_api::CredentialId::from_uuid(d.credential),
                stored: true,
            })
            .unwrap(),
        )
    } else if path.ends_with("/session-archive") && method == Method::POST {
        let part: SessionArchivePart = serde_json::from_value(body.clone()).unwrap();
        let complete = part.part + 1 == part.parts;
        (
            StatusCode::OK,
            serde_json::to_value(SessionArchivePartAck {
                complete,
                stored: complete,
                sha256: part.sha256,
            })
            .unwrap(),
        )
    } else if path.ends_with("/steps") {
        let r: StepReport = serde_json::from_value(body.clone()).unwrap();
        (
            StatusCode::OK,
            serde_json::to_value(StepAck {
                recorded: r.steps.len() as u64,
            })
            .unwrap(),
        )
    } else if path.ends_with("/repo-config") {
        let r: RepoConfig = serde_json::from_value(body.clone()).unwrap();
        (
            StatusCode::OK,
            serde_json::to_value(RepoConfigAck {
                updated: r.repos.len() as u64,
            })
            .unwrap(),
        )
    } else if path.ends_with("/driver-commands") {
        (
            StatusCode::OK,
            serde_json::to_value(DriverCommandsResponse { commands: vec![] }).unwrap(),
        )
    } else if path.ends_with(":ack") {
        let _: DriverCommandAck = serde_json::from_value(body.clone()).unwrap();
        (StatusCode::NO_CONTENT, Value::Null)
    } else if path.ends_with("/events") {
        let b: EventBatch = serde_json::from_value(body.clone()).unwrap();
        (
            StatusCode::OK,
            serde_json::to_value(EventBatchAck {
                assigned: b
                    .events
                    .iter()
                    .enumerate()
                    .map(|(i, e)| AssignedSeq {
                        event_id: e.event_id,
                        seq: (!e.kind.as_str().ends_with(".delta")).then_some(i as u64 + 1),
                    })
                    .collect(),
                stale: b.generation != c.generation,
            })
            .unwrap(),
        )
    } else if path.ends_with("/limits") {
        let _: LimitReport = serde_json::from_value(body.clone()).unwrap();
        (
            StatusCode::OK,
            serde_json::to_value(LimitAck {
                cooling: false,
                rotated: false,
                waiting_until: None,
            })
            .unwrap(),
        )
    } else {
        return problem(InternalErrorCode::NotFound);
    };
    if let Some(k) = key {
        d.cache.insert(k, (path, body, status, value.clone()));
    }
    reply(status, value)
}
