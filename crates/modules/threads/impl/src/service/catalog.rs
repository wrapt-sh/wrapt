//! The model catalogs (OS5b-1, plan `2026-12-10-threads-model-picker-providers` D1, D2, D5, D6).
//!
//! Each agent's models come from the agent's own listing, run by the agent driver's catalog mode
//! (`node agent-driver/src/main.ts --catalog <agent>`), never from a table in this code. There are
//! two catalogs, by where a thread's agent runs:
//!
//! - **image**: the thread image's pinned agents, from the committed `catalog/pinned.json`, parsed
//!   once. Every runner but the host runner uses it.
//! - **host**: the live listing of the agent CLIs on the computer the server runs on, for threads
//!   on the host runner (a profile of kind `host`), kept in `threads.agent_catalog` (place `host`)
//!   by the job `threads.agent_catalog.refresh` through an [`AgentCatalogSource`]. Until the host
//!   has listed an agent, its threads use the image catalog. A failed attempt keeps the last good
//!   list; a host whose last attempt found no CLI keeps that list too, for the threads that already
//!   run there, while new threads of the agent are refused on the host runner.
//!
//! A catalog remembers the models a later listing dropped (retired): never offered, never accepted
//! as a new choice, still known, so a thread that runs on one keeps its limited controls and a
//! `model.refused` that names it is accepted. The host's first listing retires the
//! image models it does not carry, since the host used the image catalog until then.
//!
//! The server checks every listing again (at most 300 models, ids `[A-Za-z0-9._/:-]{1,200}`,
//! labels of 1 to 80 characters, efforts within Wrapt's, a listed or absent default); a listing
//! outside them is refused and recorded as `failed`.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_threads_api::{AgentCheck, Effort, ThreadAgent, ThreadsError};

use super::{Failure, unavailable};
use crate::{SCHEMA, ThreadsDeps};

/// The kind of the job that lists the agents on this computer.
pub const REFRESH_KIND: &str = "threads.agent_catalog.refresh";
/// The most models one listing may carry, and the most retired entries a catalog keeps.
pub const MAX_MODELS: usize = 300;
/// A successful listing is listed again after this long, in seconds (six hours).
pub const STALE_AFTER_SECONDS: i64 = 6 * 3600;
/// A failed listing is tried again after this long, in seconds.
pub const RETRY_AFTER_SECONDS: i64 = 60;
/// A person who opens the model menu starts no check within this long of the last attempt, in
/// seconds (OS5d-1 D2).
pub const CHECK_AFTER_SECONDS: i64 = 10;
/// A check that wrote nothing for this long is lost, in seconds: longer than the source's own limit.
pub const CHECK_LOST_AFTER_SECONDS: i64 = 75;
/// The longest model label.
const MAX_LABEL: usize = 80;
/// The longest model id.
const MAX_ID: usize = 200;
/// The longest stored error.
const MAX_ERROR: usize = 300;
/// The longest stored version.
const MAX_VERSION: usize = 100;

// ---- The port the composition root fills (D1) ---------------------------------------------------

/// What one listing of an agent's models produced.
#[derive(Debug, Clone, PartialEq)]
pub enum CatalogOutcome {
    /// The catalog mode's line, parsed: `{"v":1,"agent":…,"version":…,"default_model":…,
    /// "models":[{"id","label","efforts","default_effort","fast"}]}`. The server checks it again
    /// before it is stored.
    Listed(Value),
    /// The agent's CLI is not installed on this computer, or cannot start.
    CliNotFound(String),
    /// Anything else: a timeout, a malformed answer, an initialize error. One line, no output of
    /// the CLI beyond it.
    Failed(String),
    /// This computer cannot list agents at all (no toolchain bundle): nothing is written.
    Unavailable,
}

/// Lists an agent's models with its own CLI on the computer the server runs on (D1): the app's
/// `HostCatalogSource` where the managed local runner's toolchain bundle resolves, none elsewhere.
#[async_trait]
pub trait AgentCatalogSource: Send + Sync {
    /// Whether this computer can list agents at all. The options nudge the refresh only when it
    /// can.
    async fn available(&self) -> bool {
        true
    }
    /// Runs the agent's own listing. It may take up to a minute; it never runs inside a
    /// transaction.
    async fn list(&self, agent: ThreadAgent) -> CatalogOutcome;
}

/// The source of a deployment without agent CLIs (a container server, tests): every thread uses
/// the image catalog.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoCatalogSource;

#[async_trait]
impl AgentCatalogSource for NoCatalogSource {
    async fn available(&self) -> bool {
        false
    }
    async fn list(&self, _agent: ThreadAgent) -> CatalogOutcome {
        CatalogOutcome::Unavailable
    }
}

/// [`NoCatalogSource`] as a trait object.
#[must_use]
pub fn no_catalog_source() -> Arc<dyn AgentCatalogSource> {
    Arc::new(NoCatalogSource)
}

// ---- Catalogs -----------------------------------------------------------------------------------

/// Where a thread's agent runs, which decides its catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place {
    /// The thread image (Lima, Docker, Kubernetes and paired runners).
    Image,
    /// This computer (the host runner).
    Host,
}

