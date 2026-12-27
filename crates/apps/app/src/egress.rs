//! The composite egress directory (AG3 plan D8): every module that owns sandboxes registers an
//! [`EgressDirectory`] with [`AppBuilder::egress_directory`](crate::AppBuilder::egress_directory),
//! and the core talks to the one composite built from them.
//!
//! * [`sandboxes`](EgressDirectory::sandboxes) is the union, in registration order. A provider
//!   that fails fails the whole answer: the egress tier then keeps its last snapshot instead of
//!   dropping the sandboxes of the provider that was down.
//! * [`policy_for_subject`](EgressDirectory::policy_for_subject) asks the providers in order and
//!   returns the first policy; a provider that fails before one answered fails the lookup (the
//!   caller must not take "nobody owns it" from a provider that could not say).
//! * [`record_denials`](EgressDirectory::record_denials) goes to every provider, even after one
//!   fails; the first error is returned.
//! * With no provider the directory is empty, so nothing is allowed (fail closed).

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};
use wrapt_core::Ctx;
use wrapt_egress_api::internal::{EgressDenial, EgressRecord, SandboxEgress, Verdict};
use wrapt_egress_api::{DirectoryError, EffectivePolicy, EgressDirectory};
use wrapt_events::audit::{AuditCategory, AuditDraft, AuditOutcome, AuditWriter, check_details};
use wrapt_mcp::FetchRecorder;

/// The providers behind one [`EgressDirectory`].
#[derive(Clone, Default)]
pub struct CompositeEgressDirectory {
    providers: Vec<Arc<dyn EgressDirectory>>,
}

impl std::fmt::Debug for CompositeEgressDirectory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompositeEgressDirectory")
            .field("providers", &self.providers.len())
            .finish()
    }
}

impl CompositeEgressDirectory {
    /// A composite over `providers`, in the order given.
    #[must_use]
    pub fn new(providers: Vec<Arc<dyn EgressDirectory>>) -> Self {
        Self { providers }
    }

    /// How many providers are registered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.providers.len()
    }

    /// Whether no provider is registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }
}

#[async_trait]
impl EgressDirectory for CompositeEgressDirectory {
    async fn sandboxes(&self, cx: &Ctx) -> Result<Vec<SandboxEgress>, DirectoryError> {
        let mut all = Vec::new();
        for provider in &self.providers {
            all.extend(provider.sandboxes(cx).await?);
        }
        Ok(all)
    }

    async fn policy_for_subject(
        &self,
        cx: &Ctx,
        subject: &str,
    ) -> Result<Option<EffectivePolicy>, DirectoryError> {
        for provider in &self.providers {
            if let Some(policy) = provider.policy_for_subject(cx, subject).await? {
                return Ok(Some(policy));
            }
        }
        Ok(None)
    }

    async fn record_denials(
        &self,
        cx: &Ctx,
        denials: &[EgressDenial],
    ) -> Result<(), DirectoryError> {
        let mut first = None;
        for provider in &self.providers {
            if let Err(error) = provider.record_denials(cx, denials).await {
                first.get_or_insert(error);
            }
        }
        first.map_or(Ok(()), Err)
    }
}

// ---------------------------------------------------------------- audit rows

/// The audit action of a record's channel.
const fn action(record: &EgressRecord) -> &'static str {
    use wrapt_egress_api::internal::Channel;
    match record.channel {
        Channel::Connect => "egress.connect",
        Channel::Http => "egress.http",
        Channel::Credential | Channel::Mcp => "egress.inject",
        Channel::Fetch => "egress.fetch",
    }
}

/// The first 128 bits of the SHA-256 of `text`, as 32 hex characters (which the audit gate reads
/// as a benign identifier).
fn digest(text: &str) -> String {
    use std::fmt::Write as _;
    Sha256::digest(text.as_bytes())[..16]
        .iter()
        .fold(String::new(), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

/// Puts `text` under `key`, or, when the audit content gate would refuse it (an email address, a
/// URL or a phone number in a client-chosen host name, or too long a name), its digest and length.
fn put_text(details: &mut Map<String, Value>, key: &str, text: &str) {
    if check_details(&json!({ key: text })).is_ok() {
        details.insert(key.to_owned(), json!(text));
    } else {
        details.insert(format!("{key}_sha256_128"), json!(digest(text)));
        details.insert(format!("{key}_chars"), json!(text.chars().count()));
    }
}

/// The audit row of one record: the sandbox, subject, channel, host, port, decision, reason, bytes
/// and duration, never a path, a header or a credential.
pub(crate) fn audit_draft(record: &EgressRecord) -> AuditDraft {
    let mut details = Map::new();
    put_text(&mut details, "sandbox", &record.sandbox);
    put_text(&mut details, "subject", &record.subject);
    details.insert("channel".to_owned(), json!(record.channel.as_str()));
    put_text(&mut details, "host", &record.host);
    details.insert("port".to_owned(), json!(record.port));
    let (decision, outcome) = match record.decision {
        Verdict::Allow => ("allow", AuditOutcome::Success),
        Verdict::Deny => ("deny", AuditOutcome::Denied),
    };
    details.insert("decision".to_owned(), json!(decision));
    if let Some(reason) = &record.reason {
        put_text(&mut details, "reason", reason);
    }
    details.insert("bytes_up".to_owned(), json!(record.bytes_up));
    details.insert("bytes_down".to_owned(), json!(record.bytes_down));
    details.insert("duration_ms".to_owned(), json!(record.duration_ms));
    AuditDraft::new(AuditCategory::Security, action(record), outcome)
        .details(Value::Object(details))
}

/// The audit sink of `internet.fetch` (AG3 plan D13): one platform audit row per fetch, allowed or
/// denied, in the shape of the sandbox proxy's records (channel `fetch`, written by
/// [`audit_draft`]) and attributed to the calling agent, since the fetch runs in the core. The
/// write is asynchronous and never blocks the call.
#[derive(Debug, Clone)]
pub struct FetchAudit {
    writer: Arc<AuditWriter>,
}

impl FetchAudit {
    /// A sink over `writer`.
    #[must_use]
    pub fn new(writer: Arc<AuditWriter>) -> Self {
        Self { writer }
    }
}

impl FetchRecorder for FetchAudit {
    fn record(&self, cx: &Ctx, record: EgressRecord) {
        self.writer.record_async(cx, audit_draft(&record));
    }
}
