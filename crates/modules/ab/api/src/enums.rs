//! Closed vocabularies, shared by every A/B tests caller. Each is `text` plus `CHECK` in the
//! schema (PRD-08 section 7, plan D2 and D3).

use std::{fmt, str::FromStr};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// An unknown wire or stored enum value; its message never echoes supplied content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("unknown A/B enum value")]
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
    /// Lifecycle status (ABT-FR-02).
    ExperimentStatus {
        /// Being written.
        Draft => "draft",
        /// Submitted and waiting for a reviewer.
        Review => "review",
        /// Assigning and counting.
        Running => "running",
        /// Stopped, waiting for a decision.
        Stopped => "stopped",
        /// A decision is recorded.
        Decided => "decided",
        /// Done; the flag is removed.
        Archived => "archived",
    }
}
wire_enum! {
    /// Where the experiment runs.
    Surface {
        /// The marketing site.
        Web => "web",
        /// The product.
        Product => "product",
    }
}
wire_enum! {
    /// The randomization unit.
    ExperimentUnit {
        /// An anonymous browser visitor.
        Visitor => "visitor",
        /// A signed-in user.
        User => "user",
        /// A customer account.
        Account => "account",
    }
}
wire_enum! {
    /// The role of a metric in an experiment.
    MetricRole {
        /// The one deciding metric.
        Primary => "primary",
        /// Reported, not deciding.
        Secondary => "secondary",
        /// Must not get worse.
        Guardrail => "guardrail",
    }
}
wire_enum! {
    /// Why a running experiment stopped.
    StopReason {
        /// The planned sample was reached.
        ReachedPlan => "reached_plan",
        /// The end date passed.
        EndDate => "end_date",
        /// A guardrail was breached.
        Guardrail => "guardrail",
        /// Sample ratio mismatch.
        Srm => "srm",
        /// The test was invalid.
        Invalid => "invalid",
        /// A business reason.
        Business => "business",
    }
}
wire_enum! {
    /// What was decided.
    DecisionOutcome {
        /// Roll out the variant.
        Ship => "ship",
        /// Keep the control.
        Rollback => "rollback",
        /// Run a follow-up test.
        Iterate => "iterate",
    }
}
wire_enum! {
    /// The value type of a flag.
    FlagType {
        /// true or false.
        Boolean => "boolean",
        /// A string.
        String => "string",
        /// A number.
        Number => "number",
        /// A JSON value.
        Json => "json",
    }
}
wire_enum! {
    /// Flag state.
    FlagState {
        /// In use.
        Active => "active",
        /// Retired.
        Archived => "archived",
    }
}
wire_enum! {
    /// Kind of a flag rule.
    FlagRuleKind {
        /// Serve a fixed value.
        Force => "force",
        /// Serve a value to a share of units.
        Rollout => "rollout",
        /// Created by the registry for a running experiment.
        Experiment => "experiment",
    }
}
wire_enum! {
    /// Kind of an experiment alert.
    AlertKind {
        /// Sample ratio mismatch.
        Srm => "srm",
        /// A guardrail was breached.
        Guardrail => "guardrail",
        /// The end date passed before the plan.
        EndDate => "end_date",
        /// The planned sample was reached.
        SampleReached => "sample_reached",
        /// No exposure after start.
        ExposureGap => "exposure_gap",
        /// Units seen in more than one variant.
        Crossover => "crossover",
        /// Exposure and flag disagree.
        HandoffMismatch => "handoff_mismatch",
    }
}
wire_enum! {
    /// Kind of a result snapshot.
    SnapshotKind {
        /// The six-hourly refresh.
        Scheduled => "scheduled",
        /// A person asked for a refresh.
        OnDemand => "on_demand",
        /// Frozen at stop.
        Final => "final",
        /// The frozen, authoritative look.
        DecisionGrade => "decision_grade",
        /// Entered by hand or imported.
        Manual => "manual",
    }
}
wire_enum! {
    /// State of the review while in `review`.
    ReviewState {
        /// Waiting.
        Pending => "pending",
        /// Approved.
        Approved => "approved",
        /// Rejected with a reason.
        Rejected => "rejected",
    }
}
wire_enum! {
    /// How the variants reach the user.
    Delivery {
        /// Server-side rendering.
        ServerRender => "server_render",
        /// Client-side.
        ClientSide => "client_side",
        /// A server SDK.
        ServerSdk => "server_sdk",
    }
}
wire_enum! {
    /// Kind of an SDK client.
    SdkClientKind {
        /// Public browser client.
        Browser => "browser",
        /// Server client.
        Server => "server",
    }
}
wire_enum! {
    /// State of a property's A/A test (O2).
    PropertyAaStatus {
        /// No A/A test.
        NotRun => "none",
        /// Running.
        Running => "running",
        /// Passed.
        Passed => "passed",
        /// Waived with a reason.
        Waived => "waived",
    }
}

wire_enum! {
    /// How an experiment's results arrive: computed from the metric catalog or entered by hand
    /// (ABT-FR-23).
    ResultsMode {
        /// Computed from the metric catalog (C3).
        Automatic => "automatic",
        /// Entered by hand; metrics may be free text.
        Manual => "manual",
    }
}
wire_enum! {
    /// How the primary metric is analysed (ADR-0072).
    AnalysisMode {
        /// One look at the planned sample size.
        Fixed => "fixed",
        /// Always-valid sequential monitoring.
        Sequential => "sequential",
    }
}
wire_enum! {
    /// The direction in which a metric is better.
    MetricDirection {
        /// A higher value is better.
        Increase => "increase",
        /// A lower value is better.
        Decrease => "decrease",
    }
}
wire_enum! {
    /// The list views of the registry (ABT-FR-38).
    ListView {
        /// Status `running`.
        Running => "running",
        /// Status `draft` or `review`.
        Drafts => "drafts",
        /// Status `stopped`, `decided` or `archived`.
        Past => "past",
        /// Every status.
        All => "all",
    }
}
wire_enum! {
    /// How final a displayed result is.
    ResultGrade {
        /// A look before the planned sample was reached.
        Interim => "interim",
        /// Computed at the planned end; fit for a decision.
        DecisionGrade => "decision_grade",
    }
}
wire_enum! {
    /// State of one launch checklist item (ABT-FR-05).
    ChecklistState {
        /// Satisfied.
        Done => "done",
        /// Blocks submission and launch.
        Missing => "missing",
        /// Allowed, but worth a look.
        Warning => "warning",
    }
}
wire_enum! {
    /// The value type of a targeting attribute (ADR-0071 section 3, plan D9).
    AttributeType {
        /// Text.
        String => "string",
        /// A number.
        Number => "number",
        /// true or false.
        Boolean => "boolean",
        /// A dotted version such as `2.4.1`, compared with the `$v*` operators.
        Version => "version",
        /// A list of strings.
        StringArray => "string_array",
        /// A list of numbers.
        NumberArray => "number_array",
    }
}
wire_enum! {
    /// Where a targeting attribute comes from.
    AttributeSource {
        /// Seeded for every property.
        Builtin => "builtin",
        /// Added for one property.
        Custom => "custom",
    }
}
