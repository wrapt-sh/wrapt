//! Start-up initialization (plan decision 7), run in the app's seed phase after every module is
//! registered. Both passes are idempotent and safe to run on every start.

use async_trait::async_trait;
use serde_json::json;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_events::AuditCategory;
use wrapt_identity::Identity;
use wrapt_projects_api::events::PROJECT_UPDATED;
use wrapt_projects_api::rules::currency_ok;
use wrapt_projects_api::{
    DEFAULT_PROJECT_ID, FirstProjectCurrencySource, ProjectUpdatedV1, ProjectsError,
};

use crate::audit;
use crate::error::{internal, sqlx_err};
use crate::events::emit;
use crate::repo;
use crate::service::Projects;

/// Where the users of the workspace come from (identity's public API).
#[async_trait]
pub trait UserSource: Send + Sync {
    /// Every user except the system user, with the workspace role.
    ///
    /// # Errors
    /// A failure to list them.
    async fn all_users(&self) -> Result<Vec<(UserId, Role)>, String>;
}

/// [`UserSource`] over identity's `list_users`.
pub struct IdentityUsers {
    identity: Identity,
    clock: std::sync::Arc<dyn wrapt_core::Clock>,
}

impl IdentityUsers {
    /// A source over `identity`.
    #[must_use]
    pub fn new(identity: Identity, clock: std::sync::Arc<dyn wrapt_core::Clock>) -> Self {
        Self { identity, clock }
    }
}

#[async_trait]
impl UserSource for IdentityUsers {
    async fn all_users(&self) -> Result<Vec<(UserId, Role)>, String> {
        let cx = Ctx::system("projects.startup", self.clock.clone());
        let mut out = Vec::new();
        let mut after = None;
        loop {
            let page = self
                .identity
                .list_users(&cx, after, 200)
                .await
                .map_err(|e| e.to_string())?;
            out.extend(page.users.iter().map(|u| (u.id, u.role)));
            match page.next {
                Some(next) => after = Some(next),
                None => return Ok(out),
            }
        }
    }
}

/// The workspace role of one user (identity's public API), for the guest ceiling (ADR-0009).
#[async_trait]
pub trait WorkspaceRoles: Send + Sync {
    /// The user's workspace role, `None` when there is no such user.
    ///
    /// # Errors
    /// A failure to look it up.
    async fn role_of(&self, user: UserId) -> Result<Option<Role>, String>;
}

#[async_trait]
impl WorkspaceRoles for IdentityUsers {
    async fn role_of(&self, user: UserId) -> Result<Option<Role>, String> {
        self.identity
            .user(user)
            .await
            .map(|u| u.map(|u| u.role))
            .map_err(|e| e.to_string())
    }
}

/// What the currency initialization did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CurrencyInit {
    /// It had run before (or an admin chose a currency): nothing changed.
    AlreadyDone,
    /// The currency was set and the flag recorded.
    Initialized {
        /// The currency Default now has.
        currency: String,
    },
}

impl Projects {
    /// Writes a `projects.member` row for every existing user into Default (workspace admins as
    /// project `admin`), once: only while isolation is off and `members_initialized` is false.
    /// Returns how many members were written.
    ///
    /// # Errors
    /// A failure to list users or write.
    pub async fn ensure_default_members(
        &self,
        cx: &Ctx,
        users: &dyn UserSource,
    ) -> Result<u64, ProjectsError> {
        if self.isolation_on() {
            return Ok(0);
        }
        let mut tx = self.begin(cx).await?;
        let row = repo::project_by_id(&mut tx, DEFAULT_PROJECT_ID, true)
            .await
            .map_err(sqlx_err)?
            .ok_or(ProjectsError::NotFound)?;
        if row.members_initialized {
            tx.rollback().await.map_err(|e| crate::error::db(&e))?;
            return Ok(0);
        }
        let list = users.all_users().await.map_err(|e| internal(&e))?;
        let ids: Vec<_> = list.iter().map(|(u, _)| u.as_uuid()).collect();
        let roles: Vec<String> = list
            .iter()
            .map(|(_, r)| if *r == Role::Admin { "admin" } else { "member" }.to_owned())
            .collect();
        let now = cx.now();
        let written = repo::insert_members_bulk(&mut tx, DEFAULT_PROJECT_ID, &ids, &roles, now)
            .await
            .map_err(sqlx_err)?;
        repo::mark_members_initialized(&mut tx, DEFAULT_PROJECT_ID, now)
            .await
            .map_err(sqlx_err)?;
        audit::record(
            &mut tx,
            cx,
            AuditCategory::DomainWrite,
            "projects.members.initialize",
            DEFAULT_PROJECT_ID,
            json!({"project_id": DEFAULT_PROJECT_ID.to_string(), "written": written}),
        )
        .await?;
        tx.commit().await.map_err(|e| crate::error::db(&e))?;
        Ok(written)
    }

    /// Sets Default's currency from Campaigns' stored currency (`USD` when none) if the CRM holds
    /// no deal amount, persists it and records the flag; stored CRM amounts stop start-up (fail
    /// closed: stored amounts are never relabelled silently).
    ///
    /// # Errors
    /// [`ProjectsError::CrmAmountsBeforeCurrency`], or a failure to read or write.
    pub async fn initialize_first_project_currency(
        &self,
        cx: &Ctx,
        source: &dyn FirstProjectCurrencySource,
    ) -> Result<CurrencyInit, ProjectsError> {
        let mut tx = self.begin(cx).await?;
        let row = repo::project_by_id(&mut tx, DEFAULT_PROJECT_ID, true)
            .await
            .map_err(sqlx_err)?
            .ok_or(ProjectsError::NotFound)?;
        if row.currency_initialized {
            tx.rollback().await.map_err(|e| crate::error::db(&e))?;
            return Ok(CurrencyInit::AlreadyDone);
        }
        let expected = source
            .campaigns_currency()
            .await
            .map_err(|e| internal(&e))?
            .unwrap_or_else(|| "USD".to_owned());
        if !currency_ok(&expected) {
            return Err(internal(
                &"the stored campaigns currency is not a currency code",
            ));
        }
        if source.crm_holds_amounts().await.map_err(|e| internal(&e))? {
            return Err(ProjectsError::CrmAmountsBeforeCurrency);
        }
        let updated = repo::set_currency(&mut tx, DEFAULT_PROJECT_ID, &expected, cx.now())
            .await
            .map_err(sqlx_err)?;
        if updated.currency != row.currency {
            emit(
                &self.inner.deps.events,
                &mut tx,
                PROJECT_UPDATED,
                DEFAULT_PROJECT_ID,
                Some(updated.version()),
                &ProjectUpdatedV1 {
                    project_id: DEFAULT_PROJECT_ID,
                    slug: updated.slug.clone(),
                    changed: vec!["currency".to_owned()],
                },
            )
            .await?;
        }
        audit::record(
            &mut tx,
            cx,
            AuditCategory::DomainWrite,
            "projects.currency.initialize",
            DEFAULT_PROJECT_ID,
            json!({"project_id": DEFAULT_PROJECT_ID.to_string(), "currency": expected}),
        )
        .await?;
        tx.commit().await.map_err(|e| crate::error::db(&e))?;
        Ok(CurrencyInit::Initialized { currency: expected })
    }
}
