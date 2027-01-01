//! The console gateway the server runs itself on an installation (`[console] managed`, ADR-0053):
//! where it answers now, whose service account it uses, and how many terminals are open through
//! the server.
//!
//! The server starts `wrapt-gateway` as a child process on loopback ports it picks at every start
//! and passes the browsers' WebSockets on to it. This is the state both sides share: the
//! supervisor writes it, [`ConsoleService`](crate::ConsoleService) and the server's WebSocket
//! route read it. The addresses are for the server only: they are in no answer, no log line and
//! no `Debug` output.

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex, PoisonError, RwLock},
};

use uuid::Uuid;
use wrapt_core::{Timestamp, id::UserId};

/// How many terminals may be open at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalLimits {
    /// Of one person, over all browser tabs and computers.
    pub per_person: usize,
    /// Of everybody together.
    pub total: usize,
}

impl Default for TerminalLimits {
    fn default() -> Self {
        Self {
            per_person: 16,
            total: 200,
        }
    }
}

/// Why no more terminals may be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoRoom {
    /// The person has as many open as one person may have.
    Person(usize),
    /// The server has as many open as it allows.
    Server,
}

/// A gateway that answers.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct LiveGateway {
    /// Its HTTP and WebSocket listener.
    pub browser: SocketAddr,
    /// Its listener for the machines.
    pub tunnel: SocketAddr,
    /// Since when it runs.
    pub since: Timestamp,
    /// Since when there is the authority that signs the machines' certificates.
    pub authority_since: Timestamp,
}

#[derive(Default)]
struct State {
    account: Option<Uuid>,
    live: Option<LiveGateway>,
}

#[derive(Default)]
struct Open {
    total: usize,
    by_person: HashMap<Uuid, usize>,
}

/// See the [module documentation](self).
pub struct ManagedGateway {
    url: String,
    limits: TerminalLimits,
    state: RwLock<State>,
    open: Arc<Mutex<Open>>,
}

impl std::fmt::Debug for ManagedGateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagedGateway")
            .field("url", &self.url)
            .field("live", &self.live().is_some())
            .finish_non_exhaustive()
    }
}

impl ManagedGateway {
    /// A gateway that does not answer yet. `url` is the WebSocket base browsers get, on Wrapt's
    /// own address, without `/console`.
    #[must_use]
    pub fn new(url: impl Into<String>, limits: TerminalLimits) -> Self {
        Self {
            url: url.into(),
            limits,
            state: RwLock::default(),
            open: Arc::default(),
        }
    }

    /// The WebSocket base browsers get.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Trusts `account` as this gateway's service account, from before its first token on.
    pub fn set_account(&self, account: Option<Uuid>) {
        self.write(|state| state.account = account);
    }

    /// Whether `account` is this gateway's service account.
    #[must_use]
    pub fn is_account(&self, account: Uuid) -> bool {
        self.read(|state| state.account == Some(account))
    }

    /// Where the gateway answers from now on; `None` when it does not.
    pub fn set_live(&self, live: Option<LiveGateway>) {
        self.write(|state| state.live = live);
    }

    /// Where the gateway answers now.
    #[must_use]
    pub fn live(&self) -> Option<LiveGateway> {
        self.read(|state| state.live)
    }

    /// Whether `person` may open one more terminal now.
    ///
    /// # Errors
    /// Which limit is reached.
    pub fn room(&self, person: UserId) -> Result<(), NoRoom> {
        self.check(
            &self.open.lock().unwrap_or_else(PoisonError::into_inner),
            person,
        )
    }

    /// Takes a place for one terminal of `person`, held until the answer is dropped.
    ///
    /// # Errors
    /// Which limit is reached.
    pub fn enter(&self, person: UserId) -> Result<OpenTerminal, NoRoom> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        self.check(&open, person)?;
        open.total += 1;
        *open.by_person.entry(person.as_uuid()).or_default() += 1;
        Ok(OpenTerminal {
            open: self.open.clone(),
            person: person.as_uuid(),
        })
    }

    fn check(&self, open: &Open, person: UserId) -> Result<(), NoRoom> {
        let theirs = open.by_person.get(&person.as_uuid()).copied();
        if theirs.unwrap_or_default() >= self.limits.per_person {
            Err(NoRoom::Person(self.limits.per_person))
        } else if open.total >= self.limits.total {
            Err(NoRoom::Server)
        } else {
            Ok(())
        }
    }

    fn read<T>(&self, get: impl FnOnce(&State) -> T) -> T {
        get(&self.state.read().unwrap_or_else(PoisonError::into_inner))
    }

    fn write(&self, set: impl FnOnce(&mut State)) {
        set(&mut self.state.write().unwrap_or_else(PoisonError::into_inner));
    }
}

/// The place of one open terminal (see [`ManagedGateway::enter`]).
pub struct OpenTerminal {
    open: Arc<Mutex<Open>>,
    person: Uuid,
}

impl Drop for OpenTerminal {
    fn drop(&mut self) {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        open.total = open.total.saturating_sub(1);
        if let Some(theirs) = open.by_person.get_mut(&self.person) {
            *theirs = theirs.saturating_sub(1);
            if *theirs == 0 {
                open.by_person.remove(&self.person);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_closed_terminal_frees_its_place() {
        let gateway = ManagedGateway::new(
            "wss://wrapt.example/api/v1/terminal",
            TerminalLimits {
                per_person: 2,
                total: 3,
            },
        );
        let (maya, tom) = (UserId::new(), UserId::new());
        let first = gateway.enter(maya).unwrap();
        let _second = gateway.enter(maya).unwrap();
        assert_eq!(gateway.enter(maya).err(), Some(NoRoom::Person(2)));
        assert_eq!(gateway.room(tom), Ok(()));
        let _third = gateway.enter(tom).unwrap();
        assert_eq!(gateway.room(tom), Err(NoRoom::Server));
        drop(first);
        assert_eq!(gateway.room(maya), Ok(()));
        assert_eq!(gateway.room(tom), Ok(()));
    }

    #[test]
    fn debug_output_names_no_address() {
        let gateway = ManagedGateway::new("wss://wrapt.example/x", TerminalLimits::default());
        gateway.set_live(Some(LiveGateway {
            browser: "127.0.0.1:45671".parse().unwrap(),
            tunnel: "127.0.0.1:45672".parse().unwrap(),
            since: Timestamp::from_jiff(jiff::Timestamp::UNIX_EPOCH),
            authority_since: Timestamp::from_jiff(jiff::Timestamp::UNIX_EPOCH),
        }));
        let text = format!("{gateway:?}");
        assert!(
            text.contains("live: true") && !text.contains("4567"),
            "{text}"
        );
    }
}
