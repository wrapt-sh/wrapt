//! Taking the process plugins along when the instance moves to another server.
//!
//! On the old server everything that can go wrong shows before anything stops: whether each
//! plugin runs ([`Plugins::programs_run`]), and whether its package for the new server is here
//! ([`Plugins::movers`]). That holds for a plugin that is off or removed too. Its data moves, and
//! only its program can answer when somebody asks for that data or for its deletion.
//!
//! On the new server a plugin gets its roles before the shared tables arrive, which say what the
//! roles may use; then its package, which is checked against the approved version again; then its
//! schema. At the end every program starts once, paused ([`Programs::all_start`]). Passwords do
//! not travel: each start makes a new one.

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::http::Method;
use sqlx::FromRow;
use tokio_util::task::TaskTracker;
use wrapt_config::Secret;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_plugin_link::Call;
use wrapt_plugin_link::wire::{Health, PLUGIN};
use wrapt_plugin_sdk::manifest::{Manifest, Options};
use wrapt_plugin_sdk::marketplace::{Reading, VersionEntry};
use wrapt_plugin_sdk::package;
use wrapt_plugin_sdk::process::{MAX_ID_LEN, PROTOCOL, platform, platform_name};

use super::area::{self, Area};
use super::change::TAKEN_BACK;
use super::keeper::Status;
use super::problem::Problem;
use super::store::{Folder, archive_in_store};
use super::{Live, Programs};
use crate::fetch;
use crate::install::{FIRST_PARTY, pins};
use crate::official::arrived_index;
use crate::repo::{self, MarketRow};
use crate::service::Plugins;

/// How long a program that is starting gets until it counts as one that does not run.
const PATIENCE: Duration = Duration::from_secs(30);
/// How long a program may take to start on the new server.
const START: Duration = Duration::from_secs(90);
/// What an administrator can always do about a plugin that holds a move up.
const WAYS_OUT: &str =
    "Update or repair the plugin, or remove and purge it, which deletes its data. Then move.";

/// Why the plugins cannot move, and what to do: a sentence for the administrator that names the
/// plugin.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct MoveProblem(String);

impl MoveProblem {
    fn failed(error: impl std::fmt::Display) -> Self {
        Self(format!("The plugins could not be moved: {error}."))
    }
}

/// What the new server says about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    /// The platform its programs are built for.
    pub platform: String,
    /// The version of the contract between its Wrapt and a plugin.
    pub protocol: u32,
    /// The release of its Wrapt.
    pub wrapt: semver::Version,
}

/// A plugin that moves, and where its parts are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mover {
    /// Its id.
    pub id: String,
    /// Its name for people.
    pub name: String,
    /// The installed version.
    pub version: String,
    /// Its database schema.
    pub schema: String,
    /// The role that owns the schema.
    pub owner: String,
    /// The package for the new server, as a path in the plugin store.
    pub archive: String,
    /// What the package takes there, packed and unpacked.
    pub bytes: u64,
}

/// A plugin's place in the database of the new server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// Its schema, which is there and empty.
    pub schema: String,
    /// The role that owns it.
    pub owner: String,
}

#[derive(Debug, FromRow)]
struct Row {
    id: String,
    state: String,
    version: String,
    sha256: String,
    manifest: serde_json::Value,
    marketplace_id: String,
    step: Option<String>,
    problem: Option<String>,
}

/// An installed version as it was approved, and what its marketplace says about it.
struct Approved {
    manifest: Manifest,
    /// The hash of the package this server runs.
    sha256: String,
    entry: Option<VersionEntry>,
    /// The plugin may be one of ours.
    first_party: bool,
    /// How the marketplace is called.
    marketplace: String,
}

