//! Cloud servers an admin creates from Admin > Runners (OV4d, ADR-0125 section 3, plan
//! 2026-12-03 D1, D3, D4): the choices in "Add a machine", creating a DigitalOcean server, the
//! server rows and the reconcile job.
//!
//! * [`create_server`] records the server and reserves its profile name, issues the one-time
//!   pairing token, calls the provider through [`wrapt_integrations_api::CloudServers`] and
//!   settles the row. Nothing in it assumes the server is permanent: OV5c (burst) calls it with
//!   its own name and tags.
//! * [`reconcile`] is the job `threads.cloud_servers`: a server whose create answer was lost is
//!   found again by its tag, so no paid server is ever left untracked.
//! * [`repo`] reads and writes `threads.cloud_server`; [`digitalocean`] is the provider's side.

use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_events::{
    AclSnapshot, AuditCategory, AuditDraft, AuditOutcome, EventDraft, Subject, audit,
};
use wrapt_integrations_api::{CallCtx, CloudError, CloudServerStatus, ConnectionId, CreateServer};
use wrapt_threads_api::{
    AddMachineChoice, AddMachineOption, CloudConnectionOption, CreateRunnerServer,
    DestroyRunnerServer, DigitalOceanChoices, DigitalOceanOptions, DigitalOceanRegion,
    DigitalOceanSize, RunnerServer, RunnerServerConnection, RunnerServerList, RunnerServerOptions,
    RunnerServerPairing, ServerDestroyCheck, ServerProvider, ServerState, ThreadsError,
    ThreadsRunnerServers,
};

use super::api::{changed, subject_id, subject_ref};
use super::pairing::PairingSettings;
use super::pairing_api::{
    InstallerInputs, cloud_init, cloud_init_wait, missing_installer, missing_with_a_file,
};
use super::schema::valid_name;
use crate::service::{Failure, Service, invalid, unavailable};
use crate::{SCHEMA, ThreadsDeps};

pub(crate) mod aws;
pub(crate) mod destroy;
pub(crate) mod digitalocean;
pub(crate) mod laptop;
pub(crate) mod members;
pub(crate) mod repo;
pub(crate) mod usage;

use repo::{Move, NewRow, ServerRow};

/// The job that settles servers: every minute, and once more after a server is created.
pub const KIND: &str = "threads.cloud_servers";

/// A `requested` server is left alone this long: its create request may still be in flight.
const REQUESTED_GRACE: Duration = Duration::from_secs(2 * 60);
/// A `requested` server no provider knows after this long was never created.
const REQUESTED_GIVE_UP: Duration = Duration::from_secs(10 * 60);
/// A `running` server is looked at most this often.
const RUNNING_RECHECK: Duration = Duration::from_secs(10 * 60);

/// An API provider and a link provider (plan D3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudKind {
    /// Created through the provider's API.
    DigitalOcean,
    /// Created by the admin from a filled-in quick-create link.
    Aws,
}

impl CloudKind {
    /// The kind of a stored provider.
    #[must_use]
    pub const fn of(provider: ServerProvider) -> Self {
        match provider {
            ServerProvider::DigitalOcean => Self::DigitalOcean,
            ServerProvider::Aws => Self::Aws,
        }
    }

