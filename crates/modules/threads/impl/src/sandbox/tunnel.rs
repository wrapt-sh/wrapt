//! Tunnel identities for the console on paired runners (OV4c, plan D9).
//!
//! A paired machine never holds the tunnel CA: with it the machine could mint the identity of
//! another runner's thread. The core signs the identity `(sandbox, its thread from the core's
//! own record, machine)` for a sandbox pinned to a profile the calling account acts for.
//!
//! The CA is read from `[threads.pairing] tunnel_ca_dir` on **each call** (a call is one sandbox
//! bring-up, not a hot path), so a rotated CA is picked up without a restart and nothing holds
//! the CA key between calls. A directory that is unset or does not load answers
//! `503 tunnel_unavailable`. The private key of an identity is never logged or `Debug`-printed.

use wrapt_db::{RetryPolicy, retry_tx};
use wrapt_threads_api::ThreadsError;
use wrapt_threads_api::internal::{
    InternalErrorCode, TunnelIdentityRequest, TunnelIdentityResponse,
};
use wrapt_tunnel_api::{TunnelCa, TunnelIdentity};

use super::{InternalError, system};
use crate::service::Failure;
use crate::{SCHEMA, ThreadsDeps};

/// What the sandbox record says.
enum Lookup {
    Terminated,
    Ready { thread_number: i64 },
}

/// Issues the identity of `request.sandbox` for `account`. `paired` is true for a request the
/// guard admitted as a paired runner's: such a caller sees another runner's or a retired runner's
/// sandbox as unknown (`NotFound`), while its pairing is confirmed (plan D1).
///
/// # Errors
/// `NotFound`, `Forbidden` (retired profile), `RunnerNotBound`, `SandboxTerminated`,
/// `TunnelUnavailable`, `InvalidRequest` (a machine id that breaks the grammar), `Unavailable`.
pub async fn tunnel_identity(
    deps: &ThreadsDeps,
    account: &str,
    request: &TunnelIdentityRequest,
    paired: bool,
) -> Result<TunnelIdentityResponse, InternalError> {
    let cx = system(deps);
    let (account, sandbox) = (account.to_owned(), request.sandbox.clone());
    let lookup = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (account, sandbox) = (account.clone(), sandbox.clone());
        Box::pin(async move {
            let st = crate::runner::binding::standing(tx, &account, &sandbox)
                .await?
                .ok_or_else(|| Failure::from(ThreadsError::NotFound))?;
            let thread_number = st
                .thread_number
                .ok_or_else(|| Failure::from(ThreadsError::NotFound))?;
            let state = st.state.clone();
            // For a paired caller whose pairing is still confirmed (read in the same statement
            // as the binding), "retired" and "not bound" are what an unknown sandbox is: `404`
            // (plan D1). Otherwise a retired runner's sandboxes are `403` for every
            // account and "not bound" is `runner_not_bound`.
            if paired && st.confirmed && (st.retired || !st.bound) {
                return Err(Failure::from(ThreadsError::NotFound));
            }
            if st.retired {
                return Err(Failure::from(ThreadsError::Forbidden));
            }
            if !st.bound {
                return Err(Failure::from(ThreadsError::RunnerNotBound(st.runner)));
            }
            Ok(if state == "terminated" {
                Lookup::Terminated
            } else {
                Lookup::Ready { thread_number }
            })
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    let thread_number = match lookup {
        Lookup::Terminated => {
            return Err(InternalError::new(
                InternalErrorCode::SandboxTerminated,
                "the sandbox is terminated; no tunnel identity is issued for it",
            ));
        }
        Lookup::Ready { thread_number } => thread_number,
    };

    let ca = load_ca(deps).await?;
    let identity = TunnelIdentity::new(
        request.sandbox.clone(),
        format!("TH-{thread_number}"),
        request.machine.clone(),
    )
    .map_err(|_| {
        InternalError::new(
            InternalErrorCode::InvalidRequest,
            "the sandbox or machine id is not a valid tunnel identity",
        )
    })?;
    let issued = ca.issue_client(&identity, cx.now().as_jiff()).map_err(|error| {
        tracing::error!(%error, sandbox = %request.sandbox, "the tunnel CA could not issue an identity");
        unavailable()
    })?;
    Ok(TunnelIdentityResponse {
        ca_pem: ca.cert_pem(),
        cert_pem: issued.cert_pem,
        key_pem: issued.key_pem,
    })
}

fn unavailable() -> InternalError {
    InternalError::new(
        InternalErrorCode::TunnelUnavailable,
        "this Wrapt has no tunnel CA to issue console identities with",
    )
}

async fn load_ca(deps: &ThreadsDeps) -> Result<TunnelCa, InternalError> {
    let Some(dir) = deps.pairing.settings().tunnel_ca_dir.clone() else {
        return Err(unavailable());
    };
    match tokio::task::spawn_blocking(move || TunnelCa::load_dir(dir)).await {
        Ok(Ok(ca)) => Ok(ca),
        Ok(Err(error)) => {
            tracing::error!(%error, "the tunnel CA in `threads.pairing.tunnel_ca_dir` does not load");
            Err(unavailable())
        }
        Err(error) => {
            tracing::error!(%error, "the tunnel CA load task failed");
            Err(unavailable())
        }
    }
}
