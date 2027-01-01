//! User authorization, access rechecks, tunnel fencing and preview discovery.
use crate::{
    ConsoleConfig, ConsoleError, LiveGateway, ManagedGateway, NoRoom, RecordingStore, SCHEMA,
    audit, events,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;
use wrapt_console_api::{
    ConsoleAccess, ConsoleClaims, Mode, ThreadConsole, TicketKind,
    access::{Denial, SandboxRunState, decide},
    claims::AUDIENCE,
    dto::*,
    preview::{PreviewHost, sanitize_next},
};
use wrapt_core::{
    Actor, Ctx,
    id::UserId,
    principal::{PrincipalKind, ScopeLevel},
};
use wrapt_db::{Db, Tx};
use wrapt_events::Events;
use wrapt_identity::{DirectoryLookupKey, Identity};

/// How long a machine and the gateway this server runs get to find each other after either has
/// started: well above the longest pause between two attempts of a machine (5 s).
const TIME_TO_CONNECT: jiff::SignedDuration = jiff::SignedDuration::from_secs(60);

/// Dependencies provided by the composition root.
#[derive(Clone)]
pub struct ConsoleDeps {
    /// Service-role database handle.
    pub db: Db,
    /// Identity's tickets and people directory, accessed only through its API.
    pub identity: Identity,
    /// Registered event publisher.
    pub events: Events,
    /// Threads' access provider, or `NoConsoleAccess`.
    pub access: Arc<dyn ConsoleAccess>,
    /// Recordings bucket adapter; absent without object storage.
    pub store: Option<Arc<dyn RecordingStore>>,
    /// Console configuration, with redacted secrets.
    pub config: Arc<ConsoleConfig>,
}

/// A gateway request authorized by the listener and checked again by every service method.
/// Its fields are private so an ordinary context cannot be substituted accidentally.
#[derive(Clone)]
pub struct GatewayCtx {
    pub(crate) cx: Ctx,
    account_id: Uuid,
}

/// A private preview whose last access should be refreshed.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewTouch {
    /// Canonical thread key.
    pub thread_key: String,
    /// Machine on which the port was discovered.
    pub machine_id: String,
    /// Preview destination port.
    pub port: u16,
}

/// Core console service. All public entry points authorize the caller themselves.
#[derive(Clone)]
pub struct ConsoleService {
    pub(crate) deps: ConsoleDeps,
    pub(crate) ca: Option<Arc<ssh_key::PrivateKey>>,
    managed: Option<Arc<ManagedGateway>>,
    pub(crate) timing: crate::RecordingTiming,
}

#[derive(sqlx::FromRow)]
struct PreviewRow {
    port: i32,
    process: String,
    first_seen_at: wrapt_core::Timestamp,
    last_seen_at: wrapt_core::Timestamp,
}

impl ConsoleService {
    /// Builds the service and parses an optional OpenSSH Ed25519 CA key once.
    /// # Errors
    /// Invalid or encrypted CA keys; the error never contains the key.
    pub fn new(deps: ConsoleDeps) -> Result<Self, ConsoleError> {
        let ca = deps
            .config
            .ssh
            .ca_key
            .as_ref()
            .map(|key| {
                let key = ssh_key::PrivateKey::from_openssh(key.expose()).map_err(|_| {
                    ConsoleError::config(
                        "console.ssh.ca_key must be an unencrypted OpenSSH Ed25519 private key",
                    )
                })?;
                if key.algorithm() != ssh_key::Algorithm::Ed25519 || key.is_encrypted() {
                    return Err(ConsoleError::config(
                        "console.ssh.ca_key must be an unencrypted OpenSSH Ed25519 private key",
                    ));
                }
                Ok(Arc::new(key))
            })
            .transpose()?;
        Ok(Self {
            deps,
            ca,
            managed: None,
            timing: crate::RecordingTiming::default(),
        })
    }

