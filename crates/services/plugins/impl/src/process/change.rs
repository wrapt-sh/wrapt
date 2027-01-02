//! Install, update, the way back and purge of a plugin that is its own program.
//!
//! Each change is written down in `plugins.program` before it begins, when its new version is
//! installed, and when that version has begun its work. Until then package, data and version can
//! come back: whatever interrupts the change, a failure or the end of the server, the same steps
//! take it back ([`Programs::take_back`]). A server that starts between the last two goes on with
//! the new version ([`Programs::activate`]).

use serde_json::json;
use tracing::instrument::WithSubscriber as _;
use tracing::subscriber::NoSubscriber;
use wrapt_core::Ctx;
use wrapt_plugin_link::wire::{Describe, PLUGIN, Purged};
use wrapt_plugin_link::{Call, Caller, Mode};
use wrapt_plugin_sdk::manifest::Manifest;
use wrapt_plugin_sdk::package;
use wrapt_plugin_sdk::process::platform;
use wrapt_plugin_sdk::refusal::Refusal;
use wrapt_plugin_sdk::web::WebFile;
use wrapt_plugins_api::{InstallOutcome, PluginState, PluginsError};

use super::area::{self, NotMigrated};
use super::keeper::{Data, Slot, State, Status, no_setting, publish};
use super::problem::Problem;
use super::program::Program;
use super::repo::{self as rows, Step};
use super::{Hold, Programs};
use crate::audit;
use crate::error::{db, internal, refusal, sqlx_err};
use crate::install::Resolved;
use crate::repo;
use crate::service::Plugins;

/// How a note about an update that did not work begins.
pub(super) const TAKEN_BACK: &str = "The update to ";

/// How long the plugin's own part of a purge may take, over all its calls.
const PURGE: std::time::Duration = std::time::Duration::from_secs(30 * 60);
/// How long one call of it may take.
const PURGE_PART: std::time::Duration = std::time::Duration::from_secs(30);
/// The pause between two parts.
const PURGE_PAUSE: std::time::Duration = std::time::Duration::from_millis(100);
/// How long the request that asks for a purge waits for its end.
const PURGE_WAIT: std::time::Duration = std::time::Duration::from_secs(20);
/// How long the request that asks for an installation or update waits for its end. The server cuts
/// off a request for plugins after 65 seconds, and the download comes before this wait.
const CHANGE_WAIT: std::time::Duration = std::time::Duration::from_secs(40);
/// The state between `maintenance` and `purged`, as the audit trail and the program's state name
/// it.
pub(crate) const PURGING: &str = "purging";

/// A package that was downloaded and checked, and not unpacked yet.
#[derive(Debug)]
pub(crate) struct Fetched {
    pub manifest: Manifest,
    /// What it says about its screens, when it has any.
    pub web: Option<WebFile>,
    pub archive: std::path::PathBuf,
    /// Deletes the download.
    pub _folder: tempfile::TempDir,
}

/// Why an installed version does not work.
pub(super) enum NotActive {
    /// This server stops or cannot save anything. The change goes on later.
    Yet(Problem),
    /// The version did not begin its work, and is not installed any more. What is left of the
    /// change must be taken back.
    Never(Problem),
}

fn text(e: &sqlx::Error) -> Problem {
    format!("the plugin's state cannot be saved: {e}").into()
}

/// The answer to the administrator who asked for the change.
fn failed(problem: &Problem) -> PluginsError {
    refusal(&Refusal::ProgramFailed(problem.for_administrators()))
}

impl Programs {
    /// The part of an installation before the plugin is installed: package, place in the
    /// database, migrations, and the program, paused, with its rights.
    async fn set_up(&self, state: &mut State, new: &Fetched) -> Result<(), Problem> {
        self.has_settings(new).await?;
        let area = self.area(&new.manifest.plugin.id);
        let mut conn = area::admin(&self.0.deps.migrator_url).await?;
        self.unpack(new).await?;
        area.create(&mut conn).await?;
        drop(conn);
        self.0.deps.shared.reopen(&new.manifest.namespace()).await?;
        self.migrate_and_start(state, new).await
    }

