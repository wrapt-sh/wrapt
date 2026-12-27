//! The vocabulary of Meetings: decisions, visibility, states and the like. Each value has one stable
//! wire and database string.

use std::{fmt, str::FromStr};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// An unknown wire or stored enum value; its message never echoes supplied content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("unknown Meetings enum value")]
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
    /// What the import rules decided for a meeting (plan D6).
    RecordDecision {
        /// Import the note as an ordinary meeting.
        Import => "import",
        /// Import it as a private meeting.
        ImportPrivate => "import_private",
        /// Do not import it.
        Skip => "skip",
    }
}

wire_enum! {
    /// Why a decision other than a plain import was taken (plan D2, D6).
    DecisionReason {
        /// The calendar event is private or confidential.
        PrivateEvent => "private_event",
        /// The title or description holds an opt-out marker.
        OptOutMarker => "opt_out_marker",
        /// An internal one-to-one.
        OneOnOne => "one_on_one",
        /// A person chose "Don't import".
        ManualSkip => "manual_skip",
        /// Every internal invitee declined.
        Declined => "declined",
        /// A participant objected to the recording.
        Objection => "objection",
        /// The meeting is hosted outside the company and importing those is off.
        HostedByOthers => "hosted_by_others",
        /// A keyword rule matched the title or the description (MTG-FR-13 step 5).
        KeywordRule => "keyword_rule",
        /// The meeting's series is set to import privately or not at all (MTG-FR-13 step 1).
        SeriesRule => "series_rule",
    }
}

wire_enum! {
    /// Who can see a meeting (plan D11).
    MeetingVisibility {
        /// Visible to the workspace.
        Standard => "standard",
        /// Visible to the participants who hold `recordings.private`.
        Private => "private",
    }
}

wire_enum! {
    /// Whether anyone outside the company took part (ADR-0046).
    MeetingKind {
        /// Only workspace people.
        Internal => "internal",
        /// At least one external participant.
        External => "external",
    }
}

wire_enum! {
    /// The internal category of a meeting (plan D8).
    MeetingCategory {
        /// Every active staff user is invited.
        CompanyWide => "company_wide",
        /// Exactly two internal humans and nobody else.
        OneOnOne => "one_on_one",
        /// Any other internal meeting.
        Team => "team",
        /// A candidate interview (set by M1 rules).
        Candidate => "candidate",
        /// An external meeting before CRM matching.
        Unknown => "unknown",
        /// An external meeting whose primary company is a customer (CRM relationship).
        Customer => "customer",
        /// An external meeting whose primary company is a prospect.
        Prospect => "prospect",
        /// An external meeting whose primary company is a partner.
        Partner => "partner",
        /// An external meeting whose primary company is a vendor.
        Vendor => "vendor",
        /// An external meeting whose primary company is an investor.
        Investor => "investor",
        /// An external meeting whose primary company has another relationship.
        Other => "other",
    }
}

wire_enum! {
    /// Where the insights of a meeting stand (plan D2, D9).
    InsightsState {
        /// Nothing has run.
        None => "none",
        /// Waiting for the calendar to say whether the meeting is private (plan D3a).
        AwaitingClassification => "awaiting_classification",
        /// A run is queued.
        Queued => "queued",
        /// A run is working.
        Running => "running",
        /// The insights are stored.
        Done => "done",
        /// The run failed; an owner or admin can retry.
        Failed => "failed",
        /// A private meeting waits for an EU route (plan D10).
        WaitingEuRoute => "waiting_eu_route",
    }
}

wire_enum! {
    /// How a transcript line's speaker was attributed (ADR-0047 section 6).
    SpeakerRule {
        /// Granola's `me` source: the note owner.
        GranolaMe => "granola_me",
        /// Granola named the speaker.
        GranolaName => "granola_name",
        /// A diarization label such as `Speaker 2`.
        Label => "label",
        /// A bare microphone line, taken as the note owner.
        Microphone => "microphone",
        /// Anything else: "Other participant".
        Other => "other",
    }
}

wire_enum! {
    /// What showed that a meeting took place (plan D14, ADR-0046).
    HeldEvidence {
        /// A note was imported.
        Capture => "capture",
        /// The calendar showed an accepted invitee and nothing against it.
        Calendar => "calendar",
    }
}

wire_enum! {
    /// The video platform of a meeting (plan D2).
    MeetingPlatform {
        /// Google Meet.
        Meet => "meet",
        /// Zoom.
        Zoom => "zoom",
        /// Another service.
        Other => "other",
        /// Not known.
        Unknown => "unknown",
    }
}

wire_enum! {
    /// Where a meeting stands (plan D2).
    MeetingStatus {
        /// Scheduled, not yet held.
        Scheduled => "scheduled",
        /// Held or due, no note yet.
        AwaitingNotes => "awaiting_notes",
        /// A note is imported.
        Imported => "imported",
        /// The event was cancelled.
        Cancelled => "cancelled",
    }
}