/// One model of a catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModelSpec {
    /// The id the agent takes and a thread stores.
    pub(crate) id: String,
    /// The label the screens show.
    pub(crate) label: String,
    /// The efforts it offers within Wrapt's, lowest first.
    pub(crate) efforts: Vec<Effort>,
    /// The effort it uses when none is chosen, when the agent reports it (Codex).
    pub(crate) default_effort: Option<Effort>,
    /// Whether Wrapt can turn fast mode on (Claude Code's `supportsFastMode`).
    pub(crate) fast: bool,
    /// Whether a later listing dropped it: known, never offered.
    pub(crate) retired: bool,
}

/// One agent's catalog of one place: the listed models first, in the agent's order, then the
/// retired ones.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct AgentCatalog {
    /// The version of the agent that listed them.
    pub(crate) version: Option<String>,
    /// The agent's own default, when it reports one.
    pub(crate) default_model: Option<String>,
    /// The models.
    pub(crate) models: Vec<ModelSpec>,
}

impl AgentCatalog {
    /// The models that may be chosen, in the agent's order.
    pub(crate) fn listed(&self) -> impl Iterator<Item = &ModelSpec> + '_ {
        self.models.iter().filter(|m| !m.retired)
    }

    /// A model that may be chosen.
    pub(crate) fn listed_model(&self, id: &str) -> Option<&ModelSpec> {
        self.listed().find(|m| m.id == id)
    }

    /// The first listed model of this computer's own model server (OS5d-1 D6).
    pub(crate) fn local_model(&self, agent: ThreadAgent) -> Option<&ModelSpec> {
        self.listed()
            .find(|m| crate::pool::is_local_model(agent, &m.id))
    }

    /// A model the catalog knows, listed or retired.
    pub(crate) fn known(&self, id: &str) -> Option<&ModelSpec> {
        self.models.iter().find(|m| m.id == id)
    }

    /// The agent's own default when it is listed, else the first listed model.
    pub(crate) fn default_spec(&self) -> Option<&ModelSpec> {
        self.default_model
            .as_deref()
            .and_then(|id| self.listed_model(id))
            .or_else(|| self.listed().next())
    }
}

/// The catalog mode's output for the thread image's pinned agents (D1, generated by
/// `images/thread/agent-driver/scripts/pinned-catalog.sh`).
const PINNED: &str = include_str!("catalog/pinned.json");

#[derive(Deserialize)]
struct PinnedFile {
    v: u32,
    agents: Vec<PinnedAgent>,
}

#[derive(Deserialize)]
struct PinnedAgent {
    agent: ThreadAgent,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    default_model: Option<String>,
    #[serde(default)]
    models: Vec<PinnedModel>,
}

#[derive(Deserialize)]
struct PinnedModel {
    id: String,
    label: String,
    #[serde(default)]
    efforts: Vec<String>,
    #[serde(default)]
    default_effort: Option<String>,
    #[serde(default)]
    fast: bool,
    #[serde(default)]
    retired: bool,
}

/// Wrapt's efforts among `efforts`, lowest first, once each; others are left out.
fn our_efforts<'a>(efforts: impl IntoIterator<Item = &'a str>) -> Vec<Effort> {
    let mut out: Vec<Effort> = efforts.into_iter().filter_map(Effort::parse).collect();
    out.sort_unstable();
    out.dedup();
    out
}

fn parse_pinned(text: &str) -> Result<BTreeMap<ThreadAgent, AgentCatalog>, String> {
    let file: PinnedFile = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if file.v != 1 {
        return Err(format!("version {} is not 1", file.v));
    }
    let mut out = BTreeMap::new();
    for agent in file.agents {
        let mut models: Vec<ModelSpec> = agent
            .models
            .into_iter()
            .map(|m| ModelSpec {
                efforts: our_efforts(m.efforts.iter().map(String::as_str)),
                default_effort: m.default_effort.as_deref().and_then(Effort::parse),
                fast: m.fast && agent.agent == ThreadAgent::Claude,
                id: m.id,
                label: m.label,
                retired: m.retired,
            })
            .collect();
        // Listed first, each group in the file's order.
        models.sort_by_key(|m| m.retired);
        out.insert(
            agent.agent,
            AgentCatalog {
                version: agent.version,
                default_model: agent.default_model,
                models,
            },
        );
    }
    Ok(out)
}

static IMAGE: LazyLock<BTreeMap<ThreadAgent, AgentCatalog>> = LazyLock::new(|| {
    parse_pinned(PINNED).unwrap_or_else(|error| {
        // A unit test parses the committed file; this is never expected.
        tracing::error!(%error, "the pinned agent catalog does not parse");
        BTreeMap::new()
    })
});

static EMPTY: AgentCatalog = AgentCatalog {
    version: None,
    default_model: None,
    models: Vec::new(),
};

/// The image catalog of `agent`: the thread image's pinned agent.
pub(crate) fn image(agent: ThreadAgent) -> &'static AgentCatalog {
    IMAGE.get(&agent).unwrap_or(&EMPTY)
}

// ---- The host rows ------------------------------------------------------------------------------

/// A model as `threads.agent_catalog.models` stores it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredModel {
    id: String,
    label: String,
    #[serde(default)]
    efforts: Vec<Effort>,
    #[serde(default)]
    default_effort: Option<Effort>,
    #[serde(default)]
    fast: bool,
    /// When a listing dropped it; absent while it is listed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retired_at: Option<Timestamp>,
}

