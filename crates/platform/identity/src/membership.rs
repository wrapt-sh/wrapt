//! Membership sets modules register (ADR-0009): the ids of the spaces, thread member lists and
//! meeting grantee lists a user belongs to, which may appear in an entity's `acl_principals`.

use std::collections::HashMap;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_core::id::UserId;

use crate::IdentityError;

/// A module's membership sets. Registered with [`IdentityDeps`](crate::IdentityDeps); resolved
/// whenever a principal is built.
pub trait MembershipProvider: Send + Sync {
    /// The ids of the sets `user` belongs to.
    fn sets_for(&self, user: UserId) -> BoxFuture<'_, Result<Vec<Uuid>, IdentityError>>;

    /// The sets of every user in `users`, once each; a user in no set maps to an empty vector.
    /// The default asks [`sets_for`](Self::sets_for) per user; a provider with a database lookup
    /// overrides it with one statement for all users (batch variant).
    fn sets_for_many<'a>(
        &'a self,
        users: &'a [UserId],
    ) -> BoxFuture<'a, Result<HashMap<UserId, Vec<Uuid>>, IdentityError>> {
        Box::pin(async move {
            let mut sets = HashMap::with_capacity(users.len());
            for user in users {
                if !sets.contains_key(user) {
                    sets.insert(*user, self.sets_for(*user).await?);
                }
            }
            Ok(sets)
        })
    }
}
