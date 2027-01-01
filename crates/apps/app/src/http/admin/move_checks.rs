//! The checks before a move (OV4f plan D5, D7, D13, D14): what the administrator reads and
//! decides on the Move Wrapt page before pressing Start. Administrators only; every write also
//! needs a recent sign-in; an agent or a personal access token never reaches these routes.
//!
//! * `GET /api/v1/admin/move/checks`: the sign-in check with names, the worktree check, the key
//!   self-check, the estimate, what pauses and what does not move;
//! * `POST /api/v1/admin/move/providers/{id}:test`: starts a provider test at the new address;
//! * `POST /api/v1/admin/move/threads/{key}:decide`: end it, or leave it suspended here;
//! * `POST /api/v1/admin/move/people/{id}:deactivate`: resolves a blocked person.
//!
//! The provider test comes back to the source at `GET /auth/move/provider-test/callback`
//! ([`callback_router`]).

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_core::{ErrorCode, Problem};
use wrapt_db::Tx;
use wrapt_http::{ApiError, Ctx, Json};
use wrapt_identity::move_check::{MoveMethod, MoveWayIn};
use wrapt_relocation_api::ThreadDecision;

use crate::Platform;
use crate::relocation::checks::{CheckError, ChecksReport, ProviderTestOutcome, ProviderTestStart};
use wrapt_core::KeyProbe;

pub(super) fn routes(platform: Platform) -> wrapt_http::ApiRouter {
    let api = wrapt_http::ApiRouter::<Platform>::new()
        .routes(routes!(admin_move_checks))
        .routes(routes!(admin_move_provider_test))
        .routes(routes!(admin_move_thread_decide))
        .routes(routes!(admin_move_person_deactivate));
    wrapt_http::ApiRouter::new()
        .nest("/api/v1", api)
        .with_state(platform)
}

/// The source's half of a provider test: the provider's answer comes back here.
pub fn callback_router(platform: Platform) -> axum::Router {
    axum::Router::new()
        .route(
            "/auth/move/provider-test/callback",
            axum::routing::get(provider_test_callback),
        )
        .with_state(platform)
}

// ------------------------------------------------------------------ shapes

/// One way a person signs in.
#[derive(Serialize, ToSchema)]
struct MoveMethodView {
    /// `password`, `passkey`, `google`, `provider` or `magic_link`.
    kind: String,
    /// The provider's name, for `provider`.
    name: Option<String>,
}

/// One person of the sign-in check.
#[derive(Serialize, ToSchema)]
struct MovePersonView {
    /// The id the resolving routes take.
    user_id: Uuid,
    /// The name shown.
    name: String,
    /// The email.
    email: String,
    /// `admin`, `member` or `guest`.
    role: String,
    /// What they sign in with now.
    current: Vec<MoveMethodView>,
    /// `keeps_working`, `one_time_link` or `blocked`.
    way_in: String,
    /// The method that keeps working, for `keeps_working`.
    method: Option<MoveMethodView>,
}

/// A sign-in provider as the check sees it at the new address.
#[derive(Serialize, ToSchema)]
struct MoveProviderView {
    /// The id `providers/{id}:test` takes.
    id: Uuid,
    /// The name shown.
    name: String,
    /// Its credentials come from this server's configuration file.
    file_configured: bool,
    /// It exists at the new address and can be tested there.
    testable: bool,
    /// It passed the test at the new address.
    tested: bool,
}

/// The sign-in check: who would be locked out at the new address.
#[derive(Serialize, ToSchema)]
struct MoveSignInView {
    /// Somebody is blocked, or no admin has a way in.
    blocks: bool,
    /// Some admin has a way in.
    admin_has_way_in: bool,
    /// Password sign-in is on after the move (so a one-time link works).
    password_on_after_move: bool,
    /// Every active person.
    people: Vec<MovePersonView>,
    /// The providers that count at the new address.
    providers: Vec<MoveProviderView>,
}

/// An open thread on a worktree runner.
#[derive(Serialize, ToSchema)]
struct MoveHostThreadView {
    /// The key, `TH-<n>`.
    key: String,
    /// The title.
    title: String,
    /// The owner's name.
    owner_name: String,
    /// The status.
    status: String,
    /// `end` or `leave_suspended` once decided.
    decision: Option<String>,
}

