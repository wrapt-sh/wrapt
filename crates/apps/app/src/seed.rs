//! `wrapt-worker seed`, `wrapt-server seed` and `wrapt-server fixtures load`: the fixture people and the modules' seeds.

use wrapt_core::id::UserId;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_core::{Actor, Ctx};
use wrapt_identity::{
    FIXTURE_PEOPLE, FixturePerson, IdentityError, UserStatus, parse_fixture_people,
};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::App;
use crate::config::DEVELOPMENT;

/// A dataset to seed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Dataset {
    /// Maya (admin) and Tom (member), then each module's seed.
    #[default]
    Sample,
    /// The demo records of every enabled module (OS6f): small, fictional and neutral, tagged and
    /// removable. Unlike `Sample` it runs in any environment, creates no users; it acts as the oldest active admin.
    Demo,
}

/// Why seeding stopped.
#[derive(Debug, thiserror::Error)]
pub enum SeedError {
    /// Only the `development` environment is seeded.
    #[error("seeding is allowed only in the development environment (this one is `{env}`)")]
    NotDevelopment {
        /// The environment name.
        env: String,
    },
    /// The database is the shared development database and the override is not set.
    #[error(
        "refusing to write fixtures or the sample dataset into the shared development database `{db}`; \
         use a scratch database, or set {FIXTURES_OVERRIDE_ENV}=1 on a throwaway one"
    )]
    SharedDatabase {
        /// The database name.
        db: String,
    },
    /// The fixture file cannot be read or parsed.
    #[error("cannot read the fixture file `{path}`: {message}")]
    FixtureFile {
        /// The file.
        path: String,
        /// What went wrong.
        message: String,
    },
    /// A module's seed failed.
    #[error("cannot seed module `{module}`: {message}")]
    Module {
        /// The module's name.
        module: String,
        /// What went wrong.
        message: String,
    },
    /// Maya, whom the module seeds act as, cannot be resolved.
    #[error("cannot seed the modules: the seeded admin has no principal")]
    NoSeedAdmin,
    /// The demo dataset acts as an admin, and there is none.
    #[error("cannot seed the demo dataset: there is no active admin to act as")]
    NoAdmin,
    /// Identity refused or the database failed.
    #[error("cannot seed the users: {0}")]
    Identity(#[from] IdentityError),
}

/// The environment variable that lets fixtures and the sample dataset be written into a database
/// named `harness` (the shared development database); set it only for a throwaway server.
pub const FIXTURES_OVERRIDE_ENV: &str = "WRAPT_FIXTURES_ALLOW_DEFAULT_DB";

/// The name of the shared development database.
const SHARED_DATABASE: &str = "harness";

/// Refuses a database named `harness` unless `allow_default` is set. Runs before any write.
///
/// # Errors
/// [`SeedError::SharedDatabase`].
pub fn fixtures_guard(db_name: &str, allow_default: bool) -> Result<(), SeedError> {
    if db_name == SHARED_DATABASE && !allow_default {
        return Err(SeedError::SharedDatabase {
            db: db_name.to_owned(),
        });
    }
    Ok(())
}

fn override_set() -> bool {
    std::env::var(FIXTURES_OVERRIDE_ENV).is_ok_and(|v| v == "1")
}

/// The name of the database this app is connected to.
async fn current_database(app: &App) -> Result<String, SeedError> {
    sqlx::query_scalar("SELECT current_database()")
        .fetch_one(app.platform.db.pool())
        .await
        .map_err(|e| SeedError::Module {
            module: "database".to_owned(),
            message: e.to_string(),
        })
}

/// `wrapt-server fixtures load <file>`: creates the people in the file with their passwords.
/// Development only; refuses the shared development database (see [`fixtures_guard`]).
///
/// # Errors
/// [`SeedError`].
pub async fn load_fixtures(app: &App, path: &std::path::Path) -> Result<usize, SeedError> {
    let db = current_database(app).await?;
    load_fixtures_in(app, path, &db, override_set()).await
}

