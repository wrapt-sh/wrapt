//! The demo dataset's registry (OS6f, ADR-0120 section 7): each module registers a demo triple
//! (`apply`, `remove`, `status`) next to its development seed with
//! [`AppBuilder::demo_seeder`](crate::AppBuilder::demo_seeder), and [`apply`] and [`remove`] run
//! the enabled modules' triples and report what each did.
//!
//! The order is the explicit [`ORDER`] list, not registration order: apply runs it forward and
//! remove in reverse, so children (Loops, Meetings) go before the parents they refer to. A name
//! the list does not know runs after the listed ones, in registration order, and is removed first.
//! A module that is not enabled (disabled, in maintenance or purged, or fenced and answering
//! `unavailable`) is skipped and reported; a module that fails is reported and does not stop the
//! others.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::Serialize;
use utoipa::ToSchema;
use wrapt_core::Ctx;
use wrapt_core::principal::{Principal, ProjectSet};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::Platform;

/// The module ids the demo runs, in apply order (Tasks first; Meetings last).
pub const ORDER: &[&str] = &[
    wrapt_tasks_api::MODULE,
    wrapt_notes_api::MODULE,
    #[cfg(feature = "bundled-plugins")]
    wrapt_crm_api::MODULE,
    #[cfg(feature = "bundled-plugins")]
    wrapt_boards_api::MODULE,
    wrapt_loops_api::MODULE,
    #[cfg(feature = "bundled-plugins")]
    wrapt_meetings_api::MODULE,
];

/// The reason reported for a module that is not enabled (and for a fenced one).
pub const NOT_ENABLED: &str = "not_enabled";

/// The error text a fenced (purged) module answers; it is reported as [`NOT_ENABLED`].
pub const UNAVAILABLE: &str = "unavailable";

/// What a demo function returns: a boxed future that borrows the platform handles and the context.
pub type DemoFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// What one module's `apply` did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DemoApplied {
    /// Records created (a slug that already had a tag is not counted).
    pub created: u32,
    /// Why the module created nothing on purpose (such as `no_space`), reported as `skipped`.
    pub skipped: Option<String>,
}

/// What one module's `remove` did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DemoRemoved {
    /// Records removed (trashed, archived or deleted by the module's own path).
    pub removed: u32,
    /// Tagged records kept because a person edited them or something depends on them.
    pub kept: u32,
}

type ApplyFn =
    Arc<dyn for<'a> Fn(&'a Platform, &'a Ctx) -> DemoFuture<'a, DemoApplied> + Send + Sync>;
type RemoveFn =
    Arc<dyn for<'a> Fn(&'a Platform, &'a Ctx) -> DemoFuture<'a, DemoRemoved> + Send + Sync>;
type StatusFn = Arc<dyn for<'a> Fn(&'a Platform, &'a Ctx) -> DemoFuture<'a, u64> + Send + Sync>;

/// A module's demo triple.
#[derive(Clone)]
pub struct DemoSeeder {
    /// Creates the module's demo records in the first project, tagging each; idempotent.
    pub apply: ApplyFn,
    /// Removes the tagged records that are still unedited; keeps and reports the rest.
    pub remove: RemoveFn,
    /// Read-only: how many tags the module holds.
    pub status: StatusFn,
}

impl DemoSeeder {
    /// A triple from its three functions.
    pub fn new(
        apply: impl for<'a> Fn(&'a Platform, &'a Ctx) -> DemoFuture<'a, DemoApplied>
        + Send
        + Sync
        + 'static,
        remove: impl for<'a> Fn(&'a Platform, &'a Ctx) -> DemoFuture<'a, DemoRemoved>
        + Send
        + Sync
        + 'static,
        status: impl for<'a> Fn(&'a Platform, &'a Ctx) -> DemoFuture<'a, u64> + Send + Sync + 'static,
    ) -> Self {
        Self {
            apply: Arc::new(apply),
            remove: Arc::new(remove),
            status: Arc::new(status),
        }
    }
}

impl std::fmt::Debug for DemoSeeder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DemoSeeder")
    }
}

/// What one module did in an `apply` or `remove` run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct DemoModuleReport {
    /// The module id, such as `tasks`.
    pub module: String,
    /// Records created by an apply.
    pub created: u32,
    /// Why the module did nothing: `not_enabled`, or the module's own reason.
    #[schema(required = true)]
    pub skipped: Option<String>,
    /// Records removed by a remove.
    pub removed: u32,
    /// Tagged records kept by a remove (edited by a person).
    pub kept: u32,
    /// The module's failure, when it failed; the other modules still ran.
    #[schema(required = true)]
    pub error: Option<String>,
}

