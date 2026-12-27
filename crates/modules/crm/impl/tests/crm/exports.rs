//! The CRM exports for the Analytics sync (CC6 E1, D14 to D16): rows of a fictional dataset,
//! change detection with `since`, keyset paging that serves every row once (also across ties),
//! and the email key that never leaves the CRM as an address.

use std::sync::Arc;

use jiff::SignedDuration;
use serde_json::json;
use uuid::Uuid;
use wrapt_analytics_api::identity::email_hmac;
use wrapt_core::{Timestamp, time::Clock};
use wrapt_crm_api::{
    CompanyStatus, CrmError, CrmExports, EraseMode, ExportPage, MAX_EXPORT_PAGE, SourceKind,
    SubjectIdentifiers,
};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::support::{Fx, cmd, member, pii_admin, pii_member};

const PEPPER: &[u8] = b"fictional-pepper-for-tests";

/// Drains one export with the given page size, asserting that no cursor holds an address.
macro_rules! drain {
    ($ex:expr, $method:ident, $since:expr, $limit:expr) => {{
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let batch = $ex
                .$method(
                    $since,
                    ExportPage {
                        cursor: cursor.clone(),
                        limit: $limit,
                    },
                )
                .await
                .unwrap();
            if let Some(next) = &batch.next {
                assert!(!next.contains('@'), "a cursor must not carry an address");
                assert_ne!(Some(next), cursor.as_ref(), "the cursor must advance");
            }
            out.extend(batch.rows);
            match batch.next {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        out
    }};
}

fn exports(fx: &Fx) -> Arc<dyn CrmExports> {
    wrapt_crm::exports(fx.deps.clone(), Some(PEPPER.to_vec()))
}

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

async fn cid(fx: &Fx, n: i64) -> Uuid {
    sqlx::query_scalar("SELECT id FROM crm.company WHERE number = $1")
        .bind(n)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn pid(fx: &Fx, n: i64) -> Uuid {
    sqlx::query_scalar("SELECT id FROM crm.person WHERE number = $1")
        .bind(n)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

/// C-1 Kestrel Robotics (two domains, `org_size` 120, accounts `quince:ws-1` and `quince:ws-2`),
/// C-2 Northwind Logistics (`org_size` 40, account `quince:ws-3`), C-3 Orbit Labs.
/// P-1 Ada, two addresses on C-1's domain, works at C-1. P-2 Grace, an address on a domain no
/// company holds, works only at C-2. P-3 Lone, an address nobody holds, no company.
async fn world() -> Fx {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    for (name, site, size) in [
        ("Kestrel Robotics", "kestrel-robotics.example", Some(120)),
        ("Northwind Logistics", "northwind.example", Some(40)),
        ("Orbit Labs", "orbit.example", None),
    ] {
        let mut body = json!({"name": name, "website": site});
        if let Some(size) = size {
            body["custom"] = json!({"org_size": size});
        }
        fx.service.create_company(&cx, cmd(body)).await.unwrap();
    }
    fx.service
        .add_domain(
            &cx,
            "C-1",
            cmd(json!({"domain": "kestrel-labs.example"})),
            None,
        )
        .await
        .unwrap();
    for (company, person) in [
        (
            "C-1",
            json!({"full_name": "Ada Example", "emails": [{"email": "ada@kestrel-robotics.example", "primary": true}, {"email": "ada.work@kestrel-robotics.example"}]}),
        ),
        (
            "C-2",
            json!({"full_name": "Grace Example", "emails": [{"email": "grace@mail.example", "primary": true}]}),
        ),
    ] {
        fx.service
            .add_contact(&cx, company, cmd(json!({"person": person})))
            .await
            .unwrap();
    }
    fx.service
        .create_person(
            &cx,
            cmd(json!({"full_name": "Lone Example", "emails": [{"email": "lone@nowhere.example", "primary": true}]})),
        )
        .await
        .unwrap();
    for (company, account) in [
        ("C-1", "quince:ws-1"),
        ("C-1", "quince:ws-2"),
        ("C-2", "quince:ws-3"),
    ] {
        fx.service
            .link_account(&cx, company, cmd(json!({"account_ref": account})))
            .await
            .unwrap();
    }
    fx
}

fn hour(fx: &Fx) -> Timestamp {
    fx.clock.advance(SignedDuration::from_hours(1));
    fx.clock.now()
}

fn page(limit: u32) -> ExportPage {
    ExportPage {
        cursor: None,
        limit,
    }
}

#[tokio::test]
async fn a_full_export_returns_every_row_of_the_dataset() {
    let fx = world().await;
    let ex = exports(&fx);
    let (c1, c2, c3) = (cid(&fx, 1).await, cid(&fx, 2).await, cid(&fx, 3).await);

    let domains = drain!(ex, company_domains, None, 100);
    let got: Vec<_> = domains
        .iter()
        .map(|d| {
            (
                d.domain.as_str(),
                d.company_id,
                d.company_key.as_str(),
                d.removed,
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("kestrel-labs.example", c1, "C-1", false),
            ("kestrel-robotics.example", c1, "C-1", false),
            ("northwind.example", c2, "C-2", false),
            ("orbit.example", c3, "C-3", false),
        ]
    );

    let accounts = drain!(ex, account_companies, None, 100);
    let got: Vec<_> = accounts
        .iter()
        .map(|a| {
            (
                a.namespace.as_str(),
                a.account_id.as_str(),
                a.company_id,
                a.removed,
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("quince", "ws-1", c1, false),
            ("quince", "ws-2", c1, false),
            ("quince", "ws-3", c2, false)
        ]
    );
    assert_eq!(accounts[0].company_key, "C-1");

    assert!(drain!(ex, company_redirects, None, 100).is_empty());

    let companies = drain!(ex, companies, None, 100);
    assert_eq!(companies.len(), 3);
    let kestrel = companies.iter().find(|c| c.id == c1).unwrap();
    assert_eq!(
        (
            kestrel.key.as_str(),
            kestrel.name.as_str(),
            kestrel.status,
            kestrel.removed
        ),
        ("C-1", "Kestrel Robotics", CompanyStatus::Active, false)
    );

    // Only companies with a firmographic value have a row.
    let firmo = drain!(ex, company_firmographics, None, 100);
    assert_eq!(firmo.len(), 2);
    let kestrel = firmo.iter().find(|f| f.company_id == c1).unwrap();
    assert_eq!(kestrel.org_size, Some(120));
    assert_eq!(kestrel.employee_range.as_deref(), Some("51-200"));
    assert_eq!(kestrel.industry, None);
    assert_eq!(kestrel.source_kind, Some(SourceKind::User));
    assert!(kestrel.observed_at.is_some());
    assert!(!kestrel.removed);
    let northwind = firmo.iter().find(|f| f.company_id == c2).unwrap();
    assert_eq!(northwind.employee_range.as_deref(), Some("11-50"));

    let keys = drain!(ex, person_email_keys, None, 100);
    assert_eq!(keys.len(), 4);
}

#[tokio::test]
async fn firmographics_read_the_custom_keys_and_the_provenance_of_the_latest_one() {
    let fx = world().await;
    let ex = exports(&fx);
    let c1 = cid(&fx, 1).await;
    // Fields without a definition yet are read from `custom` under their own keys.
    sqlx::query("UPDATE crm.company SET custom = custom || '{\"industry\": \"Robotics\", \"hq_country\": \"DE\", \"founded_year\": 2015}' WHERE id = $1")
        .bind(c1)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let later = hour(&fx);
    sqlx::query("INSERT INTO crm.field_source (entity_id, field_key, source_kind, observed_at, applied_at, applied_by) VALUES ($1, 'custom.industry', 'vendor', $2, $3, '{}')")
        .bind(c1)
        .bind(later)
        .bind(later)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let rows = drain!(ex, company_firmographics, None, 100);
    let row = rows.iter().find(|r| r.company_id == c1).unwrap();
    assert_eq!(row.industry.as_deref(), Some("Robotics"));
    assert_eq!(row.hq_country.as_deref(), Some("DE"));
    assert_eq!(row.founded_year, Some(2015));
    assert_eq!(row.source_kind, Some(SourceKind::Vendor));
    assert_eq!(row.observed_at, Some(later));
    // The vendor write moves the change time.
    let since = drain!(ex, company_firmographics, Some(later), 100);
    assert_eq!(since.len(), 1);
}

#[tokio::test]
async fn since_picks_up_a_domain_add_and_leaves_the_untouched_rows() {
    let fx = world().await;
    let ex = exports(&fx);
    let since = hour(&fx);
    let cx = fx.cx(pii_member(1));
    assert!(drain!(ex, company_domains, Some(since), 100).is_empty());
    fx.service
        .add_domain(
            &cx,
            "C-3",
            cmd(json!({"domain": "orbit-labs.example"})),
            None,
        )
        .await
        .unwrap();
    let got = drain!(ex, company_domains, Some(since), 100);
    let mut names: Vec<_> = got.iter().map(|d| d.domain.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["orbit-labs.example", "orbit.example"]);
    let names: Vec<_> = drain!(ex, companies, Some(since), 100)
        .into_iter()
        .map(|c| c.key)
        .collect();
    assert_eq!(names, ["C-3"]);
}

#[tokio::test]
async fn a_merge_moves_the_domains_adds_a_redirect_and_removes_the_loser() {
    let fx = world().await;
    let ex = exports(&fx);
    let (c1, c2) = (cid(&fx, 1).await, cid(&fx, 2).await);
    let since = hour(&fx);
    fx.service
        .merge_company(
            &fx.cx(pii_admin(1)),
            "C-2",
            cmd(json!({"into": "C-1"})),
            None,
        )
        .await
        .unwrap();

    let domains = drain!(ex, company_domains, Some(since), 100);
    let northwind = domains
        .iter()
        .find(|d| d.domain == "northwind.example")
        .unwrap();
    assert_eq!((northwind.company_id, northwind.removed), (c1, false));
    assert_eq!(northwind.company_key, "C-1");

    let redirects = drain!(ex, company_redirects, Some(since), 100);
    assert_eq!(redirects.len(), 1);
    let r = &redirects[0];
    assert_eq!(
        (r.from_id, r.from_key.as_str(), r.to_id, r.to_key.as_str()),
        (c2, "C-2", c1, "C-1")
    );
    assert_eq!(drain!(ex, company_redirects, None, 100).len(), 1);

    let companies = drain!(ex, companies, Some(since), 100);
    let loser = companies.iter().find(|c| c.id == c2).unwrap();
    assert_eq!((loser.status, loser.removed), (CompanyStatus::Merged, true));
    let survivor = companies.iter().find(|c| c.id == c1).unwrap();
    assert!(!survivor.removed);

    let firmo = drain!(ex, company_firmographics, Some(since), 100);
    let loser = firmo.iter().find(|f| f.company_id == c2).unwrap();
    assert!(loser.removed);

    // The account of the loser now belongs to the survivor.
    let accounts = drain!(ex, account_companies, Some(since), 100);
    let moved = accounts.iter().find(|a| a.account_id == "ws-3").unwrap();
    assert_eq!((moved.company_id, moved.removed), (c1, false));
}

#[tokio::test]
async fn a_second_merge_repoints_the_earlier_redirect() {
    let fx = world().await;
    let ex = exports(&fx);
    let (c1, c2, c3) = (cid(&fx, 1).await, cid(&fx, 2).await, cid(&fx, 3).await);
    let admin = fx.cx(pii_admin(1));
    fx.service
        .merge_company(&admin, "C-2", cmd(json!({"into": "C-3"})), None)
        .await
        .unwrap();
    let since = hour(&fx);
    fx.service
        .merge_company(&admin, "C-3", cmd(json!({"into": "C-1"})), None)
        .await
        .unwrap();
    let redirects = drain!(ex, company_redirects, Some(since), 100);
    let mut got: Vec<_> = redirects.iter().map(|r| (r.from_id, r.to_id)).collect();
    got.sort();
    let mut want = vec![(c2, c1), (c3, c1)];
    want.sort();
    assert_eq!(
        got, want,
        "the earlier loser now points at the final survivor"
    );
}

#[tokio::test]
async fn an_account_link_and_an_unlink_are_seen_with_removed_set_on_the_unlink() {
    let fx = world().await;
    let ex = exports(&fx);
    let cx = fx.cx(pii_member(1));
    let since = hour(&fx);
    fx.service
        .link_account(&cx, "C-3", cmd(json!({"account_ref": "quince:ws-4"})))
        .await
        .unwrap();
    let got = drain!(ex, account_companies, Some(since), 100);
    assert_eq!(got.len(), 1);
    assert_eq!(
        (got[0].account_id.as_str(), got[0].removed),
        ("ws-4", false)
    );
    assert_eq!(got[0].company_key, "C-3");

    let since = hour(&fx);
    fx.service
        .unlink_account(&cx, "C-3", "quince:ws-4")
        .await
        .unwrap();
    let got = drain!(ex, account_companies, Some(since), 100);
    assert_eq!(got.len(), 1);
    assert_eq!((got[0].account_id.as_str(), got[0].removed), ("ws-4", true));
    // A full export keeps the unlinked account as a removed row.
    let all = drain!(ex, account_companies, None, 100);
    assert_eq!(all.len(), 4);
    assert!(all.iter().filter(|a| a.removed).count() == 1);
}

#[tokio::test]
async fn an_org_size_change_is_seen_and_clearing_it_removes_the_row() {
    let fx = world().await;
    let ex = exports(&fx);
    let c1 = cid(&fx, 1).await;
    let cx = fx.cx(pii_member(1));
    let since = hour(&fx);
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"custom": {"org_size": 300}})), None)
        .await
        .unwrap();
    let got = drain!(ex, company_firmographics, Some(since), 100);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].company_id, c1);
    assert_eq!(got[0].employee_range.as_deref(), Some("201-500"));
    assert_eq!(got[0].observed_at, Some(since));

    let since = hour(&fx);
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"custom": {"org_size": null}})), None)
        .await
        .unwrap();
    let got = drain!(ex, company_firmographics, Some(since), 100);
    assert_eq!(got.len(), 1);
    assert!(got[0].removed);
    assert_eq!(got[0].org_size, None);
    // A full export has no row for a company without values.
    let all = drain!(ex, company_firmographics, None, 100);
    assert!(all.iter().all(|f| f.company_id != c1));
}

