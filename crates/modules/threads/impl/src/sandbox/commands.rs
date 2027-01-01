//! `GET /sandbox/commands`: the desired-state long poll (plan D4).

use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use sqlx::PgPool;
use sqlx::Row;
use sqlx::postgres::{PgListener, PgNotification};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;
use wrapt_db::{RetryPolicy, retry_tx};
use wrapt_threads_api::internal::{
    CommandsQuery, CommandsResponse, InternalErrorCode, MachineInfo, RepoSpec, SandboxCommand,
};
use wrapt_threads_api::{
    ImageChannel, SandboxDesiredState, SandboxSize, SandboxState, ThreadsError,
};

use super::binding::build_binding;
use super::{InternalError, system};
use crate::runner::lease::{self, Acquired, Owner};
use crate::runner::schema::{DEFAULT_PROFILE, valid_name};
use crate::service::{Failure, unavailable};
use crate::{SCHEMA, ThreadsDeps};

/// The channel `Service::set_desired` notifies, with the sandbox id as payload.
pub(crate) const CHANNEL: &str = "threads_commands";
/// How often a waiting poll looks again even without a notification (a notification can be
/// lost).
const RECHECK: Duration = Duration::from_secs(2);
const LIMIT: i64 = 200;

/// The sandboxes whose desired state differs from their state, and a cursor over them.
///
/// A sandbox whose desired state is `running` is held back while its agent grant is being issued
/// (`grant_state = issuing`): the agent token (`credentials`) needs the grant before the agent can start.
///
/// Without `wait` the answer is immediate. With `wait` and nothing new (no sandbox differs, or the
/// set is the one `after` names) the call holds until a desired state changes
/// (`NOTIFY threads_commands`), re-checking every two seconds, and answers `None` (HTTP `204`)
/// when the wait ends.
///
/// # Errors
/// [`InternalError`] with `Unavailable` when the store cannot be read.
pub async fn commands(
    deps: &ThreadsDeps,
    query: &CommandsQuery,
) -> Result<Option<CommandsResponse>, InternalError> {
    commands_as(deps, query, "legacy").await
}

/// [`commands`] for the service account `account` (the name the route resolved).
///
/// The poll serves the profiles `query.runner` names (the profile `default` when none), as the
/// owner `query.owner` names (fenced), or as `legacy:<account>` (not fenced). It renews the
/// lease of each profile in one transaction: `409 runner_owned` when another live owner holds
/// one. A poll that acquires or changes a lease is answered at once with the epochs, even when
/// nothing differs.
///
/// # Errors
/// `RunnerOwned`, `InvalidRequest` for a bad profile name, `Unavailable`.
pub async fn commands_as(
    deps: &ThreadsDeps,
    query: &CommandsQuery,
    account: &str,
) -> Result<Option<CommandsResponse>, InternalError> {
    commands_for(deps, query, account, true).await
}

