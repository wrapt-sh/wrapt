//! Company resolution SQL (plan DT5c D1, ADR-0066 "Resolution and precedence") on a real
//! ClickHouse: the one expression the session job and the web company reads share. Needs
//! `WRAPT_TEST_CLICKHOUSE_*` (the tests skip without it and fail under `CI`). Fictional data.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::fixture;

use uuid::Uuid;
use wrapt_analytics::company::{CompanyInputs, company_sql};
use wrapt_analytics::compile::units::resolved_person;
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use fixture::{BASE_MS, DAY_MS, Env, NS_TOUCAN};

fn id(n: u128) -> Uuid {
    Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_0000 + n)
}

const KESTREL: u128 = 0x101;
const NORTHWIND: u128 = 0x102;
const LARKSPUR_OLD: u128 = 0x103;
const LARKSPUR: u128 = 0x104;
const GMAIL_CO: u128 = 0x105;
const ACCOUNT_A: &str = "acct-kestrel";
const ACCOUNT_B: &str = "acct-northwind";

struct World {
    env: Env,
    /// `projects.isolation` on: the project-keyed lookup.
    keyed: std::cell::Cell<bool>,
}

impl World {
    async fn new(name: &str) -> Option<Self> {
        let env = Env::new(name).await?;
        let d = env.dim();
        for (domain, company) in [
            ("kestrel-robotics.example", KESTREL),
            ("northwind-logistics.example", NORTHWIND),
            ("larkspur-old.example", LARKSPUR_OLD),
            ("gmail.com", GMAIL_CO),
        ] {
            env.handle
                .execute(&format!(
                    "INSERT INTO {d}.company_domains (domain, company_id, company_key, version, is_deleted) \
                     VALUES ('{domain}', '{}', 'C-{company}', 1, 0)",
                    id(company)
                ))
                .await
                .unwrap();
            env.handle
                .execute(&format!(
                    "INSERT INTO {d}.company_domains_by_project (project_id, domain, company_id, company_key, version, is_deleted) \
                     VALUES ('{DEFAULT_PROJECT_ID}', '{domain}', '{}', 'C-{company}', 1, 0)",
                    id(company)
                ))
                .await
                .unwrap();
        }
        for (account, company) in [(ACCOUNT_A, KESTREL), (ACCOUNT_B, NORTHWIND)] {
            env.handle
                .execute(&format!(
                    "INSERT INTO {d}.account_company (property_id, namespace, account_id, company_id, company_key, version, is_deleted) \
                     VALUES (1, '{NS_TOUCAN}', '{account}', '{}', 'C-{company}', 1, 0)",
                    id(company)
                ))
                .await
                .unwrap();
        }
        env.handle
            .execute(&format!(
                "INSERT INTO {d}.company_redirects (from_id, from_key, to_id, to_key, version, is_deleted) \
                 VALUES ('{}', 'C-old', '{}', 'C-new', 1, 0)",
                id(LARKSPUR_OLD),
                id(LARKSPUR)
            ))
            .await
            .unwrap();
        Some(Self {
            env,
            keyed: std::cell::Cell::new(false),
        })
    }

    async fn person(&self, n: u128, domain: &str) {
        let a = self.env.analytics();
        self.env
            .handle
            .execute(&format!(
                "INSERT INTO {a}.persons (namespace, person_id, user_id, properties, email_domain, \
                 email_sha256, email_hmac, first_seen, first_touch_channel, first_touch_source, \
                 first_touch_campaign, version, is_deleted) VALUES ('{NS_TOUCAN}', '{}', 'user-{n}', \
                 '{{}}', '{domain}', repeat('0', 64), repeat('0', 64), \
                 fromUnixTimestamp64Milli({BASE_MS}), '', '', '', 1, 0)",
                id(n)
            ))
            .await
            .unwrap();
    }

