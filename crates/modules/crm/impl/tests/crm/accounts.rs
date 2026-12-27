//! Product account links (CC5 E1, D10): automatic linking by admin domains, manual overrides,
//! the events and the rebuilt weekly item. Facts go through the feed like a provider's consumer
//! would send them.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_crm_api::{CompanyFact, CrmError, FeedOutcome};

use crate::signals_rules::{
    account, apply, at, buying, customer, feed, fired, id, linked_account, usage, world,
};
use crate::support::{Fx, cmd, guest, member};

const KESTREL: &str = "kestrel-robotics.example";

fn with_admins(account: &Value, created: bool, admins: &[(&str, u32)]) -> CompanyFact {
    let domains: Vec<Value> = admins
        .iter()
        .map(|(d, n)| json!({"domain": d, "admins": n}))
        .collect();
    cmd(json!({
        "kind": "product_account", "fact_id": id(), "account": account, "name": "Kestrel QA",
        "created": created, "admin_domains": domains, "members": 9,
        "occurred_at": "2026-10-28T09:00:00Z",
    }))
}

async fn link_of(fx: &Fx, n: u32) -> Option<(Uuid, String, String)> {
    sqlx::query(
        "SELECT company_id, link_source, status FROM crm.company_account WHERE account_id = $1",
    )
    .bind(format!("ws-{n}"))
    .fetch_optional(fx.test.admin())
    .await
    .unwrap()
    .map(|r| (r.get("company_id"), r.get("link_source"), r.get("status")))
}

async fn events(fx: &Fx, kind: &str) -> Vec<Value> {
    fx.events(kind)
        .await
        .iter()
        .map(|r| r.get("payload"))
        .collect()
}

async fn second_company(fx: &Fx, name: &str, site: &str) -> String {
    fx.service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({"name": name, "website": site, "deal": {}})),
        )
        .await
        .unwrap()
        .key
}

#[tokio::test]
async fn two_of_three_admins_on_one_business_domain_link_the_account_before_the_rule_runs() {
    let (fx, company) = world("inbound", Some(2)).await;
    let fact = with_admins(&account(1), true, &[(KESTREL, 2), ("other.example", 1)]);
    assert_eq!(apply(&fx, fact).await, FeedOutcome::Applied);
    let (linked, source, status) = link_of(&fx, 1).await.expect("linked");
    assert_eq!(
        (linked, source.as_str(), status.as_str()),
        (company, "auto", "linked")
    );
    let linked_events = events(&fx, "crm.company_account.linked").await;
    assert_eq!(
        linked_events,
        [json!({"company": "C-1", "account_ref": "quince:ws-1", "link_source": "auto"})]
    );
    // The account was created and linked in the same apply: the rule fires.
    let rows = fired(&fx).await;
    assert_eq!(rows.len(), 1);
    // A later fact for the same account changes nothing and emits nothing.
    apply(
        &fx,
        with_admins(&account(1), false, &[(KESTREL, 2), ("other.example", 1)]),
    )
    .await;
    assert_eq!(events(&fx, "crm.company_account.linked").await.len(), 1);
}

#[tokio::test]
async fn a_tie_or_no_company_gives_no_link() {
    let (fx, _) = world("inbound", None).await;
    second_company(&fx, "Other Co", "other.example").await;
    // One of two on each of two companies: a tie.
    apply(
        &fx,
        with_admins(&account(1), false, &[(KESTREL, 1), ("other.example", 1)]),
    )
    .await;
    assert_eq!(link_of(&fx, 1).await, None);
    // The top domain has no company in the CRM.
    apply(
        &fx,
        with_admins(&account(2), false, &[("unknown.example", 3), (KESTREL, 1)]),
    )
    .await;
    assert_eq!(link_of(&fx, 2).await, None);
    // Below half of all admins.
    apply(
        &fx,
        with_admins(
            &account(3),
            false,
            &[(KESTREL, 1), ("a.example", 1), ("b.example", 1)],
        ),
    )
    .await;
    assert_eq!(link_of(&fx, 3).await, None);
    assert!(events(&fx, "crm.company_account.linked").await.is_empty());
}