impl StoredModel {
    fn spec(&self) -> ModelSpec {
        ModelSpec {
            id: self.id.clone(),
            label: self.label.clone(),
            efforts: self.efforts.clone(),
            default_effort: self.default_effort,
            fast: self.fast,
            retired: self.retired_at.is_some(),
        }
    }
}

/// Why the host's last attempt failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostError {
    /// The agent's CLI is not installed on this computer.
    CliNotFound,
    /// Anything else.
    Failed,
}

impl HostError {
    const fn as_str(self) -> &'static str {
        match self {
            Self::CliNotFound => "cli_not_found",
            Self::Failed => "failed",
        }
    }
}

/// The host's row of one agent.
#[derive(Debug, Clone)]
pub(crate) struct HostRow {
    /// The last good listing; `None` while the host never listed the agent.
    pub(crate) catalog: Option<AgentCatalog>,
    /// When it was listed.
    pub(crate) listed_at: Option<Timestamp>,
    /// The last attempt.
    pub(crate) attempted_at: Option<Timestamp>,
    /// Why the last attempt failed; `None` when it succeeded.
    pub(crate) error: Option<HostError>,
    /// When the check that has not ended yet was started (OS5d-1 D2).
    checking_since: Option<Timestamp>,
}

/// `seconds` before `now`.
fn before(now: Timestamp, seconds: i64) -> Timestamp {
    Timestamp::from_jiff(now.as_jiff() - jiff::SignedDuration::from_secs(seconds))
}

impl HostRow {
    /// Whether the last attempt found no CLI on this computer.
    pub(crate) fn cli_not_found(&self) -> bool {
        self.error == Some(HostError::CliNotFound)
    }

    /// How the last look at this computer's models ended (OS5d-1 D2). A lost check is a failed one.
    pub(crate) fn check(&self, now: Timestamp) -> AgentCheck {
        match (self.checking_since, self.error) {
            (Some(since), _) if since >= before(now, CHECK_LOST_AFTER_SECONDS) => {
                AgentCheck::Running
            }
            (Some(_), _) | (None, Some(_)) => AgentCheck::Failed,
            (None, None) => AgentCheck::Done,
        }
    }

    /// Whether the last listing has a model of this computer's own model server (OS5d-1 D6).
    pub(crate) fn lists_local_model(&self, agent: ThreadAgent) -> bool {
        self.catalog
            .as_ref()
            .is_some_and(|c| c.local_model(agent).is_some())
    }

    /// Whether the agent should be listed again: its last attempt failed more than a minute ago,
    /// or its last listing is more than six hours old.
    fn due(&self, now: Timestamp) -> bool {
        let older = |at: Option<Timestamp>, seconds: i64| {
            at.is_none_or(|at| now.as_microsecond() - at.as_microsecond() > seconds * 1_000_000)
        };
        match self.error {
            Some(_) => older(self.attempted_at, RETRY_AFTER_SECONDS),
            None => older(self.listed_at, STALE_AFTER_SECONDS),
        }
    }

    /// The catalog this row gives the host: its listing, else the image's.
    pub(crate) fn catalog_or_image(&self, agent: ThreadAgent) -> AgentCatalog {
        self.catalog.clone().unwrap_or_else(|| image(agent).clone())
    }
}

fn host_row_of(r: &sqlx::postgres::PgRow) -> Result<(ThreadAgent, HostRow), Failure> {
    let agent: String = r.try_get("agent")?;
    let agent = ThreadAgent::parse(&agent).ok_or_else(|| unavailable("agent"))?;
    let models: Value = r.try_get("models")?;
    let listed_at: Option<Timestamp> = r.try_get("listed_at")?;
    let error: Option<String> = r.try_get("error_code")?;
    let catalog = listed_at.map(|_| {
        let stored: Vec<StoredModel> = serde_json::from_value(models).unwrap_or_default();
        AgentCatalog {
            version: r.try_get("version").ok().flatten(),
            default_model: r.try_get("default_model").ok().flatten(),
            models: stored.iter().map(StoredModel::spec).collect(),
        }
    });
    Ok((
        agent,
        HostRow {
            catalog,
            listed_at,
            attempted_at: r.try_get("attempted_at")?,
            error: match error.as_deref() {
                Some("cli_not_found") => Some(HostError::CliNotFound),
                Some(_) => Some(HostError::Failed),
                None => None,
            },
            checking_since: r.try_get("checking_since")?,
        },
    ))
}

const HOST_COLUMNS: &str =
    "agent, models, default_model, version, listed_at, attempted_at, error_code, checking_since";

/// Every host row, by agent.
pub(crate) async fn host_rows(tx: &mut Tx) -> Result<BTreeMap<ThreadAgent, HostRow>, Failure> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {HOST_COLUMNS} FROM threads.agent_catalog WHERE place = 'host'"
    )))
    .fetch_all(&mut **tx)
    .await?;
    rows.iter().map(host_row_of).collect()
}

/// The catalog of `agent` in `place`, given the host rows: the host's listing (else the image's)
/// on the host runner, the image's elsewhere.
pub(crate) fn catalog_in(
    place: Place,
    agent: ThreadAgent,
    rows: &BTreeMap<ThreadAgent, HostRow>,
) -> AgentCatalog {
    match (place, rows.get(&agent)) {
        (Place::Host, Some(row)) => row.catalog_or_image(agent),
        _ => image(agent).clone(),
    }
}

