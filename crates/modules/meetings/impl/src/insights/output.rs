//! The routes, prompts and output schemas of the two insight passes (ADR-0043, as amended by
//! ADR-0047: no prose summary in M0). Prompt version 2 adds the previous occurrence's open items
//! and the `carried_over` answer (CC3 D12).

use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use wrapt_ai_api::{
    CachePolicy, Effort, Fallback, Lane, Model, OnTruncated, Output, PromptRef, PromptSet,
    PromptSource, Residency, RouteSpec, Ttl,
};

/// The prompt set of both passes: embedded and hash-locked (`prompts.lock`, `build.rs`).
pub const PROMPTS: PromptSet = PromptSet {
    lock: include_str!("../../prompts.lock"),
    sources: &[
        PromptSource {
            path: "insights/v1.md.j2",
            source: include_str!("../../prompts/insights/v1.md.j2"),
        },
        PromptSource {
            path: "insights/v2.md.j2",
            source: include_str!("../../prompts/insights/v2.md.j2"),
        },
        PromptSource {
            path: "topics/v1.md.j2",
            source: include_str!("../../prompts/topics/v1.md.j2"),
        },
    ],
};

/// The version of the insights prompt recorded with every run.
pub const INSIGHTS_PROMPT_VERSION: &str = "meetings.insights@2";
/// The version of the topics prompt recorded with every run.
pub const TOPICS_PROMPT_VERSION: &str = "meetings.topics@1";

/// Pass A. Batches would be cheaper, but a meeting waits for its insights and the per-step
/// workflow calls the route directly, so the route is not batchable.
pub const INSIGHTS_ROUTE: RouteSpec = RouteSpec {
    id: "meetings.insights",
    prompt: PromptRef {
        id: "meetings.insights",
        version: 2,
    },
    model: Model::Opus5_5,
    effort: Effort::High,
    max_tokens: 32_000,
    output: Output::Json(insights_schema),
    cache: CachePolicy::StaticPrefix { ttl: Ttl::M5 },
    fallback: Fallback::None,
    on_truncated: OnTruncated::RetryOnce { max_tokens: 64_000 },
    residency: Residency::Default,
    allowed_classes: &[],
    lane: Lane::Pipeline,
    batchable: false,
    timeout: Duration::from_secs(600),
};

/// Pass B: topics from Pass A's output at low effort.
pub const TOPICS_ROUTE: RouteSpec = RouteSpec {
    id: "meetings.topics",
    prompt: PromptRef {
        id: "meetings.topics",
        version: 1,
    },
    model: Model::Opus5_5,
    effort: Effort::Low,
    max_tokens: 4_000,
    output: Output::Json(topics_schema),
    cache: CachePolicy::StaticPrefix { ttl: Ttl::M5 },
    fallback: Fallback::None,
    on_truncated: OnTruncated::RetryOnce { max_tokens: 8_000 },
    residency: Residency::Default,
    allowed_classes: &[],
    lane: Lane::Pipeline,
    batchable: false,
    timeout: Duration::from_secs(120),
};

/// Both routes with their prompt set, for `AppBuilder::ai_route`.
#[must_use]
pub fn insight_routes() -> [(&'static RouteSpec, PromptSet); 2] {
    [(&INSIGHTS_ROUTE, PROMPTS), (&TOPICS_ROUTE, PROMPTS)]
}

fn insights_schema() -> schemars::Schema {
    schemars::schema_for!(InsightsOutput)
}

fn topics_schema() -> schemars::Schema {
    schemars::schema_for!(TopicsOutput)
}

/// How the model knows the owner of an action item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OwnerBasis {
    /// "I'll do it".
    SelfCommitment,
    /// Somebody was named.
    AssignedByName,
    /// From the person's role.
    RoleInferred,
    /// Not known.
    Unknown,
}

impl OwnerBasis {
    /// The stored string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SelfCommitment => "self_commitment",
            Self::AssignedByName => "assigned_by_name",
            Self::RoleInferred => "role_inferred",
            Self::Unknown => "unknown",
        }
    }
}

