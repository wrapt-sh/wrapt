//! Loop-run threads (AG6d plan D2 to D4, D6, D12, D14): the programmatic, system-initiated
//! creation of a `loop_run` thread for the owner of a loop run, idempotent by run reference.
//!
//! [`create_loop_run`] is what the Loops host adapter (G3) calls. It takes Threads-side types, so
//! `wrapt-threads` needs no dependency on `wrapt-loops-api` for this step.

use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::{
    Ctx, Timestamp,
    actor::ActorKind,
    id::UserId,
    principal::{DataClass, Role},
};
use wrapt_db::Tx;
use wrapt_graph::NewEntity;
use wrapt_threads_api::{
    DEFAULT_SIZE, EventDataSource, EventOrigin, ImageChannel, PREFIX, SandboxSize, ThreadAgent,
    ThreadCreatedV2, ThreadKind, ThreadStatus, ThreadsError, events::v1::EventKind,
};

use super::create::{model_for, slug, valid_branch};
use super::projects::MAX_REPOS;
use super::transition::Extra;
use super::{Failure, Service, unavailable};
use crate::acl::{AclInput, compute};
use crate::chat::{self, NewChatEvent};
use crate::repo;
use crate::{CODEX_ENABLED, ENABLED, ThreadsDeps};

/// The run prompt (D3); `{{name}}` placeholders are filled by [`render_prompt`].
const PROMPT: &str = include_str!("loop_run_prompt.md");
/// Most skills a run installs, and the longest skill name.
const MAX_SKILLS: usize = 50;
const MAX_SKILL_LEN: usize = 100;

/// What Threads needs to start the thread of one loop run: the fields of Loops'
/// `LoopRunRequest`, with the agent already mapped to Threads' own.
#[derive(Debug, Clone)]
pub struct LoopRunSpec {
    /// The run's reference, `L-3/run-42`: the thread's title and its idempotency key.
    pub run_ref: String,
    /// The loop's key, `L-3`.
    pub loop_key: String,
    /// The pinned version number.
    pub version: u32,
    /// `normal` or `test`.
    pub mode: String,
    /// What started the run (`manual`, `schedule`, `event`, `api`) and the trigger's key.
    pub trigger_kind: String,
    /// The trigger's idempotency key.
    pub trigger_key: String,
    /// The person the run acts for; the thread's owner.
    pub owner: UserId,
    /// The coding agent.
    pub agent: ThreadAgent,
    /// The model; `None` takes the agent's default.
    pub model: Option<String>,
    /// The platform project of the run (the loop's own project, ADR-0112): the thread starts
    /// there and checks out its repos; a loop run carries it from the loop side. `None` takes the
    /// owner's only project and checks out nothing (the machine spec's `project` is ignored).
    pub project: Option<Uuid>,
    /// The machine spec: `{ "size"?, "branch"?, "image_channel"? }` (a stored `"project"` is ignored), or the legacy
    /// `{ "size"?, "repos"?: [{ "repo", "branch"?, "base_branch"? }], "image_channel"? }` of
    /// versions stored before projects (not both), unknown keys refused; `null` takes the
    /// defaults of a thread.
    pub machine: Value,
    /// The skills to install.
    pub skills: Vec<String>,
    /// The grant's scopes, toolsets, data classes (at most one restricted class), declared
    /// integrations (`github`), exact tools and write policies.
    pub scopes: Vec<String>,
    /// See [`scopes`](Self::scopes).
    pub toolsets: Vec<String>,
    /// See [`scopes`](Self::scopes).
    pub data_classes: Vec<String>,
    /// See [`scopes`](Self::scopes).
    pub integrations: Vec<String>,
    /// See [`scopes`](Self::scopes).
    pub tools: Vec<String>,
    /// See [`scopes`](Self::scopes).
    pub policies: Value,
    /// The version's instructions, verbatim.
    pub instructions: String,
    /// Template inputs.
    pub inputs: Value,
    /// When the last successful run of the loop finished.
    pub last_successful_run_at: Option<Timestamp>,
    /// When the run must be over; the run's grant lives 10 minutes longer.
    pub deadline_at: Timestamp,
}

/// The thread of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopRunThread {
    /// The thread key, `TH-12`.
    pub thread: String,
    /// False when the run already had its thread (a repeated start).
    pub created: bool,
}

