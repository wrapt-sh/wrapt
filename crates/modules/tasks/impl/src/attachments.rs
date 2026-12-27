//! Attachment registration before platform construction uses a late-filled dependency cell.
use crate::{ENABLED, TasksDeps};
use async_trait::async_trait;
use std::sync::{Arc, OnceLock};
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_files_api::{AttachmentAction, AttachmentPolicy, Owner, PolicyDenial};
use wrapt_plugins_api::ModuleProbe;

/// Tasks handles for attachment authorization, filled by the root adapter's route factory.
#[derive(Clone, Default)]
pub struct LateAttachments {
    deps: Arc<OnceLock<AttachmentDeps>>,
    /// Whether the Tasks plugin is enabled right now (ADR-0115, PL7); unset in unit tests, where
    /// the module is always on.
    probe: Arc<OnceLock<Arc<dyn ModuleProbe>>>,
}

// Retaining all of TasksDeps would cycle through files -> policies -> LateAttachments.
struct AttachmentDeps {
    db: wrapt_db::Db,
    settings: wrapt_settings::Settings,
}

impl std::fmt::Debug for LateAttachments {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateAttachments")
            .field("initialized", &self.deps.get().is_some())
            .finish_non_exhaustive()
    }
}
impl LateAttachments {
    /// An empty handle, safe to register before the platform exists.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    /// Fills the handle once. Returns whether this value was installed.
    pub fn set(&self, deps: TasksDeps) -> bool {
        self.deps
            .set(AttachmentDeps {
                db: deps.db,
                settings: deps.settings,
            })
            .is_ok()
    }

    /// Fills the plugin probe once: while the Tasks plugin is not enabled, every read, upload and
    /// delete of a task attachment is refused (the Files API is a route of its own, outside the
    /// Tasks route gate). Returns whether this value was installed.
    pub fn set_probe(&self, probe: Arc<dyn ModuleProbe>) -> bool {
        self.probe.set(probe).is_ok()
    }
}

/// Tasks' additional attachment checks, after the files service's owner ACL check.
///
/// An unfilled handle or unavailable store fails closed with `Forbidden`: the files
/// contract's `PolicyDenial` has no service-unavailable variant. The root adapter fills
/// the handle before serving routes. Read, upload and delete all honor the module gate.
#[must_use]
pub fn attachment_policy(late: LateAttachments) -> Arc<dyn AttachmentPolicy> {
    Arc::new(TasksAttachments(late))
}

struct TasksAttachments(LateAttachments);

impl TasksAttachments {
    /// The checks that need no transaction.
    fn precheck(&self, cx: &Ctx, owner: &Owner) -> Result<&AttachmentDeps, PolicyDenial> {
        let deps = self.0.deps.get().ok_or(PolicyDenial::Forbidden)?;
        if let Some(probe) = self.0.probe.get()
            && !probe.enabled(wrapt_tasks_api::MODULE)
        {
            return Err(PolicyDenial::Forbidden);
        }
        if !deps.settings.is_on(&ENABLED, cx.principal()) {
            return Err(PolicyDenial::Forbidden);
        }
        if owner.module != wrapt_tasks_api::MODULE {
            return Err(PolicyDenial::NotFound);
        }
        Ok(deps)
    }
}

/// The fence and the live-task check in `tx`: the fence row is read `FOR SHARE`, so a purge that
/// sets the fence waits for the transaction to end.
async fn check_in(tx: &mut Tx, owner: &Owner) -> Result<(), PolicyDenial> {
    crate::fence::ensure_open(tx)
        .await
        .map_err(|_| PolicyDenial::Forbidden)?;
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM tasks.task WHERE id=$1 AND deleted_at IS NULL)",
    )
    .bind(owner.id)
    .fetch_one(&mut **tx)
    .await
    .map_err(|_| PolicyDenial::Forbidden)?;
    if live {
        Ok(())
    } else {
        Err(PolicyDenial::NotFound)
    }
}

#[async_trait]
impl AttachmentPolicy for TasksAttachments {
    #[tracing::instrument(skip_all)]
    async fn authorize(
        &self,
        cx: &Ctx,
        owner: &Owner,
        _action: AttachmentAction,
    ) -> Result<(), PolicyDenial> {
        let deps = self.precheck(cx, owner)?;
        // Read, upload and delete are refused while a purge runs (the purge fence).
        // fence-ok: a read; `authorize_in` holds the upload lock for the Files transaction.
        let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
            .await
            .map_err(|_| PolicyDenial::Forbidden)?;
        let result = check_in(&mut tx, owner).await;
        let _ = tx.rollback().await;
        result
    }

    /// The Files call's own transaction holds the purge's upload lock (shared, an advisory lock:
    /// the Files role cannot read Tasks tables) until the file row is committed, so a purge sets
    /// the fence only after every upload it authorized has landed, and its Files sweep removes
    /// them. The fence is then read after the lock is held: an upload that waited for a purge
    /// that was setting it sees it set and is refused (PL7, ADR-0115).
    #[tracing::instrument(skip_all)]
    async fn authorize_in(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        cx: &Ctx,
        owner: &Owner,
        action: AttachmentAction,
    ) -> Result<(), PolicyDenial> {
        if let Some(tx) = tx.downcast_mut::<Tx>() {
            self.precheck(cx, owner)?;
            crate::fence::hold_uploads(tx)
                .await
                .map_err(|_| PolicyDenial::Forbidden)?;
        }
        self.authorize(cx, owner, action).await
    }
}
