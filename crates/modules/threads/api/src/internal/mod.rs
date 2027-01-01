//! The internal sandbox API (plan AG6a D4): the contract between the Threads core and the
//! sandbox side. **Stable and documented**: the control plane (`wrapt-sandbox control`, AG6c),
//! threadd (AG6c) and the console gateway (AG4) build against it. Changes are additive only
//! (new optional fields, new routes); a rename or removal needs a new version of the route.
//!
//! # The VM is a regular dev machine
//!
//! There is no egress tier in the VM's path: the machine
//! has internet access like any developer's. Nothing here injects or proxies a token. The agent
//! token and the harness credentials come from `GET /sandbox/{id}/credentials`
//! ([`SandboxCredentials`]), the model-provider seat from `GET /sandbox/{id}/seat`; threadd holds
//! them in memory or on tmpfs only. The `egress` entries a repository declares
//! ([`RepoConfigEntry`]) feed only the policy of the server-side internet tools
//! (`internet.fetch`, `internet.search`).
//!
//! # Where it is served
//!
//! On the sandbox listener under `/api/internal` (see [`paths`]), never on the main listener and
//! never in the public OpenAPI. Callers are service accounts holding `sandbox:admin` that are
//! **also** listed in `[threads] control_plane_accounts`; with an empty list every route answers
//! `403`. Bodies are JSON; errors are `application/problem+json` ([`InternalProblem`]).
//!
//! # Idempotency
//!
//! Every `POST` carries an `Idempotency-Key` header ([`IDEMPOTENCY_KEY`]). A retry with the same
//! key and body follows ADR-0004's replay authorization: a stored `2xx` JSON answer with no
//! declared resources is `409 conflict` with `completed_status`; read the resource instead.
//! The state report is additionally idempotent per
//! `(sandbox, generation, transition, attempt)` ([`StateReport`]) and event batches per
//! `event_id` ([`EventBatch`]). Session archives deduplicate by `(thread, sha256)` even with a
//! new key ([`SessionArchivePart`]). `GET`s are safe to repeat.
//!
//! # Fencing
//!
//! Two counters keep delayed traffic from acting on a newer reality:
//!
//! * **`generation`** is bumped on every new desired state of a sandbox. Every call names the
//!   generation it acts for. A stale generation is refused with `409 stale_generation`
//!   ([`InternalErrorCode::StaleGeneration`]), except [`EventBatch`]es: those are history (the
//!   transcript flushed while suspending) and are stored, but change no derived state (thread
//!   status, driver, approvals, usage of the live generation).
//! * **`lease_fence`** identifies a seat lease. Seat delivery, credential write-back and limit
//!   reports name it. A stale fence is refused with `410 lease_moved`
//!   ([`InternalErrorCode::LeaseMoved`]) and changes nothing, so a late report from the old
//!   holder never cools the replacement bucket.
//!
//! # Routes
//!
//! | Route | Body / answer |
//! |---|---|
//! | `GET /sandbox/commands?wait=20s&after=<cursor>` | [`CommandsResponse`], or `204` after the wait |
//! | `POST /sandbox/runners/{name}:announce`, `GET /sandbox/runners/{name}` | [`RunnerAnnounce`] -> [`RunnerProfileView`]; the profile and its lease epoch |
//! | `POST /sandbox/runners/{name}:release` | [`RunnerRelease`] -> [`RunnerReleased`]; a paired runner's machine says that the former controller has ended, so its lease need not be waited out |
//! | `POST /sandbox/runners/{name}:rebind` | [`RunnerRebind`] -> [`RunnerProfileView`]; the managed local runner's one identity move (OV3); `409 runner_identity_changed` in every other case |
//! | `GET /sandbox/runners/{name}/secrets/{secret}?owner=` | [`RunnerSecretDelivery`] (`Cache-Control: no-store`); `404` unless the profile references `store:{secret}`; `409 runner_owned` while another owner holds the lease; acquires no lease |
//! | `POST /sandbox/{id}/state` | [`StateReport`] -> [`StateAck`] |
//! | `POST /sandbox/{id}/steps` | [`StepReport`] -> [`StepAck`] |
//! | `GET /sandbox/{id}/binding` | [`ThreadBinding`] (= `/run/wrapt/thread.json`) |
//! | `POST /sandbox/{id}/repo-config` | [`RepoConfig`] -> [`RepoConfigAck`] |
//! | `GET /sandbox/{id}/seat?generation=&fence=` | [`SeatDelivery`] (`Cache-Control: no-store`) |
//! | `GET /sandbox/{id}/credentials?generation=` | [`SandboxCredentials`] (`Cache-Control: no-store`) |
//! | `GET /sandbox/{id}/skills/{name}/{version}?generation=` | [`SandboxSkill`] (`Cache-Control: no-store`); `404` unless the thread pinned that name and version |
//! | `GET /sandbox/{id}/harness-skills/{plugin}/{version}/{name}?generation=` | [`SandboxHarnessSkill`] (`Cache-Control: no-store`); `404` unless the thread's pins include that plugin and version and the plugin has that skill; `410 harness_content_gone` when the pinned files were purged |
//! | `POST /sandbox/credentials/{id}:writeBack` | [`WriteBack`] -> [`WriteBackAck`] |
//! | `POST /sandbox/{id}/events` | [`EventBatch`] -> [`EventBatchAck`] |
//! | `GET /sandbox/{id}/driver-commands?wait=20s&after=<seq>&generation=` | [`DriverCommandsResponse`] |
//! | `POST /sandbox/{id}/driver-commands/{seq}:ack` | [`DriverCommandAck`] |
//! | `POST /sandbox/{id}/limits` | [`LimitReport`] -> [`LimitAck`] |
//! | `POST /sandbox/{id}/session-archive` | [`SessionArchivePart`] -> [`SessionArchivePartAck`] |
//! | `GET /sandbox/{id}/session-archive?session_id=` | [`SessionArchive`] or `404` |
//! | `GET /sandbox/{id}/files/{file_id}` | The bytes of a file a message of the thread names (TC6): `200`, `Content-Type` = the file's sniffed type, `Content-Length`, `Cache-Control: no-store`, `X-Content-Type-Options: nosniff`. **Not** a control-plane route: the caller is the thread's own agent token bound to sandbox `{id}` (`x-wrapt-sandbox`) whose subject is the thread; any other principal is `403`; a file no message of the thread names (or since deleted) is `404` |
//! | `POST /sandbox/v1/tunnel-identities` | [`TunnelIdentityRequest`] -> [`TunnelIdentityResponse`] (`Cache-Control: no-store`, never stored by the idempotency layer); `404`, `403 runner_not_bound`, `409 sandbox_terminated`, `503 tunnel_unavailable` (OV4c D9) |