    /// This service, with the gateway the server runs itself (`[console] managed`).
    #[must_use]
    pub fn with_managed(mut self, managed: Option<Arc<ManagedGateway>>) -> Self {
        self.managed = managed;
        self
    }

    /// Creates a gateway context after the app's shared G2 gate resolved the account id.
    /// # Errors
    /// Forbidden unless this is a listed service account with `sandbox:admin`.
    pub fn gateway_context(&self, cx: &Ctx, account_id: Uuid) -> Result<GatewayCtx, ConsoleError> {
        let gate = GatewayCtx {
            cx: cx.clone(),
            account_id,
        };
        self.require_gateway(&gate)?;
        Ok(gate)
    }
    /// Whether `account` is a console gateway: listed in `[console] gateway_accounts`, the one of
    /// the gateway this server runs, or named by the access seam (the managed local console's
    /// account while that runner is on, LC1).
    #[must_use]
    pub fn is_gateway_account(&self, account: Uuid) -> bool {
        self.deps.config.gateway_accounts.contains(&account)
            || self.managed.as_ref().is_some_and(|m| m.is_account(account))
            || self.deps.access.accepts_gateway(account)
    }
    pub(crate) fn require_gateway(&self, gate: &GatewayCtx) -> Result<(), ConsoleError> {
        let p = gate.cx.principal();
        if p.kind == PrincipalKind::ServiceAccount
            && self.is_gateway_account(gate.account_id)
            && "sandbox".parse().is_ok_and(|module| {
                p.scopes
                    .as_ref()
                    .is_some_and(|s| s.grants_module(module, ScopeLevel::Admin))
            })
        {
            Ok(())
        } else {
            Err(ConsoleError::forbidden())
        }
    }
    fn require_user(cx: &Ctx) -> Result<(), ConsoleError> {
        if matches!(
            cx.principal().kind,
            PrincipalKind::Session | PrincipalKind::Pat
        ) && cx.principal().agent.is_none()
        {
            Ok(())
        } else {
            Err(ConsoleError::forbidden())
        }
    }
    fn has_scope(cx: &Ctx, level: ScopeLevel) -> bool {
        // `threads` is registered in wrapt_core::principal::MODULES. The normal module scope
        // check therefore applies even before Threads registers a module adapter.
        cx.principal()
            .scopes
            .as_ref()
            .is_none_or(|s| "threads".parse().is_ok_and(|m| s.grants_module(m, level)))
    }
    pub(crate) async fn user_access(
        &self,
        cx: &Ctx,
        key: &str,
        requested: Option<Mode>,
        kind: TicketKind,
    ) -> Result<(ThreadConsole, Mode, String), ConsoleError> {
        Self::require_user(cx)?;
        if !Self::has_scope(cx, ScopeLevel::Read) {
            return Err(ConsoleError::not_found());
        }
        let thread = self
            .deps
            .access
            .access(cx, key, cx.principal().user_id)
            .await?
            .ok_or_else(ConsoleError::not_found)?;
        // A thread on this computer has the console only (ADR-0117, LC1): SSH would reach the
        // computer's own sshd, and its tunnel serves terminals only, so a preview cannot work.
        if thread.local {
            match kind {
                TicketKind::Ssh => {
                    return Err(ConsoleError::new(
                        409,
                        "ssh_unavailable",
                        "SSH is not available for threads on this computer; use the Console tab.",
                    ));
                }
                TicketKind::Preview => {
                    return Err(ConsoleError::new(
                        409,
                        "preview_unavailable",
                        "Previews are not available for threads on this computer.",
                    ));
                }
                TicketKind::Console => {}
            }
        }
        let requested = if !Self::has_scope(cx, ScopeLevel::Write) {
            if kind == TicketKind::Ssh {
                return Err(ConsoleError::forbidden());
            }
            Some(Mode::ReadOnly)
        } else {
            requested
        };
        let mode = decide(
            thread.role,
            requested,
            thread.frozen,
            thread.sandbox.as_ref(),
            kind,
        )
        .map_err(|denial| match denial {
            Denial::Forbidden => ConsoleError::forbidden(),
            Denial::ThreadSuspended | Denial::NotRunning(_) => ConsoleError::new(
                409,
                "thread_not_running",
                format!(
                    "The thread is not running ({}).",
                    state_name(
                        thread
                            .sandbox
                            .as_ref()
                            .map_or(SandboxRunState::Gone, |s| s.state)
                    )
                ),
            ),
        })?;
        let handle = self.handle(cx, cx.principal().user_id).await?;
        Ok((thread, mode, handle))
    }
    async fn handle(&self, cx: &Ctx, user: UserId) -> Result<String, ConsoleError> {
        let people = self
            .deps
            .identity
            .directory_lookup(cx, &[DirectoryLookupKey::Id(user)])
            .await?;
        let person = people
            .first()
            .filter(|p| p.active)
            .ok_or_else(ConsoleError::not_found)?;
        Ok(format!("@{}", person.handle.trim_start_matches('@')))
    }
    async fn issue(
        &self,
        cx: &Ctx,
        thread: &ThreadConsole,
        mode: Mode,
        kind: TicketKind,
        handle: String,
        target: (Option<String>, Option<u16>),
    ) -> Result<String, ConsoleError> {
        let sandbox = thread
            .sandbox
            .as_ref()
            .ok_or_else(ConsoleError::not_found)?;
        let claims = ConsoleClaims {
            thr: thread.thread_key.clone(),
            sbx: sandbox.sandbox_id.clone(),
            knd: kind,
            mode,
            win: target.0,
            hdl: handle,
            port: target.1,
        };
        Ok(self
            .deps
            .identity
            .tickets()
            .issue(
                cx,
                AUDIENCE,
                cx.principal().user_id,
                serde_json::to_value(claims).map_err(ConsoleError::internal)?,
                Duration::from_secs(60),
            )
            .await?
            .ticket)
    }
    /// Issues a single-use console or SSH ticket, respecting roles and token scope ceilings.
    /// # Errors
    /// Not visible, forbidden, not running, or a missing gateway/ticket signing configuration.
    #[tracing::instrument(skip_all)]
    pub async fn ticket(
        &self,
        cx: &Ctx,
        key: &str,
        request: ConsoleTicketRequest,
    ) -> Result<ConsoleTicketResponse, ConsoleError> {
        if request.kind == TicketKind::Preview {
            return Err(ConsoleError::invalid(
                "Preview tickets use the preview-open route.",
            ));
        }
        if let Some(window) = &request.window {
            component(window)?;
        }
        let (thread, mode, handle) = self
            .user_access(cx, key, request.mode, request.kind)
            .await?;
        // A thread on this computer's managed runner is behind the local gateway (LC1).
        let gateway = if thread.local {
            self.deps.config.local_gateway_url.as_deref()
        } else if let Some(managed) = &self.managed {
            self.managed_ticket(cx, managed, &thread, request.kind)
                .await?;
            Some(managed.url())
        } else {
            self.deps.config.gateway_url.as_deref()
        }
        .ok_or_else(|| ConsoleError::config("Console gateway is unavailable."))?;
        let ticket = self
            .issue(
                cx,
                &thread,
                mode,
                request.kind,
                handle,
                (request.window, None),
            )
            .await?;
        Ok(ConsoleTicketResponse {
            url: format!(
                "{}/{}",
                gateway.trim_end_matches('/'),
                if request.kind == TicketKind::Ssh {
                    "ssh"
                } else {
                    "console"
                }
            ),
            ticket,
            expires_in: 60,
            mode,
        })
    }
    /// Whether the gateway this server runs can open `kind` of `thread` for the caller now. The
    /// answers that say no for a reason a person can act on are `409`: the page shows them and
    /// stops trying.
    async fn managed_ticket(
        &self,
        cx: &Ctx,
        managed: &ManagedGateway,
        thread: &ThreadConsole,
        kind: TicketKind,
    ) -> Result<(), ConsoleError> {
        if kind != TicketKind::Console {
            return Err(crate::ssh::unavailable());
        }
        let live = managed.live().ok_or_else(|| {
            ConsoleError::config("The terminal is starting. Try again in a moment.")
        })?;
        managed.room(cx.principal().user_id).map_err(|full| {
            ConsoleError::new(
                409,
                "too_many_terminals",
                match full {
                    NoRoom::Person(limit) => format!(
                        "You have {limit} terminals open, the most one person can have. Close one and try again."
                    ),
                    NoRoom::Server => {
                        "This Wrapt has as many terminals open as it allows. Try again later."
                            .to_owned()
                    }
                },
            )
        })?;
        if self.never_connected(cx, thread, live).await? {
            return Err(ConsoleError::new(
                409,
                "terminal_after_restart",
                "The terminal opens after the next start of this thread's machine. Suspend the thread and resume it to have it now.",
            ));
        }
        Ok(())
    }

