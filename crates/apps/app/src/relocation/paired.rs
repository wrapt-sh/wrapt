//! A paired machine as Wrapt's home (OV4g2 plan D5, D6): the driver of `paired` server rows and
//! the `Via::Link` transport.
//!
//! * **The driver** runs as a task of every process that runs the runner link hub
//!   ([`driver_task`]); a tick ([`Platform::paired_driver_tick`]) takes an installing row only
//!   when this process holds a live agent channel for the row's pairing. A row with a removal in
//!   flight is followed in every process (OV4g3): threads answers `MachineUnreachable` for a
//!   confirmed pairing held elsewhere, and clears the reservation locally for an ended one. A
//!   third pass hands the released rows to threads, which clears the reservation of a row whose
//!   pairing ended after the release. `requested` sends the signed
//!   install grant once (a retry needs a new request by an administrator); `installing` mirrors
//!   the machine's step; `waiting_tls` and `answering` are OV4g's steps, the last one over the
//!   link.
//! * **`Via::Link`** ([`LinkTransports`]) sends each move request over the pairing's agent
//!   channel and never over HTTPS: the new Wrapt answers on the machine's loopback.

use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_relocation::client::{
    ClientError, Transport, TransportFactory, WireRequest, WireResponse,
};
use wrapt_relocation::servers::store::{Change, ServerRow, Servers};
use wrapt_relocation_api::{Mode, ServerState, Via, protocol};
use wrapt_threads_api::{
    HomeAgentRequest, HomeInstallInput, HomeInstallOutcome, HomeRemoveOutcome, LeftHome,
    ThreadsError, ThreadsService,
};

use super::servers::{ServerError, paired_reason_words};
use crate::Platform;

/// How often the driver looks at its rows (a liveness setting, never tested as a timing).
const TICK: Duration = Duration::from_secs(5);

const NOT_SET_UP: &str = "Not set up on this server: the operator still has to say which Wrapt images a paired machine installs.";
const CODE_GONE: &str = "The setup code is gone. Start over and create another.";
const MACHINE_GONE: &str = "This machine is not paired with Wrapt any more.";
const INSTALL_LOST: &str = "The machine lost track of the install. Start over.";

/// The request headers a move forward carries; every other header is dropped (the agent applies
/// the same list).
fn forwarded_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    const EXTRA: [&str; 2] = ["content-type", "content-length"];
    let allowed = [
        protocol::HEADER_RECEIVE,
        protocol::HEADER_SEQ,
        protocol::HEADER_MAC,
        protocol::HEADER_NONCE,
        protocol::HEADER_ANSWER_MAC,
    ];
    headers
        .iter()
        .filter(|(name, _)| {
            EXTRA.iter().any(|a| name.eq_ignore_ascii_case(a))
                || allowed.iter().any(|a| name.eq_ignore_ascii_case(a))
        })
        .cloned()
        .collect()
}

// ====================================================================== the transport

/// What the `Via::Link` transport needs from the platform, bound once the platform exists.
#[derive(Default)]
pub struct LinkBinding {
    cell: Mutex<Option<LinkAccess>>,
}

#[derive(Clone)]
struct LinkAccess {
    servers: Servers,
    threads: Arc<dyn ThreadsService>,
    clock: Arc<dyn Clock>,
}

impl LinkBinding {
    /// Binds the platform's pieces (a second bind replaces the first).
    pub fn bind(&self, platform: &Platform) {
        let access = LinkAccess {
            servers: Servers::new(
                platform.db.clone(),
                platform.clock.clone(),
                Err("the link transport never opens a sealed code".to_owned()),
            ),
            threads: platform.threads_service(),
            clock: platform.clock.clone(),
        };
        *self
            .cell
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(access);
    }

