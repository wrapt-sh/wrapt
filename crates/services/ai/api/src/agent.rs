//! The manual tool-use loop contract and its data-class envelope (plan D13).

use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use wrapt_core::Ctx;
use wrapt_core::principal::DataClass;

use crate::{AiCallId, AiError, CallInput, Provenance, Usage};

/// Whether a tool's provider wire name matches `^[a-zA-Z0-9_-]{1,128}$`.
#[must_use]
pub fn valid_tool_name(name: &str) -> bool {
    valid_wire_name(name, 128)
}

pub(crate) fn valid_wire_name(name: &str, max: usize) -> bool {
    (1..=max).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// A client-side tool offered to the model with strict input validation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDef {
    /// Provider wire name, checked by [`valid_tool_name`].
    pub name: String,
    /// What the tool does, as shown to the model.
    pub description: String,
    /// The JSON Schema of tool arguments.
    pub input_schema: Value,
    /// Restricted classes the tool's results may carry, checked before any model request.
    pub data_classes: Vec<DataClass>,
}

impl ToolDef {
    /// Checks the provider's tool-name grammar without parsing its input schema.
    ///
    /// # Errors
    /// [`AiError::InvalidRequest`] for a name outside the wire grammar.
    pub fn validate(&self) -> Result<(), AiError> {
        if valid_tool_name(&self.name) {
            Ok(())
        } else {
            Err(AiError::InvalidRequest)
        }
    }
}

/// A tool result, including the restricted classes of its actual content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutcome {
    /// The tool-result text; a disallowed class prevents it from reaching the provider.
    pub content: String,
    /// Whether the model should see this as an unsuccessful tool execution.
    pub is_error: bool,
    /// Restricted classes present in this result, checked before appending it to history.
    pub data_classes: Vec<DataClass>,
}

/// A refusal from [`Toolbelt::admit`]: the run must not send another provider request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Halt {
    /// Why the toolbelt refused, kept in the stop for the caller to show or log.
    pub reason: String,
}

/// Client-side tools executed in-process under the run's principal.
/// Implementations perform their own authorization; the loop also enforces route classes.
#[wrapt_core::contract(in_process = "the caller hands its own tools over")]
#[async_trait]
pub trait Toolbelt: Send + Sync {
    /// A deterministic list of offered tools. Every name and declared class is checked first.
    fn tools(&self) -> Vec<ToolDef>;

    /// Executes one tool as the caller. Failures are represented by `is_error` in the outcome.
    async fn call(&self, cx: &Ctx, name: &str, input: Value) -> ToolOutcome;

    /// Asked before every provider request of the run, with the restricted classes seen so far.
    /// A refusal ends the run with [`AgentStop::Halted`] and nothing more is sent.
    /// The default admits every request.
    ///
    /// # Errors
    /// A [`Halt`] when the next request must not be sent.
    async fn admit(&self, seen: &[DataClass]) -> Result<(), Halt> {
        let _ = seen;
        Ok(())
    }
}

/// Hard limits for a run. Reaching a limit ends it without an extra summary call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopLimits {
    /// Maximum Messages turns in this invocation.
    pub max_turns: u32,
    /// Maximum client-side tool executions in this invocation.
    pub max_tool_calls: u32,
    /// Maximum elapsed time for the invocation.
    pub wall_clock: Duration,
}

/// A follow-up question on a resumed run, rendered by the route prompt's `follow_up` block.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FollowUp {
    /// Variables for the prompt's `follow_up` block; exactly the declared set.
    pub variables: Map<String, Value>,
}

/// The call fields plus an optional append-only transcript to resume unchanged.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentInput {
    /// Variables for a new run's prompt.
    pub variables: Map<String, Value>,
    /// The run's declared classes; on resume these must cover the saved `classes_seen`.
    pub classes: Vec<DataClass>,
    /// Source references retained in the result's provenance.
    pub input_refs: Vec<String>,
    /// The entity the run is about.
    pub subject_ref: Option<String>,
    /// The responsible loop or workflow run.
    pub run_ref: Option<String>,
    /// The responsible thread.
    pub thread_ref: Option<String>,
    /// Stored provider messages, including raw assistant blocks and signatures.
    pub resume: Option<Vec<Value>>,
    /// A follow-up appended to the resumed history as a new user message.
    /// It needs `resume` and a route prompt with a `follow_up` block.
    #[serde(default)]
    pub follow_up: Option<FollowUp>,
}

impl From<CallInput> for AgentInput {
    fn from(input: CallInput) -> Self {
        Self {
            variables: input.variables,
            classes: input.classes,
            input_refs: input.input_refs,
            subject_ref: input.subject_ref,
            run_ref: input.run_ref,
            thread_ref: input.thread_ref,
            resume: None,
            follow_up: None,
        }
    }
}

impl AgentInput {
    /// Copies the call fields without changing or interpreting the resume transcript.
    #[must_use]
    pub fn call_input(&self) -> CallInput {
        CallInput {
            variables: self.variables.clone(),
            classes: self.classes.clone(),
            input_refs: self.input_refs.clone(),
            subject_ref: self.subject_ref.clone(),
            run_ref: self.run_ref.clone(),
            thread_ref: self.thread_ref.clone(),
        }
    }
}

/// Why an agent run stopped; only pre-flight failures are returned as a top-level error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", content = "details", rename_all = "snake_case")]
pub enum AgentStop {
    /// A final answer completed the run.
    Completed,
    /// The Messages turn limit was reached.
    TurnLimit,
    /// The client-side tool-call limit was reached.
    ToolCallLimit,
    /// The elapsed-time limit was reached.
    WallClock,
    /// A turn was refused; partial output was discarded.
    Refused {
        /// Optional provider refusal category.
        category: Option<String>,
    },
    /// A turn was truncated.
    Truncated {
        /// Whether the context window, rather than the output limit, was exhausted.
        context_window: bool,
    },
    /// A tool result had a disallowed class and was never sent to the provider.
    ClassNotAllowed {
        /// The first disallowed class.
        class: DataClass,
    },
    /// The toolbelt's admission hook refused the next provider request; nothing more was sent.
    Halted {
        /// The refusal reason from [`Halt`].
        reason: String,
    },
    /// A failure after the first request; the saved transcript supports snoozing and resuming.
    Interrupted(AiError),
}

/// A completed or interrupted run with enough history and attribution to store and resume it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentOutcome {
    /// Completion, a limit, a refusal, truncation, a class violation or an interruption.
    pub stop: AgentStop,
    /// The final answer, when one was produced.
    pub final_value: Option<Value>,
    /// Append-only provider messages; disallowed tool content is never included.
    pub transcript: Vec<Value>,
    /// Number of Messages turns made by this invocation.
    pub turns: u32,
    /// Number of tools executed by this invocation.
    pub tool_calls: u32,
    /// Aggregate token and server-tool counts.
    pub usage: Usage,
    /// Call records for each turn, in order.
    pub call_ids: Vec<AiCallId>,
    /// The restricted classes present in the stored transcript; retain these when resuming.
    pub classes_seen: Vec<DataClass>,
    /// Provenance of the last turn, absent when no turn was made.
    pub provenance: Option<Provenance>,
}
