//! Plugins that are programs of their own (tier `process`): installing, starting, watching,
//! updating, taking back and removing them.
//!
//! * [`store`]: the packages on disk, one folder for each version;
//! * [`area`]: the plugin's schema, its roles and its migrations;
//! * [`program`]: one run of the program;
//! * [`keeper`]: which program must run now, and starting it again when it stops;
//! * [`change`]: install, update, the way back and purge, each safe to interrupt;
//! * [`moving`]: taking the plugins along when the instance moves to another server;
//! * [`check`]: whether a program offers what its approved manifest says;
//! * [`calls`]: what the rest of the server asks of a running plugin;
//! * [`websocket`]: the WebSockets it speaks with browsers;
//! * [`contracts`]: the contracts that plugins answer;
//! * [`shell`]: the same for the review queue and the Inbox.

mod area;
mod calls;
mod change;
mod check;
mod contracts;
mod data;
mod keeper;
mod moving;
mod problem;
mod program;
pub(crate) mod repo;
mod shell;
mod store;
mod websocket;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use sqlx::PgConnection;
use wrapt_config::Secret;
use wrapt_core::refs::Ref;
use wrapt_core::{Clock, Ctx};
use wrapt_db::{Db, Tx};
use wrapt_plugin_link::wire::{Describe, KnownPrefix, SettingValue};
use wrapt_plugin_link::{Link, Mode, Sealer};
use wrapt_plugin_sdk::manifest::Manifest;
use wrapt_plugin_sdk::web::{self, WebFile};

pub use calls::{CallError, PluginCall, ProcessPrivacy, ProcessTools, forward_routes, lasting};
pub(crate) use change::{Fetched, PURGING, to_the_end};
pub use check::described_settings;
pub use contracts::PluginCarrier;
use keeper::Slot;
pub use moving::{
    Destination, MoveProblem, Mover, Place, arriving_folder, delete_packages, drop_places,
    places_in, this_server,
};
pub use shell::ShellParts;
pub use store::PROGRAMS;
pub use websocket::{PluginSocket, WebSocketPath};

use crate::PluginsPolicy;

/// Saves and restores one schema of the server's database.
#[async_trait]
pub trait SchemaDumps: Send + Sync {
    /// Writes the schema with its data to the new file `to`.
    ///
    /// # Errors
    /// What went wrong, in plain words.
    async fn dump(&self, schema: &str, owner: &str, to: &Path) -> Result<(), String>;

    /// Fills the empty schema from such a file, as `owner`. All of it or nothing.
    ///
    /// # Errors
    /// What went wrong, in plain words.
    async fn restore(&self, schema: &str, owner: &str, from: &Path) -> Result<(), String>;
}

/// A record of a plugin, as the register of records knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnRecord {
    /// Its id.
    pub id: uuid::Uuid,
    /// Its reference, such as `CNT-1`.
    pub reference: Ref,
    /// Its type, such as `counter`.
    pub kind: String,
}

/// What a plugin owns and may use in the tables all modules share.
#[async_trait]
pub trait SharedData: Send + Sync {
    /// Writes the plugin's names and rights: its prefixes, its events, jobs and queues, and what
    /// it may read of others. Replaces what was there. `conn` acts as the migrator, in a
    /// transaction; `login` and `owner` are the plugin's roles.
    ///
    /// # Errors
    /// What went wrong, in plain words: also a name that belongs to somebody else.
    async fn register(
        &self,
        conn: &mut PgConnection,
        manifest: &Manifest,
        describe: &Describe,
        login: &str,
        owner: &str,
    ) -> Result<(), String>;

    /// Takes the plugin's rights away again, before its roles go. `conn` acts as the migrator.
    /// Safe to repeat, also when `owner`, the role of its schema, is gone.
    ///
    /// # Errors
    /// What went wrong, in plain words.
    async fn forget(
        &self,
        conn: &mut PgConnection,
        plugin: &str,
        owner: &str,
    ) -> Result<(), String>;

    /// What those of `ids` are that are records of `module`, in the same order.
    ///
    /// # Errors
    /// What went wrong, in plain words.
    async fn own_records(&self, module: &str, ids: &[uuid::Uuid])
    -> Result<Vec<OwnRecord>, String>;

    /// Whether a job of one of these kinds waits or runs.
    ///
    /// # Errors
    /// What went wrong, in plain words.
    async fn work_waits(&self, kinds: &[String]) -> Result<bool, String>;

    /// The values of these settings. `fresh`: as the database has them now.
    ///
    /// # Errors
    /// What went wrong, in plain words: also a key that Wrapt does not have, because a plugin
    /// must never take a missing setting for one that is off.
    async fn settings(&self, keys: &[String], fresh: bool) -> Result<Vec<SettingValue>, String>;

