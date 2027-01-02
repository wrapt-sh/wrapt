//! The shell contract (ADR-0090, C8 and C14): proposals, Inbox types, comments, events and time zones.
//! Modules implement [`ApplyHandler`], [`InboxDescriber`] and [`ConditionCheck`] against this
//! crate alone (ADR-0002).

#![warn(missing_docs)]

mod comments;
mod error;
pub mod events;
mod inbox;
mod names;
pub mod proposals;
mod views;
pub mod wire;
mod zones;

pub use comments::{
    Comment, CommentAnchor, CommentCounts, CommentId, CommentPage, CommentPolicy, CommentService,
    NewComment, RemoteCommentCounts, RemoteCommentPolicy, serve_comment_counts,
    serve_comment_policy,
};
pub use error::ShellError;
pub use inbox::{
    ConditionCheck, ConditionItem, EventView, InboxDescriber, InboxDraft, InboxEvent, InboxItemId,
    InboxService, InboxTypeSpec, RaiseKind, RaiseOutcome, Raised, RemoteInboxService,
    serve_inbox_service,
};
pub use names::{
    Channel, DiffValueType, InboxClass, ItemState, Lifecycle, Operation, ParseNameError,
    PrimaryAction, ProposalClass, ProposalState, RejectReason, Severity,
};
pub use proposals::{
    Applied, AppliedSummary, ApplyCall, ApplyError, ApplyHandler, Attempt, DiffDoc, DiffField,
    DiffRow, DiffSender, DiffSource, GateOutcome, PolicyFloor, Proposal, ProposalAcl,
    ProposalDecision, ProposalDraft, ProposalError, ProposalId, ProposalService, ProposalSource,
    ProposalTransition, ProposalView, RemoteProposalService, RevertCall, Reverted, SentApplyCall,
    SentRevertCall, SettleError, Settled, Submitted, Target, Validated, serve_proposal_service,
};
pub use views::{RemoteSavedViewReader, SavedView, SavedViewReader, serve_saved_view_reader};
pub use zones::{RemoteTimeZones, TimeZones, serve_time_zones};

/// Module short names the shell uses for events, scopes and REST (ADR-0090 "Names and states").
pub mod module_names {
    /// Inbox items.
    pub const INBOX: &str = "inbox";
    /// Comments.
    pub const COMMENTS: &str = "comments";
    /// Proposals and their review queue.
    pub const REVIEW: &str = "review";
}
