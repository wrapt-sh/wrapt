//! The D5 policy gate precedes writes; direct and gated routes share one request identity.
use super::{LateTools, write_args};
use crate::{
    apply::{field_type, patch_values},
    repo,
    service::{
        Failure, Service, is_agent,
        tool_links::LinkInput,
        tool_write::{DescriptionOp, ReplaceAll, ToolRequest, invalid_tool, tool_error},
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use wrapt_authz::{Action, WriteDecision, agent_write_policy};
use wrapt_core::{Ctx, ErrorCode, Version, principal::PolicyMode};
use wrapt_mcp_api::{Access, Outcome, ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};
use wrapt_shell_api::{GateOutcome, ProposalDraft};
use wrapt_tasks_api::{CreateTask, Mode, OriginChannel, Task, TaskPatch, TasksError};

#[derive(Clone, Copy)]
pub(super) enum Write {
    Create,
    Update,
    Description,
    Link,
}
impl Write {
    fn name(self) -> &'static str {
        match self {
            Self::Create => "tasks.create",
            Self::Update => "tasks.update",
            Self::Description => "tasks.edit_description",
            Self::Link => "tasks.link",
        }
    }
}
fn parse<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, ToolError> {
    serde_json::from_value(value).map_err(|_| invalid_tool("the task arguments are invalid"))
}
fn expected(args: &Value) -> Result<Version, ToolError> {
    args["expected_version"]
        .as_i64()
        .and_then(|n| Version::try_from(n).ok())
        .ok_or_else(|| {
            ToolError::new(
                ErrorCode::PreconditionRequired,
                "expected_version is required",
            )
        })
}
fn key(args: &Value) -> Result<&str, ToolError> {
    args["key"]
        .as_str()
        .ok_or_else(|| invalid_tool("key is required"))
}
fn output(task: &Task) -> Value {
    json!({"status":"applied","ref":task.key,"version":task.version,"description_rev":task.description_rev})
}
fn stored_output(value: Value) -> ToolOutput {
    let outcome = match value["status"].as_str() {
        Some("proposed") => Outcome::Proposed,
        Some("recorded") => Outcome::Recorded,
        _ => Outcome::Applied,
    };
    ToolOutput::with_outcome(value, outcome)
}
#[derive(Clone, Default, Deserialize)]
struct Edit {
    #[serde(default)]
    ops: Vec<DescriptionOp>,
    replace_all: Option<ReplaceAll>,
}
/// A `kind: pull_request` link request: the URL is checked before anything else happens.
#[derive(Clone)]
struct PrArgs {
    op: String,
    url: crate::github::url::PullRequestUrl,
    closing: Option<bool>,
}
fn pr_args(args: &Value) -> Result<Option<PrArgs>, ToolError> {
    if args["kind"] != "pull_request" {
        if args.get("closing").is_some() {
            return Err(invalid_tool("closing is only for kind pull_request"));
        }
        return Ok(None);
    }
    let op = args["op"].as_str().unwrap_or_default();
    if !["add", "remove"].contains(&op) {
        return Err(invalid_tool("op must be add or remove"));
    }
    let closing = match args.get("closing") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(closing)) => Some(*closing),
        Some(_) => return Err(invalid_tool("closing must be a boolean")),
    };
    let target = args["target"]
        .as_str()
        .ok_or_else(|| invalid_tool("target is required"))?;
    let url = crate::github::url::parse(target).map_err(|e| tool_error(e.into()))?;
    Ok(Some(PrArgs {
        op: op.into(),
        url,
        closing,
    }))
}
/// The pull request read from GitHub before any transaction opens; `None` for a remove.
async fn pr_snapshot(s: &Service, cx: &Ctx, pr: &PrArgs) -> Result<Option<Value>, ToolError> {
    if pr.op != "add" {
        return Ok(None);
    }
    s.read_pull_request_snapshot(cx, &pr.url.repository, pr.url.number)
        .await
        .map(Some)
        .map_err(tool_error)
}
async fn pr_write(
    s: &Service,
    tx: &mut wrapt_db::Tx,
    cx: &Ctx,
    key: &str,
    pr: &PrArgs,
    snapshot: Option<&Value>,
    expected: Version,
) -> Result<Task, Failure> {
    match (pr.op.as_str(), snapshot) {
        ("add", Some(snapshot)) => {
            s.link_pr_snapshot_in(tx, cx, key, snapshot, pr.closing, Some(expected))
                .await?;
        }
        ("remove", _) => {
            s.unlink_pr_in(
                tx,
                cx,
                key,
                &pr.url.repository,
                pr.url.number,
                Some(expected),
            )
            .await?;
        }
        _ => return Err(Failure::Tool(invalid_tool("the pull request was not read"))),
    }
    let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
    Ok(
        repo::read(tx, &s.deps.graph, cx.principal(), which, false, false)
            .await?
            .task()?,
    )
}
fn link_input(args: &Value) -> Result<LinkInput, ToolError> {
    parse(json!({"op":args["op"],"kind":args["kind"],"target":args["target"]}))
}

