//! Owner authorization (plan D3): the platform's base check on the owner's graph entity, then
//! the owner module's [`AttachmentPolicy`].
//!
//! Nothing here touches graph tables: owners are resolved with [`Graph::resolve_one`] and loaded
//! with [`Graph::entity_acl`] (module, ACL, state, content visibility in one statement). The
//! base rule is [`base_decision`], a pure function the authorization matrix runs.

use std::collections::HashMap;
use std::sync::Arc;

use uuid::Uuid;
use wrapt_authz::{
    Action, Decision, ModuleName, Reason, Resource, Scope, ScopeLevel, Visibility, WriteDecision,
    agent_write_policy, decide,
};
use wrapt_core::Ctx;
use wrapt_core::principal::{DataClassSet, Principal};
use wrapt_core::refs::Ref;
use wrapt_db::Tx;
use wrapt_files_api::{AttachmentAction, AttachmentPolicy, FilesError, Owner, UploadFacts};
use wrapt_graph::{Acl, EntityState, Graph, ResolveState};

use crate::error;

/// The owner policies by module name. A module without an entry accepts no files.
pub type Policies = HashMap<String, Arc<dyn AttachmentPolicy>>;

/// What the base check judges, mapped onto base actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseAction {
    /// Metadata, list, download, upload state: `Action::Read`.
    Read,
    /// Register, refresh, complete: `Action::Write`, and an agent's write policy must apply.
    Upload,
    /// Remove a file: `Action::Delete` (guests and agents cannot).
    Delete,
}

/// The base rule for `action` on an owner `resource`, as a [`Decision`].
///
/// An upload is a write on the owner. For an agent the policy for the owner module's write scope
/// must be `Apply` (`direct`): `review` and `deny` are `Forbidden` until the review gate takes
/// attachment uploads (SV8b).
#[must_use]
pub fn base_decision(p: &Principal, action: BaseAction, resource: &Resource<'_>) -> Decision {
    let base = match action {
        BaseAction::Read => Action::Read,
        BaseAction::Upload => Action::Write,
        BaseAction::Delete => Action::Delete,
    };
    let decision = decide(p, base, resource);
    if decision != Decision::Allow || action != BaseAction::Upload {
        return decision;
    }
    let applies = resource
        .module
        .parse::<ModuleName>()
        .map(|module| {
            let scope = Scope::Module {
                module,
                level: ScopeLevel::Write,
            };
            agent_write_policy(p, scope) == WriteDecision::Apply
        })
        // A module outside the known list has no write scope an agent could hold.
        .unwrap_or_else(|_| p.agent.is_none());
    if applies {
        Decision::Allow
    } else {
        Decision::Forbidden(Reason::Scope)
    }
}

/// An owner the checks passed for.
#[derive(Debug, Clone)]
pub struct LoadedOwner {
    /// The owner as the policy saw it.
    pub owner: Owner,
    /// The owner's entity type (known after a resolution only: uploads).
    pub entity_type: Option<String>,
    /// `Active` or `Archived`.
    pub state: EntityState,
    /// The owner's ACL, for an event's snapshot.
    pub acl: Acl,
    /// Every data class of the owner (a thread carries a set; `acl.data_class` is its first),
    /// for an event's snapshot.
    pub classes: DataClassSet,
}

/// The owner checks of the service.
#[derive(Clone)]
pub struct OwnerAuth {
    graph: Graph,
    policies: Arc<Policies>,
}

impl std::fmt::Debug for OwnerAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OwnerAuth")
            .field("policies", &self.policies.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

fn resource(owner: &Owner) -> Resource<'_> {
    Resource {
        id: owner.id,
        module: &owner.module,
        visibility: owner.visibility,
        acl_principals: &owner.acl_principals,
        data_class: owner.data_class,
    }
}

fn check_base(p: &Principal, action: BaseAction, owner: &Owner) -> Result<(), FilesError> {
    match base_decision(p, action, &resource(owner)) {
        Decision::Allow => Ok(()),
        Decision::NotFound => Err(FilesError::NotFound),
        Decision::Forbidden(_) => Err(FilesError::Forbidden),
    }
}

