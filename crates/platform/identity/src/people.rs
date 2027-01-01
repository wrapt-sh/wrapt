//! What a module asks about people. Inside the server [`Identity`] answers. The program of a
//! plugin asks the server, since its database role cannot read `identity`: so the types here can
//! be sent, and they hold no more than the modules use (no address, no sign-in data).

use std::collections::HashMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::remote::Lost;
use wrapt_core::{Ctx, ErrorCode, HasErrorCode};

use crate::{Identity, IdentityError, PersonBrief, User, UserStatus};

/// A person as modules see them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    /// The id.
    pub id: UserId,
    /// The handle, such as `@maya`.
    pub handle: String,
    /// The display name.
    pub display_name: String,
    /// The role.
    pub role: Role,
    /// The status.
    pub status: UserStatus,
    /// Whether this is the platform's own user.
    pub is_system: bool,
}

impl From<User> for Person {
    fn from(user: User) -> Self {
        Self {
            id: user.id,
            handle: user.handle,
            display_name: user.display_name,
            role: user.role,
            status: user.status,
            is_system: user.is_system,
        }
    }
}

/// Why a question about people has no answer: the code of the failure and its text for the log.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[error("{message}")]
pub struct PeopleError {
    /// The code.
    pub code: ErrorCode,
    /// What went wrong, for the log.
    pub message: String,
}

impl From<IdentityError> for PeopleError {
    fn from(error: IdentityError) -> Self {
        Self {
            code: error.error_code(),
            message: error.to_string(),
        }
    }
}

/// The question went to another program and has no answer.
impl From<Lost> for PeopleError {
    fn from(lost: Lost) -> Self {
        Self {
            code: lost.code(),
            message: match lost {
                Lost::Refused { message, .. } => message,
                other => other.to_string(),
            },
        }
    }
}

impl HasErrorCode for PeopleError {
    fn error_code(&self) -> ErrorCode {
        self.code
    }
}

/// Lookups of people by id or handle.
#[wrapt_core::contract(remote = "people")]
#[async_trait]
pub trait People: Send + Sync {
    /// The person with this id, of any status.
    async fn person(&self, id: UserId) -> Result<Option<Person>, PeopleError>;

    /// The active people with these handles, by the handle as it was asked for.
    async fn by_handle(&self, handles: &[&str]) -> Result<HashMap<String, UserId>, PeopleError>;

    /// The names of `ids` that `cx` may see. Unknown ids are absent.
    async fn names(
        &self,
        cx: &Ctx,
        ids: &[UserId],
    ) -> Result<HashMap<UserId, PersonBrief>, PeopleError>;

    /// The rights of `ids`, to check what each of them may see. `None` for a person who is
    /// unknown or not active.
    #[in_process = "rights travel only in the form that the server signs"]
    async fn principals_for(
        &self,
        ids: &[UserId],
        kind: PrincipalKind,
    ) -> Result<HashMap<UserId, Option<Principal>>, PeopleError>;

    /// [`principals_for`](Self::principals_for) one person.
    #[in_process = "rights travel only in the form that the server signs"]
    async fn principal_for(
        &self,
        id: UserId,
        kind: PrincipalKind,
    ) -> Result<Option<Principal>, PeopleError> {
        Ok(self
            .principals_for(&[id], kind)
            .await?
            .remove(&id)
            .flatten())
    }

    /// Says that the rights of `id` have changed: a module that contributes to them (a
    /// [`MembershipProvider`](crate::MembershipProvider)) calls it after its own change, so that
    /// the next request does not use the old ones.
    #[in_process = "only parts of the server contribute to rights"]
    fn rights_changed(&self, id: UserId);
}

#[async_trait]
impl People for Identity {
    async fn person(&self, id: UserId) -> Result<Option<Person>, PeopleError> {
        Ok(self.user(id).await?.map(Person::from))
    }

    async fn by_handle(&self, handles: &[&str]) -> Result<HashMap<String, UserId>, PeopleError> {
        Ok(self.users_by_handle(handles).await?)
    }

    async fn names(
        &self,
        cx: &Ctx,
        ids: &[UserId],
    ) -> Result<HashMap<UserId, PersonBrief>, PeopleError> {
        Ok(self.display_names(cx, ids).await?)
    }

    async fn principals_for(
        &self,
        ids: &[UserId],
        kind: PrincipalKind,
    ) -> Result<HashMap<UserId, Option<Principal>>, PeopleError> {
        Ok(Identity::principals_for(self, ids, kind).await?)
    }

    fn rights_changed(&self, id: UserId) {
        self.evict_cached_user(id);
    }
}
