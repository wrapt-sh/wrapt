//! Local readers for the core wire contract; no dependency on the core Threads module.
//!
//! G4b relay envelopes (`t` is always required):
//! ```json
//! {"t":"need_seat","fence":3}
//! {"t":"seat","delivery":{"lease_id":"lease-example","fence":3,"credential_id":"credential-example","credential_type":"codex_auth_json","secret":"{\"token\":\"fictional\"}"}}
//! {"t":"seat_unavailable","reason":"lease_moved"}
//! {"t":"write_back","id":"0190a1b2-0000-7000-8000-000000000001","credential_id":"credential-example","generation":7,"fence":3,"content":"{\"token\":\"fictional-refreshed\"}"}
//! {"t":"write_back_ack","id":"0190a1b2-0000-7000-8000-000000000001","result":"stored"}
//! {"t":"limit","generation":7,"lease_fence":3,"signal":"limit_hit","resets_at":"2026-10-25T12:30:00Z","five_hour_pct":99.0,"weekly_pct":20.0}
//! {"t":"need_credentials","generation":7,"request":12}
//! {"t":"credentials","request":12,"agent":{"grant_id":"gr_example","token":"fictional-token","expires_at":"2026-10-25T12:30:00Z","refresh_after":"2026-10-25T12:15:00Z"},"credentials":{"acme-harness.acme":{"provider":"acme","token":"fictional-acme-token","base_url":"https://acme.example","env":{"ACME_API_TOKEN":"token"}}}}
//! {"t":"credentials_unavailable","request":12,"reason":"unavailable"}
//! {"t":"need_skill","generation":7,"name":"release-notes","version":3}
//! {"t":"skill","name":"release-notes","version":3,"digest":"<64 hex>","files":[{"path":"SKILL.md","executable":false,"content_b64":"LS0tCg=="}]}
//! {"t":"skill_unavailable","name":"release-notes","version":3,"reason":"unknown"}
//! {"t":"need_skill","generation":7,"name":"triage","plugin":"example-harness","plugin_version":"1.2.0"}
//! {"t":"skill","plugin":"example-harness","plugin_version":"1.2.0","name":"triage","digest":"<64 hex>","files":[{"path":"SKILL.md","executable":false,"content_b64":"LS0tCg=="}]}
//! {"t":"skill_unavailable","plugin":"example-harness","plugin_version":"1.2.0","name":"triage","reason":"harness_content_gone"}
//! {"t":"shutdown","deadline_ms":30000}
//! {"t":"stopped","dirty":false,"write_back_confirmed":true}
//! ```
//! Attachments (`attachments_v1`): a `send` command may carry `"attachments":[{"name":"plan.pdf","file_id":"<uuid>"}]`.
//! Before the driver sees it, threadd downloads each file with `GET {WRAPT_URL}/api/internal/sandbox/{sandbox}/files/{file_id}`
//! (`Authorization: Bearer <agent token>`, `x-wrapt-sandbox: <sandbox key>`, no redirects, at most 25 MiB) into
//! `<workdir>/.harness/uploads/<file_id>/<sanitized name>`. The driver's `send` then carries
//! `{"t":"send","text":"...","attachments":[{"name":"plan.pdf","file_id":"<uuid>","path":"/data/workspace/.harness/uploads/<uuid>/plan.pdf"},{"name":"T-205"}],"interrupt":false}`;
//! an entity ref stays `{"name"}`. Any failed download fails the command (`attachment download failed`) and queues a
//! system event with code `attachments.failed`; the message is not sent to the agent.
//! `seat_unavailable.reason`: `lease_moved | scrub_pending | none`.
//! `write_back_ack.result`: `stored | unchanged | lease_moved | failed`.
//! `need_credentials.request` is optional: a number that grows with every request the guest
//! sends. The control plane echoes it as `request` in the `credentials` or
//! `credentials_unavailable` reply (omitted when the request had none). The guest ignores a
//! reply numbered at or below one it already applied and never installs GitHub from a reply to
//! a request sent before its latest `refresh_credentials`; a reply without `request` (an older
//! control plane) is judged by arrival order alone.
//! `credentials_unavailable.reason`: `grant_revoked | stale_generation | unknown | unavailable`.
//! `skill_unavailable.reason`: `stale_generation | unknown | harness_content_gone | unavailable`.
//! A harness skill (PL6, `harness_v1`) is asked with `plugin` and `plugin_version` instead of `version`
//! and answered with the same two fields and no `version`. `hello` carries
//! `capabilities` (`["skills_v1", "harness_v1", "refresh_credentials_v1", "start_from_v1", "attachments_v1"]`; `harness_v1`: the binding's `harnesses` and a `need_skill` with `plugin`; `start_from_v1`: a repo's `start_from` is the branch a new work branch starts from where the repository has it; `attachments_v1`: a `send` command's `attachments` may name uploaded files, `{name, file_id}`, which threadd downloads before the driver sees the message): the control plane reports them with the ready state, and
//! the core starts a thread with library skills only on a guest that announces `skills_v1`
//! (`model_controls_v1`: the guest understands the `set_model` command and a binding with `effort`,
//! `fast` or `autonomy` `auto`; the control plane reports it as `relay_model_controls_v1`)
//! (`plan_mode_v1`: the guest understands `plan: true` on a `send` command, which runs that turn in
//! plan mode and asks for a `plan` approval; the control plane reports it as `relay_plan_mode_v1`)
//! (`refresh_credentials_v1`: the guest understands the `refresh_credentials` command, which
//! fetches credentials again at once; a reply to a request sent before it never installs GitHub;
//! `git_status_v1`: the guest pushes `git.status` system events (kind `git.status`, `data`
//! `{"repos":[{"repo","branch","ahead","files_changed","additions","deletions","files":[{"path","additions","deletions","status"}],"more"}]}`,
//! at most 200 files per repository and 256 KiB of data); only the newest is kept in the outbox;
//! `context_v1`: the guest's driver sends `context.report` events (`{"used","window"?}`, once per turn);
//! only the newest is kept in the outbox;
//! `effort_default_v1`: the guest's driver treats a `set_model` without `effort` as the model's own
//! default effort, so Claude Code drops an earlier level; the core sends a Claude thread's
//! `effort: null` only to a guest that announces it)
//! (ADR-0094 decision 8). A library skill is a manifest in the binding (`library_skills`:
//! name, version, digest, size, never content); threadd fetches each with `need_skill`, checks
//! the canonical digest and the format again (decision 9) and installs it before the agent
//! starts. `skill` and `skill_unavailable` use the deferred channel like archive replies.
//! `credentials.credentials` is omitted when no harness declares one. Limit's three window/time fields are
//! optional (omitted when absent). Write-back ids are fresh UUIDs, retained on every resend.
//! Fenced output uses the driver's immutable activation, never a later binding. Deliveries
//! and acknowledgements go directly to their owning services over bounded, awaited mpsc;
//! only `archive_ack`, `restore_session` and `restore_unavailable` use the G4c deferred channel. Credentials
//! have no response generation: the control plane must serialize replies with binding adoption
//! and never deliver an old generation's credential after pushing a newer binding.
//!
//! G4c session archive envelopes (agent is `claude | codex`):
//! ```json
//! {"t":"archive","id":"0190a1b2-0000-7000-8000-000000000001","agent":"claude","session_id":"0190a1b2-0000-7000-8000-00000000000b","path":"projects/-data-workspace/0190a1b2-0000-7000-8000-00000000000b.jsonl","sha256":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855","part":0,"parts":1,"content_b64":"H4sIAAAAAAAA/wMAAAAAAAAAAAA="}
//! {"t":"archive_ack","id":"0190a1b2-0000-7000-8000-000000000001","result":"stored"}
//! {"t":"need_restore","agent":"claude","session_id":"0190a1b2-0000-7000-8000-00000000000b"}
//! {"t":"restore_session","agent":"claude","session_id":"0190a1b2-0000-7000-8000-00000000000b","path":"projects/-data-workspace/0190a1b2-0000-7000-8000-00000000000b.jsonl","sha256":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855","part":0,"parts":1,"content_b64":"H4sIAAAAAAAA/wMAAAAAAAAAAAA="}
//! {"t":"restore_unavailable","agent":"claude","session_id":"0190a1b2-0000-7000-8000-00000000000b","reason":"none"}
//! ```
//! `archive_ack.result`: `stored | failed`; `restore_unavailable.reason`: `none | failed`.
//! `sha256` is lowercase hex over the uncompressed file. Gzip bytes (at most 32 MiB) are
//! standard padded base64, split into consecutive slices of at most 768 KiB of text.
//! `part` is zero-based; `parts` is the total. Every slice has the same metadata and archive
//! id; retries keep that id until newer content replaces it. Archive parts are sent in order;
//! restore parts may arrive in any order, and identical duplicate parts are idempotent.
//! `path` is relative to CLAUDE_CONFIG_DIR (`projects/<dir>/<session_id>.jsonl`) or CODEX_HOME
//! (`sessions/YYYY/MM/DD/rollout-…-<thread_id>.jsonl`), both under data-root/home. Session
//! archive envelopes have no lease fence; G8/G8b apply the relay's sandbox generation at core
//! storage. Subscription write-back and limit envelopes retain their immutable G4b fences.
//!
//! G5a terminal driver-supervision report (not a normal shutdown acknowledgement):
//! ```json
//! {"t":"driver_failed","detail":"Agent process crashed five times within ten minutes"}
//! ```
//! The control plane maps this to `error {class: driver_failed, retryable: false}` and a
//! failed start_agent step. No `stopped` envelope is generated by a crash budget failure.
//! `<run-dir>/driver.json` is public, mode 0644 and replaced atomically on settled changes:
//! `{"driver":"chat","agent":"claude","session_id":"fictional-session"}`.
//! driver is `none | chat | console`; agent/session_id may be null before an identity exists.
//! Transient switching is observable through the supervisor API, never a shim owner value.
//!
//! Driver command `approve` (AG6a contract): only an approval id the current driver
//! instance raised (`approval.requested`) and has not resolved (`approval.resolved`) is
//! forwarded, once; a decision for any other id is dropped and acknowledged `skipped`
//! (`detail: "unknown approval"`).
//!
//! G6 start-step envelopes, with the generation captured when work began:
//! ```json
//! {"t":"steps","generation":7,"steps":[{"key":"fetch_repos","state":"running","started_at":"2026-10-25T09:00:00Z"}]}
//! {"t":"steps","generation":7,"steps":[{"key":"fetch_repos","state":"done","started_at":"2026-10-25T09:00:00Z","finished_at":"2026-10-25T09:00:01Z"}]}
//! {"t":"repo_config","generation":7,"repos":[{"repo":"wrapt-example/shop","egress":["api.example"],"harness_opt_in":{"acme-harness":true}}]}
//! ```
//! G8 posts the bodies without `t` to `POST /api/internal/sandbox/{id}/steps` (StepReport)
//! and `/repo-config` (RepoConfig), preserving the envelope's generation on retries, including
//! a late background setup result. Step states are `running | done | failed | skipped`;
//! final states include finished_at and may include a credential-free detail. Each step's
//! running/final pair retains started_at. RepoConfig has one entry per bound repository,
//! empty egress when absent, `harness_opt_in` when it declares one, and precedes start_agent. These domains are metadata;
//! thread machines have normal internet access and agents use no egress proxy (plan §0).
//! A failed `fetch_repos` (clone, checkout or configuration failure) ends provisioning:
//! G8 also reports `error {class: repo_access, retryable: false}`. No later step runs.
//! Setup failure instead emits a system `setup.failed` event and permits agent startup.
//! threadd never reports reserve_capacity, start_vm or attach_workspace.
//! Shutdown dirty is computed after stopping agents: uncommitted files, commits ahead of
//! upstream (origin/base_branch when no upstream), or any Git error make it true.

