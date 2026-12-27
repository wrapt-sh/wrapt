//! The address routes of a join (OV4d2): an administrator pastes the address
//! of a server Wrapt cannot read itself (an AWS stack's `PublicIp`, a Kubernetes load balancer's
//! `EXTERNAL-IP`), and reads how the join goes.

use std::net::Ipv6Addr;

use async_trait::async_trait;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_threads_api::{
    RunnerJoin, RunnerJoinState, SetJoinAddress, ThreadsError, ThreadsRunnerJoins,
};

use super::join::{self, JoinView};
use super::pairing_api::clean_address;
use crate::service::{Failure, Service, invalid};

/// A join as the API shows it.
pub(crate) fn join_dto(view: &JoinView) -> Option<RunnerJoin> {
    Some(RunnerJoin {
        token_id: view.token_id,
        address: view.address.clone(),
        state: RunnerJoinState::parse(&view.state)?,
        changed_at: view.changed_at,
        expires_at: view.expires_at,
    })
}

fn bad_address() -> ThreadsError {
    invalid(
        "/address",
        "Use the server's host name or IP address, with a port when it is not 8097.",
    )
}

fn port_of(text: &str) -> Result<u16, ThreadsError> {
    text.parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
        .ok_or_else(bad_address)
}

fn host_ok(host: &str) -> bool {
    !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// The cleaned address as `host:port` (`[v6]:port` for an IPv6 literal), with `default_port` when
/// none is typed, and its host part.
///
/// # Errors
/// `Invalid` at `/address`.
pub(crate) fn normalize(
    address: &str,
    default_port: u16,
) -> Result<(String, String), ThreadsError> {
    let cleaned = clean_address(address)?;
    if let Some(rest) = cleaned.strip_prefix('[') {
        let (host, tail) = rest.split_once(']').ok_or_else(bad_address)?;
        host.parse::<Ipv6Addr>().map_err(|_| bad_address())?;
        let port = match tail {
            "" => default_port,
            t => port_of(t.strip_prefix(':').ok_or_else(bad_address)?)?,
        };
        return Ok((format!("[{host}]:{port}"), host.to_owned()));
    }
    if cleaned.matches(':').count() >= 2 {
        cleaned.parse::<Ipv6Addr>().map_err(|_| bad_address())?;
        return Ok((format!("[{cleaned}]:{default_port}"), cleaned));
    }
    let (host, port) = match cleaned.split_once(':') {
        Some((host, port)) => (host.to_owned(), port_of(port)?),
        None => (cleaned, default_port),
    };
    if !host_ok(&host) {
        return Err(bad_address());
    }
    Ok((format!("{host}:{port}"), host))
}

#[async_trait]
impl ThreadsRunnerJoins for Service {
    async fn set_join_address(
        &self,
        cx: &Ctx,
        token: Uuid,
        input: SetJoinAddress,
    ) -> Result<RunnerJoin, ThreadsError> {
        self.pairing_admin(cx)?;
        let (address, host) = normalize(&input.address, self.deps.pairing.settings().join_port)?;
        let now = cx.now();
        let (view, wake) = self
            .run(cx, move |tx| {
                let (address, host) = (address.clone(), host.clone());
                Box::pin(async move {
                    let row = join::row(tx, token)
                        .await?
                        .ok_or(ThreadsError::NotFound)?;
                    if row.used_at.is_some() || now.as_jiff() >= row.expires_at.as_jiff() {
                        return Err(ThreadsError::Conflict(
                            "This server's one-time token was used or has expired. Create the server again."
                                .to_owned(),
                        )
                        .into());
                    }
                    let server: Option<(Uuid, String)> = sqlx::query_as(
                        "SELECT id, provider FROM threads.cloud_server WHERE token_id = $1
                         ORDER BY created_at DESC LIMIT 1",
                    )
                    .bind(token)
                    .fetch_optional(&mut **tx)
                    .await?;
                    if server.as_ref().is_some_and(|(_, p)| p == "digitalocean") {
                        return Err(ThreadsError::Conflict(
                            "Wrapt reads this server's address itself.".to_owned(),
                        )
                        .into());
                    }
                    if !join::set_address(tx, token, &address, now).await? {
                        return Err(ThreadsError::Conflict(
                            "This server's one-time token was used or has expired. Create the server again."
                                .to_owned(),
                        )
                        .into());
                    }
                    if let Some((id, _)) = server {
                        sqlx::query(
                            "UPDATE threads.cloud_server SET public_ipv4 = $2, updated_at = $3
                             WHERE id = $1",
                        )
                        .bind(id)
                        .bind(&host)
                        .bind(now)
                        .execute(&mut **tx)
                        .await?;
                    }
                    let subject = row
                        .profile
                        .clone()
                        .filter(|p| super::schema::valid_name(p))
                        .unwrap_or_else(|| "pairing".to_owned());
                    audit::record(
                        tx,
                        AuditDraft::new(
                            AuditCategory::Security,
                            "threads.runner_join_address_set",
                            AuditOutcome::Success,
                        )
                        .subject(
                            super::api::subject_ref(&subject)?,
                            super::api::subject_id(&subject),
                        )
                        .details(json!({
                            "token": token.to_string(),
                            "runner": row.profile,
                            "address": address,
                        })),
                    )
                    .await?;
                    let view = join::join_of(tx, token, now)
                        .await?
                        .ok_or(ThreadsError::NotFound)?;
                    Ok::<_, Failure>((view, true))
                })
            })
            .await?;
        if wake && let Some(hub) = self.deps.pairing.link_hub() {
            hub.wake();
        }
        join_dto(&view).ok_or(ThreadsError::Unavailable)
    }

    async fn get_join(&self, cx: &Ctx, token: Uuid) -> Result<RunnerJoin, ThreadsError> {
        self.runner_admin(cx)?;
        let now = cx.now();
        let view = self
            .run(cx, move |tx| {
                Box::pin(async move { join::join_of(tx, token, now).await })
            })
            .await?
            .ok_or(ThreadsError::NotFound)?;
        join_dto(&view).ok_or(ThreadsError::Unavailable)
    }
}
