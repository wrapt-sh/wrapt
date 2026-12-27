#![allow(clippy::unwrap_used)]

use proptest::prelude::*;
use wrapt_core::principal::{DataClass, DataClassSet};
use wrapt_egress_api::host::HostPattern;
use wrapt_egress_api::{
    Basis, Decision, DenyReason, EffectivePolicy, ExceptionAuthority, GlobalLists, PolicyInputs,
    Scheme,
};

fn pats(v: &[&str]) -> Vec<HostPattern> {
    v.iter().map(|s| HostPattern::parse(s).unwrap()).collect()
}

fn lists() -> GlobalLists {
    GlobalLists::parse(
        "pypi.org\ngithub.com\n*.cdn.example.com\nblocked-too.example.com\n",
        "evil.example.com\n*.evil.example.com\nblocked-too.example.com\n",
        "docs.rs\ndoc.rust-lang.org\n",
    )
    .unwrap()
}

fn classes(c: &[DataClass]) -> DataClassSet {
    c.iter().copied().collect()
}

fn policy(inputs: &PolicyInputs) -> EffectivePolicy {
    EffectivePolicy::compute(&lists(), inputs)
}

#[test]
fn compute_unions_all_sources_and_deduplicates() {
    let p = policy(&PolicyInputs {
        repo_entries: pats(&["api.repo.example.com", "pypi.org"]),
        driver_entries: pats(&["api.driver.example.com"]),
        exceptions: pats(&["exc.example.com"]),
        ..PolicyInputs::default()
    });
    let shown: Vec<_> = p.allow.iter().map(ToString::to_string).collect();
    assert_eq!(
        shown,
        [
            "pypi.org",
            "github.com",
            "*.cdn.example.com",
            "blocked-too.example.com",
            "api.repo.example.com",
            "api.driver.example.com",
            "exc.example.com"
        ]
    );
    assert_eq!(p.deny.len(), 3);
    assert_eq!(p.docs.len(), 2);
    assert!(!p.restricted && p.search && !p.open_web);
}

#[test]
fn deny_list_wins_over_every_allow_source() {
    let p = policy(&PolicyInputs {
        repo_entries: pats(&["evil.example.com"]),
        driver_entries: pats(&["x.evil.example.com"]),
        exceptions: pats(&["evil.example.com"]),
        open_web_requested: true,
        ..PolicyInputs::default()
    });
    for h in [
        "evil.example.com",
        "x.evil.example.com",
        "blocked-too.example.com",
    ] {
        assert_eq!(
            p.connect(h, 443),
            Decision::Deny(DenyReason::DenyListed),
            "{h}"
        );
        assert_eq!(
            p.fetch(h, Scheme::Https, 443),
            Decision::Deny(DenyReason::DenyListed),
            "{h}"
        );
    }
    // Deny wins even over a bad port: the deny-list is checked first.
    assert_eq!(
        p.connect("evil.example.com", 22),
        Decision::Deny(DenyReason::DenyListed)
    );
}

#[test]
fn each_restricted_class_flips_open_web_and_search_and_exception_authority() {
    for class in DataClass::ALL {
        let p = policy(&PolicyInputs {
            restricted: classes(&[*class]),
            open_web_requested: true,
            ..PolicyInputs::default()
        });
        assert!(p.restricted, "{class}");
        assert!(!p.open_web, "{class}");
        assert!(!p.search, "{class}");
        assert_eq!(
            p.search(),
            Decision::Deny(DenyReason::SearchRestricted),
            "{class}"
        );
        assert_eq!(
            p.exception_authority(),
            ExceptionAuthority::AdminOnly,
            "{class}"
        );
        assert_eq!(
            p.fetch("random.example.org", Scheme::Https, 443),
            Decision::Deny(DenyReason::NotAllowed),
            "{class}"
        );
    }
}

