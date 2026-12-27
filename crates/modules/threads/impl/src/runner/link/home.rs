//! Paired machines as a home for Wrapt (OV4g2).
//!
//! * [`Service::home_machines_impl`]: the confirmed paired runners and whether each can host
//!   Wrapt: Wrapt's own reasons first, otherwise the machine's live answer (asked concurrently,
//!   5 s each, nothing stored);
//! * [`Service::home_install_impl`] / [`Service::home_remove_impl`]: the signed grants, the
//!   reservation of the machine as Wrapt's home (written with the grant under the pairing row's
//!   lock) and the one cloud-firewall rule a DigitalOcean server needs; the removal of a
//!   pairing that ended (OV4g3, plan D3) is local, through `clear_ended`: no grant can reach
//!   its machine, and the rule is kept while a pairing of the profile or of another member of its server
//!   is live or reserved;
//! * [`Service::home_reservations_impl`] / [`Service::release_left_homes_impl`] (OV4g3, D1, D2):
//!   the reservations a move lists in its manifest and the new Wrapt clears after the commit;
//! * [`Service::home_clear_ended_impl`]: the local clear for a released paired row whose
//!   pairing ended;
//! * [`Service::home_agent_request_impl`]: any request over the pairing's agent channel in this
//!   process;
//! * [`guard_profiles`]: "Destroy server" and the unpair that retires a profile refuse while a
//!   pairing of the profile is reserved.

use std::time::Duration;

use bytes::Bytes;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_integrations_api::{CallCtx, ConnectionId};
use wrapt_runner_link::agent::{
    AgentClient, AgentError, AgentResponse, GRANT_MAX_LIFETIME_SECS, GrantOp, HomeCapability,
    HomeGrant, InstallState, InstallStatus, ROUTE_HOME, ROUTE_HOME_INSTALLS, ROUTE_HOME_REMOVALS,
    SignedGrant, install_status_path,
};
use wrapt_threads_api::{
    HomeAgentAnswer, HomeAgentRequest, HomeInstallInput, HomeInstallOutcome, HomeInstallStatus,
    HomeMachine, HomeRemoveOutcome, HomeReservation, LeftHome, ThreadsError,
};

use super::LinkHub;
use crate::runner::api::{subject_id, subject_ref};
use crate::runner::cloud::{digitalocean, repo as servers};
use crate::runner::pairing::{self, PairingRow};
use crate::service::{Failure, Service, invalid, unavailable};

/// The Unix second a UUIDv7 grant id was made at.
fn grant_issue_time(id: Uuid) -> Option<i64> {
    if id.get_version_num() != 7 {
        return None;
    }
    let (seconds, _) = id.get_timestamp()?.to_unix();
    i64::try_from(seconds).ok()
}

/// How long the machine has to answer the capability question.
const ASK: Duration = Duration::from_secs(5);
/// The one port a home opens in a DigitalOcean server's cloud firewall.
const HOME_PORT: u16 = 443;

/// Whether any pairing of these profiles is reserved as Wrapt's home, locking the pairing rows
/// (in id order) so a reservation that commits at the same time is seen or waits. A reserved
/// machine hosts Wrapt: it cannot be destroyed or unpaired.
///
/// # Errors
/// `RunnerServerHome`.
pub(crate) async fn guard_profiles(tx: &mut Tx, profiles: &[String]) -> Result<(), Failure> {
    if profiles.is_empty() {
        return Ok(());
    }
    let marked: Vec<bool> = sqlx::query_scalar(
        "SELECT home_reserved_at IS NOT NULL FROM threads.runner_pairing
         WHERE profile = ANY($1) ORDER BY id FOR UPDATE",
    )
    .bind(profiles)
    .fetch_all(&mut **tx)
    .await?;
    if marked.contains(&true) {
        return Err(ThreadsError::RunnerServerHome.into());
    }
    Ok(())
}

fn state_text(status: &InstallStatus) -> String {
    serde_json::to_value(status.state)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn status_of(status: &InstallStatus) -> HomeInstallStatus {
    HomeInstallStatus {
        grant: status.grant.clone(),
        state: state_text(status),
        reason: status.reason.map(|r| r.as_str().to_owned()),
        message: status.message.clone(),
    }
}

/// The stable code of a refusal answer: its `reason` member, or `refused`.
fn refusal_code(body: &[u8]) -> String {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.get("reason").and_then(Value::as_str).map(str::to_owned))
        .filter(|c| {
            !c.is_empty() && c.len() <= 64 && c.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        })
        .unwrap_or_else(|| "refused".to_owned())
}

