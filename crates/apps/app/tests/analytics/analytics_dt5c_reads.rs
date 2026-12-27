//! Web Analytics company reads and attribution, the Analytics side (DT5c tasks 6 to 8, D6): `CompanyActivity::companies` and `journey`,
//! and the C3 kind `attribution`, on a real ClickHouse and Postgres.
//!
//! Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*` (each test skips without
//! them and fails under `CI`). Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use support::analytics_world::{World, event as base_event, ms, uuid, world_in_memory};
use wrapt_analytics_api::{
    AdHocQuery, AdHocResult, AnalyticsError, AttributionDimension, AttributionModel,
    AttributionQuery, CompaniesPage, CompaniesRequest, CompanyActivity, CompanySel, CompanySource,
    DayZone, EventRef, EventSelector, JourneyRequest, JourneyTarget, PathPattern, QueryService,
    TimeRange,
};
use wrapt_core::principal::{DataClass, DataClassSet, Principal, PrincipalKind, Role};
use wrapt_core::{Actor, Ctx};

const NS: &str = "acme.example";

const KESTREL: u128 = 0xc1;
const NORTHWIND: u128 = 0xc2;
const LARKSPUR: u128 = 0xc3;
const PINEWOOD: u128 = 0xc4;
const OAKRIDGE: u128 = 0xc5;

const P_KESTREL_1: u128 = 0x11;
const P_KESTREL_2: u128 = 0x12;
const P_NORTHWIND: u128 = 0x13;
const P_LARKSPUR: u128 = 0x14;
const P_PINEWOOD: u128 = 0x15;
const P_OAKRIDGE: u128 = 0x16;
const P_GMAIL: u128 = 0x17;
const P_UNKNOWN: u128 = 0x18;
const P_ACCOUNT: u128 = 0x19;

struct Fx {
    w: World,
    /// `acme-web`, UTC.
    web: u16,
    /// `acme-tokyo`, `Asia/Tokyo`, same namespace.
    tokyo: u16,
    dim: String,
    next: u128,
}

impl Fx {
    async fn new(name: &str) -> Option<Self> {
        let w = world_in_memory(name).await?;
        let mut ids = Vec::new();
        for (slug, tz) in [("acme-web", "UTC"), ("acme-tokyo", "Asia/Tokyo")] {
            let id: i16 = sqlx::query_scalar(
                "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, created_at, updated_at, project_id)
                 VALUES ($1, 'Fictional site', 'web', $2, $3, now(), now(), '01930000-0000-7000-8000-00000000de01') RETURNING id",
            )
            .bind(slug)
            .bind(NS)
            .bind(tz)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
            ids.push(u16::try_from(id).unwrap());
        }
        let dim = w.handle.databases().get("dim").unwrap().to_owned();
        Some(Self {
            w,
            web: ids[0],
            tokyo: ids[1],
            dim,
            next: 0x1000,
        })
    }

    fn svc(&self) -> std::sync::Arc<dyn CompanyActivity> {
        wrapt_analytics::company_activity(self.w.deps_with(self.w.handle.clone()))
    }

    fn query(&self) -> wrapt_analytics::Service {
        wrapt_analytics::service(self.w.deps_with(self.w.handle.clone()))
    }

    fn cx(&self, pii: bool) -> Ctx {
        let user = wrapt_core::id::UserId::new();
        let classes: DataClassSet = if pii {
            [DataClass::AnalyticsPii].into_iter().collect()
        } else {
            DataClassSet::new()
        };
        Ctx::builder(
            Actor::User { user_id: user },
            Principal::new(user, Role::Member, PrincipalKind::Session).with_data_classes(classes),
            self.w.t.clock.clone(),
        )
        .build()
        .unwrap()
    }

    async fn exec(&self, sql: &str) {
        self.w
            .handle
            .execute(&sql.replace("{a}", &self.w.db).replace("{d}", &self.dim))
            .await
            .unwrap();
    }

    async fn person(&self, n: u128, domain: &str) {
        self.exec(&format!(
            "INSERT INTO {{a}}.persons (namespace, person_id, user_id, properties, email_domain, \
             email_sha256, email_hmac, first_seen, version, is_deleted) VALUES ('{NS}', '{}', \
             'user-{n}', '{{}}', '{domain}', repeat('0', 64), repeat('0', 64), \
             fromUnixTimestamp64Milli({}), 1, 0)",
            uuid(n),
            ms("2026-10-01T00:00:00Z")
        ))
        .await;
    }

    async fn company(&self, id: u128, key: &str, domain: &str) {
        self.exec(&format!(
            "INSERT INTO {{d}}.company_domains (domain, company_id, company_key, version, is_deleted) \
             VALUES ('{domain}', '{}', '{key}', 1, 0)",
            uuid(id)
        ))
        .await;
        self.exec(&format!(
            "INSERT INTO {{d}}.crm_companies (company_id, company_key, name, status, relationship, version, is_deleted) \
             VALUES ('{}', '{key}', 'Fictional', 'active', 'prospect', 1, 0)",
            uuid(id)
        ))
        .await;
    }

    async fn reload(&self) {
        for dict in [
            "{a}.person_overrides_dict",
            "{a}.person_domain_dict",
            "{a}.person_account_dict",
            "{d}.account_company_dict",
            "{d}.company_domains_dict",
            "{d}.company_redirects_dict",
        ] {
            self.exec(&format!("SYSTEM RELOAD DICTIONARY {dict}")).await;
        }
    }

    /// One event of `person` (the stored person id) at `when`.
    fn ev(
        &mut self,
        property: u16,
        person: u128,
        when: &str,
        event: &str,
        path: &str,
        session: &str,
    ) -> wrapt_analytics_ingest::rows::EventRow {
        self.next += 1;
        let mut e = base_event(self.next, property, person, when, 1);
        e.event = event.into();
        e.path = path.into();
        e.session_id = session.into();
        e
    }

