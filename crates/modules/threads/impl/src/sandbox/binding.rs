//! `GET /sandbox/{id}/binding` and `POST /sandbox/{id}/repo-config` (plan D4, D12).

use sqlx::Row;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, Role};
use wrapt_core::refs::Ref;
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_graph::{LinkDirection, LinksQuery, ResolveState};
use wrapt_threads_api::internal::{
    BindingAccount, BindingHarness, BindingLibrarySkill, BindingOwner, BindingSeat, BindingSource,
    RepoConfig, RepoConfigAck, RepoSpec, ThreadBinding,
};
use wrapt_threads_api::{CredentialType, LeaseId, ThreadsError};

use super::{InternalError, fence, locate, system};
use crate::repo::{self, Which};
use crate::service::{Failure, unavailable};
use crate::{SCHEMA, ThreadsDeps};

/// Builds the binding of a thread from its rows. Contains no secret: the seat is named by lease
/// id, fence and credential type; the credential itself is fetched with the seat call.
///
/// Pins the thread's plugin harnesses on the first binding and fails with
/// `HarnessContentGone` when pinned content was purged.
pub(crate) async fn build_binding(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    thread: Uuid,
) -> Result<ThreadBinding, Failure> {
    build_binding_with(tx, deps, thread, true).await
}

/// The pins a thread holds: `(plugin id, version, sha256)` by plugin id.
pub(crate) async fn pins_of(
    tx: &mut Tx,
    thread: Uuid,
) -> Result<Vec<(String, String, String)>, Failure> {
    Ok(sqlx::query_as(
        "SELECT plugin_id, version, sha256 FROM threads.thread_harness
         WHERE thread_id = $1 ORDER BY plugin_id",
    )
    .bind(thread)
    .fetch_all(&mut **tx)
    .await?)
}

/// The plugin harnesses of a thread (PL6, amendment A9). On the first binding (no pins, not a
/// resume) the content that applies now is pinned, one row per plugin; every later binding loads
/// exactly the pinned versions. A thread that was bound without any content and resumes later
/// adopts none. Pinned content that is gone is [`ThreadsError::HarnessContentGone`].
/// The most the harness part of a binding may serialize to, across plugins. The guest accepts
/// 1 MiB per JSON line; the rest of the binding and slack take the other part.
const HARNESS_BINDING_BUDGET: usize = 256 * 1024;

async fn harnesses_of(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    thread: Uuid,
    project: Option<Uuid>,
    resume: bool,
) -> Result<Vec<BindingHarness>, Failure> {
    let cx = system(deps);
    let mut pinned = pins_of(tx, thread).await?;
    let mut fresh = Vec::new();
    if pinned.is_empty() && !resume {
        fresh = deps.harness.applicable(&cx, project).await?;
        // A harness that brings only credentials is pinned too: its requirement must follow the
        // thread (OS7d-1, M3).
        fresh.retain(|b| {
            crate::harness::has_content(&crate::harness::binding_of(b))
                || !crate::harness::credential_decls(b).is_empty()
        });
        for b in &fresh {
            sqlx::query(
                "INSERT INTO threads.thread_harness (thread_id, plugin_id, version, sha256, pinned_at)
                 VALUES ($1, $2, $3, $4, $5) ON CONFLICT (thread_id, plugin_id) DO NOTHING",
            )
            .bind(thread)
            .bind(&b.plugin_id)
            .bind(&b.version)
            .bind(&b.sha256)
            .bind(cx.now())
            .execute(&mut **tx)
            .await?;
        }
        // A concurrent first binding may have pinned other versions: the rows win.
        pinned = pins_of(tx, thread).await?;
    }
    let mut out = Vec::with_capacity(pinned.len());
    for (plugin, version, sha) in pinned {
        let bundle = match fresh
            .iter()
            .find(|b| b.plugin_id == plugin && b.version == version && b.sha256 == sha)
        {
            Some(b) => b.clone(),
            None => match deps.harness.pinned(&cx, &plugin, &version).await? {
                Some(b) if b.sha256 == sha => b,
                _ => return Err(ThreadsError::HarnessContentGone.into()),
            },
        };
        out.push(crate::harness::binding_of(&bundle));
    }
    // The guest refuses a relay line over 1 MiB, and the binding travels as one line: what the
    // plugins inline (agent config, settings, MCP servers) must fit a conservative budget, or
    // the start fails here with the plugins named, never silently by dropping content.
    let size: usize = out
        .iter()
        .map(|h| serde_json::to_string(h).map_or(0, |t| t.len()))
        .sum();
    if size > HARNESS_BINDING_BUDGET {
        let mut sized: Vec<(usize, &str)> = out
            .iter()
            .map(|h| {
                (
                    serde_json::to_string(h).map_or(0, |t| t.len()),
                    h.plugin.as_str(),
                )
            })
            .collect();
        sized.sort_by_key(|a| std::cmp::Reverse(a.0));
        let names: Vec<String> = sized
            .iter()
            .map(|(n, p)| format!("{p} {} KiB", n / 1024))
            .collect();
        return Err(ThreadsError::HarnessContentTooLarge(format!(
            "{} KiB in all, at most {} KiB: {}",
            size / 1024,
            HARNESS_BINDING_BUDGET / 1024,
            names.join(", ")
        ))
        .into());
    }
    Ok(out)
}

