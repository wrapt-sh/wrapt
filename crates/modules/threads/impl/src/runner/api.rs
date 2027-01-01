//! The admin API of runner profiles (OS4b G4, ADR-0117 section 5): administrators only, never an
//! agent; setting the default and enabling a `shared` profile also need a recent sign-in.
//!
//! Every change is audited (`threads.runner_*`) and announced (`threads.runner.changed`) in the
//! transaction that made it. Audit rows, events and logs carry names only: a profile name, the
//! names of the settings that changed, a reference name. No config value and no secret.

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_core::{Ctx, Version};
use wrapt_db::Tx;
use wrapt_events::{
    AclSnapshot, AuditCategory, AuditDraft, AuditOutcome, EventDraft, Subject, audit,
};
use wrapt_settings::{SettingPatch, SettingsError};
use wrapt_threads_api::{
    AllowedFor, EnableRunner, ProjectRunnerDefault, RunnerCapabilities, RunnerChangedV1,
    RunnerDefault, RunnerInput, RunnerList, RunnerPatch, RunnerProfile, RunnerSecretNames,
    SetDefaultRunner, SetProjectDefaultRunner, SetRunnerSecret, ThreadsError, ThreadsRunnerAdmin,
    host_prohibitions,
};

use super::repo::{self, Draft, ProfileRow};
use super::schema::{cross_thread_of, identity_keys, known_kind, runtime_moved, valid_name};
use super::{health, local, pairing, resolve, validate};
use crate::ThreadsDeps;
use crate::service::{Failure, Service, denied, invalid, is_agent, unavailable};

const INSTANCE: &str = "instance-default";

