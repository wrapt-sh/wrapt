//! The routes of the internal sandbox API on the sandbox listener (plan D4). Mounted under
//! `/api/internal` by the composition root (`AppBuilder::internal_routes_with`); not in the
//! public OpenAPI document.
//!
//! # Who may call
//!
//! A **service account holding `sandbox:admin` that is also listed** in
//! `[threads] control_plane_accounts` (by name), or the managed local runner's account (by id,
//! while `threads.local_runner` is on). The egress tier's account (AG3), an agent token, a
//! personal access token or an unlisted account is `403`; with an empty list every route is
//! `403`. While `threads.enabled` is off every route is `503`.
//!
//! # Routes
//!
//! See `wrapt_threads_api::internal` for the bodies. Two templates carry an action after the
//! parameter (`/credentials/{id}:writeBack`, `/driver-commands/{seq}:ack`); the path parameter is
//! the whole segment (`<id>:writeBack`, `<seq>:ack`), because the router cannot match a literal
//! after a parameter (the platform's action rewrite does not run for internal routes). A segment
//! without the right action is `404`.

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequest, OriginalUri, Path, Query, Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use uuid::Uuid;
use wrapt_core::principal::{ModuleName, PrincipalKind, ScopeLevel};
use wrapt_http::idempotency::{ClaimAdmitter, NotAdmitted, OmitStoredBody};
use wrapt_runner_pairing::{PROOF_HEADER, ProofCheck, verify_proof};
use wrapt_threads_api::internal::{
    CommandsQuery, CredentialsQuery, DriverCommandAck, DriverCommandsQuery, EventBatch,
    InternalErrorCode, LimitReport, RepoConfig, RunnerAnnounce, RunnerRebind, RunnerRelease,
    RunnerSecretQuery, SeatQuery, SessionArchivePart, SessionArchiveQuery, SkillQuery, StateReport,
    StepReport, TunnelIdentityRequest, WriteBack, paths,
};
use wrapt_threads_api::{CredentialId, RunnerPairingState, ThreadsError};

use super::{InternalError, system};
use crate::{ENABLED, ThreadsDeps};

/// Decides whether a service account (by name and id) is a control-plane account: the
/// `[threads] control_plane_accounts` list by name, and the managed local runner's account by
/// **id** while the guarded setting is on (OV2).
pub type ControlPlane = Arc<dyn Fn(&str, Uuid) -> bool + Send + Sync>;

#[derive(Clone)]
struct RouteState {
    deps: ThreadsDeps,
    allow: ControlPlane,
}

