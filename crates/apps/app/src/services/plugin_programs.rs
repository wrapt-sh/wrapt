//! What plugins that are programs of their own need from the rest of the server: their part of
//! the shared tables, a dump before an update, answers to their questions, and their place in the
//! server's routes, agent tools, schedules and privacy register.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::json;
use uuid::Uuid;
use wrapt_config::Secret;
use wrapt_core::id::CorrelationId;
use wrapt_core::refs::Prefix;
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_db::{Db, Tx};
use wrapt_events::Events;
use wrapt_files_api::FilesService;
use wrapt_http::ApiError;
use wrapt_jobs::{
    ActorGuard as _, ActorRejection, JobActor, LateJobs, Misfire, ModuleSchedule, Overlap,
    PluginKind, PluginWork,
};
use wrapt_plugin_db::plugins::{self as rights, KeyPrefix, LinkKind, PluginRights};
use wrapt_plugin_link::wire::{CORE, Describe, ResolveActor, ResolvedActor};
use wrapt_plugin_link::{Caller, Sealer};
use wrapt_plugin_sdk::manifest::Manifest;
use wrapt_plugins::{
    CoreSide, Offer, ProcessPrivacy, Programs, ProgramsDeps, SchemaDumps, SharedData,
};
use wrapt_privacy_api::{PrivacyEntry, PrivacyRegistry};
use wrapt_relocation::pgtools::{PgConn, PgTools};
use wrapt_search_api::SearchService;
use wrapt_settings::Settings;

use crate::Platform;
use crate::actor::IdentityActorGuard;

