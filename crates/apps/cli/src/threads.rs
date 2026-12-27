//! `threads list|show|usage|brief|start|open|resume|suspend|finish|handover|logs` and
//! `pool list|show|add|disable|enable|drain|rotate|check` (plan AG6a G10 and G11c, D17).
//!
//! Everything reads or writes the REST API except `brief`, which calls the MCP tool
//! `threads.get_context` (the same text the sandbox starts with), and `open`, which only builds
//! an address. Results are JSON in every format except `table`; `--json` forces JSON whatever
//! the format. Thread usage shows tokens and machine time, never money. Seat secrets come from
//! stdin or a file, never an argument, and are not printed or put in an error.

use std::io::Read as _;

use reqwest::Method;
use serde_json::{Map, Value, json};

use crate::cli::{
    Command, FinishArgs, HandoverArgs, OpenArgs, PoolAddArgs, PoolCommand, PoolIdArgs,
    PoolRotateArgs, PoolShowArgs, StartArgs, ThreadCommand, ThreadListArgs, ThreadLogsArgs,
    ThreadViewArgs,
};
use crate::config::Server;
use crate::exit::CliError;
use crate::http::Client;
use crate::output::{Shape, align, cell, columns, path};
use crate::{Io, idempotency_key};

/// Whether the command is one of this module's.
#[must_use]
pub fn handles(command: &Command) -> bool {
    match command {
        Command::Pool(_) => true,
        // The SSH helpers and `open` do not call the API through this module.
        Command::Thread(ThreadCommand::Connect(_) | ThreadCommand::Open(_)) => false,
        Command::Thread(_) => true,
        _ => false,
    }
}

/// Whether the command asked for JSON with `--json`.
#[must_use]
pub fn wants_json(command: &Command) -> bool {
    match command {
        Command::Thread(ThreadCommand::List(a)) => a.json,
        Command::Thread(
            ThreadCommand::Show(a)
            | ThreadCommand::Usage(a)
            | ThreadCommand::Resume(a)
            | ThreadCommand::Suspend(a),
        ) => a.json,
        Command::Thread(ThreadCommand::Brief(a)) => a.json,
        Command::Thread(ThreadCommand::Start(a)) => a.json,
        Command::Thread(ThreadCommand::Finish(a)) => a.json,
        Command::Thread(ThreadCommand::Handover(a)) => a.json,
        Command::Thread(ThreadCommand::Logs(a)) => a.json,
        Command::Pool(PoolCommand::List(a)) => a.json,
        Command::Pool(PoolCommand::Show(a)) => a.json,
        Command::Pool(PoolCommand::Add(a)) => a.json,
        Command::Pool(PoolCommand::Rotate(a)) => a.json,
        Command::Pool(
            PoolCommand::Disable(a)
            | PoolCommand::Enable(a)
            | PoolCommand::Drain(a)
            | PoolCommand::Check(a),
        ) => a.json,
        _ => false,
    }
}

/// A thread key as the server wants it: `TH-<positive number>`, upper-cased.
fn thread_key(key: &str) -> Result<String, CliError> {
    let key = key.to_ascii_uppercase();
    let valid = key.strip_prefix("TH-").is_some_and(|number| {
        !number.is_empty() && !number.starts_with('0') && number.bytes().all(|b| b.is_ascii_digit())
    });
    if valid {
        Ok(key)
    } else {
        Err(CliError::usage(
            "the thread key must be TH-<positive number>",
        ))
    }
}

