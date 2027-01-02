//! What a plugin that is its own program adds to the review queue, the Inbox and the comments: the
//! kinds of proposal it applies, the types of item it raises and the checks of their conditions,
//! and who may comment on its records.
//!
//! The queue trusts a handler of the server with more than its own records: a creation gives the
//! proposal the rights of the record it names, and the project a handler names is taken as one the
//! caller may use. A program could name anything there, so both are checked here.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde_json::Value;
use wrapt_core::id::UserId;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::refs::Prefix;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_plugin_link::wire::{Describe, InboxType, PLUGIN, ReviewKind};
use wrapt_plugin_link::{Call, Caller};
use wrapt_plugin_sdk::manifest::Manifest;
use wrapt_shell_api::wire::{ConditionAnswer, ReviewAnswer, ReviewCall, ReviewStep};
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, ApplyHandler, Attempt, Channel, CommentPolicy, ConditionCheck,
    ConditionItem, DiffDoc, InboxTypeSpec, Lifecycle, Operation, ProposalClass, ProposalId,
    ProposalView, RemoteCommentPolicy, RevertCall, Reverted, SentApplyCall, SentRevertCall,
    SettleError, Settled, ShellError, Target, Validated,
};

use super::calls::{CallError, lasting};
use super::data::{Asks, POLICY};
use super::{Offer, Programs, WeakPrograms};

/// How long one question of a job may take. The job has a turn for the next minute, and other
/// plugins wait behind this one.
const QUESTION: Duration = Duration::from_secs(5);
/// How soon an undecided proposal may end, and how long it may stay.
const EXPIRY: std::ops::RangeInclusive<u64> = 60 * 60..=365 * 24 * 60 * 60;
/// The most items of one type that a person can get in an hour.
const MOST_ITEMS: u32 = 100;
/// The most people a plugin has told of one comment.
const MOST_TOLD: usize = 50;
/// The longest key that groups items.
const GROUP_KEY: usize = 200;

/// What an installed plugin adds to the shell.
pub struct ShellParts {
    /// The plugin's module, the first part of all the names below.
    pub module: &'static str,
    /// The types of Inbox item.
    pub inbox_types: Vec<InboxTypeSpec>,
    /// One check for each type with a condition.
    pub conditions: Vec<(&'static str, Arc<dyn ConditionCheck>)>,
    /// One handler for each kind of proposal.
    pub handlers: Vec<Arc<dyn ApplyHandler>>,
    /// Who may comment on records with these prefixes.
    pub comments: Vec<(Prefix, Arc<dyn CommentPolicy>)>,
}

impl std::fmt::Debug for ShellParts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellParts")
            .field("module", &self.module)
            .finish_non_exhaustive()
    }
}

impl ShellParts {
    /// The parts of `offer`, which ask its program.
    ///
    /// # Errors
    /// What this server does not know in them. The check of a new version found them usable, so
    /// only a server older than that one says so.
    pub fn of(programs: &Programs, offer: &Offer) -> Result<Self, String> {
        let module = lasting(&offer.manifest.namespace());
        let types: Vec<InboxTypeSpec> = offer
            .describe
            .inbox_types
            .iter()
            .map(spec_of)
            .collect::<Result<_, _>>()?;
        let program = Program {
            programs: programs.downgrade(),
            plugin: offer.id.clone(),
        };
        let conditions = types.iter().filter(|t| t.lifecycle == Lifecycle::Condition);
        let kinds = offer.describe.review_kinds.iter();
        let commented = offer.describe.comments.iter();
        Ok(Self {
            module,
            comments: commented
                .map(|prefix| {
                    let rule = Arc::new(Comments::of(programs, program.clone()));
                    let prefix = Prefix::try_new(prefix).map_err(|e| e.to_string())?;
                    Ok((prefix, rule as Arc<dyn CommentPolicy>))
                })
                .collect::<Result<_, String>>()?,
            conditions: conditions
                .map(|t| {
                    let check = Arc::new(Condition(program.clone()));
                    (t.id, check as Arc<dyn ConditionCheck>)
                })
                .collect(),
            handlers: kinds
                .map(|k| {
                    let (class, expires_after) = kind_of(k)?;
                    Ok(Arc::new(Review {
                        program: program.clone(),
                        module,
                        kind: lasting(&k.kind),
                        class,
                        expires_after,
                        editable: k.editable,
                    }) as Arc<dyn ApplyHandler>)
                })
                .collect::<Result<_, String>>()?,
            inbox_types: types,
        })
    }
}

