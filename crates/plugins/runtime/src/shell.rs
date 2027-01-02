//! The plugin's part of the review queue, the Inbox and the comments: what it registers, and what
//! Wrapt asks it.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::post;
use http::StatusCode;
use serde::Serialize;
use wrapt_plugin_link::wire::{InboxType, ReviewKind};
use wrapt_plugin_link::{CallerOf, IdempotencyKey};
use wrapt_shell_api::wire::{ConditionAnswer, ReviewAnswer, ReviewCall, ReviewStep};
use wrapt_shell_api::{
    ApplyError, ApplyHandler, CommentPolicy, ConditionCheck, ConditionItem, InboxTypeSpec,
    Lifecycle, serve_comment_policy,
};

use crate::builder::{Host, PluginBuilder};
use crate::contracts::answer_of;
use crate::data::nothing;
use crate::gate::Work;
use crate::replies::Fingerprint;
use crate::serve::{Plugin, Refused, Served, context, input, once, system, unavailable};

/// What answers for the review queue and the Inbox.
#[derive(Default)]
pub(crate) struct Shell {
    handlers: BTreeMap<&'static str, Arc<dyn ApplyHandler>>,
    conditions: BTreeMap<&'static str, Arc<dyn ConditionCheck>>,
    comments: Option<Arc<dyn CommentPolicy>>,
    /// The prefixes of records where the plugin has a say in who may comment.
    pub(crate) commented: Vec<String>,
    pub(crate) review_kinds: Vec<ReviewKind>,
    pub(crate) inbox_types: Vec<InboxType>,
}

impl Shell {
    /// Takes the registrations out of `plugin`.
    pub(crate) fn of(plugin: &mut PluginBuilder, host: &Host) -> Result<Self, String> {
        let mut shell = Self::default();
        for handler in plugin.apply_handlers.drain(..).flat_map(|f| f(host)) {
            shell.review_kinds.push(described_kind(&*handler));
            shell.handlers.insert(handler.kind(), handler);
        }
        if let Some((prefixes, policy)) = plugin.comments.take() {
            shell.commented = prefixes.iter().map(|p| (*p).to_owned()).collect();
            shell.comments = Some(policy(host));
        }
        shell.conditions = plugin.conditions.drain(..).flat_map(|f| f(host)).collect();
        for spec in &plugin.inbox_types {
            let checked = shell.conditions.contains_key(spec.id);
            if checked != (spec.lifecycle == Lifecycle::Condition) {
                return Err(format!(
                    "the type of Inbox item {} needs a check exactly when it has a condition",
                    spec.id
                ));
            }
            shell.inbox_types.push(described_type(spec));
        }
        let types = &plugin.inbox_types;
        match shell
            .conditions
            .keys()
            .find(|id| types.iter().all(|t| t.id != **id))
        {
            Some(id) => Err(format!(
                "there is a check for {id}, which is not an Inbox type"
            )),
            None => Ok(shell),
        }
    }
}

fn described_kind(handler: &dyn ApplyHandler) -> ReviewKind {
    ReviewKind {
        kind: handler.kind().to_owned(),
        class: handler.class().as_str().to_owned(),
        expires_after_seconds: handler.expires_after().map(|t| t.as_secs()),
        editable: handler.editable(),
    }
}

fn described_type(spec: &InboxTypeSpec) -> InboxType {
    InboxType {
        id: spec.id.to_owned(),
        class: spec.class.as_str().to_owned(),
        severity: spec.severity.as_str().to_owned(),
        lifecycle: spec.lifecycle.as_str().to_owned(),
        group_key: spec.group_key.map(str::to_owned),
        channels: spec
            .default_channels
            .iter()
            .map(|c| c.as_str().to_owned())
            .collect(),
        rate_limit_per_hour: spec.rate_limit_per_hour,
        done_allowed: spec.done_allowed,
    }
}

/// The paths of the review queue and the Inbox below the contract's base path.
pub(crate) fn router() -> Router<Arc<Served>> {
    let mut router = Router::new()
        .route("/inbox/check", post(check))
        .route("/comments-policy/{method}", post(comments));
    for step in [
        "validate",
        "validate-approval",
        "destination-project",
        "apply",
        "revert",
        "settle",
        "render-diff",
    ] {
        router = router.route(&format!("/review/{step}"), post(review));
    }
    router
}

