//! `DirectoryExports` (plan DR4 task 6): paging and cursor edge cases, `since`, closed
//! identifiers, one row per account, the fence.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::sync::Arc;

use serde_json::json;
use support::Fx;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_core::time::Clock;
use wrapt_directory::DirectoryExporter;
use wrapt_directory_api::{
    AccountUpsert, AssertIdentifier, AssertRelation, AssertionMethod, DirectoryError,
    DirectoryExports, DirectoryWrites, ExportBatch, ExportCompanyStatus, ExportPage,
    IdentifierKind, OrganizationStatus, OrganizationUpsert, RelationKind, RetractIdentifier,
    RetractRelation,
};
use wrapt_identifiers::email_hmac;
use wrapt_testkit::manual_clock;

const PEPPER: &[u8] = b"exports-test-pepper";

fn exporter(fx: &Fx, pepper: Option<&[u8]>) -> Arc<dyn DirectoryExports> {
    let clock: Arc<dyn Clock> = manual_clock();
    DirectoryExporter::build(fx.test.db().clone(), clock, pepper.map(<[u8]>::to_vec))
}

fn page(cursor: Option<String>, limit: u32) -> ExportPage {
    ExportPage { cursor, limit }
}

fn domain(fx: &Fx, entity: Uuid, value: &str) -> AssertIdentifier {
    AssertIdentifier {
        project_id: fx.project,
        entity_id: entity,
        kind: IdentifierKind::Domain,
        value: value.to_owned(),
        match_key: None,
        is_primary: false,
        method: AssertionMethod::Manual,
        confidence: None,
        evidence: json!({}),
        data_class: None,
    }
}

fn billed(fx: &Fx, org: Uuid, account: Uuid) -> AssertRelation {
    AssertRelation {
        project_id: fx.project,
        kind: RelationKind::BilledAs,
        from_id: org,
        to_id: account,
        method: AssertionMethod::Manual,
        confidence: None,
        evidence: json!({}),
        data_class: None,
        valid_from: None,
    }
}

fn account(namespace: &str, id: &str) -> AccountUpsert {
    AccountUpsert {
        project_id: None,
        namespace: namespace.to_owned(),
        account_id: id.to_owned(),
        name: None,
    }
}

/// `n` organizations numbered from 1, all with the same change time, each with the domain
/// `o<k>.example`.
async fn organizations(fx: &Fx, n: i64) -> Vec<OrganizationUpsert> {
    let w = Fx::crm();
    let mut tx = fx.begin().await;
    let mut out = Vec::new();
    for k in 1..=n {
        let o = fx.organization(k, &format!("Org {k}"));
        w.upsert_organization(&mut tx, &o).await.unwrap();
        w.assert_identifier(&mut tx, &domain(fx, o.id, &format!("o{k}.example")))
            .await
            .unwrap();
        out.push(o);
    }
    tx.commit().await.unwrap();
    out
}

macro_rules! drain {
    ($ex:expr, $method:ident, $since:expr, $limit:expr) => {{
        let mut rows = Vec::new();
        let mut sizes = Vec::new();
        let mut cursor = None;
        loop {
            let ExportBatch { rows: got, next } = $ex
                .$method($since, page(cursor.take(), $limit))
                .await
                .unwrap();
            sizes.push(got.len());
            rows.extend(got);
            match next {
                Some(n) => cursor = Some(n),
                None => break,
            }
        }
        (rows, sizes)
    }};
}

#[tokio::test]
async fn pages_across_equal_change_times_lose_and_repeat_nothing() {
    let fx = Fx::new().await;
    organizations(&fx, 7).await;
    let ex = exporter(&fx, Some(PEPPER));
    let (rows, sizes) = drain!(ex, company_domains, None, 3);
    assert_eq!(sizes, [3, 3, 1]);
    let mut domains: Vec<String> = rows.iter().map(|r| r.domain.clone()).collect();
    domains.sort();
    domains.dedup();
    assert_eq!(domains.len(), 7, "every domain once");
    let (by_project, _) = drain!(ex, company_domains_by_project, None, 2);
    assert_eq!(by_project.len(), 7);
    assert!(by_project.iter().all(|r| r.project_id == Some(fx.project)));
    let (companies, sizes) = drain!(ex, companies, None, 7);
    assert_eq!(
        sizes,
        [7],
        "a page that ends exactly has no empty successor"
    );
    assert_eq!(companies.len(), 7);
}