/// Runs the command and returns what to print.
///
/// # Errors
/// [`CliError`] for a bad key, a transport failure or an error answer.
pub async fn remote(
    command: &Command,
    client: &Client,
    io: &mut Io,
) -> Result<(Shape, Value), CliError> {
    match command {
        Command::Thread(ThreadCommand::List(args)) => list(args, client).await,
        Command::Thread(ThreadCommand::Show(args)) => {
            let key = thread_key(&args.key)?;
            Ok((Shape::ThreadShow, thread(client, &key).await?))
        }
        Command::Thread(ThreadCommand::Usage(args)) => usage(args, client).await,
        Command::Thread(ThreadCommand::Brief(args)) => {
            // Inside a thread the token names the thread, so no key is sent.
            let arguments = match args.key.as_deref() {
                Some(key) => json!({"key": thread_key(key)?}),
                None => json!({}),
            };
            let brief = client.tool("threads.get_context", arguments).await?;
            Ok((Shape::ThreadBrief, brief))
        }
        Command::Thread(ThreadCommand::Start(args)) => start(args, client).await,
        Command::Thread(ThreadCommand::Resume(args)) => {
            lifecycle(client, &args.key, "resume", None).await
        }
        Command::Thread(ThreadCommand::Suspend(args)) => {
            lifecycle(client, &args.key, "suspend", None).await
        }
        Command::Thread(ThreadCommand::Finish(args)) => finish(args, client).await,
        Command::Thread(ThreadCommand::Handover(args)) => handover(args, client).await,
        Command::Thread(ThreadCommand::Logs(args)) => logs(args, client).await,
        Command::Pool(PoolCommand::List(_)) => {
            Ok((Shape::PoolList, json!({"items": buckets(client).await?})))
        }
        Command::Pool(PoolCommand::Show(args)) => pool_show(args, client).await,
        Command::Pool(PoolCommand::Add(args)) => pool_add(args, client, io).await,
        Command::Pool(PoolCommand::Rotate(args)) => pool_rotate(args, client, io).await,
        Command::Pool(PoolCommand::Disable(args)) => pool_action(args, "disable", client).await,
        Command::Pool(PoolCommand::Enable(args)) => pool_action(args, "enable", client).await,
        Command::Pool(PoolCommand::Drain(args)) => pool_action(args, "drain", client).await,
        Command::Pool(PoolCommand::Check(args)) => pool_action(args, "check", client).await,
        _ => Err(CliError::failure("not a threads command")),
    }
}

/// A POST with a fresh idempotency key.
async fn post(client: &Client, path: &str, body: Option<&Value>) -> Result<Value, CliError> {
    let headers = [("Idempotency-Key".to_owned(), idempotency_key()?)];
    client.api(&Method::POST, path, &headers, body).await
}

/// `T-<positive number>`, upper-cased.
fn task_key(key: &str) -> Result<String, CliError> {
    let key = key.trim().to_ascii_uppercase();
    let valid = key.strip_prefix("T-").is_some_and(|number| {
        !number.is_empty() && !number.starts_with('0') && number.bytes().all(|b| b.is_ascii_digit())
    });
    if valid {
        Ok(key)
    } else {
        Err(CliError::usage("the task must be T-<positive number>"))
    }
}

async fn start(args: &StartArgs, client: &Client) -> Result<(Shape, Value), CliError> {
    if args.branch.is_some() && args.base_branch.is_some() {
        return Err(CliError::usage(
            "--branch and --base-branch cannot be used together",
        ));
    }
    let message = args
        .message
        .as_deref()
        .map(str::trim)
        .filter(|g| !g.is_empty());
    let mut body = Map::new();
    if let Some(message) = message {
        body.insert("message".to_owned(), json!(message));
    }
    if let Some(title) = &args.title {
        body.insert("title".to_owned(), json!(title));
    }
    if let Some(task) = &args.task {
        body.insert("task".to_owned(), json!(task_key(task)?));
    }
    if let Some(agent) = &args.agent {
        body.insert("agent".to_owned(), json!(agent));
    }
    if let Some(model) = &args.model {
        body.insert("model".to_owned(), json!(model));
    }
    if args.ask {
        body.insert("autonomy".to_owned(), json!("ask"));
    }
    if let Some(size) = &args.size {
        body.insert("size".to_owned(), json!(size));
    }
    // The global `--project` / WRAPT_PROJECT: a slug or name is matched among the caller's
    // projects; absent, the server's default applies.
    if let Some(project) = client.project() {
        let slug = crate::projects::resolve(client, project).await?;
        body.insert("project".to_owned(), json!(slug));
    }
    if let Some(branch) = &args.branch {
        body.insert("branch".to_owned(), json!(branch));
    }
    if let Some(base) = &args.base_branch {
        body.insert("base_branch".to_owned(), json!(base));
    }
    if args.private {
        body.insert("private".to_owned(), json!(true));
    }
    let created = match post(
        client,
        "/api/v1/threads",
        Some(&Value::Object(body.clone())),
    )
    .await
    {
        // An older server does not know `message` (the body denies unknown fields): the same
        // request with `goal`, once, under a fresh idempotency key.
        Err(error) if message.is_some() && rejects_message_field(&error) => {
            if let Some(text) = body.remove("message") {
                body.insert("goal".to_owned(), text);
            }
            post(client, "/api/v1/threads", Some(&Value::Object(body))).await?
        }
        other => other?,
    };
    Ok((Shape::ThreadAction, created))
}

