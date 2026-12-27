//! "Destroy server" (OV4d, plan D7, ADR-0125 sections 6 and 9): the
//! check of what remains on the profiles a server serves, the purge of kept work, and the destroy
//! itself.
//!
//! * [`compute`] lists every sandbox of a served profile that still holds a backend resource (a
//!   machine, a workspace or a snapshot; historical rows do not count). It describes a thread only
//!   to a caller who may open it (ADR-0009: administrators have no bypass); any other thread is
//!   counted by kind and still blocks (B2).
//! * [`purge`] asks the control plane to release the kept work of **ended** threads that are not
//!   under legal hold and that the caller may open. It never touches a running or paused thread.
//! * [`destroy`] authorizes the connection first (M1), then in one transaction takes the locks in
//!   the one order (M2: quota, server row, token row, profiles in name order), runs the check,
//!   retires every served profile, spends an unused token and moves the row; the provider is called
//!   after the commit and the reconcile job finishes a delete that did not go through.
//! * [`unpair_guard`] keeps an unpair from stranding work on a served profile (M3).

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_db::Tx;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_integrations_api::{CallCtx, CloudError};
use wrapt_threads_api::{
    DestroyMode, DestroyRunnerServer, HiddenWork, ProfileWork, RemainingKind, RemainingWork,
    RunnerServer, SandboxDesiredState, ServerDestroyCheck, ServerProvider, ServerState,
    ThreadsError,
};

use super::repo::{self, Move, ServerRow};
use super::{details, digitalocean, record};
use crate::repo::{self as threads_repo, Which};
use crate::runner::api::{changed, subject_id, subject_ref, version_of};
use crate::runner::{pairing_confirm, repo as profiles};
use crate::service::{Failure, Service, invalid, unavailable};

/// Shown while a delete did not go through because the account must be connected again.
const RECONNECT: &str =
    "Reconnect DigitalOcean, or delete it in DigitalOcean and choose \"I will delete it myself\".";
/// Shown while the provider cannot be reached; the job tries again.
const RETRYING: &str = "The provider could not be reached. Wrapt will try again.";

// ---------------------------------------------------------------------------------------------
// The check

/// One sandbox of a served profile that still holds something.
struct Held {
    profile: String,
    thread: Uuid,
    title: String,
    owner: Uuid,
    status: String,
    desired: String,
    holds: Vec<String>,
}

impl Held {
    /// An ended thread: finished or failed, or told to finish or be purged.
    fn ended(&self) -> bool {
        matches!(self.status.as_str(), "done" | "failed")
            || matches!(self.desired.as_str(), "finished" | "purged")
    }
}