async fn run(late: &LateTools, kind: Write, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let deps = late.0.get().ok_or_else(|| {
        ToolError::new(ErrorCode::ServiceUnavailable, "Tasks is not available yet")
    })?;
    let s = &deps.service;
    let cx = &call.cx;
    let args = &call.args;
    s.enabled(cx)?;
    let request = ToolRequest::new(cx, kind.name(), args)?;
    if args
        .get("reason")
        .and_then(Value::as_str)
        .is_some_and(|s| s.chars().count() > 2000)
        || args
            .get("confidence")
            .and_then(Value::as_f64)
            .is_some_and(|v| !(0.0..=1.0).contains(&v))
    {
        return Err(invalid_tool(
            "reason or confidence is outside its allowed bounds",
        ));
    }
    let policy = if is_agent(cx) {
        agent_write_policy(
            cx.principal(),
            "tasks:write"
                .parse()
                .map_err(|_| invalid_tool("invalid scope"))?,
        )
    } else {
        WriteDecision::Apply
    };
    if policy == WriteDecision::Deny {
        return Err(ToolError::new(
            ErrorCode::Forbidden,
            "task writes are denied",
        ));
    }
    let pr = if matches!(kind, Write::Link) {
        pr_args(args)?
    } else {
        None
    };
    if matches!(kind, Write::Create) {
        s.module_access(cx, Action::Write)?;
        if is_agent(cx) && args["mode"] == "create" {
            return Err(
                ToolError::new(ErrorCode::Forbidden, "agents may only suggest tasks")
                    .with_hint("agents suggest tasks; a person accepts them"),
            );
        }
        if matches!(policy, WriteDecision::Gate(PolicyMode::RecordOnly)) {
            return Ok(ToolOutput::with_outcome(
                json!({"status":"recorded"}),
                Outcome::Recorded,
            ));
        }
    } else {
        let mut tx = s.begin(cx).await.map_err(tool_error)?;
        let recorded = request.replay(&mut tx).await.map_err(tool_error)?;
        tx.rollback()
            .await
            .map_err(|error| tool_error(error.into()))?;
        if let Some(value) = recorded {
            return Ok(stored_output(value));
        }
        if matches!(kind, Write::Update | Write::Link) {
            expected(args)?;
        }
        if !matches!(policy, WriteDecision::Apply) {
            let output = gate(late, s, cx, kind, args).await?;
            // The proposal commits before this ledger entry. A crash in that window is
            // safe to retry under an unchanged policy: the proposal uses the same key.
            let mut tx = s.begin(cx).await.map_err(tool_error)?;
            let value = if let Some(value) = request.replay(&mut tx).await.map_err(tool_error)? {
                value
            } else {
                request
                    .record(&mut tx, cx, &output.value)
                    .await
                    .map_err(tool_error)?;
                output.value
            };
            tx.commit()
                .await
                .map_err(|error| tool_error(error.into()))?;
            return Ok(stored_output(value));
        }
    }
    // The GitHub read happens here, before any transaction opens (plan D11).
    let snapshot = if let Some(pr) = &pr {
        let which =
            repo::parse_key(key(args)?).ok_or_else(|| tool_error(TasksError::NotFound.into()))?;
        s.authorize_link(cx, which, Some(expected(args)?))
            .await
            .map_err(tool_error)?;
        pr_snapshot(s, cx, pr).await?
    } else {
        None
    };
    let (service, caller, input) = (s.clone(), cx.clone(), args.clone());
    let value = crate::service::retry_rank_tx(&s.deps.db, cx, move |tx| {
        let (s, cx, args, request, pr, snapshot) = (
            service.clone(),
            caller.clone(),
            input.clone(),
            request.clone(),
            pr.clone(),
            snapshot.clone(),
        );
        Box::pin(async move {
            // Recheck under the request lock in the writing transaction, including any
            // gated result recorded since the route lookup.
            if let Some(value) = request.replay(tx).await? {
                return Ok(value);
            }
            let task = match kind {
                Write::Create => {
                    let mut body = args.clone();
                    if let Some(object) = body.as_object_mut() {
                        object.remove("reason");
                        object.remove("idempotency_key");
                    }
                    let mut input: CreateTask = parse(body).map_err(Failure::Tool)?;
                    if is_agent(&cx) {
                        input.mode = Some(Mode::Suggest);
                    }
                    s.module_access(&cx, Action::Write)?;
                    s.create_in(tx, &cx, input, Some(OriginChannel::Mcp), None)
                        .await?
                        .task
                }
                Write::Update => {
                    let patch: TaskPatch = parse(args["patch"].clone()).map_err(Failure::Tool)?;
                    let expected = expected(&args).map_err(Failure::Tool)?;
                    let which = repo::parse_key(key(&args).map_err(Failure::Tool)?)
                        .ok_or(TasksError::NotFound)?;
                    let snapshot =
                        repo::read(tx, &s.deps.graph, cx.principal(), which, false, false)
                            .await?
                            .task()?;
                    match s
                        .update_in(tx, &cx, which, patch.clone(), Some(expected), None)
                        .await
                    {
                        Err(Failure::Stale { current, .. })
                            if snapshot.version == expected
                                && patch_values(&snapshot, &args["patch"])
                                    == patch_values(&current, &args["patch"]) =>
                        {
                            s.update_in(tx, &cx, which, patch, Some(current.version), None)
                                .await?
                                .task
                        }
                        result => result?.task,
                    }
                }
                Write::Description => {
                    let edit: Edit = parse(args.clone()).map_err(Failure::Tool)?;
                    s.description_operations_in(
                        tx,
                        &cx,
                        key(&args).map_err(Failure::Tool)?,
                        edit.ops,
                        edit.replace_all,
                    )
                    .await?
                    .0
                    .task
                }
                Write::Link if pr.is_some() => {
                    let Some(pr) = pr.as_ref() else {
                        return Err(Failure::Tool(invalid_tool("missing pull request")));
                    };
                    pr_write(
                        &s,
                        tx,
                        &cx,
                        key(&args).map_err(Failure::Tool)?,
                        pr,
                        snapshot.as_ref(),
                        expected(&args).map_err(Failure::Tool)?,
                    )
                    .await?
                }
                Write::Link => {
                    Box::pin(s.link_in(
                        tx,
                        &cx,
                        key(&args).map_err(Failure::Tool)?,
                        &link_input(&args).map_err(Failure::Tool)?,
                        expected(&args).map_err(Failure::Tool)?,
                    ))
                    .await?
                    .0
                }
            };
            let value = output(&task);
            request.record(tx, &cx, &value).await?;
            Ok(value)
        })
    })
    .await
    .map_err(tool_error)?;
    Ok(stored_output(value))
}

