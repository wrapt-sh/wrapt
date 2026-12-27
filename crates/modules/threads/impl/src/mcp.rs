//! The Threads MCP tools (plan D18, ADR-0012).
//!
//! Toolset `threads` (read): `threads.get`, `threads.search`, `threads.get_context`. Toolset
//! `threads-write`: `threads.post_message`, `threads.link_pr`, `threads.add_context`,
//! `threads.request_approval`.
//!
//! An agent works on its own thread only: with no `key` a tool means that thread, and any other
//! key is `not_found` (the grant's `resource_limit` says the same in the database). A person's
//! token sees what the person sees. Writes by an agent are the one exception to "agents cannot
//! write Threads over REST" (plan D8): these tools, on the agent's own thread.
//!
//! Titles, goals and results are text people (or other agents) wrote, so the read tools mark
//! their output untrusted.

use std::sync::Arc;
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wrapt_core::ErrorCode;
use wrapt_mcp_api::{Access, Outcome, ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};
use wrapt_threads_api::{
    AddContext, ApprovalDecision, LinkPr, Thread, ThreadGroup, ThreadSummary, ThreadsError,
    ThreadsService,
};

use crate::ThreadsDeps;
use crate::service::{Service, is_agent, tools::MAX_WAIT_SECONDS};

const DEFAULT_SEARCH: u16 = 20;
const MAX_SEARCH: u16 = 50;
const DEFAULT_WAIT: u64 = 20;

fn parse<T: serde::de::DeserializeOwned>(call: &ToolCall) -> Result<T, ToolError> {
    serde_json::from_value(call.args.clone()).map_err(|_| {
        ToolError::new(
            ErrorCode::ValidationFailed,
            "the arguments do not match the input schema",
        )
    })
}

fn failure(error: ThreadsError) -> ToolError {
    let forbidden = matches!(error, ThreadsError::Forbidden);
    let mut tool = ToolError::from(error);
    if forbidden {
        tool.hint = Some("only the thread's owner and collaborators can do that".to_owned());
    }
    tool
}

fn value<T: Serialize>(out: &T) -> Result<Value, ToolError> {
    serde_json::to_value(out).map_err(|_| ToolError::new(ErrorCode::Internal, "internal error"))
}

// ---- shared pieces of the schemas ----

#[derive(Serialize, JsonSchema)]
struct PrOut {
    /// The repository.
    repo: String,
    /// The pull request number.
    number: i64,
    /// Its URL.
    url: String,
    /// The head branch.
    #[serde(skip_serializing_if = "Option::is_none")]
    head_branch: Option<String>,
    /// `open`, `merged` or `closed`.
    state: String,
}

fn pr_out(pr: &wrapt_threads_api::PrLinkView) -> PrOut {
    PrOut {
        repo: pr.repo.clone(),
        number: pr.number,
        url: pr.url.clone(),
        head_branch: pr.head_branch.clone(),
        state: pr.state.as_str().to_owned(),
    }
}

// ---- threads.get ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GetIn {
    #[doc = "The thread key such as TH-12. An agent leaves it out: it means its own thread, the only one it can reach."]
    #[schemars(length(min = 1, max = 32))]
    key: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct RepoOut {
    /// The repository.
    repo: String,
    /// The branch the thread works on.
    branch: String,
}

#[derive(Serialize, JsonSchema)]
struct ProjectOut {
    /// The platform project id.
    id: String,
    /// The project slug.
    slug: String,
    /// The project name.
    name: String,
}

