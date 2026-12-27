//! The authorized Outreach service. Every operation checks the kill switch first. The send and
//! read operations live in `send` and `read`; the agent drafts live in `draft`.

mod draft;
pub(crate) mod project;
pub(crate) mod proposal;
mod read;
mod send;
pub(crate) mod validate;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::ActorKind;
use wrapt_core::id::UserId;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_db::Tx;
use wrapt_outreach_api::{
    CreateDraft, ListDrafts, ListMessages, OutreachDraft, OutreachDraftFiled, OutreachDraftList,
    OutreachError, OutreachSendBody, OutreachSendList, OutreachSendRequest, OutreachService,
    SendOutcome,
};

use crate::{ENABLED, OutreachDeps, SCHEMA, fence};

/// How long a `sending` claim may be in flight before a replay or the sweeper treats it as lost.
pub(crate) const IN_FLIGHT_SECONDS: i64 = 120;

/// A dependency failure; the cause is logged, never returned (it can hold row content).
pub(crate) fn unavailable<E: std::fmt::Display>(error: E) -> OutreachError {
    tracing::error!(%error, "outreach dependency failed");
    OutreachError::Unavailable
}

/// The service over the module's platform handles.
#[derive(Clone)]
pub(crate) struct Service {
    pub(crate) deps: OutreachDeps,
    /// The project the caller named (`?project=`, the tool's `project`), if any.
    pub(crate) selector: Option<String>,
}

impl Service {
    pub(crate) const fn new(deps: OutreachDeps) -> Self {
        Self {
            deps,
            selector: None,
        }
    }

    /// The same service working in the project `selector` names (a slug or id); `None` leaves
    /// the choice to the caller's principal.
    pub(crate) fn in_project(&self, selector: Option<String>) -> Self {
        let mut s = self.clone();
        s.selector = selector;
        s
    }

    /// The kill switch, enforced first by every operation.
    pub(crate) fn gate(&self, cx: &Ctx) -> Result<(), OutreachError> {
        if self.deps.settings.is_on(&ENABLED, cx.principal()) {
            Ok(())
        } else {
            Err(OutreachError::Disabled)
        }
    }

    /// A transaction that writes: it checks the purge fence first (see [`crate::fence`]).
    pub(crate) async fn begin(&self, cx: &Ctx) -> Result<Tx, OutreachError> {
        fence::begin(&self.deps.db, cx).await
    }

    /// A transaction that only reads: the fence does not stop reads.
    pub(crate) async fn begin_read(&self, cx: &Ctx) -> Result<Tx, OutreachError> {
        // fence-ok: a read
        Tx::begin(&self.deps.db, SCHEMA, cx)
            .await
            .map_err(unavailable)
    }

    /// The transaction that settles a send under `hold` (the hold's own, so no further pool
    /// connection is taken; the claim's short transaction is [`fence::claim_tx`]), or a plain
    /// fenced one without it.
    pub(crate) async fn begin_with<'a>(
        &self,
        cx: &Ctx,
        hold: Option<&'a fence::Hold>,
    ) -> Result<Work<'a>, OutreachError> {
        match hold {
            Some(hold) => Ok(Work::Held(hold.lock().await)),
            None => Ok(Work::Own(Box::new(self.begin(cx).await?))),
        }
    }

    /// A signed-in person's own session: not a token, an agent (with or without a user actor), a
    /// service account, a ticket, the platform, or a guest.
    pub(crate) fn person(cx: &Ctx) -> Result<UserId, OutreachError> {
        let p = cx.principal();
        if p.kind != PrincipalKind::Session
            || p.agent.is_some()
            || cx.actor().kind() != ActorKind::User
            || p.role == Role::Guest
        {
            return Err(OutreachError::PrincipalNotAllowed);
        }
        Ok(p.user_id)
    }
}

#[async_trait]
impl OutreachService for Service {
    async fn send(
        &self,
        cx: &Ctx,
        idempotency_key: &str,
        body: OutreachSendBody,
    ) -> Result<SendOutcome, OutreachError> {
        self.send_in(cx, idempotency_key, body).await
    }

    async fn list_messages(
        &self,
        cx: &Ctx,
        query: ListMessages,
    ) -> Result<OutreachSendList, OutreachError> {
        self.list_in(cx, query).await
    }

    async fn get_message(&self, cx: &Ctx, id: Uuid) -> Result<OutreachSendRequest, OutreachError> {
        self.get_in(cx, id).await
    }

    async fn list_drafts(
        &self,
        cx: &Ctx,
        query: ListDrafts,
    ) -> Result<OutreachDraftList, OutreachError> {
        self.list_drafts_in(cx, query).await
    }

    async fn get_draft(&self, cx: &Ctx, key: &str) -> Result<OutreachDraft, OutreachError> {
        self.get_draft_in(cx, key).await
    }

    async fn create_draft(
        &self,
        cx: &Ctx,
        command: CreateDraft,
    ) -> Result<OutreachDraftFiled, OutreachError> {
        self.create_in(cx, command).await
    }
}

/// The transaction a Mail write runs in: its own, or the guard of the fence hold it settles
/// under. Committing the held one is a no-op (the hold commits when it is released); rolling it
/// back is also a no-op, so a caller rolls back only before it has written.
pub(crate) enum Work<'a> {
    Own(Box<Tx>),
    Held(tokio::sync::MutexGuard<'a, Tx>),
}

impl std::ops::Deref for Work<'_> {
    type Target = Tx;
    fn deref(&self) -> &Tx {
        match self {
            Work::Own(tx) => tx,
            Work::Held(tx) => tx,
        }
    }
}

impl std::ops::DerefMut for Work<'_> {
    fn deref_mut(&mut self) -> &mut Tx {
        match self {
            Work::Own(tx) => tx,
            Work::Held(tx) => tx,
        }
    }
}

impl Work<'_> {
    pub(crate) async fn commit(self) -> Result<(), wrapt_db::DbError> {
        match self {
            Work::Own(tx) => (*tx).commit().await,
            Work::Held(_) => Ok(()),
        }
    }

    pub(crate) async fn rollback(self) -> Result<(), wrapt_db::DbError> {
        match self {
            Work::Own(tx) => (*tx).rollback().await,
            Work::Held(_) => Ok(()),
        }
    }
}