/// [`commands_as`] with the claim decision: `may_claim` is false for a **paired** runner's
/// account, which serves only the profiles it is bound to (`403 runner_not_bound`, naming the
/// first profile it may not serve, otherwise; OV4b, plan D6).
///
/// # Errors
/// As [`commands_as`], and `RunnerNotBound`.
pub async fn commands_for(
    deps: &ThreadsDeps,
    query: &CommandsQuery,
    account: &str,
    may_claim: bool,
) -> Result<Option<CommandsResponse>, InternalError> {
    let mut profiles = query.runners();
    if profiles.is_empty() {
        profiles.push(DEFAULT_PROFILE.to_owned());
    }
    if let Some(bad) = profiles.iter().find(|p| !valid_name(p)) {
        return Err(InternalError::new(
            wrapt_threads_api::internal::InternalErrorCode::InvalidRequest,
            format!("{bad:?} is not a runner profile name"),
        ));
    }
    let owner = Owner::of(query.owner.as_deref(), account);
    let acquired = match renew_leases(deps, &profiles, &owner, account, may_claim).await {
        Err(error) if error.code == InternalErrorCode::RunnerOwned => {
            note_waiting(deps, &profiles, &owner, account).await;
            return Err(error);
        }
        answer => answer?,
    };
    // A retired (unpaired) profile is not fed: it is listed in the answer instead.
    profiles.retain(|p| !acquired.retired.contains(p));
    let wait = Duration::from_secs(query.wait_seconds());
    let deadline = Instant::now() + wait;
    let mut announced = true;
    let mut listener = if wait.is_zero() {
        None
    } else {
        listen(deps).await
    };
    loop {
        let (commands, cursor, settled) = pending(deps, &profiles).await?;
        // Threads settled failed left the listing: look again at once for what they hid.
        if settled {
            continue;
        }
        let first = std::mem::take(&mut announced);
        if (!commands.is_empty() && query.after.as_deref() != Some(cursor.as_str()))
            || (first && acquired.changed && owner.fenced)
            || (first && !acquired.retired.is_empty())
        {
            return Ok(Some(CommandsResponse {
                commands,
                cursor,
                epochs: acquired.epochs.clone(),
                retired: acquired.retired.clone(),
            }));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        let nap = left.min(RECHECK);
        match listener.as_mut() {
            Some(l) => match tokio::time::timeout(nap, l.recv()).await {
                Ok(Ok(_)) | Err(_) => {}
                Ok(Err(_)) => {
                    // The connection dropped: fall back to polling, then listen again.
                    listener = listen(deps).await;
                    tokio::time::sleep(Duration::from_millis(200).min(nap)).await;
                }
            },
            None => {
                tokio::time::sleep(nap.min(Duration::from_millis(500))).await;
                listener = listen(deps).await;
            }
        }
    }
}

/// Renews the leases of `profiles` for `owner` in one transaction.
async fn renew_leases(
    deps: &ThreadsDeps,
    profiles: &[String],
    owner: &Owner,
    account: &str,
    may_claim: bool,
) -> Result<Acquired, InternalError> {
    let cx = system(deps);
    let (profiles, owner, account) = (profiles.to_vec(), owner.clone(), account.to_owned());
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (profiles, owner, account, cx) =
            (profiles.clone(), owner.clone(), account.clone(), cx.clone());
        Box::pin(
            async move { lease::renew(tx, &profiles, &owner, &account, may_claim, cx.now()).await },
        )
    })
    .await
    .map_err(|e| InternalError::from(wrapt_threads_api::ThreadsError::from(e)))
}

/// Notes that `owner` waits for the leases it was refused. The screens read it; a failure changes
/// nothing else, so it is only logged.
pub(crate) async fn note_waiting(
    deps: &ThreadsDeps,
    profiles: &[String],
    owner: &Owner,
    account: &str,
) {
    let cx = system(deps);
    let noted = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (profiles, owner) = (profiles.to_vec(), owner.clone());
        let (account, now) = (account.to_owned(), cx.now());
        Box::pin(async move { lease::note_waiting(tx, &profiles, &owner, &account, now).await })
    })
    .await;
    if let Err(error) = noted {
        let error = wrapt_threads_api::ThreadsError::from(error);
        tracing::warn!(%error, "a runner that waits for its lease could not be noted");
    }
}

/// How many command waits of this process may hold a `LISTEN` connection at once (ADR-0003: the
/// listener pool is sized for five long-lived listeners plus these). A wait without a permit
/// polls on its timer instead.
pub(crate) const WAIT_LISTENER_PERMITS: usize = 3;

static WAIT_PERMITS: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(WAIT_LISTENER_PERMITS)));

/// A `LISTEN` connection of a command wait, with the permit that bounds how many exist. The
/// permit goes back when this is dropped.
pub(crate) struct WaitListener {
    listener: PgListener,
    _permit: OwnedSemaphorePermit,
}

impl WaitListener {
    pub(crate) async fn recv(&mut self) -> Result<PgNotification, sqlx::Error> {
        self.listener.recv().await
    }
}

/// Listens on `channel` from the listener pool, or `None` (the caller polls) when all permits are
/// taken or the connection fails.
pub(crate) async fn wait_listener(deps: &ThreadsDeps, channel: &str) -> Option<WaitListener> {
    listen_with(deps.db.listener_pool(), channel, &WAIT_PERMITS).await
}

async fn listen_with(
    pool: &PgPool,
    channel: &str,
    permits: &Arc<Semaphore>,
) -> Option<WaitListener> {
    let permit = Arc::clone(permits).try_acquire_owned().ok()?;
    let mut listener = PgListener::connect_with(pool).await.ok()?;
    listener.listen(channel).await.ok()?;
    Some(WaitListener {
        listener,
        _permit: permit,
    })
}

