//! Platform handles for registrations constructed before the composition root exists.
use crate::ThreadsDeps;
use std::sync::{Arc, OnceLock};

/// Threads dependencies filled once by an app factory in both server and worker roles.
#[derive(Debug, Clone, Default)]
pub struct LateThreads(Arc<OnceLock<ThreadsDeps>>);
impl LateThreads {
    /// An empty handle, safe to give to consumers and condition checks before app construction.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    /// Installs the dependencies once. Returns whether this value was installed.
    pub fn set(&self, deps: ThreadsDeps) -> bool {
        self.0.set(deps).is_ok()
    }
    /// Whether a request is a confirmed paired runner's with a valid proof (OV4c D9); see
    /// [`crate::sandbox::authorize_paired_runner`]. `Unavailable` until [`set`](Self::set) has run.
    ///
    /// # Errors
    /// As [`crate::sandbox::authorize_paired_runner`].
    pub async fn authorize_paired_runner(
        &self,
        principal: &wrapt_core::principal::Principal,
        account_id: uuid::Uuid,
        link: Option<uuid::Uuid>,
        method: &str,
        path_and_query: &str,
        proof: Option<&str>,
    ) -> Result<(), crate::sandbox::InternalError> {
        let Some(deps) = self.0.get() else {
            return Err(wrapt_threads_api::ThreadsError::Unavailable.into());
        };
        crate::sandbox::authorize_paired_runner(
            deps,
            principal,
            account_id,
            link,
            method,
            path_and_query,
            proof,
        )
        .await
    }
    /// The agent alarm hook (`AppBuilder::agent_alarm`): maps a misbehaving grant to its thread
    /// and enqueues `threads.contain`. A no-op until [`set`](Self::set) has run.
    #[must_use]
    pub fn agent_alarm(&self) -> Arc<dyn wrapt_core::alarm::AgentAlarm> {
        Arc::new(crate::contain::ContainAlarm { late: self.clone() })
    }
    /// The minimal egress directory (`AppBuilder::egress_directory`): the sandbox mapping and the
    /// effective policy of a thread subject, read by `internet.fetch`,
    /// `internet.search` and AG3's `/session` route. It answers `Unavailable` until [`set`](Self::set) has run.
    #[must_use]
    pub fn egress_directory(&self) -> Arc<dyn wrapt_egress_api::EgressDirectory> {
        Arc::new(crate::egress::LateEgress { late: self.clone() })
    }
    /// The runner-profile admin service (OS6c's setup step reads the instance default through
    /// it); `None` until [`set`](Self::set) has run.
    #[must_use]
    pub fn runner_admin(&self) -> Option<Arc<dyn wrapt_threads_api::ThreadsRunnerAdmin>> {
        self.0
            .get()
            .map(|deps| Arc::new(crate::service::Service::new(deps.clone())) as Arc<_>)
    }
    /// The seat pool service (the AI accounts setup step reads the buckets through it); `None`
    /// until [`set`](Self::set) has run.
    #[must_use]
    pub fn seat_pool(&self) -> Option<Arc<dyn wrapt_threads_api::SeatPoolService>> {
        self.0.get().map(|deps| crate::pool::service(deps.clone()))
    }
    /// The managed local runner's seam (OV2; the runner setup step asks it for the state while
    /// the managed profile is the default); `None` until [`set`](Self::set) has run.
    #[must_use]
    pub fn local_runner(&self) -> Option<Arc<dyn wrapt_threads_api::LocalRunnerHost>> {
        self.0.get().map(|deps| deps.local_runner.clone())
    }
    /// Whether `threads.enabled` is on for the caller; `false` until [`set`](Self::set) has run.
    #[must_use]
    pub fn is_enabled(&self, cx: &wrapt_core::Ctx) -> bool {
        self.0.get().is_some_and(|deps| {
            crate::service::Service::new(deps.clone())
                .enabled(cx)
                .is_ok()
        })
    }
    /// Whether `profile` is the managed local runner's: the profile `threads.local_runner`
    /// records (its service account is set) and of kind `host`. A profile that merely carries
    /// the name `managed-local` is an ordinary one.
    #[must_use]
    pub fn is_managed_local(&self, profile: &wrapt_threads_api::RunnerProfile) -> bool {
        self.0.get().is_some_and(|deps| {
            crate::runner::local::is_managed_local(deps, &profile.name, &profile.kind)
        })
    }
    /// The stored who-pays choice for an administrator, read even while Threads is off (the
    /// kill switch gates use, not what the first-invite checklist reports). `None` until
    /// [`set`](Self::set) has run.
    pub async fn ai_payer_stored(
        &self,
        cx: &wrapt_core::Ctx,
    ) -> Option<Result<wrapt_threads_api::AiPayerView, wrapt_threads_api::ThreadsError>> {
        let deps = self.0.get()?;
        Some(
            crate::service::Service::new(deps.clone())
                .payer_get_ungated(cx)
                .await,
        )
    }
    pub(crate) fn get(&self) -> Option<&ThreadsDeps> {
        self.0.get()
    }
}
