//! The Start page's options and Join (OV3, D3).

use serde::Serialize;

use super::{Host, InstanceApi, Opened, Shell, ShellError, TokenStore, lock};
use crate::join::{self, JoinError, Target};
use crate::localserver::{Record, State};
use crate::origin::Origin;
use crate::pages::Page;
use crate::start::{LocalFacts, Platform, StartOptions, options};

/// What joining did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Joined {
    /// An address: the entry opened (`shown`), or a notice says why it did not.
    Opened { shown: bool },
    /// An invite link: it is open in the system browser; the page offers "Sign in" for the entry.
    Invite { id: String },
}

const MAX_NAME_CHARS: usize = 80;

impl<A: InstanceApi, T: TokenStore, H: Host> Shell<A, T, H> {
    /// What the Start page shows on this computer.
    #[must_use]
    pub fn start_options(&self) -> StartOptions {
        let view = self.local_view();
        options(
            Platform::current(),
            &LocalFacts {
                available: view.available,
                // One whose first start never succeeded holds nothing: the questions are asked
                // again, with a way to choose differently.
                record: view.has_record
                    && Record::load(&self.data_dir).is_some_and(|r| r.entry_created),
                entry_id: lock(&self.store).local().map(|i| i.id.clone()),
                state: match view.state {
                    State::Stopped => "stopped",
                    State::Starting { .. } => "starting",
                    State::Ready { .. } => "running",
                    State::Failed { .. } => "failed",
                },
            },
            &self.runner_facts(),
        )
    }

    /// App start, and a reopen with no window: the first screen, and the Wrapt to open by default,
    /// the one used last (`None` with no Wrapts, or when a launch link asked for something else).
    pub fn launch(&self, has_link: bool) -> Option<String> {
        let ticket = self.navigation();
        self.launch_navigation
            .store(ticket, std::sync::atomic::Ordering::SeqCst);
        let page = self.launch_page();
        self.show_for(ticket, &page);
        if has_link {
            return None;
        }
        lock(&self.store)
            .list()
            .iter()
            .max_by_key(|i| i.last_used)
            .map(|i| i.id.clone())
    }

    /// The page the window shows first: Start with no Wrapts, else the list (a Wrapt opening
    /// takes its place).
    #[must_use]
    pub fn launch_page(&self) -> Page {
        if lock(&self.store).list().is_empty() {
            Page::Start
        } else {
            Page::Picker
        }
    }

    /// The address of the Wrapt this app runs, when there is one.
    fn local_origin(&self) -> Option<Origin> {
        let from_entry = lock(&self.store).local().map(|i| i.origin.clone());
        from_entry.or_else(|| {
            self.persisted_origin()
                .and_then(|text| Origin::parse(&text).ok())
        })
    }

    /// Joins an existing Wrapt from what the person typed: an invite link or an address.
    ///
    /// An address is version-checked, added (an entry for the same origin is reused) and opened.
    /// An invite link is version-checked and its entry added or reused, then opened **in the
    /// system browser**, exactly as given: the invite is accepted there, in one cookie store; no
    /// window loads it and no sign-in starts until "Sign in" (`start_sign_in`).
    ///
    /// # Errors
    /// [`ShellError::JoinInvalid`] and [`ShellError::JoinOwn`] for input that is refused (nothing
    /// is requested or added); the version check's and the store's errors.
    pub async fn join_instance(&self, input: &str) -> Result<Joined, ShellError> {
        let local = self.local_origin();
        let target = join::parse(input, local.as_ref()).map_err(|e| match e {
            JoinError::Own => ShellError::JoinOwn,
            _ => ShellError::JoinInvalid,
        })?;
        let id = self.entry_for(target.origin()).await?;
        match target {
            Target::Bare(_) => {
                let opened = self.open_instance(&id, None).await?;
                Ok(Joined::Opened {
                    shown: opened == Opened::Shown,
                })
            }
            Target::Invite { url, .. } => {
                self.open_external(&url)?;
                Ok(Joined::Invite { id })
            }
        }
    }

    /// The entry of `origin`, after the version guard: the existing one, or a new one named
    /// after the host.
    async fn entry_for(&self, origin: &Origin) -> Result<String, ShellError> {
        let existing = lock(&self.store)
            .find_by_origin(origin)
            .map(|i| i.id.clone());
        if let Some(id) = existing {
            self.check_instance(origin.as_str()).await?;
            return Ok(id);
        }
        let name: String = origin.host_port().chars().take(MAX_NAME_CHARS).collect();
        Ok(self.add_instance(&name, origin.as_str()).await?.id)
    }
}