    /// The stored provider.
    #[must_use]
    pub const fn provider(self) -> ServerProvider {
        match self {
            Self::DigitalOcean => ServerProvider::DigitalOcean,
            Self::Aws => ServerProvider::Aws,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The choices (plan D1)

/// Whether Wrapt has an address a new server can dial: `[threads.pairing] core_url` is set (a
/// loopback address counts, as it does for the installer's command).
#[must_use]
pub(crate) fn stable_address(s: &PairingSettings) -> bool {
    s.core_url.is_some()
}

const NOT_SET_UP_DO: &str =
    "Not set up on this server: the server's operator adds a DigitalOcean app.";
const NOT_SET_UP_AWS: &str =
    "Not set up on this server: the server's operator adds the AWS template.";
const NOT_SET_UP_K8S: &str =
    "Not set up on this server: the server's operator adds the runner image.";
const NEEDS_ADDRESS: &str = laptop::NEEDS_ADDRESS;

/// Why a choice cannot be used now: the stable code and the plain line, `None` when it can. The
/// options and every request run this one function, so the dialog never offers a choice whose
/// request would fail for a missing setting (M8). The order is: what the operator sets up, the
/// stable address, then the installer's inputs.
pub(crate) fn why_not(
    deps: &ThreadsDeps,
    choice: AddMachineChoice,
) -> Option<(&'static str, String)> {
    let s = deps.pairing.settings();
    let not_set_up = |text: &str| Some(("not_set_up", text.to_owned()));
    let installer = |missing: Vec<&'static str>| {
        (!missing.is_empty()).then(|| {
            (
                "installer_missing",
                format!(
                    "Not set up on this server: the operator still has to set {}.",
                    missing.join(", ")
                ),
            )
        })
    };
    // With a stable address nothing changes. Without one the choices that Wrapt can dial need
    // the link; another provider needs the address (OV4d2 D10).
    let address = || {
        if stable_address(s) {
            None
        } else if laptop::laptop_choice(choice) {
            laptop::link_reason(deps)
        } else {
            Some(("stable_address_needed", NEEDS_ADDRESS.to_owned()))
        }
    };
    match choice {
        AddMachineChoice::Machine => None,
        AddMachineChoice::DigitalOcean => {
            if !digitalocean::set_up(&*deps.cloud_servers) {
                return not_set_up(NOT_SET_UP_DO);
            }
            address().or_else(|| installer(missing_installer(s)))
        }
        AddMachineChoice::Aws => {
            if s.aws_template_url.is_none() {
                return not_set_up(NOT_SET_UP_AWS);
            }
            address()
                .or_else(|| installer(missing_with_a_file(s)))
                .or_else(|| {
                    laptop::on_a_laptop(deps)
                        .then(|| laptop::aws_installer_reason(deps))
                        .flatten()
                })
        }
        AddMachineChoice::OtherProvider => address().or_else(|| installer(missing_installer(s))),
        AddMachineChoice::Kubernetes => {
            if s.runner_image.is_none() {
                return not_set_up(NOT_SET_UP_K8S);
            }
            address().or_else(|| {
                installer(if s.thread_image.is_none() {
                    vec!["thread_image"]
                } else {
                    Vec::new()
                })
            })
        }
    }
}

/// The error a request for an unavailable choice answers with.
fn refusal((code, text): (&'static str, String)) -> ThreadsError {
    match code {
        "stable_address_needed" => ThreadsError::StableAddressNeeded,
        "installer_missing" => ThreadsError::PairingUnavailable(text),
        _ => ThreadsError::CloudUnavailable(text),
    }
}

/// The five choices, with whether each can be used now.
#[must_use]
pub(crate) fn options(deps: &ThreadsDeps) -> Vec<AddMachineOption> {
    [
        AddMachineChoice::Machine,
        AddMachineChoice::DigitalOcean,
        AddMachineChoice::Aws,
        AddMachineChoice::OtherProvider,
        AddMachineChoice::Kubernetes,
    ]
    .into_iter()
    .map(|choice| match why_not(deps, choice) {
        None => AddMachineOption {
            choice,
            available: true,
            reason: None,
            code: None,
        },
        Some((code, text)) => AddMachineOption {
            choice,
            available: false,
            reason: Some(text),
            code: Some(code.to_owned()),
        },
    })
    .collect()
}

// ---------------------------------------------------------------------------------------------
// Audit and events

/// The audit row (when `audit_action` is given) and the `threads.runner.changed` event of one
/// server change, in the change's transaction. Names and ids only, never a token or user data.
async fn record(
    service: &Service,
    tx: &mut Tx,
    row: &ServerRow,
    audit_action: Option<(&str, AuditOutcome)>,
    details: Value,
    event_action: &str,
) -> Result<(), Failure> {
    let name = row.name.as_str();
    let id = subject_id(name);
    if let Some((action, outcome)) = audit_action {
        audit::record(
            tx,
            AuditDraft::new(AuditCategory::Security, action, outcome)
                .subject(subject_ref(name)?, id)
                .details(details),
        )
        .await?;
    }
    let draft = EventDraft::new(
        "threads.runner.changed",
        Subject {
            reference: subject_ref(name)?,
            id,
            version: None,
        },
        &changed(
            event_action,
            Some(name),
            None,
            row.created_by.unwrap_or_default(),
        ),
        AclSnapshot::org(),
    )
    .map_err(unavailable)?;
    service
        .deps
        .events
        .emit(tx, draft)
        .await
        .map_err(unavailable)?;
    Ok(())
}

fn details(row: &ServerRow, extra: &Value) -> Value {
    let mut out = json!({
        "server": row.id.to_string(),
        "runner": row.name,
        "provider": row.provider,
        "region": row.region,
        "size": row.size,
    });
    if let (Some(out), Some(extra)) = (out.as_object_mut(), extra.as_object()) {
        out.extend(extra.clone());
    }
    out
}

/// Asks for a run of the reconcile job now, so a lost answer is not left for the next minute.
/// A process with no jobs handle (tests, tools) does nothing: the schedule catches up.
async fn nudge(deps: &ThreadsDeps, tx: &mut Tx) -> Result<(), Failure> {
    let Some(jobs) = deps.jobs.get() else {
        return Ok(());
    };
    let draft =
        wrapt_jobs::JobDraft::new(KIND, &json!({})).unique_key("threads.cloud_servers:nudge");
    match jobs.enqueue(tx, draft).await {
        Ok(_) => Ok(()),
        Err(wrapt_jobs::JobsError::Db(e)) => Err(Failure::Db(e)),
        // The nudge is an optimisation: the schedule settles the server within the minute.
        Err(other) => {
            tracing::warn!(error = %other, "the cloud servers job could not be nudged");
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Creating

/// What a new server is made from. The provider-specific checks (the account may be used, the
/// region and size exist) are the caller's; the name, the token and the row are made here.
pub(crate) struct NewServer<'a> {
    pub(crate) kind: CloudKind,
    /// The cloud account.
    pub(crate) connection: Uuid,
    /// `org` or `user`.
    pub(crate) scope: String,
    /// The name of the runner profile the server will serve.
    pub(crate) name: String,
    pub(crate) region: String,
    pub(crate) size: String,
    pub(crate) price_hourly: Option<f64>,
    pub(crate) by: UserId,
    pub(crate) inputs: &'a InstallerInputs,
    /// Tags besides the one that identifies the row.
    pub(crate) tags: Vec<String>,
    /// A temporary runner (OV5c).
    pub(crate) burst: bool,
}

/// The tag a server carries at the provider, so the job can find it after a lost answer.
#[must_use]
pub(crate) fn tag_of(id: Uuid) -> String {
    format!("wrapt-server-{id}")
}

/// Creates a server: in one transaction the name lock, the name check against profiles and live
/// servers, the pairing token and the row (`requested`); after the commit the provider call;
/// then the row settles. A refused call fails the row and spends the token; a lost answer leaves
/// it `requested` for [`reconcile`].
///
/// # Errors
/// `Conflict` for a name that is taken or reserved; the provider's refusals mapped by
/// [`digitalocean::to_threads`].
pub(crate) async fn create_server(
    service: &Service,
    cx: &Ctx,
    new: NewServer<'_>,
) -> Result<ServerRow, ThreadsError> {
    let deps = &service.deps;
    let id = Uuid::now_v7();
    let by = new.by.as_uuid();
    let now = cx.now();
    // Wrapt without a stable address dials the server it creates (OV4d2): a join token, a
    // user data that waits for Wrapt, and a firewall that opens the join port only.
    let laptop = laptop::on_a_laptop(deps);
    let wrapt_key = if laptop {
        Some(laptop::key_line(deps).await?)
    } else {
        None
    };
    let row = NewRow {
        id,
        provider: new.kind.provider(),
        name: new.name.clone(),
        region: new.region.clone(),
        size: new.size.clone(),
        price_hourly: new.price_hourly,
        connection_id: Some(new.connection),
        connection_scope: Some(new.scope.clone()),
        token_id: Uuid::nil(),
        tag: tag_of(id),
        by,
        firewall_port: laptop.then(|| deps.pairing.settings().join_port),
        burst: new.burst,
    };
    let token = {
        let (service, row) = (service.clone(), row.clone());
        service
            .clone()
            .run(cx, move |tx| {
                let (service, mut row) = (service.clone(), row.clone());
                Box::pin(async move {
                    let (token_id, token) =
                        laptop::issue(tx, &service.deps, laptop, now, &row.name, row.by).await?;
                    row.token_id = token_id;
                    repo::insert(tx, &row, now).await?;
                    let stored = repo::get(tx, row.id, false)
                        .await?
                        .ok_or_else(|| unavailable("server row"))?;
                    record(
                        &service,
                        tx,
                        &stored,
                        Some(("threads.runner_server_created", AuditOutcome::Success)),
                        details(
                            &stored,
                            &json!({"price_hourly": stored.price_hourly, "burst": stored.burst}),
                        ),
                        "server_created",
                    )
                    .await?;
                    nudge(&service.deps, tx).await?;
                    Ok::<_, Failure>(token)
                })
            })
            .await?
    };

    // After the commit: the provider. The user data holds the token and is never logged.
    let user_data = match &wrapt_key {
        Some(key) => cloud_init_wait(new.inputs, &token, key),
        None => cloud_init(new.inputs, &token),
    };
    drop(token);
    let mut tags = vec![tag_of(id)];
    tags.extend(new.tags.iter().cloned());
    let request = CreateServer::new(&new.name, &new.region, &new.size, user_data, tags);
    let who = CallCtx::Person(new.by);
    let outcome = digitalocean::create(&*deps.cloud_servers, &who, new.connection, request).await;
    match outcome {
        Ok(created) => {
            let (provider_ref, ip) = (created.provider_ref, created.public_ipv4);
            service
                .run(cx, move |tx| {
                    let (provider_ref, ip) = (provider_ref.clone(), ip.clone());
                    Box::pin(async move {
                        let mv = Move {
                            provider_ref: Some(&provider_ref),
                            public_ipv4: ip.as_deref(),
                            ..Move::default()
                        };
                        repo::set_state(tx, id, &["requested"], "creating", &mv, now).await?;
                        Ok::<_, Failure>(())
                    })
                })
                .await?;
            // The firewall follows the droplet (laptop servers; best effort, the job retries).
            if laptop && let Err(error) = laptop::settle(service, cx, id, &who).await {
                tracing::warn!(server = %id, %error, "the firewall of a new server was not made");
            }
        }
        Err(error) if digitalocean::is_open(&error) => {
            tracing::warn!(server = %id, "the provider did not answer the create; the job will look for it");
        }
        Err(error) => {
            fail(
                service,
                cx,
                id,
                &["requested", "creating"],
                &error.to_string(),
                None,
            )
            .await?;
            return Err(digitalocean::to_threads(error));
        }
    }
    let loaded = service
        .run(cx, move |tx| {
            Box::pin(async move { repo::get(tx, id, false).await })
        })
        .await?;
    loaded.ok_or(ThreadsError::NotFound)
}

/// Fails a server: the row moves to `failed` with the reason, its token is spent so it can never
/// be claimed, and the failure is audited and announced. Returns whether the row moved (a row
/// that moved on meanwhile is left alone).
async fn fail(
    service: &Service,
    cx: &Ctx,
    id: Uuid,
    from: &'static [&'static str],
    message: &str,
    ended: Option<Timestamp>,
) -> Result<bool, ThreadsError> {
    let message = message.to_owned();
    let now = cx.now();
    service
        .run(cx, move |tx| {
            let (service, message) = (service.clone(), message.clone());
            Box::pin(async move {
                let Some(row) = repo::get(tx, id, true).await? else {
                    return Ok(false);
                };
                let mv = Move {
                    error: Some(&message),
                    billing_ended: ended,
                    ..Move::default()
                };
                if !repo::set_state(tx, id, from, "failed", &mv, now).await? {
                    return Ok(false);
                }
                if let Some(token) = row.token_id {
                    repo::spend_token(tx, token, now).await?;
                }
                record(
                    &service,
                    tx,
                    &row,
                    Some(("threads.runner_server_create_failed", AuditOutcome::Failed)),
                    details(&row, &json!({"reason": message})),
                    "server_failed",
                )
                .await?;
                Ok::<_, Failure>(true)
            })
        })
        .await
}

// ---------------------------------------------------------------------------------------------
// The reconcile job (plan D4 step 4)

fn system(deps: &ThreadsDeps) -> Ctx {
    Ctx::system("threads.cloud_servers", deps.clock.clone())
}

fn since(now: Timestamp, then: Timestamp) -> Duration {
    Duration::from_secs(u64::try_from((now.as_jiff() - then.as_jiff()).get_seconds()).unwrap_or(0))
}

/// Settles the servers that are not finished: `requested` ones are looked up by their tag,
/// `creating` ones become `running`, `running` ones are checked now and then, and an AWS row
/// whose token expired unclaimed becomes `failed`. Each row is handled with the connection it
/// names and nothing else. Returns how many rows changed.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the rows cannot be read.
pub async fn reconcile(deps: &ThreadsDeps) -> Result<usize, ThreadsError> {
    let service = Service::new(deps.clone());
    let cx = system(deps);
    let rows = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move { repo::open(tx).await })
    })
    .await
    .map_err(ThreadsError::from)?;
    let mut changed = 0;
    for row in rows {
        sample_busy(&service, &cx, &row).await;
        match step(&service, &cx, &row).await {
            Ok(true) => changed += 1,
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(server = %row.id, %error, "a cloud server could not be settled");
            }
        }
    }
    Ok(changed)
}

