//! The transactional membership primitive (ADR-0112 "Bootstrap and fresh installs", plan decision 8).

use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_db::Tx;
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ProjectRole};

use crate::error::fk_violation;
use crate::repo;

/// Adds users to projects inside the transaction of another crate (identity's user creation). The
/// transaction runs as identity's role, which holds `USAGE` on the schema and `INSERT` on
/// `projects.member` and nothing else.
pub struct ProjectsMembership;

/// Why [`ProjectsMembership::add_in_tx`] failed.
#[derive(Debug)]
pub enum MembershipError {
    /// A named project does not exist.
    UnknownProject,
    /// The database refused the write.
    Db(sqlx::Error),
}

impl ProjectsMembership {
    /// Adds `user` to each `(project, role)`; a project the user already belongs to is left alone.
    ///
    /// # Errors
    /// [`MembershipError::UnknownProject`] for a project that does not exist; the transaction is
    /// then aborted and the caller rolls the user's creation back.
    pub async fn add_in_tx(
        tx: &mut Tx,
        user: UserId,
        projects: &[(Uuid, ProjectRole)],
    ) -> Result<(), MembershipError> {
        for (project, role) in projects {
            repo::add_member_in_tx(tx, *project, user.as_uuid(), *role)
                .await
                .map_err(|e| {
                    if fk_violation(&e) {
                        MembershipError::UnknownProject
                    } else {
                        MembershipError::Db(e)
                    }
                })?;
        }
        Ok(())
    }

    /// The projects a user created now joins: Default while isolation is off, the `requested` ones
    /// once it is on (an invite or a review decision names them), and Default as a member when it
    /// is on and nothing is requested (amendment 2026-11-16: isolation switches on by itself, so a
    /// first sign-in or an invite that names no project must not leave the person with none).
    #[must_use]
    pub fn plan_for_new_user(
        isolation_on: bool,
        requested: &[(Uuid, ProjectRole)],
    ) -> Vec<(Uuid, ProjectRole)> {
        if isolation_on && !requested.is_empty() {
            requested.to_vec()
        } else {
            vec![(DEFAULT_PROJECT_ID, ProjectRole::Member)]
        }
    }
}
