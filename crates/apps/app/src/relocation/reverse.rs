//! The app's side of the way back (OV4g plan D8): a Wrapt on a server moving to a computer.
//!
//! * **The server** waits for the computer's dial: `POST /admin/move/target:await` takes the
//!   computer's setup code ([`Platform::move_await`]), the reverse route hands the computer's
//!   connection to the move ([`reverse_route`], [`PlatformClaimer`]), and the checks add the two
//!   cards of a move to a computer ([`to_computer_checks`]).
//! * **The computer** (a new local Wrapt, setup pending, loopback) issues the setup code and starts
//!   the dialer through the setup entry (`/auth/setup/move-in`, [`setup_router`]); the dialer runs
//!   as a task of every process that can receive ([`dialer_task`], [`start_fenced_dialer`]) and
//!   serves the move router over the connection it opens.

use std::convert::Infallible;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_identity::SetupState;
use wrapt_relocation::crypto::{Sealer, SetupCode, SetupKey};
use wrapt_relocation::reverse::{
    ClaimFailure, ClaimedWait, Claimer, DialKick, DialTuning, Dials, ReverseRoute, StartError,
    WaitState, WaitView, Waits, dialable, run_dialer,
};
use wrapt_relocation_api::Via;

use super::source::MoveError;
use super::target::services_for;
use crate::Platform;

/// What the page shows of a wait for a computer.
#[derive(Debug, Clone)]
pub struct AwaitData {
    /// Where the wait stands.
    pub state: WaitState,
    /// When it stops waiting for the first dial.
    pub expires_at: wrapt_core::time::Timestamp,
    /// A plain sentence about why it failed.
    pub error: Option<String>,
}

impl From<WaitView> for AwaitData {
    fn from(view: WaitView) -> Self {
        Self {
            state: view.state,
            expires_at: view.expires_at,
            error: view.error,
        }
    }
}

/// The code of a setup link or a bare code, trimmed.
fn code_of(text: &str) -> String {
    let text = text.trim();
    let text = text.split_once("#token=").map_or(text, |(_, token)| token);
    text.split('&').next().unwrap_or_default().trim().to_owned()
}

impl Platform {
    /// The server's waits for a computer to dial.
    #[must_use]
    pub fn reverse_waits(&self) -> Waits {
        let sealer = self
            .relocation
            .seal_key_required(&self.env_name)
            .map(Sealer::new)
            .map_err(|e| e.to_string());
        Waits::new(self.db.clone(), self.clock.clone(), sealer)
    }

    /// Starts waiting for the computer whose setup code is `code` (15 minutes, one use).
    ///
    /// # Errors
    /// [`MoveError::AddressInvalid`] on a computer (nothing can dial a loopback address),
    /// `attempt_exists` while a move is open, `seal_key_missing`, [`MoveError::Invalid`] for an
    /// empty code.
    pub async fn move_await(&self, cx: &Ctx, code: &str) -> Result<AwaitData, MoveError> {
        let public = self.identity.config().public_origin.clone();
        if crate::setup_env::is_loopback_url(&public) && !self.move_hooks.allow_loopback_source {
            return Err(MoveError::AddressInvalid(
                "This Wrapt runs on your computer, so another computer cannot reach it. Bring Wrapt back from a server only on a Wrapt that runs on a server.".to_owned(),
            ));
        }
        let code = code_of(code);
        if code.is_empty() {
            return Err(MoveError::Invalid(
                "Paste the setup code that the computer shows.".to_owned(),
            ));
        }
        self.plugins_are_sound().await?;
        let attempts = self.move_attempts();
        attempts.sealer().map_err(|_| MoveError::Conflict {
            reason: "seal_key_missing".to_owned(),
            detail: "Run `wrapt server upgrade` first.".to_owned(),
        })?;
        if self.mode.mode() != wrapt_relocation_api::Mode::Normal
            || attempts
                .current()
                .await?
                .is_some_and(|a| !a.state.is_terminal())
        {
            return Err(MoveError::Conflict {
                reason: "attempt_exists".to_owned(),
                detail: "A move is already being prepared.".to_owned(),
            });
        }
        let waits = self.reverse_waits();
        let (id, expires_at) = waits
            .create(cx.principal().user_id.as_uuid(), &SetupCode::parse(&code))
            .await?;
        self.move_audit(
            "move.reverse_awaited",
            serde_json::json!({"wait_id": id.to_string()}),
        )
        .await;
        Ok(AwaitData {
            state: WaitState::Waiting,
            expires_at,
            error: None,
        })
    }

