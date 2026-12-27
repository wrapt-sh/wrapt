//! The identity membership provider (plan D3): the restricted spaces a user is a member of are
//! principal sets, so a restricted space's pages (`acl_principals = [space id]`) are visible to
//! its members through the ordinary ADR-0009 predicate. A user's private space needs no set:
//! its pages list the owner's user id, which every principal holds.
//!
//! A page shared with the user is a set too (NTS-FR-91): the share's id is on the page and its
//! sub-pages (`crate::shares`). The set belongs to the person, so their agents hold it as well.

use std::collections::HashMap;
use std::sync::Arc;

use futures_core::future::BoxFuture;
use futures_util::FutureExt;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::time::SystemClock;
use wrapt_db::{Db, Tx};
use wrapt_identity::{IdentityError, MembershipProvider};

use crate::SCHEMA;

/// Resolves the sets a user belongs to: restricted spaces from `notes.space_member` and shared
/// pages from `notes.page_share`.
pub(crate) struct NotesMembership {
    db: Db,
}

impl NotesMembership {
    pub(crate) fn new(db: Db) -> Self {
        Self { db }
    }

    async fn sets(&self, user: UserId) -> Result<Vec<Uuid>, IdentityError> {
        let cx = Ctx::system("notes.membership", Arc::new(SystemClock));
        let mut tx = Tx::begin(&self.db, SCHEMA, &cx).await?;
        let sets = sqlx::query_scalar::<_, Uuid>(
            "SELECT m.space_id FROM notes.space_member m
             JOIN notes.space s ON s.id = m.space_id
             WHERE m.user_id = $1 AND s.kind = 'restricted' AND s.archived_at IS NULL
             UNION ALL
             SELECT p.id FROM notes.page_share p WHERE p.user_id = $1
             ORDER BY 1",
        )
        .bind(user.as_uuid())
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| {
            tracing::error!(error = %error, "notes membership lookup failed");
            IdentityError::Internal("notes membership lookup failed")
        })?;
        tx.rollback().await?;
        Ok(sets)
    }
}

impl NotesMembership {
    /// The sets of every user in `users` in one statement; a user in none maps to an empty list.
    async fn sets_many(
        &self,
        users: &[UserId],
    ) -> Result<HashMap<UserId, Vec<Uuid>>, IdentityError> {
        let cx = Ctx::system("notes.membership", Arc::new(SystemClock));
        let ids: Vec<Uuid> = users.iter().map(UserId::as_uuid).collect();
        let mut tx = Tx::begin(&self.db, SCHEMA, &cx).await?;
        let rows = sqlx::query_as::<_, (Uuid, Uuid)>(
            "SELECT m.user_id, m.space_id FROM notes.space_member m
             JOIN notes.space s ON s.id = m.space_id
             WHERE m.user_id = ANY($1) AND s.kind = 'restricted' AND s.archived_at IS NULL
             UNION ALL
             SELECT p.user_id, p.id FROM notes.page_share p WHERE p.user_id = ANY($1)
             ORDER BY 1, 2",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| {
            tracing::error!(error = %error, "notes membership lookup failed");
            IdentityError::Internal("notes membership lookup failed")
        })?;
        tx.rollback().await?;
        let mut sets: HashMap<UserId, Vec<Uuid>> =
            users.iter().map(|user| (*user, Vec::new())).collect();
        for (user, set) in rows {
            sets.entry(UserId::from_uuid(user)).or_default().push(set);
        }
        Ok(sets)
    }
}

impl MembershipProvider for NotesMembership {
    fn sets_for(&self, user: UserId) -> BoxFuture<'_, Result<Vec<Uuid>, IdentityError>> {
        self.sets(user).boxed()
    }

    fn sets_for_many<'a>(
        &'a self,
        users: &'a [UserId],
    ) -> BoxFuture<'a, Result<HashMap<UserId, Vec<Uuid>>, IdentityError>> {
        self.sets_many(users).boxed()
    }
}
