//! The comparison of the contacts' copied openers with the Directory (ADR-0126 section 9).
//!
//! The graph and the search decide who sees a contact by a copy of what the plugins state about
//! it. A process trusts the copies only once it has compared them all itself: after an upgrade,
//! or a return from an older release, they can be missing or old. Until then every contact
//! follows the CRM's rule ([`PluginGate::sources_off`](crate::plugin_gate::PluginGate)).

use std::convert::Infallible;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use wrapt_core::Ctx;

use crate::supervise::Task;
use crate::wiring::Platform;

/// How long a comparison that failed, or that the instance was not free for, waits.
const RETRY: Duration = Duration::from_secs(10);

/// How often a process compares again: an older release that runs next to this one changes what
/// the plugins state without telling the copies.
const EVERY: Duration = Duration::from_hours(1);

/// Compares every contact's copied openers with the Directory, repairs what differs and lets this
/// process use them. Returns how many it repaired.
///
/// # Errors
/// Why the comparison did not finish; the process goes on as before it.
pub async fn compare(p: &Platform) -> Result<u64, String> {
    // While the instance moves nothing may be written.
    let Ok(_admitted) = p.mode.admit() else {
        return Err("the instance is moving".to_owned());
    };
    let cx = Ctx::system("directory.openers", p.clock.clone());
    let repaired = wrapt_directory::OpenersCheck::new(p.db.clone(), p.graph.clone())
        .run(&cx)
        .await
        .map_err(|e| e.to_string())?;
    p.plugin_gate.contacts_compared();
    Ok(repaired)
}

/// The task of every serving and working process: compares after its start, until it succeeds,
/// and then every hour.
pub(crate) fn task(p: &Platform) -> Task {
    let p = p.clone();
    Task::new(
        "directory.openers",
        move |token: CancellationToken| async move {
            loop {
                let wait = match compare(&p).await {
                    Ok(repaired) => {
                        if repaired > 0 {
                            tracing::info!(
                                repaired,
                                "directory: who may open a contact is up to date"
                            );
                        }
                        EVERY
                    }
                    Err(error) => {
                        tracing::warn!(%error, "directory: the contacts could not be compared");
                        RETRY
                    }
                };
                tokio::select! {
                    () = token.cancelled() => return Ok::<(), Infallible>(()),
                    () = tokio::time::sleep(wait) => {}
                }
            }
        },
    )
}
