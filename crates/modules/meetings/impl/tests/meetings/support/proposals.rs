//! A stand-in for the shell's proposal gate (C8): records the drafts Meetings submits and answers
//! as scripted. The real gate is covered through the assembled app (`mcp_meetings.rs`).
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Mutex;

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_core::refs::HumanKey;
use wrapt_shell_api::{
    GateOutcome, Proposal, ProposalDraft, ProposalService, ShellError, Submitted,
};

#[derive(Default)]
pub struct FakeProposals {
    /// Every draft the gate was given, with whether the caller was an agent.
    pub drafts: Mutex<Vec<(ProposalDraft, bool)>>,
    /// The next answer; `Proposed(PC-1)` when none is scripted.
    pub next: Mutex<Option<GateOutcome>>,
}

impl FakeProposals {
    pub fn only_draft(&self) -> ProposalDraft {
        let drafts = self.drafts.lock().unwrap();
        assert_eq!(drafts.len(), 1, "{drafts:?}");
        drafts[0].0.clone()
    }
}

#[async_trait]
impl ProposalService for FakeProposals {
    async fn submit(&self, _cx: &Ctx, _draft: ProposalDraft) -> Result<Submitted, ShellError> {
        Err(ShellError::Unavailable("not scripted".into()))
    }

    async fn gate(&self, cx: &Ctx, draft: ProposalDraft) -> Result<GateOutcome, ShellError> {
        let agent = cx.principal().kind == wrapt_core::principal::PrincipalKind::Agent;
        self.drafts.lock().unwrap().push((draft, agent));
        Ok(self
            .next
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| GateOutcome::Proposed("PC-1".parse::<HumanKey>().unwrap())))
    }

    async fn get(&self, _cx: &Ctx, _key: &HumanKey) -> Result<Proposal, ShellError> {
        Err(ShellError::NotFound)
    }
}
