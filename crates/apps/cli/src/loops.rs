//! `wrapt loop ...`: the Loops REST routes (PRD-05 §9). Every write sends a fresh
//! `Idempotency-Key`; the ones that change a loop send the `ETag` of a fresh read as `If-Match`.

use reqwest::Method;
use serde_json::{Value, json};
use wrapt_core::time::{Clock, SystemClock};

use crate::cli::{
    ListArgs, LogsArgs, LoopCommand, LoopKeyArgs, PauseArgs, PublishArgs, RunsArgs, TestArgs,
};
use crate::exit::CliError;
use crate::http::Client;
use crate::output::Shape;

const LIST: Shape = Shape::Columns(&[
    ("KEY", "key"),
    ("NAME", "name"),
    ("STATUS", "status"),
    ("CLASS", "class"),
    ("TRIGGER", "trigger_summary"),
    ("NEXT", "next_fire"),
    ("REVIEWS", "pending_reviews"),
    ("LAST RUN", "last_run.status"),
]);
const SHOW: Shape = Shape::Fields(&[
    ("key", "loop.key"),
    ("name", "loop.name"),
    ("status", "loop.status"),
    ("class", "loop.class"),
    ("current version", "loop.current_version"),
    ("draft version", "loop.draft_version"),
    ("paused", "loop.paused.reason"),
    ("failures in a row", "loop.consecutive_failures"),
    ("next fires", "next_fires"),
]);
const LOOP: Shape = Shape::Fields(&[
    ("key", "key"),
    ("name", "name"),
    ("status", "status"),
    ("class", "class"),
    ("current version", "current_version"),
    ("draft version", "draft_version"),
    ("paused", "paused.reason"),
]);
const VERSIONS: Shape = Shape::Columns(&[
    ("VERSION", "version"),
    ("STATE", "state"),
    ("CLASS", "class"),
    ("TEMPLATE", "template"),
    ("PUBLISHED", "published_at"),
]);
const RUNS: Shape = Shape::Columns(&[
    ("RUN", "ref"),
    ("STATUS", "status"),
    ("MODE", "mode"),
    ("TRIGGER", "trigger_kind"),
    ("STARTED", "started_at"),
    ("SUMMARY", "summary"),
]);
const RUN: Shape = Shape::Fields(&[
    ("run", "ref"),
    ("status", "status"),
    ("mode", "mode"),
    ("version", "version"),
    ("trigger", "trigger_kind"),
    ("queued", "queued_at"),
]);
const LOGS: Shape = Shape::Columns(&[
    ("SEQ", "seq"),
    ("AT", "at"),
    ("KIND", "kind"),
    ("DATA", "payload"),
]);

/// `L-3` as given, or a usage error.
fn loop_key(raw: &str) -> Result<&str, CliError> {
    let digits = raw.strip_prefix("L-");
    if digits.is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit())) {
        Ok(raw)
    } else {
        Err(CliError::usage(format!(
            "`{raw}` is not a loop key, use `L-3`"
        )))
    }
}

/// `L-3/run-12` as `("L-3", 12)`.
pub fn run_ref(raw: &str) -> Result<(&str, u64), CliError> {
    let bad = || CliError::usage(format!("`{raw}` is not a run, use `L-3/run-12`"));
    let (key, run) = raw.split_once('/').ok_or_else(bad)?;
    let key = loop_key(key).map_err(|_| bad())?;
    let number = run
        .strip_prefix("run-")
        .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        .and_then(|n| n.parse::<u64>().ok())
        .filter(|n| *n > 0)
        .ok_or_else(bad)?;
    Ok((key, number))
}

/// A fresh UUID v7 (RFC 9562): 48 bits of milliseconds, then random bits.
fn idempotency_key() -> Result<String, CliError> {
    let millis = u64::try_from(SystemClock.now().as_jiff().as_millisecond()).unwrap_or(0);
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|e| CliError::failure(format!("no source of randomness: {e}")))?;
    bytes[..6].copy_from_slice(&millis.to_be_bytes()[2..]);
    bytes[6] = (bytes[6] & 0x0f) | 0x70;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// Adds the problem's `reason` extension to its message, so the person sees why in one line.