/// The catalog of `agent` in `place`.
pub(crate) async fn catalog_of(
    tx: &mut Tx,
    place: Place,
    agent: ThreadAgent,
) -> Result<AgentCatalog, Failure> {
    if place == Place::Image {
        return Ok(image(agent).clone());
    }
    Ok(catalog_in(place, agent, &host_rows(tx).await?))
}

/// The place of the runner profile `name`: this computer for a `host` profile, the image for any
/// other (and for a name no profile has).
pub(crate) async fn place_of_runner(tx: &mut Tx, name: &str) -> Result<Place, Failure> {
    let kind: Option<String> =
        sqlx::query_scalar("SELECT kind FROM threads.runner_profile WHERE name = $1")
            .bind(name)
            .fetch_optional(&mut **tx)
            .await?;
    Ok(if kind.as_deref() == Some("host") {
        Place::Host
    } else {
        Place::Image
    })
}

/// The place of a thread: its sandbox's runner, else the runner it asked for, else the one a new
/// sandbox would get (the project's default, then the instance's). No runner at all is the image.
pub(crate) async fn place_of_thread(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    thread: Uuid,
    project: Option<Uuid>,
) -> Result<Place, Failure> {
    let named: Option<String> = sqlx::query_scalar(
        "SELECT COALESCE((SELECT s.runner FROM threads.sandbox s WHERE s.thread_id = t.id),
                         t.requested_runner)
         FROM threads.thread t WHERE t.id = $1",
    )
    .bind(thread)
    .fetch_optional(&mut **tx)
    .await?
    .flatten();
    let name = match named {
        Some(name) => name,
        None => match crate::runner::resolve::choose(tx, deps, None, project).await {
            Ok(name) => name,
            Err(Failure::Error(ThreadsError::RunnerUnconfigured)) => return Ok(Place::Image),
            Err(e) => return Err(e),
        },
    };
    place_of_runner(tx, &name).await
}

// ---- Writing a listing --------------------------------------------------------------------------

/// A listing the server accepted.
#[derive(Debug, Clone)]
struct Listing {
    version: Option<String>,
    default_model: Option<String>,
    models: Vec<StoredModel>,
}

/// Whether `id` may be a model id: `[A-Za-z0-9._/:-]{1,200}`.
fn valid_id(id: &str) -> bool {
    (1..=MAX_ID).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | ':' | '-'))
}

/// The server's bounds on a listing of `agent` (D1). The reason names no supplied content.
fn validate(agent: ThreadAgent, line: &Value) -> Result<Listing, &'static str> {
    if line.get("v").and_then(Value::as_u64) != Some(1) {
        return Err("it is not version 1");
    }
    if line.get("agent").and_then(Value::as_str) != Some(agent.as_str()) {
        return Err("it names another agent");
    }
    let models = line
        .get("models")
        .and_then(Value::as_array)
        .ok_or("it has no models")?;
    if models.len() > MAX_MODELS {
        return Err("it has more than 300 models");
    }
    let mut out: Vec<StoredModel> = Vec::with_capacity(models.len());
    for m in models {
        let id = m
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| valid_id(id))
            .ok_or("a model id is not valid")?;
        if out.iter().any(|o| o.id == id) {
            return Err("a model is listed twice");
        }
        let label = m
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|l| (1..=MAX_LABEL).contains(&l.chars().count()))
            .ok_or("a model label is empty or longer than 80 characters")?;
        let mut efforts = Vec::new();
        for effort in m
            .get("efforts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let effort = effort
                .as_str()
                .and_then(Effort::parse)
                .ok_or("a model lists an effort Wrapt does not have")?;
            efforts.push(effort);
        }
        efforts.sort_unstable();
        efforts.dedup();
        let default_effort = match m.get("default_effort") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_str()
                    .and_then(Effort::parse)
                    .ok_or("a model's default effort is not one of Wrapt's")?,
            ),
        };
        out.push(StoredModel {
            id: id.to_owned(),
            label: label.to_owned(),
            efforts,
            default_effort,
            // Only Claude Code's fast mode can be applied (ADR-0052; follow-up F3).
            fast: agent == ThreadAgent::Claude
                && m.get("fast").and_then(Value::as_bool) == Some(true),
            retired_at: None,
        });
    }
    let default_model = match line.get("default_model") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .filter(|d| out.iter().any(|m| m.id == *d))
                .ok_or("its default model is not listed")?
                .to_owned(),
        ),
    };
    let version = line
        .get("version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| v.chars().take(MAX_VERSION).collect());
    Ok(Listing {
        version,
        default_model,
        models: out,
    })
}

/// The new stored list: the listing, then every model the catalog knew that it no longer lists,
/// retired (the time a listing first dropped it), newest first, at most 300.
fn merge(previous: Vec<StoredModel>, listed: Vec<StoredModel>, now: Timestamp) -> Vec<StoredModel> {
    let mut retired: Vec<StoredModel> = previous
        .into_iter()
        .filter(|p| !listed.iter().any(|l| l.id == p.id))
        .map(|mut p| {
            p.retired_at.get_or_insert(now);
            p
        })
        .collect();
    retired.sort_by_key(|m| std::cmp::Reverse(m.retired_at));
    retired.truncate(MAX_MODELS);
    listed.into_iter().chain(retired).collect()
}