/// Why a loop-run thread was not created.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LoopRunError {
    /// The request is wrong for good: a caller that is not the system, an unknown machine key or
    /// repository, a size the owner may not use, a frozen, inactive or guest owner.
    #[error("the loop run was refused: {0}")]
    Rejected(String),
    /// This deployment or this person cannot run it: Threads is off for the owner, Codex is off,
    /// or no capacity bucket could ever serve the owner.
    #[error("loop runs are not available: {0}")]
    Unavailable(String),
    /// A store or dependency failed; the start is idempotent, so a retry is safe.
    #[error("the thread store failed; retry")]
    Transient,
}

pub(crate) enum Refusal {
    Rejected(String),
    Unavailable(String),
}

pub(crate) type Outcome = Result<LoopRunThread, Refusal>;

fn rejected(message: &str) -> Result<Outcome, Failure> {
    Ok(Err(Refusal::Rejected(message.to_owned())))
}

fn not_available(message: &str) -> Result<Outcome, Failure> {
    Ok(Err(Refusal::Unavailable(message.to_owned())))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MachineSpec {
    size: Option<SandboxSize>,
    /// Ignored since PJ8e (ADR-0112 "In N+2 `machine.project` is ignored"): the loop's own
    /// project (`LoopRunSpec::project`) governs. Kept so a stored version that carries it still
    /// parses, whatever its value; Loops writes the warning to the run log.
    #[serde(rename = "project")]
    _project: Option<Value>,
    /// The branch every repo of the project uses (it is not created).
    branch: Option<String>,
    /// Legacy: repos named directly by a version stored before projects.
    #[serde(default)]
    repos: Vec<MachineRepo>,
    image_channel: Option<ImageChannel>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MachineRepo {
    repo: String,
    branch: Option<String>,
    base_branch: Option<String>,
}

/// Starts the thread of a loop run, or returns the one the run already has.
///
/// `cx` must be a system context. Every refusal is decided before anything is written.
///
/// # Errors
/// [`LoopRunError`].
pub async fn create_loop_run(
    deps: &ThreadsDeps,
    cx: &Ctx,
    spec: LoopRunSpec,
) -> Result<LoopRunThread, LoopRunError> {
    let service = Service::new(deps.clone());
    let outcome = in_tx!(service, cx, [spec], |s, tx, c| s
        .create_loop_run_in(tx, &c, spec)
        .await)
    .map_err(|_| LoopRunError::Transient)?;
    outcome.map_err(|refusal| match refusal {
        Refusal::Rejected(m) => LoopRunError::Rejected(m),
        Refusal::Unavailable(m) => LoopRunError::Unavailable(m),
    })
}

/// Fills the `{{name}}` placeholders of `template` in one pass, so a value that itself contains
/// `{{...}}` (the instructions, the inputs) is never substituted again.
fn fill(template: &str, values: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(template.len() + 1024);
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &after[..end];
        match values.iter().find(|(k, _)| *k == name) {
            Some((_, value)) => out.push_str(value),
            None => {
                out.push_str("{{");
                out.push_str(name);
                out.push_str("}}");
            }
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

/// The run prompt (D3): the run, the instructions verbatim and the completion protocol.
#[must_use]
pub fn render_prompt(spec: &LoopRunSpec) -> String {
    let test = spec.mode == "test";
    fill(
        PROMPT,
        &[
            ("run_ref", spec.run_ref.clone()),
            ("loop_key", spec.loop_key.clone()),
            ("version", spec.version.to_string()),
            ("mode", spec.mode.clone()),
            ("trigger_kind", spec.trigger_kind.clone()),
            ("trigger_key", spec.trigger_key.clone()),
            (
                "last_successful_run_at",
                spec.last_successful_run_at
                    .map_or_else(|| "none yet".to_owned(), |t| t.to_string()),
            ),
            ("deadline_at", spec.deadline_at.to_string()),
            (
                "test_note",
                if test {
                    "\nThis is a test run: writes are recorded only and change nothing in Wrapt.\n"
                        .to_owned()
                } else {
                    String::new()
                },
            ),
            (
                "inputs",
                serde_json::to_string_pretty(&spec.inputs).unwrap_or_else(|_| "null".to_owned()),
            ),
            ("instructions", spec.instructions.clone()),
        ],
    )
}

impl Service {
    pub(crate) async fn create_loop_run_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        spec: LoopRunSpec,
    ) -> Result<Outcome, Failure> {
        if cx.actor().kind() != ActorKind::System {
            return rejected("only the system starts a loop-run thread");
        }
        if spec.run_ref.is_empty() || spec.run_ref.chars().count() > 100 {
            return rejected("the run reference must be 1 to 100 characters");
        }
        // Concurrent starts of one run take turns, so the second finds the first's thread.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(&spec.run_ref)
            .execute(&mut **tx)
            .await?;
        let existing: Option<i64> =
            sqlx::query_scalar("SELECT number FROM threads.thread WHERE loop_run_ref = $1")
                .bind(&spec.run_ref)
                .fetch_optional(&mut **tx)
                .await?;
        if let Some(number) = existing {
            return Ok(Ok(LoopRunThread {
                thread: format!("{PREFIX}-{number}"),
                created: false,
            }));
        }

        // The owner's own principal decides, never the system's.
        let owner = spec.owner.as_uuid();
        let Some(principal) = crate::view::owner_principal(&self.deps, owner).await? else {
            return rejected("the owner is not an active member");
        };
        if principal.role == Role::Guest {
            return rejected("a guest cannot own a loop run");
        }
        if !self.deps.settings.is_on(&ENABLED, &principal) {
            return not_available("Threads is off for the owner");
        }
        if crate::kill::is_frozen(tx, owner).await? {
            return rejected("the owner's agents are frozen");
        }
        if spec.agent == ThreadAgent::Codex && !self.deps.settings.get(&CODEX_ENABLED) {
            return not_available("Codex is off");
        }
        let Ok(model) = model_for(spec.agent, spec.model.as_deref()) else {
            return rejected("that model is not available for the agent");
        };

        // The machine spec (D4).
        let machine = if spec.machine.is_null() {
            MachineSpec {
                size: None,
                _project: None,
                branch: None,
                repos: Vec::new(),
                image_channel: None,
            }
        } else {
            match serde_json::from_value::<MachineSpec>(spec.machine.clone()) {
                Ok(m) => m,
                Err(_) => return rejected("the machine spec is not valid"),
            }
        };
        let size = machine.size.unwrap_or(DEFAULT_SIZE);
        if size == SandboxSize::S16x64 && principal.role != Role::Admin {
            return rejected("the largest size is for administrators");
        }
        // The project the run starts in (ADR-0112): the loop's own project (`spec.project`) when
        // the run carries one, otherwise the owner's only project. A stored version's
        // `machine.project` is ignored whenever it is present, whether it resolves or not (PJ8e,
        // ADR-0112 "In N+2 `machine.project` is ignored"); Loops records the warning in the run
        // log. The repos are the project's bindings, copied like a thread's, and only for the
        // loop's own project.
        // The repos the thread gets, in order: `(repo, branch to use, base branch)`.
        let mut plan: Vec<(String, Option<String>, String)> = Vec::new();
        let project_id;
        let legacy_repos = !machine.repos.is_empty();
        if legacy_repos && spec.project.is_some() {
            return rejected("name a project or repos, not both");
        }
        if !legacy_repos {
            if machine.branch.as_deref().is_some_and(|b| !valid_branch(b)) {
                return rejected("that is not a valid branch name");
            }
            // The repos are copied only when the loop names a project: a run without one still
            // belongs to the owner's project but checks out nothing, as it did before projects.
            let copy_repos = spec.project.is_some();
            if machine.branch.is_some() && !copy_repos {
                return rejected("a branch needs a project");
            }
            let asked = spec.project.map(|p| p.to_string());
            // The owner's own principal decides, never the system's.
            match self.project_for(&principal, asked.as_deref(), true).await {
                Ok(found) => {
                    if copy_repos {
                        match self.project_repos(&found).await {
                            Ok(repos) => {
                                for r in repos {
                                    plan.push((r.repo, machine.branch.clone(), r.base_branch));
                                }
                            }
                            Err(ThreadsError::Invalid(_)) => {
                                return rejected("a repo of the project is no longer allowed");
                            }
                            Err(e) => return Err(e.into()),
                        }
                    }
                    project_id = Some(found.project.id.as_uuid());
                }
                Err(
                    ThreadsError::Invalid(_)
                    | ThreadsError::ProjectArchived
                    | ThreadsError::ProjectRequired
                    | ThreadsError::ProjectModuleDisabled
                    | ThreadsError::NotFound,
                ) => return rejected("the project is not available"),
                Err(e) => return Err(e.into()),
            }
        } else {
            if machine.branch.is_some() {
                return rejected("a branch needs a project");
            }
            if machine.repos.len() > MAX_REPOS {
                return rejected("at most ten repositories");
            }
            let mut seen = BTreeSet::new();
            for r in &machine.repos {
                // The allow-list only: discovery (OV4h) never widens what a loop may name.
                if !self.deps.repos.contains(&r.repo) || !seen.insert(r.repo.clone()) {
                    return rejected("choose a configured repository, once");
                }
                for branch in [&r.branch, &r.base_branch].into_iter().flatten() {
                    if !valid_branch(branch) {
                        return rejected("that is not a valid branch name");
                    }
                }
                plan.push((
                    r.repo.clone(),
                    r.branch.clone(),
                    r.base_branch.clone().unwrap_or_else(|| "main".to_owned()),
                ));
            }
            // A run without a project belongs to the first project (ADR-0112 "Off means
            // identical").
            project_id = Some(wrapt_projects_api::DEFAULT_PROJECT_ID);
        }
        if spec.skills.len() > MAX_SKILLS
            || spec
                .skills
                .iter()
                .any(|s| s.is_empty() || s.chars().count() > MAX_SKILL_LEN)
        {
            return rejected("the skills are not valid");
        }
        // A name that is a live library skill is pinned like a thread's skills; any other name
        // is an image name checked as before (ADR-0094 decision 11).
        let (library, _) = super::skillset::partition_live(tx, &spec.skills).await?;
        if library.len() > super::skillset::MAX_SKILLS {
            return rejected("a run takes at most 20 library skills");
        }
        // Every class the run's grant carries classifies its thread (threads-ux-v2 D5, D9): no
        // one-class limit.
        let mut classes = BTreeSet::new();
        for text in &spec.data_classes {
            let Ok(class) = text.parse::<DataClass>() else {
                return rejected("unknown data class");
            };
            classes.insert(class);
        }
        let classes: Vec<DataClass> = classes.into_iter().collect();

        // The "no seat exists" state: no bucket could ever serve the owner. A busy bucket queues.
        if let Some(provider) = crate::pool::provider_for(spec.agent, &model)
            && !self
                .deps
                .leases
                .seat_exists(tx, spec.owner, provider)
                .await?
        {
            return not_available("no capacity bucket can serve the owner");
        }

        // The row, its key and its ACL: private to the owner.
        let id = Uuid::now_v7();
        let members = [owner];
        let acl = compute(&AclInput {
            private: true,
            classes: &classes,
            source_principals: None,
            members: &members,
            guests: &[],
            // The owner holds every class the run carries (Loops issues only held classes).
            holders: &members,
            reaching: &[],
        });
        let title = spec.run_ref.clone();
        let key = self
            .deps
            .graph
            .register_entity_with_classes_in_project(
                tx,
                NewEntity {
                    id,
                    prefix: PREFIX,
                    title: title.clone(),
                    chip_state: Some(ThreadStatus::Queued.as_str().to_owned()),
                    acl: acl.to_graph(),
                },
                acl.class_set(),
                project_id,
            )
            .await?;
        let number = i64::try_from(key.number()).map_err(unavailable)?;
        let via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        let now = cx.now();
        let goal = format!(
            "Loop run {} \u{b7} version {} \u{b7} {}",
            spec.run_ref, spec.version, spec.trigger_kind
        );
        let run = json!({
            "loop_key": spec.loop_key,
            "version": spec.version,
            "mode": spec.mode,
            "trigger_kind": spec.trigger_kind,
            "trigger_key": spec.trigger_key,
            "scopes": spec.scopes,
            "toolsets": spec.toolsets,
            "data_classes": spec.data_classes,
            "integrations": spec.integrations,
            "tools": spec.tools,
            "policies": spec.policies,
            "skills": spec.skills,
            "deadline_at": spec.deadline_at,
            "first_input_seq": null,
            "session_started": false,
        });
        sqlx::query(
            "INSERT INTO threads.thread (id, number, visibility, acl_principals, data_class, created_at, updated_at,
                created_by, updated_by, created_via, updated_via, kind, title, goal, owner_id, status, agent, model,
                autonomy, driver, agent_session_id, size, image_channel, open_web, private,
                classes, queue_entered_at, last_activity_at, loop_run_ref, loop_run, platform_project_id)
             VALUES ($1, $2, $3, $4, $5, $6, $6, $7, $7, $8, $8, 'loop_run', $9, $10, $7, 'queued', $11, $12,
                'autonomous', 'chat', $13, $14, $15, false, true, $16, $6, $6, $17, $18, $19)",
        )
        .bind(id)
        .bind(number)
        .bind(acl.visibility.as_str())
        .bind(&acl.principals)
        .bind(acl.data_class.map(|c| c.to_string()))
        .bind(now)
        .bind(owner)
        .bind(via)
        .bind(&title)
        .bind(&goal)
        .bind(spec.agent.as_str())
        .bind(&model)
        .bind((spec.agent == ThreadAgent::Claude).then(Uuid::now_v7))
        .bind(size.as_str())
        .bind(machine.image_channel.unwrap_or(ImageChannel::Stable).as_str())
        .bind(acl.classes.iter().map(|c| c.as_str().to_owned()).collect::<Vec<String>>())
        .bind(&spec.run_ref)
        .bind(&run)
        .bind(project_id)
        .execute(&mut **tx)
        .await?;
        super::skillset::pin(tx, id, &library).await?;
        sqlx::query(
            "INSERT INTO threads.thread_member (thread_id, user_id, role, added_by, added_at)
             VALUES ($1, $2, 'owner', $2, $3)",
        )
        .bind(id)
        .bind(owner)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        let branch_base = format!("th-{number}");
        let branch_slug = slug(&title, 40);
        for (repo, named, base_branch) in &plan {
            let (branch, created) = match named {
                Some(b) => (b.clone(), false),
                None if branch_slug.is_empty() => (branch_base.clone(), true),
                None => (format!("{branch_base}/{branch_slug}"), true),
            };
            sqlx::query(
                "INSERT INTO threads.thread_repo (thread_id, repo, branch, base_branch, created_branch)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(id)
            .bind(repo)
            .bind(branch)
            .bind(base_branch)
            .bind(created)
            .execute(&mut **tx)
            .await?;
        }

        // The first input: the run prompt is the first chat message and is marked
        // pending. It becomes a driver command when admission allocates a generation.
        let prompt = render_prompt(&spec);
        let first = chat::append(
            tx,
            id,
            number,
            0,
            NewChatEvent {
                parent: None,
                event_id: Uuid::now_v7(),
                at: now,
                turn: None,
                origin: EventOrigin::System,
                kind: EventKind::MessageUser.as_str().to_owned(),
                data: json!({"text": prompt, "by": spec.run_ref, "refs": []}),
            },
        )
        .await?;
        sqlx::query(
            "UPDATE threads.thread
             SET loop_run = jsonb_set(loop_run, '{first_input_seq}', to_jsonb($2::bigint)),
                 first_input_seq = $2
             WHERE id = $1",
        )
        .bind(id)
        .bind(first.seq)
        .execute(&mut **tx)
        .await?;

        let mut row = repo::read_system(tx, repo::Which::Id(id), true).await?;
        self.emit(
            tx,
            &row,
            "threads.thread.created",
            &ThreadCreatedV2 {
                number,
                title: row.title.clone(),
                kind: ThreadKind::LoopRun,
                agent: spec.agent,
                model,
                owner_id: owner,
                task: None,
                status: ThreadStatus::Queued,
                private: true,
                // Every installed module: a run reads what its owner can (threads-ux-v2 D9).
                sources: EventDataSource::of(&self.deps.modules_for(false)),
                project_id,
            },
        )
        .await?;
        let extra = Extra {
            reason: "admitted",
            ..Extra::default()
        };
        self.admit_or_queue(tx, cx, &mut row, &extra).await?;
        Ok(Ok(LoopRunThread {
            thread: row.key(),
            created: true,
        }))
    }

    /// Queues the pending first input of a thread (a loop run's prompt, or the message an
    /// interactive thread was created with) as the agent's message, against the generation the
    /// caller just allocated. A no-op without one and once the agent has taken it.
    pub(crate) async fn enqueue_first_input(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &repo::ThreadRow,
    ) -> Result<(), Failure> {
        let Some(seq) = pending_first_input(tx, row.id).await? else {
            return Ok(());
        };
        // A text over `MAX_INLINE_BYTES` is stored as a `text_ref` blob (`chat::append`), as a
        // first message of 20,000 multibyte characters is (threads-composer TC3, Revision 4).
        let stored: Option<FirstInputRow> = sqlx::query_as(
            "SELECT e.payload ->> 'text', convert_from(b.content, 'UTF8'), e.payload -> 'refs',
                    (e.payload ->> 'plan')::boolean, e.payload -> 'attachments'
             FROM threads.event e
             LEFT JOIN threads.event_blob b
               ON b.thread_id = e.thread_id
              AND 'blob:' || b.id::text = e.payload ->> 'text_ref'
             WHERE e.thread_id = $1 AND e.seq = $2",
        )
        .bind(row.id)
        .bind(seq)
        .fetch_optional(&mut **tx)
        .await?;
        let Some((text, blob, refs, plan, attachments)) = stored else {
            tracing::error!(thread = %row.id, seq, "the thread's first input event is missing; nothing is sent");
            return Ok(());
        };
        let Some(text) = text.or(blob) else {
            tracing::error!(thread = %row.id, seq, "the thread's first input has no text and no text blob; nothing is sent");
            return Ok(());
        };
        let refs: Vec<String> = refs
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        // The files the message names, as the guest downloads them (threads-composer TC6).
        let attachments: Vec<wrapt_threads_api::internal::SendAttachment> = attachments
            .and_then(|v| {
                serde_json::from_value::<Vec<wrapt_threads_api::events::v1::Attachment>>(v).ok()
            })
            .unwrap_or_default()
            .into_iter()
            .filter_map(|a| {
                Some(wrapt_threads_api::internal::SendAttachment {
                    name: a.name,
                    file_id: a.file_id?,
                })
            })
            .collect();
        self.enqueue_body(
            tx,
            cx,
            row.id,
            &wrapt_threads_api::internal::DriverCommandBody::Send {
                text,
                refs,
                attachments,
                interrupt: false,
                // *Plan first* (TC5): the first message was stored with the flag.
                plan: plan.unwrap_or(false),
            },
        )
        .await?;
        self.behind_first_input(tx, row.id).await
    }
}

/// The first input event as stored: its text, the text blob, its refs, the *Plan first* flag and
/// the files it names (threads-composer TC6).
type FirstInputRow = (
    Option<String>,
    Option<String>,
    Option<Value>,
    Option<bool>,
    Option<Value>,
);

/// The seq of the thread's first input the agent has not taken yet: the column, else the loop
/// run's JSON key (the previous release wrote only that during a deploy); none once the session
/// started by either marker.
pub(crate) async fn pending_first_input(tx: &mut Tx, thread: Uuid) -> Result<Option<i64>, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT CASE
            WHEN session_started OR COALESCE((loop_run ->> 'session_started')::boolean, false) THEN NULL
            ELSE COALESCE(first_input_seq, (loop_run ->> 'first_input_seq')::bigint)
         END
         FROM threads.thread WHERE id = $1",
    )
    .bind(thread)
    .fetch_one(&mut **tx)
    .await?)
}

