//! Principal construction (plan D7).

use std::collections::{HashMap, HashSet};

use sqlx::query_as;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, DataClassSet, Principal, PrincipalKind, ProjectSet, Role};
use wrapt_db::Tx;

use crate::model::UserStatus;
use crate::{Identity, IdentityError, SCHEMA};

impl Identity {
    /// The principal of `user_id` for a credential of `kind`, or `None` when the user does not
    /// exist, is not active, or is the system user.
    ///
    /// `principal_ids` holds the user, the user's groups and the sets every registered
    /// [`MembershipProvider`](crate::MembershipProvider) reports; `data_classes` holds the
    /// classes of unexpired, unrevoked grants on the user or its groups (admins hold classes only
    /// through grants). Scopes and `auth_time` are the credential's to add.
    ///
    /// # Errors
    /// A database failure or a membership provider's failure.
    #[tracing::instrument(skip_all, fields(user_id = %user_id, kind = ?kind))]
    pub async fn principal_for(
        &self,
        user_id: UserId,
        kind: PrincipalKind,
    ) -> Result<Option<Principal>, IdentityError> {
        Ok(self
            .principals_for(&[user_id], kind)
            .await?
            .remove(&user_id)
            .flatten())
    }

    /// [`principal_for`](Self::principal_for) for many people: the same principal for each,
    /// at a statement count that does not depend on how many people are asked for (one
    /// transaction of three statements, plus one call of each provider's
    /// [`sets_for_many`](crate::MembershipProvider::sets_for_many)). Every distinct id in
    /// `user_ids` is a key of the result; an unknown, inactive or system user maps to `None`.
    ///
    /// # Errors
    /// A database failure or a membership provider's failure.
    #[tracing::instrument(skip_all, fields(users = user_ids.len(), kind = ?kind))]
    pub async fn principals_for(
        &self,
        user_ids: &[UserId],
        kind: PrincipalKind,
    ) -> Result<HashMap<UserId, Option<Principal>>, IdentityError> {
        let mut distinct: Vec<UserId> = Vec::with_capacity(user_ids.len());
        let mut seen = HashSet::new();
        for id in user_ids {
            if seen.insert(*id) {
                distinct.push(*id);
            }
        }
        let mut out: HashMap<UserId, Option<Principal>> =
            distinct.iter().map(|id| (*id, None)).collect();
        if distinct.is_empty() {
            return Ok(out);
        }
        let uuids: Vec<Uuid> = distinct.iter().map(UserId::as_uuid).collect();
        let cx = self.system_cx();
        let now = cx.now();
        let mut tx = Tx::begin(self.lookup_db(), SCHEMA, &cx).await?;
        let users: Vec<(Uuid, String, String, bool, bool)> = query_as(
            r#"SELECT id, role, status, is_system, onboarded_at IS NULL
               FROM identity."user" WHERE id = ANY($1)"#,
        )
        .bind(&uuids)
        .fetch_all(&mut *tx)
        .await?;
        let mut active: HashMap<Uuid, (Role, bool)> = HashMap::new();
        for (id, role, status, is_system, not_onboarded) in users {
            if is_system || status.parse::<UserStatus>()? != UserStatus::Active {
                continue;
            }
            let role = role
                .parse::<Role>()
                .map_err(|_| IdentityError::Internal("unknown role in the database"))?;
            // Gated: an active admin or member who has not finished the checklist (ADR-0109).
            let pending = not_onboarded && matches!(role, Role::Admin | Role::Member);
            active.insert(id, (role, pending));
        }
        let active_ids: Vec<Uuid> = active.keys().copied().collect();
        let memberships: Vec<(Uuid, Uuid)> = query_as(
            "SELECT user_id, group_id FROM identity.group_member \
             WHERE user_id = ANY($1) ORDER BY user_id, group_id",
        )
        .bind(&active_ids)
        .fetch_all(&mut *tx)
        .await?;
        let held: Vec<(Uuid, String)> = query_as(
            r#"SELECT DISTINCT m.user_id, g.data_class
               FROM unnest($1::uuid[]) AS m(user_id)
               JOIN identity."grant" g
                 ON g.revoked_at IS NULL
                AND (g.expires_at IS NULL OR g.expires_at > $2)
                AND ((g.principal_kind = 'user' AND g.principal_id = m.user_id)
                     OR (g.principal_kind = 'group' AND g.principal_id IN (
                         SELECT gm.group_id FROM identity.group_member gm
                         WHERE gm.user_id = m.user_id)))"#,
        )
        .bind(&active_ids)
        .bind(now)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;

        let mut groups: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
        for (user, group) in memberships {
            groups.entry(user).or_default().push(group);
        }
        let mut classes: HashMap<Uuid, DataClassSet> = HashMap::new();
        for (user, class) in held {
            let class = class
                .parse::<DataClass>()
                .map_err(|_| IdentityError::Internal("unknown data class in the database"))?;
            classes.entry(user).or_default().insert(class);
        }
        let active_users: Vec<UserId> =
            active_ids.iter().map(|id| UserId::from_uuid(*id)).collect();
        let mut sets: Vec<HashMap<UserId, Vec<Uuid>>> = Vec::new();
        if !active_users.is_empty() {
            for provider in self.membership() {
                sets.push(provider.sets_for_many(&active_users).await?);
            }
        }
        let mut views: HashMap<UserId, crate::ProjectsView> = match self.projects_provider() {
            Some(provider) if !active_users.is_empty() => {
                provider.projects_for_many(&active_users).await?
            }
            _ => HashMap::new(),
        };
        for user_id in distinct {
            let Some((role, pending)) = active.get(&user_id.as_uuid()) else {
                continue;
            };
            let mut ids = groups.remove(&user_id.as_uuid()).unwrap_or_default();
            for provider_sets in &mut sets {
                ids.extend(provider_sets.remove(&user_id).unwrap_or_default());
            }
            let data_classes = classes.remove(&user_id.as_uuid()).unwrap_or_default();
            let mut principal = Principal::new(user_id, *role, kind)
                .with_groups(ids)
                .with_data_classes(data_classes)
                .with_onboarding_pending(*pending);
            // Isolation off (or no provider): the principal stays `Unscoped` (ADR-0112).
            if let Some(view) = views.remove(&user_id).filter(|v| v.isolation_on) {
                let projects = if *role == Role::Admin {
                    ProjectSet::All
                } else {
                    ProjectSet::list(view.member_projects)
                };
                principal = principal.with_projects(projects).with_modules_off(view.off);
            }
            out.insert(user_id, Some(self.with_sources_off(principal)));
        }
        Ok(out)
    }
}