/// One line of at most 300 characters.
fn one_line(message: &str) -> String {
    let line = message
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("The listing failed.");
    line.chars().take(MAX_ERROR).collect()
}

/// What one outcome writes.
#[derive(Debug, Clone)]
enum Write {
    Listing(Listing),
    Failure(HostError, String),
    /// Nothing was listed: only the mark is given back.
    Release,
}

/// The image catalog of `agent` as stored entries: what the host used before its first listing.
fn image_entries(agent: ThreadAgent, now: Timestamp) -> Vec<StoredModel> {
    image(agent)
        .models
        .iter()
        .map(|m| StoredModel {
            id: m.id.clone(),
            label: m.label.clone(),
            efforts: m.efforts.clone(),
            default_effort: m.default_effort,
            fast: m.fast,
            retired_at: m.retired.then_some(now),
        })
        .collect()
}

async fn write_listing(
    tx: &mut Tx,
    agent: ThreadAgent,
    listing: Listing,
    now: Timestamp,
) -> Result<(), Failure> {
    let previous: Option<(Value, Option<Timestamp>)> = sqlx::query_as(
        "SELECT models, listed_at FROM threads.agent_catalog
         WHERE place = 'host' AND agent = $1 FOR UPDATE",
    )
    .bind(agent.as_str())
    .fetch_optional(&mut **tx)
    .await?;
    // Until its first listing the host used the image catalog: a thread started then keeps its
    // model known, retired if this listing does not carry it.
    let previous: Vec<StoredModel> = match previous {
        Some((models, Some(_))) => serde_json::from_value(models).unwrap_or_default(),
        _ => image_entries(agent, now),
    };
    let models = serde_json::to_value(merge(previous, listing.models, now)).map_err(unavailable)?;
    sqlx::query(
        "INSERT INTO threads.agent_catalog
             (place, agent, models, default_model, version, listed_at, attempted_at)
         VALUES ('host', $1, $2, $3, $4, $5, $5)
         ON CONFLICT (place, agent) DO UPDATE SET models = EXCLUDED.models,
             default_model = EXCLUDED.default_model, version = EXCLUDED.version,
             listed_at = EXCLUDED.listed_at, attempted_at = EXCLUDED.attempted_at,
             error_code = NULL, error = NULL, checking_since = NULL",
    )
    .bind(agent.as_str())
    .bind(models)
    .bind(listing.default_model)
    .bind(listing.version)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn write_failure(
    tx: &mut Tx,
    agent: ThreadAgent,
    error: HostError,
    message: &str,
    now: Timestamp,
) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO threads.agent_catalog (place, agent, attempted_at, error_code, error)
         VALUES ('host', $1, $2, $3, $4)
         ON CONFLICT (place, agent) DO UPDATE SET attempted_at = EXCLUDED.attempted_at,
             error_code = EXCLUDED.error_code, error = EXCLUDED.error, checking_since = NULL",
    )
    .bind(agent.as_str())
    .bind(now)
    .bind(error.as_str())
    .bind(one_line(message))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Stores one outcome of listing `agent` on this computer, in its own transaction: a listing
/// within the server's bounds replaces the list (retiring what it dropped) and clears the error;
/// anything else records the failure and keeps the last good list. `Unavailable` writes nothing.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the store cannot be written.
pub async fn apply(
    deps: &ThreadsDeps,
    agent: ThreadAgent,
    outcome: CatalogOutcome,
) -> Result<(), ThreadsError> {
    if outcome == CatalogOutcome::Unavailable {
        return Ok(());
    }
    store(deps, agent, outcome, None).await.map(|_| ())
}

/// Takes the agent's mark for one listing unless another listing holds it (OS5d-1 D2): the refresh
/// of every agent and the check of one share it, so one listing of an agent runs at a time. A mark
/// is lost after [`CHECK_LOST_AFTER_SECONDS`], longer than the source lets a listing run. Returns
/// the mark as stored.
async fn take_mark(
    deps: &ThreadsDeps,
    agent: ThreadAgent,
) -> Result<Option<Timestamp>, ThreadsError> {
    let cx = Ctx::system(REFRESH_KIND, deps.clock.clone());
    let now = cx.now();
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let mark: Option<Option<Timestamp>> = sqlx::query_scalar(
                "INSERT INTO threads.agent_catalog AS c (place, agent, checking_since)
                 VALUES ('host', $1, $2)
                 ON CONFLICT (place, agent) DO UPDATE SET checking_since = EXCLUDED.checking_since
                 WHERE c.checking_since IS NULL OR c.checking_since < $3
                 RETURNING checking_since",
            )
            .bind(agent.as_str())
            .bind(now)
            .bind(before(now, CHECK_LOST_AFTER_SECONDS))
            .fetch_optional(&mut **tx)
            .await?;
            Ok::<_, Failure>(mark.flatten())
        })
    })
    .await
    .map_err(ThreadsError::from)
}

