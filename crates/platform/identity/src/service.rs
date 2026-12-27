//! Service functions for KR10's handlers: `/api/v1/bootstrap` identity part and `/me` (plan D13).

use std::fmt;

use serde::Serialize;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, Role};

use crate::{Identity, IdentityError, OnboardingState, SessionInfo, User};

/// The user fields the SPA shows (ADR-0004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UserView {
    /// The id.
    pub id: UserId,
    /// The email address.
    pub email: String,
    /// The handle, such as `@maya`.
    pub handle: String,
    /// The display name.
    pub display_name: String,
    /// The avatar URL.
    pub avatar_url: Option<String>,
    /// The IANA time zone.
    pub timezone: String,
}

impl From<User> for UserView {
    fn from(u: User) -> Self {
        Self {
            id: u.id,
            email: u.email,
            handle: u.handle,
            display_name: u.display_name,
            avatar_url: u.avatar_url,
            timezone: u.timezone,
        }
    }
}

/// The identity part of `/api/v1/bootstrap`.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct BootstrapIdentity {
    /// The user.
    pub user: UserView,
    /// The role.
    pub role: Role,
    /// The data classes the credential may see.
    pub data_classes: Vec<DataClass>,
    /// The session's CSRF token (`X-CSRF-Token` on unsafe requests).
    pub csrf_token: String,
    /// Where the person stands with the first-run checklist (ADR-0109).
    pub onboarding: OnboardingState,
}

impl fmt::Debug for BootstrapIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BootstrapIdentity")
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

/// `/me`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Me {
    /// The user.
    pub user: UserView,
    /// The role.
    pub role: Role,
    /// The data classes the credential may see.
    pub data_classes: Vec<DataClass>,
    /// Where the person stands with the first-run checklist (ADR-0109).
    pub onboarding: OnboardingState,
}

impl Identity {
    async fn view_of(&self, cx: &Ctx) -> Result<(UserView, Role, Vec<DataClass>), IdentityError> {
        let p = cx.principal();
        let user = self.user(p.user_id).await?.ok_or(IdentityError::NotFound)?;
        Ok((user.into(), p.role, p.data_classes.iter().collect()))
    }

    /// The identity part of the bootstrap payload for the session `session` of the caller.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] when the user is gone; a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn bootstrap(
        &self,
        cx: &Ctx,
        session: &SessionInfo,
    ) -> Result<BootstrapIdentity, IdentityError> {
        let (user, role, data_classes) = self.view_of(cx).await?;
        Ok(BootstrapIdentity {
            user,
            role,
            data_classes,
            csrf_token: session.csrf_token.clone(),
            onboarding: OnboardingState::of(cx.principal()),
        })
    }

    /// The caller's own user, role and data classes.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] when the user is gone; a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn me(&self, cx: &Ctx) -> Result<Me, IdentityError> {
        let (user, role, data_classes) = self.view_of(cx).await?;
        Ok(Me {
            user,
            role,
            data_classes,
            onboarding: OnboardingState::of(cx.principal()),
        })
    }
}
