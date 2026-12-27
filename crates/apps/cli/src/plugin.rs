//! `wrapt plugin list|plan|install|upgrade|remove|content|service`: installed plugins and marketplace
//! installs over REST (ADR-0115 sections 4 and 5), the registered content of a content plugin
//! (PL6), and the service tier of a plugin that runs as its own service (PL8): credentials,
//! health, webhook deliveries, retries and a tool refresh. Nothing installs without the digest
//! of the plan you read.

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
    /// Upgrade an installed plugin; without a valid `--approve` it shows the plan.
    Upgrade(UpgradeArgs),
    /// Remove a plugin (its data is kept).
    Remove(RemoveArgs),
    /// Show the registered content of a content plugin: pieces, shadowed, dropped, unmet.
    Content(RemoveArgs),
    /// A service plugin: credentials, health, webhook deliveries and tools (administrators).
    #[command(subcommand)]
    Service(ServiceCommand),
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

const LIST: Shape = Shape::Columns(&[
    ("ID", "id"),
    ("NAME", "name"),
    ("VERSION", "version"),
    ("STATE", "state"),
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

fn review_required(command: &str, plan: &Value) -> CliError {
    let digest = plan["plan_digest"].as_str().unwrap_or("<digest>");
    let mut error = CliError::with_exit(
        6,
        "conflict",
        "review the plan first: nothing was installed",
        Some(&format!(
            "Review the plan, then run: {command} --approve {digest}"
        )),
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
            Ok((
                Shape::Plain,
                plan_of(client, &a.marketplace, id, version).await?,
            ))
        }
        Plugin::Install(a) => {
            let (id, version) = split(&a.plugin);
            let Some(digest) = &a.approve else {
                let plan = plan_of(client, &a.marketplace, id, version).await?;
                return Err(review_required(
                    &format!(
                        "wrapt plugin install {} --marketplace {}",
                        a.plugin, a.marketplace
                    ),
                    &plan,
                ));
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
                .await?;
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
                .map_err(|mut e| {
                    if e.body["module_code"] == "permission_review_required"
                        && let Some(digest) = e.body["details"]["plan_digest"].as_str()
                    {
                        e.body["hint"] = Value::from(format!(
                            "Review the plan, then run: wrapt plugin upgrade {} --approve {digest}",
                            a.plugin
                        ));
                    }
                    e
                })?;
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
        Plugin::Content(a) => {
            let path = format!("/api/v1/plugins/{}/content", a.id);
            Ok((
                Shape::Plain,
                client.api(&Method::GET, &path, &[], None).await?,
            ))
        }
    }
}