/// What is wrong with the kinds of proposal and the types of Inbox item, in plain words.
pub(super) fn problems(manifest: &Manifest, d: &Describe) -> Vec<String> {
    let own = format!("{}.", manifest.namespace());
    let mut found = Vec::new();
    let mut seen = BTreeSet::new();
    for kind in &d.review_kinds {
        if !manifest.permissions.review_handlers.contains(&kind.kind) {
            found.push(format!(
                "the kind of proposal {} is not approved",
                kind.kind
            ));
        }
        if let Err(problem) = kind_of(kind) {
            found.push(problem);
        }
        if !seen.insert(&kind.kind) {
            found.push(format!("the kind of proposal {} is there twice", kind.kind));
        }
    }
    let scopes = &manifest.permissions.scopes;
    if !d.inbox_types.is_empty() && !scopes.iter().any(|s| s == "inbox:write") {
        found.push("its Inbox items need the scope inbox:write".to_owned());
    }
    let mut seen = BTreeSet::new();
    for item in &d.inbox_types {
        if !item.id.strip_prefix(&own).is_some_and(is_name) {
            found.push(format!(
                "the type of Inbox item {} is not a name that starts with {own}",
                item.id
            ));
        }
        if let Err(problem) = spec_of(item) {
            found.push(problem);
        }
        if !seen.insert(&item.id) {
            found.push(format!("the type of Inbox item {} is there twice", item.id));
        }
    }
    found
}

fn is_name(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_lowercase())
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn kind_of(kind: &ReviewKind) -> Result<(ProposalClass, Option<Duration>), String> {
    let class = kind.class.parse();
    let class = class.map_err(|e| format!("the kind of proposal {}: {e}", kind.kind))?;
    if kind
        .expires_after_seconds
        .is_some_and(|s| !EXPIRY.contains(&s))
    {
        return Err(format!(
            "the kind of proposal {} must end after an hour at the earliest and a year at the latest",
            kind.kind
        ));
    }
    Ok((class, kind.expires_after_seconds.map(Duration::from_secs)))
}

fn spec_of(item: &InboxType) -> Result<InboxTypeSpec, String> {
    let wrong = |e: &dyn std::fmt::Display| format!("the type of Inbox item {}: {e}", item.id);
    let names = item.channels.iter().map(|c| c.parse());
    let channels: Vec<Channel> = names.collect::<Result<_, _>>().map_err(|e| wrong(&e))?;
    if item.group_key.as_ref().is_some_and(|k| k.len() > GROUP_KEY) {
        return Err(wrong(&"the text that groups its items is too long"));
    }
    if !(1..=MOST_ITEMS).contains(&item.rate_limit_per_hour) {
        return Err(wrong(&format!(
            "a person gets between 1 and {MOST_ITEMS} of them in an hour"
        )));
    }
    Ok(InboxTypeSpec {
        id: lasting(&item.id),
        class: item.class.parse().map_err(|e| wrong(&e))?,
        severity: item.severity.parse().map_err(|e| wrong(&e))?,
        lifecycle: item.lifecycle.parse().map_err(|e| wrong(&e))?,
        group_key: item.group_key.as_deref().map(lasting),
        default_channels: lasting_channels(channels),
        // The program reads the events itself and ends its items.
        resolve_on: &[],
        rate_limit_per_hour: item.rate_limit_per_hour,
        done_allowed: item.done_allowed,
    })
}

/// The list as a value that lives as long as the server; each is kept once.
fn lasting_channels(channels: Vec<Channel>) -> &'static [Channel] {
    static KEPT: Mutex<Vec<&'static [Channel]>> = Mutex::new(Vec::new());
    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(known) = kept.iter().find(|k| ***k == channels[..]) {
        return known;
    }
    let new: &'static [Channel] = channels.leak();
    kept.push(new);
    new
}