#[tokio::test]
async fn a_deleted_company_is_removed_in_every_export() {
    let fx = world().await;
    let ex = exports(&fx);
    let (c2,) = (cid(&fx, 2).await,);
    let since = hour(&fx);
    fx.service
        .delete_company(&fx.cx(pii_admin(1)), "C-2", None)
        .await
        .unwrap();
    assert!(
        drain!(ex, companies, Some(since), 100)
            .iter()
            .any(|c| c.id == c2 && c.removed)
    );
    assert!(
        drain!(ex, company_domains, Some(since), 100)
            .iter()
            .any(|d| d.company_id == c2 && d.removed)
    );
    assert!(
        drain!(ex, account_companies, Some(since), 100)
            .iter()
            .any(|a| a.company_id == c2 && a.removed)
    );
    assert!(
        drain!(ex, company_firmographics, Some(since), 100)
            .iter()
            .any(|f| f.company_id == c2 && f.removed)
    );
}

#[tokio::test]
async fn paging_serves_every_row_once_in_a_stable_order_across_ties() {
    let fx = world().await;
    let ex = exports(&fx);
    // The manual clock has not moved: the two domains of C-1, its two accounts and Ada's two
    // addresses share one change time, so a page of two ends between them.
    let t: i64 = fx
        .scalar("SELECT count(DISTINCT created_at) FROM crm.company_domain WHERE company_id = (SELECT id FROM crm.company WHERE number = 1)")
        .await;
    assert_eq!(t, 1);
    for limit in [1, 2, 3] {
        assert_eq!(
            drain!(ex, company_domains, None, limit),
            drain!(ex, company_domains, None, 100),
            "domains, limit {limit}"
        );
        assert_eq!(
            drain!(ex, account_companies, None, limit),
            drain!(ex, account_companies, None, 100),
            "accounts, limit {limit}"
        );
        assert_eq!(
            drain!(ex, companies, None, limit),
            drain!(ex, companies, None, 100),
            "companies, limit {limit}"
        );
        assert_eq!(
            drain!(ex, company_firmographics, None, limit),
            drain!(ex, company_firmographics, None, 100),
            "firmographics, limit {limit}"
        );
        assert_eq!(
            drain!(ex, person_email_keys, None, limit),
            drain!(ex, person_email_keys, None, 100),
            "keys, limit {limit}"
        );
    }
    let two = drain!(ex, company_domains, None, 2);
    assert_eq!(two.len(), 4);
    let mut seen: Vec<_> = two.iter().map(|d| d.domain.clone()).collect();
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 4);
    let keys = drain!(ex, person_email_keys, None, 2);
    let mut hashes: Vec<_> = keys.iter().map(|k| k.email_hmac.clone()).collect();
    hashes.sort();
    hashes.dedup();
    assert_eq!(hashes.len(), 4);

    // The same after a merge makes the redirects non-empty.
    fx.service
        .merge_company(
            &fx.cx(pii_admin(1)),
            "C-2",
            cmd(json!({"into": "C-1"})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        drain!(ex, company_redirects, None, 1),
        drain!(ex, company_redirects, None, 100)
    );
}