/// Notes that a running burst server had work on its profiles now (plan D3). It reads and writes
/// this database only: it never calls the provider and never starts a destroy or a create.
async fn sample_busy(service: &Service, cx: &Ctx, row: &ServerRow) {
    if !row.burst || row.state() != Some(ServerState::Running) {
        return;
    }
    let (id, now) = (row.id, cx.now());
    let done = service
        .run(cx, move |tx| {
            Box::pin(async move { usage::sample_busy(tx, id, now).await })
        })
        .await;
    if let Err(error) = done {
        tracing::warn!(server = %id, %error, "a cloud server's load could not be sampled");
    }
}

/// One row of the job: its state, then (laptop servers) its firewall and address, which do not
/// wait for the recheck interval of a running server.
async fn step(service: &Service, cx: &Ctx, row: &ServerRow) -> Result<bool, ThreadsError> {
    let moved = step_state(service, cx, row).await;
    if let (Some(_), Some(connection)) = (row.firewall_port, row.connection_id) {
        let who = CallCtx::System {
            connection: ConnectionId::from_uuid(connection),
        };
        match laptop::settle(service, cx, row.id, &who).await {
            Ok(changed) => {
                if let Ok(moved) = &moved {
                    return Ok(*moved || changed);
                }
            }
            Err(error) => {
                tracing::warn!(server = %row.id, %error, "a laptop server's firewall could not be settled");
            }
        }
    }
    moved
}