    /// The key prefixes of the server's own modules.
    fn prefixes(&self) -> Vec<KnownPrefix>;

    /// Whether a privacy request is under way: a handler of it waits or runs.
    ///
    /// # Errors
    /// What went wrong, in plain words.
    async fn privacy_work_waits(&self) -> Result<bool, String>;

    /// The plugin is installed again: what a purge closed for its `module` opens.
    ///
    /// # Errors
    /// What went wrong, in plain words.
    async fn reopen(&self, module: &str) -> Result<(), String>;

    /// Removes what the plugin has there, by the rules of a purge. Safe to repeat.
    ///
    /// # Errors
    /// What went wrong, in plain words.
    async fn purge(&self, cx: &Ctx, manifest: &Manifest, describe: &Describe)
    -> Result<(), String>;
}

/// Counts as work under way until it is dropped.
pub type Hold = Box<dyn std::any::Any + Send + Sync>;

/// Whether this instance works, or moves to another server.
#[async_trait]
pub trait Instance: Send + Sync {
    /// The mode as this server knows it now.
    fn mode(&self) -> wrapt_relocation_api::Mode;

    /// Counts a piece of work that writes. A move waits until nothing is counted, so count first
    /// and read the mode afterwards: then the work is counted, or it sees the move.
    fn hold(&self) -> Hold;

    /// Ends when the mode is another than `seen`.
    async fn changed(&self, seen: wrapt_relocation_api::Mode);
}

/// What a plugin may ask of the server.
pub trait CoreSide: Send + Sync {
    /// The routes below `/_core/v0` for the plugin of this approved manifest. `sealer` makes the
    /// callers it gets back.
    fn router(&self, manifest: &Manifest, sealer: &Sealer) -> axum::Router;
}

/// A plugin that is a program of its own and has data in this instance.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct KeptProgram {
    /// Its name for people.
    pub name: String,
    /// It was removed, and its data was not deleted yet.
    pub removed: bool,
}

/// The plugins that are programs of their own and are installed, removed without a purge, or on
/// their way.
///
/// # Errors
/// The database's error.
pub async fn kept_programs(db: &Db, cx: &Ctx) -> Result<Vec<KeptProgram>, wrapt_db::DbError> {
    let mut tx = Tx::begin(db, crate::SCHEMA, cx).await?;
    let programs = sqlx::query_as(
        "SELECT COALESCE(v.manifest->'plugin'->>'name', k.id) AS name, \
           COALESCE(p.state = 'maintenance', false) AS removed \
         FROM (SELECT id FROM plugins.plugin WHERE tier = 'process' AND state <> 'purged' \
               UNION SELECT plugin_id FROM plugins.program) AS k \
         LEFT JOIN plugins.plugin p ON p.id = k.id AND p.tier = 'process' \
         LEFT JOIN plugins.plugin_version v \
           ON v.plugin_id = p.id AND v.version = p.installed_version \
         ORDER BY 1",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(programs)
}

/// Told when what the installed programs offer has changed: after a new `describe`, after a plugin
/// was switched on or off, after a purge. Every process of the server hears it, also when another
/// one made the change.
pub type OffersHook = Arc<dyn Fn(&Programs, &[Offer]) + Send + Sync>;

/// What the programs need from the server.
pub struct ProgramsDeps {
    /// The server's pool.
    pub db: Db,
    /// The login that may create roles and schemas. A server without one cannot run programs.
    pub migrator_url: Secret,
    /// The clock.
    pub clock: Arc<dyn Clock>,
    /// Saves a schema before an update.
    pub dumps: Arc<dyn SchemaDumps>,
    /// The tables all modules share.
    pub shared: Arc<dyn SharedData>,
    /// What a plugin may ask of the server.
    pub core: Arc<dyn CoreSide>,
    /// Whether the instance works or moves: no plugin works while it is copied.
    pub instance: Arc<dyn Instance>,
    /// The address people use for this instance.
    pub origin: String,
    /// The release of the server.
    pub wrapt: String,
    /// The pause before the first new start of a program that stopped; it doubles each time.
    pub first_pause: Duration,
}

impl std::fmt::Debug for ProgramsDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProgramsDeps").finish_non_exhaustive()
    }
}

/// A running program, for the parts of the server that call it.
#[derive(Debug, Clone)]
pub(crate) struct Live {
    pub link: Link,
    pub sealer: Sealer,
    pub mode: Mode,
    pub version: String,
    pub log: tokio::sync::mpsc::WeakSender<String>,
}

/// An installed process plugin as the server knows it, also while its program does not run.
#[derive(Debug, Clone)]
pub struct Offer {
    /// The plugin's id.
    pub id: String,
    /// The approved manifest of the installed version.
    pub manifest: Arc<Manifest>,
    /// What its program offers.
    pub describe: Arc<Describe>,
    /// Its screens, when it has any.
    pub web: Option<Arc<WebFile>>,
    /// Whether the plugin is on.
    pub enabled: bool,
}

