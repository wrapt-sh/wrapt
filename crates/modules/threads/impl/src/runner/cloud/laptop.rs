//! Servers created from a Wrapt that has no stable address (OV4d2):
//! the choices, and the DigitalOcean firewall and address that follow the droplet.
//!
//! Wrapt on a laptop cannot be dialed, so a server it creates waits for Wrapt on the pairing port
//! and Wrapt dials it with a join token over the runner link. Nothing here runs when
//! `[threads.pairing] core_url` is set.

use super::stable_address;
use crate::ThreadsDeps;
use wrapt_threads_api::AddMachineChoice;

/// The reason text of a choice that needs a Wrapt with its own address.
pub(crate) const NEEDS_ADDRESS: &str = "Needs Wrapt on a server with its own address.";

/// The reason of a choice on a Wrapt without a stable address, or `None` when the choice can be
/// used there as far as the link and the AWS installer go. The caller checks the installer inputs
/// of the choice itself.
pub(crate) fn link_reason(deps: &ThreadsDeps) -> Option<(&'static str, String)> {
    let linked = deps.seats.configured() && deps.pairing.link_hub().is_some();
    (!linked).then(|| ("installer_missing", not_set_up(&["seat_key"])))
}

/// The AWS installer copy, when it is missing on a laptop.
pub(crate) fn aws_installer_reason(deps: &ThreadsDeps) -> Option<(&'static str, String)> {
    deps.pairing
        .settings()
        .aws_installer_url
        .is_none()
        .then(|| ("installer_missing", not_set_up(&["aws_installer_url"])))
}

fn not_set_up(missing: &[&str]) -> String {
    format!(
        "Not set up on this computer: the operator still has to set {}.",
        missing.join(", ")
    )
}

/// Whether the choice is one a laptop can create from (everything but another provider).
pub(crate) fn laptop_choice(choice: AddMachineChoice) -> bool {
    matches!(
        choice,
        AddMachineChoice::DigitalOcean | AddMachineChoice::Aws | AddMachineChoice::Kubernetes
    )
}

/// Used by [`super::why_not`] only on a laptop.
pub(crate) fn on_a_laptop(deps: &ThreadsDeps) -> bool {
    !stable_address(deps.pairing.settings())
}

// ---------------------------------------------------------------------------------------------
// DigitalOcean from a laptop (plan D6)

use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_integrations_api::{CallCtx, CloudError, CloudServers};
use wrapt_threads_api::ThreadsError;

use super::repo::{self, ServerRow};
use super::{digitalocean, note_error};
use crate::runner::join;
use crate::runner::pairing::PairingSettings;
use crate::runner::pairing_api::{InstallerInputs, installer_inputs, installer_inputs_wait};
use crate::service::{Failure, Service};

/// The installer inputs of a new server: with `core_url` when Wrapt has a stable address, else the
/// ones a server that waits for Wrapt needs.
///
/// # Errors
/// `PairingUnavailable` naming the missing settings.
pub(crate) fn inputs(s: &PairingSettings) -> Result<InstallerInputs, ThreadsError> {
    if stable_address(s) {
        installer_inputs(s)
    } else {
        installer_inputs_wait(s)
    }
}

/// Wrapt's public link key line for a server's user data, or `PairingUnavailable` naming
/// `seat_key`.
///
/// # Errors
/// `PairingUnavailable`.
pub(crate) async fn key_line(deps: &ThreadsDeps) -> Result<String, ThreadsError> {
    Ok(join::available_link(deps).await?.public_line().to_owned())
}

/// A new server's token: OV4b's plain token, or a join token (sealed, waiting for an address)
/// when `laptop`. Returns the token's id and the token.
///
/// # Errors
/// `PairingUnavailable` without `seat_key`; `Conflict` for a name that is taken.
pub(crate) async fn issue(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    laptop: bool,
    now: Timestamp,
    name: &str,
    by: Uuid,
) -> Result<(Uuid, String), Failure> {
    if laptop {
        let issued = join::issue_join_token(tx, deps.seats.as_ref(), now, Some(name), by).await?;
        Ok((issued.id, issued.token.as_str().to_owned()))
    } else {
        let issued =
            crate::runner::pairing_api::issue_token(tx, now, Some(name), false, by).await?;
        Ok((issued.id, issued.token.as_str().to_owned()))
    }
}

