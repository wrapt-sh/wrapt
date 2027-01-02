//! The plugins that are programs of their own, in a move (`wrapt_plugins` has the parts; this
//! file says when each of them is due).
//!
//! The old server: everything a plugin can hold a move up with is found out before the start
//! ([`Platform::plugins_can_move`]), and the packages for the new server are fetched then. The
//! export takes them from this server's store ([`Platform::moving_plugins`]).
//!
//! The new server: [`Arrivals`] puts a package and a schema in their places, and the last step of
//! the restore starts every program once, paused ([`with_programs`]).

use std::collections::BTreeSet;
use std::path::Path;

use tokio::io::AsyncWriteExt as _;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use uuid::Uuid;
use wrapt_config::Secret;
use wrapt_core::Ctx;
use wrapt_plugins::{Destination, MoveProblem, Programs};
use wrapt_relocation::bundle::PluginMeta;
use wrapt_relocation::export::PluginExport;
use wrapt_relocation::pgtools::{PgConn, PgTools};
use wrapt_relocation_api::protocol::{ComputerV1, TargetFactsV1};
use wrapt_relocation_api::{FailureReason, MovedPlugin};

use super::restore::{COPY_BUF, Reader, StepFailure, corrupt, feed, pg_failure};
use super::source::MoveError;
use super::space::{Part, disk, lacks};
use crate::{App, Platform};

/// The computer this server runs on, with the disks of its plugins, its files and its database, as
/// far as it knows their folders.
#[must_use]
pub(super) fn computer(
    plugins: &Path,
    files: Option<&Path>,
    database: Option<&Path>,
) -> Option<ComputerV1> {
    let (platform, protocol) = wrapt_plugins::this_server()?;
    Some(ComputerV1 {
        platform: platform.to_owned(),
        protocol,
        plugins: disk(plugins),
        files: files.and_then(disk),
        database: database.and_then(disk),
    })
}

/// What the new server said about itself when it was connected.
fn destination(release: &str, facts: &TargetFactsV1) -> Option<Destination> {
    let computer = facts.computer.clone()?;
    Some(Destination {
        platform: computer.platform,
        protocol: computer.protocol,
        wrapt: crate::services::plugins::core_version(release),
    })
}

fn refused(problem: &MoveProblem) -> MoveError {
    MoveError::conflict(FailureReason::PLUGINS, &problem.to_string())
}

impl Platform {
    fn plugins_cx(&self) -> Ctx {
        Ctx::system("relocation.plugins", self.clock.clone())
    }

    /// Refuses a move while a plugin does not run or is being changed, before there is a new
    /// server to ask.
    pub(super) async fn plugins_are_sound(&self) -> Result<(), MoveError> {
        let sound = self.plugins.can_move(&self.plugins_cx()).await;
        sound.map(drop).map_err(|problem| refused(&problem))
    }

    /// Refuses the start of `attempt` while a plugin cannot move to its new server. Every program
    /// shows that it runs, and every package for the new server is fetched: nothing has stopped
    /// yet, and nothing of it is left to find out afterwards. Answers what the packages take there.
    pub(super) async fn plugins_can_move(&self, attempt: Uuid) -> Result<u64, MoveError> {
        let Some(to) = self.plugins_go_to(attempt).await? else {
            return Ok(0);
        };
        let cx = self.plugins_cx();
        let ready = async {
            self.plugins.programs_run(&cx).await?;
            self.plugins.movers(&cx, &to).await
        };
        let movers = ready.await.map_err(|problem| refused(&problem))?;
        Ok(movers.iter().map(|m| m.bytes).sum())
    }

    /// The new server of `attempt` as the plugins see it; `None` without plugins.
    async fn plugins_go_to(&self, attempt: Uuid) -> Result<Option<Destination>, MoveError> {
        let count = self.plugins.can_move(&self.plugins_cx()).await;
        if count.map_err(|problem| refused(&problem))? == 0 {
            return Ok(None);
        }
        let attempts = self.move_attempts();
        let row = attempts.get(attempt).await?;
        let release = row.and_then(|row| row.target_release).unwrap_or_default();
        let facts = attempts.facts(attempt).await?;
        let to = facts.and_then(|facts| destination(&release, &facts));
        to.map(Some).ok_or_else(|| {
            MoveError::conflict(
                FailureReason::PLUGINS,
                "The new server cannot take plugins along. Update Wrapt there and connect it \
                 again, or remove and purge the plugins, which deletes their data.",
            )
        })
    }

