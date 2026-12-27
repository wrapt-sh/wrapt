//! Files on messages (threads-composer TC6, E7, ADR-0014): the `AttachmentPolicy` Threads gives
//! the files service, and the checks of the file ids a message names.
//!
//! Files belong to the thread (`owner_ref = TH-n`, purpose `attachment`) and live in the platform
//! files service; Threads owns no store. The policy decides who may upload to a thread; the
//! checks here decide which files a message may name.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{Db, Tx};
use wrapt_files_api::{
    AttachmentAction, AttachmentPolicy, FileStatus, Owner, PolicyDenial, Purpose,
};
use wrapt_settings::Settings;
use wrapt_threads_api::internal::CAPABILITY_ATTACHMENTS_V1;
use wrapt_threads_api::{MemberRole, ThreadKind, ThreadStatus, ThreadsError};

use crate::repo::ThreadRow;
use crate::service::{Failure, Service, invalid, is_agent, unavailable};
use crate::{ENABLED, SCHEMA, ThreadsDeps};

/// The most bytes one attachment may have: 25 MiB.
pub const MAX_FILE_BYTES: u64 = 25 * 1024 * 1024;
/// The most files one message may name.
pub const MAX_PER_MESSAGE: usize = 10;

/// The sentence of a refusal for a machine image that cannot receive files (E6).
pub(crate) const MACHINE_TOO_OLD: &str = "Restart the thread on a newer machine image to use this.";

/// A file a message names, as the files service reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AttachmentFact {
    /// The files-service id.
    pub(crate) id: Uuid,
    /// The sanitised file name.
    pub(crate) name: String,
    /// The reference of the file's owner (`TH-n`): it must be the thread's own key.
    pub(crate) owner_ref: String,
}

/// The `attachments` of a `message.user` payload.
pub(crate) fn event_attachments(facts: &[AttachmentFact]) -> Value {
    Value::Array(
        facts
            .iter()
            .map(|f| json!({"name": f.name, "file_id": f.id}))
            .collect(),
    )
}

fn refused(message: &str) -> ThreadsError {
    invalid("/attachments", message)
}

impl Service {
    /// The files the ids name, for a message about to be posted: at most [`MAX_PER_MESSAGE`], no
    /// duplicates, every one known to the files service, ready and an attachment. Whose they are
    /// and whether a message named them already is decided inside the thread's transaction
    /// ([`check_named_in`](Self::check_named_in)). Any failure is `422` at `/attachments`.
    pub(crate) async fn attachment_facts(
        &self,
        ids: &[Uuid],
    ) -> Result<Vec<AttachmentFact>, ThreadsError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        if ids.len() > MAX_PER_MESSAGE {
            return Err(refused("A message can have at most 10 files."));
        }
        let mut seen = std::collections::BTreeSet::new();
        if !ids.iter().all(|id| seen.insert(*id)) {
            return Err(refused("A file can be attached once."));
        }
        let cx = Ctx::system("threads.attachments", self.deps.clock.clone());
        let mut facts = Vec::with_capacity(ids.len());
        for id in ids {
            let meta = self.deps.files.get(&cx, *id).await.map_err(|e| match e {
                wrapt_files_api::FilesError::NotFound => refused("That file is not available."),
                other => {
                    tracing::warn!(error = %other, "reading an attachment's metadata failed");
                    ThreadsError::Unavailable
                }
            })?;
            // One sentence for an unknown id, an unfinished upload and a file of another
            // purpose: the facts are read before the thread is, so the answer tells nothing about
            // a file the caller cannot see (review).
            if meta.status != FileStatus::Ready || meta.purpose != Purpose::Attachment {
                return Err(refused("That file is not available."));
            }
            facts.push(AttachmentFact {
                id: meta.id,
                name: meta.filename,
                owner_ref: meta.owner_ref,
            });
        }
        Ok(facts)
    }

    /// The checks of `facts` that need the locked thread: they belong to it, its machine can
    /// receive them, and no message named them yet.
    pub(crate) async fn check_named_in(
        &self,
        tx: &mut Tx,
        row: &ThreadRow,
        facts: &[AttachmentFact],
    ) -> Result<(), Failure> {
        if facts.is_empty() {
            return Ok(());
        }
        let key = row.key();
        if facts.iter().any(|f| f.owner_ref != key) {
            return Err(refused("That file is not available.").into());
        }
        if machine_lacks_attachments(tx, row.id).await? {
            return Err(refused(MACHINE_TOO_OLD).into());
        }
        let ids: Vec<Uuid> = facts.iter().map(|f| f.id).collect();
        let named: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM threads.message_attachment WHERE file_id = ANY($1))",
        )
        .bind(&ids)
        .fetch_one(&mut **tx)
        .await?;
        if named {
            return Err(refused("A file can be attached to one message only.").into());
        }
        Ok(())
    }

    /// Records that the message `seq` of the thread names `facts`. The table's key refuses a file
    /// a concurrent message named first, as `422` at `/attachments`.
    pub(crate) async fn record_attachments(
        &self,
        tx: &mut Tx,
        row: &ThreadRow,
        seq: i64,
        now: wrapt_core::Timestamp,
        facts: &[AttachmentFact],
    ) -> Result<(), Failure> {
        if facts.is_empty() {
            return Ok(());
        }
        let ids: Vec<Uuid> = facts.iter().map(|f| f.id).collect();
        let stored = sqlx::query(
            "INSERT INTO threads.message_attachment (file_id, thread_id, seq, created_at)
             SELECT unnest($1::uuid[]), $2, $3, $4 ON CONFLICT (file_id) DO NOTHING",
        )
        .bind(&ids)
        .bind(row.id)
        .bind(seq)
        .bind(now)
        .execute(&mut **tx)
        .await?
        .rows_affected();
        if usize::try_from(stored).map_err(unavailable)? != ids.len() {
            return Err(refused("A file can be attached to one message only.").into());
        }
        Ok(())
    }
}

