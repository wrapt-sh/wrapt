//! Sign-in on the local instance (OV3, D2). OS3h cancels every navigation to `/auth/login` and
//! opens the system browser. On the local Wrapt that would send a person with no account, or
//! still in setup, to a browser for nothing, so for a `local` entry the shell reads the
//! instance's `GET /auth/options` at that moment and decides: when the request is proven to come
//! from this computer and either local mode or a pending setup applies, the same URL loads in
//! the window with a one-time allowance (window, exact URL, 10 s); otherwise the system-browser
//! sign-in starts as for any instance.

use url::Url;

use super::{Host, InstanceApi, Notice, Shell, ShellError, Show, TokenStore, lock, window_label};
use crate::login::Purpose;
use crate::nav::{self, Navigation};

impl<A: InstanceApi, T: TokenStore, H: Host> Shell<A, T, H> {
    /// Whether the entry is the Wrapt this app runs on this computer.
    #[must_use]
    pub fn is_local_instance(&self, id: &str) -> bool {
        lock(&self.store).get(id).is_some_and(|i| i.local)
    }

    /// What an instance window does with a navigation: the one allowance a local sign-in page
    /// was given (used up here), else the rule of [`nav::decide_navigation`].
    #[must_use]
    pub fn decide_navigation(&self, id: &str, url: &Url) -> Navigation {
        if self.take_login_allowance(id, url) {
            return Navigation::Allow;
        }
        match self.instance(id) {
            Ok(instance) => nav::decide_navigation(&instance.origin, url),
            Err(_) => Navigation::Block,
        }
    }

    /// Whether the window of `id` may load `url` now because a local sign-in decision granted it;
    /// a match is used up.
    #[must_use]
    pub fn take_login_allowance(&self, id: &str, url: &Url) -> bool {
        lock(&self.allowances).take(&window_label(id), url, self.now())
    }

    /// The window of the entry navigated to its `/auth/login` (the navigation was cancelled).
    /// For an entry that is not local this is [`Self::on_login_navigation`] and reads nothing.
    ///
    /// # Errors
    /// [`ShellError::NotFound`] and the errors of starting a login.
    pub async fn on_local_login_navigation(
        &self,
        id: &str,
        url: &Url,
        purpose: Purpose,
        destination: Option<&str>,
    ) -> Result<(), ShellError> {
        let instance = self.instance(id)?;
        if !instance.local {
            return self.on_login_navigation(id, purpose, destination);
        }
        if !instance.origin.contains(url) {
            return Ok(());
        }
        // Never a cached answer: the mode changes (setup done, an account created).
        let options = self.api.fetch_options(&instance.origin).await;
        let in_window = options.is_ok_and(|o| o.local && (o.local_sign_in || o.setup_pending));
        // The entry may have been removed or moved while the read was in flight.
        let Ok(current) = self.instance(id) else {
            return Ok(());
        };
        if !current.local || current.origin != instance.origin {
            return Ok(());
        }
        if !in_window {
            return self.on_login_navigation(id, purpose, destination);
        }
        lock(&self.allowances).grant(&window_label(id), url, self.now());
        // In its own webview, where it is: the person may have switched to another screen while
        // the options were read, and this reload must not take the window back (OS3h-2).
        if self
            .host
            .show_instance(&current, url, Show::InPlace)
            .is_err()
        {
            let _ = self.take_login_allowance(id, url);
            self.notice(Notice::OpenFailed);
        }
        Ok(())
    }
}
