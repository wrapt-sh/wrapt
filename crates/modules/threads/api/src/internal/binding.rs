//! The thread binding and the repo configuration exchanged around provisioning.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    Autonomy, CredentialType, DataSource, DriverMode, Effort, ImageChannel, LeaseId, SandboxSize,
    ThreadAgent, ThreadKind,
};

/// A repository of a thread, with its branches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoSpec {
    /// The repository name as configured in `[threads] repos`.
    pub repo: String,
    /// The branch the thread works on.
    pub branch: String,
    /// The branch it was created from.
    pub base_branch: String,
    /// True when the Wrapt chose the branch name (it may not exist upstream yet).
    #[serde(default)]
    pub created_branch: bool,
    /// The branch a new `branch` starts from where this repository has it upstream; else
    /// `base_branch` (threads-composer TC3, `CreateThread.base_branch`). The same name for every
    /// repository of the thread. Only a guest that announces `start_from_v1` reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_from: Option<String>,
}

/// The owner as the binding names them (git identity, greeting).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingOwner {
    /// The user id.
    pub id: Uuid,
    /// The handle (`@maya`).
    pub handle: String,
    /// The display name, used as the git author name.
    pub display_name: String,
    /// The git author email.
    pub git_email: String,
}

/// One data source switch of the binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingSource {
    /// The source.
    pub source: DataSource,
    /// Whether the agent may use it.
    pub enabled: bool,
}

/// What stands in for a seat in a binding that has none (OS5d-1 D5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingAccount {
    /// The model runs on this computer's own model server and needs no account.
    None,
}

/// The seat the thread holds, without the secret: threadd fetches the credential itself with
/// `GET /sandbox/{id}/seat?generation=&fence=`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingSeat {
    /// The lease id.
    pub lease_id: LeaseId,
    /// The lease fence to present when fetching the seat and reporting limits.
    pub fence: u64,
    /// What kind of credential it is, so the driver knows how to present it.
    pub credential_type: CredentialType,
}

/// `GET /sandbox/{id}/binding`: the content of `/run/wrapt/thread.json` (ADR-0051), pushed by
/// the control plane after the machine is up and refreshed whenever the lease, driver or data
/// sources change. **Contains no secret**: no token, no credential, no key. Read-only; fenced
/// by the generation in the body (the control plane compares it with the one it acts for).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadBinding {
    /// Format version of this document, 1.
    pub schema: u8,
    /// The thread key, `TH-12`.
    pub thread: String,
    /// The thread's id. Unlike the key it is never shared by two threads (of two instances, or
    /// of one instance before and after its database was reset): threadd binds its command
    /// journal to it (2026-12-19). Absent in older documents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<Uuid>,
    /// The sandbox id, `th-12`.
    pub sandbox: String,
    /// The sandbox generation the binding is for.
    pub generation: u64,
    /// False for the first start of the session (use the session id to create it), true when
    /// the session exists and must be resumed.
    pub resume: bool,
    /// The owner.
    pub owner: BindingOwner,
    /// The agent.
    pub agent: ThreadAgent,
    /// The model id.
    pub model: String,
    /// The effort the thread chose; absent: the model's default (ADR-0052 amendment
    /// 2026-12-04). Read only by a guest that announces `model_controls_v1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// Fast mode; omitted when off. Read only by a guest that announces `model_controls_v1`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fast: bool,
    /// Autonomous, ask or auto (`auto` only for Claude, on a guest with `model_controls_v1`).
    pub autonomy: Autonomy,
    /// Who holds the session at the moment.
    pub driver: DriverMode,
    /// The agent session to resume: Claude's session UUID, the recorded Codex thread id, or
    /// OpenCode's `ses_…` id (ADR-0118 OS5c-1). A string on the wire as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// VM size.
    pub size: SandboxSize,
    /// Image channel.
    pub image_channel: ImageChannel,
    /// Where the thread comes from. `loop_run` means no person is expected: the first input is
    /// the queued message, and the headless driver runs the agent to the end of its turn
    /// (AG6d, plan section 5.2). Absent in older documents: `interactive`.
    #[serde(default)]
    pub kind: ThreadKind,
    /// The image skills to install in the VM, by name (a loop run's `skills` that are not library
    /// skills). Empty for a thread a
    /// person starts. Absent in older documents: none.
    #[serde(default)]
    pub skills: Vec<String>,
    /// The library skills (ADR-0094) the thread pinned: a manifest only, never content. Threadd
    /// fetches each through `need_skill`. Empty for none; absent in older documents: none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub library_skills: Vec<BindingLibrarySkill>,
    /// The plugin harnesses (PL6) pinned to the thread: validated content of enabled harness and
    /// skill-pack plugins, secret-free. Skill files travel through `need_skill` with a `plugin`.
    /// Empty (and omitted) for a thread with none; older readers ignore it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub harnesses: Vec<BindingHarness>,
    /// Legacy (threads-ux-v2 D4): every installed module, enabled; empty for a guest. Threadd's
    /// `connect_company_data` step report reads it. Dropped with the contract step.
    #[deprecated(note = "every installed module is on; kept for threadd until the contract step")]
    pub data_sources: Vec<BindingSource>,
    /// Legacy (threads-ux-v2 D4): always `true`; the thread machine has direct internet access.
    #[deprecated(note = "always true; kept for threadd until the contract step")]
    pub open_web: bool,
    /// The repositories.
    pub repos: Vec<RepoSpec>,
    /// The text of `CONTEXT.md` (goal, task, attached references).
    pub context_md: String,
    /// `none` when the thread's model needs no account, so the agent starts without a seat
    /// (OS5d-1 D5). Absent otherwise: a binding without a seat then waits for one. An older
    /// `threadd` ignores it and refuses to start the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<BindingAccount>,
    /// The seat, if the thread holds one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seat: Option<BindingSeat>,
}

