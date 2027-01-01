//! Servers that run Wrapt, created from Settings > Move Wrapt (OV4g, plan D1 to D3, D11): the
//! choices with their availability, the DigitalOcean regions and sizes, creating a server (a
//! droplet, an AWS link, a Helm line, an install command), reading one, its setup file, destroy
//! and release. Administrators only; every write also needs a recent sign-in; an agent or a
//! personal access token never reaches these routes (ADR-0057).
//!
//! * `GET /api/v1/admin/move/targets`
//! * `GET /api/v1/admin/move/servers/digitalocean/choices?connection=`
//! * `POST /api/v1/admin/move/servers` (Idempotency-Key)
//! * `GET /api/v1/admin/move/servers/{id}` and `.../setup-file`
//! * `POST /api/v1/admin/move/servers/{id}:destroy` and `:release`
//! * `POST /api/v1/admin/move/servers/{id}:connect`: an own server on the home network, with the
//!   fingerprint it printed (ADR-0125 R1)

use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::{ErrorCode, Problem};
use wrapt_http::idempotency::OmitStoredBody;
use wrapt_http::{ApiError, Ctx, IdempotencyKey, Json};
use wrapt_integrations_api::CloudError;
use wrapt_relocation::servers::store::ServerRow;
use wrapt_relocation_api::{AddressKind, ServerProvider};

use crate::Platform;
use crate::relocation::servers::{
    AddressInput, Choice, CreateInput, Created, DatabaseChoice, ServerData, ServerError,
    TargetOptions, setup_file_of,
};

pub(super) fn routes(platform: Platform) -> wrapt_http::ApiRouter {
    let api = wrapt_http::ApiRouter::<Platform>::new()
        .routes(routes!(admin_move_targets))
        .routes(routes!(admin_move_paired_machines))
        .routes(routes!(admin_move_digitalocean_choices))
        .routes(routes!(admin_move_server_create))
        .routes(routes!(admin_move_server_get))
        .routes(routes!(admin_move_server_setup_file))
        .routes(routes!(admin_move_server_destroy))
        .routes(routes!(admin_move_server_release))
        .routes(routes!(admin_move_server_connect));
    wrapt_http::ApiRouter::new()
        .nest("/api/v1", api)
        .with_state(platform)
}

// ------------------------------------------------------------------ shapes

/// Where Wrapt can go.
#[derive(Serialize, ToSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum MoveTargetChoiceKind {
    Digitalocean,
    Aws,
    Kubernetes,
    OwnServer,
    Existing,
    PairedMachine,
    Computer,
}

/// One choice with whether it can be used now.
#[derive(Serialize, ToSchema)]
struct MoveTargetChoice {
    choice: MoveTargetChoiceKind,
    available: bool,
    /// Why not, in plain words.
    reason: Option<String>,
    /// A stable code for the reason: `not_set_up`, `coming_later` or `runs_here`.
    code: Option<String>,
}

/// A DigitalOcean account the caller may use.
#[derive(Serialize, ToSchema)]
struct MoveCloudConnection {
    id: Uuid,
    /// `org` or `user`.
    scope: String,
    label: String,
    state: String,
}

/// The DigitalOcean accounts the caller may use.
#[derive(Serialize, ToSchema)]
struct MoveDigitalOceanOptions {
    connections: Vec<MoveCloudConnection>,
}

/// The choices of "Where should Wrapt go?".
#[derive(Serialize, ToSchema)]
struct MoveTargetOptions {
    choices: Vec<MoveTargetChoice>,
    /// Present when DigitalOcean is set up on this server.
    digitalocean: Option<MoveDigitalOceanOptions>,
    /// This Wrapt answers at an address that is not a loopback address: it runs on a server.
    runs_on_server: bool,
}

/// A DigitalOcean region.
#[derive(Serialize, ToSchema)]
struct MoveRegion {
    slug: String,
    name: String,
}

/// A DigitalOcean size with at least 4 GB.
#[derive(Serialize, ToSchema)]
struct MoveSize {
    slug: String,
    vcpus: u32,
    memory_mb: u32,
    disk_gb: u32,
    price_hourly: f64,
    price_monthly: f64,
    regions: Vec<String>,
    /// The smallest size whose disk holds three times what the move copies.
    recommended: bool,
}