async fn gate(
    late: &LateTools,
    s: &Service,
    cx: &Ctx,
    kind: Write,
    args: &Value,
) -> Result<ToolOutput, ToolError> {
    let gate = late.1.get().ok_or_else(|| {
        ToolError::new(
            ErrorCode::ServiceUnavailable,
            "the Tasks proposal gate is not available yet",
        )
    })?;
    let task = s.get_task(cx, key(args)?).await.map_err(tool_error)?.task;
    let payload = match kind {
        Write::Update => {
            let _: TaskPatch = parse(args["patch"].clone())?;
            let changes=args["patch"].as_object().into_iter().flatten().map(|(field,after)|json!({"field":field,"label":field.replace('_'," "),"value_type":field_type(field),"before":null,"after":after})).collect::<Vec<_>>();
            json!({"base_version":expected(args)?,"patch":args["patch"],"changes":changes})
        }
        Write::Description => {
            // Draft identity depends only on the request. The shell fills authoritative before
            // values, and the handler renders the operations against readable current text.
            let _: Edit = parse(args.clone())?;
            let mut payload = json!({"field":"description","before_md":null,"after_md":args.get("replace_all").and_then(|replace|replace.get("markdown"))});
            if let Some(ops) = args.get("ops") {
                payload["ops"] = ops.clone();
            }
            if let Some(replace) = args.get("replace_all") {
                payload["replace_all"] = replace.clone();
            }
            payload
        }
        Write::Link => match pr_args(args)? {
            Some(pr) => {
                // The pull request is read now, so approval never waits on GitHub (D11).
                let snapshot = pr_snapshot(s, cx, &pr).await?;
                json!({"base_version":expected(args)?,"op":args["op"],"kind":"pull_request","target":args["target"],"closing":pr.closing,"pull_request":snapshot})
            }
            None => {
                json!({"base_version":expected(args)?,"op":args["op"],"kind":args["kind"],"target":args["target"]})
            }
        },
        Write::Create => return Err(invalid_tool("suggestions do not need proposals")),
    };
    let result = gate
        .gate(
            cx,
            ProposalDraft {
                kind: kind.name().into(),
                target_ref: Some(
                    task.key
                        .parse()
                        .map_err(|_| invalid_tool("invalid task reference"))?,
                ),
                payload,
                rationale_md: args["reason"].as_str().map(str::to_owned),
                sources: vec![],
                confidence: args["confidence"].as_f64(),
                source_ref: None,
                reviewers: vec![],
                idempotency_key: args["idempotency_key"].as_str().unwrap_or_default().into(),
                test: false,
                acl: None,
                review_required: false,
                project: None,
            },
        )
        .await
        .map_err(|error| {
            let error = ToolError::from(error);
            if error.code == ErrorCode::ProposalStale {
                ToolError::new(
                    ErrorCode::VersionConflict,
                    "the task changed since expected_version",
                )
            } else {
                error
            }
        })?;
    let (value, outcome) = match result {
        GateOutcome::Applied { key, applied } => (
            json!({"status":"applied","ref":task.key,"version":applied.version,"proposal":key}),
            Outcome::Applied,
        ),
        GateOutcome::Proposed(key) => (
            json!({"status":"proposed","proposal":key,"review_url":format!("/review/{key}")}),
            Outcome::Proposed,
        ),
        GateOutcome::Pending(key) => (
            json!({"status":"proposed","proposal":key,"review_url":format!("/review/{key}"),"settling":true}),
            Outcome::Proposed,
        ),
        GateOutcome::Recorded(key) => (
            json!({"status":"recorded","proposal":key}),
            Outcome::Recorded,
        ),
        GateOutcome::Denied => {
            return Err(ToolError::new(
                ErrorCode::Forbidden,
                "task writes are denied",
            ));
        }
    };
    Ok(ToolOutput::with_outcome(value, outcome))
}

