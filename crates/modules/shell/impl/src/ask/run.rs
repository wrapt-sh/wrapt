//! The turn task (ADR-0129 decision 5, "Running" and "How a run ends"): runs one turn in the
//! serving process under the turn's grant, records the steps, the answer, the citations, the
//! transcript, the classes seen, the sources and the provenance, and revokes the grant at the end.
//! Every write is fenced by the generation the turn was admitted with.

use std::collections::BTreeSet;
use std::time::Instant;

use serde_json::{Map, Value, json};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_ai_api::{AgentInput, AgentOutcome, AgentStop, AiError, FollowUp};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::DataClass;
use wrapt_core::time::Timestamp;

use super::grant::{self, Lost};
use super::metrics::AskMetrics;
use super::route::{ASK_ROUTE, ask_loop_limits};
use super::store::{
    ACCESS_CHANGED, ANSWERED, ASK_FAILED, ASK_LIMIT, CANCELED, FAILED, Finish, Record,
};
use super::toolbelt::{AskToolbelt, BeltInit, HaltReason, TurnKey};
use super::{AskDeps, notice, sources, store};

/// An admitted turn, with everything the task needs.
pub(crate) struct Admitted {
    pub ask: Uuid,
    pub seq: i64,
    pub generation: i64,
    pub user: UserId,
    pub project: String,
    pub grant: GrantId,
    pub classes: Vec<DataClass>,
    pub question: String,
    pub context: Vec<String>,
    /// The ask's stored transcript (a follow-up resumes it).
    pub transcript: Option<Vec<Value>>,
    /// The classes the stored transcript has seen.
    pub seen: Vec<DataClass>,
    /// The ask's stored sources, context refs included.
    pub sources: Vec<String>,
    pub started_at: Timestamp,
}

/// How a turn ended.
struct Ending {
    state: &'static str,
    error: Option<&'static str>,
    answer: Option<String>,
    /// Store the transcript, classes and sources of the outcome.
    record: bool,
}

impl Ending {
    const fn failed(error: &'static str, record: bool) -> Self {
        Self {
            state: FAILED,
            error: Some(error),
            answer: None,
            record,
        }
    }
}