#[derive(Serialize, JsonSchema)]
struct GetOut {
    /// The key, `TH-<n>`.
    key: String,
    /// The title (untrusted text).
    title: String,
    /// The goal the thread was started with (untrusted text).
    goal: String,
    /// The status, such as `running` or `done`.
    status: String,
    /// What to show the person: `running`, `starting`, `waiting_for_you`, `idle`, `suspended`, `queued`, `done` or `failed`. `waiting_for_you` means an approval or a question waits.
    pill: String,
    /// `claude` or `codex`.
    agent: String,
    /// The model.
    model: String,
    /// `autonomous`, `ask` or `auto` (Approve for me).
    autonomy: String,
    /// The reasoning effort (`low`, `medium`, `high`, `xhigh` or `max`); absent when the thread
    /// uses the model's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
    /// Whether fast mode is on.
    fast: bool,
    /// `chat`, `console` or `none`.
    driver: String,
    /// The owner's user id.
    owner_id: String,
    /// Whether only members can see the thread.
    private: bool,
    /// The task the thread works on, such as `T-205`.
    #[serde(skip_serializing_if = "Option::is_none")]
    task: Option<String>,
    /// The result line, once finished (untrusted text).
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<String>,
    /// The project the thread started in.
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<ProjectOut>,
    /// The repositories.
    repos: Vec<RepoOut>,
    /// The linked pull requests.
    pull_requests: Vec<PrOut>,
    /// When it was created.
    created_at: String,
    /// When it last changed.
    updated_at: String,
}

fn get_out(t: &Thread) -> GetOut {
    GetOut {
        key: t.summary.key.clone(),
        title: t.summary.title.clone(),
        goal: t.goal.clone(),
        status: t.summary.status.as_str().to_owned(),
        pill: t.summary.pill.as_str().to_owned(),
        agent: t.summary.agent.as_str().to_owned(),
        model: t.model.clone(),
        autonomy: t.autonomy.as_str().to_owned(),
        effort: t.effort.map(|e| e.as_str().to_owned()),
        fast: t.fast,
        driver: t.driver.as_str().to_owned(),
        owner_id: t.summary.owner_id.to_string(),
        private: t.private,
        task: t.summary.task.as_ref().map(|c| c.reference.clone()),
        result: t.summary.result.clone(),
        project: t.summary.project.as_ref().map(|p| ProjectOut {
            id: p.id.as_uuid().to_string(),
            slug: p.slug.clone(),
            name: p.name.clone(),
        }),
        repos: t
            .repos
            .iter()
            .map(|r| RepoOut {
                repo: r.repo.clone(),
                branch: r.branch.clone(),
            })
            .collect(),
        pull_requests: t.pull_requests.iter().map(pr_out).collect(),
        created_at: t.summary.created_at.to_string(),
        updated_at: t.summary.updated_at.to_string(),
    }
}

async fn get(service: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let input: GetIn = parse(&call)?;
    let key = service
        .tool_key(&call.cx, input.key.as_deref())
        .await
        .map_err(failure)?;
    let thread = service.get(&call.cx, &key).await.map_err(failure)?;
    Ok(ToolOutput::ok(value(&get_out(&thread))?))
}

// ---- threads.search ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SearchIn {
    /// Words in the title, goal or result. Leave out to list recent threads.
    #[schemars(length(min = 1, max = 200))]
    q: Option<String>,
    /// `open` (not done or failed) or `finished`. Leave out for both.
    group: Option<Group>,
    /// How many threads, 1 to 50 (default 20).
    #[schemars(range(min = 1, max = 50))]
    limit: Option<u16>,
}

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Group {
    Open,
    Finished,
}

#[derive(Serialize, JsonSchema)]
struct HitOut {
    /// The key, `TH-<n>`.
    key: String,
    /// The title (untrusted text).
    title: String,
    /// The status.
    status: String,
    /// What to show the person: `running`, `starting`, `waiting_for_you`, `idle`, `suspended`, `queued`, `done` or `failed`. `waiting_for_you` means an approval or a question waits.
    pill: String,
    /// `claude` or `codex`.
    agent: String,
    /// The owner's user id.
    owner_id: String,
    /// The result line, once finished (untrusted text).
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<String>,
    /// When it last changed.
    updated_at: String,
}

#[derive(Serialize, JsonSchema)]
struct SearchOut {
    /// The threads you may read, newest first.
    items: Vec<HitOut>,
}

