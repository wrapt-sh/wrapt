//! The owner seam (plan D3): the module that owns an entity decides, after the platform's base
//! check passed, whether a file may be read, uploaded or deleted. A policy can only narrow the
//! base check. A module that registers no policy accepts no files.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::Ctx;
use wrapt_core::principal::DataClass;
use wrapt_core::refs::Ref;

use crate::dto::Purpose;
use crate::error::PolicyDenial;

/// What the caller wants to do with a file of an owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentAction {
    /// Read metadata, list or download.
    Read,
    /// Register, refresh or complete an upload.
    Upload(UploadFacts),
    /// Remove a file.
    Delete,
}

/// The facts of an upload a policy judges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadFacts {
    /// Why the file is uploaded.
    pub purpose: Purpose,
    /// The size in bytes: declared at register and refresh, measured at complete.
    pub size: u64,
    /// The content type: declared at register and refresh, sniffed at complete.
    pub content_type: String,
    /// The sanitised file name.
    pub filename: String,
    /// `true` at complete, when `size` and `content_type` were verified against the bytes.
    pub verified: bool,
}

/// The owner entity as the base check loaded it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    /// The entity id (`graph.entity.id`).
    pub id: Uuid,
    /// The entity's reference.
    pub reference: Ref,
    /// The owning module's name.
    pub module: String,
    /// Who can see the entity.
    pub visibility: Visibility,
    /// The ACL's principals.
    pub acl_principals: Vec<Uuid>,
    /// The entity's data class, if any.
    pub data_class: Option<DataClass>,
}

/// Implemented by the module that owns the entities files attach to.
#[wrapt_core::contract(remote = "files-policy")]
#[async_trait]
pub trait AttachmentPolicy: Send + Sync {
    /// Runs after the base check passed; may only narrow it. `NotFound`, `Forbidden`,
    /// `Invalid { pointer, message }` and `Unavailable` map to 404, 403, 422 `validation_failed`
    /// and 503.
    async fn authorize(
        &self,
        cx: &Ctx,
        owner: &Owner,
        action: AttachmentAction,
    ) -> Result<(), PolicyDenial>;
}

/// The policies of all modules. Those of installed plugins come and go.
#[wrapt_core::contract(in_process = "it finds the policies; the calls go to the policy")]
pub trait AttachmentPolicies: Send + Sync {
    /// The policy of `module`. A module without one accepts no files.
    fn policy_of(&self, module: &str) -> Option<Arc<dyn AttachmentPolicy>>;
}

impl AttachmentPolicies for HashMap<String, Arc<dyn AttachmentPolicy>> {
    fn policy_of(&self, module: &str) -> Option<Arc<dyn AttachmentPolicy>> {
        self.get(module).cloned()
    }
}

/// The policy of a module whose permissions are exactly the base rule: accepts everything.
#[derive(Debug, Clone, Copy, Default)]
pub struct BaseRules;

#[async_trait]
impl AttachmentPolicy for BaseRules {
    async fn authorize(
        &self,
        _cx: &Ctx,
        _owner: &Owner,
        _action: AttachmentAction,
    ) -> Result<(), PolicyDenial> {
        Ok(())
    }
}