/// The worktree-runner check.
#[derive(Serialize, ToSchema)]
struct MoveWorktreeView {
    /// Every listed thread has a decision.
    passes: bool,
    /// How many threads still need one.
    undecided: u32,
    /// The open threads on a host runner.
    threads: Vec<MoveHostThreadView>,
}

/// What one store's probe found.
#[derive(Serialize, ToSchema)]
struct MoveStoreView {
    /// The store.
    name: String,
    /// `ok`, `empty` or `failed`.
    status: String,
    /// Why it failed (names the store, never a value).
    reason: Option<String>,
}

/// One key of the self-check.
#[derive(Serialize, ToSchema)]
struct MoveKeyView {
    /// The key.
    name: String,
    /// The setting that holds it.
    setting: String,
    /// This server has it configured.
    configured: bool,
    /// The stores it protects.
    stores: Vec<MoveStoreView>,
}

/// The key self-check.
#[derive(Serialize, ToSchema)]
struct MoveKeysView {
    /// Every store with rows can be read with its key.
    passes: bool,
    /// Every key.
    items: Vec<MoveKeyView>,
}

/// One bucket of the estimate.
#[derive(Serialize, ToSchema)]
struct MoveBucketView {
    /// The bucket.
    name: String,
    /// Objects.
    objects: u64,
    /// Bytes.
    bytes: u64,
}

/// The size of what moves.
#[derive(Serialize, ToSchema)]
struct MoveEstimateView {
    /// The database.
    database_bytes: u64,
    /// Every storage namespace.
    buckets: Vec<MoveBucketView>,
    /// The installed plugin files.
    plugin_store_bytes: u64,
    /// The sum.
    total_bytes: u64,
    /// About this many minutes of downtime.
    downtime_minutes: u64,
    /// One of the servers keeps its files in an object store, which does not tell what it has
    /// free. Nobody checks then whether the copy fits there.
    space_unknown: bool,
    /// The new server does not say how much room its database has. It needs about
    /// `database_bytes` there as well.
    database_space_unknown: bool,
}

/// Jobs waiting in one queue.
#[derive(Serialize, ToSchema)]
struct MoveQueuedView {
    /// The queue.
    queue: String,
    /// Jobs waiting.
    count: u64,
}

/// What pauses while the instance is frozen.
#[derive(Serialize, ToSchema)]
struct MovePausesView {
    /// Threads that are not over.
    open_threads: u64,
    /// Threads with an agent or a machine at work.
    running_threads: u64,
    /// Active loops.
    active_loops: u64,
    /// Held jobs by queue.
    queued_jobs: Vec<MoveQueuedView>,
    /// People with a session seen in the last 15 minutes.
    connected_people: u64,
}

/// Something that stays behind.
#[derive(Serialize, ToSchema)]
struct MoveNotMovedView {
    /// A stable code.
    kind: String,
    /// What to tell the administrator.
    detail: String,
}

/// One paired runner and the way it is linked now.
#[derive(Serialize, ToSchema)]
struct MoveRunnerView {
    /// The runner's name.
    name: String,
    /// `runner_dials` or `wrapt_dials`.
    direction: String,
}