#[test]
fn unrestricted_policy_has_search_and_owner_authority() {
    let p = policy(&PolicyInputs::default());
    assert_eq!(p.search(), Decision::Allow(Basis::Search));
    assert_eq!(p.exception_authority(), ExceptionAuthority::Owner);
}

#[test]
fn open_web_needs_the_request() {
    let off = policy(&PolicyInputs::default());
    let on = policy(&PolicyInputs {
        open_web_requested: true,
        ..PolicyInputs::default()
    });
    assert_eq!(
        off.fetch("random.example.org", Scheme::Https, 443),
        Decision::Deny(DenyReason::NotAllowed)
    );
    assert_eq!(
        on.fetch("random.example.org", Scheme::Https, 443),
        Decision::Allow(Basis::OpenWeb)
    );
    assert_eq!(
        on.fetch("random.example.org", Scheme::Http, 80),
        Decision::Allow(Basis::OpenWeb)
    );
}

#[test]
fn connect_decision_table() {
    let p = policy(&PolicyInputs {
        open_web_requested: true,
        ..PolicyInputs::default()
    });
    let cases: &[(&str, u16, Decision)] = &[
        ("pypi.org", 443, Decision::Allow(Basis::Allowlist)),
        ("PyPI.org.", 443, Decision::Allow(Basis::Allowlist)),
        ("pypi.org", 80, Decision::Allow(Basis::Allowlist)),
        ("pypi.org", 22, Decision::Deny(DenyReason::PortNotAllowed)),
        ("pypi.org", 8443, Decision::Deny(DenyReason::PortNotAllowed)),
        ("pypi.org", 0, Decision::Deny(DenyReason::PortNotAllowed)),
        ("a.cdn.example.com", 443, Decision::Allow(Basis::Allowlist)),
        (
            "cdn.example.com",
            443,
            Decision::Deny(DenyReason::NotAllowed),
        ),
        // docs and open web are fetch-only: they never open a VM tunnel
        ("docs.rs", 443, Decision::Deny(DenyReason::NotAllowed)),
        (
            "random.example.org",
            443,
            Decision::Deny(DenyReason::NotAllowed),
        ),
        ("127.0.0.1", 443, Decision::Deny(DenyReason::IpLiteral)),
        ("[::1]", 443, Decision::Deny(DenyReason::IpLiteral)),
        ("2130706433", 443, Decision::Deny(DenyReason::IpLiteral)),
        ("0x7f.1", 443, Decision::Deny(DenyReason::IpLiteral)),
        ("localhost", 443, Decision::Deny(DenyReason::InvalidHost)),
        ("", 443, Decision::Deny(DenyReason::InvalidHost)),
        (
            "evil.example.com",
            443,
            Decision::Deny(DenyReason::DenyListed),
        ),
    ];
    for (host, port, want) in cases {
        assert_eq!(p.connect(host, *port), *want, "{host}:{port}");
    }
}

#[test]
fn fetch_decision_table() {
    let p = policy(&PolicyInputs::default());
    let cases: &[(&str, Scheme, u16, Decision)] = &[
        (
            "pypi.org",
            Scheme::Https,
            443,
            Decision::Allow(Basis::Allowlist),
        ),
        (
            "pypi.org",
            Scheme::Http,
            80,
            Decision::Allow(Basis::Allowlist),
        ),
        (
            "pypi.org",
            Scheme::Https,
            80,
            Decision::Deny(DenyReason::PortNotAllowed),
        ),
        (
            "pypi.org",
            Scheme::Http,
            443,
            Decision::Deny(DenyReason::PortNotAllowed),
        ),
        (
            "pypi.org",
            Scheme::Https,
            8443,
            Decision::Deny(DenyReason::PortNotAllowed),
        ),
        ("docs.rs", Scheme::Https, 443, Decision::Allow(Basis::Docs)),
        (
            "doc.rust-lang.org",
            Scheme::Http,
            80,
            Decision::Allow(Basis::Docs),
        ),
        (
            "random.example.org",
            Scheme::Https,
            443,
            Decision::Deny(DenyReason::NotAllowed),
        ),
        (
            "10.0.0.1",
            Scheme::Https,
            443,
            Decision::Deny(DenyReason::IpLiteral),
        ),
        (
            "evil.example.com",
            Scheme::Https,
            443,
            Decision::Deny(DenyReason::DenyListed),
        ),
    ];
    for (host, scheme, port, want) in cases {
        assert_eq!(
            p.fetch(host, *scheme, *port),
            *want,
            "{host} {scheme:?} {port}"
        );
    }
}