/// One library skill in the binding manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingLibrarySkill {
    /// The skill name.
    pub name: String,
    /// The pinned content version.
    pub version: i32,
    /// SHA-256 of the canonical file list, lowercase hex.
    pub digest: String,
    /// The total size of the files in bytes.
    pub size: i64,
}

/// One plugin harness in the binding (PL6, ADR-0115): what threadd materialises for a thread.
/// **Contains no secret**: environment values of MCP servers name a credential and a field, never
/// the value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingHarness {
    /// The plugin id.
    pub plugin: String,
    /// The pinned plugin version.
    pub version: String,
    /// The content hash (SHA-256, lowercase hex) of the pinned version.
    pub digest: String,
    /// The skills: a manifest only; threadd fetches each through `need_skill` with `plugin`.
    #[serde(default)]
    pub skills: Vec<BindingHarnessSkill>,
    /// Agent-config Markdown fragments, appended to `CONTEXT.md` under a `Harness: <id>` heading.
    #[serde(default)]
    pub agent_config: Vec<BindingAgentConfig>,
    /// The settings fragment (JSON object with the keys `hooks` and `env` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<serde_json::Value>,
    /// MCP servers.
    #[serde(default)]
    pub mcp_servers: Vec<BindingMcpServer>,
    /// Hooks.
    #[serde(default)]
    pub hooks: Vec<BindingHook>,
    /// Thread steps.
    #[serde(default)]
    pub steps: Vec<BindingStep>,
    /// The schema of the `harness.<plugin>` block of `thread.yaml`.
    #[serde(default)]
    pub repository: Vec<BindingRepositoryKey>,
    /// Egress hosts the harness declares.
    #[serde(default)]
    pub egress: Vec<String>,
}

/// One skill of a harness in the binding manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingHarnessSkill {
    /// The skill name.
    pub name: String,
    /// SHA-256 of the canonical file list, lowercase hex (ADR-0094).
    pub digest: String,
    /// The total size of the files in bytes.
    pub size: i64,
}

/// An agent-config Markdown fragment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingAgentConfig {
    /// The file name inside the plugin (the last path segment).
    pub name: String,
    /// The Markdown, up to 64 KiB.
    pub markdown: String,
}