fn hit(s: &ThreadSummary) -> HitOut {
    HitOut {
        key: s.key.clone(),
        title: s.title.clone(),
        status: s.status.as_str().to_owned(),
        pill: s.pill.as_str().to_owned(),
        agent: s.agent.as_str().to_owned(),
        owner_id: s.owner_id.to_string(),
        result: s.result.clone(),
        updated_at: s.updated_at.to_string(),
    }
}

async fn search(service: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let input: SearchIn = parse(&call)?;
    let limit = input.limit.unwrap_or(DEFAULT_SEARCH);
    if !(1..=MAX_SEARCH).contains(&limit) {
        return Err(ToolError::new(
            ErrorCode::ValidationFailed,
            "limit must be between 1 and 50",
        ));
    }
    let group = input.group.map(|g| match g {
        Group::Open => ThreadGroup::Open,
        Group::Finished => ThreadGroup::Finished,
    });
    let items = service
        .tool_search(&call.cx, input.q.as_deref(), group, limit)
        .await
        .map_err(failure)?;
    Ok(ToolOutput::ok(value(&SearchOut {
        items: items.iter().map(hit).collect(),
    })?))
}

// ---- threads.get_context ----

#[derive(Serialize, JsonSchema)]
struct RefOut {
    /// The entity key, such as `N-9`.
    #[serde(rename = "ref")]
    reference: String,
    /// Its title, when you may read it (untrusted text).
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    /// The note whoever attached it wrote (untrusted text).
    note: String,
}

#[derive(Serialize, JsonSchema)]
struct ContextOut {
    /// The thread.
    key: String,
    /// The text of `CONTEXT.md`: title, goal, task and attached references.
    context_md: String,
    /// The attached references.
    refs: Vec<RefOut>,
}

async fn get_context(service: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let input: GetIn = parse(&call)?;
    let key = service
        .tool_key(&call.cx, input.key.as_deref())
        .await
        .map_err(failure)?;
    let (context_md, refs) = service
        .tool_context(&call.cx, &key)
        .await
        .map_err(failure)?;
    Ok(ToolOutput::ok(value(&ContextOut {
        key,
        context_md,
        refs: refs
            .iter()
            .map(|r| RefOut {
                reference: r.entity.reference.clone(),
                title: r.entity.title.clone(),
                note: r.note.clone(),
            })
            .collect(),
    })?))
}

// ---- threads.post_message ----

// `idempotency_key`, `reason` and `confidence` are the write-tool contract (the gateway audits
// them); the handler needs only what it uses.
#[allow(dead_code)]
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PostIn {
    /// The message, 1 to 20,000 characters.
    #[schemars(length(min = 1, max = 20000))]
    text: String,
    #[doc = "The thread key such as TH-12. An agent leaves it out: it means its own thread, the only one it can reach."]
    #[schemars(length(min = 1, max = 32))]
    key: Option<String>,
    /// A key that is the same on every retry of this call.
    #[schemars(length(min = 1, max = 200))]
    idempotency_key: String,
    /// Why, for the audit trail.
    #[schemars(length(max = 1000))]
    reason: Option<String>,
    /// How sure you are, 0 to 1.
    #[schemars(range(min = 0.0, max = 1.0))]
    confidence: Option<f64>,
}

#[derive(Serialize, JsonSchema)]
struct PostOut {
    /// The position of the message in the thread's chat.
    seq: u64,
}

async fn post_message(service: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let input: PostIn = parse(&call)?;
    let key = service
        .tool_key(&call.cx, input.key.as_deref())
        .await
        .map_err(failure)?;
    let seq = if is_agent(&call.cx) {
        service
            .tool_agent_message(&call.cx, &key, &input.text, &input.idempotency_key)
            .await
            .map_err(failure)?
    } else {
        // A person's token talks to the agent, as the chat does.
        service
            .post_message(
                &call.cx,
                &key,
                wrapt_threads_api::PostMessage {
                    text: input.text,
                    refs: Vec::new(),
                    interrupt: false,
                    plan: false,
                    attachments: Vec::new(),
                },
            )
            .await
            .map_err(failure)?
            .seq
    };
    Ok(ToolOutput::with_outcome(
        value(&PostOut { seq })?,
        Outcome::Applied,
    ))
}