#[tokio::test]
async fn person_keys_are_hmacs_of_the_canonical_email_with_the_pepper() {
    let fx = world().await;
    let ex = exports(&fx);
    let (p1, p2, p3) = (pid(&fx, 1).await, pid(&fx, 2).await, pid(&fx, 3).await);
    let (c1, c2) = (cid(&fx, 1).await, cid(&fx, 2).await);
    let keys = drain!(ex, person_email_keys, None, 100);
    for (email, person, key, company) in [
        ("ada@kestrel-robotics.example", p1, "P-1", Some(c1)),
        ("ada.work@kestrel-robotics.example", p1, "P-1", Some(c1)),
        // No company holds mail.example: the only affiliation decides.
        ("grace@mail.example", p2, "P-2", Some(c2)),
        // Neither a domain nor an affiliation.
        ("lone@nowhere.example", p3, "P-3", None),
    ] {
        let hash = email_hmac(email, Some(PEPPER)).unwrap();
        assert_eq!(hash.len(), 64);
        let row = keys
            .iter()
            .find(|k| k.email_hmac == hash)
            .unwrap_or_else(|| panic!("no key for {email}"));
        assert_eq!(
            (
                row.person_id,
                row.person_key.as_str(),
                row.company_id,
                row.removed
            ),
            (person, key, company, false),
            "{email}"
        );
    }
}