use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Driver handshake fields checked before transferring the socket to G5.
#[derive(Deserialize)]
pub struct DriverHello {
    /// One-use process nonce registered by the supervisor.
    pub nonce: String,
    /// Driver version, required even before the full supervisor exists.
    pub version: String,
}

/// The binding fields the daemon and its supervisor use; unknown fields are ignored.
#[derive(Clone, Deserialize)]
pub struct ThreadBinding {
    /// Binding format version.
    pub schema: u8,
    /// Human-readable thread key.
    pub thread: String,
    /// The thread's id in the core (a UUID): unlike the key, never the same for two threads of
    /// two Wrapts or of one Wrapt before and after its database was reset. Absent from an older
    /// core.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Sandbox key.
    pub sandbox: String,
    /// Incarnation fence.
    pub generation: u64,
    /// Workspace resume hint (G5 also checks the session files).
    pub resume: bool,
    /// Git identity.
    pub owner: BindingOwner,
    /// Agent name.
    pub agent: String,
    /// Model id.
    pub model: String,
    /// `autonomous`, `ask` or `auto` (`auto`: Claude only, never a loop run).
    pub autonomy: String,
    /// Reasoning effort: `low | medium | high | xhigh | max`; absent for the agent's default.
    #[serde(default)]
    pub effort: Option<String>,
    /// Fast mode (Claude only); omitted by the core when off.
    #[serde(default)]
    pub fast: bool,
    /// Desired driver mode.
    pub driver: String,
    /// Known agent session, when one exists.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Repository branches.
    pub repos: Vec<RepoSpec>,
    /// Workspace context document.
    pub context_md: String,
    /// Seat metadata, never the credential itself.
    #[serde(default)]
    pub seat: Option<BindingSeat>,
    /// `none` when the model needs no account (OS5d-1 D5); see [`Self::needs_no_account`]. Absent
    /// from an older core.
    #[serde(default)]
    pub account: Option<String>,
    /// `interactive` (default) or `loop_run`; any other value is treated as interactive.
    #[serde(default = "default_kind")]
    pub kind: String,
    /// Names of bundled skills the thread needs; checked before the agent starts.
    #[serde(default)]
    pub skills: Vec<String>,
    /// The library skills (ADR-0094) the thread pinned: a manifest only. Each is fetched with
    /// `need_skill` before the agent starts. Absent from an older core: none.
    #[serde(default)]
    pub library_skills: Vec<BindingLibrarySkill>,
    /// The plugin harnesses (PL6) pinned to the thread: secret-free content of enabled harness
    /// plugins. Absent from an older core or a thread with none: empty, and nothing is done.
    /// A malformed entry is dropped (the rest of the binding stays usable).
    #[serde(default, deserialize_with = "lenient_harnesses")]
    pub harnesses: Vec<BindingHarness>,
}