fn context_line(context: &[String]) -> String {
    if context.is_empty() {
        "none".to_owned()
    } else {
        context
            .iter()
            .map(|r| format!("[[{r}]]"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn input(turn: &Admitted) -> AgentInput {
    let mut vars = Map::new();
    vars.insert("question".to_owned(), Value::String(turn.question.clone()));
    vars.insert(
        "context".to_owned(),
        Value::String(context_line(&turn.context)),
    );
    let (variables, follow_up) = if turn.transcript.is_some() {
        (Map::new(), Some(FollowUp { variables: vars }))
    } else {
        vars.insert("project".to_owned(), Value::String(turn.project.clone()));
        (vars, None)
    };
    AgentInput {
        variables,
        classes: turn.classes.clone(),
        input_refs: turn.context.clone(),
        subject_ref: None,
        run_ref: Some(format!("ask:{}", turn.ask)),
        thread_ref: None,
        resume: turn.transcript.clone(),
        follow_up,
    }
}

/// The ending of a loop that returned.
fn ending(outcome: &AgentOutcome, halt: Option<HaltReason>) -> Ending {
    if let Some(reason) = halt {
        return match reason {
            HaltReason::Canceled => Ending {
                state: CANCELED,
                error: None,
                answer: None,
                record: true,
            },
            HaltReason::AccessChanged => Ending::failed(ACCESS_CHANGED, false),
            HaltReason::Fenced => Ending {
                state: CANCELED,
                error: None,
                answer: None,
                record: false,
            },
            HaltReason::SourcesLimit => Ending::failed(ASK_LIMIT, true),
            HaltReason::Unavailable => Ending::failed(ASK_FAILED, true),
        };
    }
    match &outcome.stop {
        AgentStop::Completed => Ending {
            state: ANSWERED,
            error: None,
            answer: Some(match &outcome.final_value {
                Some(Value::String(text)) => text.trim().to_owned(),
                Some(other) if !other.is_null() => other.to_string(),
                _ => String::new(),
            }),
            record: true,
        },
        AgentStop::TurnLimit | AgentStop::ToolCallLimit | AgentStop::WallClock => {
            Ending::failed(ASK_LIMIT, true)
        }
        AgentStop::ClassNotAllowed { .. } => Ending::failed(ACCESS_CHANGED, false),
        // A halt the toolbelt did not record (it records every one): fail closed.
        AgentStop::Halted { .. } => Ending::failed(ACCESS_CHANGED, false),
        AgentStop::Refused { .. } | AgentStop::Truncated { .. } | AgentStop::Interrupted(_) => {
            Ending::failed(ASK_FAILED, true)
        }
    }
}

fn provenance(outcome: Option<&AgentOutcome>, at: Timestamp) -> Value {
    let prov = outcome.and_then(|o| o.provenance.as_ref());
    json!({
        "model": prov.map_or_else(|| ASK_ROUTE.model.id().to_owned(), |p| p.model.clone()),
        "prompt_id": prov.map_or(ASK_ROUTE.prompt.id, |p| p.prompt_id.as_str()),
        "prompt_version": prov.map_or(ASK_ROUTE.prompt.version, |p| p.prompt_version),
        "at": prov.map_or(at, |p| p.created_at).to_string(),
        "call_ids": outcome.map(|o| o.call_ids.iter().map(ToString::to_string).collect::<Vec<_>>()).unwrap_or_default(),
    })
}

/// Spawns the turn task of `turn` on this process.
pub(crate) fn spawn(deps: &AskDeps, turn: Admitted) {
    let (cancel, done) = deps.runtime.register(turn.ask);
    let deps = deps.clone();
    tokio::spawn(async move {
        let ask = turn.ask;
        run(&deps, turn, cancel).await;
        finish_task(&deps, ask, &done);
    });
}

fn finish_task(deps: &AskDeps, ask: Uuid, done: &watch::Sender<bool>) {
    let _ = done.send(true);
    deps.runtime.finished(ask);
}

async fn run(deps: &AskDeps, turn: Admitted, cancel: CancellationToken) {
    let started = Instant::now();
    let deadline = super::limits::plus(turn.started_at, deps.limits.wall_clock);
    let system = grant::system(deps, Some(deadline));
    let key = TurnKey {
        ask: turn.ask,
        seq: turn.seq,
        generation: turn.generation,
        user: turn.user,
    };
    let (outcome, halt, added) = match grant::agent_cx(deps, &system, turn.grant).await {
        Err(lost) => {
            let ending = match lost {
                Lost::Access => Ending::failed(ACCESS_CHANGED, false),
                Lost::Unavailable => Ending::failed(ASK_FAILED, false),
            };
            let state = settle(deps, &system, &turn, key, ending, None, BTreeSet::new()).await;
            close(deps, &turn, started, state).await;
            return;
        }
        Ok(agent) => {
            let belt = AskToolbelt::new(
                BeltInit {
                    deps: deps.clone(),
                    system: system.clone(),
                    turn: key,
                    grant: turn.grant,
                    classes: turn.classes.clone(),
                    seen: turn.seen.clone(),
                    sources: turn.sources.clone(),
                },
                &agent,
            )
            .await;
            let limits = ask_loop_limits(&deps.limits);
            let result = tokio::select! {
                r = deps.ai.agent_loop(&agent, &ASK_ROUTE, &belt, limits, input(&turn)) => Some(r),
                () = cancel.cancelled() => None,
            };
            (result, belt.halt_reason(), belt.new_sources())
        }
    };
    let ending = match &outcome {
        // The in-memory token: a cancel on this instance, or the shutdown (which has already
        // fenced the ask, so the write below matches nothing).
        None => Ending {
            state: CANCELED,
            error: None,
            answer: None,
            record: false,
        },
        Some(Ok(outcome)) => ending(outcome, halt),
        Some(Err(error)) => match error {
            AiError::ClassNotAllowed { .. } => Ending::failed(ACCESS_CHANGED, false),
            _ if halt == Some(HaltReason::Fenced) => Ending {
                state: CANCELED,
                error: None,
                answer: None,
                record: false,
            },
            _ => Ending::failed(ASK_FAILED, false),
        },
    };
    let outcome = match outcome {
        Some(Ok(outcome)) => Some(outcome),
        _ => None,
    };
    let state = settle(deps, &system, &turn, key, ending, outcome.as_ref(), added).await;
    close(deps, &turn, started, state).await;
}

/// Writes the end of the turn (fenced); returns the state written, `fenced` when nothing was.
async fn settle(
    deps: &AskDeps,
    system: &wrapt_core::Ctx,
    turn: &Admitted,
    key: TurnKey,
    ending: Ending,
    outcome: Option<&AgentOutcome>,
    added: BTreeSet<String>,
) -> &'static str {
    let mut all: BTreeSet<String> = turn.sources.iter().cloned().collect();
    all.extend(added);
    let (answer, cited) = match &ending.answer {
        Some(text) => {
            let (text, cited) = sources::cite(text, &all);
            (Some(text), cited)
        }
        None => (None, Vec::new()),
    };
    let record = match outcome {
        Some(outcome) if ending.record => Some((
            Value::Array(outcome.transcript.clone()),
            outcome
                .classes_seen
                .iter()
                .map(|c| c.as_str().to_owned())
                .collect::<Vec<_>>(),
            all.into_iter().collect::<Vec<_>>(),
        )),
        _ => None,
    };
    let at = system.now();
    let prov = provenance(outcome, at);
    let finish = Finish {
        ask: key.ask,
        seq: key.seq,
        generation: key.generation,
        state: ending.state,
        answer: answer.as_deref(),
        error_code: ending.error,
        provenance: Some(&prov),
        at,
        record: record
            .as_ref()
            .map(|(transcript, classes, sources)| Record {
                transcript,
                classes_seen: classes,
                sources,
                citations: &cited,
            }),
    };
    let written = match store::finish(&deps.shell.db, system, &finish).await {
        Ok(written) => written,
        Err(error) => {
            tracing::warn!(%error, "ask: the end of a turn could not be written");
            false
        }
    };
    if written { ending.state } else { "fenced" }
}

/// Revokes the turn's grant, tells the person's screens and records the metrics.
async fn close(deps: &AskDeps, turn: &Admitted, started: Instant, state: &str) {
    grant::revoke(deps, turn.grant, "ask turn ended").await;
    notice::ask_updated(deps, turn.user);
    AskMetrics::global().turn(state, started.elapsed());
}