/// An environment value of an MCP server: a credential field or a harmless literal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum BindingEnvValue {
    /// A field of a credential, by the harness's credential id; threadd resolves it.
    Credential {
        /// The credential id.
        credential: String,
        /// The field.
        field: String,
    },
    /// A literal.
    Literal {
        /// The text.
        literal: String,
    },
}

/// One MCP server of a harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingMcpServer {
    /// The server id.
    pub id: String,
    /// A stdio server's program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Its arguments.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// A remote server's URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Environment of the server.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, BindingEnvValue>,
    /// Tool names the agent may use from this server (Codex only; empty means all).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enabled_tools: Vec<String>,
}

/// One hook of a harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingHook {
    /// The Claude event.
    pub event: String,
    /// The shell command.
    pub command: String,
}

/// What a step runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum BindingStepRun {
    /// A builtin of threadd, by name.
    Builtin {
        /// The builtin's name.
        builtin: String,
    },
    /// A program and arguments, run in the repository directory.
    Argv {
        /// The argument vector.
        argv: Vec<String>,
    },
}

/// One thread step of a harness. It is reported as `<plugin>.<id>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingStep {
    /// The step id, unique within the harness.
    pub id: String,
    /// `after_fetch_repos` or `before_agent`.
    pub phase: String,
    /// The shown title.
    pub title: String,
    /// Runs only for repositories whose `thread.yaml` sets `harness.<plugin>.<key>: true`.
    #[serde(
        default,
        rename = "when",
        with = "when_key",
        skip_serializing_if = "Option::is_none"
    )]
    pub when_repository_key: Option<String>,
    /// What it runs.
    pub run: BindingStepRun,
    /// Seconds, 1 to 600; 120 when absent.
    #[serde(default = "default_step_timeout")]
    pub timeout_secs: u32,
    /// A failure aborts the thread.
    #[serde(default)]
    pub fatal: bool,
}

const fn default_step_timeout() -> u32 {
    120
}

/// `when: {repository_key}` on the wire, an optional key in Rust.
mod when_key {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct When {
        repository_key: String,
    }

    #[allow(clippy::ref_option)]
    pub fn serialize<S: Serializer>(v: &Option<String>, s: S) -> Result<S::Ok, S::Error> {
        v.as_ref()
            .map(|k| When {
                repository_key: k.clone(),
            })
            .serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
        Ok(Option::<When>::deserialize(d)?.map(|w| w.repository_key))
    }
}

/// One key of a harness's `thread.yaml` block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingRepositoryKey {
    /// The key.
    pub key: String,
    /// `bool` or `string`.
    #[serde(rename = "type")]
    pub ty: String,
    /// What the key does.
    pub description: String,
}

/// What the control plane found in one repository after cloning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoConfigEntry {
    /// The repository.
    pub repo: String,
    /// The `egress` entries of `.workplace/thread.yaml`, **read from the repository's default
    /// branch before the agent starts** (ADR-0055), as host patterns. The VM
    /// reaches the internet itself; these entries only feed the policy of the
    /// server-side internet tools (`internet.fetch`, `internet.search`).
    pub egress: Vec<String>,
    /// The repository's opt-in per harness (`harness.<id>` blocks of `thread.yaml`, OS7d-1):
    /// harness id to whether the repository opted in. Omitted when empty.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub harness_opt_in: std::collections::BTreeMap<String, bool>,
}

/// `POST /sandbox/{id}/repo-config`: the control plane's acknowledgement after cloning. Stored
/// on the thread's repos (the
/// egress entries feed the policy of the server-side internet tools). Idempotent (replaces
/// the entries of the listed repos); stale generation -> `409 stale_generation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoConfig {
    /// The generation the clone belongs to.
    pub generation: u64,
    /// One entry per cloned repository.
    pub repos: Vec<RepoConfigEntry>,
}

/// The answer to a [`RepoConfig`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoConfigAck {
    /// How many repositories were updated.
    pub updated: u64,
}