#[tokio::test]
async fn free_mail_and_internal_domains_do_not_count() {
    let (fx, _) = world("inbound", None).await;
    // Two free-mail admins and one on the company's domain: one third.
    apply(
        &fx,
        with_admins(&account(1), false, &[("gmail.com", 2), (KESTREL, 1)]),
    )
    .await;
    assert_eq!(link_of(&fx, 1).await, None);
    // Free-mail alone never links, even if a company held the domain.
    apply(&fx, with_admins(&account(2), false, &[("gmail.com", 3)])).await;
    assert_eq!(link_of(&fx, 2).await, None);
    // The workspace's own domain is internal.
    fx.service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({"name": "Wrapt", "website": "wrapt.example", "deal": {}})),
        )
        .await
        .unwrap();
    apply(
        &fx,
        with_admins(&account(3), false, &[("wrapt.example", 3)]),
    )
    .await;
    assert_eq!(link_of(&fx, 3).await, None);
    // A business domain with a free-mail minority links.
    apply(
        &fx,
        with_admins(&account(4), false, &[(KESTREL, 2), ("gmail.com", 1)]),
    )
    .await;
    assert!(link_of(&fx, 4).await.is_some());
}

#[tokio::test]
async fn a_manual_unlink_survives_a_later_automatic_fact_and_a_manual_link_moves_the_account() {
    let (fx, company) = world("inbound", None).await;
    let other = second_company(&fx, "Other Co", "other.example").await;
    apply(&fx, with_admins(&account(1), false, &[(KESTREL, 3)])).await;
    assert_eq!(link_of(&fx, 1).await.unwrap().1, "auto");
    let cx = fx.cx(member(1));
    fx.service
        .unlink_account(&cx, "C-1", "quince:ws-1")
        .await
        .unwrap();
    let (_, source, status) = link_of(&fx, 1).await.unwrap();
    assert_eq!((source.as_str(), status.as_str()), ("manual", "unlinked"));
    // The unlink is idempotent and emits once.
    fx.service
        .unlink_account(&cx, "C-1", "quince:ws-1")
        .await
        .unwrap();
    assert_eq!(events(&fx, "crm.company_account.unlinked").await.len(), 1);
    // The next automatic fact leaves it alone.
    apply(&fx, with_admins(&account(1), false, &[(KESTREL, 3)])).await;
    assert_eq!(link_of(&fx, 1).await.unwrap().2, "unlinked");
    assert_eq!(events(&fx, "crm.company_account.linked").await.len(), 1);
    // A manual link to another company moves the account.
    let link = fx
        .service
        .link_account(&cx, &other, cmd(json!({"account_ref": "quince:ws-1"})))
        .await
        .unwrap();
    assert_eq!(
        (link.account_ref.as_str(), link.name.as_deref()),
        ("quince:ws-1", Some("Kestrel QA"))
    );
    let (moved, source, status) = link_of(&fx, 1).await.unwrap();
    assert_ne!(moved, company);
    assert_eq!((source.as_str(), status.as_str()), ("manual", "linked"));
    // Linking again is idempotent: one more event only.
    fx.service
        .link_account(&cx, &other, cmd(json!({"account_ref": "quince:ws-1"})))
        .await
        .unwrap();
    let linked = events(&fx, "crm.company_account.linked").await;
    assert_eq!(linked.len(), 2, "{linked:?}");
    assert_eq!(linked[1]["link_source"], "manual");
    // A manual link survives a later automatic fact naming the first company.
    apply(&fx, with_admins(&account(1), false, &[(KESTREL, 3)])).await;
    assert_eq!(link_of(&fx, 1).await.unwrap().0, moved);
}

#[tokio::test]
async fn moving_an_account_emits_unlinked_for_the_old_company_and_linked_for_the_new() {
    let (fx, _) = world("inbound", None).await;
    let other = second_company(&fx, "Other Co", "other.example").await;
    apply(&fx, with_admins(&account(1), false, &[(KESTREL, 3)])).await;
    fx.service
        .link_account(
            &fx.cx(member(1)),
            &other,
            cmd(json!({"account_ref": "quince:ws-1"})),
        )
        .await
        .unwrap();
    assert_eq!(
        events(&fx, "crm.company_account.unlinked").await,
        [json!({"company": "C-1", "account_ref": "quince:ws-1", "link_source": "auto"})]
    );
    let linked = events(&fx, "crm.company_account.linked").await;
    assert_eq!(linked[1]["company"], other.as_str());
}

