//! The Threads vocabulary: every enumeration is a stable snake_case string on the wire and in
//! the database (`text` plus `CHECK`, never a Postgres enum).

use std::{fmt, str::FromStr};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// An unknown wire or stored enum value; its message never echoes supplied content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("unknown Threads enum value")]
pub struct ParseEnumError;

macro_rules! wire_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$variant_meta:meta])* $variant:ident => $wire:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema, ToSchema)]
        pub enum $name {
            $($(#[$variant_meta])* #[serde(rename = $wire)] #[schema(rename = $wire)] $variant),+
        }
        impl $name {
            /// Every value in declaration order.
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];
            /// The stable wire and database string.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $wire),+ }
            }
            /// Parses a wire string without accepting aliases or case differences.
            #[must_use]
            pub fn parse(value: &str) -> Option<Self> {
                match value { $($wire => Some(Self::$variant)),+, _ => None }
            }
        }
        impl FromStr for $name {
            type Err = ParseEnumError;
            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::parse(value).ok_or(ParseEnumError)
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) }
        }
    };
}

wire_enum! {
    /// Where a thread comes from.
    ThreadKind {
        /// Started by a person, from scratch or from a task.
        Interactive => "interactive",
        /// Started by a loop run (PRD-05).
        LoopRun => "loop_run",
    }
}
impl Default for ThreadKind {
    /// A thread a person starts; the default of additive fields in older documents.
    fn default() -> Self {
        Self::Interactive
    }
}
wire_enum! {
    /// The thread status of PRD-04 section 6 (plan D2).
    ThreadStatus {
        /// Waiting for a free VM slot or seat.
        Queued => "queued",
        /// The sandbox is being created (pill: Starting).
        Provisioning => "provisioning",
        /// The agent is started and not working on a turn.
        Idle => "idle",
        /// The agent is working on a turn.
        Running => "running",
        /// The sandbox is suspended (hot or cold) or being suspended.
        Suspended => "suspended",
        /// The sandbox is being resumed (pill: Starting).
        Resuming => "resuming",
        /// Finished by a person, the 14-day rule or a loop.
        Done => "done",
        /// Ended by a fatal failure; the failure class says why.
        Failed => "failed",
    }
}
wire_enum! {
    /// The pill the Threads screens show for a thread (PRD-04 section 6).
    ThreadPill {
        /// The agent works on a turn.
        Running => "running",
        /// Provisioning or resuming.
        Starting => "starting",
        /// A tool approval or a question waits for the person (`pending_approvals > 0`), or an
        /// approval timed out (`idle` with `waiting_reason = approval`).
        WaitingForYou => "waiting_for_you",
        /// Idle: the agent finished its turn (`idle` with `reply`, `capacity` or no reason).
        Idle => "idle",
        /// Suspended.
        Suspended => "suspended",
        /// Queued for capacity.
        Queued => "queued",
        /// Finished.
        Done => "done",
        /// Ended by a fatal failure.
        Failed => "failed",
    }
}
wire_enum! {
    /// Why a thread waits: for the person (a reply or a timed-out approval) or for capacity.
    WaitingReason {
        /// The agent finished a turn and awaits the person.
        Reply => "reply",
        /// A tool or question approval is pending.
        Approval => "approval",
        /// Every eligible seat is cooling; resumes when one is available.
        Capacity => "capacity",
    }
}
wire_enum! {
    /// Why a queued thread has not been admitted (read at request time, not stored).
    QueueReason {
        /// The only seats that could serve the thread are pooled ones, and no administrator has
        /// recorded the acceptance of pooled seats yet (ADR-0054).
        PooledAcceptanceRequired => "pooled_acceptance_required",
        /// An eligible seat bucket exists but every slot is leased or the bucket is cooling.
        NoFreeSeat => "no_free_seat",
        /// The sandbox cap, or the interactive share of it, is full.
        Capacity => "capacity",
        /// The runner the thread is pinned to (or would use) has no free slot: its running
        /// threads reached the `max_running` it announced (OV4a).
        RunnerBusy => "runner_busy",
        /// The runner has no live lease: no control plane has polled it lately or ever (OV4a).
        RunnerOffline => "runner_offline",
        /// The owner is not allowed on the runner (`allowed_for`), so the thread waits (OV4a).
        RunnerNotAllowed => "runner_not_allowed",
        /// The runner a not-yet-pinned thread would start on takes no new threads: it is
        /// disabled, draining or retired (OV4e). `queue_runner.state` says which.
        RunnerUnavailable => "runner_unavailable",
        /// The thread's model runs on the model server of the computer Wrapt runs on, and the
        /// runner it would start on is not that computer (OS5d-1 D4).
        LocalModelElsewhere => "local_model_elsewhere",
    }
}
wire_enum! {
    /// How the last look at an agent's models on this computer ended (OS5d-1 D2).
    AgentCheck {
        /// The agent is being asked now; the models are the ones it listed last.
        Running => "running",
        /// It answered: the models are current as of `models_listed_at`.
        Done => "done",
        /// It did not answer, or the check was lost: the models are the ones it listed last.
        Failed => "failed",
    }
}
wire_enum! {
    /// The one state vocabulary of a runner wherever it is shown (OV4e, ADR-0125 section 2).
    RunnerState {
        /// A control plane renewed the lease and the runner has room (or announced no cap).
        Online => "online",
        /// Online and running as many threads as it announced it can.
        Full => "full",
        /// The lease ran out; `last_seen` says when it was last renewed.
        Offline => "offline",
        /// No control plane has polled the profile yet.
        NeverSeen => "never_seen",
        /// An administrator turned the profile off.
        Disabled => "disabled",
        /// Takes no new threads; threads already on it keep running.
        Draining => "draining",
        /// Unpaired: kept for history, never used again.
        Retired => "retired",
    }
}
wire_enum! {
    /// How a runner profile is doing, read from its lease (OV4a, ADR-0117 section 5).
    RunnerHealth {
        /// A control plane renewed the lease within its 90 second life.
        Online => "online",
        /// The lease ran out; `last_seen` says when it was last renewed.
        Offline => "offline",
        /// No control plane has polled the profile yet.
        NeverSeen => "never_seen",
        /// An administrator disabled the profile.
        Disabled => "disabled",
    }
}
wire_enum! {
    /// The fatal failure classes (THR-FR-13). `other` covers an unexpected loss of the sandbox.
    FailureClass {
        /// The VM could not be created or booted.
        Boot => "boot",
        /// A repository could not be cloned or fetched.
        RepoAccess => "repo_access",
        /// The agent driver could not be started or kept alive.
        DriverFailed => "driver_failed",
        /// A provisioning step timed out.
        Timeout => "timeout",
        /// Anything else, such as a sandbox that disappeared.
        Other => "other",
    }
}
wire_enum! {
    /// The agent CLI that works in the thread.
    ThreadAgent {
        /// Claude Code.
        Claude => "claude",
        /// Codex (configured off until `threads.codex_enabled`, plan D14).
        Codex => "codex",
        /// OpenCode (ADR-0118 OS5c-1): models of Anthropic or OpenAI through API-key accounts,
        /// full access only, chat only (`threads.opencode_enabled`).
        Opencode => "opencode",
    }
}
wire_enum! {
    /// Whether the agent runs commands without asking (ADR-0052 decision 6).
    Autonomy {
        /// Autonomous in the VM (default).
        Autonomous => "autonomous",
        /// Ask before commands (Claude only for now; Codex and OpenCode run autonomous only).
        Ask => "ask",
        /// *Approve for me*: Claude Code's `auto` permission mode. Its classifier approves routine
        /// actions, and what it would not approve becomes an approval card (ADR-0057 control 10).
        /// Claude only, interactive threads only; it is not a human checkpoint.
        Auto => "auto",
    }
}
wire_enum! {
    /// How hard the model reasons (ADR-0052 amendment 2026-12-04, threads-composer TC4). The
    /// values a model accepts are its `ModelOption.efforts`.
    Effort {
        /// Low.
        Low => "low",
        /// Medium.
        Medium => "medium",
        /// High.
        High => "high",
        /// Extra high.
        Xhigh => "xhigh",
        /// Max.
        Max => "max",
    }
}
wire_enum! {
    /// Who holds the agent session (threadd's single-driver lock, ADR-0052 decision 3).
    DriverMode {
        /// Nobody; no driver process runs.
        None => "none",
        /// The headless chat driver.
        Chat => "chat",
        /// The terminal UI in the console.
        Console => "console",
    }
}
wire_enum! {
    /// VM size as CPUs x GiB of memory (`16x64` is for administrators, ADR-0050).
    SandboxSize {
        /// 2 CPUs, 8 GiB.
        S2x8 => "2x8",
        /// 4 CPUs, 16 GiB (default).
        S4x16 => "4x16",
        /// 8 CPUs, 32 GiB.
        S8x32 => "8x32",
        /// 16 CPUs, 64 GiB.
        S16x64 => "16x64",
    }
}
wire_enum! {
    /// The image channel a thread starts and resumes on.
    ImageChannel {
        /// The weekly promoted image.
        Stable => "stable",
        /// The nightly image.
        Canary => "canary",
    }
}
wire_enum! {
    /// A company data source a thread can switch on (plan D8).
    DataSource {
        /// Meetings.
        Meetings => "meetings",
        /// Notes.
        Notes => "notes",
        /// Boards.
        Boards => "boards",
        /// Campaigns.
        Campaigns => "campaigns",
        /// Outreach (email drafts a person approves).
        Outreach => "outreach",
        /// Tasks.
        Tasks => "tasks",
        /// CRM.
        Crm => "crm",
        /// A/B tests.
        Ab => "ab",
        /// Web analytics.
        Web => "web",
        /// Product analytics.
        Product => "product",
        /// Revenue analytics (data class `revenue`).
        Revenue => "revenue",
    }
}
wire_enum! {
    /// A member's role on a thread (plan D9).
    MemberRole {
        /// The owner: everything, including handover and finishing.
        Owner => "owner",
        /// Can message, approve, switch driver and add context.
        Collaborator => "collaborator",
        /// Can read.
        Viewer => "viewer",
    }
}
wire_enum! {
    /// What the core wants the sandbox to be (the control plane converges to it).
    SandboxDesiredState {
        /// A running VM with the workspace attached.
        Running => "running",
        /// Suspended; the control plane may keep it hot.
        Suspended => "suspended",
        /// Suspended and snapshotted; the volume is deleted.
        Cold => "cold",
        /// Finished; the snapshot is kept for the retention period.
        Finished => "finished",
        /// Everything deleted, including the snapshot.
        Purged => "purged",
    }
}
wire_enum! {
    /// The actual sandbox state reported by the control plane (ADR-0050), plus `pending`
    /// (no report yet) and `failed`.
    SandboxState {
        /// No report yet.
        Pending => "pending",
        /// A machine is being claimed.
        Claiming => "claiming",
        /// The workspace is being attached.
        Attaching => "attaching",
        /// The VM is booting; an address may be bound.
        Booting => "booting",
        /// The VM is up.
        Ready => "ready",
        /// Suspend in progress.
        Suspending => "suspending",
        /// Suspended, workspace volume kept.
        SuspendedHot => "suspended_hot",
        /// Suspended, volume snapshotted and deleted.
        SuspendedCold => "suspended_cold",
        /// Resume in progress.
        Resuming => "resuming",
        /// The machine is gone.
        Terminated => "terminated",
        /// The last transition failed.
        Failed => "failed",
    }
}
wire_enum! {
    /// Where the agent grant of a sandbox is in its recoverable lifecycle (plan D8).
    GrantState {
        /// No grant is issued or intended.
        None => "none",
        /// Issuance is intended or in flight.
        Issuing => "issuing",
        /// The grant id is recorded and live.
        Live => "live",
        /// Revocation is in progress.
        Revoking => "revoking",
    }
}
wire_enum! {
    /// State of a provisioning step (THR-FR-10).
    StepState {
        /// Not started.
        Pending => "pending",
        /// In progress.
        Running => "running",
        /// Finished successfully.
        Done => "done",
        /// Finished with an error.
        Failed => "failed",
        /// Not applicable.
        Skipped => "skipped",
    }
}
wire_enum! {
    /// The kinds of commands for the in-VM driver (plan D4).
    DriverCommandKind {
        /// Send a message to the agent.
        Send => "send",
        /// Stop the current turn.
        Interrupt => "interrupt",
        /// Answer an approval request.
        Approve => "approve",
        /// Hand the session to the chat driver or the console.
        SwitchDriver => "switch_driver",
        /// Change autonomous or ask mode.
        SetPermissionMode => "set_permission_mode",
        /// Change the model, effort or fast mode from the next turn (`model_controls_v1`).
        SetModel => "set_model",
        /// Restart the driver (new seat, new tools).
        RestartDriver => "restart_driver",
        /// Remove the seat credential from the VM.
        ScrubCredentials => "scrub_credentials",
        /// Fetch the credentials again now (not a barrier).
        RefreshCredentials => "refresh_credentials",
        /// Stop the driver for good.
        Stop => "stop",
    }
}
wire_enum! {
    /// What a presence signal says the person did (plan D11).
    PresenceKind {
        /// Typed, sent a message or scrolled the console: the person is at the keyboard. An open
        /// tab sends nothing.
        Input => "input",
    }
}
wire_enum! {
    /// How the driver side answered a command.
    CommandOutcome {
        /// Done.
        Ok => "ok",
        /// Tried and failed.
        Failed => "failed",
        /// Not applicable any more (stale or already true).
        Skipped => "skipped",
    }
}
wire_enum! {
    /// Where an event came from (ADR-0052 section 7).
    EventOrigin {
        /// The chat driver or a person in the chat.
        Chat => "chat",
        /// The console.
        Console => "console",
        /// The Wrapt itself.
        System => "system",
    }
}
wire_enum! {
    /// What an approval asks for.
    ApprovalKind {
        /// Permission to run a tool.
        Tool => "tool",
        /// A question to the person.
        Question => "question",
        /// The agent's plan, to start on or keep planning (threads-composer TC5, `plan_mode_v1`).
        Plan => "plan",
    }
}
wire_enum! {
    /// State of an approval.
    ApprovalStatus {
        /// Awaiting a decision.
        Pending => "pending",
        /// Decided.
        Resolved => "resolved",
        /// Not decided in time.
        Expired => "expired",
    }
}
wire_enum! {
    /// The state of a subagent (TC7). The projection stores `running`, `done`, `failed` and
    /// `stopped`; `waiting` is derived when read (an approval of its own is pending), and a
    /// stored `running` reads as `stopped` once the thread is no longer running.
    SubagentStatus {
        /// It works.
        Running => "running",
        /// It waits for a person to answer one of its approvals.
        Waiting => "waiting",
        /// It reported back.
        Done => "done",
        /// Its call ended with an error or was refused.
        Failed => "failed",
        /// Its turn ended (interrupted or failed) before it reported back.
        Stopped => "stopped",
    }
}
wire_enum! {
    /// How a subagent ended (TC7): the statuses `threads.subagent.finished` carries.
    SubagentEnd {
        /// It reported back.
        Done => "done",
        /// Its call ended with an error or was refused.
        Failed => "failed",
        /// Its turn or its sandbox generation ended before it reported back.
        Stopped => "stopped",
    }
}
wire_enum! {
    /// A person's decision on an approval.
    ApprovalDecision {
        /// Allow this call.
        AllowOnce => "allow_once",
        /// Allow this tool for the rest of the thread.
        AllowThread => "allow_thread",
        /// Refuse.
        Deny => "deny",
    }
}
wire_enum! {
    /// State of a linked pull request, as GitHub last reported it.
    PrState {
        /// Open.
        Open => "open",
        /// Merged.
        Merged => "merged",
        /// Closed unmerged.
        Closed => "closed",
    }
}
wire_enum! {
    /// What a linked pull request's chip shows (TC9b, plan D6): its state first, then the check
    /// suites of its head commit. The first that applies, in this order.
    PrStatus {
        /// Merged.
        Merged => "merged",
        /// Closed unmerged.
        Closed => "closed",
        /// An open draft.
        Draft => "draft",
        /// A check suite of the head failed.
        ChecksFailed => "checks_failed",
        /// A check suite of the head has not finished, or every suite passed but the head's
        /// suites have not all been read yet.
        ChecksPending => "checks_pending",
        /// Every check suite with runs on the head passed. Checks only: reviews and branch
        /// protection are not read (D6).
        Ready => "ready",
        /// Open, and no check suite of the head is reported.
        Open => "open",
    }
}
wire_enum! {
    /// Phase of a handover (plan D16).
    HandoverPhase {
        /// Requested, awaiting the new owner.
        Requested => "requested",
        /// Accepted; the old seat is being scrubbed.
        Scrubbing => "scrubbing",
        /// The new owner holds the thread.
        Completed => "completed",
        /// The new owner declined.
        Declined => "declined",
        /// The request was withdrawn.
        Cancelled => "cancelled",
    }
}
wire_enum! {
    /// The provider of a seat bucket.
    BucketProvider {
        /// Anthropic (Claude Code).
        Anthropic => "anthropic",
        /// OpenAI (Codex).
        Openai => "openai",
        /// An Anthropic API key, billed per use (OpenCode's Anthropic models; ADR-0118 decision 2).
        AnthropicApi => "anthropic_api",
        /// An OpenAI API key, billed per use (OpenCode's OpenAI models; ADR-0118 decision 2).
        OpenaiApi => "openai_api",
    }
}
wire_enum! {
    /// Who may use a seat bucket (ADR-0054 options b, c, d).
    BucketSharing {
        /// A person's own subscription.
        Personal => "personal",
        /// A seat the company holds for one person.
        OrgSeat => "org_seat",
        /// Shared by every member, only after a recorded acceptance.
        Pooled => "pooled",
    }
}
wire_enum! {
    /// Where a bucket's plan came from: a manual value always wins over a later rotation.
    PlanSource {
        /// Read from the pasted credential.
        Credential => "credential",
        /// Typed by an administrator.
        Manual => "manual",
    }
}
wire_enum! {
    /// Health of a seat bucket.
    BucketStatus {
        /// Usable.
        Ok => "ok",
        /// Rate limited until `cooling_until`.
        Cooling => "cooling",
        /// The credential was refused.
        Unhealthy => "unhealthy",
        /// Switched off by an admin.
        Disabled => "disabled",
        /// No new leases; existing ones finish.
        Draining => "draining",
    }
}
wire_enum! {
    /// The kind of secret a seat credential holds.
    CredentialType {
        /// A Claude Code OAuth token from `claude setup-token`.
        ClaudeOauthToken => "claude_oauth_token",
        /// A Codex `auth.json`.
        CodexAuthJson => "codex_auth_json",
        /// An Anthropic API key (`sk-ant-…`), handed to OpenCode as `ANTHROPIC_API_KEY`.
        AnthropicApiKey => "anthropic_api_key",
        /// An OpenAI API key (`sk-…`), handed to OpenCode as `OPENAI_API_KEY`.
        OpenaiApiKey => "openai_api_key",
    }
}
wire_enum! {
    /// State of a seat lease; `releasing` still occupies the slot (plan D6).
    LeaseState {
        /// Held.
        Active => "active",
        /// Release requested; waiting for the scrub confirmation.
        Releasing => "releasing",
        /// Free.
        Released => "released",
    }
}
wire_enum! {
    /// What holds a lease.
    LeaseHolderKind {
        /// An interactive or loop-run thread.
        Thread => "thread",
        /// A loop run.
        LoopRun => "loop_run",
    }
}
wire_enum! {
    /// A usage window of a subscription seat.
    UsageWindow {
        /// The rolling five-hour window.
        FiveHour => "five_hour",
        /// The weekly window.
        Weekly => "weekly",
    }
}
wire_enum! {
    /// Where a window meter came from.
    UsageSource {
        /// The driver reported it.
        Driver => "driver",
        /// The health probe reported it.
        Probe => "probe",
    }
}
wire_enum! {
    /// What a pool summary counts.
    PoolUnit {
        /// Every bucket has one session slot: count accounts.
        Accounts => "accounts",
        /// Some bucket has more than one slot: count slots.
        Slots => "slots",
    }
}
wire_enum! {
    /// An administrator's switch on a bucket.
    BucketAction {
        /// Stop new leases and the probe; existing leases finish.
        Disable => "disable",
        /// Make a disabled, draining or unhealthy bucket usable again.
        Enable => "enable",
        /// No new leases; existing ones finish.
        Drain => "drain",
    }
}