#[tokio::test]
async fn since_is_inclusive_and_a_cursor_belongs_to_one_export() {
    let fx = Fx::new().await;
    let orgs = organizations(&fx, 3).await;
    let ex = exporter(&fx, None);
    // Every organization changed at 2026-10-20T13:06:11Z.
    let at: Timestamp = "2026-10-20T13:06:11Z".parse().unwrap();
    let later: Timestamp = "2026-10-20T13:06:12Z".parse().unwrap();
    let (rows, _) = drain!(ex, companies, Some(at), 10);
    assert_eq!(rows.len(), 3, "a change at `since` is included");
    let (rows, _) = drain!(ex, companies, Some(later), 10);
    assert!(rows.is_empty());
    // A trashed one changes later and is the only one a later `since` returns.
    let w = Fx::crm();
    let mut tx = fx.begin().await;
    let mut trashed = orgs[1].clone();
    trashed.status = OrganizationStatus::Trashed;
    trashed.standard.deleted_at = Some(later);
    trashed.standard.updated_at = later;
    w.upsert_organization(&mut tx, &trashed).await.unwrap();
    tx.commit().await.unwrap();
    let (rows, _) = drain!(ex, companies, Some(later), 10);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].removed);
    assert_eq!(rows[0].status, ExportCompanyStatus::Active);
    // Cursors.
    let first = ex.companies(None, page(None, 1)).await.unwrap();
    let cursor = first.next.unwrap();
    let wrong = ex
        .company_redirects(None, page(Some(cursor.clone()), 1))
        .await;
    assert!(matches!(wrong, Err(DirectoryError::Invalid(_))));
    for bad in ["", "zz", "abc", "7b7d"] {
        let r = ex.companies(None, page(Some(bad.to_owned()), 1)).await;
        assert!(matches!(r, Err(DirectoryError::Invalid(_))), "{bad}");
    }
    // Limits: 0 is served as 1, a huge one as everything there is.
    assert_eq!(
        ex.companies(None, page(None, 0)).await.unwrap().rows.len(),
        1
    );
    assert_eq!(
        ex.companies(None, page(None, u32::MAX))
            .await
            .unwrap()
            .rows
            .len(),
        3
    );
}

#[tokio::test]
async fn statuses_and_redirects() {
    let fx = Fx::new().await;
    let mut orgs = organizations(&fx, 4).await;
    let w = Fx::crm();
    let mut tx = fx.begin().await;
    orgs[1].status = OrganizationStatus::Hidden;
    w.upsert_organization(&mut tx, &orgs[1]).await.unwrap();
    orgs[2].status = OrganizationStatus::Merged;
    orgs[2].merged_into = Some(orgs[3].id);
    w.upsert_organization(&mut tx, &orgs[2]).await.unwrap();
    tx.commit().await.unwrap();
    let ex = exporter(&fx, None);
    let (rows, _) = drain!(ex, companies, None, 10);
    let by_key = |k: &str| rows.iter().find(|r| r.key == k).unwrap().clone();
    assert_eq!(by_key("C-1").status, ExportCompanyStatus::Active);
    assert_eq!(by_key("C-2").status, ExportCompanyStatus::Hidden);
    assert!(!by_key("C-2").removed);
    assert_eq!(by_key("C-3").status, ExportCompanyStatus::Merged);
    assert!(by_key("C-3").removed);
    let (redirects, _) = drain!(ex, company_redirects, None, 1);
    assert_eq!(redirects.len(), 1);
    assert_eq!(redirects[0].from_key, "C-3");
    assert_eq!(redirects[0].to_key, "C-4");
    let (domains, _) = drain!(ex, company_domains, None, 10);
    let merged = domains.iter().find(|d| d.company_key == "C-3").unwrap();
    assert!(merged.removed, "a merged organization's domain is removed");
}

