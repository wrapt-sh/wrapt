//! Board roles (PRD-11, ADR-0101 section 1, ADR-0009): the effective role of a principal on a
//! board, and what each role allows. Pure functions; the service feeds them the rows it read.
//!
//! `decide` (ADR-0009) is the ceiling every method applies first: visibility, scopes, the agent
//! ceiling and the guest rule. The role narrows it: viewer reads, commenter comments, editor
//! edits, owner manages sharing, archive and delete.

use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_boards_api::BoardRole;
use wrapt_core::principal::{Principal, Role};

/// What a caller does to a board; each needs a minimum role.
// `Comment` is used by the comment policy of plan task 8.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Need {
    /// Reads the board.
    Read,
    /// Comments on it.
    Comment,
    /// Edits it: title, description, versions.
    Write,
    /// Manages it: sharing, archive, delete.
    Own,
}

impl Need {
    /// The lowest role that grants this need.
    pub(crate) const fn minimum(self) -> BoardRole {
        match self {
            Self::Read => BoardRole::Viewer,
            Self::Comment => BoardRole::Commenter,
            Self::Write => BoardRole::Editor,
            Self::Own => BoardRole::Owner,
        }
    }
}

/// Whether `role` grants `need`.
pub(crate) fn allows(role: Option<BoardRole>, need: Need) -> bool {
    role.is_some_and(|r| r >= need.minimum())
}

/// The facts about a board that the role depends on.
pub(crate) struct Access<'a> {
    pub(crate) owner: Uuid,
    pub(crate) visibility: Visibility,
    pub(crate) org_role: BoardRole,
    /// The member rows (principal, role); only the rows that name the caller matter.
    pub(crate) members: &'a [(Uuid, BoardRole)],
}

/// The effective role of `principal` on a board:
///
/// * the owner holds `owner`; a member row gives its role (the highest of the rows that name
///   the caller or one of their groups);
/// * `org` boards give every non-guest at least `org_role`, and organisation admins `owner`;
/// * `restricted` boards give nothing without a row, admins included;
/// * a guest holds only what a row gives, never above `editor`.
pub(crate) fn effective_role(principal: &Principal, access: &Access<'_>) -> Option<BoardRole> {
    if principal.is_system() {
        return Some(BoardRole::Owner);
    }
    let user = principal.user_id.as_uuid();
    let mut role: Option<BoardRole> = (access.owner == user).then_some(BoardRole::Owner);
    for (id, member) in access.members {
        if principal.principal_ids.contains(id) {
            role = role.max(Some(*member));
        }
    }
    if principal.role == Role::Guest {
        return role.map(|r| r.min(BoardRole::Editor));
    }
    if access.visibility == Visibility::Org {
        if principal.role == Role::Admin {
            return Some(BoardRole::Owner);
        }
        role = role.max(Some(access.org_role));
    }
    role
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use wrapt_core::id::UserId;
    use wrapt_core::principal::PrincipalKind;

    fn principal(role: Role) -> Principal {
        Principal::new(UserId::new(), role, PrincipalKind::Session)
    }

    /// The role matrix: org role x visibility x member row x organisation role.
    #[test]
    fn the_full_role_table() {
        use BoardRole::{Commenter, Editor, Owner, Viewer};
        use Visibility::{Org, Restricted};
        type Row = (
            Role,
            Visibility,
            bool,
            BoardRole,
            Option<BoardRole>,
            Option<BoardRole>,
        );
        let table: &[Row] = &[
            // (org role, visibility, is owner, org_role, member row) -> role
            (Role::Admin, Org, false, Viewer, None, Some(Owner)),
            (Role::Admin, Restricted, false, Editor, None, None),
            (
                Role::Admin,
                Restricted,
                false,
                Editor,
                Some(Viewer),
                Some(Viewer),
            ),
            (Role::Admin, Restricted, true, Editor, None, Some(Owner)),
            (Role::Member, Org, false, Viewer, None, Some(Viewer)),
            (Role::Member, Org, false, Commenter, None, Some(Commenter)),
            (Role::Member, Org, false, Editor, None, Some(Editor)),
            (Role::Member, Org, false, Viewer, Some(Editor), Some(Editor)),
            // A row never lowers the board's role for everyone.
            (Role::Member, Org, false, Editor, Some(Viewer), Some(Editor)),
            (Role::Member, Org, true, Viewer, None, Some(Owner)),
            (Role::Member, Restricted, false, Editor, None, None),
            (
                Role::Member,
                Restricted,
                false,
                Editor,
                Some(Commenter),
                Some(Commenter),
            ),
            (
                Role::Member,
                Restricted,
                false,
                Viewer,
                Some(Owner),
                Some(Owner),
            ),
            (Role::Member, Restricted, true, Viewer, None, Some(Owner)),
            (Role::Guest, Org, false, Editor, None, None),
            (Role::Guest, Restricted, false, Editor, None, None),
            (Role::Guest, Org, false, Editor, Some(Viewer), Some(Viewer)),
            // A listed guest is capped below the owner.
            (Role::Guest, Org, false, Viewer, Some(Owner), Some(Editor)),
        ];
        for (role, visibility, owner, org_role, row, expected) in table {
            let p = principal(*role);
            let owner_id = if *owner {
                p.user_id.as_uuid()
            } else {
                Uuid::now_v7()
            };
            let rows: Vec<(Uuid, BoardRole)> = row
                .map(|r| vec![(p.user_id.as_uuid(), r)])
                .unwrap_or_default();
            let access = Access {
                owner: owner_id,
                visibility: *visibility,
                org_role: *org_role,
                members: &rows,
            };
            assert_eq!(
                effective_role(&p, &access),
                *expected,
                "{role:?} {visibility:?} owner={owner} org_role={org_role:?} row={row:?}"
            );
        }
    }

    #[test]
    fn a_group_row_reaches_its_members() {
        let group = Uuid::now_v7();
        let p = principal(Role::Member).with_groups([group]);
        let rows = [(group, BoardRole::Editor)];
        let access = Access {
            owner: Uuid::now_v7(),
            visibility: Visibility::Restricted,
            org_role: BoardRole::Viewer,
            members: &rows,
        };
        assert_eq!(effective_role(&p, &access), Some(BoardRole::Editor));
    }

    #[test]
    fn the_system_principal_owns_everything() {
        let access = Access {
            owner: Uuid::now_v7(),
            visibility: Visibility::Restricted,
            org_role: BoardRole::Viewer,
            members: &[],
        };
        assert_eq!(
            effective_role(&Principal::system(), &access),
            Some(BoardRole::Owner)
        );
    }

    #[test]
    fn each_need_has_its_minimum_role() {
        use BoardRole::{Commenter, Editor, Owner, Viewer};
        let needs = [Need::Read, Need::Comment, Need::Write, Need::Own];
        let table: [(Option<BoardRole>, [bool; 4]); 5] = [
            (None, [false, false, false, false]),
            (Some(Viewer), [true, false, false, false]),
            (Some(Commenter), [true, true, false, false]),
            (Some(Editor), [true, true, true, false]),
            (Some(Owner), [true, true, true, true]),
        ];
        for (role, allowed) in table {
            for (need, expected) in needs.iter().zip(allowed) {
                assert_eq!(allows(role, *need), expected, "{role:?} {need:?}");
            }
        }
    }
}