fn explain(mut error: CliError) -> CliError {
    let reason = error
        .body
        .get("reason")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(reason) = reason
        && let Some(message) = error.body.get("message").and_then(Value::as_str)
        && !message.contains(&reason)
    {
        error.body["message"] = Value::from(format!("{message} ({reason})"));
    }
    error
}

fn query(pairs: &[(&str, Option<String>)]) -> String {
    let parts: Vec<String> = pairs
        .iter()
        .filter_map(|(name, value)| {
            value.as_ref().map(|v| {
                format!(
                    "{name}={}",
                    url::form_urlencoded::byte_serialize(v.as_bytes()).collect::<String>()
                )
            })
        })
        .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!("?{}", parts.join("&"))
    }
}

async fn get(client: &Client, path: &str) -> Result<(Value, Option<String>), CliError> {
    client
        .api_with_etag(&Method::GET, path, &[], None)
        .await
        .map_err(explain)
}

/// A write: a fresh `Idempotency-Key`, and `If-Match` when `etag` is given.
async fn post(
    client: &Client,
    path: &str,
    etag: Option<&str>,
    body: Option<&Value>,
) -> Result<Value, CliError> {
    let mut headers = vec![("Idempotency-Key".to_owned(), idempotency_key()?)];
    if let Some(etag) = etag {
        headers.push(("If-Match".to_owned(), etag.to_owned()));
    }
    client
        .api_with_etag(&Method::POST, path, &headers, body)
        .await
        .map(|(value, _)| value)
        .map_err(explain)
}

/// The `ETag` of a fresh read of the loop.
async fn fresh_etag(client: &Client, key: &str) -> Result<String, CliError> {
    let (_, etag) = get(client, &format!("/api/v1/loops/{key}")).await?;
    etag.ok_or_else(|| CliError::failure("the server sent no ETag for the loop"))
}

/// Runs one `loop` subcommand.
///
/// # Errors
/// A [`CliError`]: a usage error for a bad key or reference, otherwise what the server answered.
pub async fn run(command: &LoopCommand, client: &Client) -> Result<(Shape, Value), CliError> {
    match command {
        LoopCommand::List(args) => list(args, client).await,
        LoopCommand::Show(LoopKeyArgs { key }) => {
            let key = loop_key(key)?;
            let (value, _) = get(client, &format!("/api/v1/loops/{key}")).await?;
            Ok((SHOW, value))
        }
        LoopCommand::Versions(LoopKeyArgs { key }) => {
            let key = loop_key(key)?;
            let (value, _) = get(client, &format!("/api/v1/loops/{key}/versions")).await?;
            Ok((VERSIONS, value))
        }
        LoopCommand::Publish(args) => publish(args, client).await,
        LoopCommand::Test(args) => test(args, client).await,
        LoopCommand::Run(LoopKeyArgs { key }) => {
            let key = loop_key(key)?;
            let body = json!({"mode": "normal", "version": "current"});
            let value = post(
                client,
                &format!("/api/v1/loops/{key}:run"),
                None,
                Some(&body),
            )
            .await?;
            Ok((RUN, value))
        }
        LoopCommand::Pause(args) => pause(args, client).await,
        LoopCommand::Resume(LoopKeyArgs { key }) => {
            let key = loop_key(key)?;
            let etag = fresh_etag(client, key).await?;
            let value = post(
                client,
                &format!("/api/v1/loops/{key}:resume"),
                Some(&etag),
                None,
            )
            .await?;
            Ok((LOOP, value))
        }
        LoopCommand::Runs(args) => runs(args, client).await,
        LoopCommand::Logs(args) => logs(args, client).await,
    }
}

