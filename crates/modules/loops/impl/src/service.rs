//! The Loops service: authorization with `wrapt_authz`, reads and locks through the Content
//! predicate, and the graph, event and job writes in the writing transaction (guide §2 to §4,
//! §10). The run-side methods answer `NotImplemented` until the run engine exists.

use std::collections::BTreeMap;
use std::fmt::Display;

use async_trait::async_trait;
use serde_json::{Map, Value};
use uuid::Uuid;
use wrapt_authz::{
    Action, AuthzError, Resource, Visibility, require, require_admin, require_step_up,
};
use wrapt_core::actor::{ActorKind, AgentKind};
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, Principal, PrincipalKind, Role};
use wrapt_core::refs::Ref;
use wrapt_core::time::Timestamp;
use wrapt_core::{Actor, Ctx, FieldError, Version};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_graph::{Acl, EntityMetaPatch, NewEntity};
use wrapt_loops_api::{
    CreateLoop, EffectiveAccess, FieldChange, FreezeLoops, FreezeResult, ListLoops, ListRuns, Loop,
    LoopArchivedV1, LoopCreatedV1, LoopDetail, LoopPage, LoopPausedV2, LoopResumedV2, LoopStatus,
    LoopUpdatedV1, LoopVersion, LoopVersionPublishedV1, LoopsError, LoopsService, MAX_NAME, MODULE,
    PREFIX, PauseCause, PauseLoop, PreviewSchedule, PublishLoop, ReportRun, ReviewItem, Run,
    RunDetail, RunLogEntry, RunLoop, RunPage, SandboxOutcome, SaveDraft, TaskMode, TemplateInfo,
    UpdateLoop, VersionState, VersionSummary,
};

use crate::definition::{self, Resolved, Rights};
use crate::engine;
use crate::events::{
    LOOP_ARCHIVED, LOOP_CREATED, LOOP_PAUSED, LOOP_RESUMED, LOOP_UPDATED, LOOP_VERSION_PUBLISHED,
};
use crate::repo::{
    self, LOOP_COLS, LoopRow, LoopSet, NewLoop, PauseSet, Stamp, parse_key, push_visible,
};
use crate::templates;
use crate::{ENABLED, LoopsDeps, SCHEMA};

/// Logs `error` (never loop content) and answers `Unavailable`.
pub(crate) fn unavailable(error: impl Display) -> LoopsError {
    tracing::error!(error = %error, "loops store error");
    LoopsError::Unavailable
}

fn denied(error: AuthzError) -> LoopsError {
    match error {
        AuthzError::NotFound => LoopsError::NotFound,
        AuthzError::Forbidden(_) => LoopsError::Forbidden,
        AuthzError::StepUpRequired => LoopsError::StepUpRequired,
        AuthzError::InvalidIdentifier => unavailable(error),
    }
}

/// The loops service over the platform handles.
#[derive(Clone)]
pub(crate) struct Service {
    pub(crate) deps: LoopsDeps,
}

pub(crate) fn policy_of(row: &LoopRow) -> Result<(Visibility, Option<DataClass>), LoopsError> {
    let visibility = Visibility::parse(&row.visibility)
        .ok_or_else(|| unavailable("unknown stored visibility"))?;
    let data_class = row
        .data_class
        .as_deref()
        .map(str::parse::<DataClass>)
        .transpose()
        .map_err(unavailable)?;
    Ok((visibility, data_class))
}

/// Requires `action` on `row` under its own policy.
pub(crate) fn require_row(
    principal: &Principal,
    action: Action,
    row: &LoopRow,
) -> Result<(), LoopsError> {
    let (visibility, data_class) = policy_of(row)?;
    require(
        principal,
        action,
        &Resource {
            id: row.id,
            module: MODULE,
            visibility,
            acl_principals: &row.acl_principals,
            data_class,
        },
    )
    .map_err(denied)
}

/// A create (or a module-level read) targets a collection that exists: a caller who cannot reach
/// the module is `403`, not `404`.
fn require_module(
    principal: &Principal,
    action: Action,
    data_class: Option<DataClass>,
) -> Result<(), LoopsError> {
    require(
        principal,
        action,
        &Resource {
            id: Uuid::nil(),
            module: MODULE,
            visibility: Visibility::Org,
            acl_principals: &[],
            data_class,
        },
    )
    .map_err(|e| match e {
        AuthzError::NotFound => LoopsError::Forbidden,
        other => denied(other),
    })
}

/// The hash of a create request, for idempotent replays.
fn request_hash(input: &CreateLoop) -> Vec<u8> {
    use sha2::{Digest as _, Sha256};
    let text = serde_json::to_vec(input).unwrap_or_default();
    Sha256::digest(&text).to_vec()
}

pub(crate) fn is_agent(cx: &Ctx) -> bool {
    cx.principal().kind == PrincipalKind::Agent
        || cx.principal().plugin_id.is_some()
        || cx.actor().kind() == ActorKind::Agent
}

/// A run's own agent (it may only report its run).
pub(crate) fn is_run_agent(cx: &Ctx) -> bool {
    matches!(
        cx.actor(),
        Actor::Agent { agent, .. } if agent.kind == AgentKind::LoopRun
    )
}

pub(crate) fn is_admin(cx: &Ctx) -> bool {
    cx.principal().role == Role::Admin && !is_agent(cx)
}

pub(crate) fn stamp(cx: &Ctx) -> Result<Stamp, LoopsError> {
    Ok(Stamp {
        at: cx.now(),
        by: cx.actor().user_id().as_uuid(),
        via: serde_json::to_value(cx.actor()).map_err(unavailable)?,
    })
}

pub(crate) fn acl_snapshot(row: &LoopRow) -> Result<AclSnapshot, LoopsError> {
    let (visibility, data_class) = policy_of(row)?;
    Ok(AclSnapshot {
        // A loop the backfill has not reached has none: it is read as the first project.
        project_id: row.project_id,
        also_projects: Vec::new(),
        shared_projects: Vec::new(),
        contacts: Vec::new(),
        besides_contacts: None,
        data_classes: Vec::new(),
        visibility: match visibility {
            Visibility::Org => wrapt_events::Visibility::Org,
            Visibility::Restricted => wrapt_events::Visibility::Restricted,
        },
        principals: row.acl_principals.clone(),
        data_class: data_class.map(|c| c.as_str().to_owned()),
    })
}

fn field(pointer: &str, code: &str, message: &str) -> FieldError {
    FieldError::new(pointer, code, message)
}

/// A name is 1 to 200 characters and not blank; returns it trimmed.
fn check_name(name: &str) -> Result<&str, LoopsError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(LoopsError::Invalid(vec![field(
            "/name",
            "too_short",
            "The name must not be blank.",
        )]));
    }
    if trimmed.chars().count() > MAX_NAME {
        return Err(LoopsError::Invalid(vec![field(
            "/name",
            "too_long",
            "The name must be at most 200 characters.",
        )]));
    }
    Ok(trimmed)
}