#[tokio::test]
async fn a_bad_reference_is_invalid_an_unknown_company_not_found_and_a_guest_forbidden() {
    let (fx, _) = world("inbound", None).await;
    let cx = fx.cx(member(1));
    for bad in ["ws-1", ":x", "quince:", "Quince:ws 1"] {
        let e = fx
            .service
            .link_account(&cx, "C-1", cmd(json!({"account_ref": bad})))
            .await
            .unwrap_err();
        assert!(matches!(e, CrmError::Invalid { .. }), "{bad}: {e:?}");
    }
    let e = fx
        .service
        .link_account(&cx, "C-99", cmd(json!({"account_ref": "quince:ws-1"})))
        .await
        .unwrap_err();
    assert!(matches!(e, CrmError::NotFound), "{e:?}");
    let e = fx
        .service
        .unlink_account(&cx, "C-1", "quince:ws-1")
        .await
        .unwrap_err();
    assert!(matches!(e, CrmError::NotFound), "no link: {e:?}");
    let e = fx
        .service
        .link_account(
            &fx.cx(guest(3)),
            "C-1",
            cmd(json!({"account_ref": "quince:ws-1"})),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(e, CrmError::Forbidden | CrmError::NotFound),
        "{e:?}"
    );
}

#[tokio::test]
async fn the_company_read_lists_linked_accounts_with_their_names() {
    let (fx, _) = world("inbound", None).await;
    let cx = fx.cx(member(1));
    apply(&fx, with_admins(&account(1), false, &[(KESTREL, 3)])).await;
    apply(&fx, with_admins(&account(2), false, &[(KESTREL, 1)])).await;
    fx.service
        .link_account(&cx, "C-1", cmd(json!({"account_ref": "quince:ws-2"})))
        .await
        .unwrap();
    fx.service
        .unlink_account(&cx, "C-1", "quince:ws-2")
        .await
        .unwrap();
    let company = fx.service.company(&cx, "C-1").await.unwrap();
    assert_eq!(company.accounts.len(), 1);
    assert_eq!(company.accounts[0].account_ref, "quince:ws-1");
    assert_eq!(company.accounts[0].name.as_deref(), Some("Kestrel QA"));
    // The accounts list also shows the account that was unlinked by hand.
    let all = fx.service.company_accounts(&cx, "C-1").await.unwrap();
    assert_eq!(all.len(), 2);
}

#[tokio::test]
async fn a_link_change_rebuilds_the_weekly_items_and_the_summary_of_both_companies() {
    let (fx, _) = world("inbound", None).await;
    let other = second_company(&fx, "Other Co", "other.example").await;
    let cx = fx.cx(member(1));
    at(&fx, "2026-10-28T12:00:00Z");
    // The account is known but unlinked: its usage is stored and shows nowhere.
    apply(
        &fx,
        with_admins(&account(1), false, &[("unknown.example", 3)]),
    )
    .await;
    assert_eq!(
        apply(
            &fx,
            usage(&account(1), "2026-10-27", 14, "2026-10-27T23:00:00Z")
        )
        .await,
        FeedOutcome::Applied
    );
    let weeks = |fx: &Fx| {
        let pool = fx.test.admin().clone();
        async move {
            sqlx::query("SELECT c.number, (ti.payload->>'active_users_7d')::int AS n FROM crm.timeline_item ti JOIN crm.company c ON c.id = ti.company_id WHERE ti.kind = 'product.week' ORDER BY c.number")
                .fetch_all(&pool)
                .await
                .unwrap()
                .iter()
                .map(|r| (r.get::<i64, _>("number"), r.get::<i32, _>("n")))
                .collect::<Vec<_>>()
        }
    };
    assert!(weeks(&fx).await.is_empty());
    fx.service
        .link_account(&cx, "C-1", cmd(json!({"account_ref": "quince:ws-1"})))
        .await
        .unwrap();
    assert_eq!(weeks(&fx).await, [(1, 14)]);
    let users = |fx: &Fx, key: &'static str| {
        let c = fx.service.clone();
        let cx = fx.cx(member(1));
        async move {
            c.company(&cx, key)
                .await
                .unwrap()
                .summary
                .unwrap()
                .product_active_users_7d
        }
    };
    assert_eq!(users(&fx, "C-1").await, Some(14));
    // Moving the account takes the item from the first company and gives it to the second.
    fx.service
        .link_account(&cx, &other, cmd(json!({"account_ref": "quince:ws-1"})))
        .await
        .unwrap();
    assert_eq!(weeks(&fx).await, [(2, 14)]);
    assert_eq!(users(&fx, "C-1").await, None);
    assert_eq!(users(&fx, "C-2").await, Some(14));
    // Unlinking empties the second.
    fx.service
        .unlink_account(&cx, &other, "quince:ws-1")
        .await
        .unwrap();
    assert!(weeks(&fx).await.is_empty());
    assert_eq!(users(&fx, "C-2").await, None);
}