async fn step_state(service: &Service, cx: &Ctx, row: &ServerRow) -> Result<bool, ThreadsError> {
    let now = cx.now();
    let Some(provider) = row.provider() else {
        return Ok(false);
    };
    if provider == ServerProvider::Aws {
        return aws_step(service, cx, row).await;
    }
    let Some(conn) = row.connection_id else {
        return Ok(false);
    };
    let deps = &service.deps;
    let who = CallCtx::System {
        connection: ConnectionId::from_uuid(conn),
    };
    let cloud = &*deps.cloud_servers;
    let age = since(now, row.created_at);
    let id = row.id;
    match row.state().ok_or(ThreadsError::Unavailable)? {
        ServerState::Requested => {
            if age < REQUESTED_GRACE {
                return Ok(false);
            }
            match digitalocean::find_by_tag(cloud, &who, conn, &row.tag).await {
                Ok(Some(found)) => {
                    let (provider_ref, ip) = (found.provider_ref, found.public_ipv4);
                    moved(
                        service,
                        cx,
                        id,
                        &["requested"],
                        "creating",
                        provider_ref,
                        ip,
                    )
                    .await
                }
                Ok(None) if age >= REQUESTED_GIVE_UP => {
                    fail(
                        service,
                        cx,
                        id,
                        &["requested"],
                        "DigitalOcean did not create the server.",
                        None,
                    )
                    .await
                }
                Ok(None) => Ok(false),
                Err(error) => note_error(service, cx, row, &error).await,
            }
        }
        ServerState::Creating => {
            let Some(provider_ref) = row.provider_ref.clone() else {
                return Ok(false);
            };
            match digitalocean::get(cloud, &who, conn, &provider_ref).await {
                Ok(Some(found)) if found.status == CloudServerStatus::Active => {
                    moved(
                        service,
                        cx,
                        id,
                        &["creating"],
                        "running",
                        provider_ref,
                        found.public_ipv4,
                    )
                    .await
                }
                Ok(Some(found)) => {
                    let ip = found.public_ipv4;
                    service
                        .run(cx, move |tx| {
                            let ip = ip.clone();
                            Box::pin(async move {
                                let mv = Move {
                                    public_ipv4: ip.as_deref(),
                                    // The last sighting bounds the cost if it is deleted.
                                    checked: true,
                                    ..Move::default()
                                };
                                repo::note(tx, id, &mv, now).await?;
                                Ok::<_, Failure>(false)
                            })
                        })
                        .await
                }
                Ok(None) => {
                    fail(
                        service,
                        cx,
                        id,
                        &["creating"],
                        "The server was deleted at DigitalOcean.",
                        // The provider's resource existed until the last time it was seen.
                        Some(row.last_checked_at.unwrap_or(row.created_at)),
                    )
                    .await
                }
                Err(error) => note_error(service, cx, row, &error).await,
            }
        }
        ServerState::Running => {
            if row
                .last_checked_at
                .is_some_and(|at| since(now, at) < RUNNING_RECHECK)
            {
                return Ok(false);
            }
            let Some(provider_ref) = row.provider_ref.clone() else {
                return Ok(false);
            };
            match digitalocean::get(cloud, &who, conn, &provider_ref).await {
                Ok(Some(_)) => {
                    service
                        .run(cx, move |tx| {
                            Box::pin(async move {
                                let mv = Move {
                                    checked: true,
                                    ..Move::default()
                                };
                                repo::note(tx, id, &mv, now).await?;
                                Ok::<_, Failure>(false)
                            })
                        })
                        .await
                }
                Ok(None) => {
                    let (last_seen, created) = (row.last_checked_at, row.created_at);
                    // Its profiles are not retired automatically: the admin sees "Deleted
                    // outside Wrapt" and uses "Destroy server", which then only retires them.
                    service
                        .run(cx, move |tx| {
                            Box::pin(async move {
                                let mv = Move {
                                    error: Some("Deleted outside Wrapt."),
                                    checked: true,
                                    // It existed until the last time it was seen.
                                    billing_ended: Some(last_seen.unwrap_or(created)),
                                    ..Move::default()
                                };
                                repo::set_state(tx, id, &["running"], "gone", &mv, now).await
                            })
                        })
                        .await
                }
                Err(error) => note_error(service, cx, row, &error).await,
            }
        }
        ServerState::Destroying => {
            // Only a destroy that passed the ownership check leaves a row here; the
            // job deletes with the connection on the row and nothing else.
            destroy::delete_at_provider(service, cx, row, &who).await
        }
        _ => Ok(false),
    }
}

