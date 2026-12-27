//! "Use this computer as a runner" in the shell (OV3, D5): what the Start card and the runner
//! page read, and the buttons of that page. The runner mode itself is behind
//! [`RunnerControl`].

use std::sync::Arc;

use super::{Host, InstanceApi, Shell, ShellError, TokenStore};
use crate::runnermode::{Availability, RunnerControl, RunnerError, RunnerView};
use crate::start::RunnerFacts;

/// The page the "Get Lima" button opens (fixed: a page never passes a URL).
pub const LIMA_URL: &str = "https://lima-vm.io/";

impl<A: InstanceApi + 'static, T: TokenStore + 'static, H: Host + 'static> Shell<A, T, H> {
    /// Gives the shell the runner mode. Once; a second call keeps the first.
    pub fn attach_runner(self: &Arc<Self>, control: Arc<dyn RunnerControl>) {
        let _ = self.runner.set(control);
    }
}

impl<A: InstanceApi, T: TokenStore, H: Host> Shell<A, T, H> {
    /// What the Start card knows about the runner (from the last read; see
    /// [`Self::refresh_runner`]).
    pub(super) fn runner_facts(&self) -> RunnerFacts {
        self.runner.get().map_or(RunnerFacts::NONE, |control| {
            let cache = control.cached();
            RunnerFacts {
                exists: cache.exists,
                state: cache.state,
                availability: control.availability(),
            }
        })
    }

    /// Reads whether a runner exists here (and its state), for the Start card.
    pub async fn refresh_runner(&self) {
        if let Some(control) = self.runner.get() {
            control.refresh_exists().await;
        }
    }

    /// What the runner page shows. `refresh` asks the runner itself (Linux: an administrator
    /// prompt); a Mac reads it on every call.
    ///
    /// # Errors
    /// [`ShellError::RunnerUnavailable`] when there is no runner mode (a build without it).
    pub async fn runner_view(&self, refresh: bool) -> Result<RunnerView, ShellError> {
        let control = self.runner.get().ok_or(ShellError::RunnerUnavailable)?;
        Ok(control.view(refresh).await)
    }

    /// Sets the runner up, or starts it again, in the background; the page follows
    /// [`Self::runner_view`].
    ///
    /// # Errors
    /// [`ShellError::RunnerUnavailable`] when it cannot start here.
    pub async fn runner_prepare(&self) -> Result<(), ShellError> {
        let control = self.runner.get().ok_or(ShellError::RunnerUnavailable)?;
        if control.availability() != Availability::Ready {
            return Err(ShellError::RunnerUnavailable);
        }
        control.prepare();
        Ok(())
    }

    /// "Stop runner".
    ///
    /// # Errors
    /// [`ShellError::RunnerUnavailable`], [`ShellError::RunnerUnsupported`] (Linux) or
    /// [`ShellError::RunnerFailed`].
    pub async fn runner_stop(&self) -> Result<(), ShellError> {
        let control = self.runner.get().ok_or(ShellError::RunnerUnavailable)?;
        control.stop().await.map_err(map)
    }

    /// "Remove runner": deletes the VM and every workspace in it. Only with `confirmed`.
    ///
    /// # Errors
    /// [`ShellError::RunnerNotConfirmed`], then as [`Self::runner_stop`].
    pub async fn runner_remove(&self, confirmed: bool) -> Result<(), ShellError> {
        if !confirmed {
            return Err(ShellError::RunnerNotConfirmed);
        }
        let control = self.runner.get().ok_or(ShellError::RunnerUnavailable)?;
        control.remove().await.map_err(map)
    }

    /// "Get Lima": opens Lima's page in the system browser.
    ///
    /// # Errors
    /// The opener's errors.
    pub fn runner_open_lima(&self) -> Result<(), ShellError> {
        self.open_external(LIMA_URL)
    }
}

const fn map(e: RunnerError) -> ShellError {
    match e {
        RunnerError::NotAvailable => ShellError::RunnerUnavailable,
        RunnerError::Unsupported => ShellError::RunnerUnsupported,
        RunnerError::Failed => ShellError::RunnerFailed,
    }
}