/// One library skill in the binding manifest.
#[derive(Clone, Debug, Deserialize)]
pub struct BindingLibrarySkill {
    /// The skill name.
    pub name: String,
    /// The pinned content version.
    pub version: i32,
    /// SHA-256 of the canonical file list, lowercase hex; the delivery must match it.
    pub digest: String,
    /// The total size of the files in bytes.
    #[serde(default)]
    pub size: i64,
}

/// One plugin harness of the binding (PL6). Every field is optional and unknown fields are
/// ignored, so a newer core never breaks an older threadd.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct BindingHarness {
    /// The plugin id.
    pub plugin: String,
    /// The pinned plugin version.
    #[serde(default)]
    pub version: String,
    /// The content hash of the pinned version.
    #[serde(default)]
    pub digest: String,
    /// Skill manifests; each is fetched with `need_skill` carrying `plugin`.
    #[serde(default)]
    pub skills: Vec<BindingHarnessSkill>,
    /// Agent-config Markdown fragments.
    #[serde(default)]
    pub agent_config: Vec<BindingAgentConfig>,
    /// The settings fragment; only `hooks` and `env` are ever used.
    #[serde(default)]
    pub settings: Option<Value>,
    /// MCP servers.
    #[serde(default)]
    pub mcp_servers: Vec<BindingMcpServer>,
    /// Hooks (event and shell command).
    #[serde(default)]
    pub hooks: Vec<BindingHook>,
    /// Thread steps.
    #[serde(default)]
    pub steps: Vec<BindingStep>,
    /// The keys of the harness's `thread.yaml` block (informational).
    #[serde(default)]
    pub repository: Vec<Value>,
    /// Egress hosts (informational: threads have direct internet access).
    #[serde(default)]
    pub egress: Vec<String>,
}

