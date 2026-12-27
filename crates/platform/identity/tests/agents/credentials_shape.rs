//! The credentials-shaped input of `Identity::resolve` and the accessors of `Authentication`
//! (plan D15). No database needed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use rstest::rstest;
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::auth::{Authorization, Credentials};
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role, Scope, ScopeSet};
use wrapt_identity::{
    Authentication, DataClass, DataClassSet, Listener, SESSION_COOKIE, SessionInfo,
};

const SESSION_VALUE: &str = "sess-FICTIONAL-7f3a9c";
const BEARER_VALUE: &str = "hrn_pat_FICTIONAL_b41d77";
const CSRF_VALUE: &str = "csrf-FICTIONAL-5e02aa";

#[test]
fn the_https_cookie_name_is_the_shared_constant() {
    assert_eq!(SESSION_COOKIE, "__Host-wrapt_session");
    assert_eq!(wrapt_identity::DEV_HTTP_SESSION_COOKIE, "wrapt_session");
    // One constant for both layers: identity re-exports the core one.
    assert_eq!(SESSION_COOKIE, wrapt_core::auth::SESSION_COOKIE);
    let _same: wrapt_core::auth::Listener = Listener::Public;
}

#[rstest]
#[case("Bearer abc", Authorization::Bearer("abc".to_owned()))]
#[case("bearer abc", Authorization::Bearer("abc".to_owned()))]
#[case("BEARER   abc  ", Authorization::Bearer("abc".to_owned()))]
#[case("Basic dXNlcjpwYXNz", Authorization::Other)]
#[case("Bearer", Authorization::Other)]
#[case("Bearer   ", Authorization::Other)]
#[case("abc", Authorization::Other)]
#[case("", Authorization::Other)]
fn authorization_header_parsing(#[case] value: &str, #[case] expected: Authorization) {
    assert_eq!(Authorization::parse(value), expected);
}

#[test]
fn debug_redacts_the_session_and_the_bearer_token() {
    let c = Credentials {
        listener: Listener::Public,
        session: Some(SESSION_VALUE.to_owned()),
        authorization: Some(Authorization::Bearer(BEARER_VALUE.to_owned())),
        client_ip: Some("192.0.2.7".parse().unwrap()),
        sandbox: None,
    };
    let text = format!("{c:?} {:?}", c.authorization);
    assert!(!text.contains(SESSION_VALUE), "{text}");
    assert!(!text.contains(BEARER_VALUE), "{text}");
    assert!(text.contains("<redacted>"), "{text}");
    assert!(text.contains("192.0.2.7"), "{text}");
    assert_eq!(format!("{:?}", Authorization::Other), "Other");
}

fn session_auth(principal: Principal) -> Authentication {
    Authentication::Session {
        principal: Arc::new(principal),
        session: SessionInfo {
            id: Uuid::now_v7(),
            csrf_token: CSRF_VALUE.to_owned(),
            auth_time: None,
        },
    }
}

fn pat_auth(principal: Principal) -> Authentication {
    Authentication::Pat {
        principal: Arc::new(principal),
        token_id: Uuid::now_v7(),
    }
}

#[test]
fn accessors_of_a_session() {
    let user = UserId::new();
    let a = session_auth(Principal::new(user, Role::Member, PrincipalKind::Session));
    let Authentication::Session { session, .. } = &a else {
        panic!("session")
    };
    assert_eq!(a.principal().unwrap().kind, PrincipalKind::Session);
    assert_eq!(a.subject(), Some(user.as_uuid()));
    assert_eq!(a.credential_id(), Some(session.id));
    assert_eq!(a.csrf_token(), Some(CSRF_VALUE));
    assert_eq!(a.actor(), Some(Actor::User { user_id: user }));
    assert!(a.access_fingerprint().is_some());
}

#[test]
fn accessors_of_a_pat() {
    let user = UserId::new();
    let a = pat_auth(Principal::new(user, Role::Member, PrincipalKind::Pat));
    let Authentication::Pat { token_id, .. } = &a else {
        panic!("pat")
    };
    assert_eq!(a.principal().unwrap().kind, PrincipalKind::Pat);
    assert_eq!(a.subject(), Some(user.as_uuid()));
    assert_eq!(a.credential_id(), Some(*token_id));
    assert_eq!(a.csrf_token(), None);
}