/// [`build_binding`], with the plugin harnesses left out and unpinned when `harnesses` is
/// false (the agent's own `context` tool only reads `CONTEXT.md`).
pub(crate) async fn build_binding_with(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    thread: Uuid,
    harnesses: bool,
) -> Result<ThreadBinding, Failure> {
    let row = repo::read_system(tx, Which::Id(thread), false).await?;
    let sandbox = sqlx::query(
        "SELECT id, generation, workspace_ref, snapshot_ref FROM threads.sandbox WHERE thread_id = $1",
    )
    .bind(thread)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(ThreadsError::NotFound)?;
    let generation: i64 = sandbox.try_get("generation")?;
    let has_workspace = sandbox
        .try_get::<Option<String>, _>("workspace_ref")?
        .is_some()
        || sandbox
            .try_get::<Option<String>, _>("snapshot_ref")?
            .is_some();
    let owner = deps
        .identity
        .user(UserId::from_uuid(row.owner_id))
        .await
        .map_err(unavailable)?
        .ok_or(ThreadsError::NotFound)?;
    // Legacy field (plan D4): every installed module is on, none for a guest. Threadd's
    // `connect_company_data` step report reads it.
    let data_sources: Vec<BindingSource> = if owner.role == Role::Guest {
        Vec::new()
    } else {
        deps.modules_for(false)
            .into_iter()
            .map(|source| BindingSource {
                source,
                enabled: true,
            })
            .collect()
    };
    let repos = sqlx::query(
        "SELECT repo, branch, base_branch, created_branch, start_from FROM threads.thread_repo
         WHERE thread_id = $1 ORDER BY repo",
    )
    .bind(thread)
    .fetch_all(&mut **tx)
    .await?
    .iter()
    .map(|r| {
        Ok(RepoSpec {
            repo: r.try_get("repo")?,
            branch: r.try_get("branch")?,
            base_branch: r.try_get("base_branch")?,
            created_branch: r.try_get("created_branch")?,
            start_from: r.try_get("start_from")?,
        })
    })
    .collect::<Result<Vec<_>, sqlx::Error>>()?;
    // The task the thread works on, and the other attached references with their notes, as the
    // owner can read them now (the agent acts for the owner): through the graph contract, never
    // its tables. What the owner can no longer read shows as restricted, without a title.
    let (task, refs) = match crate::view::owner_principal(deps, row.owner_id).await? {
        Some(principal) => context_of(tx, deps, &principal, thread).await?,
        None => (None, Vec::new()),
    };
    let extra: String = sqlx::query_scalar("SELECT context_text FROM threads.thread WHERE id = $1")
        .bind(thread)
        .fetch_one(&mut **tx)
        .await?;
    let seat = sqlx::query(
        "SELECT l.id, l.fence, c.credential_type FROM threads.pool_lease l
         JOIN threads.pool_credential c ON c.id = l.credential_id
         WHERE l.thread_id = $1 AND l.state = 'active'",
    )
    .bind(thread)
    .fetch_optional(&mut **tx)
    .await?;
    let seat = seat
        .map(|s| {
            let ty: String = s.try_get("credential_type")?;
            Ok::<_, Failure>(BindingSeat {
                lease_id: LeaseId::from_uuid(s.try_get("id")?),
                fence: u64::try_from(s.try_get::<i64, _>("fence")?).map_err(unavailable)?,
                credential_type: ty.parse::<CredentialType>().map_err(unavailable)?,
            })
        })
        .transpose()?;
    // Resume follows a real workspace or a started session, not stored chat events: a thread's
    // first message is stored before any session exists (review M3, E3). A thread that predates
    // the marker and has chat events with no pending first input keeps resuming (`last_seq`).
    let loop_run = row.kind == wrapt_threads_api::ThreadKind::LoopRun;
    let resume = has_workspace
        || crate::service::session_started(tx, thread).await?
        || (!loop_run
            && row.last_seq > 0
            && crate::service::pending_first_input(tx, thread)
                .await?
                .is_none());
    let harnesses = if harnesses {
        harnesses_of(tx, deps, thread, row.platform_project_id, resume).await?
    } else {
        Vec::new()
    };
    // The library skills the thread pinned: a manifest, never content (ADR-0094 decision 8).
    let library_skills = sqlx::query(
        "SELECT ts.name, ts.version, ts.digest, v.size_bytes
         FROM threads.thread_skill ts
         JOIN threads.skill_version v ON v.skill_id = ts.skill_id AND v.version = ts.version
         WHERE ts.thread_id = $1 ORDER BY ts.position",
    )
    .bind(thread)
    .fetch_all(&mut **tx)
    .await?
    .iter()
    .map(|r| {
        Ok(BindingLibrarySkill {
            name: r.try_get("name")?,
            version: r.try_get("version")?,
            digest: r.try_get("digest")?,
            size: i64::from(r.try_get::<i32, _>("size_bytes")?),
        })
    })
    .collect::<Result<Vec<_>, sqlx::Error>>()?;
    // A loop run's names that are library skills travel in the manifest, the rest as image names.
    let skills = if loop_run {
        let mut names = crate::service::skills_of(tx, thread).await?;
        // Names a pinned plugin bundles are delivered by the plugin's harness (PL6), the same way.
        names.retain(|n| {
            !library_skills
                .iter()
                .any(|s| s.name.eq_ignore_ascii_case(n))
                && !harnesses
                    .iter()
                    .any(|h| h.skills.iter().any(|s| s.name.eq_ignore_ascii_case(n)))
        });
        names
    } else {
        Vec::new()
    };
    // A thread a person starts always reaches the open web (D4); a loop run's keeps its run's.
    let open_web: bool = if loop_run {
        sqlx::query_scalar("SELECT open_web FROM threads.thread WHERE id = $1")
            .bind(thread)
            .fetch_one(&mut **tx)
            .await?
    } else {
        true
    };
    #[allow(deprecated)] // the legacy fields stay for threadd until the contract step (plan D4)
    Ok(ThreadBinding {
        schema: 1,
        thread: row.key(),
        thread_id: Some(thread),
        sandbox: sandbox.try_get("id")?,
        generation: u64::try_from(generation).map_err(unavailable)?,
        resume,
        owner: BindingOwner {
            id: owner.id.as_uuid(),
            handle: owner.handle,
            display_name: owner.display_name,
            git_email: owner.email,
        },
        agent: row.agent,
        model: row.model.clone(),
        effort: row.effort,
        fast: row.fast,
        autonomy: row.autonomy,
        driver: row.driver,
        session_id: row
            .agent_session_id
            .map(|id| id.to_string())
            .or_else(|| row.agent_session_key.clone()),
        size: row.size,
        image_channel: row.image_channel,
        kind: row.kind,
        skills,
        library_skills,
        harnesses,
        data_sources,
        open_web,
        repos,
        context_md: context_md(&row.title, &row.goal, task.as_ref(), &refs, &extra),
        account: crate::pool::is_local_model(row.agent, &row.model).then_some(BindingAccount::None),
        seat,
    })
}