/// A skill of a harness in the manifest.
#[derive(Clone, Debug, Deserialize)]
pub struct BindingHarnessSkill {
    /// The skill name.
    pub name: String,
    /// SHA-256 of the canonical file list, lowercase hex.
    #[serde(default)]
    pub digest: String,
    /// Total size in bytes.
    #[serde(default)]
    pub size: i64,
}

/// An agent-config fragment.
#[derive(Clone, Debug, Deserialize)]
pub struct BindingAgentConfig {
    /// The file name inside the plugin.
    pub name: String,
    /// The Markdown.
    #[serde(default)]
    pub markdown: String,
}

/// An MCP server of a harness.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct BindingMcpServer {
    /// The server id.
    pub id: String,
    /// A stdio server's program.
    #[serde(default)]
    pub command: Option<String>,
    /// Its arguments.
    #[serde(default)]
    pub args: Vec<String>,
    /// A remote server's URL.
    #[serde(default)]
    pub url: Option<String>,
    /// Environment: `{credential, field}` or `{literal}`.
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, BindingEnvValue>,
    /// Tool names the agent may use from this server (Codex only; empty means all).
    #[serde(default)]
    pub enabled_tools: Vec<String>,
}

/// An environment value of an MCP server.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct BindingEnvValue {
    /// Set: the value is a credential field, delivered in the agent environment.
    #[serde(default)]
    pub credential: Option<String>,
    /// The credential field.
    #[serde(default)]
    pub field: Option<String>,
    /// Set: a harmless literal.
    #[serde(default)]
    pub literal: Option<String>,
}

/// A hook of a harness.
#[derive(Clone, Debug, Deserialize)]
pub struct BindingHook {
    /// The Claude event.
    pub event: String,
    /// The shell command.
    pub command: String,
}

/// A thread step of a harness.
#[derive(Clone, Debug, Deserialize)]
pub struct BindingStep {
    /// The step id (reported as `<plugin>.<id>`).
    pub id: String,
    /// `after_fetch_repos` or `before_agent`.
    #[serde(default)]
    pub phase: String,
    /// The shown title.
    #[serde(default)]
    pub title: String,
    /// `{repository_key}`: run only for repositories whose block has the key set to true.
    #[serde(default)]
    pub when: Option<BindingWhen>,
    /// What it runs.
    #[serde(default)]
    pub run: BindingStepRun,
    /// Seconds (1 to 600); 120 when absent.
    #[serde(default = "default_step_timeout")]
    pub timeout_secs: u32,
    /// A failure stops the thread.
    #[serde(default)]
    pub fatal: bool,
}

fn default_step_timeout() -> u32 {
    120
}

/// The condition of a step.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct BindingWhen {
    /// The key of the harness's `thread.yaml` block.
    #[serde(default)]
    pub repository_key: Option<String>,
}

/// What a step runs: an argv or a builtin name (neither: nothing known to run).
#[derive(Clone, Debug, Default, Deserialize)]
pub struct BindingStepRun {
    /// A builtin of threadd.
    #[serde(default)]
    pub builtin: Option<String>,
    /// A program and arguments.
    #[serde(default)]
    pub argv: Option<Vec<String>>,
}

