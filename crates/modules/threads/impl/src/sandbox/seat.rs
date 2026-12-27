//! `GET /sandbox/{id}/seat`, `POST /sandbox/credentials/{id}:writeBack`, `POST /sandbox/{id}/limits`
//! (plan D4, D6): the calls that name a lease fence as well as the sandbox generation.

use wrapt_threads_api::internal::{
    LimitAck, LimitReport, SeatDelivery, SeatQuery, WriteBack, WriteBackAck,
};
use wrapt_threads_api::{CredentialId, ThreadsError};

use super::{InternalError, check_generation, key_of, number_of};
use crate::ThreadsDeps;
use crate::pool;

fn fence_of(value: u64) -> Result<i64, InternalError> {
    i64::try_from(value).map_err(|_| ThreadsError::LeaseMoved.into())
}

/// `GET /sandbox/{id}/seat?generation=&fence=`: the credential leased to this sandbox. The
/// caller sends it with `Cache-Control: no-store` and never logs it; the delivery is audited as
/// `threads.seat.delivered` without content.
///
/// # Errors
/// `StaleGeneration`; `LeaseMoved` (the fence is not a live lease of the thread); `ScrubPending`
/// (a previous holder's scrub is unconfirmed, retry shortly); `Unavailable` (no seat key).
pub async fn seat(
    deps: &ThreadsDeps,
    sandbox: &str,
    query: &SeatQuery,
) -> Result<SeatDelivery, InternalError> {
    number_of(sandbox)?;
    check_generation(deps, sandbox, query.generation).await?;
    Ok(pool::deliver_seat(deps, &key_of(sandbox)?, fence_of(query.fence)?).await?)
}

/// `POST /sandbox/credentials/{id}:writeBack`: stores a refreshed credential, re-sealed. Only the
/// sandbox that holds the credential's live lease may write it.
///
/// # Errors
/// `StaleGeneration`; `LeaseMoved` (the fence is not the live lease of that credential).
pub async fn write_back(
    deps: &ThreadsDeps,
    credential: CredentialId,
    body: &WriteBack,
) -> Result<WriteBackAck, InternalError> {
    number_of(&body.sandbox)?;
    check_generation(deps, &body.sandbox, body.generation).await?;
    Ok(pool::write_back(
        deps,
        credential,
        &key_of(&body.sandbox)?,
        fence_of(body.fence)?,
        &body.content,
        body.login_revision,
    )
    .await?)
}

/// `POST /sandbox/{id}/limits`: a rate-limit hit or a window reading. A limit hit cools the
/// bucket and moves the thread to another seat (`restart_driver` follows) or makes it wait for
/// capacity; a stale `lease_fence` changes nothing.
///
/// # Errors
/// `StaleGeneration`; `LeaseMoved`; `InvalidRequest` (a percentage outside 0 to 100).
pub async fn limits(
    deps: &ThreadsDeps,
    sandbox: &str,
    report: &LimitReport,
) -> Result<LimitAck, InternalError> {
    number_of(sandbox)?;
    check_generation(deps, sandbox, report.generation).await?;
    Ok(pool::report_limit(deps, &key_of(sandbox)?, report).await?)
}