/// A task reference is a key of the Tasks prefix, written as it prints.
fn check_task_ref(task_ref: &str) -> Result<(), LoopsError> {
    use std::str::FromStr;
    let ok = wrapt_core::refs::HumanKey::from_str(task_ref)
        .ok()
        .is_some_and(|k| k.prefix().as_str() == "T" && k.to_string() == task_ref);
    if ok {
        Ok(())
    } else {
        Err(LoopsError::Invalid(vec![field(
            "/task_ref",
            "invalid",
            "Must be a task key such as T-12.",
        )]))
    }
}

fn check_expected(row: &LoopRow, expected: Option<Version>, cx: &Ctx) -> Result<(), LoopsError> {
    if is_agent(cx) && expected.is_none() {
        return Err(LoopsError::PreconditionRequired);
    }
    if let Some(expected) = expected.filter(|e| *e != row.version) {
        let _ = expected;
        return Err(LoopsError::VersionConflict {
            current: row.version,
        });
    }
    Ok(())
}

impl Service {
    pub(crate) fn new(deps: LoopsDeps) -> Self {
        Self { deps }
    }

    /// The kill switch: every method calls this first.
    pub(crate) fn enabled(&self, cx: &Ctx) -> Result<(), LoopsError> {
        if self.deps.settings.is_on(&ENABLED, cx.principal()) {
            Ok(())
        } else {
            Err(LoopsError::Disabled)
        }
    }

    /// The trigger lines, pending reviews, 7-day run counts and runs in progress of the loops in `ids`, each query
    /// carrying the Content predicate for the caller.
    pub(crate) async fn list_extras(
        &self,
        cx: &Ctx,
        tx: &mut Tx,
        ids: &[Uuid],
    ) -> Result<repo::ListExtras, LoopsError> {
        self.enabled(cx)?;
        let principal = cx.principal();
        Ok(repo::ListExtras {
            triggers: repo::trigger_lines(tx, principal, ids).await?,
            pending: repo::pending_counts(tx, principal, ids).await?,
            runs_7d: repo::runs_7d_counts(tx, principal, ids, cx.now()).await?,
            running: repo::running_runs(tx, principal, ids).await?,
        })
    }

    pub(crate) async fn begin(&self, cx: &Ctx) -> Result<Tx, LoopsError> {
        Tx::begin(&self.deps.db, SCHEMA, cx)
            .await
            .map_err(unavailable)
    }