#[test]
fn restricted_fetch_still_reaches_allowlist_and_docs() {
    let p = policy(&PolicyInputs {
        restricted: classes(&[DataClass::Revenue, DataClass::Secrets]),
        open_web_requested: true,
        ..PolicyInputs::default()
    });
    assert!(p.fetch("pypi.org", Scheme::Https, 443).is_allow());
    assert!(p.fetch("docs.rs", Scheme::Https, 443).is_allow());
    assert!(!p.fetch("random.example.org", Scheme::Https, 443).is_allow());
}

#[test]
fn deny_all_denies_everything() {
    let p = EffectivePolicy::deny_all();
    assert!(!p.connect("pypi.org", 443).is_allow());
    assert!(!p.fetch("docs.rs", Scheme::Https, 443).is_allow());
    assert!(!p.search().is_allow());
}

#[test]
fn effective_policy_round_trips_through_json() {
    let p = policy(&PolicyInputs {
        repo_entries: pats(&["api.repo.example.com"]),
        restricted: classes(&[DataClass::CrmPii]),
        ..PolicyInputs::default()
    });
    let json = serde_json::to_string(&p).unwrap();
    let back: EffectivePolicy = serde_json::from_str(&json).unwrap();
    assert_eq!(back, p);
}

#[test]
fn deny_reason_names_are_stable() {
    assert_eq!(
        serde_json::to_string(&DenyReason::ForbiddenAddress).unwrap(),
        "\"forbidden_address\""
    );
    assert_eq!(DenyReason::IpLiteral.as_str(), "ip_literal");
}

// --- the same-policy invariants (D4) ---

const POOL: &[&str] = &[
    "pypi.org",
    "github.com",
    "a.cdn.example.com",
    "cdn.example.com",
    "docs.rs",
    "doc.rust-lang.org",
    "evil.example.com",
    "x.evil.example.com",
    "blocked-too.example.com",
    "random.example.org",
    "repo.example.net",
    "api.repo.example.net",
    "exc.example.net",
    "drv.example.net",
    "127.0.0.1",
    "[::1]",
    "2130706433",
    "localhost",
    "",
];

fn host_strategy() -> impl Strategy<Value = String> {
    prop::sample::select(POOL).prop_map(str::to_owned)
}

fn inputs_strategy() -> impl Strategy<Value = PolicyInputs> {
    let entry = prop::sample::subsequence(
        vec![
            "repo.example.net",
            "*.repo.example.net",
            "exc.example.net",
            "drv.example.net",
            "evil.example.com",
            "docs.rs",
        ],
        0..=4,
    );
    (
        entry.clone(),
        entry.clone(),
        entry,
        prop::sample::subsequence(DataClass::ALL.to_vec(), 0..=5),
        any::<bool>(),
    )
        .prop_map(|(repo, driver, exc, restricted, open)| PolicyInputs {
            repo_entries: pats(&repo),
            driver_entries: pats(&driver),
            exceptions: pats(&exc),
            restricted: restricted.into_iter().collect(),
            open_web_requested: open,
        })
}

