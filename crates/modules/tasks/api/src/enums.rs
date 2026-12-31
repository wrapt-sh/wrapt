//! Workflow and command vocabulary, shared by every Tasks caller.

use std::{fmt, str::FromStr};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// An unknown wire or stored enum value; its message never echoes supplied content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("unknown Tasks enum value")]
pub struct ParseEnumError;

macro_rules! wire_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$variant_meta:meta])* $variant:ident => $wire:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, ToSchema)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($(#[$variant_meta])* #[serde(rename = $wire)] #[schema(rename = $wire)] $variant),+
        }
        impl $name {
            /// Every value in declaration order (the board order for task statuses).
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
    /// The fixed workflow, in board order (ADR-0030).
    TaskStatus {
        /// Awaiting triage; entered only by suggestion creation or restoration.
        Suggested => "suggested",
        /// Planned but not ready to start.
        Backlog => "backlog",
        /// Ready to start; people's default.
        Todo => "todo",
        /// Work has started.
        InProgress => "in_progress",
        /// Work is awaiting review.
        InReview => "in_review",
        /// Completed successfully.
        Done => "done",
        /// Closed with a cancellation reason.
        Canceled => "canceled",
    }
}
wire_enum! {
    /// Stable Linear categories, shared across task types.
    StatusCategory {
        /// Suggestion triage.
        Triage => "triage",
        /// Backlog.
        Backlog => "backlog",
        /// Work has not started.
        Unstarted => "unstarted",
        /// In progress or in review.
        Started => "started",
        /// Completed.
        Completed => "completed",
        /// Canceled.
        Canceled => "canceled",
    }
}
impl TaskStatus {
    /// The category of this fixed status.
    #[must_use]
    pub const fn category(self) -> StatusCategory {
        match self {
            Self::Suggested => StatusCategory::Triage,
            Self::Backlog => StatusCategory::Backlog,
            Self::Todo => StatusCategory::Unstarted,
            Self::InProgress | Self::InReview => StatusCategory::Started,
            Self::Done => StatusCategory::Completed,
            Self::Canceled => StatusCategory::Canceled,
        }
    }
}
wire_enum! {
    /// Priority strings on the API; stored as the numbers 0 through 4.
    Priority {
        /// No priority (0).
        None => "none",
        /// Urgent (1).
        Urgent => "urgent",
        /// High (2).
        High => "high",
        /// Medium (3).
        Medium => "medium",
        /// Low (4).
        Low => "low",
    }
}
impl Priority {
    /// The Postgres `bigint` representation.
    #[must_use]
    pub const fn as_i64(self) -> i64 {
        match self {
            Self::None => 0,
            Self::Urgent => 1,
            Self::High => 2,
            Self::Medium => 3,
            Self::Low => 4,
        }
    }
    /// Reads a stored number, refusing values outside the database check.
    #[must_use]
    pub const fn from_i64(value: i64) -> Option<Self> {
        match value {
            0 => Some(Self::None),
            1 => Some(Self::Urgent),
            2 => Some(Self::High),
            3 => Some(Self::Medium),
            4 => Some(Self::Low),
            _ => None,
        }
    }
}
wire_enum! {
    /// Reasons for closing a task; suggestion-only reasons are enforced by the workflow.
    CancelReason {
        /// A person decided against doing the work.
        WontDo => "wont_do",
        /// Another task tracks the same work.
        Duplicate => "duplicate",
        /// The work no longer applies.
        Obsolete => "obsolete",
        /// A person dismissed a suggestion.
        Dismissed => "dismissed",
        /// Its producer withdrew a suggestion (C1).
        Superseded => "superseded",
        /// A suggestion expired after fourteen days.
        Stale => "stale",
    }
}
wire_enum! {
    /// The task's ADR-0009 visibility.
    TaskVisibility {
        /// Organisation members, plus explicitly listed guests.
        Org => "org",
        /// Only the listed principals.
        Restricted => "restricted",
    }
}
wire_enum! {
    /// C1 creation mode; an absent command value defaults according to the actor.
    Mode {
        /// Create regular work.
        Create => "create",
        /// Create a keyed suggestion awaiting triage.
        Suggest => "suggest",
    }
}
wire_enum! {
    /// Where creation originated; derived by the service, never trusted from a create body.
    OriginChannel {
        /// Wrapt web client.
        Ui => "ui",
        /// REST API or an in-process user call.
        Api => "api",
        /// Agent call.
        Mcp => "mcp",
        /// Wrapt CLI.
        Cli => "cli",
        /// Trusted integration or system producer.
        Integration => "integration",
        /// Reserved for an owner-approved import.
        Import => "import",
    }
}
wire_enum! {
    /// Relations owned by Tasks; all are mirrored in the graph.
    RelationKind {
        /// This task blocks the target.
        Blocks => "blocks",
        /// This task duplicates the target.
        DuplicateOf => "duplicate_of",
        /// A symmetric relationship.
        RelatesTo => "relates_to",
    }
}
wire_enum! {
    /// How much completed work a default query includes (ADR-0031).
    #[derive(Default)]
    CompletedWindow {
        /// One day.
        OneDay => "1d",
        /// Seven days.
        SevenDays => "7d",
        /// Fourteen days (the default).
        #[default]
        FourteenDays => "14d",
        /// Thirty days.
        ThirtyDays => "30d",
        /// All completed work.
        All => "all",
    }
}

#[cfg(test)]
mod tests {
    use wrapt_core::samples::samples;

    use super::{TaskStatus, TaskVisibility};

    /// The generated test sees a value of every kind that a task can have.
    #[test]
    fn the_generated_test_makes_every_visibility_and_status() {
        let made = samples::<Option<TaskVisibility>>().unwrap();
        assert!(made.contains(&None), "{made:?}");
        for visibility in TaskVisibility::ALL {
            assert!(made.contains(&Some(*visibility)), "{made:?}");
        }
        let made = samples::<Vec<TaskStatus>>().unwrap();
        for status in TaskStatus::ALL {
            assert!(made.contains(&vec![*status]), "{made:?}");
        }
    }
}