    /// The plugins that move with `attempt`, once the instance is still.
    pub(super) async fn moving_plugins(
        &self,
        attempt: Uuid,
    ) -> Result<Vec<PluginExport>, MoveError> {
        let Some(to) = self.plugins_go_to(attempt).await? else {
            return Ok(Vec::new());
        };
        let movers = self.plugins.movers(&self.plugins_cx(), &to).await;
        let movers = movers.map_err(|problem| refused(&problem))?;
        Ok(movers
            .into_iter()
            .map(|mover| PluginExport {
                entry: MovedPlugin {
                    id: mover.id,
                    name: mover.name,
                    version: mover.version,
                    schema: mover.schema,
                    platform: to.platform.clone(),
                    bytes: mover.bytes,
                },
                owner: mover.owner,
                archive: mover.archive,
            })
            .collect())
    }

    /// The move is off: packages that only the new server could run are deleted.
    pub(super) async fn plugins_stay(&self) {
        self.plugins.forget_movers(&self.plugins_cx()).await;
    }
}

/// The names of plugins for a sentence.
pub(super) fn names(programs: &[wrapt_plugins::KeptProgram]) -> String {
    let name = |p: &wrapt_plugins::KeptProgram| {
        if p.removed {
            format!("{} (removed, its data is still here)", p.name)
        } else {
            p.name.clone()
        }
    };
    programs.iter().map(name).collect::<Vec<_>>().join(", ")
}

/// Why a plugin could not be put in its place.
pub(super) fn failure(problem: impl std::fmt::Display) -> StepFailure {
    StepFailure::new(FailureReason::PLUGINS, problem.to_string())
}

/// Checks the plugins of a bundle against this server before anything here changes.
pub(super) fn check_arrivals(plugins: &[MovedPlugin], store: &Path) -> Result<(), StepFailure> {
    if plugins.is_empty() {
        return Ok(());
    }
    let here = computer(store, None, None)
        .ok_or_else(|| failure("No plugin runs on this kind of computer."))?;
    let (ids, schemas): (BTreeSet<_>, BTreeSet<_>) =
        plugins.iter().map(|p| (&p.id, &p.schema)).unzip();
    if ids.len() != plugins.len() || schemas.len() != plugins.len() {
        return Err(failure("The bundle names a plugin twice."));
    }
    if let Some(other) = plugins.iter().find(|p| p.platform != here.platform) {
        return Err(failure(format!(
            "The package of {} is for another kind of computer than this one.",
            other.name
        )));
    }
    // The copy has its place already, and an earlier try may have left files that count twice.
    let needed = plugins.iter().map(|p| p.bytes).sum();
    lacks(&[Part::plugins(here.plugins, needed)]).map_or(Ok(()), |lack| {
        Err(failure(format!(
            "The new server has {lack}. Make room there, then retry the move."
        )))
    })
}

/// The plugins of a bundle on their way into this server.
pub(super) struct Arrivals<'a> {
    app: &'a App,
    plugins: &'a [MovedPlugin],
    store: &'a Path,
    /// What writes files: see [`wrapt_relocation::target::RestoreJob::tasks`].
    tasks: &'a TaskTracker,
    packages: BTreeSet<String>,
    schemas: BTreeSet<String>,
}

impl<'a> Arrivals<'a> {
    /// The plugins that the bundle's manifest lists, for the plugin store `store`.
    pub(super) fn new(
        app: &'a App,
        plugins: &'a [MovedPlugin],
        store: &'a Path,
        tasks: &'a TaskTracker,
    ) -> Self {
        Self {
            app,
            plugins,
            store,
            tasks,
            packages: BTreeSet::new(),
            schemas: BTreeSet::new(),
        }
    }

    fn ids(&self) -> Vec<String> {
        self.plugins.iter().map(|p| p.id.clone()).collect()
    }

    fn cx(&self) -> Ctx {
        Ctx::system("relocation.restore", self.app.platform.clock.clone())
    }

    /// Removes what an earlier try left in the database, before the database is emptied.
    pub(super) async fn clear(&self) -> Result<(), StepFailure> {
        wrapt_plugins::drop_places(self.app.migrator_url(), &self.ids())
            .await
            .map_err(failure)
    }

    /// Creates the roles that the shared tables of the bundle name.
    pub(super) async fn create_roles(&self) -> Result<(), StepFailure> {
        if self.plugins.is_empty() {
            return Ok(());
        }
        let plugins = &self.app.platform.plugins;
        plugins.arriving_roles(&self.ids()).await.map_err(failure)
    }

