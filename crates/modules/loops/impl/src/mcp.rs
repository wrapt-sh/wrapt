//! The Loops MCP tools (AG7 §5.7, PRD-05 §9, ADR-0012): toolset `loops` (reads) and
//! `loops-write`. Each handler deserializes its arguments, calls [`LoopsService`] with the
//! caller's `Ctx` and returns JSON; authorization, the kill switch, the run-content rules (D15)
//! and the agent restrictions (D14) stay in the service.
//!
//! Lists page with `limit` (default 20, at most 100) and an opaque `next_cursor`; a page that
//! would pass the 24,000-character budget is cut with `"truncated": true` and the cursor
//! continues at the first item that was left out. Writes require `idempotency_key`;
//! `loops.update` and `loops.report_run` are safe to retry without it being recorded: an update
//! carries `expected_version`, a report replaces the run's report.

use std::sync::{Arc, OnceLock};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use schemars::{Schema, json_schema};
use serde::Deserialize;
use serde_json::{Value, json};
use wrapt_core::{ErrorCode, Version};
use wrapt_loops_api::{
    CreateLoop, ListLoops, ListRuns, LoopDefinition, LoopsError, LoopsService, ReportRun, RunLoop,
    RunMode, RunStatus, RunVersion, SaveDraft,
};
use wrapt_mcp_api::{
    Access, Outcome, ToolCall, ToolError, ToolHandler, ToolOutput, ToolSpec, Toolset,
};

/// The loops service, bound once the composition root has built it. The tools are registered
/// before the platform handles exist, so their handlers read it lazily.
#[derive(Clone, Default)]
pub struct LateLoops(Arc<OnceLock<Arc<dyn LoopsService>>>);

impl LateLoops {
    /// An unbound handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the service; the first binding wins.
    pub fn set(&self, service: Arc<dyn LoopsService>) {
        let _ = self.0.set(service);
    }

    fn get(&self) -> Result<&Arc<dyn LoopsService>, ToolError> {
        self.0.get().ok_or_else(|| {
            ToolError::new(
                ErrorCode::ServiceUnavailable,
                "the loops service is not ready",
            )
        })
    }
}

impl std::fmt::Debug for LateLoops {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateLoops")
            .field("bound", &self.0.get().is_some())
            .finish()
    }
}

/// The default and the largest page size.
const DEFAULT_LIMIT: u32 = 20;
/// The most items a page may ask for.
const MAX_LIMIT: u32 = 100;
/// The characters of a result the items may use; the rest is kept for the envelope and the
/// cursor (the gateway cuts at 24,000).
const ITEM_BUDGET: usize = 22_000;
/// The longest idempotency key.
const MAX_KEY: usize = 200;

// ---- schemas ----

fn limit_schema() -> Value {
    json!({"type": "integer", "minimum": 1, "maximum": MAX_LIMIT, "description": "Page size, 1 to 100 (default 20)."})
}

fn cursor_schema() -> Value {
    json!({"type": "string", "minLength": 1, "maxLength": 1024, "description": "The next_cursor of the previous page."})
}

fn write_properties(extra: Value) -> Value {
    let mut props = json!({
        "idempotency_key": {"type": "string", "minLength": 1, "maxLength": MAX_KEY, "description": "A key you choose for this change; repeating it returns the first result."},
        "reason": {"type": ["string", "null"], "maxLength": 1000, "description": "Why you are making the change."},
        "confidence": {"type": ["number", "null"], "minimum": 0, "maximum": 1, "description": "How sure you are, 0 to 1."}
    });
    if let (Some(base), Value::Object(extra)) = (props.as_object_mut(), extra) {
        base.extend(extra);
    }
    props
}

fn schema(value: Value) -> Schema {
    Schema::try_from(value).unwrap_or_else(|_| json_schema!({"type": "object"}))
}

fn list_input() -> Schema {
    schema(json!({
        "type": "object",
        "properties": {
            "status": {"type": "string", "enum": ["draft", "active", "paused", "archived"], "description": "Only loops in this status."},
            "owner_id": {"type": "string", "description": "Only loops owned by this user id."},
            "project": {"type": "string", "description": "The project slug or id, or `all`. Absent: your only project."},
            "limit": limit_schema(),
            "cursor": cursor_schema()
        },
        "additionalProperties": false
    }))
}