wire_enum! {
    /// Where an action item stands (ADR-0043).
    ActionItemState {
        /// A suggestion waiting for a person.
        Suggested => "suggested",
        /// Accepted as a task.
        Accepted => "accepted",
        /// Dismissed by a person.
        Dismissed => "dismissed",
        /// Replaced by a newer run.
        Superseded => "superseded",
        /// A commitment of someone outside the company.
        External => "external",
    }
}

wire_enum! {
    /// Where a decision stands.
    DecisionState {
        /// Shown.
        Active => "active",
        /// Dismissed by a person.
        Dismissed => "dismissed",
        /// Replaced by a newer run.
        Superseded => "superseded",
    }
}

wire_enum! {
    /// The state of one imported note.
    CaptureStatus {
        /// Imported.
        Imported => "imported",
        /// The import failed.
        Failed => "failed",
        /// Removed from Granola.
        Removed => "removed",
        /// Not imported, or purged.
        Skipped => "skipped",
    }
}

wire_enum! {
    /// Where a native video recording (a Meet or Zoom cloud recording) comes from (CC1b D1).
    RecordingProvider {
        /// A Google Meet recording in the organiser's or a participant's Drive.
        MeetNative => "meet_native",
        /// A Zoom cloud recording of the company's Zoom account.
        ZoomCloud => "zoom_cloud",
    }
}

wire_enum! {
    /// Where one recording stands (CC1b D1). Recordings Wrapt cannot place on a meeting
    /// (`unmatched`) are internal and never shown.
    RecordingStatus {
        /// Found and placed on a meeting; waiting to be fetched.
        Discovered => "discovered",
        /// The original is being copied into the store.
        Fetching => "fetching",
        /// The original is stored.
        Stored => "stored",
        /// Not stored: the meeting is skipped, or the file left the provider.
        Skipped => "skipped",
        /// Fetching failed; an owner or admin can retry.
        Failed => "failed",
        /// The stored copy was deleted.
        Purged => "purged",
    }
}

wire_enum! {
    /// A theme from the seeded list, or a topic the model found.
    TopicKind {
        /// A seeded theme.
        Theme => "theme",
        /// A free topic.
        Free => "free",
    }
}

wire_enum! {
    /// Why a person skips a recording (plan D12).
    SkipReason {
        /// "Don't import".
        ManualSkip => "manual_skip",
        /// A participant objects to the recording.
        Objection => "objection",
    }
}

wire_enum! {
    /// Past or upcoming meetings.
    WhenFilter {
        /// Meetings that have started.
        Past => "past",
        /// Meetings still to come.
        Upcoming => "upcoming",
    }
}

wire_enum! {
    /// The format of a transcript download (CC3 D14).
    TranscriptFormat {
        /// Plain text.
        Txt => "txt",
        /// Markdown.
        Md => "md",
        /// WebVTT captions.
        Vtt => "vtt",
    }
}

wire_enum! {
    /// Whose words the summary is.
    SummarySource {
        /// Granola's summary.
        Granola => "granola",
        /// Edited by a person.
        Edited => "edited",
    }
}

wire_enum! {
    /// How far a pipeline stage got.
    StageState {
        /// Not started.
        Pending => "pending",
        /// Working.
        Running => "running",
        /// Done.
        Done => "done",
        /// Failed.
        Failed => "failed",
        /// Not run, for a reason the meeting shows.
        Skipped => "skipped",
    }
}

wire_enum! {
    /// A participant's role.
    ParticipantRole {
        /// Organised the meeting.
        Organiser => "organiser",
        /// Was invited.
        Invitee => "invitee",
        /// Took part without an invitation.
        Attendee => "attendee",
    }
}

wire_enum! {
    /// A participant's answer to the invitation.
    ParticipantResponse {
        /// Accepted.
        Accepted => "accepted",
        /// Declined.
        Declined => "declined",
        /// Maybe.
        Tentative => "tentative",
        /// No answer.
        NeedsAction => "needs_action",
        /// Not known.
        Unknown => "unknown",
    }
}

wire_enum! {
    /// What a series does to the meetings of its occurrences (CC3 D8; MTG-FR-13 step 1). A series
    /// can only make a meeting stricter than the other rules would.
    SeriesImportMode {
        /// The other rules decide.
        Default => "default",
        /// Every occurrence is imported as a private meeting.
        Private => "private",
        /// No occurrence is imported.
        Skip => "skip",
    }
}

wire_enum! {
    /// What the insights say became of an action item of the previous occurrence (CC3 D12).
    FollowUpStatus {
        /// It was done.
        Done => "done",
        /// It is still open.
        StillOpen => "still_open",
        /// It was dropped.
        Dropped => "dropped",
    }
}

wire_enum! {
    /// The state of the task behind an action item, as Tasks' status category tells it (CC3 D12).
    ActionTaskStatus {
        /// Not finished.
        Open => "open",
        /// Completed.
        Done => "done",
        /// Canceled.
        Canceled => "canceled",
    }
}
