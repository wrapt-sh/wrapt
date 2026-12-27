//! `runner run --wait-for-wrapt` (OV4d2): the machine holds a one-time pairing token and
//! Wrapt's public link key, and lets Wrapt dial it.
//!
//! The listener is [`Agent::listen`](super) with the token form of the handshake
//! (`pair.v2-token`): no code is made or shown, nothing is advertised on the local network, and a
//! join is accepted only when it names the provisioned Wrapt key. After a join the agent stores
//! `pairing.json` (`method: "token"`) and continues exactly as after a code join with
//! `wrapt_dials`: the link service serves the link on the pairing address.

use std::{
    future::Future,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use wrapt_runner_pairing::{
    MachineSession, PairingToken, PublicKey, server::machine_router_with_interval,
};

use super::{
    Agent, AgentEvent, Outcome,
    state::{self, PairingFile, Paths, WaitFile},
};
use crate::{
    cli::{CliError, RunArgs},
    local::docker::{DockerError, DockerOps},
};

/// What `--wait-for-wrapt` adds to the agent's settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitSettings {
    /// Where Wrapt's public link key is kept: `<state-dir>/wrapt-key` for Docker, the chart's
    /// mounted Secret key for `--kind k8s`.
    pub key_file: PathBuf,
}

/// Checks `--wait-for-wrapt`: a token (or a pairing already made, or the marker that the token
/// was spent, which lets a reset or forgotten runner restart with a code) and a Wrapt key that is
/// one valid `ssh-ed25519` line. `token_file` is where the token waits.
pub(super) fn settings(
    args: &RunArgs,
    token_file: &Path,
) -> Result<Option<WaitSettings>, CliError> {
    if !args.wait_for_wrapt {
        return Ok(None);
    }
    let paths = Paths::new(&args.state_dir, &args.runtime_dir);
    // After the pairing is acknowledged the token is gone: a restart has a pairing instead, or,
    // once the pairing is removed, the spent-token marker.
    if !token_file.exists()
        && !paths.pairing().exists()
        && !paths.core_token().exists()
        && !paths.pairing_token_spent().exists()
    {
        return Err(super::fail(format!(
            "--wait-for-wrapt needs a pairing token at {} (install the runner again with a new token)",
            token_file.display()
        )));
    }
    let key_file = args
        .wrapt_key_file
        .clone()
        .unwrap_or_else(|| paths.wrapt_key());
    load_key(&key_file)?;
    Ok(Some(WaitSettings { key_file }))
}

/// Reads Wrapt's public key: exactly one `ssh-ed25519` line.
fn load_key(path: &Path) -> Result<PublicKey, CliError> {
    let bad = |why: &str| {
        super::fail(format!(
            "the Wrapt key at {} {why}: --wait-for-wrapt needs Wrapt's public link key (one ssh-ed25519 line)",
            path.display()
        ))
    };
    let text = std::fs::read_to_string(path).map_err(|_| bad("could not be read"))?;
    let line = text.trim();
    if line.is_empty() || line.contains(['\n', '\r']) || !line.starts_with("ssh-ed25519 ") {
        return Err(bad("is not one ssh-ed25519 line"));
    }
    PublicKey::parse(line).map_err(|_| bad("is not a valid key"))
}

impl<D, F, Fut> Agent<F>
where
    D: DockerOps + Clone + 'static,
    F: Fn(String) -> Fut,
    Fut: Future<Output = Result<D, DockerError>>,
{
    /// Serves the token handshake until Wrapt joins (or the stop signal).
    pub(super) async fn wait_listen(&mut self) -> Result<Outcome, CliError> {
        let key_file = self
            .settings
            .wait
            .as_ref()
            .map(|w| w.key_file.clone())
            .ok_or_else(|| super::fail("this agent is not waiting for Wrapt"))?;
        let wrapt_key = load_key(&key_file)?;
        let text = std::fs::read_to_string(self.token_path())
            .map_err(|e| super::fail(format!("the pairing token file could not be read: {e}")))?;
        let token = PairingToken::parse(text.trim())
            .map_err(|_| super::fail("the pairing token file does not hold a pairing token"))?;
        let metadata = self.metadata().await?;
        let clock = self.tuning.clock.clone();
        let wrapt_fingerprint = wrapt_key.fingerprint();
        let session = Arc::new(Mutex::new(MachineSession::with_token(
            &token,
            wrapt_key,
            clock(),
        )));
        let listener = tokio::net::TcpListener::bind(self.settings.pair_listen)
            .await
            .map_err(|e| {
                super::fail(format!(
                    "could not listen for Wrapt on {}: {e}",
                    self.settings.pair_listen
                ))
            })?;
        let addr = listener
            .local_addr()
            .map_err(|e| super::fail(format!("the pairing listener has no address: {e}")))?;
        let (joined_tx, mut joined_rx) = mpsc::unbounded_channel::<()>();
        let stored = Arc::new(AtomicBool::new(false));
        let pairing_path = self.paths.pairing();
        let joined_paths = self.paths.clone();
        let joined_clock = clock.clone();
        let router = machine_router_with_interval(
            session,
            self.key.clone(),
            move || metadata.clone(),
            move |joined| {
                // The first join wins; it is stored before the answer goes out, so a restart
                // resumes the pairing.
                if stored.swap(true, Ordering::SeqCst) {
                    return;
                }
                let file = PairingFile {
                    method: "token".into(),
                    core_url: joined.core_url,
                    pairing_id: joined.pairing_id,
                    joined_at: super::unix(joined_clock()),
                    link: joined.link,
                    moved: None,
                    acknowledged_at: None,
                };
                let _state = joined_paths.lock_state();
                if state::write_json(&pairing_path, &file, 0o600).is_err() {
                    tracing::error!("the pairing could not be stored");
                    stored.store(false, Ordering::SeqCst);
                    return;
                }
                let _ = joined_tx.send(());
            },
            {
                let clock = clock.clone();
                move || clock()
            },
            self.tuning.hello_interval,
        );
        let shutdown = CancellationToken::new();
        let server = {
            let shutdown = shutdown.clone();
            tokio::spawn(async move {
                axum::serve(
                    listener,
                    router.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .with_graceful_shutdown(shutdown.cancelled_owned())
                .await
            })
        };
        // A cluster agent has no runtime directory (a pod's root file system may be read-only).
        if self.settings.k8s.is_none() {
            let file = WaitFile {
                port: addr.port(),
                wrapt_fingerprint,
            };
            state::write_json(&self.paths.wait_status(), &file, 0o644)
                .map_err(|e| super::fail(format!("the waiting state could not be written: {e}")))?;
        }
        tracing::info!(
            port = addr.port(),
            "waiting for Wrapt to connect: run `sudo wrapt-sandbox runner status` for this machine's fingerprint"
        );
        self.emit(AgentEvent::Listening(addr));
        let joined = loop {
            tokio::select! {
                changed = self.stop.changed() => {
                    if changed.is_err() || *self.stop.borrow() {
                        break false;
                    }
                }
                Some(()) = joined_rx.recv() => break true,
            }
        };
        shutdown.cancel();
        if tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .is_err()
        {
            tracing::warn!("the pairing listener did not stop in time");
        }
        state::remove(&self.paths.wait_status()).map_err(|e| super::fail(e.to_string()))?;
        if joined {
            tracing::info!(
                "Wrapt connected; waiting for an admin to confirm this machine's key fingerprint"
            );
            self.emit(AgentEvent::Joined);
            Ok(Outcome::Next)
        } else {
            Ok(Outcome::Stopped)
        }
    }
}