/// A stable UUID for a subject named by text: the audit log and events key their subjects by UUID,
/// and a profile is keyed by name. Two 64-bit FNV-1a passes, never a secret.
pub(super) fn subject_id(text: &str) -> Uuid {
    let hash = |seed: u64| {
        text.bytes().fold(seed, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
    };
    Uuid::from_u64_pair(hash(0xcbf2_9ce4_8422_2325), hash(0x8422_2325_cbf2_9ce4))
}

pub(super) fn subject_ref(name: &str) -> Result<Ref, ThreadsError> {
    ExternalRef::new("thread_runner", name)
        .map(Ref::External)
        .map_err(unavailable)
}

pub(super) fn version_of(row: &ProfileRow) -> Result<Version, ThreadsError> {
    Version::try_from(row.version).map_err(unavailable)
}

/// What the lease and the running threads say about a profile (OV4a).
struct Live {
    lease: Option<health::LeaseTimes>,
    running: i64,
    now: wrapt_core::Timestamp,
    /// The latest pending or confirmed pairing of the profile (OV4b).
    pairing: Option<wrapt_threads_api::RunnerPairingSummary>,
    /// The cloud server the profile runs on (OV4d).
    server: Option<wrapt_threads_api::RunnerServerRef>,
}

fn dto(
    deps: &ThreadsDeps,
    row: &ProfileRow,
    is_default: bool,
    overrides: i64,
    live: &Live,
) -> Result<RunnerProfile, ThreadsError> {
    let (health_state, last_seen) = health::health(row.enabled, live.lease, live.now);
    let state = health::state(row, live.lease, live.running, live.now);
    let host = row.kind == "host";
    let capabilities = RunnerCapabilities::from_json(&row.capabilities);
    Ok(RunnerProfile {
        name: row.name.clone(),
        kind: row.kind.clone(),
        enabled: row.enabled,
        implicit: row.implicit,
        is_default,
        project_override_count: overrides,
        allowed_for: row.allowed_for.clone(),
        cross_thread: row.cross_thread.clone(),
        acknowledged: row.acknowledged_at.is_some(),
        acknowledged_at: row.acknowledged_at,
        acknowledged_by: row.acknowledged_by.map(wrapt_core::id::UserId::from_uuid),
        acknowledgement_missing: row.acknowledgement_missing,
        egress_badge: capabilities.egress_badge(),
        health: health_state,
        state: Some(state),
        draining_since: row.draining_since,
        retired_at: row.retired_at,
        signout_pending: row.signout_pending(),
        last_seen,
        starting_until: live.lease.and_then(|l| l.starting_until(live.now)),
        running: live.running,
        max_running: health::announced_max(&row.capabilities),
        capabilities,
        config: row.config.clone(),
        secret_refs: row.secret_refs.clone(),
        backend_identity: row.backend_identity.clone(),
        version: version_of(row)?,
        updated_at: row.updated_at,
        prohibitions: if host {
            host_prohibitions()
        } else {
            Vec::new()
        },
        runs_as: runs_as(deps, &row.kind),
        pairing: live.pairing.clone(),
        server: live.server.clone(),
    })
}

/// For a `host` profile: who the agent runs as, `server-user` or the configured `agent_user`.
/// `None` for every other kind. Shared by the admin view and the thread's runner summary.
pub(crate) fn runs_as(deps: &ThreadsDeps, kind: &str) -> Option<String> {
    (kind == "host").then(|| {
        deps.host_agent_user
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .unwrap_or("server-user")
            .to_owned()
    })
}

/// A default may not name a runner that takes no new threads: a retired one is `409
/// runner_retired` (one contract for retired everywhere), a draining one `422 /name`.
fn refuse_closed_default(row: &ProfileRow) -> Result<(), ThreadsError> {
    if row.retired_at.is_some() {
        return Err(ThreadsError::RunnerRetired);
    }
    if row.draining_since.is_some() {
        return Err(invalid("/name", "Choose a runner that takes new threads."));
    }
    Ok(())
}

fn object_or_empty(value: Value) -> Value {
    if value.is_null() { json!({}) } else { value }
}

/// The keys whose value differs between two objects, sorted.
fn changed_keys(prefix: &str, old: &Value, new: &Value) -> Vec<String> {
    let (empty, old, new) = (serde_json::Map::new(), old.as_object(), new.as_object());
    let (old, new) = (old.unwrap_or(&empty), new.unwrap_or(&empty));
    let mut keys: Vec<String> = old
        .keys()
        .chain(new.keys())
        .filter(|k| old.get(*k) != new.get(*k))
        .map(|k| format!("{prefix}.{k}"))
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

impl Service {
    /// Gate, no agents, a human administrator.
    pub(super) fn runner_admin(&self, cx: &Ctx) -> Result<(), ThreadsError> {
        self.enabled(cx)?;
        if is_agent(cx) {
            return Err(ThreadsError::Forbidden);
        }
        require_admin(cx.principal()).map_err(denied)
    }

    pub(super) async fn runner_row(
        &self,
        cx: &Ctx,
        name: &str,
    ) -> Result<ProfileRow, ThreadsError> {
        let name = name.to_owned();
        self.run(cx, move |tx| {
            let name = name.clone();
            Box::pin(async move {
                Ok::<_, Failure>(
                    repo::get(tx, &name, false)
                        .await?
                        .ok_or(ThreadsError::NotFound)?,
                )
            })
        })
        .await
    }

    /// One profile as the API shows it.
    async fn runner_view(&self, cx: &Ctx, name: &str) -> Result<RunnerProfile, ThreadsError> {
        let (deps, name, now) = (self.deps.clone(), name.to_owned(), cx.now());
        self.run(cx, move |tx| {
            let (deps, name) = (deps.clone(), name.clone());
            Box::pin(async move {
                let row = repo::get(tx, &name, false)
                    .await?
                    .ok_or(ThreadsError::NotFound)?;
                let default = resolve::instance_default(tx, &deps).await?;
                let overrides = repo::project_overrides(tx).await?;
                let live = Live {
                    lease: health::lease_times(tx, &row.name).await?,
                    running: health::running_on(tx, &row.name, None).await?,
                    now,
                    pairing: super::pairing::summary_of(tx, &row.name).await?,
                    server: super::cloud::repo::ref_of(tx, &row.name).await?,
                };
                Ok::<_, Failure>(dto(
                    &deps,
                    &row,
                    default.as_deref() == Some(row.name.as_str()),
                    overrides.get(&row.name).copied().unwrap_or(0),
                    &live,
                )?)
            })
        })
        .await
    }

    /// Revokes the tokens of the service accounts `names` through Identity (system context) and,
    /// when every one is done, records `accounts_signed_out_at`. An account that no longer
    /// exists in Identity (no live account has the name, or it vanished meanwhile) counts as
    /// signed out; any other Identity failure leaves the sign-out pending, to be retried by
    /// `:unpair` on the retired profile. Never fails: the profile is already refused.
    pub(super) async fn sign_out_accounts(&self, cx: &Ctx, profile: &str, names: &[String]) {
        let system = crate::sandbox::system(&self.deps);
        let accounts = self.deps.identity.service_accounts();
        let live = match accounts.list(&system).await {
            Ok(live) => live,
            Err(error) => {
                tracing::warn!(runner = profile, %error, "listing service accounts to sign out failed");
                return;
            }
        };
        let mut complete = true;
        for name in names {
            for account in live.iter().filter(|a| &a.name == name) {
                match accounts.revoke_tokens(&system, account.id).await {
                    Ok(()) | Err(wrapt_identity::IdentityError::NotFound) => {}
                    Err(error) => {
                        complete = false;
                        tracing::warn!(runner = profile, account = %name, %error,
                            "signing out a runner account failed; retry with :unpair");
                    }
                }
            }
        }
        if !complete {
            return;
        }
        let (profile, now) = (profile.to_owned(), cx.now());
        let marked = self
            .run(cx, move |tx| {
                let profile = profile.clone();
                Box::pin(async move { repo::mark_signed_out(tx, &profile, now).await })
            })
            .await;
        if let Err(error) = marked {
            tracing::warn!(%error, "recording a runner sign-out failed");
        }
    }

    /// The audit row and the domain event of one change, in the change's transaction.
    pub(super) async fn record_runner(
        &self,
        tx: &mut Tx,
        subject: &str,
        version: Option<Version>,
        details: Value,
        payload: &RunnerChangedV1,
    ) -> Result<(), Failure> {
        let id = subject_id(subject);
        audit::record(
            tx,
            AuditDraft::new(
                AuditCategory::Security,
                format!("threads.runner_{}", payload.action),
                AuditOutcome::Success,
            )
            .subject(subject_ref(subject)?, id)
            .details(details),
        )
        .await?;
        let draft = EventDraft::new(
            "threads.runner.changed",
            Subject {
                reference: subject_ref(subject)?,
                id,
                version,
            },
            payload,
            AclSnapshot::org(),
        )
        .map_err(unavailable)?;
        self.deps
            .events
            .emit(tx, draft)
            .await
            .map_err(unavailable)?;
        Ok(())
    }
}

pub(super) fn changed(
    action: &str,
    name: Option<&str>,
    version: Option<Version>,
    by: Uuid,
) -> RunnerChangedV1 {
    RunnerChangedV1 {
        action: action.to_owned(),
        name: name.map(str::to_owned),
        scope: None,
        version: version.map(Version::get),
        by,
    }
}

#[async_trait]
impl ThreadsRunnerAdmin for Service {
    async fn list_runners(&self, cx: &Ctx) -> Result<RunnerList, ThreadsError> {
        self.runner_admin(cx)?;
        let deps = self.deps.clone();
        let now = cx.now();
        self.run(cx, move |tx| {
            let deps = deps.clone();
            Box::pin(async move {
                let rows = repo::list(tx).await?;
                let default = resolve::instance_default(tx, &deps).await?;
                let overrides = repo::project_overrides(tx).await?;
                let leases = health::all_leases(tx).await?;
                let running = health::running_by_profile(tx).await?;
                let mut pairings = super::pairing::summaries(tx).await?;
                let mut servers = super::cloud::repo::refs(tx).await?;
                let items = rows
                    .iter()
                    .map(|r| {
                        let live = Live {
                            lease: leases.get(&r.name).copied(),
                            running: running.get(&r.name).copied().unwrap_or(0),
                            now,
                            pairing: pairings.remove(&r.name),
                            server: servers.remove(&r.name),
                        };
                        dto(
                            &deps,
                            r,
                            default.as_deref() == Some(r.name.as_str()),
                            overrides.get(&r.name).copied().unwrap_or(0),
                            &live,
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok::<_, Failure>(RunnerList {
                    items,
                    instance_default: default,
                })
            })
        })
        .await
    }

    async fn get_runner(&self, cx: &Ctx, name: &str) -> Result<RunnerProfile, ThreadsError> {
        self.runner_admin(cx)?;
        self.runner_view(cx, name).await
    }

    async fn create_runner(
        &self,
        cx: &Ctx,
        input: RunnerInput,
    ) -> Result<RunnerProfile, ThreadsError> {
        self.runner_admin(cx)?;
        if !valid_name(&input.name) {
            return Err(invalid(
                "/name",
                "Use lowercase letters, digits and dashes, starting with a letter, up to 40 characters.",
            ));
        }
        if !known_kind(&input.kind) {
            return Err(validate::unsupported_kind());
        }
        if input.kind == "host" && !local::host_allowed(&self.deps, &input.name) {
            return Err(ThreadsError::HostRunnerDisabled);
        }
        let config = object_or_empty(input.config.clone());
        let secret_refs = object_or_empty(input.secret_refs.clone());
        validate::validate(&input.kind, &config, &secret_refs, true)?;
        let allowed = input.allowed_for.clone().unwrap_or_default();
        let members = repo::human_members(&self.deps).await?;
        let by = cx.principal().user_id.as_uuid();
        let (service, input, cx2) = (self.clone(), input, cx.clone());
        let name = input.name.clone();
        let row = self
            .run(cx, move |tx| {
                let (service, input, config, secret_refs, allowed, cx) = (
                    service.clone(),
                    input.clone(),
                    config.clone(),
                    secret_refs.clone(),
                    allowed.clone(),
                    cx2.clone(),
                );
                Box::pin(async move {
                    // An implicit profile of this name keeps what its control plane announced.
                    let capabilities = match repo::get(tx, &input.name, true).await? {
                        Some(old) if old.implicit => old.capabilities,
                        _ => json!({}),
                    };
                    let cross = cross_thread_of(&input.kind, &capabilities);
                    if input.enabled && cross == "shared" {
                        require_step_up(cx.principal(), cx.now()).map_err(denied)?;
                        if members > 1 {
                            return Err(ThreadsError::AcknowledgementRequired.into());
                        }
                    }
                    let row = repo::create_explicit(
                        tx,
                        &Draft {
                            name: input.name.clone(),
                            kind: input.kind.clone(),
                            config,
                            secret_refs: secret_refs.clone(),
                            capabilities,
                            backend_identity: None,
                            allowed_for: allowed,
                            cross_thread: cross.to_owned(),
                            enabled: input.enabled,
                            by: Some(by),
                            server_token: None,
                        },
                        cx.now(),
                    )
                    .await?;
                    let version = version_of(&row)?;
                    let refs: Vec<&String> = secret_refs
                        .as_object()
                        .map(|m| m.keys().collect())
                        .unwrap_or_default();
                    service
                        .record_runner(
                            tx,
                            &row.name,
                            Some(version),
                            json!({"runner": row.name, "kind": row.kind, "secret_refs": refs,
                                   "enabled": row.enabled}),
                            &changed("created", Some(&row.name), Some(version), by),
                        )
                        .await?;
                    Ok::<_, Failure>(row)
                })
            })
            .await?;
        let _ = row;
        self.runner_view(cx, &name).await
    }

    async fn update_runner(
        &self,
        cx: &Ctx,
        name: &str,
        patch: RunnerPatch,
        expected: Option<Version>,
    ) -> Result<RunnerProfile, ThreadsError> {
        self.runner_admin(cx)?;
        let by = cx.principal().user_id.as_uuid();
        let (service, name, cx2) = (self.clone(), name.to_owned(), cx.clone());
        let expected = match (expected, patch.expected_version) {
            (Some(a), Some(b)) if a != b => {
                return Err(invalid("/expected_version", "It differs from If-Match."));
            }
            (a, b) => a.or(b),
        };
        let shown = name.clone();
        self.run(cx, move |tx| {
            let (service, name, patch, cx) =
                (service.clone(), name.clone(), patch.clone(), cx2.clone());
            Box::pin(async move {
                let row = repo::get(tx, &name, true)
                    .await?
                    .ok_or(ThreadsError::NotFound)?;
                if row.retired_at.is_some() {
                    return Err(ThreadsError::RunnerRetired.into());
                }
                let current = version_of(&row)?;
                if expected.is_some_and(|e| e != current) {
                    return Err(ThreadsError::VersionConflict { current }.into());
                }
                if row.kind == "unannounced" {
                    return Err(invalid(
                        "/name",
                        "The control plane has not announced this profile yet.",
                    )
                    .into());
                }
                let config = match &patch.config {
                    Some(p) => validate::merge(&row.config, p),
                    None => row.config.clone(),
                };
                let refs = match &patch.secret_refs {
                    Some(p) => validate::merge(&row.secret_refs, p),
                    None => row.secret_refs.clone(),
                };
                validate::validate(&row.kind, &config, &refs, true)?;
                // The settings that decide which backend the profile points at stay put while
                // anything is pinned to it.
                if runtime_moved(&row.kind, &row.config, &config) {
                    return Err(ThreadsError::RunnerIdentityChanged.into());
                }
                let moved = identity_keys(&row.kind)
                    .iter()
                    .any(|k| row.config.get(*k) != config.get(*k))
                    || validate::identity_secret_keys(&row.kind)
                        .iter()
                        .any(|k| row.secret_refs.get(*k) != refs.get(*k));
                if moved && repo::referenced(tx, &name).await? {
                    return Err(ThreadsError::RunnerIdentityChanged.into());
                }
                let allowed: AllowedFor =
                    patch.allowed_for.clone().unwrap_or(row.allowed_for.clone());
                let mut fields = changed_keys("config", &row.config, &config);
                fields.extend(changed_keys("secret_refs", &row.secret_refs, &refs));
                if allowed != row.allowed_for {
                    fields.push("allowed_for".to_owned());
                }
                let new = repo::update(
                    tx,
                    &name,
                    &config,
                    &refs,
                    &allowed,
                    cx.now(),
                    Some(by),
                    moved,
                )
                .await?;
                let version = version_of(&new)?;
                service
                    .record_runner(
                        tx,
                        &name,
                        Some(version),
                        json!({"runner": name, "fields": fields}),
                        &changed("updated", Some(&name), Some(version), by),
                    )
                    .await?;
                Ok::<_, Failure>(())
            })
        })
        .await?;
        self.runner_view(cx, &shown).await
    }

    async fn disable_runner(&self, cx: &Ctx, name: &str) -> Result<RunnerProfile, ThreadsError> {
        self.runner_admin(cx)?;
        self.set_runner_enabled(cx, name, false, false).await
    }

    async fn drain_runner(&self, cx: &Ctx, name: &str) -> Result<RunnerProfile, ThreadsError> {
        self.runner_admin(cx)?;
        require_step_up(cx.principal(), cx.now()).map_err(denied)?;
        let by = cx.principal().user_id.as_uuid();
        let (service, shown, cx2) = (self.clone(), name.to_owned(), cx.clone());
        let name = shown.clone();
        self.run(cx, move |tx| {
            let (service, name, cx) = (service.clone(), name.clone(), cx2.clone());
            Box::pin(async move {
                let (row, started) = repo::set_draining(tx, &name, cx.now()).await?;
                if started {
                    let version = version_of(&row)?;
                    let running = health::running_on(tx, &name, None).await?;
                    service
                        .record_runner(
                            tx,
                            &name,
                            Some(version),
                            json!({"runner": name, "running": running}),
                            &changed("draining", Some(&name), Some(version), by),
                        )
                        .await?;
                }
                Ok::<_, Failure>(())
            })
        })
        .await?;
        self.runner_view(cx, &shown).await
    }

    async fn unpair_runner(&self, cx: &Ctx, name: &str) -> Result<RunnerProfile, ThreadsError> {
        self.runner_admin(cx)?;
        require_step_up(cx.principal(), cx.now()).map_err(denied)?;
        let by = cx.principal().user_id.as_uuid();
        let (service, shown, cx2) = (self.clone(), name.to_owned(), cx.clone());
        let name = shown.clone();
        let retired = self
            .run(cx, move |tx| {
                let (service, name, cx) = (service.clone(), name.clone(), cx2.clone());
                Box::pin(async move {
                    // A profile a live cloud server serves is not unpaired while work remains on
                    // it (OV4d).
                    super::link::home::guard_profiles(tx, std::slice::from_ref(&name)).await?;
                    super::cloud::destroy::unpair_guard(&service, tx, &cx, &name).await?;
                    let out = repo::retire(tx, &name, cx.now()).await?;
                    let mut ended = Vec::new();
                    if out.changed {
                        // Its pending pairings can no longer be confirmed and its confirmed one
                        // gets no new token (OV4b).
                        ended = super::pairing_confirm::end_for_unpaired(tx, &name, cx.now(), by)
                            .await?;
                        let version = version_of(&out.row)?;
                        let mut details = json!({"runner": name,
                            "accounts_to_sign_out": out.to_sign_out, "accounts_kept": out.kept});
                        if !ended.is_empty() {
                            details["pairings_ended"] = json!(ended.len());
                        }
                        service
                            .record_runner(
                                tx,
                                &name,
                                Some(version),
                                details,
                                &changed("unpaired", Some(&name), Some(version), by),
                            )
                            .await?;
                    }
                    Ok::<_, Failure>((out, ended))
                })
            })
            .await?;
        let (retired, ended) = retired;
        // After the commit: the tokens of the accounts nothing else needs. A failure leaves the
        // profile retired (already refused) with `signout_pending`; a second unpair retries.
        if retired.row.signout_pending() {
            self.sign_out_accounts(cx, &shown, &retired.row.retired_accounts)
                .await;
        }
        // The accounts of the pairings the unpair ended (a paired account serves only its own
        // profile).
        super::pairing_confirm::revoke_after_commit(&self.deps, &ended).await;
        self.runner_view(cx, &shown).await
    }

    async fn enable_runner(
        &self,
        cx: &Ctx,
        name: &str,
        input: EnableRunner,
    ) -> Result<RunnerProfile, ThreadsError> {
        self.runner_admin(cx)?;
        // Enabling (and so ending a drain) needs a recent sign-in for every runner (ADR-0125
        // section 3), not only `shared` ones.
        require_step_up(cx.principal(), cx.now()).map_err(denied)?;
        self.runner_row(cx, name).await?;
        let profile = self
            .set_runner_enabled(cx, name, true, input.acknowledge)
            .await?;
        self.default_when_never_chosen(cx, profile).await
    }

    async fn set_default_runner(
        &self,
        cx: &Ctx,
        input: SetDefaultRunner,
    ) -> Result<RunnerDefault, ThreadsError> {
        self.runner_admin(cx)?;
        require_step_up(cx.principal(), cx.now()).map_err(denied)?;
        if let Some(name) = &input.name {
            let row = self.runner_row(cx, name).await.map_err(|e| match e {
                ThreadsError::NotFound => invalid("/name", "Unknown runner profile."),
                other => other,
            })?;
            refuse_closed_default(&row)?;
        }
        self.write_default(cx, input.name.clone(), None).await?;
        Ok(RunnerDefault { name: input.name })
    }

    async fn set_project_default_runner(
        &self,
        cx: &Ctx,
        input: SetProjectDefaultRunner,
    ) -> Result<ProjectRunnerDefault, ThreadsError> {
        self.runner_admin(cx)?;
        if input.project.trim().is_empty() {
            return Err(invalid("/project", "Name the project by slug or id."));
        }
        let project = self
            .project_for(cx.principal(), Some(input.project.trim()), false)
            .await?
            .project
            .id
            .as_uuid();
        let by = cx.principal().user_id.as_uuid();
        let (service, name, cx2) = (self.clone(), input.name.clone(), cx.clone());
        self.run(cx, move |tx| {
            let (service, name, cx) = (service.clone(), name.clone(), cx2.clone());
            Box::pin(async move {
                if let Some(n) = &name {
                    let row = repo::get(tx, n, false)
                        .await?
                        .ok_or_else(|| invalid("/name", "Unknown runner profile."))?;
                    refuse_closed_default(&row)?;
                }
                repo::set_project_default(tx, project, name.as_deref(), cx.now(), Some(by)).await?;
                let mut payload = changed("default_set", name.as_deref(), None, by);
                payload.scope = Some(project.to_string());
                service
                    .record_runner(
                        tx,
                        &format!("project-{project}"),
                        None,
                        json!({"runner": name, "scope": "project", "project": project.to_string()}),
                        &payload,
                    )
                    .await?;
                Ok::<_, Failure>(())
            })
        })
        .await?;
        Ok(ProjectRunnerDefault {
            project,
            name: input.name,
        })
    }

    async fn set_runner_secret(
        &self,
        cx: &Ctx,
        name: &str,
        secret: &str,
        input: SetRunnerSecret,
    ) -> Result<(), ThreadsError> {
        self.set_secret(cx, name, secret, input).await
    }

    async fn delete_runner_secret(
        &self,
        cx: &Ctx,
        name: &str,
        secret: &str,
    ) -> Result<(), ThreadsError> {
        self.delete_secret(cx, name, secret).await
    }

    async fn list_runner_secrets(
        &self,
        cx: &Ctx,
        name: &str,
    ) -> Result<RunnerSecretNames, ThreadsError> {
        self.secret_names(cx, name).await
    }
}

impl Service {
    /// Writes the instance default, audits and announces it. With `expected` it writes only while
    /// the stored setting still has that version; `false`: it was changed since, nothing is written.
    async fn write_default(
        &self,
        cx: &Ctx,
        name: Option<String>,
        expected: Option<Version>,
    ) -> Result<bool, ThreadsError> {
        // An explicit "none" is the empty string and wins over the `default` profile.
        let value = name.clone().unwrap_or_default();
        let written = self
            .deps
            .settings
            .update(
                cx,
                crate::settings::DEFAULT_RUNNER.name(),
                SettingPatch::Merge(Value::String(value)),
                expected,
            )
            .await;
        match written {
            Ok(_) => {}
            Err(SettingsError::VersionConflict { .. }) => return Ok(false),
            Err(error) => return Err(unavailable(error)),
        }
        let by = cx.principal().user_id.as_uuid();
        let service = self.clone();
        self.run(cx, move |tx| {
            let (service, name) = (service.clone(), name.clone());
            Box::pin(async move {
                let mut payload = changed("default_set", name.as_deref(), None, by);
                payload.scope = Some("instance".to_owned());
                service
                    .record_runner(
                        tx,
                        INSTANCE,
                        None,
                        json!({"runner": name, "scope": "instance"}),
                        &payload,
                    )
                    .await?;
                Ok::<_, Failure>(())
            })
        })
        .await?;
        Ok(true)
    }

    /// Makes the runner just enabled the instance default while there is none and nobody ever
    /// chose: a loop has nobody to ask for a runner. An explicit "none" stays, and a temporary
    /// runner is no default. What somebody chooses in the meantime stays too.
    async fn default_when_never_chosen(
        &self,
        cx: &Ctx,
        profile: RunnerProfile,
    ) -> Result<RunnerProfile, ThreadsError> {
        if profile.server.as_ref().is_some_and(|s| s.burst) {
            return Ok(profile);
        }
        // The stored setting and not the cached one: its version is the condition of the write.
        let stored = self
            .deps
            .settings
            .view(cx, crate::settings::DEFAULT_RUNNER.name())
            .await
            .map_err(unavailable)?;
        if stored.value.is_some_and(|value| !value.is_null()) {
            return Ok(profile);
        }
        let deps = self.deps.clone();
        let default = self
            .run(cx, move |tx| {
                let deps = deps.clone();
                Box::pin(async move { resolve::instance_default(tx, &deps).await })
            })
            .await?;
        if default.is_some() {
            return Ok(profile);
        }
        self.write_default(cx, Some(profile.name.clone()), Some(stored.version))
            .await?;
        self.runner_view(cx, &profile.name).await
    }

    async fn set_runner_enabled(
        &self,
        cx: &Ctx,
        name: &str,
        enabled: bool,
        acknowledge: bool,
    ) -> Result<RunnerProfile, ThreadsError> {
        let members = repo::human_members(&self.deps).await?;
        let by = cx.principal().user_id.as_uuid();
        let (service, shown, cx2) = (self.clone(), name.to_owned(), cx.clone());
        let name = shown.clone();
        self.run(cx, move |tx| {
            let (service, name, cx) = (service.clone(), name.clone(), cx2.clone());
            Box::pin(async move {
                let before = repo::get(tx, &name, false).await?;
                if enabled
                    && before.as_ref().is_some_and(|r| {
                        r.kind == "host" && !local::host_allowed(&service.deps, &r.name)
                    })
                {
                    return Err(ThreadsError::HostRunnerDisabled.into());
                }
                // A profile made for a pairing nobody confirmed yet stays off (OV4b D4).
                if enabled && pairing::unconfirmed_new_profile(tx, &name).await? {
                    return Err(ThreadsError::RunnerUnconfirmed.into());
                }
                let was_acknowledged = before.as_ref().is_some_and(|r| r.acknowledged_at.is_some());
                let row = repo::set_enabled(
                    tx,
                    &name,
                    enabled,
                    (enabled && acknowledge).then_some(by),
                    members,
                    cx.now(),
                )
                .await?;
                let version = version_of(&row)?;
                let action = if enabled { "enabled" } else { "disabled" };
                service
                    .record_runner(tx, &name,
                        Some(version),
                        json!({"runner": name, "acknowledged_now": row.acknowledged_at.is_some() && !was_acknowledged}),
                        &changed(action, Some(&name), Some(version), by),
                    )
                    .await?;
                Ok::<_, Failure>(())
            })
        })
        .await?;
        self.runner_view(cx, &shown).await
    }
}