    fn access(&self) -> Option<LinkAccess> {
        self.cell
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// A [`TransportFactory`] that sends `Via::Link` over a pairing's agent channel and everything
/// else over `inner`.
pub struct LinkTransports {
    inner: Arc<dyn TransportFactory>,
    binding: Arc<LinkBinding>,
}

impl LinkTransports {
    /// `inner` for every way but the link.
    #[must_use]
    pub fn new(inner: Arc<dyn TransportFactory>, binding: Arc<LinkBinding>) -> Self {
        Self { inner, binding }
    }
}

impl TransportFactory for LinkTransports {
    fn transport(&self, address: &str) -> Result<Arc<dyn Transport>, ClientError> {
        self.inner.transport(address)
    }

    fn transport_via(&self, address: &str, via: Via) -> Result<Arc<dyn Transport>, ClientError> {
        if via == Via::Link {
            return Ok(Arc::new(LinkTransport {
                binding: self.binding.clone(),
                address: address.trim_end_matches('/').to_owned(),
            }));
        }
        self.inner.transport_via(address, via)
    }
}

struct LinkTransport {
    binding: Arc<LinkBinding>,
    address: String,
}

fn unreachable_link() -> ClientError {
    ClientError::Transport("the machine's link is not available".into())
}

#[async_trait]
impl Transport for LinkTransport {
    async fn send(&self, request: WireRequest) -> Result<WireResponse, ClientError> {
        let access = self.binding.access().ok_or_else(unreachable_link)?;
        let row = access
            .servers
            .paired_by_address(&self.address)
            .await
            .map_err(|_| unreachable_link())?
            .ok_or_else(unreachable_link)?;
        let pairing = row.pairing.ok_or_else(unreachable_link)?;
        let rest = request
            .path
            .strip_prefix(protocol::BASE_PATH)
            .filter(|rest| rest.starts_with('/'))
            .ok_or_else(|| ClientError::Transport("not a move route".into()))?;
        let cx = Ctx::system("relocation.paired", access.clock.clone());
        let answer = access
            .threads
            .home_agent_request(
                &cx,
                pairing,
                HomeAgentRequest {
                    method: request.method,
                    path: format!("/agent/v1/move{rest}"),
                    headers: forwarded_headers(&request.headers),
                    body: request.body.to_vec(),
                },
            )
            .await
            .map_err(|_| unreachable_link())?;
        // The agent answers 502 and 504 itself when the new Wrapt cannot be reached.
        if matches!(answer.status, 502 | 504) {
            return Err(unreachable_link());
        }
        Ok(WireResponse {
            status: answer.status,
            headers: answer.headers,
            body: Bytes::from(answer.body),
        })
    }
}

// ====================================================================== the driver

impl Platform {
    /// One tick of the driver of paired server rows: every row this process can drive takes one
    /// step. Returns how many rows changed.
    ///
    /// # Errors
    /// [`ServerError::Internal`] when the rows cannot be read.
    pub async fn paired_driver_tick(&self) -> Result<usize, ServerError> {
        if self.mode.mode() != Mode::Normal {
            return Ok(0);
        }
        let servers = self.move_servers();
        let threads = self.threads_service();
        let mut changed = 0;
        for row in servers.paired_unsettled().await? {
            let Some(pairing) = row.pairing else { continue };
            // The job expires a row whose code is over; a row whose channel is in another
            // process is that process's.
            if self.clock.now().as_microsecond() >= row.code_expires_at.as_microsecond()
                || !threads.home_channel_here(pairing)
            {
                continue;
            }
            match self.paired_step(&servers, &threads, &row, pairing).await {
                Ok(true) => changed += 1,
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(server = %row.id, ?error, "a paired server could not be driven");
                }
            }
        }
        for row in servers.paired_destroy_asked().await? {
            // In every process: threads signs nothing for a confirmed pairing without the
            // channel here (`MachineUnreachable`) and clears an ended one locally.
            match self
                .paired_destroy_asked_step(&servers, &threads, &row)
                .await
            {
                Ok(true) => changed += 1,
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(server = %row.id, ?error, "a deferred removal could not be sent");
                }
            }
        }
        for row in servers.paired_removing().await? {
            let (Some(pairing), Some(removal)) = (row.pairing, row.remove_grant) else {
                continue;
            };
            // Without the channel here, threads still answers: `MachineUnreachable` for a
            // confirmed pairing (another process's), a local clear for an ended one.
            match self
                .paired_removal_step(&servers, &threads, &row, pairing, removal)
                .await
            {
                Ok(true) => changed += 1,
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(server = %row.id, ?error, "a paired removal could not be followed");
                }
            }
        }
        changed += self.paired_clear_ended(&servers, &threads).await?;
        changed += self.paired_release_confirmed(&servers, &threads).await?;
        Ok(changed)
    }

    /// A `destroying` row whose "Start over" was deferred (the link was in another process): the
    /// removal goes out now. `Removed` releases the row, `Pending` keeps it `destroying` with the
    /// grant (the removing pass follows it), a refusal ends it `failed`.
    async fn paired_destroy_asked_step(
        &self,
        servers: &Servers,
        threads: &Arc<dyn ThreadsService>,
        row: &ServerRow,
    ) -> Result<bool, ServerError> {
        let (Some(grant), Some(pairing)) = (row.grant, row.pairing) else {
            // Nothing reached a machine.
            return self.paired_destroyed_release(servers, row).await;
        };
        let cx = Ctx::system("relocation.paired", self.clock.clone());
        match threads.home_remove(&cx, pairing, row.id, grant).await {
            Ok(HomeRemoveOutcome::Removed) => self.paired_destroyed_release(servers, row).await,
            Ok(HomeRemoveOutcome::Pending { grant }) => {
                servers
                    .note(
                        row.id,
                        &Change {
                            remove_grant: Some(grant),
                            ..Change::default()
                        },
                    )
                    .await?;
                Ok(true)
            }
            Ok(HomeRemoveOutcome::Refused { code }) => {
                let words = refusal_words(&code);
                Ok(servers
                    .set_state(
                        row.id,
                        &[ServerState::Destroying],
                        ServerState::Failed,
                        &Change {
                            error: Some(&words),
                            ..Change::default()
                        },
                    )
                    .await?)
            }
            Err(_) => Ok(false),
        }
    }

    /// `destroying` to `released`, audited once (only when this call moved it).
    async fn paired_destroyed_release(
        &self,
        servers: &Servers,
        row: &ServerRow,
    ) -> Result<bool, ServerError> {
        let moved = servers
            .set_state(
                row.id,
                &[ServerState::Destroying],
                ServerState::Released,
                &Change {
                    clear_remove_grant: true,
                    error: Some(""),
                    ..Change::default()
                },
            )
            .await?;
        if moved {
            self.move_audit(
                "move.server_released",
                json!({"server": row.id.to_string(), "provider": row.provider.as_str(), "name": row.name}),
            )
            .await;
        }
        Ok(moved)
    }

    /// A released row whose machine is still reserved for it and still paired: the removal that
    /// was not sent when the row was released (the machine was away) goes out once this process
    /// holds the channel. One `home_reservations` read per tick, and none without a released row.
    async fn paired_release_confirmed(
        &self,
        servers: &Servers,
        threads: &Arc<dyn ThreadsService>,
    ) -> Result<usize, ServerError> {
        let rows: Vec<ServerRow> = servers
            .paired_released()
            .await?
            .into_iter()
            .filter(|row| {
                row.grant.is_some()
                    && row.remove_grant.is_none()
                    && row.error.as_deref().is_none_or(str::is_empty)
                    && row.pairing.is_some_and(|p| threads.home_channel_here(p))
            })
            .collect();
        if rows.is_empty() {
            return Ok(0);
        }
        let cx = Ctx::system("relocation.paired", self.clock.clone());
        let Ok(reservations) = threads.home_reservations(&cx).await else {
            return Ok(0);
        };
        let mut changed = 0;
        for row in rows {
            let (Some(pairing), Some(grant)) = (row.pairing, row.grant) else {
                continue;
            };
            if !reservations
                .iter()
                .any(|r| r.pairing == pairing && r.server == row.id && r.state == "confirmed")
            {
                continue;
            }
            match threads.home_remove(&cx, pairing, row.id, grant).await {
                Ok(HomeRemoveOutcome::Removed) => changed += 1,
                Ok(HomeRemoveOutcome::Pending { grant }) => {
                    servers
                        .note(
                            row.id,
                            &Change {
                                remove_grant: Some(grant),
                                ..Change::default()
                            },
                        )
                        .await?;
                    changed += 1;
                }
                Ok(HomeRemoveOutcome::Refused { code }) => {
                    // Recorded so the pass never sends again.
                    let words = refusal_words(&code);
                    servers
                        .note(
                            row.id,
                            &Change {
                                error: Some(&words),
                                ..Change::default()
                            },
                        )
                        .await?;
                    changed += 1;
                }
                Err(_) => {}
            }
        }
        Ok(changed)
    }

    /// The released rows of this instance: a reservation a released row left (its machine was
    /// away when the row was released) is cleared once its pairing has ended. Needs no channel.
    async fn paired_clear_ended(
        &self,
        servers: &Servers,
        threads: &Arc<dyn ThreadsService>,
    ) -> Result<usize, ServerError> {
        let homes: Vec<LeftHome> = servers
            .paired_released()
            .await?
            .iter()
            .filter_map(|row| {
                row.pairing.map(|pairing| LeftHome {
                    pairing,
                    server: row.id,
                })
            })
            .collect();
        if homes.is_empty() {
            return Ok(0);
        }
        let cx = Ctx::system("relocation.paired", self.clock.clone());
        match threads.home_clear_ended(&cx, &homes).await {
            Ok(cleared) => Ok(cleared as usize),
            Err(error) => {
                tracing::warn!(%error, "the reservations of released servers could not be cleared");
                Ok(0)
            }
        }
    }

    async fn paired_step(
        &self,
        servers: &Servers,
        threads: &Arc<dyn ThreadsService>,
        row: &ServerRow,
        pairing: Uuid,
    ) -> Result<bool, ServerError> {
        match row.state {
            ServerState::Requested => self.paired_install(servers, threads, row, pairing).await,
            ServerState::Installing => self.paired_poll(servers, threads, row, pairing).await,
            ServerState::WaitingTls => self.step_tls(servers, row).await,
            ServerState::Answering => self.step_answering(servers, row).await,
            _ => Ok(false),
        }
    }

    /// `requested`: the driver chooses the grant's id, records it on the row (the row moves to
    /// `installing`) and only then sends the grant. One grant belongs to one request: a send that
    /// is lost is repeated by `installing` with the same id.
    async fn paired_install(
        &self,
        servers: &Servers,
        threads: &Arc<dyn ThreadsService>,
        row: &ServerRow,
        pairing: Uuid,
    ) -> Result<bool, ServerError> {
        let grant = grant_id_at(self.clock.now());
        let input = match self
            .install_input(servers, threads, row, pairing, grant)
            .await?
        {
            Ok(input) => input,
            Err(Some(words)) => {
                return Ok(self
                    .fail_server(servers, row.id, &[ServerState::Requested], words)
                    .await);
            }
            Err(None) => return Ok(false),
        };
        let claimed = servers
            .set_state(
                row.id,
                &[ServerState::Requested],
                ServerState::Installing,
                &Change {
                    grant_id: Some(grant),
                    install_step: Some("queued"),
                    error: Some(""),
                    ..Change::default()
                },
            )
            .await?;
        if !claimed {
            return Ok(false);
        }
        self.paired_send(servers, threads, row, pairing, input)
            .await
    }

    /// The install request of `row` for `grant`: `Err(Some(words))` ends the row, `Err(None)`
    /// waits for the next tick.
    async fn install_input(
        &self,
        servers: &Servers,
        threads: &Arc<dyn ThreadsService>,
        row: &ServerRow,
        pairing: Uuid,
        grant: Uuid,
    ) -> Result<Result<HomeInstallInput, Option<&'static str>>, ServerError> {
        let cx = Ctx::system("relocation.paired", self.clock.clone());
        let Some((server_image, web_image)) = self.relocation.servers.home_images() else {
            return Ok(Err(Some(NOT_SET_UP)));
        };
        let Some(code) = servers.open_token(row.id).await? else {
            return Ok(Err(Some(CODE_GONE)));
        };
        // The pairing's key is pinned, so its fingerprint is the one the administrator checked
        // when the row was created.
        let Ok(machines) = threads.home_machines(&cx).await else {
            return Ok(Err(None));
        };
        let Some(machine) = machines.iter().find(|m| m.pairing == pairing) else {
            return Ok(Err(Some(MACHINE_GONE)));
        };
        Ok(Ok(HomeInstallInput {
            pairing,
            fingerprint_seen: machine.fingerprint.clone(),
            server: row.id,
            grant,
            server_image: server_image.reference(),
            web_image: web_image.reference(),
            tag: server_image.local_tag(),
            domain: host_of(&row.address),
            files_domain: Some(host_of(&row.files_address)),
            home_network: row.address_kind == wrapt_relocation_api::AddressKind::HomeNetwork,
            setup_token_sha256: super::servers::published_hash_hex(&code),
        }))
    }

    /// Sends the grant (again): an unreachable machine leaves the row as it is, because it may
    /// hold the install already.
    async fn paired_send(
        &self,
        servers: &Servers,
        threads: &Arc<dyn ThreadsService>,
        row: &ServerRow,
        pairing: Uuid,
        input: HomeInstallInput,
    ) -> Result<bool, ServerError> {
        let cx = Ctx::system("relocation.paired", self.clock.clone());
        match threads.home_install(&cx, input).await {
            Ok(HomeInstallOutcome::Started { grant, status }) => {
                if row.install_step.as_deref() != Some(status.state.as_str()) {
                    servers
                        .note(
                            row.id,
                            &Change {
                                install_step: Some(&status.state),
                                ..Change::default()
                            },
                        )
                        .await?;
                }
                self.move_audit(
                    "move.paired_install_started",
                    json!({"server": row.id.to_string(), "grant": grant.to_string(),
                           "pairing": pairing.to_string()}),
                )
                .await;
                Ok(true)
            }
            Ok(HomeInstallOutcome::Refused { code }) => Ok(self
                .fail_server(
                    servers,
                    row.id,
                    &[ServerState::Installing],
                    paired_reason_words(&code),
                )
                .await),
            Err(ThreadsError::MachineUnreachable) => Ok(false),
            Err(error) => {
                tracing::warn!(server = %row.id, %error, "the install was not started");
                Ok(self
                    .fail_server(
                        servers,
                        row.id,
                        &[ServerState::Installing],
                        paired_reason_words(""),
                    )
                    .await)
            }
        }
    }

    /// `installing`: the machine's step is mirrored; `ready` goes on, `failed` ends the row with
    /// the machine's words and takes the stack back.
    async fn paired_poll(
        &self,
        servers: &Servers,
        threads: &Arc<dyn ThreadsService>,
        row: &ServerRow,
        pairing: Uuid,
    ) -> Result<bool, ServerError> {
        let cx = Ctx::system("relocation.paired", self.clock.clone());
        let Some(grant) = row.grant else {
            return Ok(self
                .fail_server(servers, row.id, &[ServerState::Installing], INSTALL_LOST)
                .await);
        };
        let status = match threads.home_install_status(&cx, pairing, grant).await {
            Ok(status) => status,
            Err(ThreadsError::NotFound) => {
                // The machine does not know the grant: it never arrived. The same grant is sent
                // again; the machine refuses it once it has expired.
                return match self
                    .install_input(servers, threads, row, pairing, grant)
                    .await?
                {
                    Ok(input) => {
                        self.paired_send(servers, threads, row, pairing, input)
                            .await
                    }
                    Err(Some(words)) => Ok(self
                        .fail_server(servers, row.id, &[ServerState::Installing], words)
                        .await),
                    Err(None) => Ok(false),
                };
            }
            Err(_) => return Ok(false),
        };
        match status.state.as_str() {
            "ready" => Ok(servers
                .set_state(
                    row.id,
                    &[ServerState::Installing],
                    ServerState::WaitingTls,
                    &Change {
                        install_step: Some("ready"),
                        error: Some(""),
                        ..Change::default()
                    },
                )
                .await?),
            "failed" => {
                let words = status
                    .message
                    .filter(|m| !m.trim().is_empty())
                    .unwrap_or_else(|| {
                        paired_reason_words(status.reason.as_deref().unwrap_or_default()).to_owned()
                    });
                let moved = self
                    .fail_server(servers, row.id, &[ServerState::Installing], &words)
                    .await;
                if moved
                    && let Some(removal) = self.paired_remove(threads, pairing, row.id, grant).await
                {
                    // The machine has not finished the removal: the driver asks until it has.
                    servers
                        .note(
                            row.id,
                            &Change {
                                remove_grant: Some(removal),
                                ..Change::default()
                            },
                        )
                        .await?;
                }
                Ok(moved)
            }
            step if row.install_step.as_deref() != Some(step) => {
                servers
                    .note(
                        row.id,
                        &Change {
                            install_step: Some(step),
                            ..Change::default()
                        },
                    )
                    .await?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Takes a failed install's stack back; best effort (the administrator can start over, which
    /// asks again). `Some(grant)`: the machine accepted the removal and has not finished it.
    async fn paired_remove(
        &self,
        threads: &Arc<dyn ThreadsService>,
        pairing: Uuid,
        server: Uuid,
        grant: Uuid,
    ) -> Option<Uuid> {
        let cx = Ctx::system("relocation.paired", self.clock.clone());
        match threads.home_remove(&cx, pairing, server, grant).await {
            Ok(HomeRemoveOutcome::Removed) => None,
            Ok(HomeRemoveOutcome::Pending { grant }) => Some(grant),
            Ok(HomeRemoveOutcome::Refused { code }) => {
                tracing::warn!(%pairing, %code, "the machine refused to remove a failed install");
                None
            }
            Err(error) => {
                tracing::warn!(%pairing, %error, "a failed install could not be removed");
                None
            }
        }
    }

    /// A row with a removal the machine has not confirmed: asks the machine where it stands. A
    /// confirmed removal frees the row (a `destroying` row is released); a refused one ends a
    /// `destroying` row as failed, with the reservation kept; a removal still running changes
    /// nothing.
    async fn paired_removal_step(
        &self,
        servers: &Servers,
        threads: &Arc<dyn ThreadsService>,
        row: &ServerRow,
        pairing: Uuid,
        removal: Uuid,
    ) -> Result<bool, ServerError> {
        let cx = Ctx::system("relocation.paired", self.clock.clone());
        let destroying = row.state == ServerState::Destroying;
        match threads
            .home_remove_status(&cx, pairing, row.id, removal)
            .await
        {
            Ok(HomeRemoveOutcome::Removed) => {
                if destroying {
                    let moved = servers
                        .set_state(
                            row.id,
                            &[ServerState::Destroying],
                            ServerState::Released,
                            &Change {
                                clear_remove_grant: true,
                                error: Some(""),
                                ..Change::default()
                            },
                        )
                        .await?;
                    if moved {
                        self.move_audit(
                            "move.server_released",
                            json!({"server": row.id.to_string(), "provider": row.provider.as_str(), "name": row.name}),
                        )
                        .await;
                    }
                    Ok(moved)
                } else {
                    servers
                        .note(
                            row.id,
                            &Change {
                                clear_remove_grant: true,
                                ..Change::default()
                            },
                        )
                        .await?;
                    Ok(true)
                }
            }
            Ok(HomeRemoveOutcome::Refused { code }) => {
                if destroying {
                    let words = refusal_words(&code);
                    Ok(servers
                        .set_state(
                            row.id,
                            &[ServerState::Destroying],
                            ServerState::Failed,
                            &Change {
                                clear_remove_grant: true,
                                error: Some(&words),
                                ..Change::default()
                            },
                        )
                        .await?)
                } else {
                    // A released row records the words, so the released pass never asks again;
                    // a failed row keeps its own.
                    let words = refusal_words(&code);
                    servers
                        .note(
                            row.id,
                            &Change {
                                clear_remove_grant: true,
                                error: (row.state == ServerState::Released).then_some(&words),
                                ..Change::default()
                            },
                        )
                        .await?;
                    Ok(true)
                }
            }
            Ok(HomeRemoveOutcome::Pending { .. }) | Err(_) => Ok(false),
        }
    }
}

/// What a row says when the machine would not remove Wrapt.
fn refusal_words(code: &str) -> String {
    format!("The machine would not remove Wrapt ({code}). Try again, or remove it on the machine.")
}

/// A UUIDv7 grant id made at `now`: its timestamp is the grant's issue time.
fn grant_id_at(now: wrapt_core::time::Timestamp) -> Uuid {
    let micros = now.as_microsecond();
    let seconds = u64::try_from(micros.div_euclid(1_000_000)).unwrap_or(0);
    let nanos = u32::try_from(micros.rem_euclid(1_000_000) * 1000).unwrap_or(0);
    Uuid::new_v7(uuid::Timestamp::from_unix(uuid::NoContext, seconds, nanos))
}

fn host_of(origin: &str) -> String {
    url::Url::parse(origin)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The driver as a task of every process that runs the link hub.
#[must_use]
pub fn driver_task(platform: &Platform) -> crate::supervise::Task {
    let platform = platform.clone();
    crate::supervise::Task::new(
        "relocation.paired_driver",
        move |token: CancellationToken| async move {
            loop {
                tokio::select! {
                    () = token.cancelled() => break,
                    () = tokio::time::sleep(TICK) => {}
                }
                if let Err(error) = platform.paired_driver_tick().await {
                    tracing::warn!(?error, "the paired server driver tick failed");
                }
            }
            Ok::<(), Infallible>(())
        },
    )
}
