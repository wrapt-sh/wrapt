//! The Directory resolver (plan DR4, ADR-0126 section 8) over rows written through the
//! Directory's own writer: the order of the rules, overrides, domain and address lookups,
//! visibility per caller, keys that follow a merge, batches and the listing. The equality with
//! the CRM's own answers is proved in the app's `directory` group (`resolver_equals_crm_resolver`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::sync::Arc;

use serde_json::json;
use support::Fx;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, DataClassSet, Principal, PrincipalKind, Role};
use wrapt_directory::ResolverConfig;
use wrapt_directory_api::{
    AssertIdentifier, AssertionMethod, DirectoryError, DirectoryResolver, DirectoryWrites,
    DomainRule, DomainRuleKind, EntityLookup, ErasedLedger, ErasedProbe, IdentifierKind,
    MAX_BRIEFS, MatchOverride, OrganizationStatus, ProjectFilter, ResolveRule, Visibility,
};
use wrapt_testkit::{ctx_for, manual_clock};

/// A member who holds the data class of the fixture's rows.
fn member(fx: &Fx) -> Ctx {
    let principal = Principal::new(
        UserId::from_uuid(fx.user),
        Role::Member,
        PrincipalKind::Session,
    )
    .with_data_classes(DataClassSet::from_iter([DataClass::CrmPii]));
    ctx_for(principal, manual_clock())
}

struct Ledger;

#[async_trait::async_trait]
impl ErasedLedger for Ledger {
    async fn is_erased(&self, _: &Ctx, probe: &ErasedProbe<'_>) -> Result<bool, DirectoryError> {
        Ok(probe.match_key == "gone@alpha.example")
    }
}

fn domain(fx: &Fx, entity: Uuid, value: &str) -> AssertIdentifier {
    AssertIdentifier {
        project_id: fx.project,
        entity_id: entity,
        kind: IdentifierKind::Domain,
        value: value.to_owned(),
        match_key: None,
        is_primary: true,
        method: AssertionMethod::Manual,
        confidence: None,
        evidence: json!({}),
        data_class: None,
    }
}

fn rule(pattern: &str, kind: DomainRuleKind) -> DomainRule {
    DomainRule {
        pattern: pattern.to_owned(),
        project_id: None,
        kind,
        source: "seed".to_owned(),
        created_at: "2026-10-20T13:06:11Z".parse().unwrap(),
        created_by: None,
    }
}

fn over(fx: &Fx, kind: &str, key: &str, target: Option<&str>) -> MatchOverride {
    MatchOverride {
        id: Uuid::now_v7(),
        project_id: fx.project,
        subject_kind: kind.to_owned(),
        subject_key: key.to_owned(),
        target_ref: target.map(str::to_owned),
        created_by: fx.user,
        created_at: "2026-10-20T13:06:11Z".parse().unwrap(),
    }
}

/// `C-1` Alpha (`alpha.example`), `C-2` Beta (`beta.example`, restricted), `C-3` merged into
/// `C-1`, `C-4` trashed. `P-1` Ada (`ada@alpha.example`) and `P-2` Bo (stored as
/// `bo+news@alpha.example`, match key `bo@alpha.example`).
async fn world(fx: &Fx) -> Arc<dyn DirectoryResolver> {
    let w = Fx::crm();
    let mut tx = fx.begin().await;
    let alpha = fx.organization(1, "Alpha");
    let mut beta = fx.organization(2, "Beta");
    beta.standard.visibility = Visibility::Restricted;
    beta.standard.acl_principals = vec![Uuid::now_v7()];
    let mut merged = fx.organization(3, "Alpha Old");
    merged.status = OrganizationStatus::Merged;
    merged.merged_into = Some(alpha.id);
    let mut trashed = fx.organization(4, "Trashed");
    trashed.status = OrganizationStatus::Trashed;
    trashed.standard.deleted_at = Some("2026-10-21T00:00:00Z".parse().unwrap());
    for o in [&alpha, &beta, &merged, &trashed] {
        w.upsert_organization(&mut tx, o).await.unwrap();
    }
    w.assert_identifier(&mut tx, &domain(fx, alpha.id, "alpha.example"))
        .await
        .unwrap();
    w.assert_identifier(&mut tx, &domain(fx, beta.id, "beta.example"))
        .await
        .unwrap();
    let (ada, bo) = (fx.person(1, "Ada Example"), fx.person(2, "Bo Example"));
    w.upsert_person(&mut tx, &ada).await.unwrap();
    w.upsert_person(&mut tx, &bo).await.unwrap();
    let mut e = fx.email(ada.id, "ada@alpha.example", AssertionMethod::Manual);
    e.match_key = Some("ada@alpha.example".to_owned());
    w.assert_identifier(&mut tx, &e).await.unwrap();
    let mut e = fx.email(bo.id, "bo+news@alpha.example", AssertionMethod::Manual);
    e.match_key = Some("bo@alpha.example".to_owned());
    w.assert_identifier(&mut tx, &e).await.unwrap();
    for (pattern, kind) in [
        ("gmail.example", DomainRuleKind::FreeMail),
        ("both.example", DomainRuleKind::Disposable),
        ("both.example2", DomainRuleKind::Ignored),
        ("zoom.example", DomainRuleKind::Ignored),
        ("internal-and-free.example", DomainRuleKind::FreeMail),
    ] {
        w.upsert_domain_rule(&mut tx, &rule(pattern, kind))
            .await
            .unwrap();
    }
    for o in [
        over(fx, "email", "boss@alpha.example", None),
        over(fx, "domain", "moved.example", Some("C-3")),
        over(fx, "domain", "gone-target.example", Some("C-99")),
        over(fx, "email", "pinned@beta.example", Some("C-1")),
        over(fx, "domain", "beta.example", Some("C-1")),
    ] {
        w.upsert_match_override(&mut tx, &o).await.unwrap();
    }
    tx.commit().await.unwrap();
    Arc::new(fx.reader().with_resolver(ResolverConfig {
        access_module: "crm".to_owned(),
        instance_project: fx.project,
        workspace_domains: vec![
            "wrapt.example".to_owned(),
            "internal-and-free.example".to_owned(),
        ],
        erased: vec![Arc::new(Ledger)],
        creation_erased: Vec::new(),
    }))
}