fn lenient_harnesses<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<BindingHarness>, D::Error> {
    let values = Vec::<Value>::deserialize(d).unwrap_or_default();
    Ok(values
        .into_iter()
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect())
}

fn default_kind() -> String {
    "interactive".into()
}

impl ThreadBinding {
    /// A loop run: an unattended, always-autonomous thread driven by its run prompt (ADR-0052).
    #[must_use]
    pub fn is_loop_run(&self) -> bool {
        self.kind == "loop_run"
    }

    /// Whether the agent starts without a seat (OS5d-1 D5): OpenCode on a model of this computer's
    /// own model server. Only the core's explicit mark says so.
    #[must_use]
    pub fn needs_no_account(&self) -> bool {
        self.agent == "opencode" && self.seat.is_none() && self.account.as_deref() == Some("none")
    }
}

/// Git author fields used from the owner object.
#[derive(Clone, Deserialize)]
pub struct BindingOwner {
    /// Author name.
    pub display_name: String,
    /// Author email.
    pub git_email: String,
}

/// One repository and its branches.
#[derive(Clone, Deserialize)]
pub struct RepoSpec {
    /// Repository name.
    pub repo: String,
    /// Working branch.
    pub branch: String,
    /// Default branch.
    pub base_branch: String,
    /// Whether Wrapt selected a new branch name.
    #[serde(default)]
    pub created_branch: bool,
    /// The branch a new work branch starts from where the repository has it upstream (TC3, E6);
    /// the repository's `base_branch` elsewhere. Read only because threadd announces
    /// `start_from_v1`.
    #[serde(default)]
    pub start_from: Option<String>,
}

/// Non-secret seat fence retained for G4b.
#[derive(Clone, Deserialize)]
pub struct BindingSeat {
    /// Lease id.
    pub lease_id: String,
    /// Lease fence.
    pub fence: u64,
    /// How to present the credential.
    pub credential_type: String,
}

/// A command delivered at least once, with the core's flattened `kind` payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverCommand {
    /// Dense per-thread sequence number.
    pub seq: u64,
    /// Generation under which the command was issued.
    pub generation: u64,
    /// Command and its arguments.
    #[serde(flatten)]
    pub body: DriverCommandBody,
}

/// A named attachment: an entity ref (`name` only) or an uploaded file. The core sends a file as
/// `{name, file_id}`; before the driver sees it threadd downloads it and adds `path`, the
/// absolute path in the workspace (`attachments_v1`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// Display name (or a referenced entity key for legacy `refs`).
    pub name: String,
    /// Existing uploaded file identity, if supplied by the core.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    /// Absolute path of the downloaded file; set by threadd, never by the core.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// Commands acted on by the G5 supervisor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DriverCommandBody {
    /// Send a message.
    Send {
        /// Message text.
        text: String,
        /// Attached entity keys.
        #[serde(default)]
        refs: Vec<String>,
        /// Driver-protocol attachments, when supplied instead of legacy entity refs.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<Attachment>,
        /// Interrupt before sending.
        #[serde(default)]
        interrupt: bool,
        /// Run this turn in plan mode: the agent proposes a plan and changes nothing until the
        /// person approves it (`plan_mode_v1`, Claude only).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        plan: bool,
    },
    /// Interrupt the current turn.
    Interrupt,
    /// Resolve an approval.
    Approve {
        /// Approval id.
        approval_id: String,
        /// `allow_once`, `allow_thread`, or `deny`.
        decision: String,
        /// Optional reply.
        #[serde(default)]
        message: Option<String>,
    },
    /// Transfer the session lock.
    SwitchDriver {
        /// Target driver.
        to: String,
        /// Interrupt instead of waiting for idle.
        #[serde(default)]
        interrupt: bool,
    },
    /// Change the permission mode.
    SetPermissionMode {
        /// `autonomous`, `ask` or `auto`.
        mode: String,
    },
    /// Change the model, effort and fast mode of the running chat driver.
    SetModel {
        /// Model id.
        model: String,
        /// `low | medium | high | xhigh | max`, or none for the agent's default.
        #[serde(default)]
        effort: Option<String>,
        /// Fast mode (Claude only).
        #[serde(default)]
        fast: bool,
    },
    /// Restart with the current binding.
    RestartDriver {
        /// Machine-readable reason.
        #[serde(default)]
        reason: String,
    },
    /// Remove runtime credentials before acknowledging.
    ScrubCredentials,
    /// Fetch the credentials again now. Not a barrier: it stops nothing and scrubs nothing.
    RefreshCredentials,
    /// Stop the agent and scrub credentials.
    Stop,
}

