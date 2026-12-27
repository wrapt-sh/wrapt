//! Shared steps of `wrapt runner lima setup` and `wrapt runner remote setup` (plan OS4g): running an
//! external tool without a shell, the step report, argument checks and `ensure_profile`, which
//! creates, leaves or updates the runner profile through the admin API.
//!
//! The binaries come from the `Env` (`LIMACTL`, `WRAPT_SSH`), never from `PATH` lookups the
//! tests would have to touch. Nothing here deletes or stops anything.

use std::io::Write as _;
use std::process::Stdio;

use reqwest::Method;
use serde_json::{Map, Value, json};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command as Process;

use crate::exit::CliError;
use crate::http::Client;
use crate::runner::RunnerCommand;
use crate::{Env, Io, idempotency_key};

const BASE: &str = "/api/v1/admin/runners";

/// What one external command printed.
#[derive(Debug)]
pub struct Ran {
    /// Whether it exited with 0.
    pub ok: bool,
    /// Standard output.
    pub stdout: String,
    /// Standard error.
    pub stderr: String,
}

/// Runs `binary args...` with `stdin` (or an empty one) and collects its output. The tool never
/// inherits our stdin, and it is killed when the future is dropped.
///
/// # Errors
/// [`CliError`] when the binary cannot be started.
pub async fn exec(binary: &str, args: &[&str], stdin: Option<&[u8]>) -> Result<Ran, CliError> {
    let mut command = Process::new(binary);
    command
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let start_error = |e: std::io::Error| {
        CliError::failure(format!("cannot run {binary}: {}", one_line(&e.to_string())))
    };
    let mut child = command.spawn().map_err(start_error)?;
    if let (Some(bytes), Some(mut pipe)) = (stdin, child.stdin.take()) {
        // A tool that exits early closes the pipe; its exit status tells the story.
        let _ = pipe.write_all(bytes).await;
        drop(pipe);
    }
    let output = child.wait_with_output().await.map_err(start_error)?;
    Ok(Ran {
        ok: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// A message on one line, for an error.
#[must_use]
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The steps taken, in order, and what to do next.
#[derive(Debug, Default)]
pub struct Steps {
    items: Vec<(String, String)>,
    next: Option<String>,
}

impl Steps {
    /// Records `step: result`.
    pub fn push(&mut self, step: &str, result: &str) {
        self.items.push((step.to_owned(), result.to_owned()));
    }

    /// Sets the next-step line.
    pub fn next(&mut self, text: impl Into<String>) {
        self.next = Some(text.into());
    }

    fn lines(&self) -> String {
        let mut text = String::new();
        for (step, result) in &self.items {
            text.push_str(&format!("{step}: {result}\n"));
        }
        if let Some(next) = &self.next {
            text.push_str(&format!("next: {next}\n"));
        }
        text
    }

    fn json(&self) -> Value {
        json!({
            "steps": self.items.iter()
                .map(|(step, result)| json!({"step": step, "result": result}))
                .collect::<Vec<_>>(),
            "next": self.next,
        })
    }
}

/// `--ports`: comma-separated TCP ports from 1 to 65535, possibly empty.
///
/// # Errors
/// A usage [`CliError`].
pub fn valid_ports(ports: &str) -> Result<&str, CliError> {
    let ok = ports.is_empty()
        || ports.split(',').all(|p| {
            !p.is_empty()
                && p.len() <= 5
                && p.bytes().all(|b| b.is_ascii_digit())
                && p.parse::<u32>().is_ok_and(|n| (1..=65535).contains(&n))
        });
    if ok {
        Ok(ports)
    } else {
        Err(CliError::usage(
            "--ports is comma-separated TCP ports from 1 to 65535, or empty",
        ))
    }
}

/// Printed once, on stderr, by `runner remote setup` while the SSH tunnel is being replaced.
const PAIRING_NOTICE: &str = "The SSH tunnel is being replaced by pairing: pair this host from Admin \u{2192} Runners \u{2192} Add a machine. The tunnel keeps working until the next release.";

/// Runs `lima setup` or `remote setup`, prints the steps and returns the result.
///
/// # Errors
/// [`CliError`] for a refused step, a failed tool or an error answer.
pub async fn run(
    command: &RunnerCommand,
    env: &Env,
    client: &Client,
    io: &mut Io,
) -> Result<(), CliError> {
    let mut steps = Steps::default();
    let (json, result) = match command {
        RunnerCommand::Lima(lima) => (
            lima.json(),
            crate::runner_lima::run(lima, env, client, &mut steps).await,
        ),
        RunnerCommand::Remote(remote) => (
            remote.json(),
            crate::runner_remote::run(remote, env, client, &mut steps).await,
        ),
        _ => return Err(CliError::failure("not a setup command")),
    };
    if json {
        // The error document goes to stderr; a success is the list.
        result?;
        let mut text = serde_json::to_string_pretty(&steps.json()).unwrap_or_default();
        text.push('\n');
        io.out
            .write_all(text.as_bytes())
            .map_err(|e| CliError::failure(format!("cannot write the report: {e}")))
    } else {
        // What was done before a refusal is still worth showing.
        let _ = io.out.write_all(steps.lines().as_bytes());
        // Once, on stderr, and only where stderr is not a machine-read error document.
        if matches!(command, RunnerCommand::Remote(_)) && result.is_ok() {
            let _ = writeln!(io.err, "{PAIRING_NOTICE}");
        }
        result
    }
}

/// What `ensure_profile` did.
#[derive(Debug)]
pub struct Ensured {
    /// `created`, `unchanged` or `updated`.
    pub profile: &'static str,
    /// `enabled` or `already enabled`, when `--enable` was given.
    pub enable: Option<&'static str>,
}

/// Makes the profile `name` exist with `config`: create it (disabled), leave it, or PATCH it with
/// `If-Match`. A profile of another kind is refused. With `enable` it is enabled like
/// `wrapt runner add --enable`; a profile that is shared until its control plane announces needs
/// `acknowledge`, and the server's refusal keeps its hint.
///
/// # Errors
/// [`CliError`] for the server's answer or a refused kind.
pub async fn ensure_profile(
    client: &Client,
    name: &str,
    kind: &str,
    config: &Map<String, Value>,
    enable: bool,
    acknowledge: bool,
) -> Result<Ensured, CliError> {
    let path = format!("{BASE}/{name}");
    let existing = match client.api_with_etag(&Method::GET, &path, &[], None).await {
        Ok(found) => Some(found),
        Err(e) if e.exit == 4 => None,
        Err(e) => return Err(e),
    };
    let (profile, document) = match existing {
        None => {
            let body = json!({
                "name": name, "kind": kind, "config": config,
                "secret_refs": {}, "enabled": false,
            });
            let headers = [("Idempotency-Key".to_owned(), idempotency_key()?)];
            let created = client
                .api(&Method::POST, BASE, &headers, Some(&body))
                .await?;
            ("created", created)
        }
        Some((document, etag)) => {
            let current_kind = document.get("kind").and_then(Value::as_str).unwrap_or("");
            if current_kind != kind {
                return Err(CliError::failure(format!(
                    "the runner profile {name} exists with kind {current_kind}, not {kind}; choose another --profile"
                )));
            }
            // The controller prefers a `host` secret reference over `config.host`, and an update
            // only changes `config`: refuse before any write.
            if document
                .get("secret_refs")
                .and_then(Value::as_object)
                .is_some_and(|refs| refs.contains_key("host"))
            {
                return Err(CliError::failure(format!(
                    "the runner profile {name} has a host secret reference, which overrides the host this setup writes; remove the reference or use another profile name (--profile for lima, --name for remote)"
                )));
            }
            let current = document
                .get("config")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            // A profile's Docker runtime never changes (a rerun without --sysbox would leave an
            // enabled profile on privileged containers): a new runtime needs a new profile name.
            if current.get("runtime") != config.get("runtime") {
                return Err(CliError::failure(format!(
                    "the runner profile {name} has a different runtime ({} instead of {}), and a profile's runtime never changes; use another profile name (--profile for lima, --name for remote)",
                    current
                        .get("runtime")
                        .and_then(Value::as_str)
                        .unwrap_or("none"),
                    config
                        .get("runtime")
                        .and_then(Value::as_str)
                        .unwrap_or("none"),
                )));
            }
            if &current == config {
                ("unchanged", document)
            } else {
                // A merge patch: a key we do not want is removed with null.
                let mut patch = config.clone();
                for key in current.keys().filter(|k| !config.contains_key(*k)) {
                    patch.insert(key.clone(), Value::Null);
                }
                let mut headers = Vec::new();
                if let Some(etag) = etag {
                    headers.push(("If-Match".to_owned(), etag));
                }
                let updated = client
                    .api(
                        &Method::PATCH,
                        &path,
                        &headers,
                        Some(&json!({"config": patch})),
                    )
                    .await?;
                ("updated", updated)
            }
        }
    };
    if !enable {
        return Ok(Ensured {
            profile,
            enable: None,
        });
    }
    if document.get("enabled").and_then(Value::as_bool) == Some(true) {
        return Ok(Ensured {
            profile,
            enable: Some("already enabled"),
        });
    }
    let headers = [("Idempotency-Key".to_owned(), idempotency_key()?)];
    client
        .api(
            &Method::POST,
            &format!("{path}:enable"),
            &headers,
            Some(&json!({"acknowledge": acknowledge})),
        )
        .await
        .map_err(|mut e| {
            if e.exit == 6 && e.body.get("hint").is_none_or(Value::is_null) {
                e.body["hint"] = json!(format!(
                    "The profile {name} was set up disabled; a shared profile needs an acknowledgement: `wrapt runner enable {name} --acknowledge`."
                ));
            }
            e
        })?;
    Ok(Ensured {
        profile,
        enable: Some("enabled"),
    })
}