async fn listen(deps: &ThreadsDeps) -> Option<WaitListener> {
    wait_listener(deps, CHANNEL).await
}

/// The commands now, and the cursor: a digest of the sandboxes, generations and states in them.
async fn pending(
    deps: &ThreadsDeps,
    profiles: &[String],
) -> Result<(Vec<SandboxCommand>, String, bool), InternalError> {
    let cx = system(deps);
    let deps = deps.clone();
    let profiles = profiles.to_vec();
    retry_tx(
        &deps.db.clone(),
        SCHEMA,
        &cx,
        &RetryPolicy::default(),
        move |tx| {
            let deps = deps.clone();
            let profiles = profiles.clone();
            Box::pin(async move {
                let rows = sqlx::query(
                    "SELECT t.id AS thread_id, t.number, t.size, t.image_channel,
                        s.id, s.generation, s.desired_state, s.state, s.last_transition,
                        s.machine, s.workspace_ref, s.snapshot_ref, s.runner,
                        (SELECT p.kind FROM threads.runner_profile p
                         WHERE p.name = s.runner) AS runner_kind
                 FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id
                 WHERE t.deleted_at IS NULL AND s.runner = ANY($2)
                   AND NOT EXISTS (SELECT 1 FROM threads.runner_profile r
                                   WHERE r.name = s.runner AND r.retired_at IS NOT NULL) AND (
                     (s.desired_state = 'running' AND s.grant_state <> 'issuing'
                      AND (s.state <> 'ready' OR s.state_generation IS DISTINCT FROM s.generation))
                  OR (s.desired_state = 'suspended'
                      AND s.state NOT IN ('suspended_hot', 'suspended_cold', 'terminated'))
                  OR (s.desired_state = 'cold' AND s.state NOT IN ('suspended_cold', 'terminated'))
                  OR (s.desired_state = 'finished' AND s.state <> 'terminated')
                  OR (s.desired_state = 'purged' AND (s.state <> 'terminated'
                      OR s.workspace_ref IS NOT NULL OR s.snapshot_ref IS NOT NULL)))
                 ORDER BY s.desired_changed_at, s.id LIMIT $1",
                )
                .bind(LIMIT)
                .bind(&profiles)
                .fetch_all(&mut **tx)
                .await?;
                let ids: Vec<Uuid> = rows
                    .iter()
                    .map(|r| r.try_get("thread_id"))
                    .collect::<Result<_, _>>()?;
                let repos = sqlx::query(
                    "SELECT thread_id, repo, branch, base_branch, created_branch, start_from
                 FROM threads.thread_repo WHERE thread_id = ANY($1) ORDER BY repo",
                )
                .bind(&ids)
                .fetch_all(&mut **tx)
                .await?;
                let mut out = Vec::with_capacity(rows.len());
                let mut members: Option<u32> = None;
                let mut settled = false;
                let mut digest = String::new();
                for r in &rows {
                    let thread: Uuid = r.try_get("thread_id")?;
                    let number: i64 = r.try_get("number")?;
                    let desired: String = r.try_get("desired_state")?;
                    let state: String = r.try_get("state")?;
                    let generation: i64 = r.try_get("generation")?;
                    let sandbox: String = r.try_get("id")?;
                    let size: String = r.try_get("size")?;
                    let channel: String = r.try_get("image_channel")?;
                    let last: Option<String> = r.try_get("last_transition")?;
                    let machine: Option<serde_json::Value> = r.try_get("machine")?;
                    let desired = SandboxDesiredState::parse(&desired)
                        .ok_or_else(|| unavailable("desired"))?;
                    let mut my_repos = Vec::new();
                    for repo in repos
                        .iter()
                        .filter(|x| x.try_get::<Uuid, _>("thread_id").ok() == Some(thread))
                    {
                        my_repos.push(RepoSpec {
                            repo: repo.try_get("repo")?,
                            branch: repo.try_get("branch")?,
                            base_branch: repo.try_get("base_branch")?,
                            created_branch: repo.try_get("created_branch")?,
                            start_from: repo.try_get("start_from")?,
                        });
                    }
                    let binding = if desired == SandboxDesiredState::Running {
                        match build_binding(tx, &deps, thread).await {
                            Ok(b) => Some(b),
                            // One thread whose plugin content cannot be delivered must not hide
                            // every other command, nor be tried again and again: it is settled
                            // failed with an actionable detail and leaves the listing.
                            Err(Failure::Error(
                                e @ (ThreadsError::HarnessContentGone
                                | ThreadsError::HarnessContentTooLarge(_)),
                            )) => {
                                let detail = if matches!(e, ThreadsError::HarnessContentGone) {
                                    "harness content was purged; re-create the thread or \
                                     reinstall the plugin"
                                        .to_owned()
                                } else {
                                    e.to_string()
                                };
                                tracing::warn!(
                                    sandbox,
                                    "plugin content cannot be delivered; the thread fails"
                                );
                                super::state::settle_unstartable(&deps, tx, thread, &detail)
                                    .await?;
                                settled = true;
                                continue;
                            }
                            Err(e) => return Err(e),
                        }
                    } else {
                        None
                    };
                    digest.push_str(&format!("{sandbox}:{generation}:{state}\n"));
                    out.push(SandboxCommand {
                        thread: format!("TH-{number}"),
                        sandbox,
                        generation: u64::try_from(generation).map_err(unavailable)?,
                        desired,
                        state: SandboxState::parse(&state).ok_or_else(|| unavailable("state"))?,
                        attempt: attempt_of(last.as_deref()),
                        size: SandboxSize::parse(&size).ok_or_else(|| unavailable("size"))?,
                        image_channel: ImageChannel::parse(&channel)
                            .ok_or_else(|| unavailable("image channel"))?,
                        workspace_ref: r.try_get("workspace_ref")?,
                        snapshot_ref: r.try_get("snapshot_ref")?,
                        machine: machine
                            .and_then(|m| serde_json::from_value::<MachineInfo>(m).ok()),
                        repos: my_repos,
                        binding,
                        runner: Some(r.try_get("runner")?),
                        instance_members: if r
                            .try_get::<Option<String>, _>("runner_kind")?
                            .as_deref()
                            == Some("host")
                        {
                            Some(members_of(&deps, &mut members).await?)
                        } else {
                            None
                        },
                    });
                }
                let cursor = if out.is_empty() {
                    "0".to_owned()
                } else {
                    let d = ring::digest::digest(&ring::digest::SHA256, digest.as_bytes());
                    d.as_ref()
                        .iter()
                        .take(12)
                        .map(|b| format!("{b:02x}"))
                        .collect()
                };
                Ok::<_, Failure>((out, cursor, settled))
            })
        },
    )
    .await
    .map_err(|e| InternalError::from(wrapt_threads_api::ThreadsError::from(e)))
}