/// The caller is the person who comments, after Wrapt's own check of the record.
async fn comments(
    State(plugin): Plugin,
    Path(method): Path<String>,
    who: CallerOf,
    body: Bytes,
) -> Result<Response, Refused> {
    let cx = context(&who, &plugin.host.clock)?;
    let _known = plugin.host.core.hold(&who);
    let policy = plugin.shell.comments.clone();
    let policy = policy.ok_or_else(|| nothing("rule for comments"))?;
    let _busy = match plugin.gate.enter(Work::Read) {
        Ok(busy) => busy,
        Err(mode) => return Ok(unavailable(mode)),
    };
    let said = serve_comment_policy(&*policy, &cx, &method, &body).await;
    Ok(answer_of(said))
}

async fn review(
    State(plugin): Plugin,
    who: CallerOf,
    IdempotencyKey(key): IdempotencyKey,
    body: Bytes,
) -> Result<Response, Refused> {
    let call: ReviewCall = input(&body)?;
    // What an attempt did is Wrapt's own question: it holds for nobody's rights.
    let cx = match &call.step {
        ReviewStep::Settle { .. } => system(&who, &plugin.host.clock)?,
        _ => context(&who, &plugin.host.clock)?,
    };
    let known = plugin.host.core.hold(&who);
    let Some(handler) = plugin.shell.handlers.get(call.kind.as_str()).cloned() else {
        return Err(Refused(
            StatusCode::NOT_FOUND,
            "not_found",
            "There is no such kind of proposal.".to_owned(),
        ));
    };
    let work = if call.step.writes() {
        Work::Write
    } else {
        Work::Read
    };
    let busy = match plugin.gate.enter(work) {
        Ok(busy) => busy,
        Err(mode) => return Ok(unavailable(mode)),
    };
    let run = {
        let cx = cx.clone();
        async move {
            let _until_done = (known, busy);
            let h = handler;
            match call.step {
                ReviewStep::ValidateApproval(p) => answer(h.validate_approval(&cx, &p).await),
                ReviewStep::DestinationProject(p) => answer(h.destination_project(&cx, &p).await),
                ReviewStep::Validate { proposal, edits } => {
                    answer(h.validate(&cx, &proposal, edits.as_ref()).await)
                }
                ReviewStep::Apply(sent) => answer(h.apply(&cx, &sent.call()).await),
                ReviewStep::Revert(sent) => answer(h.revert(&cx, &sent.call()).await),
                ReviewStep::Settle {
                    proposal,
                    operation,
                    through,
                } => {
                    let settled = h.settle(proposal, operation, through).await;
                    Json(ReviewAnswer::from(settled)).into_response()
                }
                ReviewStep::RenderDiff(p) => answer(h.render_diff(&cx, &p).await),
            }
        }
    };
    let call = Fingerprint::of(&[b"review", &body]);
    Ok(once(&plugin, cx, key, call, run).await)
}

/// An uncertain result is not kept for a repeat of the call: the next attempt looks again.
fn answer<T: Serialize>(result: Result<T, ApplyError>) -> Response {
    let status = match &result {
        Err(error) if !error.is_certain() => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::OK,
    };
    (status, Json(ReviewAnswer::from(result))).into_response()
}

/// Whether the condition of a snoozed item still holds. The caller is the person whose item it is.
async fn check(State(plugin): Plugin, who: CallerOf, body: Bytes) -> Result<Response, Refused> {
    let cx = context(&who, &plugin.host.clock)?;
    let _known = plugin.host.core.hold(&who);
    let item: ConditionItem = input(&body)?;
    let Some(check) = plugin.shell.conditions.get(item.type_id.as_str()) else {
        return Err(Refused(
            StatusCode::NOT_FOUND,
            "not_found",
            "There is no such type of Inbox item.".to_owned(),
        ));
    };
    let _busy = match plugin.gate.enter(Work::Read) {
        Ok(busy) => busy,
        Err(mode) => return Ok(unavailable(mode)),
    };
    let holds = check.holds(&cx, &item).await;
    Ok(Json(ConditionAnswer { holds }).into_response())
}