/// [`load_fixtures`] with the database name and override given.
///
/// # Errors
/// [`SeedError`].
pub async fn load_fixtures_in(
    app: &App,
    path: &std::path::Path,
    db_name: &str,
    allow_default: bool,
) -> Result<usize, SeedError> {
    fixtures_guard(db_name, allow_default)?;
    let file_error = |message: String| SeedError::FixtureFile {
        path: path.display().to_string(),
        message,
    };
    let text = std::fs::read_to_string(path).map_err(|e| file_error(e.to_string()))?;
    let people = parse_fixture_people(&text).map_err(file_error)?;
    app.platform.identity.load_fixture_people(&people).await?;
    Ok(people.len())
}

/// Seeds `dataset`. Idempotent.
///
/// # Errors
/// [`SeedError`]: refused outside `development` or in the shared development database, or a
/// database failure.
pub async fn run(app: &App, dataset: Dataset) -> Result<(), SeedError> {
    let db = current_database(app).await?;
    run_in(app, dataset, &db, override_set()).await
}

/// [`run`] with the database name and override given.
///
/// # Errors
/// As [`run`].
pub async fn run_in(
    app: &App,
    dataset: Dataset,
    db_name: &str,
    allow_default: bool,
) -> Result<(), SeedError> {
    if dataset == Dataset::Demo {
        return seed_demo(app).await;
    }
    if app.platform.env_name != DEVELOPMENT {
        return Err(SeedError::NotDevelopment {
            env: app.platform.env_name.clone(),
        });
    }
    fixtures_guard(db_name, allow_default)?;
    match dataset {
        Dataset::Sample => {
            let people: &[FixturePerson] = &FIXTURE_PEOPLE;
            app.platform.identity.load_fixture_people(people).await?;
            seed_modules(app).await?;
        }
        Dataset::Demo => {}
    }
    Ok(())
}

/// What every seed needs before a module creates anything: the plugin states loaded, the entity
/// prefixes in the graph and the first project initialized. Returns the system context.
async fn prepare(app: &App) -> Result<Ctx, SeedError> {
    // Seeding is a start like any other: the plugin states are loaded before anything runs, so a
    // module that is not enabled is neither seeded nor reached through an optional handle.
    app.platform.load_plugin_states().await;
    // Entities need their prefixes in the graph; a server's startup syncs them, `seed` may run
    // before any server has.
    let system = Ctx::system("seed", app.platform.clock.clone());
    app.platform
        .graph
        .sync_registry(&app.platform.db, &system)
        .await
        .map_err(|e| SeedError::Module {
            module: "graph".to_owned(),
            message: e.to_string(),
        })?;
    // The module seeds store CRM deal amounts, and the first project's currency must be initialized
    // before any amount exists (otherwise start-up refuses, ADR-0111 CP3b): the same idempotent
    // pass the server's first start runs, over the users seeded just before.
    crate::services::projects::initialize(&app.platform)
        .await
        .map_err(|message| SeedError::Module {
            module: "projects".to_owned(),
            message,
        })?;
    Ok(system)
}

/// The seeded entities have no project while isolation is off; the platform's own batched
/// backfill (the one the modules' backfill jobs run) stamps them with the first project so the
/// gate can clear.
async fn stamp_first_project(app: &App, system: &Ctx) {
    if let Err(e) = app
        .platform
        .graph
        .backfill_project(
            &app.platform.db,
            wrapt_graph::SCHEMA,
            system,
            DEFAULT_PROJECT_ID,
            &[],
            0,
        )
        .await
    {
        tracing::warn!(error = %e, "cannot stamp the seeded entities with the first project");
    }
}