/// The regions and sizes an account offers.
#[derive(Serialize, ToSchema)]
struct MoveDigitalOceanChoices {
    regions: Vec<MoveRegion>,
    sizes: Vec<MoveSize>,
    /// About how many bytes the move copies.
    estimate_bytes: u64,
}

/// The query of the choices route.
#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
struct ChoicesQuery {
    /// The DigitalOcean account (a connection id).
    connection: Option<Uuid>,
}

/// Where a server comes from.
#[derive(Serialize, Deserialize, ToSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum MoveServerProvider {
    Digitalocean,
    Aws,
    Kubernetes,
    Own,
    Paired,
}

/// How the server's address is certified.
#[derive(Serialize, Deserialize, ToSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum MoveAddressKind {
    /// The admin's own domain, with a public certificate.
    Domain,
    /// A private address or local name, with the server's own certificate.
    HomeNetwork,
}

/// Where the new server's database lives.
#[derive(Deserialize, ToSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum MoveDatabase {
    Cluster,
    External,
}

/// The address the new server answers at.
#[derive(Deserialize, ToSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
struct MoveServerAddress {
    #[garde(skip)]
    kind: MoveAddressKind,
    /// The app's host name, such as `wrapt.example.com` (no `https://`, no path).
    #[garde(length(max = 253))]
    host: String,
    /// The files host name; `files.<host>` when not given.
    #[garde(inner(length(max = 253)))]
    files_host: Option<String>,
}

/// What `POST /admin/move/servers` takes.
#[derive(Deserialize, ToSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
struct CreateMoveServer {
    #[garde(skip)]
    provider: MoveServerProvider,
    /// The DigitalOcean account.
    #[garde(skip)]
    connection: Option<Uuid>,
    /// The region (DigitalOcean, AWS).
    #[garde(inner(length(max = 64)))]
    region: Option<String>,
    /// The size slug (DigitalOcean).
    #[garde(inner(length(max = 64)))]
    size: Option<String>,
    /// The EC2 instance type (AWS); `t3.large` when not given.
    #[garde(inner(length(max = 64)))]
    instance_type: Option<String>,
    /// A short name for the server: lowercase letters, digits and dashes. A paired machine's
    /// server is named after the machine when this is left out.
    #[serde(default)]
    #[garde(length(max = 64))]
    name: String,
    /// A paired machine: the pairing.
    #[garde(skip)]
    pairing: Option<Uuid>,
    /// A paired machine: the fingerprint the admin saw and checked.
    #[garde(inner(length(max = 128)))]
    fingerprint: Option<String>,
    #[garde(dive)]
    address: MoveServerAddress,
    /// Kubernetes only.
    #[garde(skip)]
    database: Option<MoveDatabase>,
}

/// The cloud account a server was created with.
#[derive(Serialize, ToSchema)]
struct MoveServerConnection {
    scope: String,
    label: Option<String>,
}

/// What the server's names should point at, while waiting for them.
#[derive(Serialize, ToSchema)]
struct MoveServerDns {
    /// The app's host name and the files host name.
    names: Vec<String>,
    /// The address to point both at, when Wrapt knows it.
    points_to: Option<String>,
}

/// The move attempt the server is connected to.
#[derive(Serialize, ToSchema)]
struct MoveServerAttempt {
    id: Uuid,
    state: String,
}

/// A server that runs Wrapt, or will. Never holds the setup code or its hash.
#[derive(Serialize, ToSchema)]
struct MoveServerView {
    id: Uuid,
    provider: MoveServerProvider,
    name: String,
    region: Option<String>,
    size: Option<String>,
    price_hourly: Option<f64>,
    /// `requested`, `creating`, `installing`, `waiting_dns`, `waiting_tls`, `answering`,
    /// `connected`, `failed`, `gone`, `destroying`, `destroyed` or `released`.
    state: String,
    /// The app's address.
    address: String,
    files_address: String,
    address_kind: MoveAddressKind,
    public_ipv4: Option<String>,
    /// What went wrong, in plain words, for a `failed` or `gone` server.
    error: Option<String>,
    /// What the server is waiting for now, in plain words.
    waiting_for: Option<String>,
    dns: Option<MoveServerDns>,
    connection: Option<MoveServerConnection>,
    attempt: Option<MoveServerAttempt>,
    /// A server on a paired machine: the pairing.
    pairing: Option<Uuid>,
    /// A server on a paired machine: where the install is (`queued`, `checking`, `pulling`,
    /// `starting`, `opening_port`, `ready`), as the machine reported it last.
    install_step: Option<String>,
    /// An own server on the home network: the fingerprint it printed, checked when it was
    /// connected (`XXXX-XXXX-XXXX`).
    fingerprint: Option<String>,
    created_by: Option<String>,
    created_at: String,
    updated_at: String,
}

