//! Payloads of the service's events (plan D10). The subject of both is the owner entity, so the
//! change feed delivers them as updates of the owner.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::dto::Purpose;

/// Payload of `files.file.uploaded` (version 1): a snapshot of the published file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileUploadedV1 {
    /// The file id.
    #[schemars(with = "String")]
    pub file_id: Uuid,
    /// The reference of the owner entity.
    pub owner_ref: String,
    /// Why the file exists.
    pub purpose: Purpose,
    /// The file name.
    pub filename: String,
    /// The sniffed content type.
    pub content_type: String,
    /// The size in bytes.
    pub size_bytes: u64,
}

/// Payload of `files.file.removed` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileRemovedV1 {
    /// The file id.
    #[schemars(with = "String")]
    pub file_id: Uuid,
    /// The reference of the owner entity.
    pub owner_ref: String,
    /// The file name.
    pub filename: String,
}