impl IntoResponse for InternalError {
    fn into_response(self) -> Response {
        let problem = self.problem();
        let status =
            StatusCode::from_u16(problem.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut response = (status, Json(problem)).into_response();
        response.headers_mut().insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        response
    }
}

/// The router, relative to `/api/internal`. `allow` is the control-plane account list.
pub fn router(deps: ThreadsDeps, allow: ControlPlane) -> Router {
    let state = RouteState { deps, allow };
    routes()
        .layer(from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

/// The same routes for tests: the caller is the named control-plane account (no token, no
/// listing), so a test can act as several accounts without the platform's authentication.
/// Never mounted by the composition root.
#[doc(hidden)]
pub fn router_as(deps: ThreadsDeps, account: &str, account_id: Uuid) -> Router {
    let state = RouteState {
        deps,
        allow: Arc::new(|_, _| true),
    };
    let name = account.to_owned();
    routes()
        .layer(axum::middleware::from_fn(
            move |mut request: Request, next: Next| {
                let name = name.clone();
                async move {
                    request.extensions_mut().insert(Account(name));
                    request.extensions_mut().insert(AccountId(account_id));
                    next.run(request).await
                }
            },
        ))
        .with_state(state)
}

/// As [`router_as`] for a **service account** the platform authenticated, so a test runs the real
/// guard decision (`allow`, then the paired runner path with its proof) without the platform's
/// authentication. The account is named by `account` and `account_id`; `allow` is the
/// control-plane list. Mount it under `/api/internal` (`Router::nest`) to sign the full path.
/// Never mounted by the composition root.
#[doc(hidden)]
pub fn router_as_service_account(
    deps: ThreadsDeps,
    allow: ControlPlane,
    account: &str,
    account_id: Uuid,
) -> Router {
    let state = RouteState { deps, allow };
    let name = account.to_owned();
    routes()
        .layer(from_fn_with_state(
            state.clone(),
            move |State(s): State<RouteState>, request: Request, next: Next| {
                let name = name.clone();
                async move {
                    let on = s.deps.settings.is_on(&ENABLED, system(&s.deps).principal());
                    admit(s, on, account_id, name, request, next).await
                }
            },
        ))
        .with_state(state)
}

fn routes() -> Router<RouteState> {
    Router::new()
        .route(paths::COMMANDS, get(commands))
        // `/sandbox/runners/{name}`: GET the profile; POST `<name>:announce`, `<name>:rebind` or
        // `<name>:release`.
        .route(paths::RUNNER, get(runner).post(runner_action))
        .route(paths::RUNNER_SECRET, get(runner_secret))
        .route(paths::SANDBOX, get(one))
        .route(paths::STATE, post(state_report))
        .route(paths::STEPS, post(steps))
        .route(paths::BINDING, get(binding))
        .route(paths::REPO_CONFIG, post(repo_config))
        .route(paths::SEAT, get(seat))
        .route(paths::CREDENTIALS, get(credentials))
        .route(paths::SKILL, get(skill))
        .route(paths::HARNESS_SKILL, get(harness_skill))
        // `/sandbox/credentials/{id}:writeBack`: the segment is `<id>:writeBack`.
        .route("/sandbox/credentials/{id}", post(write_back))
        .route(paths::DRIVER_COMMANDS, get(driver_commands))
        // `/sandbox/{id}/driver-commands/{seq}:ack`: the segment is `<seq>:ack`.
        .route("/sandbox/{id}/driver-commands/{seq}", post(ack))
        .route(paths::EVENTS, post(events))
        .route(paths::LIMITS, post(limits))
        .route(
            paths::SESSION_ARCHIVE,
            get(session_archive).post(store_session_archive),
        )
        .route(paths::TUNNEL_IDENTITIES, post(tunnel_identities))
}

fn forbidden(detail: &str) -> Response {
    refused(InternalError::new(InternalErrorCode::Forbidden, detail))
}

/// A refusal of the guard, before the handler ran: marked [`NotAdmitted`], so the idempotency
/// layer releases the request's key instead of storing the refusal.
fn refused(error: InternalError) -> Response {
    let mut response = error.into_response();
    response.extensions_mut().insert(NotAdmitted);
    response
}

/// Only a listed control-plane service account holding `sandbox:admin` passes, or a **paired**
/// runner's account whose pairing an administrator confirmed and whose request carries a valid
/// `Wrapt-Runner-Proof` (OV4b, plan D6).
async fn guard(
    State(s): State<RouteState>,
    auth: wrapt_http::Auth,
    request: Request,
    next: Next,
) -> Response {
    let who = auth.0;
    let principal = &who.principal;
    let scoped = principal.kind == PrincipalKind::ServiceAccount
        && "sandbox".parse::<ModuleName>().is_ok_and(|module| {
            principal
                .scopes
                .as_ref()
                .is_some_and(|scopes| scopes.grants_module(module, ScopeLevel::Admin))
        });
    if !scoped {
        return forbidden("the internal sandbox API is for the control plane's service account");
    }
    let cx = system(&s.deps);
    let Ok(account) = s
        .deps
        .identity
        .service_accounts()
        .account_of_token(&cx, who.credential_id)
        .await
    else {
        return InternalError::from(ThreadsError::Unavailable).into_response();
    };
    let Some((account_id, name)) = account else {
        return forbidden("this service account is not a control-plane account");
    };
    let on = s.deps.settings.is_on(&ENABLED, principal);
    admit(s, on, account_id, name, request, next).await
}

/// What the guard decides once the account behind the token is known: a listed control-plane
/// account passes; a paired runner's account passes only when its pairing is confirmed and the
/// request is signed by the recorded key; anything else is `403`. Shared by the real guard and the
/// test router ([`router_as_service_account`]).
async fn admit(
    s: RouteState,
    enabled: bool,
    account_id: Uuid,
    name: String,
    mut request: Request,
    next: Next,
) -> Response {
    let mut paired = None;
    if !(s.allow)(&name, account_id) {
        let uri = request
            .extensions()
            .get::<OriginalUri>()
            .map_or_else(|| request.uri().clone(), |o| o.0.clone());
        let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
        let method = request.method().as_str().to_owned();
        let header = request
            .headers()
            .get(PROOF_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let link = request
            .extensions()
            .get::<crate::runner::link::LinkCaller>()
            .map(|c| c.pairing);
        match check_paired(&s.deps, account_id, link, &method, &path, header.as_deref()).await {
            Ok(row) => {
                paired = Some(Paired {
                    pairing_id: row.id,
                    profile: row.profile.clone(),
                });
            }
            Err(e) => return refused(e),
        }
    }
    if !enabled {
        return InternalError::from(ThreadsError::Disabled).into_response();
    }
    request.extensions_mut().insert(Account(name));
    request.extensions_mut().insert(AccountId(account_id));
    if let Some(paired) = paired {
        request.extensions_mut().insert(paired);
    }
    next.run(request).await
}

/// The paired path of the guard: the account must have a pairing an administrator confirmed
/// (`runner_unconfirmed` while pending, `forbidden` for any other state or no pairing), and the
/// request must carry a valid `Wrapt-Runner-Proof` over `method` and the **full** `path`.
///
/// `link` is the pairing of the link the request came over (`None` off the link). A request over
/// the link of **another** pairing than the account's is `404 not_found`, what an unknown sandbox
/// answers, decided from the same row read and before the state and the proof are looked at (RS3
/// D1).
async fn check_paired(
    deps: &ThreadsDeps,
    account_id: Uuid,
    link: Option<Uuid>,
    method: &str,
    path: &str,
    header: Option<&str>,
) -> Result<crate::runner::pairing::PairingRow, InternalError> {
    let row = crate::runner::pairing::of_account(deps, account_id)
        .await
        .map_err(InternalError::from)?;
    let Some(row) = row else {
        return Err(InternalError::new(
            InternalErrorCode::Forbidden,
            "this service account is not a control-plane account",
        ));
    };
    if let Some(refusal) = other_pairings_link(deps, link, &row) {
        return Err(refusal);
    }
    match RunnerPairingState::parse(&row.state) {
        Some(RunnerPairingState::Confirmed) => {}
        Some(RunnerPairingState::Pending) => {
            return Err(InternalError::new(
                InternalErrorCode::RunnerUnconfirmed,
                "an administrator has not confirmed this machine's fingerprint yet",
            ));
        }
        _ => {
            return Err(InternalError::new(
                InternalErrorCode::Forbidden,
                "this service account is not a control-plane account",
            ));
        }
    }
    check_proof(deps, &row, method, path, header).await?;
    Ok(row)
}

/// The refusal of a paired account's request that came over the link of **another** pairing than
/// the account's (RS3 D1), or `None`. The one function the guard and [`LinkAdmission`] share. It
/// is the problem an unknown sandbox gets; the mismatch is logged once per account a minute.
fn other_pairings_link(
    deps: &ThreadsDeps,
    link: Option<Uuid>,
    row: &crate::runner::pairing::PairingRow,
) -> Option<InternalError> {
    let link = link.filter(|link| *link != row.id)?;
    if link_mismatch_due(row.account_id, system(deps).now().as_jiff().as_second()) {
        tracing::warn!(
            account = %row.account_name,
            pairing = %row.id,
            link = %link,
            "a paired runner's account was used over another pairing's link"
        );
    }
    Some(InternalError::from(ThreadsError::NotFound))
}

/// One `warn` per account per minute (as [`proof_audit_due`], with its own map).
pub(crate) fn link_mismatch_due(account: Uuid, now: i64) -> bool {
    static LAST: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<Uuid, i64>>> =
        std::sync::OnceLock::new();
    let mut last = LAST
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match last.get(&account) {
        Some(&at) if now - at < 60 => false,
        _ => {
            last.insert(account, now);
            true
        }
    }
}

/// The idempotency layer's check before it claims a key: the hub inserts it into
/// every request it serves over `Control` and `ThreadCore`. A service account whose pairing is
/// not the link's is refused with [`other_pairings_link`]'s answer, so a completed `POST` of the
/// account is never replayed over another link and the key stays unused. Everyone else goes on:
/// the guard decides. A failed lookup is refused with the threads `503`: fail closed.
pub(crate) struct LinkAdmission {
    pub(crate) deps: ThreadsDeps,
}

impl ClaimAdmitter for LinkAdmission {
    fn admit<'a>(
        &'a self,
        caller: &'a wrapt_core::auth::Authenticated,
        extensions: &'a axum::http::Extensions,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<Response>> + Send + 'a>> {
        Box::pin(async move {
            let link = extensions.get::<crate::runner::link::LinkCaller>()?.pairing;
            if caller.principal.kind != PrincipalKind::ServiceAccount {
                return None;
            }
            let cx = system(&self.deps);
            // A failed lookup refuses (503): no claim and no replay, so a completed request of
            // another pairing is never answered over this link.
            let unavailable = |what: &str, error: &dyn std::fmt::Display| {
                tracing::warn!(%error, "link admission: {what} lookup failed; refusing");
                Some(refused(InternalError::from(ThreadsError::Unavailable)))
            };
            let account = match self
                .deps
                .identity
                .service_accounts()
                .account_of_token(&cx, caller.credential_id)
                .await
            {
                Ok(account) => account,
                Err(error) => return unavailable("account", &error),
            };
            let (account_id, _) = account?;
            let row = match crate::runner::pairing::of_account(&self.deps, account_id).await {
                Ok(row) => row,
                Err(error) => return unavailable("pairing", &error),
            };
            let row = row?;
            other_pairings_link(&self.deps, Some(link), &row).map(refused)
        })
    }
}

/// Whether the caller is a **confirmed paired runner's** service account whose request carries a
/// valid `Wrapt-Runner-Proof`: exactly the paired path of the internal sandbox guard, for a route
/// the composition root serves outside it (OV4c D9: `GET /console/ssh-ca`). The principal must be
/// a service account holding `sandbox:admin`; `account_id` is the account behind the token and
/// `path_and_query` the full request target the machine signed. A listed control-plane account
/// is not admitted here.
///
/// `link` is the pairing of the link the request came over, if any: another pairing's is
/// `NotFound` (RS3 D1).
///
/// # Errors
/// `Forbidden`, `NotFound`, `RunnerUnconfirmed`, `RunnerKeyChanged`, `RunnerProofInvalid`,
/// `Unavailable` (the module is off).
pub async fn authorize_paired_runner(
    deps: &ThreadsDeps,
    principal: &wrapt_core::principal::Principal,
    account_id: Uuid,
    link: Option<Uuid>,
    method: &str,
    path_and_query: &str,
    proof: Option<&str>,
) -> Result<(), InternalError> {
    let scoped = principal.kind == PrincipalKind::ServiceAccount
        && "sandbox".parse::<ModuleName>().is_ok_and(|module| {
            principal
                .scopes
                .as_ref()
                .is_some_and(|scopes| scopes.grants_module(module, ScopeLevel::Admin))
        });
    if !scoped {
        return Err(InternalError::new(
            InternalErrorCode::Forbidden,
            "this route is for a paired runner's service account",
        ));
    }
    check_paired(deps, account_id, link, method, path_and_query, proof).await?;
    if !deps.settings.is_on(&ENABLED, principal) {
        return Err(ThreadsError::Disabled.into());
    }
    Ok(())
}

/// The last minute a failed proof of an account was audited, so a machine polling every second
/// with a bad key writes one row a minute.
fn proof_audit_due(account: Uuid, now: i64) -> bool {
    static LAST: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<Uuid, i64>>> =
        std::sync::OnceLock::new();
    let mut last = LAST
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match last.get(&account) {
        Some(&at) if now - at < 60 => false,
        _ => {
            last.insert(account, now);
            true
        }
    }
}

/// Verifies `Wrapt-Runner-Proof` over the **full** path the client requested (the router is
/// nested under `/api/internal`, so the request's own URI is stripped of it).
async fn check_proof(
    deps: &ThreadsDeps,
    row: &crate::runner::pairing::PairingRow,
    method: &str,
    path: &str,
    header: Option<&str>,
) -> Result<(), InternalError> {
    let now = system(deps).now();
    match verify_proof(
        header,
        &row.public_key,
        method,
        path,
        crate::runner::pairing::system_time(now),
    ) {
        ProofCheck::Valid => Ok(()),
        ProofCheck::OtherKey { fingerprint } => {
            crate::runner::pairing::audit_guard(
                deps,
                "threads.runner_key_mismatch",
                &row.profile,
                serde_json::json!({
                    "runner": row.profile,
                    "pairing": row.id.to_string(),
                    "recorded_fingerprint": row.fingerprint,
                    "presented_fingerprint": fingerprint,
                }),
            )
            .await;
            Err(InternalError::new(
                InternalErrorCode::RunnerKeyChanged,
                "the request is signed by another key than the one confirmed for this machine; pair it again",
            ))
        }
        ProofCheck::Invalid => {
            audit_invalid_proof(deps, row, now, None).await;
            Err(InternalError::new(
                InternalErrorCode::RunnerProofInvalid,
                "the request carries no valid Wrapt-Runner-Proof",
            ))
        }
        ProofCheck::OutsideWindow { offset_secs } => {
            audit_invalid_proof(deps, row, now, Some(offset_secs)).await;
            let (by, side) = if offset_secs >= 0 {
                (offset_secs, "ahead of")
            } else {
                (-offset_secs, "behind")
            };
            Err(InternalError::new(
                InternalErrorCode::RunnerProofInvalid,
                format!(
                    "this machine's clock is {by} seconds {side} Wrapt's; Wrapt accepts up to {}",
                    wrapt_runner_pairing::CLOCK_WINDOW_SECS
                ),
            ))
        }
    }
}

/// The throttled (once a minute per account) audit row of a refused proof; `clock_offset_secs`
/// is present when only the machine's clock was off (RS3 D3).
async fn audit_invalid_proof(
    deps: &ThreadsDeps,
    row: &crate::runner::pairing::PairingRow,
    now: wrapt_core::time::Timestamp,
    clock_offset_secs: Option<i64>,
) {
    if !proof_audit_due(row.account_id, now.as_jiff().as_second()) {
        return;
    }
    let mut details = serde_json::json!({
        "runner": row.profile,
        "pairing": row.id.to_string(),
        "fingerprint": row.fingerprint,
    });
    if let Some(offset) = clock_offset_secs {
        details["clock_offset_secs"] = offset.into();
    }
    crate::runner::pairing::audit_guard(
        deps,
        "threads.runner_proof_invalid",
        &row.profile,
        details,
    )
    .await;
}

/// The control-plane service account a request came from (set by [`guard`]).
#[derive(Clone)]
struct Account(String);

/// Its id, which the managed local runner's account is told apart by (set by [`guard`]).
#[derive(Clone, Copy)]
struct AccountId(uuid::Uuid);

/// Set by the guard for a request of a **paired** runner's account whose proof verified: the
/// pairing and the profile it created or adopted. Later checks (a paired account never claims an
/// unbound profile, never announces `host`) read it.
#[derive(Debug, Clone)]
#[allow(dead_code)] // the pairing and profile are read by later checks (audit, adoption)
pub(crate) struct Paired {
    pub(crate) pairing_id: Uuid,
    pub(crate) profile: String,
}

/// An extractor that proves the calling account is bound to the profile of the sandbox the path
/// names (`{id}`). It runs before the body and the query are read, so a refused call answers
/// `403` whatever it sent (`404`, as for an unknown sandbox, when the caller is a paired runner's
/// account and the sandbox is another runner's or a retired runner's: plan D1, ADR-0125 "RS2 as
/// built"). Every route with a sandbox in its path takes it as its first
/// argument; the route table test in `tests/threads/runner_binding.rs` covers each template.
struct SandboxScope;

impl axum::extract::FromRequestParts<RouteState> for SandboxScope {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        s: &RouteState,
    ) -> Result<Self, Self::Rejection> {
        let Path(params) =
            Path::<std::collections::HashMap<String, String>>::from_request_parts(parts, s)
                .await
                .map_err(IntoResponse::into_response)?;
        let Some(id) = params.get("id") else {
            return Err(not_found().into_response());
        };
        let Some(Account(account)) = parts.extensions.get::<Account>().cloned() else {
            return Err(forbidden("no control-plane account"));
        };
        crate::runner::binding::authorize_sandbox(
            &s.deps,
            &account,
            id,
            parts.extensions.get::<Paired>().is_some(),
        )
        .await
        .map_err(IntoResponse::into_response)?;
        Ok(Self)
    }
}

async fn runner(
    State(s): State<RouteState>,
    axum::Extension(Account(account)): axum::Extension<Account>,
    paired: Option<axum::Extension<Paired>>,
    Path(name): Path<String>,
) -> Result<Response, InternalError> {
    crate::runner::binding::authorize_profile(&s.deps, &account, &name, paired.is_none()).await?;
    Ok(Json(crate::runner::profile_view(&s.deps, &name).await?).into_response())
}

/// `POST /sandbox/runners/{name}:announce`, `:rebind` and `:release`: the segment is the whole
/// `{name}`.
async fn runner_action(
    State(s): State<RouteState>,
    account_id: axum::Extension<AccountId>,
    account_name: axum::Extension<Account>,
    paired: Option<axum::Extension<Paired>>,
    Path(segment): Path<String>,
    request: Request,
) -> Result<Response, InternalError> {
    if let Some(name) = segment.strip_suffix(":rebind") {
        let body = match Json::<RunnerRebind>::from_request(request, &s).await {
            Ok(Json(body)) => body,
            Err(rejection) => return Ok(rejection.into_response()),
        };
        let view = crate::runner::rebind(
            &s.deps,
            name,
            &body,
            &account_name.0.0,
            account_id.0.0,
            paired.is_some(),
        )
        .await?;
        return Ok(Json(view).into_response());
    }
    if let Some(name) = segment.strip_suffix(":release") {
        // Only the machine of a paired runner can know it, and it says so over its own link.
        let link = request
            .extensions()
            .get::<crate::runner::link::LinkCaller>();
        let Some(pairing) = paired.filter(|_| link.is_some()).map(|p| p.0.pairing_id) else {
            return Err(ThreadsError::Forbidden.into());
        };
        let body = match Json::<RunnerRelease>::from_request(request, &s).await {
            Ok(Json(body)) => body,
            Err(rejection) => return Ok(rejection.into_response()),
        };
        let account = &account_name.0.0;
        let answer = crate::runner::ended::release(&s.deps, name, &body, account, pairing).await?;
        return Ok(Json(answer).into_response());
    }
    let body = match Json::<RunnerAnnounce>::from_request(request, &s).await {
        Ok(Json(body)) => body,
        Err(rejection) => return Ok(rejection.into_response()),
    };
    announce(s, account_id, account_name, paired, &segment, body).await
}

async fn announce(
    s: RouteState,
    axum::Extension(AccountId(account)): axum::Extension<AccountId>,
    axum::Extension(Account(account_name)): axum::Extension<Account>,
    paired: Option<axum::Extension<Paired>>,
    segment: &str,
    body: RunnerAnnounce,
) -> Result<Response, InternalError> {
    let name = segment.strip_suffix(":announce").ok_or_else(not_found)?;
    let view =
        crate::runner::announce_for(&s.deps, name, &body, &account_name, paired.is_none()).await?;
    // The managed local runner's own announce is what makes it `running`; the stamp is the
    // announce time, never the profile's `updated_at`, and only the recorded account makes it.
    if name == crate::runner::local::MANAGED_PROFILE
        && crate::runner::local::accepts_account(&s.deps, account)
        && let Err(error) = crate::runner::local::record_announced(&s.deps).await
    {
        tracing::warn!(%error, "the managed local runner's announce could not be recorded");
    }
    // The same for the Lima runner: only its recorded account announcing its own profile.
    if name == crate::runner::lima::MANAGED_PROFILE
        && crate::runner::lima::accepts_account(&s.deps, account)
        && let Err(error) = crate::runner::lima::record_announced(&s.deps).await
    {
        tracing::warn!(%error, "the Lima runner's announce could not be recorded");
    }
    Ok(Json(view).into_response())
}

async fn runner_secret(
    State(s): State<RouteState>,
    axum::Extension(Account(account)): axum::Extension<Account>,
    paired: Option<axum::Extension<Paired>>,
    Path((name, secret)): Path<(String, String)>,
    Query(q): Query<RunnerSecretQuery>,
) -> Result<Response, InternalError> {
    let delivery = super::runner_secret(
        &s.deps,
        &name,
        &secret,
        q.owner.as_deref(),
        &account,
        paired.is_none(),
    )
    .await?;
    let mut response = Json(delivery).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

async fn commands(
    State(s): State<RouteState>,
    axum::Extension(Account(account)): axum::Extension<Account>,
    paired: Option<axum::Extension<Paired>>,
    Query(q): Query<CommandsQuery>,
) -> Result<Response, InternalError> {
    Ok(
        match super::commands_for(&s.deps, &q, &account, paired.is_none()).await? {
            Some(found) => Json(found).into_response(),
            None => StatusCode::NO_CONTENT.into_response(),
        },
    )
}

async fn one(
    State(s): State<RouteState>,
    _scope: SandboxScope,
    Path(id): Path<String>,
) -> Result<Response, InternalError> {
    Ok(Json(super::sandbox_command(&s.deps, &id).await?).into_response())
}

async fn state_report(
    State(s): State<RouteState>,
    _scope: SandboxScope,
    Path(id): Path<String>,
    Json(body): Json<StateReport>,
) -> Result<Response, InternalError> {
    Ok(Json(super::report_state(&s.deps, &id, &body).await?).into_response())
}

async fn steps(
    State(s): State<RouteState>,
    _scope: SandboxScope,
    Path(id): Path<String>,
    Json(body): Json<StepReport>,
) -> Result<Response, InternalError> {
    Ok(Json(super::report_steps(&s.deps, &id, &body).await?).into_response())
}

async fn binding(
    State(s): State<RouteState>,
    _scope: SandboxScope,
    Path(id): Path<String>,
) -> Result<Response, InternalError> {
    Ok(Json(super::binding(&s.deps, &id).await?).into_response())
}

async fn repo_config(
    State(s): State<RouteState>,
    _scope: SandboxScope,
    Path(id): Path<String>,
    Json(body): Json<RepoConfig>,
) -> Result<Response, InternalError> {
    Ok(Json(super::repo_config(&s.deps, &id, &body).await?).into_response())
}

async fn seat(
    State(s): State<RouteState>,
    _scope: SandboxScope,
    Path(id): Path<String>,
    Query(q): Query<SeatQuery>,
) -> Result<Response, InternalError> {
    let delivery = super::seat(&s.deps, &id, &q).await?;
    let mut response = Json(delivery).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

async fn credentials(
    State(s): State<RouteState>,
    _scope: SandboxScope,
    Path(id): Path<String>,
    Query(q): Query<CredentialsQuery>,
) -> Result<Response, InternalError> {
    let credentials = super::credentials(&s.deps, &id, &q).await?;
    let mut response = Json(credentials).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

async fn skill(
    State(s): State<RouteState>,
    _scope: SandboxScope,
    Path((id, name, version)): Path<(String, String, String)>,
    Query(q): Query<SkillQuery>,
) -> Result<Response, InternalError> {
    let version = version.parse::<i32>().map_err(|_| not_found())?;
    let skill = super::skill(&s.deps, &id, &name, version, &q).await?;
    let mut response = Json(skill).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

async fn harness_skill(
    State(s): State<RouteState>,
    _scope: SandboxScope,
    Path((id, plugin, version, name)): Path<(String, String, String, String)>,
    Query(q): Query<SkillQuery>,
) -> Result<Response, InternalError> {
    let skill = super::harness_skill(&s.deps, &id, &plugin, &version, &name, &q).await?;
    let mut response = Json(skill).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

fn not_found() -> InternalError {
    ThreadsError::NotFound.into()
}

async fn write_back(
    State(s): State<RouteState>,
    axum::Extension(Account(account)): axum::Extension<Account>,
    paired: Option<axum::Extension<Paired>>,
    Path(segment): Path<String>,
    Json(body): Json<WriteBack>,
) -> Result<Response, InternalError> {
    let credential = segment
        .strip_suffix(":writeBack")
        .and_then(|id| Uuid::parse_str(id).ok())
        .map(CredentialId::from_uuid)
        .ok_or_else(not_found)?;
    // The credential id names no sandbox; the body does, and the call is the sandbox's.
    crate::runner::binding::authorize_sandbox(&s.deps, &account, &body.sandbox, paired.is_some())
        .await?;
    let ack = super::write_back(&s.deps, credential, &body).await?;
    let mut response = Json(ack).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

async fn driver_commands(
    State(s): State<RouteState>,
    _scope: SandboxScope,
    Path(id): Path<String>,
    Query(q): Query<DriverCommandsQuery>,
) -> Result<Response, InternalError> {
    Ok(Json(super::driver_commands(&s.deps, &id, &q).await?).into_response())
}

async fn ack(
    State(s): State<RouteState>,
    _scope: SandboxScope,
    Path((id, segment)): Path<(String, String)>,
    Json(body): Json<DriverCommandAck>,
) -> Result<Response, InternalError> {
    let seq = segment
        .strip_suffix(":ack")
        .and_then(|n| n.parse::<u64>().ok())
        .ok_or_else(not_found)?;
    super::ack_driver_command(&s.deps, &id, seq, &body).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn limits(
    State(s): State<RouteState>,
    _scope: SandboxScope,
    Path(id): Path<String>,
    Json(body): Json<LimitReport>,
) -> Result<Response, InternalError> {
    Ok(Json(super::limits(&s.deps, &id, &body).await?).into_response())
}

async fn events(
    State(s): State<RouteState>,
    _scope: SandboxScope,
    Path(id): Path<String>,
    Json(body): Json<EventBatch>,
) -> Result<Response, InternalError> {
    Ok(Json(super::ingest(&s.deps, &id, &body).await?).into_response())
}

async fn store_session_archive(
    State(s): State<RouteState>,
    _scope: SandboxScope,
    Path(id): Path<String>,
    body: Result<Json<SessionArchivePart>, JsonRejection>,
) -> Result<Response, InternalError> {
    let body = match body {
        Ok(Json(body)) => body,
        Err(JsonRejection::JsonDataError(_)) => {
            return Err(InternalError::new(
                InternalErrorCode::InvalidRequest,
                "invalid archive fields",
            ));
        }
        Err(error) => return Ok(error.into_response()),
    };
    Ok(Json(super::store_session_archive(&s.deps, &id, &body).await?).into_response())
}

async fn session_archive(
    State(s): State<RouteState>,
    _scope: SandboxScope,
    Path(id): Path<String>,
    Query(query): Query<SessionArchiveQuery>,
) -> Result<Response, InternalError> {
    let mut response = Json(super::session_archive(&s.deps, &id, &query).await?).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// The tunnel identity of a sandbox of a profile the account acts for (OV4c D9). The answer holds
/// a private key: `no-store`, and [`OmitStoredBody`] keeps it out of `api.idempotency` (ADR-0004
/// KR10a).
async fn tunnel_identities(
    State(s): State<RouteState>,
    axum::Extension(Account(account)): axum::Extension<Account>,
    paired: Option<axum::Extension<Paired>>,
    Json(body): Json<TunnelIdentityRequest>,
) -> Result<Response, InternalError> {
    let identity = super::tunnel_identity(&s.deps, &account, &body, paired.is_some()).await?;
    let mut response = Json(identity).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.extensions_mut().insert(OmitStoredBody);
    Ok(response)
}
