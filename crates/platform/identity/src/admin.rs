//! Admin service functions (plan D7, D13): roles, statuses and data-class grants.
//!
//! Each takes the caller's [`Ctx`], requires the admin role and a recent sign-in (step-up),
//! writes in one transaction and records its events in that transaction.

use sqlx::{query, query_as, query_scalar};
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, Role};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::events::IdentityEvent;
use crate::model::{Grant, GrantKind, GrantTarget, User, UserStatus};
use crate::users::load_user;
use crate::{Identity, IdentityError, SCHEMA};

/// The longest reason a grant carries.
const REASON_MAX: usize = 1_000;

fn authorize(cx: &Ctx) -> Result<(), IdentityError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    Ok(())
}

/// Admin above member above guest.
const fn rank(role: Role) -> u8 {
    match role {
        Role::Admin => 2,
        Role::Member => 1,
        Role::Guest => 0,
    }
}

struct GrantRow {
    id: Uuid,
    principal_kind: String,
    principal_id: Uuid,
    data_class: String,
    reason: String,
    granted_by: Uuid,
    granted_at: Timestamp,
    expires_at: Option<Timestamp>,
    revoked_at: Option<Timestamp>,
}

impl TryFrom<GrantRow> for Grant {
    type Error = IdentityError;

    fn try_from(r: GrantRow) -> Result<Self, IdentityError> {
        Ok(Grant {
            id: r.id,
            principal_kind: r.principal_kind.parse::<GrantKind>()?,
            principal_id: r.principal_id,
            data_class: r
                .data_class
                .parse::<DataClass>()
                .map_err(|_| IdentityError::Internal("unknown data class in the database"))?,
            reason: r.reason,
            granted_by: UserId::from_uuid(r.granted_by),
            granted_at: r.granted_at,
            expires_at: r.expires_at,
            revoked_at: r.revoked_at,
        })
    }
}

