//! `runner list|show|add|enable|disable|set-default` (OS4b G5, ADR-0117 section 5): the runner
//! profile admin API at `/api/v1/admin/runners`.
//!
//! No flag takes a secret value. A secret is a reference (`env:NAME`, `file:NAME` or
//! `store:NAME`) that the
//! control plane resolves itself; a value that looks inline is refused before any request, and
//! nothing the person typed for a refused argument is echoed back. The server answers `403` to a
//! person who is not an administrator, which exits 5.

use reqwest::Method;
use serde_json::{Map, Value, json};

use crate::Io;
use crate::cli::{
    Command, RunnerAddArgs, RunnerEnableArgs, RunnerNameArgs, RunnerSecretDeleteArgs,
    RunnerSecretListArgs, RunnerSecretSetArgs, RunnerSetDefaultArgs,
};
use crate::exit::CliError;
use crate::http::Client;
use crate::idempotency_key;
use crate::output::{Shape, align, cell};
use crate::runner::{RunnerCommand, RunnerSecretCommand};

const BASE: &str = "/api/v1/admin/runners";

/// Whether the command asked for JSON with `--json`.
#[must_use]
pub fn wants_json(command: &Command) -> bool {
    match command {
        Command::Runner(RunnerCommand::List(a)) => a.json,
        Command::Runner(RunnerCommand::Show(a) | RunnerCommand::Disable(a)) => a.json,
        Command::Runner(RunnerCommand::Add(a)) => a.json,
        Command::Runner(RunnerCommand::Enable(a)) => a.json,
        Command::Runner(RunnerCommand::SetDefault(a)) => a.json,
        Command::Runner(RunnerCommand::Secret(RunnerSecretCommand::Set(a))) => a.json,
        Command::Runner(RunnerCommand::Secret(RunnerSecretCommand::List(a))) => a.json,
        Command::Runner(RunnerCommand::Secret(RunnerSecretCommand::Delete(a))) => a.json,
        _ => false,
    }
}

/// Runs the command. `project` is the global `--project` flag only, never the environment, so
/// a stray `WRAPT_PROJECT` cannot turn an instance default into a project one.
///
/// # Errors
/// [`CliError`] for a bad argument, a transport failure or an error answer.
pub async fn run(
    command: &RunnerCommand,
    project: Option<&str>,
    client: &Client,
    io: &mut Io,
) -> Result<(Shape, Value), CliError> {
    match command {
        RunnerCommand::Secret(command) => secret(command, client, io).await,
        RunnerCommand::List(_) => Ok((
            Shape::RunnerList,
            client.api(&Method::GET, BASE, &[], None).await?,
        )),
        RunnerCommand::Show(args) => show(args, client).await,
        RunnerCommand::Add(args) => add(args, client).await,
        RunnerCommand::Enable(args) => enable(args, client).await,
        RunnerCommand::Disable(args) => {
            let name = valid_name(&args.name)?;
            let profile = post(client, &format!("{BASE}/{name}:disable"), None).await?;
            Ok((Shape::RunnerAction, profile))
        }
        RunnerCommand::SetDefault(args) => set_default(args, project, client).await,
        RunnerCommand::Conformance(_)
        | RunnerCommand::ServeFake
        | RunnerCommand::Host(_)
        | RunnerCommand::Test(_)
        | RunnerCommand::Doctor(_)
        | RunnerCommand::Lima(_)
        | RunnerCommand::Remote(_) => Err(CliError::failure("not a remote command")),
    }
}

async fn post(client: &Client, path: &str, body: Option<&Value>) -> Result<Value, CliError> {
    let headers = [("Idempotency-Key".to_owned(), idempotency_key()?)];
    client.api(&Method::POST, path, &headers, body).await
}

// ---- secret ----

async fn secret(
    command: &RunnerSecretCommand,
    client: &Client,
    io: &mut Io,
) -> Result<(Shape, Value), CliError> {
    match command {
        RunnerSecretCommand::Set(args) => secret_set(args, client, io).await,
        RunnerSecretCommand::List(args) => secret_list(args, client).await,
        RunnerSecretCommand::Delete(args) => secret_delete(args, client).await,
    }
}

