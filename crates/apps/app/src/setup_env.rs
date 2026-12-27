//! The environment check's answer (OV1 A3, ADR-0123): the composition root implements the shell's
//! [`EnvironmentProbe`] over the host facts ([`crate::host_facts`]), the configuration, the
//! identity handle and the runner admin service. Only the host-tool probes are cached (in
//! [`HostFacts`]); the request's origin, the people and the runner profiles are read on every
//! call.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use async_trait::async_trait;
use url::{Host, Url};
use wrapt_core::Ctx;
use wrapt_identity::{Identity, IdentityError, UserStatus};
use wrapt_shell::{
    ConsoleState, EnvironmentProbe, EnvironmentView, LocalRunnerView, RunnerSummary,
    SandboxListener,
};
use wrapt_threads::LateThreads;
use wrapt_threads_api::{LocalRunnerState, LocalRunnerStatus, RunnerCapabilities};

use crate::host_facts::HostFacts;

/// What the configuration says; fixed for the life of the process.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Statics {
    /// Whether the public origin is a loopback address.
    pub public_origin_loopback: bool,
    /// Whether `[threads] seat_key` is set.
    pub seat_store: bool,
    /// Whether the integrations vault has its key.
    pub vault: bool,
    /// Where the sandbox listener is bound.
    pub sandbox_listener: SandboxListener,
    /// Whether `[runners.host]` is enabled in the server file.
    pub host_runner_file_enabled: bool,
    /// Whether a console gateway is configured.
    pub console: ConsoleState,
}

/// The environment probe of the composition root.
pub(crate) struct SetupEnvironment {
    host: Arc<HostFacts>,
    statics: Statics,
    identity: Identity,
    threads: LateThreads,
}

impl SetupEnvironment {
    pub(crate) fn new(
        host: Arc<HostFacts>,
        statics: Statics,
        identity: Identity,
        threads: LateThreads,
    ) -> Self {
        Self {
            host,
            statics,
            identity,
            threads,
        }
    }

    /// The active human members, counted up to a page (more than 200 shows as 201), by the same
    /// identity call as the Threads runner acknowledgement (`human_members`). `list_users` reads
    /// `identity."user"` without the system user; service accounts and agents live in their own
    /// tables, so none of them counts.
    ///
    /// # Errors
    /// The identity error: a count that cannot be read is an error, never 0.
    async fn members(&self, cx: &Ctx) -> Result<u64, IdentityError> {
        let page = self.identity.list_users(cx, None, 200).await?;
        let active = page
            .users
            .iter()
            .filter(|u| u.status == UserStatus::Active)
            .count();
        Ok(u64::try_from(active)
            .unwrap_or(u64::MAX)
            .max(if page.next.is_some() { 201 } else { 0 }))
    }

    /// The managed local runner's state, from the Threads seam; `None` while no supervisor is
    /// bound (this build or process has no managed runner), the wizard's feature detection.
    async fn local_runner(&self) -> Option<LocalRunnerView> {
        let seam = self.threads.local_runner()?;
        if !seam.facts().await.available {
            return None;
        }
        Some(local_runner_view(&seam.state()))
    }

    async fn runners(&self, cx: &Ctx) -> Vec<RunnerSummary> {
        let Some(admin) = self.threads.runner_admin() else {
            return Vec::new();
        };
        match admin.list_runners(cx).await {
            Ok(list) => list
                .items
                .into_iter()
                .map(|p| RunnerSummary {
                    name: p.name,
                    kind: p.kind,
                    enabled: p.enabled,
                    default: p.is_default,
                    announced: p.capabilities != RunnerCapabilities::default(),
                })
                .collect(),
            Err(_) => Vec::new(),
        }
    }
}

#[async_trait]
impl EnvironmentProbe for SetupEnvironment {
    async fn environment(
        &self,
        cx: &Ctx,
        request_origin: Option<&str>,
    ) -> Result<EnvironmentView, IdentityError> {
        let tools = self.host.tools().await;
        let (members, runners, local_runner) =
            tokio::join!(self.members(cx), self.runners(cx), self.local_runner());
        let members = members?;
        Ok(EnvironmentView {
            os: self.host.os(),
            arch: self.host.arch(),
            in_container: self.host.in_container(),
            as_root: self.host.is_root().await,
            origin_loopback: request_origin.is_some_and(is_loopback_origin),
            public_origin_loopback: self.statics.public_origin_loopback,
            tools: tools.tools,
            docker_daemon: tools.docker_daemon,
            seat_store: self.statics.seat_store,
            vault: self.statics.vault,
            sandbox_listener: self.statics.sandbox_listener,
            host_runner_file_enabled: self.statics.host_runner_file_enabled,
            members,
            runners,
            local_runner,
            console: self.statics.console,
        })
    }
}

/// The wire view of the managed runner's state: `off` is `ready` (it can be switched on).
pub(crate) fn local_runner_view(status: &LocalRunnerStatus) -> LocalRunnerView {
    let state = match status.state {
        LocalRunnerState::Off => "ready",
        LocalRunnerState::Starting => "starting",
        LocalRunnerState::Running => "running",
        LocalRunnerState::Failed => "failed",
        LocalRunnerState::Stopping => "stopping",
    };
    LocalRunnerView {
        state: state.to_owned(),
        reason: status.last_error.clone(),
    }
}

/// Whether an `Origin` (`http://localhost:5173`) or a `Host` (`[::1]:8080`) value names
/// `localhost`, `127.0.0.1` or `[::1]`.
pub(crate) fn is_loopback_origin(value: &str) -> bool {
    let value = value.trim();
    let parsed = if value.contains("://") {
        Url::parse(value)
    } else {
        Url::parse(&format!("http://{value}"))
    };
    parsed.is_ok_and(|url| is_loopback_url(&url))
}

/// Whether the public origin is a loopback address.
pub(crate) fn is_loopback_url(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip == Ipv4Addr::LOCALHOST,
        Some(Host::Ipv6(ip)) => ip == Ipv6Addr::LOCALHOST,
        None => false,
    }
}

/// Where the sandbox listener is bound.
pub(crate) fn sandbox_listener(listen: Option<std::net::SocketAddr>) -> SandboxListener {
    match listen.map(|a| a.ip()) {
        None => SandboxListener::Off,
        Some(IpAddr::V4(ip)) if ip.is_loopback() => SandboxListener::Loopback,
        Some(IpAddr::V6(ip)) if ip.is_loopback() => SandboxListener::Loopback,
        Some(_) => SandboxListener::Other,
    }
}

#[cfg(test)]
mod local_runner_view_tests {
    use super::*;

    #[test]
    fn every_state_has_its_wire_name_and_the_reason_travels() {
        for (state, name) in [
            (LocalRunnerState::Off, "ready"),
            (LocalRunnerState::Starting, "starting"),
            (LocalRunnerState::Running, "running"),
            (LocalRunnerState::Failed, "failed"),
            (LocalRunnerState::Stopping, "stopping"),
        ] {
            let view = local_runner_view(&LocalRunnerStatus {
                state,
                last_error: Some("the controller exited".to_owned()),
            });
            assert_eq!(view.state, name);
            assert_eq!(view.reason.as_deref(), Some("the controller exited"));
        }
    }
}