    /// The part of an update before the new version is installed.
    async fn change_over(
        &self,
        slot: &Slot,
        state: &mut State,
        new: &Fetched,
    ) -> Result<(), Problem> {
        let id = &new.manifest.plugin.id;
        self.has_settings(new).await?;
        let area = self.area(&new.manifest.plugin.id);
        self.unpack(new).await?;
        if let Some(program) = state.program.as_mut() {
            program.pause().await?;
        }
        let folder = self.folder(id);
        let part = folder.dump_part();
        self.0
            .deps
            .dumps
            .dump(area.schema(), area.owner(), &part)
            .await
            .map_err(|e| Problem::with("the plugin's data cannot be read for a copy", e))?;
        tokio::fs::rename(&part, folder.dump())
            .await
            .map_err(|e| format!("the plugin's data cannot be saved before the update: {e}"))?;
        // Who reads now waits a moment for the new version.
        slot.status.send_replace(Status::Starting);
        state.stop().await;
        self.migrate_and_start(state, new).await
    }

    /// Whether Wrapt has every setting of others that the plugin wants to read.
    async fn has_settings(&self, new: &Fetched) -> Result<(), Problem> {
        let keys = &new.manifest.uses.settings;
        let found = self.0.deps.shared.settings(keys, false).await;
        found.map(drop).map_err(no_setting)
    }

