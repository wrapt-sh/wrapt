//! The Ask API's bodies and answers (ADR-0129 decision 10). The transcript, the sources and the
//! grant are never returned.

use garde::Validate;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::time::Timestamp;

/// The state of an ask or a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AskState {
    /// A turn is running.
    Running,
    /// The last turn answered.
    Answered,
    /// The last turn failed; its `error` says why.
    Failed,
    /// The last turn was stopped.
    Canceled,
}

impl AskState {
    pub(crate) fn parse(s: &str) -> Self {
        match s {
            "running" => Self::Running,
            "answered" => Self::Answered,
            "canceled" => Self::Canceled,
            _ => Self::Failed,
        }
    }
}

/// Why a turn or an ask carries no answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AskProblem {
    /// `ask_limit`, `ask_failed`, `ask_access_changed` or `interrupted`.
    pub code: String,
    /// A sentence for the person.
    pub message: String,
}

impl AskProblem {
    pub(crate) fn of(code: &str) -> Self {
        let message = match code {
            "ask_limit" => {
                "This question needed more steps than Ask allows. Try a narrower question, or continue in a thread."
            }
            "ask_access_changed" => "Your access changed since this answer; ask again.",
            "interrupted" => "The answer was interrupted; ask again.",
            _ => "The answer could not be made; try again.",
        };
        Self {
            code: code.to_owned(),
            message: message.to_owned(),
        }
    }
}

/// One step of a turn: a tool the model used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AskStep {
    /// The tool's name, such as `crm.search_deals`.
    pub tool: String,
    /// What the step did, for the person ("Reading D-31").
    pub label: String,
    /// `running`, `done` or `failed`.
    pub state: String,
    /// When it started.
    #[schema(required = true)]
    pub started_at: Option<Timestamp>,
    /// When it ended.
    #[schema(required = true)]
    pub finished_at: Option<Timestamp>,
}

/// One turn: the first question or a follow-up, and its answer.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct AskTurn {
    /// 1 for the first question, up to 6.
    pub seq: u8,
    /// The person's question.
    pub question: String,
    /// The refs the person attached.
    pub context: Vec<String>,
    /// The turn's state.
    pub state: AskState,
    /// The tools used, in order.
    pub steps: Vec<AskStep>,
    /// The answer in Markdown; `null` until answered, or when withheld.
    #[schema(required = true)]
    pub answer_md: Option<String>,
    /// The refs the answer cites; each is one of the ask's sources.
    pub citations: Vec<String>,
    /// Why there is no answer.
    #[schema(required = true)]
    pub error: Option<AskProblem>,
    /// The model that answered (the AI label).
    #[schema(required = true)]
    pub model: Option<String>,
    /// The prompt version (the AI label).
    #[schema(required = true)]
    pub prompt_version: Option<u32>,
    /// When the turn started.
    pub started_at: Timestamp,
    /// When it ended.
    #[schema(required = true)]
    pub finished_at: Option<Timestamp>,
}

/// A person's question and its turns (`GET /api/v1/asks/{id}`).
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Ask {
    /// The ask.
    pub id: Uuid,
    /// The project's slug.
    pub project: String,
    /// The state of the last turn.
    pub state: AskState,
    /// When the first question was asked.
    pub created_at: Timestamp,
    /// When the ask is deleted (30 days after the first question).
    pub expires_at: Timestamp,
    /// `ask_access_changed` when the answers are withheld (the questions are still served).
    #[schema(required = true)]
    pub error: Option<AskProblem>,
    /// The turns, in order.
    pub turns: Vec<AskTurn>,
}

/// One of the person's recent questions.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct AskSummary {
    /// The ask.
    pub id: Uuid,
    /// The project's slug.
    pub project: String,
    /// The first question.
    pub question: String,
    /// The state of the last turn.
    pub state: AskState,
    /// When it was asked.
    pub created_at: Timestamp,
}

/// `GET /api/v1/asks`.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct AskList {
    /// Newest first.
    pub items: Vec<AskSummary>,
}

/// The body of `POST /api/v1/asks`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewAskBody {
    /// The question, 1 to 4,000 characters.
    #[garde(length(chars, min = 1, max = 4000))]
    pub question: String,
    /// Refs to read first (at most 10); each must resolve for the person in the project.
    #[serde(default)]
    #[garde(length(max = 10))]
    pub context: Option<Vec<String>>,
    /// The project's slug or id.
    #[garde(length(min = 1, max = 200))]
    pub project: String,
}

/// The body of `POST /api/v1/asks/{id}/turns`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewTurnBody {
    /// The follow-up question, 1 to 4,000 characters.
    #[garde(length(chars, min = 1, max = 4000))]
    pub question: String,
    /// Refs to read first (at most 10).
    #[serde(default)]
    #[garde(length(max = 10))]
    pub context: Option<Vec<String>>,
}