/// The paired runners and whether they follow the move: information, never a gate.
#[derive(Serialize, ToSchema)]
struct MoveRunnersView {
    /// The confirmed paired runners.
    runners: Vec<MoveRunnerView>,
    /// They can follow: the new server accepts runner connections.
    follow: bool,
    /// Why not: `target_does_not_accept_runners`.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

/// A plugin that stops receiving requests on a computer without a public address.
#[derive(Serialize, ToSchema)]
struct MoveNeedsAddressPluginView {
    /// The plugin's id.
    plugin: String,
    /// What the page shows.
    name: String,
}

/// A runner that cannot follow a move to a computer.
#[derive(Serialize, ToSchema)]
struct MoveRunnerCannotFollowView {
    /// The runner's name.
    name: String,
    /// `needs_relay`: no address Wrapt could dial; it needs the relay, coming later.
    reason: String,
}

/// What a move to a computer leaves behind: information, never a gate.
#[derive(Serialize, ToSchema)]
struct MoveToComputerView {
    /// The enabled plugins that need a public address.
    plugins_need_public_address: Vec<MoveNeedsAddressPluginView>,
    /// The confirmed runners that have no address Wrapt could dial.
    runners_cannot_follow: Vec<MoveRunnerCannotFollowView>,
}

/// Everything the page shows before Start.
#[derive(Serialize, ToSchema)]
struct MoveChecks {
    /// The new server.
    target_origin: String,
    /// The checks that gate Start all pass.
    passes: bool,
    /// Who is locked out.
    sign_in: MoveSignInView,
    /// The open worktree threads.
    worktree: MoveWorktreeView,
    /// Whether this server can read its own encrypted data.
    keys: MoveKeysView,
    /// What moves and for how long.
    estimate: MoveEstimateView,
    /// What pauses.
    pauses: MovePausesView,
    /// What stays behind.
    does_not_move: Vec<MoveNotMovedView>,
    /// The paired runners and whether they follow; absent without paired runners.
    #[serde(skip_serializing_if = "Option::is_none")]
    runners: Option<MoveRunnersView>,
    /// What a move to a computer leaves behind; absent for a move to a server.
    #[serde(skip_serializing_if = "Option::is_none")]
    to_computer: Option<MoveToComputerView>,
}

fn method_view(
    method: &MoveMethod,
    providers: &[wrapt_identity::move_check::MoveProvider],
) -> MoveMethodView {
    let (kind, name) = match method {
        MoveMethod::Password => ("password", None),
        MoveMethod::Passkey => ("passkey", None),
        MoveMethod::Google => ("google", None),
        MoveMethod::MagicLink => ("magic_link", None),
        MoveMethod::Provider(slug) => (
            "provider",
            Some(
                providers
                    .iter()
                    .find(|p| &p.slug == slug)
                    .map_or_else(|| slug.clone(), |p| p.display_name.clone()),
            ),
        ),
    };
    MoveMethodView {
        kind: kind.to_owned(),
        name,
    }
}

fn role_text(role: Role) -> &'static str {
    match role {
        Role::Admin => "admin",
        Role::Member => "member",
        Role::Guest => "guest",
    }
}