fn org(r: &wrapt_directory_api::OrganizationResolution) -> Option<i64> {
    r.organization.as_ref().map(|o| o.number)
}

#[tokio::test]
async fn organizations_resolve_by_rules_then_overrides_then_domain() {
    let fx = Fx::new().await;
    let r = world(&fx).await;
    let system = Ctx::system("test", fx.cx.clock().clone());
    let ask = |hint: &'static str| {
        let (r, system, project) = (r.clone(), system.clone(), fx.project);
        async move {
            r.resolve_organization(&system, project, hint)
                .await
                .unwrap()
        }
    };
    let a = ask("alpha.example").await;
    assert_eq!((a.rule, org(&a)), (ResolveRule::DomainExact, Some(1)));
    assert_eq!(a.organization.unwrap().name, "Alpha");
    assert_eq!(org(&ask("Ada@Alpha.Example").await), Some(1));
    // A subdomain is the registrable domain's company; the host decides rules.
    assert_eq!(org(&ask("a@mail.alpha.example").await), Some(1));
    assert_eq!(ask("x@gmail.example").await.rule, ResolveRule::FreeMail);
    assert_eq!(ask("both.example").await.rule, ResolveRule::Disposable);
    assert_eq!(ask("zoom.example").await.rule, ResolveRule::Ignored);
    assert_eq!(ask("wrapt.example").await.rule, ResolveRule::Internal);
    // Internal beats the stored free-mail rule.
    assert_eq!(
        ask("internal-and-free.example").await.rule,
        ResolveRule::Internal
    );
    assert_eq!(
        ask("unknown.example").await.rule,
        ResolveRule::UnknownBusinessDomain
    );
    // An override of an address beats the domain; no target is an override without a company.
    let boss = ask("boss@alpha.example").await;
    assert_eq!(
        (boss.rule, boss.organization),
        (ResolveRule::Override, None)
    );
    // A target that was merged is its survivor.
    let moved = ask("moved.example").await;
    assert_eq!((moved.rule, org(&moved)), (ResolveRule::Override, Some(1)));
    // A target that does not exist falls through to the domain.
    assert_eq!(
        ask("gone-target.example").await.rule,
        ResolveRule::UnknownBusinessDomain
    );
    // The email override beats the domain override.
    let pinned = ask("pinned@beta.example").await;
    assert_eq!(
        (pinned.rule, org(&pinned)),
        (ResolveRule::Override, Some(1))
    );
    assert!(matches!(
        r.resolve_organization(&system, fx.project, "not a domain")
            .await,
        Err(DirectoryError::Invalid(_))
    ));
}

