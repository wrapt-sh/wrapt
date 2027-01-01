//! Reader DTOs: what a thread looks like to the person asking. Everything here runs in the
//! caller's transaction, after the visibility check, so a viewer sees only what they may.

use std::collections::{BTreeMap, HashMap};

use sqlx::Row;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind};
use wrapt_core::refs::{Prefix, Ref};
use wrapt_db::Tx;
use wrapt_graph::{LinkDirection, LinksQuery, Resolution, ResolveState};
use wrapt_threads_api::internal::{MachineInfo, step_keys};
use wrapt_threads_api::{
    ContextRefView, CredentialMissing, EntityChip, FailureInfo, HandoverId, HandoverPhase,
    HandoverView, MachineView, MemberRole, MemberView, ModelUsage, PrChecks, PrLinkView, PrState,
    PrStatus, RepoView, SUBAGENTS_IN_SUMMARY, SandboxDesiredState, SandboxState, StepState,
    StepView, SubagentStatus, SubagentView, Thread, ThreadId, ThreadSummary, ThreadsError,
    UsageView,
};

use crate::ThreadsDeps;
use crate::repo::ThreadRow;
use crate::service::unavailable;

fn step_label(key: &str, agent: wrapt_threads_api::ThreadAgent) -> String {
    match key {
        step_keys::RESERVE_CAPACITY => "Reserving capacity".into(),
        step_keys::START_VM => "Starting VM".into(),
        step_keys::ATTACH_WORKSPACE => "Attaching workspace".into(),
        step_keys::FETCH_REPOS => "Fetching repos".into(),
        step_keys::RUN_REPO_SETUP => "Running repo setup".into(),
        step_keys::START_AGENT => match agent {
            wrapt_threads_api::ThreadAgent::Claude => "Starting Claude Code".into(),
            wrapt_threads_api::ThreadAgent::Codex => "Starting Codex".into(),
            wrapt_threads_api::ThreadAgent::Opencode => "Starting OpenCode".into(),
        },
        step_keys::CONNECT_COMPANY_DATA => "Connecting company data".into(),
        other => other.to_owned(),
    }
}

/// A chip for a resolved reference; the title only for entities the viewer can read.
pub(crate) fn chip(reference: &str, resolution: &Resolution) -> EntityChip {
    let state = match resolution.state {
        ResolveState::Active => "active",
        ResolveState::Archived => "archived",
        ResolveState::Merged => "merged",
        ResolveState::Deleted => "deleted",
        ResolveState::Restricted => "restricted",
        ResolveState::Unavailable => "unavailable",
    };
    let readable = matches!(
        resolution.state,
        ResolveState::Active | ResolveState::Archived | ResolveState::Merged
    );
    EntityChip {
        reference: resolution
            .canonical_ref
            .as_ref()
            .map_or_else(|| reference.to_owned(), ToString::to_string),
        title: readable.then(|| resolution.title.clone()).flatten(),
        chip_state: readable.then(|| resolution.chip_state.clone()).flatten(),
        state: state.to_owned(),
    }
}

/// The thread owner's current principal: the reach an agent has inside the thread (the agent
/// acts for the owner within its grant). `None` when the owner is gone or inactive, which reads
/// as "can see nothing".
pub(crate) async fn owner_principal(
    deps: &ThreadsDeps,
    owner: Uuid,
) -> Result<Option<Principal>, ThreadsError> {
    deps.identity
        .principal_for(UserId::from_uuid(owner), PrincipalKind::Session)
        .await
        .map_err(unavailable)
}

/// The task the thread works on, through its `works_on` link, as the viewer sees it.
pub(crate) async fn task_chip(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    viewer: &Principal,
    thread_id: Uuid,
) -> Result<Option<EntityChip>, ThreadsError> {
    let page = deps
        .graph
        .links(
            tx,
            viewer,
            thread_id,
            &LinksQuery {
                direction: LinkDirection::Out,
                kind: Some("works_on".to_owned()),
                prefix: Some(Prefix::new("T")),
                limit: 1,
                ..LinksQuery::default()
            },
        )
        .await
        .map_err(unavailable)?;
    Ok(page.items.into_iter().next().map(|item| EntityChip {
        reference: item.other.canonical_ref.to_string(),
        title: Some(item.other.title),
        chip_state: item.other.chip_state,
        state: item.other.state.as_str().to_owned(),
    }))
}

