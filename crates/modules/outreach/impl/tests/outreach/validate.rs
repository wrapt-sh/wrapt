//! The pure checks of a send request: recipients, header injection, sizes, source shapes, the
//! fingerprint and the server key.

use uuid::Uuid;
use wrapt_outreach::testkit::validate::{check, domains, fingerprint, server_key, source_shape_ok};
use wrapt_outreach_api::{OutreachSendBody, SourceKind, SourceRef};

fn body() -> OutreachSendBody {
    OutreachSendBody {
        to: vec!["ana@acme.example".into()],
        cc: vec![],
        subject: "Hello".into(),
        body_md: "Hi **Ana**".into(),
        source_ref: None,
        subject_refs: vec![],
    }
}

fn codes(b: &OutreachSendBody) -> Vec<(String, String)> {
    check(b).into_iter().map(|e| (e.pointer, e.code)).collect()
}

fn pair(p: &str, c: &str) -> (String, String) {
    (p.to_owned(), c.to_owned())
}

#[test]
fn a_plain_message_is_valid() {
    assert!(check(&body()).is_empty());
}

#[test]
fn recipients_are_1_to_20_together() {
    let mut b = body();
    b.to = vec![];
    assert_eq!(codes(&b), vec![pair("/to", "too_many_recipients")]);
    b.to = (0..15).map(|i| format!("a{i}@acme.example")).collect();
    b.cc = (0..5).map(|i| format!("c{i}@acme.example")).collect();
    assert!(check(&b).is_empty(), "20 in total is allowed");
    b.cc.push("one-more@acme.example".into());
    assert_eq!(codes(&b), vec![pair("/to", "too_many_recipients")]);
}

#[test]
fn bad_addresses_and_line_breaks_are_told_apart() {
    for bad in [
        "no-at.example",
        "a@b",
        "a b@acme.example",
        "<a@acme.example>",
        "a@acme..example",
        "@acme.example",
        "a@@acme.example",
        "ünï@acme.example",
        "a,b@acme.example",
    ] {
        let mut b = body();
        b.to = vec![bad.into()];
        assert_eq!(codes(&b), vec![pair("/to/0", "invalid_recipient")], "{bad}");
    }
    let mut b = body();
    b.cc = vec!["ana@acme.example\r\nBcc: eve@evil.example".into()];
    assert_eq!(codes(&b), vec![pair("/cc/0", "header_injection")]);
}

#[test]
fn the_subject_is_one_line_of_1_to_200_characters() {
    let mut b = body();
    b.subject = "Hi\nBcc: eve@evil.example".into();
    assert_eq!(codes(&b), vec![pair("/subject", "header_injection")]);
    b.subject = "x".repeat(201);
    assert_eq!(codes(&b), vec![pair("/subject", "subject_too_long")]);
    b.subject = "é".repeat(200);
    assert!(check(&b).is_empty(), "characters, not bytes");
    b.subject = "  ".into();
    assert_eq!(codes(&b), vec![pair("/subject", "subject_too_long")]);
}

#[test]
fn the_body_is_1_byte_to_100_kib() {
    let mut b = body();
    b.body_md = String::new();
    assert_eq!(codes(&b), vec![pair("/body_md", "body_too_large")]);
    b.body_md = "x".repeat(102_400);
    assert!(check(&b).is_empty());
    b.body_md.push('x');
    assert_eq!(codes(&b), vec![pair("/body_md", "body_too_large")]);
}

fn source(kind: SourceKind, reference: &str) -> SourceRef {
    SourceRef {
        kind,
        reference: reference.into(),
    }
}

#[test]
fn a_source_reference_has_the_shape_of_its_kind() {
    let partner = Uuid::now_v7().to_string();
    for (kind, good) in [
        (SourceKind::CrmPerson, "P-12"),
        (SourceKind::CrmCompany, "C-4"),
        (SourceKind::Proposal, "PC-7"),
        (SourceKind::Meeting, "M-41"),
        (SourceKind::LoopRun, "L-3/run-42"),
        (SourceKind::CampaignPartner, partner.as_str()),
    ] {
        assert!(source_shape_ok(&source(kind, good)), "{good}");
    }
    for (kind, bad) in [
        (SourceKind::CrmPerson, "C-4"),
        (SourceKind::CrmPerson, "P-0"),
        (SourceKind::CrmPerson, "P-01"),
        (SourceKind::CrmCompany, "company 4"),
        (SourceKind::Proposal, "PC-"),
        (SourceKind::Meeting, "M-4/x"),
        (SourceKind::LoopRun, "L-3"),
        (SourceKind::LoopRun, "L-3/run-0"),
        (SourceKind::CampaignPartner, "MC-3"),
        (SourceKind::CampaignPartner, "not-a-uuid"),
    ] {
        assert!(!source_shape_ok(&source(kind, bad)), "{bad}");
    }
    let mut b = body();
    b.source_ref = Some(source(SourceKind::Meeting, "L-1"));
    assert_eq!(codes(&b), vec![pair("/source_ref", "source_forbidden")]);
}

