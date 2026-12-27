//! Space roles (plan D3): the effective role of a principal in a space, and what each role
//! allows. Pure functions; the service feeds them the rows it read and locked.

use uuid::Uuid;
use wrapt_core::principal::{Principal, Role};
use wrapt_notes_api::{SpaceKind, SpaceRole};

/// What a caller does to a page or a space; each needs a minimum role.
// Read, Comment and Write are used by the page groups (D to H).
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Need {
    /// Reads pages.
    Read,
    /// Comments on pages.
    Comment,
    /// Writes pages (body, title, icon, create, attach, move within the space).
    Write,
    /// Manages the space and its members.
    Admin,
}

impl Need {
    /// The lowest role that grants this need.
    pub(crate) const fn minimum(self) -> SpaceRole {
        match self {
            Self::Read => SpaceRole::Viewer,
            Self::Comment => SpaceRole::Commenter,
            Self::Write => SpaceRole::Editor,
            Self::Admin => SpaceRole::Admin,
        }
    }
}

/// Whether `role` grants `need`.
pub(crate) fn allows(role: Option<SpaceRole>, need: Need) -> bool {
    role.is_some_and(|r| r >= need.minimum())
}

/// The effective role of `principal` in a space (plan D3):
///
/// * private: `admin` for the owner, none for anyone else;
/// * restricted: the member row's role, none without one;
/// * workspace: organisation admins hold `admin`; otherwise the member row's role, else the
///   space's default role for members, none for guests.
pub(crate) fn effective_role(
    principal: &Principal,
    kind: SpaceKind,
    owner: Option<Uuid>,
    default_role: SpaceRole,
    member_row: Option<SpaceRole>,
) -> Option<SpaceRole> {
    match kind {
        SpaceKind::Private => {
            (owner == Some(principal.user_id.as_uuid())).then_some(SpaceRole::Admin)
        }
        SpaceKind::Restricted => member_row,
        SpaceKind::Workspace => {
            if principal.role == Role::Admin {
                return Some(SpaceRole::Admin);
            }
            member_row.or_else(|| (principal.role != Role::Guest).then_some(default_role))
        }
    }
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

    #[test]
    fn private_spaces_belong_to_their_owner_alone() {
        let owner = principal(Role::Member);
        let other = principal(Role::Admin);
        let id = Some(owner.user_id.as_uuid());
        let role =
            |p: &Principal| effective_role(p, SpaceKind::Private, id, SpaceRole::Editor, None);
        assert_eq!(role(&owner), Some(SpaceRole::Admin));
        assert_eq!(role(&other), None);
    }

    #[test]
    fn restricted_spaces_need_a_member_row_even_for_admins() {
        let admin = principal(Role::Admin);
        let role = |p: &Principal, row| {
            effective_role(p, SpaceKind::Restricted, None, SpaceRole::Editor, row)
        };
        assert_eq!(role(&admin, None), None);
        assert_eq!(
            role(&admin, Some(SpaceRole::Viewer)),
            Some(SpaceRole::Viewer)
        );
    }

    #[test]
    fn workspace_spaces_default_for_members_and_admin_for_org_admins() {
        let role = |p: &Principal, default, row| {
            effective_role(p, SpaceKind::Workspace, None, default, row)
        };
        let member = principal(Role::Member);
        assert_eq!(
            role(&member, SpaceRole::Viewer, None),
            Some(SpaceRole::Viewer)
        );
        assert_eq!(
            role(&member, SpaceRole::Viewer, Some(SpaceRole::Admin)),
            Some(SpaceRole::Admin)
        );
        // A row can lower the default too.
        assert_eq!(
            role(&member, SpaceRole::Editor, Some(SpaceRole::Viewer)),
            Some(SpaceRole::Viewer)
        );
        let admin = principal(Role::Admin);
        assert_eq!(
            role(&admin, SpaceRole::Viewer, Some(SpaceRole::Viewer)),
            Some(SpaceRole::Admin)
        );
        let guest = principal(Role::Guest);
        assert_eq!(role(&guest, SpaceRole::Editor, None), None);
    }

    #[test]
    fn each_need_has_its_minimum_role() {
        assert!(allows(Some(SpaceRole::Viewer), Need::Read));
        assert!(!allows(Some(SpaceRole::Viewer), Need::Comment));
        assert!(allows(Some(SpaceRole::Commenter), Need::Comment));
        assert!(!allows(Some(SpaceRole::Commenter), Need::Write));
        assert!(allows(Some(SpaceRole::Editor), Need::Write));
        assert!(!allows(Some(SpaceRole::Editor), Need::Admin));
        assert!(allows(Some(SpaceRole::Admin), Need::Admin));
        assert!(!allows(None, Need::Read));
    }

    /// The role matrix of plan D3: principal role x space kind x member row x default role.
    #[test]
    fn the_full_role_table() {
        use SpaceKind::{Private, Restricted, Workspace};
        use SpaceRole::{Admin, Commenter, Editor, Viewer};
        // (org role, kind, owner?, default role, member row) -> effective role
        type Row = (
            Role,
            SpaceKind,
            bool,
            SpaceRole,
            Option<SpaceRole>,
            Option<SpaceRole>,
        );
        let table: &[Row] = &[
            (Role::Admin, Workspace, false, Viewer, None, Some(Admin)),
            (
                Role::Admin,
                Workspace,
                false,
                Viewer,
                Some(Viewer),
                Some(Admin),
            ),
            (Role::Admin, Restricted, false, Editor, None, None),
            (
                Role::Admin,
                Restricted,
                false,
                Editor,
                Some(Commenter),
                Some(Commenter),
            ),
            (Role::Admin, Private, false, Editor, None, None),
            (Role::Admin, Private, true, Editor, None, Some(Admin)),
            (Role::Member, Workspace, false, Viewer, None, Some(Viewer)),
            (
                Role::Member,
                Workspace,
                false,
                Commenter,
                None,
                Some(Commenter),
            ),
            (Role::Member, Workspace, false, Editor, None, Some(Editor)),
            (
                Role::Member,
                Workspace,
                false,
                Viewer,
                Some(Admin),
                Some(Admin),
            ),
            (
                Role::Member,
                Workspace,
                false,
                Editor,
                Some(Viewer),
                Some(Viewer),
            ),
            (Role::Member, Restricted, false, Editor, None, None),
            (
                Role::Member,
                Restricted,
                false,
                Viewer,
                Some(Editor),
                Some(Editor),
            ),
            (
                Role::Member,
                Restricted,
                false,
                Viewer,
                Some(Admin),
                Some(Admin),
            ),
            (Role::Member, Private, false, Editor, None, None),
            (Role::Member, Private, true, Viewer, None, Some(Admin)),
            (Role::Guest, Workspace, false, Editor, None, None),
            (Role::Guest, Restricted, false, Editor, None, None),
            (Role::Guest, Private, false, Editor, None, None),
        ];
        for (role, kind, owner, default, row, expected) in table {
            let p = principal(*role);
            let owner_id = if *owner {
                Some(p.user_id.as_uuid())
            } else if *kind == Private {
                Some(Uuid::now_v7())
            } else {
                None
            };
            assert_eq!(
                effective_role(&p, *kind, owner_id, *default, *row),
                *expected,
                "{role:?} {kind:?} owner={owner} default={default:?} row={row:?}"
            );
        }
    }

    /// Role x need: each role allows its own level and everything below.
    #[test]
    fn the_role_by_action_table() {
        use SpaceRole::{Admin, Commenter, Editor, Viewer};
        let needs = [Need::Read, Need::Comment, Need::Write, Need::Admin];
        let table: [(Option<SpaceRole>, [bool; 4]); 5] = [
            (None, [false, false, false, false]),
            (Some(Viewer), [true, false, false, false]),
            (Some(Commenter), [true, true, false, false]),
            (Some(Editor), [true, true, true, false]),
            (Some(Admin), [true, true, true, true]),
        ];
        for (role, allowed) in table {
            for (need, expected) in needs.iter().zip(allowed) {
                assert_eq!(allows(role, *need), expected, "{role:?} {need:?}");
            }
        }
    }
}