fn get_input() -> Schema {
    schema(json!({
        "type": "object",
        "properties": {"ref": {"type": "string", "minLength": 1, "maxLength": 64, "description": "The loop key, such as L-12."}},
        "required": ["ref"],
        "additionalProperties": false
    }))
}

fn list_runs_input() -> Schema {
    schema(json!({
        "type": "object",
        "properties": {
            "ref": {"type": "string", "minLength": 1, "maxLength": 64, "description": "The loop key, such as L-12."},
            "status": {"type": "string", "enum": ["queued", "running", "succeeded", "failed", "cancelled", "skipped", "timed_out", "test"], "description": "Only runs with this status."},
            "limit": limit_schema(),
            "cursor": cursor_schema()
        },
        "required": ["ref"],
        "additionalProperties": false
    }))
}

fn get_run_input() -> Schema {
    schema(json!({
        "type": "object",
        "properties": {
            "ref": {"type": "string", "minLength": 1, "maxLength": 64, "description": "The loop key, such as L-12."},
            "number": {"type": "integer", "minimum": 1, "description": "The run number (run-5 is 5)."}
        },
        "required": ["ref", "number"],
        "additionalProperties": false
    }))
}

fn create_input() -> Schema {
    schema(json!({
        "type": "object",
        "properties": write_properties(json!({
            "name": {"type": "string", "minLength": 1, "maxLength": 200, "description": "The loop's name."},
            "project": {"type": "string", "description": "The project slug or id to create the loop in. Absent: your only project."},
            "task_ref": {"type": ["string", "null"], "maxLength": 64, "description": "The task this loop is linked to, such as T-41."},
            "definition": {"type": "object", "description": "The draft definition: instructions, class, template, triggers, reads, writes, output, limits. Same shape as the REST API."}
        })),
        "required": ["idempotency_key", "name", "definition"],
        "additionalProperties": false
    }))
}

fn update_input() -> Schema {
    schema(json!({
        "type": "object",
        "properties": write_properties(json!({
            "ref": {"type": "string", "minLength": 1, "maxLength": 64, "description": "The loop key, such as L-12."},
            "expected_version": {"type": "integer", "minimum": 1, "description": "The loop's version you read; a stale one is refused."},
            "definition": {"type": "object", "description": "The complete new draft definition."}
        })),
        "required": ["idempotency_key", "ref", "expected_version", "definition"],
        "additionalProperties": false
    }))
}

fn run_input() -> Schema {
    schema(json!({
        "type": "object",
        "properties": write_properties(json!({
            "ref": {"type": "string", "minLength": 1, "maxLength": 64, "description": "The loop key, such as L-12."},
            "mode": {"type": "string", "enum": ["test", "normal"], "description": "test (default) records what it would do and changes nothing; normal is for the owner or an admin on an active loop."},
            "version": {"type": "string", "enum": ["current", "draft"], "description": "Which version to run; defaults to draft for a test run and current for a normal run."}
        })),
        "required": ["idempotency_key", "ref"],
        "additionalProperties": false
    }))
}

fn report_input() -> Schema {
    schema(json!({
        "type": "object",
        "properties": write_properties(json!({
            "run_ref": {"type": ["string", "null"], "maxLength": 64, "description": "Your own run, such as L-3/run-42; defaults to the run you are in."},
            "summary": {"type": "string", "minLength": 1, "maxLength": 500, "description": "One line on what the run did."},
            "result": {"description": "A structured result, at most 16 KB."}
        })),
        "required": ["idempotency_key", "summary"],
        "additionalProperties": false
    }))
}

fn page_output() -> Schema {
    schema(json!({
        "type": "object",
        "properties": {
            "items": {"type": "array", "items": {"type": "object"}},
            "truncated": {"type": "boolean", "description": "True when the page ended early to stay within the result size; use next_cursor."},
            "next_cursor": {"type": "string", "description": "Pass as cursor for the next page; absent on the last page."}
        },
        "required": ["items", "truncated"]
    }))
}

fn object_output() -> Schema {
    json_schema!({"type": "object"})
}