    async fn member(&self, n: u128, account: &str, first_day: i64, last_day: i64) {
        let a = self.env.analytics();
        self.env
            .handle
            .execute(&format!(
                "INSERT INTO {a}.account_members (namespace, account_id, person_id, first_seen, last_seen, version, is_deleted) \
                 VALUES ('{NS_TOUCAN}', '{account}', '{}', fromUnixTimestamp64Milli({}), fromUnixTimestamp64Milli({}), 1, 0)",
                id(n),
                BASE_MS + first_day * DAY_MS,
                BASE_MS + last_day * DAY_MS
            ))
            .await
            .unwrap();
    }

    async fn reload(&self) {
        let (a, d) = (self.env.analytics(), self.env.dim());
        for dict in [
            format!("{a}.person_overrides_dict"),
            format!("{a}.person_domain_dict"),
            format!("{a}.person_account_dict"),
            format!("{d}.account_company_dict"),
            format!("{d}.company_domains_dict"),
            format!("{d}.company_domains_by_project_dict"),
            format!("{d}.property_project_dict"),
            format!("{d}.company_redirects_dict"),
        ] {
            self.env
                .handle
                .execute(&format!("SYSTEM RELOAD DICTIONARY {dict}"))
                .await
                .unwrap();
        }
    }

    /// `company_id|source|domain` of one row; NULL company is `NULL`.
    async fn resolve(&self, person: u128, account: &str, consent: &str) -> String {
        self.resolve_with(
            person,
            account,
            consent,
            &["gmail.com".to_owned(), "yahoo.com".to_owned()],
        )
        .await
    }

    async fn resolve_with(
        &self,
        person: u128,
        account: &str,
        consent: &str,
        free: &[String],
    ) -> String {
        self.resolve_in(1, person, account, consent, free).await
    }

    /// As [`Self::resolve_with`] for an event of property `property`.
    async fn resolve_in(
        &self,
        property: u16,
        person: u128,
        account: &str,
        consent: &str,
        free: &[String],
    ) -> String {
        let dbs = self.env.compile_dbs();
        let resolved = resolved_person(&dbs, "person_id");
        let c = company_sql(&CompanyInputs {
            dbs: &dbs,
            namespace: "namespace",
            property_id: "property_id",
            person: &resolved,
            account_id: "account_id",
            consent: "consent_analytics",
            free_mail: free,
            project_keyed: self.keyed.get(),
        });
        let sql = format!(
            "SELECT concat(ifNull(toString({}), 'NULL'), '|', {}, '|', {})
               FROM (SELECT '{NS_TOUCAN}' AS namespace, toUInt16({property}) AS property_id,
                            toUUID('{}') AS person_id, '{account}' AS account_id,
                            CAST('{consent}', 'Enum8(\\'unknown\\'=0,\\'granted\\'=1,\\'denied\\'=2,\\'not_required\\'=3,\\'exempt\\'=4)') AS consent_analytics)",
            c.company_id,
            c.company_source,
            c.company_domain,
            id(person)
        );
        self.env
            .handle
            .client()
            .query_raw(&sql)
            .fetch_all::<String>()
            .await
            .unwrap()
            .remove(0)
    }
}

fn want(company: Option<u128>, source: &str, domain: &str) -> String {
    format!(
        "{}|{source}|{domain}",
        company.map_or_else(|| "NULL".to_owned(), |c| id(c).to_string())
    )
}

#[tokio::test]
async fn a_work_email_resolves_through_the_domain_and_its_suffixes() {
    let Some(w) = World::new("company_identified").await else {
        return;
    };
    w.person(1, "kestrel-robotics.example").await;
    w.person(2, "eu.kestrel-robotics.example").await;
    w.person(3, "a.b.c.d.kestrel-robotics.example").await;
    w.person(4, "Kestrel-Robotics.Example").await;
    w.reload().await;
    let kestrel = want(Some(KESTREL), "identified", "kestrel-robotics.example");
    for n in 1..=4 {
        assert_eq!(w.resolve(n, "", "granted").await, kestrel, "person {n}");
    }
    // `not_required` resolves like `granted`.
    assert_eq!(w.resolve(1, "", "not_required").await, kestrel);
}