/// The program of one plugin. The programs tell the shell what they offer, so the shell must not
/// keep them alive.
#[derive(Clone)]
struct Program {
    programs: WeakPrograms,
    plugin: String,
}

impl Program {
    fn programs(&self) -> Result<Programs, CallError> {
        self.programs.upgrade().ok_or(CallError::NotRunning)
    }

    /// Asks once, and only a program that runs now.
    async fn question<T: DeserializeOwned>(
        &self,
        cx: &Ctx,
        path: &str,
        input: &impl serde::Serialize,
    ) -> Result<T, CallError> {
        let path = format!("{PLUGIN}/{path}");
        let call = Call::post(&path, input).timeout(QUESTION);
        let answer = self.programs()?.question(&self.plugin, cx, call).await?;
        Ok(answer.json()?)
    }
}

/// Asks a snoozed item's plugin whether its condition still holds.
struct Condition(Program);

#[async_trait]
impl ConditionCheck for Condition {
    async fn still_true(&self, cx: &Ctx, item: &ConditionItem) -> bool {
        self.holds(cx, item).await.unwrap_or(true)
    }

    async fn holds(&self, cx: &Ctx, item: &ConditionItem) -> Option<bool> {
        let asked = self.0.question(cx, "inbox/check", item).await;
        match asked {
            Ok(ConditionAnswer { holds }) => holds,
            Err(error) => {
                tracing::warn!(plugin = self.0.plugin, %error, "a condition cannot be checked now");
                None
            }
        }
    }
}

/// Who may comment on a record of the plugin, after Wrapt's own check of it. Without an answer
/// nobody can: the person tries again when the plugin is back.
struct Comments {
    asks: RemoteCommentPolicy,
    program: Program,
}

impl Comments {
    fn of(programs: &Programs, program: Program) -> Self {
        let asks = Asks::new(programs.downgrade(), program.plugin.clone(), POLICY);
        Self {
            asks: RemoteCommentPolicy::new(Arc::new(asks)),
            program,
        }
    }

    /// The plugin's own words stay in its log.
    fn in_our_words(&self, error: &ShellError) -> ShellError {
        if let Ok(programs) = self.program.programs() {
            let about = "nobody can comment on its records now";
            programs.keep_words(&self.program.plugin, about, &error.to_string());
        }
        ShellError::Unavailable("the plugin that has this record".to_owned())
    }
}

#[async_trait]
impl CommentPolicy for Comments {
    async fn may_comment(&self, cx: &Ctx, subject: &Target) -> Result<bool, ShellError> {
        let may = self.asks.may_comment(cx, subject).await;
        may.map_err(|e| self.in_our_words(&e))
    }

    async fn recipients_of_new_comment(
        &self,
        cx: &Ctx,
        subject: &Target,
    ) -> Result<Vec<UserId>, ShellError> {
        let told = self.asks.recipients_of_new_comment(cx, subject).await;
        let mut told = told.map_err(|e| self.in_our_words(&e))?;
        told.truncate(MOST_TOLD);
        Ok(told)
    }
}

/// Instead of what a plugin says when it does not know what became of a change: its words may name
/// people, and the server's log can leave the server. They go into the plugin's own log.
const UNSURE: &str = "the plugin does not know what became of it";

/// The handler of one kind of proposal.
struct Review {
    program: Program,
    module: &'static str,
    kind: &'static str,
    class: ProposalClass,
    expires_after: Option<Duration>,
    editable: bool,
}

impl Review {
    fn call(&self, step: ReviewStep) -> ReviewCall {
        let kind = self.kind.to_owned();
        ReviewCall { kind, step }
    }