    async fn insert(&self, rows: &[wrapt_analytics_ingest::rows::EventRow]) {
        self.w.ch_events(rows).await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn session(
        &self,
        key: &str,
        property: u16,
        person: u128,
        start: &str,
        end: &str,
        channel: &str,
        source: &str,
        medium: &str,
        consent: &str,
    ) {
        self.exec(&format!(
            "INSERT INTO {{a}}.sessions (property_id, namespace, session_key, key_date, person_id, \
             anonymous_id, id_mode, start, `end`, pageviews, entry_path, utm_source, utm_medium, \
             utm_campaign, channel, goals, consent_analytics, version, is_deleted) \
             SELECT {property}, '{NS}', '{key}', toDate(fromUnixTimestamp64Milli({s}, 'UTC')), '{}', \
             'anon', 'cookie', fromUnixTimestamp64Milli({s}, 'UTC'), fromUnixTimestamp64Milli({e}, 'UTC'), \
             2, '/landing', '{source}', '{medium}', 'spring', '{channel}', ['signup'], '{consent}', 1, 0",
            uuid(person),
            s = ms(start),
            e = ms(end),
        ))
        .await;
    }

    fn request(&self) -> CompaniesRequest {
        CompaniesRequest {
            properties: Vec::new(),
            range: TimeRange::Between {
                from: "2026-10-20T00:00:00Z".parse().unwrap(),
                to: "2026-10-23T00:00:00Z".parse().unwrap(),
            },
            by_day: false,
            tz: DayZone::Property,
            companies: None,
            paths: None,
            identified_by: None,
            min_people: None,
            min_pageviews: None,
            include_people: false,
            top_pages: None,
            page: CompaniesPage::default(),
        }
    }

    /// The CRM companies, their persons, and the events of the company tests.
    async fn world(&mut self) {
        self.company(KESTREL, "C-1", "kestrel-robotics.example")
            .await;
        self.company(NORTHWIND, "C-2", "northwind-logistics.example")
            .await;
        self.company(LARKSPUR, "C-3", "larkspur-bank.example").await;
        self.company(PINEWOOD, "C-4", "pinewood.example").await;
        self.company(OAKRIDGE, "C-5", "oakridge.example").await;
        // Gmail is in the CRM too: the free-mail list is what keeps it out.
        self.company(0xc9, "C-9", "gmail.com").await;
        self.exec(&format!(
            "INSERT INTO {{d}}.account_company (property_id, namespace, account_id, company_id, company_key, version, is_deleted) \
             VALUES ({}, '{NS}', 'acct-kestrel', '{}', 'C-1', 1, 0)",
            self.web,
            uuid(KESTREL)
        ))
        .await;
        for (p, d) in [
            (P_KESTREL_1, "kestrel-robotics.example"),
            (P_KESTREL_2, "kestrel-robotics.example"),
            (P_NORTHWIND, "northwind-logistics.example"),
            (P_LARKSPUR, "larkspur-bank.example"),
            (P_PINEWOOD, "pinewood.example"),
            (P_OAKRIDGE, "oakridge.example"),
            (P_GMAIL, "gmail.com"),
            (P_UNKNOWN, "unknown-biz.example"),
            (P_ACCOUNT, ""),
        ] {
            self.person(p, d).await;
        }
        self.reload().await;

        let w = self.web;
        let mut rows = vec![
            // Kestrel 1: three pricing views in two sessions, one docs view.
            self.ev(
                w,
                P_KESTREL_1,
                "2026-10-20T10:00:00Z",
                "$pageview",
                "/pricing",
                "s11a",
            ),
            self.ev(
                w,
                P_KESTREL_1,
                "2026-10-20T10:05:00Z",
                "$pageview",
                "/pricing",
                "s11a",
            ),
            self.ev(
                w,
                P_KESTREL_1,
                "2026-10-20T10:10:00Z",
                "$pageview",
                "/docs/intro",
                "s11a",
            ),
            self.ev(
                w,
                P_KESTREL_1,
                "2026-10-21T09:00:00Z",
                "$pageview",
                "/pricing",
                "s11b",
            ),
            // Kestrel 2: docs.
            self.ev(
                w,
                P_KESTREL_2,
                "2026-10-20T11:00:00Z",
                "$pageview",
                "/docs/setup",
                "s12",
            ),
            self.ev(
                w,
                P_KESTREL_2,
                "2026-10-20T11:05:00Z",
                "$pageview",
                "/docs/api",
                "s12",
            ),
            // The others.
            self.ev(
                w,
                P_NORTHWIND,
                "2026-10-20T12:00:00Z",
                "$pageview",
                "/pricing",
                "s13",
            ),
            self.ev(
                w,
                P_LARKSPUR,
                "2026-10-20T12:00:00Z",
                "$pageview",
                "/pricing",
                "s14",
            ),
            self.ev(
                w,
                P_PINEWOOD,
                "2026-10-20T12:00:00Z",
                "$pageview",
                "/pricing",
                "s15",
            ),
            self.ev(
                w,
                P_OAKRIDGE,
                "2026-10-20T12:00:00Z",
                "$pageview",
                "/pricing",
                "s16",
            ),
            // Free mail never resolves, though the CRM holds gmail.com.
            self.ev(
                w,
                P_GMAIL,
                "2026-10-20T12:00:00Z",
                "$pageview",
                "/pricing",
                "s17",
            ),
            self.ev(
                w,
                P_GMAIL,
                "2026-10-20T12:01:00Z",
                "$pageview",
                "/pricing",
                "s17",
            ),
            // An unknown business domain.
            self.ev(
                w,
                P_UNKNOWN,
                "2026-10-20T13:00:00Z",
                "$pageview",
                "/pricing",
                "s18",
            ),
            self.ev(
                w,
                P_UNKNOWN,
                "2026-10-20T13:01:00Z",
                "$pageview",
                "/blog",
                "s18",
            ),
        ];
        // A visitor without a work email, found by the event's account.
        let mut by_account = self.ev(
            w,
            P_ACCOUNT,
            "2026-10-21T14:00:00Z",
            "$pageview",
            "/pricing",
            "s19",
        );
        by_account.account_id = "acct-kestrel".into();
        rows.push(by_account);
        // Left out: Northwind's bot, internal, staging, denied and out-of-range events.
        let mut bot = self.ev(
            w,
            P_NORTHWIND,
            "2026-10-20T12:10:00Z",
            "$pageview",
            "/bot",
            "x1",
        );
        bot.is_bot = 1;
        let mut internal = self.ev(
            w,
            P_NORTHWIND,
            "2026-10-20T12:11:00Z",
            "$pageview",
            "/internal",
            "x2",
        );
        internal.is_internal = 1;
        let mut staging = self.ev(
            w,
            P_NORTHWIND,
            "2026-10-20T12:12:00Z",
            "$pageview",
            "/staging",
            "x3",
        );
        staging.environment = "staging".into();
        let mut denied = self.ev(
            w,
            P_NORTHWIND,
            "2026-10-20T12:13:00Z",
            "$pageview",
            "/denied",
            "x4",
        );
        denied.consent_analytics = wrapt_analytics_ingest::rows::enums::CONSENT_DENIED;
        let mut exempt = self.ev(
            w,
            P_NORTHWIND,
            "2026-10-20T12:14:00Z",
            "$pageview",
            "/exempt",
            "x5",
        );
        exempt.consent_analytics = wrapt_analytics_ingest::rows::enums::CONSENT_EXEMPT;
        let early = self.ev(
            w,
            P_NORTHWIND,
            "2026-10-19T12:00:00Z",
            "$pageview",
            "/early",
            "x6",
        );
        rows.extend([bot, internal, staging, denied, exempt, early]);
        self.insert(&rows).await;
        // The same event twice: counted once.
        let again = rows[0].clone();
        self.insert(&[again]).await;
    }
}

fn row(
    rows: &[wrapt_analytics_api::CompanyActivityRow],
    company: u128,
) -> &wrapt_analytics_api::CompanyActivityRow {
    rows.iter()
        .find(|r| r.company_id == Some(uuid(company)))
        .unwrap_or_else(|| panic!("no row for company {company:#x}"))
}

// -- task 6: companies -----------------------------------------------------------------------

#[tokio::test]
async fn companies_count_people_pageviews_sessions_and_top_pages_of_resolved_rows_only() {
    let Some(mut fx) = Fx::new("dt5c_reads_counts").await else {
        return;
    };
    fx.world().await;
    let out = fx
        .svc()
        .companies(&fx.cx(false), fx.request())
        .await
        .unwrap();
    assert_eq!(out.next, None);
    // Five CRM companies and the unknown business domain; free mail is not there.
    assert_eq!(out.rows.len(), 6, "{:#?}", out.rows);

    let kestrel = row(&out.rows, KESTREL);
    assert_eq!(kestrel.company_key.as_deref(), Some("C-1"));
    assert_eq!(kestrel.company_domain, "kestrel-robotics.example");
    assert_eq!(kestrel.people, 3, "two identified and one by account");
    assert_eq!(kestrel.pageviews, 7);
    assert_eq!(kestrel.sessions, 4);
    assert_eq!(
        kestrel.sources,
        [CompanySource::Identified, CompanySource::Account]
    );
    let pages: Vec<(&str, u64)> = kestrel
        .top_pages
        .iter()
        .map(|p| (p.path.as_str(), p.views))
        .collect();
    assert_eq!(
        pages,
        [
            ("/pricing", 4),
            ("/docs/api", 1),
            ("/docs/intro", 1),
            ("/docs/setup", 1)
        ]
    );
    assert_eq!(kestrel.first_seen, "2026-10-20T10:00:00Z".parse().unwrap());
    assert_eq!(kestrel.last_seen, "2026-10-21T14:00:00Z".parse().unwrap());
    assert!(kestrel.people_ids.is_empty());
    assert_eq!(kestrel.day, None);

    // Northwind keeps its one counted pageview: bots, internal traffic, staging, denied and
    // out-of-range events are out; exempt consent resolves no company.
    let northwind = row(&out.rows, NORTHWIND);
    assert_eq!((northwind.people, northwind.pageviews), (1, 1));
    assert_eq!(northwind.top_pages.len(), 1);

    // The unknown business domain: no company, no key.
    let unknown = out
        .rows
        .iter()
        .find(|r| r.company_id.is_none())
        .expect("the unknown domain row");
    assert_eq!(unknown.company_domain, "unknown-biz.example");
    assert_eq!(unknown.company_key, None);
    assert_eq!(unknown.sources, [CompanySource::Identified]);
    assert_eq!(unknown.pageviews, 2);

    // top_pages caps the list.
    let mut r = fx.request();
    r.top_pages = Some(1);
    let out = fx.svc().companies(&fx.cx(false), r).await.unwrap();
    assert_eq!(row(&out.rows, KESTREL).top_pages.len(), 1);
    fx.w.cleanup().await;
}

#[tokio::test]
async fn companies_by_day_cut_the_days_in_utc_or_in_the_property_zone() {
    let Some(mut fx) = Fx::new("dt5c_reads_days").await else {
        return;
    };
    fx.world().await;
    // Northwind on the Tokyo property: 20:00 UTC on the 20th is 05:00 on the 21st in Tokyo.
    let tokyo = fx.tokyo;
    let late = fx.ev(
        tokyo,
        P_NORTHWIND,
        "2026-10-20T20:00:00Z",
        "$pageview",
        "/pricing",
        "s-tokyo",
    );
    fx.insert(&[late]).await;

    let days = |rows: &[wrapt_analytics_api::CompanyActivityRow]| -> Vec<(String, u64)> {
        rows.iter()
            .filter(|r| r.company_id == Some(uuid(NORTHWIND)))
            .map(|r| (r.day.clone().unwrap(), r.pageviews))
            .collect()
    };
    let mut r = fx.request();
    r.by_day = true;
    r.tz = DayZone::Utc;
    let utc = fx.svc().companies(&fx.cx(false), r.clone()).await.unwrap();
    assert_eq!(days(&utc.rows), [("2026-10-20".to_owned(), 2)]);

    r.tz = DayZone::Property;
    let property = fx.svc().companies(&fx.cx(false), r).await.unwrap();
    assert_eq!(
        days(&property.rows),
        [("2026-10-20".to_owned(), 1), ("2026-10-21".to_owned(), 1)]
    );
    fx.w.cleanup().await;
}

#[tokio::test]
async fn companies_filter_by_property_path_source_company_and_minimums() {
    let Some(mut fx) = Fx::new("dt5c_reads_filters").await else {
        return;
    };
    fx.world().await;
    let svc = fx.svc();
    let cx = fx.cx(false);

    // A property that has no events.
    let mut r = fx.request();
    r.properties = vec!["acme-tokyo".into()];
    assert!(svc.companies(&cx, r).await.unwrap().rows.is_empty());
    let mut r = fx.request();
    r.properties = vec!["nope".into()];
    let AnalyticsError::Invalid(e) = svc.companies(&cx, r).await.unwrap_err() else {
        panic!("invalid")
    };
    assert_eq!(e[0].pointer, "/properties/0");

    // Exact and prefix paths.
    let mut r = fx.request();
    r.paths = Some(vec![PathPattern("/docs/*".into())]);
    let docs = svc.companies(&cx, r).await.unwrap();
    assert_eq!(docs.rows.len(), 1);
    assert_eq!(docs.rows[0].company_id, Some(uuid(KESTREL)));
    assert_eq!((docs.rows[0].people, docs.rows[0].pageviews), (2, 3));
    let mut r = fx.request();
    r.paths = Some(vec![
        PathPattern("/blog".into()),
        PathPattern("/docs/api".into()),
    ]);
    let two = svc.companies(&cx, r).await.unwrap();
    assert_eq!(two.rows.len(), 2);

    // identified_by.
    let mut r = fx.request();
    r.identified_by = Some(CompanySource::Account);
    let acc = svc.companies(&cx, r).await.unwrap();
    assert_eq!(acc.rows.len(), 1);
    assert_eq!((acc.rows[0].people, acc.rows[0].pageviews), (1, 1));
    assert_eq!(acc.rows[0].sources, [CompanySource::Account]);

    // Companies by id and by domain (both name Kestrel, one names Northwind).
    let mut r = fx.request();
    r.companies = Some(vec![
        CompanySel::Id { id: uuid(KESTREL) },
        CompanySel::Domain {
            domain: " Northwind-Logistics.example ".into(),
        },
    ]);
    let sel = svc.companies(&cx, r).await.unwrap();
    assert_eq!(sel.rows.len(), 2);
    let mut r = fx.request();
    r.companies = Some(vec![CompanySel::Domain {
        domain: "unknown-biz.example".into(),
    }]);
    let unknown = svc.companies(&cx, r).await.unwrap();
    assert_eq!(unknown.rows.len(), 1);
    assert_eq!(unknown.rows[0].company_id, None);

    // Minimums.
    let mut r = fx.request();
    r.min_people = Some(2);
    let busy = svc.companies(&cx, r).await.unwrap();
    assert_eq!(busy.rows.len(), 1);
    assert_eq!(busy.rows[0].company_id, Some(uuid(KESTREL)));
    let mut r = fx.request();
    r.min_pageviews = Some(2);
    let views = svc.companies(&cx, r).await.unwrap();
    assert_eq!(views.rows.len(), 2, "Kestrel and the unknown domain");
    fx.w.cleanup().await;
}

#[tokio::test]
async fn keyset_pages_of_two_return_every_row_once_in_order() {
    let Some(mut fx) = Fx::new("dt5c_reads_paging").await else {
        return;
    };
    fx.world().await;
    let svc = fx.svc();
    let cx = fx.cx(false);
    let mut r = fx.request();
    r.by_day = true;
    r.tz = DayZone::Utc;
    r.page.limit = 500;
    let all = svc.companies(&cx, r.clone()).await.unwrap();
    assert_eq!(all.next, None);

    r.page.limit = 2;
    let mut seen = Vec::new();
    let mut pages = 0;
    loop {
        let page = svc.companies(&cx, r.clone()).await.unwrap();
        pages += 1;
        assert!(page.rows.len() <= 2);
        seen.extend(page.rows);
        match page.next {
            Some(cursor) => r.page.after = Some(cursor),
            None => break,
        }
        assert!(pages < 20, "the cursor must advance");
    }
    assert_eq!(seen, all.rows, "every row once, in the same order");
    assert!(pages >= 4);
    fx.w.cleanup().await;
}

#[tokio::test]
async fn include_people_needs_the_pii_class_and_lists_at_most_fifty_ids() {
    let Some(mut fx) = Fx::new("dt5c_reads_people").await else {
        return;
    };
    fx.world().await;
    let mut r = fx.request();
    r.include_people = true;
    assert_eq!(
        fx.svc()
            .companies(&fx.cx(false), r.clone())
            .await
            .unwrap_err(),
        AnalyticsError::Forbidden
    );
    let out = fx.svc().companies(&fx.cx(true), r).await.unwrap();
    let mut ids = row(&out.rows, KESTREL).people_ids.clone();
    ids.sort();
    let mut want = vec![uuid(P_KESTREL_1), uuid(P_KESTREL_2), uuid(P_ACCOUNT)];
    want.sort();
    assert_eq!(ids, want);

    // Sixty people at one company: the list stops at fifty, the count does not.
    let mut rows = Vec::new();
    for n in 0..60_u128 {
        let p = 0x500 + n;
        fx.person(p, "pinewood.example").await;
        rows.push(fx.ev(
            fx.web,
            p,
            "2026-10-22T08:00:00Z",
            "$pageview",
            "/pricing",
            &format!("sx{n}"),
        ));
    }
    fx.insert(&rows).await;
    fx.reload().await;
    let mut r = fx.request();
    r.include_people = true;
    r.companies = Some(vec![CompanySel::Id { id: uuid(PINEWOOD) }]);
    let out = fx.svc().companies(&fx.cx(true), r).await.unwrap();
    assert_eq!(out.rows[0].people, 61);
    assert_eq!(out.rows[0].people_ids.len(), 50);
    fx.w.cleanup().await;
}

#[tokio::test]
async fn a_late_identification_shows_earlier_anonymous_pageviews_without_a_session_rebuild() {
    let Some(mut fx) = Fx::new("dt5c_reads_late").await else {
        return;
    };
    fx.company(OAKRIDGE, "C-5", "oakridge.example").await;
    fx.reload().await;
    let anon = 0x40_u128;
    let rows = vec![
        fx.ev(
            fx.web,
            anon,
            "2026-10-20T08:00:00Z",
            "$pageview",
            "/pricing",
            "sa",
        ),
        fx.ev(
            fx.web,
            anon,
            "2026-10-20T08:02:00Z",
            "$pageview",
            "/docs",
            "sa",
        ),
    ];
    fx.insert(&rows).await;
    let svc = fx.svc();
    let cx = fx.cx(false);
    assert!(
        svc.companies(&cx, fx.request())
            .await
            .unwrap()
            .rows
            .is_empty()
    );

    // The visitor identifies: the person has a work email and the anonymous id maps to it.
    fx.person(0x41, "oakridge.example").await;
    fx.exec(&format!(
        "INSERT INTO {{a}}.person_overrides (old_person_id, person_id, version, is_deleted) \
         VALUES ('{}', '{}', 1, 0)",
        uuid(anon),
        uuid(0x41)
    ))
    .await;
    fx.reload().await;
    let out = svc.companies(&cx, fx.request()).await.unwrap();
    assert_eq!(out.rows.len(), 1);
    assert_eq!(out.rows[0].company_id, Some(uuid(OAKRIDGE)));
    assert_eq!((out.rows[0].people, out.rows[0].pageviews), (1, 2));
    fx.w.cleanup().await;
}

#[tokio::test]
async fn companies_span_the_namespaces_of_the_chosen_properties() {
    let Some(mut fx) = Fx::new("dt5c_reads_namespaces").await else {
        return;
    };
    fx.company(KESTREL, "C-1", "kestrel-robotics.example").await;
    let other: i16 = sqlx::query_scalar(
        "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, created_at, updated_at, project_id)
         VALUES ('other-site', 'Fictional other site', 'web', 'other.example', 'UTC', now(), now(), '01930000-0000-7000-8000-00000000de01') RETURNING id",
    )
    .fetch_one(fx.w.t.test.admin())
    .await
    .unwrap();
    fx.person(P_KESTREL_1, "kestrel-robotics.example").await;
    fx.exec(&format!(
        "INSERT INTO {{a}}.persons (namespace, person_id, user_id, properties, email_domain, \
         email_sha256, email_hmac, first_seen, version, is_deleted) VALUES ('other.example', '{}', \
         'user-other', '{{}}', 'kestrel-robotics.example', repeat('0', 64), repeat('0', 64), \
         fromUnixTimestamp64Milli({}), 1, 0)",
        uuid(0x77),
        ms("2026-10-01T00:00:00Z")
    ))
    .await;
    fx.reload().await;
    let web = fx.web;
    let mut here = fx.ev(
        web,
        P_KESTREL_1,
        "2026-10-20T10:00:00Z",
        "$pageview",
        "/pricing",
        "n1",
    );
    let mut there = fx.ev(
        u16::try_from(other).unwrap(),
        0x77,
        "2026-10-20T11:00:00Z",
        "$pageview",
        "/pricing",
        "n2",
    );
    there.namespace = "other.example".into();
    here.session_id = "n1".into();
    fx.insert(&[here, there]).await;

    let all = fx
        .svc()
        .companies(&fx.cx(false), fx.request())
        .await
        .unwrap();
    assert_eq!(all.rows.len(), 1);
    assert_eq!((all.rows[0].people, all.rows[0].pageviews), (2, 2));
    let mut r = fx.request();
    r.properties = vec!["other-site".into()];
    let one = fx.svc().companies(&fx.cx(false), r).await.unwrap();
    assert_eq!((one.rows[0].people, one.rows[0].pageviews), (1, 1));
    fx.w.cleanup().await;
}

#[tokio::test]
async fn bad_requests_are_refused_and_a_missing_store_answers_empty() {
    let Some(fx) = Fx::new("dt5c_reads_invalid").await else {
        return;
    };
    let svc = fx.svc();
    let cx = fx.cx(false);
    let mut r = fx.request();
    r.page.limit = 501;
    assert!(matches!(
        svc.companies(&cx, r).await.unwrap_err(),
        AnalyticsError::Invalid(_)
    ));
    let mut r = fx.request();
    r.range = TimeRange::Between {
        from: "2024-01-01T00:00:00Z".parse().unwrap(),
        to: "2026-10-23T00:00:00Z".parse().unwrap(),
    };
    let AnalyticsError::Invalid(e) = svc.companies(&cx, r).await.unwrap_err() else {
        panic!("invalid")
    };
    assert_eq!(e[0].code, "range_too_long");
    let mut r = fx.request();
    r.page.after = Some("garbage".into());
    assert!(svc.companies(&cx, r).await.is_err());

    // Without a ClickHouse store: empty results.
    let mut deps = fx.w.deps_with(fx.w.handle.clone());
    deps.clickhouse = None;
    let bare = wrapt_analytics::company_activity(deps);
    let out = bare.companies(&cx, fx.request()).await.unwrap();
    assert!(out.rows.is_empty() && out.next.is_none());
    let journey = bare
        .journey(
            &fx.cx(true),
            JourneyRequest {
                namespace: NS.into(),
                target: JourneyTarget::Person(uuid(1)),
                range: None,
                limit: None,
                events_per_session: None,
            },
        )
        .await
        .unwrap();
    assert!(journey.is_empty());
    fx.w.cleanup().await;
}

// -- task 7: journey -------------------------------------------------------------------------

const JOURNEY_PERSON: u128 = 0x21;
const JOURNEY_ANON: u128 = 0x22;
const JOURNEY_OTHER: u128 = 0x23;

#[tokio::test]
async fn a_persons_journey_merges_the_anonymous_history_newest_first_with_capped_pages() {
    let Some(mut fx) = Fx::new("dt5c_reads_journey").await else {
        return;
    };
    fx.company(KESTREL, "C-1", "kestrel-robotics.example").await;
    fx.company(NORTHWIND, "C-2", "northwind-logistics.example")
        .await;
    fx.person(JOURNEY_PERSON, "kestrel-robotics.example").await;
    fx.person(JOURNEY_OTHER, "northwind-logistics.example")
        .await;
    fx.exec(&format!(
        "INSERT INTO {{a}}.person_overrides (old_person_id, person_id, version, is_deleted) \
         VALUES ('{}', '{}', 1, 0)",
        uuid(JOURNEY_ANON),
        uuid(JOURNEY_PERSON)
    ))
    .await;
    fx.reload().await;

    // Anonymous visit (paid), then the identified visit; another company's visit.
    fx.session(
        "sa",
        fx.web,
        JOURNEY_ANON,
        "2026-10-10T09:00:00Z",
        "2026-10-10T09:20:00Z",
        "Paid Search",
        "google",
        "cpc",
        "granted",
    )
    .await;
    fx.session(
        "sp",
        fx.web,
        JOURNEY_PERSON,
        "2026-10-12T09:00:00Z",
        "2026-10-12T09:30:00Z",
        "Direct",
        "",
        "",
        "granted",
    )
    .await;
    fx.session(
        "sq",
        fx.web,
        JOURNEY_OTHER,
        "2026-10-11T09:00:00Z",
        "2026-10-11T09:30:00Z",
        "Referral",
        "partner",
        "link",
        "granted",
    )
    .await;
    // An exempt session is aggregate only: never in a person's journey.
    fx.session(
        "sx",
        fx.web,
        JOURNEY_PERSON,
        "2026-10-13T09:00:00Z",
        "2026-10-13T09:30:00Z",
        "Direct",
        "",
        "",
        "exempt",
    )
    .await;
    let w = fx.web;
    let rows = vec![
        fx.ev(
            w,
            JOURNEY_ANON,
            "2026-10-10T09:00:00Z",
            "$pageview",
            "/pricing",
            "sa",
        ),
        fx.ev(
            w,
            JOURNEY_ANON,
            "2026-10-10T09:05:00Z",
            "$pageview",
            "/docs",
            "sa",
        ),
        fx.ev(
            w,
            JOURNEY_ANON,
            "2026-10-10T09:10:00Z",
            "click",
            "/docs",
            "sa",
        ),
        fx.ev(
            w,
            JOURNEY_ANON,
            "2026-10-10T09:15:00Z",
            "signup",
            "/docs",
            "sa",
        ),
        fx.ev(
            w,
            JOURNEY_PERSON,
            "2026-10-12T09:00:00Z",
            "$pageview",
            "/app",
            "sp",
        ),
        fx.ev(
            w,
            JOURNEY_OTHER,
            "2026-10-11T09:00:00Z",
            "$pageview",
            "/other",
            "sq",
        ),
    ];
    fx.insert(&rows).await;

    let svc = fx.svc();
    let request = |target, per_session| JourneyRequest {
        namespace: NS.into(),
        target,
        range: Some(TimeRange::Between {
            from: "2026-10-01T00:00:00Z".parse().unwrap(),
            to: "2026-10-20T00:00:00Z".parse().unwrap(),
        }),
        limit: None,
        events_per_session: per_session,
    };

    // The gate: always needs the PII class.
    assert_eq!(
        svc.journey(
            &fx.cx(false),
            request(JourneyTarget::Person(uuid(JOURNEY_PERSON)), None)
        )
        .await
        .unwrap_err(),
        AnalyticsError::Forbidden
    );

    let cx = fx.cx(true);
    let out = svc
        .journey(
            &cx,
            request(JourneyTarget::Person(uuid(JOURNEY_PERSON)), None),
        )
        .await
        .unwrap();
    let keys: Vec<&str> = out.iter().map(|s| s.session_key.as_str()).collect();
    assert_eq!(
        keys,
        ["sp", "sa"],
        "newest first, the anonymous visit merged"
    );
    let sa = &out[1];
    assert_eq!(sa.property, "acme-web");
    assert_eq!(sa.person_id, uuid(JOURNEY_PERSON));
    assert_eq!(
        (sa.channel.as_str(), sa.utm_source.as_str()),
        ("Paid Search", "google")
    );
    assert_eq!(sa.goals, ["signup"]);
    assert_eq!(
        sa.pages.iter().map(|p| p.path.as_str()).collect::<Vec<_>>(),
        ["/pricing", "/docs"]
    );
    assert_eq!(
        sa.events
            .iter()
            .map(|e| e.event.as_str())
            .collect::<Vec<_>>(),
        ["click", "signup"]
    );
    assert_eq!(sa.started_at, "2026-10-10T09:00:00Z".parse().unwrap());

    // Pages and events are capped per session; the session limit applies.
    let capped = svc
        .journey(
            &cx,
            request(JourneyTarget::Person(uuid(JOURNEY_PERSON)), Some(1)),
        )
        .await
        .unwrap();
    assert_eq!(capped[1].pages.len(), 1);
    assert_eq!(capped[1].events.len(), 1);
    let mut one = request(JourneyTarget::Person(uuid(JOURNEY_PERSON)), None);
    one.limit = Some(1);
    assert_eq!(svc.journey(&cx, one).await.unwrap().len(), 1);
    let mut bad = request(JourneyTarget::Person(uuid(JOURNEY_PERSON)), Some(51));
    bad.limit = Some(101);
    assert!(matches!(
        svc.journey(&cx, bad).await.unwrap_err(),
        AnalyticsError::Invalid(_)
    ));

    // A company: only the sessions of the persons who resolve to it.
    let kestrel = svc
        .journey(&cx, request(JourneyTarget::Company(uuid(KESTREL)), None))
        .await
        .unwrap();
    assert_eq!(
        kestrel
            .iter()
            .map(|s| s.session_key.as_str())
            .collect::<Vec<_>>(),
        ["sp", "sa"]
    );
    let northwind = svc
        .journey(&cx, request(JourneyTarget::Company(uuid(NORTHWIND)), None))
        .await
        .unwrap();
    assert_eq!(northwind.len(), 1);
    assert_eq!(northwind[0].session_key, "sq");
    fx.w.cleanup().await;
}

// -- task 8: attribution ---------------------------------------------------------------------

impl Fx {
    async fn convert(&mut self, person: u128, when: &str) {
        let w = self.web;
        let e = self.ev(w, person, when, "signup_completed", "/thanks", "conv");
        self.insert(&[e]).await;
    }