/// Marks that the agent's session has started: the first input was taken and later bindings
/// resume the session. Idempotent for every thread; a loop run's JSON keys follow
/// until a later release drops them (ADR-0003 contract step).
pub(crate) async fn mark_session_started(tx: &mut Tx, thread: Uuid) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE threads.thread
         SET session_started = true,
             first_input_seq = NULL,
             loop_run = CASE WHEN loop_run IS NULL THEN NULL
                 ELSE (loop_run - 'first_input_seq') || '{\"session_started\": true}'::jsonb END
         WHERE id = $1
           AND (NOT session_started
                OR (loop_run IS NOT NULL
                    AND (loop_run -> 'session_started') IS DISTINCT FROM 'true'::jsonb))",
    )
    .bind(thread)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The loop-run threads among `threads` that may not receive a credential of `provider`: a loop
/// run gets it only when `provider` is among the run's declared integrations, whatever the
/// repositories say. Interactive threads are not restricted.
pub(crate) async fn integration_blocked(
    tx: &mut Tx,
    threads: &[Uuid],
    provider: &str,
) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM threads.thread
         WHERE id = ANY($1) AND kind = 'loop_run'
           AND NOT jsonb_exists(COALESCE(loop_run -> 'integrations', '[]'::jsonb), $2)",
    )
    .bind(threads)
    .bind(provider)
    .fetch_all(&mut **tx)
    .await
}

/// The skills of a loop-run thread.
pub(crate) async fn skills_of(tx: &mut Tx, thread: Uuid) -> Result<Vec<String>, Failure> {
    let skills: Option<Value> =
        sqlx::query_scalar("SELECT loop_run -> 'skills' FROM threads.thread WHERE id = $1")
            .bind(thread)
            .fetch_one(&mut **tx)
            .await?;
    Ok(skills
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

/// Whether a thread's agent session has started: the column, or a loop run's JSON key.
pub(crate) async fn session_started(tx: &mut Tx, thread: Uuid) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT session_started OR COALESCE((loop_run ->> 'session_started')::boolean, false)
         FROM threads.thread WHERE id = $1",
    )
    .bind(thread)
    .fetch_one(&mut **tx)
    .await?)
}
