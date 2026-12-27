//! The local Wrapt in the shell (OV3, D2): its entry, waiting for it when it opens, the Start
//! choice, "Remove Wrapt on this Mac" and the commands the starting and failed pages use. The
//! server itself is the supervisor behind [`LocalControl`].

use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};

use super::{Host, InstanceApi, Shell, ShellError, StoreError, TokenStore, lock};
use crate::localserver::{LocalControl, Record, State};
use crate::origin::Origin;
use crate::pages::Page;

/// The web app starts its setup at "How you will use it" from this path.
pub const SETUP_NEW_PATH: &str = "/setup?path=new";
pub const POSTGRES_DOWNLOAD_MAC: &str = "https://postgresapp.com/downloads.html";
pub const POSTGRES_DOWNLOAD_LINUX: &str = "https://www.postgresql.org/download/linux/";

/// `mac`, `linux` or `win`: what the pages call this computer.
#[must_use]
pub const fn computer() -> &'static str {
    if cfg!(target_os = "macos") {
        "mac"
    } else if cfg!(windows) {
        "win"
    } else {
        "linux"
    }
}

/// The name of the local entry.
#[must_use]
pub const fn local_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "This Mac"
    } else {
        "This computer"
    }
}

/// What the failed page can open (a fixed list: a page never passes a URL or a path).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalOpen {
    /// The PostgreSQL download page of this platform, in the system browser.
    PostgresDownload,
    /// The local address, in the system browser ("Open it").
    InBrowser,
    /// The log folder, in the file manager.
    Logs,
}

/// What the starting and failed pages read.
#[derive(Debug, Clone, Serialize)]
pub struct LocalView {
    #[serde(flatten)]
    pub state: State,
    pub computer: &'static str,
    /// A local server can run in this build and on this computer.
    pub available: bool,
    /// The local server is set up (its record exists).
    pub has_record: bool,
    /// The setup begun in the app, while it runs: the "Setting up" page draws its steps.
    pub setup: Option<super::SetupView>,
}

impl<A: InstanceApi + 'static, T: TokenStore + 'static, H: Host + 'static> Shell<A, T, H> {
    /// Gives the shell the supervisor and the hook that creates and checks the local entry on
    /// every `ready`. Once; a second call keeps the first.
    pub fn attach_local_server(self: &Arc<Self>, control: Arc<dyn LocalControl>) {
        let weak = Arc::downgrade(self);
        control.set_ready_hook(Box::new(move |origin| {
            weak.upgrade()
                .map_or(Ok(()), |shell| shell.local_ready(origin))
        }));
        let _ = self.local.set(control);
    }
}

impl<A: InstanceApi, T: TokenStore, H: Host> Shell<A, T, H> {
    /// App start: the supervisor runs whenever the record exists and its home is on disk,
    /// whether or not an entry points at it.
    pub fn start_local_at_launch(&self) {
        let Some(control) = self.local.get() else {
            return;
        };
        if control.available()
            && Record::load(&self.data_dir).is_some_and(|record| record.home_exists())
        {
            control.start();
        }
    }

