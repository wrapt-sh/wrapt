//! What plugins that are programs of their own need from the rest of the server: their part of
//! the shared tables, a dump before an update, and their place in the server's routes, agent
//! tools, schedules and privacy register.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_config::Secret;
use wrapt_core::Ctx;
use wrapt_core::refs::Prefix;
use wrapt_core::time::Clock;
use wrapt_db::{Db, Tx};
use wrapt_events::Events;
use wrapt_files_api::FilesService;
use wrapt_graph::Graph;
use wrapt_jobs::{LateJobs, Misfire, ModuleSchedule, Overlap, PluginKind, PluginWork};
use wrapt_plugin_db::plugins::{self as rights, KeyPrefix, LinkKind, PluginRights};
use wrapt_plugin_link::wire::{Describe, KnownPrefix, SettingValue};
use wrapt_plugin_sdk::manifest::Manifest;
use wrapt_plugins::{
    Hold, Instance, Offer, OwnRecord, ProcessPrivacy, Programs, ProgramsDeps, SchemaDumps,
    SharedData,
};
use wrapt_privacy_api::{PrivacyEntry, PrivacyRegistry};
use wrapt_realtime::handshake::{RecheckBus, RecheckTarget};
use wrapt_relocation::mode::ModeWatcher;
use wrapt_relocation::pgtools::{PgConn, PgTools};
use wrapt_relocation_api::Mode;
use wrapt_search_api::SearchService;
use wrapt_settings::{SettingSpec, Settings, SettingsRegistry};
use wrapt_shell::ShellRegistry;

use crate::Platform;
use crate::supervise::Task;

/// The pause before the first new start of a program that stopped.
const FIRST_PAUSE: Duration = Duration::from_secs(1);
/// Records changed in one transaction of a purge.
const PAGE: i64 = 200;

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Whether the instance works, or moves to another server.
struct Moves(ModeWatcher);

#[async_trait]
impl Instance for Moves {
    fn mode(&self) -> Mode {
        self.0.mode()
    }

    fn hold(&self) -> Hold {
        Box::new(self.0.inflight().enter())
    }