/// An AWS row whose token expired unclaimed has not paired: it fails, which ends its reservation
/// of the name. No provider API is called for AWS.
async fn aws_step(service: &Service, cx: &Ctx, row: &ServerRow) -> Result<bool, ThreadsError> {
    if row.state() != Some(ServerState::Requested) {
        return Ok(false);
    }
    let (id, token, now) = (row.id, row.token_id, cx.now());
    let Some(token) = token else {
        return Ok(false);
    };
    let lapsed = service
        .run(cx, move |tx| {
            Box::pin(async move { repo::token_lapsed(tx, token, now).await })
        })
        .await?;
    if !lapsed {
        return Ok(false);
    }
    fail(
        service,
        cx,
        id,
        &["requested"],
        "It has not paired. If you created the stack, delete it in AWS.",
        None,
    )
    .await
}

/// Moves a row forward after the provider answered; announces `server_running`.
async fn moved(
    service: &Service,
    cx: &Ctx,
    id: Uuid,
    from: &'static [&'static str],
    to: &'static str,
    provider_ref: String,
    ip: Option<String>,
) -> Result<bool, ThreadsError> {
    let now = cx.now();
    service
        .run(cx, move |tx| {
            let (service, provider_ref, ip) = (service.clone(), provider_ref.clone(), ip.clone());
            Box::pin(async move {
                let mv = Move {
                    provider_ref: Some(&provider_ref),
                    public_ipv4: ip.as_deref(),
                    error: Some(""),
                    checked: to == "running",
                    billing_ended: None,
                };
                if !repo::set_state(tx, id, from, to, &mv, now).await? {
                    return Ok(false);
                }
                if to == "running"
                    && let Some(row) = repo::get(tx, id, false).await?
                {
                    record(&service, tx, &row, None, Value::Null, "server_running").await?;
                }
                Ok::<_, Failure>(true)
            })
        })
        .await
}

