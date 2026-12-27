//! The audit hook (ADR-0012 item 9, ADR-0018): one record per call, never with values.
//!
//! The gateway owns no schema and no audit grants, so it hands each call to an [`McpAuditSink`].
//! The default sink, [`TracingAudit`], logs; the composition root wires a sink over
//! `wrapt_events::audit`.

use std::fmt;

use serde_json::Value;
use sha2::{Digest, Sha256};
use wrapt_core::Actor;
use wrapt_core::id::{RequestId, UserId};
use wrapt_core::refs::Ref;

/// How a call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuditOutcome {
    /// A read succeeded.
    Ok,
    /// A write was applied.
    Applied,
    /// A write was proposed for review.
    Proposed,
    /// A write was only recorded.
    Recorded,
    /// The call was refused: unknown or hidden tool, missing data class, rate limit, a policy.
    Denied,
    /// The call failed: invalid arguments, a tool error, a panic, a timeout.
    Error,
}

impl AuditOutcome {
    /// The audit name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Applied => "applied",
            Self::Proposed => "proposed",
            Self::Recorded => "recorded",
            Self::Denied => "denied",
            Self::Error => "error",
        }
    }
}

/// One call. Argument and result values are never part of it: the top-level argument names, the
/// SHA-256 of the canonical arguments and the size of the result are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallRecord {
    /// Who acted.
    pub actor: Actor,
    /// The accountable user.
    pub on_behalf_of: UserId,
    /// For an agent, the thread or loop run.
    pub subject: Option<Ref>,
    /// The request id.
    pub request_id: RequestId,
    /// The tool's doc name, or `<unknown>` for a tool the caller may not call.
    pub tool: String,
    /// The top-level argument names, sorted.
    pub arg_keys: Vec<String>,
    /// Lowercase hex SHA-256 of the canonical (sorted-key, compact) arguments.
    pub args_sha256: String,
    /// How the call ended.
    pub outcome: AuditOutcome,
    /// The characters of the compact result JSON (0 for an error without a result).
    pub result_chars: usize,
    /// Wall time of the call in milliseconds.
    pub latency_ms: u64,
}

/// Receives one [`CallRecord`] per tool call. Implementations must not block.
pub trait McpAuditSink: Send + Sync + fmt::Debug {
    /// Records a call.
    fn record(&self, record: CallRecord);
}

/// The default sink: one `tracing` event per call with the record's fields.
#[derive(Debug, Clone, Copy, Default)]
pub struct TracingAudit;

impl McpAuditSink for TracingAudit {
    fn record(&self, record: CallRecord) {
        tracing::info!(
            target: "wrapt_mcp::audit",
            tool = %record.tool,
            actor = record.actor.kind().as_str(),
            on_behalf_of = %record.on_behalf_of,
            subject = record.subject.as_ref().map(ToString::to_string).as_deref(),
            outcome = record.outcome.as_str(),
            arg_keys = %record.arg_keys.join(","),
            args_sha256 = %record.args_sha256,
            result_chars = record.result_chars,
            latency_ms = record.latency_ms,
            "mcp tool call"
        );
    }
}

fn canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                canonical(&map[key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// Lowercase hex SHA-256 of the canonical JSON of `args` (keys sorted at every level).
#[must_use]
pub fn args_hash(args: &Value) -> String {
    use std::fmt::Write as _;
    let mut text = String::new();
    canonical(args, &mut text);
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().fold(String::with_capacity(64), |mut acc, b| {
        let _ = write!(acc, "{b:02x}");
        acc
    })
}

/// The top-level argument names, sorted.
#[must_use]
pub fn arg_keys(args: &Value) -> Vec<String> {
    let mut keys: Vec<String> = args
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    keys
}
