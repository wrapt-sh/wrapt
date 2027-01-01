//! What a person may pick when starting a thread (OV4e, plan D2): the runners they may name and
//! the defaults as they see them. Names and states only (plan D10): nothing of a profile's
//! configuration, secret references, backend identity or accounts is read into these views.
//!
//! One snapshot (profiles, leases, running counts, project defaults) serves the start dialog's
//! options, each project's default and `GET /threads/runners`, so they always agree.

use std::collections::BTreeMap;

use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::Tx;
use wrapt_threads_api::{RunnerChoices, RunnerOption, RunnerRef, RunnerState};

use super::health::{self, LeaseTimes};
use super::repo::{self, ProfileRow};
use super::resolve;
use crate::ThreadsDeps;
use crate::service::Failure;

/// Everything the views need, read once.
pub(crate) struct Snapshot {
    rows: Vec<ProfileRow>,
    leases: BTreeMap<String, LeaseTimes>,
    running: BTreeMap<String, i64>,
    /// What each runner's guests announced most recently (threads-composer E6).
    guest: BTreeMap<String, Vec<String>>,
    now: Timestamp,
}

/// The viewer: who they are and whether they are an administrator (who may name every runner).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Viewer {
    pub(crate) user: Uuid,
    pub(crate) admin: bool,
}

impl Snapshot {
    pub(crate) async fn load(tx: &mut Tx, now: Timestamp) -> Result<Self, Failure> {
        Ok(Self {
            rows: repo::list(tx).await?,
            leases: health::all_leases(tx).await?,
            running: health::running_by_profile(tx).await?,
            guest: super::guest::last_reported(tx).await?,
            now,
        })
    }

    fn state_of(&self, row: &ProfileRow) -> RunnerState {
        health::state(
            row,
            self.leases.get(&row.name).copied(),
            self.running.get(&row.name).copied().unwrap_or(0),
            self.now,
        )
    }

    fn last_seen(&self, name: &str) -> Option<Timestamp> {
        self.leases.get(name).map(|l| l.renewed_at)
    }

    fn starting_until(&self, name: &str) -> Option<Timestamp> {
        self.leases.get(name)?.starting_until(self.now)
    }

    /// The runners the viewer may name: enabled, not retired and permitted by `allowed_for`;
    /// draining ones included (shown, not selectable). By name.
    pub(crate) fn options(&self, viewer: Viewer) -> Vec<RunnerOption> {
        self.rows
            .iter()
            .filter(|r| {
                r.enabled
                    && r.retired_at.is_none()
                    && r.allowed_for.permits(viewer.user, viewer.admin)
            })
            .map(|r| RunnerOption {
                name: r.name.clone(),
                kind: r.kind.clone(),
                state: self.state_of(r),
                last_seen: self.last_seen(&r.name),
                starting_until: self.starting_until(&r.name),
                running: self.running.get(&r.name).copied().unwrap_or(0),
                max_running: health::announced_max(&r.capabilities),
                local: r.kind == "host" && r.name == super::local::MANAGED_PROFILE,
                guest_capabilities: super::guest::effective(&r.kind, self.guest.get(&r.name)),
                capacity: std::collections::BTreeMap::new(),
            })
            .collect()
    }

    /// A default as the viewer sees it, whatever its state; `None` for a name no
    /// profile has.
    pub(crate) fn reference(&self, name: &str, viewer: Viewer) -> Option<RunnerRef> {
        let row = self.rows.iter().find(|r| r.name == name)?;
        Some(RunnerRef {
            name: row.name.clone(),
            state: self.state_of(row),
            last_seen: self.last_seen(&row.name),
            starting_until: self.starting_until(&row.name),
            allowed: row.allowed_for.permits(viewer.user, viewer.admin),
        })
    }
}

/// Every project's default runner, by platform project id.
pub(crate) async fn project_defaults(tx: &mut Tx) -> Result<BTreeMap<Uuid, String>, Failure> {
    let rows = sqlx::query(
        "SELECT platform_project_id, default_runner FROM threads.project_setting
         WHERE default_runner IS NOT NULL",
    )
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| {
            Ok((
                r.try_get("platform_project_id")?,
                r.try_get("default_runner")?,
            ))
        })
        .collect()
}

/// The options, the instance default and the project's default for one viewer: the one function
/// behind `ThreadOptions.runners`, `RunnerChoices` and the projects' `default_runner`.
pub(crate) async fn choices(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    viewer: Viewer,
    project: Option<Uuid>,
    now: Timestamp,
) -> Result<RunnerChoices, Failure> {
    let snapshot = Snapshot::load(tx, now).await?;
    let instance = resolve::instance_default(tx, deps).await?;
    let project_default = match project {
        Some(p) => resolve::project_default(tx, p).await?,
        None => None,
    };
    Ok(RunnerChoices {
        items: snapshot.options(viewer),
        instance_default: instance.and_then(|n| snapshot.reference(&n, viewer)),
        project_default: project_default.and_then(|n| snapshot.reference(&n, viewer)),
    })
}