/// Whether the problem is the JSON extractor's unknown-field rejection of exactly the top-level
/// `message` field (`code` `unknown_field`, an error at `/message`). Any other failure, a real
/// validation error of the message included, is not it.
fn rejects_message_field(error: &CliError) -> bool {
    error.body.get("code").and_then(Value::as_str) == Some("unknown_field")
        && error
            .body
            .get("errors")
            .and_then(Value::as_array)
            .is_some_and(|errors| {
                errors.iter().any(|e| {
                    e.get("pointer").and_then(Value::as_str) == Some("/message")
                        && e.get("code").and_then(Value::as_str) == Some("unknown_field")
                })
            })
}

async fn lifecycle(
    client: &Client,
    key: &str,
    verb: &str,
    body: Option<&Value>,
) -> Result<(Shape, Value), CliError> {
    let key = thread_key(key)?;
    let done = post(client, &format!("/api/v1/threads/{key}:{verb}"), body).await?;
    Ok((Shape::ThreadAction, done))
}

async fn finish(args: &FinishArgs, client: &Client) -> Result<(Shape, Value), CliError> {
    let mut body = Map::new();
    if let Some(result) = &args.result {
        body.insert("result".to_owned(), json!(result));
    }
    if args.force {
        body.insert("force".to_owned(), json!(true));
    }
    lifecycle(client, &args.key, "finish", Some(&Value::Object(body))).await
}

/// Whether `text` is a UUID in its 36-character form.
fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

async fn handover(args: &HandoverArgs, client: &Client) -> Result<(Shape, Value), CliError> {
    let key = thread_key(&args.key)?;
    let to = args.to.trim();
    let id = if is_uuid(to) {
        to.to_ascii_lowercase()
    } else {
        let handle = to.trim_start_matches('@').to_ascii_lowercase();
        let valid = !handle.is_empty()
            && handle.len() <= 64
            && handle
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if !valid {
            return Err(CliError::usage(
                "--to is a handle such as @ada or a user id",
            ));
        }
        let person = client
            .api(&Method::GET, &format!("/api/v1/users/@{handle}"), &[], None)
            .await?;
        person
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| CliError::failure("the server answered a person without an id"))?
            .to_owned()
    };
    let done = post(
        client,
        &format!("/api/v1/threads/{key}:handover"),
        Some(&json!({"to": id})),
    )
    .await?;
    Ok((Shape::ThreadHandover, done))
}

async fn logs(args: &ThreadLogsArgs, client: &Client) -> Result<(Shape, Value), CliError> {
    let key = thread_key(&args.key)?;
    let mut query = Vec::new();
    if let Some(from) = args.from {
        query.push(format!("from={from}"));
    }
    if let Some(limit) = args.limit {
        query.push(format!("limit={limit}"));
    }
    let query = if query.is_empty() {
        String::new()
    } else {
        format!("?{}", query.join("&"))
    };
    let page = client
        .api(
            &Method::GET,
            &format!("/api/v1/threads/{key}/events{query}"),
            &[],
            None,
        )
        .await?;
    Ok((Shape::ThreadLogs, page))
}

