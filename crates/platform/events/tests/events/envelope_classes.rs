//! `AclSnapshot`'s class set (plan multi-class-entities D5): serde, `with_classes`,
//! `required_classes` and the conjunction over a small universe, against a Rust judge.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use uuid::Uuid;
use wrapt_core::principal::{DataClass, DataClassSet};
use wrapt_events::{AclSnapshot, Visibility};

fn u(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

fn set(list: &[DataClass]) -> DataClassSet {
    list.iter().copied().collect()
}

fn snap(vis: Visibility, ps: &[u128], dc: Option<&str>, dcs: &[&str]) -> AclSnapshot {
    AclSnapshot {
        project_id: None,
        also_projects: Vec::new(),
        shared_projects: Vec::new(),
        contacts: Vec::new(),
        besides_contacts: None,
        visibility: vis,
        principals: ps.iter().copied().map(u).collect(),
        data_class: dc.map(str::to_owned),
        data_classes: dcs.iter().map(|s| (*s).to_owned()).collect(),
    }
}

#[test]
fn an_empty_set_is_omitted_and_a_missing_key_decodes() {
    let single = snap(Visibility::Org, &[], Some("revenue"), &[]);
    let json = serde_json::to_string(&single).unwrap();
    assert_eq!(
        json,
        r#"{"visibility":"org","principals":[],"data_class":"revenue"}"#
    );
    let back: AclSnapshot = serde_json::from_str(&json).unwrap();
    assert_eq!(back, single);
    assert!(back.data_classes.is_empty());
}

#[test]
fn a_set_round_trips() {
    let two = snap(
        Visibility::Restricted,
        &[1],
        Some("revenue"),
        &["revenue", "crm.pii"],
    );
    let json = serde_json::to_value(&two).unwrap();
    assert_eq!(
        json["data_classes"],
        serde_json::json!(["revenue", "crm.pii"])
    );
    let back: AclSnapshot = serde_json::from_value(json).unwrap();
    assert_eq!(back, two);
}

#[test]
fn org_and_restricted_carry_no_set() {
    assert!(AclSnapshot::org().data_classes.is_empty());
    assert!(AclSnapshot::restricted(vec![u(1)]).data_classes.is_empty());
}

#[test]
fn with_classes_for_zero_one_and_two_classes() {
    let none = AclSnapshot::org().with_classes(DataClassSet::new());
    assert_eq!(none.data_class, None);
    assert!(none.data_classes.is_empty());

    let one = AclSnapshot::org().with_classes(set(&[DataClass::CrmPii]));
    assert_eq!(one.data_class.as_deref(), Some("crm.pii"));
    assert!(one.data_classes.is_empty());

    // Canonical order (revenue before crm.pii), not alphabetical.
    let two = AclSnapshot::org().with_classes(set(&[DataClass::CrmPii, DataClass::Revenue]));
    assert_eq!(two.data_class.as_deref(), Some("revenue"));
    assert_eq!(two.data_classes, vec!["revenue", "crm.pii"]);

    // It replaces whatever was there.
    let back = two.with_classes(set(&[DataClass::Secrets]));
    assert_eq!(back.data_class.as_deref(), Some("secrets"));
    assert!(back.data_classes.is_empty());
}

#[test]
fn required_classes_is_the_union_and_unknown_names_are_errors() {
    assert_eq!(
        AclSnapshot::org().required_classes().unwrap(),
        DataClassSet::new()
    );
    let single = snap(Visibility::Org, &[], Some("revenue"), &[]);
    assert_eq!(
        single.required_classes().unwrap(),
        set(&[DataClass::Revenue])
    );
    // An N-1 shape and a set that omits the primary are both read as the union.
    let odd = snap(Visibility::Org, &[], Some("revenue"), &["crm.pii"]);
    assert_eq!(
        odd.required_classes().unwrap(),
        set(&[DataClass::Revenue, DataClass::CrmPii])
    );
    let unknown = snap(Visibility::Org, &[], Some("revenue"), &["revenue", "bogus"]);
    assert!(unknown.required_classes().is_err());
    let unknown_primary = snap(Visibility::Org, &[], Some("bogus"), &[]);
    assert!(unknown_primary.required_classes().is_err());
}

// ---- the conjunction over a small universe ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Member,
    Guest,
}

#[derive(Debug, Clone)]
struct Viewer {
    role: Role,
    ids: BTreeSet<Uuid>,
    held: BTreeSet<&'static str>,
}

/// The judge: `(org and not guest or listed) and required classes are held`. Unknown names are
/// never held.
fn reads(e: &AclSnapshot, v: &Viewer) -> bool {
    let list = e.principals.iter().any(|p| v.ids.contains(p));
    let vis = (e.visibility == Visibility::Org && v.role != Role::Guest) || list;
    let names: BTreeSet<&str> = e
        .data_class
        .iter()
        .chain(e.data_classes.iter())
        .map(String::as_str)
        .collect();
    vis && names.iter().all(|n| v.held.contains(n))
}