    async fn changed(&self, seen: Mode) {
        let mut changes = self.0.subscribe();
        if changes.wait_for(|now| now.mode != seen).await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Dumps of one schema with the Postgres tools of the server.
struct Dumps {
    tools: Option<PathBuf>,
    migrator: Secret,
}

#[async_trait]
impl SchemaDumps for Dumps {
    async fn dump(&self, schema: &str, owner: &str, to: &Path) -> Result<(), String> {
        use tokio::io::AsyncWriteExt as _;
        let conn = PgConn::from_url(&self.migrator)
            .and_then(|c| c.with_role(owner))
            .map_err(text)?;
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            // It holds people's data.
            .mode(0o600)
            .open(to)
            .await
            .map_err(|e| format!("the dump cannot be written: {e}"))?;
        PgTools::new(self.tools.clone())
            .dump(&conn, &[schema], &mut file)
            .await
            .map_err(text)?;
        file.flush().await.map_err(text)?;
        file.sync_all().await.map_err(text)
    }

    async fn restore(&self, schema: &str, owner: &str, from: &Path) -> Result<(), String> {
        let conn = PgConn::from_url(&self.migrator)
            .and_then(|c| c.with_role(owner))
            .map_err(text)?;
        let mut file = tokio::fs::File::open(from)
            .await
            .map_err(|e| format!("the dump cannot be read: {e}"))?;
        PgTools::new(self.tools.clone())
            .restore_schema(&conn, schema, &mut file)
            .await
            .map(drop)
            .map_err(text)
    }
}

/// The plugin's part of the tables all modules share.
struct Shared {
    db: Db,
    graph: Graph,
    events: Events,
    jobs: LateJobs,
    files: Arc<dyn FilesService>,
    search: Arc<dyn SearchService>,
    settings: Settings,
    clock: Arc<dyn Clock>,
    /// The names of the server's own modules and services.
    modules: Vec<String>,
}

impl Shared {
    fn system(&self) -> Ctx {
        Ctx::system("plugins.programs", self.clock.clone())
    }

    fn jobs(&self) -> Result<wrapt_jobs::Jobs, String> {
        self.jobs
            .get()
            .ok_or_else(|| "the job queue is not ready".to_owned())
    }

    async fn records_tx(&self, cx: &Ctx) -> Result<Tx, String> {
        Tx::begin(&self.db, wrapt_plugins::SCHEMA, cx)
            .await
            .map_err(text)
    }

    /// Takes every record of the module to its last state.
    async fn purge_records(&self, cx: &Ctx, module: &str) -> Result<(), String> {
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.records_tx(cx).await?;
            let last = self
                .graph
                .purge_plugin_page(&mut tx, module, after, PAGE)
                .await
                .map_err(text)?;
            tx.commit().await.map_err(text)?;
            match last {
                Some(last) => after = last,
                None => return Ok(()),
            }
        }
    }
}

/// What the plugin owns and may use, in the words of the database interface.
fn rights_of(manifest: &Manifest, describe: &Describe, login: &str) -> PluginRights {
    let module = manifest.namespace();
    PluginRights {
        id: manifest.plugin.id.clone(),
        login: Some(login.to_owned()),
        foundation: false,
        modules: vec![module.clone()],
        prefixes: describe
            .records
            .iter()
            .map(|r| KeyPrefix {
                prefix: Prefix::new(&r.prefix),
                module: module.clone(),
                entity_type: r.entity_type.clone(),
                children: r.children.iter().map(|c| c.kind.clone()).collect(),
                autodetect: r.autodetect,
            })
            .collect(),
        namespaces: Vec::new(),
        link_kinds: describe
            .link_kinds
            .iter()
            .map(|l| LinkKind {
                kind: l.kind.clone(),
                label: l.label.clone(),
                inverse_label: l.inverse_label.clone(),
                symmetric: l.symmetric,
                module: module.clone(),
                allowed_from: l.allowed_from.clone(),
                allowed_to: l.allowed_to.clone(),
            })
            .collect(),
        shared_link_kinds: manifest.permissions.link_kinds.clone(),
        events: manifest.permissions.events_consume.clone(),
        jobs: describe.jobs.iter().map(|j| j.kind.clone()).collect(),
        queues: describe.queues.iter().map(|q| q.name.clone()).collect(),
    }
}

fn work_of(manifest: &Manifest, describe: &Describe) -> PluginWork {
    PluginWork {
        queues: describe
            .queues
            .iter()
            .map(|q| (q.name.clone(), q.max_concurrency))
            .collect(),
        schedules: describe
            .schedules
            .iter()
            .map(|s| ModuleSchedule {
                name: s.name.clone(),
                owner_module: manifest.namespace(),
                owner_ref: owner_ref(&manifest.plugin.id),
                cron: s.cron.clone(),
                timezone: s.timezone.clone(),
                kind: s.kind.clone(),
                args: s.args.clone(),
                queue: s.queue.clone(),
                misfire: if s.misfire == "skip" {
                    Misfire::Skip
                } else {
                    Misfire::RunOnce
                },
                overlap: match s.overlap.as_str() {
                    "queue" => Overlap::Queue,
                    "cancel_previous" => Overlap::CancelPrevious,
                    _ => Overlap::Skip,
                },
                enabled: true,
            })
            .collect(),
    }
}

/// The owner of a plugin's schedules in the schedule table.
fn owner_ref(plugin: &str) -> String {
    format!("plugin:{plugin}")
}

#[async_trait]
impl SharedData for Shared {
    async fn register(
        &self,
        conn: &mut sqlx::PgConnection,
        manifest: &Manifest,
        describe: &Describe,
        login: &str,
        owner: &str,
    ) -> Result<(), String> {
        let core: Vec<&str> = self.modules.iter().map(String::as_str).collect();
        rights::register(conn, &rights_of(manifest, describe, login), &core)
            .await
            .map_err(text)?;
        rights::grant_roles(conn, login, owner)
            .await
            .map_err(text)?;
        // The plugin's transactions run as the owner of its schema, and the interface is called
        // from them.
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "GRANT wrapt_api_user TO \"{owner}\" WITH INHERIT TRUE, SET FALSE"
        )))
        .execute(&mut *conn)
        .await
        .map_err(text)?;
        #[cfg(feature = "bundled-plugins")]
        wrapt_directory::admit_program(conn, manifest, owner)
            .await
            .map_err(text)?;
        self.jobs()?
            .sync_plugin(
                &self.db,
                &self.system(),
                &owner_ref(&manifest.plugin.id),
                &work_of(manifest, describe),
            )
            .await
            .map_err(text)
    }

    async fn forget(
        &self,
        conn: &mut sqlx::PgConnection,
        plugin: &str,
        owner: &str,
    ) -> Result<(), String> {
        #[cfg(feature = "bundled-plugins")]
        wrapt_directory::dismiss_program(conn, plugin, owner)
            .await
            .map_err(text)?;
        // Without the Directory nothing here belongs to the role.
        #[cfg(not(feature = "bundled-plugins"))]
        let _ = owner;
        rights::unregister(conn, plugin).await.map_err(text)?;
        self.jobs()?
            .sync_plugin(
                &self.db,
                &self.system(),
                &owner_ref(plugin),
                &PluginWork::default(),
            )
            .await
            .map_err(text)
    }

    async fn own_records(&self, module: &str, ids: &[Uuid]) -> Result<Vec<OwnRecord>, String> {
        let mut tx = self.records_tx(&self.system()).await?;
        let found = self.graph.entity_names_any(&mut tx, ids).await;
        tx.rollback().await.map_err(text)?;
        let found = found.map_err(text)?;
        let named = ids.iter().filter_map(|id| Some((*id, found.get(id)?)));
        Ok(named
            .filter(|(_, name)| name.module == module)
            .map(|(id, name)| OwnRecord {
                id,
                reference: name.reference.clone(),
                kind: name.entity_type.clone(),
            })
            .collect())
    }

    async fn work_waits(&self, kinds: &[String]) -> Result<bool, String> {
        self.jobs()?
            .plugin_work_waits(&self.db, &self.system(), kinds)
            .await
            .map_err(text)
    }

    async fn settings(&self, keys: &[String], fresh: bool) -> Result<Vec<SettingValue>, String> {
        if fresh {
            self.settings.reload().await.map_err(text)?;
        }
        keys.iter()
            .map(|key| match self.settings.entry(key) {
                Some(entry) => Ok(SettingValue {
                    key: key.clone(),
                    value: entry.effective,
                }),
                None => Err(format!(
                    "the plugin reads the setting {key}, which this Wrapt does not have"
                )),
            })
            .collect()
    }

    fn prefixes(&self) -> Vec<KnownPrefix> {
        let all = self.graph.registry().prefixes();
        all.map(|(spec, _)| KnownPrefix {
            prefix: spec.prefix.to_string(),
            module: spec.module.to_owned(),
            autodetect: spec.autodetect,
        })
        .collect()
    }

    async fn privacy_work_waits(&self) -> Result<bool, String> {
        self.work_waits(&[wrapt_privacy::jobs::HANDLE_KIND.to_owned()])
            .await
    }

    async fn reopen(&self, module: &str) -> Result<(), String> {
        let mut tx = self.records_tx(&self.system()).await?;
        sqlx::query("SELECT wrapt_api_v1.fence_clear($1, now())")
            .bind(module)
            .execute(&mut *tx)
            .await
            .map_err(text)?;
        tx.commit().await.map_err(text)
    }

    async fn purge(
        &self,
        cx: &Ctx,
        manifest: &Manifest,
        describe: &Describe,
    ) -> Result<(), String> {
        let module = manifest.namespace();
        let system = self.system();
        // No new files from here on, also after a crash.
        let mut tx = self.records_tx(cx).await?;
        sqlx::query("SELECT wrapt_api_v1.fence_set($1)")
            .bind(&module)
            .execute(&mut *tx)
            .await
            .map_err(text)?;
        tx.commit().await.map_err(text)?;
        let files = self
            .files
            .purge_owner_prefix(&system, &format!("{module}/"))
            .await
            .map_err(text)?;
        if files.held > 0 {
            return Err("files under a legal hold remain".to_owned());
        }
        if files.remaining > 0 {
            return Err("files are still being deleted; try again later".to_owned());
        }
        self.purge_records(cx, &module).await?;
        self.events
            .purge_module(&self.db, &system, &module)
            .await
            .map_err(text)?;
        let queues: Vec<String> = describe.queues.iter().map(|q| q.name.clone()).collect();
        self.jobs()?
            .purge_plugin(
                &self.db,
                &system,
                &owner_ref(&manifest.plugin.id),
                &module,
                &queues,
            )
            .await
            .map_err(text)?;
        wrapt_shell::purge_module(&self.db, &system, &module, manifest.key_prefixes())
            .await
            .map_err(text)?;
        self.settings
            .purge_module(&system, &module)
            .await
            .map_err(text)?;
        // Last: nothing is left to index again.
        self.search
            .purge_module(&system, &module)
            .await
            .map(drop)
            .map_err(text)
    }
}

