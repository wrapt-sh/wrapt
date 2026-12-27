//! Starting a thread (plan D3, D9, D14, D15; THR-FR-01, 02, 91).

use std::collections::BTreeMap;

use serde_json::json;
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::refs::{HumanKey, Prefix, Ref};
use wrapt_core::{
    Ctx, FieldError,
    principal::{DataClass, Role},
};
use wrapt_db::Tx;
use wrapt_graph::{
    Access, LinkDirection, LinkSource, LinksQuery, NewEntity, NewLink, ResolveState,
};
use wrapt_threads_api::internal::{
    CAPABILITY_ATTACHMENTS_V1, CAPABILITY_MODEL_CONTROLS_V1, CAPABILITY_OPENCODE_V1,
    CAPABILITY_PLAN_MODE_V1, CAPABILITY_RELAY_OPENCODE_V1, CAPABILITY_START_FROM_V1,
};
use wrapt_threads_api::{
    Autonomy, CreateThread, DEFAULT_SIZE, DataSource, EventDataSource, EventOrigin, ImageChannel,
    MessagePostedV1, MessageRole, PREFIX, SandboxSize, Thread, ThreadAgent, ThreadCreatedV2,
    ThreadKind, ThreadStatus, ThreadsError, events::v1::EventKind,
};

use super::catalog::Place;
use super::options::{AgentAccess, catalogs_in, configured_agent};
use super::transition::Extra;
use super::{Failure, Service, invalid, unavailable};
use crate::acl::{AclInput, compute};
use crate::chat::{self, NewChatEvent};
use crate::repo;

/// The most refs a thread starts with (the task's direct links are cut to fit).
const MAX_REFS: usize = 20;

/// Narrows the principals every restricted ref allowed; never widens.
pub(crate) fn narrow(current: &mut Option<Vec<Uuid>>, principals: &[Uuid], both: &[Uuid]) {
    match current {
        None => {
            let mut p = principals.to_vec();
            p.sort_unstable();
            p.dedup();
            *current = Some(p);
        }
        Some(existing) => {
            existing.retain(|p| principals.contains(p));
            existing.extend(both);
            existing.sort_unstable();
            existing.dedup();
        }
    }
}

/// Lowercase kebab slug of at most `max` characters.
pub(crate) fn slug(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            dash = false;
            out.push(c.to_ascii_lowercase());
        } else {
            dash = true;
        }
    }
    let cut: String = out.chars().take(max).collect();
    cut.trim_end_matches('-').to_owned()
}

/// The refusal of a model a catalog does not list.
pub(crate) const MODEL_UNAVAILABLE: &str = "That model is not available for the agent.";

/// The model a loop run's thread runs: the agent's default, or the one asked for when the image
/// catalog lists it (OS5b-1: loop runs run in the thread image; `service/catalog.rs`).
pub(crate) fn model_for(agent: ThreadAgent, asked: Option<&str>) -> Result<String, ThreadsError> {
    let catalog = super::catalog::image(agent);
    match asked {
        None => catalog.default_spec(),
        Some(id) => catalog.listed_model(id),
    }
    .map(|m| m.id.clone())
    .ok_or_else(|| invalid("/model", MODEL_UNAVAILABLE))
}

/// Why `agent` cannot run with `autonomy` (the create and patch refusal).
pub(crate) fn autonomy_refusal(agent: ThreadAgent, autonomy: Autonomy) -> &'static str {
    match (autonomy, agent) {
        (Autonomy::Auto, _) => "Approve for me is available only for Claude Code.",
        (_, ThreadAgent::Opencode) => "OpenCode runs with full access only.",
        _ => "Codex does not support asking before commands.",
    }
}

/// The vendor of an OpenCode model (`anthropic`, `openai`): its API-key account. A thread's model
/// changes only within its vendor, because the running agent holds only that vendor's key.
pub(crate) fn opencode_vendor(model: &str) -> &str {
    model.split_once('/').map_or(model, |(vendor, _)| vendor)
}