    async fn attribution(
        &self,
        model: AttributionModel,
        dimension: AttributionDimension,
        lookback_days: Option<u32>,
    ) -> (Vec<(String, u64)>, u64, Vec<f64>) {
        let query = AdHocQuery::Attribution(AttributionQuery {
            properties: Vec::new(),
            conversion: Some(EventRef {
                event: EventSelector::Name("signup_completed".into()),
                filters: Vec::new(),
            }),
            metric: None,
            filters: Vec::new(),
            campaign: None,
            model,
            dimension,
            range: TimeRange::Between {
                from: "2026-10-02T00:00:00Z".parse().unwrap(),
                to: "2026-10-10T00:00:00Z".parse().unwrap(),
            },
            lookback_days,
            explain: false,
            namespace: Some(NS.into()),
        });
        let AdHocResult::Attribution { rows, total, .. } =
            QueryService::query(&self.query(), &self.cx(false), query)
                .await
                .unwrap()
        else {
            panic!("attribution")
        };
        let shares = rows.iter().map(|r| r.share).collect();
        (
            rows.into_iter().map(|r| (r.value, r.conversions)).collect(),
            total,
            shares,
        )
    }
}

fn pairs(list: &[(&str, u64)]) -> Vec<(String, u64)> {
    list.iter().map(|(v, n)| ((*v).to_owned(), *n)).collect()
}

#[tokio::test]
async fn overlapping_sessions_of_one_person_keep_their_own_events() {
    let Some(mut fx) = Fx::new("dt5c_reads_overlap").await else {
        return;
    };
    fx.company(KESTREL, "C-1", "kestrel-robotics.example").await;
    fx.person(JOURNEY_PERSON, "kestrel-robotics.example").await;
    fx.reload().await;
    // Two devices signed in as the same person: the sessions overlap in time.
    for (key, from, to) in [
        ("d1", "2026-10-12T09:00:00Z", "2026-10-12T09:30:00Z"),
        ("d2", "2026-10-12T09:10:00Z", "2026-10-12T09:40:00Z"),
    ] {
        fx.session(
            key,
            fx.web,
            JOURNEY_PERSON,
            from,
            to,
            "Direct",
            "",
            "",
            "granted",
        )
        .await;
    }
    let w = fx.web;
    let rows = vec![
        fx.ev(
            w,
            JOURNEY_PERSON,
            "2026-10-12T09:00:00Z",
            "$pageview",
            "/laptop",
            "d1",
        ),
        fx.ev(
            w,
            JOURNEY_PERSON,
            "2026-10-12T09:15:00Z",
            "$pageview",
            "/laptop/pricing",
            "d1",
        ),
        fx.ev(
            w,
            JOURNEY_PERSON,
            "2026-10-12T09:20:00Z",
            "demo_requested",
            "/laptop/pricing",
            "d1",
        ),
        fx.ev(
            w,
            JOURNEY_PERSON,
            "2026-10-12T09:10:00Z",
            "$pageview",
            "/phone",
            "d2",
        ),
        fx.ev(
            w,
            JOURNEY_PERSON,
            "2026-10-12T09:25:00Z",
            "$pageview",
            "/phone/docs",
            "d2",
        ),
        fx.ev(
            w,
            JOURNEY_PERSON,
            "2026-10-12T09:30:00Z",
            "chat_opened",
            "/phone/docs",
            "d2",
        ),
    ];
    fx.insert(&rows).await;
    let out = fx
        .svc()
        .journey(
            &fx.cx(true),
            JourneyRequest {
                namespace: NS.into(),
                target: JourneyTarget::Person(uuid(JOURNEY_PERSON)),
                range: Some(TimeRange::Between {
                    from: "2026-10-01T00:00:00Z".parse().unwrap(),
                    to: "2026-10-20T00:00:00Z".parse().unwrap(),
                }),
                limit: None,
                events_per_session: None,
            },
        )
        .await
        .unwrap();
    let find = |key: &str| out.iter().find(|s| s.session_key == key).unwrap();
    let paths =
        |key: &str| -> Vec<String> { find(key).pages.iter().map(|p| p.path.clone()).collect() };
    let others =
        |key: &str| -> Vec<String> { find(key).events.iter().map(|e| e.event.clone()).collect() };
    assert_eq!(paths("d1"), ["/laptop", "/laptop/pricing"]);
    assert_eq!(others("d1"), ["demo_requested"]);
    assert_eq!(paths("d2"), ["/phone", "/phone/docs"]);
    assert_eq!(others("d2"), ["chat_opened"]);
    fx.w.cleanup().await;
}

#[tokio::test]
async fn attribution_credits_the_first_last_or_last_non_direct_touch_inside_the_lookback() {
    let Some(mut fx) = Fx::new("dt5c_reads_attribution").await else {
        return;
    };
    let (a, b, c, d, e) = (0x61_u128, 0x62, 0x63, 0x64, 0x65);
    let web = fx.web;
    // A: paid, then direct; B: organic; C: referral, then direct.
    fx.session(
        "a1",
        web,
        a,
        "2026-10-01T10:00:00Z",
        "2026-10-01T10:10:00Z",
        "Paid Search",
        "google",
        "cpc",
        "granted",
    )
    .await;
    fx.session(
        "a2",
        web,
        a,
        "2026-10-05T10:00:00Z",
        "2026-10-05T10:10:00Z",
        "Direct",
        "",
        "",
        "granted",
    )
    .await;
    fx.session(
        "b1",
        web,
        b,
        "2026-10-02T10:00:00Z",
        "2026-10-02T10:10:00Z",
        "Organic Search",
        "google",
        "organic",
        "granted",
    )
    .await;
    fx.session(
        "c1",
        web,
        c,
        "2026-09-30T10:00:00Z",
        "2026-09-30T10:10:00Z",
        "Referral",
        "partner",
        "link",
        "granted",
    )
    .await;
    fx.session(
        "c2",
        web,
        c,
        "2026-10-04T10:00:00Z",
        "2026-10-04T10:10:00Z",
        "Direct",
        "",
        "",
        "granted",
    )
    .await;
    // D: its only session is older than the lookback of 30 days; E: only an exempt session.
    fx.session(
        "d1",
        web,
        d,
        "2026-08-01T10:00:00Z",
        "2026-08-01T10:10:00Z",
        "Organic Search",
        "google",
        "organic",
        "granted",
    )
    .await;
    fx.session(
        "e1",
        web,
        e,
        "2026-10-03T10:00:00Z",
        "2026-10-03T10:10:00Z",
        "Paid Search",
        "google",
        "cpc",
        "exempt",
    )
    .await;
    // Bots and deleted sessions never count; an out-of-range conversion is not one.
    fx.convert(a, "2026-10-06T10:00:00Z").await;
    fx.convert(a, "2026-10-08T10:00:00Z").await; // only the first counts
    fx.convert(b, "2026-10-03T10:00:00Z").await;
    fx.convert(c, "2026-10-05T10:00:00Z").await;
    fx.convert(d, "2026-10-04T10:00:00Z").await;
    fx.convert(e, "2026-10-04T10:00:00Z").await;
    fx.convert(0x66, "2026-10-12T10:00:00Z").await; // out of the range

    use AttributionDimension::Channel;
    use AttributionModel::{First, Last, LastNonDirect};
    let (rows, total, shares) = fx.attribution(First, Channel, Some(30)).await;
    assert_eq!(
        rows,
        pairs(&[
            ("(none)", 2),
            ("Organic Search", 1),
            ("Paid Search", 1),
            ("Referral", 1)
        ])
    );
    assert_eq!(total, 5);
    assert!((shares.iter().sum::<f64>() - 1.0).abs() < 1e-9);

    let (rows, _, shares) = fx.attribution(Last, Channel, Some(30)).await;
    assert_eq!(
        rows,
        pairs(&[("(none)", 2), ("Direct", 2), ("Organic Search", 1)])
    );
    assert!((shares.iter().sum::<f64>() - 1.0).abs() < 1e-9);

    let (rows, _, _) = fx.attribution(LastNonDirect, Channel, Some(30)).await;
    assert_eq!(
        rows,
        pairs(&[
            ("(none)", 2),
            ("Organic Search", 1),
            ("Paid Search", 1),
            ("Referral", 1)
        ])
    );

    // The lookback of 90 days (the default) reaches D's session of two months earlier.
    let (rows, total, _) = fx.attribution(First, Channel, None).await;
    assert_eq!(total, 5);
    assert_eq!(
        rows,
        pairs(&[
            ("Organic Search", 2),
            ("(none)", 1),
            ("Paid Search", 1),
            ("Referral", 1)
        ])
    );
    // A one-day lookback keeps only sessions within a day before the conversion (inclusive).
    let (rows, _, _) = fx.attribution(Last, Channel, Some(1)).await;
    assert_eq!(
        rows,
        pairs(&[("(none)", 2), ("Direct", 2), ("Organic Search", 1)])
    );

    // Other dimensions.
    let (rows, _, _) = fx
        .attribution(First, AttributionDimension::SourceMedium, Some(30))
        .await;
    assert!(rows.contains(&("google / cpc".to_owned(), 1)), "{rows:?}");
    assert!(rows.contains(&("partner / link".to_owned(), 1)), "{rows:?}");
    let (rows, _, _) = fx
        .attribution(First, AttributionDimension::Campaign, Some(30))
        .await;
    assert_eq!(rows, pairs(&[("spring", 3), ("(none)", 2)]));
    fx.w.cleanup().await;
}

#[tokio::test]
async fn attribution_answers_empty_without_conversions_and_refuses_a_bad_lookback() {
    let Some(fx) = Fx::new("dt5c_reads_attribution_empty").await else {
        return;
    };
    let (rows, total, _) = fx
        .attribution(AttributionModel::First, AttributionDimension::Channel, None)
        .await;
    assert!(rows.is_empty());
    assert_eq!(total, 0);
    let query = AdHocQuery::Attribution(AttributionQuery {
        properties: Vec::new(),
        conversion: Some(EventRef {
            event: EventSelector::Name("signup_completed".into()),
            filters: Vec::new(),
        }),
        metric: None,
        filters: Vec::new(),
        campaign: None,
        model: AttributionModel::First,
        dimension: AttributionDimension::Channel,
        range: TimeRange::Last {
            last: "7d".parse().unwrap(),
        },
        lookback_days: Some(181),
        explain: false,
        namespace: Some(NS.into()),
    });
    assert!(matches!(
        QueryService::query(&fx.query(), &fx.cx(false), query)
            .await
            .unwrap_err(),
        AnalyticsError::Invalid(_)
    ));
    fx.w.cleanup().await;
}