pub(super) fn specs(late: &LateTools) -> Vec<ToolSpec> {
    [Write::Create,Write::Update,Write::Description,Write::Link].into_iter().map(|kind|{
        let (title,description,input):(&'static str,&'static str,fn()->schemars::Schema)=match kind {
            Write::Create=>("Create or suggest task","create, suggest, task, work. Agents always suggest: a person accepts the suggestion. mode create is available to people only. Suggestions are created directly under direct, review and direct_above; record_only writes nothing. At most 20 creates per minute per agent source. Reuse idempotency_key only with the identical request.",write_args::create),
            Write::Update=>("Update task","update, change, task, fields, title, status, priority, assignee. Supply expected_version and a field patch. Conflicting concurrent changes to other fields retry once. Agent policy can hold this change for human review (PC-n). Visibility, deletion and lifecycle operations are unavailable. Reuse idempotency_key only with the identical request.",write_args::update),
            Write::Description=>("Edit task description","edit, description, markdown, str_replace, insert, append, replace_all. Targeted operations resolve against the current text. replace_all requires base_rev and uses the description history's three-way merge. Agent policy can hold this change for human review (PC-n). Reuse idempotency_key only with the identical request.",write_args::description),
            Write::Link=>("Link task","link, unlink, relate, blocks, duplicate_of, relates_to, discussed_in, about, works_on, pull_request, GitHub. Supply expected_version, op add or remove and a readable target. Task relations use Tasks; other readable refs use the graph. works_on links the calling agent's thread to key (target must be that task). kind pull_request takes a GitHub pull request URL as target (https://github.com/owner/repo/pull/n) and an optional closing (default true: merging completes the task; false only relates the PR); add reads the PR through the Wrapt GitHub App and the usual status rules apply, remove unlinks it. Duplicate cancellation and subscription moves cannot be reverted. Reuse idempotency_key only with the identical request.",write_args::link),
        };
        let late=late.clone();ToolSpec {name:kind.name(),title,description,toolset:Toolset::TasksWrite,access:Access::Write,scopes:&["tasks:write"],data_classes:&[],external_channel:false,untrusted_output:true,run_scoped:false,input,output:write_args::output,always_load:false,expensive:false,handler:Arc::new(move|call|{let late=late.clone();Box::pin(async move{run(&late,kind,call).await})})}
    }).collect()
}