#[test]
fn accessors_of_anonymous_are_none() {
    let a = Authentication::Anonymous;
    assert_eq!(a.subject(), None);
    assert_eq!(a.credential_id(), None);
    assert_eq!(a.csrf_token(), None);
    assert_eq!(a.access_fingerprint(), None);
}

fn classes(list: &[DataClass]) -> DataClassSet {
    list.iter().copied().collect()
}

fn scopes(list: &[&str]) -> ScopeSet {
    list.iter().map(|s| s.parse::<Scope>().unwrap()).collect()
}

fn fingerprint(a: &Authentication) -> String {
    a.access_fingerprint().expect("fingerprint")
}

#[test]
fn the_fingerprint_is_opaque_hex_and_stable_for_the_same_principal() {
    let user = UserId::new();
    let group = Uuid::now_v7();
    let make = || {
        session_auth(
            Principal::new(user, Role::Member, PrincipalKind::Session)
                .with_groups([group])
                .with_data_classes(classes(&[DataClass::Revenue])),
        )
    };
    let fp = fingerprint(&make());
    assert_eq!(fp.len(), 64);
    assert!(fp.bytes().all(|b| b.is_ascii_hexdigit()), "{fp}");
    assert_eq!(fp, fingerprint(&make()));
    // The credential id and the session's csrf token are not part of what it may do.
    assert_eq!(
        fingerprint(&session_auth(
            Principal::new(user, Role::Member, PrincipalKind::Session)
                .with_groups([group])
                .with_data_classes(classes(&[DataClass::Revenue]))
        )),
        fp
    );
}

#[test]
fn the_fingerprint_changes_exactly_when_access_changes() {
    let user = UserId::new();
    let g1 = Uuid::now_v7();
    let g2 = Uuid::now_v7();
    let base = || Principal::new(user, Role::Member, PrincipalKind::Pat);
    let fp = |p: Principal| fingerprint(&pat_auth(p));

    let reference = fp(base()
        .with_groups([g1])
        .with_data_classes(classes(&[DataClass::Revenue]))
        .with_scopes(scopes(&["tasks:read", "dc:revenue"])));

    // Group order does not matter (the principal sorts them), nothing else changed.
    assert_eq!(
        reference,
        fp(base()
            .with_groups([g1])
            .with_data_classes(classes(&[DataClass::Revenue]))
            .with_scopes(scopes(&["dc:revenue", "tasks:read"])))
    );
    // Role, groups, classes and scopes each change it.
    let changed = [
        fp(Principal::new(user, Role::Admin, PrincipalKind::Pat)
            .with_groups([g1])
            .with_data_classes(classes(&[DataClass::Revenue]))
            .with_scopes(scopes(&["tasks:read", "dc:revenue"]))),
        fp(base()
            .with_groups([g1, g2])
            .with_data_classes(classes(&[DataClass::Revenue]))
            .with_scopes(scopes(&["tasks:read", "dc:revenue"]))),
        fp(base()
            .with_groups([g1])
            .with_data_classes(classes(&[DataClass::Revenue, DataClass::CrmPii]))
            .with_scopes(scopes(&["tasks:read", "dc:revenue", "dc:crm.pii"]))),
        fp(base()
            .with_groups([g1])
            .with_data_classes(classes(&[DataClass::Revenue]))
            .with_scopes(scopes(&["tasks:write", "dc:revenue"]))),
        fp(base()
            .with_groups([g1])
            .with_data_classes(classes(&[DataClass::Revenue]))),
    ];
    for (i, c) in changed.iter().enumerate() {
        assert_ne!(*c, reference, "variation {i}");
    }
    let mut all = changed.to_vec();
    all.push(reference);
    all.sort();
    all.dedup();
    assert_eq!(all.len(), 6, "all variations differ from each other");
}

#[test]
fn a_held_class_outside_the_scopes_does_not_change_the_fingerprint() {
    // Effective classes are what counts: `crm_pii` held but not in the token's scopes.
    let user = UserId::new();
    let with = |held: &[DataClass]| {
        fingerprint(&pat_auth(
            Principal::new(user, Role::Member, PrincipalKind::Pat)
                .with_data_classes(classes(held))
                .with_scopes(scopes(&["dc:revenue"])),
        ))
    };
    assert_eq!(
        with(&[DataClass::Revenue]),
        with(&[DataClass::Revenue, DataClass::CrmPii])
    );
}