fn view(report: &ChecksReport) -> MoveChecks {
    let providers = &report.sign_in.providers;
    MoveChecks {
        target_origin: report.target_origin.clone(),
        passes: report.passes(),
        sign_in: MoveSignInView {
            blocks: report.sign_in.blocks(),
            admin_has_way_in: report.sign_in.admin_has_way_in,
            password_on_after_move: report.sign_in.password_on_after_move,
            people: report
                .sign_in
                .people
                .iter()
                .map(|p| MovePersonView {
                    user_id: p.user_id.as_uuid(),
                    name: p.display_name.clone(),
                    email: p.email.clone(),
                    role: role_text(p.role).to_owned(),
                    current: p
                        .current
                        .iter()
                        .map(|m| method_view(m, providers))
                        .collect(),
                    way_in: match &p.way_in {
                        MoveWayIn::KeepsWorking(_) => "keeps_working",
                        MoveWayIn::OneTimeLink => "one_time_link",
                        MoveWayIn::Blocked => "blocked",
                    }
                    .to_owned(),
                    method: match &p.way_in {
                        MoveWayIn::KeepsWorking(m) => Some(method_view(m, providers)),
                        _ => None,
                    },
                })
                .collect(),
            providers: providers
                .iter()
                .map(|p| MoveProviderView {
                    id: p.id,
                    name: p.display_name.clone(),
                    file_configured: p.file_configured,
                    testable: p.testable,
                    tested: p.tested,
                })
                .collect(),
        },
        worktree: MoveWorktreeView {
            passes: report.worktree.passes(),
            undecided: u32::try_from(report.worktree.undecided().len()).unwrap_or(u32::MAX),
            threads: report
                .worktree
                .threads
                .iter()
                .map(|t| MoveHostThreadView {
                    key: t.key.clone(),
                    title: t.title.clone(),
                    owner_name: t.owner_name.clone(),
                    status: t.status.as_str().to_owned(),
                    decision: report
                        .worktree
                        .decisions
                        .get(&t.key)
                        .map(|d| d.as_str().to_owned()),
                })
                .collect(),
        },
        keys: MoveKeysView {
            passes: report.keys.passes(),
            items: report
                .keys
                .keys
                .iter()
                .map(|k| MoveKeyView {
                    name: k.name.to_owned(),
                    setting: k.setting.to_owned(),
                    configured: k.configured,
                    stores: k
                        .stores
                        .iter()
                        .map(|s| MoveStoreView {
                            name: s.name.to_owned(),
                            status: match &s.probe {
                                KeyProbe::Empty => "empty",
                                KeyProbe::Ok => "ok",
                                KeyProbe::Failed(_) => "failed",
                            }
                            .to_owned(),
                            reason: match &s.probe {
                                KeyProbe::Failed(reason) => Some(reason.clone()),
                                _ => None,
                            },
                        })
                        .collect(),
                })
                .collect(),
        },
        estimate: MoveEstimateView {
            database_bytes: report.estimate.database_bytes,
            buckets: report
                .estimate
                .buckets
                .iter()
                .map(|b| MoveBucketView {
                    name: b.name.clone(),
                    objects: b.objects,
                    bytes: b.bytes,
                })
                .collect(),
            plugin_store_bytes: report.estimate.plugin_store_bytes,
            total_bytes: report.estimate.total_bytes,
            downtime_minutes: report.estimate.downtime_minutes,
            space_unknown: report.space_unknown,
            database_space_unknown: report.database_space_unknown,
        },
        pauses: MovePausesView {
            open_threads: report.pauses.open_threads,
            running_threads: report.pauses.running_threads,
            active_loops: report.pauses.active_loops,
            queued_jobs: report
                .pauses
                .queued_jobs
                .iter()
                .map(|(queue, count)| MoveQueuedView {
                    queue: queue.clone(),
                    count: *count,
                })
                .collect(),
            connected_people: report.pauses.connected_people,
        },
        does_not_move: report
            .does_not_move
            .iter()
            .map(|n| MoveNotMovedView {
                kind: n.kind.to_owned(),
                detail: n.detail.clone(),
            })
            .collect(),
        runners: report.runners.as_ref().map(|r| MoveRunnersView {
            runners: r
                .runners
                .iter()
                .map(|p| MoveRunnerView {
                    name: p.name.clone(),
                    direction: p.direction.clone(),
                })
                .collect(),
            follow: r.follow,
            reason: r.reason.map(str::to_owned),
        }),
        to_computer: report.to_computer.as_ref().map(|c| MoveToComputerView {
            plugins_need_public_address: c
                .plugins_need_public_address
                .iter()
                .map(|(plugin, name)| MoveNeedsAddressPluginView {
                    plugin: plugin.clone(),
                    name: name.clone(),
                })
                .collect(),
            runners_cannot_follow: c
                .runners_cannot_follow
                .iter()
                .map(|(name, reason)| MoveRunnerCannotFollowView {
                    name: name.clone(),
                    reason: (*reason).to_owned(),
                })
                .collect(),
        }),
    }
}

fn problem(error: CheckError) -> ApiError {
    match error {
        CheckError::NotDraft => ApiError::from_code(ErrorCode::Conflict)
            .with_detail("No move is being prepared.")
            .with_extension("reason", "not_draft"),
        CheckError::NoTarget => ApiError::from_code(ErrorCode::Conflict)
            .with_detail("The new server is not connected yet.")
            .with_extension("reason", "no_target"),
        CheckError::NotTestable => ApiError::from_code(ErrorCode::Conflict)
            .with_detail("That provider cannot be tested at the new address.")
            .with_extension("reason", "provider_not_testable"),
        CheckError::UnknownThread => ApiError::from_code(ErrorCode::NotFound),
        CheckError::SealKey(message) => ApiError::from_code(ErrorCode::Conflict)
            .with_detail(message)
            .with_extension("reason", "seal_key"),
        CheckError::Refused => ApiError::from_code(ErrorCode::Conflict)
            .with_detail("That cannot be done.")
            .with_extension("reason", "refused"),
        CheckError::Failed(_) => ApiError::from_code(ErrorCode::ServiceUnavailable),
    }
}