/// The agent's mark as it stands, set by the person who started the check.
async fn current_mark(
    deps: &ThreadsDeps,
    agent: ThreadAgent,
) -> Result<Option<Timestamp>, ThreadsError> {
    let cx = Ctx::system(REFRESH_KIND, deps.clock.clone());
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let mark: Option<Option<Timestamp>> = sqlx::query_scalar(
                "SELECT checking_since FROM threads.agent_catalog
                 WHERE place = 'host' AND agent = $1",
            )
            .bind(agent.as_str())
            .fetch_optional(&mut **tx)
            .await?;
            Ok::<_, Failure>(mark.flatten())
        })
    })
    .await
    .map_err(ThreadsError::from)
}

/// [`apply`], and with `mark` only while the agent's mark is still that one: a listing that
/// outlived its mark stores nothing, so an older listing never replaces a newer one. Returns
/// whether it wrote.
async fn store(
    deps: &ThreadsDeps,
    agent: ThreadAgent,
    outcome: CatalogOutcome,
    mark: Option<Timestamp>,
) -> Result<bool, ThreadsError> {
    let write = match outcome {
        CatalogOutcome::Unavailable => Write::Release,
        CatalogOutcome::Listed(line) => match validate(agent, &line) {
            Ok(listing) => Write::Listing(listing),
            Err(reason) => {
                tracing::warn!(
                    agent = agent.as_str(),
                    reason,
                    "an agent's listing was refused"
                );
                Write::Failure(
                    HostError::Failed,
                    format!("The listing was refused: {reason}."),
                )
            }
        },
        CatalogOutcome::CliNotFound(message) => Write::Failure(HostError::CliNotFound, message),
        CatalogOutcome::Failed(message) => Write::Failure(HostError::Failed, message),
    };
    let cx = Ctx::system(REFRESH_KIND, deps.clock.clone());
    let now = cx.now();
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let write = write.clone();
        Box::pin(async move {
            if let Some(mark) = mark {
                let now_marked: Option<Option<Timestamp>> = sqlx::query_scalar(
                    "SELECT checking_since FROM threads.agent_catalog
                     WHERE place = 'host' AND agent = $1 FOR UPDATE",
                )
                .bind(agent.as_str())
                .fetch_optional(&mut **tx)
                .await?;
                if now_marked.flatten() != Some(mark) {
                    return Ok::<_, Failure>(false);
                }
            }
            match write {
                Write::Listing(listing) => write_listing(tx, agent, listing, now).await?,
                Write::Failure(error, message) => {
                    write_failure(tx, agent, error, &message, now).await?;
                }
                Write::Release => {
                    sqlx::query(
                        "UPDATE threads.agent_catalog SET checking_since = NULL
                         WHERE place = 'host' AND agent = $1",
                    )
                    .bind(agent.as_str())
                    .execute(&mut **tx)
                    .await?;
                }
            }
            Ok(true)
        })
    })
    .await
    .map_err(ThreadsError::from)
}

/// `threads.agent_catalog.refresh` (D2): lists the three agents in turn through the source, each
/// outside any transaction, and stores each outcome in its own. An agent whose check runs is left
/// to it. Returns how many it stored; a computer without a source stores none.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the store cannot be written.
pub async fn refresh(deps: &ThreadsDeps) -> Result<usize, ThreadsError> {
    if !deps.agent_catalog.available().await {
        return Ok(0);
    }
    let mut stored = 0;
    for agent in ThreadAgent::ALL.iter().copied() {
        let Some(mark) = take_mark(deps, agent).await? else {
            continue;
        };
        let outcome = deps.agent_catalog.list(agent).await;
        let listed = outcome != CatalogOutcome::Unavailable;
        if store(deps, agent, outcome, Some(mark)).await? && listed {
            stored += 1;
        }
    }
    Ok(stored)
}

/// Lists one agent again because a person opened the model menu (OS5d-1 D2), and stores the outcome
/// as [`refresh`] does, under the mark the person set. A computer that can list nothing only ends
/// the check; one whose mark was taken over by a newer check stores nothing.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the store cannot be written.
pub async fn check(deps: &ThreadsDeps, agent: ThreadAgent) -> Result<(), ThreadsError> {
    let mark = match current_mark(deps, agent).await? {
        Some(mark) => mark,
        None => match take_mark(deps, agent).await? {
            Some(mark) => mark,
            None => return Ok(()),
        },
    };
    let outcome = deps.agent_catalog.list(agent).await;
    store(deps, agent, outcome, Some(mark)).await.map(|_| ())
}

/// Enqueues a check of `agent` (OS5d-1 D2) unless one runs or the last attempt, good or failed, is
/// less than ten seconds old. The row's mark and the job are written together, so any number of
/// open menus share one check. A failure is only logged: the options answer from what is stored.
pub(crate) async fn start_check(deps: &ThreadsDeps, agent: ThreadAgent, now: Timestamp) {
    if !deps.agent_catalog.available().await {
        return;
    }
    let Some(jobs) = deps.jobs.get() else {
        return;
    };
    let cx = Ctx::system(REFRESH_KIND, deps.clock.clone());
    let started = async {
        let mut tx = Tx::begin(&deps.db, SCHEMA, &cx)
            .await
            .map_err(|_| "begin")?;
        let marked = sqlx::query(
            "INSERT INTO threads.agent_catalog AS c (place, agent, checking_since)
             VALUES ('host', $1, $2)
             ON CONFLICT (place, agent) DO UPDATE SET checking_since = EXCLUDED.checking_since
             WHERE (c.attempted_at IS NULL OR c.attempted_at < $3)
               AND (c.checking_since IS NULL OR c.checking_since < $4)",
        )
        .bind(agent.as_str())
        .bind(now)
        .bind(before(now, CHECK_AFTER_SECONDS))
        .bind(before(now, CHECK_LOST_AFTER_SECONDS))
        .execute(&mut *tx)
        .await
        .map_err(|_| "mark")?
        .rows_affected();
        if marked == 0 {
            return Ok(());
        }
        let draft = wrapt_jobs::JobDraft::new(REFRESH_KIND, &RefreshArgs { agent: Some(agent) })
            .unique_key(&format!("{REFRESH_KIND}:check:{}", agent.as_str()));
        jobs.enqueue(&mut tx, draft).await.map_err(|_| "enqueue")?;
        tx.commit().await.map_err(|_| "commit")
    }
    .await;
    if let Err(step) = started {
        tracing::warn!(step, "the check of an agent's models could not be started");
    }
}