/// One attached reference of `CONTEXT.md`: its key, its title when readable, its note.
type ContextLine = (String, Option<String>, String);

/// The task and the other attached references of a thread as `viewer` reads them.
async fn context_of(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    viewer: &Principal,
    thread: Uuid,
) -> Result<(Option<(String, String)>, Vec<ContextLine>), Failure> {
    let works_on = deps
        .graph
        .links(
            tx,
            viewer,
            thread,
            &LinksQuery {
                direction: LinkDirection::Out,
                kind: Some("works_on".to_owned()),
                limit: LinksQuery::MAX_LIMIT,
                ..LinksQuery::default()
            },
        )
        .await
        .map_err(unavailable)?;
    // The oldest link is the task the thread works on (the graph lists newest first).
    let task_item = works_on.items.last();
    let task = task_item.map(|i| (i.other.canonical_ref.to_string(), i.other.title.clone()));
    let task_id = task_item.map(|i| i.other.id);
    let rows = sqlx::query(
        "SELECT ref, entity_id, note FROM threads.context_ref
         WHERE thread_id = $1 AND removed_at IS NULL ORDER BY added_at, ref",
    )
    .bind(thread)
    .fetch_all(&mut **tx)
    .await?;
    let parsed: Vec<Ref> = rows
        .iter()
        .map(|r| {
            r.try_get::<String, _>("ref")?
                .parse::<Ref>()
                .map_err(|_| sqlx::Error::Decode("ref".into()))
        })
        .collect::<Result<_, sqlx::Error>>()?;
    let resolved = deps
        .graph
        .resolve(tx, viewer, &parsed)
        .await
        .map_err(unavailable)?;
    let mut lines = Vec::new();
    for (r, resolution) in rows.iter().zip(resolved) {
        let text: String = r.try_get("ref")?;
        let entity: Uuid = r.try_get("entity_id")?;
        if task_id == Some(entity) {
            continue;
        }
        let readable = matches!(
            resolution.state,
            ResolveState::Active | ResolveState::Archived | ResolveState::Merged
        );
        let note: String = r.try_get("note")?;
        lines.push(if readable {
            (text, resolution.title, note)
        } else {
            (text, None, String::new())
        });
    }
    Ok((task, lines))
}

