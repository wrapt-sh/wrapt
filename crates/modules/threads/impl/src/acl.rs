//! The one ACL function (plan D9; threads-ux-v2 D5).
//!
//! [`compute`] derives a thread's visibility, principals and data class from its inputs. The
//! module row, the graph entity, the search document, every event's `AclSnapshot` and the stream
//! authorizer all use its result, and it is recomputed in the transaction of any change to the
//! members, privacy or context refs, so people who lose access lose it at once.
//!
//! * **Classes**: every restricted class the thread's grants have carried, never lowered,
//!   because the transcript, blobs and context may already hold such content. The **data class**
//!   is the first of them in the fixed order (`revenue`, `crm.pii`, `recordings.private`,
//!   `analytics.pii`), the one the platform's single-class projections carry (ADR-0009).
//! * **Restricted** when the owner made the thread private, `source_principals` is set (a
//!   context ref the thread read was itself restricted, for example a private meeting) or the
//!   thread carries two or more classes.
//! * **Principals**: with two or more classes, the members who hold every class, of them only
//!   those who reach the sources when `source_principals` is set; else `source_principals` when
//!   set (the members who reach them when private); else the members when private; else, for an
//!   organisation-visible thread, the guest members only, because ADR-0009's organisation
//!   visibility excludes guests that are not in the ACL.
//!
//! A source's principals are not only people: a restricted space, a page share or a group is in
//! them as a membership set (ADR-0009). Who of the members reaches them is therefore asked of the
//! members' principals (`Service::member_access`), not of the list itself.
//!
//! Authorization is [`wrapt_authz::decide`] as built: administrators get no bypass of a class
//! or of a restricted ACL, and ACL membership never bypasses a class. The stored principals are a
//! projection of *people*: they cannot see a credential's narrowing or a class lost a moment ago,
//! so [`can_read`] checks every class of the thread against the caller's effective classes on
//! every read path.

use std::str::FromStr;

use uuid::Uuid;
use wrapt_authz::{Resource, Visibility, effective_classes};
use wrapt_core::principal::{DataClass, DataClassSet, Principal};
use wrapt_events::AclSnapshot;
use wrapt_graph::Acl;
use wrapt_threads_api::ThreadsError;

use crate::service::unavailable;

/// What the ACL depends on.
#[derive(Debug, Clone, Copy)]
pub struct AclInput<'a> {
    /// The owner made the thread private.
    pub private: bool,
    /// The restricted classes the thread has carried.
    pub classes: &'a [DataClass],
    /// Principals every restricted context ref allowed, intersected over time.
    pub source_principals: Option<&'a [Uuid]>,
    /// Owner, collaborators and viewers.
    pub members: &'a [Uuid],
    /// The members that are guests.
    pub guests: &'a [Uuid],
    /// The members that hold every class (only read with two or more classes).
    pub holders: &'a [Uuid],
    /// The members that reach the sources (only read with `source_principals`).
    pub reaching: &'a [Uuid],
}

/// The computed ACL columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadAcl {
    /// `org` or `restricted`.
    pub visibility: Visibility,
    /// Sorted, deduplicated principals.
    pub principals: Vec<Uuid>,
    /// The data class gating the content: the primary class (the first in the fixed order).
    pub data_class: Option<DataClass>,
    /// Every class of the thread, in the fixed order.
    pub classes: Vec<DataClass>,
    /// The platform project of the thread; set by the stored row, so every event, the graph and
    /// the realtime and inbox consumers carry it (ADR-0112). `compute` leaves it empty.
    pub project_id: Option<Uuid>,
}