impl Offer {
    /// The first parts of the paths of its pages. No project may have one of them as its address.
    #[must_use]
    pub fn addresses(&self) -> Vec<String> {
        addresses(&self.id, self.web.as_deref())
    }
}

/// See [`Offer::addresses`].
pub(crate) fn addresses(id: &str, web: Option<&WebFile>) -> Vec<String> {
    let mut all = vec![id.to_owned()];
    all.extend(
        web.iter()
            .flat_map(|web| web.addresses())
            .map(str::to_owned),
    );
    all.sort();
    all.dedup();
    all
}

pub(crate) struct Inner {
    deps: ProgramsDeps,
    policy: Arc<dyn PluginsPolicy>,
    slots: RwLock<BTreeMap<String, Arc<Slot>>>,
    offers: RwLock<Arc<Vec<Offer>>>,
    /// Told in this order, one change at a time.
    on_offers: std::sync::Mutex<Vec<OffersHook>>,
    /// Told when a purge is over.
    on_change: std::sync::OnceLock<crate::service::ChangeHook>,
    /// Runs until the server stops; every keeper hangs on it.
    keepers: tokio_util::task::TaskTracker,
    stop: tokio_util::sync::CancellationToken,
    running: tokio::sync::watch::Sender<bool>,
}

/// The programs of the installed process plugins. Cheap to clone.
#[derive(Clone)]
pub struct Programs(Arc<Inner>);

/// [`Programs`] held by something they must not keep alive.
#[derive(Clone)]
pub struct WeakPrograms(std::sync::Weak<Inner>);

impl WeakPrograms {
    /// The programs, while the server has them.
    #[must_use]
    pub fn upgrade(&self) -> Option<Programs> {
        self.0.upgrade().map(Programs)
    }
}

impl std::fmt::Debug for Programs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Programs").finish_non_exhaustive()
    }
}

/// A folder for a download that is not checked yet.
pub(crate) fn staging(
    store: &Path,
) -> Result<tempfile::TempDir, wrapt_plugin_sdk::refusal::Refusal> {
    store::Folder::staging(store).map_err(|e| {
        wrapt_plugin_sdk::refusal::Refusal::FetchFailed(format!(
            "the plugin store cannot be written: {e}"
        ))
    })
}

impl Programs {
    /// Nothing runs until [`run`](Self::run) is called.
    #[must_use]
    pub fn new(deps: ProgramsDeps, policy: Arc<dyn PluginsPolicy>) -> Self {
        Self(Arc::new(Inner {
            deps,
            policy,
            slots: RwLock::default(),
            offers: RwLock::default(),
            on_offers: std::sync::Mutex::default(),
            on_change: std::sync::OnceLock::new(),
            keepers: tokio_util::task::TaskTracker::new(),
            stop: tokio_util::sync::CancellationToken::new(),
            running: tokio::sync::watch::Sender::new(false),
        }))
    }

    /// What a plugin may ask of this server.
    #[must_use]
    pub fn core(&self) -> &Arc<dyn CoreSide> {
        &self.0.deps.core
    }

    /// See [`WeakPrograms`].
    #[must_use]
    pub fn downgrade(&self) -> WeakPrograms {
        WeakPrograms(Arc::downgrade(&self.0))
    }

    /// Adds somebody who is told when the offers change, after those added before. It hears of the
    /// present ones at once.
    pub fn on_offers(&self, hook: OffersHook) {
        let mut hooks = self.hooks();
        let offers = self.offers();
        if !offers.is_empty() {
            hook(self, &offers);
        }
        hooks.push(hook);
    }

    fn hooks(&self) -> std::sync::MutexGuard<'_, Vec<OffersHook>> {
        let hooks = self.0.on_offers.lock();
        hooks.unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn on_change(&self, hook: crate::service::ChangeHook) {
        let _ = self.0.on_change.set(hook);
    }

    /// The plugin's place in the database.
    fn area(&self, id: &str) -> area::Area {
        area::Area::of(id, &self.0.deps.migrator_url)
    }

    /// The module of the installed process plugin `id`, the first part of all its names.
    #[must_use]
    pub fn module_of(&self, id: &str) -> Option<String> {
        self.offers()
            .iter()
            .find(|o| o.id == id)
            .map(|o| o.manifest.namespace())
    }

    fn cx(&self) -> Ctx {
        Ctx::system("plugins.programs", self.0.deps.clock.clone())
    }

    async fn begin(&self) -> Result<Tx, String> {
        Tx::begin(&self.0.deps.db, crate::SCHEMA, &self.cx())
            .await
            .map_err(|e| format!("the database cannot be reached: {e}"))
    }

