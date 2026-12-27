//! Closed vocabularies of the Campaigns contract. Each is `text` plus `CHECK` in the schema and a
//! lowercase snake_case string on the wire.

use std::{fmt, str::FromStr};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// An unknown wire or stored enum value; its message never echoes supplied content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("unknown campaigns enum value")]
pub struct ParseEnumError;

macro_rules! wire_enum {
    ($(#[$meta:meta])* $name:ident $(=> $schema:ident)? { $($(#[$variant_meta:meta])* $variant:ident => $wire:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, ToSchema)]
        $(#[schema(as = $schema)])?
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
    /// Where a campaign is in its life (ADR-0104 "Lifecycle").
    CampaignStatus {
        /// Being written; nothing is committed.
        Draft => "draft",
        /// Ready to launch: owner, dates and channels are set.
        Planned => "planned",
        /// Running.
        Live => "live",
        /// Temporarily stopped, to be resumed.
        Paused => "paused",
        /// Ended early, with a reason.
        Stopped => "stopped",
        /// Ran to its end.
        Completed => "completed",
        /// Waiting for the readout windows and a verdict.
        Measuring => "measuring",
        /// Judged; only the verdict can be corrected.
        Closed => "closed",
    }
}

wire_enum! {
    /// The kind of campaign; type differences live in templates, not in schema.
    CampaignType {
        /// Articles, talks and posts that build reputation.
        ThoughtLeadership => "thought_leadership",
        /// Paid advertising.
        PaidAds => "paid_ads",
        /// A webinar.
        Webinar => "webinar",
        /// An event, own or attended.
        Event => "event",
        /// Outbound outreach.
        Outreach => "outreach",
        /// Content marketing.
        Content => "content",
        /// A partnership or influencer arrangement.
        Partnership => "partnership",
        /// Public relations.
        Pr => "pr",
        /// A product launch.
        Launch => "launch",
        /// A referral programme.
        Referral => "referral",
        /// Anything else.
        Other => "other",
    }
}

wire_enum! {
    /// Who can read a campaign: the organisation, or only the owner and the team.
    Visibility => CampaignVisibility {
        /// Everyone in the organisation.
        Org => "org",
        /// The owner, the team and nobody else.
        Restricted => "restricted",
    }
}

wire_enum! {
    /// How a goal credits a lead to a campaign (PRD-12).
    GoalModel {
        /// The campaign that touched the lead first.
        First => "first",
        /// Every campaign that touched the lead.
        Influenced => "influenced",
        /// The last touch that was not direct.
        LastNonDirect => "last_non_direct",
        /// No attribution, only watching a metric.
        Observational => "observational",
    }
}

wire_enum! {
    /// Which way a goal metric must move.
    Direction => CampaignDirection {
        /// Higher is better.
        Up => "up",
        /// Lower is better.
        Down => "down",
    }
}

wire_enum! {
    /// Why a campaign was stopped early.
    StopReason => CampaignStopReason {
        /// The goal was reached before the end.
        GoalMetEarly => "goal_met_early",
        /// It does not perform.
        NotPerforming => "not_performing",
        /// The budget ran out.
        Budget => "budget",
        /// The team has no capacity.
        OutOfCapacity => "out_of_capacity",
        /// The strategy changed.
        StrategyChange => "strategy_change",
        /// Another reason, in the note.
        Other => "other",
    }
}

wire_enum! {
    /// What to do next with a judged campaign.
    Decision => CampaignDecision {
        /// Do more of it.
        Scale => "scale",
        /// Change it and run again.
        Iterate => "iterate",
        /// Do not run it again.
        Stop => "stop",
    }
}

wire_enum! {
    /// One of the four readout windows.
    WindowKey {
        /// Thirty days after launch.
        Launch30 => "launch_30",
        /// Ninety days after launch.
        Launch90 => "launch_90",
        /// Thirty days after the stop or completion.
        Stop30 => "stop_30",
        /// Ninety days after the stop or completion.
        Stop90 => "stop_90",
    }
}

wire_enum! {
    /// Where a readout window stands.
    WindowState {
        /// Its due date has not come.
        Scheduled => "scheduled",
        /// Due, and not yet taken.
        Ready => "ready",
        /// A readout was recorded.
        Taken => "taken",
        /// Waived with a reason.
        Waived => "waived",
    }
}

wire_enum! {
    /// The date a readout window counts from.
    WindowBase {
        /// The launch (or the start date before launch).
        Launch => "launch",
        /// The early stop.
        Stop => "stop",
        /// The completion.
        Completion => "completion",
    }
}

wire_enum! {
    /// The kind of an entry in the page's links and assets list.
    LinkKind {
        /// The brief.
        Brief => "brief",
        /// A creative asset.
        Creative => "creative",
        /// A landing page.
        LandingPage => "landing_page",
        /// A tracker or dashboard.
        Tracker => "tracker",
        /// A recording.
        Recording => "recording",
    }
}

wire_enum! {
    /// Who wrote a readout.
    ReadoutKind {
        /// A person.
        Human => "human",
        /// An agent's draft, for a person to take over.
        AgentDraft => "agent_draft",
        /// A waiver with a reason.
        Waiver => "waiver",
    }
}

wire_enum! {
    /// What to do with open tasks when a campaign is stopped.
    OpenTasks {
        /// Leave them open.
        Keep => "keep",
        /// Cancel them.
        Cancel => "cancel",
    }
}

wire_enum! {
    /// Why a lead is linked to a campaign (ADR-0104 `lead_link.basis`).
    Basis => CampaignBasis {
        /// A tracked touch.
        Touch => "touch",
        /// The person said so.
        SelfReported => "self_reported",
        /// Imported from an event list.
        EventImport => "event_import",
        /// A code or link they used.
        Code => "code",
        /// Linked by hand.
        Manual => "manual",
    }
}

wire_enum! {
    /// A lifecycle action, as named in the `:action` custom methods and in `allowed_actions`.
    LifecycleAction {
        /// Draft to planned.
        Plan => "plan",
        /// Planned to live.
        Launch => "launch",
        /// Live to paused.
        Pause => "pause",
        /// Paused to live.
        Resume => "resume",
        /// Live or paused to stopped.
        Stop => "stop",
        /// Live to completed.
        Complete => "complete",
        /// Stopped or completed to measuring.
        Measure => "measure",
        /// Measuring to closed.
        Close => "close",
        /// Stopped to live, administrators only.
        Reopen => "reopen",
        /// Closed: correct the learning of the verdict.
        CorrectVerdict => "correct_verdict",
    }
}

wire_enum! {
    /// The guard that refused a lifecycle action (`campaigns.guard_failed`).
    GuardKind {
        /// Planning needs an owner.
        Owner => "owner",
        /// Planning needs a start date.
        Dates => "dates",
        /// Planning needs at least one channel.
        Channels => "channels",
        /// Launching needs a goal.
        Goal => "goal",
        /// Launching needs a valid slug.
        Slug => "slug",
        /// Launching needs a tracked link or a reason why it is not trackable.
        Tracking => "tracking",
        /// Stopping needs a reason.
        Reason => "reason",
        /// Closing needs a verdict.
        Verdict => "verdict",
        /// Closing needs every readout window taken or waived.
        Readouts => "readouts",
    }
}

wire_enum! {
    /// How a task created from a campaign enters Tasks.
    TaskMode => CampaignTaskMode {
        /// Regular work.
        Create => "create",
        /// A suggestion awaiting triage.
        Suggest => "suggest",
    }
}

wire_enum! {
    /// Where a partner is in the outreach pipeline (CMP-FR-29).
    PartnerStage {
        /// Being looked at; nobody was contacted.
        Researching => "researching",
        /// A first message went out.
        Contacted => "contacted",
        /// The partner answered.
        Replied => "replied",
        /// Access to the product was given.
        AccessGranted => "access_granted",
        /// The partner published a review or post.
        ReviewPublished => "review_published",
        /// Feedback and next steps are being followed up.
        FollowedUp => "followed_up",
        /// The partner said no, or we dropped them.
        Declined => "declined",
    }
}

impl PartnerStage {
    /// Position in the pipeline; `declined` is last.
    #[must_use]
    pub const fn rank(self) -> u8 {
        match self {
            Self::Researching => 0,
            Self::Contacted => 1,
            Self::Replied => 2,
            Self::AccessGranted => 3,
            Self::ReviewPublished => 4,
            Self::FollowedUp => 5,
            Self::Declined => 6,
        }
    }
}

wire_enum! {
    /// What access a partner was given (CMP-FR-30).
    AccessKind => PartnerAccessKind {
        /// A time-limited trial.
        Trial => "trial",
        /// A free plan.
        FreePlan => "free_plan",
        /// Anything else.
        Other => "other",
    }
}

wire_enum! {
    /// What a partner owes us.
    DeliverableKind {
        /// A review.
        Review => "review",
        /// A post.
        Post => "post",
        /// A video.
        Video => "video",
        /// Anything else.
        Other => "other",
    }
}

wire_enum! {
    /// Where a deliverable is.
    DeliverableStatus {
        /// Agreed, not published.
        Planned => "planned",
        /// Out.
        Published => "published",
        /// Will not happen.
        Dropped => "dropped",
    }
}

wire_enum! {
    /// The kind of entry in a partner's history.
    PartnerEventKind {
        /// The partner was added.
        Created => "created",
        /// The stage changed.
        Stage => "stage",
        /// Access was recorded.
        Access => "access",
        /// A deliverable changed.
        Deliverable => "deliverable",
        /// Reach was recorded.
        Reach => "reach",
        /// The tracked link was made.
        Link => "link",
        /// Feedback was added or routed.
        Feedback => "feedback",
        /// Fields of the record changed.
        Updated => "updated",
        /// Two people were merged in the CRM.
        Merged => "merged",
        /// A person sent the partner mail from Wrapt (Outreach); the entry names the sender,
        /// never the subject or the text.
        MailSent => "mail_sent",
    }
}

wire_enum! {
    /// What changed, in `campaigns.partner.updated`.
    PartnerChange {
        /// The partner was added.
        Created => "created",
        /// The stage changed.
        Stage => "stage",
        /// Access was recorded.
        Access => "access",
        /// A deliverable was added.
        DeliverableAdded => "deliverable_added",
        /// A deliverable was published.
        DeliverablePublished => "deliverable_published",
        /// A deliverable changed otherwise.
        DeliverableUpdated => "deliverable_updated",
        /// Reach changed.
        Reach => "reach",
        /// The tracked link was made.
        Link => "link",
        /// Feedback was added.
        FeedbackAdded => "feedback_added",
        /// Feedback was routed to a task or to the product space.
        FeedbackRouted => "feedback_routed",
        /// Fields other than the above changed (outlet, notes, fee, company).
        Updated => "updated",
        /// Two partners were merged.
        Merged => "merged",
        /// The partner was removed.
        Removed => "removed",
    }
}

wire_enum! {
    /// Where routed feedback went.
    FeedbackRoute {
        /// A task.
        Task => "task",
        /// A product feedback page.
        Product => "product",
    }
}

wire_enum! {
    /// Which attribution model credits a lead to a campaign (`lead_link.models`).
    LeadModel => CampaignLeadModel {
        /// The campaign had the first touch.
        Sourced => "sourced",
        /// The campaign had any touch in the lookback window.
        Influenced => "influenced",
        /// The campaign had the last non-direct touch.
        LastNonDirect => "last_non_direct",
    }
}

wire_enum! {
    /// How the goal stands against its curve.
    PacingLabel => CampaignPacingLabel {
        /// Above the ahead threshold.
        Ahead => "ahead",
        /// Between the thresholds.
        OnPace => "on_pace",
        /// Below the behind threshold.
        Behind => "behind",
        /// Nothing attributed yet.
        NoData => "no_data",
    }
}

wire_enum! {
    /// The shape of a goal's expected curve.
    CurveKind => CampaignCurveKind {
        /// An even share every day.
        Linear => "linear",
        /// One weight per week.
        Weekly => "weekly",
    }
}

wire_enum! {
    /// Whether a goal's value could be measured.
    GoalState => CampaignGoalState {
        /// A value exists.
        Measured => "measured",
        /// The metric cannot be attributed to the campaign.
        Unmeasured => "unmeasured",
    }
}

wire_enum! {
    /// A stage of the funnel.
    FunnelStageKey => CampaignFunnelStageKey {
        /// Money spent.
        Spend => "spend",
        /// Sessions on tracked links.
        Reach => "reach",
        /// Sessions that engaged.
        Engagement => "engagement",
        /// Linked people.
        Leads => "leads",
        /// Deals created for the linked companies.
        Qualified => "qualified",
        /// Open deal value.
        Pipeline => "pipeline",
        /// Won deals and their revenue.
        Won => "won",
    }
}