/// A call that failed for a reason an admin can act on (the account must be connected again):
/// keeps the row and says so on it. A passing failure (unreachable, rate limited) is retried next
/// minute without a trace.
async fn note_error(
    service: &Service,
    cx: &Ctx,
    row: &ServerRow,
    error: &CloudError,
) -> Result<bool, ThreadsError> {
    if digitalocean::is_open(error) {
        return Ok(false);
    }
    let (id, now, text) = (row.id, cx.now(), error.to_string());
    service
        .run(cx, move |tx| {
            let text = text.clone();
            Box::pin(async move {
                let mv = Move {
                    error: Some(&text),
                    ..Move::default()
                };
                repo::note(tx, id, &mv, now).await?;
                Ok::<_, Failure>(false)
            })
        })
        .await
}

// ---------------------------------------------------------------------------------------------
// The admin API

impl Service {
    /// The names of the people the rows mention.
    async fn names_of(&self, cx: &Ctx, rows: &[ServerRow]) -> HashMap<Uuid, String> {
        let mut ids: Vec<UserId> = Vec::new();
        for r in rows {
            for id in [r.created_by, r.destroyed_by, r.destroy_requested_by]
                .into_iter()
                .flatten()
            {
                ids.push(UserId::from_uuid(id));
            }
        }
        match self.deps.identity.display_names(cx, &ids).await {
            Ok(map) => map
                .into_iter()
                .map(|(id, p)| (id.as_uuid(), p.display_name))
                .collect(),
            Err(_) => HashMap::new(),
        }
    }