#[tokio::test]
async fn free_mail_never_resolves_even_when_the_crm_holds_the_domain() {
    let Some(w) = World::new("company_free_mail").await else {
        return;
    };
    w.person(1, "gmail.com").await;
    w.reload().await;
    assert_eq!(w.resolve(1, "", "granted").await, want(None, "", ""));
    // Without the exclusion the CRM row would match: the list is what stops it.
    assert_eq!(
        w.resolve_with(1, "", "granted", &[]).await,
        want(Some(GMAIL_CO), "identified", "gmail.com")
    );
}

#[tokio::test]
async fn an_account_resolves_a_person_without_a_work_email() {
    let Some(w) = World::new("company_account").await else {
        return;
    };
    w.person(1, "").await;
    w.person(2, "gmail.com").await;
    w.member(1, ACCOUNT_A, 1, 2).await;
    w.member(2, ACCOUNT_B, 1, 2).await;
    w.reload().await;
    assert_eq!(
        w.resolve(1, "", "granted").await,
        want(Some(KESTREL), "account", "")
    );
    assert_eq!(
        w.resolve(2, "", "granted").await,
        want(Some(NORTHWIND), "account", "")
    );
    // The event's own account wins over the person's first account.
    assert_eq!(
        w.resolve(1, ACCOUNT_B, "granted").await,
        want(Some(NORTHWIND), "account", "")
    );
}

#[tokio::test]
async fn the_first_account_wins_after_memberships_go_a_b_a() {
    let Some(w) = World::new("company_first_account").await else {
        return;
    };
    w.person(1, "").await;
    // A first (day 1), then B (day 5), then A again: A's `last_seen` is the latest, B's
    // `first_seen` is later than A's.
    w.member(1, ACCOUNT_A, 1, 9).await;
    w.member(1, ACCOUNT_B, 5, 6).await;
    w.reload().await;
    assert_eq!(
        w.resolve(1, "", "granted").await,
        want(Some(KESTREL), "account", "")
    );
}

#[tokio::test]
async fn identified_beats_account_and_a_merged_company_maps_to_its_survivor() {
    let Some(w) = World::new("company_precedence").await else {
        return;
    };
    // A Northwind email in a Kestrel account: identified wins.
    w.person(1, "northwind-logistics.example").await;
    w.member(1, ACCOUNT_A, 1, 2).await;
    // A domain whose company was merged into another.
    w.person(2, "larkspur-old.example").await;
    w.reload().await;
    assert_eq!(
        w.resolve(1, "", "granted").await,
        want(Some(NORTHWIND), "identified", "northwind-logistics.example")
    );
    assert_eq!(
        w.resolve(2, "", "granted").await,
        want(Some(LARKSPUR), "identified", "larkspur-old.example")
    );
}

#[tokio::test]
async fn exempt_and_denied_consent_resolve_nothing() {
    let Some(w) = World::new("company_consent").await else {
        return;
    };
    w.person(1, "kestrel-robotics.example").await;
    w.member(1, ACCOUNT_A, 1, 2).await;
    w.reload().await;
    for consent in ["exempt", "denied", "unknown"] {
        assert_eq!(
            w.resolve(1, ACCOUNT_A, consent).await,
            want(None, "", ""),
            "{consent}"
        );
    }
}

#[tokio::test]
async fn an_unknown_business_domain_is_identified_without_a_company() {
    let Some(w) = World::new("company_unknown").await else {
        return;
    };
    w.person(1, "newco.example").await;
    w.person(2, "").await;
    w.person(3, "eu.newco.example").await;
    w.reload().await;
    assert_eq!(
        w.resolve(1, "", "granted").await,
        want(None, "identified", "newco.example")
    );
    assert_eq!(
        w.resolve(3, "", "granted").await,
        want(None, "identified", "newco.example")
    );
    // An anonymous person has nothing.
    assert_eq!(w.resolve(2, "", "granted").await, want(None, "", ""));
    // A person nobody knows (no persons row) has nothing either.
    assert_eq!(w.resolve(99, "", "granted").await, want(None, "", ""));
}