/// A supervisor's first result; persisted before its relay acknowledgement is sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandResult {
    /// Core-compatible outcome.
    pub outcome: CommandOutcome,
    /// Short explanation without message or credential content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl CommandResult {
    /// Complete a command successfully.
    #[must_use]
    pub fn ok() -> Self {
        Self {
            outcome: CommandOutcome::Ok,
            detail: None,
        }
    }
    /// Fail a command with a credential-free explanation.
    #[must_use]
    pub fn failed(reason: &str) -> Self {
        Self {
            outcome: CommandOutcome::Failed,
            detail: Some(reason.into()),
        }
    }
    /// A command that did not need to run (for example a decision for an approval this
    /// driver never raised), with a credential-free explanation.
    #[must_use]
    pub fn skipped(reason: &str) -> Self {
        Self {
            outcome: CommandOutcome::Skipped,
            detail: Some(reason.into()),
        }
    }
}

/// The core's complete set of command outcomes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandOutcome {
    /// Side effects completed.
    Ok,
    /// Side effects failed or the driver is unavailable.
    Failed,
    /// The command did not need to run.
    Skipped,
}

/// Subscription credential format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialType {
    /// Claude OAuth bearer, kept in memory only.
    ClaudeOauthToken,
    /// Codex's complete auth.json text, on tmpfs.
    CodexAuthJson,
    /// An Anthropic API key for OpenCode, kept in memory only (`ANTHROPIC_API_KEY`).
    AnthropicApiKey,
    /// An OpenAI API key for OpenCode, kept in memory only (`OPENAI_API_KEY`).
    OpenaiApiKey,
}

/// Core seat delivery. Debug redacts the credential.
#[derive(Clone, Debug, Deserialize)]
pub struct SeatDelivery {
    /// Leased seat id.
    pub lease_id: String,
    /// Lease fence.
    pub fence: u64,
    /// Credential to which write-backs belong.
    pub credential_id: String,
    /// Secret's format.
    pub credential_type: CredentialType,
    /// Secret text, never logged or displayed.
    #[serde(deserialize_with = "deserialize_secret")]
    pub secret: SecretString,
    /// The credential's login revision (ADR-0054, 2026-12-09): raised when an administrator
    /// stores a new login. Keys the shared Codex file on a host runner and goes back with the
    /// write-backs. `0` from an older core.
    #[serde(default)]
    pub login_revision: u64,
}

/// Why a seat could not be delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeatUnavailableReason {
    /// Lease rotated away.
    LeaseMoved,
    /// A previous holder is still scrubbing.
    ScrubPending,
    /// No seat is assigned.
    None,
}

/// Control plane's result of storing refreshed Codex content.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteBackResult {
    /// Persisted.
    Stored,
    /// Already persisted.
    Unchanged,
    /// The old activation no longer holds the lease.
    LeaseMoved,
    /// Retry the same id and content.
    Failed,
}

/// Wrapt grant credential, redacted in Debug.
#[derive(Clone, Debug, Deserialize)]
pub struct AgentCredential {
    /// Grant identity.
    pub grant_id: String,
    /// Current bearer.
    #[serde(deserialize_with = "deserialize_secret")]
    pub token: SecretString,
    /// Do not expose or use the token at/after this time.
    pub expires_at: jiff::Timestamp,
    /// Refresh at this time.
    pub refresh_after: jiff::Timestamp,
}

/// One harness-declared credential (OS7d-1), redacted in Debug. The key in
/// [`SandboxCredentials::credentials`] is the harness-qualified id.
#[derive(Clone, Debug, Deserialize)]
pub struct DeliveredCredential {
    /// The provider the credential came from.
    #[serde(default)]
    pub provider: String,
    /// The token.
    #[serde(deserialize_with = "deserialize_secret")]
    pub token: SecretString,
    /// The provider API base URL.
    pub base_url: String,
    /// Environment variable name to the field (`token` or `base_url`) that fills it.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Optional GitHub installation credential (SV3 D20), redacted in Debug.
#[derive(Clone, Debug, Deserialize)]
pub struct GithubCredential {
    /// Installation token for the thread's repositories.
    #[serde(deserialize_with = "deserialize_secret")]
    pub token: SecretString,
    /// Do not hand out the token at/after this time.
    pub expires_at: jiff::Timestamp,
    /// Refresh at this time.
    pub refresh_after: jiff::Timestamp,
    /// The `owner/name` repositories the token covers.
    #[serde(default)]
    pub repositories: Vec<String>,
}

/// AG6a's SandboxCredentials, flattened into `credentials` on the relay.
#[derive(Clone, Debug, Deserialize)]
pub struct SandboxCredentials {
    /// Short-lived Wrapt grant token.
    pub agent: AgentCredential,
    /// Null (or absent from an older core) when no GitHub App covers the thread: proceed
    /// anonymously.
    #[serde(default)]
    pub github: Option<GithubCredential>,
    /// The thread's repositories the Wrapt GitHub App cannot access.
    #[serde(default)]
    pub github_denied: Vec<String>,
    /// D3: public repositories that stay read-only for a restricted thread (no token that can
    /// write to them was delivered). Absent from an older core or an unrestricted thread.
    #[serde(default)]
    pub github_public_read_only: Vec<String>,
    /// Harness-declared credentials by harness-qualified id (OS7d-1); absent from an older core.
    /// Each fills the environment variables it names.
    #[serde(default)]
    pub credentials: BTreeMap<String, DeliveredCredential>,
}

/// Reasons for a credential fetch failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialsUnavailableReason {
    /// Drop all access until another binding is adopted.
    GrantRevoked,
    /// Wait for the newer binding.
    StaleGeneration,
    /// Sandbox is not known yet; retry.
    Unknown,
    /// Temporarily unavailable; retry.
    Unavailable,
}