/// The pause before the first new start of a program that stopped.
const FIRST_PAUSE: Duration = Duration::from_secs(1);
/// Records changed in one transaction of a purge.
const PAGE: i64 = 200;
/// How long the actor of a piece of work stays resolved; the plugin asks before each attempt.
const RESOLVED_FOR: Duration = Duration::from_secs(30);

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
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

    /// Takes every record of the module to its last state: the title and the links go, the key
    /// stays taken, so an old `T-12` never means something else.
    async fn purge_records(&self, cx: &Ctx, module: &str) -> Result<(), String> {
        let origin = json!({
            "actor": cx.actor(),
            "user_id": cx.principal().user_id,
            "correlation_id": cx.correlation_id(),
        });
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.records_tx(cx).await?;
            let page: Vec<(Uuid, String)> = sqlx::query_as(
                "SELECT id, state::text FROM wrapt_api_v1.my_entity \
                 WHERE module = $1 AND id > $2 AND state NOT IN ('purged', 'erased') \
                 ORDER BY id LIMIT $3",
            )
            .bind(module)
            .bind(after)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(text)?;
            let Some((last, _)) = page.last() else {
                return Ok(());
            };
            after = *last;
            let ids = |keep: &dyn Fn(&str) -> bool| -> Vec<Uuid> {
                page.iter()
                    .filter(|(_, state)| keep(state))
                    .map(|(id, _)| *id)
                    .collect()
            };
            // A record that was merged into another keeps no key of its own.
            for (chosen, state) in [
                (ids(&|s| matches!(s, "active" | "archived")), "deleted"),
                (ids(&|s| s != "merged"), "purged"),
                (ids(&|s| s == "merged"), "erased"),
            ] {
                if !chosen.is_empty() {
                    sqlx::query("SELECT count(*) FROM wrapt_api_v1.entity_state($1, $2, $3)")
                        .bind(chosen)
                        .bind(state)
                        .bind(&origin)
                        .execute(&mut *tx)
                        .await
                        .map_err(text)?;
                }
            }
            tx.commit().await.map_err(text)?;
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
                children: r.children.clone(),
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
        .execute(conn)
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

    async fn forget(&self, conn: &mut sqlx::PgConnection, plugin: &str) -> Result<(), String> {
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

    async fn work_waits(&self, kinds: &[String]) -> Result<bool, String> {
        self.jobs()?
            .plugin_work_waits(&self.db, &self.system(), kinds)
            .await
            .map_err(text)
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
            return Err("files are still being deleted; try again in a minute".to_owned());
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
        wrapt_shell::purge_module(&self.db, &system, &module)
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

/// What a plugin may ask of the server.
#[derive(Clone)]
struct Core {
    guard: IdentityActorGuard,
    clock: Arc<dyn Clock>,
}

#[derive(Clone)]
struct CoreState {
    core: Core,
    sealer: Sealer,
}

impl CoreSide for Core {
    fn router(&self, _plugin: &str, sealer: &Sealer) -> Router {
        Router::new()
            .route(&format!("{CORE}/actor/resolve"), post(resolve_actor))
            .with_state(CoreState {
                core: self.clone(),
                sealer: sealer.clone(),
            })
    }
}

/// What the actor of a job or an event may do now (work without a request asks before every
/// attempt).
async fn resolve_actor(
    State(state): State<CoreState>,
    Json(input): Json<ResolveActor>,
) -> Result<Json<ResolvedActor>, ApiError> {
    let clock = &state.core.clock;
    let now = clock.now();
    let deadline = jiff::SignedDuration::try_from(RESOLVED_FOR)
        .ok()
        .and_then(|d| now.as_jiff().checked_add(d).ok())
        .map_or(now, wrapt_core::Timestamp::from_jiff);
    let resolved = state
        .core
        .guard
        .context(JobActor {
            actor: &input.actor,
            correlation_id: input.correlation_id.unwrap_or_else(CorrelationId::new),
            clock,
            deadline,
        })
        .await;
    let refused = |code: &str, e: &ActorRejection| ResolvedActor::Refused {
        code: code.to_owned(),
        message: e.to_string(),
    };
    match resolved {
        Ok(cx) => Ok(Json(ResolvedActor::Active(
            state.sealer.seal(&Caller::of(&cx), clock.now()),
        ))),
        Err(e @ ActorRejection::GrantRevoked) => Ok(Json(refused("grant_revoked", &e))),
        Err(e @ ActorRejection::Inactive) => Ok(Json(refused("actor_inactive", &e))),
        Err(ActorRejection::Unavailable(error)) => {
            tracing::warn!(error, "a plugin's actor cannot be checked");
            Err(ApiError::from_code(ErrorCode::ServiceUnavailable))
        }
    }
}

/// A second holder of the secret; the type has no `Clone`, so that this stays a decision.
fn copy(secret: &Secret) -> Secret {
    Secret::new(secret.expose().to_owned())
}

/// Builds the programs of process plugins and binds them to the plugins service. `privacy` are
/// the entries of the compiled-in modules.
pub(crate) fn build(
    platform: &Platform,
    jobs: &wrapt_jobs::Jobs,
    migrator: &Secret,
    privacy: Vec<PrivacyEntry>,
    modules: Vec<String>,
) -> Programs {
    let shared = Shared {
        db: platform.db.clone(),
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
            core: Arc::new(Core {
                guard: IdentityActorGuard::new(platform.identity.clone()),
                clock: platform.clock.clone(),
            }),
            origin: platform.http.app_origin.clone(),
            wrapt: platform.release.version.clone(),
            first_pause: FIRST_PAUSE,
        },
        platform.plugins.policy(),
    );
    let (weak, privacy_service) = (jobs.downgrade(), platform.privacy.clone());
    programs.on_offers(Arc::new(move |programs, offers| {
        for offer in offers {
            // The scopes of its own module (`counters:read`) exist while the server knows it.
            let _ = wrapt_core::principal::register_plugin_module(&offer.manifest.namespace());
        }
        if let Some(jobs) = weak.upgrade() {
            jobs.set_plugin_kinds(offers.iter().flat_map(kinds_of).collect());
        }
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
            Err(problems) => tracing::error!(?problems, "the privacy register is not updated"),
        }
    }));
    platform.plugins.bind_programs(programs.clone());
    programs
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