/// A secret name as the server wants it: a lowercase slug of 1 to 64 characters from
/// `[a-z0-9_-]`, starting with a letter or a digit (the rule of `store:NAME`).
pub(crate) fn valid_secret_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn secret_name(name: &str) -> Result<&str, CliError> {
    if valid_secret_name(name) {
        Ok(name)
    } else {
        Err(CliError::usage(
            "a secret name is lowercase letters, digits, `_` and `-`, starting with a letter or a digit, up to 64 characters",
        ))
    }
}

/// The value from a file or stdin: the trailing line end is dropped, an empty value is refused.
/// Neither the value nor any part of it is put in an error.
fn read_value(file: Option<&str>, io: &mut Io) -> Result<String, CliError> {
    let mut text = String::new();
    match file {
        Some(path) => {
            text = std::fs::read_to_string(path).map_err(|e| {
                CliError::usage(format!("cannot read the value file `{path}`: {}", e.kind()))
            })?;
        }
        None => {
            io.input
                .read_to_string(&mut text)
                .map_err(|e| CliError::usage(format!("cannot read stdin: {}", e.kind())))?;
        }
    }
    let value = text.trim_end_matches(['\n', '\r']);
    if value.trim().is_empty() {
        return Err(CliError::usage(
            "a value is required: pipe it on stdin or use --value-file (never an argument)",
        ));
    }
    Ok(value.to_owned())
}

/// A refused step-up: only a browser session can pass it (ADR-0009), never a command-line token.
fn step_up_hint(mut error: CliError) -> CliError {
    if error.exit == 3 && error.body.get("hint").is_none_or(Value::is_null) {
        error.body["hint"] = json!(
            "Changing a runner secret needs an administrator's browser session with a sign-in in the last 15 minutes; a command-line token cannot do it (ADR-0009). See docs/runner-author-guide.md, Runner secrets."
        );
    }
    error
}

async fn secret_set(
    args: &RunnerSecretSetArgs,
    client: &Client,
    io: &mut Io,
) -> Result<(Shape, Value), CliError> {
    let profile = valid_name(&args.profile)?;
    let name = secret_name(&args.name)?;
    let value = read_value(args.value_file.as_deref(), io)?;
    client
        .api(
            &Method::PATCH,
            &format!("{BASE}/{profile}/secrets/{name}"),
            &[],
            Some(&json!({"value": value})),
        )
        .await
        .map_err(step_up_hint)?;
    Ok((
        Shape::RunnerSecretAction,
        json!({"profile": profile, "name": name, "status": "set"}),
    ))
}

async fn secret_list(
    args: &RunnerSecretListArgs,
    client: &Client,
) -> Result<(Shape, Value), CliError> {
    let profile = valid_name(&args.profile)?;
    let names = client
        .api(
            &Method::GET,
            &format!("{BASE}/{profile}/secrets"),
            &[],
            None,
        )
        .await?;
    Ok((Shape::RunnerSecrets, names))
}

async fn secret_delete(
    args: &RunnerSecretDeleteArgs,
    client: &Client,
) -> Result<(Shape, Value), CliError> {
    let profile = valid_name(&args.profile)?;
    let name = secret_name(&args.name)?;
    client
        .api(
            &Method::DELETE,
            &format!("{BASE}/{profile}/secrets/{name}"),
            &[],
            None,
        )
        .await
        .map_err(step_up_hint)?;
    Ok((
        Shape::RunnerSecretAction,
        json!({"profile": profile, "name": name, "status": "deleted"}),
    ))
}

/// A profile name as the server wants it: lowercase letters, digits and `-`, starting with a
/// letter, up to 40.
pub(crate) fn valid_name(name: &str) -> Result<&str, CliError> {
    let ok = name.len() <= 40
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(name)
    } else {
        Err(CliError::usage(
            "a runner name is lowercase letters, digits and `-`, starting with a letter, up to 40 characters",
        ))
    }
}

async fn show(args: &RunnerNameArgs, client: &Client) -> Result<(Shape, Value), CliError> {
    let name = valid_name(&args.name)?;
    let profile = client
        .api(&Method::GET, &format!("{BASE}/{name}"), &[], None)
        .await?;
    Ok((Shape::RunnerShow, profile))
}