async fn list(args: &ListArgs, client: &Client) -> Result<(Shape, Value), CliError> {
    let q = query(&[
        ("limit", args.limit.map(|n| n.to_string())),
        ("cursor", args.cursor.clone()),
    ]);
    let (value, _) = get(client, &format!("/api/v1/loops{q}")).await?;
    Ok((LIST, value))
}

/// Shows the access the draft needs and publishes it only when the person confirmed with
/// `--yes`; the digest ties the confirmation to exactly what was shown (LOOP-FR-06).
async fn publish(args: &PublishArgs, client: &Client) -> Result<(Shape, Value), CliError> {
    let key = loop_key(&args.key)?;
    let (access, _) = get(client, &format!("/api/v1/loops/{key}/access")).await?;
    if !args.yes {
        let mut error = CliError::with_exit(
            2,
            "confirmation_required",
            format!(
                "Publishing {key} gives it the access listed in `access`. Review it, then run \
                 `wrapt loop publish {key} --yes`."
            ),
            Some("Nothing was published."),
        );
        error.body["access"] = access;
        return Err(error);
    }
    let digest = access
        .get("digest")
        .and_then(Value::as_str)
        .ok_or_else(|| CliError::failure("the access has no digest"))?;
    let etag = fresh_etag(client, key).await?;
    let body = json!({"access_digest": digest});
    let value = post(
        client,
        &format!("/api/v1/loops/{key}:publish"),
        Some(&etag),
        Some(&body),
    )
    .await?;
    Ok((LOOP, value))
}

async fn test(args: &TestArgs, client: &Client) -> Result<(Shape, Value), CliError> {
    let key = loop_key(&args.key)?;
    let version = if args.draft { "draft" } else { "current" };
    let body = json!({"mode": "test", "version": version});
    let value = post(
        client,
        &format!("/api/v1/loops/{key}:run"),
        None,
        Some(&body),
    )
    .await?;
    Ok((RUN, value))
}

async fn pause(args: &PauseArgs, client: &Client) -> Result<(Shape, Value), CliError> {
    let key = loop_key(&args.key)?;
    let etag = fresh_etag(client, key).await?;
    let body = json!({"reason": args.reason, "cancel_running": args.cancel_running});
    let value = post(
        client,
        &format!("/api/v1/loops/{key}:pause"),
        Some(&etag),
        Some(&body),
    )
    .await?;
    Ok((LOOP, value))
}

async fn runs(args: &RunsArgs, client: &Client) -> Result<(Shape, Value), CliError> {
    let key = loop_key(&args.key)?;
    let q = query(&[
        ("limit", args.limit.map(|n| n.to_string())),
        ("cursor", args.cursor.clone()),
    ]);
    let (value, _) = get(client, &format!("/api/v1/loops/{key}/runs{q}")).await?;
    Ok((RUNS, value))
}

async fn logs(args: &LogsArgs, client: &Client) -> Result<(Shape, Value), CliError> {
    let (key, number) = run_ref(&args.run)?;
    let q = query(&[
        ("after_seq", args.after_seq.map(|n| n.to_string())),
        ("limit", args.limit.map(|n| n.to_string())),
    ]);
    let (value, _) = get(
        client,
        &format!("/api/v1/loops/{key}/runs/{number}/events{q}"),
    )
    .await?;
    Ok((LOGS, value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_references_parse() {
        assert_eq!(run_ref("L-3/run-12").unwrap(), ("L-3", 12));
        for bad in [
            "L-3",
            "L-3/12",
            "L-3/run-",
            "L-3/run-0",
            "L-x/run-1",
            "L-3/run-1/x",
            "/run-1",
            "",
        ] {
            assert_eq!(run_ref(bad).unwrap_err().exit, 2, "{bad}");
        }
    }

    #[test]
    fn idempotency_keys_are_uuid_v7() {
        let a = idempotency_key().unwrap();
        let b = idempotency_key().unwrap();
        assert_ne!(a, b);
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "7");
        assert!(matches!(&a[19..20], "8" | "9" | "a" | "b"));
    }
}