#[tokio::test]
async fn a_member_who_cannot_write_the_previous_company_cannot_move_its_account() {
    // CC5a review B2: the move checks the destination and the company the account leaves.
    let (fx, company) = world("inbound", None).await;
    let other = second_company(&fx, "Other Co", "other.example").await;
    apply(&fx, with_admins(&account(1), false, &[(KESTREL, 3)])).await;
    sqlx::query("UPDATE crm.company SET visibility = 'restricted', acl_principals = ARRAY[$1::uuid] WHERE id = $2")
        .bind(crate::support::user(2).as_uuid())
        .bind(company)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let e = fx
        .service
        .link_account(
            &fx.cx(member(4)),
            &other,
            cmd(json!({"account_ref": "quince:ws-1"})),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(e, CrmError::Forbidden | CrmError::NotFound),
        "{e:?}"
    );
    let (still, source, status) = link_of(&fx, 1).await.unwrap();
    assert_eq!(
        (still, source.as_str(), status.as_str()),
        (company, "auto", "linked")
    );
    assert!(events(&fx, "crm.company_account.unlinked").await.is_empty());
    // Someone who can write both moves it.
    fx.service
        .link_account(
            &fx.cx(member(2)),
            &other,
            cmd(json!({"account_ref": "quince:ws-1"})),
        )
        .await
        .unwrap();
    assert_ne!(link_of(&fx, 1).await.unwrap().0, company);
}