impl Approved {
    /// `index_of` gives the list of a marketplace.
    async fn read(
        tx: &mut Tx,
        row: &Row,
        index_of: impl Fn(&MarketRow) -> Option<Reading>,
    ) -> Result<Self, MoveProblem> {
        let manifest: Manifest = serde_json::from_value(row.manifest.clone())
            .map_err(|e| MoveProblem::failed(format!("the manifest of {}: {e}", row.id)))?;
        let market = repo::market(tx, &row.marketplace_id)
            .await
            .map_err(MoveProblem::failed)?;
        let index = market.as_ref().and_then(index_of);
        let plugin = index
            .as_ref()
            .and_then(|index| index.find(&row.id).ok().flatten());
        let entry = plugin.and_then(|plugin| {
            let approved =
                |v: &&VersionEntry| v.version == manifest.plugin.version && pins(v, &row.sha256);
            plugin.versions.iter().find(approved).cloned()
        });
        Ok(Self {
            manifest,
            sha256: row.sha256.clone(),
            entry,
            first_party: market.as_ref().is_some_and(|m| m.trust == FIRST_PARTY),
            marketplace: market
                .and_then(|m| m.name)
                .unwrap_or_else(|| row.marketplace_id.clone()),
        })
    }

    /// The hash the package for `platform` must have. The index lists one for each platform beside
    /// the one that was approved here. Without it only the package this server runs is known.
    fn hash_for(&self, platform: &str) -> Option<&str> {
        match &self.entry {
            Some(entry) => Some(&entry.archive(Some(platform)).ok()?.sha256),
            None => Some(&self.sha256),
        }
    }
}

/// Whether `archive` has this hash and holds exactly the approved manifest.
async fn is_approved(
    archive: &Path,
    hash: &str,
    manifest: &Manifest,
    first_party: bool,
) -> Result<(), Problem> {
    let (archive, hash, manifest) = (archive.to_owned(), hash.to_owned(), manifest.clone());
    let check = move || {
        let actual = package::sha256(&archive).map_err(|e| e.to_string())?;
        if actual != hash {
            return Err("its hash is not the one that was approved".into());
        }
        let found = package::read_manifest(&archive, &Options { first_party })
            .map_err(|e| Problem::with("its manifest cannot be used", e))?;
        if found != manifest {
            return Err("its manifest is not the one that was approved".into());
        }
        package::check_migrations(&archive, &manifest)
            .map_err(|e| Problem::with("its migrations cannot be used", e))
    };
    tokio::task::spawn_blocking(check)
        .await
        .map_err(|e| e.to_string())?
}

/// What an archive takes, packed and unpacked.
async fn size(archive: &Path) -> Result<u64, String> {
    let archive = archive.to_owned();
    tokio::task::spawn_blocking(move || {
        let packed = std::fs::metadata(&archive).map_err(|e| e.to_string())?;
        let unpacked = package::unpacked_bytes(&archive).map_err(|e| e.to_string())?;
        Ok(packed.len().saturating_add(unpacked))
    })
    .await
    .map_err(|e| e.to_string())?
}

impl Plugins {
    async fn moving_rows(&self, cx: &Ctx) -> Result<Vec<(Row, Approved)>, MoveProblem> {
        self.rows_with(cx, |market| self.stored_index(market)).await
    }