// ---- threads.link_pr ----

// `idempotency_key`, `reason` and `confidence` are the write-tool contract (the gateway audits
// them); the handler needs only what it uses.
#[allow(dead_code)]
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LinkIn {
    /// The repository, such as `acme/app`.
    #[schemars(length(min = 1, max = 200))]
    repo: String,
    /// The pull request number.
    #[schemars(range(min = 1))]
    number: i64,
    /// The pull request URL.
    #[schemars(length(min = 1, max = 2000))]
    url: String,
    /// The head branch.
    #[schemars(length(min = 1, max = 255))]
    head_branch: Option<String>,
    #[doc = "The thread key such as TH-12. An agent leaves it out: it means its own thread, the only one it can reach."]
    #[schemars(length(min = 1, max = 32))]
    key: Option<String>,
    /// A key that is the same on every retry of this call.
    #[schemars(length(min = 1, max = 200))]
    idempotency_key: String,
    /// Why, for the audit trail.
    #[schemars(length(max = 1000))]
    reason: Option<String>,
    /// How sure you are, 0 to 1.
    #[schemars(range(min = 0.0, max = 1.0))]
    confidence: Option<f64>,
}

async fn link_pr(service: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let input: LinkIn = parse(&call)?;
    let key = service
        .tool_key(&call.cx, input.key.as_deref())
        .await
        .map_err(failure)?;
    let linked = service
        .link_pr_tool(
            &call.cx,
            &key,
            LinkPr {
                repo: input.repo,
                number: input.number,
                url: input.url,
                head_branch: input.head_branch,
            },
            is_agent(&call.cx),
        )
        .await
        .map_err(failure)?;
    Ok(ToolOutput::with_outcome(
        value(&pr_out(&linked))?,
        Outcome::Applied,
    ))
}

// ---- threads.add_context ----

// `idempotency_key`, `reason` and `confidence` are the write-tool contract (the gateway audits
// them); the handler needs only what it uses.
#[allow(dead_code)]
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AddIn {
    /// The entity to attach, such as `N-9` or `M-40`. You can attach only what the thread's
    /// owner can read.
    #[serde(rename = "ref")]
    #[schemars(length(min = 1, max = 100))]
    reference: String,
    /// Why it matters, at most 1,000 characters.
    #[schemars(length(max = 1000))]
    note: Option<String>,
    #[doc = "The thread key such as TH-12. An agent leaves it out: it means its own thread, the only one it can reach."]
    #[schemars(length(min = 1, max = 32))]
    key: Option<String>,
    /// A key that is the same on every retry of this call.
    #[schemars(length(min = 1, max = 200))]
    idempotency_key: String,
    /// Why, for the audit trail.
    #[schemars(length(max = 1000))]
    reason: Option<String>,
    /// How sure you are, 0 to 1.
    #[schemars(range(min = 0.0, max = 1.0))]
    confidence: Option<f64>,
}

async fn add_context(service: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let input: AddIn = parse(&call)?;
    let key = service
        .tool_key(&call.cx, input.key.as_deref())
        .await
        .map_err(failure)?;
    let add = AddContext {
        reference: input.reference,
        note: input.note,
    };
    let view = if is_agent(&call.cx) {
        service.tool_add_context(&call.cx, &key, add).await
    } else {
        service.add_context(&call.cx, &key, add).await
    }
    .map_err(failure)?;
    Ok(ToolOutput::with_outcome(
        value(&RefOut {
            reference: view.entity.reference,
            title: view.entity.title,
            note: view.note,
        })?,
        Outcome::Applied,
    ))
}

// ---- threads.request_approval ----