/// Whether `model` is one an OpenCode thread on `current` may go on with: a model of the same
/// vendor, and for a model server of this computer not one that runs elsewhere (`:cloud`, the
/// driver's `HOSTED`).
pub(crate) fn opencode_model_of(current: &str, model: &str) -> bool {
    let hosted = model.ends_with(":cloud") || model.ends_with("-cloud");
    model.len() <= 200
        && model.split_once('/').is_some_and(|(_, name)| {
            !name.is_empty() && !name.chars().any(|c| c.is_control() || c.is_whitespace())
        })
        && opencode_vendor(current) == opencode_vendor(model)
        && !(hosted && crate::pool::is_local_model(ThreadAgent::Opencode, model))
}

/// The refusal of a cross-vendor model change of an OpenCode thread.
pub(crate) const OPENCODE_CROSS_VENDOR: &str = "OpenCode cannot switch between Anthropic and OpenAI models in a thread. Start a new thread for the other model.";
/// The same refusal when one of the two is a local model (OS5d-1): it has no account to switch from or to.
pub(crate) const OPENCODE_CROSS_LOCAL: &str = "OpenCode cannot switch between a local model and an account's model in a thread. Start a new thread for the other model.";

pub(crate) fn valid_branch(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-'))
        && !name.starts_with(['-', '/', '.'])
        && !name.ends_with(['/', '.'])
        && !name.contains("..")
        && !name.contains("//")
}

/// A start branch's name (`CreateThread.base_branch`): [`valid_branch`] plus the
/// `git check-ref-format` rules it leaves out, no path component starting with `.` or ending
/// with `.lock`.
pub(crate) fn valid_start_from(name: &str) -> bool {
    valid_branch(name)
        && name
            .split('/')
            .all(|part| !part.starts_with('.') && !part.ends_with(".lock"))
}

/// The refusal of a start branch on a runner whose guests lack `start_from_v1` (E6).
pub(crate) const START_FROM_UNSUPPORTED: &str =
    "This runner's machine image cannot start from a branch; rebuild the thread image.";

/// The refusal of effort, fast mode or *Approve for me* on a runner whose guests last announced no
/// `model_controls_v1` (threads-composer E6).
pub(crate) const MODEL_CONTROLS_UNSUPPORTED: &str =
    "This runner's machine image cannot use this model setting; rebuild the thread image.";

/// The refusal of *Plan first* on a runner whose guests last announced no `plan_mode_v1`
/// (threads-composer E6).
pub(crate) const PLAN_MODE_UNSUPPORTED: &str =
    "This runner's machine image cannot plan first; rebuild the thread image.";

pub(crate) fn first_line(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    line.chars().take(80).collect::<String>().trim().to_owned()
}

/// The create failure of a runner whose software cannot carry OpenCode threads.
pub(crate) const OPENCODE_UNSUPPORTED: &str = "This runner's software is too old for OpenCode threads. Update the runner, or use Claude Code or Codex.";

/// The size a thread gets when the request names none: `threads.default_size`.
pub(crate) fn default_size(settings: &wrapt_settings::Settings) -> SandboxSize {
    settings
        .get(&crate::DEFAULT_SIZE_SETTING)
        .parse()
        .unwrap_or(DEFAULT_SIZE)
}

/// The `[[X]]` tokens of a message, once each, in order. Tokenized as the web composer's `refsOf`
/// does (`/\[\[([^\]\s]+)\]\]/g`): one or more characters that are neither `]` nor whitespace.
pub(crate) fn message_refs(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while let Some(found) = text[i..].find("[[") {
        let start = i + found + 2;
        let len: usize = text[start..]
            .chars()
            .take_while(|c| *c != ']' && !c.is_whitespace())
            .map(char::len_utf8)
            .sum();
        let end = start + len;
        if len > 0 && text[end..].starts_with("]]") {
            let token = &text[start..end];
            if !out.iter().any(|t| t == token) {
                out.push(token.to_owned());
            }
            i = end + 2;
        } else {
            i += found + 1;
        }
    }
    out
}

/// A readable entity attached at start.
struct Attached {
    entity_id: Uuid,
    reference: String,
    works_on: bool,
}

fn pointer_error(pointer: String, message: &str) -> ThreadsError {
    ThreadsError::Invalid(vec![FieldError::new(pointer, "invalid_value", message)])
}