mod archive;
mod binding;
mod command;
mod credentials;
mod driver;
mod error;
mod events;
mod pairing;
pub mod paths;
mod runner;
mod seat;
mod skills;
mod state;
mod token;
mod tunnel;

pub use archive::{SessionArchive, SessionArchivePart, SessionArchivePartAck, SessionArchiveQuery};
pub use binding::{
    BindingAccount, BindingAgentConfig, BindingEnvValue, BindingHarness, BindingHarnessSkill,
    BindingHook, BindingLibrarySkill, BindingMcpServer, BindingOwner, BindingRepositoryKey,
    BindingSeat, BindingSource, BindingStep, BindingStepRun, RepoConfig, RepoConfigAck,
    RepoConfigEntry, RepoSpec, ThreadBinding,
};
pub use command::{CommandsQuery, CommandsResponse, SandboxCommand};
pub use credentials::{
    AgentCredential, CredentialsQuery, DeliveredCredential, GithubCredential, SandboxCredentials,
};
pub use driver::{
    ACK_STALE_GENERATION, DriverCommand, DriverCommandAck, DriverCommandBody, DriverCommandsQuery,
    DriverCommandsResponse, SendAttachment,
};
pub use error::{InternalErrorCode, InternalProblem};
pub use events::{AssignedSeq, EventBatch, EventBatchAck, NewEvent};
pub use pairing::{
    CLAIM_PATH as PAIRING_CLAIM_PATH, PairingClaimLink, PairingClaimResponse, PairingErrorCode,
    PairingProblem, RUNNER_LINK_PATH, STATUS_PATH as PAIRING_STATUS_PATH, runner_proxy_paths,
};
pub use runner::{
    RunnerAnnounce, RunnerProfileView, RunnerRebind, RunnerRelease, RunnerReleased,
    RunnerSecretDelivery, RunnerSecretQuery, is_own_docker,
};
pub use seat::{
    LimitAck, LimitReport, LimitSignal, SeatDelivery, SeatQuery, SeatSecret, WriteBack,
    WriteBackAck,
};
pub use skills::{SandboxHarnessSkill, SandboxSkill, SandboxSkillFile, SkillQuery};
pub use state::{
    CAPABILITY_ATTACHMENTS_V1, CAPABILITY_CONTEXT_V1, CAPABILITY_EFFORT_DEFAULT_V1,
    CAPABILITY_GIT_STATUS_V1, CAPABILITY_HARNESS_V1, CAPABILITY_MODEL_CONTROLS_V1,
    CAPABILITY_OPENCODE_CONSOLE_V1, CAPABILITY_OPENCODE_V1, CAPABILITY_PLAN_MODE_V1,
    CAPABILITY_REFRESH_CREDENTIALS_V1, CAPABILITY_RELAY_MODEL_CONTROLS_V1,
    CAPABILITY_RELAY_OPENCODE_V1, CAPABILITY_RELAY_PLAN_MODE_V1,
    CAPABILITY_RELAY_REFRESH_CREDENTIALS_V1, CAPABILITY_SKILLS_V1, CAPABILITY_START_FROM_V1,
    MachineInfo, MachineLimits, ReportError, ReportErrorClass, StateAck, StateReport, StepAck,
    StepItem, StepReport, Transition, UnsupportedFeature, step_keys,
};
pub use token::{ClientToken, ClientTokenError};
pub use tunnel::{TunnelIdentityRequest, TunnelIdentityResponse};

/// The header every `POST` must carry.
pub const IDEMPOTENCY_KEY: &str = "Idempotency-Key";
/// The longest `wait` a long poll honours.
pub const MAX_WAIT_SECONDS: u64 = 20;