/// The code a machine's answer to a grant refuses with: the reason of a `failed` status, or the
/// `reason` member of the problem.
fn refused_with(answer: &AgentResponse) -> String {
    match serde_json::from_slice::<InstallStatus>(&answer.body) {
        Ok(status) if status.state == InstallState::Failed => status
            .reason
            .map_or_else(|| "refused".to_owned(), |r| r.as_str().to_owned()),
        _ => refusal_code(&answer.body),
    }
}

impl Service {
    /// The pairing's live channel in this process.
    fn home_channel(&self, pairing: Uuid) -> Result<(LinkHub, AgentClient), ThreadsError> {
        let hub = self
            .deps
            .pairing
            .link_hub()
            .ok_or(ThreadsError::MachineUnreachable)?;
        let channel = hub
            .agent_channel(pairing)
            .ok_or(ThreadsError::MachineUnreachable)?;
        Ok((hub, channel))
    }

    async fn home_pairing(&self, cx: &Ctx, id: Uuid) -> Result<PairingRow, ThreadsError> {
        Self::confirmed_only(self.home_pairing_any(cx, id).await?)
    }

    /// The pairing, whatever its state. `NotFound` when there is none.
    async fn home_pairing_any(&self, cx: &Ctx, id: Uuid) -> Result<PairingRow, ThreadsError> {
        self.run(cx, move |tx| {
            Box::pin(async move { pairing::get(tx, id, false).await })
        })
        .await?
        .ok_or(ThreadsError::NotFound)
    }

    fn confirmed_only(row: PairingRow) -> Result<PairingRow, ThreadsError> {
        if row.state != "confirmed" {
            return Err(ThreadsError::RunnerUnconfirmed);
        }
        Ok(row)
    }

    /// Whether the pairing ended (`replaced` or `cancelled`): no grant can reach its machine.
    fn is_ended(&self, row: &PairingRow) -> bool {
        matches!(row.state.as_str(), "replaced" | "cancelled")
    }

    // ------------------------------------------------------------------------------ machines

    pub(crate) async fn home_machines_impl(
        &self,
        cx: &Ctx,
    ) -> Result<Vec<HomeMachine>, ThreadsError> {
        self.move_admin(cx)?;
        let mut tx = self.begin(cx).await?;
        let rows = pairing::confirmed(&mut tx)
            .await
            .map_err(ThreadsError::from)?;
        let names: Vec<String> = rows.iter().map(|r| r.profile.clone()).collect();
        let kinds: Vec<(String, String)> =
            sqlx::query_as("SELECT name, kind FROM threads.runner_profile WHERE name = ANY($1)")
                .bind(&names)
                .fetch_all(&mut *tx)
                .await
                .map_err(unavailable)?;
        let at_aws: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT m.profile FROM threads.cloud_server s
             JOIN threads.cloud_server_member m ON m.server_id = s.id
             WHERE s.provider = 'aws' AND s.state IN ('requested', 'creating', 'running', 'gone')
               AND m.profile = ANY($1)",
        )
        .bind(&names)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;