    /// Whether the machine had the time to connect and never did since there is this authority. A
    /// machine gets its certificate when it starts, so one that started before there was an
    /// authority, or with the authority of another server, cannot connect until its next start. One
    /// that did connect is back by itself when its runner is.
    async fn never_connected(
        &self,
        cx: &Ctx,
        thread: &ThreadConsole,
        live: LiveGateway,
    ) -> Result<bool, ConsoleError> {
        let Some(sandbox) = &thread.sandbox else {
            return Ok(false);
        };
        let now = cx.now().as_jiff();
        let since = live.since.as_jiff();
        let young = |start: jiff::Timestamp| now.duration_since(start) <= TIME_TO_CONNECT;
        if young(since) || thread.running_since.is_none_or(young) {
            return Ok(false);
        }
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
        let connected: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM console.tunnel \
             WHERE sandbox_id = $1 AND machine_id = $2 AND last_seen_at >= $3)",
        )
        .bind(&sandbox.sandbox_id)
        .bind(&sandbox.machine_id)
        .bind(live.authority_since)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(!connected)
    }

    /// Lists a visible thread's current-machine previews regardless of freeze or sandbox state.
    /// # Errors
    /// Non-user caller, missing read scope, invisible thread, or an access/database failure.
    pub async fn preview_list(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<ConsolePreviewList, ConsoleError> {
        Self::require_user(cx)?;
        if !Self::has_scope(cx, ScopeLevel::Read) {
            return Err(ConsoleError::not_found());
        }
        let thread = self
            .deps
            .access
            .access(cx, key, cx.principal().user_id)
            .await?
            .ok_or_else(ConsoleError::not_found)?;
        let Some(sandbox) = thread.sandbox.as_ref() else {
            return Ok(ConsolePreviewList { items: vec![] });
        };
        // A thread on this computer has no previews (LC1): its tunnel serves terminals only.
        if thread.local || self.deps.config.preview_domain.is_none() {
            return Ok(ConsolePreviewList { items: vec![] });
        }
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
        let rows: Vec<PreviewRow> = sqlx::query_as(
            "SELECT port, process, first_seen_at, last_seen_at FROM console.preview \
             WHERE thread_id=$1 AND sandbox_id=$2 AND machine_id=$3 ORDER BY port ASC",
        )
        .bind(thread.thread_id)
        .bind(&sandbox.sandbox_id)
        .bind(&sandbox.machine_id)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let port = u16::try_from(row.port).map_err(ConsoleError::internal)?;
            items.push(ConsolePreview {
                port,
                process: (!row.process.is_empty()).then_some(row.process),
                url: format!("{}/", self.preview_url(&thread.thread_key, port)?),
                first_seen_at: row.first_seen_at.as_jiff(),
                last_seen_at: row.last_seen_at.as_jiff(),
            });
        }
        Ok(ConsolePreviewList { items })
    }

    /// Issues a session-only preview sign-in redirect for a visible, ready thread.
    /// # Errors
    /// A non-session caller, invisible/unavailable thread, invalid port or absent preview domain.
    pub async fn preview_open(
        &self,
        cx: &Ctx,
        key: &str,
        port: u16,
        next: &str,
    ) -> Result<String, ConsoleError> {
        if cx.principal().kind != PrincipalKind::Session {
            return Err(ConsoleError::forbidden());
        }
        if port <= 1024 {
            return Err(ConsoleError::invalid("Preview ports must be above 1024."));
        }
        let (thread, mode, handle) = self
            .user_access(cx, key, Some(Mode::ReadOnly), TicketKind::Preview)
            .await?;
        let base = self.preview_url(&thread.thread_key, port)?;
        let ticket = self
            .issue(
                cx,
                &thread,
                mode,
                TicketKind::Preview,
                handle,
                (None, Some(port)),
            )
            .await?;
        Ok(format!(
            "{base}/__wrapt/auth?ticket={}&next={}",
            percent(&ticket),
            percent(&sanitize_next(next))
        ))
    }
    fn preview_url(&self, thread_key: &str, port: u16) -> Result<String, ConsoleError> {
        let domain = self
            .deps
            .config
            .preview_domain
            .as_ref()
            .ok_or_else(|| ConsoleError::config("Private previews are unavailable."))?;
        Ok(format!(
            "{}://{}",
            self.deps.config.preview_scheme,
            PreviewHost {
                port,
                thread_key: thread_key.into()
            }
            .format(domain)
        ))
    }
    /// Rechecks each live connection; interactive consoles may downgrade to read-only.
    /// # Errors
    /// An unauthorized gateway or an access/directory provider failure (fail closed).
    pub async fn check_access(
        &self,
        gate: &GatewayCtx,
        request: AccessCheckRequest,
    ) -> Result<AccessCheckResponse, ConsoleError> {
        self.require_gateway(gate)?;
        let mut results = Vec::with_capacity(request.checks.len());
        for check in request.checks {
            let thread = self
                .deps
                .access
                .access(&gate.cx, &check.thread_key, check.user_id)
                .await?;
            let mut result = AccessCheckResult {
                id: check.id,
                allowed: false,
                mode: None,
                role: None,
                handle: None,
                sandbox: None,
                frozen: false,
                denial: None,
            };
            if let Some(thread) = thread {
                let requested = match check.need {
                    Need::View | Need::ReadOnly => Some(Mode::ReadOnly),
                    Need::Interactive => None,
                };
                let decision = decide(
                    thread.role,
                    requested,
                    thread.frozen,
                    thread.sandbox.as_ref(),
                    if check.need == Need::View {
                        TicketKind::Preview
                    } else {
                        TicketKind::Console
                    },
                );
                result.role = Some(thread.role);
                result.frozen = thread.frozen;
                result.sandbox = thread.sandbox;
                // Background directory lookup uses a system context: the gateway's sandbox-only
                // scope must not be mistaken for permission to browse user data.
                result.handle = Some(
                    self.handle(
                        &Ctx::system("console.access", gate.cx.clock().clone()),
                        check.user_id,
                    )
                    .await?,
                );
                match decision {
                    Ok(mode) => {
                        result.allowed = true;
                        result.mode = Some(mode);
                    }
                    Err(denial) => result.denial = Some(denial),
                }
            }
            results.push(result);
        }
        Ok(AccessCheckResponse { results })
    }
    /// Validates the current machine before registering or refreshing a tunnel incarnation.
    /// # Errors
    /// Unauthorized gateway, unknown sandbox, or stale thread/machine identity.
    pub async fn register_tunnel(
        &self,
        gate: &GatewayCtx,
        request: TunnelRegisterRequest,
    ) -> Result<TunnelRegisterResponse, ConsoleError> {
        self.require_gateway(gate)?;
        let state = self
            .deps
            .access
            .sandbox(&gate.cx, &request.sandbox_id)
            .await?
            .ok_or_else(ConsoleError::not_found)?;
        if state.sandbox_id != request.sandbox_id
            || state.thread_key != request.thread_key
            || state.machine_id.as_deref() != Some(&request.machine_id)
        {
            return Err(ConsoleError::new(
                409,
                "stale_machine",
                "The sandbox machine is no longer current.",
            ));
        }
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, &gate.cx).await?;
        // A historical incarnation's identity is immutable even if a provider reuses an id.
        let id: Option<Uuid> = sqlx::query_scalar("INSERT INTO console.tunnel (sandbox_id, machine_id, thread_id, thread_key, registered_at, last_seen_at) VALUES ($1,$2,$3,$4,$5,$5) ON CONFLICT (sandbox_id, machine_id) DO UPDATE SET last_seen_at = EXCLUDED.last_seen_at WHERE console.tunnel.thread_id = EXCLUDED.thread_id AND console.tunnel.thread_key = EXCLUDED.thread_key RETURNING thread_id").bind(&request.sandbox_id).bind(&request.machine_id).bind(state.thread_id).bind(&state.thread_key).bind(gate.cx.now()).fetch_optional(&mut *tx).await?;
        if id.is_none() {
            return Err(ConsoleError::new(
                409,
                "stale_machine",
                "The machine is bound to another thread.",
            ));
        }
        tx.commit().await?;
        Ok(TunnelRegisterResponse {
            thread_id: state.thread_id,
            current: true,
        })
    }
    pub(crate) async fn recent_machine(
        &self,
        tx: &mut Tx,
        gate: &GatewayCtx,
        sandbox: &str,
        machine: &str,
        thread: &str,
    ) -> Result<Uuid, ConsoleError> {
        let cutoff = gate
            .cx
            .now()
            .as_jiff()
            .checked_sub(jiff::SignedDuration::from_hours(24))
            .map_err(ConsoleError::internal)?;
        let id = sqlx::query_scalar("SELECT thread_id FROM console.tunnel WHERE sandbox_id=$1 AND machine_id=$2 AND thread_key=$3 AND last_seen_at >= $4").bind(sandbox).bind(machine).bind(thread).bind(wrapt_core::Timestamp::from_jiff(cutoff)).fetch_optional(&mut **tx).await?;
        id.ok_or_else(|| {
            ConsoleError::new(
                409,
                "unknown_machine",
                "The machine has not been validated within 24 hours.",
            )
        })
    }
    /// Records connection metadata attributed to its authenticated user, including close after revocation.
    /// # Errors
    /// Unauthorized gateway, invalid transition, or an audit failure.
    pub async fn session_event(
        &self,
        gate: &GatewayCtx,
        event: SessionEvent,
    ) -> Result<(), ConsoleError> {
        self.require_gateway(gate)?;
        let action = match (event.kind, event.event) {
            (SessionKind::Console, SessionEventType::Opened) => "console.session.opened",
            (SessionKind::Console, SessionEventType::Closed) => "console.session.closed",
            (SessionKind::Console, SessionEventType::ModeChanged) => "console.session.mode_changed",
            (SessionKind::Ssh, SessionEventType::Opened) => "console.ssh.opened",
            (SessionKind::Ssh, SessionEventType::Closed) => "console.ssh.closed",
            _ => return Err(ConsoleError::invalid("SSH has no mode-change transition.")),
        };
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, &gate.cx).await?;
        // No window or terminal text enters audit details: window names are user content.
        audit::record(&mut tx, &gate.cx, Some(Actor::User { user_id: event.user_id }), action, json!({"thread_key": event.thread_key, "mode": event.mode, "started_at": event.started_at, "ended_at": event.ended_at, "bytes_in": event.bytes_in, "bytes_out": event.bytes_out}), false).await?;
        tx.commit().await?;
        Ok(())
    }
    /// Upserts ports and emits one discovery event per new port on each machine.
    /// # Errors
    /// Unauthorized gateway, unknown machine, invalid ports, or an unavailable ACL provider.
    pub async fn report_ports(
        &self,
        gate: &GatewayCtx,
        report: PortsReport,
    ) -> Result<(), ConsoleError> {
        self.require_gateway(gate)?;
        // Without a preview domain there is nothing to open: the report is taken, nothing is kept.
        if self.deps.config.preview_domain.is_none() {
            return Ok(());
        }
        let state = self
            .deps
            .access
            .sandbox(&gate.cx, &report.sandbox_id)
            .await?
            .ok_or_else(ConsoleError::not_found)?;
        if state.thread_key != report.thread_key {
            return Err(ConsoleError::new(
                409,
                "unknown_machine",
                "The sandbox belongs to another thread.",
            ));
        }
        if report.ports.iter().any(|p| {
            p.port <= 1024 || p.process.len() > 255 || p.process.chars().any(char::is_control)
        }) {
            return Err(ConsoleError::invalid(
                "Invalid preview port or process name.",
            ));
        }
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, &gate.cx).await?;
        let thread_id = self
            .recent_machine(
                &mut tx,
                gate,
                &report.sandbox_id,
                &report.machine_id,
                &report.thread_key,
            )
            .await?;
        if thread_id != state.thread_id {
            return Err(ConsoleError::new(
                409,
                "unknown_machine",
                "The sandbox binding changed.",
            ));
        }
        for port in report.ports {
            let inserted: Option<i32> = sqlx::query_scalar("INSERT INTO console.preview (thread_id, thread_key, sandbox_id, machine_id, port, process, first_seen_at, last_seen_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$7) ON CONFLICT (thread_id, machine_id, port) DO NOTHING RETURNING port").bind(thread_id).bind(&state.thread_key).bind(&report.sandbox_id).bind(&report.machine_id).bind(i32::from(port.port)).bind(&port.process).bind(gate.cx.now()).fetch_optional(&mut *tx).await?;
            if inserted.is_some() {
                events::opened(
                    &self.deps.events,
                    &mut tx,
                    &state,
                    port.port,
                    self.preview_url(&state.thread_key, port.port)?,
                )
                .await?;
            } else {
                sqlx::query("UPDATE console.preview SET process=$4, last_seen_at=$5 WHERE thread_id=$1 AND machine_id=$2 AND port=$3").bind(thread_id).bind(&report.machine_id).bind(i32::from(port.port)).bind(&port.process).bind(gate.cx.now()).execute(&mut *tx).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }
    /// Refreshes access timestamps of known previews in one transaction.
    /// # Errors
    /// Unauthorized gateway or a database failure.
    pub async fn touch_previews(
        &self,
        gate: &GatewayCtx,
        previews: Vec<PreviewTouch>,
    ) -> Result<(), ConsoleError> {
        self.require_gateway(gate)?;
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, &gate.cx).await?;
        for p in previews {
            sqlx::query("UPDATE console.preview SET last_access_at=$4 WHERE thread_key=$1 AND machine_id=$2 AND port=$3").bind(p.thread_key).bind(p.machine_id).bind(i32::from(p.port)).bind(gate.cx.now()).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
pub(crate) fn component(s: &str) -> Result<(), ConsoleError> {
    if s.is_empty()
        || s.len() > 200
        || matches!(s, "." | "..")
        || s.chars().any(|c| c.is_control() || "/\\".contains(c))
    {
        Err(ConsoleError::invalid(
            "Invalid recording window or pane name.",
        ))
    } else {
        Ok(())
    }
}
fn state_name(s: SandboxRunState) -> &'static str {
    match s {
        SandboxRunState::Starting => "starting",
        SandboxRunState::Ready => "ready",
        SandboxRunState::Suspending => "suspending",
        SandboxRunState::Suspended => "suspended",
        SandboxRunState::Gone => "gone",
    }
}
fn percent(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