impl Service {
    /// The repos a thread in `project` checks out: the project's `github_repo` bindings in the
    /// order they were bound, each at its base branch (ADR-0112 "A thread checks out every repo
    /// of its project"). The registry is read as the system principal: the caller's access to the
    /// project was decided by the resolver before this. Every repo is checked again against the
    /// allow-list, as it always was.
    ///
    /// # Errors
    /// `422` at `/project` when a bound repo is no longer allowed; `Unavailable`.
    pub(crate) async fn project_repos(
        &self,
        project: &wrapt_projects_api::ResolvedProject,
    ) -> Result<Vec<wrapt_threads_api::ProjectRepo>, ThreadsError> {
        let cx = Ctx::system("threads.project_repos", self.deps.clock.clone());
        let bindings = self
            .deps
            .bindings
            .list(&cx, project.project.id, Some("github_repo"))
            .await
            .map_err(unavailable)?;
        // The allow-list, or what a GitHub installation covers (one `covers` call for all).
        let names: Vec<&str> = bindings.iter().map(|b| b.external_id.as_str()).collect();
        let allowed = self.repos_allowed(&names).await?;
        let mut out = Vec::with_capacity(bindings.len());
        for b in bindings {
            if !allowed.contains(&b.external_id) {
                return Err(invalid(
                    "/project",
                    &format!("Repo {} is no longer allowed.", b.external_id),
                ));
            }
            let base_branch = b
                .config
                .get("base_branch")
                .and_then(serde_json::Value::as_str)
                .filter(|v| valid_branch(v))
                .unwrap_or("main")
                .to_owned();
            out.push(wrapt_threads_api::ProjectRepo {
                repo: b.external_id,
                base_branch,
            });
        }
        Ok(out)
    }

    /// Whether `project` binds any `github_repo` (the registry is read as the system principal).
    async fn guest_project_has_repos(
        &self,
        project: &wrapt_projects_api::ResolvedProject,
    ) -> Result<bool, ThreadsError> {
        let cx = Ctx::system("threads.guest_project", self.deps.clock.clone());
        let bindings = self
            .deps
            .bindings
            .list(&cx, project.project.id, Some("github_repo"))
            .await
            .map_err(unavailable)?;
        Ok(!bindings.is_empty())
    }