    async fn rows_with(
        &self,
        cx: &Ctx,
        index_of: impl Fn(&MarketRow) -> Option<Reading>,
    ) -> Result<Vec<(Row, Approved)>, MoveProblem> {
        let mut tx = self.begin(cx).await.map_err(MoveProblem::failed)?;
        // An installation that is under way has no plugin yet.
        let unknown: Option<String> = sqlx::query_scalar(
            "SELECT g.plugin_id FROM plugins.program g \
             WHERE g.step <> 'ready' ORDER BY g.plugin_id LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(MoveProblem::failed)?;
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT p.id, p.state, p.installed_version AS version, v.sha256, v.manifest, \
               p.marketplace_id, g.step, g.problem \
             FROM plugins.plugin p \
             JOIN plugins.plugin_version v \
               ON v.plugin_id = p.id AND v.version = p.installed_version \
             LEFT JOIN plugins.program g ON g.plugin_id = p.id \
             WHERE p.tier = 'process' AND p.state <> 'purged' ORDER BY p.id",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(MoveProblem::failed)?;
        let mut all = Vec::with_capacity(rows.len());
        for row in rows {
            let approved = Approved::read(&mut tx, &row, &index_of).await?;
            all.push((row, approved));
        }
        let _ = tx.rollback().await;
        let changing = all
            .iter()
            .find(|(row, _)| row.step.as_deref() != Some("ready"))
            .map(|(_, approved)| approved.manifest.plugin.name.clone())
            .or(unknown);
        if let Some(name) = changing {
            return Err(MoveProblem(format!(
                "{name} is being installed, updated or deleted. Wait until that is done, then \
                     move."
            )));
        }
        Ok(all)
    }

    /// What the database says against a move: a plugin that does not run or is being changed.
    /// Nothing is downloaded or started. Answers how many plugins move.
    ///
    /// # Errors
    /// The first plugin that cannot move.
    pub async fn can_move(&self, cx: &Ctx) -> Result<usize, MoveProblem> {
        let all = self.moving_rows(cx).await?;
        for (row, approved) in &all {
            is_sound(row, approved)?;
        }
        Ok(all.len())
    }

    /// Whether every plugin runs now, also the ones that are off or removed: their programs are
    /// started for a moment.
    ///
    /// # Errors
    /// The first plugin that does not run.
    pub async fn programs_run(&self, cx: &Ctx) -> Result<(), MoveProblem> {
        let all = self.moving_rows(cx).await?;
        if all.is_empty() {
            return Ok(());
        }
        let programs = self.programs().map_err(MoveProblem::failed)?;
        for (row, approved) in all {
            programs
                .answers(&row.id, row.state == "enabled")
                .await
                .map_err(|problem| {
                    let why = problem.for_administrators();
                    not_running(&approved.manifest.plugin.name, &why)
                })?;
        }
        Ok(())
    }

    /// The plugins that move, each with its checked package for the new server in this server's
    /// store. A package that is not there is downloaded from the plugin's marketplace.
    ///
    /// # Errors
    /// The first plugin that cannot move.
    pub async fn movers(&self, cx: &Ctx, to: &Destination) -> Result<Vec<Mover>, MoveProblem> {
        let mut movers = Vec::new();
        for (row, approved) in self.moving_rows(cx).await? {
            is_sound(&row, &approved)?;
            fits(&row, &approved, to)?;
            let archive = self.package_for(&row, &approved, &to.platform).await?;
            let area = self.programs().map_err(MoveProblem::failed)?.area(&row.id);
            movers.push(Mover {
                bytes: size(&archive).await.map_err(MoveProblem::failed)?,
                name: approved.manifest.plugin.name,
                schema: area.schema().to_owned(),
                owner: area.owner().to_owned(),
                archive: archive_in_store(&row.id, &row.version, &to.platform),
                id: row.id,
                version: row.version,
            });
        }
        Ok(movers)
    }

    /// The checked package of an installed version for `platform`.
    async fn package_for(
        &self,
        row: &Row,
        approved: &Approved,
        platform: &str,
    ) -> Result<PathBuf, MoveProblem> {
        let Approved {
            manifest,
            first_party,
            ..
        } = approved;
        let store = self.deps.policy.store_dir();
        let folder = Folder::of(&store, &row.id);
        let kept = folder.archive(&row.version, platform);
        let entry = approved
            .entry
            .as_ref()
            .and_then(|e| e.archive(Some(platform)).ok());
        let hash = entry.map_or(&approved.sha256, |e| &e.sha256);
        if kept.is_file() {
            match is_approved(&kept, hash, manifest, *first_party).await {
                Ok(()) => return Ok(kept),
                Err(problem) => {
                    tracing::warn!(plugin = row.id, %problem, "a kept package is fetched again");
                }
            }
        }
        let Some(entry) = entry else {
            return Err(no_package(row, approved, platform));
        };
        let fetched = async {
            let staging = Folder::staging(&store).map_err(|e| e.to_string())?;
            let local = self.deps.policy.allow_local_sources();
            let archive = fetch::fetch_archive(entry, local, staging.path())
                .await
                .map_err(|e| e.to_string())?;
            is_approved(&archive, hash, manifest, *first_party)
                .await
                .map_err(|problem| problem.for_administrators())?;
            folder
                .keep_archive(&archive, &row.version, platform)
                .map_err(|e| e.to_string())
        };
        fetched.await.map_err(|problem: String| {
            MoveProblem(format!(
                "The package of {} {} for the new server ({}) did not come from {}: {problem}. \
                     Try again later, or remove and purge the plugin, which deletes its data.",
                manifest.plugin.name,
                row.version,
                platform_name(platform),
                approved.marketplace,
            ))
        })
    }

    /// The move is off: packages for another platform go.
    pub async fn forget_movers(&self, cx: &Ctx) {
        let Ok(all) = self.moving_rows(cx).await else {
            return;
        };
        let store = self.deps.policy.store_dir();
        for (row, _) in all {
            Folder::of(&store, &row.id).keep_archive_of(&row.version);
        }
    }

    // ------------------------------------------------------------ on the new server

    /// Creates the roles of plugins that arrive, in a database that is empty. What an earlier try
    /// left is removed first.
    ///
    /// # Errors
    /// What went wrong, in plain words.
    pub async fn arriving_roles(&self, ids: &[String]) -> Result<(), String> {
        let programs = self.programs().map_err(|e| e.to_string())?;
        let url = &programs.0.deps.migrator_url;
        drop_places(url, ids).await?;
        let create = async {
            let mut conn = area::admin(url).await?;
            for id in ids {
                programs.area(id).create_roles(&mut conn).await?;
            }
            Ok(())
        };
        create
            .await
            .map_err(|problem: Problem| problem.for_administrators())
    }

    /// Checks the package of a plugin whose rows have arrived against its approved version, and
    /// puts it in `store`. What writes there is one of `tasks`: it goes on when nobody waits for
    /// this any more.
    ///
    /// # Errors
    /// What is wrong with the package.
    pub async fn arriving_package(
        &self,
        cx: &Ctx,
        store: &Path,
        id: &str,
        archive: &Path,
        tasks: &TaskTracker,
    ) -> Result<(), MoveProblem> {
        let here = platform()
            .ok_or_else(|| MoveProblem::failed("no plugin runs on this kind of computer"))?;
        let (row, approved) = self.arriving(cx, id).await?;
        let Approved {
            manifest,
            first_party,
            ..
        } = &approved;
        // The old server asked the same of what this one said when it was connected.
        let this = Destination {
            platform: here.to_owned(),
            protocol: PROTOCOL,
            wrapt: self.deps.policy.core_version(),
        };
        fits(&row, &approved, &this)?;
        let refused = |problem: String| {
            MoveProblem(format!(
                "The package of {} {} that arrived is not usable: {problem}.",
                manifest.plugin.name, row.version
            ))
        };
        let hash = approved
            .hash_for(here)
            .ok_or_else(|| refused("its marketplace has none for this server".to_owned()))?;
        is_approved(archive, hash, manifest, *first_party)
            .await
            .map_err(|problem| refused(problem.for_administrators()))?;
        let folder = Folder::of(store, id);
        let (from, version, checked) = (archive.to_owned(), row.version.clone(), manifest.clone());
        let unpack = move || {
            folder.unpack(&from, &version)?;
            package::check_unpacked_migrations(&folder.package(&version), &checked)?;
            folder.keep_archive(&from, &version, here)
        };
        tasks
            .spawn_blocking(unpack)
            .await
            .map_err(MoveProblem::failed)?
            .map_err(|e| refused(e.to_string()))?;
        // From here on this is the package that the server runs.
        let mut tx = self.begin(cx).await.map_err(MoveProblem::failed)?;
        sqlx::query(
            "UPDATE plugins.plugin_version SET sha256 = $3 WHERE plugin_id = $1 AND version = $2",
        )
        .bind(id)
        .bind(&row.version)
        .bind(hash)
        .execute(&mut *tx)
        .await
        .map_err(MoveProblem::failed)?;
        tx.commit().await.map_err(MoveProblem::failed)
    }

    /// Creates the empty schema of a plugin whose rows have arrived.
    ///
    /// # Errors
    /// What went wrong.
    pub async fn arriving_schema(&self, cx: &Ctx, id: &str) -> Result<Place, MoveProblem> {
        let (_, approved) = self.arriving(cx, id).await?;
        let programs = self.programs().map_err(MoveProblem::failed)?;
        let area = programs.area(id);
        let create = async {
            let mut conn = area::admin(&programs.0.deps.migrator_url).await?;
            if let Some(database) = &approved.manifest.database {
                area.extensions(&mut conn, &database.extensions).await?;
            }
            area.create_schema(&mut conn).await
        };
        create
            .await
            .map_err(|problem: Problem| MoveProblem::failed(problem.for_administrators()))?;
        Ok(Place {
            schema: area.schema().to_owned(),
            owner: area.owner().to_owned(),
        })
    }

    async fn arriving(&self, cx: &Ctx, id: &str) -> Result<(Row, Approved), MoveProblem> {
        let all = self.rows_with(cx, arrived_index).await?;
        all.into_iter()
            .find(|(row, _)| row.id == id)
            .ok_or_else(|| MoveProblem::failed(format!("{id:?} is not installed in the copy")))
    }
}

/// Whether the last thing this server knows about the plugin's program is good.
fn is_sound(row: &Row, approved: &Approved) -> Result<(), MoveProblem> {
    // The older version runs then.
    let problem = row.problem.as_ref().filter(|p| !p.starts_with(TAKEN_BACK));
    problem.map_or(Ok(()), |problem| {
        Err(not_running(&approved.manifest.plugin.name, problem))
    })
}

/// Whether the new server can run the plugin, and a package for it is known.
fn fits(row: &Row, approved: &Approved, to: &Destination) -> Result<(), MoveProblem> {
    let Manifest { plugin, compat, .. } = &approved.manifest;
    let protocol = approved.manifest.process.as_ref().map(|p| p.protocol);
    if !compat.fits_wrapt(&to.wrapt) || protocol != Some(to.protocol) {
        return Err(MoveProblem(format!(
            "{} {} does not run with Wrapt {}, which the new server has. {WAYS_OUT}",
            plugin.name, plugin.version, to.wrapt
        )));
    }
    let listed = |entry: &VersionEntry| entry.archive(Some(&to.platform)).is_ok();
    if platform() == Some(to.platform.as_str()) || approved.entry.as_ref().is_some_and(listed) {
        Ok(())
    } else {
        Err(no_package(row, approved, &to.platform))
    }
}

fn not_running(name: &str, problem: &str) -> MoveProblem {
    MoveProblem(format!(
        "{name} does not run on this server: {problem}. {WAYS_OUT}"
    ))
}

fn no_package(row: &Row, approved: &Approved, platform: &str) -> MoveProblem {
    let (name, version) = (&approved.manifest.plugin.name, &row.version);
    let market = &approved.marketplace;
    let there = platform_name(platform);
    let detail = if row.state == "maintenance" {
        format!(
            "{name} was removed, and its data is still here. The new server needs the plugin to \
             answer when somebody asks for their data or for its deletion, but {market} has no \
             version {version} for {there}. Purge the plugin, which deletes its data, or move to a \
             server of the same kind as this one."
        )
    } else {
        format!(
            "{market} has no {name} {version} for {there}, which the new server is. Update the \
             plugin to a version that has one, remove and purge it, which deletes its data, or \
             move to a server of the same kind as this one."
        )
    };
    MoveProblem(detail)
}

fn usable_id(id: &str) -> Result<&str, String> {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    if id.len() <= MAX_ID_LEN
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && id.bytes().all(plain)
    {
        Ok(id)
    } else {
        Err(format!("{id:?} is not the id of a plugin"))
    }
}

/// Removes the places of these plugins from the database that `migrator` names: schema, roles and
/// rights. An instance that is emptied does it before its own schemas go, and again afterwards:
/// a role stays as long as a table of Wrapt names it.
///
/// # Errors
/// What went wrong, in plain words.
pub async fn drop_places(migrator: &Secret, ids: &[String]) -> Result<(), String> {
    if ids.is_empty() {
        return Ok(());
    }
    let in_our_words = |problem: Problem| problem.to_string();
    let mut conn = area::admin(migrator).await.map_err(in_our_words)?;
    for id in ids {
        Area::of(usable_id(id)?, migrator)
            .drop(&mut conn)
            .await
            .map_err(in_our_words)?;
    }
    Ok(())
}

/// The plugins that have a place in the database that `migrator` names.
///
/// # Errors
/// What went wrong, in plain words.
pub async fn places_in(migrator: &Secret) -> Result<Vec<String>, String> {
    let unreadable = |e: sqlx::Error| format!("the installed plugins cannot be read: {e}");
    let mut conn = area::admin(migrator).await.map_err(|e| e.to_string())?;
    let any: bool = sqlx::query_scalar("SELECT to_regclass('plugins.program') IS NOT NULL")
        .fetch_one(&mut conn)
        .await
        .map_err(unreadable)?;
    if !any {
        return Ok(Vec::new());
    }
    sqlx::query_scalar("SELECT plugin_id FROM plugins.program ORDER BY plugin_id")
        .fetch_all(&mut conn)
        .await
        .map_err(unreadable)
}

/// Where a package that arrives waits until it is checked. The folder goes when the value does.
///
/// # Errors
/// What went wrong, in plain words.
pub fn arriving_folder(store: &Path) -> Result<tempfile::TempDir, String> {
    Folder::staging(store).map_err(|e| format!("the plugin store cannot be written: {e}"))
}

/// Deletes the packages, logs and dumps of these plugins from `store`.
///
/// # Errors
/// What went wrong, in plain words.
pub fn delete_packages(store: &Path, ids: &[String]) -> Result<(), String> {
    for id in ids {
        Folder::of(store, usable_id(id)?)
            .remove()
            .map_err(|e| format!("the packages of {id} cannot be deleted: {e}"))?;
    }
    Ok(())
}

impl Programs {
    /// Whether the program of `id` runs and can work with its data. One that is off starts for it.
    async fn answers(&self, id: &str, enabled: bool) -> Result<(), Problem> {
        let path = format!("{PLUGIN}/health");
        let healthy = async |live: &Live| {
            let answer = live
                .link
                .json::<Health>(Call::new(Method::GET, &path))
                .await;
            answer
                .map(drop)
                .map_err(|e| Problem::asked("its program does not work", &e))
        };
        if enabled {
            let live = self.live(id, PATIENCE).await;
            healthy(&*live.ok_or_else(|| self.why_not(id))?).await
        } else {
            healthy(&self.care(id).await?.live).await
        }
    }