#[tokio::test]
async fn the_same_domain_resolves_to_each_projects_own_company() {
    let Some(w) = World::new("company_projects").await else {
        return;
    };
    w.keyed.set(true);
    let d = w.env.dim();
    let halcyon = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_00ff_0001);
    // Property 1 has no mapping row (the first project); property 2 is Halcyon's. The shared
    // domain is a different company in each project.
    let (first, second) = (id(0x201), id(0x202));
    for sql in [
        // The domain-keyed table of before projects: one row per domain, whichever project.
        format!(
            "INSERT INTO {d}.company_domains (domain, company_id, company_key, version, is_deleted) VALUES ('shared-customer.example', '{first}', 'C-first', 1, 0)"
        ),
        format!(
            "INSERT INTO {d}.property_project (property_id, project_id, version, is_deleted) VALUES (2, '{halcyon}', 1, 0)"
        ),
        format!(
            "INSERT INTO {d}.company_domains_by_project (project_id, domain, company_id, company_key, version, is_deleted) VALUES ('{DEFAULT_PROJECT_ID}', 'shared-customer.example', '{first}', 'C-first', 1, 0), ('{halcyon}', 'shared-customer.example', '{second}', 'C-second', 1, 0)"
        ),
    ] {
        w.env.handle.execute(&sql).await.unwrap();
    }
    w.person(1, "shared-customer.example").await;
    w.person(2, "eu.shared-customer.example").await;
    w.reload().await;
    let free = ["gmail.com".to_owned()];
    for person in [1, 2] {
        assert_eq!(
            w.resolve_in(1, person, "", "granted", &free).await,
            format!("{first}|identified|shared-customer.example"),
            "property 1, person {person}"
        );
        assert_eq!(
            w.resolve_in(2, person, "", "granted", &free).await,
            format!("{second}|identified|shared-customer.example"),
            "property 2, person {person}"
        );
    }
    // A domain only the first project holds does not resolve in Halcyon.
    w.person(3, "kestrel-robotics.example").await;
    w.reload().await;
    assert_eq!(
        w.resolve_in(1, 3, "", "granted", &free).await,
        want(Some(KESTREL), "identified", "kestrel-robotics.example")
    );
    assert_eq!(
        w.resolve_in(2, 3, "", "granted", &free).await,
        want(None, "identified", "kestrel-robotics.example"),
        "an unknown business domain in Halcyon"
    );
}

/// A domain only the workspace-wide `company_domains` table holds (the project-keyed export has
/// not run yet after a deploy).
async fn old_table_only(w: &World) {
    let d = w.env.dim();
    w.env
        .handle
        .execute(&format!(
            "INSERT INTO {d}.company_domains (domain, company_id, company_key, version, is_deleted) \
             VALUES ('legacy-only.example', '{}', 'C-legacy', 1, 0)",
            id(0x301)
        ))
        .await
        .unwrap();
    w.person(7, "legacy-only.example").await;
    w.reload().await;
}

#[tokio::test]
async fn with_isolation_off_the_workspace_dictionary_resolves_a_domain_the_project_export_lacks() {
    let Some(w) = World::new("company_isolation_off").await else {
        return;
    };
    old_table_only(&w).await;
    let free = ["gmail.com".to_owned()];
    assert_eq!(
        w.resolve_in(1, 7, "", "granted", &free).await,
        want(Some(0x301), "identified", "legacy-only.example")
    );
    // Whatever property the row belongs to: isolation off has no projects.
    assert_eq!(
        w.resolve_in(2, 7, "", "granted", &free).await,
        want(Some(0x301), "identified", "legacy-only.example")
    );
}

#[tokio::test]
async fn with_isolation_on_the_old_workspace_table_is_not_a_cross_project_fallback() {
    let Some(w) = World::new("company_isolation_on").await else {
        return;
    };
    w.keyed.set(true);
    old_table_only(&w).await;
    let free = ["gmail.com".to_owned()];
    assert_eq!(
        w.resolve_in(1, 7, "", "granted", &free).await,
        want(None, "identified", "legacy-only.example")
    );
}
