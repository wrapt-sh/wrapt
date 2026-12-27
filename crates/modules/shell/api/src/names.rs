//! The closed sets of ADR-0090 "Names and states", with stable wire strings.

use std::fmt;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use wrapt_core::{ErrorCode, HasErrorCode};

/// The text is not a value of a closed set.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{value}` is not a valid {kind}")]
pub struct ParseNameError {
    /// Which set (`inbox class`, `channel`, ...).
    pub kind: &'static str,
    /// The text that was refused.
    pub value: String,
}

impl HasErrorCode for ParseNameError {
    fn error_code(&self) -> ErrorCode {
        ErrorCode::ValidationFailed
    }
}

/// Declares a closed set as a snake_case enum with `ALL`, `as_str`, `Display`, `FromStr`, serde,
/// JSON Schema and OpenAPI schema.
macro_rules! name_set {
    (
        $(#[$meta:meta])* $name:ident, $kind:literal {
            $($(#[$vmeta:meta])* $variant:ident = $wire:literal,)+
        }
    ) => {
        $(#[$meta])*
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema,
            utoipa::ToSchema,
        )]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($(#[$vmeta])* $variant,)+
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// The wire string.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $wire,)+ }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $name {
            type Err = ParseNameError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s {
                    $($wire => Ok(Self::$variant),)+
                    _ => Err(ParseNameError { kind: $kind, value: s.to_owned() }),
                }
            }
        }
    };
}

name_set! {
    /// A proposal's durable state (ADR-0090).
    ProposalState, "proposal state" {
        /// Waiting for a decision or a policy attempt.
        Pending = "pending",
        /// Approved by a person; application is in progress.
        Approved = "approved",
        /// Applied after human approval.
        Applied = "applied",
        /// Application certainly failed.
        Failed = "failed",
        /// Rejected by a reviewer.
        Rejected = "rejected",
        /// Expired without a decision.
        Expired = "expired",
        /// Withdrawn or superseded.
        Withdrawn = "withdrawn",
        /// Applied by policy.
        AutoApplied = "auto_applied",
        /// The applied change was undone.
        Reverted = "reverted",
    }
}

name_set! {
    /// The proposal's rendering and application class.
    ProposalClass, "proposal class" {
        /// Changes to entity fields.
        EntityPatch = "entity_patch",
        /// A new entity.
        EntityCreate = "entity_create",
        /// A Markdown field replacement.
        LongText = "long_text",
        /// An external action requiring human review.
        OutboundAction = "outbound_action",
    }
}

name_set! {
    /// The closed reason for a rejection; module detail codes are separate.
    RejectReason, "reject reason" {
        /// The change is incorrect.
        Wrong = "wrong",
        /// The change is below the required quality.
        LowQuality = "low_quality",
        /// The change is unnecessary.
        NotNeeded = "not_needed",
        /// Another proposal already covers it.
        Duplicate = "duplicate",
        /// Another reason, explained in the decision note.
        Other = "other",
    }
}

name_set! {
    /// The module ledger operation; a retry is another attempt of `apply`.
    Operation, "proposal operation" {
        /// Apply a proposal.
        Apply = "apply",
        /// Undo its recorded effect.
        Revert = "revert",
    }
}

name_set! {
    /// Typed rendering of a patch row (ADR-0027).
    DiffValueType, "diff value type" {
        /// Plain text.
        Text = "text",
        /// A number.
        Number = "number",
        /// A closed choice.
        Enum = "enum",
        /// People.
        People = "people",
        /// Entity references.
        Refs = "refs",
        /// A list of values.
        List = "list",
        /// A date.
        Date = "date",
        /// Money in the module's representation.
        Money = "money",
    }
}

name_set! {
    /// The class of an Inbox type: the tabs and the preferences key on it.
    InboxClass, "inbox class" {
        /// Something was assigned to the recipient.
        Assignment = "assignment",
        /// The recipient was mentioned.
        Mention = "mention",
        /// A review is waiting for the recipient.
        ReviewRequest = "review_request",
        /// Something the recipient should act on.
        ActionItem = "action_item",
        /// A decision is due.
        DecisionDue = "decision_due",
        /// Something went wrong or needs attention.
        Alert = "alert",
    }
}

name_set! {
    /// How loud an item is.
    Severity, "severity" {
        /// Informational.
        Info = "info",
        /// Needs attention.
        Warn = "warn",
        /// Something is wrong.
        Bad = "bad",
    }
}

name_set! {
    /// How an item ends.
    Lifecycle, "lifecycle" {
        /// Done by the user.
        Event = "event",
        /// Resolved when its condition no longer holds.
        Condition = "condition",
    }
}

name_set! {
    /// The state of an Inbox item.
    ItemState, "item state" {
        /// Waiting for the recipient.
        Open = "open",
        /// Hidden until `snoozed_until`.
        Snoozed = "snoozed",
        /// Done by the recipient.
        Done = "done",
        /// Resolved by the system.
        Resolved = "resolved",
    }
}

name_set! {
    /// A delivery channel.
    Channel, "channel" {
        /// In the app; always on.
        InApp = "in_app",
        /// An immediate email.
        EmailImmediate = "email_immediate",
        /// The email digest.
        EmailDigest = "email_digest",
        /// Web Push.
        Push = "push",
        /// A Slack message.
        Slack = "slack",
    }
}

name_set! {
    /// What the item's main button does.
    PrimaryAction, "primary action" {
        /// Open the subject.
        Open = "open",
        /// Open the review.
        Review = "review",
        /// Reply in the thread.
        Reply = "reply",
        /// Create a task.
        CreateTask = "create_task",
        /// A module-defined action.
        Custom = "custom",
    }
}
