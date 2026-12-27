//! Closed vocabularies, shared by every CRM caller. Each is `text` plus `CHECK` in the schema.

use std::{fmt, str::FromStr};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// An unknown wire or stored enum value; its message never echoes supplied content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("unknown CRM enum value")]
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
    /// Company status; deletion is `deleted_at`, not a status.
    CompanyStatus {
        /// Shown in views and on the board.
        Active => "active",
        /// Dropped from the Relevant and All views, the board and the Inbox (CRM-FR-10).
        Hidden => "hidden",
        /// Merged into another company (Phase 4).
        Merged => "merged",
    }
}
wire_enum! {
    /// Person status.
    PersonStatus {
        /// A live person.
        Active => "active",
        /// Merged into another person (Phase 4).
        Merged => "merged",
        /// Erased: a tombstone with no name, emails, phone or LinkedIn (ADR-0019).
        Erased => "erased",
    }
}
wire_enum! {
    /// Deal status.
    DealStatus {
        /// On the board, in an open stage.
        Open => "open",
        /// Closed won.
        Won => "won",
        /// Closed lost.
        Lost => "lost",
        /// Merged into another deal (Phase 4).
        Merged => "merged",
    }
}
wire_enum! {
    /// What a stage means.
    StageKind {
        /// A working stage.
        Open => "open",
        /// The won column.
        Won => "won",
        /// The lost column.
        Lost => "lost",
    }
}
wire_enum! {
    /// The outcome of closing a deal.
    CloseOutcome {
        /// Closed won.
        Won => "won",
        /// Closed lost.
        Lost => "lost",
    }
}
wire_enum! {
    /// What `:close` does to the open next-action tasks.
    NextActionsOnClose {
        /// Leave them open.
        Keep => "keep",
        /// Complete them durably (the `crm.complete_task` job).
        Complete => "complete",
    }
}
wire_enum! {
    /// Company relationship; null means unknown (ADR-0080 decision 6).
    Relationship {
        /// A paying customer.
        Customer => "customer",
        /// A company with an open deal, or set by hand.
        Prospect => "prospect",
        /// A partner.
        Partner => "partner",
        /// A vendor.
        Vendor => "vendor",
        /// An investor.
        Investor => "investor",
        /// Anything else.
        Other => "other",
    }
}
wire_enum! {
    /// How an entity entered the CRM.
    Origin {
        /// Created by a person in the UI or API.
        Manual => "manual",
        /// Suggested from a meeting.
        Meeting => "meeting",
        /// Created by a loop run.
        Loop => "loop",
        /// Imported.
        Import => "import",
        /// Seen in product analytics.
        Product => "product",
        /// Seen in Stripe.
        Stripe => "stripe",
        /// A web form.
        WebForm => "web_form",
    }
}
wire_enum! {
    /// The kind of a next action (ADR-0086).
    NextActionKind {
        /// A follow-up.
        FollowUp => "follow_up",
        /// A meeting.
        Meeting => "meeting",
    }
}
wire_enum! {
    /// How a deal's value is computed.
    ValueMode {
        /// Entered by hand.
        Manual => "manual",
        /// From a Stripe price snapshot and a quantity (ADR-0111, stored once an admin saves a
        /// pricing rule).
        Stripe => "stripe",
    }
}
wire_enum! {
    /// Where a pipeline's prices come from (ADR-0111 amendment 2026-11-11).
    PricingMode {
        /// Prices come from the project's Stripe catalog.
        Stripe => "stripe",
        /// Each deal's value is typed.
        Manual => "manual",
    }
}
wire_enum! {
    /// Where a deal's value was last settled (the mark the drawer shows).
    ValueSource {
        /// Evaluated from the deal's Stripe price snapshot.
        Stripe => "stripe",
        /// Typed on the deal (a manual value, or an override of a computed one).
        Typed => "typed",
    }
}
wire_enum! {
    /// Where a field value came from (CRM-FR-11).
    SourceKind {
        /// A person or a thread agent acting for one.
        User => "user",
        /// An import.
        Import => "import",
        /// A loop run.
        Loop => "loop",
        /// An enrichment vendor.
        Vendor => "vendor",
        /// Matching or the next-action mirror.
        System => "system",
    }
}
wire_enum! {
    /// The entity a custom field belongs to.
    FieldEntity {
        /// A company.
        Company => "company",
        /// A deal.
        Deal => "deal",
        /// A person.
        Person => "person",
    }
}
wire_enum! {
    /// What a match override or decision is about.
    SubjectKind {
        /// An email address.
        Email => "email",
        /// A domain.
        Domain => "domain",
        /// A meeting.
        Meeting => "meeting",
    }
}
wire_enum! {
    /// The state of a company suggestion.
    SuggestionState {
        /// Waiting for a decision.
        Open => "open",
        /// A company was created.
        Added => "added",
        /// The domain is ignored.
        Ignored => "ignored",
    }
}
wire_enum! {
    /// A group of timeline kinds, the `kinds` filter of the company timeline.
    TimelineGroup {
        /// CRM changes.
        Crm => "crm",
        /// Meetings.
        Meeting => "meeting",
        /// Tasks.
        Task => "task",
        /// Notes.
        Note => "note",
    }
}
wire_enum! {
    /// The module a signal or evidence link comes from (ADR-0081).
    SignalModule {
        /// Web analytics.
        Web => "web",
        /// Product analytics.
        Product => "product",
        /// Revenue analytics.
        Revenue => "revenue",
        /// A/B tests.
        Ab => "ab",
    }
}
wire_enum! {
    /// Which signals the Signals list shows (CC5 D8).
    SignalState {
        /// Not yet acknowledged.
        New => "new",
        /// Every signal.
        All => "all",
    }
}
wire_enum! {
    /// How loudly a signal is announced (ADR-0081 Decision 5).
    SignalSeverity {
        /// Shown in the Signals view only.
        Info => "info",
        /// Also raised in the recipient's Inbox, under the daily cap.
        Notify => "notify",
    }
}
wire_enum! {
    /// The fixed signal rules (ADR-0081 Decision 5, CRM-FR-31).
    SignalRuleKey {
        /// A company reads buying pages.
        WebBuyingSignal => "web_buying_signal",
        /// A product account was created and linked to a company.
        ProductAccountCreated => "product_account_created",
        /// A product account's health dropped.
        ProductHealthDropped => "product_health_dropped",
        /// A pilot's weekly active users dropped.
        PilotActivityDrop => "pilot_activity_drop",
        /// A revenue movement.
        RevenueMovement => "revenue_movement",
        /// A company was exposed to an experiment.
        AbExposure => "ab_exposure",
        /// An experiment that exposed the company was decided.
        AbDecision => "ab_decision",
    }
}
wire_enum! {
    /// How a web visit was attributed to a company.
    WebSource {
        /// A signed-in or identified visitor.
        Identified => "identified",
        /// A product account.
        Account => "account",
        /// Reverse IP (V1).
        ReverseIp => "reverse_ip",
    }
}
wire_enum! {
    /// How sure the provider is about a company match.
    Confidence {
        /// Weak.
        Low => "low",
        /// Medium.
        Medium => "medium",
        /// Strong.
        High => "high",
    }
}
wire_enum! {
    /// A product account's health (PA-FR-40); the worst state of a company's accounts wins.
    ProductHealth {
        /// Active.
        Healthy => "healthy",
        /// Declining.
        AtRisk => "at_risk",
        /// No use.
        Dormant => "dormant",
    }
}
wire_enum! {
    /// A paying relationship as Revenue reports it (REV-FR-27).
    BillingStatus {
        /// Paying.
        Paying => "paying",
        /// A payment failed.
        PastDue => "past_due",
        /// Stopped paying.
        Churned => "churned",
        /// Never paid.
        NeverPaid => "never_paid",
    }
}
wire_enum! {
    /// The kind of an MRR movement (REV-FR-29).
    MovementType {
        /// First payment.
        New => "new",
        /// More MRR.
        Expansion => "expansion",
        /// Less MRR.
        Contraction => "contraction",
        /// Stopped.
        Churn => "churn",
        /// Came back.
        Reactivation => "reactivation",
    }
}
wire_enum! {
    /// Who made a product account link.
    LinkSource {
        /// The domain rule.
        Auto => "auto",
        /// A person (an override).
        Manual => "manual",
    }
}
wire_enum! {
    /// The state of a product account link.
    AccountLinkStatus {
        /// In force.
        Linked => "linked",
        /// Removed; a manual unlink also blocks automatic linking.
        Unlinked => "unlinked",
    }
}