impl OwnerAuth {
    /// Checks against `graph` with the modules' `policies`.
    #[must_use]
    pub fn new(graph: Graph, policies: Arc<Policies>) -> Self {
        Self { graph, policies }
    }

    /// Holds off a purge of the owner's module, and the removal of the owner, until this
    /// transaction ends: a file saved here is there when the purge looks for files. Once a purge
    /// has begun no file is taken any more. The module takes no lock while it is asked.
    async fn guard(tx: &mut Tx, owner: &Owner) -> Result<(), FilesError> {
        let open: bool = sqlx::query_scalar("SELECT wrapt_api_v1.guard_shared($1, $2)")
            .bind(&owner.module)
            .bind(owner.id)
            .fetch_one(&mut **tx)
            .await
            .map_err(|e| error::internal(&wrapt_db::DbError::from_sqlx(e)))?;
        if open {
            Ok(())
        } else {
            Err(FilesError::Forbidden)
        }
    }

    /// Runs the owner module's policy for `action`. A module without a policy accepts no files.
    ///
    /// # Errors
    /// `Forbidden` without a policy; the policy's own denial otherwise.
    pub async fn policy(
        &self,
        cx: &Ctx,
        owner: &Owner,
        action: AttachmentAction,
    ) -> Result<(), FilesError> {
        let Some(policy) = self.policies.get(&owner.module) else {
            return Err(FilesError::Forbidden);
        };
        policy.authorize(cx, owner, action).await?;
        Ok(())
    }

    async fn load(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        id: Uuid,
        reference: Ref,
    ) -> Result<(Owner, EntityState, Acl, DataClassSet), FilesError> {
        let found = self
            .graph
            .entity_acl(tx, cx.principal(), &[id])
            .await
            .map_err(|e| error::internal(&e))?;
        let entity = found.get(&id).ok_or(FilesError::NotFound)?;
        let owner = Owner {
            id,
            reference,
            module: entity.module.clone(),
            visibility: entity.acl.visibility,
            acl_principals: entity.acl.principals.clone(),
            data_class: entity.acl.data_class,
        };
        Ok((owner, entity.state, entity.acl.clone(), entity.classes))
    }

    /// Resolves `owner_ref` for the caller. `Active`, `Archived` and `Merged` (a loser resolves
    /// to its survivor) proceed; everything else is `NotFound`, identically.
    async fn resolve(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        owner_ref: &Ref,
    ) -> Result<(Uuid, Ref, String), FilesError> {
        let res = self
            .graph
            .resolve_one(tx, cx.principal(), owner_ref)
            .await
            .map_err(|e| error::internal(&e))?;
        match res.state {
            ResolveState::Active | ResolveState::Archived | ResolveState::Merged => {}
            _ => return Err(FilesError::NotFound),
        }
        match (res.id, res.canonical_ref, res.entity_type) {
            (Some(id), Some(canonical), Some(entity_type)) => Ok((id, canonical, entity_type)),
            _ => Err(FilesError::NotFound),
        }
    }