/// A server just created, with what the admin needs once.
#[derive(Serialize, ToSchema)]
struct MoveServerCreated {
    #[serde(flatten)]
    server: MoveServerView,
    /// AWS: the quick-create link to open. It holds the hash of the setup code, so this answer is
    /// never kept or replayed.
    aws_link: Option<String>,
    /// Kubernetes: the Helm line. The setup code's hash is in the file `setup_file`, never here.
    helm: Option<String>,
    /// Kubernetes: where to download the setup file the line reads.
    setup_file: Option<String>,
    /// An own server: the one command to run on it. It holds the hash of the setup code, so this
    /// answer is never kept or replayed.
    install_command: Option<String>,
}

// ------------------------------------------------------------------ views

fn provider_view(provider: ServerProvider) -> MoveServerProvider {
    match provider {
        ServerProvider::DigitalOcean => MoveServerProvider::Digitalocean,
        ServerProvider::Aws => MoveServerProvider::Aws,
        ServerProvider::Kubernetes => MoveServerProvider::Kubernetes,
        ServerProvider::Own => MoveServerProvider::Own,
        ServerProvider::Paired => MoveServerProvider::Paired,
    }
}

fn kind_view(kind: AddressKind) -> MoveAddressKind {
    match kind {
        AddressKind::Domain => MoveAddressKind::Domain,
        AddressKind::HomeNetwork => MoveAddressKind::HomeNetwork,
    }
}

fn host_of(origin: &str) -> String {
    url::Url::parse(origin)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_default()
}

fn server_view(data: &ServerData) -> MoveServerView {
    use wrapt_relocation_api::ServerState as S;
    let row: &ServerRow = &data.row;
    let failed = matches!(row.state, S::Failed | S::Gone);
    let waiting = matches!(row.state, S::WaitingDns | S::Answering | S::Requested);
    MoveServerView {
        id: row.id,
        provider: provider_view(row.provider),
        name: row.name.clone(),
        region: row.region.clone(),
        size: row.size.clone(),
        price_hourly: row.price_hourly,
        state: row.state.as_str().to_owned(),
        address: row.address.clone(),
        files_address: row.files_address.clone(),
        address_kind: kind_view(row.address_kind),
        public_ipv4: row.public_ipv4.clone(),
        error: row.error.clone().filter(|_| failed),
        waiting_for: row.error.clone().filter(|_| waiting),
        dns: (row.state.is_unsettled() || row.state == S::Connected).then(|| MoveServerDns {
            names: vec![host_of(&row.address), host_of(&row.files_address)],
            points_to: row.public_ipv4.clone(),
        }),
        connection: row
            .connection_scope
            .clone()
            .map(|scope| MoveServerConnection {
                scope,
                label: data.connection_label.clone(),
            }),
        attempt: data.attempt.map(|(id, state)| MoveServerAttempt {
            id,
            state: state.as_str().to_owned(),
        }),
        pairing: row.pairing,
        install_step: row.install_step.clone(),
        fingerprint: row.fingerprint.clone(),
        created_by: data.created_by.clone(),
        created_at: row.created_at.to_string(),
        updated_at: row.updated_at.to_string(),
    }
}

fn targets_view(options: TargetOptions) -> MoveTargetOptions {
    MoveTargetOptions {
        choices: options
            .choices
            .into_iter()
            .map(|c| MoveTargetChoice {
                choice: match c.choice {
                    Choice::DigitalOcean => MoveTargetChoiceKind::Digitalocean,
                    Choice::Aws => MoveTargetChoiceKind::Aws,
                    Choice::Kubernetes => MoveTargetChoiceKind::Kubernetes,
                    Choice::OwnServer => MoveTargetChoiceKind::OwnServer,
                    Choice::Existing => MoveTargetChoiceKind::Existing,
                    Choice::PairedMachine => MoveTargetChoiceKind::PairedMachine,
                    Choice::Computer => MoveTargetChoiceKind::Computer,
                },
                available: c.available,
                reason: c.reason,
                code: c.code.map(str::to_owned),
            })
            .collect(),
        digitalocean: options
            .digitalocean
            .map(|connections| MoveDigitalOceanOptions {
                connections: connections
                    .into_iter()
                    .map(|c| MoveCloudConnection {
                        id: c.id,
                        scope: c.scope,
                        label: c.label,
                        state: c.state,
                    })
                    .collect(),
            }),
        runs_on_server: options.runs_on_server,
    }
}