async fn enable(args: &RunnerEnableArgs, client: &Client) -> Result<(Shape, Value), CliError> {
    let name = valid_name(&args.name)?;
    let profile = post(
        client,
        &format!("{BASE}/{name}:enable"),
        Some(&json!({"acknowledge": args.acknowledge})),
    )
    .await
    .map_err(|e| acknowledge_hint(e, name))?;
    Ok((Shape::RunnerAction, profile))
}

/// A refusal to enable a shared profile points at `--acknowledge`.
fn acknowledge_hint(mut error: CliError, name: &str) -> CliError {
    if error.exit == 6 && error.body.get("hint").is_none_or(Value::is_null) {
        error.body["hint"] = json!(format!(
            "A shared profile needs an acknowledgement: `wrapt runner enable {name} --acknowledge`."
        ));
    }
    error
}

async fn set_default(
    args: &RunnerSetDefaultArgs,
    project: Option<&str>,
    client: &Client,
) -> Result<(Shape, Value), CliError> {
    let name = match (&args.name, args.none) {
        (Some(name), false) => Some(valid_name(name)?),
        (None, true) => None,
        _ => return Err(CliError::usage("give a profile name or --none")),
    };
    match project.filter(|p| !p.is_empty()) {
        Some(project) => {
            let mut result = post(
                client,
                &format!("{BASE}:setProjectDefault"),
                Some(&json!({"project": project, "name": name})),
            )
            .await?;
            // The slug the person typed, for the table; the rest is the server's document.
            result["project_slug"] = json!(project);
            Ok((Shape::RunnerAction, result))
        }
        None => Ok((
            Shape::RunnerAction,
            post(
                client,
                &format!("{BASE}:setDefault"),
                Some(&json!({"name": name})),
            )
            .await?,
        )),
    }
}

// ---- add ----

async fn add(args: &RunnerAddArgs, client: &Client) -> Result<(Shape, Value), CliError> {
    let name = valid_name(&args.name)?;
    if args.acknowledge && !args.enable {
        return Err(CliError::usage(
            "--acknowledge goes with --enable; use `wrapt runner enable NAME --acknowledge` later",
        ));
    }
    let mut config = Map::new();
    for pair in &args.config {
        let (key, value) = config_pair(pair)?;
        config.insert(key, value);
    }
    let mut refs = Map::new();
    for pair in &args.secret_ref {
        let (setting, reference) = secret_ref(pair)?;
        refs.insert(setting, json!(reference));
    }
    let mut body = json!({
        "name": name,
        "kind": args.kind,
        "config": config,
        "secret_refs": refs,
        "enabled": false,
    });
    if let Some(who) = &args.allowed_for {
        body["allowed_for"] = allowed_for(who)?;
    }
    let created = post(client, BASE, Some(&body)).await?;
    if !args.enable {
        return Ok((Shape::RunnerAction, created));
    }
    let enabled = post(
        client,
        &format!("{BASE}/{name}:enable"),
        Some(&json!({"acknowledge": args.acknowledge})),
    )
    .await
    .map_err(|mut e| {
        if e.body.get("hint").is_none_or(Value::is_null) {
            e.body["hint"] = json!(format!(
                "The profile {name} was created disabled; enable it with `wrapt runner enable {name} --acknowledge`."
            ));
        }
        e
    })?;
    Ok((Shape::RunnerAction, enabled))
}

/// `who` is `everyone`, `admins` or user ids separated by commas.
fn allowed_for(who: &str) -> Result<Value, CliError> {
    match who {
        "everyone" | "admins" => Ok(json!({"mode": who, "users": []})),
        _ => {
            let users: Vec<String> = who
                .split(',')
                .map(|id| id.trim().to_ascii_lowercase())
                .collect();
            if users.iter().all(|id| is_uuid(id)) {
                Ok(json!({"mode": "listed", "users": users}))
            } else {
                Err(CliError::usage(
                    "--allowed-for is `everyone`, `admins` or user ids (UUIDs) separated by commas",
                ))
            }
        }
    }
}

fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