/// `GET /sandbox/{id}`: one sandbox as a command, whether or not it differs from its desired
/// state, without the binding. The reconciler re-adopts or reaps machines after a restart.
///
/// # Errors
/// `NotFound` for an unknown sandbox (or a deleted thread), `Unavailable`.
pub async fn sandbox_command(
    deps: &ThreadsDeps,
    sandbox: &str,
) -> Result<SandboxCommand, InternalError> {
    let cx = system(deps);
    let sandbox = sandbox.to_owned();
    let deps = deps.clone();
    retry_tx(
        &deps.db.clone(),
        SCHEMA,
        &cx,
        &RetryPolicy::default(),
        move |tx| {
            let sandbox = sandbox.clone();
            let deps = deps.clone();
            Box::pin(async move {
                let r = sqlx::query(
                    "SELECT t.id AS thread_id, t.number, t.size, t.image_channel,
                        s.id, s.generation, s.desired_state, s.state, s.last_transition,
                        s.machine, s.workspace_ref, s.snapshot_ref, s.runner,
                        (SELECT p.kind FROM threads.runner_profile p
                         WHERE p.name = s.runner) AS runner_kind
                 FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id
                 WHERE s.id = $1 AND t.deleted_at IS NULL",
                )
                .bind(&sandbox)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(wrapt_threads_api::ThreadsError::NotFound)?;
                let thread: Uuid = r.try_get("thread_id")?;
                let repos = sqlx::query(
                    "SELECT repo, branch, base_branch, created_branch, start_from
                 FROM threads.thread_repo WHERE thread_id = $1 ORDER BY repo",
                )
                .bind(thread)
                .fetch_all(&mut **tx)
                .await?
                .iter()
                .map(|repo| {
                    Ok(RepoSpec {
                        repo: repo.try_get("repo")?,
                        branch: repo.try_get("branch")?,
                        base_branch: repo.try_get("base_branch")?,
                        created_branch: repo.try_get("created_branch")?,
                        start_from: repo.try_get("start_from")?,
                    })
                })
                .collect::<Result<Vec<_>, sqlx::Error>>()?;
                let number: i64 = r.try_get("number")?;
                let desired: String = r.try_get("desired_state")?;
                let state: String = r.try_get("state")?;
                let generation: i64 = r.try_get("generation")?;
                let size: String = r.try_get("size")?;
                let channel: String = r.try_get("image_channel")?;
                let last: Option<String> = r.try_get("last_transition")?;
                let machine: Option<serde_json::Value> = r.try_get("machine")?;
                Ok::<_, Failure>(SandboxCommand {
                    thread: format!("TH-{number}"),
                    sandbox: r.try_get("id")?,
                    generation: u64::try_from(generation).map_err(unavailable)?,
                    desired: SandboxDesiredState::parse(&desired)
                        .ok_or_else(|| unavailable("desired"))?,
                    state: SandboxState::parse(&state).ok_or_else(|| unavailable("state"))?,
                    attempt: attempt_of(last.as_deref()),
                    size: SandboxSize::parse(&size).ok_or_else(|| unavailable("size"))?,
                    image_channel: ImageChannel::parse(&channel)
                        .ok_or_else(|| unavailable("image channel"))?,
                    workspace_ref: r.try_get("workspace_ref")?,
                    snapshot_ref: r.try_get("snapshot_ref")?,
                    machine: machine.and_then(|m| serde_json::from_value::<MachineInfo>(m).ok()),
                    repos,
                    binding: None,
                    runner: Some(r.try_get("runner")?),
                    instance_members: if r.try_get::<Option<String>, _>("runner_kind")?.as_deref()
                        == Some("host")
                    {
                        Some(members_of(&deps, &mut None).await?)
                    } else {
                        None
                    },
                })
            })
        },
    )
    .await
    .map_err(|e| InternalError::from(wrapt_threads_api::ThreadsError::from(e)))
}