/// The text of `CONTEXT.md`: title, goal, the task the thread works on, the attached references
/// with their notes, and the extra context text.
fn context_md(
    title: &str,
    goal: &str,
    task: Option<&(String, String)>,
    refs: &[ContextLine],
    extra: &str,
) -> String {
    let mut text = format!("# {title}\n\n## Goal\n\n{goal}\n");
    if let Some((reference, name)) = task {
        text.push_str(&format!("\n## Task\n\n{reference}: {name}\n"));
    }
    if !refs.is_empty() {
        text.push_str("\n## Attached\n\n");
        for (reference, name, note) in refs {
            match name {
                None => text.push_str(&format!("- {reference}: (restricted)\n")),
                Some(name) if note.trim().is_empty() => {
                    text.push_str(&format!("- {reference}: {name}\n"));
                }
                Some(name) => text.push_str(&format!("- {reference}: {name} ({})\n", note.trim())),
            }
        }
    }
    if !extra.trim().is_empty() {
        text.push('\n');
        text.push_str(extra.trim_end());
        text.push('\n');
    }
    text
}

/// `GET /sandbox/{id}/binding`: the content of `/run/wrapt/thread.json`. Read-only, no secret.
///
/// # Errors
/// `NotFound` for an unknown sandbox, `Unavailable` when the store fails.
pub async fn binding(deps: &ThreadsDeps, sandbox: &str) -> Result<ThreadBinding, InternalError> {
    let cx = system(deps);
    let sandbox = sandbox.to_owned();
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let deps = deps.clone();
        let sandbox = sandbox.clone();
        Box::pin(async move {
            let (row, _) = locate(tx, &sandbox, false).await?;
            build_binding(tx, &deps, row.id).await
        })
    })
    .await
    .map_err(|e| ThreadsError::from(e).into())
}

const MAX_ENTRIES: usize = 200;
const MAX_ENTRY_LEN: usize = 255;

/// `POST /sandbox/{id}/repo-config`: the control plane's acknowledgement after cloning (plan D12,
/// M1): the `egress` entries read from each repository's default branch and its opt-ins
/// per harness. Replaces the entries of the listed repositories that belong to the
/// thread (others are ignored). The egress entries feed the policy of the server-side internet
/// tools only.
///
/// # Errors
/// `StaleGeneration`, `NotFound`, `InvalidRequest` (an empty or oversized entry).
pub async fn repo_config(
    deps: &ThreadsDeps,
    sandbox: &str,
    config: &RepoConfig,
) -> Result<RepoConfigAck, InternalError> {
    for (i, entry) in config.repos.iter().enumerate() {
        if entry.egress.len() > MAX_ENTRIES
            || entry
                .egress
                .iter()
                .any(|p| p.trim().is_empty() || p.len() > MAX_ENTRY_LEN)
        {
            return Err(InternalError::new(
                wrapt_threads_api::internal::InternalErrorCode::InvalidRequest,
                format!(
                    "repos/{i}/egress: entries must be 1 to {MAX_ENTRY_LEN} characters, at most {MAX_ENTRIES}"
                ),
            ));
        }
    }
    let cx = system(deps);
    let sandbox = sandbox.to_owned();
    let config = config.clone();
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let sandbox = sandbox.clone();
        let config = config.clone();
        let now = cx.now();
        Box::pin(async move {
            let (row, sb) = locate(tx, &sandbox, true).await?;
            fence(&sb, config.generation)?;
            let mut updated = 0u64;
            for entry in &config.repos {
                let n = sqlx::query(
                    "UPDATE threads.thread_repo SET egress_entries = $3, harness_opt_in = $4,
                            config_reported_at = $5
                     WHERE thread_id = $1 AND repo = $2",
                )
                .bind(row.id)
                .bind(&entry.repo)
                .bind(&entry.egress)
                .bind(sqlx::types::Json(&entry.harness_opt_in))
                .bind(now)
                .execute(&mut **tx)
                .await?
                .rows_affected();
                updated += n;
            }
            Ok::<_, Failure>(RepoConfigAck { updated })
        })
    })
    .await
    .map_err(|e| ThreadsError::from(e).into())
}
