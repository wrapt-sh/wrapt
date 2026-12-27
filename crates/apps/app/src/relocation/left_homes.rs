//! The homes a move leaves (OV4g3, plan D2). A source that was Wrapt's home on a machine writes
//! the reservations it leaves into the bundle's manifest ([`wrapt_relocation_api::LeftHomeV1`]).
//! Once the new Wrapt has committed, Wrapt can no longer return to those machines, so its first
//! normal-mode start clears exactly the listed reservations ([`task`]): the Arrived screen stops
//! calling them "this machine", and an administrator may unpair or destroy them.

use std::convert::Infallible;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use wrapt_core::Ctx;
use wrapt_threads_api::LeftHome;

use crate::Platform;

/// How long the task waits before it tries again after a failure.
const RETRY: Duration = Duration::from_secs(60);

impl Platform {
    /// Clears the reservations the committed move left, and returns how many it cleared. Nothing
    /// is cleared unless the latest receive is `committed` and its manifest lists homes.
    ///
    /// # Errors
    /// The reason the receive or the reservations could not be read or cleared.
    pub async fn release_left_homes(&self) -> Result<u32, String> {
        let Some(committed) = wrapt_relocation::reconnect::committed_move(&self.db, &self.clock)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(0);
        };
        let pairs: Vec<LeftHome> = committed
            .manifest
            .and_then(|m| m.left_homes)
            .unwrap_or_default()
            .into_iter()
            .map(|h| LeftHome {
                pairing: h.pairing,
                server: h.server,
            })
            .collect();
        if pairs.is_empty() {
            return Ok(0);
        }
        let cx = Ctx::system("relocation.left_homes", self.clock.clone());
        self.threads_service()
            .release_left_homes(&cx, &pairs)
            .await
            .map_err(|e| e.to_string())
    }
}

/// The task of a normal-mode server process: clears the homes the committed move left, retrying
/// every minute until it succeeds, then waits for its cancellation. It never returns on its own:
/// the supervisor treats a task that ends before the shutdown as a failure and stops every
/// sibling, the HTTP server included.
#[must_use]
pub fn task(platform: &Platform) -> crate::supervise::Task {
    let platform = platform.clone();
    crate::supervise::Task::new(
        "relocation.left_homes",
        move |token: CancellationToken| async move {
            loop {
                match platform.release_left_homes().await {
                    Ok(cleared) => {
                        if cleared > 0 {
                            tracing::info!(cleared, "move: the homes Wrapt left are released");
                        }
                        break;
                    }
                    Err(error) => {
                        tracing::warn!(%error, "move: the homes Wrapt left could not be released");
                    }
                }
                tokio::select! {
                    () = token.cancelled() => return Ok::<(), Infallible>(()),
                    () = tokio::time::sleep(RETRY) => {}
                }
            }
            token.cancelled().await;
            Ok::<(), Infallible>(())
        },
    )
}