    /// A step that changes nothing. Without an answer nothing happened.
    async fn read<T: DeserializeOwned>(&self, cx: &Ctx, step: ReviewStep) -> Result<T, ApplyError> {
        match self.ask(cx, step, None).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => Err(self.said_to(cx, error).await),
            Err(_) => Err(ApplyError::Refused {
                code: ErrorCode::ServiceUnavailable,
                message: "The plugin is not running. Try again in a moment.".to_owned(),
            }),
        }
    }

    /// What is wrong, for the caller: a person at the screen reads the plugin's own words, and
    /// every other caller those of a plugin of ours only ([`Programs::in_our_words`]).
    async fn said_to(&self, cx: &Ctx, mut error: ApplyError) -> ApplyError {
        let (code, message) = match &mut error {
            ApplyError::Refused { code, message } => (*code, message),
            ApplyError::Declined { message, .. } => (ErrorCode::Conflict, message),
            _ => return error,
        };
        let who = cx.principal();
        if who.kind == PrincipalKind::Session && who.agent.is_none() {
            return error;
        }
        let plugin = &self.program.plugin;
        match self.program.programs() {
            Ok(programs) if programs.ours().await.contains(plugin) => {}
            Ok(programs) => *message = programs.in_our_words(plugin, code, message),
            Err(away) => *message = away.to_string(),
        }
        error
    }

    /// A step that changes something. Without an answer nobody knows whether it did: the queue
    /// asks with `settle` and tries again if it did not.
    async fn write<T: DeserializeOwned>(
        &self,
        cx: &Ctx,
        step: ReviewStep,
        key: &str,
    ) -> Result<T, ApplyError> {
        self.ask(cx, step, Some(key))
            .await
            .unwrap_or_else(|e| Err(ApplyError::Unknown(e.to_string())))
    }

    async fn ask<T: DeserializeOwned>(
        &self,
        cx: &Ctx,
        step: ReviewStep,
        key: Option<&str>,
    ) -> Result<Result<T, ApplyError>, CallError> {
        let plugin = &self.program.plugin;
        let path = format!("{PLUGIN}/{}", step.path());
        let mut call = Call::post(&path, &self.call(step));
        call.idempotency = key;
        let asked = async {
            let programs = self.program.programs()?;
            let caller = Caller::of(cx);
            let (answer, _) = programs.ask(plugin, Some(&caller), &call).await?;
            // An uncertain result comes with a 503, so the program does not keep it for a repeat.
            let result: ReviewAnswer<T, ApplyError> =
                wrapt_core::wire::from_slice(&answer.body).or_else(|_| answer.json())?;
            Ok(Result::from(result).map_err(|error| match error {
                ApplyError::Unknown(said) => {
                    programs.keep_words(plugin, "nobody knows what became of a proposal", &said);
                    ApplyError::Unknown(UNSURE.to_owned())
                }
                error => error,
            }))
        };
        asked.await.inspect_err(|error| {
            let kind = self.kind;
            tracing::warn!(plugin, kind, %error, "the plugin gave no answer about a proposal");
        })
    }

    /// Whether the record a proposal has made is one of the plugin's. The proposal takes over who
    /// may see that record, and names it to everybody who sees the proposal.
    async fn is_own(&self, applied: &Applied) -> Result<bool, String> {
        let (id, reference) = match (applied.created_id, &applied.created_ref) {
            (None, None) => return Ok(self.class != ProposalClass::EntityCreate),
            (Some(id), Some(reference)) => (id, reference),
            _ => return Ok(false),
        };
        let programs = self.program.programs().map_err(|e| e.to_string())?;
        let shared = &programs.0.deps.shared;
        // The id and the reference must be those of one record: the rights are taken by the id,
        // and people see the reference.
        let found = shared.own_records(self.module, &[id]).await?;
        let own = found.iter().any(|record| record.reference == *reference);
        if !own {
            let (plugin, about) = (&self.program.plugin, "a proposal made a foreign record");
            programs.keep_words(plugin, about, &reference.to_string());
            tracing::error!(
                plugin,
                kind = self.kind,
                "the plugin says that a proposal made a record that is not its own"
            );
        }
        Ok(own)
    }
}

/// Names one attempt, so that a repeat of the call finds the first one.
fn key_of(proposal: ProposalId, operation: Operation, attempt: Attempt) -> String {
    format!("review:{proposal}:{operation}:{}", attempt.0)
}

