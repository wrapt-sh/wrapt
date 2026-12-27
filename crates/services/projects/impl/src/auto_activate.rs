//! The automatic switch to multi-project mode: the platform turns `projects.isolation` on by
//! itself once every module is ready, and never turns it back off.

use serde_json::json;
use wrapt_core::Ctx;
use wrapt_events::AuditCategory;
use wrapt_projects_api::{DEFAULT_PROJECT_ID, NotReady, ProjectsError};
use wrapt_settings::{GuardedWrite, SettingsError};

use crate::audit;
use crate::service::Projects;
use crate::settings::ISOLATION;

/// What one automatic activation pass did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoActivation {
    /// Isolation was already on; nothing was written.
    AlreadyOn,
    /// This pass turned isolation on.
    Activated,
    /// Isolation is off because these items are not ready; nothing was written.
    NotReady(Vec<NotReady>),
}

impl Projects {
    /// Turns isolation on when every module and platform table is ready, with the (system)
    /// `cx`. Safe to repeat and to run from several processes: it reloads the setting first,
    /// writes only when it is off and ready, and audits only the pass that wrote it.
    ///
    /// # Errors
    /// A settings, database or audit failure.
    pub async fn auto_activate_isolation(&self, cx: &Ctx) -> Result<AutoActivation, ProjectsError> {
        self.inner
            .deps
            .settings
            .load()
            .await
            .map_err(settings_err)?;
        if self.isolation_on() {
            return Ok(AutoActivation::AlreadyOn);
        }
        let not_ready = self.not_ready().await;
        if !not_ready.is_empty() {
            tracing::info!(items = ?not_ready, "projects isolation is not ready to switch on");
            return Ok(AutoActivation::NotReady(not_ready));
        }
        let token = GuardedWrite::for_key(ISOLATION.name()).ok_or(ProjectsError::Internal)?;
        self.inner
            .deps
            .settings
            .write_guarded(cx, token, json!(true))
            .await
            .map_err(settings_err)?;
        self.inner.deps.cache.evict_all();
        let mut tx = self.begin(cx).await?;
        audit::record(
            &mut tx,
            cx,
            AuditCategory::Security,
            "projects.isolation.activate",
            DEFAULT_PROJECT_ID,
            json!({"setting": ISOLATION.name(), "automatic": true}),
        )
        .await?;
        tx.commit().await.map_err(|e| crate::error::db(&e))?;
        Ok(AutoActivation::Activated)
    }
}

fn settings_err(e: SettingsError) -> ProjectsError {
    match e {
        SettingsError::Authz(a) => match wrapt_core::HasErrorCode::error_code(&a) {
            wrapt_core::ErrorCode::StepUpRequired => ProjectsError::StepUpRequired,
            wrapt_core::ErrorCode::Forbidden => ProjectsError::Forbidden,
            other => ProjectsError::Platform(other),
        },
        other => ProjectsError::Platform(wrapt_core::HasErrorCode::error_code(&other)),
    }
}