    /// Settles the reverse waits whose claim a restart interrupted (claims run in this process,
    /// so a `claiming` row at start-up was cut short).
    ///
    /// # Errors
    /// [`MoveError::Unavailable`].
    pub async fn recover_reverse_waits(&self) -> Result<usize, MoveError> {
        Ok(self.reverse_waits().recover_interrupted().await?)
    }

    /// The latest wait for a computer, if one is worth showing.
    ///
    /// # Errors
    /// [`MoveError::Unavailable`].
    pub async fn move_await_view(&self) -> Result<Option<AwaitData>, MoveError> {
        Ok(self.reverse_waits().view().await?.map(AwaitData::from))
    }
}

/// What starts the move when the computer first dials: `hello` and `claim` over the hub, and the
/// draft attempt.
pub struct PlatformClaimer(pub Platform);

#[async_trait]
impl Claimer for PlatformClaimer {
    async fn claim(&self, wait: ClaimedWait) -> Result<Uuid, ClaimFailure> {
        let Some(by) = wait.created_by else {
            return Err(ClaimFailure {
                retry: false,
                message: "The administrator who pasted the code no longer has an account."
                    .to_owned(),
            });
        };
        match self
            .0
            .move_connect_code(
                by,
                "reverse".to_owned(),
                &wait.code,
                Via::Reverse,
                None,
                None,
            )
            .await
        {
            Ok(id) => Ok(id),
            Err(MoveError::Conflict { reason, detail }) => Err(ClaimFailure {
                // The connection dropped during the handshake: the computer dials again.
                retry: reason == "target_unreachable",
                message: detail,
            }),
            Err(MoveError::WrongState(_)) => Err(ClaimFailure {
                retry: false,
                message: "A move is already being prepared.".to_owned(),
            }),
            Err(
                MoveError::Invalid(message)
                | MoveError::AddressInvalid(message)
                | MoveError::Unavailable(message),
            ) => Err(ClaimFailure {
                retry: false,
                message,
            }),
        }
    }
}

/// The reverse route of a server that can start a move: the waits, the hub of its move transports
/// and the claimer.
#[must_use]
pub fn reverse_route(platform: &Platform) -> Arc<ReverseRoute> {
    ReverseRoute::new(
        platform.reverse_waits(),
        platform.move_hooks.reverse.clone(),
        Some(Arc::new(PlatformClaimer(platform.clone()))),
    )
}

// ====================================================================== the dialer's tasks

/// Runs the dialer of this process: dials while a dial is active, and parks until the setup entry
/// writes one. Returns when `token` is cancelled.
pub async fn dial_loop(
    dials: Dials,
    router: Router,
    kick: Arc<DialKick>,
    token: CancellationToken,
    tuning: DialTuning,
) {
    loop {
        if token.is_cancelled() {
            return;
        }
        match run_dialer(&dials, router.clone(), &token, tuning).await {
            Ok(()) => {
                tokio::select! {
                    () = token.cancelled() => return,
                    () = kick.kicked() => {}
                }
            }
            Err(error) => {
                tracing::warn!(%error, "move: the dialer failed; it starts again");
                tokio::select! {
                    () = token.cancelled() => return,
                    () = tokio::time::sleep(tuning.redial) => {}
                }
            }
        }
    }
}

/// The dialer as a task of the normal server: it serves the move router over the connection to a
/// server, while setup is pending (10 minutes at most before a claim) and, after the commit, until
/// the commit is settled.
#[must_use]
pub fn dialer_task(app: &crate::App) -> crate::supervise::Task {
    let platform = &app.platform;
    let dials = Dials::new(platform.db.clone(), platform.clock.clone());
    let router = wrapt_relocation::protocol::router(services_for(app));
    let kick = platform.move_hooks.dial_kick.clone();
    let tuning = platform.move_hooks.dial;
    crate::supervise::Task::new(
        "relocation.reverse_dialer",
        move |token: CancellationToken| async move {
            dial_loop(dials, router, kick, token, tuning).await;
            Ok::<(), Infallible>(())
        },
    )
}

/// The dialer of the fenced process (it receives while it is fenced): starts at once, and stops
/// with `token`.
pub fn start_fenced_dialer(
    dials: Dials,
    router: Router,
    token: CancellationToken,
    tuning: DialTuning,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(dial_loop(
        dials,
        router,
        Arc::new(DialKick::default()),
        token,
        tuning,
    ))
}

// ====================================================================== the setup entry

/// What `POST /auth/setup/move-in` takes.
#[derive(Deserialize)]
struct MoveIn {
    source: String,
}

/// What the setup entry says about the dialer.
#[derive(Serialize)]
struct MoveInView {
    state: &'static str,
    source: Option<String>,
    last_error: Option<String>,
    started_at: Option<String>,
}

