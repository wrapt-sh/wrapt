//! The owner seam (plan D3): the module that owns an entity decides, after the platform's base
//! check passed, whether a file may be read, uploaded or deleted. A policy can only narrow the
//! base check. A module that registers no policy accepts no files.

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
#[wrapt_core::contract]
#[async_trait]
pub trait AttachmentPolicy: Send + Sync {
    /// Runs after the base check passed; may only narrow it. `NotFound`, `Forbidden` and
    /// `Invalid { pointer, message }` map to 404, 403 and 422 `validation_failed`.
    async fn authorize(
        &self,
        cx: &Ctx,
        owner: &Owner,
        action: AttachmentAction,
    ) -> Result<(), PolicyDenial>;

    /// [`authorize`](Self::authorize) inside the Files call's own transaction, passed type-erased
    /// (this contract crate has no database dependency; the platform's `wrapt_db::Tx` is the
    /// concrete type). A module that must not change while a file operation is in flight, such as
    /// one that purges its data, takes a lock in `tx`: it then lasts until the Files transaction
    /// commits, after the file row is written. The default ignores the transaction.
    #[in_process = "works in the caller's transaction, and its locks last as long as that"]
    async fn authorize_in(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        cx: &Ctx,
        owner: &Owner,
        action: AttachmentAction,
    ) -> Result<(), PolicyDenial> {
        let _ = tx;
        self.authorize(cx, owner, action).await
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