/// `Dataset::Demo`: the demo triples of the enabled modules, as the oldest active admin, in the
/// first project. No environment or sign-in check, no users created; the projects workspace is
/// not switched to isolation (that stays an owner's decision).
async fn seed_demo(app: &App) -> Result<(), SeedError> {
    let admin = oldest_active_admin(app).await?.ok_or(SeedError::NoAdmin)?;
    let system = prepare(app).await?;
    let principal = app
        .platform
        .identity
        .principal_for(admin, PrincipalKind::Session)
        .await?
        .ok_or(SeedError::NoAdmin)?;
    let principal = crate::demo::in_first_project(&app.platform, principal);
    let cx = Ctx::builder(
        Actor::User { user_id: admin },
        principal,
        app.platform.clock.clone(),
    )
    .build()
    .map_err(|_| SeedError::NoAdmin)?;
    let reports = crate::demo::apply(&app.platform, &cx).await;
    stamp_first_project(app, &system).await;
    for r in &reports {
        tracing::info!(
            module = %r.module,
            created = r.created,
            skipped = ?r.skipped,
            "demo dataset"
        );
    }
    if let Some(r) = reports.iter().find(|r| r.error.is_some()) {
        return Err(SeedError::Module {
            module: r.module.clone(),
            message: r.error.clone().unwrap_or_default(),
        });
    }
    Ok(())
}

/// The oldest active admin, found through identity's public admin listing (creation order).
async fn oldest_active_admin(app: &App) -> Result<Option<UserId>, SeedError> {
    let system = Ctx::system("seed", app.platform.clock.clone());
    let mut after = None;
    loop {
        let page = app
            .platform
            .identity
            .list_users(&system, after, 200)
            .await?;
        if let Some(u) = page
            .users
            .iter()
            .find(|u| u.role == Role::Admin && u.status == UserStatus::Active)
        {
            return Ok(Some(u.id));
        }
        match page.next {
            Some(key) => after = Some(key),
            None => return Ok(None),
        }
    }
}

/// Runs the module seeders, in registration order, as Maya.
async fn seed_modules(app: &App) -> Result<(), SeedError> {
    if app.seeders.is_empty() {
        return Ok(());
    }
    let system = prepare(app).await?;
    let maya = FIXTURE_PEOPLE[0].id;
    let mut principal = app
        .platform
        .identity
        .principal_for(maya, PrincipalKind::Session)
        .await?
        .ok_or(SeedError::NoSeedAdmin)?;
    // On a database that is already multi-project only Default is reachable, so a second seed
    // still resolves every create to the first project (`project.required` cannot occur). While
    // isolation is off the principal stays unscoped, as the modules expect.
    principal = crate::demo::in_first_project(&app.platform, principal);
    let cx = Ctx::builder(
        Actor::User { user_id: maya },
        principal,
        app.platform.clock.clone(),
    )
    .build()
    .map_err(|_| SeedError::NoSeedAdmin)?;
    for (name, seeder) in &app.seeders {
        // A seeder is named for its module (`revenue-demo` belongs to `revenue`).
        let module = name.split('-').next().unwrap_or(name);
        if !app.platform.plugin_gate.module_enabled(name)
            || !app.platform.plugin_gate.module_enabled(module)
        {
            tracing::info!(seeder = %name, "skipping the seed of a module that is not enabled");
            continue;
        }
        seeder(&app.platform, &cx)
            .await
            .map_err(|message| SeedError::Module {
                module: name.clone(),
                message,
            })?;
    }
    stamp_first_project(app, &system).await;
    // Threads reports its adoption once its grants pass has run, which its per-minute job does on
    // a running server; run the same pass now so a fresh database is ready when activation asks.
    if let Err(e) =
        wrapt_threads::grants::bind_live_grants(&crate::modules::threads::deps(&app.platform)).await
    {
        tracing::warn!(error = %e, "cannot run the Threads grants pass");
    }
    // Once the seeded rows are in, the workspace switches to multi-project mode when ready.
    if let Err(message) = crate::services::projects::activate_when_ready(&app.platform).await {
        tracing::warn!(%message, "projects isolation was not switched on");
    }
    Ok(())
}