    async fn unpack(&self, new: &Fetched) -> Result<(), Problem> {
        let folder = self.folder(&new.manifest.plugin.id);
        let archive = new.archive.clone();
        let manifest = new.manifest.clone();
        let unpack = move || {
            let version = manifest.plugin.version.to_string();
            folder.unpack(&archive, &version)?;
            package::check_unpacked_migrations(&folder.package(&version), &manifest)?;
            match platform() {
                Some(platform) => folder.keep_archive(&archive, &version, platform).map(drop),
                None => Ok(()),
            }
        };
        tokio::task::spawn_blocking(unpack)
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| Problem::with("the package cannot be unpacked", e))
    }

    async fn migrate_and_start(&self, state: &mut State, new: &Fetched) -> Result<(), Problem> {
        let manifest = &new.manifest;
        let area = self.area(&manifest.plugin.id);
        let url = &self.0.deps.migrator_url;
        let login = {
            let mut conn = area::admin(url).await?;
            if let Some(database) = &manifest.database {
                area.extensions(&mut conn, &database.extensions).await?;
            }
            area.open(&mut conn, url).await?
        };
        let package = self
            .folder(&manifest.plugin.id)
            .package(&manifest.plugin.version.to_string());
        state.data = Data::Unknown;
        // The database's notices and slow statements would go into the server's log.
        let silent = NoSubscriber::default();
        let migrated = area.migrate(&login, &package).with_subscriber(silent);
        match migrated.await {
            Ok(()) => state.data = Data::Migrated,
            Err(NotMigrated {
                problem,
                nothing_saved,
            }) => {
                if nothing_saved {
                    state.data = Data::Untouched;
                }
                return Err(problem);
            }
        }
        let program = self.start(manifest, None).await?;
        program.health().await?;
        state.program = Some(program);
        Ok(())
    }

    /// Ends a change that did not work, whatever it left. Afterwards the plugin is as before: not
    /// there, or the old version with its data.
    pub(super) async fn take_back(
        &self,
        id: &str,
        state: &mut State,
        why: Option<Problem>,
    ) -> Result<(), Problem> {
        let mut tx = self.begin().await?;
        let row = rows::one(&mut tx, id).await.map_err(|e| text(&e))?;
        let installed: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT v.manifest FROM plugins.plugin p JOIN plugins.plugin_version v \
               ON v.plugin_id = p.id AND v.version = p.installed_version \
             WHERE p.id = $1 AND p.state <> 'purged'",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| text(&e))?;
        let _ = tx.rollback().await;
        let Some(row) = row else { return Ok(()) };
        let folder = self.folder(id);
        let next = row.next_version.clone().unwrap_or_default();
        match row.step() {
            Step::Ready | Step::Activating | Step::Purging => Ok(()),
            Step::Installing => {
                state.stop().await;
                self.drop_area(id).await?;
                folder
                    .remove()
                    .map_err(|e| format!("the package cannot be deleted: {e}"))?;
                let mut tx = self.begin().await?;
                rows::forget(&mut tx, id).await.map_err(|e| text(&e))?;
                tx.commit().await.map_err(|e| e.to_string().into())
            }
            Step::Updating => {
                let old: Manifest = installed
                    .and_then(|v| serde_json::from_value(v).ok())
                    .ok_or_else(|| "the installed version is not known".to_owned())?;
                let old_version = old.plugin.version.to_string();
                if state
                    .program
                    .as_ref()
                    .is_some_and(|p| p.version == next || !p.runs())
                {
                    state.stop().await;
                }
                let oldest = self
                    .restore_if_needed(&old, &row, &next, state)
                    .await
                    .map_err(|e| e.after(&format!("{TAKEN_BACK}{next} cannot be taken back: ")))?;
                let problem = why
                    .unwrap_or_else(|| "the server stopped in the middle of it".into())
                    .after(&format!(
                        "{TAKEN_BACK}{next} did not work and was taken back: "
                    ));
                let mut tx = self.begin().await?;
                rows::ready(&mut tx, &old, &oldest, Some(&problem.for_administrators()))
                    .await
                    .map_err(|e| text(&e))?;
                tx.commit().await.map_err(|e| e.to_string())?;
                tracing::warn!(plugin = id, %problem, "an update was taken back");
                let _ = folder.remove_dump();
                if next != old_version {
                    let _ = folder.remove_package(&next);
                }
                Ok(())
            }
        }
    }

    /// Puts the data back, unless it is certain that nothing has changed or that the old version
    /// can run on what the new one made of it. No program works between the dump and this, so
    /// nothing that people did gets lost. Answers the oldest version that runs on the schema
    /// afterwards.
    async fn restore_if_needed(
        &self,
        old: &Manifest,
        row: &rows::ProgramRow,
        next: &str,
        state: &mut State,
    ) -> Result<String, Problem> {
        let area = self.area(&old.plugin.id);
        let folder = self.folder(&row.plugin_id);
        let dump = folder.dump();
        // Without a complete dump the migrations never began.
        if state.data == Data::Untouched || !dump.is_file() {
            return Ok(row.oldest_program.clone());
        }
        let new: Option<Manifest> = std::fs::read(folder.package(next).join("wrapt-plugin.json"))
            .ok()
            .and_then(|text| serde_json::from_slice(&text).ok());
        let oldest = new
            .as_ref()
            .and_then(|m| m.database.as_ref())
            .map(|d| d.oldest_program.clone());
        if state.data == Data::Migrated
            && let Some(oldest) = oldest
            && old.plugin.version >= oldest
        {
            tracing::info!(
                plugin = row.plugin_id,
                "the old version runs on the new schema"
            );
            return Ok(oldest.to_string());
        }
        state.stop().await;
        let mut conn = area::admin(&self.0.deps.migrator_url).await?;
        area.end_sessions(&mut conn).await?;
        area.empty(&mut conn).await?;
        self.0
            .deps
            .dumps
            .restore(area.schema(), area.owner(), &dump)
            .await
            .map_err(|e| Problem::with("the plugin's data cannot be put back", e))?;
        tracing::info!(plugin = row.plugin_id, "the plugin's data was restored");
        Ok(row.oldest_program.clone())
    }

    /// Removes the plugin's place in the database and what the shared tables say it may use.
    async fn drop_area(&self, id: &str) -> Result<(), Problem> {
        let mut conn = area::admin(&self.0.deps.migrator_url).await?;
        let area = self.area(id);
        area.is_own(&mut conn).await?;
        // First: a role that still has rights somewhere cannot be removed.
        let shared = &self.0.deps.shared;
        shared.forget(&mut conn, id, area.owner()).await?;
        area.drop(&mut conn).await
    }

    /// The end of an installation or an update whose new version is installed: it begins its work,
    /// and only then the way back goes, first in the journal and then on the disk. A repeat after
    /// a crash does the same.
    pub(super) async fn activate(&self, slot: &Slot, state: &mut State) -> Result<(), NotActive> {
        let id = &slot.id;
        let read = async {
            let mut tx = self.begin().await?;
            let row = rows::one(&mut tx, id).await.map_err(|e| text(&e))?;
            let installed: Option<(String, serde_json::Value)> = sqlx::query_as(
                "SELECT p.state, v.manifest FROM plugins.plugin p JOIN plugins.plugin_version v \
                   ON v.plugin_id = p.id AND v.version = p.installed_version WHERE p.id = $1",
            )
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| text(&e))?;
            let _ = tx.rollback().await;
            let (row, (plugin, manifest)) = row
                .zip(installed)
                .ok_or_else(|| "the installed version is not known".to_owned())?;
            let manifest: Manifest = serde_json::from_value(manifest)
                .map_err(|e| Problem::with("the stored manifest cannot be read", e))?;
            Ok::<_, Problem>((row, plugin == PluginState::Enabled.as_str(), manifest))
        };
        let (row, enabled, manifest) = read.await.map_err(NotActive::Yet)?;
        let version = manifest.plugin.version.to_string();
        let begins = async {
            let runs = |p: &Program| p.version == version && p.runs();
            if !state.program.as_ref().is_some_and(runs) {
                state.stop().await;
                state.program = Some(self.start(&manifest, row.described.clone()).await?);
            }
            let mode = if enabled {
                Mode::Normal
            } else {
                Mode::Maintenance
            };
            self.begin_work(state, mode).await
        };
        if let Err(problem) = begins.await {
            state.stop().await;
            if self.0.stop.is_cancelled() {
                return Err(NotActive::Yet(problem));
            }
            // This step is reached only after all migrations.
            state.data = Data::Migrated;
            return Err(match self.uninstall(&row, &version).await {
                Ok(()) => NotActive::Never(problem),
                Err(e) => NotActive::Yet(problem.and(&e)),
            });
        }
        let save = async {
            let mut tx = self.begin().await?;
            rows::ready(&mut tx, &manifest, &row.oldest_program, None)
                .await
                .map_err(|e| text(&e))?;
            tx.commit().await.map_err(|e| e.to_string().into())
        };
        save.await.map_err(NotActive::Yet)?;
        if enabled {
            publish(slot, state);
        } else {
            state.stop().await;
        }
        let folder = self.folder(id);
        // It holds people's data and has done its work.
        if let Err(error) = folder.remove_dump() {
            tracing::error!(plugin = id, %error, "the dump of an update cannot be deleted");
        }
        folder.keep_only(&version, row.before.as_ref().map(|b| b.version.as_str()));
        Ok(())
    }

    /// The version `new` could not begin its work: the version before is the installed one again,
    /// or none is. The journal is where it was before the new one was installed.
    async fn uninstall(&self, row: &rows::ProgramRow, new: &str) -> Result<(), Problem> {
        let id = &row.plugin_id;
        let before = row.before.as_deref();
        let purged = PluginState::Purged.as_str();
        let mut tx = self.begin().await?;
        repo::lock_installs(&mut tx).await.map_err(|e| text(&e))?;
        match before {
            Some(before) => repo::set_installed_version(&mut tx, id, &before.version).await,
            None => repo::set_state(&mut tx, id, purged).await,
        }
        .map_err(|e| text(&e))?;
        rows::uninstalled(&mut tx, id, before)
            .await
            .map_err(|e| text(&e))?;
        let to = before.map_or(purged, |b| &b.version);
        audit::record(&mut tx, &self.cx(), "take_back", id, new, to)
            .await
            .map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())?;
        if before.is_none()
            && let Some(hook) = self.0.on_change.get()
        {
            hook(id, PluginState::Purged);
        }
        if let Err(problem) = self.load_offers().await {
            tracing::error!(plugin = id, problem, "the installed plugins cannot be read");
        }
        Ok(())
    }

    /// The plugin's own part of a purge: its program runs once more and is asked again and again,
    /// one part at a time, until nothing is left. False when the server stops before that.
    async fn purge_by_program(
        &self,
        manifest: &Manifest,
        described: Option<serde_json::Value>,
        state: &mut State,
    ) -> Result<bool, Problem> {
        if state.program.is_none() {
            state.program = Some(self.start(manifest, described).await?);
        }
        if !state
            .program
            .as_ref()
            .is_some_and(|p| p.is(Mode::Maintenance))
        {
            self.begin_work(state, Mode::Maintenance).await?;
        }
        let Some(program) = state.program.as_mut() else {
            return Err("the program is not running".into());
        };
        let path = format!("{PLUGIN}/purge/run");
        let end = tokio::time::Instant::now() + PURGE;
        while tokio::time::Instant::now() < end {
            let caller = program
                .sealer
                .seal(&Caller::of(&self.cx()), self.0.deps.clock.now());
            let call = Call::post(&path, &json!({}))
                .caller(Some(&caller))
                .timeout(PURGE_PART);
            let answer = tokio::select! {
                () = self.0.stop.cancelled() => return Ok(false),
                answer = program.link.json(call) => answer,
            };
            match answer {
                Ok(Purged::Done) => return Ok(true),
                Ok(Purged::More) => tokio::time::sleep(PURGE_PAUSE).await,
                Err(e) => {
                    return Err(Problem::asked("the plugin could not delete its data", &e));
                }
            }
        }
        Err(format!(
            "the plugin did not finish deleting its data within {} minutes",
            PURGE.as_secs() / 60
        )
        .into())
    }

    /// Deletes a removed plugin for good: its own part, the shared tables, its place in the
    /// database and its packages. An administrator asked for it ([`Plugins::begin_purge`]), the
    /// keeper does it, and does it again after a failure or a crash: every part can be repeated.
    /// Only when the plugin cannot do its own part does the purge end undone, because then its
    /// administrator must decide: a working version can be installed first.
    pub(super) async fn finish_purge(&self, slot: &Slot, state: &mut State) -> Result<(), Problem> {
        let id = &slot.id;
        let mut tx = self.begin().await?;
        let row = rows::one(&mut tx, id).await.map_err(|e| text(&e))?;
        let manifest: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT v.manifest FROM plugins.plugin p JOIN plugins.plugin_version v \
               ON v.plugin_id = p.id AND v.version = p.installed_version WHERE p.id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| text(&e))?;
        let _ = tx.rollback().await;
        let Some(row) = row else { return Ok(()) };
        let manifest: Manifest = manifest
            .and_then(|v| serde_json::from_value(v).ok())
            .ok_or_else(|| "the installed version is not known".to_owned())?;

        // A repeat after the plugin's schema was deleted has nothing to ask the program.
        let mut conn = area::admin(&self.0.deps.migrator_url).await?;
        let there = self.area(id).exists(&mut conn).await?;
        drop(conn);
        let part = if there {
            self.purge_by_program(&manifest, row.described.clone(), state)
                .await
        } else {
            Ok(true)
        };
        if part == Ok(false) {
            // The next start goes on.
            return Ok(());
        }
        if let Err(problem) = part {
            tracing::error!(plugin = id, %problem, "a purge was given up");
            state.stop().await;
            let mut tx = self.begin().await?;
            let why = problem.for_administrators();
            rows::ready(&mut tx, &manifest, &row.oldest_program, Some(&why))
                .await
                .map_err(|e| text(&e))?;
            return tx.commit().await.map_err(|e| e.to_string().into());
        }
        state.stop().await;
        let describe: Describe = row
            .described
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let cx = self.cx();
        self.0.deps.shared.purge(&cx, &manifest, &describe).await?;
        self.drop_area(id).await?;
        self.folder(id)
            .remove()
            .map_err(|e| format!("the packages cannot be deleted: {e}"))?;
        let mut tx = self.begin().await?;
        repo::lock_installs(&mut tx).await.map_err(|e| text(&e))?;
        rows::forget(&mut tx, id).await.map_err(|e| text(&e))?;
        repo::set_state(&mut tx, id, PluginState::Purged.as_str())
            .await
            .map_err(|e| text(&e))?;
        let purged = PluginState::Purged.as_str();
        audit::record(&mut tx, &cx, "purge", id, PURGING, purged)
            .await
            .map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())?;
        if let Some(hook) = self.0.on_change.get() {
            hook(id, PluginState::Purged);
        }
        Ok(self.load_offers().await?)
    }

    /// Waits until the purge of `id` is over or was given up, at most [`PURGE_WAIT`]. Answers why
    /// it did not work so far, in the words of the plugin's page.
    async fn purge_outcome(&self, id: &str) -> Result<Option<Problem>, Problem> {
        let end = tokio::time::Instant::now() + PURGE_WAIT;
        loop {
            let mut tx = self.begin().await?;
            let row = rows::one(&mut tx, id).await.map_err(|e| text(&e))?;
            let _ = tx.rollback().await;
            match row {
                None => return Ok(None),
                Some(row) if row.step() != Step::Purging || row.problem.is_some() => {
                    let why = |text| Problem::with("the plugin was not deleted", text);
                    return Ok(row.problem.map(why));
                }
                Some(_) if tokio::time::Instant::now() > end => return Ok(None),
                Some(_) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
            }
        }
    }
}