    /// The rows as the API shows them.
    async fn server_views(
        &self,
        cx: &Ctx,
        rows: Vec<ServerRow>,
    ) -> Result<Vec<RunnerServer>, ThreadsError> {
        let names = self.names_of(cx, &rows).await;
        let tokens: Vec<(Uuid, Option<Uuid>)> = rows.iter().map(|r| (r.id, r.token_id)).collect();
        let now = cx.now();
        let burst_rows: Vec<ServerRow> = rows.iter().filter(|r| r.burst).cloned().collect();
        let (pairings, members, joins, usages) = self
            .run(cx, move |tx| {
                let tokens = tokens.clone();
                let burst_rows = burst_rows.clone();
                Box::pin(async move {
                    let mut out = HashMap::new();
                    let mut joins = HashMap::new();
                    let mut ids = Vec::new();
                    for (id, token) in tokens {
                        ids.push(id);
                        if let Some(token) = token {
                            if let Some(found) = repo::pairing_of(tx, token).await? {
                                out.insert(id, found);
                            }
                            if let Some(view) = crate::runner::join::join_of(tx, token, now).await?
                            {
                                joins.insert(id, view);
                            }
                        }
                    }
                    let members = repo::members_of(tx, &ids).await?;
                    let usages = usage::for_rows(tx, &burst_rows, now).await?;
                    Ok::<_, Failure>((out, members, joins, usages))
                })
            })
            .await?;
        let who = CallCtx::Person(UserId::from_uuid(cx.principal().user_id.as_uuid()));
        let connections = if digitalocean::set_up(&*self.deps.cloud_servers) {
            digitalocean::usable(&*self.deps.cloud_servers, &who)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                let provider = r.provider()?;
                let state = r.state()?;
                let connection = r.connection_scope.clone().map(|scope| {
                    let found = connections
                        .iter()
                        .find(|c| Some(c.id.as_uuid()) == r.connection_id);
                    RunnerServerConnection {
                        scope,
                        label: found.map(|c| c.label.clone()),
                        owner_name: found
                            .and_then(|c| c.owner)
                            .and_then(|o| names.get(&o.as_uuid()).cloned()),
                    }
                });
                let pairing = pairings.get(&r.id);
                Some(RunnerServer {
                    id: r.id,
                    provider,
                    name: r.name.clone(),
                    region: r.region.clone(),
                    size: r.size.clone(),
                    price_hourly: r.price_hourly,
                    state,
                    public_ipv4: r.public_ipv4.clone(),
                    error: r.error.clone(),
                    connection,
                    pairing: pairing.and_then(|(_, state, fingerprint)| {
                        Some(RunnerServerPairing {
                            state: wrapt_threads_api::RunnerPairingState::parse(state)?,
                            fingerprint: fingerprint.clone(),
                        })
                    }),
                    profiles: members.get(&r.id).cloned().unwrap_or_default(),
                    created_at: r.created_at,
                    created_by: r.created_by.and_then(|c| names.get(&c).cloned()),
                    destroyed_at: r.destroyed_at,
                    destroyed_by: r.destroyed_by.and_then(|d| names.get(&d).cloned()),
                    stack_url: (provider == ServerProvider::Aws)
                        .then(|| aws::stack_url(&r.region, &r.name)),
                    burst: r.burst,
                    usage: usages.get(&r.id).cloned(),
                    aws_link: None,
                    join: joins.get(&r.id).and_then(crate::runner::join_api::join_dto),
                    firewall_port: r.firewall_port,
                })
            })
            .collect())
    }

    fn caller(cx: &Ctx) -> CallCtx {
        CallCtx::Person(UserId::from_uuid(cx.principal().user_id.as_uuid()))
    }
}