/// A second holder of the secret; the type has no `Clone`, so that this stays a decision.
fn copy(secret: &Secret) -> Secret {
    Secret::new(secret.expose().to_owned())
}

/// Builds the programs of process plugins and binds them to the plugins service. `privacy` are
/// the entries of the compiled-in modules, `shell` is the register of the Inbox and the review
/// queue.
pub(crate) fn build(
    platform: &Platform,
    jobs: &wrapt_jobs::Jobs,
    migrator: &Secret,
    privacy: Vec<PrivacyEntry>,
    modules: Vec<String>,
    shell: Option<Arc<ShellRegistry>>,
) -> Programs {
    let shared = Shared {
        db: platform.db.clone(),
        graph: platform.graph.clone(),
        events: platform.events.clone(),
        jobs: platform.late_jobs.clone(),
        files: wrapt_files::service(platform.files_deps()),
        search: Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
            db: platform.db.clone(),
            graph: platform.graph.clone(),
            projects: None,
        })),
        settings: platform.settings.clone(),
        clock: platform.clock.clone(),
        modules,
    };
    let programs = Programs::new(
        ProgramsDeps {
            db: platform.db.clone(),
            migrator_url: copy(migrator),
            clock: platform.clock.clone(),
            dumps: Arc::new(Dumps {
                tools: platform.relocation.pg_bin_dir.clone(),
                migrator: copy(migrator),
            }),
            shared: Arc::new(shared),
            core: Arc::new(super::plugin_asks::Core::new(platform, shell.as_ref())),
            instance: Arc::new(Moves(platform.mode.clone())),
            origin: platform.http.app_origin.clone(),
            wrapt: platform.release.version.clone(),
            first_pause: FIRST_PAUSE,
        },
        platform.plugins.policy(),
    );
    let (weak, privacy_service) = (jobs.downgrade(), platform.privacy.clone());
    let settings = platform.settings.clone();
    let projects = platform.projects.clone();
    let graph = platform.graph.clone();
    let identity = platform.identity.clone();
    let readers = programs.downgrade();
    settings.on_change(Arc::new(move |_, changed| {
        if let Some(programs) = readers.upgrade() {
            programs.settings_changed(changed);
        }
    }));
    programs.on_offers(Arc::new(move |programs, offers| {
        for offer in offers {
            // The scopes of its own module (`counters:read`) exist while the server knows it.
            let _ = wrapt_core::principal::register_plugin_module(&offer.manifest.namespace());
        }
        super::plugin_registers::set_records(graph.registry(), offers);
        if let Some(shell) = &shell {
            super::plugin_registers::set_shell(shell, programs, offers);
        }
        if let Some(jobs) = weak.upgrade() {
            jobs.set_plugin_kinds(offers.iter().flat_map(kinds_of).collect());
        }
        let installed: Vec<&str> = offers.iter().map(|o| o.id.as_str()).collect();
        identity.set_absent_modules(crate::absent::modules_without(&installed));
        settings.set_plugins(settings_of(offers));
        projects.set_plugin_addresses(offers.iter().flat_map(Offer::addresses).collect());
        projects.set_plugin_modules(offers.iter().map(|o| o.manifest.namespace()).collect());
        let mut registry = PrivacyRegistry::builder();
        for entry in &privacy {
            registry = registry.entry(entry.clone());
        }
        for offer in offers {
            if let Some(entry) = ProcessPrivacy::entry(programs, offer) {
                registry = registry.entry(entry);
            }
        }
        match registry.build() {
            Ok(registry) => privacy_service.bind_registry(Arc::new(registry)),
            // The register keeps what it had: a plugin with a broken entry must not take the
            // others out of it.
            Err(problems) => tracing::error!(
                problems = problems.len(),
                "the privacy register is not updated: names in it are wrong or there twice"
            ),
        }
    }));
    platform.plugins.bind_programs(programs.clone());
    platform
        .attachment_policies
        .attach_installed(programs.downgrade());
    let searched = programs.downgrade();
    platform.search_providers.attach_installed(move || {
        let programs = searched.upgrade();
        programs.map_or_else(Vec::new, |p| p.search_providers())
    });
    programs
}