impl Plugins {
    /// Counts a change of a process plugin, which a move of the instance waits for.
    pub(crate) fn hold_change(&self) -> Result<Hold, PluginsError> {
        let instance = &self.programs()?.0.deps.instance;
        let hold = instance.hold();
        if instance.mode() == wrapt_relocation_api::Mode::Normal {
            Ok(hold)
        } else {
            Err(PluginsError::InvalidState("moving"))
        }
    }

    /// The programs of this server.
    pub(crate) fn programs(&self) -> Result<&Programs, PluginsError> {
        self.programs
            .get()
            .ok_or_else(|| failed(&"this server cannot run programs of plugins".into()))
    }

    /// Installs or updates a process plugin whose package is checked and whose permissions are
    /// approved.
    pub(crate) async fn change_program(
        &self,
        cx: &Ctx,
        r: &Resolved,
        new: &Fetched,
        approved: bool,
    ) -> Result<InstallOutcome, PluginsError> {
        let programs = self.programs()?;
        let id = &new.manifest.plugin.id;
        let slot = programs.slot(id);
        let mut state = slot.state.lock().await;
        if !programs.hold_lock(id, &mut state).await {
            return Err(failed(&"another server runs this plugin".into()));
        }
        let update = r.installed.is_some();
        if update {
            // The dump of another change is that change's way back.
            if programs.step(id).await.map_err(|e| failed(&e))? != Step::Ready {
                return Err(PluginsError::InvalidState("being changed"));
            }
            // An old one must not look like the dump of this update.
            programs
                .folder(id)
                .remove_dump()
                .map_err(|e| failed(&format!("an old dump cannot be deleted: {e}").into()))?;
        }
        self.begin_program(cx, r).await?;
        state.data = Data::Untouched;
        let prepared = if update {
            programs.change_over(&slot, &mut state, new).await
        } else {
            programs.set_up(&mut state, new).await
        };
        let told = |problem: Problem| {
            let error = failed(&problem);
            (problem, error)
        };
        let done = match prepared {
            Ok(()) => {
                let described = state.program.as_ref().map(|p| &p.described);
                let installed =
                    Box::pin(self.commit_install(cx, r, approved, &[], described)).await;
                installed.map_err(|error| {
                    let why = Problem::with("the new version cannot be installed", &error);
                    (why, error)
                })
            }
            Err(problem) => Err(told(problem)),
        };
        let done = match done {
            Err(error) => Err(error),
            Ok(outcome) => match programs.activate(&slot, &mut state).await {
                Ok(()) => Ok(outcome),
                Err(NotActive::Never(problem)) => Err(told(problem)),
                Err(NotActive::Yet(problem)) => {
                    tracing::warn!(plugin = id, %problem, "a new version works later");
                    drop(state);
                    programs.wake(id);
                    return Err(still_changing());
                }
            },
        };
        match done {
            Ok(mut outcome) => {
                drop(state);
                programs.wake(id);
                if let InstallOutcome::Installed { plugin } = &mut outcome {
                    self.complete(cx, plugin).await;
                }
                Ok(outcome)
            }
            Err((why, error)) => {
                let back = programs.take_back(id, &mut state, Some(why.clone())).await;
                drop(state);
                // The keeper starts the old version, or tries again to take the change back.
                programs.wake(id);
                match back {
                    Ok(()) => Err(error),
                    Err(problem) => Err(failed(&why.and(&problem))),
                }
            }
        }
    }

