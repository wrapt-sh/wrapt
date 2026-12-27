//! What credentials a thread needs (OS7d-1, ADR-0121 P6): the person-level credentials its
//! **pinned** harnesses declare (`threads.thread_harness`). The requirement follows the pin, never
//! the harness installed now, so a resume after an upgrade delivers what the thread started with,
//! and a harness upgrade is picked up by the next thread.
//!
//! Identity is harness-qualified: `<harness>.<id>`, so two harnesses that declare the same local
//! id for different providers are two credentials.

use std::collections::BTreeMap;

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;

use crate::ThreadsDeps;
use crate::harness::credential_decls;
use crate::sandbox::pins_of;
use crate::service::{Failure, integration_blocked};

/// One credential a thread needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Requirement {
    /// `<harness>.<id>`.
    pub key: String,
    /// The label to show when the person has no connection.
    pub label: String,
    /// The provider whose connection satisfies it.
    pub provider: String,
    /// Environment variable name to credential field.
    pub env: BTreeMap<String, String>,
}

/// The requirements of `thread`, in key order. A pinned version that is gone is skipped (the
/// binding reports `harness_content_gone`; the credentials of the rest still flow).
pub(crate) async fn requirements_of(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    cx: &Ctx,
    thread: Uuid,
) -> Result<Vec<Requirement>, Failure> {
    let pins = pins_of(tx, thread).await?;
    let mut out: BTreeMap<String, Requirement> = BTreeMap::new();
    for (plugin, version, sha) in &pins {
        match deps.harness.pinned(cx, plugin, version).await? {
            Some(bundle) if bundle.sha256 == *sha => {
                for d in credential_decls(&bundle) {
                    let key = format!("{plugin}.{}", d.id);
                    out.insert(
                        key.clone(),
                        Requirement {
                            key,
                            label: d.label,
                            provider: d.provider,
                            env: d.env,
                        },
                    );
                }
            }
            _ => {
                tracing::warn!(%plugin, %version, "pinned harness content is gone; its credentials are skipped");
            }
        }
    }
    Ok(out.into_values().collect())
}

/// The requirements the thread may use now: for a loop run, only those whose provider the run's
/// version declares (`integration_blocked{provider}`); every requirement for an interactive thread.
pub(crate) async fn deliverable(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    cx: &Ctx,
    thread: Uuid,
) -> Result<Vec<Requirement>, Failure> {
    let mut out = Vec::new();
    for r in requirements_of(tx, deps, cx, thread).await? {
        if integration_blocked(tx, &[thread], &r.provider)
            .await?
            .is_empty()
        {
            out.push(r);
        }
    }
    Ok(out)
}