/// Makes the firewall and publishes the address of a laptop server (D6): for a row with a
/// `firewall_port`, a droplet reference and the state `creating` or `running`,
/// `ensure_firewall` once, then, with the firewall in place and the droplet's address known, the
/// token's `join_address = <ip>:<port>`. So Wrapt never dials a server whose firewall is not
/// there. A refusal is shown on the row; a passing failure is retried by the next job step.
/// Returns whether anything was written.
///
/// # Errors
/// A database failure.
pub(crate) async fn settle(
    service: &Service,
    cx: &Ctx,
    id: Uuid,
    who: &CallCtx,
) -> Result<bool, ThreadsError> {
    let now = cx.now();
    let Some(row) = service
        .run(cx, move |tx| {
            Box::pin(async move { repo::get(tx, id, false).await })
        })
        .await?
    else {
        return Ok(false);
    };
    let (Some(port), Some(provider_ref), Some(conn)) = (
        row.firewall_port,
        row.provider_ref.clone(),
        row.connection_id,
    ) else {
        return Ok(false);
    };
    if !matches!(row.state.as_str(), "creating" | "running") {
        return Ok(false);
    }
    let mut firewall = row.firewall_ref.clone();
    let mut wrote = false;
    if firewall.is_none() {
        match digitalocean::ensure_firewall(
            &*service.deps.cloud_servers,
            who,
            conn,
            &row.tag,
            &provider_ref,
            port,
        )
        .await
        {
            Ok(found) => firewall = Some(found),
            Err(error) => {
                note_error(service, cx, &row, &error).await?;
                return Ok(false);
            }
        }
        wrote = true;
    }
    let (fresh, ip) = (firewall.clone(), row.public_ipv4.clone());
    let token = row.token_id;
    let changed = service
        .run(cx, move |tx| {
            let (firewall, ip) = (fresh.clone(), ip.clone());
            Box::pin(async move {
                let mut changed = false;
                if wrote && let Some(firewall) = &firewall {
                    sqlx::query(
                        "UPDATE threads.cloud_server SET firewall_ref = $2, updated_at = $3
                         WHERE id = $1 AND firewall_ref IS NULL",
                    )
                    .bind(id)
                    .bind(firewall)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;
                    changed = true;
                }
                if let (Some(_), Some(ip), Some(token)) = (&firewall, &ip, token) {
                    let published: Option<Option<String>> = sqlx::query_scalar(
                        "SELECT join_address FROM threads.runner_pairing_token WHERE id = $1",
                    )
                    .bind(token)
                    .fetch_optional(&mut **tx)
                    .await?;
                    if published.is_some_and(|a| a.is_none())
                        && join::set_address(tx, token, &format!("{ip}:{port}"), now).await?
                    {
                        changed = true;
                    }
                }
                Ok::<_, Failure>(changed)
            })
        })
        .await?;
    if changed && let Some(hub) = service.deps.pairing.link_hub() {
        hub.wake();
    }
    Ok(changed)
}

/// Deletes a laptop server's droplet and then its firewall; both must succeed. A server with no
/// firewall port only has its droplet deleted. Gone counts as done for both.
///
/// # Errors
/// The first provider error.
pub(crate) async fn delete_both(
    cloud: &dyn CloudServers,
    who: &CallCtx,
    conn: Uuid,
    provider_ref: &str,
    row: &ServerRow,
) -> Result<(), CloudError> {
    digitalocean::destroy(cloud, who, conn, provider_ref).await?;
    if row.firewall_port.is_some() {
        digitalocean::remove_firewall(cloud, who, conn, &row.tag).await?;
    }
    Ok(())
}