    /// Asks for the purge of a removed process plugin. From here on nothing can switch it on
    /// again; the keeper deletes it. Answers after the purge, or after a while when it takes
    /// longer: then the plugin's program shows the state `purging`.
    pub(crate) async fn purge_program(&self, cx: &Ctx, id: &str) -> Result<(), PluginsError> {
        let programs = self.programs()?;
        self.begin_purge(cx, id).await?;
        // The first look at a slot starts its keeper.
        programs.slot(id);
        programs.wake(id);
        match programs.purge_outcome(id).await {
            Ok(None) => Ok(()),
            Ok(Some(problem)) | Err(problem) => Err(failed(&problem)),
        }
    }

    async fn begin_purge(&self, cx: &Ctx, id: &str) -> Result<(), PluginsError> {
        let mut tx = self.begin(cx).await?;
        repo::lock_installs(&mut tx).await.map_err(sqlx_err)?;
        let plugins = self.rows(&mut tx, true).await.map_err(sqlx_err)?;
        let plugin = plugins
            .iter()
            .find(|r| r.id == id)
            .ok_or(PluginsError::NotFound)?;
        if plugin.state != PluginState::Maintenance.as_str() {
            return Err(PluginsError::NotInMaintenance);
        }
        let blockers = self.deps.safeguards.blockers(cx, id).await?;
        if !blockers.is_empty() {
            return Err(PluginsError::PurgeBlocked(blockers));
        }
        let row = rows::one(&mut tx, id).await.map_err(sqlx_err)?;
        let step = row.as_ref().map_or(Step::Ready, rows::ProgramRow::step);
        if !matches!(step, Step::Ready | Step::Purging) {
            return Err(PluginsError::InvalidState("changing"));
        }
        let oldest = row.map_or_else(|| "0.0.0".to_owned(), |r| r.oldest_program);
        rows::begin(&mut tx, id, Step::Purging, None, &[], &oldest)
            .await
            .map_err(sqlx_err)?;
        rows::set_problem(&mut tx, id, None)
            .await
            .map_err(sqlx_err)?;
        if step != Step::Purging {
            let from = PluginState::Maintenance.as_str();
            audit::record(&mut tx, cx, "purge", id, from, PURGING).await?;
        }
        tx.commit().await.map_err(|e| db(&e))
    }
}