fn problem(error: ServerError) -> ApiError {
    let reasoned = |code: ErrorCode, reason: &str, detail: String| {
        ApiError::from_code(code)
            .with_detail(detail)
            .with_extension("reason", reason)
    };
    match error {
        ServerError::Unavailable(text) => {
            reasoned(ErrorCode::ServiceUnavailable, "move_server_unavailable", text)
        }
        ServerError::AddressInvalid(text) => {
            reasoned(ErrorCode::ValidationFailed, "move_address_invalid", text)
        }
        ServerError::Invalid(errors) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} field(s) are invalid.", errors.len()))
                .errors(errors),
        ),
        ServerError::State(text) => reasoned(ErrorCode::Conflict, "move_server_state", text),
        ServerError::FingerprintInvalid => reasoned(
            ErrorCode::ValidationFailed,
            "move_fingerprint_invalid",
            "A fingerprint has 12 letters and digits, such as K7QF-2M9X-HD4P.".to_owned(),
        ),
        ServerError::NameTaken => reasoned(
            ErrorCode::Conflict,
            "move_server_name_taken",
            "A server with that name already exists. Destroy or release it first, or choose another name.".to_owned(),
        ),
        ServerError::PairedFingerprint => reasoned(
            ErrorCode::Conflict,
            "move_paired_fingerprint",
            "That machine is not paired, or its fingerprint is not the one you checked. Look at the machines again.".to_owned(),
        ),
        ServerError::PairedUnavailable(code) => {
            let words = crate::relocation::servers::paired_reason_words(&code);
            reasoned(ErrorCode::Conflict, "move_paired_unavailable", words.to_owned())
                .with_extension("machine_reason", code)
        }
        ServerError::NotFound => ApiError::from_code(ErrorCode::NotFound),
        ServerError::Cloud(error) => cloud_problem(&error),
        ServerError::Move(error) => super::move_source::problem(error),
        ServerError::Internal => ApiError::from_code(ErrorCode::ServiceUnavailable),
    }
}