        let hub = self.deps.pairing.link_hub();
        let mut machines = Vec::new();
        let mut asks = Vec::new();
        for (n, row) in rows.iter().enumerate() {
            let profile_kind = kinds.iter().find(|(name, _)| *name == row.profile);
            let reason = if row.kind != "docker" || profile_kind.is_some_and(|(_, k)| k != "docker")
            {
                Some("kind")
            } else if at_aws.contains(&row.profile) {
                Some("cloud_aws")
            } else {
                match hub.as_ref().and_then(|h| h.link_version(row.id)) {
                    Some(v) if v < 3 => Some("update_runner"),
                    Some(_) => None,
                    None if row.link_state.as_deref() == Some("connected") => Some("other_process"),
                    None => Some("not_connected"),
                }
            };
            machines.push(HomeMachine {
                pairing: row.id,
                runner: row.profile.clone(),
                hostname: row.hostname.clone(),
                fingerprint: row.fingerprint.clone(),
                address: (row.link_direction.as_deref() == Some("wrapt_dials"))
                    .then(|| row.link_address.clone())
                    .flatten(),
                link: row.dto()?.link,
                available: false,
                os: None,
                reason: reason.map(str::to_owned),
            });
            if reason.is_none() {
                asks.push((n, hub.as_ref().and_then(|h| h.agent_channel(row.id))));
            }
        }
        // The machines that are left are asked at once, five seconds each.
        let answers =
            futures_util::future::join_all(asks.into_iter().map(|(n, channel)| async move {
                match channel {
                    Some(channel) => (n, ask(&channel).await),
                    None => (n, None),
                }
            }))
            .await;
        for (n, answer) in answers {
            let machine = &mut machines[n];
            match answer {
                Some(HomeCapability::Available { os, .. }) => {
                    machine.available = true;
                    machine.os = Some(os);
                }
                Some(HomeCapability::Unavailable { reason }) => {
                    machine.reason = Some(reason.as_str().to_owned());
                }
                None => machine.reason = Some("not_connected".to_owned()),
            }
        }
        Ok(machines)
    }

    /// Whether the machine's link is held by another process (OV4g4 plan D2).
    pub(crate) async fn home_link_elsewhere_impl(
        &self,
        cx: &Ctx,
        pairing: Uuid,
    ) -> Result<bool, ThreadsError> {
        self.move_admin(cx)?;
        let row = self.home_pairing_any(cx, pairing).await?;
        if row.state != "confirmed" || row.link_state.as_deref() != Some("connected") {
            return Ok(false);
        }
        Ok(!self
            .deps
            .pairing
            .link_hub()
            .is_some_and(|hub| hub.agent_channel(pairing).is_some()))
    }

    pub(crate) async fn home_machine_count_impl(&self, cx: &Ctx) -> Result<usize, ThreadsError> {
        self.move_admin(cx)?;
        let mut tx = self.begin(cx).await?;
        let rows = pairing::confirmed(&mut tx)
            .await
            .map_err(ThreadsError::from)?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(rows.len())
    }

    // ------------------------------------------------------------------------------- install

    pub(crate) async fn home_install_impl(
        &self,
        cx: &Ctx,
        input: HomeInstallInput,
    ) -> Result<HomeInstallOutcome, ThreadsError> {
        self.move_admin(cx)?;
        let row = self.home_pairing(cx, input.pairing).await?;
        if row.fingerprint != input.fingerprint_seen {
            return Err(ThreadsError::FingerprintMismatch);
        }
        // Nothing is written and no rule is opened for a machine this process cannot reach.
        let (hub, channel) = self.home_channel(row.id)?;

        // The cloud firewall first: the machine must be reachable on 443 when it comes up.
        let firewall = self.home_firewall(cx, &row.profile).await?;
        let added = match &firewall {
            Some((conn, tag)) => digitalocean::open_port(
                &*self.deps.cloud_servers,
                &CallCtx::System { connection: *conn },
                *conn,
                tag,
                HOME_PORT,
            )
            .await
            .map_err(digitalocean::to_threads)?,
            None => false,
        };

        // The reservation and the grant, in one transaction under the pairing row's lock.
        // One grant per request: the id and the issue time are the caller's, so a re-send is the
        // same grant (the machine answers it from its journal).
        let grant_id = input.grant;
        let issued_at = grant_issue_time(grant_id)
            .ok_or_else(|| invalid("/grant", "The grant id must be a UUIDv7."))?;
        let grant = HomeGrant {
            op: GrantOp::Install,
            grant: grant_id.to_string(),
            pairing: row.id.to_string(),
            fingerprint: row.fingerprint.clone(),
            server: input.server.to_string(),
            issued_at,
            expires_at: issued_at + GRANT_MAX_LIFETIME_SECS,
            server_image: Some(input.server_image.clone()),
            web_image: Some(input.web_image.clone()),
            tag: Some(input.tag.clone()),
            domain: Some(input.domain.clone()),
            files_domain: input.files_domain.clone(),
            home_network: Some(input.home_network),
            setup_token_sha256: Some(input.setup_token_sha256.clone()),
            install: None,
        };
        let signed = hub.sign_grant(&grant);
        let (pairing_id, server, now) = (row.id, input.server, cx.now());
        let (fingerprint, profile) = (row.fingerprint.clone(), row.profile.clone());
        self.run(cx, move |tx| {
            let (fingerprint, profile) = (fingerprint.clone(), profile.clone());
            Box::pin(async move {
                let locked = pairing::get(tx, pairing_id, true)
                    .await?
                    .ok_or(ThreadsError::NotFound)?;
                if locked.state != "confirmed" {
                    return Err(ThreadsError::RunnerUnconfirmed.into());
                }
                if locked.fingerprint != fingerprint {
                    return Err(ThreadsError::FingerprintMismatch.into());
                }
                let (reserved_at, reserved_for): (Option<wrapt_core::Timestamp>, Option<Uuid>) =
                    sqlx::query_as(
                        "SELECT home_reserved_at, home_server
                             FROM threads.runner_pairing WHERE id = $1",
                    )
                    .bind(pairing_id)
                    .fetch_one(&mut **tx)
                    .await?;
                if reserved_at.is_some() && reserved_for != Some(server) {
                    return Err(ThreadsError::Conflict(
                        "This machine is already reserved for another install of Wrapt.".to_owned(),
                    )
                    .into());
                }
                sqlx::query(
                    "UPDATE threads.runner_pairing
                         SET home_reserved_at = COALESCE(home_reserved_at, $2), home_server = $3
                         WHERE id = $1",
                )
                .bind(pairing_id)
                .bind(now)
                .bind(server)
                .execute(&mut **tx)
                .await?;
                // Audited once per grant: a re-send finds the reservation already made.
                if reserved_at.is_none() {
                    record(
                        tx,
                        "threads.runner_home_grant",
                        AuditOutcome::Success,
                        &profile,
                        json!({"operation": "install", "pairing": pairing_id,
                                   "grant": grant_id, "server": server}),
                    )
                    .await?;
                }
                Ok::<_, Failure>(())
            })
        })
        .await?;

        // A transport failure leaves the reservation: the machine may hold the grant, and a
        // removal cleans up.
        let answer = self
            .send_grant(&channel, ROUTE_HOME_INSTALLS, &signed)
            .await?;
        let accepted = if (200..300).contains(&answer.status) {
            serde_json::from_slice::<InstallStatus>(&answer.body)
                .ok()
                .filter(|s| s.state != InstallState::Failed)
        } else {
            None
        };
        if let Some(status) = accepted {
            return Ok(HomeInstallOutcome::Started {
                grant: grant_id,
                status: status_of(&status),
            });
        }
        // Refused: the machine started nothing. Take back what this request added.
        let code = refused_with(&answer);
        let (code_text, profile) = (code.clone(), row.profile.clone());
        self.run(cx, move |tx| {
            let (code, profile) = (code_text.clone(), profile.clone());
            Box::pin(async move {
                // The machine refused this grant, so it holds no install of it (an accepted grant
                // answers its status, never a refusal): the reservation of this server goes,
                // also when an earlier send of the same grant made it.
                sqlx::query(
                    "UPDATE threads.runner_pairing
                     SET home_reserved_at = NULL, home_server = NULL
                     WHERE id = $1 AND home_server = $2",
                )
                .bind(pairing_id)
                .bind(server)
                .execute(&mut **tx)
                .await?;
                record(
                    tx,
                    "threads.runner_home_refused",
                    AuditOutcome::Denied,
                    &profile,
                    json!({"operation": "install", "pairing": pairing_id,
                           "grant": grant_id, "code": code}),
                )
                .await?;
                Ok::<_, Failure>(())
            })
        })
        .await?;
        if let (true, Some((conn, tag))) = (added, firewall) {
            self.close_home_port(conn, &tag).await;
        }
        Ok(HomeInstallOutcome::Refused { code })
    }

    pub(crate) async fn home_install_status_impl(
        &self,
        cx: &Ctx,
        pairing: Uuid,
        grant: Uuid,
    ) -> Result<HomeInstallStatus, ThreadsError> {
        self.move_admin(cx)?;
        let (_, channel) = self.home_channel(pairing)?;
        let answer = channel
            .request(
                "GET",
                &install_status_path(&grant.to_string()),
                &[],
                Bytes::new(),
            )
            .await
            .map_err(|e| transport(&e))?;
        match answer.status {
            200 => serde_json::from_slice::<InstallStatus>(&answer.body)
                .map(|s| status_of(&s))
                .map_err(|_| ThreadsError::MachineUnreachable),
            404 => Err(ThreadsError::NotFound),
            _ => Err(ThreadsError::MachineUnreachable),
        }
    }

    // -------------------------------------------------------------------------------- remove

    pub(crate) async fn home_remove_impl(
        &self,
        cx: &Ctx,
        pairing: Uuid,
        server: Uuid,
        install: Uuid,
    ) -> Result<HomeRemoveOutcome, ThreadsError> {
        self.move_admin(cx)?;
        let row = self.home_pairing_any(cx, pairing).await?;
        if self.is_ended(&row) {
            self.clear_ended(cx, pairing, server, "remove", Some(("install", install)))
                .await?;
            return Ok(HomeRemoveOutcome::Removed);
        }
        let row = Self::confirmed_only(row)?;
        let (hub, channel) = self.home_channel(row.id)?;
        let issued_at = cx.now().as_jiff().as_second();
        let grant_id = Uuid::now_v7();
        let (fingerprint, profile) = (row.fingerprint.clone(), row.profile.clone());
        // The grant names the server the machine was reserved for.
        let signed = self
            .run(cx, move |tx| {
                let (hub, fingerprint, profile) =
                    (hub.clone(), fingerprint.clone(), profile.clone());
                Box::pin(async move {
                    let locked = pairing::get(tx, pairing, true)
                        .await?
                        .ok_or(ThreadsError::NotFound)?;
                    if locked.state != "confirmed" {
                        return Err(ThreadsError::RunnerUnconfirmed.into());
                    }
                    let grant = HomeGrant {
                        op: GrantOp::Remove,
                        grant: grant_id.to_string(),
                        pairing: pairing.to_string(),
                        fingerprint,
                        server: server.to_string(),
                        issued_at,
                        expires_at: issued_at + GRANT_MAX_LIFETIME_SECS,
                        server_image: None,
                        web_image: None,
                        tag: None,
                        domain: None,
                        files_domain: None,
                        home_network: None,
                        setup_token_sha256: None,
                        install: Some(install.to_string()),
                    };
                    record(
                        tx,
                        "threads.runner_home_grant",
                        AuditOutcome::Success,
                        &profile,
                        json!({"operation": "remove", "pairing": pairing,
                               "grant": grant_id, "install": install}),
                    )
                    .await?;
                    Ok::<_, Failure>(hub.sign_grant(&grant))
                })
            })
            .await?;
        let answer = self
            .send_grant(&channel, ROUTE_HOME_REMOVALS, &signed)
            .await?;
        let profile = row.profile.clone();
        if !(200..300).contains(&answer.status) {
            let code = refused_with(&answer);
            self.audit_remove_refused(cx, &profile, pairing, grant_id, install, &code)
                .await?;
            return Ok(HomeRemoveOutcome::Refused { code });
        }
        // The machine accepted the grant: the status says whether it is done.
        let Ok(status) = serde_json::from_slice::<InstallStatus>(&answer.body) else {
            return Err(ThreadsError::MachineUnreachable);
        };
        match status.state {
            InstallState::Ready => {
                self.finish_home_removal(cx, &row.profile, pairing, server, "remove")
                    .await?;
                Ok(HomeRemoveOutcome::Removed)
            }
            InstallState::Failed => {
                let code = refused_with(&answer);
                self.audit_remove_refused(cx, &profile, pairing, grant_id, install, &code)
                    .await?;
                Ok(HomeRemoveOutcome::Refused { code })
            }
            _ => Ok(HomeRemoveOutcome::Pending { grant: grant_id }),
        }
    }

    /// Where a removal the machine accepted stands.
    pub(crate) async fn home_remove_status_impl(
        &self,
        cx: &Ctx,
        pairing: Uuid,
        server: Uuid,
        grant: Uuid,
    ) -> Result<HomeRemoveOutcome, ThreadsError> {
        self.move_admin(cx)?;
        let row = self.home_pairing_any(cx, pairing).await?;
        if self.is_ended(&row) {
            self.clear_ended(cx, pairing, server, "remove_status", Some(("grant", grant)))
                .await?;
            return Ok(HomeRemoveOutcome::Removed);
        }
        let row = Self::confirmed_only(row)?;
        let (_, channel) = self.home_channel(row.id)?;
        let answer = channel
            .request(
                "GET",
                &install_status_path(&grant.to_string()),
                &[],
                Bytes::new(),
            )
            .await
            .map_err(|e| transport(&e))?;
        match answer.status {
            200 => {}
            // The machine does not know the grant: it will never finish it.
            404 => {
                return Ok(HomeRemoveOutcome::Refused {
                    code: "remove_lost".to_owned(),
                });
            }
            _ => return Err(ThreadsError::MachineUnreachable),
        }
        let status = serde_json::from_slice::<InstallStatus>(&answer.body)
            .map_err(|_| ThreadsError::MachineUnreachable)?;
        match status.state {
            InstallState::Ready => {
                self.finish_home_removal(cx, &row.profile, pairing, server, "remove_status")
                    .await?;
                Ok(HomeRemoveOutcome::Removed)
            }
            InstallState::Failed => Ok(HomeRemoveOutcome::Refused {
                code: status
                    .reason
                    .map_or_else(|| "refused".to_owned(), |r| r.as_str().to_owned()),
            }),
            _ => Ok(HomeRemoveOutcome::Pending { grant }),
        }
    }

    async fn audit_remove_refused(
        &self,
        cx: &Ctx,
        profile: &str,
        pairing: Uuid,
        grant: Uuid,
        install: Uuid,
        code: &str,
    ) -> Result<(), ThreadsError> {
        let (code, profile) = (code.to_owned(), profile.to_owned());
        self.run(cx, move |tx| {
            let (code, profile) = (code.clone(), profile.clone());
            Box::pin(async move {
                record(
                    tx,
                    "threads.runner_home_refused",
                    AuditOutcome::Denied,
                    &profile,
                    json!({"operation": "remove", "pairing": pairing,
                           "grant": grant, "install": install, "code": code}),
                )
                .await?;
                Ok::<_, Failure>(())
            })
        })
        .await?;
        Ok(())
    }

    /// The machine removed the stack of `server`'s install: clear that server's reservation (and
    /// only that one, so an earlier attempt's removal never frees a newer attempt's machine) and
    /// close the firewall rule only when this call cleared it. Idempotent.
    async fn finish_home_removal(
        &self,
        cx: &Ctx,
        profile: &str,
        pairing: Uuid,
        server: Uuid,
        operation: &'static str,
    ) -> Result<(), ThreadsError> {
        let profile = profile.to_owned();
        let rule = self
            .run(cx, move |tx| {
                let profile = profile.clone();
                Box::pin(async move {
                    let done = sqlx::query(
                        "UPDATE threads.runner_pairing
                         SET home_reserved_at = NULL, home_server = NULL
                         WHERE id = $1 AND home_server = $2",
                    )
                    .bind(pairing)
                    .bind(server)
                    .execute(&mut **tx)
                    .await?;
                    if done.rows_affected() == 0 {
                        return Ok::<_, Failure>(None);
                    }
                    let rule = home_firewall_in(tx, &profile).await?;
                    record(
                        tx,
                        "threads.runner_home_cleared",
                        AuditOutcome::Success,
                        &profile,
                        json!({"operation": operation, "pairing": pairing, "server": server,
                               "reason": "removed",
                               "firewall": if rule.is_some() { "closed" } else { "none" }}),
                    )
                    .await?;
                    Ok(Some(rule))
                })
            })
            .await?;
        if let Some(Some((conn, tag))) = rule {
            self.close_home_port(conn, &tag).await;
        }
        Ok(())
    }

    // ------------------------------------------------------- OV4g3: reservations a move leaves

    /// Administrator or system, agents refused; no `enabled` check, because the reservations are
    /// in a move's dump whether the module is on or not (like `after_move_restore`).
    fn left_homes_admin(cx: &Ctx) -> Result<(), ThreadsError> {
        if crate::service::is_agent(cx) {
            return Err(ThreadsError::Forbidden);
        }
        wrapt_authz::require_admin(cx.principal()).map_err(crate::service::denied)
    }

    pub(crate) async fn home_reservations_impl(
        &self,
        cx: &Ctx,
    ) -> Result<Vec<HomeReservation>, ThreadsError> {
        Self::left_homes_admin(cx)?;
        let mut tx = self.begin(cx).await?;
        let rows: Vec<(Uuid, String, Uuid, wrapt_core::Timestamp, String)> = sqlx::query_as(
            "SELECT id, profile, home_server, home_reserved_at, state
             FROM threads.runner_pairing
             WHERE home_reserved_at IS NOT NULL AND home_server IS NOT NULL ORDER BY id",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(rows
            .into_iter()
            .map(
                |(pairing, profile, server, reserved_at, state)| HomeReservation {
                    pairing,
                    profile,
                    server,
                    reserved_at,
                    state,
                },
            )
            .collect())
    }

    /// Clears exactly the listed (pairing, server) reservations in one transaction, whatever the
    /// pairing's state. Never touches the firewall.
    pub(crate) async fn release_left_homes_impl(
        &self,
        cx: &Ctx,
        homes: &[LeftHome],
    ) -> Result<u32, ThreadsError> {
        Self::left_homes_admin(cx)?;
        if homes.is_empty() {
            return Ok(0);
        }
        let pairings: Vec<Uuid> = homes.iter().map(|h| h.pairing).collect();
        let servers: Vec<Uuid> = homes.iter().map(|h| h.server).collect();
        self.run(cx, move |tx| {
            let (pairings, servers) = (pairings.clone(), servers.clone());
            Box::pin(async move {
                let cleared: Vec<(Uuid, String, Uuid)> = sqlx::query_as(
                    "UPDATE threads.runner_pairing p
                     SET home_reserved_at = NULL, home_server = NULL
                     FROM unnest($1::uuid[], $2::uuid[]) AS l(pairing, server)
                     WHERE p.id = l.pairing AND p.home_server = l.server
                     RETURNING p.id, p.profile, l.server",
                )
                .bind(&pairings)
                .bind(&servers)
                .fetch_all(&mut **tx)
                .await?;
                for (pairing, profile, server) in &cleared {
                    record(
                        tx,
                        "threads.runner_home_left",
                        AuditOutcome::Success,
                        profile,
                        json!({"pairing": pairing, "server": server}),
                    )
                    .await?;
                }
                Ok::<_, Failure>(u32::try_from(cleared.len()).unwrap_or(u32::MAX))
            })
        })
        .await
    }

    /// For each pair whose pairing ended, the local clear of `home_remove`.
    pub(crate) async fn home_clear_ended_impl(
        &self,
        cx: &Ctx,
        homes: &[LeftHome],
    ) -> Result<u32, ThreadsError> {
        self.move_admin(cx)?;
        if homes.is_empty() {
            return Ok(0);
        }
        // The driver asks every tick: a plain read first, so only a pair that has something to
        // clear takes the profile's row locks.
        let pairings: Vec<Uuid> = homes.iter().map(|h| h.pairing).collect();
        let servers: Vec<Uuid> = homes.iter().map(|h| h.server).collect();
        let due: Vec<(Uuid, Uuid)> = self
            .run(cx, move |tx| {
                let (pairings, servers) = (pairings.clone(), servers.clone());
                Box::pin(async move {
                    Ok::<_, Failure>(
                        sqlx::query_as(
                            "SELECT p.id, l.server
                             FROM threads.runner_pairing p
                             JOIN unnest($1::uuid[], $2::uuid[]) AS l(pairing, server)
                               ON p.id = l.pairing AND p.home_server = l.server
                             WHERE p.state NOT IN ('pending', 'confirmed')
                             ORDER BY p.id",
                        )
                        .bind(&pairings)
                        .bind(&servers)
                        .fetch_all(&mut **tx)
                        .await?,
                    )
                })
            })
            .await?;
        let mut cleared = 0_u32;
        for home in homes
            .iter()
            .filter(|h| due.contains(&(h.pairing, h.server)))
        {
            if self
                .clear_ended(cx, home.pairing, home.server, "clear_ended", None)
                .await?
            {
                cleared += 1;
            }
        }
        Ok(cleared)
    }

    /// Clears the reservation `server` holds on the ended pairing `pairing`, locally: no grant
    /// can reach the machine of a pairing that ended. One transaction locks every pairing of the
    /// profile in id order (the order `guard_profiles` uses), re-reads the state and clears only
    /// a `replaced` or `cancelled` pairing reserved for `server`. The DigitalOcean rule belongs
    /// to the cloud server, not to a profile: the live DigitalOcean servers with a firewall that
    /// the profile is a member of are locked first (id order, as destroy and confirm do), then
    /// the pairing rows of the profile and of every other member profile of those servers. The
    /// rule is closed afterwards only when this call cleared a row and no other pairing of any
    /// of those profiles is reserved, `pending` or `confirmed`: a profile outlives its pairing,
    /// and a replacement or another member may be installing a Wrapt that needs the port. `reference` is the install or
    /// grant the caller named, for the audit. Returns whether it cleared.
    async fn clear_ended(
        &self,
        cx: &Ctx,
        pairing: Uuid,
        server: Uuid,
        operation: &'static str,
        reference: Option<(&'static str, Uuid)>,
    ) -> Result<bool, ThreadsError> {
        let decided = self
            .run(cx, move |tx| {
                Box::pin(async move {
                    let Some(profile): Option<String> = sqlx::query_scalar(
                        "SELECT profile FROM threads.runner_pairing WHERE id = $1",
                    )
                    .bind(pairing)
                    .fetch_optional(&mut **tx)
                    .await?
                    else {
                        return Ok::<_, Failure>(None);
                    };
                    // The firewall rule belongs to the cloud server, whose other member profiles may
                    // be installing too. Lock order as destroy and confirm: the server rows first
                    // (id order), then every pairing row of all those profiles (id order).
                    let members: Vec<String> = sqlx::query_scalar(
                        "WITH locked AS (
                             SELECT s.id FROM threads.cloud_server s
                             WHERE s.provider = $2 AND s.firewall_port IS NOT NULL
                               AND s.connection_id IS NOT NULL
                               AND s.state IN ('requested', 'creating', 'running', 'gone')
                               AND EXISTS (SELECT 1 FROM threads.cloud_server_member m
                                           WHERE m.server_id = s.id AND m.profile = $1)
                             ORDER BY s.id FOR UPDATE
                         )
                         SELECT DISTINCT m.profile FROM threads.cloud_server_member m
                         JOIN locked ON locked.id = m.server_id",
                    )
                    .bind(&profile)
                    .bind(digitalocean::PROVIDER)
                    .fetch_all(&mut **tx)
                    .await?;
                    let mut profiles = members;
                    profiles.push(profile.clone());
                    let rows: Vec<(Uuid, String, bool)> = sqlx::query_as(
                        "SELECT id, state, home_reserved_at IS NOT NULL
                         FROM threads.runner_pairing WHERE profile = ANY($1)
                         ORDER BY id FOR UPDATE",
                    )
                    .bind(&profiles)
                    .fetch_all(&mut **tx)
                    .await?;
                    let Some((_, state, _)) = rows.iter().find(|(id, _, _)| *id == pairing) else {
                        return Ok(None);
                    };
                    if state == "pending" || state == "confirmed" {
                        return Ok(None);
                    }
                    let state = state.clone();
                    let done = sqlx::query(
                        "UPDATE threads.runner_pairing
                         SET home_reserved_at = NULL, home_server = NULL
                         WHERE id = $1 AND home_server = $2
                           AND state NOT IN ('pending', 'confirmed')",
                    )
                    .bind(pairing)
                    .bind(server)
                    .execute(&mut **tx)
                    .await?;
                    if done.rows_affected() == 0 {
                        return Ok(None);
                    }
                    let busy = rows.iter().any(|(id, state, reserved)| {
                        *id != pairing && (*reserved || state == "pending" || state == "confirmed")
                    });
                    let mut details = json!({
                        "operation": operation, "pairing": pairing, "server": server,
                        "pairing_state": state, "reason": "pairing_ended",
                        "firewall": if busy { "kept" } else { "closed" },
                    });
                    if let Some((key, id)) = reference {
                        details[key] = json!(id);
                    }
                    record(
                        tx,
                        "threads.runner_home_cleared",
                        AuditOutcome::Success,
                        &profile,
                        details,
                    )
                    .await?;
                    Ok(Some((profile, !busy)))
                })
            })
            .await?;
        let Some((profile, close)) = decided else {
            return Ok(false);
        };
        if close && let Some((conn, tag)) = self.home_firewall(cx, &profile).await? {
            self.close_home_port(conn, &tag).await;
        }
        Ok(true)
    }

    // ----------------------------------------------------------------------- the agent channel

    pub(crate) async fn home_agent_request_impl(
        &self,
        cx: &Ctx,
        pairing: Uuid,
        request: HomeAgentRequest,
    ) -> Result<HomeAgentAnswer, ThreadsError> {
        self.move_admin(cx)?;
        if !request.path.starts_with("/agent/v1/") {
            return Err(invalid("/path", "Not a route of the machine's agent."));
        }
        let (_, channel) = self.home_channel(pairing)?;
        let answer = channel
            .request(
                &request.method,
                &request.path,
                &request.headers,
                Bytes::from(request.body),
            )
            .await
            .map_err(|e| transport(&e))?;
        Ok(HomeAgentAnswer {
            status: answer.status,
            headers: answer.headers,
            body: answer.body.to_vec(),
        })
    }

    // --------------------------------------------------------------------------------- helpers

    async fn send_grant(
        &self,
        channel: &AgentClient,
        route: &str,
        signed: &SignedGrant,
    ) -> Result<AgentResponse, ThreadsError> {
        let body = serde_json::to_vec(signed).map_err(unavailable)?;
        channel
            .request(
                "POST",
                route,
                &[("content-type".to_owned(), "application/json".to_owned())],
                Bytes::from(body),
            )
            .await
            .map_err(|e| transport(&e))
    }

    /// The cloud firewall of the DigitalOcean server Wrapt created for this profile from a
    /// laptop (OV4d2): the connection its row names and the firewall's name (the server's tag).
    /// `None` for every other machine.
    async fn home_firewall(
        &self,
        cx: &Ctx,
        profile: &str,
    ) -> Result<Option<(ConnectionId, String)>, ThreadsError> {
        let profile = profile.to_owned();
        self.run(cx, move |tx| {
            let profile = profile.clone();
            Box::pin(async move { home_firewall_in(tx, &profile).await })
        })
        .await
    }

    /// Takes the home's rule back; a failure is logged (the rule is visible at the provider, and
    /// the next removal tries again).
    async fn close_home_port(&self, conn: ConnectionId, tag: &str) {
        if let Err(error) = digitalocean::close_port(
            &*self.deps.cloud_servers,
            &CallCtx::System { connection: conn },
            conn,
            tag,
            HOME_PORT,
        )
        .await
        {
            tracing::warn!(%error, "taking back the home's firewall rule failed");
        }
    }
}