#[tokio::test]
async fn a_released_domain_is_a_removed_row_only_with_since() {
    let fx = Fx::new().await;
    let orgs = organizations(&fx, 2).await;
    let w = Fx::crm();
    let past: Timestamp = "2020-01-01T00:00:00Z".parse().unwrap();
    let ex = exporter(&fx, None);
    let mut tx = fx.begin().await;
    w.retract_identifier(
        &mut tx,
        &RetractIdentifier {
            project_id: fx.project,
            kind: IdentifierKind::Domain,
            value: "o1.example".to_owned(),
        },
    )
    .await
    .unwrap();
    // `o2.example` moves to the first organization: closed for the old owner, current for the new.
    w.retract_identifier(
        &mut tx,
        &RetractIdentifier {
            project_id: fx.project,
            kind: IdentifierKind::Domain,
            value: "o2.example".to_owned(),
        },
    )
    .await
    .unwrap();
    w.assert_identifier(&mut tx, &domain(&fx, orgs[0].id, "o2.example"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let (full, _) = drain!(ex, company_domains, None, 10);
    assert_eq!(full.len(), 1, "a full export has no closed row");
    assert_eq!(full[0].domain, "o2.example");
    assert_eq!(full[0].company_key, "C-1");
    let (since, _) = drain!(ex, company_domains, Some(past), 10);
    let released = since.iter().find(|r| r.domain == "o1.example").unwrap();
    assert!(released.removed);
    let moved: Vec<_> = since.iter().filter(|r| r.domain == "o2.example").collect();
    assert_eq!(
        moved.len(),
        1,
        "no stale removed row beside the current owner"
    );
    assert!(!moved[0].removed);
    assert_eq!(moved[0].company_key, "C-1");
}

#[tokio::test]
async fn an_account_is_one_row_that_follows_its_link() {
    let fx = Fx::new().await;
    let orgs = organizations(&fx, 2).await;
    let w = Fx::crm();
    let ex = exporter(&fx, None);
    let mut tx = fx.begin().await;
    let a = w
        .upsert_account(&mut tx, &account("quince", "ws-1"))
        .await
        .unwrap();
    let b = w
        .upsert_account(&mut tx, &account("quince", "ws:2"))
        .await
        .unwrap();
    w.assert_relation(&mut tx, &billed(&fx, orgs[0].id, a))
        .await
        .unwrap();
    w.assert_relation(&mut tx, &billed(&fx, orgs[0].id, b))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let (rows, _) = drain!(ex, account_companies, None, 10);
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .any(|r| r.account_id == "ws:2" && r.namespace == "quince")
    );
    assert!(rows.iter().all(|r| !r.removed && r.company_key == "C-1"));
    // `ws-1` moves to the second organization, `ws:2` is unlinked.
    let mut tx = fx.begin().await;
    let end = |from, to| RetractRelation {
        project_id: fx.project,
        kind: RelationKind::BilledAs,
        from_id: from,
        to_id: to,
        valid_to: None,
    };
    w.retract_relation(&mut tx, &end(orgs[0].id, a))
        .await
        .unwrap();
    w.assert_relation(&mut tx, &billed(&fx, orgs[1].id, a))
        .await
        .unwrap();
    w.retract_relation(&mut tx, &end(orgs[0].id, b))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let (rows, _) = drain!(ex, account_companies, None, 1);
    assert_eq!(rows.len(), 2, "one row per account, whatever its history");
    let one = rows.iter().find(|r| r.account_id == "ws-1").unwrap();
    assert_eq!((one.company_key.as_str(), one.removed), ("C-2", false));
    let two = rows.iter().find(|r| r.account_id == "ws:2").unwrap();
    assert_eq!((two.company_key.as_str(), two.removed), ("C-1", true));
}

#[tokio::test]
async fn person_keys_use_the_pepper_and_resume_inside_one_change_time() {
    let fx = Fx::new().await;
    let w = Fx::crm();
    let mut tx = fx.begin().await;
    let mut emails = Vec::new();
    for k in 1..=5 {
        let p = fx.person(k, &format!("Person {k}"));
        w.upsert_person(&mut tx, &p).await.unwrap();
        let email = format!("person{k}@mail.example");
        w.assert_identifier(&mut tx, &fx.email(p.id, &email, AssertionMethod::Manual))
            .await
            .unwrap();
        emails.push((p.id, email));
    }
    tx.commit().await.unwrap();
    let none = exporter(&fx, None);
    let (rows, _) = drain!(none, person_email_keys, None, 10);
    assert!(rows.is_empty(), "no pepper, no keys");
    let ex = exporter(&fx, Some(PEPPER));
    let (rows, sizes) = drain!(ex, person_email_keys, None, 2);
    assert_eq!(
        sizes,
        [2, 2, 1],
        "all five share one change time and still page"
    );
    let mut got: Vec<String> = rows.iter().map(|r| r.email_hmac.clone()).collect();
    got.sort();
    let mut want: Vec<String> = emails
        .iter()
        .map(|(_, e)| email_hmac(e, Some(PEPPER)).unwrap())
        .collect();
    want.sort();
    assert_eq!(got, want);
    assert!(rows.iter().all(|r| !r.removed && r.company_id.is_none()));
}

#[tokio::test]
async fn a_person_belongs_to_the_holder_of_the_domain_else_the_only_affiliation() {
    let fx = Fx::new().await;
    let orgs = organizations(&fx, 3).await;
    let w = Fx::crm();
    let mut tx = fx.begin().await;
    let held = fx.person(1, "Holder");
    let only = fx.person(2, "Only");
    let two = fx.person(3, "Two");
    for (p, email) in [
        (&held, "a@o1.example"),
        (&only, "b@elsewhere.example"),
        (&two, "c@elsewhere.example"),
    ] {
        w.upsert_person(&mut tx, p).await.unwrap();
        w.assert_identifier(&mut tx, &fx.email(p.id, email, AssertionMethod::Manual))
            .await
            .unwrap();
    }
    w.assert_relation(&mut tx, &fx.works_at(held.id, orgs[1].id))
        .await
        .unwrap();
    w.assert_relation(&mut tx, &fx.works_at(only.id, orgs[1].id))
        .await
        .unwrap();
    w.assert_relation(&mut tx, &fx.works_at(two.id, orgs[1].id))
        .await
        .unwrap();
    w.assert_relation(&mut tx, &fx.works_at(two.id, orgs[2].id))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let ex = exporter(&fx, Some(PEPPER));
    let (rows, _) = drain!(ex, person_email_keys, None, 10);
    let of = |id: Uuid| rows.iter().find(|r| r.person_id == id).unwrap().company_id;
    assert_eq!(
        of(held.id),
        Some(orgs[0].id),
        "the domain holder beats the affiliation"
    );
    assert_eq!(of(only.id), Some(orgs[1].id));
    assert_eq!(of(two.id), None, "two affiliations decide nothing");
}

#[tokio::test]
async fn a_fenced_directory_is_an_error_never_an_empty_page() {
    let fx = Fx::new().await;
    organizations(&fx, 1).await;
    sqlx::query("UPDATE directory.purge_fence SET purging_since = now() WHERE id")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let ex = exporter(&fx, Some(PEPPER));
    assert_eq!(
        ex.companies(None, page(None, 10)).await.unwrap_err(),
        DirectoryError::Fenced
    );
    assert_eq!(
        ex.person_email_keys(None, page(None, 10))
            .await
            .unwrap_err(),
        DirectoryError::Fenced
    );
}

#[tokio::test]
async fn a_link_that_ended_before_the_copy_is_recorded_once_and_exported_as_removed() {
    let fx = Fx::new().await;
    let orgs = organizations(&fx, 1).await;
    let w = Fx::crm();
    let ended: Timestamp = "2026-10-21T08:00:00Z".parse().unwrap();
    for _ in 0..2 {
        let mut tx = fx.begin().await;
        let a = w
            .upsert_account(&mut tx, &account("quince", "ws-9"))
            .await
            .unwrap();
        w.record_closed_relation(&mut tx, &billed(&fx, orgs[0].id, a), ended)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.relation WHERE kind = 'billed_as'")
            .await,
        1,
        "recording twice writes once"
    );
    let ex = exporter(&fx, None);
    let (rows, _) = drain!(ex, account_companies, None, 10);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].removed);
    assert_eq!(rows[0].account_id, "ws-9");
    // Its change time is when the link ended, or the organization's change if later.
    let at: Timestamp = "2026-10-20T13:06:11Z".parse().unwrap();
    assert_eq!(drain!(ex, account_companies, Some(at), 10).0.len(), 1);
    let after: Timestamp = "2026-10-22T00:00:00Z".parse().unwrap();
    assert!(drain!(ex, account_companies, Some(after), 10).0.is_empty());
}