const SECRET_WORDS: [&str; 7] = [
    "secret",
    "token",
    "password",
    "passwd",
    "credential",
    "api_key",
    "private_key",
];
const SECRET_PREFIXES: [&str; 6] = ["sk-", "ghp_", "github_pat_", "hrn_pat_", "xox", "AKIA"];

/// A `key=value` setting. A key or value that looks like a secret is refused, and what was typed
/// is never echoed.
fn config_pair(pair: &str) -> Result<(String, Value), CliError> {
    let refuse = || {
        CliError::usage(
            "that --config looks like a secret; pass a secret by reference with --secret-ref setting=env:NAME, setting=file:NAME or setting=store:NAME",
        )
    };
    let Some((key, value)) = pair.split_once('=') else {
        return Err(CliError::usage("--config is key=value"));
    };
    let lower = key.to_ascii_lowercase();
    let key_ok = !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.');
    if !key_ok {
        return Err(CliError::usage(
            "a --config key is letters, digits, `_`, `-` and `.`",
        ));
    }
    let userinfo = value
        .split_once("://")
        .is_some_and(|(_, rest)| rest.split('/').next().is_some_and(|a| a.contains('@')));
    if SECRET_WORDS.iter().any(|w| lower.contains(w))
        || SECRET_PREFIXES.iter().any(|p| value.starts_with(p))
        || value.contains("-----BEGIN")
        || userinfo
    {
        return Err(refuse());
    }
    let parsed = match value {
        "true" => json!(true),
        "false" => json!(false),
        v => v.parse::<i64>().map_or_else(|_| json!(v), |n| json!(n)),
    };
    Ok((key.to_owned(), parsed))
}

/// A `setting=env:NAME`, `setting=file:NAME` or `setting=store:NAME` reference; anything else is refused without
/// echoing it.
fn secret_ref(pair: &str) -> Result<(String, String), CliError> {
    let refuse = || {
        CliError::usage(
            "--secret-ref is setting=env:NAME, setting=file:NAME or setting=store:NAME (a reference the control plane resolves); a secret value is never accepted",
        )
    };
    let (setting, reference) = pair.split_once('=').ok_or_else(refuse)?;
    let setting_ok = setting.starts_with(|c: char| c.is_ascii_lowercase())
        && setting
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    let name_ok = |name: &str, first: fn(char) -> bool| {
        name.starts_with(first)
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
            && !name.contains("..")
    };
    let ref_ok = match reference.split_once(':') {
        Some(("env", name)) => {
            name_ok(name, |c| c.is_ascii_alphabetic() || c == '_') && !name.contains(['.', '-'])
        }
        Some(("file", name)) => name_ok(name, |c| c.is_ascii_alphanumeric() || c == '_'),
        Some(("store", name)) => valid_secret_name(name),
        _ => false,
    };
    if setting_ok && ref_ok {
        Ok((setting.to_owned(), reference.to_owned()))
    } else {
        Err(refuse())
    }
}

// ---- tables ----

fn yes_no(value: Option<&Value>) -> String {
    match value.and_then(Value::as_bool) {
        Some(true) => "yes".to_owned(),
        Some(false) => "no".to_owned(),
        None => "-".to_owned(),
    }
}

fn dash(text: String) -> String {
    if text.is_empty() {
        "-".to_owned()
    } else {
        text
    }
}

fn status(profile: &Value) -> String {
    let enabled = profile.get("enabled").and_then(Value::as_bool) == Some(true);
    if enabled { "enabled" } else { "disabled" }.to_owned()
}

fn shared(profile: &Value) -> String {
    if profile.get("cross_thread").and_then(Value::as_str) != Some("shared") {
        return String::new();
    }
    if profile
        .get("acknowledgement_missing")
        .and_then(Value::as_bool)
        == Some(true)
    {
        "shared (not acknowledged)".to_owned()
    } else {
        "shared".to_owned()
    }
}

fn egress(profile: &Value) -> String {
    let badge = cell(profile.get("egress_badge"));
    if badge.is_empty() {
        "open".to_owned()
    } else {
        badge
    }
}