#[async_trait]
impl ThreadsRunnerServers for Service {
    async fn server_options(&self, cx: &Ctx) -> Result<RunnerServerOptions, ThreadsError> {
        self.runner_admin(cx)?;
        let cloud = &*self.deps.cloud_servers;
        let digitalocean = if digitalocean::set_up(cloud) {
            let connections = digitalocean::usable(cloud, &Self::caller(cx))
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|c| CloudConnectionOption {
                    id: c.id.as_uuid(),
                    scope: c.scope.as_str().to_owned(),
                    label: c.label,
                    state: c.state.as_str().to_owned(),
                })
                .collect();
            Some(DigitalOceanOptions { connections })
        } else {
            None
        };
        Ok(RunnerServerOptions {
            stable_address: stable_address(self.deps.pairing.settings()),
            choices: options(&self.deps),
            digitalocean,
        })
    }

    async fn digitalocean_choices(
        &self,
        cx: &Ctx,
        connection: Uuid,
    ) -> Result<DigitalOceanChoices, ThreadsError> {
        self.runner_admin(cx)?;
        let who = Self::caller(cx);
        let cloud = &*self.deps.cloud_servers;
        digitalocean::may_use(cloud, &who, connection)
            .await
            .map_err(digitalocean::to_threads)?;
        let choices = digitalocean::choices(cloud, &who, connection)
            .await
            .map_err(digitalocean::to_threads)?;
        Ok(DigitalOceanChoices {
            regions: choices
                .regions
                .into_iter()
                .map(|r| DigitalOceanRegion {
                    slug: r.slug,
                    name: r.name,
                })
                .collect(),
            sizes: choices
                .sizes
                .into_iter()
                .map(|s| DigitalOceanSize {
                    slug: s.slug,
                    vcpus: s.vcpus,
                    memory_mb: s.memory_mb,
                    disk_gb: s.disk_gb,
                    price_hourly: s.price_hourly,
                    price_monthly: s.price_monthly,
                    regions: s.regions,
                })
                .collect(),
        })
    }

    async fn create_server(
        &self,
        cx: &Ctx,
        input: CreateRunnerServer,
    ) -> Result<RunnerServer, ThreadsError> {
        self.pairing_admin(cx)?;
        let kind = match input.provider {
            ServerProvider::DigitalOcean => CloudKind::DigitalOcean,
            ServerProvider::Aws => return aws::create(self, cx, input).await,
        };
        if let Some(why) = why_not(&self.deps, AddMachineChoice::DigitalOcean) {
            return Err(refusal(why));
        }
        if !valid_name(&input.name) {
            return Err(invalid(
                "/name",
                "Use lowercase letters, digits and dashes, starting with a letter, up to 40 characters.",
            ));
        }
        let Some(connection) = input.connection else {
            return Err(invalid(
                "/connection",
                "Choose the DigitalOcean account to use.",
            ));
        };
        let who = Self::caller(cx);
        let cloud = &*self.deps.cloud_servers;
        digitalocean::may_use(cloud, &who, connection)
            .await
            .map_err(digitalocean::to_threads)?;
        let usable = digitalocean::usable(cloud, &who)
            .await
            .map_err(digitalocean::to_threads)?;
        let scope = usable
            .iter()
            .find(|c| c.id.as_uuid() == connection)
            .map(|c| c.scope.as_str().to_owned())
            .ok_or(ThreadsError::CloudConnectionMissing)?;
        let choices = digitalocean::choices(cloud, &who, connection)
            .await
            .map_err(digitalocean::to_threads)?;
        if !choices.regions.iter().any(|r| r.slug == input.region) {
            return Err(invalid("/region", "Choose one of the regions offered."));
        }
        let Some(size) = input
            .size
            .as_deref()
            .and_then(|slug| choices.sizes.iter().find(|s| s.slug == slug))
        else {
            return Err(invalid("/size", "Choose one of the sizes offered."));
        };
        if !size.regions.contains(&input.region) {
            return Err(invalid("/size", "That size is not offered in this region."));
        }
        // The same name rules as OV4b's token, before anything is recorded.
        self.pairing_target(cx, Some(&input.name), None).await?;
        let inputs = laptop::inputs(self.deps.pairing.settings())?;
        let by = UserId::from_uuid(cx.principal().user_id.as_uuid());
        let row = create_server(
            self,
            cx,
            NewServer {
                kind,
                connection,
                scope,
                name: input.name.clone(),
                region: input.region.clone(),
                size: size.slug.clone(),
                price_hourly: Some(size.price_hourly),
                by,
                inputs: &inputs,
                tags: vec!["wrapt-runner".to_owned()],
                burst: input.burst,
            },
        )
        .await?;
        self.server_views(cx, vec![row])
            .await?
            .pop()
            .ok_or(ThreadsError::Unavailable)
    }

    async fn list_servers(&self, cx: &Ctx) -> Result<RunnerServerList, ThreadsError> {
        self.runner_admin(cx)?;
        let rows = self
            .run(cx, |tx| Box::pin(async move { repo::list(tx).await }))
            .await?;
        Ok(RunnerServerList {
            servers: self.server_views(cx, rows).await?,
        })
    }

    async fn get_server(&self, cx: &Ctx, id: Uuid) -> Result<RunnerServer, ThreadsError> {
        self.runner_admin(cx)?;
        let row = self
            .run(cx, move |tx| {
                Box::pin(async move { repo::get(tx, id, false).await })
            })
            .await?
            .ok_or(ThreadsError::NotFound)?;
        self.server_views(cx, vec![row])
            .await?
            .pop()
            .ok_or(ThreadsError::NotFound)
    }

    async fn destroy_check(&self, cx: &Ctx, id: Uuid) -> Result<ServerDestroyCheck, ThreadsError> {
        destroy::check(self, cx, id).await
    }

    async fn purge_server(&self, cx: &Ctx, id: Uuid) -> Result<ServerDestroyCheck, ThreadsError> {
        destroy::purge(self, cx, id).await
    }

    async fn destroy_server(
        &self,
        cx: &Ctx,
        id: Uuid,
        input: DestroyRunnerServer,
    ) -> Result<RunnerServer, ThreadsError> {
        destroy::destroy(self, cx, id, input).await
    }
}