/// One module's demo status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct DemoModuleStatus {
    /// The module id.
    pub module: String,
    /// Whether the module is enabled (a module that is not has no demo to show).
    pub enabled: bool,
    /// How many tags the module holds; counts every tagged record, whether or not it was
    /// later trashed or edited.
    pub tagged: u64,
    /// The module's failure, when its status could not be read.
    #[schema(required = true)]
    pub error: Option<String>,
}

fn report(module: &str) -> DemoModuleReport {
    DemoModuleReport {
        module: module.to_owned(),
        created: 0,
        skipped: None,
        removed: 0,
        kept: 0,
        error: None,
    }
}

/// The entries in [`ORDER`] (names it does not know last, in registration order).
fn ordered(list: &[(String, DemoSeeder)]) -> Vec<&(String, DemoSeeder)> {
    let mut entries: Vec<_> = list.iter().collect();
    entries.sort_by_key(|(name, _)| ORDER.iter().position(|m| m == name).unwrap_or(ORDER.len()));
    entries
}

/// Whether the module a demo name belongs to is enabled (`revenue-demo` belongs to `revenue`).
fn enabled(platform: &Platform, name: &str) -> bool {
    let module = name.split('-').next().unwrap_or(name);
    platform.plugin_gate.module_enabled(name) && platform.plugin_gate.module_enabled(module)
}

/// Applies the demo of every enabled module in `list`, in order.
pub async fn apply_in(
    platform: &Platform,
    cx: &Ctx,
    list: &[(String, DemoSeeder)],
) -> Vec<DemoModuleReport> {
    let mut out = Vec::new();
    for (name, seeder) in ordered(list) {
        let mut r = report(name);
        if !enabled(platform, name) {
            r.skipped = Some(NOT_ENABLED.to_owned());
        } else {
            match (seeder.apply)(platform, cx).await {
                Ok(applied) => {
                    r.created = applied.created;
                    r.skipped = applied.skipped;
                }
                Err(e) if e == UNAVAILABLE => r.skipped = Some(NOT_ENABLED.to_owned()),
                Err(e) => {
                    tracing::warn!(module = %name, error = %e, "the demo apply failed");
                    r.error = Some(e);
                }
            }
        }
        out.push(r);
    }
    out
}

/// Removes the demo of every enabled module in `list`, in reverse order.
pub async fn remove_in(
    platform: &Platform,
    cx: &Ctx,
    list: &[(String, DemoSeeder)],
) -> Vec<DemoModuleReport> {
    let mut out = Vec::new();
    for (name, seeder) in ordered(list).into_iter().rev() {
        let mut r = report(name);
        if !enabled(platform, name) {
            r.skipped = Some(NOT_ENABLED.to_owned());
        } else {
            match (seeder.remove)(platform, cx).await {
                Ok(removed) => {
                    r.removed = removed.removed;
                    r.kept = removed.kept;
                }
                Err(e) if e == UNAVAILABLE => r.skipped = Some(NOT_ENABLED.to_owned()),
                Err(e) => {
                    tracing::warn!(module = %name, error = %e, "the demo remove failed");
                    r.error = Some(e);
                }
            }
        }
        out.push(r);
    }
    out
}

/// Reads the demo status of every module in `list`, in apply order.
pub async fn status_in(
    platform: &Platform,
    cx: &Ctx,
    list: &[(String, DemoSeeder)],
) -> Vec<DemoModuleStatus> {
    let mut out = Vec::new();
    for (name, seeder) in ordered(list) {
        let mut s = DemoModuleStatus {
            module: name.clone(),
            enabled: enabled(platform, name),
            tagged: 0,
            error: None,
        };
        if s.enabled {
            match (seeder.status)(platform, cx).await {
                Ok(n) => s.tagged = n,
                Err(e) if e == UNAVAILABLE => s.enabled = false,
                Err(e) => s.error = Some(e),
            }
        }
        out.push(s);
    }
    out
}

/// [`apply_in`] over the registered demo triples.
pub async fn apply(platform: &Platform, cx: &Ctx) -> Vec<DemoModuleReport> {
    apply_in(platform, cx, &platform.demo).await
}

/// [`remove_in`] over the registered demo triples.
pub async fn remove(platform: &Platform, cx: &Ctx) -> Vec<DemoModuleReport> {
    remove_in(platform, cx, &platform.demo).await
}

/// [`status_in`] over the registered demo triples.
pub async fn status(platform: &Platform, cx: &Ctx) -> Vec<DemoModuleStatus> {
    status_in(platform, cx, &platform.demo).await
}

/// `principal` restricted to the first project once isolation is on (before that it stays as it
/// is, unscoped, as the modules expect): demo records always land in the first project.
#[must_use]
pub fn in_first_project(platform: &Platform, principal: Principal) -> Principal {
    if platform.projects.isolation_on() {
        principal.with_projects(ProjectSet::list([DEFAULT_PROJECT_ID]))
    } else {
        principal
    }
}