/// The member count a `host` runner's command carries (OS4d prohibition 1): read once per feed
/// and only when a command needs it, so no other runner pays for it. Saturates at `u32::MAX`.
async fn members_of(deps: &ThreadsDeps, cache: &mut Option<u32>) -> Result<u32, Failure> {
    if let Some(n) = *cache {
        return Ok(n);
    }
    let n = crate::runner::human_members(deps).await?;
    let n = u32::try_from(n).unwrap_or(u32::MAX);
    *cache = Some(n);
    Ok(n)
}

/// The attempt of the last reported transition (`attach#2` -> 2).
fn attempt_of(last: Option<&str>) -> u64 {
    last.and_then(|l| l.rsplit_once('#'))
        .and_then(|(_, n)| n.parse().ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::time::Duration;

    use wrapt_db::Db;
    use wrapt_testkit::TestDb;

    use super::*;

    /// More concurrent waits than permits: only the permitted ones hold a listener connection
    /// (never more than the pool size), the rest get `None` and poll on their timer, and the
    /// permits come back when the listeners drop.
    #[tokio::test]
    async fn waits_beyond_the_permits_fall_back_without_a_listener() {
        let test = TestDb::empty().await.unwrap();
        let size = u32::try_from(WAIT_LISTENER_PERMITS).unwrap();
        let pool = Db::pool_options(size, Duration::from_millis(500))
            .connect_with(test.connect_options())
            .await
            .unwrap();
        let permits = Arc::new(Semaphore::new(WAIT_LISTENER_PERMITS));
        let mut tasks = Vec::new();
        for _ in 0..10 {
            let (pool, permits) = (pool.clone(), Arc::clone(&permits));
            tasks.push(tokio::spawn(async move {
                listen_with(&pool, "t6_commands", &permits).await
            }));
        }
        let mut held = Vec::new();
        let mut fallbacks = 0;
        for task in tasks {
            match task.await.unwrap() {
                Some(listener) => held.push(listener),
                None => fallbacks += 1,
            }
        }
        assert_eq!(held.len(), WAIT_LISTENER_PERMITS);
        assert_eq!(fallbacks, 10 - WAIT_LISTENER_PERMITS);
        assert!(pool.size() <= size, "{} > {size}", pool.size());
        drop(held);
        let again = listen_with(&pool, "t6_commands", &permits).await;
        assert!(again.is_some(), "the permits returned");
    }
}