/// The loop of a loop-run thread as a chip: the loop's name when the graph resolves the ref for
/// the viewer, else the ref itself.
async fn loop_run_chip(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    viewer: &Principal,
    reference: Option<&str>,
) -> Result<Option<EntityChip>, ThreadsError> {
    let Some(text) = reference else {
        return Ok(None);
    };
    let Ok(parsed) = text.parse::<Ref>() else {
        return Ok(Some(EntityChip {
            reference: text.to_owned(),
            title: None,
            chip_state: None,
            state: "unavailable".to_owned(),
        }));
    };
    let resolved = deps
        .graph
        .resolve(tx, viewer, std::slice::from_ref(&parsed))
        .await
        .map_err(unavailable)?;
    Ok(Some(match resolved.first() {
        Some(resolution) => chip(text, resolution),
        None => EntityChip {
            reference: text.to_owned(),
            title: None,
            chip_state: None,
            state: "unavailable".to_owned(),
        },
    }))
}

/// 1-based position among the queued threads: interactive before loop runs, then oldest first.
pub(crate) async fn queue_position(
    tx: &mut Tx,
    row: &ThreadRow,
) -> Result<Option<u32>, ThreadsError> {
    if row.status != wrapt_threads_api::ThreadStatus::Queued {
        return Ok(None);
    }
    let ahead: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM threads.thread q
         WHERE q.status = 'queued' AND q.deleted_at IS NULL AND q.id <> $1
           AND (CASE q.kind WHEN 'interactive' THEN 0 ELSE 1 END,
                q.queue_entered_at, q.id)
             < (CASE $2 WHEN 'interactive' THEN 0 ELSE 1 END, $3, $1)",
    )
    .bind(row.id)
    .bind(row.kind.as_str())
    .bind(row.queue_entered_at)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(Some(u32::try_from(ahead + 1).unwrap_or(u32::MAX)))
}