impl ThreadStatus {
    /// The pill for this status (PRD-04 section 6, threads-composer D3): any thread that has not
    /// ended and has a pending approval of its current generation waits for the person; an idle
    /// thread whose approval timed out does too; any other idle thread is Idle. Provisioning and
    /// resuming show as Starting.
    #[must_use]
    pub const fn pill(self, waiting: Option<WaitingReason>, pending_approvals: u32) -> ThreadPill {
        if pending_approvals > 0 && !self.is_terminal() {
            return ThreadPill::WaitingForYou;
        }
        match self {
            Self::Queued => ThreadPill::Queued,
            Self::Provisioning | Self::Resuming => ThreadPill::Starting,
            Self::Idle => match waiting {
                Some(WaitingReason::Approval) => ThreadPill::WaitingForYou,
                _ => ThreadPill::Idle,
            },
            Self::Running => ThreadPill::Running,
            Self::Suspended => ThreadPill::Suspended,
            Self::Done => ThreadPill::Done,
            Self::Failed => ThreadPill::Failed,
        }
    }

    /// Whether the thread has ended for good (`done` or `failed`).
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Failed)
    }

    /// Whether a driver runs, or is about to, so that driver commands of the current sandbox
    /// generation will be fetched (`provisioning`, `resuming`, `idle`, `running`).
    #[must_use]
    pub const fn has_driver(self) -> bool {
        matches!(
            self,
            Self::Provisioning | Self::Resuming | Self::Idle | Self::Running
        )
    }
}

wire_enum! {
    /// Why a thread was contained automatically (ADR-0057 control 14).
    ContainTrigger {
        /// The thread's agent token was presented from another sandbox.
        TokenReplay => "token_replay",
        /// The thread's agent hit the daily write limit.
        WriteRateLimit => "write_rate_limit",
    }
}