    /// The installed process plugins with what they offer, by id.
    #[must_use]
    pub fn offers(&self) -> Arc<Vec<Offer>> {
        self.0
            .offers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// What the package of an installed version says about its screens. Without it the plugin
    /// works, and the app shows nothing of it.
    async fn web(&self, manifest: &Manifest) -> Option<WebFile> {
        let id = &manifest.plugin.id;
        let package = self
            .folder(id)
            .package(&manifest.plugin.version.to_string());
        let text = match tokio::fs::read_to_string(package.join(web::FILE)).await {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => {
                tracing::error!(plugin = id, %error, "a plugin's screens cannot be read");
                return None;
            }
        };
        // The problem quotes the file. Whoever installed the plugin has read it there.
        WebFile::parse(&text)
            .inspect_err(|_| tracing::error!(plugin = id, "a plugin's screens cannot be used"))
            .ok()
    }

    /// The plugins of marketplaces of ours, as they are now: an administrator who gives one of
    /// them other keys ends its trust.
    pub(crate) async fn ours(&self) -> std::collections::BTreeSet<String> {
        let read = async {
            let mut tx = self.begin().await?;
            let ids: Vec<String> = sqlx::query_scalar(
                "SELECT p.id FROM plugins.plugin p \
                 JOIN plugins.marketplace m ON m.id = p.marketplace_id \
                 WHERE p.tier = 'process' AND m.trust = 'first-party'",
            )
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
            let _ = tx.rollback().await;
            Ok::<_, String>(ids)
        };
        match read.await {
            Ok(ids) => ids.into_iter().collect(),
            Err(problem) => {
                tracing::error!(problem, "no plugin counts as one of ours");
                std::collections::BTreeSet::new()
            }
        }
    }

    /// The folder with the built screens of an installed plugin: of the version it has, and of
    /// the one before for pages that are still open.
    #[must_use]
    pub fn screens(&self, id: &str, version: &str) -> Option<std::path::PathBuf> {
        let known = self.offers().iter().any(|offer| offer.id == id);
        let version: semver::Version = version.parse().ok()?;
        known.then(|| self.folder(id).screens(&version.to_string()))
    }

    /// The plugin was removed: the screens of the version before go. A change that is under way
    /// ends first.
    pub(crate) fn removed(&self, id: &str) {
        let (programs, id) = (self.clone(), id.to_owned());
        tokio::spawn(async move {
            let slot = programs.slot(&id);
            let _state = slot.state.lock().await;
            if let Some(offer) = programs.offers().iter().find(|offer| offer.id == id) {
                let version = offer.manifest.plugin.version.to_string();
                programs.folder(&id).keep_only(&version, None);
            }
        });
    }

    /// Reads the offers again; tells the hook when they changed.
    pub async fn load_offers(&self) -> Result<(), String> {
        let sql = |e: sqlx::Error| format!("the installed plugins cannot be read: {e}");
        let mut tx = self.begin().await?;
        let rows: Vec<(String, String, serde_json::Value, serde_json::Value)> = sqlx::query_as(
            "SELECT p.id, p.state, v.manifest, g.described FROM plugins.plugin p \
             JOIN plugins.plugin_version v \
               ON v.plugin_id = p.id AND v.version = p.installed_version \
             JOIN plugins.program g ON g.plugin_id = p.id \
             WHERE p.tier = 'process' AND p.state <> 'purged' AND g.described IS NOT NULL \
             ORDER BY p.id",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(sql)?;
        let _ = tx.rollback().await;
        let mut offers = Vec::with_capacity(rows.len());
        for (id, state, manifest, described) in rows {
            match (
                serde_json::from_value::<Manifest>(manifest),
                serde_json::from_value(described),
            ) {
                (Ok(manifest), Ok(describe)) => offers.push(Offer {
                    web: self.web(&manifest).await.map(Arc::new),
                    id,
                    manifest: Arc::new(manifest),
                    describe: Arc::new(describe),
                    enabled: state == "enabled",
                }),
                _ => tracing::error!(plugin = id, "a stored manifest cannot be read"),
            }
        }
        let same = |a: &Offer, b: &Offer| {
            a.id == b.id
                && a.enabled == b.enabled
                && a.manifest == b.manifest
                && a.web == b.web
                && a.describe == b.describe
        };
        let changed = {
            let mut now = self
                .0
                .offers
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let changed = now.len() != offers.len()
                || !now.iter().zip(&offers).all(|(old, new)| same(old, new));
            *now = Arc::new(offers);
            changed
        };
        if changed {
            // Every program knows the prefixes of the others.
            for offer in self.offers().iter() {
                self.wake(&offer.id);
            }
            // The offers are read inside: of two changes at once, the older is never told last.
            let hooks = self.hooks();
            let offers = self.offers();
            for hook in &*hooks {
                hook(self, &offers);
            }
        }
        Ok(())
    }
}