fn cloud_problem(error: &CloudError) -> ApiError {
    let text = crate::relocation::servers::cloud_words(error);
    let (code, reason) = match error {
        CloudError::Unconfigured => (ErrorCode::ServiceUnavailable, "cloud_unavailable"),
        CloudError::ConnectionMissing => (ErrorCode::Conflict, "cloud_connection_missing"),
        CloudError::NotYours => (ErrorCode::Forbidden, "cloud_connection_not_yours"),
        CloudError::NeedsReauth => (ErrorCode::Conflict, "cloud_reauth_needed"),
        CloudError::Refused { .. } => (ErrorCode::ValidationFailed, "cloud_refused"),
        CloudError::RateLimited => (ErrorCode::RateLimited, "cloud_rate_limited"),
        CloudError::Unreachable => (ErrorCode::ServiceUnavailable, "cloud_unreachable"),
    };
    if matches!(error, CloudError::Unreachable) {
        // 502, like an unreachable machine: the provider is the one that is down.
        let mut problem = Problem::new(code).detail(text);
        problem.status = 502;
        return ApiError::new(problem).with_extension("reason", reason);
    }
    ApiError::from_code(code)
        .with_detail(text)
        .with_extension("reason", reason)
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

// ------------------------------------------------------------------ routes

/// The choices of "Where should Wrapt go?" with whether each can be used now and why not, and
/// the DigitalOcean accounts the caller may use: the company's and the caller's own, never
/// another admin's.
#[utoipa::path(get, path = "/admin/move/targets", operation_id = "admin_move_targets", tag = "admin",
    responses((status = 200, description = "The choices", body = MoveTargetOptions),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access required", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_targets(
    State(platform): State<Platform>,
    cx: Ctx,
) -> Result<Json<MoveTargetOptions>, ApiError> {
    require_admin(cx.principal())?;
    Ok(Json(targets_view(platform.move_targets(&cx).await)))
}

/// One confirmed paired machine and whether Wrapt can move to it now.
#[derive(Serialize, ToSchema)]
struct MovePairedMachine {
    /// The pairing's id.
    pairing: Uuid,
    /// The runner's name.
    runner: String,
    hostname: String,
    /// The machine's fingerprint, the one the admin compares.
    fingerprint: String,
    /// The address Wrapt dials, when it dials the machine.
    address: Option<String>,
    /// The link to the machine.
    link: Option<wrapt_threads_api::RunnerLinkStatus>,
    /// Whether Wrapt can move to it now.
    available: bool,
    /// Its operating system, when available.
    os: Option<String>,
    /// Why not: `update_runner`, `not_connected`, `other_process`, `kind`, `cloud_aws`,
    /// `not_offered`, `not_linux`, `no_helper`, `image_store`, `compose_missing`, `ports_busy` or
    /// `already_installed`.
    reason: Option<String>,
}

/// The confirmed paired machines and whether each can become Wrapt's home, asked live now
/// (administrators; never from an agent).
#[utoipa::path(get, path = "/admin/move/paired-machines", operation_id = "admin_move_paired_machines", tag = "admin",
    responses((status = 200, description = "The machines", body = Vec<MovePairedMachine>),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access required", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_paired_machines(
    State(platform): State<Platform>,
    cx: Ctx,
) -> Result<Json<Vec<MovePairedMachine>>, ApiError> {
    require_admin(cx.principal())?;
    let machines = platform.move_paired_machines(&cx).await.map_err(problem)?;
    Ok(Json(
        machines
            .into_iter()
            .map(|m| MovePairedMachine {
                pairing: m.pairing,
                runner: m.runner,
                hostname: m.hostname,
                fingerprint: m.fingerprint,
                address: m.address,
                link: m.link,
                available: m.available,
                os: m.os,
                reason: m.reason,
            })
            .collect(),
    ))
}

/// The regions and sizes (at least 4 GB) a DigitalOcean account offers, with prices; the
/// smallest size whose disk holds three times what the move copies is marked recommended.
/// `403 cloud_connection_not_yours` for another person's own account.
#[utoipa::path(get, path = "/admin/move/servers/digitalocean/choices", operation_id = "admin_move_digitalocean_choices", tag = "admin",
    params(ChoicesQuery),
    responses((status = 200, description = "The regions and sizes", body = MoveDigitalOceanChoices),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access required, or the account belongs to someone else", body = Problem, content_type = "application/problem+json"),
    (status = 503, description = "DigitalOcean is not set up here", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_digitalocean_choices(
    State(platform): State<Platform>,
    cx: Ctx,
    Query(query): Query<ChoicesQuery>,
) -> Result<Json<MoveDigitalOceanChoices>, ApiError> {
    require_admin(cx.principal())?;
    let Some(connection) = query.connection else {
        return Err(problem(ServerError::Invalid(vec![
            wrapt_core::FieldError::new(
                "/connection",
                "required",
                "Choose the DigitalOcean account to use.",
            ),
        ])));
    };
    let choices = platform
        .move_do_choices(&cx, connection)
        .await
        .map_err(problem)?;
    Ok(Json(MoveDigitalOceanChoices {
        regions: choices
            .regions
            .into_iter()
            .map(|r| MoveRegion {
                slug: r.slug,
                name: r.name,
            })
            .collect(),
        sizes: choices
            .sizes
            .into_iter()
            .map(|s| MoveSize {
                slug: s.slug,
                vcpus: s.vcpus,
                memory_mb: s.memory_mb,
                disk_gb: s.disk_gb,
                price_hourly: s.price_hourly,
                price_monthly: s.price_monthly,
                regions: s.regions,
                recommended: s.recommended,
            })
            .collect(),
        estimate_bytes: choices.estimate_bytes,
    }))
}

fn create_input(body: CreateMoveServer) -> CreateInput {
    CreateInput {
        provider: match body.provider {
            MoveServerProvider::Digitalocean => ServerProvider::DigitalOcean,
            MoveServerProvider::Aws => ServerProvider::Aws,
            MoveServerProvider::Kubernetes => ServerProvider::Kubernetes,
            MoveServerProvider::Own => ServerProvider::Own,
            MoveServerProvider::Paired => ServerProvider::Paired,
        },
        connection: body.connection,
        region: body.region,
        size: body.size,
        instance_type: body.instance_type,
        name: body.name,
        address: AddressInput {
            kind: match body.address.kind {
                MoveAddressKind::Domain => AddressKind::Domain,
                MoveAddressKind::HomeNetwork => AddressKind::HomeNetwork,
            },
            host: body.address.host,
            files_host: body.address.files_host,
        },
        pairing: body.pairing,
        fingerprint: body.fingerprint,
        database: body.database.map(|d| match d {
            MoveDatabase::Cluster => DatabaseChoice::Cluster,
            MoveDatabase::External => DatabaseChoice::External,
        }),
    }
}

/// Creates a server that will run Wrapt (administrators, with a sign-in from the last 15
/// minutes). DigitalOcean: the server is recorded before the provider is called, and its user
/// data installs Wrapt and waits for this computer. AWS: `aws_link`, a filled-in quick-create
/// link. Kubernetes: `helm`, one line, and `setup_file`, where to download the file it reads. An
/// own server: `install_command`. The AWS and own-server answers hold the hash of the setup code,
/// so they are `Cache-Control: no-store` and not kept by the idempotency layer (a retry with the
/// same key answers `409` without them). `503 move_server_unavailable` for a choice that is not
/// set up, `422 move_address_invalid`, `403 cloud_connection_not_yours`, the provider's own
/// refusals as `cloud_*`.
#[utoipa::path(post, path = "/admin/move/servers", operation_id = "admin_move_server_create", tag = "admin",
    params(("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key.")),
    request_body = CreateMoveServer,
    responses(
        (status = 201, description = "The server", body = MoveServerCreated),
        (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Admin access or recent sign-in required, or cloud_connection_not_yours", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "plugins_installed; a retry with the same Idempotency-Key of an AWS or own-server creation (its answer is never kept); the name is taken; or the provider needs the account connected again", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "move_address_invalid, an invalid field, or cloud_refused", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "move_server_unavailable, or the provider could not be reached", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_server_create(
    State(platform): State<Platform>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(body): Json<CreateMoveServer>,
) -> Result<Response, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    let Created {
        row,
        aws_link,
        helm,
        install_command,
    } = platform
        .move_server_create(&cx, create_input(body))
        .await
        .map_err(problem)?;
    let data = platform
        .move_server_get(&cx, row.id)
        .await
        .map_err(problem)?;
    let secret = aws_link.is_some() || install_command.is_some();
    let setup_file = helm
        .is_some()
        .then(|| format!("/api/v1/admin/move/servers/{}/setup-file", row.id));
    let mut response = (
        StatusCode::CREATED,
        Json(MoveServerCreated {
            server: server_view(&data),
            aws_link,
            helm,
            setup_file,
            install_command,
        }),
    )
        .into_response();
    if secret {
        response = no_store(response);
        response.extensions_mut().insert(OmitStoredBody);
    }
    Ok(response)
}

/// One server (administrators): never the setup code or its hash.
#[utoipa::path(get, path = "/admin/move/servers/{id}", operation_id = "admin_move_server_get", tag = "admin",
    params(("id" = Uuid, Path, description = "The server")),
    responses((status = 200, description = "The server", body = MoveServerView),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access required", body = Problem, content_type = "application/problem+json"),
    (status = 404, description = "No such server", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_server_get(
    State(platform): State<Platform>,
    cx: Ctx,
    Path(id): Path<Uuid>,
) -> Result<Json<MoveServerView>, ApiError> {
    require_admin(cx.principal())?;
    let data = platform.move_server_get(&cx, id).await.map_err(problem)?;
    Ok(Json(server_view(&data)))
}

/// The file the Helm line reads, `setup-token.sha256`: the hash of the setup code and a newline
/// (administrators; `no-store`). Only while the server is not settled.
#[utoipa::path(get, path = "/admin/move/servers/{id}/setup-file", operation_id = "admin_move_server_setup_file", tag = "admin",
    params(("id" = Uuid, Path, description = "The Kubernetes server")),
    responses((status = 200, description = "The setup file", content_type = "text/plain"),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access required", body = Problem, content_type = "application/problem+json"),
    (status = 404, description = "No such Kubernetes server", body = Problem, content_type = "application/problem+json"),
    (status = 409, description = "move_server_state: the server is settled", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_server_setup_file(
    State(platform): State<Platform>,
    cx: Ctx,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_admin(cx.principal())?;
    let content = setup_file_of(&platform, id).await.map_err(problem)?;
    let mut response = (StatusCode::OK, content).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"setup-token.sha256\""),
    );
    Ok(no_store(response))
}

/// Destroys a DigitalOcean server at the provider (administrators, with a recent sign-in).
/// Allowed while no move is started for it: before Start, or after the move was cancelled.
/// `409 move_server_state` otherwise.
#[utoipa::path(post, path = "/admin/move/servers/{id}:destroy", operation_id = "admin_move_server_destroy", tag = "admin",
    params(("id" = Uuid, Path, description = "The server")),
    responses((status = 200, description = "The server, destroyed", body = MoveServerView),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access or recent sign-in required, or cloud_connection_not_yours", body = Problem, content_type = "application/problem+json"),
    (status = 404, description = "No such server", body = Problem, content_type = "application/problem+json"),
    (status = 409, description = "move_server_state", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_server_destroy(
    State(platform): State<Platform>,
    cx: Ctx,
    Path(id): Path<Uuid>,
) -> Result<Json<MoveServerView>, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    platform
        .move_server_destroy(&cx, id)
        .await
        .map_err(problem)?;
    let data = platform.move_server_get(&cx, id).await.map_err(problem)?;
    Ok(Json(server_view(&data)))
}

/// Forgets a server: Wrapt stops tracking it and nothing happens at the provider (any provider;
/// administrators, with a recent sign-in). Same state rule as destroy.
#[utoipa::path(post, path = "/admin/move/servers/{id}:release", operation_id = "admin_move_server_release", tag = "admin",
    params(("id" = Uuid, Path, description = "The server")),
    responses((status = 200, description = "The server, released", body = MoveServerView),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 404, description = "No such server", body = Problem, content_type = "application/problem+json"),
    (status = 409, description = "move_server_state", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_server_release(
    State(platform): State<Platform>,
    cx: Ctx,
    Path(id): Path<Uuid>,
) -> Result<Json<MoveServerView>, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    platform.move_server_release(id).await.map_err(problem)?;
    let data = platform.move_server_get(&cx, id).await.map_err(problem)?;
    Ok(Json(server_view(&data)))
}

/// What `POST /admin/move/servers/{id}:connect` takes.
#[derive(Deserialize, ToSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
struct ConnectMoveServer {
    /// The fingerprint the new server printed (`wrapt server up`, `wrapt server status`), such as
    /// `K7QF-2M9X-HD4P`. Case, spaces and dashes do not matter.
    #[garde(length(max = 64))]
    fingerprint: String,
}

/// Connects the move to an own server on the home network once the admin typed the fingerprint
/// it printed (administrators, with a recent sign-in; ADR-0125 R1). The server must sign the
/// handshake with the key of that fingerprint before anything of the claim is sent; one connect
/// runs at a time for a server.
#[utoipa::path(post, path = "/admin/move/servers/{id}:connect", operation_id = "admin_move_server_connect", tag = "admin",
    params(("id" = Uuid, Path, description = "The server")),
    request_body = ConnectMoveServer,
    responses((status = 200, description = "The server, connected", body = MoveServerView),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 404, description = "No such server", body = Problem, content_type = "application/problem+json"),
    (status = 409, description = "fingerprint_mismatch or fingerprint_unavailable (nothing was sent; the server is unchanged); move_server_state (another kind of server, not answering, changed meanwhile, or already being connected); target_unreachable (asked again from the start); attempt_exists; or the new server's refusal (target_not_fresh, target_older, unknown_code, ...), which fails the server", body = Problem, content_type = "application/problem+json"),
    (status = 422, description = "move_fingerprint_invalid: not 12 letters and digits; or longer than 64 characters", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_server_connect(
    State(platform): State<Platform>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    Json(body): Json<ConnectMoveServer>,
) -> Result<Json<MoveServerView>, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    platform
        .move_server_connect(&cx, id, &body.fingerprint)
        .await
        .map_err(problem)?;
    let data = platform.move_server_get(&cx, id).await.map_err(problem)?;
    Ok(Json(server_view(&data)))
}