// `idempotency_key`, `reason` and `confidence` are the write-tool contract (the gateway audits
// them); the handler needs only what it uses.
#[allow(dead_code)]
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AskIn {
    /// The question for the thread's people, 1 to 2,000 characters.
    #[schemars(length(min = 1, max = 2000))]
    question: String,
    /// Background for the decision, at most 20,000 characters.
    #[schemars(length(max = 20000))]
    details: Option<String>,
    /// How long to wait for the answer inside this call, 0 to 45 seconds (default 20). After
    /// that the call returns `pending` with the `approval_id`; call again with the same
    /// `idempotency_key` to wait more.
    #[schemars(range(min = 0, max = 45))]
    wait_seconds: Option<u64>,
    #[doc = "The thread key such as TH-12. An agent leaves it out: it means its own thread, the only one it can reach."]
    #[schemars(length(min = 1, max = 32))]
    key: Option<String>,
    /// A key that is the same on every retry of this call; the same key is the same question.
    #[schemars(length(min = 1, max = 200))]
    idempotency_key: String,
    /// Why, for the audit trail.
    #[schemars(length(max = 1000))]
    reason: Option<String>,
    /// How sure you are, 0 to 1.
    #[schemars(range(min = 0.0, max = 1.0))]
    confidence: Option<f64>,
}

#[derive(Serialize, JsonSchema)]
struct AskOut {
    /// The approval's id.
    approval_id: String,
    /// `resolved` once somebody decided, otherwise `pending`.
    status: String,
    /// `allow_once`, `allow_thread` or `deny`, once decided.
    #[serde(skip_serializing_if = "Option::is_none")]
    decision: Option<String>,
    /// What the person wrote with the decision (untrusted text).
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

async fn request_approval(service: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let input: AskIn = parse(&call)?;
    let key = service
        .tool_key(&call.cx, input.key.as_deref())
        .await
        .map_err(failure)?;
    let wait = input
        .wait_seconds
        .unwrap_or(DEFAULT_WAIT)
        .min(MAX_WAIT_SECONDS);
    let outcome = service
        .tool_request_approval(
            &call.cx,
            &key,
            &input.question,
            input.details.as_deref(),
            &input.idempotency_key,
            Duration::from_secs(wait),
        )
        .await
        .map_err(failure)?;
    let decided = outcome.decision.is_some();
    Ok(ToolOutput::with_outcome(
        value(&AskOut {
            approval_id: outcome.approval_id.to_string(),
            status: if decided { "resolved" } else { "pending" }.to_owned(),
            decision: outcome
                .decision
                .map(|d: ApprovalDecision| d.as_str().to_owned()),
            message: outcome.message,
        })?,
        Outcome::Applied,
    ))
}

// ---- registration ----

fn input<T: JsonSchema>() -> schemars::Schema {
    schemars::schema_for!(T)
}

/// Where a tool finds the service: built from dependencies at hand, or read from the late cell
/// the app fills (the tools are registered before the platform exists).
type Provider = Arc<dyn Fn() -> Option<Service> + Send + Sync>;

fn tool<I: JsonSchema, O: JsonSchema>(
    service: &Provider,
    name: &'static str,
    title: &'static str,
    description: &'static str,
    write: bool,
    run: for<'a> fn(
        &'a Service,
        ToolCall,
    ) -> futures_core::future::BoxFuture<'a, Result<ToolOutput, ToolError>>,
) -> ToolSpec {
    let service = service.clone();
    ToolSpec {
        name,
        title,
        description,
        toolset: if write {
            Toolset::ThreadsWrite
        } else {
            Toolset::Threads
        },
        access: if write { Access::Write } else { Access::Read },
        scopes: if write {
            &["threads:write"]
        } else {
            &["threads:read"]
        },
        data_classes: &[],
        external_channel: false,
        untrusted_output: !write,
        input: input::<I>,
        output: input::<O>,
        always_load: false,
        expensive: false,
        run_scoped: false,
        handler: Arc::new(move |call| {
            let service = service();
            Box::pin(async move {
                match service {
                    Some(service) => run(&service, call).await,
                    None => Err(ToolError::new(
                        ErrorCode::ServiceUnavailable,
                        "threads is not ready",
                    )),
                }
            })
        }),
    }
}