/// Whose work an action item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OwnerSideOut {
    /// A colleague's.
    Internal,
    /// A customer's or partner's.
    External,
    /// Not known.
    Unknown,
}

impl OwnerSideOut {
    /// The stored string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Internal => "internal",
            Self::External => "external",
            Self::Unknown => "unknown",
        }
    }
}

/// A chapter of the meeting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChapterOut {
    /// The first segment of the chapter, `s0001`.
    pub start_segment: String,
    /// A short title.
    pub title: String,
}

/// A decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionOut {
    /// One sentence.
    pub text: String,
    /// The segments that show it.
    pub evidence: Vec<String>,
    /// Entity keys the decision is about.
    #[serde(default)]
    pub refs: Vec<String>,
}

/// The owner of an action item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OwnerOut {
    /// A participant id from the table, `p2`.
    pub participant: String,
    /// How the owner is known.
    pub basis: OwnerBasis,
    /// How sure the owner is right, 0 to 1 (auto-create reads it).
    #[serde(default)]
    pub confidence: Option<f64>,
}

/// What became of an open action item of the previous occurrence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CarriedStatus {
    /// It was finished.
    Done,
    /// It is unfinished.
    StillOpen,
    /// The participants dropped it.
    Dropped,
}

impl CarriedStatus {
    /// The stored string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::StillOpen => "still_open",
            Self::Dropped => "dropped",
        }
    }
}

/// An open item of the previous occurrence and what the transcript says of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CarriedOut {
    /// The id the item was listed with.
    pub previous_action_item_id: String,
    /// What became of it.
    pub status: CarriedStatus,
    /// The segments that speak of it, when any do.
    #[serde(default)]
    pub evidence: Vec<String>,
}

/// The due date of an action item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DueOut {
    /// An ISO date, `2026-10-21`, when one can be resolved.
    #[serde(default)]
    pub date: Option<String>,
    /// The words that were said, "by Friday".
    #[serde(default)]
    pub phrase: Option<String>,
}

/// An action item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ActionOut {
    /// What to do, as a standalone imperative.
    pub text: String,
    /// Who does it, when known.
    #[serde(default)]
    pub owner: Option<OwnerOut>,
    /// When, when said.
    #[serde(default)]
    pub due: Option<DueOut>,
    /// The segments that show it.
    pub evidence: Vec<String>,
    /// A short lowercase kind of work.
    #[serde(default)]
    pub kind_hint: Option<String>,
    /// Entity keys the item is about.
    #[serde(default)]
    pub refs: Vec<String>,
    /// Whose work it is.
    pub owner_side: OwnerSideOut,
}

/// An entity that came up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MentionOut {
    /// The entity key, `AB-14`.
    #[serde(rename = "ref")]
    pub reference: String,
    /// The segments where it came up.
    pub evidence: Vec<String>,
}

/// What Pass A returns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InsightsOutput {
    /// The language code of the meeting.
    pub language: String,
    /// Chapters in order.
    pub chapters: Vec<ChapterOut>,
    /// Decisions.
    pub decisions: Vec<DecisionOut>,
    /// Action items.
    pub action_items: Vec<ActionOut>,
    /// What became of the previous occurrence's open items.
    #[serde(default)]
    pub carried_over: Vec<CarriedOut>,
    /// Entities that came up.
    #[serde(default)]
    pub mentions: Vec<MentionOut>,
    /// Distinctive terms.
    #[serde(default)]
    pub salient_terms: Vec<String>,
}

/// A theme the meeting is about.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ThemeOut {
    /// The taxonomy id.
    pub id: String,
    /// How sure, 0 to 1.
    pub confidence: f64,
}

/// A new free topic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TopicOut {
    /// A short name.
    pub name: String,
    /// One line.
    #[serde(default)]
    pub description: Option<String>,
}

/// What Pass B returns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TopicsOutput {
    /// Up to six themes.
    pub themes: Vec<ThemeOut>,
    /// Up to three free topics.
    #[serde(default)]
    pub topics: Vec<TopicOut>,
}