    pub(crate) async fn create_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        input: CreateThread,
    ) -> Result<Thread, Failure> {
        if super::is_agent(cx) {
            return Err(ThreadsError::Forbidden.into());
        }
        let principal = cx.principal();
        let owner = principal.user_id.as_uuid();
        let guest = principal.role == Role::Guest;
        // A thread has no repo choice or group any more (ADR-0112).
        if input.repos.is_some() {
            return Err(invalid(
                "/repos",
                "A thread checks out every repo of its project; edit the project's repos instead.",
            )
            .into());
        }
        if input.repo_group.is_some() {
            return Err(invalid("/repo_group", "Repo groups no longer exist.").into());
        }
        // The project (ADR-0112): reachable, Threads on, live; writing needs the caller's scopes.
        let project = self
            .project_for(principal, input.project.as_deref(), true)
            .await?;
        super::scope::authorize_start(principal, &project)?;
        // A guest never gets a repo checked out, so a project that binds repos is refused; one
        // that binds none starts (THR-FR-142).
        if guest && self.guest_project_has_repos(&project).await? {
            return Err(invalid("/project", "Guests cannot use this project.").into());
        }
        crate::kill::ensure_not_frozen(tx, owner).await?;

        // The runner profile first (OS4b, ADR-0117 section 5): where the thread runs decides its
        // default agent and the catalog its model is checked against (OS5b-1 D4, D5). A named one
        // must exist, be enabled and allow this person; with none named the project's, then the
        // instance's default must resolve, so a thread is refused up front
        // (`runner_unconfigured`) rather than queued.
        let project_id = project.project.id.as_uuid();
        let requested_runner = match input.runner.as_deref().filter(|r| !r.is_empty()) {
            Some(name) => match crate::runner::repo::get(tx, name, false).await? {
                Some(p) if p.retired_at.is_some() => {
                    return Err(ThreadsError::RunnerRetired.into());
                }
                Some(p) if p.enabled => {
                    if !p.allowed_for.permits(owner, principal.role == Role::Admin) {
                        return Err(ThreadsError::RunnerNotAllowed.into());
                    }
                    if !p.open() {
                        return Err(invalid(
                            "/runner",
                            &format!("{} is draining and takes no new threads.", p.name),
                        )
                        .into());
                    }
                    Some(p.name)
                }
                _ => return Err(invalid("/runner", "That runner is not available.").into()),
            },
            None => None,
        };
        let resolved = crate::runner::resolve::resolve(
            tx,
            &self.deps,
            requested_runner.as_deref(),
            Some(project_id),
        )
        .await?;
        // The project's and the instance's default answer to `allowed_for` too (OV4a D3).
        if requested_runner.is_none()
            && !crate::runner::repo::get(tx, &resolved, false)
                .await?
                .is_none_or(|p| p.allowed_for.permits(owner, principal.role == Role::Admin))
        {
            return Err(ThreadsError::RunnerNotAllowed.into());
        }

        // Agent, model, autonomy, size, image, keep-awake. The agent is the one asked for, else
        // the first this person can use where the thread runs (D4). One they cannot use is refused
        // with the reason the picker shows, rather than queued for an account that does not
        // exist (D5); busy and cooling accounts still queue.
        let place = super::catalog::place_of_runner(tx, &resolved).await?;
        let access = self.access(tx, principal).await?;
        let host_rows = if place == Place::Host {
            super::catalog::host_rows(tx).await?
        } else {
            BTreeMap::new()
        };
        let agent = input.agent.unwrap_or_else(|| {
            AgentAccess::default_agent(configured_agent(&self.deps.settings), |a| {
                access.unavailable_in(a, place, &host_rows).is_none()
            })
        });
        // A local model first: elsewhere no account would help (OS5d-1 D4).
        if place != Place::Host
            && let Some(model) = input.model.as_deref()
            && crate::pool::is_local_model(agent, model)
        {
            return Err(invalid("/model", crate::pool::LOCAL_MODEL_ELSEWHERE).into());
        }
        if let Some(unavailable) = access.unavailable_in(agent, place, &host_rows) {
            return Err(AgentAccess::refusal(&unavailable).into());
        }
        let catalogs = catalogs_in(place, &host_rows);
        let catalog = catalogs.get(&agent).cloned().unwrap_or_default();
        let model = match input.model.as_deref() {
            None => access.default_model(agent, &catalogs),
            Some(id) => catalog.listed_model(id).map(|m| m.id.clone()),
        }
        .ok_or_else(|| invalid("/model", MODEL_UNAVAILABLE))?;
        // OpenCode runs on its model's vendor's key, which the person must have (D3).
        if let Some(reason) = access.model_unavailable(agent, &model) {
            return Err(invalid("/model", &reason).into());
        }
        let autonomy = input.autonomy.unwrap_or(Autonomy::Autonomous);
        if !super::options::autonomy_of(agent).contains(&autonomy) {
            return Err(invalid("/autonomy", autonomy_refusal(agent, autonomy)).into());
        }
        let spec = catalog
            .listed_model(&model)
            .ok_or_else(|| invalid("/model", MODEL_UNAVAILABLE))?;
        if input.effort.is_some_and(|e| !spec.efforts.contains(&e)) {
            return Err(invalid("/effort", "That effort is not available for the model.").into());
        }
        if input.plan_first {
            if !super::options::plan_mode_of(agent) {
                return Err(invalid(
                    "/plan_first",
                    "Plan first is available only for Claude Code.",
                )
                .into());
            }
            if input.message.as_deref().is_none_or(|m| m.trim().is_empty()) {
                return Err(invalid("/plan_first", "Plan first needs a first message.").into());
            }
        }
        if input.fast && !spec.fast {
            return Err(invalid("/fast", "Fast mode is not available for the model.").into());
        }
        if input.fast && autonomy == Autonomy::Auto {
            return Err(invalid("/fast", "Fast mode cannot be used with Approve for me.").into());
        }
        let size = input
            .size
            .unwrap_or_else(|| default_size(&self.deps.settings));
        if size == SandboxSize::S16x64 && principal.role != Role::Admin {
            return Err(invalid("/size", "The largest size is for administrators.").into());
        }
        let image_channel = input.image_channel.unwrap_or(ImageChannel::Stable);
        let keep_awake_until = match input.keep_awake_hours {
            None | Some(0) => None,
            Some(h) if (1..=8).contains(&h) => Some(super::plus_hours(cx.now(), i64::from(h))),
            Some(_) => {
                return Err(invalid("/keep_awake_hours", "Keep awake for 1 to 8 hours.").into());
            }
        };

        // Every repo the project binds, at its base branch (ADR-0112); a guest gets none.
        if input.branch.as_deref().is_some_and(|b| !valid_branch(b)) {
            return Err(invalid("/branch", "That is not a valid branch name.").into());
        }
        // The branch a new branch starts from (TC3): never with an existing branch to work on.
        let start_from = match input.base_branch.as_deref() {
            None => None,
            Some(_) if input.branch.is_some() => {
                return Err(invalid(
                    "/base_branch",
                    "Name a branch to work on or a branch to start from, not both.",
                )
                .into());
            }
            Some(b) if !valid_start_from(b) => {
                return Err(invalid("/base_branch", "That is not a valid branch name.").into());
            }
            Some(b) => Some(b.to_owned()),
        };
        // A start branch needs guests that read it (E6): refused up front where the runner's
        // guests last announced no `start_from_v1`.
        if start_from.is_some()
            && !crate::runner::guest::supports(tx, &resolved, CAPABILITY_START_FROM_V1).await?
        {
            return Err(invalid("/base_branch", START_FROM_UNSUPPORTED).into());
        }
        // OpenCode needs a guest and a control plane that carry it (OS5c-1): refused up front
        // where the runner's latest machine record lacks either.
        if agent == ThreadAgent::Opencode
            && !(crate::runner::guest::supports(tx, &resolved, CAPABILITY_OPENCODE_V1).await?
                && crate::runner::guest::supports(tx, &resolved, CAPABILITY_RELAY_OPENCODE_V1)
                    .await?)
        {
            return Err(invalid("/agent", OPENCODE_UNSUPPORTED).into());
        }
        // Model settings need guests that read them (E6): refused up front where the runner's
        // guests last announced no `model_controls_v1`.
        if (autonomy == Autonomy::Auto || input.effort.is_some() || input.fast)
            && !crate::runner::guest::supports(tx, &resolved, CAPABILITY_MODEL_CONTROLS_V1).await?
        {
            let field = if autonomy == Autonomy::Auto {
                "/autonomy"
            } else if input.fast {
                "/fast"
            } else {
                "/effort"
            };
            return Err(invalid(field, MODEL_CONTROLS_UNSUPPORTED).into());
        }
        if input.plan_first
            && !crate::runner::guest::supports(tx, &resolved, CAPABILITY_PLAN_MODE_V1).await?
        {
            return Err(invalid("/plan_first", PLAN_MODE_UNSUPPORTED).into());
        }
        // A held first message waits for files, which the guests must take (E6).
        if input.hold_first_input
            && !crate::runner::guest::supports(tx, &resolved, CAPABILITY_ATTACHMENTS_V1).await?
        {
            return Err(invalid("/hold_first_input", crate::attachments::MACHINE_TOO_OLD).into());
        }
        let repos = if guest {
            Vec::new()
        } else {
            self.project_repos(&project).await?
        };

        // The library skills the thread pins (ADR-0094 decision 7): the request's, else the
        // project's skillset.
        // A guest never receives library files (ADR-0094): it may not pick any, and gets none.
        let skills = match &input.skills {
            Some(names) if guest && !names.is_empty() => {
                return Err(ThreadsError::Forbidden.into());
            }
            _ if guest => Vec::new(),
            Some(names) => super::skillset::resolve_names(tx, names).await?,
            None => super::skillset::project_pinned(tx, project_id).await?,
        };
        let skills_builtins = match input.include_builtins {
            Some(v) => v,
            None => {
                super::skillset::setting(tx, project_id)
                    .await?
                    .include_builtins
            }
        };

        // The classes the thread starts with: every restricted class its starter holds, never
        // `secrets` (plan D5); a guest holds none.
        let mut classes: Vec<DataClass> = if guest {
            Vec::new()
        } else {
            wrapt_authz::effective_classes(principal)
                .iter()
                .filter(|c| *c != DataClass::Secrets)
                .collect()
        };
        let modules: Vec<DataSource> = self.deps.modules_for(guest);

        // Task, goal and title.
        let mut attached: Vec<Attached> = Vec::new();
        let mut task_title = None;
        let mut task_key = None;
        if let Some(text) = input.task.as_deref() {
            let unavailable_task = || pointer_error("/task".into(), "The task is not available.");
            let key: HumanKey = text.parse().map_err(|_| unavailable_task())?;
            if key.prefix() != Prefix::new("T") || key.to_string() != text {
                return Err(unavailable_task().into());
            }
            let reference: Ref = text.parse().map_err(|_| unavailable_task())?;
            let resolved = self
                .deps
                .graph
                .resolve_one(tx, principal, &reference)
                .await?;
            let (Some(id), true) = (
                resolved.id,
                matches!(resolved.state, ResolveState::Active)
                    && resolved.module.as_deref() == Some("tasks"),
            ) else {
                return Err(unavailable_task().into());
            };
            task_title = resolved.title.clone();
            task_key = Some(text.to_owned());
            attached.push(Attached {
                entity_id: id,
                reference: text.to_owned(),
                works_on: true,
            });
            // The task's direct links become context (THR-FR-02).
            let links = self
                .deps
                .graph
                .links(
                    tx,
                    principal,
                    id,
                    &LinksQuery {
                        direction: LinkDirection::Both,
                        limit: u32::try_from(MAX_REFS).unwrap_or(20),
                        ..LinksQuery::default()
                    },
                )
                .await?;
            for item in links.items {
                if attached.iter().any(|a| a.entity_id == item.other.id) {
                    continue;
                }
                if matches!(item.other.state, wrapt_graph::EntityState::Active) {
                    attached.push(Attached {
                        entity_id: item.other.id,
                        reference: item.other.canonical_ref.to_string(),
                        works_on: false,
                    });
                }
            }
            attached.truncate(MAX_REFS);
        }
        for (i, text) in input.context.iter().enumerate() {
            let bad = || pointer_error(format!("/context/{i}"), "That entity is not available.");
            let reference: Ref = text.parse().map_err(|_| bad())?;
            let resolved = self
                .deps
                .graph
                .resolve_one(tx, principal, &reference)
                .await?;
            let (Some(id), true) = (
                resolved.id,
                matches!(
                    resolved.state,
                    ResolveState::Active | ResolveState::Archived
                ),
            ) else {
                return Err(bad().into());
            };
            if attached.iter().any(|a| a.entity_id == id) {
                continue;
            }
            let canonical = resolved
                .canonical_ref
                .map_or_else(|| text.clone(), |r| r.to_string());
            attached.push(Attached {
                entity_id: id,
                reference: canonical,
                works_on: false,
            });
        }

        if input.hold_first_input && input.message.is_none() {
            return Err(invalid(
                "/hold_first_input",
                "Holding the first message needs a message.",
            )
            .into());
        }
        // The first message (E3): the thread's first turn; it stands for the goal.
        let message: Option<(String, Vec<String>)> = match input.message.as_deref() {
            None => None,
            Some(_) if input.goal.is_some() => {
                return Err(invalid("/message", "Send `message` or `goal`, not both.").into());
            }
            Some(m) => {
                let m = m.trim();
                if m.is_empty() || m.chars().count() > super::chat::MAX_TEXT {
                    return Err(
                        invalid("/message", "The message must be 1 to 20,000 characters.").into(),
                    );
                }
                // A `[[…]]` that is not an entity key (pasted code such as `df[["col"]]`) is
                // plain text: it is neither a ref nor counted toward the 20.
                let refs: Vec<String> = message_refs(m)
                    .into_iter()
                    .filter(|r| super::chat::ref_ok(r))
                    .collect();
                if refs.len() > 20 {
                    return Err(
                        invalid("/message", "Up to 20 entity keys such as [[T-205]].").into(),
                    );
                }
                Some((m.to_owned(), refs))
            }
        };
        let goal = match &message {
            Some((m, _)) => m.clone(),
            None => input
                .goal
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .to_owned(),
        };
        if goal.len() > 102_400 {
            return Err(invalid("/goal", "The goal must be at most 100 KiB.").into());
        }
        // No goal and no task: the thread starts untitled and the first message names it (D7).
        let untitled =
            message.is_none() && goal.is_empty() && task_title.is_none() && input.title.is_none();
        let goal = if goal.is_empty() {
            task_title.clone().unwrap_or_default()
        } else {
            goal
        };
        let title = match input.title.as_deref() {
            Some(t) => {
                let t = t.trim();
                if t.is_empty() || t.chars().count() > 255 {
                    return Err(invalid("/title", "The title must be 1 to 255 characters.").into());
                }
                t.to_owned()
            }
            None if untitled => "New thread".to_owned(),
            // One rule (PRD-04 THR-FR-01; threads-composer TC3, Revision 4): an explicit title,
            // else the message's first line, else the task's title, else the goal's first line.
            None => match &message {
                Some((m, _)) => first_line(m),
                None => task_title.clone().unwrap_or_else(|| first_line(&goal)),
            },
        };

        // What the refs allow: source restrictions narrow, classes merge (plan D9).
        let ids: Vec<Uuid> = attached.iter().map(|a| a.entity_id).collect();
        let acls = self.deps.graph.entity_acl(tx, principal, &ids).await?;
        let mut source_principals: Option<Vec<Uuid>> = None;
        for a in &attached {
            let Some(entity) = acls.get(&a.entity_id) else {
                return Err(
                    pointer_error("/context".into(), "That entity is not available.").into(),
                );
            };
            if entity.acl.visibility == Visibility::Restricted {
                // The owner reads every one of them: the resolver has just said so.
                narrow(&mut source_principals, &entity.acl.principals, &[owner]);
            }
            // The ref's whole class set joins the thread's (a multi-class thread as a ref).
            for class in entity.classes.iter() {
                if !classes.contains(&class) {
                    classes.push(class);
                }
            }
        }

        // The row, its key and its ACL.
        let id = Uuid::now_v7();
        let members = [owner];
        classes.sort_unstable();
        classes.dedup();
        let acl = compute(&AclInput {
            private: input.private,
            classes: &classes,
            source_principals: source_principals.as_deref(),
            members: &members,
            guests: if guest { &members } else { &[] },
            // The owner holds every class they start with (the list above is their own).
            holders: &members,
            reaching: &members,
        });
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
                Some(project_id),
            )
            .await?;
        let number = i64::try_from(key.number()).map_err(unavailable)?;
        let via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        let now = cx.now();
        sqlx::query(
            "INSERT INTO threads.thread (id, number, visibility, acl_principals, data_class, created_at, updated_at,
                created_by, updated_by, created_via, updated_via, kind, title, goal, owner_id, status, agent, model,
                autonomy, driver, agent_session_id, size, image_channel, keep_awake_until, private,
                classes, source_principals, queue_entered_at, last_activity_at, platform_project_id, untitled, skills_builtins,
                requested_runner, effort, fast)
             VALUES ($1, $2, $3, $4, $5, $6, $6, $7, $7, $8, $8, 'interactive', $9, $10, $7, 'queued', $11, $12,
                $13, 'none', $14, $15, $16, $17, $18, $19, $20, $6, $6, $21, $22, $23, $24, $25, $26)",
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
        .bind(agent.as_str())
        .bind(&model)
        .bind(autonomy.as_str())
        .bind((agent == ThreadAgent::Claude).then(Uuid::now_v7))
        .bind(size.as_str())
        .bind(image_channel.as_str())
        .bind(keep_awake_until)
        .bind(input.private)
        .bind(acl.classes.iter().map(|c| c.as_str().to_owned()).collect::<Vec<String>>())
        .bind(&source_principals)
        .bind(project_id)
        .bind(untitled)
        .bind(skills_builtins)
        .bind(&requested_runner)
        .bind(input.effort.map(wrapt_threads_api::Effort::as_str))
        .bind(input.fast)
        .execute(&mut **tx)
        .await?;
        super::skillset::pin(tx, id, &skills).await?;
        sqlx::query(
            "INSERT INTO threads.thread_member (thread_id, user_id, role, added_by, added_at)
             VALUES ($1, $2, 'owner', $2, $3)",
        )
        .bind(id)
        .bind(owner)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        let branch_base = task_key
            .as_deref()
            .map_or_else(|| format!("th-{number}"), str::to_ascii_lowercase);
        let branch_slug = slug(task_title.as_deref().unwrap_or(&title), 40);
        for r in &repos {
            let (branch, created) = match &input.branch {
                Some(b) => (b.clone(), false),
                None if branch_slug.is_empty() => (branch_base.clone(), true),
                None => (format!("{branch_base}/{branch_slug}"), true),
            };
            sqlx::query(
                "INSERT INTO threads.thread_repo (thread_id, repo, branch, base_branch, created_branch, start_from)
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(id)
            .bind(&r.repo)
            .bind(branch)
            .bind(&r.base_branch)
            .bind(created)
            .bind(start_from.as_deref().filter(|_| created))
            .execute(&mut **tx)
            .await?;
        }
        for a in &attached {
            sqlx::query(
                "INSERT INTO threads.context_ref (id, thread_id, ref, entity_id, note, added_by, added_at)
                 VALUES ($1, $2, $3, $4, '', $5, $6)",
            )
            .bind(Uuid::now_v7())
            .bind(id)
            .bind(&a.reference)
            .bind(a.entity_id)
            .bind(owner)
            .bind(now)
            .execute(&mut **tx)
            .await?;
            self.deps
                .graph
                .link(
                    tx,
                    Access::Viewer(principal),
                    NewLink {
                        from: id,
                        to: a.entity_id,
                        kind: if a.works_on { "works_on" } else { "attached" }.to_owned(),
                        source: LinkSource::User,
                        anchor: None,
                    },
                )
                .await?;
        }

        // The first message is stored with the thread and sent at admission, as a loop run's
        // prompt is (E3); `post_message_in` is not used: it refuses queued threads and sends at
        // once.
        let first = match &message {
            // A held message is a draft on the row: no chat event, no first input, no
            // `threads.message.posted` until `first-input` (or the sweep) releases it.
            Some((text, _)) if input.hold_first_input => {
                // *Plan first* (TC5) waits with the draft: the release sends it as a plan turn.
                sqlx::query(
                    "UPDATE threads.thread SET first_input_draft = $2, first_input_plan = $3
                     WHERE id = $1",
                )
                .bind(id)
                .bind(text)
                .bind(input.plan_first)
                .execute(&mut **tx)
                .await?;
                None
            }
            Some((text, refs)) => {
                let stored = chat::append(
                    tx,
                    id,
                    number,
                    0,
                    NewChatEvent {
                        event_id: Uuid::now_v7(),
                        at: now,
                        turn: None,
                        origin: EventOrigin::Chat,
                        kind: EventKind::MessageUser.as_str().to_owned(),
                        data: if input.plan_first {
                            json!({"text": text, "by": owner, "refs": refs, "plan": true})
                        } else {
                            json!({"text": text, "by": owner, "refs": refs})
                        },
                        parent: None,
                    },
                )
                .await?;
                sqlx::query("UPDATE threads.thread SET first_input_seq = $2 WHERE id = $1")
                    .bind(id)
                    .bind(stored.seq)
                    .execute(&mut **tx)
                    .await?;
                Some(stored.seq)
            }
            None => None,
        };

        let mut row = repo::read_system(tx, repo::Which::Id(id), true).await?;
        self.emit(
            tx,
            &row,
            "threads.thread.created",
            &ThreadCreatedV2 {
                number,
                title: row.title.clone(),
                kind: ThreadKind::Interactive,
                agent,
                model,
                owner_id: owner,
                task: task_key,
                status: ThreadStatus::Queued,
                private: input.private,
                sources: EventDataSource::of(&modules),
                project_id: Some(project_id),
            },
        )
        .await?;
        if let Some(seq) = first {
            // After `created`, so consumers see the thread first.
            self.emit(
                tx,
                &row,
                "threads.message.posted",
                &MessagePostedV1 {
                    seq: u64::try_from(seq).map_err(unavailable)?,
                    role: MessageRole::User,
                    origin: EventOrigin::Chat,
                    by: Some(owner),
                },
            )
            .await?;
        }
        let extra = Extra {
            reason: "admitted",
            ..Extra::default()
        };
        self.admit_or_queue(tx, cx, &mut row, &extra).await?;
        self.detail(tx, cx, &row).await
    }
}
