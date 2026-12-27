//! Closed vocabularies of the Outreach contract. Each is `text` plus `CHECK` in the schema and a
//! lowercase snake_case string on the wire.

use std::{fmt, str::FromStr};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// An unknown wire or stored enum value; its message never echoes supplied content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("unknown outreach enum value")]
pub struct ParseEnumError;

macro_rules! wire_enum {
    ($(#[$meta:meta])* $name:ident => $schema:ident { $($(#[$variant_meta:meta])* $variant:ident => $wire:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, ToSchema)]
        #[schema(as = $schema)]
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
    /// What a mail was written from (addendum section 2.1); the `ref` format follows the kind.
    SourceKind => OutreachSourceKind {
        /// A CRM person, `P-n`.
        CrmPerson => "crm_person",
        /// A CRM company, `C-n`.
        CrmCompany => "crm_company",
        /// A Campaigns partner, the partner's UUID.
        CampaignPartner => "campaign_partner",
        /// A review proposal, `PC-n`.
        Proposal => "proposal",
        /// A meeting, `M-n`.
        Meeting => "meeting",
        /// A loop run, `L-n/run-m`.
        LoopRun => "loop_run",
    }
}

wire_enum! {
    /// Where a send request is.
    SendStatus => OutreachSendStatus {
        /// Claimed; the provider call is in flight.
        Sending => "sending",
        /// The provider accepted the message.
        Sent => "sent",
        /// The send did not complete; see the error code.
        Failed => "failed",
    }
}

wire_enum! {
    /// Why a send failed. `unknown_outcome` means "check your Sent folder"; it is never retried.
    SendErrorCode => OutreachSendErrorCode {
        /// The person's connection lacks `gmail.send`.
        MailNotEnabled => "mail_not_enabled",
        /// The provider may have accepted the message; nothing says so.
        UnknownOutcome => "unknown_outcome",
        /// The provider refused the message.
        ProviderRejected => "provider_rejected",
        /// The provider's quota or ours.
        RateLimited => "rate_limited",
        /// A temporary failure before the provider accepted the message.
        Transient => "transient",
    }
}

wire_enum! {
    /// Where an agent's draft is.
    DraftStatus => OutreachDraftStatus {
        /// Stored; the proposal is not filed yet.
        PendingSubmit => "pending_submit",
        /// Waiting for review.
        Proposed => "proposed",
        /// Approved and sent.
        Sent => "sent",
        /// Rejected in review.
        Rejected => "rejected",
        /// Never filed, or aged out.
        Expired => "expired",
    }
}