fn deserialize_secret<'de, D: serde::Deserializer<'de>>(d: D) -> Result<SecretString, D::Error> {
    String::deserialize(d).map(SecretString::from)
}

/// Core acknowledgement body (the relay additionally supplies `seq`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DriverCommandAck {
    /// Fence used by the control plane when posting this result.
    pub generation: u64,
    /// First result.
    #[serde(flatten)]
    pub result: CommandResult,
}

/// Core's assignment of a stored sequence; deltas have none.
#[derive(Clone, Debug, Deserialize)]
pub struct AssignedSeq {
    /// Stable sender-selected event id.
    pub event_id: String,
    /// Stored sequence, absent for deltas.
    pub seq: Option<u64>,
}

/// Core event-ingest result, for wire compatibility checks and relay adapters.
#[derive(Clone, Debug, Deserialize)]
pub struct EventBatchAck {
    /// Assignments in request order.
    pub assigned: Vec<AssignedSeq>,
    /// History was stored under an older generation.
    pub stale: bool,
}

/// G4c archive messages are opaque payloads. Intentionally no content Debug.
#[derive(Clone)]
pub struct DeferredMessage {
    /// Original envelope, including `t`; never log this value.
    pub message: Value,
}

/// Control-plane inputs understood by G4a.
#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ControlMessage {
    /// Handshake hint; only a binding adopts a generation.
    HelloAck {
        /// Control plane's generation.
        generation: u64,
    },
    /// Full binding, retained verbatim in memory.
    Binding {
        /// Full document.
        binding: Value,
        /// Repository URLs supplied by the control plane.
        #[serde(default)]
        repo_urls: Value,
    },
    /// Ordered driver commands.
    Commands {
        /// At-least-once commands.
        commands: Vec<DriverCommand>,
    },
    /// Events durably ingested by the core.
    Delivered {
        /// Stable event ids to remove from the outbox.
        event_ids: Vec<String>,
    },
    /// Best-effort final flush.
    Shutdown {
        /// Relative budget in milliseconds.
        deadline_ms: u64,
    },
    /// Liveness probe.
    Ping,
    /// Direct, lossless delivery to the seat owner.
    Seat {
        /// Subscription credential.
        delivery: SeatDelivery,
    },
    /// A typed seat acquisition failure.
    SeatUnavailable {
        /// Reason for failure.
        reason: SeatUnavailableReason,
    },
    /// Acknowledgement routed directly to the seat owner.
    WriteBackAck {
        /// Stable write-back id.
        id: uuid::Uuid,
        /// Storage result.
        result: WriteBackResult,
    },
    /// Agent credential delivery, flattened on the wire.
    Credentials {
        /// The `need_credentials` request this answers; absent from an older control plane.
        #[serde(default)]
        request: Option<u64>,
        /// The agent token, GitHub and harness credentials.
        #[serde(flatten)]
        delivery: SandboxCredentials,
    },
    /// Credential refresh failed.
    CredentialsUnavailable {
        /// The `need_credentials` request this answers; absent from an older control plane.
        #[serde(default)]
        request: Option<u64>,
        /// Reason for failure.
        reason: CredentialsUnavailableReason,
    },
    /// Opaque archive delivery for G4c.
    #[serde(skip)]
    Deferred(DeferredMessage),
    /// Forward-compatible unknown type (never contains the body).
    #[serde(skip)]
    Unknown(String),
}