fn json(status: StatusCode, body: &impl Serialize) -> Response {
    let mut response = (status, serde_json::to_vec(body).unwrap_or_default()).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn refuse(status: StatusCode, code: &str) -> Response {
    json(status, &serde_json::json!({"error": code}))
}

/// The checks the setup entry's routes share: setup is pending with no admin and the request is
/// proven to come from this computer. `Err` is the answer.
async fn open(platform: &Platform, parts: &Parts) -> Result<(), Box<Response>> {
    match platform.identity.instance().state().await {
        Ok(SetupState::Pending) => {}
        Ok(SetupState::Complete) => {
            return Err(Box::new(refuse(StatusCode::NOT_FOUND, "not_found")));
        }
        Err(_) => {
            return Err(Box::new(refuse(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
            )));
        }
    }
    if !platform.identity.proven_local(parts) {
        return Err(Box::new(refuse(StatusCode::FORBIDDEN, "not_local")));
    }
    match platform.identity.instance().has_admin().await {
        Ok(false) => Ok(()),
        Ok(true) => Err(Box::new(refuse(StatusCode::CONFLICT, "admin_exists"))),
        Err(_) => Err(Box::new(refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
        ))),
    }
}

/// The dialer's state as the setup entry shows it.
pub async fn move_in_view(dials: &Dials) -> Response {
    match dials.view().await {
        Ok(Some(view)) => json(
            StatusCode::OK,
            &MoveInView {
                state: view.state.as_str(),
                source: Some(view.source_address),
                last_error: view.last_error,
                started_at: Some(view.started_at.to_string()),
            },
        ),
        Ok(None) => json(
            StatusCode::OK,
            &MoveInView {
                state: "none",
                source: None,
                last_error: None,
                started_at: None,
            },
        ),
        Err(_) => refuse(StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
    }
}

fn dials_of(platform: &Platform) -> Dials {
    Dials::new(platform.db.clone(), platform.clock.clone())
}

async fn move_in_start(State(platform): State<Platform>, parts: Parts, body: Bytes) -> Response {
    if let Err(response) = open(&platform, &parts).await {
        return *response;
    }
    let Ok(request) = serde_json::from_slice::<MoveIn>(&body) else {
        return refuse(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let Some(source) = dialable(&request.source) else {
        return refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_source");
    };
    let dials = dials_of(&platform);
    if matches!(dials.active().await, Ok(Some(_))) {
        return refuse(StatusCode::CONFLICT, "dialer_active");
    }
    let Ok(issued) = platform.identity.instance().issue_token(false).await else {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
    };
    let code = issued.code().to_owned();
    let rendezvous = SetupKey::from_token(&code).rendezvous();
    match dials.start(&source, rendezvous).await {
        Ok(_) => {}
        Err(StartError::Active) => return refuse(StatusCode::CONFLICT, "dialer_active"),
        Err(StartError::Other(_)) => {
            return refuse(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
        }
    }
    platform.move_hooks.dial_kick.kick();
    json(StatusCode::OK, &serde_json::json!({"code": code}))
}

/// The page polls this until the move has committed, and the restore and the restart that follow
/// leave setup complete with an administrator: a dial that exists is read by the computer's own
/// browser whatever the setup state. With no dial, the setup gate answers as before.
async fn move_in_get(State(platform): State<Platform>, parts: Parts) -> Response {
    let dials = dials_of(&platform);
    match dials.view().await {
        Ok(Some(_)) => {
            if !platform.identity.proven_local(&parts) {
                return refuse(StatusCode::FORBIDDEN, "not_local");
            }
        }
        Ok(None) => {
            if let Err(response) = open(&platform, &parts).await {
                return *response;
            }
        }
        Err(_) => return refuse(StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
    }
    move_in_view(&dials).await
}

async fn move_in_stop(State(platform): State<Platform>, parts: Parts) -> Response {
    if let Err(response) = open(&platform, &parts).await {
        return *response;
    }
    let dials = dials_of(&platform);
    if dials.stop(None).await.is_err() {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
    }
    move_in_view(&dials).await
}

/// `GET`, `POST /auth/setup/move-in` and `POST /auth/setup/move-in:stop`: loopback only. `POST`s
/// need setup pending with no admin; `GET` also answers once a dial exists.
pub fn setup_router(platform: Platform) -> Router {
    Router::new()
        .route("/auth/setup/move-in", get(move_in_get).post(move_in_start))
        .route("/auth/setup/move-in:stop", post(move_in_stop))
        .with_state(platform)
}
