//! The vocabulary of Loops: statuses, classes, modes and the like. Each value has one stable
//! wire and database string.

use std::{fmt, str::FromStr};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// An unknown wire or stored enum value; its message never echoes supplied content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("unknown Loops enum value")]
pub struct ParseEnumError;

macro_rules! wire_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$variant_meta:meta])* $variant:ident => $wire:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, ToSchema)]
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
    /// The lifecycle of a loop (LOOP-FR-01).
    LoopStatus {
        /// Never published; not running.
        Draft => "draft",
        /// Published and scheduled.
        Active => "active",
        /// Paused by a person, the freeze or the engine.
        Paused => "paused",
        /// Retired.
        Archived => "archived",
    }
}

wire_enum! {
    /// Why a loop is paused.
    PauseCause {
        /// A person paused it.
        Manual => "manual",
        /// Three consecutive failed runs (LOOP-FR-62).
        AutoFailures => "auto_failures",
        /// The owner lost a declared permission (LOOP-FR-05).
        PermissionRevoked => "permission_revoked",
        /// *Freeze loops* (LOOP-FR-63).
        Frozen => "frozen",
        /// A move to another server froze the instance (OV4f): lifted when the move is cancelled.
        Moving => "moving",
    }
}

wire_enum! {
    /// The state of a version (LOOP-FR-03).
    VersionState {
        /// Editable; at most one per loop.
        Draft => "draft",
        /// Immutable and current; at most one per loop.
        Published => "published",
        /// Immutable and replaced by a later publish.
        Superseded => "superseded",
    }
}

wire_enum! {
    /// How a run executes (LOOP-FR-20).
    LoopClass {
        /// A coded template run as an ADR-0007 workflow.
        Workflow => "workflow",
        /// An `ai` crate tool loop without a machine.
        Agent => "agent",
        /// A Claude Code or Codex session on a fresh VM.
        Sandbox => "sandbox",
    }
}

wire_enum! {
    /// The coding agent of an `agent` or `sandbox` loop.
    LoopAgent {
        /// Claude.
        Claude => "claude",
        /// Codex.
        Codex => "codex",
    }
}

wire_enum! {
    /// How tasks are written (OR-15).
    TaskMode {
        /// Suggested tasks, accepted in the Inbox.
        Suggest => "suggest",
        /// Tasks created directly; an admin sets it.
        Create => "create",
    }
}

wire_enum! {
    /// What starts a run.
    TriggerKind {
        /// A cron schedule.
        Cron => "cron",
        /// A person or an agent.
        Manual => "manual",
        /// A platform event that matches the trigger's types and filter.
        Event => "event",
    }
}

wire_enum! {
    /// What happens to missed fires (LOOP-FR-17).
    CatchUp {
        /// Missed fires are dropped.
        None => "none",
        /// One run for the missed fires.
        LastOnly => "last_only",
    }
}

wire_enum! {
    /// Whether a run's outputs are applied.
    RunMode {
        /// Outputs are applied under the output policy.
        Normal => "normal",
        /// Outputs are recorded and not applied (LOOP-FR-07).
        Test => "test",
    }
}

wire_enum! {
    /// The status of a run (LOOP-FR-40).
    RunStatus {
        /// Admitted and waiting.
        Queued => "queued",
        /// Executing.
        Running => "running",
        /// Finished, outputs applied.
        Succeeded => "succeeded",
        /// Finished, outputs wait for review.
        NeedsReview => "needs_review",
        /// Failed after retries.
        Failed => "failed",
        /// Not run (concurrency, precondition).
        Skipped => "skipped",
        /// Cancelled by a person.
        Cancelled => "cancelled",
        /// Over its wall clock.
        TimedOut => "timed_out",
        /// A test run that finished.
        Test => "test",
    }
}

wire_enum! {
    /// Why a run failed (ADR-0056).
    ErrorClass {
        /// The owner or the grant lost a permission.
        PermissionRevoked => "permission_revoked",
        /// The version cannot run.
        InvalidDefinition => "invalid_definition",
        /// A per-run limit was reached.
        LimitExceeded => "limit_exceeded",
        /// A step or the wall clock ran out.
        Timeout => "timeout",
        /// The model refused.
        Refusal => "refusal",
        /// The precondition could not be checked.
        PreconditionError => "precondition_error",
        /// The executor failed.
        ExecutorError => "executor_error",
    }
}

wire_enum! {
    /// What a run produced (LOOP-FR-30).
    OutputKind {
        /// A created entity.
        EntityCreate => "entity_create",
        /// A patch to an entity.
        EntityPatch => "entity_patch",
        /// A draft.
        Draft => "draft",
        /// An outbound action.
        OutboundAction => "outbound_action",
        /// An alert.
        Alert => "alert",
        /// A pull request.
        PullRequest => "pull_request",
        /// The run report.
        RunReport => "run_report",
    }
}

wire_enum! {
    /// The review state of an output.
    OutputState {
        /// Applied directly.
        Applied => "applied",
        /// Waiting for review.
        Pending => "pending",
        /// Accepted.
        Accepted => "accepted",
        /// Accepted with edits.
        Edited => "edited",
        /// Rejected.
        Rejected => "rejected",
        /// Expired unreviewed.
        Expired => "expired",
        /// Withdrawn.
        Withdrawn => "withdrawn",
        /// Could not be written.
        Failed => "failed",
        /// Recorded only.
        Recorded => "recorded",
        /// A test run's would-be output.
        Test => "test",
    }
}

wire_enum! {
    /// The output policy a person picks (LOOP-FR-31).
    OutputPolicyMode {
        /// Apply automatically.
        Direct => "direct",
        /// Apply above a confidence, review the rest.
        DirectAbove => "direct_above",
        /// Every result needs approval.
        Review => "review",
    }
}

wire_enum! {
    /// How runs of one loop may overlap (LOOP-FR-16).
    ConcurrencyMode {
        /// Record a skipped run while one runs.
        SkipIfRunning => "skip_if_running",
        /// Queue up to 50.
        Queue => "queue",
        /// Run up to `n` at once.
        Parallel => "parallel",
    }
}
