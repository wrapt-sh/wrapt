//! `wrapt plugin list|plan|install|update|remove|purge|log|content|service|pack`: installed plugins
//! and marketplace installs over REST (ADR-0115 sections 4 and 5), the registered content of a
//! content plugin (PL6), and the service tier of a plugin that runs as its own service (PL8):
//! credentials, health, webhook deliveries, retries and a tool refresh. Nothing installs without
//! the digest of the plan you read.
//!
//! `pack` is for the author of a plugin and needs no server. It is here and not in a tool of this
//! repository, because an author has the `wrapt` command and not our source code.

use clap::{Args, Subcommand};
use reqwest::Method;
use serde_json::{Value, json};

use crate::exit::CliError;
use crate::http::Client;
use crate::output::Shape;

/// Plugins (installing and removing are for administrators).
#[derive(Debug, Subcommand)]
pub enum Plugin {
    /// List the installed plugins.
    List,
    /// Show what installing a version would do, with the digest to approve.
    Plan(PlanArgs),
    /// Install a plugin from a marketplace; without `--approve` it only shows the plan.
    Install(InstallArgs),
    /// Update an installed plugin; without a valid `--approve` it shows the plan.
    #[command(name = "update", alias = "upgrade")]
    Upgrade(UpgradeArgs),
    /// Remove a plugin (its data is kept).
    Remove(RemoveArgs),
    /// Delete the data of a removed plugin for good; without `--confirm` it shows what goes.
    Purge(PurgeArgs),
    /// Show the last lines a plugin's program wrote (administrators).
    Log(LogArgs),
    /// Show the registered content of a content plugin: pieces, shadowed, dropped, unmet.
    Content(RemoveArgs),
    /// A service plugin: credentials, health, webhook deliveries and tools (administrators).
    #[command(subcommand)]
    Service(ServiceCommand),
    /// For authors: check a plugin's folder and write its package for one platform.
    Pack(PackArgs),
}

/// `wrapt plugin service ...`: the service tier of one plugin (PL8).
#[derive(Debug, Subcommand)]
pub enum ServiceCommand {
    /// Mint new credentials: a new token and webhook signing secret, shown once. The old token
    /// stops working at once and queued deliveries are cancelled.
    Credentials(ServiceId),
    /// The last health check, the warnings of the last tool refresh and the approved endpoint.
    Health(ServiceId),
    /// The webhook deliveries, newest first.
    Deliveries(DeliveriesArgs),
    /// Put a dead delivery back in the queue.
    Retry(RetryArgs),
    /// Ask the service for its tools again and keep the approved ones.
    RefreshTools(ServiceId),
}

/// A plugin id.
#[derive(Debug, Args)]
pub struct ServiceId {
    /// The plugin id.
    pub id: String,
}

/// `service deliveries`.
#[derive(Debug, Args)]
pub struct DeliveriesArgs {
    /// The plugin id.
    pub id: String,
    /// Only deliveries of this status: pending, retrying, delivered, dead, cancelled or
    /// cancelled_unauthorized.
    #[arg(long, value_name = "STATUS")]
    pub status: Option<String>,
    /// The `next_cursor` of the previous page.
    #[arg(long, value_name = "CURSOR")]
    pub cursor: Option<String>,
    /// The page size (default 50, at most 200).
    #[arg(long, value_name = "N")]
    pub limit: Option<u32>,
}

/// `service retry`.
#[derive(Debug, Args)]
pub struct RetryArgs {
    /// The plugin id.
    pub id: String,
    /// The delivery id.
    pub delivery: String,
}

/// `plan`.
#[derive(Debug, Args)]
pub struct PlanArgs {
    /// The plugin, `id` or `id@version`.
    pub plugin: String,
    /// The marketplace to take it from.
    #[arg(long, value_name = "ID")]
    pub marketplace: String,
}

