//! Names and payloads of the privacy service's events (plan D8). Payloads hold ids, the type,
//! the status and dates, never identifiers.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::time::Timestamp;

use crate::dto::{RequestStatus, RequestType};

/// A request was logged.
pub const REQUEST_OPENED: &str = "privacy.request.opened";
/// A request finished: the handlers are done (informational; resolves the Inbox item).
pub const REQUEST_COMPLETED: &str = "privacy.request.completed";
/// A request reached day 20 and is still open (Inbox).
pub const REQUEST_DUE_SOON: &str = "privacy.request.due_soon";
/// A request reached day 25 with a failed handler (Inbox, severity bad).
pub const REQUEST_AT_RISK: &str = "privacy.request.at_risk";

/// Payload of `privacy.request.opened` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RequestOpenedV1 {
    /// The request.
    #[schemars(with = "String")]
    pub request_id: Uuid,
    /// What is asked.
    pub request_type: RequestType,
    /// Always `received`.
    pub status: RequestStatus,
    /// The deadline.
    #[schemars(with = "String")]
    pub due_at: Timestamp,
}

/// Payload of `privacy.request.completed` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RequestCompletedV1 {
    /// The request.
    #[schemars(with = "String")]
    pub request_id: Uuid,
    /// What was asked.
    pub request_type: RequestType,
    /// Always `completed`.
    pub status: RequestStatus,
    /// The deadline.
    #[schemars(with = "String")]
    pub due_at: Timestamp,
}

/// Payload of `privacy.request.due_soon` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RequestDueSoonV1 {
    /// The request.
    #[schemars(with = "String")]
    pub request_id: Uuid,
    /// What is asked.
    pub request_type: RequestType,
    /// Where it is.
    pub status: RequestStatus,
    /// The deadline.
    #[schemars(with = "String")]
    pub due_at: Timestamp,
    /// Whole days since the request arrived.
    pub days_open: i64,
    /// The active admins to tell (staff ids, never the subject's identifiers). The Inbox
    /// describer addresses one item to each.
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub recipients: Vec<Uuid>,
}

/// Payload of `privacy.request.at_risk` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RequestAtRiskV1 {
    /// The request.
    #[schemars(with = "String")]
    pub request_id: Uuid,
    /// What is asked.
    pub request_type: RequestType,
    /// Where it is.
    pub status: RequestStatus,
    /// The deadline.
    #[schemars(with = "String")]
    pub due_at: Timestamp,
    /// Whole days since the request arrived.
    pub days_open: i64,
    /// How many handlers failed.
    pub failed_tasks: u32,
    /// The active admins to tell (staff ids, never the subject's identifiers).
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub recipients: Vec<Uuid>,
}