/// The thread's page in the web app; prints the address and opens the browser unless `--print`.
///
/// # Errors
/// [`CliError`] for a bad key or a browser that will not start.
pub fn open(
    args: &OpenArgs,
    env: &crate::Env,
    io: &mut Io,
    server: &Server,
) -> Result<(), CliError> {
    use std::io::Write as _;
    let key = thread_key(&args.key)?;
    let url = format!("{}/threads/{key}", server.origin);
    let _ = io.out.write_all(format!("{url}\n").as_bytes());
    if !args.print {
        env.browser
            .open(&url)
            .map_err(|e| CliError::failure(format!("cannot open the browser: {e}")))?;
    }
    Ok(())
}

// ---- the pool ----

async fn buckets(client: &Client) -> Result<Value, CliError> {
    // The API answers a bare array; callers wrap it as `items` where they print a list.
    client
        .api(&Method::GET, "/api/v1/threads/pool/buckets", &[], None)
        .await
}

/// The bucket whose id or label is `wanted`.
async fn find_bucket(client: &Client, wanted: &str) -> Result<Value, CliError> {
    let all = buckets(client).await?;
    all.as_array()
        .into_iter()
        .flatten()
        .find(|b| {
            b.get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| id.eq_ignore_ascii_case(wanted))
                || b.get("label").and_then(Value::as_str) == Some(wanted)
        })
        .cloned()
        .ok_or_else(|| {
            CliError::new(
                "not_found",
                format!("no bucket `{wanted}` in the pool"),
                false,
                Some("`wrapt pool list` shows the buckets you can see."),
            )
        })
}

async fn pool_show(args: &PoolShowArgs, client: &Client) -> Result<(Shape, Value), CliError> {
    Ok((Shape::PoolShow, find_bucket(client, &args.bucket).await?))
}

fn bucket_id(id: &str) -> Result<String, CliError> {
    if is_uuid(id.trim()) {
        Ok(id.trim().to_ascii_lowercase())
    } else {
        Err(CliError::usage(
            "the bucket id is a UUID (see `pool list --json`)",
        ))
    }
}

async fn pool_action(
    args: &PoolIdArgs,
    verb: &str,
    client: &Client,
) -> Result<(Shape, Value), CliError> {
    let id = bucket_id(&args.id)?;
    let bucket = post(
        client,
        &format!("/api/v1/threads/pool/buckets/{id}:{verb}"),
        None,
    )
    .await?;
    Ok((Shape::PoolAction, bucket))
}

/// The seat secret from a file or stdin, without surrounding whitespace.
fn read_secret(file: Option<&str>, io: &mut Io) -> Result<String, CliError> {
    let missing = || {
        CliError::usage(
            "a seat secret is required: pipe it on stdin or use --credential-file (never an argument)",
        )
    };
    let mut text = String::new();
    match file {
        Some(path) => {
            text = std::fs::read_to_string(path).map_err(|e| {
                CliError::usage(format!(
                    "cannot read the credential file `{path}`: {}",
                    e.kind()
                ))
            })?;
        }
        None => {
            io.input
                .read_to_string(&mut text)
                .map_err(|e| CliError::usage(format!("cannot read stdin: {}", e.kind())))?;
        }
    }
    let secret = text.trim();
    if secret.is_empty() {
        return Err(missing());
    }
    Ok(secret.to_owned())
}

fn credential_type(given: Option<&str>, provider: &str) -> &'static str {
    match given {
        Some("codex_auth_json") => "codex_auth_json",
        Some(_) => "claude_oauth_token",
        None if provider == "openai" => "codex_auth_json",
        None => "claude_oauth_token",
    }
}

