//! The terminal of an installation (ADR-0053): the server runs the console gateway itself and
//! passes the browsers' WebSockets on to it.
//!
//! `[console] managed = true`, which the `selfhost` profile sets, and no gateway of one's own in
//! `[console] gateway_url` are all it takes. `serve` then starts `wrapt-gateway`, the program
//! beside the server, as a child process ([`gateway`]): an overload or a crash of a terminal stays
//! in that process, and the server starts it again. Both of its listeners are on loopback ports it
//! gets at every start, so an installation opens no port for it:
//!
//! * The browsers reach it through the server, on Wrapt's own address ([`socket`]).
//! * The machines reach it through the link every paired runner has with the server.
//!
//! **Files.** `<files.local.dir>/.console/`, for the server's own user only: the tunnel's
//! certificate authority, made at the first start and kept, because the machines of running
//! threads hold certificates it signed, and the gateway's configuration without its token. The
//! folder is in a backup of the files volume. It is no bucket: no route of the files service and
//! no part of a move reaches it, so an installation that moves to another server gets a new
//! authority there.

pub mod gateway;
pub mod socket;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use wrapt_console::{ConsoleConfig, ManagedGateway, TerminalLimits};
use wrapt_files::FilesConfig;

use crate::local_runner::{Locator, ProcessSpawner, Spawner};

/// The folder inside `[files.local] dir`. The dot keeps it out of the buckets: no bucket name
/// starts with one.
pub const DIR: &str = ".console";

/// How the gateway is found and started; tests inject their own.
#[derive(Clone)]
pub struct Start {
    /// Where `wrapt-gateway` is looked up.
    pub locator: Locator,
    /// Starts it.
    pub spawner: Arc<dyn Spawner>,
    /// How long after one answer it is asked again whether it still answers.
    pub ask_every: Duration,
}

impl Start {
    /// The program beside the server's, as a child process.
    #[must_use]
    pub fn system() -> Self {
        Self {
            locator: Locator::system(),
            spawner: Arc::new(ProcessSpawner),
            ask_every: Duration::from_secs(10),
        }
    }
}

impl std::fmt::Debug for Start {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Start")
            .field("locator", &self.locator)
            .finish_non_exhaustive()
    }
}

/// The terminal of this server: shared by the console service, the supervisor of the gateway, the
/// WebSocket route and the runner link.
#[derive(Debug, Clone)]
pub struct Terminal {
    /// Where the gateway answers, and who has terminals open.
    pub gateway: Arc<ManagedGateway>,
    dir: PathBuf,
    app_origin: String,
    start: Start,
}

impl Terminal {
    /// The terminal the configuration asks for. `None` when it asks for none, or when this server
    /// cannot have one; the reason is then logged once.
    #[must_use]
    pub fn new(
        console: &ConsoleConfig,
        files: &FilesConfig,
        app_origin: &str,
        start: Start,
    ) -> Option<Self> {
        if !console.managed || console.gateway_url.is_some() {
            return None;
        }
        let Some(local) = &files.local else {
            tracing::info!("threads have no terminal: `[files.local] dir` is not set");
            return None;
        };
        if start.locator.gateway().is_none() {
            tracing::info!(
                "threads have no terminal: wrapt-gateway is not installed beside the server"
            );
            return None;
        }
        // `http` becomes `ws` and `https` becomes `wss`.
        let base = app_origin.replacen("http", "ws", 1);
        Some(Self {
            gateway: Arc::new(ManagedGateway::new(
                format!("{base}{}", socket::BASE),
                TerminalLimits::default(),
            )),
            dir: PathBuf::from(&local.dir).join(DIR),
            app_origin: app_origin.to_owned(),
            start,
        })
    }

    /// The folder with the authority that signs the machines' certificates.
    #[must_use]
    pub fn ca_dir(&self) -> PathBuf {
        self.dir.join("tunnel-ca")
    }
}