proptest! {
    #[test]
    fn connect_allow_implies_fetch_allow(host in host_strategy(), inputs in inputs_strategy()) {
        let p = policy(&inputs);
        if p.connect(&host, 443).is_allow() {
            prop_assert!(p.fetch(&host, Scheme::Https, 443).is_allow());
        }
        if p.connect(&host, 80).is_allow() {
            prop_assert!(p.fetch(&host, Scheme::Http, 80).is_allow());
        }
    }

    #[test]
    fn deny_listed_is_denied_everywhere(inputs in inputs_strategy(), sub in "[a-z]{1,8}") {
        let p = policy(&inputs);
        for host in ["evil.example.com".to_owned(), format!("{sub}.evil.example.com"), "blocked-too.example.com".to_owned()] {
            for port in [443u16, 80, 22] {
                prop_assert!(!p.connect(&host, port).is_allow());
            }
            prop_assert!(!p.fetch(&host, Scheme::Https, 443).is_allow());
            prop_assert!(!p.fetch(&host, Scheme::Http, 80).is_allow());
        }
    }

    #[test]
    fn restricted_fetch_is_allow_union_docs_and_search_is_denied(host in host_strategy(), mut inputs in inputs_strategy()) {
        inputs.restricted.insert(DataClass::Revenue);
        let p = policy(&inputs);
        prop_assert!(!p.search().is_allow());
        prop_assert!(!p.open_web);
        let d = p.fetch(&host, Scheme::Https, 443);
        if let Decision::Allow(basis) = d {
            prop_assert!(matches!(basis, Basis::Allowlist | Basis::Docs));
        }
    }

    #[test]
    fn open_web_never_survives_a_restricted_class(inputs in inputs_strategy()) {
        let p = policy(&inputs);
        if !inputs.restricted.is_empty() {
            prop_assert!(!p.open_web && !p.search);
            prop_assert_eq!(p.exception_authority(), ExceptionAuthority::AdminOnly);
        }
    }

    #[test]
    fn ip_literals_are_never_allowed_even_with_open_web(
        n in any::<u32>(),
        v6 in any::<u128>(),
        inputs in inputs_strategy(),
    ) {
        let p = policy(&inputs);
        let v4 = std::net::Ipv4Addr::from(n);
        let v6 = std::net::Ipv6Addr::from(v6);
        for host in [v4.to_string(), n.to_string(), format!("{n:#x}"), v6.to_string(), format!("[{v6}]")] {
            prop_assert_eq!(p.connect(&host, 443), Decision::Deny(DenyReason::IpLiteral), "{}", host);
            prop_assert_eq!(p.fetch(&host, Scheme::Https, 443), Decision::Deny(DenyReason::IpLiteral), "{}", host);
        }
    }
}

#[test]
fn without_fetch_denies_every_fetch_and_keeps_search_and_without_search_the_reverse() {
    let open = policy(&PolicyInputs {
        open_web_requested: true,
        ..PolicyInputs::default()
    });
    assert!(open.fetch("pypi.org", Scheme::Https, 443).is_allow());
    assert!(open.fetch("docs.rs", Scheme::Https, 443).is_allow());
    assert!(
        open.fetch("anywhere.example.org", Scheme::Https, 443)
            .is_allow()
    );
    assert!(open.search().is_allow());

    let search_only = open.clone().without_fetch();
    for host in ["pypi.org", "docs.rs", "anywhere.example.org"] {
        assert_eq!(
            search_only.fetch(host, Scheme::Https, 443),
            Decision::Deny(DenyReason::NotAllowed),
            "{host}"
        );
    }
    assert!(search_only.search().is_allow());
    // The deny-list is kept.
    assert_eq!(search_only.deny, open.deny);
    assert_eq!(
        search_only.fetch("evil.example.com", Scheme::Https, 443),
        Decision::Deny(DenyReason::DenyListed)
    );

    let fetch_only = open.clone().without_search();
    assert_eq!(
        fetch_only.search(),
        Decision::Deny(DenyReason::SearchRestricted)
    );
    assert!(
        fetch_only
            .fetch("anywhere.example.org", Scheme::Https, 443)
            .is_allow()
    );
    assert_eq!(fetch_only.allow, open.allow);
}