async fn pool_add(
    args: &PoolAddArgs,
    client: &Client,
    io: &mut Io,
) -> Result<(Shape, Value), CliError> {
    let holder = match args.holder.as_deref() {
        Some(h) if is_uuid(h.trim()) => Some(h.trim().to_ascii_lowercase()),
        Some(_) => return Err(CliError::usage("--holder is a user id (UUID)")),
        None => None,
    };
    let secret = read_secret(args.credential_file.as_deref(), io)?;
    let mut body = Map::new();
    body.insert("label".to_owned(), json!(args.label));
    body.insert("provider".to_owned(), json!(args.provider));
    if let Some(plan) = &args.plan {
        body.insert("plan".to_owned(), json!(plan));
    }
    body.insert("sharing".to_owned(), json!(args.sharing));
    if let Some(holder) = holder {
        body.insert("holder_id".to_owned(), json!(holder));
    }
    if let Some(slots) = args.slots {
        body.insert("slots".to_owned(), json!(slots));
    }
    let created = post(
        client,
        "/api/v1/threads/pool/buckets",
        Some(&Value::Object(body)),
    )
    .await?;
    let id = created
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| CliError::failure("the server answered a bucket without an id"))?
        .to_owned();
    let kind = credential_type(args.credential_type.as_deref(), &args.provider);
    match set_credential(client, &id, kind, &secret).await {
        Ok(bucket) => Ok((Shape::PoolAction, bucket)),
        Err(mut error) => {
            if error.body.get("hint").is_some_and(Value::is_null) {
                error.body["hint"] = json!(format!(
                    "The bucket {id} was created without a credential; add one with `wrapt pool rotate {id}`."
                ));
            }
            Err(error)
        }
    }
}

async fn set_credential(
    client: &Client,
    id: &str,
    kind: &str,
    secret: &str,
) -> Result<Value, CliError> {
    post(
        client,
        &format!("/api/v1/threads/pool/buckets/{id}/credential"),
        Some(&json!({"credential_type": kind, "secret": secret})),
    )
    .await
}

async fn pool_rotate(
    args: &PoolRotateArgs,
    client: &Client,
    io: &mut Io,
) -> Result<(Shape, Value), CliError> {
    let id = bucket_id(&args.id)?;
    let secret = read_secret(args.credential_file.as_deref(), io)?;
    let kind = match args.credential_type.as_deref() {
        Some(kind) => credential_type(Some(kind), ""),
        None => {
            let bucket = find_bucket(client, &id).await?;
            let provider = bucket.get("provider").and_then(Value::as_str).unwrap_or("");
            credential_type(None, provider)
        }
    };
    let bucket = set_credential(client, &id, kind, &secret).await?;
    Ok((Shape::PoolAction, bucket))
}

async fn thread(client: &Client, key: &str) -> Result<Value, CliError> {
    client
        .api(&Method::GET, &format!("/api/v1/threads/{key}"), &[], None)
        .await
}

async fn list(args: &ThreadListArgs, client: &Client) -> Result<(Shape, Value), CliError> {
    let query = args
        .group
        .map_or_else(String::new, |g| format!("?group={}", g.as_str()));
    let page = client
        .api(&Method::GET, &format!("/api/v1/threads{query}"), &[], None)
        .await?;
    Ok((Shape::ThreadList, page))
}

async fn usage(args: &ThreadViewArgs, client: &Client) -> Result<(Shape, Value), CliError> {
    let key = thread_key(&args.key)?;
    let detail = thread(client, &key).await?;
    let usage = detail.get("usage").cloned().unwrap_or(Value::Null);
    Ok((
        Shape::ThreadUsage,
        json!({
            "thread": key,
            "models": usage.get("models").cloned().unwrap_or_else(|| json!([])),
            "machine_seconds": usage.get("machine_seconds").cloned().unwrap_or(json!(0)),
        }),
    ))
}

// ---- tables ----

/// `1h 30m`, `45m` or `20s`.
fn duration(seconds: i64) -> String {
    let (h, m) = (seconds / 3600, seconds % 3600 / 60);
    match (h, m) {
        (0, 0) => format!("{seconds}s"),
        (0, m) => format!("{m}m"),
        (h, m) => format!("{h}h {m}m"),
    }
}

/// `42%` or `11.5%`; empty when the provider does not report it.
fn percent(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_f64)
        .map_or_else(String::new, |p| format!("{p}%"))
}