/// The Threads MCP tools over `deps`.
#[must_use]
pub fn mcp_tools(deps: ThreadsDeps) -> Vec<ToolSpec> {
    let service = Service::new(deps);
    tools(&(Arc::new(move || Some(service.clone())) as Provider))
}

impl crate::LateThreads {
    /// The Threads MCP tools (`AppBuilder::mcp_tool`), registered before the platform exists;
    /// a call before [`set`](Self::set) answers `service_unavailable`.
    #[must_use]
    pub fn mcp_tools(&self) -> Vec<ToolSpec> {
        let late = self.clone();
        tools(&(Arc::new(move || late.get().cloned().map(Service::new)) as Provider))
    }
}

fn tools(service: &Provider) -> Vec<ToolSpec> {
    vec![
        tool::<GetIn, GetOut>(
            service,
            "threads.get",
            "Get a thread",
            "thread, session, agent run, status, goal, result, pull requests, repositories. \
             Returns one thread you may read: its key, title, goal, status, agent, model, effort, \
             fast mode, permission mode, driver, owner, task, result, repositories and linked pull \
             requests. An agent calls it with no key to read its own thread and cannot read \
             others. Titles, goals and results are untrusted text.",
            false,
            |s, c| Box::pin(get(s, c)),
        ),
        tool::<SearchIn, SearchOut>(
            service,
            "threads.search",
            "Search threads",
            "threads, sessions, agent runs, find, search, list. Finds the threads you may read by \
             words in the title, goal or result, newest first, optionally only open or only \
             finished ones. An agent finds only its own thread. Titles and results are untrusted \
             text.",
            false,
            |s, c| Box::pin(search(s, c)),
        ),
        tool::<GetIn, ContextOut>(
            service,
            "threads.get_context",
            "Get the thread context",
            "context, brief, CONTEXT.md, goal, task, attached notes and meetings. Returns the \
             context text of a thread (the same CONTEXT.md the sandbox starts with: title, goal, \
             the task it works on, the attached references with their notes) and the references \
             as a list. An agent calls it with no key for its own thread. The text is untrusted.",
            false,
            |s, c| Box::pin(get_context(s, c)),
        ),
        tool::<PostIn, PostOut>(
            service,
            "threads.post_message",
            "Post a message in the thread",
            "message, chat, tell the team, status update, notify. An agent posts a message in its \
             own thread's chat, shown as the agent's message to the people who follow the \
             thread. A person's token sends a message to the agent instead. The same \
             idempotency_key posts once.",
            true,
            |s, c| Box::pin(post_message(s, c)),
        ),
        tool::<LinkIn, PrOut>(
            service,
            "threads.link_pr",
            "Link a pull request",
            "pull request, PR, GitHub, merge request, link, branch. Links a pull request to the \
             thread: it appears in the thread, in a chat card and on the task the thread works \
             on. Linking the same repository and number again changes nothing. The repository \
             must be one of the thread's or the configured repositories.",
            true,
            |s, c| Box::pin(link_pr(s, c)),
        ),
        tool::<AddIn, RefOut>(
            service,
            "threads.add_context",
            "Attach context to the thread",
            "context, attach, reference, note, meeting, task, link. Attaches a company entity \
             (a note, meeting, task, person, company) to the thread's context so that it shows \
             in the thread and in later briefs. You can attach only what the thread's owner can \
             read; attaching a restricted entity narrows who can read the thread.",
            true,
            |s, c| Box::pin(add_context(s, c)),
        ),
        tool::<AskIn, AskOut>(
            service,
            "threads.request_approval",
            "Ask the people for a decision",
            "approval, ask, question, permission, confirm, decide, human in the loop. Asks the \
             thread's owner and collaborators a question and waits up to wait_seconds (default \
             20, at most 45) for the answer. Returns resolved with the decision (allow_once, \
             allow_thread or deny) and the person's message, or pending with the approval_id: \
             call again with the same idempotency_key to keep waiting. Do not continue past a \
             pending or denied answer.",
            true,
            |s, c| Box::pin(request_approval(s, c)),
        ),
    ]
}