/// The firewall lookup of [`Service::home_firewall`], inside a transaction.
async fn home_firewall_in(
    tx: &mut Tx,
    profile: &str,
) -> Result<Option<(ConnectionId, String)>, Failure> {
    for id in servers::live_servers_of(tx, profile).await? {
        let Some(server) = servers::get(tx, id, false).await? else {
            continue;
        };
        if server.provider == digitalocean::PROVIDER
            && server.firewall_port.is_some()
            && let Some(conn) = server.connection_id
        {
            return Ok(Some((ConnectionId::from_uuid(conn), server.tag)));
        }
    }
    Ok(None)
}

/// The machine's answer to the capability question, within five seconds.
async fn ask(channel: &AgentClient) -> Option<HomeCapability> {
    let answer = tokio::time::timeout(ASK, channel.request("GET", ROUTE_HOME, &[], Bytes::new()))
        .await
        .ok()?
        .ok()?;
    if answer.status != 200 {
        return None;
    }
    serde_json::from_slice(&answer.body).ok()
}

fn transport(error: &AgentError) -> ThreadsError {
    match error {
        AgentError::Invalid(_) => invalid("/request", "The request is not valid."),
        _ => ThreadsError::MachineUnreachable,
    }
}

async fn record(
    tx: &mut Tx,
    kind: &str,
    outcome: AuditOutcome,
    profile: &str,
    details: Value,
) -> Result<(), Failure> {
    audit::record(
        tx,
        AuditDraft::new(AuditCategory::Security, kind, outcome)
            .subject(subject_ref(profile)?, subject_id(profile))
            .details(details),
    )
    .await?;
    Ok(())
}