    /// An upload, refresh or completion for the owner `owner_ref`: resolves it (when
    /// `expected_id` is given, the resolution must name that entity), base-checks the write,
    /// refuses an archived owner (`Conflict`) and runs the policy with `facts`.
    ///
    /// # Errors
    /// `NotFound` (unknown, unreadable, deleted), `Forbidden`, `Conflict` (archived), `Invalid`
    /// (the policy's limit), `Unavailable`/`Internal` for the layers below.
    pub async fn for_upload(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        owner_ref: &Ref,
        expected_id: Option<Uuid>,
        facts: UploadFacts,
    ) -> Result<LoadedOwner, FilesError> {
        let (id, canonical, entity_type) = self.resolve(tx, cx, owner_ref).await?;
        if expected_id.is_some_and(|expected| expected != id) {
            return Err(FilesError::NotFound);
        }
        let (owner, state, acl, classes) = self.load(tx, cx, id, canonical).await?;
        check_base(cx.principal(), BaseAction::Upload, &owner)?;
        if state == EntityState::Archived {
            return Err(FilesError::Conflict(
                "the owner is archived and accepts no new files".to_owned(),
            ));
        }
        Self::guard(tx, &owner).await?;
        self.policy(cx, &owner, AttachmentAction::Upload(facts))
            .await?;
        // The owner's row is held `FOR SHARE` to the end of the caller's transaction, after the
        // policy has answered: a removal of the owner (`delete`, `purge`, `erase`) locks it
        // `FOR UPDATE`, so it either waits for this registration to commit or is seen here. No
        // file can be registered under a removed owner after its module scanned for files.
        match self
            .graph
            .share_entity_row(tx, id)
            .await
            .map_err(|e| error::internal(&e))?
        {
            Some(EntityState::Active | EntityState::Archived) => {}
            _ => return Err(FilesError::NotFound),
        }
        Ok(LoadedOwner {
            owner,
            entity_type: Some(entity_type),
            state,
            acl,
            classes,
        })
    }

    /// A server-side ingest for the owner `owner_ref`, called by the system: resolves the owner
    /// (active, archived or merged) and loads its ACL. No base check and no owner policy: the
    /// caller is the system, and the owner module is the one calling.
    ///
    /// # Errors
    /// `NotFound` (unknown, deleted, purged), `Unavailable`/`Internal` for the layers below.
    pub async fn for_ingest(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        owner_ref: &Ref,
    ) -> Result<LoadedOwner, FilesError> {
        let (id, canonical, entity_type) = self.resolve(tx, cx, owner_ref).await?;
        let (owner, state, acl, classes) = self.load(tx, cx, id, canonical).await?;
        Self::guard(tx, &owner).await?;
        Ok(LoadedOwner {
            owner,
            entity_type: Some(entity_type),
            state,
            acl,
            classes,
        })
    }

    /// A read or delete for a file whose row names `owner_id` and `owner_ref`: loads the owner
    /// with the caller's visibility, base-checks and runs the policy. An owner that became
    /// unreadable is `NotFound`.
    ///
    /// # Errors
    /// As [`OwnerAuth::for_upload`], except `Conflict`.
    pub async fn for_existing(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        owner_id: Uuid,
        owner_ref: &Ref,
        action: AttachmentAction,
    ) -> Result<LoadedOwner, FilesError> {
        let base = match &action {
            AttachmentAction::Read => BaseAction::Read,
            AttachmentAction::Delete => BaseAction::Delete,
            AttachmentAction::Upload(_) => BaseAction::Upload,
        };
        let (owner, state, acl, classes) = self.load(tx, cx, owner_id, owner_ref.clone()).await?;
        check_base(cx.principal(), base, &owner)?;
        self.policy(cx, &owner, action).await?;
        Ok(LoadedOwner {
            owner,
            entity_type: None,
            state,
            acl,
            classes,
        })
    }

    /// The owner of a listing by reference: resolved like an upload target (an archived owner's
    /// files can be listed), base-checked for reading, policy `Read`.
    ///
    /// # Errors
    /// As [`OwnerAuth::for_existing`].
    pub async fn for_list(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        owner_ref: &Ref,
    ) -> Result<LoadedOwner, FilesError> {
        let (id, canonical, entity_type) = self.resolve(tx, cx, owner_ref).await?;
        let (owner, state, acl, classes) = self.load(tx, cx, id, canonical).await?;
        check_base(cx.principal(), BaseAction::Read, &owner)?;
        self.policy(cx, &owner, AttachmentAction::Read).await?;
        Ok(LoadedOwner {
            owner,
            entity_type: Some(entity_type),
            state,
            acl,
            classes,
        })
    }
}

/// `wrapt_authz::Visibility` as the events crate's.
#[must_use]
pub fn event_visibility(v: Visibility) -> wrapt_events::Visibility {
    match v {
        Visibility::Org => wrapt_events::Visibility::Org,
        Visibility::Restricted => wrapt_events::Visibility::Restricted,
    }
}