#[tokio::test]
async fn the_trash_purge_removes_a_company_with_cooldowns_links_and_revenue_customers() {
    // CC5a review M1: the signal tables reference the company; the purge clears them and keeps
    // the revenue row as an ordering tombstone.
    let (fx, company) = world("inbound", Some(2)).await;
    apply(&fx, buying(&["/pricing"], 3)).await;
    apply(
        &fx,
        customer("cus_1", 45000, "paying", "2026-10-28T09:00:00Z"),
    )
    .await;
    linked_account(&fx, company, 1).await;
    assert_eq!(fx.count("signal_fire").await, 1);
    assert_eq!(fx.count("company_account").await, 1);
    assert_eq!(fx.count("revenue_customer").await, 1);
    fx.service
        .delete_company(&fx.cx(member(1)), "C-1", None)
        .await
        .unwrap();
    at(&fx, "2026-12-05T09:00:00Z");
    fx.sweep_trash(wrapt_privacy_api::LegalHolds::empty()).await;
    assert_eq!(fx.count("company").await, 0, "the company is purged");
    assert_eq!(fx.count("signal_fire").await, 0);
    assert_eq!(fx.count("company_account").await, 0);
    assert_eq!(fx.count("revenue_customer").await, 1);
    let attached: i64 = fx
        .scalar("SELECT count(*) FROM crm.revenue_customer WHERE company_id IS NOT NULL")
        .await;
    assert_eq!(attached, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simultaneous_usage_of_two_accounts_ends_with_the_whole_weekly_total() {
    // CC5a review M2: the weekly item is rebuilt under a per-company lock, so the last writer
    // never stores a partial total.
    let (fx, company) = world("inbound", None).await;
    linked_account(&fx, company, 1).await;
    linked_account(&fx, company, 2).await;
    let feed = feed(&fx);
    let cx = fx.system_cx();
    for week in 0..12_i64 {
        let day = jiff::civil::date(2026, 7, 6)
            .checked_add(jiff::Span::new().days(7 * week))
            .unwrap();
        let as_of = format!("{day}T23:00:00Z");
        let (a, b) = tokio::join!(
            feed.apply(&cx, usage(&account(1), &day.to_string(), 10, &as_of)),
            feed.apply(&cx, usage(&account(2), &day.to_string(), 5, &as_of)),
        );
        assert_eq!(a.unwrap(), FeedOutcome::Applied);
        assert_eq!(b.unwrap(), FeedOutcome::Applied);
        let total: i32 = sqlx::query_scalar(
            "SELECT (payload->>'active_users_7d')::int FROM crm.timeline_item \
             WHERE kind = 'product.week' AND payload->>'date' = $1",
        )
        .bind(day.to_string())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        assert_eq!(total, 15, "week of {day}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_automatic_link_never_overwrites_a_manual_link_committed_meanwhile() {
    // CC5a review M3: whichever of the two commits first, the manual link is what remains.
    let (fx, _) = world("inbound", None).await;
    let other = second_company(&fx, "Other Co", "other.example").await;
    let feed = crate::signals_rules::feed(&fx);
    let cx = fx.system_cx();
    let member_cx = fx.cx(member(1));
    for n in 1..=40_u32 {
        let fact = with_admins(&account(n), false, &[(KESTREL, 3)]);
        let manual = fx.service.link_account(
            &member_cx,
            &other,
            cmd(json!({"account_ref": format!("quince:ws-{n}")})),
        );
        let (auto, manual) = tokio::join!(feed.apply(&cx, fact), manual);
        auto.unwrap();
        manual.unwrap();
        let (company, source, status) = link_of(&fx, n).await.unwrap();
        assert_eq!(
            (source.as_str(), status.as_str()),
            ("manual", "linked"),
            "account {n}"
        );
        let c2: Uuid = fx
            .scalar("SELECT id FROM crm.company WHERE number = 2")
            .await;
        assert_eq!(company, c2, "account {n}");
    }
}

/// The backend of this test database that waits (bounded polling) for an advisory lock.
async fn advisory_waiter(fx: &Fx) -> Option<i32> {
    for _ in 0..200 {
        let pid: Option<i32> = sqlx::query_scalar(
            "SELECT l.pid FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
             WHERE l.locktype = 'advisory' AND NOT l.granted AND a.datname = current_database() \
             LIMIT 1",
        )
        .fetch_optional(fx.test.admin())
        .await
        .unwrap();
        if pid.is_some() {
            return pid;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    None
}

/// DR5c part 1, D5: every path that links an account and writes the Directory takes the locks in
/// one order, the account's link lock first. The feed's `product_account` fact must therefore
/// wait for the account lock before it writes `crm.product_account` or the Directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_product_account_fact_takes_the_account_lock_before_it_writes() {
    let (fx, _) = world("inbound", None).await;
    let feed = crate::signals_rules::feed(&fx);
    // The manual link's first step, in its own transaction.
    let mut holder = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('crm.link:quince:ws-77', 0))")
        .execute(&mut *holder)
        .await
        .unwrap();
    let fact = with_admins(&account(77), true, &[]);
    let applied = {
        let cx = fx.system_cx();
        tokio::spawn(async move { feed.apply(&cx, fact).await })
    };
    let waiter = advisory_waiter(&fx)
        .await
        .expect("the fact waits for the lock");
    let held: Vec<String> = sqlx::query_scalar(
        "SELECT c.oid::regclass::text FROM pg_locks l JOIN pg_class c ON c.oid = l.relation \
         WHERE l.pid = $1 AND l.locktype = 'relation' \
         AND c.oid IN ('crm.product_account'::regclass, 'directory.account'::regclass)",
    )
    .bind(waiter)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert!(
        held.is_empty(),
        "the fact holds {held:?} while it waits for the account lock"
    );
    holder.commit().await.unwrap();
    assert_eq!(applied.await.unwrap().unwrap(), FeedOutcome::Applied);
}