    /// Emits `event_type` about `row` (its version is the one after the change) in `tx`.
    async fn emit(
        &self,
        tx: &mut Tx,
        event_type: &str,
        row: &LoopRow,
        payload: &impl serde::Serialize,
    ) -> Result<(), LoopsError> {
        let reference: Ref = row.key().parse().map_err(unavailable)?;
        let subject = Subject {
            reference,
            id: row.id,
            version: Some(row.version),
        };
        let mut facets = Map::new();
        facets.insert("status".to_owned(), Value::String(row.status.clone()));
        facets.insert("owner".to_owned(), Value::String(row.owner_id.to_string()));
        if let Some(class) = &row.newest_class {
            facets.insert("class".to_owned(), Value::String(class.clone()));
        }
        let draft = EventDraft::new(event_type, subject, payload, acl_snapshot(row)?)
            .map_err(unavailable)?
            .facets(facets);
        self.deps
            .events
            .emit(tx, draft)
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    /// Enqueues `loops.sync_schedules` for the generation `row` now has, in `tx` (D2). The key
    /// makes a new generation always a new job, and the ordering key runs one at a time per loop.
    async fn enqueue_sync(&self, tx: &mut Tx, row: &LoopRow) -> Result<(), LoopsError> {
        let Some(jobs) = self.deps.jobs.get() else {
            // The reconciler finds a loop whose synced generation lags (D2).
            tracing::warn!(loop_ref = %row.key(), "no jobs handle; the schedule sync is left to the reconciler");
            return Ok(());
        };
        crate::jobs::enqueue_sync_job(&jobs, tx, row.id, row.schedule_generation)
            .await
            .map_err(unavailable)
    }

    /// Mirrors a change of status, name or class into the graph entity.
    async fn graph_meta(
        &self,
        tx: &mut Tx,
        before: &LoopRow,
        after: &LoopRow,
    ) -> Result<(), LoopsError> {
        let mut patch = EntityMetaPatch {
            title: None,
            chip_state: None,
            acl: None,
        };
        if before.name != after.name {
            patch.title = Some(after.name.clone());
        }
        if before.status != after.status {
            patch.chip_state = Some(Some(after.status.clone()));
        }
        if before.data_class != after.data_class {
            let (visibility, data_class) = policy_of(after)?;
            patch.acl = Some(Acl {
                visibility: match visibility {
                    Visibility::Org => Visibility::Org,
                    Visibility::Restricted => Visibility::Restricted,
                },
                principals: after.acl_principals.clone(),
                data_class,
            });
        }
        if patch.title.is_none() && patch.chip_state.is_none() && patch.acl.is_none() {
            return Ok(());
        }
        self.deps
            .graph
            .update_entity(tx, after.id, patch)
            .await
            .map_err(unavailable)
    }

    /// Locks the loop `key` for a write: the row is readable by the caller, the caller may
    /// write it and, unless `any_writer`, is its owner or an admin.
    async fn lock_for_write(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
    ) -> Result<LoopRow, LoopsError> {
        let which = parse_key(key).ok_or(LoopsError::NotFound)?;
        let row = repo::lock(tx, cx.principal(), which).await?;
        require_row(cx.principal(), Action::Write, &row)?;
        self.require_project_live(cx.principal(), row.project_id)
            .await?;
        Ok(row)
    }

    pub(crate) fn require_owner_or_admin(cx: &Ctx, row: &LoopRow) -> Result<(), LoopsError> {
        if is_admin(cx) || cx.principal().user_id.as_uuid() == row.owner_id {
            Ok(())
        } else {
            Err(LoopsError::NotOwner)
        }
    }

    /// Persons only: publish, pause, resume, archive (LOOP-FR-06).
    fn require_person(cx: &Ctx) -> Result<(), LoopsError> {
        if is_agent(cx) {
            Err(LoopsError::Forbidden)
        } else {
            Ok(())
        }
    }

    fn rights(cx: &Ctx, existing_create: bool) -> Rights {
        Rights {
            allow_task_create: is_admin(cx) || (existing_create && !is_agent(cx)),
            allow_event_trigger: is_admin(cx),
        }
    }

    /// What this deployment lacks to run `r`; `None` when it can run.
    pub(crate) fn unavailable_reason(&self, r: &Resolved) -> Option<String> {
        let caps = &self.deps.capabilities();
        if let Some(reference) = &r.template {
            let t = templates::find(reference)?;
            let missing = t.missing(caps, &|m| self.deps.module_enabled(m));
            let absent = t.not_installed(caps);
            let absent = if absent.is_empty() {
                String::new()
            } else {
                format!(" (not installed on this server: {})", absent.join(", "))
            };
            return (!missing.is_empty())
                .then(|| format!("template {} needs: {}{absent}", t.id(), missing.join(", ")));
        }
        match r.class {
            wrapt_loops_api::LoopClass::Agent if !caps.ai_configured => {
                Some("the agent class needs the AI service".to_owned())
            }
            wrapt_loops_api::LoopClass::Sandbox if !caps.sandbox_host => Some(
                self.deps
                    .host
                    .unavailable_reason()
                    .unwrap_or_else(|| "the sandbox class needs a sandbox host".to_owned()),
            ),
            _ => None,
        }
    }

    /// The plugin tool references of `r` against the catalog (PL8-4 D3): `InvalidDefinition`
    /// with every problem found. Reads the catalog only when the version names a plugin tool.
    /// The classes are those of `principal`, who would own the run.
    async fn check_plugin_tools(
        &self,
        cx: &Ctx,
        principal: &wrapt_core::principal::Principal,
        r: &Resolved,
        keep_unavailable: bool,
        project: Option<Uuid>,
    ) -> Result<(), LoopsError> {
        if crate::plugin_tools::declared(&r.definition).is_empty() {
            return Ok(());
        }
        let tools = self
            .deps
            .plugin_tools
            .tools(cx)
            .await
            .map_err(unavailable)?;
        let errors = crate::plugin_tools::check(
            &r.definition,
            &tools,
            principal,
            "/definition",
            keep_unavailable,
            project,
        );
        if errors.is_empty() {
            Ok(())
        } else {
            Err(LoopsError::InvalidDefinition(errors))
        }
    }

    /// The principal a run of the loop owned by `owner` would use: the caller's own when the
    /// caller owns it, else the owner's live principal from identity (an administrator edits
    /// another person's loop, but the loop runs with the owner's classes). A deactivated owner
    /// holds nothing.
    async fn owner_principal(
        &self,
        cx: &Ctx,
        owner: Uuid,
    ) -> Result<wrapt_core::principal::Principal, LoopsError> {
        if cx.principal().user_id.as_uuid() == owner {
            return Ok(cx.principal().clone());
        }
        let found = self
            .deps
            .identity
            .principal_for(UserId::from_uuid(owner), PrincipalKind::Session)
            .await
            .map_err(unavailable)?;
        Ok(found.unwrap_or_else(|| {
            Principal::new(
                UserId::from_uuid(owner),
                Role::Member,
                PrincipalKind::Session,
            )
        }))
    }

    /// A check that the user may own loops: active, not a guest, not the system.
    async fn check_owner(&self, user: UserId, pointer: &str) -> Result<(), LoopsError> {
        let found = self.deps.identity.user(user).await.map_err(unavailable)?;
        match found {
            Some(u)
                if !u.is_system
                    && u.status == wrapt_identity::UserStatus::Active
                    && u.role != Role::Guest =>
            {
                Ok(())
            }
            _ => Err(LoopsError::Invalid(vec![field(
                pointer,
                "invalid_owner",
                "Owners are active members or admins.",
            )])),
        }
    }

    async fn version_dto(
        &self,
        tx: &mut Tx,
        key: &str,
        id: Uuid,
    ) -> Result<LoopVersion, LoopsError> {
        let v = repo::version_by_id(tx, id).await?;
        let triggers = repo::triggers_of(tx, v.id).await?;
        v.into_dto(key, &triggers)
    }

    async fn detail_of(
        &self,
        tx: &mut Tx,
        row: LoopRow,
        now: Timestamp,
    ) -> Result<LoopDetail, LoopsError> {
        let key = row.key();
        let current = match row.current_version_id {
            Some(id) => Some(self.version_dto(tx, &key, id).await?),
            None => None,
        };
        let draft = match row.draft_version_id {
            Some(id) => Some(self.version_dto(tx, &key, id).await?),
            None => None,
        };
        let next_fires = if row.status == "active" {
            current
                .as_ref()
                .and_then(|v| {
                    v.definition.triggers.iter().find_map(|t| {
                        let cron = t.cron.as_deref()?;
                        wrapt_jobs::next_fires(cron, t.timezone.as_deref().unwrap_or("UTC"), now, 5)
                            .ok()
                    })
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let stats = repo::stats_of(tx, row.id, now).await?;
        Ok(LoopDetail {
            loop_: row.into_loop()?,
            current,
            draft,
            next_fires,
            stats,
        })
    }

    /// The newest stored `task_mode` of a loop (the draft's, else the current version's).
    async fn existing_task_mode_create(
        &self,
        tx: &mut Tx,
        row: &LoopRow,
    ) -> Result<bool, LoopsError> {
        let id = row.draft_version_id.or(row.current_version_id);
        let Some(id) = id else { return Ok(false) };
        let v = repo::version_by_id(tx, id).await?;
        Ok(v.task_mode == TaskMode::Create.as_str())
    }

    // ----- create / read -------------------------------------------------------------------

    #[tracing::instrument(skip_all)]
    async fn create_loop(
        &self,
        cx: &Ctx,
        input: CreateLoop,
        request_key: Option<&str>,
    ) -> Result<LoopDetail, LoopsError> {
        self.enabled(cx)?;
        let principal = cx.principal();
        require_module(principal, Action::Write, None)?;
        if principal.role == Role::Guest || is_run_agent(cx) {
            return Err(LoopsError::Forbidden);
        }
        // The project (ADR-0112): reachable, Loops on there, live; writing needs the caller's
        // scopes. Before anything of the request is judged, so a project the caller cannot reach
        // is `404` whatever else is wrong with the body.
        let project = self
            .project_for(principal, input.project.as_deref(), true)
            .await?;
        crate::scope::authorize_create(principal, &project)?;
        let project_id = project.project.id.as_uuid();
        let request_hash = request_key.map(|_| request_hash(&input));
        let name = check_name(&input.name)?.to_owned();
        if let Some(t) = &input.task_ref {
            check_task_ref(t)?;
        }
        let resolved = definition::resolve(
            input.definition,
            "/definition",
            Self::rights(cx, false),
            cx.now(),
        )?;
        require_module(principal, Action::Write, resolved.data_class)?;
        self.check_plugin_tools(
            cx,
            principal,
            &resolved,
            input.keep_unavailable_plugin_tools,
            Some(project_id),
        )
        .await?;
        let owner = cx.principal().user_id;

        let id = Uuid::now_v7();
        let version_id = Uuid::now_v7();
        let stamp = stamp(cx)?;
        let mut tx = self.begin(cx).await?;
        if let (Some(request_key), Some(hash)) = (request_key, &request_hash) {
            // A replay: the same user, the same key.
            if let Some((existing, stored)) =
                repo::loop_by_request_key(&mut tx, stamp.by, request_key)
                    .await
                    .map_err(unavailable)?
            {
                if stored.as_deref() != Some(hash.as_slice()) {
                    return Err(LoopsError::Conflict("idempotency_key_reused".to_owned()));
                }
                let row = repo::reload(&mut tx, existing).await?;
                require_row(principal, Action::Read, &row)?;
                return self.detail_of(&mut tx, row, cx.now()).await;
            }
        }
        let key = self
            .deps
            .graph
            .register_entity_with_classes_in_project(
                &mut tx,
                NewEntity {
                    id,
                    prefix: PREFIX,
                    title: name.clone(),
                    chip_state: Some(LoopStatus::Draft.as_str().to_owned()),
                    acl: Acl {
                        visibility: Visibility::Org,
                        principals: Vec::new(),
                        data_class: resolved.data_class,
                    },
                },
                resolved.data_class.into_iter().collect(),
                Some(project_id),
            )
            .await
            .map_err(unavailable)?;
        let number = i64::try_from(key.number()).map_err(unavailable)?;
        repo::insert_loop(
            &mut tx,
            &NewLoop {
                id,
                number,
                name: &name,
                owner_id: owner.as_uuid(),
                task_ref: input.task_ref.as_deref(),
                data_class: resolved.data_class.map(DataClass::as_str),
                draft_version_id: version_id,
                project_id,
            },
            &stamp,
        )
        .await
        .map_err(unavailable)?;
        if let (Some(request_key), Some(hash)) = (request_key, &request_hash) {
            repo::set_request_key(&mut tx, id, request_key, hash)
                .await
                .map_err(|error| match &error {
                    sqlx::Error::Database(db) if db.is_unique_violation() => LoopsError::Conflict(
                        "a request with this idempotency key is in progress".to_owned(),
                    ),
                    _ => unavailable(error),
                })?;
        }
        repo::insert_version(
            &mut tx,
            version_id,
            id,
            1,
            VersionState::Draft,
            &resolved,
            &stamp,
        )
        .await
        .map_err(unavailable)?;
        let row = repo::reload(&mut tx, id).await?;
        self.emit(
            &mut tx,
            LOOP_CREATED,
            &row,
            &LoopCreatedV1 {
                number,
                name,
                owner_id: owner.as_uuid(),
                class: resolved.class,
                template: resolved.template.clone(),
                task_ref: input.task_ref,
            },
        )
        .await?;
        let detail = self.detail_of(&mut tx, row, cx.now()).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(detail)
    }

    #[tracing::instrument(skip_all, fields(loop_ref = %key))]
    async fn get_loop(&self, cx: &Ctx, key: &str) -> Result<LoopDetail, LoopsError> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(LoopsError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let row = repo::read(&mut tx, cx.principal(), which).await?;
        require_row(cx.principal(), Action::Read, &row)?;
        self.detail_of(&mut tx, row, cx.now()).await
    }

    #[tracing::instrument(skip_all)]
    async fn list_loops(&self, cx: &Ctx, query: ListLoops) -> Result<LoopPage, LoopsError> {
        self.enabled(cx)?;
        let limit = query.limit.unwrap_or(50);
        if !(1..=100).contains(&limit) {
            return Err(LoopsError::Invalid(vec![field(
                "/limit",
                "out_of_range",
                "The limit is 1 to 100.",
            )]));
        }
        let after = query
            .cursor
            .as_deref()
            .map(|c| {
                c.parse::<i64>().map_err(|_| {
                    LoopsError::Invalid(vec![field("/cursor", "invalid", "Not a cursor.")])
                })
            })
            .transpose()?;
        let only = self
            .project_filter(cx.principal(), query.project.as_deref())
            .await?;
        let mut tx = self.begin(cx).await?;
        let mut qb = sqlx::QueryBuilder::<sqlx::Postgres>::new(format!(
            "SELECT {LOOP_COLS} FROM loops.loop l WHERE l.deleted_at IS NULL AND "
        ));
        push_visible(&mut qb, cx.principal())?;
        if let Some((project, _)) = only {
            qb.push(" AND l.project_id = ").push_bind(project);
        }
        if let Some(status) = query.status {
            qb.push(" AND l.status = ").push_bind(status.as_str());
        }
        if let Some(owner) = query.owner_id {
            qb.push(" AND l.owner_id = ").push_bind(owner.as_uuid());
        }
        if let Some(after) = after {
            qb.push(" AND l.number < ").push_bind(after);
        }
        qb.push(" ORDER BY l.number DESC LIMIT ")
            .push_bind(i64::from(limit) + 1);
        let rows = qb.build().fetch_all(&mut *tx).await.map_err(unavailable)?;
        let mut items = Vec::new();
        for r in &rows {
            items.push(repo::loop_row_of(r).map_err(unavailable)?);
        }
        let more = items.len() > usize::try_from(limit).unwrap_or(usize::MAX);
        items.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        let next_cursor = more
            .then(|| items.last().map(|r| r.number.to_string()))
            .flatten();
        Ok(LoopPage {
            items: items
                .into_iter()
                .map(LoopRow::into_loop)
                .collect::<Result<_, _>>()?,
            next_cursor,
        })
    }

    // ----- update / drafts -----------------------------------------------------------------

    #[tracing::instrument(skip_all, fields(loop_ref = %key))]
    async fn update_loop(
        &self,
        cx: &Ctx,
        key: &str,
        patch: UpdateLoop,
        expected: Option<Version>,
    ) -> Result<Loop, LoopsError> {
        self.enabled(cx)?;
        if is_agent(cx) {
            return Err(LoopsError::Forbidden);
        }
        let name = patch
            .name
            .as_deref()
            .map(check_name)
            .transpose()?
            .map(str::to_owned);
        if let Some(Some(t)) = &patch.task_ref {
            check_task_ref(t)?;
        }
        if let Some(owner) = patch.owner_id {
            if !is_admin(cx) {
                return Err(LoopsError::Forbidden);
            }
            self.check_owner(owner, "/owner_id").await?;
        }
        let mut tx = self.begin(cx).await?;
        let row = self.lock_for_write(&mut tx, cx, key).await?;
        Self::require_owner_or_admin(cx, &row)?;
        check_expected(&row, expected, cx)?;

        let mut set = LoopSet::default();
        let mut changes = BTreeMap::new();
        if let Some(n) = name.filter(|n| *n != row.name) {
            changes.insert(
                "name".to_owned(),
                FieldChange {
                    from: Some(row.name.clone()),
                    to: Some(n.clone()),
                },
            );
            set.name = Some(n);
        }
        if let Some(t) = patch.task_ref.filter(|t| *t != row.task_ref) {
            changes.insert(
                "task".to_owned(),
                FieldChange {
                    from: row.task_ref.clone(),
                    to: t.clone(),
                },
            );
            set.task_ref = Some(t);
        }
        if let Some(o) = patch.owner_id.filter(|o| o.as_uuid() != row.owner_id) {
            changes.insert(
                "owner".to_owned(),
                FieldChange {
                    from: Some(row.owner_id.to_string()),
                    to: Some(o.as_uuid().to_string()),
                },
            );
            set.owner_id = Some(o.as_uuid());
        }
        if changes.is_empty() {
            return row.into_loop();
        }
        repo::update_loop(&mut tx, row.id, &set, &stamp(cx)?)
            .await
            .map_err(unavailable)?;
        let after = repo::reload(&mut tx, row.id).await?;
        self.graph_meta(&mut tx, &row, &after).await?;
        self.emit(&mut tx, LOOP_UPDATED, &after, &LoopUpdatedV1 { changes })
            .await?;
        tx.commit().await.map_err(unavailable)?;
        after.into_loop()
    }

    #[tracing::instrument(skip_all, fields(loop_ref = %key))]
    pub(crate) async fn save_draft_version(
        &self,
        cx: &Ctx,
        key: &str,
        input: SaveDraft,
        expected: Option<Version>,
    ) -> Result<(LoopVersion, Version), LoopsError> {
        self.enabled(cx)?;
        if is_run_agent(cx) {
            return Err(LoopsError::Forbidden);
        }
        let mut tx = self.begin(cx).await?;
        let row = self.lock_for_write(&mut tx, cx, key).await?;
        Self::require_owner_or_admin(cx, &row)?;
        check_expected(&row, expected, cx)?;
        if row.status == LoopStatus::Archived.as_str() {
            return Err(LoopsError::LoopNotActive("archived".to_owned()));
        }
        let existing_create = self.existing_task_mode_create(&mut tx, &row).await?;
        let resolved = definition::resolve(
            input.definition,
            "/definition",
            Self::rights(cx, existing_create),
            cx.now(),
        )?;
        require_module(cx.principal(), Action::Write, resolved.data_class)?;
        let owner = self.owner_principal(cx, row.owner_id).await?;
        self.check_plugin_tools(
            cx,
            &owner,
            &resolved,
            input.keep_unavailable_plugin_tools,
            row.project_id,
        )
        .await?;
        let new_class = self
            .class_after_draft(&mut tx, cx, &row, resolved.data_class)
            .await?;

        let stamp = stamp(cx)?;
        // A draft that test runs were pinned to is history: it stays as `superseded` and the new
        // draft takes the next number. An untested draft is replaced in place.
        let (old_number, reuse_number) = match row.draft_version_id {
            Some(old) => {
                let old_row = repo::version_by_id(&mut tx, old).await?;
                if repo::version_has_runs(&mut tx, old).await? {
                    repo::mark_superseded(&mut tx, old)
                        .await
                        .map_err(unavailable)?;
                    (Some(old_row.version), false)
                } else {
                    repo::delete_version(&mut tx, old)
                        .await
                        .map_err(unavailable)?;
                    (Some(old_row.version), true)
                }
            }
            None => (None, false),
        };
        let number = match old_number {
            Some(n) if reuse_number => n,
            _ => repo::next_version_number(&mut tx, row.id).await?,
        };
        let version_id = Uuid::now_v7();
        repo::insert_version(
            &mut tx,
            version_id,
            row.id,
            number,
            VersionState::Draft,
            &resolved,
            &stamp,
        )
        .await
        .map_err(unavailable)?;
        repo::update_loop(
            &mut tx,
            row.id,
            &LoopSet {
                draft_version_id: Some(Some(version_id)),
                data_class: (new_class != row.data_class).then_some(new_class),
                ..LoopSet::default()
            },
            &stamp,
        )
        .await
        .map_err(unavailable)?;
        let after = repo::reload(&mut tx, row.id).await?;
        self.graph_meta(&mut tx, &row, &after).await?;
        let mut changes = BTreeMap::new();
        changes.insert(
            "draft_version".to_owned(),
            FieldChange {
                from: old_number.map(|n| n.to_string()),
                to: Some(number.to_string()),
            },
        );
        self.emit(&mut tx, LOOP_UPDATED, &after, &LoopUpdatedV1 { changes })
            .await?;
        let dto = self.version_dto(&mut tx, &after.key(), version_id).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok((dto, after.version))
    }

    async fn versions(&self, cx: &Ctx, key: &str) -> Result<Vec<VersionSummary>, LoopsError> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(LoopsError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let row = repo::read(&mut tx, cx.principal(), which).await?;
        require_row(cx.principal(), Action::Read, &row)?;
        repo::versions_of(&mut tx, row.id)
            .await?
            .iter()
            .map(repo::VersionSummaryRow::summary)
            .collect()
    }

    async fn version(&self, cx: &Ctx, key: &str, number: u32) -> Result<LoopVersion, LoopsError> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(LoopsError::NotFound)?;
        let n = i32::try_from(number).map_err(|_| LoopsError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let row = repo::read(&mut tx, cx.principal(), which).await?;
        require_row(cx.principal(), Action::Read, &row)?;
        let v = repo::version_by_number(&mut tx, row.id, n).await?;
        let triggers = repo::triggers_of(&mut tx, v.id).await?;
        // A version keeps the class it was written under, whatever the loop carries now (a
        // person may have published a class-free version over it): a reader without that class
        // does not get its definition.
        if let Some(class) = v.resolved(&triggers)?.data_class {
            let (visibility, _) = policy_of(&row)?;
            require(
                cx.principal(),
                Action::Read,
                &Resource {
                    id: row.id,
                    module: MODULE,
                    visibility,
                    acl_principals: &row.acl_principals,
                    data_class: Some(class),
                },
            )
            .map_err(denied)?;
        }
        v.into_dto(&row.key(), &triggers)
    }

    async fn access(&self, cx: &Ctx, key: &str) -> Result<EffectiveAccess, LoopsError> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(LoopsError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let row = repo::read(&mut tx, cx.principal(), which).await?;
        require_row(cx.principal(), Action::Read, &row)?;
        let id = row
            .draft_version_id
            .or(row.current_version_id)
            .ok_or(LoopsError::NotFound)?;
        let v = repo::version_by_id(&mut tx, id).await?;
        let triggers = repo::triggers_of(&mut tx, v.id).await?;
        let mut access = definition::effective_access(v.number(), &v.resolved(&triggers)?);
        // What a run of the loop's owner would hold now (D9); none for a deactivated owner.
        let owner = self
            .deps
            .identity
            .principal_for(UserId::from_uuid(row.owner_id), PrincipalKind::Session)
            .await
            .map_err(unavailable)?;
        if let Some(owner) = owner {
            access.classes = crate::engine::grant::run_classes(&owner, &v.definition(&triggers)?);
        }
        Ok(access)
    }

    // ----- lifecycle -----------------------------------------------------------------------

    #[tracing::instrument(skip_all, fields(loop_ref = %key))]
    async fn publish_loop(
        &self,
        cx: &Ctx,
        key: &str,
        input: PublishLoop,
        expected: Option<Version>,
    ) -> Result<Loop, LoopsError> {
        self.enabled(cx)?;
        Self::require_person(cx)?;
        let mut tx = self.begin(cx).await?;
        let row = self.lock_for_write(&mut tx, cx, key).await?;
        Self::require_owner_or_admin(cx, &row)?;
        check_expected(&row, expected, cx)?;
        if row.status == LoopStatus::Archived.as_str() {
            return Err(LoopsError::LoopNotActive("archived".to_owned()));
        }
        let draft_id = row
            .draft_version_id
            .ok_or_else(|| LoopsError::Conflict("there is no draft to publish".to_owned()))?;
        let draft = repo::version_by_id(&mut tx, draft_id).await?;
        let triggers = repo::triggers_of(&mut tx, draft.id).await?;
        let resolved = draft.resolved(&triggers)?;
        let access = definition::effective_access(draft.number(), &resolved);
        if access.digest != input.access_digest {
            return Err(LoopsError::AccessChanged);
        }
        if resolved.definition.instructions.trim().is_empty() {
            return Err(LoopsError::InvalidDefinition(vec![field(
                "/definition/instructions",
                "required",
                "Write the instructions before publishing.",
            )]));
        }
        if let Some(reason) = self.unavailable_reason(&resolved) {
            return Err(LoopsError::ClassUnavailable(reason));
        }
        // A reference kept while its plugin was away is refused here (PL8-4 D8).
        let owner = self.owner_principal(cx, row.owner_id).await?;
        self.check_plugin_tools(cx, &owner, &resolved, false, row.project_id)
            .await?;

        let stamp = stamp(cx)?;
        let previous = match row.current_version_id {
            Some(prev) => {
                let p = repo::version_by_id(&mut tx, prev).await?;
                repo::mark_superseded(&mut tx, prev)
                    .await
                    .map_err(unavailable)?;
                Some(p.number())
            }
            None => None,
        };
        repo::mark_published(&mut tx, draft_id, &stamp)
            .await
            .map_err(unavailable)?;
        let activated = row.status == LoopStatus::Draft.as_str();
        let data_class = resolved.data_class.map(|c| c.as_str().to_owned());
        if row.data_class.is_some() && data_class != row.data_class {
            // The published version's class replaces the loop's: that widens who can read it.
            require_row(cx.principal(), Action::Share, &row)?;
        }
        repo::update_loop(
            &mut tx,
            row.id,
            &LoopSet {
                status: activated.then_some(LoopStatus::Active),
                current_version_id: Some(Some(draft_id)),
                draft_version_id: Some(None),
                data_class: (data_class != row.data_class).then_some(data_class),
                bump_generation: true,
                ..LoopSet::default()
            },
            &stamp,
        )
        .await
        .map_err(unavailable)?;
        let after = repo::reload(&mut tx, row.id).await?;
        self.graph_meta(&mut tx, &row, &after).await?;
        self.emit(
            &mut tx,
            LOOP_VERSION_PUBLISHED,
            &after,
            &LoopVersionPublishedV1 {
                version: draft.number(),
                class: resolved.class,
                template: resolved.template.clone(),
                previous_version: previous,
                activated,
            },
        )
        .await?;
        self.enqueue_sync(&mut tx, &after).await?;
        tx.commit().await.map_err(unavailable)?;
        after.into_loop()
    }

    /// The class the loop row carries after a draft with `draft` was saved. The row's
    /// class is the ACL of the loop, its versions, its search document and its graph node, so it
    /// always covers the published version's content: while one is live, a draft never lowers
    /// the class below the published version's (it keeps the row's class, so the draft is read by
    /// holders of that class only), and v0's single data class cannot be switched to another one
    /// without leaking the live content to holders of the other. Removing or replacing an
    /// existing class changes who can read the loop, so it needs `Share`, which an agent never
    /// has (ADR-0009); that holds for a draft that asks for it as well as for a row that changes.
    /// Narrowing (no class to a class the actor may write) needs only the write
    /// check made by the caller.
    async fn class_after_draft(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &LoopRow,
        draft: Option<DataClass>,
    ) -> Result<Option<String>, LoopsError> {
        let draft = draft.map(|c| c.as_str().to_owned());
        let requested = draft.clone();
        let new = match row.current_version_id {
            None => draft,
            Some(current) => {
                let v = repo::version_by_id(tx, current).await?;
                let triggers = repo::triggers_of(tx, v.id).await?;
                let published = v
                    .resolved(&triggers)?
                    .data_class
                    .map(|c| c.as_str().to_owned());
                match (published, draft) {
                    (Some(p), Some(d)) if p != d => {
                        return Err(LoopsError::Invalid(vec![field(
                            "/definition/reads/data_classes",
                            "invalid",
                            "The published version is under another data class; a loop has one.",
                        )]));
                    }
                    (Some(p), _) => Some(p),
                    (None, d) => d,
                }
            }
        };
        // A draft that drops or replaces the loop's class asks for a wider audience even when the
        // row keeps the class until publish (the access digest a publisher confirms would show
        // it), so it is a share-level change either way.
        if row.data_class.is_some() && requested != row.data_class {
            require_row(cx.principal(), Action::Share, row)?;
        }
        Ok(new)
    }

    /// Pauses the locked, active `row` and emits the event; shared by pause and freeze.
    pub(crate) async fn apply_pause(
        &self,
        tx: &mut Tx,
        row: &LoopRow,
        cause: PauseCause,
        reason: Option<String>,
        cancel_running: bool,
        stamp: &Stamp,
    ) -> Result<LoopRow, LoopsError> {
        repo::update_loop(
            tx,
            row.id,
            &LoopSet {
                status: Some(LoopStatus::Paused),
                pause: Some(Some(PauseSet {
                    reason: reason.clone(),
                    cause,
                    at: stamp.at,
                    cancel_running,
                })),
                bump_generation: true,
                ..LoopSet::default()
            },
            stamp,
        )
        .await
        .map_err(unavailable)?;
        let after = repo::reload(tx, row.id).await?;
        self.graph_meta(tx, row, &after).await?;
        let alert_recipients = match after.current_version_id {
            Some(version) => repo::version_by_id(tx, version).await?.alert_recipients,
            None => Vec::new(),
        };
        self.emit(
            tx,
            LOOP_PAUSED,
            &after,
            &LoopPausedV2 {
                cause,
                reason,
                cancel_running,
                owner_id: Some(after.owner_id),
                alert_recipients,
            },
        )
        .await?;
        self.enqueue_sync(tx, &after).await?;
        Ok(after)
    }

    /// Resumes the locked, paused `row` and emits the event; shared by resume and unfreeze.
    async fn apply_resume(
        &self,
        tx: &mut Tx,
        row: &LoopRow,
        stamp: &Stamp,
    ) -> Result<LoopRow, LoopsError> {
        let previous_cause = row.pause_cause()?;
        repo::update_loop(
            tx,
            row.id,
            &LoopSet {
                status: Some(LoopStatus::Active),
                pause: Some(None),
                consecutive_failures: Some(0),
                bump_generation: true,
                ..LoopSet::default()
            },
            stamp,
        )
        .await
        .map_err(unavailable)?;
        let after = repo::reload(tx, row.id).await?;
        self.graph_meta(tx, row, &after).await?;
        self.emit(tx, LOOP_RESUMED, &after, &LoopResumedV2 { previous_cause })
            .await?;
        self.enqueue_sync(tx, &after).await?;
        Ok(after)
    }

    #[tracing::instrument(skip_all, fields(loop_ref = %key))]
    async fn pause_loop(
        &self,
        cx: &Ctx,
        key: &str,
        input: PauseLoop,
        expected: Option<Version>,
    ) -> Result<Loop, LoopsError> {
        self.enabled(cx)?;
        Self::require_person(cx)?;
        let reason = input.reason.trim().to_owned();
        if reason.is_empty() || reason.chars().count() > 500 {
            return Err(LoopsError::Invalid(vec![field(
                "/reason",
                "invalid",
                "A reason of 1 to 500 characters is required.",
            )]));
        }
        let mut tx = self.begin(cx).await?;
        let row = self.lock_for_write(&mut tx, cx, key).await?;
        Self::require_owner_or_admin(cx, &row)?;
        check_expected(&row, expected, cx)?;
        if row.status != LoopStatus::Active.as_str() {
            return Err(LoopsError::LoopNotActive(row.status.clone()));
        }
        let after = self
            .apply_pause(
                &mut tx,
                &row,
                PauseCause::Manual,
                Some(reason),
                input.cancel_running,
                &stamp(cx)?,
            )
            .await?;
        tx.commit().await.map_err(unavailable)?;
        if input.cancel_running {
            // After the commit: the workflows are cancelled in their own transactions. A crash
            // here is finished by the reconciler, which sees the pause that asked for it.
            let system = Ctx::system("loops", self.deps.clock.clone());
            if let Err(error) =
                engine::cancel_loop_runs(&self.deps, &system, after.id, after.updated_at).await
            {
                tracing::warn!(%error, "cancelling the runs of a paused loop failed; the reconciler retries");
            }
        }
        after.into_loop()
    }

    #[tracing::instrument(skip_all, fields(loop_ref = %key))]
    async fn resume_loop(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Loop, LoopsError> {
        self.enabled(cx)?;
        Self::require_person(cx)?;
        let mut tx = self.begin(cx).await?;
        let row = self.lock_for_write(&mut tx, cx, key).await?;
        Self::require_owner_or_admin(cx, &row)?;
        check_expected(&row, expected, cx)?;
        if row.status != LoopStatus::Paused.as_str() {
            return Err(LoopsError::LoopNotActive(row.status.clone()));
        }
        // A freeze is lifted by an admin (unfreeze), not by the loop's owner.
        if matches!(
            row.pause_cause()?,
            Some(PauseCause::Frozen | PauseCause::Moving)
        ) && !is_admin(cx)
        {
            return Err(LoopsError::Forbidden);
        }
        let after = self.apply_resume(&mut tx, &row, &stamp(cx)?).await?;
        tx.commit().await.map_err(unavailable)?;
        after.into_loop()
    }

    #[tracing::instrument(skip_all, fields(loop_ref = %key))]
    async fn archive_loop(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Loop, LoopsError> {
        self.enabled(cx)?;
        Self::require_person(cx)?;
        let mut tx = self.begin(cx).await?;
        let row = self.lock_for_write(&mut tx, cx, key).await?;
        Self::require_owner_or_admin(cx, &row)?;
        check_expected(&row, expected, cx)?;
        if row.status == LoopStatus::Archived.as_str() {
            return Err(LoopsError::LoopNotActive("archived".to_owned()));
        }
        let stamp = stamp(cx)?;
        repo::update_loop(
            &mut tx,
            row.id,
            &LoopSet {
                status: Some(LoopStatus::Archived),
                pause: Some(None),
                archived_at: Some(stamp.at),
                bump_generation: true,
                ..LoopSet::default()
            },
            &stamp,
        )
        .await
        .map_err(unavailable)?;
        let after = repo::reload(&mut tx, row.id).await?;
        self.deps
            .graph
            .archive(&mut tx, row.id)
            .await
            .map_err(unavailable)?;
        self.graph_meta(&mut tx, &row, &after).await?;
        self.emit(&mut tx, LOOP_ARCHIVED, &after, &LoopArchivedV1 {})
            .await?;
        self.enqueue_sync(&mut tx, &after).await?;
        tx.commit().await.map_err(unavailable)?;
        after.into_loop()
    }

    async fn freeze(&self, cx: &Ctx, input: FreezeLoops) -> Result<FreezeResult, LoopsError> {
        self.enabled(cx)?;
        require_admin(cx.principal()).map_err(denied)?;
        require_step_up(cx.principal(), cx.now()).map_err(denied)?;
        let reason = input
            .reason
            .map(|r| r.trim().to_owned())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| "Frozen by an admin".to_owned());
        if reason.chars().count() > 500 {
            return Err(LoopsError::Invalid(vec![field(
                "/reason",
                "too_long",
                "At most 500 characters.",
            )]));
        }
        self.pause_all_active(cx, PauseCause::Frozen, reason).await
    }

    /// Pauses every active loop with `cause`; shared by the freeze and the move's freeze.
    async fn pause_all_active(
        &self,
        cx: &Ctx,
        cause: PauseCause,
        reason: String,
    ) -> Result<FreezeResult, LoopsError> {
        let stamp = stamp(cx)?;
        let mut tx = self.begin(cx).await?;
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM loops.loop WHERE status = 'active' AND deleted_at IS NULL
             ORDER BY number FOR UPDATE",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        for id in &ids {
            let row = repo::reload(&mut tx, *id).await?;
            self.apply_pause(&mut tx, &row, cause, Some(reason.clone()), false, &stamp)
                .await?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(FreezeResult {
            changed: u32::try_from(ids.len()).unwrap_or(u32::MAX),
        })
    }

    async fn unfreeze(&self, cx: &Ctx) -> Result<FreezeResult, LoopsError> {
        self.enabled(cx)?;
        require_admin(cx.principal()).map_err(denied)?;
        require_step_up(cx.principal(), cx.now()).map_err(denied)?;
        self.resume_cause(cx, PauseCause::Frozen).await
    }

    /// Resumes only the loops paused with `cause`.
    async fn resume_cause(&self, cx: &Ctx, cause: PauseCause) -> Result<FreezeResult, LoopsError> {
        let stamp = stamp(cx)?;
        let mut tx = self.begin(cx).await?;
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM loops.loop
             WHERE status = 'paused' AND paused_cause = $1 AND deleted_at IS NULL
             ORDER BY number FOR UPDATE",
        )
        .bind(cause.as_str())
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        for id in &ids {
            let row = repo::reload(&mut tx, *id).await?;
            self.apply_resume(&mut tx, &row, &stamp).await?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(FreezeResult {
            changed: u32::try_from(ids.len()).unwrap_or(u32::MAX),
        })
    }

    fn template_list(&self, cx: &Ctx) -> Result<Vec<TemplateInfo>, LoopsError> {
        self.enabled(cx)?;
        require_module(cx.principal(), Action::Read, None)?;
        let caps = self.deps.capabilities();
        Ok(templates::listed()
            .iter()
            .filter(|t| t.is_offered(&caps))
            .map(|t| t.info(&caps, &|m| self.deps.module_enabled(m)))
            .collect())
    }

    fn preview(&self, cx: &Ctx, input: &PreviewSchedule) -> Result<Vec<Timestamp>, LoopsError> {
        self.enabled(cx)?;
        require_module(cx.principal(), Action::Read, None)?;
        let tz = input.timezone.as_deref().unwrap_or("UTC");
        wrapt_jobs::next_fires(&input.cron, tz, cx.now(), 5).map_err(|e| {
            let pointer = if wrapt_jobs::next_fires(&input.cron, "UTC", cx.now(), 1).is_ok() {
                "/timezone"
            } else {
                "/cron"
            };
            LoopsError::Invalid(vec![field(
                pointer,
                "invalid",
                &format!("Not a valid 5-field cron pattern with an IANA zone: {e}"),
            )])
        })
    }
}

#[async_trait]
impl LoopsService for Service {
    async fn create(&self, cx: &Ctx, input: CreateLoop) -> Result<LoopDetail, LoopsError> {
        self.create_loop(cx, input, None).await
    }

    async fn create_with_key(
        &self,
        cx: &Ctx,
        idempotency_key: &str,
        input: CreateLoop,
    ) -> Result<LoopDetail, LoopsError> {
        self.create_loop(cx, input, Some(idempotency_key)).await
    }

    async fn get(&self, cx: &Ctx, key: &str) -> Result<LoopDetail, LoopsError> {
        self.get_loop(cx, key).await
    }

    async fn list(&self, cx: &Ctx, query: ListLoops) -> Result<LoopPage, LoopsError> {
        self.list_loops(cx, query).await
    }

    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: UpdateLoop,
        expected: Option<Version>,
    ) -> Result<Loop, LoopsError> {
        self.update_loop(cx, key, patch, expected).await
    }

    async fn save_draft(
        &self,
        cx: &Ctx,
        key: &str,
        input: SaveDraft,
        expected: Option<Version>,
    ) -> Result<LoopVersion, LoopsError> {
        self.save_draft_version(cx, key, input, expected)
            .await
            .map(|(version, _)| version)
    }

    async fn list_versions(&self, cx: &Ctx, key: &str) -> Result<Vec<VersionSummary>, LoopsError> {
        self.versions(cx, key).await
    }

    async fn get_version(
        &self,
        cx: &Ctx,
        key: &str,
        version: u32,
    ) -> Result<LoopVersion, LoopsError> {
        self.version(cx, key, version).await
    }

    async fn effective_access(&self, cx: &Ctx, key: &str) -> Result<EffectiveAccess, LoopsError> {
        self.access(cx, key).await
    }

    async fn publish(
        &self,
        cx: &Ctx,
        key: &str,
        input: PublishLoop,
        expected: Option<Version>,
    ) -> Result<Loop, LoopsError> {
        self.publish_loop(cx, key, input, expected).await
    }

    async fn pause(
        &self,
        cx: &Ctx,
        key: &str,
        input: PauseLoop,
        expected: Option<Version>,
    ) -> Result<Loop, LoopsError> {
        self.pause_loop(cx, key, input, expected).await
    }

    async fn resume(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Loop, LoopsError> {
        self.resume_loop(cx, key, expected).await
    }

    async fn archive(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Loop, LoopsError> {
        self.archive_loop(cx, key, expected).await
    }

    async fn freeze_all(&self, cx: &Ctx, input: FreezeLoops) -> Result<FreezeResult, LoopsError> {
        self.freeze(cx, input).await
    }

    async fn unfreeze_all(&self, cx: &Ctx) -> Result<FreezeResult, LoopsError> {
        self.unfreeze(cx).await
    }

    async fn freeze_for_move(&self, cx: &Ctx) -> Result<FreezeResult, LoopsError> {
        // Admin only, no step-up: the freeze runs long after the admin's request (a system
        // context passes); the route that starts the move checked the step-up (plan D2).
        self.enabled(cx)?;
        require_admin(cx.principal()).map_err(denied)?;
        self.pause_all_active(cx, PauseCause::Moving, "Wrapt is moving".to_owned())
            .await
    }

    async fn unfreeze_after_move(&self, cx: &Ctx) -> Result<FreezeResult, LoopsError> {
        self.enabled(cx)?;
        require_admin(cx.principal()).map_err(denied)?;
        self.resume_cause(cx, PauseCause::Moving).await
    }

    async fn templates(&self, cx: &Ctx) -> Result<Vec<TemplateInfo>, LoopsError> {
        self.template_list(cx)
    }

    async fn plugin_tools(
        &self,
        cx: &Ctx,
    ) -> Result<wrapt_loops_api::PluginToolListing, LoopsError> {
        self.enabled(cx)?;
        let principal = cx.principal();
        require_module(principal, Action::Write, None)?;
        if principal.role == Role::Guest || is_run_agent(cx) {
            return Err(LoopsError::Forbidden);
        }
        let tools = self
            .deps
            .plugin_tools
            .tools(cx)
            .await
            .map_err(unavailable)?;
        Ok(crate::plugin_tools::listing(&tools, principal))
    }

    async fn preview_schedule(
        &self,
        cx: &Ctx,
        input: PreviewSchedule,
    ) -> Result<Vec<Timestamp>, LoopsError> {
        self.preview(cx, &input)
    }

    // The run side. `list_reviews`, `report_run` and `sandbox_finished`.

    async fn list_reviews(&self, cx: &Ctx, key: &str) -> Result<Vec<ReviewItem>, LoopsError> {
        engine::list_reviews(self, cx, key).await
    }

    async fn run(&self, cx: &Ctx, key: &str, input: RunLoop) -> Result<Run, LoopsError> {
        engine::start_run(self, cx, key, input, None).await
    }

    async fn run_with_key(
        &self,
        cx: &Ctx,
        key: &str,
        idempotency_key: &str,
        input: RunLoop,
    ) -> Result<Run, LoopsError> {
        engine::start_run(self, cx, key, input, Some(idempotency_key)).await
    }

    async fn cancel_run(&self, cx: &Ctx, key: &str, number: i64) -> Result<Run, LoopsError> {
        engine::cancel_run(self, cx, key, number).await
    }

    async fn list_runs(&self, cx: &Ctx, key: &str, query: ListRuns) -> Result<RunPage, LoopsError> {
        engine::list_runs(self, cx, key, query).await
    }

    async fn get_run(&self, cx: &Ctx, key: &str, number: i64) -> Result<RunDetail, LoopsError> {
        engine::get_run(self, cx, key, number).await
    }

    async fn run_events(
        &self,
        cx: &Ctx,
        key: &str,
        number: i64,
        after_seq: Option<i64>,
        limit: Option<u32>,
    ) -> Result<Vec<RunLogEntry>, LoopsError> {
        engine::run_events(self, cx, key, number, after_seq, limit).await
    }

    async fn report_run(
        &self,
        cx: &Ctx,
        run_ref: &str,
        input: ReportRun,
    ) -> Result<(), LoopsError> {
        engine::report_run(self, cx, run_ref, input).await
    }

    async fn sandbox_finished(
        &self,
        cx: &Ctx,
        run_ref: &str,
        outcome: SandboxOutcome,
    ) -> Result<(), LoopsError> {
        engine::sandbox_finished(self, cx, run_ref, outcome).await
    }
}