impl Identity {
    /// Narrows `principal`'s projects to the projects its token's `prj:` scopes name (ADR-0112):
    /// the intersection with what the user reaches, so a token never widens access. An unknown
    /// slug names nothing. A principal without `prj:` scopes, or with isolation off, is returned
    /// unchanged.
    ///
    /// # Errors
    /// A projects provider's failure.
    pub(crate) async fn narrow_to_token_projects(
        &self,
        principal: Principal,
    ) -> Result<Principal, IdentityError> {
        let Some(scopes) = &principal.scopes else {
            return Ok(principal);
        };
        let slugs: Vec<_> = scopes.projects().collect();
        if slugs.is_empty() || !principal.projects.is_scoped() {
            return Ok(principal);
        }
        let Some(provider) = self.projects_provider() else {
            return Ok(principal);
        };
        let mut ids = Vec::with_capacity(slugs.len());
        for slug in slugs {
            if let Some(id) = provider.resolve_slug(slug.as_str()).await? {
                ids.push(id);
            }
        }
        let narrowed = principal.projects.restrict_to(&ids);
        Ok(principal.with_projects(narrowed))
    }

    /// Drops the cached principals of `user` in this process after a change of their project
    /// memberships (the projects service's event consumer calls it on `projects.member.*`).
    /// Other processes converge within the cache's 30 seconds.
    pub fn evict_projects_for(&self, user: UserId) {
        self.evict_cached_user(user);
    }

    /// Drops every cached principal in this process after a project change whose users are not
    /// known (a module switched off, isolation activated).
    pub fn evict_projects_all(&self) {
        self.evict_cached_all();
    }
}
