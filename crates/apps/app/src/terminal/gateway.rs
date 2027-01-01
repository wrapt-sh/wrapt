//! The supervisor of the gateway's process: it starts it, says where it answers, and starts it
//! again when it ends or answers no more.
//!
//! Every start gets two free loopback ports and a new token of one service account. The account
//! is made once and recorded in `system.terminal`; it is never found by its name. The token is in
//! the child's environment only. The child's output goes to the server's log without the token and
//! without its addresses.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_console::LiveGateway;
use wrapt_core::Ctx;
use wrapt_settings::{GuardedWrite, SettingKey, SettingValue};

use super::Terminal;
use crate::Platform;
use crate::local_runner::{
    ConsoleLaunch, CoreUrl, GATEWAY_TOKEN_VAR, IdentityTokens, ManagedConsole, ManagedListener,
    SpawnSpec, Spawned, TokenIssuer, bind_managed, healthz,
};

/// The tracing target of the supervisor's lines and the gateway's output.
const TARGET: &str = "terminal";

/// The name of the service account. Nothing is found by it.
pub const ACCOUNT_NAME: &str = "terminal";

/// The first and the longest pause before the next start.
const PAUSE: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(60));

/// A gateway that ran this long starts again after the first pause.
const STEADY: Duration = Duration::from_secs(120);

/// How long a gateway may take to answer after its start.
const READY: Duration = Duration::from_secs(30);

/// A gateway that owes this many answers in a row hangs. Ending it ends everybody's terminals, so
/// one answer that a busy computer did not give in time is not enough.
const MISSED: u32 = 3;

/// How long a gateway may take to say goodbye to its terminals.
const GRACE: Duration = Duration::from_secs(12);

/// `system.terminal`: what the server remembers about its own gateway.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TerminalSetting {
    /// The gateway's service account.
    #[schemars(with = "Option<String>")]
    pub service_account_id: Option<Uuid>,
}

impl SettingValue for TerminalSetting {}

/// The setting's key; only the supervisor writes it.
pub const SETTING: SettingKey<TerminalSetting> =
    SettingKey::new("system.terminal", TerminalSetting::default);

/// Runs the gateway until `stop`; never ends before. `listener` is the way to the server's sandbox
/// listener, which must keep serving until this has ended.
pub async fn run(
    terminal: Terminal,
    platform: Arc<Platform>,
    listener: Arc<ManagedListener>,
    stop: CancellationToken,
) {
    let supervisor = Supervisor {
        tokens: IdentityTokens {
            identity: platform.identity.clone(),
            clock: platform.clock.clone(),
            actor: TARGET,
        },
        terminal,
        platform,
        listener,
    };
    let mut pause = PAUSE.0;
    let mut last = String::new();
    while !stop.is_cancelled() {
        let started = Instant::now();
        let Err(reason) = supervisor.once(&stop).await else {
            break;
        };
        if started.elapsed() >= STEADY {
            pause = PAUSE.0;
            last.clear();
        }
        // A cause that stays is named once, not once a minute.
        if reason == last {
            tracing::debug!(target: TARGET, reason, "the terminal gateway still does not run");
        } else {
            tracing::warn!(
                target: TARGET,
                reason,
                "the terminal gateway does not run; it is started again"
            );
            last = reason;
        }
        tokio::select! {
            () = stop.cancelled() => break,
            () = tokio::time::sleep(pause) => {}
        }
        pause = (pause * 2).min(PAUSE.1);
    }
}

struct Supervisor {
    terminal: Terminal,
    platform: Arc<Platform>,
    listener: Arc<ManagedListener>,
    tokens: IdentityTokens,
}

impl Supervisor {
    /// One life of the gateway. `Ok` when it was asked to stop, otherwise why it does not run.
    async fn once(&self, stop: &CancellationToken) -> Result<(), String> {
        let core_url = self.listener.url().await?;
        let (browser, tunnel) = free_addresses().await?;
        let plan = ManagedConsole {
            dir: self.terminal.dir.clone(),
            console_listen: browser,
            tunnel_listen: tunnel,
            app_origin: self.terminal.app_origin.clone(),
            locator: self.terminal.start.locator.clone(),
            parent_env: ["HOME", "LANG"]
                .into_iter()
                .filter_map(|name| Some((name.to_owned(), std::env::var(name).ok()?)))
                .collect(),
            ready_timeout: READY,
        };
        let launch = plan.prepare(&core_url).await?.gateway;
        let authority = wrapt_tunnel_api::TunnelCa::load_dir(self.terminal.ca_dir())
            .map_err(|error| format!("the authority of the terminals cannot be used: {error}"))?;
        let account = self.account().await?;
        let token = self.tokens.issue(account).await?;
        self.terminal.gateway.set_account(Some(account));

        let mut args = launch.args;
        args.push("--with-parent".to_owned());
        let mut env = launch.env;
        env.push((GATEWAY_TOKEN_VAR.to_owned(), token.clone()));
        let spawned = self
            .terminal
            .start
            .spawner
            .spawn(&SpawnSpec {
                program: launch.program,
                args,
                env,
                hold_stdin: true,
            })
            .await
            .map_err(|error| format!("it cannot be started: {error}"));
        let result = match spawned {
            Ok(spawned) => {
                let live = LiveGateway {
                    browser,
                    tunnel,
                    since: self.platform.clock.now(),
                    authority_since: authority.since().into(),
                };
                self.watch(spawned, &plan, live, token, stop).await
            }
            Err(error) => Err(error),
        };
        self.terminal.gateway.set_account(None);
        if let Err(error) = self.tokens.revoke(account).await {
            tracing::warn!(target: TARGET, error, "the gateway's token could not be revoked");
        }
        result
    }