/// The arguments of [`REFRESH_KIND`]: every agent, or the one a person asked for.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct RefreshArgs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) agent: Option<ThreadAgent>,
}

/// Enqueues the refresh (at most one waits) when this computer has a source and an agent's host
/// row is missing, older than six hours, or failed more than a minute ago (D2). It never waits for
/// a listing, and a failure to enqueue is only logged: the options answer from what is stored.
pub(crate) async fn nudge(
    deps: &ThreadsDeps,
    rows: &BTreeMap<ThreadAgent, HostRow>,
    now: Timestamp,
) {
    let due = ThreadAgent::ALL
        .iter()
        .any(|agent| rows.get(agent).is_none_or(|row| row.due(now)));
    if !due || !deps.agent_catalog.available().await {
        return;
    }
    let Some(jobs) = deps.jobs.get() else {
        return;
    };
    let cx = Ctx::system(REFRESH_KIND, deps.clock.clone());
    let enqueued = async {
        let mut tx = Tx::begin(&deps.db, SCHEMA, &cx)
            .await
            .map_err(|_| "begin")?;
        let draft = wrapt_jobs::JobDraft::new(REFRESH_KIND, &json!({}))
            .unique_key(&format!("{REFRESH_KIND}:nudge"));
        jobs.enqueue(&mut tx, draft).await.map_err(|_| "enqueue")?;
        tx.commit().await.map_err(|_| "commit")
    }
    .await;
    if let Err(step) = enqueued {
        tracing::warn!(step, "the agent catalog refresh could not be enqueued");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_jiff(jiff::Timestamp::from_second(1_800_000_000 + seconds).unwrap())
    }

    fn stored(id: &str, retired_at: Option<Timestamp>) -> StoredModel {
        StoredModel {
            id: id.to_owned(),
            label: id.to_owned(),
            efforts: vec![Effort::Low],
            default_effort: None,
            fast: false,
            retired_at,
        }
    }

    #[test]
    fn the_committed_pinned_catalog_parses_and_lists_each_agents_default() {
        let catalogs = parse_pinned(PINNED).unwrap();
        for agent in ThreadAgent::ALL {
            let catalog = &catalogs[agent];
            assert!(catalog.listed().next().is_some(), "{agent:?} lists models");
            assert!(catalog.version.is_some(), "{agent:?} has a version");
            if let Some(default) = &catalog.default_model {
                assert!(
                    catalog.listed_model(default).is_some(),
                    "{agent:?}: {default}"
                );
            }
            for m in &catalog.models {
                assert!(valid_id(&m.id), "{}", m.id);
                assert!(
                    (1..=MAX_LABEL).contains(&m.label.chars().count()),
                    "{}",
                    m.id
                );
                assert!(!m.fast || *agent == ThreadAgent::Claude, "{}", m.id);
            }
        }
        let claude = &catalogs[&ThreadAgent::Claude];
        assert_eq!(claude.default_model.as_deref(), Some("claude-opus-5-5"));
        assert!(claude.listed_model("claude-opus-5-5").unwrap().fast);
        assert!(
            catalogs[&ThreadAgent::Codex]
                .listed_model("gpt-6.1-sol")
                .is_some()
        );
        let opencode = &catalogs[&ThreadAgent::Opencode];
        assert_eq!(opencode.default_model, None);
        assert!(opencode.listed().any(|m| m.id.starts_with("anthropic/")));
        assert!(opencode.listed().any(|m| m.id.starts_with("openai/")));
        assert_eq!(image(ThreadAgent::Claude), claude);
    }

    #[test]
    fn a_retired_pinned_model_is_known_but_never_listed() {
        let catalogs = parse_pinned(
            r#"{"v":1,"agents":[{"agent":"claude","version":"1","default_model":"b","models":[
                {"id":"a","label":"A","efforts":["low","ultra","high","low"],"retired":true},
                {"id":"b","label":"B","efforts":["max","none","low"],"default_effort":"ultra","fast":true}]},
              {"agent":"codex","version":"1","models":[{"id":"c","label":"C","fast":true}]}]}"#,
        )
        .unwrap();
        let claude = &catalogs[&ThreadAgent::Claude];
        assert_eq!(claude.models[0].id, "b", "listed first");
        assert!(claude.listed_model("a").is_none());
        assert!(claude.known("a").unwrap().retired);
        assert_eq!(
            claude.known("a").unwrap().efforts,
            [Effort::Low, Effort::High]
        );
        assert_eq!(claude.default_spec().unwrap().id, "b");
        assert_eq!(
            claude.known("b").unwrap().efforts,
            [Effort::Low, Effort::Max]
        );
        assert_eq!(claude.known("b").unwrap().default_effort, None);
        assert!(
            !catalogs[&ThreadAgent::Codex].known("c").unwrap().fast,
            "Codex has no fast mode"
        );
    }

    #[test]
    fn a_listing_is_checked_against_the_servers_bounds() {
        let line = |models: Value, default: Value| json!({"v": 1, "agent": "codex", "version": " 0.163.0 ", "default_model": default, "models": models});
        let ok = validate(
            ThreadAgent::Codex,
            &line(
                json!([{"id": "gpt-6.1-sol", "label": " GPT-6.1-Sol ", "efforts": ["max", "low", "low"], "default_effort": "low", "fast": true}]),
                json!("gpt-6.1-sol"),
            ),
        )
        .unwrap();
        assert_eq!(ok.version.as_deref(), Some("0.163.0"));
        assert_eq!(ok.default_model.as_deref(), Some("gpt-6.1-sol"));
        assert_eq!(ok.models[0].label, "GPT-6.1-Sol");
        assert_eq!(ok.models[0].efforts, [Effort::Low, Effort::Max]);
        assert!(!ok.models[0].fast, "only Claude Code's fast mode applies");
        for id in ["a b", "", "ünïcode", &"x".repeat(201), "semi;colon"] {
            let bad = line(json!([{"id": id, "label": "X"}]), Value::Null);
            assert!(validate(ThreadAgent::Codex, &bad).is_err(), "{id:?}");
        }
        for ok_id in ["openai/gpt-6.1-sol", "a:b_c.d-e", &"x".repeat(200)] {
            let good = line(json!([{"id": ok_id, "label": "X"}]), Value::Null);
            assert!(validate(ThreadAgent::Codex, &good).is_ok(), "{ok_id:?}");
        }
        let label = line(json!([{"id": "a", "label": "é".repeat(80)}]), Value::Null);
        assert!(
            validate(ThreadAgent::Codex, &label).is_ok(),
            "80 characters, not bytes"
        );
        let mut wrong_v = line(json!([]), Value::Null);
        wrong_v["v"] = json!(2);
        assert!(validate(ThreadAgent::Codex, &wrong_v).is_err());
        let bad_default_effort = line(
            json!([{"id": "a", "label": "A", "default_effort": "ultra"}]),
            Value::Null,
        );
        assert!(validate(ThreadAgent::Codex, &bad_default_effort).is_err());
        let empty = line(json!([]), Value::Null);
        assert!(
            validate(ThreadAgent::Codex, &empty)
                .unwrap()
                .models
                .is_empty()
        );
    }

    #[test]
    fn merging_retires_what_a_listing_dropped_and_keeps_the_300_newest() {
        let merged = merge(
            vec![
                stored("a", None),
                stored("b", None),
                stored("c", Some(at(5))),
            ],
            vec![stored("b", None), stored("c", None)],
            at(10),
        );
        let ids: Vec<(&str, Option<Timestamp>)> = merged
            .iter()
            .map(|m| (m.id.as_str(), m.retired_at))
            .collect();
        assert_eq!(ids, [("b", None), ("c", None), ("a", Some(at(10)))]);
        // An entry keeps the time it was first retired.
        let again = merge(merged, vec![stored("c", None)], at(20));
        let ids: Vec<(&str, Option<Timestamp>)> = again
            .iter()
            .map(|m| (m.id.as_str(), m.retired_at))
            .collect();
        assert_eq!(ids, [("c", None), ("b", Some(at(20))), ("a", Some(at(10)))]);
        let old: Vec<StoredModel> = (0..300)
            .map(|i| stored(&format!("old-{i}"), Some(at(1))))
            .collect();
        let merged = merge(old, vec![stored("new", None)], at(30));
        let merged = merge(merged, vec![stored("newer", None)], at(40));
        assert_eq!(merged.len(), 301);
        assert_eq!(merged[1].id, "new", "the newest retired entry stays");
        assert!(merged.iter().filter(|m| m.id.starts_with("old-")).count() == 299);
    }

    #[test]
    fn a_failure_message_is_one_line_of_at_most_300_characters() {
        assert_eq!(one_line("\n  first  \nsecond"), "first");
        assert_eq!(one_line(""), "The listing failed.");
        assert_eq!(one_line(&"é".repeat(400)).chars().count(), 300);
    }

    #[test]
    fn a_row_is_due_after_six_hours_or_a_minute_after_a_failure() {
        let row = |listed: Option<i64>, attempted: i64, error: Option<HostError>| HostRow {
            catalog: None,
            listed_at: listed.map(at),
            attempted_at: Some(at(attempted)),
            error,
            checking_since: None,
        };
        assert!(!row(Some(0), 0, None).due(at(STALE_AFTER_SECONDS)));
        assert!(row(Some(0), 0, None).due(at(STALE_AFTER_SECONDS + 1)));
        assert!(!row(Some(0), 0, Some(HostError::Failed)).due(at(60)));
        assert!(row(None, 0, Some(HostError::CliNotFound)).due(at(61)));
    }
}