/// The table of a threads shape, `None` for a shape that is not ours.
#[must_use]
pub fn table(shape: Shape, value: &Value) -> Option<String> {
    match shape {
        Shape::ThreadList => Some(columns(
            value.get("items")?.as_array()?,
            &[
                ("KEY", "key"),
                ("STATUS", "status"),
                ("AGENT", "agent"),
                ("TASK", "task.ref"),
                ("UPDATED", "updated_at"),
                ("TITLE", "title"),
            ],
        )),
        Shape::ThreadShow => Some(show(value)),
        Shape::ThreadUsage => {
            let models = value.get("models")?.as_array()?;
            let mut out = columns(
                models,
                &[
                    ("MODEL", "model"),
                    ("INPUT", "input"),
                    ("CACHE_READ", "cache_read"),
                    ("CACHE_WRITE", "cache_write"),
                    ("OUTPUT", "output"),
                ],
            );
            let seconds = value.get("machine_seconds").and_then(Value::as_i64)?;
            out.push_str(&format!("\nmachine time: {}", duration(seconds)));
            Some(out)
        }
        Shape::ThreadBrief => {
            let text = value.get("context_md")?.as_str()?;
            Some(text.trim_end_matches('\n').to_owned())
        }
        Shape::PoolList => {
            let rows: Vec<Vec<String>> = value
                .get("items")?
                .as_array()?
                .iter()
                .map(|b| {
                    vec![
                        cell(b.get("label")),
                        cell(b.get("provider")),
                        cell(b.get("plan")),
                        cell(b.get("status")),
                        format!(
                            "{}/{}",
                            b.get("in_use").and_then(Value::as_i64).unwrap_or(0),
                            b.get("slots").and_then(Value::as_i64).unwrap_or(0)
                        ),
                        percent(b.get("five_hour_pct")),
                        percent(b.get("weekly_pct")),
                    ]
                })
                .collect();
            Some(align(
                &["LABEL", "PROVIDER", "PLAN", "STATUS", "SLOTS", "5H", "WEEK"].map(str::to_owned),
                &rows,
            ))
        }
        Shape::ThreadAction => Some(thread_line(value, "")),
        Shape::ThreadHandover => Some(thread_line(value, " handover requested")),
        Shape::ThreadLogs => Some(logs_table(value)?),
        Shape::PoolShow => Some(pool_show_table(value)),
        Shape::PoolAction => Some(format!(
            "{} {}",
            cell(value.get("label")),
            cell(value.get("status"))
        )),
        _ => None,
    }
}

/// `TH-5 running`, `TH-6 queued (position 2)` or, with `note`, `TH-1 handover requested`.
fn thread_line(thread: &Value, note: &str) -> String {
    let mut line = cell(thread.get("key"));
    if note.is_empty() {
        line.push(' ');
        line.push_str(&cell(thread.get("status")));
        if let Some(position) = thread.get("queue_position").and_then(Value::as_u64) {
            line.push_str(&format!(" (position {position})"));
        }
    } else {
        line.push_str(note);
    }
    line
}

/// The clock part of an RFC 3339 time, or the text itself.
fn clock(at: &str) -> String {
    at.get(11..19).unwrap_or(at).to_owned()
}

/// A short text for an event row.
fn event_text(data: Option<&Value>) -> String {
    let Some(data) = data else {
        return String::new();
    };
    let named = ["text", "message", "title", "summary", "name", "code"]
        .iter()
        .find_map(|k| data.get(k).and_then(Value::as_str))
        .map(str::to_owned);
    let text = named.unwrap_or_else(|| cell(Some(data)));
    let text = text.lines().next().unwrap_or("").trim().to_owned();
    if text.chars().count() > 100 {
        let cut: String = text.chars().take(99).collect();
        format!("{cut}…")
    } else {
        text
    }
}