    /// The local server reported `ready` at `origin`: the one local entry is created on the
    /// first one (never again after the person removed or re-pointed it), and a later `ready` at
    /// another address is refused, because the address is fixed.
    ///
    /// # Errors
    /// The failure code the supervisor puts in its state: `origin_refused` or `origin_changed`.
    pub fn local_ready(&self, origin: &Origin) -> Result<(), &'static str> {
        if !origin.as_str().starts_with("http://") || !origin.is_loopback() {
            return Err("origin_refused");
        }
        let created = {
            let mut store = lock(&self.store);
            if let Some(local) = store.local() {
                return if &local.origin == origin {
                    Ok(())
                } else {
                    Err("origin_changed")
                };
            }
            let Some(mut record) = Record::load(&self.data_dir) else {
                return Ok(());
            };
            if record.entry_created {
                return Ok(());
            }
            match store.add_local(local_name(), origin.as_str(), self.now()) {
                Ok(_) | Err(StoreError::Duplicate) => {}
                // Not recorded as created: the next `ready` tries again.
                Err(_) => return Ok(()),
            }
            record.entry_created = true;
            let _ = record.save(&self.data_dir);
            true
        };
        if created {
            self.host.instances_changed(&self.instances());
            self.changed();
        }
        Ok(())
    }

    /// What the pages show.
    #[must_use]
    pub fn local_view(&self) -> LocalView {
        let control = self.local.get();
        LocalView {
            state: control.map_or(State::Stopped, |c| c.state()),
            computer: computer(),
            available: control.is_some_and(|c| c.available()),
            has_record: Record::load(&self.data_dir).is_some(),
            setup: self.setup_view(),
        }
    }

    /// Before an open of the local entry (the navigation `ticket`): waits for the server, with
    /// the starting page in front meanwhile. `true` when it is ready; `false` after showing the
    /// failed page (only while `ticket` is the latest navigation).
    pub(super) async fn await_local(&self, ticket: u64) -> bool {
        let Some(control) = self.local.get() else {
            return true;
        };
        let mut state = control.state();
        if state == State::Stopped {
            let runnable = control.available()
                && Record::load(&self.data_dir).is_some_and(|record| record.home_exists());
            if !runnable {
                self.show_for(ticket, &Page::ServerFailed);
                return false;
            }
            control.start();
            state = control.state();
        }
        if matches!(state, State::Starting { .. }) {
            self.show_for(ticket, &Page::Starting);
            state = control.settled().await;
        }
        if matches!(state, State::Ready { .. }) {
            true
        } else {
            self.show_for(ticket, &Page::ServerFailed);
            false
        }
    }

    /// The Start choice: sets up the record when there is none, starts the server, shows the
    /// starting page, and opens the local entry when it is ready (at `/setup?path=new` when this
    /// is a new Wrapt with no answers from the app; with answers, the local setup page loads
    /// hidden instead). A failure shows the failed page.
    ///
    /// # Errors
    /// [`ShellError::LocalUnavailable`] where no local server can run; [`ShellError::LocalSetup`]
    /// when the record cannot be written.
    pub async fn start_local_server(&self) -> Result<(), ShellError> {
        self.begin_local(true).await
    }

    /// "Try again": the same, with a fresh failure count.
    ///
    /// # Errors
    /// As [`Self::start_local_server`].
    pub async fn retry_local_server(&self) -> Result<(), ShellError> {
        self.begin_local(false).await
    }

    /// Claims the person's start of the local server: `None` while one is under way.
    ///
    /// Every such start arrives twice. The command shows the starting page while its request is
    /// still open; the page it leaves cuts the request off, and Tauri then sends the same command
    /// again by `postMessage` (`ipc-protocol.js`). Two starts would race: the earlier one, no
    /// longer the latest navigation, gives up the waiting setup that the later one needs.
    pub(super) fn claim_local_start(&self) -> Option<super::LocalStart<'_>> {
        self.local_start
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| super::LocalStart(&self.local_start))
    }

    /// The person's start of the local server; a repeat while one is under way does nothing.
    pub(super) async fn begin_local(&self, explicit: bool) -> Result<(), ShellError> {
        let Some(_start) = self.claim_local_start() else {
            return Ok(());
        };
        self.begin_local_claimed(explicit).await
    }

    /// [`Self::begin_local`] under its claim.
    pub(super) async fn begin_local_claimed(&self, explicit: bool) -> Result<(), ShellError> {
        let control = self
            .local
            .get()
            .filter(|c| c.available())
            .ok_or(ShellError::LocalUnavailable)?;
        let had_entry = lock(&self.store).local().is_some();
        // A new Wrapt: no record, or one whose first start never reached `ready`.
        let new_setup = match Record::load(&self.data_dir) {
            None => {
                Record::new(&self.data_dir, self.now())
                    .save(&self.data_dir)
                    .map_err(|_| ShellError::LocalSetup)?;
                true
            }
            Some(mut record) => {
                let new_setup = !record.entry_created && !had_entry;
                if explicit && record.entry_created && !had_entry {
                    // The person asked for it: the next `ready` brings the entry back.
                    record.entry_created = false;
                    record
                        .save(&self.data_dir)
                        .map_err(|_| ShellError::LocalSetup)?;
                }
                new_setup
            }
        };
        // The person's choice on Start: a navigation request like an open (D5).
        let ticket = self.navigation();
        // A setup's own list is in front: it draws this start as its first steps, and why it
        // failed under them.
        let listed = self.setup_waiting();
        if !listed {
            self.host.show_page(&Page::Starting);
        }
        control.retry();
        let State::Ready { url } = control.settled().await else {
            if !listed {
                self.show_for(ticket, &Page::ServerFailed);
            }
            return Ok(());
        };
        // A server that kept running fires no new `ready`: bring the entry back from its origin.
        if lock(&self.store).local().is_none() {
            let created = Origin::parse(&url)
                .map_err(|_| "origin_refused")
                .and_then(|origin| self.local_ready(&origin));
            if created.is_err() {
                self.drop_waiting_setup();
                self.show_for(ticket, &Page::ServerFailed);
                return Ok(());
            }
        }
        // The Wrapt takes the window's place of the starting page, unless the person went
        // elsewhere meanwhile (a setup that waited for this start is given up with it).
        if !self.is_latest(ticket) {
            self.drop_waiting_setup();
            return Ok(());
        }
        let local = lock(&self.store).local().map(|i| i.id.clone());
        if let Some(id) = local {
            if new_setup && self.setup_waiting() {
                // The questions were answered in the app: the local Wrapt's own page finishes
                // the setup, hidden behind the steps.
                return self.load_local_setup(&id, ticket).await;
            }
            // Answers for a Wrapt that was set up already are not used.
            self.drop_waiting_setup();
            self.open_instance(&id, new_setup.then_some(SETUP_NEW_PATH))
                .await?;
        }
        Ok(())
    }

    /// Quit: stops the server (SIGTERM, 40 s, then kill) before the app exits (`quit.rs`).
    pub async fn stop_local_server(&self) {
        if let Some(control) = self.local.get() {
            control.stop().await;
        }
    }

    /// "Remove Wrapt on this Mac": stops the server, removes the entry that is still the local
    /// one, deletes the home directory and the record. Only with `confirmed`.
    ///
    /// # Errors
    /// [`ShellError::NotConfirmed`]; [`ShellError::LocalRemove`] when the home could not be
    /// deleted (the record stays, so it can be tried again); the entry's own cleanup error.
    pub async fn remove_local_server(&self, confirmed: bool) -> Result<(), ShellError> {
        if !confirmed {
            return Err(ShellError::NotConfirmed);
        }
        self.stop_local_server().await;
        let entry = lock(&self.store).local().map(|i| i.id.clone());
        let entry_result = match entry {
            Some(id) => self.remove_instance(&id).await,
            None => Ok(()),
        };
        // Only the directory this app uses is ever deleted (`Record::load` checks it).
        if let Some(record) = Record::load(&self.data_dir) {
            match std::fs::remove_dir_all(&record.home) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(ShellError::LocalRemove),
            }
        }
        // A finished setup whose Continue was never pressed belonged to this Wrapt.
        self.drop_setup();
        Record::remove(&self.data_dir).map_err(|_| ShellError::LocalRemove)?;
        entry_result
    }

    /// The failed page's buttons that open something outside the app.
    ///
    /// # Errors
    /// [`ShellError::NotFound`] when there is nothing to open; the opener's errors.
    pub fn local_server_open(&self, what: LocalOpen) -> Result<(), ShellError> {
        match what {
            LocalOpen::PostgresDownload => self.open_external(if cfg!(target_os = "macos") {
                POSTGRES_DOWNLOAD_MAC
            } else {
                POSTGRES_DOWNLOAD_LINUX
            }),
            LocalOpen::InBrowser => {
                let origin = lock(&self.store)
                    .local()
                    .map(|i| i.origin.as_str().to_owned())
                    .or_else(|| self.persisted_origin())
                    .ok_or(ShellError::NotFound)?;
                self.open_external(&origin)
            }
            LocalOpen::Logs => {
                let logs = Record::load(&self.data_dir)
                    .ok_or(ShellError::NotFound)?
                    .home
                    .join("logs");
                std::fs::create_dir_all(&logs).map_err(|_| ShellError::Host)?;
                self.host.open_folder(&logs)?;
                Ok(())
            }
        }
    }

    /// The address from `ports.json` in the home (the server that is already running answers
    /// there), for "Open it" when there is no entry.
    pub(super) fn persisted_origin(&self) -> Option<String> {
        let record = Record::load(&self.data_dir)?;
        let text = std::fs::read_to_string(record.home.join("ports.json")).ok()?;
        let port = serde_json::from_str::<serde_json::Value>(&text)
            .ok()?
            .get("app")?
            .as_u64()?;
        u16::try_from(port)
            .ok()
            .map(|port| format!("http://127.0.0.1:{port}"))
    }
}