/// `install`.
#[derive(Debug, Args)]
pub struct InstallArgs {
    /// The plugin, `id` or `id@version`.
    pub plugin: String,
    /// The marketplace to take it from.
    #[arg(long, value_name = "ID")]
    pub marketplace: String,
    /// The `plan_digest` you reviewed.
    #[arg(long, value_name = "DIGEST")]
    pub approve: Option<String>,
}

/// `upgrade`.
#[derive(Debug, Args)]
pub struct UpgradeArgs {
    /// The plugin, `id` or `id@version`.
    pub plugin: String,
    /// The `plan_digest` you reviewed.
    #[arg(long, value_name = "DIGEST")]
    pub approve: Option<String>,
}

/// `remove`.
#[derive(Debug, Args)]
pub struct RemoveArgs {
    /// The plugin id.
    pub id: String,
}

/// `purge`.
#[derive(Debug, Args)]
pub struct PurgeArgs {
    /// The plugin id.
    pub id: String,
    /// The plugin id again. What is deleted cannot be brought back.
    #[arg(long, value_name = "ID")]
    pub confirm: Option<String>,
}

/// `log`.
#[derive(Debug, Args)]
pub struct LogArgs {
    /// The plugin id.
    pub id: String,
    /// How many lines.
    #[arg(long, value_name = "N", default_value_t = 200)]
    pub lines: u32,
}

/// `pack`.
#[derive(Debug, Args)]
pub struct PackArgs {
    /// The folder with `wrapt-plugin.json`, `bin/`, `web/`, `migrations/`, `LICENSE` and
    /// `THIRD_PARTY_NOTICES.md`.
    #[arg(value_name = "FOLDER")]
    pub folder: std::path::PathBuf,
    /// The platform `bin/` was built for, such as `x86_64-unknown-linux-gnu`; this computer's by default.
    #[arg(long, value_name = "PLATFORM")]
    pub platform: Option<String>,
    /// Where the package goes.
    #[arg(long, value_name = "FOLDER", default_value = ".")]
    pub out: std::path::PathBuf,
    /// The plugin is one of Wrapt's own: its id may be one that is kept for them. A server takes
    /// such a package only from Wrapt's own marketplace.
    #[arg(long)]
    pub first_party: bool,
}

/// Checks and packs. The answer has what the marketplace index says about the archive.
pub(crate) fn pack(args: &PackArgs) -> Result<Value, CliError> {
    use wrapt_plugin_sdk::{manifest::Options, package, process};
    let platform = args
        .platform
        .as_deref()
        .or(process::platform())
        .ok_or_else(|| {
            CliError::usage(format!(
                "name the platform with --platform: {}",
                process::PLATFORMS.join(", ")
            ))
        })?;
    let packed = package::pack(
        &args.folder,
        platform,
        &args.out,
        &Options {
            first_party: args.first_party,
        },
    )
    .map_err(|problems| CliError::usage(format!("nothing was packed:\n{}", problems.join("\n"))))?;
    Ok(json!({
        "platform": packed.platform,
        "path": packed.path,
        "sha256": packed.sha256,
    }))
}

const LIST: Shape = Shape::Columns(&[
    ("ID", "id"),
    ("NAME", "name"),
    ("VERSION", "version"),
    ("UPDATE", "update"),
    ("WITHDRAWN", "withdrawn"),
    ("STATE", "state"),
    ("PROGRAM", "program.state"),
    ("TIER", "tier"),
    ("MARKETPLACE", "marketplace"),
]);

fn split(raw: &str) -> (&str, Option<&str>) {
    match raw.split_once('@') {
        Some((id, version)) if !version.is_empty() => (id, Some(version)),
        Some((id, _)) => (id, None),
        None => (raw, None),
    }
}

fn post_headers() -> Result<Vec<(String, String)>, CliError> {
    Ok(vec![("Idempotency-Key".into(), crate::idempotency_key()?)])
}

/// What an administrator has to know before approving a program. Admin → Plugins says the same.
fn program_warning(plan: &Value) -> Option<&'static str> {
    (plan["tier"] == "process").then_some(
        "This plugin is a program. It runs on this server's computer with the server's rights. \
         What you approve limits what it may do in Wrapt, not on the computer.",
    )
}