/// Whether the thread's current machine announced capabilities without `attachments_v1`. A thread
/// whose machine has no list yet is not refused: the control plane reports a claimed or booting
/// machine without one (`runner/guest.rs`), and the start-time guard fails the thread if the
/// machine that boots lacks the capability.
pub(crate) async fn machine_lacks_attachments(tx: &mut Tx, thread: Uuid) -> Result<bool, Failure> {
    let announced: Option<bool> = sqlx::query_scalar(
        "SELECT machine -> 'capabilities' ? $2 FROM threads.sandbox
         WHERE thread_id = $1 AND machine ? 'capabilities'",
    )
    .bind(thread)
    .bind(CAPABILITY_ATTACHMENTS_V1)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(announced == Some(false))
}

/// The handles the policy reads, filled once the platform exists. It keeps the database and the
/// settings only: the files service holds the policies, so holding all of [`ThreadsDeps`] (which
/// holds the files service) would be a cycle.
#[derive(Clone, Default)]
pub struct LateAttachments {
    deps: Arc<OnceLock<PolicyDeps>>,
}

struct PolicyDeps {
    db: Db,
    settings: Settings,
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
    pub fn set(&self, deps: &ThreadsDeps) -> bool {
        self.deps
            .set(PolicyDeps {
                db: deps.db.clone(),
                settings: deps.settings.clone(),
            })
            .is_ok()
    }
}

/// Threads' attachment checks, after the files service's base check on the thread's ACL.
///
/// - **Upload:** refused for agents; the caller must be the thread's owner or a collaborator, the
///   thread not a loop run and not finished; the purpose is `attachment` and the size at most
///   25 MiB. The per-message cap of 10 is checked when the message is posted: the policy sees one
///   upload at a time.
/// - **Read:** the base check decides.
/// - **Delete:** the owner and the collaborators. Only a file no message names yet should go, but
///   the contract's `Delete` action does not carry the file, so a named file's deletion is not
///   refused here; the thread's own guest then finds it gone.
///
/// An unfilled handle fails closed with `Forbidden`.
#[must_use]
pub fn attachment_policy(late: LateAttachments) -> Arc<dyn AttachmentPolicy> {
    Arc::new(ThreadsAttachments(late))
}

struct ThreadsAttachments(LateAttachments);

#[async_trait]
impl AttachmentPolicy for ThreadsAttachments {
    #[tracing::instrument(skip_all)]
    async fn authorize(
        &self,
        cx: &Ctx,
        owner: &Owner,
        action: AttachmentAction,
    ) -> Result<(), PolicyDenial> {
        let deps = self.0.deps.get().ok_or(PolicyDenial::Forbidden)?;
        if owner.module != wrapt_threads_api::MODULE {
            return Err(PolicyDenial::NotFound);
        }
        if !deps.settings.is_on(&ENABLED, cx.principal()) {
            return Err(PolicyDenial::Forbidden);
        }
        if let AttachmentAction::Upload(facts) = &action {
            if facts.purpose != Purpose::Attachment {
                return Err(PolicyDenial::Invalid {
                    pointer: "/purpose".to_owned(),
                    message: "Files on a thread are attachments.".to_owned(),
                });
            }
            if facts.size > MAX_FILE_BYTES {
                return Err(PolicyDenial::Invalid {
                    pointer: "/size".to_owned(),
                    message: "Files can be at most 25 MB.".to_owned(),
                });
            }
        }
        if matches!(action, AttachmentAction::Read) {
            return Ok(());
        }
        // Upload and delete: people who talk to the agent, never an agent.
        if is_agent(cx) {
            return Err(PolicyDenial::Forbidden);
        }
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
            .await
            .map_err(|_| PolicyDenial::Forbidden)?;
        let state = thread_state(&mut tx, owner.id, cx.principal().user_id.as_uuid()).await;
        let _ = tx.rollback().await;
        let (kind, status, role) = state
            .map_err(|_| PolicyDenial::Forbidden)?
            .ok_or(PolicyDenial::NotFound)?;
        if !matches!(role, Some(MemberRole::Owner | MemberRole::Collaborator)) {
            return Err(PolicyDenial::Forbidden);
        }
        if kind == ThreadKind::LoopRun {
            return Err(PolicyDenial::Forbidden);
        }
        if matches!(action, AttachmentAction::Upload(_)) && status.is_terminal() {
            return Err(PolicyDenial::Forbidden);
        }
        Ok(())
    }
}

/// The kind, status and the caller's role of a live thread, or `None` when there is none.
async fn thread_state(
    tx: &mut Tx,
    thread: Uuid,
    user: Uuid,
) -> Result<Option<(ThreadKind, ThreadStatus, Option<MemberRole>)>, sqlx::Error> {
    let row: Option<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT t.kind, t.status,
                (SELECT m.role FROM threads.thread_member m
                 WHERE m.thread_id = t.id AND m.user_id = $2)
         FROM threads.thread t WHERE t.id = $1 AND t.deleted_at IS NULL",
    )
    .bind(thread)
    .bind(user)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.and_then(|(kind, status, role)| {
        Some((
            ThreadKind::parse(&kind)?,
            ThreadStatus::parse(&status)?,
            role.as_deref().and_then(MemberRole::parse),
        ))
    }))
}
