//! The first-run gate's fact (ADR-0109): `identity.user.onboarded_at`.
//!
//! A person is gated while they are an active admin or member whose `onboarded_at` is null.
//! Guests, bootstrap admins and seeded users are created onboarded, and the migration set the
//! column for everyone who was in. The checklist itself belongs to the shell; identity only
//! answers "is this person gated" and records the one call that lifts the gate. There is no
//! waiver: a person who cannot finish a step stays pending until an admin revokes or re-invites.

use std::collections::HashMap;

use futures_core::future::BoxFuture;
use serde::Serialize;
use sqlx::{FromRow, query, query_as};
use uuid::Uuid;
use wrapt_authz::require_admin;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, Role};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::events::{IdentityEvent, OnboardingMethod};
use crate::{Identity, IdentityError, SCHEMA};

/// Where a person stands with the first-run checklist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingState {
    /// Gated: the checklist is not finished.
    Pending,
    /// The checklist is finished, or the person was in before it existed.
    Done,
    /// Guests never see the checklist.
    NotRequired,
}

impl OnboardingState {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Done => "done",
            Self::NotRequired => "not_required",
        }
    }

    /// The state of the person `principal` stands for.
    #[must_use]
    pub const fn of(principal: &Principal) -> Self {
        if principal.onboarding_pending {
            Self::Pending
        } else if matches!(principal.role, Role::Guest) {
            Self::NotRequired
        } else {
            Self::Done
        }
    }
}

/// Whether any first-run step is required of a person (OS6e). Identity sits below the shell, so
/// the shell implements this and registers it with [`Identity::set_onboarding_requirement`]. A
/// member or admin who comes through an invite is created onboarded when it answers `false`;
/// unbound, or an error, means required (the gate, as before).
pub trait OnboardingRequirement: Send + Sync {
    /// Whether at least one step of the checklist is required right now.
    fn any_required(&self) -> BoxFuture<'_, Result<bool, IdentityError>>;
}

/// What an admin sees of one person's first-run state (the Users list, ADR-0109).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnboardingFacts {
    /// Pending, done or not required (guests).
    pub state: OnboardingState,
    /// When the checklist was finished, or the migration or seeding set the fact.
    pub onboarded_at: Option<Timestamp>,
    /// The admin who invited the person, with their name.
    pub invited_by: Option<(UserId, String)>,
}

#[derive(FromRow)]
struct FactsRow {
    id: Uuid,
    role: String,
    status: String,
    onboarded_at: Option<Timestamp>,
    invited_by: Option<Uuid>,
    invited_by_name: Option<String>,
}

impl Identity {
    /// Whether a new invited member or admin starts gated: the bound requirement says some step
    /// is required, or none is bound, or it fails (fail closed).
    pub(crate) async fn any_step_required(&self) -> bool {
        let Some(requirement) = self.onboarding_requirement() else {
            return true;
        };
        match requirement.any_required().await {
            Ok(required) => required,
            Err(error) => {
                tracing::warn!(%error, "onboarding requirement failed; gating the new user");
                true
            }
        }
    }

    /// Whether the instance already has a person besides the system user (any status). The
    /// shell's start-up backfill of the onboarding policy asks it (OS6e).
    ///
    /// # Errors
    /// A database failure.
    pub async fn has_people(&self) -> Result<bool, IdentityError> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let any: bool = sqlx::query_scalar(
            r#"SELECT EXISTS (SELECT 1 FROM identity."user" WHERE NOT is_system)"#,
        )
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(any)
    }

    /// The first-run facts of `ids` (admin only). A person is `pending` while they are an active
    /// admin or member with no `onboarded_at`; a guest is `not_required`; everyone else is
    /// `done`. Unknown ids are absent from the map.
    ///
    /// # Errors
    /// [`IdentityError::Authz`] when the caller is not an admin, or a database failure.
    #[tracing::instrument(skip_all, fields(count = ids.len()))]
    pub async fn onboarding_facts(
        &self,
        cx: &Ctx,
        ids: &[UserId],
    ) -> Result<HashMap<UserId, OnboardingFacts>, IdentityError> {
        require_admin(cx.principal())?;
        let uuids: Vec<Uuid> = ids.iter().map(UserId::as_uuid).collect();
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let rows: Vec<FactsRow> = query_as(
            r#"SELECT u.id, u.role, u.status, u.onboarded_at, u.invited_by,
                      ib.display_name AS invited_by_name
               FROM identity."user" u
               LEFT JOIN identity."user" ib ON ib.id = u.invited_by
               WHERE u.id = ANY($1)"#,
        )
        .bind(&uuids)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let state = if r.role == "guest" {
                    OnboardingState::NotRequired
                } else if r.onboarded_at.is_none() && r.status == "active" {
                    OnboardingState::Pending
                } else {
                    OnboardingState::Done
                };
                let invited_by = r
                    .invited_by
                    .zip(r.invited_by_name)
                    .map(|(id, name)| (UserId::from_uuid(id), name));
                (
                    UserId::from_uuid(r.id),
                    OnboardingFacts {
                        state,
                        onboarded_at: r.onboarded_at,
                        invited_by,
                    },
                )
            })
            .collect())
    }

    /// Lifts the first-run gate of the caller's own user: sets `onboarded_at`, records
    /// `identity.user.onboarded` (method `completed`) in the same transaction and drops the
    /// user's cached credentials. Returns whether the gate was lifted now; a person who is
    /// already onboarded changes nothing and records nothing.
    ///
    /// The caller (the shell's `onboarding:complete`) has checked the required steps.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] when the user is gone, [`IdentityError::Conflict`] for the
    /// system user, or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn mark_onboarded(&self, cx: &Ctx) -> Result<bool, IdentityError> {
        let user = cx.principal().user_id;
        let now = cx.now();
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let row: Option<(bool, bool)> = sqlx::query_as(
            r#"SELECT is_system, onboarded_at IS NOT NULL FROM identity."user"
               WHERE id = $1 FOR NO KEY UPDATE"#,
        )
        .bind(user.as_uuid())
        .fetch_optional(&mut *tx)
        .await?;
        let (is_system, done) = row.ok_or(IdentityError::NotFound)?;
        if is_system {
            return Err(IdentityError::Conflict("the system user cannot be changed"));
        }
        if done {
            tx.rollback().await?;
            return Ok(false);
        }
        query(r#"UPDATE identity."user" SET onboarded_at = $2, updated_at = $2 WHERE id = $1"#)
            .bind(user.as_uuid())
            .bind(now)
            .execute(&mut *tx)
            .await?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::UserOnboarded {
                    user_id: user,
                    method: OnboardingMethod::Completed,
                },
            )
            .await?;
        tx.commit().await?;
        self.evict_user(user);
        Ok(true)
    }
}