#[test]
fn subject_refs_are_crm_keys() {
    let mut b = body();
    b.subject_refs = vec!["P-12".into(), "C-4".into()];
    assert!(check(&b).is_empty());
    b.subject_refs = vec!["P-12".into(), "T-4".into()];
    assert_eq!(codes(&b), vec![pair("/subject_refs/1", "source_forbidden")]);
}

#[test]
fn the_fingerprint_follows_the_semantic_fields_only() {
    let a = body();
    assert_eq!(fingerprint(&a), fingerprint(&a.clone()));
    assert_eq!(fingerprint(&a).len(), 64);
    for change in [
        |b: &mut OutreachSendBody| b.subject.push('!'),
        |b: &mut OutreachSendBody| b.body_md.push('!'),
        |b: &mut OutreachSendBody| b.to.push("bo@acme.example".into()),
        |b: &mut OutreachSendBody| b.cc.push("bo@acme.example".into()),
        |b: &mut OutreachSendBody| b.subject_refs.push("P-1".into()),
        |b: &mut OutreachSendBody| b.source_ref = Some(source(SourceKind::Meeting, "M-1")),
    ] {
        let mut b = a.clone();
        change(&mut b);
        assert_ne!(fingerprint(&a), fingerprint(&b));
    }
    // To and cc are not interchangeable.
    let mut moved = a.clone();
    moved.cc = std::mem::take(&mut moved.to);
    moved.to = vec!["x@acme.example".into()];
    assert_ne!(fingerprint(&a), fingerprint(&moved));
}

#[test]
fn the_server_key_names_the_sender() {
    let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
    assert_eq!(server_key(a, "k1"), format!("user:{a}:k1"));
    assert_ne!(server_key(a, "k1"), server_key(b, "k1"));
}

#[test]
fn the_audit_gets_domains_never_addresses() {
    let d = domains(
        &["Ana@Acme.Example".into(), "bo@acme.example".into()],
        &["cy@www.other.example".into()],
    );
    assert_eq!(d, vec!["acme.example", "other.example"]);
}

mod principals {
    use std::sync::Arc;

    use wrapt_core::Ctx;
    use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
    use wrapt_core::principal::{Principal, PrincipalKind, Role};
    use wrapt_outreach::testkit::may_send;

    use crate::support::user;

    fn ctx(kind: PrincipalKind, role: Role, actor: Actor) -> Ctx {
        Ctx::builder(
            actor,
            Arc::new(Principal::new(user(1), role, kind)),
            wrapt_testkit::manual_clock(),
        )
        .build()
        .unwrap()
    }

    #[test]
    fn only_a_members_or_admins_own_session_may_send() {
        let person = Actor::User { user_id: user(1) };
        assert!(may_send(&ctx(
            PrincipalKind::Session,
            Role::Member,
            person.clone()
        )));
        assert!(may_send(&ctx(
            PrincipalKind::Session,
            Role::Admin,
            person.clone()
        )));
        for kind in [
            PrincipalKind::Pat,
            PrincipalKind::ServiceAccount,
            PrincipalKind::Agent,
            PrincipalKind::Ticket,
            PrincipalKind::System,
        ] {
            assert!(
                !may_send(&ctx(kind, Role::Member, person.clone())),
                "{kind:?}"
            );
        }
        assert!(!may_send(&ctx(PrincipalKind::Session, Role::Guest, person)));
        // A session whose actor is an agent (even acting for the user) is not the person.
        let agent = Actor::Agent {
            user_id: user(1),
            agent: AgentInfo {
                kind: AgentKind::Thread,
                reference: "TH-1".parse().unwrap(),
                grant_id: uuid::Uuid::now_v7().into(),
                provider: "claude_code".to_owned(),
            },
        };
        assert!(!may_send(&ctx(PrincipalKind::Session, Role::Member, agent)));
    }
}
