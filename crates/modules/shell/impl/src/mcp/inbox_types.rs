//! Shell-owned notices raised through `inbox.notify` (SHL-FR-111).

use crate::ShellRegistryBuilder;
use async_trait::async_trait;
use std::sync::Arc;
use wrapt_core::Ctx;
use wrapt_shell_api::{
    Channel, ConditionCheck, ConditionItem, InboxClass, InboxTypeSpec, Lifecycle, Severity,
};

pub(crate) const FYI: &str = "inbox.agent_fyi";
pub(crate) const DECISION: &str = "inbox.agent_decision";

pub(crate) fn register(builder: ShellRegistryBuilder) -> ShellRegistryBuilder {
    builder
        .inbox_type(InboxTypeSpec {
            id: FYI,
            class: InboxClass::Alert,
            severity: Severity::Info,
            lifecycle: Lifecycle::Event,
            group_key: Some("inbox.agent_fyi:{source}:{subject}"),
            default_channels: &[Channel::InApp, Channel::EmailDigest],
            resolve_on: &[],
            rate_limit_per_hour: 20,
            done_allowed: true,
        })
        .inbox_type(InboxTypeSpec {
            id: DECISION,
            class: InboxClass::DecisionDue,
            severity: Severity::Info,
            lifecycle: Lifecycle::Condition,
            group_key: Some("inbox.agent_decision:{source}:{subject}"),
            default_channels: &[Channel::InApp, Channel::EmailDigest],
            resolve_on: &[],
            rate_limit_per_hour: 20,
            done_allowed: false,
        })
        .condition(DECISION, Arc::new(OutstandingDecision))
}

// Only the producer knows when a decision is no longer needed. Snoozing must not resolve it.
struct OutstandingDecision;
#[async_trait]
impl ConditionCheck for OutstandingDecision {
    async fn still_true(&self, _: &Ctx, _: &ConditionItem) -> bool {
        true
    }
}