/// Parse one JSON object. Unknown types are distinguished from malformed messages.
///
/// # Errors
/// Returns a JSON error for malformed envelopes or known messages with invalid fields.
pub fn decode_control(line: &[u8]) -> Result<ControlMessage, serde_json::Error> {
    use serde::de::Error;
    let v: Value = serde_json::from_slice(line)?;
    let t = v
        .get("t")
        .and_then(Value::as_str)
        .ok_or_else(|| serde_json::Error::custom("missing message type"))?;
    match t {
        "hello_ack"
        | "binding"
        | "commands"
        | "delivered"
        | "shutdown"
        | "ping"
        | "seat"
        | "seat_unavailable"
        | "write_back_ack"
        | "credentials"
        | "credentials_unavailable" => serde_json::from_value(v),
        "archive_ack"
        | "restore_session"
        | "restore_unavailable"
        | "skill"
        | "skill_unavailable" => Ok(ControlMessage::Deferred(DeferredMessage { message: v })),
        other => Ok(ControlMessage::Unknown(other.into())),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    /// The core's binding as its contract snapshot pins it today.
    fn core_binding() -> Value {
        let snapshot = include_str!(
            "../../../modules/threads/api/tests/threads_api/snapshots/threads_api__contract__thread_binding.snap"
        );
        let json = snapshot.splitn(3, "---\n").nth(2).expect("snapshot body");
        serde_json::from_str(json).expect("snapshot JSON")
    }

    /// The command the core sends for a credentials refresh (threads-api `DriverCommand`).
    #[test]
    fn refresh_credentials_command_decodes_from_the_core_shape() {
        let command: DriverCommand = serde_json::from_value(
            serde_json::json!({"seq":7,"generation":3,"kind":"refresh_credentials"}),
        )
        .unwrap();
        assert_eq!(command.seq, 7);
        assert_eq!(command.body, DriverCommandBody::RefreshCredentials);
    }

    /// A newer core adds binding fields (AG6d: `kind`, `skills`) before threadd knows them;
    /// no binding type may reject unknown fields, at any level.
    #[test]
    fn binding_from_a_newer_core_with_unknown_fields_parses() {
        let mut binding = core_binding();
        binding["kind"] = "loop_run".into();
        binding["skills"] = serde_json::json!(["release-notes"]);
        binding["owner"]["future_field"] = true.into();
        binding["repos"][0]["future_field"] = 1.into();
        binding["seat"]["future_field"] = "x".into();

        let parsed: ThreadBinding = serde_json::from_value(binding.clone()).unwrap();
        assert_eq!(parsed.thread, "TH-12");
        assert_eq!(parsed.generation, 3);
        assert_eq!(parsed.repos.len(), 1);
        assert_eq!(parsed.repos[0].branch, "t-205/fix-checkout");
        assert_eq!(parsed.seat.as_ref().map(|s| s.fence), Some(41));

        let message = serde_json::json!({
            "t": "binding",
            "binding": binding,
            "repo_urls": {"wrapt-example/shop": "https://github.example/wrapt-example/shop.git"},
            "future_field": [1, 2],
        });
        let decoded = decode_control(&serde_json::to_vec(&message).unwrap()).unwrap();
        let ControlMessage::Binding { binding, .. } = decoded else {
            panic!("binding message not decoded as a binding");
        };
        // threadd retains the document verbatim, so later readers see the new fields too.
        assert_eq!(binding["kind"], "loop_run");
        assert_eq!(binding["skills"][0], "release-notes");
        assert!(parsed.is_loop_run());
        assert_eq!(parsed.skills, ["release-notes"]);
    }

    #[test]
    fn loop_run_binding_parses_kind_and_skills() {
        let snapshot =
            include_str!("../tests/fixtures/core/contract__thread_binding_loop_run.snap");
        let json = snapshot.splitn(3, "---\n").nth(2).expect("snapshot body");
        let parsed: ThreadBinding = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.kind, "loop_run");
        assert!(parsed.is_loop_run());
        assert_eq!(parsed.skills, ["triage", "weekly-digest"]);
    }

    #[test]
    fn binding_without_kind_and_skills_is_interactive() {
        let mut binding = core_binding();
        binding.as_object_mut().unwrap().remove("kind");
        binding.as_object_mut().unwrap().remove("skills");
        let parsed: ThreadBinding = serde_json::from_value(binding).unwrap();
        assert_eq!(parsed.kind, "interactive");
        assert!(!parsed.is_loop_run());
        assert!(parsed.skills.is_empty());
        let mut other = core_binding();
        other["kind"] = "future_kind".into();
        let parsed: ThreadBinding = serde_json::from_value(other).unwrap();
        assert!(!parsed.is_loop_run());
    }

    #[test]
    fn hello_ack_and_shutdown_ignore_unknown_fields() {
        for line in [
            r#"{"t":"hello_ack","generation":4,"future_field":true}"#,
            r#"{"t":"shutdown","deadline_ms":1000,"future_field":{}}"#,
        ] {
            assert!(decode_control(line.as_bytes()).is_ok(), "{line}");
        }
    }

    /// The core's seat delivery as its contract snapshot pins it carries the login revision, and
    /// an older core's delivery without it reads as revision 0 (ADR-0054, 2026-12-09).
    #[test]
    fn seat_delivery_reads_the_login_revision_and_an_older_core_without_it() {
        let snapshot = include_str!(
            "../../../modules/threads/api/tests/threads_api/snapshots/threads_api__contract__seat_delivery.snap"
        );
        let json = snapshot.splitn(3, "---\n").nth(2).expect("snapshot body");
        let current: SeatDelivery = serde_json::from_str(json).unwrap();
        assert_eq!(current.login_revision, 2);
        let older = include_str!("../tests/fixtures/core/contract__seat_delivery.snap");
        let json = older.splitn(3, "---\n").nth(2).expect("snapshot body");
        let older: SeatDelivery = serde_json::from_str(json).unwrap();
        assert_eq!(older.login_revision, 0);
    }
}