impl Identity {
    /// Sets a user's role. Demoting the last active admin and changing the system user are
    /// refused (`conflict`). Changing to the current role is a no-op.
    ///
    /// # Errors
    /// [`IdentityError::Authz`] (not an admin, or `step_up_required`),
    /// [`IdentityError::NotFound`], [`IdentityError::Conflict`] or a database failure.
    #[tracing::instrument(skip_all, fields(user_id = %user, role = role.as_str()))]
    pub async fn set_role(
        &self,
        cx: &Ctx,
        user: UserId,
        role: Role,
    ) -> Result<User, IdentityError> {
        authorize(cx)?;
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        crate::locks::lock(&mut tx).await?;
        let current = load_user(&mut tx, user, true)
            .await?
            .ok_or(IdentityError::NotFound)?;
        if current.is_system {
            return Err(IdentityError::Conflict("the system user cannot be changed"));
        }
        if current.role == role {
            tx.rollback().await?;
            return Ok(current);
        }
        if current.role == Role::Admin && current.status == UserStatus::Active {
            ensure_another_admin(&mut tx, user).await?;
        }
        let now = cx.now();
        query!(
            r#"UPDATE identity."user" SET role = $2, updated_at = $3 WHERE id = $1"#,
            user.as_uuid(),
            role.as_str(),
            now
        )
        .execute(&mut *tx)
        .await?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::UserRoleChanged {
                    user_id: user,
                    from: current.role,
                    to: role,
                    by: cx.principal().user_id,
                },
            )
            .await?;
        if rank(role) < rank(current.role) {
            // A lower role may not keep the agents it started with (ADR-0009): revoke them in
            // this transaction, after the user-row lock above.
            self.revoke_agent_grants_of(&mut tx, user, "role_downgraded", now)
                .await?;
        }
        let updated = load_user(&mut tx, user, false)
            .await?
            .ok_or(IdentityError::Internal("the user vanished"))?;
        tx.commit().await?;
        self.evict_user(user);
        Ok(updated)
    }

    /// Sets a user's status. Suspending or deactivating revokes the user's sessions, tokens and agent grants
    /// in the same transaction. Deactivating or suspending the last active admin and changing
    /// the system user are refused (`conflict`). Changing to the current status is a no-op.
    ///
    /// # Errors
    /// As for [`Identity::set_role`].
    #[tracing::instrument(skip_all, fields(user_id = %user, status = status.as_str()))]
    pub async fn set_status(
        &self,
        cx: &Ctx,
        user: UserId,
        status: UserStatus,
    ) -> Result<User, IdentityError> {
        authorize(cx)?;
        self.set_status_unchecked(cx, user, status).await
    }

    /// [`Identity::set_status`] without the admin and step-up check: the privacy erasure
    /// deactivates a user as the system, which has no sign-in to step up (ADR-0019).
    pub(crate) async fn set_status_unchecked(
        &self,
        cx: &Ctx,
        user: UserId,
        status: UserStatus,
    ) -> Result<User, IdentityError> {
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        // Bringing a person back admits them: the instance row first (OV1b D8), before the
        // identity mutex.
        let local = if status == UserStatus::Active {
            crate::setup::lock_local_mode(&mut tx).await?
        } else {
            None
        };
        crate::locks::lock(&mut tx).await?;
        let current = load_user(&mut tx, user, true)
            .await?
            .ok_or(IdentityError::NotFound)?;
        if current.is_system {
            return Err(IdentityError::Conflict("the system user cannot be changed"));
        }
        if local.is_some() && current.status != UserStatus::Active {
            return Err(IdentityError::AccountRequired);
        }
        if current.status == status {
            tx.rollback().await?;
            return Ok(current);
        }
        if status != UserStatus::Active
            && current.role == Role::Admin
            && current.status == UserStatus::Active
        {
            ensure_another_admin(&mut tx, user).await?;
        }
        let now = cx.now();
        query!(
            r#"UPDATE identity."user" SET status = $2, updated_at = $3 WHERE id = $1"#,
            user.as_uuid(),
            status.as_str(),
            now
        )
        .execute(&mut *tx)
        .await?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::UserStatusChanged {
                    user_id: user,
                    from: current.status,
                    to: status,
                    by: cx.principal().user_id,
                },
            )
            .await?;
        if status != UserStatus::Active {
            let reason = format!("user_{status}");
            let sessions = query_scalar!(
                "UPDATE identity.session SET revoked_at = $2, revoked_reason = $3
                 WHERE user_id = $1 AND revoked_at IS NULL RETURNING id",
                user.as_uuid(),
                now,
                reason
            )
            .fetch_all(&mut *tx)
            .await?;
            for session_id in sessions {
                self.sink()
                    .record(
                        &mut tx,
                        IdentityEvent::SessionRevoked {
                            user_id: user,
                            session_id,
                            reason: reason.clone(),
                            by: cx.principal().user_id,
                        },
                    )
                    .await?;
            }
            let tokens = query_scalar!(
                "UPDATE identity.pat SET revoked_at = $2
                 WHERE user_id = $1 AND revoked_at IS NULL RETURNING id",
                user.as_uuid(),
                now
            )
            .fetch_all(&mut *tx)
            .await?;
            for token_id in tokens {
                self.sink()
                    .record(
                        &mut tx,
                        IdentityEvent::PatRevoked {
                            user_id: user,
                            token_id,
                            reason: reason.clone(),
                        },
                    )
                    .await?;
            }
            self.revoke_agent_grants_of(&mut tx, user, &reason, now)
                .await?;
        }
        let updated = load_user(&mut tx, user, false)
            .await?
            .ok_or(IdentityError::Internal("the user vanished"))?;
        tx.commit().await?;
        self.evict_user(user);
        Ok(updated)
    }

    /// Grants `class` to a user or a group, with a reason and an optional expiry.
    ///
    /// # Errors
    /// [`IdentityError::Authz`], [`IdentityError::Invalid`] (empty or over-long reason, an expiry
    /// in the past), [`IdentityError::NotFound`] (no such grantee), [`IdentityError::Conflict`]
    /// (the system user, or an active grant of the same class exists) or a database failure.
    #[tracing::instrument(skip_all, fields(class = class.as_str()))]
    pub async fn grant_data_class(
        &self,
        cx: &Ctx,
        target: GrantTarget,
        class: DataClass,
        reason: &str,
        expires_at: Option<Timestamp>,
    ) -> Result<Grant, IdentityError> {
        authorize(cx)?;
        let reason = reason.trim();
        if reason.is_empty() || reason.chars().count() > REASON_MAX {
            return Err(IdentityError::Invalid(
                "the reason must be between 1 and 1000 characters",
            ));
        }
        let now = cx.now();
        if expires_at.is_some_and(|e| e <= now) {
            return Err(IdentityError::Invalid("the expiry must be in the future"));
        }
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        match target {
            GrantTarget::User(id) => {
                let user = load_user(&mut tx, id, true)
                    .await?
                    .ok_or(IdentityError::NotFound)?;
                if user.is_system {
                    return Err(IdentityError::Conflict("the system user cannot be changed"));
                }
            }
            GrantTarget::Group(id) => {
                // Lock the group so concurrent grants to it queue up and the duplicate check
                // below sees the committed result of the one ahead.
                let locked = query_scalar!(
                    r#"SELECT id FROM identity."group" WHERE id = $1 FOR NO KEY UPDATE"#,
                    id
                )
                .fetch_optional(&mut *tx)
                .await?;
                if locked.is_none() {
                    return Err(IdentityError::NotFound);
                }
            }
        }
        let duplicate = query_scalar!(
            r#"SELECT EXISTS (
                   SELECT 1 FROM identity."grant"
                   WHERE principal_kind = $1 AND principal_id = $2 AND data_class = $3
                     AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > $4)) AS "exists!""#,
            target.kind().as_str(),
            target.id(),
            class.as_str(),
            now
        )
        .fetch_one(&mut *tx)
        .await?;
        if duplicate {
            return Err(IdentityError::Conflict("the data class is already granted"));
        }
        let row = query_as!(
            GrantRow,
            r#"INSERT INTO identity."grant"
                   (id, principal_kind, principal_id, data_class, reason, granted_by, granted_at, expires_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
               RETURNING id, principal_kind, principal_id, data_class, reason, granted_by,
                         granted_at, expires_at, revoked_at"#,
            Uuid::now_v7(),
            target.kind().as_str(),
            target.id(),
            class.as_str(),
            reason,
            cx.principal().user_id.as_uuid(),
            now,
            expires_at
        )
        .fetch_one(&mut *tx)
        .await?;
        let grant = Grant::try_from(row)?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::DataClassGranted {
                    grant_id: grant.id,
                    principal_kind: grant.principal_kind,
                    principal_id: grant.principal_id,
                    data_class: class,
                    granted_by: grant.granted_by,
                    reason: grant.reason.clone(),
                },
            )
            .await?;
        tx.commit().await?;
        self.evict_grantee(target);
        Ok(grant)
    }

    /// Revokes a data-class grant. Revoking a revoked grant is a no-op.
    ///
    /// # Errors
    /// [`IdentityError::Authz`], [`IdentityError::NotFound`] or a database failure.
    #[tracing::instrument(skip_all, fields(grant_id = %grant_id))]
    pub async fn revoke_grant(&self, cx: &Ctx, grant_id: Uuid) -> Result<(), IdentityError> {
        self.revoke_grant_inner(cx, grant_id, false).await?;
        Ok(())
    }

    /// Revokes a built-in data-class grant to a person and returns it (as it is, when it was
    /// already revoked: no write and no event). A grant to a group or of a plugin class is
    /// `not_found`, before anything is written: Admin > Grants cannot show either.
    ///
    /// # Errors
    /// [`IdentityError::Authz`], [`IdentityError::NotFound`] or a database failure.
    #[tracing::instrument(skip_all, fields(grant_id = %grant_id))]
    pub async fn revoke_person_grant(
        &self,
        cx: &Ctx,
        grant_id: Uuid,
    ) -> Result<Grant, IdentityError> {
        self.revoke_grant_inner(cx, grant_id, true).await
    }

    /// Lists the active data-class grants to people (not revoked, not expired now, built-in
    /// classes only), oldest first. A read: an admin, no step-up.
    ///
    /// # Errors
    /// [`IdentityError::Authz`] or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn list_grants(&self, cx: &Ctx) -> Result<Vec<Grant>, IdentityError> {
        require_admin(cx.principal())?;
        let builtin: Vec<String> = DataClass::ALL
            .iter()
            .map(|c| c.as_str().to_owned())
            .collect();
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let rows = query_as!(
            GrantRow,
            r#"SELECT id, principal_kind, principal_id, data_class, reason, granted_by,
                      granted_at, expires_at, revoked_at
               FROM identity."grant"
               WHERE principal_kind = 'user' AND revoked_at IS NULL
                 AND (expires_at IS NULL OR expires_at > $1)
                 AND data_class = ANY($2)
               ORDER BY granted_at, id"#,
            cx.now(),
            &builtin
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.into_iter().map(Grant::try_from).collect()
    }

    /// The revoke behind [`Self::revoke_grant`] and [`Self::revoke_person_grant`].
    async fn revoke_grant_inner(
        &self,
        cx: &Ctx,
        grant_id: Uuid,
        people_only: bool,
    ) -> Result<Grant, IdentityError> {
        authorize(cx)?;
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let row = query_as!(
            GrantRow,
            r#"SELECT id, principal_kind, principal_id, data_class, reason, granted_by,
                      granted_at, expires_at, revoked_at
               FROM identity."grant" WHERE id = $1 FOR UPDATE"#,
            grant_id
        )
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(IdentityError::NotFound)?;
        let mut grant = Grant::try_from(row)?;
        if people_only
            && (grant.principal_kind != GrantKind::User || !grant.data_class.is_builtin())
        {
            tx.rollback().await?;
            return Err(IdentityError::NotFound);
        }
        if grant.revoked_at.is_some() {
            tx.rollback().await?;
            return Ok(grant);
        }
        let by = cx.principal().user_id;
        let now = cx.now();
        query!(
            r#"UPDATE identity."grant" SET revoked_at = $2, revoked_by = $3 WHERE id = $1"#,
            grant_id,
            now,
            by.as_uuid()
        )
        .execute(&mut *tx)
        .await?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::DataClassRevoked {
                    grant_id,
                    principal_kind: grant.principal_kind,
                    principal_id: grant.principal_id,
                    data_class: grant.data_class,
                    revoked_by: by,
                },
            )
            .await?;
        tx.commit().await?;
        match grant.principal_kind {
            GrantKind::User => self.evict_user(UserId::from_uuid(grant.principal_id)),
            GrantKind::Group => self.evict_all(),
        }
        grant.revoked_at = Some(now);
        Ok(grant)
    }

    /// Drops the cached credentials a grant to `target` may have changed.
    fn evict_grantee(&self, target: GrantTarget) {
        match target {
            GrantTarget::User(user) => self.evict_user(user),
            GrantTarget::Group(_) => self.evict_all(),
        }
    }
}

/// Fails with `conflict` unless an active admin other than `user` (and the system user) exists.
async fn ensure_another_admin(tx: &mut Tx, user: UserId) -> Result<(), IdentityError> {
    let others = query_scalar!(
        r#"SELECT count(*) AS "count!" FROM identity."user"
           WHERE role = 'admin' AND status = 'active' AND NOT is_system AND id <> $1"#,
        user.as_uuid()
    )
    .fetch_one(&mut **tx)
    .await?;
    if others == 0 {
        Err(IdentityError::Conflict(
            "the last active admin cannot be removed",
        ))
    } else {
        Ok(())
    }
}