/// Every snapshot over visibility x principal subsets of two ids x class sets over
/// {revenue, crm.pii}, in the shape `with_classes` produces.
fn universe() -> Vec<AclSnapshot> {
    let mut out = Vec::new();
    for vis in [Visibility::Org, Visibility::Restricted] {
        for ps in [&[][..], &[1][..], &[2][..], &[1, 2][..]] {
            for classes in [
                &[][..],
                &[DataClass::Revenue][..],
                &[DataClass::CrmPii][..],
                &[DataClass::Revenue, DataClass::CrmPii][..],
            ] {
                let base = AclSnapshot {
                    project_id: None,
                    also_projects: Vec::new(),
                    shared_projects: Vec::new(),
                    contacts: Vec::new(),
                    besides_contacts: None,
                    visibility: vis,
                    principals: ps.iter().copied().map(u).collect(),
                    data_class: None,
                    data_classes: Vec::new(),
                };
                out.push(base.with_classes(set(classes)));
            }
        }
    }
    out
}

fn viewers() -> Vec<Viewer> {
    let mut out = Vec::new();
    for role in [Role::Member, Role::Guest] {
        for ids in [&[][..], &[1][..], &[2][..], &[1, 2][..]] {
            for held in [
                &[][..],
                &["revenue"][..],
                &["crm.pii"][..],
                &["revenue", "crm.pii"][..],
            ] {
                out.push(Viewer {
                    role,
                    ids: ids.iter().copied().map(u).collect(),
                    held: held.iter().copied().collect(),
                });
            }
        }
    }
    out
}

#[test]
fn conjunction_is_commutative_and_sound_over_the_universe() {
    let all = universe();
    let vs = viewers();
    let mut pairs = 0;
    for a in &all {
        for b in &all {
            let c = AclSnapshot::conjunction(a, b);
            assert_eq!(c, AclSnapshot::conjunction(b, a), "{a:?} and {b:?}");
            // The result requires the union of the inputs' classes.
            let want = a
                .required_classes()
                .unwrap()
                .iter()
                .chain(b.required_classes().unwrap().iter())
                .collect::<DataClassSet>();
            assert_eq!(c.required_classes().unwrap(), want, "{a:?} and {b:?}");
            for v in &vs {
                if reads(&c, v) {
                    assert!(
                        reads(a, v) && reads(b, v),
                        "{v:?} reads {c:?} but not both of {a:?}, {b:?}"
                    );
                }
                // Exactness where the snapshot can say it: a viewer listed on both who holds
                // every class reads the result.
                let both_lists = a
                    .principals
                    .iter()
                    .any(|p| b.principals.contains(p) && v.ids.contains(p));
                let holds = want.iter().all(|k| v.held.contains(k.as_str()));
                if both_lists && holds {
                    assert!(reads(&c, v), "{v:?} listed on both cannot read {c:?}");
                }
            }
            pairs += 1;
        }
    }
    assert_eq!(pairs, all.len() * all.len());
}

#[test]
fn two_different_classes_are_now_readable_by_whoever_holds_both() {
    let a = snap(Visibility::Org, &[1], Some("revenue"), &[]);
    let b = snap(Visibility::Org, &[1], Some("crm.pii"), &[]);
    let c = AclSnapshot::conjunction(&a, &b);
    assert_eq!(c.data_class.as_deref(), Some("revenue"));
    assert_eq!(c.data_classes, vec!["revenue", "crm.pii"]);
    assert_eq!(c.visibility, Visibility::Org);
    assert_eq!(c.principals, vec![u(1)]);
}

#[test]
fn single_class_cases_are_as_before() {
    // None with a class: the class; equal classes: the class; no sets anywhere.
    for (x, y, want) in [
        (None, None, None),
        (Some("revenue"), None, Some("revenue")),
        (None, Some("revenue"), Some("revenue")),
        (Some("revenue"), Some("revenue"), Some("revenue")),
    ] {
        let a = snap(Visibility::Org, &[1], x, &[]);
        let b = snap(Visibility::Org, &[1], y, &[]);
        let c = AclSnapshot::conjunction(&a, &b);
        assert_eq!(c.data_class.as_deref(), want);
        assert!(c.data_classes.is_empty());
        assert_eq!(c.visibility, Visibility::Org);
    }
}

#[test]
fn unknown_names_are_kept_and_sorted_after_known_ones() {
    let a = snap(Visibility::Org, &[], Some("zeta"), &[]);
    let b = snap(Visibility::Org, &[], Some("crm.pii"), &[]);
    let c = AclSnapshot::conjunction(&a, &b);
    assert_eq!(c.data_class.as_deref(), Some("crm.pii"));
    assert_eq!(c.data_classes, vec!["crm.pii", "zeta"]);
    assert!(c.required_classes().is_err());
    let d = AclSnapshot::conjunction(
        &snap(Visibility::Org, &[], Some("beta"), &[]),
        &snap(Visibility::Org, &[], Some("alpha"), &[]),
    );
    assert_eq!(d.data_classes, vec!["alpha", "beta"]);
}