/// Tells the programs whose rights may have changed, as the browsers' sockets hear it.
pub(crate) fn recheck_task(programs: Programs, bus: &RecheckBus) -> Task {
    let mut changes = bus.subscribe();
    Task::new(
        "plugin-rechecks",
        move |token: CancellationToken| async move {
            loop {
                let target = tokio::select! {
                    () = token.cancelled() => break,
                    target = changes.recv() => target,
                };
                programs.recheck(match target {
                    Ok(RecheckTarget::User(id)) => Some(id),
                    Ok(RecheckTarget::All) | Err(RecvError::Lagged(_)) => None,
                    Err(RecvError::Closed) => break,
                });
            }
            token.cancelled().await;
            Ok::<(), String>(())
        },
    )
}

/// The settings of the plugins. The check of a new version found them usable; one that is not is
/// left out alone.
fn settings_of(offers: &[Offer]) -> SettingsRegistry {
    let mut usable: Vec<(String, SettingSpec)> = Vec::new();
    for offer in offers {
        match wrapt_plugins::described_settings(&offer.manifest, &offer.describe) {
            Ok(specs) => {
                let module = offer.manifest.namespace();
                usable.extend(specs.into_iter().map(|spec| (module.clone(), spec)));
            }
            // The problem has the plugin's words, and the installation has checked them.
            Err(_) => tracing::error!(plugin = offer.id, "its settings are left out"),
        }
    }
    SettingsRegistry::build(usable).unwrap_or_else(|problems| {
        let problems = problems.len();
        tracing::error!(problems, "the settings of the plugins are left out");
        SettingsRegistry::default()
    })
}

fn kinds_of(offer: &Offer) -> Vec<PluginKind> {
    offer
        .describe
        .jobs
        .iter()
        .map(|j| PluginKind {
            kind: j.kind.clone(),
            queue: j.queue.clone(),
            max_attempts: j.max_attempts,
            fires: offer.enabled || j.maintenance,
        })
        .collect()
}