/// `key=value, ...` of an object, values as text.
fn pairs(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .map(|(k, v)| format!("{k}={}", cell(Some(v))))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

fn allowed(profile: &Value) -> String {
    let allowed = profile.get("allowed_for");
    match allowed.and_then(|a| a.get("mode")).and_then(Value::as_str) {
        Some("listed") => format!(
            "{} listed",
            allowed
                .and_then(|a| a.get("users"))
                .and_then(Value::as_array)
                .map_or(0, Vec::len)
        ),
        Some(mode) => mode.to_owned(),
        None => String::new(),
    }
}

/// The table of a runner shape, `None` for a shape that is not ours.
#[must_use]
pub fn table(shape: Shape, value: &Value) -> Option<String> {
    match shape {
        Shape::RunnerList => {
            let rows: Vec<Vec<String>> = value
                .get("items")?
                .as_array()?
                .iter()
                .map(|p| {
                    let caps = p.get("capabilities");
                    vec![
                        cell(p.get("name")),
                        cell(p.get("kind")),
                        status(p),
                        if p.get("is_default").and_then(Value::as_bool) == Some(true) {
                            "*".to_owned()
                        } else {
                            String::new()
                        },
                        dash(cell(caps.and_then(|c| c.get("isolation")))),
                        yes_no(caps.and_then(|c| c.get("snapshots"))),
                        egress(p),
                        shared(p),
                    ]
                })
                .collect();
            let mut out = align(
                &[
                    "NAME",
                    "KIND",
                    "STATUS",
                    "DEFAULT",
                    "ISOLATION",
                    "SNAPSHOTS",
                    "EGRESS",
                    "SHARED",
                ]
                .map(str::to_owned),
                &rows,
            );
            let default = value
                .get("instance_default")
                .and_then(Value::as_str)
                .unwrap_or("none");
            out.push_str(&format!("\ndefault: {default}"));
            Some(out)
        }
        Shape::RunnerShow => {
            let caps = value.get("capabilities");
            let cap = |key: &str| dash(cell(caps.and_then(|c| c.get(key))));
            let mut rows: Vec<(&str, String)> = vec![
                ("name", cell(value.get("name"))),
                ("kind", cell(value.get("kind"))),
                ("status", status(value)),
                (
                    "default",
                    if value.get("is_default").and_then(Value::as_bool) == Some(true) {
                        "yes".to_owned()
                    } else {
                        "no".to_owned()
                    },
                ),
                ("allowed for", allowed(value)),
                ("sharing", dash(shared(value))),
                ("isolation", cap("isolation")),
                ("persistence", cap("persistence")),
                ("snapshots", yes_no(caps.and_then(|c| c.get("snapshots")))),
                ("egress", egress(value)),
                ("reachability", cap("reachability")),
                ("console", cap("console")),
                ("config", dash(pairs(value.get("config")))),
                ("secret refs", dash(pairs(value.get("secret_refs")))),
            ];
            let backend = cell(value.get("backend_identity"));
            if !backend.is_empty() {
                rows.push(("backend", backend));
            }
            let rows: Vec<Vec<String>> = rows
                .into_iter()
                .map(|(k, v)| vec![k.to_owned(), v])
                .collect();
            Some(align(&["FIELD", "VALUE"].map(str::to_owned), &rows))
        }
        Shape::RunnerSecrets => {
            let rows: Vec<Vec<String>> = value
                .get("names")?
                .as_array()?
                .iter()
                .map(|n| vec![cell(Some(n))])
                .collect();
            Some(align(&["NAME".to_owned()], &rows))
        }
        Shape::RunnerSecretAction => Some(format!(
            "secret {} of {} {}",
            cell(value.get("name")),
            cell(value.get("profile")),
            cell(value.get("status"))
        )),
        Shape::RunnerAction => {
            if value.get("kind").is_some() {
                return Some(format!("{} {}", cell(value.get("name")), status(value)));
            }
            let name = value.get("name").and_then(Value::as_str).unwrap_or("none");
            Some(match value.get("project_slug").and_then(Value::as_str) {
                Some(project) => format!("default runner of project {project}: {name}"),
                None => format!("default runner: {name}"),
            })
        }
        _ => None,
    }
}