    /// Why the program of `id` does not run, as far as this server knows.
    fn why_not(&self, id: &str) -> Problem {
        match &*self.slot(id).status.borrow() {
            Status::Failed(_, problem) => problem.clone(),
            Status::Stopped | Status::Starting | Status::Running(_) => {
                "its program does not answer".into()
            }
        }
    }

    /// Waits until the program of every plugin has started on this server. Call it while
    /// [`run`](Self::run) runs, on a server that takes a move: there they all start, and stay
    /// paused.
    ///
    /// # Errors
    /// The first plugin that does not start.
    pub async fn all_start(&self) -> Result<(), MoveProblem> {
        self.load_offers().await.map_err(MoveProblem::failed)?;
        for offer in self.offers().iter() {
            let slot = self.slot(&offer.id);
            let mut status = slot.status.subscribe();
            let started = status.wait_for(|s| matches!(s, Status::Running(_) | Status::Failed(..)));
            let problem = match tokio::time::timeout(START, started).await {
                Ok(Ok(status)) => match &*status {
                    Status::Failed(_, problem) => problem.for_administrators(),
                    _ => continue,
                },
                _ => "its program did not start in time".to_owned(),
            };
            return Err(MoveProblem(format!(
                "{} arrived, but does not run on this server: {problem}.",
                offer.manifest.plugin.name
            )));
        }
        Ok(())
    }
}

/// The version of the contract with a plugin that this server speaks, and the platform of its
/// programs; `None` where no plugin runs.
#[must_use]
pub fn this_server() -> Option<(&'static str, u32)> {
    platform().map(|platform| (platform, PROTOCOL))
}
