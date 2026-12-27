//! Payload of the private preview discovery event, consumed by Threads.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Visibility in a preview event's Threads ACL snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreviewVisibility {
    /// Visible throughout the organisation.
    Org,
    /// Restricted to listed principals.
    Restricted,
}

/// An event ACL, mirroring `ThreadAcl` without changing the access contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreviewAcl {
    /// `org` or `restricted`, as in the Threads ACL.
    pub visibility: PreviewVisibility,
    /// The principals allowed to read the thread.
    #[schemars(with = "Vec<String>")]
    pub principals: Vec<Uuid>,
    /// The thread's optional data class.
    pub data_class: Option<String>,
}

/// `console.preview.opened` version 1: one new port per machine incarnation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreviewOpenedV1 {
    /// Canonical thread key.
    pub thread_key: String,
    /// Non-system listening port.
    pub port: u16,
    /// Private preview URL.
    pub url: String,
    /// Threads' ACL snapshot at discovery.
    pub acl: PreviewAcl,
}