#[tokio::test]
async fn the_domain_company_wins_over_the_affiliation() {
    let fx = world().await;
    let ex = exports(&fx);
    let cx = fx.cx(pii_member(1));
    // Grace also works at C-3, but her address is on C-3's domain.
    fx.service
        .update_person(
            &cx,
            "P-2",
            cmd(json!({"emails": [{"email": "grace@orbit.example", "primary": true}]})),
            None,
        )
        .await
        .unwrap();
    fx.service
        .add_contact(&cx, "C-3", cmd(json!({"person": "P-2"})))
        .await
        .unwrap();
    let hash = email_hmac("grace@orbit.example", Some(PEPPER)).unwrap();
    let keys = drain!(ex, person_email_keys, None, 100);
    let row = keys.iter().find(|k| k.email_hmac == hash).unwrap();
    assert_eq!(row.company_id, Some(cid(&fx, 3).await));
    // Two affiliations and no domain match: no company.
    fx.service
        .update_person(
            &cx,
            "P-2",
            cmd(json!({"emails": [{"email": "grace@mail.example", "primary": true}]})),
            None,
        )
        .await
        .unwrap();
    let hash = email_hmac("grace@mail.example", Some(PEPPER)).unwrap();
    let keys = drain!(ex, person_email_keys, None, 100);
    let row = keys.iter().find(|k| k.email_hmac == hash).unwrap();
    assert_eq!(row.company_id, None);
}

