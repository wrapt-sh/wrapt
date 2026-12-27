//! What Notes needs from the files service when it purges a page (plan D4, D24; module author
//! guide section 13): erasing the files that belong to a page. Notes defines the interface; the
//! composition root implements it over `wrapt-files`' `FilesPrivacy::erase_owners`, so this
//! crate depends only on its own trait.

use futures_core::future::BoxFuture;
use uuid::Uuid;

/// Erasing a page's files failed; the purge is retried.
#[derive(Debug, thiserror::Error)]
#[error("cannot erase the files of the page: {0}")]
pub struct FilesEraseError(pub String);

/// What one [`FilesEraser::erase_owners`] call did (SV7 plan D11 "files", Review M4): the
/// privacy handler reports the unfinished store deletions as `pending` instead of dropping them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FilesErasure {
    /// Files whose purge is claimed (this call or an earlier one).
    pub erased: u64,
    /// Files retained because of a legal hold.
    pub retained_on_hold: u64,
    /// Claimed files whose store work did not complete in this call; the files sweeper finishes
    /// them.
    pub pending: u64,
    /// The latest time any ledger entry of the erased files is tracked until.
    pub tracked_until: Option<wrapt_core::time::Timestamp>,
}

impl FilesErasure {
    /// Adds another call's outcome (counts are summed, the later `tracked_until` wins).
    pub fn merge(&mut self, other: &Self) {
        self.erased += other.erased;
        self.retained_on_hold += other.retained_on_hold;
        self.pending += other.pending;
        self.tracked_until = self.tracked_until.max(other.tracked_until);
    }
}

/// Erases every file owned by the given entities.
///
/// Implementations are idempotent (a second call for the same owners changes nothing), keep
/// files under a legal hold, and treat store failures as pending work for their own sweeper
/// rather than errors. An `Err` means the request itself could not be recorded.
pub trait FilesEraser: Send + Sync {
    /// Erases the files of `owner_ids` (page ids) and reports what is still pending.
    ///
    /// # Errors
    /// [`FilesEraseError`] when the erasure could not be recorded.
    fn erase_owners<'a>(
        &'a self,
        owner_ids: &'a [Uuid],
    ) -> BoxFuture<'a, Result<FilesErasure, FilesEraseError>>;
}

// ------------------------------------------------------------------------------- attachments

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use wrapt_authz::{Scope, WriteDecision, agent_write_policy};
use wrapt_core::Ctx;
use wrapt_core::principal::PrincipalKind;
use wrapt_db::Tx;
use wrapt_files_api::{AttachmentAction, AttachmentPolicy, Owner, PolicyDenial};
use wrapt_notes_api::{AgentPolicy, NotesError};

use crate::page_sql::{self, Life, Which};
use crate::pages::{effective_policy, read_role, write_role};
use crate::{ENABLED, NotesDeps, SCHEMA};

/// The most bytes of one file on a page (plan D21, ADR-0014: 100 MB).
pub const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;

/// Notes' handles for attachment authorization. The policy is registered before the platform
/// exists, so the root adapter fills the handle when it builds the routes.
#[derive(Clone, Debug, Default)]
pub struct LateAttachments(Arc<OnceLock<NotesDeps>>);

impl LateAttachments {
    /// An empty handle, safe to register before the platform exists.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Fills the handle once. Returns whether this value was installed.
    pub fn set(&self, deps: NotesDeps) -> bool {
        self.0.set(deps).is_ok()
    }

    pub(crate) fn deps(&self) -> Option<&NotesDeps> {
        self.0.get()
    }
}

/// Notes' attachment policy (plan D21), run after the files service's base check:
///
/// * every action needs the plugin enabled, `notes.enabled` and a live page the caller can read;
/// * `Upload` needs the editor role (and `decide(Write)`), at most [`MAX_FILE_BYTES`], and for an
///   agent also `agent_write_policy(notes:write) = Apply` and an effective page policy `direct`
///   (a `review` or `read_only` page refuses files: no review path exists for them);
/// * `Delete` needs the editor role and is refused to agents.
///
/// An unfilled handle or an unavailable store fails closed with `Forbidden`: `PolicyDenial` has
/// no unavailable variant.
#[must_use]
pub fn attachment_policy(late: LateAttachments) -> Arc<dyn AttachmentPolicy> {
    Arc::new(NotesAttachments(late))
}