#[async_trait]
impl ApplyHandler for Review {
    fn kind(&self) -> &'static str {
        self.kind
    }

    fn class(&self) -> ProposalClass {
        self.class
    }

    fn expires_after(&self) -> Option<Duration> {
        self.expires_after
    }

    fn editable(&self) -> bool {
        self.editable
    }

    async fn validate_approval(&self, cx: &Ctx, p: &ProposalView) -> Result<(), ApplyError> {
        self.read(cx, ReviewStep::ValidateApproval(p.clone())).await
    }

    async fn destination_project(
        &self,
        cx: &Ctx,
        p: &ProposalView,
    ) -> Result<Option<uuid::Uuid>, ApplyError> {
        let project: Option<uuid::Uuid> = self
            .read(cx, ReviewStep::DestinationProject(p.clone()))
            .await?;
        // The same words as for a project that does not exist.
        if project.is_some_and(|id| !cx.principal().projects.contains(id)) {
            return Err(ApplyError::Refused {
                code: ErrorCode::NotFound,
                message: "There is no such project.".to_owned(),
            });
        }
        Ok(project)
    }

    async fn validate(
        &self,
        cx: &Ctx,
        p: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        let step = ReviewStep::Validate {
            proposal: p.clone(),
            edits: edits.cloned(),
        };
        self.read(cx, step).await
    }

    async fn apply(&self, cx: &Ctx, call: &ApplyCall<'_>) -> Result<Applied, ApplyError> {
        let key = key_of(call.view.id, Operation::Apply, call.attempt);
        let step = ReviewStep::Apply(SentApplyCall {
            view: call.view.clone(),
            edits: call.edits.cloned(),
            attempt: call.attempt,
        });
        let applied: Applied = self.write(cx, step, &key).await?;
        // What it did stays unknown for now; `settle` says the same and ends the proposal.
        match self.is_own(&applied).await {
            Ok(true) => Ok(applied),
            Ok(false) => Err(ApplyError::Unknown(
                "the plugin named a record that is not its own".to_owned(),
            )),
            Err(error) => Err(ApplyError::Unknown(error)),
        }
    }

    async fn revert(&self, cx: &Ctx, call: &RevertCall<'_>) -> Result<Reverted, ApplyError> {
        let key = key_of(call.view.id, Operation::Revert, call.attempt);
        let step = ReviewStep::Revert(SentRevertCall {
            view: call.view.clone(),
            applied: call.applied.clone(),
            attempt: call.attempt,
        });
        self.write(cx, step, &key).await
    }

    /// Asked while the proposal's row is locked, so it waits for no program that is starting: the
    /// queue asks again in a minute.
    async fn settle(
        &self,
        proposal: ProposalId,
        operation: Operation,
        through: Attempt,
    ) -> Result<Settled, SettleError> {
        let away = |e: CallError| SettleError(e.to_string());
        let programs = self.program.programs().map_err(away)?;
        let cx = Ctx::system("review.settle", programs.0.deps.clock.clone());
        let step = ReviewStep::Settle {
            proposal,
            operation,
            through,
        };
        let (path, input) = (step.path(), self.call(step));
        let asked = self.program.question(&cx, path, &input).await;
        let answer: ReviewAnswer<Settled, SettleError> = asked.map_err(away)?;
        let settled = Result::from(answer).map_err(|SettleError(said)| {
            let about = "nobody knows what became of a proposal";
            programs.keep_words(&self.program.plugin, about, &said);
            SettleError(UNSURE.to_owned())
        })?;
        match settled {
            Settled::Applied(applied) => match self.is_own(&applied).await {
                Ok(true) => Ok(Settled::Applied(applied)),
                // Nobody can say what was made, and asking again does not help.
                Ok(false) => Ok(Settled::Uncertain),
                Err(error) => Err(SettleError(error)),
            },
            other => Ok(other),
        }
    }

    async fn render_diff(&self, cx: &Ctx, p: &ProposalView) -> Result<DiffDoc, ApplyError> {
        self.read(cx, ReviewStep::RenderDiff(p.clone())).await
    }
}
