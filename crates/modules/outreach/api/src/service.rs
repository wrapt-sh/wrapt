//! The Outreach service boundary. Every method takes the caller's context and authorizes itself;
//! the REST layer, the MCP tools, the `outreach.send` apply handler and the sweeper call it.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::Ctx;

use crate::{
    CreateDraft, DraftStatus, OutreachDraft, OutreachDraftFiled, OutreachDraftList, OutreachError,
    OutreachSendBody, OutreachSendList, OutreachSendRequest, SourceKind,
};

/// The result of a send: the request, and whether it was claimed now (`201`) or is a replay
/// (`200`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendOutcome {
    /// The send request.
    pub request: OutreachSendRequest,
    /// True when the same key had already been claimed.
    pub replayed: bool,
}

/// `GET /outreach/messages` filters.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ListMessages {
    /// Only requests written from this kind of source.
    pub source_kind: Option<SourceKind>,
    /// Only requests written from this source reference.
    pub source_ref: Option<String>,
    /// Page size, 1 to 200; the default is 50.
    pub limit: Option<u32>,
    /// The continuation token of the previous page.
    pub cursor: Option<String>,
    /// Administrators only: every sender's requests (audited).
    pub all: bool,
}

/// `GET /outreach/drafts` filters.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ListDrafts {
    /// Only drafts in this status.
    pub status: Option<DraftStatus>,
    /// Page size, 1 to 200; the default is 50.
    pub limit: Option<u32>,
    /// The continuation token of the previous page.
    pub cursor: Option<String>,
}

/// The Outreach service. Every call can return `Disabled` (kill switch) or `Unavailable`
/// (dependency), except where noted. Missing and unreadable rows have the same `NotFound`.
#[wrapt_core::contract]
#[async_trait]
pub trait OutreachService: Send + Sync {
    /// A person's Send click. Only a signed-in person's session may call it: a token, agent or
    /// service principal, with or without a user actor, and a guest are `PrincipalNotAllowed`.
    /// `idempotency_key` is the client's `Idempotency-Key`; the stored key is derived from it and
    /// the sender.
    ///
    /// # Errors
    /// `PrincipalNotAllowed`, `Invalid` (the [`crate::codes`]), `NotFound` (a source or subject
    /// the person cannot read), `MailNotEnabled`, `ReconnectNeeded`, `InFlight`,
    /// `IdempotencyKeyReused`, `Disabled`.
    async fn send(
        &self,
        cx: &Ctx,
        idempotency_key: &str,
        body: OutreachSendBody,
    ) -> Result<SendOutcome, OutreachError>;

    /// The caller's own send requests, newest first; administrators may pass `all`.
    ///
    /// # Errors
    /// `Forbidden` (`all` without administrator rights), `Invalid`, `Disabled`.
    async fn list_messages(
        &self,
        cx: &Ctx,
        query: ListMessages,
    ) -> Result<OutreachSendList, OutreachError>;

    /// One send request: the sender's, or an administrator's.
    ///
    /// # Errors
    /// `NotFound`, `Disabled`.
    async fn get_message(&self, cx: &Ctx, id: Uuid) -> Result<OutreachSendRequest, OutreachError>;

    /// The drafts the caller may read, newest first.
    ///
    /// # Errors
    /// `Invalid`, `Disabled`.
    async fn list_drafts(
        &self,
        cx: &Ctx,
        query: ListDrafts,
    ) -> Result<OutreachDraftList, OutreachError>;

    /// One draft by key (`MD-12`) or id: the on-behalf-of person, administrators and readers of
    /// the source.
    ///
    /// # Errors
    /// `NotFound`, `Disabled`.
    async fn get_draft(&self, cx: &Ctx, key: &str) -> Result<OutreachDraft, OutreachError>;

    /// The `outreach.draft` tool: stores a draft and files a review proposal of kind
    /// `outreach.send`; nothing is sent. Agents only name their accountable user as
    /// `on_behalf_of`.
    ///
    /// # Errors
    /// `Forbidden`, `Invalid`, `NotFound`, `IdempotencyKeyReused`, `Disabled`, `Unavailable`.
    async fn create_draft(
        &self,
        cx: &Ctx,
        command: CreateDraft,
    ) -> Result<OutreachDraftFiled, OutreachError>;
}