/// Computes the ACL of a thread.
#[must_use]
pub fn compute(input: &AclInput<'_>) -> ThreadAcl {
    let classes: Vec<DataClass> = DataClass::ALL
        .iter()
        .copied()
        .filter(|c| input.classes.contains(c))
        .collect();
    let multi = classes.len() >= 2;
    let restricted = input.private || input.source_principals.is_some() || multi;
    let mut principals: Vec<Uuid> = if multi {
        // The members who hold every class, narrowed by any source restriction.
        input
            .holders
            .iter()
            .copied()
            .filter(|p| input.members.contains(p))
            .filter(|p| input.source_principals.is_none() || input.reaching.contains(p))
            .collect()
    } else {
        match (input.source_principals, input.private) {
            (Some(_), true) => input
                .reaching
                .iter()
                .copied()
                .filter(|p| input.members.contains(p))
                .collect(),
            (Some(source), false) => source.to_vec(),
            (None, true) => input.members.to_vec(),
            (None, false) => input.guests.to_vec(),
        }
    };
    principals.sort_unstable();
    principals.dedup();
    ThreadAcl {
        visibility: if restricted {
            Visibility::Restricted
        } else {
            Visibility::Org
        },
        principals,
        data_class: classes.first().copied(),
        classes,
        project_id: None,
    }
}

/// Whether `p` may read content of a thread carrying `classes`: every class must be among the
/// caller's effective classes (held, intersected with the credential's `dc:` scopes, minus
/// `secrets` for an agent). The platform itself is always allowed.
#[must_use]
pub fn classes_readable(p: &Principal, classes: &[DataClass]) -> bool {
    p.is_system() || {
        let effective = effective_classes(p);
        classes.iter().all(|c| effective.contains(*c))
    }
}

/// [`classes_readable`] for a stored thread. Every Threads read path calls this next to the
/// visibility decision: list and detail SQL (`repo::push_visible`), `require_row`, the stream
/// authorizer, the console, the MCP tools, blobs, inbox actions, members and handover.
#[must_use]
pub(crate) fn can_read(p: &Principal, row: &crate::repo::ThreadRow) -> bool {
    row.class_set()
        .is_ok_and(|classes| classes_readable(p, &classes))
}

impl ThreadAcl {
    /// The graph entity's ACL.
    #[must_use]
    pub fn to_graph(&self) -> Acl {
        Acl {
            visibility: self.visibility,
            principals: self.principals.clone(),
            data_class: self.data_class,
        }
    }

    /// Every class of the thread as a set (the graph entity's class set).
    #[must_use]
    pub fn class_set(&self) -> DataClassSet {
        // The union with the primary keeps a row whose set column lags the primary correct.
        self.classes
            .iter()
            .copied()
            .chain(self.data_class)
            .collect()
    }

    /// The snapshot every event of the thread carries: the primary class and, with two or more
    /// classes, the whole set (ADR-0009 as built, multi-class entities).
    #[must_use]
    pub fn to_snapshot(&self) -> AclSnapshot {
        AclSnapshot {
            project_id: self.project_id,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            besides_contacts: None,
            data_classes: Vec::new(),
            visibility: match self.visibility {
                Visibility::Org => wrapt_events::Visibility::Org,
                Visibility::Restricted => wrapt_events::Visibility::Restricted,
            },
            principals: self.principals.clone(),
            data_class: self.data_class.map(|c| c.to_string()),
        }
        .with_classes(self.class_set())
    }

    /// The authz resource of the thread with id `id`.
    #[must_use]
    pub fn resource<'a>(&'a self, id: Uuid) -> Resource<'a> {
        Resource {
            id,
            module: wrapt_threads_api::MODULE,
            visibility: self.visibility,
            acl_principals: &self.principals,
            data_class: self.data_class,
        }
    }
}