/// The hint of a refusal that asks for a review of `plan`.
fn review_hint(command: &str, plan: &Value) -> String {
    let digest = plan["plan_digest"].as_str().unwrap_or("<digest>");
    let next = format!("Review the plan, then run: {command} --approve {digest}");
    match program_warning(plan) {
        Some(warning) => format!("{warning} {next}"),
        None => next,
    }
}

/// The plan is not the approved one: the server answers with the plan to review now. The next
/// command approves it, so the same is said as before the first approval.
fn reviewed_again(mut e: CliError, command: &str) -> CliError {
    if e.body["module_code"] == "permission_review_required"
        && e.body["details"]["plan_digest"].is_string()
    {
        e.body["hint"] = Value::from(review_hint(command, &e.body["details"]));
    }
    e
}

fn review_required(command: &str, plan: &Value) -> CliError {
    let mut error = CliError::with_exit(
        6,
        "conflict",
        "review the plan first: nothing was installed",
        Some(&review_hint(command, plan)),
    );
    error.body["module_code"] = Value::from("permission_review_required");
    error.body["plan"] = plan.clone();
    error
}

async fn plan_of(
    client: &Client,
    marketplace: &str,
    id: &str,
    version: Option<&str>,
) -> Result<Value, CliError> {
    let mut body = json!({"marketplace": marketplace, "id": id});
    if let Some(v) = version {
        body["version"] = Value::from(v);
    }
    client
        .api(&Method::POST, "/api/v1/plugins:plan", &[], Some(&body))
        .await
}

const DELIVERIES: Shape = Shape::Columns(&[
    ("ID", "id"),
    ("EVENT", "event_type"),
    ("STATUS", "status"),
    ("ATTEMPTS", "attempts"),
    ("LAST", "last_status"),
    ("NEXT", "next_attempt_at"),
]);

fn enc(raw: &str) -> String {
    url::form_urlencoded::byte_serialize(raw.as_bytes()).collect()
}

async fn run_service(
    command: &ServiceCommand,
    client: &Client,
) -> Result<(Shape, Value), CliError> {
    match command {
        ServiceCommand::Credentials(a) => {
            let path = format!("/api/v1/plugins/{}:rotateCredentials", enc(&a.id));
            let value = client
                .api(&Method::POST, &path, &post_headers()?, None)
                .await?;
            Ok((Shape::Plain, value))
        }
        ServiceCommand::Health(a) => {
            let path = format!("/api/v1/plugins/{}/service", enc(&a.id));
            Ok((
                Shape::Plain,
                client.api(&Method::GET, &path, &[], None).await?,
            ))
        }
        ServiceCommand::Deliveries(a) => {
            let mut path = format!("/api/v1/plugins/{}/deliveries", enc(&a.id));
            let mut query = Vec::new();
            if let Some(s) = &a.status {
                query.push(format!("status={}", enc(s)));
            }
            if let Some(c) = &a.cursor {
                query.push(format!("cursor={}", enc(c)));
            }
            if let Some(l) = a.limit {
                query.push(format!("limit={l}"));
            }
            if !query.is_empty() {
                path = format!("{path}?{}", query.join("&"));
            }
            let value = client.api(&Method::GET, &path, &[], None).await?;
            Ok((DELIVERIES, value))
        }
        ServiceCommand::Retry(a) => {
            let path = format!(
                "/api/v1/plugins/{}/deliveries/{}:retry",
                enc(&a.id),
                enc(&a.delivery)
            );
            let value = client
                .api(&Method::POST, &path, &post_headers()?, None)
                .await?;
            Ok((Shape::Plain, value))
        }
        ServiceCommand::RefreshTools(a) => {
            let path = format!("/api/v1/plugins/{}:refreshTools", enc(&a.id));
            let value = client
                .api(&Method::POST, &path, &post_headers()?, None)
                .await?;
            Ok((Shape::Plain, value))
        }
    }
}

