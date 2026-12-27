//! Internal people, kinds, categories and the meeting owner (plan D8).

use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_meetings::people::{
    ParticipantRole, Person, Response, category, is_internal_email, is_room_address, meeting_kind,
    meeting_owner, normalise_name,
};
use wrapt_meetings_api::{MeetingCategory as C, MeetingKind as K};

fn user(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(n))
}

fn domains() -> Vec<String> {
    vec!["wrapt.example".into(), "wrapt-labs.example".into()]
}

#[allow(clippy::needless_pass_by_value)]
fn person(n: u128, internal: bool) -> Person {
    Person {
        email: Some(format!(
            "p{n}@{}",
            if internal {
                "wrapt.example"
            } else {
                "northwind.example"
            }
        )),
        display_name: format!("Person {n}"),
        user_id: internal.then(|| user(n)),
        internal,
        is_room: false,
        role: ParticipantRole::Invitee,
        response: Response::Accepted,
        invite_order: usize::try_from(n).unwrap(),
    }
}

#[test]
fn internal_means_a_workspace_domain_exactly_and_ignoring_case() {
    let d = domains();
    assert!(is_internal_email("Maya@Wrapt.Example", &d));
    assert!(is_internal_email(" lee@wrapt-labs.example ", &d));
    assert!(!is_internal_email("lee@northwind.example", &d));
    assert!(!is_internal_email("lee@evil-wrapt.example", &d));
    assert!(!is_internal_email("lee@sub.wrapt.example", &d));
    assert!(!is_internal_email("wrapt.example", &d));
    assert!(!is_internal_email("", &d));
}

#[test]
fn rooms_are_resource_addresses_or_flagged() {
    assert!(is_room_address(
        Some("c_1883@resource.calendar.google.com"),
        false
    ));
    assert!(is_room_address(Some("anyone@wrapt.example"), true));
    assert!(!is_room_address(Some("maya@wrapt.example"), false));
    assert!(!is_room_address(None, false));
}

#[test]
fn a_room_does_not_make_a_meeting_external_or_a_human() {
    let mut room = person(9, false);
    room.is_room = true;
    let mut p = vec![person(1, true), person(2, true), room];
    assert_eq!(meeting_kind(&p), K::Internal);
    p.push(person(3, false));
    assert_eq!(meeting_kind(&p), K::External);
}

#[test]
fn categories_follow_the_invitees() {
    let staff = [user(1), user(2), user(3)];
    // company_wide: every active staff user is an invitee.
    let all = vec![person(1, true), person(2, true), person(3, true)];
    assert_eq!(category(K::Internal, &all, &staff, None), C::CompanyWide);
    // one_on_one: exactly two internal humans.
    let two = vec![person(1, true), person(2, true)];
    assert_eq!(category(K::Internal, &two, &staff, None), C::OneOnOne);
    // team: anything else internal.
    let three_of_four = vec![person(1, true), person(2, true), person(3, true)];
    let staff4 = [user(1), user(2), user(3), user(4)];
    assert_eq!(
        category(K::Internal, &three_of_four, &staff4, None),
        C::Team
    );
    // external meetings are unknown until CRM matching.
    let ext = vec![person(1, true), person(5, false)];
    assert_eq!(category(K::External, &ext, &staff, None), C::Unknown);
}

#[test]
fn rooms_do_not_count_towards_a_one_on_one() {
    let mut room = person(9, false);
    room.is_room = true;
    let p = vec![person(1, true), person(2, true), room];
    assert_eq!(
        category(K::Internal, &p, &[user(1), user(2), user(7)], None),
        C::OneOnOne
    );
}

#[test]
fn a_manual_category_is_kept() {
    let two = vec![person(1, true), person(2, true)];
    assert_eq!(
        category(
            K::Internal,
            &two,
            &[user(1), user(2), user(3)],
            Some(C::Team)
        ),
        C::Team
    );
    assert_eq!(
        category(K::External, &two, &[], Some(C::Candidate)),
        C::Candidate
    );
}

#[test]
fn the_owner_is_the_internal_organiser_first() {
    let mut org = person(4, true);
    org.role = ParticipantRole::Organiser;
    let p = vec![person(1, true), person(2, true), org];
    assert_eq!(meeting_owner(&p, Some(user(2))), Some(user(4)));
}

#[test]
fn an_external_organiser_falls_back_to_the_note_owner() {
    let mut org = person(8, false);
    org.role = ParticipantRole::Organiser;
    let p = vec![person(1, true), person(2, true), org];
    assert_eq!(meeting_owner(&p, Some(user(2))), Some(user(2)));
}

#[test]
fn without_an_organiser_or_note_owner_the_earliest_accepted_internal_invitee_owns_it() {
    let mut declined = person(1, true);
    declined.response = Response::Declined;
    let mut late = person(3, true);
    late.invite_order = 7;
    let mut early = person(2, true);
    early.invite_order = 2;
    let ext = person(0, false);
    let p = vec![declined, late, early, ext];
    assert_eq!(meeting_owner(&p, None), Some(user(2)));
    assert_eq!(meeting_owner(&[person(8, false)], None), None);
}

#[test]
fn names_normalise_case_space_punctuation_and_diacritics() {
    assert_eq!(normalise_name("  Renée   DUBOIS "), "renee dubois");
    assert_eq!(normalise_name("O'Brien, Jo"), "o brien jo");
    assert_eq!(normalise_name(""), "");
}