/// Parses a stored data class.
///
/// # Errors
/// [`ThreadsError::Unavailable`] for a value the schema should not hold.
pub fn parse_class(value: Option<&str>) -> Result<Option<DataClass>, ThreadsError> {
    value
        .map(DataClass::from_str)
        .transpose()
        .map_err(unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn base<'a>(members: &'a [Uuid], guests: &'a [Uuid]) -> AclInput<'a> {
        AclInput {
            private: false,
            classes: &[],
            source_principals: None,
            members,
            guests,
            holders: &[],
            reaching: &[],
        }
    }

    #[test]
    fn an_open_thread_is_org_visible_and_lists_only_guests() {
        let members = [id(1), id(2), id(3)];
        let acl = compute(&base(&members, &[id(3)]));
        assert_eq!(acl.visibility, Visibility::Org);
        assert_eq!(acl.principals, vec![id(3)]);
        assert_eq!(acl.data_class, None);
    }

    #[test]
    fn private_means_the_members() {
        let members = [id(2), id(1)];
        let acl = compute(&AclInput {
            private: true,
            ..base(&members, &[])
        });
        assert_eq!(acl.visibility, Visibility::Restricted);
        assert_eq!(acl.principals, vec![id(1), id(2)]);
    }

    #[test]
    fn source_principals_narrow_and_private_intersects_with_members() {
        let members = [id(1), id(2), id(9)];
        let source = [id(2), id(3), id(9)];
        let restricted = compute(&AclInput {
            source_principals: Some(&source),
            ..base(&members, &[])
        });
        assert_eq!(restricted.visibility, Visibility::Restricted);
        assert_eq!(restricted.principals, vec![id(2), id(3), id(9)]);
        // Private: the members who reach the source, also through a membership set (9 is in the
        // space `3`, which is all the source names), and nobody who is not a member.
        let both = compute(&AclInput {
            private: true,
            source_principals: Some(&source),
            reaching: &[id(2), id(9), id(7)],
            ..base(&members, &[])
        });
        assert_eq!(both.principals, vec![id(2), id(9)]);
    }

    #[test]
    fn one_class_is_the_data_class_and_keeps_the_thread_org_visible() {
        let members = [id(1)];
        let acl = compute(&AclInput {
            classes: &[DataClass::Revenue],
            ..base(&members, &[])
        });
        assert_eq!(acl.data_class, Some(DataClass::Revenue));
        assert_eq!(acl.visibility, Visibility::Org);
        assert_eq!(acl.to_snapshot().data_class.as_deref(), Some("revenue"));
        assert_eq!(acl.to_graph().data_class, Some(DataClass::Revenue));
    }

    #[test]
    fn two_classes_pick_the_first_in_the_fixed_order_and_restrict_to_holders() {
        let members = [id(1), id(2), id(3)];
        let acl = compute(&AclInput {
            // Given out of order on purpose.
            classes: &[DataClass::AnalyticsPii, DataClass::CrmPii],
            holders: &[id(2), id(1), id(9)],
            ..base(&members, &[id(3)])
        });
        assert_eq!(acl.data_class, Some(DataClass::CrmPii));
        assert_eq!(acl.classes, [DataClass::CrmPii, DataClass::AnalyticsPii]);
        assert_eq!(acl.visibility, Visibility::Restricted);
        // Holders who are members only; the non-member holder and the guest are out.
        assert_eq!(acl.principals, vec![id(1), id(2)]);
    }

    #[test]
    fn two_classes_intersect_with_a_source_restriction() {
        let members = [id(1), id(2)];
        let source = [id(7)];
        let acl = compute(&AclInput {
            classes: &[DataClass::Revenue, DataClass::CrmPii],
            holders: &[id(1), id(2)],
            source_principals: Some(&source),
            reaching: &[id(2)],
            ..base(&members, &[])
        });
        assert_eq!(acl.principals, vec![id(2)]);
    }

    #[test]
    fn classes_are_readable_only_when_every_one_is_effective() {
        use wrapt_core::principal::{DataClassSet, PrincipalKind, Role};
        let both = [DataClass::Revenue, DataClass::CrmPii];
        let holder = Principal::new(
            wrapt_core::id::UserId::from_uuid(id(1)),
            Role::Member,
            PrincipalKind::Pat,
        )
        .with_data_classes(both.into_iter().collect::<DataClassSet>());
        assert!(classes_readable(&holder, &both));
        let narrowed = holder.clone().with_scopes(
            [
                "threads:read".parse().unwrap(),
                "dc:revenue".parse().unwrap(),
            ]
            .into_iter()
            .collect(),
        );
        assert!(!classes_readable(&narrowed, &both));
        assert!(classes_readable(&narrowed, &[DataClass::Revenue]));
        assert!(classes_readable(&narrowed, &[]));
        assert!(classes_readable(&Principal::system(), &both));
    }
}