#[tokio::test]
async fn a_row_the_caller_cannot_read_resolves_to_no_match() {
    let fx = Fx::new().await;
    let r = world(&fx).await;
    let system = Ctx::system("test", fx.cx.clock().clone());
    // Beta is restricted: the member's own domain override points at C-1, so ask a domain
    // nobody overrides.
    sqlx::query("DELETE FROM directory.match_override WHERE subject_key = 'beta.example'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let seen = r
        .resolve_organization(&system, fx.project, "beta.example")
        .await
        .unwrap();
    assert_eq!(
        (seen.rule, seen.organization.map(|o| o.number)),
        (ResolveRule::DomainExact, Some(2))
    );
    let blind = r
        .resolve_organization(&member(&fx), fx.project, "beta.example")
        .await
        .unwrap();
    assert_eq!(
        (blind.rule, blind.organization),
        (ResolveRule::NoMatch, None)
    );
    // By key: the same.
    assert!(
        r.organization_by(&system, EntityLookup::Number(2))
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        r.organization_by(&member(&fx), EntityLookup::Number(2))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn people_resolve_by_address_then_normalised_key_and_erased_comes_first() {
    let fx = Fx::new().await;
    let r = world(&fx).await;
    let system = Ctx::system("test", fx.cx.clock().clone());
    let ada = r
        .resolve_person(&system, fx.project, "ADA@alpha.example")
        .await
        .unwrap();
    assert_eq!(ada.rule, ResolveRule::EmailExact);
    assert_eq!(
        ada.person.as_ref().map(|p| (p.number, p.name.as_str())),
        Some((1, "Ada Example"))
    );
    assert_eq!(ada.organization.map(|o| o.number), Some(1));
    let bo = r
        .resolve_person(&system, fx.project, "bo@alpha.example")
        .await
        .unwrap();
    assert_eq!(
        (bo.rule, bo.person.map(|p| p.number)),
        (ResolveRule::EmailNormalised, Some(2))
    );
    let gone = r
        .resolve_person(&system, fx.project, "gone@alpha.example")
        .await
        .unwrap();
    assert_eq!(
        (gone.rule, gone.person, gone.organization),
        (ResolveRule::Erased, None, None)
    );
    // Nobody at a known company is no match; at a free-mail domain it is the domain's rule.
    let nobody = r
        .resolve_person(&system, fx.project, "nobody@alpha.example")
        .await
        .unwrap();
    assert_eq!(
        (nobody.rule, nobody.organization.map(|o| o.number)),
        (ResolveRule::NoMatch, Some(1))
    );
    let free = r
        .resolve_person(&system, fx.project, "nobody@gmail.example")
        .await
        .unwrap();
    assert_eq!(free.rule, ResolveRule::FreeMail);
    assert!(matches!(
        r.resolve_person(&system, fx.project, "no at sign").await,
        Err(DirectoryError::Invalid(_))
    ));
    // Another project holds no such person.
    let other = r
        .resolve_person(&system, Uuid::now_v7(), "ada@alpha.example")
        .await
        .unwrap();
    assert!(other.person.is_none());
}

#[tokio::test]
async fn keys_follow_merges_and_batches_name_the_readable_ones() {
    let fx = Fx::new().await;
    let r = world(&fx).await;
    let system = Ctx::system("test", fx.cx.clock().clone());
    let merged = r
        .organization_by(&system, EntityLookup::Number(3))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (merged.organization.row.number, merged.redirected_from),
        (1, Some(3))
    );
    assert!(
        r.organization_by(&system, EntityLookup::Number(4))
            .await
            .unwrap()
            .is_none(),
        "trashed"
    );
    assert!(
        r.organization_by(&system, EntityLookup::Number(99))
            .await
            .unwrap()
            .is_none()
    );
    let by_id = r
        .organization_by(&system, EntityLookup::Id(merged.organization.row.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_id.redirected_from, None);
    let ada = r
        .person_by(&system, EntityLookup::Number(1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ada.person.row.display_name.as_deref(), Some("Ada Example"));

    let which = [
        EntityLookup::Number(3),
        EntityLookup::Number(99),
        EntityLookup::Number(1),
        EntityLookup::Number(2),
        EntityLookup::Number(4),
    ];
    let briefs = r.organization_briefs(&system, &which).await.unwrap();
    let shown: Vec<(i64, Option<i64>)> = briefs
        .iter()
        .map(|b| (b.number, b.redirected_from))
        .collect();
    assert_eq!(shown, [(1, Some(3)), (1, None), (2, None)]);
    let member = r.organization_briefs(&member(&fx), &which).await.unwrap();
    assert_eq!(member.iter().map(|b| b.number).collect::<Vec<_>>(), [1, 1]);
    let too_many = vec![EntityLookup::Number(1); MAX_BRIEFS + 1];
    assert!(matches!(
        r.organization_briefs(&system, &too_many).await,
        Err(DirectoryError::Invalid(_))
    ));
}

#[tokio::test]
async fn the_listing_pages_the_readable_untrashed_organizations_by_number() {
    let fx = Fx::new().await;
    let r = world(&fx).await;
    let system = Ctx::system("test", fx.cx.clock().clone());
    let mut numbers = Vec::new();
    let mut after = None;
    loop {
        let page = r
            .organization_page(&system, &ProjectFilter::Any, after, 2)
            .await
            .unwrap();
        let Some(last) = page.last() else { break };
        after = Some(last.row.number);
        numbers.extend(page.iter().map(|o| o.row.number));
    }
    assert_eq!(
        numbers,
        [1, 2, 3],
        "merged ones are listed, trashed ones are not"
    );
    let member = r
        .organization_page(&member(&fx), &ProjectFilter::One(fx.project), None, 10)
        .await
        .unwrap();
    assert_eq!(
        member.iter().map(|o| o.row.number).collect::<Vec<_>>(),
        [1, 3]
    );
    let none = r
        .organization_page(
            &system,
            &ProjectFilter::Many(vec![Uuid::now_v7()]),
            None,
            10,
        )
        .await
        .unwrap();
    assert!(none.is_empty());
}

#[tokio::test]
async fn without_its_configuration_the_resolver_is_unavailable() {
    let fx = Fx::new().await;
    let r = fx.reader();
    assert_eq!(
        r.resolve_organization(&member(&fx), fx.project, "alpha.example")
            .await,
        Err(DirectoryError::Unavailable)
    );
}