    /// Waits until the started gateway answers, says so, and waits for its end, for its silence or
    /// for `stop`.
    async fn watch(
        &self,
        spawned: Spawned,
        plan: &ManagedConsole,
        live: LiveGateway,
        token: String,
        stop: &CancellationToken,
    ) -> Result<(), String> {
        let Spawned { mut child, lines } = spawned;
        let secrets = [token, live.browser.to_string(), live.tunnel.to_string()];
        let log = log(lines, secrets);
        let result = tokio::select! {
            () = stop.cancelled() => Ok(()),
            end = child.wait() => Err(format!("it ended at its start: {end}")),
            ready = plan.ready() => if ready {
                self.terminal.gateway.set_live(Some(live));
                tracing::info!(target: TARGET, "threads have a terminal");
                tokio::select! {
                    () = stop.cancelled() => Ok(()),
                    end = child.wait() => Err(format!("it ended: {end}")),
                    () = hangs(live.browser, self.terminal.start.ask_every) => {
                        Err("it did not answer any more".to_owned())
                    }
                }
            } else {
                Err("it did not answer".to_owned())
            },
        };
        self.terminal.gateway.set_live(None);
        // An end that was seen is an end; every other child is asked to go and, if need be, made to.
        child.terminate();
        if tokio::time::timeout(GRACE, child.wait()).await.is_err() {
            child.kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        }
        drop(child);
        let _ = tokio::time::timeout(Duration::from_secs(1), log).await;
        result
    }

    /// The gateway's service account: the recorded one while it exists, otherwise a new one.
    async fn account(&self) -> Result<Uuid, String> {
        let accounts = self.platform.identity.service_accounts();
        let cx = Ctx::system(TARGET, self.platform.clock.clone());
        let live = accounts.list(&cx).await.map_err(|e| e.to_string())?;
        let recorded = self.platform.settings.get(&SETTING).service_account_id;
        if let Some(id) = recorded
            && live.iter().any(|account| account.id == id)
        {
            return Ok(id);
        }
        // Names are unique among live accounts, and an account of somebody else is never taken.
        if live.iter().any(|account| account.name == ACCOUNT_NAME) {
            return Err(format!(
                "a service account named {ACCOUNT_NAME} exists that this server did not make; \
                 revoke it in Admin"
            ));
        }
        let created = accounts
            .create(
                &cx,
                wrapt_identity::CreateServiceAccount {
                    name: ACCOUNT_NAME.to_owned(),
                    scopes: vec!["sandbox:admin".parse().map_err(|_| "no such scope")?],
                    expires_in_days: None,
                },
            )
            .await
            .map_err(|e| e.to_string())?;
        let token = GuardedWrite::for_key(SETTING.name()).ok_or("the setting is not registered")?;
        let value = serde_json::json!({ "service_account_id": created.id });
        if let Err(error) = self
            .platform
            .settings
            .write_guarded(&cx, token, value)
            .await
        {
            // An account nobody recorded would block every later start by its name.
            let _ = accounts.revoke(&cx, created.id).await;
            return Err(error.to_string());
        }
        Ok(created.id)
    }
}

/// Ends when the gateway at `address` has missed [`MISSED`] answers in a row. It sleeps after every
/// answer instead of asking by the clock, so a computer that wakes up does not ask for all the
/// answers of its sleep at once.
async fn hangs(address: SocketAddr, ask_every: Duration) {
    let mut missed = 0;
    while missed < MISSED {
        tokio::time::sleep(ask_every).await;
        missed = if healthz(address).await {
            0
        } else {
            missed + 1
        };
    }
}

/// Two loopback addresses nobody listens on. Somebody can take one before the gateway does; the
/// gateway then ends and the next start gets others.
async fn free_addresses() -> Result<(SocketAddr, SocketAddr), String> {
    let failed = |error: std::io::Error| format!("there is no free port: {error}");
    let (one, two) = (
        bind_managed().await.map_err(failed)?,
        bind_managed().await.map_err(failed)?,
    );
    Ok((
        one.local_addr().map_err(failed)?,
        two.local_addr().map_err(failed)?,
    ))
}

/// Writes the gateway's output to the log, without `secrets`.
fn log(
    mut lines: tokio::sync::mpsc::UnboundedReceiver<String>,
    secrets: [String; 3],
) -> JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(mut line) = lines.recv().await {
            for secret in &secrets {
                line = crate::local_runner::redact(&line, secret);
            }
            tracing::info!(target: TARGET, "{line}");
        }
    })
}