#[tokio::test]
async fn without_a_pepper_there_are_no_person_keys() {
    let fx = world().await;
    let ex = wrapt_crm::exports(fx.deps.clone(), None);
    assert!(drain!(ex, person_email_keys, None, 100).is_empty());
    let ex = wrapt_crm::exports(fx.deps.clone(), Some(Vec::new()));
    assert!(drain!(ex, person_email_keys, None, 100).is_empty());
}

#[tokio::test]
async fn person_keys_follow_emails_added_and_merged_persons() {
    let fx = world().await;
    let ex = exports(&fx);
    let (p1, p2) = (pid(&fx, 1).await, pid(&fx, 2).await);
    let cx = fx.cx(pii_member(1));
    let since = hour(&fx);
    fx.service
        .update_person(
            &cx,
            "P-3",
            cmd(json!({"emails": [{"email": "lone@nowhere.example", "primary": true}, {"email": "lone2@nowhere.example"}]})),
            None,
        )
        .await
        .unwrap();
    let got = drain!(ex, person_email_keys, Some(since), 100);
    assert_eq!(got.len(), 2, "the person's addresses");

    let since = hour(&fx);
    fx.service
        .merge_person(
            &fx.cx(pii_admin(1)),
            "P-2",
            cmd(json!({"into": "P-1"})),
            None,
        )
        .await
        .unwrap();
    let got = drain!(ex, person_email_keys, Some(since), 100);
    let grace = email_hmac("grace@mail.example", Some(PEPPER)).unwrap();
    let row = got.iter().find(|k| k.email_hmac == grace).unwrap();
    assert_eq!(
        (row.person_id, row.removed),
        (p1, false),
        "the address moved to the survivor"
    );
    assert!(got.iter().all(|k| k.person_id != p2));

    // A merged or erased person that still has an address row is removed.
    sqlx::query("UPDATE crm.person SET status = 'merged', merged_into_id = $2 WHERE id = $1")
        .bind(p1)
        .bind(pid(&fx, 3).await)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let keys = drain!(ex, person_email_keys, None, 100);
    assert!(keys.iter().filter(|k| k.person_id == p1).all(|k| k.removed));
}