/// Runs a change to its end, also when the request that asked for it is given up or it takes
/// longer than a request may. `hold` makes a move of the instance wait for it, also after the
/// request.
pub(crate) async fn to_the_end<T: Send + 'static>(
    hold: Hold,
    change: impl Future<Output = Result<T, PluginsError>> + Send + 'static,
) -> Result<T, PluginsError> {
    let change = async move {
        let _hold = hold;
        change.await
    };
    match tokio::time::timeout(CHANGE_WAIT, tokio::spawn(change)).await {
        Ok(ended) => ended.map_err(|e| internal(&e))?,
        Err(_) => Err(still_changing()),
    }
}

fn still_changing() -> PluginsError {
    PluginsError::Refused {
        code: "still_changing",
        message: "this takes longer and goes on; the list of plugins shows when it is done"
            .to_owned(),
        details: None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_change_that_takes_long_goes_on_after_the_answer() {
        let done = Arc::new(AtomicBool::new(false));
        let mark = done.clone();
        let answer = to_the_end(Box::new(()), async move {
            tokio::time::sleep(Duration::from_secs(300)).await;
            mark.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await;
        let error = answer.expect_err("it is not done yet");
        assert_eq!(error.module_code(), Some("still_changing"));
        assert!(!done.load(Ordering::SeqCst));
        tokio::time::sleep(Duration::from_secs(300)).await;
        assert!(done.load(Ordering::SeqCst));
    }
}
