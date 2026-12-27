//! The adapter of the platform `files` service (ADR-0014, plan D13).

use wrapt_files::FilesDeps;

use crate::{AppBuilder, Platform};

/// What the service takes from the platform handles.
pub(crate) fn deps(p: &Platform) -> FilesDeps {
    FilesDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        clock: p.clock.clone(),
        store: p.files.store.clone(),
        config: p.files.config.clone(),
        policies: p.attachment_policies.clone(),
        media_toolchain: p.files.media_toolchain.clone(),
    }
}

impl Platform {
    /// Shares the private files adapter's wiring with in-process module callers and the blob
    /// listener (OS3c D8).
    pub fn files_deps(&self) -> FilesDeps {
        deps(self)
    }
}

/// Feeds the service's registration items to the builder.
pub(crate) fn register(app: &mut AppBuilder) {
    app.service(wrapt_files_api::MODULE, wrapt_files::SCHEMA)
        .migrations(wrapt_files::migrator_spec())
        .events(wrapt_files::module_events());
    app.routes_with(|p| wrapt_files::routes(deps(p)));
    app.job_kind_with(|p| wrapt_files::sweep_job(deps(p)));
    app.privacy_with(|p| {
        wrapt_files::privacy_entry(std::sync::Arc::new(wrapt_files::FilesPrivacy::new(deps(p))))
    });
    app.job_kind_with(|p| wrapt_files::retention::retention_job((*p.retention).clone()));
    app.schedule(wrapt_files::sweep_schedule());
    app.schedule(wrapt_files::retention::retention_schedule());
}