fn logs_table(page: &Value) -> Option<String> {
    let rows: Vec<Vec<String>> = page
        .get("events")?
        .as_array()?
        .iter()
        .map(|e| {
            vec![
                cell(e.get("seq")),
                clock(&cell(e.get("at"))),
                cell(e.get("kind")),
                event_text(e.get("data")),
            ]
        })
        .collect();
    let mut out = align(&["SEQ", "TIME", "KIND", "TEXT"].map(str::to_owned), &rows);
    if let Some(next) = page.get("next_from").and_then(Value::as_u64) {
        out.push_str(&format!("\nnext: --from {next}"));
    }
    Some(out)
}

fn pool_show_table(bucket: &Value) -> String {
    let mut rows: Vec<Vec<String>> = [
        ("label", "label"),
        ("id", "id"),
        ("provider", "provider"),
        ("plan", "plan"),
        ("sharing", "sharing"),
        ("status", "status"),
    ]
    .iter()
    .filter_map(|(label, p)| {
        let c = cell(path(bucket, p));
        (!c.is_empty()).then(|| vec![(*label).to_owned(), c])
    })
    .collect();
    rows.push(vec![
        "slots".to_owned(),
        format!(
            "{}/{} in use",
            bucket.get("in_use").and_then(Value::as_i64).unwrap_or(0),
            bucket.get("slots").and_then(Value::as_i64).unwrap_or(0)
        ),
    ]);
    for (label, key) in [("5h", "five_hour_pct"), ("week", "weekly_pct")] {
        let c = percent(bucket.get(key));
        if !c.is_empty() {
            rows.push(vec![label.to_owned(), c]);
        }
    }
    if let Some(credential) = bucket.get("credential").filter(|c| !c.is_null()) {
        rows.push(vec![
            "credential".to_owned(),
            format!(
                "{} {}",
                cell(credential.get("credential_type")),
                cell(credential.get("fingerprint"))
            ),
        ]);
    }
    for holder in bucket
        .get("holders")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        rows.push(vec![
            "held by".to_owned(),
            format!("{} {}", cell(holder.get("ref")), cell(holder.get("title"))),
        ]);
    }
    align(&["field".to_owned(), "value".to_owned()], &rows)
}

fn show(thread: &Value) -> String {
    let mut rows: Vec<Vec<String>> = [
        ("key", "key"),
        ("title", "title"),
        ("status", "status"),
        ("agent", "agent"),
        ("model", "model"),
        ("driver", "driver"),
        ("task", "task.ref"),
        ("goal", "goal"),
        ("result", "result"),
        ("created", "created_at"),
        ("updated", "updated_at"),
    ]
    .iter()
    .filter_map(|(label, p)| {
        let c = cell(path(thread, p));
        (!c.is_empty()).then(|| vec![(*label).to_owned(), c])
    })
    .collect();
    if let Some(project) = thread.get("project").filter(|p| p.is_object()) {
        let archived = project.get("archived").and_then(Value::as_bool) == Some(true);
        rows.push(vec![
            "project".to_owned(),
            if archived {
                format!("{} (archived)", cell(project.get("name")))
            } else {
                cell(project.get("name"))
            },
        ]);
    }
    for repo in thread
        .get("repos")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        rows.push(vec![
            "repo".to_owned(),
            format!("{} ({})", cell(repo.get("repo")), cell(repo.get("branch"))),
        ]);
    }
    for pr in thread
        .get("pull_requests")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        rows.push(vec![
            "pr".to_owned(),
            format!(
                "{}#{} {} {}",
                cell(pr.get("repo")),
                cell(pr.get("number")),
                cell(pr.get("state")),
                cell(pr.get("url"))
            ),
        ]);
    }
    align(&["field".to_owned(), "value".to_owned()], &rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_canonical_or_refused() {
        assert_eq!(thread_key("th-12").unwrap(), "TH-12");
        for bad in ["", "12", "TH-", "TH-0", "TH-007", "TH-1a", "T-1", "TH-1/x"] {
            assert!(thread_key(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn durations_read_as_a_person_would() {
        assert_eq!(duration(20), "20s");
        assert_eq!(duration(2700), "45m");
        assert_eq!(duration(5400), "1h 30m");
        assert_eq!(duration(7200), "2h 0m");
    }
}