pub(crate) async fn run(command: &Plugin, client: &Client) -> Result<(Shape, Value), CliError> {
    match command {
        Plugin::List => Ok((
            LIST,
            client
                .api(&Method::GET, "/api/v1/plugins", &[], None)
                .await?,
        )),
        Plugin::Plan(a) => {
            let (id, version) = split(&a.plugin);
            let mut plan = plan_of(client, &a.marketplace, id, version).await?;
            if let Some(warning) = program_warning(&plan) {
                plan["warning"] = Value::from(warning);
            }
            Ok((Shape::Plain, plan))
        }
        Plugin::Install(a) => {
            let (id, version) = split(&a.plugin);
            let command = format!(
                "wrapt plugin install {} --marketplace {}",
                a.plugin, a.marketplace
            );
            let Some(digest) = &a.approve else {
                let plan = plan_of(client, &a.marketplace, id, version).await?;
                return Err(review_required(&command, &plan));
            };
            let mut body = json!({"marketplace": a.marketplace, "id": id, "approve": digest});
            if let Some(v) = version {
                body["version"] = Value::from(v);
            }
            let value = client
                .api(
                    &Method::POST,
                    "/api/v1/plugins:install",
                    &post_headers()?,
                    Some(&body),
                )
                .await
                .map_err(|e| reviewed_again(e, &command))?;
            Ok((Shape::Plain, value))
        }
        Plugin::Upgrade(a) => {
            let (id, version) = split(&a.plugin);
            let mut body = json!({});
            if let Some(v) = version {
                body["version"] = Value::from(v);
            }
            if let Some(d) = &a.approve {
                body["approve"] = Value::from(d.as_str());
            }
            let path = format!("/api/v1/plugins/{id}:upgrade");
            let value = client
                .api(&Method::POST, &path, &post_headers()?, Some(&body))
                .await
                .map_err(|e| reviewed_again(e, &format!("wrapt plugin update {}", a.plugin)))?;
            Ok((Shape::Plain, value))
        }
        Plugin::Service(c) => run_service(c, client).await,
        Plugin::Remove(a) => {
            let path = format!("/api/v1/plugins/{}:remove", a.id);
            let value = client
                .api(&Method::POST, &path, &post_headers()?, None)
                .await?;
            Ok((Shape::Plain, value))
        }
        Plugin::Purge(a) => {
            let id = enc(&a.id);
            let Some(confirm) = &a.confirm else {
                let path = format!("/api/v1/plugins/{id}/purge-preview");
                let preview = client.api(&Method::GET, &path, &[], None).await?;
                let mut error = CliError::with_exit(
                    6,
                    "conflict",
                    "read what goes first: nothing was deleted",
                    Some(&format!(
                        "Then run: wrapt plugin purge {0} --confirm {0}",
                        a.id
                    )),
                );
                error.body["preview"] = preview;
                return Err(error);
            };
            let path = format!("/api/v1/plugins/{id}:purge");
            let body = json!({ "confirm": confirm });
            let value = client
                .api(&Method::POST, &path, &post_headers()?, Some(&body))
                .await?;
            Ok((Shape::Plain, value))
        }
        Plugin::Log(a) => {
            let path = format!("/api/v1/plugins/{}/log?lines={}", enc(&a.id), a.lines);
            let mut value = client.api(&Method::GET, &path, &[], None).await?;
            let text: Vec<&str> = value["lines"]
                .as_array()
                .map(|lines| lines.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let text = text.join("\n");
            value["text"] = Value::from(text);
            Ok((Shape::Text("text"), value))
        }
        // It runs before a server is looked for.
        Plugin::Pack(_) => Err(CliError::failure("not a remote command")),
        Plugin::Content(a) => {
            let path = format!("/api/v1/plugins/{}/content", a.id);
            Ok((
                Shape::Plain,
                client.api(&Method::GET, &path, &[], None).await?,
            ))
        }
    }
}