struct NotesAttachments(LateAttachments);

fn denial(error: &NotesError) -> PolicyDenial {
    match error {
        NotesError::NotFound => PolicyDenial::NotFound,
        _ => PolicyDenial::Forbidden,
    }
}

fn is_agent(cx: &Ctx) -> bool {
    cx.principal().kind == PrincipalKind::Agent
        || cx.principal().plugin_id.is_some()
        || cx.actor().kind() == wrapt_core::actor::ActorKind::Agent
}

#[async_trait]
impl AttachmentPolicy for NotesAttachments {
    #[tracing::instrument(skip_all)]
    async fn authorize(
        &self,
        cx: &Ctx,
        owner: &Owner,
        action: AttachmentAction,
    ) -> Result<(), PolicyDenial> {
        let deps = self.0.0.get().ok_or(PolicyDenial::Forbidden)?;
        let principal = cx.principal();
        // A plugin that is not enabled (disabled, in maintenance or purged) takes no file
        // action; privacy erasure of files has its own path (`FilesPrivacy`).
        if !deps.probe.enabled(wrapt_notes_api::MODULE) {
            return Err(PolicyDenial::Forbidden);
        }
        if !deps.settings.is_on(&ENABLED, principal) {
            return Err(PolicyDenial::Forbidden);
        }
        if owner.module != wrapt_notes_api::MODULE {
            return Err(PolicyDenial::NotFound);
        }
        if let AttachmentAction::Upload(facts) = &action
            && facts.size > MAX_FILE_BYTES
        {
            return Err(PolicyDenial::Invalid {
                pointer: "/size".to_owned(),
                message: "A file on a page is at most 100 MB.".to_owned(),
            });
        }
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
            .await
            .map_err(|_| PolicyDenial::Forbidden)?;
        let loaded = page_sql::load(&mut tx, principal, Which::Id(owner.id), Life::Live, false)
            .await
            .map_err(|_| PolicyDenial::Forbidden)?
            .ok_or(PolicyDenial::NotFound)?;
        let _ = tx.rollback().await;
        match action {
            AttachmentAction::Read => read_role(principal, &loaded)
                .map(|_| ())
                .map_err(|e| denial(&e)),
            AttachmentAction::Upload(_) => {
                write_role(principal, &loaded).map_err(|e| denial(&e))?;
                writable(deps, cx, &loaded).await?;
                if is_agent(cx) {
                    let scope: Scope =
                        "notes:write".parse().map_err(|_| PolicyDenial::Forbidden)?;
                    let applies = agent_write_policy(principal, scope) == WriteDecision::Apply;
                    let direct =
                        effective_policy(&loaded).map_err(|e| denial(&e))? == AgentPolicy::Direct;
                    if !(applies && direct) {
                        return Err(PolicyDenial::Forbidden);
                    }
                }
                Ok(())
            }
            AttachmentAction::Delete => {
                write_role(principal, &loaded).map_err(|e| denial(&e))?;
                writable(deps, cx, &loaded).await?;
                if is_agent(cx) {
                    return Err(PolicyDenial::Forbidden);
                }
                Ok(())
            }
        }
    }
}

/// An archived project takes no attachment changes (ADR-0112); the policy has no conflict
/// answer, so the caller who may see the page is told `403`.
async fn writable(
    deps: &crate::NotesDeps,
    cx: &Ctx,
    loaded: &crate::page_sql::Loaded,
) -> Result<(), PolicyDenial> {
    crate::service::Service::new(deps.clone())
        .project_writable(cx, loaded.row.project_id)
        .await
        .map_err(|_| PolicyDenial::Forbidden)
}