    /// The plugin an entry of the bundle belongs to.
    fn plugin(&self, meta: Option<serde_json::Value>) -> Result<&'a MovedPlugin, StepFailure> {
        serde_json::from_value::<PluginMeta>(meta.unwrap_or_default())
            .ok()
            .and_then(|meta| self.plugins.iter().find(|p| p.id == meta.id))
            .ok_or_else(|| {
                StepFailure::new(
                    FailureReason::BUNDLE_CORRUPT,
                    "the header of a plugin cannot be read",
                )
            })
    }

    /// Takes the open `package` entry: the package is checked and unpacked.
    pub(super) async fn package(
        &mut self,
        meta: Option<serde_json::Value>,
        reader: &mut Reader,
    ) -> Result<(), StepFailure> {
        let plugin = self.plugin(meta)?;
        let waiting = wrapt_plugins::arriving_folder(self.store).map_err(failure)?;
        let archive = waiting.path().join("package");
        let full = |e: std::io::Error| {
            failure(format!(
                "The package of {} cannot be written: {e}.",
                plugin.name
            ))
        };
        // Made here and now: when the restore is stopped, no file appears afterwards.
        let file = std::fs::File::create(&archive).map_err(full)?;
        let mut file = tokio::fs::File::from_std(file);
        while let Some(chunk) = reader.read_chunk(COPY_BUF).await.map_err(|e| corrupt(&e))? {
            file.write_all(&chunk).await.map_err(full)?;
        }
        file.sync_all().await.map_err(full)?;
        let plugins = &self.app.platform.plugins;
        plugins
            .arriving_package(&self.cx(), self.store, &plugin.id, &archive, self.tasks)
            .await
            .map_err(failure)?;
        self.packages.insert(plugin.id.clone());
        Ok(())
    }

    /// Takes the open `plugin_db` entry: the plugin's schema with its data.
    pub(super) async fn schema(
        &mut self,
        meta: Option<serde_json::Value>,
        reader: &mut Reader,
    ) -> Result<(), StepFailure> {
        let plugin = self.plugin(meta)?;
        let plugins = &self.app.platform.plugins;
        let place = plugins
            .arriving_schema(&self.cx(), &plugin.id)
            .await
            .map_err(failure)?;
        let pg = PgConn::from_url(self.app.migrator_url())
            .and_then(|c| c.with_role(&place.owner))
            .map_err(|e| pg_failure(&e))?;
        let tools = PgTools::new(self.app.relocation.pg_bin_dir.clone());
        let (tx, mut rx) = tokio::io::duplex(COPY_BUF);
        let (fed, restored) = tokio::join!(
            feed(reader, tx),
            tools.restore_schema(&pg, &place.schema, &mut rx)
        );
        fed?;
        restored.map_err(|e| {
            let failure = pg_failure(&e);
            StepFailure::new(
                &failure.reason,
                format!("the data of {}: {}", plugin.name, failure.detail),
            )
        })?;
        self.schemas.insert(plugin.id.clone());
        Ok(())
    }

    /// Whether every plugin of the manifest came with its package and its data.
    pub(super) fn complete(&self) -> Result<(), StepFailure> {
        let here = |p: &&MovedPlugin| self.packages.contains(&p.id) && self.schemas.contains(&p.id);
        match self.plugins.iter().find(|p| !here(p)) {
            None => Ok(()),
            Some(missing) => Err(StepFailure::new(
                FailureReason::BUNDLE_CORRUPT,
                format!("the bundle does not hold all of {}", missing.name),
            )),
        }
    }
}

/// Removes the plugins `ids` from a server that is emptied: their programs from `store`, and
/// their place in the database. Call it again once the database is empty: a role stays as long
/// as a table names it.
pub(super) async fn remove(
    migrator: &Secret,
    store: Option<&Path>,
    ids: &[String],
) -> Result<(), String> {
    wrapt_plugins::drop_places(migrator, ids).await?;
    store.map_or(Ok(()), |store| wrapt_plugins::delete_packages(store, ids))
}

/// Runs `work` while the programs of the installed plugins run, in a process that does not serve.
/// On a server that takes a move, or has moved, they only do what an erasure asks for.
pub(super) async fn with_programs<T>(
    app: &App,
    work: impl AsyncFnOnce(Option<&Programs>) -> Result<T, StepFailure>,
) -> Result<T, StepFailure> {
    // The mode decides what a program and a job may do, and a new process takes it for normal. The
    // settings say where the programs are.
    let read = |e: String| StepFailure::new("verify_failed", e);
    let (mode, settings) = (&app.platform.mode, &app.platform.settings);
    mode.refresh().await.map_err(|e| read(e.to_string()))?;
    settings.load().await.map_err(|e| read(e.to_string()))?;
    let Some(programs) = app.platform.plugins.process_plugins() else {
        return work(None).await;
    };
    let stop = CancellationToken::new();
    let runner = programs.clone();
    let task = tokio::spawn({
        let stop = stop.clone();
        async move { runner.run(stop).await }
    });
    // They stop when the work is done, and also when nobody waits for it any more.
    let guard = stop.drop_guard();
    programs.know_all().await;
    let done = work(Some(programs)).await;
    drop(guard);
    let _ = task.await;
    done
}
