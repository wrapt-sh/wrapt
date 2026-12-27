//! The project of a background insert (ADR-0112, PJ4 plan decision 2).
//!
//! A Granola import, a calendar sync and the seed run as the system, with no request to name a
//! project. The person behind the work is the per-note owner (the note-taker, found through the
//! user directory) or the calendar event's owner, and the meeting goes to a project that person
//! belongs to:
//!
//! 1. their `meetings.user_pref.import_project_id`, when set and still one of their memberships;
//! 2. else their only project;
//! 3. else the Default project, when they are a member of it;
//! 4. else their earliest membership.
//!
//! An owner who maps to no user, a person with no membership and every insert while
//! `projects.isolation` is off go to the Default project. Never a project chosen from attendees.

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_db::Tx;
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;

/// Picks the project of a meeting created by background work.
pub struct MeetingProjects<'a> {
    deps: &'a MeetingsDeps,
}

impl<'a> MeetingProjects<'a> {
    /// A picker over the deps' registry and database.
    #[must_use]
    pub const fn new(deps: &'a MeetingsDeps) -> Self {
        Self { deps }
    }

    /// The project for a meeting whose owner is `owner` (`None`: no known person). Takes its own
    /// connections, so call it before a transaction is open.
    ///
    /// # Errors
    /// [`Failure`] when the registry or the database does not answer.
    pub(crate) async fn for_owner(&self, cx: &Ctx, owner: Option<UserId>) -> Result<Uuid, Failure> {
        let Some(owner) = owner else {
            return Ok(DEFAULT_PROJECT_ID);
        };
        let member = self.memberships(owner).await?;
        if member.is_empty() {
            return Ok(DEFAULT_PROJECT_ID);
        }
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
        let preferred = preference(&mut tx, owner).await?;
        tx.rollback().await?;
        Ok(choose(&member, preferred))
    }

    /// [`Self::for_owner`] in the caller's transaction (the calendar's master handling, which
    /// holds one).
    ///
    /// # Errors
    /// [`Failure`] when the registry or the database does not answer.
    pub(crate) async fn for_owner_in(&self, tx: &mut Tx, owner: UserId) -> Result<Uuid, Failure> {
        let member = self.memberships(owner).await?;
        if member.is_empty() {
            return Ok(DEFAULT_PROJECT_ID);
        }
        let preferred = preference(tx, owner).await?;
        Ok(choose(&member, preferred))
    }

    /// The person's memberships, earliest first; empty while isolation is off or they have none.
    async fn memberships(&self, owner: UserId) -> Result<Vec<Uuid>, Failure> {
        let member = self
            .deps
            .projects
            .memberships(owner.as_uuid())
            .await
            .map_err(|_| Failure::Invalid("the projects registry is unavailable"))?;
        Ok(if member.isolation_on {
            member.projects
        } else {
            Vec::new()
        })
    }
}

async fn preference(tx: &mut Tx, owner: UserId) -> Result<Option<Uuid>, Failure> {
    Ok(
        sqlx::query_scalar("SELECT import_project_id FROM meetings.user_pref WHERE user_id = $1")
            .bind(owner.as_uuid())
            .fetch_optional(&mut **tx)
            .await?
            .flatten(),
    )
}

/// The choice over the person's memberships (earliest first, never empty).
fn choose(memberships: &[Uuid], preferred: Option<Uuid>) -> Uuid {
    if let Some(p) = preferred.filter(|p| memberships.contains(p)) {
        return p;
    }
    if let [only] = memberships {
        return *only;
    }
    if memberships.contains(&DEFAULT_PROJECT_ID) {
        return DEFAULT_PROJECT_ID;
    }
    memberships.first().copied().unwrap_or(DEFAULT_PROJECT_ID)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    #[test]
    fn the_preference_wins_only_while_it_is_a_membership() {
        let (a, b) = (id(1), id(2));
        assert_eq!(choose(&[a, b], Some(b)), b);
        assert_eq!(choose(&[a, b], Some(id(9))), a);
    }

    #[test]
    fn only_membership_then_default_then_earliest() {
        let (a, b) = (id(1), id(2));
        assert_eq!(choose(&[b], None), b);
        assert_eq!(
            choose(&[a, DEFAULT_PROJECT_ID, b], None),
            DEFAULT_PROJECT_ID
        );
        assert_eq!(choose(&[b, a], None), b);
    }
}
