//! The one ACL function of plan D11.

use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::id::UserId;
use wrapt_core::principal::DataClass;
use wrapt_meetings::{AclInput, meeting_acl};

fn uid(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(n))
}

fn input(has_content: bool, classified: bool, private: bool) -> AclInput {
    AclInput {
        has_media: false,
        has_content,
        classified,
        private,
        participants: vec![uid(3), uid(2), uid(3)],
        owner: Some(uid(1)),
    }
}

#[test]
fn imported_standard_content_is_org_with_no_principals_and_no_class() {
    let acl = meeting_acl(&input(true, true, false));
    assert_eq!(acl.visibility, Visibility::Org);
    assert!(acl.principals.is_empty());
    assert_eq!(acl.data_class, None);
}

#[test]
fn private_content_is_restricted_to_participants_and_owner_with_the_private_class() {
    let acl = meeting_acl(&input(true, true, true));
    assert_eq!(acl.visibility, Visibility::Restricted);
    let mut want = vec![uid(1).as_uuid(), uid(2).as_uuid(), uid(3).as_uuid()];
    want.sort_unstable();
    assert_eq!(
        acl.principals, want,
        "sorted, de-duplicated, owner included"
    );
    assert_eq!(acl.data_class, Some(DataClass::RecordingsPrivate));
}

#[test]
fn no_content_or_pending_classification_is_restricted_without_a_class() {
    for (content, classified, private) in [
        (false, true, false),
        (false, true, true),
        (true, false, false),
        (true, false, true),
        (false, false, false),
    ] {
        let acl = meeting_acl(&input(content, classified, private));
        assert_eq!(
            acl.visibility,
            Visibility::Restricted,
            "{content} {classified} {private}"
        );
        assert_eq!(acl.principals.len(), 3);
        assert_eq!(acl.data_class, None, "{content} {classified} {private}");
    }
}

#[test]
fn a_meeting_without_an_owner_lists_its_participants_only() {
    let mut i = input(true, true, true);
    i.owner = None;
    assert_eq!(meeting_acl(&i).principals.len(), 2);
}

#[test]
fn media_gates_the_private_class_but_never_makes_a_meeting_org_visible() {
    // CC1b D4a: a private, classified meeting with a video and no Granola text carries the class.
    let mut private = input(false, true, true);
    private.has_media = true;
    let acl = meeting_acl(&private);
    assert_eq!(acl.visibility, Visibility::Restricted);
    assert_eq!(acl.data_class, Some(DataClass::RecordingsPrivate));
    // A standard meeting with a video and no text stays restricted and has no class.
    let mut standard = input(false, true, false);
    standard.has_media = true;
    let acl = meeting_acl(&standard);
    assert_eq!(acl.visibility, Visibility::Restricted);
    assert_eq!(acl.data_class, None);
    // Not classified yet: no class either.
    let mut waiting = input(false, false, true);
    waiting.has_media = true;
    assert_eq!(meeting_acl(&waiting).data_class, None);
}