#[tokio::test]
async fn an_erased_person_has_no_keys() {
    let fx = world().await;
    let ex = exports(&fx);
    let p3 = email_hmac("lone@nowhere.example", Some(PEPPER)).unwrap();
    assert!(
        drain!(ex, person_email_keys, None, 100)
            .iter()
            .any(|k| k.email_hmac == p3)
    );
    let since = hour(&fx);
    wrapt_crm::privacy(fx.deps.clone())
        .erase(
            &fx.system_cx(),
            &SubjectIdentifiers {
                emails: Vec::new(),
                person_refs: vec!["P-3".into()],
            },
            EraseMode::Delete,
        )
        .await
        .unwrap();
    let all = drain!(ex, person_email_keys, None, 100);
    assert_eq!(all.len(), 3);
    assert!(
        all.iter().all(|k| k.email_hmac != p3),
        "the earlier key is gone"
    );
    let _ = drain!(ex, person_email_keys, Some(since), 100);
}

#[tokio::test]
async fn a_malformed_cursor_is_refused_and_limits_are_clamped() {
    let fx = world().await;
    let ex = exports(&fx);
    for cursor in ["", "zz", "not a cursor", "7b7d", "00"] {
        let error = ex
            .company_domains(
                None,
                ExportPage {
                    cursor: Some(cursor.into()),
                    limit: 10,
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(error, CrmError::Invalid(_)),
            "{cursor:?}: {error:?}"
        );
    }
    // A cursor from another export is refused as well.
    let first = ex.company_domains(None, page(1)).await.unwrap();
    let cursor = first.next.unwrap();
    let error = ex
        .account_companies(
            None,
            ExportPage {
                cursor: Some(cursor.clone()),
                limit: 10,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, CrmError::Invalid(_)));
    // Limit zero is one row; a huge limit is the maximum, which serves everything here.
    assert_eq!(
        ex.company_domains(None, page(0)).await.unwrap().rows.len(),
        1
    );
    let all = ex
        .company_domains(None, page(MAX_EXPORT_PAGE * 10))
        .await
        .unwrap();
    assert_eq!((all.rows.len(), all.next), (4, None));
    let _ = (id(1), member(1));
}

// ---- company_domains_by_project (Projects FU3) ----------------------------------------------

type ProjectDomain = (String, Option<Uuid>, bool);

fn project_domains(rows: Vec<wrapt_crm_api::ProjectCompanyDomainRow>) -> Vec<ProjectDomain> {
    let mut out: Vec<_> = rows
        .into_iter()
        .map(|r| (r.domain, r.project_id, r.removed))
        .collect();
    out.sort();
    out
}

async fn put_project(fx: &Fx, company: i64, project: Uuid) {
    sqlx::query(
        "INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2) ON CONFLICT DO NOTHING",
    )
    .bind(project)
    .bind(format!("fu3-{}", project.simple()))
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE crm.company_domain SET project_id = $1 WHERE company_id = (SELECT id FROM crm.company WHERE number = $2)")
        .bind(project)
        .bind(company)
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE crm.company SET project_id = $1 WHERE number = $2")
        .bind(project)
        .bind(company)
        .execute(fx.test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn the_domain_export_per_project_carries_each_domains_project() {
    let fx = world().await;
    let ex = exports(&fx);
    let (p1, p2) = (id(0xa1), id(0xa2));
    put_project(&fx, 1, p1).await;
    put_project(&fx, 2, p2).await;
    // C-3 was not moved: its domain keeps the first project it was stamped with at insert.
    let got = project_domains(drain!(ex, company_domains_by_project, None, 100));
    assert_eq!(
        got,
        [
            ("kestrel-labs.example".to_owned(), Some(p1), false),
            ("kestrel-robotics.example".to_owned(), Some(p1), false),
            ("northwind.example".to_owned(), Some(p2), false),
            ("orbit.example".to_owned(), Some(DEFAULT_PROJECT_ID), false),
        ]
    );
}

#[tokio::test]
async fn the_same_domain_in_two_projects_gives_two_rows_that_page_once() {
    let fx = world().await;
    let ex = exports(&fx);
    let (p1, p2) = (id(0xa1), id(0xa2));
    // PJ8a dropped the global primary key; the per-project unique index stays.
    put_project(&fx, 1, p1).await;
    put_project(&fx, 2, p2).await;
    sqlx::query(
        "INSERT INTO crm.company_domain (domain, company_id, is_primary, source, created_at, project_id) \
         SELECT 'orbit.example', id, false, 'test', now(), $1 FROM crm.company WHERE number = 2",
    )
    .bind(p2)
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE crm.company_domain SET project_id = $1 WHERE domain = 'orbit.example' AND project_id <> $2")
        .bind(p1)
        .bind(p2)
        .execute(fx.test.admin())
        .await
        .unwrap();
    // Equal change times for both orbit rows, so only the project breaks the tie in the keyset.
    sqlx::query("UPDATE crm.company_domain SET created_at = '2026-01-01T00:00:00Z' WHERE domain = 'orbit.example'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE crm.company SET updated_at = '2026-01-01T00:00:00Z' WHERE number IN (2, 3)",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let whole = project_domains(drain!(ex, company_domains_by_project, None, 100));
    let orbit: Vec<_> = whole.iter().filter(|r| r.0 == "orbit.example").collect();
    assert_eq!(orbit.len(), 2, "{whole:?}");
    for limit in [1, 2, 3] {
        let mut paged = drain!(ex, company_domains_by_project, None, limit);
        assert_eq!(paged.len(), whole.len(), "limit {limit}");
        assert_eq!(
            project_domains(std::mem::take(&mut paged)),
            whole,
            "limit {limit}"
        );
    }
}

#[tokio::test]
async fn deleted_and_merged_companies_domains_are_removed_in_the_project_export() {
    let fx = world().await;
    let ex = exports(&fx);
    let p1 = id(0xa1);
    put_project(&fx, 1, p1).await;
    put_project(&fx, 2, p1).await;
    let since = hour(&fx);
    fx.service
        .delete_company(&fx.cx(member(1)), "C-3", None)
        .await
        .unwrap();
    fx.service
        .merge_company(
            &fx.cx(pii_admin(1)),
            "C-2",
            cmd(json!({"into": "C-1"})),
            None,
        )
        .await
        .unwrap();
    let got = project_domains(drain!(ex, company_domains_by_project, Some(since), 100));
    // C-3 is deleted. A merge moves C-2's domain to the live survivor
    // C-1: it keeps its project and is not removed.
    assert!(got.iter().any(|r| r.0 == "orbit.example" && r.2), "{got:?}");
    assert!(
        got.contains(&("northwind.example".to_owned(), Some(p1), false)),
        "{got:?}"
    );
}

#[tokio::test]
async fn the_project_export_agrees_with_the_workspace_export_apart_from_the_project() {
    let fx = world().await;
    let ex = exports(&fx);
    put_project(&fx, 1, id(0xa1)).await;
    let plain: Vec<_> = drain!(ex, company_domains, None, 2)
        .into_iter()
        .map(|r| (r.domain, r.company_id, r.company_key, r.removed))
        .collect();
    let per: Vec<_> = drain!(ex, company_domains_by_project, None, 2)
        .into_iter()
        .map(|r| (r.domain, r.company_id, r.company_key, r.removed))
        .collect();
    assert_eq!(plain, per);
    // A company-domain cursor is not valid for the project export.
    let first = ex.company_domains(None, page(1)).await.unwrap();
    let err = ex
        .company_domains_by_project(
            None,
            ExportPage {
                cursor: first.next,
                limit: 1,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CrmError::Invalid { .. }), "{err:?}");
}

/// PL7 CRM review: a worker whose availability snapshot still says "enabled" must not
/// export once the purge fence is set; the database fence decides, in each export transaction.
#[tokio::test]
async fn a_set_purge_fence_makes_every_export_answer_disabled_whatever_the_snapshot_says() {
    let fx = world().await;
    let ex = exports(&fx);
    assert!(
        ex.company_domains(None, page(10)).await.is_ok(),
        "the snapshot says enabled and the fence is clear"
    );
    sqlx::query("UPDATE crm.purge_fence SET purging_since = now()")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        ex.company_domains(None, page(10)).await.unwrap_err(),
        CrmError::Disabled
    );
    assert_eq!(
        ex.companies(None, page(10)).await.unwrap_err(),
        CrmError::Disabled
    );
    assert_eq!(
        ex.person_email_keys(None, page(10)).await.unwrap_err(),
        CrmError::Disabled
    );
    wrapt_crm::clear_purge_fence(&fx.deps, &fx.system_cx())
        .await
        .unwrap();
    assert!(ex.companies(None, page(10)).await.is_ok());
}