pub(crate) async fn summary(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    viewer: &Principal,
    row: &ThreadRow,
) -> Result<ThreadSummary, ThreadsError> {
    let queue_position = queue_position(tx, row).await?;
    let lease: Option<(String, Option<wrapt_core::Timestamp>)> = sqlx::query_as(
        "SELECT b.label, b.cooling_until FROM threads.pool_lease l
         JOIN threads.capacity_bucket b ON b.id = l.bucket_id
         WHERE l.thread_id = $1 AND l.state = 'active'",
    )
    .bind(row.id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let queue_estimate = match crate::pool::provider_for(row.agent, &row.model) {
        Some(provider) if queue_position.is_some() => {
            deps.leases.queue_estimate(tx, provider).await?
        }
        _ => None,
    };
    let task = task_chip(tx, deps, viewer, row.id).await?;
    let loop_run = loop_run_chip(tx, deps, viewer, row.loop_run_ref.as_deref()).await?;
    let project = crate::service::scope::project_refs(deps, &[row.project()])
        .await?
        .remove(&row.project());
    let subagents = subagents_of(tx, &[row.id])
        .await?
        .remove(&row.id)
        .unwrap_or_default();
    Ok(build_summary(
        viewer,
        row,
        queue_position,
        lease,
        queue_estimate,
        Links {
            task,
            loop_run,
            project,
            subagents,
        },
    ))
}

/// `(thread_id, tool_use_id, kind, title, status, started_at, finished_at, total)`.
type SubagentRecord = (
    Uuid,
    String,
    String,
    String,
    String,
    wrapt_core::Timestamp,
    Option<wrapt_core::Timestamp>,
    i64,
);

/// The subagents of each thread of `ids` (TC7), in one statement whatever the number of threads:
/// at most [`SUBAGENTS_IN_SUMMARY`] each, waiting first, then running, then the most recently
/// started, with the thread's total. A stored `running` reads `waiting` while an approval of that
/// subagent is pending and the thread is running or idle (an approval that timed out leaves it
/// idle, still waiting for the person), else `stopped` once the thread is not running.
async fn subagents_of(
    tx: &mut Tx,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, (Vec<SubagentView>, u32)>, ThreadsError> {
    let rows: Vec<SubagentRecord> = sqlx::query_as(
        "SELECT thread_id, tool_use_id, kind, title, status, started_at, finished_at, total
         FROM (
             SELECT e.*, count(*) OVER (PARTITION BY e.thread_id) AS total,
                    row_number() OVER (
                        PARTITION BY e.thread_id
                        ORDER BY CASE e.status WHEN 'waiting' THEN 0 WHEN 'running' THEN 1 ELSE 2 END,
                                 e.started_at DESC, e.tool_use_id) AS rn
             FROM (
                 SELECT s.thread_id, s.tool_use_id, s.kind, s.title, s.started_at, s.finished_at,
                        CASE
                            WHEN s.status <> 'running' THEN s.status
                            WHEN t.status IN ('running', 'idle')
                                 AND EXISTS (SELECT 1 FROM threads.approval a
                                             WHERE a.thread_id = s.thread_id
                                               AND a.status = 'pending'
                                               AND a.subagent = s.tool_use_id) THEN 'waiting'
                            WHEN t.status <> 'running' THEN 'stopped'
                            ELSE 'running'
                        END AS status
                 FROM threads.subagent s JOIN threads.thread t ON t.id = s.thread_id
                 WHERE s.thread_id = ANY($1)
             ) e
         ) x
         WHERE rn <= $2
         ORDER BY thread_id, rn",
    )
    .bind(ids)
    .bind(i64::try_from(SUBAGENTS_IN_SUMMARY).unwrap_or(20))
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut out: HashMap<Uuid, (Vec<SubagentView>, u32)> = HashMap::new();
    for (thread, id, kind, title, status, started_at, finished_at, total) in rows {
        let entry = out.entry(thread).or_default();
        entry.1 = u32::try_from(total).unwrap_or(u32::MAX);
        entry.0.push(SubagentView {
            id,
            kind,
            title,
            status: SubagentStatus::parse(&status).ok_or_else(|| unavailable("subagent status"))?,
            started_at,
            finished_at,
        });
    }
    Ok(out)
}

/// The summaries of a page of threads, in the order of `rows`, in a constant number of
/// statements: leases, queue positions, task links and loop chips are each read once for the
/// whole page, and the queue estimate once per agent kind that has a queued row. Each summary is
/// what [`summary`] returns for its row.
pub(crate) async fn summaries(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    viewer: &Principal,
    rows: &[ThreadRow],
) -> Result<Vec<ThreadSummary>, ThreadsError> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let queued: Vec<Uuid> = rows
        .iter()
        .filter(|r| r.status == wrapt_threads_api::ThreadStatus::Queued)
        .map(|r| r.id)
        .collect();

    // The position is the count of queued threads that sort before the row, as `queue_position`
    // counts them, for every queued row at once.
    let mut positions: HashMap<Uuid, i64> = HashMap::new();
    if !queued.is_empty() {
        let counted: Vec<(Uuid, i64)> = sqlx::query_as(
            "SELECT r.id, count(q.id) FROM threads.thread r
             LEFT JOIN threads.thread q
               ON q.status = 'queued' AND q.deleted_at IS NULL AND q.id <> r.id
              AND (CASE q.kind WHEN 'interactive' THEN 0 ELSE 1 END, q.queue_entered_at, q.id)
                < (CASE r.kind WHEN 'interactive' THEN 0 ELSE 1 END, r.queue_entered_at, r.id)
             WHERE r.id = ANY($1) GROUP BY r.id",
        )
        .bind(&queued)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        positions.extend(counted);
    }

    let leased: Vec<(Uuid, String, Option<wrapt_core::Timestamp>)> = sqlx::query_as(
        "SELECT l.thread_id, b.label, b.cooling_until FROM threads.pool_lease l
         JOIN threads.capacity_bucket b ON b.id = l.bucket_id
         WHERE l.thread_id = ANY($1) AND l.state = 'active'",
    )
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut leases: HashMap<Uuid, (String, Option<wrapt_core::Timestamp>)> = HashMap::new();
    for (thread, label, cooling) in leased {
        leases.entry(thread).or_insert((label, cooling));
    }

    let mut estimates: Vec<(
        wrapt_threads_api::BucketProvider,
        Option<wrapt_core::Timestamp>,
    )> = Vec::new();
    for row in rows.iter().filter(|r| positions.contains_key(&r.id)) {
        let Some(provider) = crate::pool::provider_for(row.agent, &row.model) else {
            continue;
        };
        if !estimates.iter().any(|(p, _)| *p == provider) {
            let estimate = deps.leases.queue_estimate(tx, provider).await?;
            estimates.push((provider, estimate));
        }
    }

    let mut tasks = deps
        .graph
        .links_for_many(
            tx,
            viewer,
            &ids,
            &LinksQuery {
                direction: LinkDirection::Out,
                kind: Some("works_on".to_owned()),
                prefix: Some(Prefix::new("T")),
                limit: 1,
                ..LinksQuery::default()
            },
        )
        .await
        .map_err(unavailable)?;

    // One resolve over the distinct parsable loop-run refs.
    let mut parsed: Vec<Ref> = Vec::new();
    let mut parsed_text: Vec<&str> = Vec::new();
    for text in rows.iter().filter_map(|r| r.loop_run_ref.as_deref()) {
        if !parsed_text.contains(&text)
            && let Ok(reference) = text.parse::<Ref>()
        {
            parsed_text.push(text);
            parsed.push(reference);
        }
    }
    let resolved = if parsed.is_empty() {
        Vec::new()
    } else {
        deps.graph
            .resolve(tx, viewer, &parsed)
            .await
            .map_err(unavailable)?
    };
    let mut subagents = subagents_of(tx, &ids).await?;
    let project_ids: Vec<Uuid> = rows.iter().map(ThreadRow::project).collect();
    let projects = crate::service::scope::project_refs(deps, &project_ids).await?;
    let loop_chip_of = |text: &str| -> EntityChip {
        let unavailable_chip = || EntityChip {
            reference: text.to_owned(),
            title: None,
            chip_state: None,
            state: "unavailable".to_owned(),
        };
        match parsed_text.iter().position(|t| *t == text) {
            Some(i) => resolved
                .get(i)
                .map_or_else(unavailable_chip, |resolution| chip(text, resolution)),
            None => unavailable_chip(),
        }
    };

    Ok(rows
        .iter()
        .map(|row| {
            let queue_position = positions
                .get(&row.id)
                .map(|ahead| u32::try_from(ahead + 1).unwrap_or(u32::MAX));
            let queue_estimate = queue_position.and_then(|_| {
                let provider = crate::pool::provider_for(row.agent, &row.model)?;
                estimates
                    .iter()
                    .find(|(p, _)| *p == provider)
                    .and_then(|(_, estimate)| *estimate)
            });
            let task = tasks
                .remove(&row.id)
                .and_then(|items| items.into_iter().next())
                .map(|item| EntityChip {
                    reference: item.other.canonical_ref.to_string(),
                    title: Some(item.other.title),
                    chip_state: item.other.chip_state,
                    state: item.other.state.as_str().to_owned(),
                });
            let loop_run = row.loop_run_ref.as_deref().map(loop_chip_of);
            build_summary(
                viewer,
                row,
                queue_position,
                leases.remove(&row.id),
                queue_estimate,
                Links {
                    task,
                    loop_run,
                    project: projects.get(&row.project()).cloned(),
                    subagents: subagents.remove(&row.id).unwrap_or_default(),
                },
            )
        })
        .collect())
}

/// The linked entities a summary shows.
struct Links {
    task: Option<EntityChip>,
    loop_run: Option<EntityChip>,
    project: Option<wrapt_threads_api::ThreadProjectRef>,
    subagents: (Vec<SubagentView>, u32),
}

fn build_summary(
    viewer: &Principal,
    row: &ThreadRow,
    queue_position: Option<u32>,
    lease: Option<(String, Option<wrapt_core::Timestamp>)>,
    queue_estimate: Option<wrapt_core::Timestamp>,
    links: Links,
) -> ThreadSummary {
    let Links {
        task,
        loop_run,
        project,
        subagents: (subagents, subagent_count),
    } = links;
    let capacity_resumes_at =
        if row.waiting_reason == Some(wrapt_threads_api::WaitingReason::Capacity) {
            lease.as_ref().and_then(|(_, cooling)| *cooling)
        } else {
            None
        };
    // The seat is an administrator's concern (plan D8); `capacity_resumes_at` explains a wait
    // without naming it.
    let bucket_label = lease
        .filter(|_| viewer.role == wrapt_core::principal::Role::Admin)
        .map(|(label, _)| crate::pool::account::public_label(&label));
    ThreadSummary {
        id: ThreadId::from_uuid(row.id),
        key: row.key(),
        version: row.version,
        kind: row.kind,
        title: row.title.clone(),
        status: row.status,
        pill: row.status.pill(row.waiting_reason, row.pending_approvals),
        waiting_reason: row.waiting_reason,
        pending_approvals: row.pending_approvals,
        capacity_resumes_at,
        bucket_label,
        queue_position,
        queue_estimate,
        agent: row.agent,
        owner_id: UserId::from_uuid(row.owner_id),
        task,
        loop_run,
        result: row.result.clone(),
        failure: row.failure_class.map(|class| FailureInfo {
            class,
            detail: row.failure_detail.clone(),
        }),
        created_at: row.created_at,
        updated_at: row.updated_at,
        finished_at: row.finished_at,
        project,
        subagents,
        subagent_count,
    }
}

pub(crate) async fn members(tx: &mut Tx, thread_id: Uuid) -> Result<Vec<MemberView>, ThreadsError> {
    let rows = sqlx::query(
        "SELECT user_id, role, added_at FROM threads.thread_member WHERE thread_id = $1
         ORDER BY CASE role WHEN 'owner' THEN 0 WHEN 'collaborator' THEN 1 ELSE 2 END, added_at, user_id",
    )
    .bind(thread_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    rows.iter()
        .map(|r| {
            let role: String = r.try_get("role")?;
            Ok(MemberView {
                user_id: UserId::from_uuid(r.try_get("user_id")?),
                role: MemberRole::parse(&role).ok_or_else(|| sqlx::Error::Decode("role".into()))?,
                added_at: r.try_get("added_at")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(unavailable)
}

pub(crate) async fn context(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    viewer: &Principal,
    thread_id: Uuid,
) -> Result<Vec<ContextRefView>, ThreadsError> {
    let rows = sqlx::query(
        "SELECT id, ref, note, added_by, added_at FROM threads.context_ref
         WHERE thread_id = $1 AND removed_at IS NULL ORDER BY added_at, id",
    )
    .bind(thread_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let refs: Vec<Ref> = rows
        .iter()
        .map(|r| {
            let text: String = r.try_get("ref")?;
            text.parse::<Ref>()
                .map_err(|_| sqlx::Error::Decode("ref".into()))
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(unavailable)?;
    let resolved = deps
        .graph
        .resolve(tx, viewer, &refs)
        .await
        .map_err(unavailable)?;
    rows.iter()
        .zip(refs.iter().zip(&resolved))
        .map(|(r, (reference, resolution))| {
            Ok(ContextRefView {
                id: r.try_get("id")?,
                entity: chip(&reference.to_string(), resolution),
                note: r.try_get("note")?,
                added_by: UserId::from_uuid(r.try_get("added_by")?),
                added_at: r.try_get("added_at")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(unavailable)
}

pub(crate) async fn detail(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    viewer: &Principal,
    row: &ThreadRow,
) -> Result<Thread, ThreadsError> {
    let summary = summary(tx, deps, viewer, row).await?;
    let (queue_reason, queue_runner) = match crate::admission::queue_reason(tx, deps, row).await? {
        Some((reason, runner)) => (Some(reason), runner),
        None => (None, None),
    };
    let members = members(tx, row.id).await?;
    let context = context(tx, deps, viewer, row.id).await?;

    let repo_rows = sqlx::query(
        "SELECT repo, branch, base_branch, created_branch FROM threads.thread_repo
         WHERE thread_id = $1 ORDER BY repo",
    )
    .bind(row.id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let repos = repo_rows
        .iter()
        .map(|r| {
            Ok(RepoView {
                repo: r.try_get("repo")?,
                branch: r.try_get("branch")?,
                base_branch: r.try_get("base_branch")?,
                created_branch: r.try_get("created_branch")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(unavailable)?;

    let pull_requests = pr_links(tx, row.id).await?;

    let models = sqlx::query(
        "SELECT model, input, cache_read, cache_write, output FROM threads.thread_usage
         WHERE thread_id = $1 ORDER BY model",
    )
    .bind(row.id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?
    .iter()
    .map(|r| {
        Ok(ModelUsage {
            model: r.try_get("model")?,
            input: r.try_get("input")?,
            cache_read: r.try_get("cache_read")?,
            cache_write: r.try_get("cache_write")?,
            output: r.try_get("output")?,
        })
    })
    .collect::<Result<Vec<_>, sqlx::Error>>()
    .map_err(unavailable)?;

    let sandbox_row = sqlx::query(
        "SELECT id, desired_state, state, generation, attempt, dirty, machine,
                running_seconds + CASE WHEN running_since IS NULL THEN 0
                    ELSE GREATEST(0, floor(extract(epoch FROM ($2::timestamptz - running_since))))::bigint
                END AS machine_seconds
         FROM threads.sandbox WHERE thread_id = $1",
    )
    .bind(row.id)
    .bind(deps.clock.now())
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut sandbox = None;
    let mut machine = None;
    let mut wrapt = None;
    let mut git = None;
    let mut context_usage = None;
    let mut steps = Vec::new();
    let mut machine_seconds = 0;
    if let Some(s) = &sandbox_row {
        let desired: String = s.try_get("desired_state").map_err(unavailable)?;
        let state: String = s.try_get("state").map_err(unavailable)?;
        let generation: i64 = s.try_get("generation").map_err(unavailable)?;
        machine_seconds = s.try_get("machine_seconds").map_err(unavailable)?;
        sandbox = Some(wrapt_threads_api::SandboxView {
            id: s.try_get("id").map_err(unavailable)?,
            desired_state: SandboxDesiredState::parse(&desired)
                .ok_or_else(|| unavailable("desired"))?,
            state: SandboxState::parse(&state).ok_or_else(|| unavailable("state"))?,
            generation,
            attempt: s.try_get("attempt").map_err(unavailable)?,
            dirty: s.try_get("dirty").map_err(unavailable)?,
            capabilities: None,
        });
        let info: Option<serde_json::Value> = s.try_get("machine").map_err(unavailable)?;
        // What the machine announced: absent until its guest did (threads-composer E6). A claimed
        // or booting machine is reported without a list, which says nothing yet.
        let announced = info
            .as_ref()
            .and_then(|info| info.get("capabilities"))
            .and_then(serde_json::Value::as_array);
        if let (Some(sandbox), Some(caps)) = (sandbox.as_mut(), announced) {
            sandbox.capabilities = Some(
                caps.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .collect(),
            );
        }
        let info = info.and_then(|v| serde_json::from_value::<MachineInfo>(v).ok());
        wrapt = info.as_ref().and_then(|m| m.wrapt.clone());
        // E6 gating (TC8): a report is shown only from a machine whose guest announced it keeps
        // the report current. The column stays out of `ThreadRow`: it holds up to 200 paths per
        // repository.
        if info.as_ref().is_some_and(|m| {
            m.capabilities
                .iter()
                .any(|c| c == wrapt_threads_api::internal::CAPABILITY_GIT_STATUS_V1)
        }) {
            let stored: Option<serde_json::Value> =
                sqlx::query_scalar("SELECT git FROM threads.thread WHERE id = $1")
                    .bind(row.id)
                    .fetch_one(&mut **tx)
                    .await
                    .map_err(unavailable)?;
            git = stored.and_then(|v| serde_json::from_value(v).ok());
        }
        // TC10: the same gate for the context ring; both figures must be known.
        if info.as_ref().is_some_and(|m| {
            m.capabilities
                .iter()
                .any(|c| c == wrapt_threads_api::internal::CAPABILITY_CONTEXT_V1)
        }) {
            let stored: (Option<i64>, Option<i64>) = sqlx::query_as(
                "SELECT context_tokens, context_window FROM threads.thread WHERE id = $1",
            )
            .bind(row.id)
            .fetch_one(&mut **tx)
            .await
            .map_err(unavailable)?;
            if let (Some(used), Some(window)) = stored {
                context_usage = Some(wrapt_threads_api::ContextUsage {
                    used: u64::try_from(used).unwrap_or(0),
                    window: u64::try_from(window).unwrap_or(0),
                });
            }
        }
        machine = info.map(|m| MachineView {
            label: Some(m.id),
            zone: m.zone,
            size: row.size,
            image: m.image,
            started_at: m.started_at,
        });
        let reported = sqlx::query(
            "SELECT key, state, started_at, finished_at, detail FROM threads.provision_step
             WHERE thread_id = $1 AND generation = $2",
        )
        .bind(row.id)
        .bind(generation)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        let mut by_key: BTreeMap<String, StepView> = BTreeMap::new();
        for r in &reported {
            let key: String = r.try_get("key").map_err(unavailable)?;
            let state: String = r.try_get("state").map_err(unavailable)?;
            by_key.insert(
                key.clone(),
                StepView {
                    label: step_label(&key, row.agent),
                    key,
                    state: StepState::parse(&state).ok_or_else(|| unavailable("step"))?,
                    started_at: r.try_get("started_at").map_err(unavailable)?,
                    finished_at: r.try_get("finished_at").map_err(unavailable)?,
                    detail: r.try_get("detail").map_err(unavailable)?,
                },
            );
        }
        for key in step_keys::ALL {
            steps.push(by_key.remove(*key).unwrap_or_else(|| StepView {
                key: (*key).to_owned(),
                label: step_label(key, row.agent),
                state: StepState::Pending,
                started_at: None,
                finished_at: None,
                detail: None,
            }));
        }
    }

    // The seat the thread holds (a releasing lease still shows until it is confirmed), with the
    // window meters where reported. No secret, no fingerprint. Only administrators see which
    // seat it is (ADR-0054, 2026-10-26: the pool is admin-only).
    let bucket = if viewer.role == wrapt_core::principal::Role::Admin {
        sqlx::query(
            "SELECT b.label, b.plan,
            (SELECT u.used_pct FROM threads.pool_usage u
              WHERE u.bucket_id = b.id AND u.window_kind = 'five_hour'
                AND (u.resets_at IS NULL OR u.resets_at > $2)) AS five,
            (SELECT u.used_pct FROM threads.pool_usage u
              WHERE u.bucket_id = b.id AND u.window_kind = 'weekly'
                AND (u.resets_at IS NULL OR u.resets_at > $2)) AS weekly
         FROM threads.pool_lease l JOIN threads.capacity_bucket b ON b.id = l.bucket_id
         WHERE l.thread_id = $1 AND l.state IN ('active', 'releasing')
         ORDER BY (l.state = 'active') DESC, l.fence DESC LIMIT 1",
        )
        .bind(row.id)
        .bind(deps.clock.now())
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?
        .map(|r| {
            Ok::<_, sqlx::Error>(wrapt_threads_api::BucketView {
                label: crate::pool::account::public_label(&r.try_get::<String, _>("label")?),
                plan: r.try_get("plan")?,
                five_hour_pct: r.try_get("five")?,
                weekly_pct: r.try_get("weekly")?,
            })
        })
        .transpose()
        .map_err(unavailable)?
    } else {
        None
    };

    let handover = sqlx::query(
        "SELECT id, from_user, to_user, phase, requested_at FROM threads.thread_handover
         WHERE thread_id = $1 AND phase IN ('requested', 'scrubbing')",
    )
    .bind(row.id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?
    .map(|r| {
        let phase: String = r.try_get("phase")?;
        Ok::<_, sqlx::Error>(HandoverView {
            id: HandoverId::from_uuid(r.try_get("id")?),
            from_user: UserId::from_uuid(r.try_get("from_user")?),
            to_user: UserId::from_uuid(r.try_get("to_user")?),
            phase: HandoverPhase::parse(&phase)
                .ok_or_else(|| sqlx::Error::Decode("phase".into()))?,
            requested_at: r.try_get("requested_at")?,
        })
    })
    .transpose()
    .map_err(unavailable)?;

    let skills = crate::service::skillset::thread_views(tx, row.id).await?;
    let credentials_missing = credentials_missing(tx, deps, viewer, row).await?;

    Ok(Thread {
        summary,
        queue_reason,
        queue_runner,
        goal: row.goal.clone(),
        model: row.model.clone(),
        effort: row.effort,
        fast: row.fast,
        model_controls: crate::service::model_controls_ok(tx, row.id).await?,
        plan_mode: crate::service::plan_mode_ok(tx, row.id).await?,
        autonomy: row.autonomy,
        driver: row.driver,
        size: row.size,
        image_channel: row.image_channel,
        keep_awake_until: row.keep_awake_until,
        private: row.private,
        classes: row.class_set()?,
        members,
        steps,
        machine,
        wrapt,
        bucket,
        skills,
        repos,
        context,
        pull_requests,
        git,
        context_usage,
        usage: UsageView {
            models,
            machine_seconds,
        },
        sandbox,
        handover,
        created_by: UserId::from_uuid(row.created_by),
        last_activity_at: row.last_activity_at,
        credentials_missing,
        runner: thread_runner(tx, deps, row.id, row.agent).await?,
    })
}

/// The capability facts of the profile the thread's sandbox is pinned to. Absent without a
/// sandbox. A profile row that is missing is shown as `unannounced`. Reads no config and no
/// secret reference.
async fn thread_runner(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    thread: Uuid,
    agent: wrapt_threads_api::ThreadAgent,
) -> Result<Option<wrapt_threads_api::ThreadRunner>, ThreadsError> {
    let Some(r) = sqlx::query(
        "SELECT s.runner, p.kind, p.capabilities
         FROM threads.sandbox s LEFT JOIN threads.runner_profile p ON p.name = s.runner
         WHERE s.thread_id = $1",
    )
    .bind(thread)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?
    else {
        return Ok(None);
    };
    let name: String = r.try_get("runner").map_err(unavailable)?;
    let kind: Option<String> = r.try_get("kind").map_err(unavailable)?;
    let capabilities: Option<serde_json::Value> = r.try_get("capabilities").map_err(unavailable)?;
    let kind = kind.unwrap_or_else(|| "unannounced".to_owned());
    let capabilities = capabilities
        .as_ref()
        .map(wrapt_threads_api::RunnerCapabilities::from_json)
        .unwrap_or_default();
    let runs_as = crate::runner::api::runs_as(deps, &kind);
    // Every runner, the managed local one included, shows the console it announced: its control
    // plane says `tunnel` only with a gateway and tmux (ADR-0117, LC1).
    let mut runner =
        wrapt_threads_api::ThreadRunner::from_profile(&name, &kind, &capabilities, runs_as);
    runner.agent_console = Some(
        crate::runner::guest::agent_console(tx, thread, agent)
            .await
            .map_err(ThreadsError::from)?,
    );
    // The runner's state now (OV4e), from the same function the admin list uses.
    if let Some(profile) = crate::runner::repo::get(tx, &name, false)
        .await
        .map_err(ThreadsError::from)?
    {
        let now = wrapt_core::time::Clock::now(deps.clock.as_ref());
        let lease = crate::runner::health::lease_times(tx, &name)
            .await
            .map_err(ThreadsError::from)?;
        let running = crate::runner::health::running_on(tx, &name, None)
            .await
            .map_err(ThreadsError::from)?;
        runner.state = Some(crate::runner::health::state(&profile, lease, running, now));
        runner.last_seen = lease.map(|l| l.renewed_at);
        runner.starting_until = lease.and_then(|l| l.starting_until(now));
        runner.running = Some(running);
        runner.max_running = crate::runner::health::announced_max(&profile.capabilities);
    }
    Ok(Some(runner))
}

/// The credentials to tell the viewer the thread runs without, for want of a connection: only
/// the owner is told (the lookup is made for nobody else), only while the owner has no active
/// connection for the provider, and for a loop run only for the providers its version declares.
/// A failed lookup is not a missing credential.
async fn credentials_missing(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    viewer: &Principal,
    row: &ThreadRow,
) -> Result<Vec<CredentialMissing>, ThreadsError> {
    if viewer.user_id.as_uuid() != row.owner_id {
        return Ok(Vec::new());
    }
    let cx = wrapt_core::Ctx::system("threads.view", deps.clock.clone());
    let wanted = crate::credential_reqs::deliverable(tx, deps, &cx, row.id)
        .await
        .map_err(|e| match e {
            crate::service::Failure::Error(e) => e,
            crate::service::Failure::Db(e) => unavailable(e),
        })?;
    let mut missing = Vec::new();
    for r in wanted {
        match deps
            .personal_credentials
            .credential_of(&cx, &r.provider, row.owner_id)
            .await
        {
            Ok(None) => missing.push(CredentialMissing {
                id: r.key,
                label: r.label,
            }),
            Ok(Some(_)) => {}
            Err(error) => {
                tracing::warn!(%error, credential = %r.key, "the owner's credential could not be looked up");
            }
        }
    }
    Ok(missing)
}

/// The pull requests linked to a thread, oldest first.
pub(crate) async fn pr_links(tx: &mut Tx, thread: Uuid) -> Result<Vec<PrLinkView>, ThreadsError> {
    // One statement, so each link's head, its hydration and its suites come from one snapshot
    // (TC9b): the suites with runs on the link's current head.
    let rows = sqlx::query(
        "SELECT l.id, l.repo, l.number, l.url, l.head_branch, l.base_ref, l.state, l.draft, l.head_sha,
                l.checks_hydrated_sha, s.status AS suite_status, s.conclusion AS suite_conclusion
         FROM threads.pr_link l
         LEFT JOIN threads.pr_check_suite s
                ON s.pr_link_id = l.id AND s.head_sha = l.head_sha AND s.runs > 0
         WHERE l.thread_id = $1 ORDER BY l.linked_at, l.id, s.suite_id",
    )
    .bind(thread)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    // Each link, whether its head is hydrated, and its suites' `(status, conclusion)`.
    type Suites = Vec<(String, Option<String>)>;
    let mut links: Vec<(PrLinkView, bool, Suites)> = Vec::new();
    for r in &rows {
        let id: Uuid = r.try_get("id").map_err(unavailable)?;
        if links.last().is_none_or(|(link, ..)| link.id != id) {
            let state: String = r.try_get("state").map_err(unavailable)?;
            let state = PrState::parse(&state).ok_or_else(|| unavailable("pr link state"))?;
            let head: Option<String> = r.try_get("head_sha").map_err(unavailable)?;
            let hydrated: Option<String> = r.try_get("checks_hydrated_sha").map_err(unavailable)?;
            links.push((
                PrLinkView {
                    id,
                    repo: r.try_get("repo").map_err(unavailable)?,
                    number: r.try_get("number").map_err(unavailable)?,
                    url: r.try_get("url").map_err(unavailable)?,
                    head_branch: r.try_get("head_branch").map_err(unavailable)?,
                    base_ref: r.try_get("base_ref").map_err(unavailable)?,
                    state,
                    draft: r.try_get("draft").map_err(unavailable)?,
                    status: PrStatus::Open,
                    checks: PrChecks::default(),
                },
                head.is_some() && head == hydrated,
                Vec::new(),
            ));
        }
        let status: Option<String> = r.try_get("suite_status").map_err(unavailable)?;
        if let (Some(status), Some((.., suites))) = (status, links.last_mut()) {
            suites.push((status, r.try_get("suite_conclusion").map_err(unavailable)?));
        }
    }
    Ok(links
        .into_iter()
        .map(|(mut link, hydrated, suites)| {
            (link.status, link.checks) = crate::pr_checks::derive(
                link.state,
                link.draft,
                hydrated,
                suites.iter().map(|(s, c)| (s.as_str(), c.as_deref())),
            );
            link
        })
        .collect())
}