/// Every sandbox pinned to one of `profiles` that holds a backend resource: not terminated or
/// failed, or with a machine, a workspace or a snapshot left (ADR-0125 M4).
async fn holding(tx: &mut Tx, profiles: &[String]) -> Result<Vec<Held>, Failure> {
    let rows = sqlx::query(
        "SELECT s.runner, t.id, t.title, t.owner_id, t.status, s.desired_state,
                s.state, s.machine IS NOT NULL AS machine, s.workspace_ref IS NOT NULL AS workspace,
                s.snapshot_ref IS NOT NULL AS snapshot
         FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id
         WHERE s.runner = ANY($1)
           AND (s.state NOT IN ('terminated', 'failed') OR s.machine IS NOT NULL
                OR s.workspace_ref IS NOT NULL OR s.snapshot_ref IS NOT NULL)
         ORDER BY s.runner, t.number",
    )
    .bind(profiles)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| {
            let mut holds = Vec::new();
            for (column, name) in [
                ("machine", "machine"),
                ("workspace", "workspace"),
                ("snapshot", "snapshot"),
            ] {
                if r.try_get::<bool, _>(column)? {
                    holds.push(name.to_owned());
                }
            }
            if holds.is_empty() {
                holds.push("sandbox".to_owned());
            }
            Ok(Held {
                profile: r.try_get("runner")?,
                thread: r.try_get("id")?,
                title: r.try_get("title")?,
                owner: r.try_get("owner_id")?,
                status: r.try_get("status")?,
                desired: r.try_get("desired_state")?,
                holds,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Failure::from)
}

/// The check, and the threads a purge by the same caller would act on.
pub(crate) struct Computed {
    pub(crate) check: ServerDestroyCheck,
    /// Kept work of ended threads the caller may open, not under legal hold, not yet purging.
    pub(crate) purge: Vec<Uuid>,
}

/// Runs the check for `profiles` as the caller of `cx`: what each holds, described only for
/// threads the caller may open (B2), legal hold read from the privacy service.
pub(crate) async fn compute(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    profiles: &[String],
) -> Result<Computed, Failure> {
    let held = holding(tx, profiles).await?;
    let ended: Vec<Uuid> = held
        .iter()
        .filter(|h| h.ended())
        .map(|h| h.thread)
        .collect();
    let legal: HashSet<Uuid> = if ended.is_empty() {
        HashSet::new()
    } else {
        service
            .deps
            .privacy
            .held(&crate::sandbox::system(&service.deps), &ended)
            .await
            .map_err(|_| ThreadsError::Unavailable)?
            .into_iter()
            .collect()
    };
    let mut visible: HashMap<Uuid, String> = HashMap::new();
    for h in &held {
        match threads_repo::read(tx, cx.principal(), Which::Id(h.thread), false).await {
            Ok(thread) => {
                visible.insert(h.thread, thread.key());
            }
            Err(ThreadsError::NotFound) => {}
            Err(other) => return Err(other.into()),
        }
    }
    let owners: Vec<UserId> = held
        .iter()
        .filter(|h| visible.contains_key(&h.thread))
        .map(|h| UserId::from_uuid(h.owner))
        .collect();
    let names: HashMap<Uuid, String> = if owners.is_empty() {
        HashMap::new()
    } else {
        service
            .deps
            .identity
            .display_names(cx, &owners)
            .await
            .map(|m| {
                m.into_iter()
                    .map(|(id, p)| (id.as_uuid(), p.display_name))
                    .collect()
            })
            .unwrap_or_default()
    };
    let kind_of = |h: &Held| {
        if !h.ended() {
            RemainingKind::Active
        } else if legal.contains(&h.thread) {
            RemainingKind::Held
        } else if h.desired == "purged" {
            RemainingKind::Purging
        } else {
            RemainingKind::Kept
        }
    };
    let mut out: BTreeMap<&str, ProfileWork> = profiles
        .iter()
        .map(|name| {
            (
                name.as_str(),
                ProfileWork {
                    name: name.clone(),
                    remaining: Vec::new(),
                    hidden: Vec::new(),
                },
            )
        })
        .collect();
    let mut purge = Vec::new();
    for h in &held {
        let kind = kind_of(h);
        let Some(profile) = out.get_mut(h.profile.as_str()) else {
            continue;
        };
        if let Some(key) = visible.get(&h.thread) {
            if kind == RemainingKind::Kept {
                purge.push(h.thread);
            }
            profile.remaining.push(RemainingWork {
                thread: key.clone(),
                title: h.title.clone(),
                owner: names.get(&h.owner).cloned(),
                kind,
                holds: h.holds.clone(),
            });
        } else if let Some(count) = profile.hidden.iter_mut().find(|c| c.kind == kind) {
            count.count += 1;
        } else {
            profile.hidden.push(HiddenWork { kind, count: 1 });
        }
    }
    Ok(Computed {
        check: ServerDestroyCheck {
            allowed: held.is_empty(),
            profiles: profiles
                .iter()
                .filter_map(|name| out.remove(name.as_str()))
                .collect(),
            purgeable: u32::try_from(purge.len()).unwrap_or(u32::MAX),
        },
        purge,
    })
}

/// The server and the profiles it serves.
async fn served(tx: &mut Tx, id: Uuid) -> Result<(ServerRow, Vec<String>), Failure> {
    let row = repo::get(tx, id, false)
        .await?
        .ok_or(ThreadsError::NotFound)?;
    let members = repo::members_of(tx, &[id])
        .await?
        .remove(&id)
        .unwrap_or_default();
    Ok((row, members))
}

/// `GET /admin/runner-servers/{id}/destroy-check`.
pub(crate) async fn check(
    service: &Service,
    cx: &Ctx,
    id: Uuid,
) -> Result<ServerDestroyCheck, ThreadsError> {
    service.runner_admin(cx)?;
    let (svc, cx2) = (service.clone(), cx.clone());
    service
        .run(cx, move |tx| {
            let (svc, cx) = (svc.clone(), cx2.clone());
            Box::pin(async move {
                let (_, members) = served(tx, id).await?;
                Ok::<_, Failure>(compute(&svc, tx, &cx, &members).await?.check)
            })
        })
        .await
}

// ---------------------------------------------------------------------------------------------
// Purge

/// `POST /admin/runner-servers/{id}:purge`.
pub(crate) async fn purge(
    service: &Service,
    cx: &Ctx,
    id: Uuid,
) -> Result<ServerDestroyCheck, ThreadsError> {
    service.pairing_admin(cx)?;
    let (svc, cx2) = (service.clone(), cx.clone());
    service
        .run(cx, move |tx| {
            let (svc, cx) = (svc.clone(), cx2.clone());
            Box::pin(async move {
                let (row, members) = served(tx, id).await?;
                let now = cx.now();
                let todo = compute(&svc, tx, &cx, &members).await?.purge;
                // `compute` read the work without locks (the legal-hold set stays as read then),
                // so each thread is checked again once its row is locked: an owner
                // who reopened it meanwhile keeps the running thread.
                let mut purged = 0_u64;
                for thread in &todo {
                    // The thread row first, as the sweeps do; the sandbox follows.
                    let locked =
                        threads_repo::read(tx, cx.principal(), Which::Id(*thread), true).await?;
                    let desired: Option<String> = sqlx::query_scalar(
                        "SELECT desired_state FROM threads.sandbox WHERE thread_id = $1
                         FOR UPDATE",
                    )
                    .bind(*thread)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let Some(desired) = desired else { continue };
                    let status: String =
                        sqlx::query_scalar("SELECT status FROM threads.thread WHERE id = $1")
                            .bind(*thread)
                            .fetch_one(&mut **tx)
                            .await?;
                    let still_ended =
                        matches!(status.as_str(), "done" | "failed") || desired == "finished";
                    if !still_ended || desired == "purged" {
                        continue;
                    }
                    svc.set_desired(tx, &locked, SandboxDesiredState::Purged, now, false)
                        .await?;
                    purged += 1;
                }
                audit::record(
                    tx,
                    AuditDraft::new(
                        AuditCategory::Security,
                        "threads.runner_server_purged",
                        AuditOutcome::Success,
                    )
                    .subject(subject_ref(&row.name)?, subject_id(&row.name))
                    .details(details(&row, &json!({"count": purged}))),
                )
                .await?;
                Ok::<_, Failure>(compute(&svc, tx, &cx, &members).await?.check)
            })
        })
        .await
}

// ---------------------------------------------------------------------------------------------
// Destroy

/// What the transaction of a destroy decided.
enum Done {
    /// The row was already past this request.
    Already,
    /// The row moved; the accounts of the profiles it retired are signed out after the commit.
    Moved {
        retired: Vec<(String, Vec<String>)>,
        ended: Vec<Uuid>,
    },
}

/// `POST /admin/runner-servers/{id}:destroy`.
pub(crate) async fn destroy(
    service: &Service,
    cx: &Ctx,
    id: Uuid,
    input: DestroyRunnerServer,
) -> Result<RunnerServer, ThreadsError> {
    service.pairing_admin(cx)?;
    let by = UserId::from_uuid(cx.principal().user_id.as_uuid());
    let first = service
        .run(cx, move |tx| {
            Box::pin(async move { repo::get(tx, id, false).await })
        })
        .await?
        .ok_or(ThreadsError::NotFound)?;
    let provider = first.provider().ok_or(ThreadsError::Unavailable)?;
    let state = first.state().ok_or(ThreadsError::Unavailable)?;
    match (state, input.mode) {
        (ServerState::Destroyed | ServerState::Released, _)
        | (ServerState::Destroying, DestroyMode::Provider) => {
            return view(service, cx, first).await;
        }
        // The job settles a create whose answer was lost before anything is deleted.
        (ServerState::Requested, _) if provider == ServerProvider::DigitalOcean => {
            return Err(ThreadsError::ServerState);
        }
        _ => {}
    }
    if provider == ServerProvider::Aws && input.mode == DestroyMode::Provider {
        return Err(invalid(
            "/mode",
            "A server at AWS is deleted in AWS: choose that you will delete it yourself.",
        ));
    }
    // A server the provider never made (no reference) has nothing to delete there.
    let at_provider = input.mode == DestroyMode::Provider
        && provider == ServerProvider::DigitalOcean
        && first.provider_ref.is_some();
    // Step 0: the connection may be used by this caller, before anything is written (M1).
    if at_provider {
        let conn = first
            .connection_id
            .ok_or(ThreadsError::CloudConnectionMissing)?;
        digitalocean::may_use(&*service.deps.cloud_servers, &CallCtx::Person(by), conn)
            .await
            .map_err(digitalocean::to_threads)?;
    }
    let to = if at_provider {
        "destroying"
    } else {
        "released"
    };

    let (svc, cx2) = (service.clone(), cx.clone());
    let done = service
        .run(cx, move |tx| {
            let (svc, cx) = (svc.clone(), cx2.clone());
            Box::pin(async move { destroy_in(&svc, tx, &cx, id, to).await })
        })
        .await?;
    let Done::Moved { retired, ended } = done else {
        let row = reload(service, cx, id).await?;
        return view(service, cx, row).await;
    };
    // After the commit: sign the retired profiles' accounts out and revoke the ended pairings'.
    for (name, accounts) in &retired {
        if !accounts.is_empty() {
            service.sign_out_accounts(cx, name, accounts).await;
        }
    }
    pairing_confirm::revoke_after_commit(&service.deps, &ended).await;

    let row = reload(service, cx, id).await?;
    if to == "destroying" {
        delete_at_provider(service, cx, &row, &CallCtx::Person(by)).await?;
    }
    let row = reload(service, cx, id).await?;
    view(service, cx, row).await
}

async fn reload(service: &Service, cx: &Ctx, id: Uuid) -> Result<ServerRow, ThreadsError> {
    service
        .run(cx, move |tx| {
            Box::pin(async move { repo::get(tx, id, false).await })
        })
        .await?
        .ok_or(ThreadsError::NotFound)
}

async fn view(service: &Service, cx: &Ctx, row: ServerRow) -> Result<RunnerServer, ThreadsError> {
    service
        .server_views(cx, vec![row])
        .await?
        .pop()
        .ok_or(ThreadsError::NotFound)
}

/// The destroy transaction (plan D7 step 1), in this lock order: quota, server row,
/// token row, then each served profile in name order with `retire`'s own locks.
async fn destroy_in(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    id: Uuid,
    to: &'static str,
) -> Result<Done, Failure> {
    let now = cx.now();
    let by = cx.principal().user_id.as_uuid();
    repo::lock_quota(tx).await?;
    let row = repo::get(tx, id, true)
        .await?
        .ok_or(ThreadsError::NotFound)?;
    let state = row.state().ok_or(ThreadsError::Unavailable)?;
    match (state, to) {
        (ServerState::Destroyed | ServerState::Released, _)
        | (ServerState::Destroying, "destroying") => return Ok(Done::Already),
        _ => {}
    }
    if let Some(token) = row.token_id {
        repo::lock_token(tx, token).await?;
    }
    // The members are read under the locks, so a claim or a pairing that committed first is
    // included, and one that comes later is refused.
    let members = repo::members_of(tx, &[id])
        .await?
        .remove(&id)
        .unwrap_or_default();
    // A machine reserved as Wrapt's home is not destroyed (OV4g2 D8): the pairing rows are locked
    // after the server's and token's, in the order the reservation itself takes.
    super::super::link::home::guard_profiles(tx, &members).await?;
    // A row already being destroyed has had its profiles retired in the earlier transaction.
    if state != ServerState::Destroying {
        let computed = compute(service, tx, cx, &members).await?;
        if !computed.check.allowed {
            return Err(ThreadsError::ServerInUse(Box::new(computed.check)).into());
        }
    }
    let mut retired = Vec::new();
    let mut ended = Vec::new();
    for name in &members {
        let Some(profile) = profiles::get(tx, name, false).await? else {
            continue;
        };
        if profile.retired_at.is_some() {
            continue;
        }
        let out = profiles::retire(tx, name, now).await?;
        if !out.changed {
            continue;
        }
        ended.extend(pairing_confirm::end_for_unpaired(tx, name, now, by).await?);
        let version = version_of(&out.row)?;
        service
            .record_runner(
                tx,
                name,
                Some(version),
                json!({"runner": name, "server": id.to_string(),
                       "accounts_to_sign_out": out.to_sign_out, "accounts_kept": out.kept}),
                &changed("server_destroyed", Some(name), Some(version), by),
            )
            .await?;
        if out.row.signout_pending() {
            retired.push((name.clone(), out.row.retired_accounts.clone()));
        }
    }
    if let Some(token) = row.token_id {
        repo::spend_token(tx, token, now).await?;
    }
    if !repo::request_destroy(tx, id, &[state.as_str()], to, by, now).await? {
        return Ok(Done::Already);
    }
    let moved = repo::get(tx, id, false)
        .await?
        .ok_or_else(|| unavailable("server row"))?;
    let extra =
        json!({"profiles": members, "mode": if to == "released" { "manual" } else { "provider" }});
    if to == "released" {
        record(
            service,
            tx,
            &moved,
            Some(("threads.runner_server_released", AuditOutcome::Success)),
            details(&moved, &extra),
            "server_destroyed",
        )
        .await?;
    } else {
        record(
            service,
            tx,
            &moved,
            Some((
                "threads.runner_server_destroy_requested",
                AuditOutcome::Success,
            )),
            details(&moved, &extra),
            "server_destroying",
        )
        .await?;
    }
    Ok(Done::Moved { retired, ended })
}

/// Deletes a `destroying` server at the provider with `who` and the connection recorded on the
/// row, and marks it `destroyed`. A failure leaves the row `destroying` with what an admin can do
/// about it; the reconcile job tries again. Returns whether the row is `destroyed` now.
pub(crate) async fn delete_at_provider(
    service: &Service,
    cx: &Ctx,
    row: &ServerRow,
    who: &CallCtx,
) -> Result<bool, ThreadsError> {
    let (Some(conn), Some(provider_ref)) = (row.connection_id, row.provider_ref.clone()) else {
        return Ok(false);
    };
    let (id, now) = (row.id, cx.now());
    // The droplet, then (for a server created from a laptop) its firewall: both must succeed.
    match super::laptop::delete_both(&*service.deps.cloud_servers, who, conn, &provider_ref, row)
        .await
    {
        Ok(()) => {
            let svc = service.clone();
            service
                .run(cx, move |tx| {
                    let svc = svc.clone();
                    Box::pin(async move {
                        if !repo::finish_destroy(tx, id, now).await? {
                            return Ok::<_, Failure>(false);
                        }
                        let done = repo::get(tx, id, false)
                            .await?
                            .ok_or_else(|| unavailable("server row"))?;
                        record(
                            &svc,
                            tx,
                            &done,
                            Some(("threads.runner_server_destroyed", AuditOutcome::Success)),
                            details(&done, &json!({})),
                            "server_destroyed",
                        )
                        .await?;
                        Ok(true)
                    })
                })
                .await
        }
        Err(error) => {
            let text = match &error {
                CloudError::NeedsReauth | CloudError::ConnectionMissing | CloudError::NotYours => {
                    RECONNECT.to_owned()
                }
                CloudError::Refused { message } => message.clone(),
                _ => RETRYING.to_owned(),
            };
            tracing::warn!(server = %id, %error, "deleting a cloud server failed; it stays destroying");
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
    }
}

// ---------------------------------------------------------------------------------------------
// Unpairing a served profile

/// A retired profile receives no commands and its reports are refused, so work left on it could
/// never be purged and its server could never be destroyed. Unpairing a member of a live server is
/// therefore refused while any of its sandboxes holds a backend resource (`server_in_use`, with
/// the server's check). Profiles that are no server's member are unaffected. Takes the destroy
/// path's locks, in its order, before the profile's own.
///
/// # Errors
/// `ServerInUse`.
pub(crate) async fn unpair_guard(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    profile: &str,
) -> Result<(), Failure> {
    if repo::live_servers_of(tx, profile).await?.is_empty() {
        return Ok(());
    }
    repo::lock_quota(tx).await?;
    for id in repo::live_servers_of(tx, profile).await? {
        // Locked and read again: a destroy that committed meanwhile has retired the profile.
        let Some(server) = repo::get(tx, id, true).await? else {
            continue;
        };
        if !matches!(
            server.state.as_str(),
            "requested" | "creating" | "running" | "gone"
        ) || holding(tx, &[profile.to_owned()]).await?.is_empty()
        {
            continue;
        }
        let members = repo::members_of(tx, &[id])
            .await?
            .remove(&id)
            .unwrap_or_default();
        let computed = compute(service, tx, cx, &members).await?;
        return Err(ThreadsError::ServerInUse(Box::new(computed.check)).into());
    }
    Ok(())
}