// ---- arguments ----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    status: Option<wrapt_loops_api::LoopStatus>,
    owner_id: Option<wrapt_core::id::UserId>,
    project: Option<String>,
    limit: Option<u32>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetArgs {
    #[serde(rename = "ref")]
    reference: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListRunsArgs {
    #[serde(rename = "ref")]
    reference: String,
    status: Option<RunStatus>,
    limit: Option<u32>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetRunArgs {
    #[serde(rename = "ref")]
    reference: String,
    number: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateArgs {
    idempotency_key: String,
    name: String,
    project: Option<String>,
    task_ref: Option<String>,
    definition: LoopDefinition,
    #[allow(dead_code)]
    reason: Option<String>,
    #[allow(dead_code)]
    confidence: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateArgs {
    #[allow(dead_code)]
    idempotency_key: String,
    #[serde(rename = "ref")]
    reference: String,
    expected_version: i64,
    definition: LoopDefinition,
    #[allow(dead_code)]
    reason: Option<String>,
    #[allow(dead_code)]
    confidence: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunArgs {
    idempotency_key: String,
    #[serde(rename = "ref")]
    reference: String,
    mode: Option<RunMode>,
    version: Option<RunVersion>,
    #[allow(dead_code)]
    reason: Option<String>,
    #[allow(dead_code)]
    confidence: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportArgs {
    #[allow(dead_code)]
    idempotency_key: String,
    run_ref: Option<String>,
    summary: String,
    result: Option<Value>,
    #[allow(dead_code)]
    reason: Option<String>,
    #[allow(dead_code)]
    confidence: Option<f64>,
}

fn args<T: for<'de> Deserialize<'de>>(call: &ToolCall) -> Result<T, ToolError> {
    serde_json::from_value(call.args.clone()).map_err(|_| {
        ToolError::new(
            ErrorCode::ValidationFailed,
            "the arguments do not match the input schema",
        )
    })
}

// ---- errors ----

/// The service's error as the model should see it: its code and message, the failing paths of a
/// validation error and what to do about a stale version.
fn tool_error(error: &LoopsError) -> ToolError {
    use wrapt_core::HasErrorCode as _;
    let mut out = ToolError::new(error.error_code(), error.to_string());
    out.hint = match error {
        LoopsError::Invalid(fields) | LoopsError::InvalidDefinition(fields) => Some(
            fields
                .iter()
                .take(10)
                .map(|f| format!("{}: {}", f.pointer, f.message))
                .collect::<Vec<_>>()
                .join("; "),
        ),
        LoopsError::VersionConflict { .. } => {
            Some("read the loop again and retry with its current version".to_owned())
        }
        LoopsError::PreconditionRequired => Some("pass expected_version".to_owned()),
        _ => None,
    };
    out.sanitized()
}

fn json_of<T: serde::Serialize>(value: &T) -> Result<Value, ToolError> {
    serde_json::to_value(value)
        .map_err(|_| ToolError::new(ErrorCode::Internal, "the result cannot be encoded"))
}

// ---- paging ----

#[derive(Debug, serde::Serialize, Deserialize)]
struct PageCursor {
    /// The service cursor of the page this one continues from.
    at: Option<String>,
    /// How many items of that page were already returned.
    skip: usize,
    /// The page size the cursor was made with.
    limit: u32,
}

fn encode(cursor: &PageCursor) -> String {
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(cursor).unwrap_or_default())
}

fn decode(raw: &str) -> Result<PageCursor, ToolError> {
    let bad = || ToolError::new(ErrorCode::ValidationFailed, "the cursor is not valid");
    let bytes = URL_SAFE_NO_PAD.decode(raw).map_err(|_| bad())?;
    let cursor: PageCursor = serde_json::from_slice(&bytes).map_err(|_| bad())?;
    if cursor.limit == 0 || cursor.limit > MAX_LIMIT {
        return Err(bad());
    }
    Ok(cursor)
}

fn chars(value: &Value) -> usize {
    serde_json::to_string(value).map_or(0, |s| s.chars().count())
}

/// One page of the service as a tool result. `fetch(at, limit)` returns the service's items and
/// its next cursor.
async fn page<F, Fut>(
    cursor: Option<String>,
    limit: Option<u32>,
    fetch: F,
) -> Result<ToolOutput, ToolError>
where
    F: FnOnce(Option<String>, u32) -> Fut,
    Fut: std::future::Future<Output = Result<(Vec<Value>, Option<String>), LoopsError>>,
{
    let (at, skip, limit) = match cursor {
        Some(raw) => {
            let c = decode(&raw)?;
            (c.at, c.skip, c.limit)
        }
        None => (None, 0, limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)),
    };
    let (items, next) = fetch(at.clone(), limit).await.map_err(|e| tool_error(&e))?;
    let mut kept = Vec::new();
    let mut used = 0;
    let mut cut = false;
    for item in items.iter().skip(skip) {
        let size = chars(item) + 1;
        if !kept.is_empty() && used + size > ITEM_BUDGET {
            cut = true;
            break;
        }
        used += size;
        kept.push(item.clone());
    }
    let mut out = json!({"items": kept, "truncated": cut});
    if cut {
        out["next_cursor"] = Value::String(encode(&PageCursor {
            at,
            skip: skip + out["items"].as_array().map_or(0, Vec::len),
            limit,
        }));
    } else if let Some(next) = next {
        out["next_cursor"] = Value::String(encode(&PageCursor {
            at: Some(next),
            skip: 0,
            limit,
        }));
    }
    Ok(ToolOutput::ok(out))
}

/// Run text that agents wrote from outside sources is marked untrusted (ADR-0057).
fn untrusted(source: &'static str, text: &str) -> Value {
    json!({"trust": "untrusted", "source": source, "text": text})
}

fn run_json(run: &wrapt_loops_api::Run) -> Result<Value, ToolError> {
    let mut value = json_of(run)?;
    if let Some(object) = value.as_object_mut() {
        for field in ["summary", "error_message"] {
            if let Some(Value::String(text)) = object.get(field).cloned() {
                object.insert(field.to_owned(), untrusted("loops.run", &text));
            }
        }
    }
    Ok(value)
}

// ---- handlers ----

fn handler<F, Fut>(late: &LateLoops, f: F) -> ToolHandler
where
    F: Fn(Arc<dyn LoopsService>, ToolCall) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'static,
{
    let late = late.clone();
    Arc::new(move |call: ToolCall| {
        let service = late.get().cloned();
        let run = service.map(|service| f(service, call));
        Box::pin(async move {
            match run {
                Ok(fut) => fut.await,
                Err(error) => Err(error),
            }
        })
    })
}

fn applied(value: Value) -> ToolOutput {
    ToolOutput::with_outcome(value, Outcome::Applied)
}

fn expected(version: i64) -> Result<Version, ToolError> {
    Version::try_from(version)
        .map_err(|_| ToolError::new(ErrorCode::ValidationFailed, "expected_version is not valid"))
}

async fn list(service: Arc<dyn LoopsService>, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let a: ListArgs = args(&call)?;
    let (status, owner, project) = (a.status, a.owner_id, a.project);
    page(a.cursor, a.limit, |at, limit| async move {
        let page = service
            .list(
                &call.cx,
                ListLoops {
                    project: project.clone(),
                    status,
                    owner_id: owner,
                    limit: Some(limit),
                    cursor: at,
                },
            )
            .await?;
        let items = page
            .items
            .iter()
            .map(|l| serde_json::to_value(l).unwrap_or(Value::Null))
            .collect();
        Ok((items, page.next_cursor))
    })
    .await
}

async fn get(service: Arc<dyn LoopsService>, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let a: GetArgs = args(&call)?;
    let detail = service
        .get(&call.cx, &a.reference)
        .await
        .map_err(|e| tool_error(&e))?;
    Ok(ToolOutput::ok(json_of(&detail)?))
}

async fn list_runs(
    service: Arc<dyn LoopsService>,
    call: ToolCall,
) -> Result<ToolOutput, ToolError> {
    let a: ListRunsArgs = args(&call)?;
    let (reference, status) = (a.reference, a.status);
    page(a.cursor, a.limit, |at, limit| async move {
        let page = service
            .list_runs(
                &call.cx,
                &reference,
                ListRuns {
                    status,
                    limit: Some(limit),
                    cursor: at,
                },
            )
            .await?;
        let items = page
            .items
            .iter()
            .map(|r| run_json(r).unwrap_or(Value::Null))
            .collect();
        Ok((items, page.next_cursor))
    })
    .await
}

async fn get_run(service: Arc<dyn LoopsService>, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let a: GetRunArgs = args(&call)?;
    let detail = service
        .get_run(&call.cx, &a.reference, a.number)
        .await
        .map_err(|e| tool_error(&e))?;
    let mut value = json_of(&detail)?;
    value["run"] = run_json(&detail.run)?;
    Ok(ToolOutput::ok(value))
}

async fn create(service: Arc<dyn LoopsService>, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let a: CreateArgs = args(&call)?;
    let detail = service
        .create_with_key(
            &call.cx,
            &a.idempotency_key,
            CreateLoop {
                project: a.project,
                name: a.name,
                task_ref: a.task_ref,
                definition: a.definition,
                keep_unavailable_plugin_tools: false,
            },
        )
        .await
        .map_err(|e| tool_error(&e))?;
    Ok(applied(json_of(&detail)?))
}

async fn update(service: Arc<dyn LoopsService>, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let a: UpdateArgs = args(&call)?;
    let version = service
        .save_draft(
            &call.cx,
            &a.reference,
            SaveDraft {
                definition: a.definition,
                keep_unavailable_plugin_tools: false,
            },
            Some(expected(a.expected_version)?),
        )
        .await
        .map_err(|e| tool_error(&e))?;
    Ok(applied(json_of(&version)?))
}

async fn run(service: Arc<dyn LoopsService>, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let a: RunArgs = args(&call)?;
    let mode = a.mode.unwrap_or(RunMode::Test);
    let version = a.version.unwrap_or(if mode == RunMode::Test {
        RunVersion::Draft
    } else {
        RunVersion::Current
    });
    let run = service
        .run_with_key(
            &call.cx,
            &a.reference,
            &a.idempotency_key,
            RunLoop { mode, version },
        )
        .await
        .map_err(|e| tool_error(&e))?;
    Ok(applied(run_json(&run)?))
}

async fn report_run(
    service: Arc<dyn LoopsService>,
    call: ToolCall,
) -> Result<ToolOutput, ToolError> {
    let a: ReportArgs = args(&call)?;
    // The run the caller is in; a thread's subject (`TH-1`) is no run, and the service refuses it.
    let own = call
        .cx
        .principal()
        .agent
        .as_ref()
        .map(|scope| scope.subject.to_string());
    let Some(run_ref) = a.run_ref.or(own) else {
        return Err(ToolError::new(
            ErrorCode::Forbidden,
            "only the agent of a run can report it",
        ));
    };
    service
        .report_run(
            &call.cx,
            &run_ref,
            ReportRun {
                summary: a.summary,
                result: a.result,
            },
        )
        .await
        .map_err(|e| tool_error(&e))?;
    Ok(applied(json!({"run_ref": run_ref, "reported": true})))
}

// ---- the specs ----

#[allow(clippy::too_many_arguments)]
fn spec(
    name: &'static str,
    title: &'static str,
    description: &'static str,
    toolset: Toolset,
    access: Access,
    untrusted_output: bool,
    input: fn() -> Schema,
    output: fn() -> Schema,
    handler: ToolHandler,
) -> ToolSpec {
    ToolSpec {
        name,
        title,
        description,
        toolset,
        access,
        scopes: match access {
            Access::Read => &["loops:read"],
            Access::Write | Access::Outbound => &["loops:write"],
        },
        data_classes: &[],
        external_channel: false,
        untrusted_output,
        input,
        output,
        always_load: false,
        expensive: false,
        run_scoped: name == "loops.report_run",
        handler,
    }
}

/// The Loops tools: `loops.list`, `loops.get`, `loops.list_runs`, `loops.get_run` (toolset
/// `loops`) and `loops.create`, `loops.update`, `loops.run`, `loops.report_run` (toolset
/// `loops-write`).
#[must_use]
pub fn mcp_tools(late: &LateLoops) -> Vec<ToolSpec> {
    vec![
        spec(
            "loops.list",
            "List loops",
            "loops list recurring agent work: find loops by status or owner, with their state, \
             owner, last run and failure count. Returns a page of loops, newest first.",
            Toolset::Loops,
            Access::Read,
            false,
            list_input,
            page_output,
            handler(late, list),
        ),
        spec(
            "loops.get",
            "Get a loop",
            "loops get one loop by key such as L-12: its published and draft definitions \
             (instructions, triggers, what it reads and may write, limits), status, owner and the \
             next scheduled fires.",
            Toolset::Loops,
            Access::Read,
            false,
            get_input,
            object_output,
            handler(late, get),
        ),
        spec(
            "loops.list_runs",
            "List runs of a loop",
            "loops runs history of one loop, newest first: status, trigger, times, counts and the \
             error class. Run summaries are text written by an agent and are marked untrusted. \
             Runs whose content the caller may not see show counts only.",
            Toolset::Loops,
            Access::Read,
            true,
            list_runs_input,
            page_output,
            handler(late, list_runs),
        ),
        spec(
            "loops.get_run",
            "Get a run",
            "loops run detail by loop key and run number: status, summary, result, error and the \
             outputs it produced (notes, suggested tasks, proposals). Summary and error text are \
             written by an agent and are marked untrusted.",
            Toolset::Loops,
            Access::Read,
            true,
            get_run_input,
            object_output,
            handler(late, get_run),
        ),
        spec(
            "loops.create",
            "Create a draft loop",
            "loops create a new loop as a draft with its first draft definition. A draft never \
             runs on a schedule; a person reviews and publishes it. Repeating idempotency_key \
             returns the loop the first call made.",
            Toolset::LoopsWrite,
            Access::Write,
            false,
            create_input,
            object_output,
            handler(late, create),
        ),
        spec(
            "loops.update",
            "Save a loop draft",
            "loops update the draft definition of a loop (instructions, triggers, reads, writes, \
             limits). Only the draft changes; published versions never do, and publishing is a \
             person's decision. Pass the loop's expected_version.",
            Toolset::LoopsWrite,
            Access::Write,
            false,
            update_input,
            object_output,
            handler(late, update),
        ),
        spec(
            "loops.run",
            "Run a loop",
            "loops start a run now. mode test (default) runs the draft or current version, \
             records what it would write and changes nothing; normal runs the published version \
             for real and is limited to the owner or an admin on an active loop. Repeating \
             idempotency_key returns the first run.",
            Toolset::LoopsWrite,
            Access::Write,
            false,
            run_input,
            object_output,
            handler(late, run),
        ),
        spec(
            "loops.report_run",
            "Report a run",
            "loops report the result of the run you are in: a one-line summary and an optional \
             structured result. Only the agent of a run can report, and only its own run.",
            Toolset::LoopsWrite,
            Access::Write,
            false,
            report_input,
            object_output,
            handler(late, report_run),
        ),
    ]
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn big(n: usize) -> Value {
        json!({"n": n, "text": "x".repeat(9_000)})
    }

    async fn pages(limit: Option<u32>) -> Vec<Value> {
        // Five items of about 9 kB: two fit a page of the budget, so the service page of 5 is cut.
        let service_page = |at: Option<String>, _limit: u32| async move {
            assert!(at.is_none() || at.as_deref() == Some("svc-2"));
            if at.is_none() {
                Ok(((0..5).map(big).collect(), Some("svc-2".to_owned())))
            } else {
                Ok((vec![big(5)], None))
            }
        };
        let mut out = Vec::new();
        let mut cursor = None;
        loop {
            let page = page(cursor.clone(), limit, service_page)
                .await
                .unwrap()
                .value;
            cursor = page["next_cursor"].as_str().map(str::to_owned);
            out.push(page);
            if cursor.is_none() {
                return out;
            }
        }
    }

    #[tokio::test]
    async fn a_page_over_the_budget_is_cut_and_the_cursor_continues_at_the_first_item_left_out() {
        let pages = pages(Some(5)).await;
        assert!(pages.len() >= 3, "{}", pages.len());
        assert_eq!(pages[0]["truncated"], true);
        let seen: Vec<i64> = pages
            .iter()
            .flat_map(|p| p["items"].as_array().unwrap().iter())
            .map(|i| i["n"].as_i64().unwrap())
            .collect();
        assert_eq!(seen, [0, 1, 2, 3, 4, 5], "no item lost or repeated");
        for p in &pages {
            assert!(chars(p) <= 24_000);
        }
        assert_eq!(pages.last().unwrap()["truncated"], false);
    }

    #[tokio::test]
    async fn the_limit_defaults_to_twenty_and_is_capped_at_one_hundred() {
        for (asked, used) in [(None, 20), (Some(500), 100), (Some(0), 1)] {
            let page = page(None, asked, move |_, limit| async move {
                assert_eq!(limit, used);
                Ok((Vec::new(), None))
            })
            .await
            .unwrap();
            assert_eq!(page.value["items"], json!([]));
            assert!(page.value.get("next_cursor").is_none());
        }
    }

    #[test]
    fn a_forged_cursor_is_refused() {
        for raw in [
            "",
            "not base64!",
            "e30",
            &URL_SAFE_NO_PAD.encode(r#"{"at":null,"skip":0,"limit":0}"#),
        ] {
            assert_eq!(decode(raw).unwrap_err().code, ErrorCode::ValidationFailed);
        }
    }
}
