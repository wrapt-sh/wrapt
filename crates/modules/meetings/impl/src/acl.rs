//! The one ACL function of Meetings (plan D11): every place that registers or changes a meeting's
//! graph entity, its row or an event snapshot calls [`meeting_acl`].

use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::id::UserId;
use wrapt_core::principal::DataClass;
use wrapt_graph::Acl;

/// What decides who can see a meeting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AclInput {
    /// Some capture of the meeting is imported (a skipped, failed or removed note is not).
    pub has_content: bool,
    /// A native video recording of the meeting is being fetched or stored (CC1b D4a). Media is
    /// a second kind of content: it gates the private class, but never makes a meeting `org`.
    pub has_media: bool,
    /// The meeting is classified (not waiting for the calendar, plan D3a).
    pub classified: bool,
    /// The effective privacy is private.
    pub private: bool,
    /// The internal participants that have user accounts.
    pub participants: Vec<UserId>,
    /// The meeting owner.
    pub owner: Option<UserId>,
}

/// The ACL of a meeting.
///
/// * imported content, classified, standard: `org`, no principals, no class;
/// * imported content or a native video recording, classified, private: `restricted` to the
///   internal participants and the owner, data class `recordings.private` (media never makes a
///   meeting `org`: only imported text does, CC1b D4a);
/// * anything else (no imported content, skipped, failed, classification pending): `restricted`
///   to the same people, no class. Calendar titles are not shown org-wide.
#[must_use]
pub fn meeting_acl(input: &AclInput) -> Acl {
    if input.has_content && input.classified && !input.private {
        return Acl::org();
    }
    let mut principals: Vec<Uuid> = input
        .participants
        .iter()
        .chain(input.owner.iter())
        .map(UserId::as_uuid)
        .collect();
    principals.sort_unstable();
    principals.dedup();
    Acl {
        visibility: Visibility::Restricted,
        principals,
        data_class: ((input.has_content || input.has_media) && input.classified && input.private)
            .then_some(DataClass::RecordingsPrivate),
    }
}

/// Whether everyone who can read a meeting can also read `entity`: the test for an entity key
/// the model named (plan D9). An entity gated by a data class covers only a meeting gated by
/// the same class; a restricted entity covers only a restricted meeting whose principals are
/// all among its own.
#[must_use]
pub fn audience_covers(entity: &Acl, meeting: &Acl) -> bool {
    if let Some(class) = entity.data_class
        && meeting.data_class != Some(class)
    {
        return false;
    }
    match entity.visibility {
        Visibility::Org => true,
        Visibility::Restricted => {
            meeting.visibility == Visibility::Restricted
                && meeting
                    .principals
                    .iter()
                    .all(|p| entity.principals.contains(p))
        }
    }
}