/// Audit row for one change: ids and codes only.
async fn audit(
    platform: &Platform,
    cx: &Ctx,
    action: &str,
    details: serde_json::Value,
) -> Result<(), ApiError> {
    let mut tx = Tx::begin(&platform.db, wrapt_events::AUDIT_SCHEMA, cx).await?;
    super::audit_change(&mut tx, cx, action, details).await?;
    tx.commit().await?;
    Ok(())
}

// ------------------------------------------------------------------ routes

/// What the administrator reads before Start. Needs a move in `draft` with a connected target.
#[utoipa::path(get, path = "/admin/move/checks", operation_id = "admin_move_checks", tag = "admin",
    responses((status = 200, description = "The checks before a move", body = MoveChecks),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access required", body = Problem, content_type = "application/problem+json"),
    (status = 409, description = "No move is being prepared (not_draft) or no target (no_target)", body = Problem, content_type = "application/problem+json"),
    (status = 503, description = "A service did not answer", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_checks(
    State(platform): State<Platform>,
    cx: Ctx,
) -> Result<Json<MoveChecks>, ApiError> {
    require_admin(cx.principal())?;
    let report = platform.move_checks(&cx).await.map_err(problem)?;
    Ok(Json(view(&report)))
}

/// What a started provider test gives the browser.
#[derive(Serialize, ToSchema)]
struct MoveProviderTestView {
    /// Where the browser goes to approve the test at the provider.
    authorize_url: String,
    /// The address the provider sends the browser to: the new server's callback.
    redirect_uri: String,
    /// `source` or `target`: which server exchanges the code.
    finishes_on: String,
}

impl From<ProviderTestStart> for MoveProviderTestView {
    fn from(start: ProviderTestStart) -> Self {
        Self {
            authorize_url: start.authorize_url,
            redirect_uri: start.redirect_uri,
            finishes_on: start.finishes_on.to_owned(),
        }
    }
}

/// Starts the test of a sign-in provider at the new address and answers the authorization URL.
#[utoipa::path(post, path = "/admin/move/providers/{id}:test", operation_id = "admin_move_provider_test", tag = "admin",
    params(("id" = Uuid, Path, description = "The provider")),
    responses((status = 200, description = "Where to approve the test", body = MoveProviderTestView),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 409, description = "provider_not_testable, not_draft or no_target", body = Problem, content_type = "application/problem+json"),
    (status = 503, description = "A service did not answer", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_provider_test(
    State(platform): State<Platform>,
    cx: Ctx,
    Path(id): Path<Uuid>,
) -> Result<Json<MoveProviderTestView>, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    let start = platform
        .start_move_provider_test(&cx, id)
        .await
        .map_err(problem)?;
    audit(
        &platform,
        &cx,
        "move.provider_test_started",
        json!({"provider_id": id.to_string(), "finishes_on": start.finishes_on}),
    )
    .await?;
    Ok(Json(start.into()))
}

/// The decision about an open worktree thread.
#[derive(Deserialize, ToSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
struct MoveDecideBody {
    /// `end` (ended at the freeze) or `leave_suspended` (suspended here, resumes only if Wrapt
    /// moves back).
    #[garde(skip)]
    decision: String,
}

/// A recorded decision.
#[derive(Serialize, ToSchema)]
struct MoveDecisionView {
    /// The thread.
    key: String,
    /// The decision.
    decision: String,
}

/// Records what happens to an open worktree thread at the freeze.
#[utoipa::path(post, path = "/admin/move/threads/{key}:decide", operation_id = "admin_move_thread_decide", tag = "admin",
    params(("key" = String, Path, description = "The thread key, TH-n")),
    request_body = MoveDecideBody,
    responses((status = 200, description = "The decision", body = MoveDecisionView),
    (status = 400, description = "Malformed body", body = Problem, content_type = "application/problem+json"),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 404, description = "Not an open thread on a worktree runner", body = Problem, content_type = "application/problem+json"),
    (status = 409, description = "not_draft", body = Problem, content_type = "application/problem+json"),
    (status = 503, description = "A service did not answer", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_thread_decide(
    State(platform): State<Platform>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(body): Json<MoveDecideBody>,
) -> Result<Json<MoveDecisionView>, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    let decision = ThreadDecision::parse(&body.decision).ok_or_else(|| {
        ApiError::from_code(ErrorCode::MalformedRequest)
            .with_detail("decision must be end or leave_suspended")
    })?;
    platform
        .decide_move_thread(&cx, &key, decision)
        .await
        .map_err(problem)?;
    audit(
        &platform,
        &cx,
        "move.thread_decided",
        json!({"thread": key, "decision": decision.as_str()}),
    )
    .await?;
    Ok(Json(MoveDecisionView {
        key,
        decision: decision.as_str().to_owned(),
    }))
}

/// A person deactivated from the sign-in check.
#[derive(Serialize, ToSchema)]
struct MoveDeactivatedView {
    /// The person.
    user_id: Uuid,
    /// Always `deactivated`.
    status: String,
}

/// Deactivates a person so the move is no longer blocked by them. Identity refuses the last
/// admin and the system user.
#[utoipa::path(post, path = "/admin/move/people/{id}:deactivate", operation_id = "admin_move_person_deactivate", tag = "admin",
    params(("id" = Uuid, Path, description = "The person")),
    responses((status = 200, description = "The person is deactivated", body = MoveDeactivatedView),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 409, description = "not_draft, or identity refuses (the last admin)", body = Problem, content_type = "application/problem+json"),
    (status = 503, description = "A service did not answer", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_person_deactivate(
    State(platform): State<Platform>,
    cx: Ctx,
    Path(id): Path<Uuid>,
) -> Result<Json<MoveDeactivatedView>, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    platform
        .deactivate_for_move(&cx, UserId::from_uuid(id))
        .await
        .map_err(problem)?;
    audit(
        &platform,
        &cx,
        "move.person_deactivated",
        json!({"user_id": id.to_string()}),
    )
    .await?;
    Ok(Json(MoveDeactivatedView {
        user_id: id,
        status: "deactivated".to_owned(),
    }))
}

// ------------------------------------------------------------------ the callback

fn page(status: StatusCode, title: &str, text: &str) -> Response {
    (
        status,
        [
            ("cache-control", "no-store"),
            ("referrer-policy", "no-referrer"),
        ],
        Html(format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>{title}</title>\
             <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"></head>\
             <body><main><h1>{title}</h1><p>{text}</p>\
             <p><a href=\"/settings/move\">Back to Move Wrapt</a></p></main></body></html>"
        )),
    )
        .into_response()
}

/// The provider's answer to a test started at the new address (a database provider: its
/// credentials moved with the bundle, so this server exchanges the code).
async fn provider_test_callback(
    State(platform): State<Platform>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(state) = params.get("state").filter(|s| !s.is_empty()) else {
        return page(
            StatusCode::BAD_REQUEST,
            "Test not accepted",
            "The answer did not say which test it belongs to. Start the test again.",
        );
    };
    let outcome = platform
        .finish_move_provider_test(
            params.get("code").map(String::as_str),
            state,
            params.contains_key("error"),
        )
        .await;
    match outcome {
        Ok(ProviderTestOutcome::Passed) => page(
            StatusCode::OK,
            "Sign-in provider tested",
            "The provider accepts the new address. You can close this page and go on.",
        ),
        Ok(ProviderTestOutcome::Failed(reason)) => {
            page(StatusCode::OK, "Sign-in test failed", reason)
        }
        Ok(ProviderTestOutcome::Refused) => page(
            StatusCode::BAD_REQUEST,
            "Test not accepted",
            "This test is unknown, expired or already used. Start it again from Move Wrapt.",
        ),
        Err(error) => {
            tracing::warn!(%error, "the provider test callback failed");
            page(
                StatusCode::SERVICE_UNAVAILABLE,
                "Test unavailable",
                "The test could not be finished. Try again in a moment.",
            )
        }
    }
}
