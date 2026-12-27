//! The Companies tab reads of the web module (DT5c task 12, plan D12): the list, one
//! company and the visitor view through the router, with real sessions, the CRM company
//! directory as the caller, the analytics port `CompanyActivity` and the lane ClickHouse.
//!
//! Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*`; the tests skip without them
//! (and fail under `CI`). Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::analytics_world::{at, event as base_event, ms, uuid};
use support::spec::Spec;
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, authenticate, body_text, config, grant_platform_roles,
    http_app, load_fixture_people, send,
};
use uuid::Uuid;
use wrapt_analytics_ingest::rows::EventRow;
use wrapt_app::ProcessRole;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::Ctx;
use wrapt_core::time::Clock as _;
use wrapt_testkit::TestDb;

const NS: &str = "acme";
const COMPANIES: &str = "/api/v1/web/properties/{property}/companies";
const COMPANY: &str = "/api/v1/web/properties/{property}/companies/{company}";
const VISITOR: &str = "/api/v1/web/properties/{property}/visitors/{person_id}";

// Persons (stored ids are `uuid(n)`).
const ANA: u128 = 0x11;
const BEN: u128 = 0x12;
const LEE: u128 = 0x13;
const OLA: u128 = 0x14;
const ZED: u128 = 0x15;
const ACCT: u128 = 0x16;
const ANA_ANON: u128 = 0x17;

struct Browser {
    cookie: String,
    csrf: String,
}

struct Reply {
    status: u16,
    body: Value,
}

struct World {
    t: TestApp,
    app: wrapt_http::HttpApp,
    spec: Spec,
    maya: Browser,
    tom: Browser,
    gia: Browser,
    handle: wrapt_clickhouse::ClickHouse,
    db: String,
    dim: String,
    _ch: TestClickHouse,
}

async fn browser(t: &TestApp, user: wrapt_core::id::UserId) -> Browser {
    let mut start = wrapt_identity::StartSession::new(user, wrapt_identity::SignInMethod::Dev);
    start.auth_time = Some(t.clock.now());
    let session = t.app.platform.identity.start_session(start).await.unwrap();
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

impl World {
    /// An app on a fresh database at 2026-10-27 10:00 UTC with the lane ClickHouse.
    async fn new(name: &str) -> Option<Self> {
        let ch = TestClickHouse::require(name)?;
        let test = TestDb::new().await.unwrap();
        grant_platform_roles(&test).await;
        let clock = wrapt_testkit::manual_clock();
        clock.set(at("2026-10-27T10:00:00Z"));
        let dyn_clock: Arc<dyn wrapt_core::time::Clock> = clock.clone();
        let mut cfg = config(&test, &[]);
        cfg.http.rate_limits.expensive = wrapt_http::ratelimit::RateQuota::new(1000, 1, 1000);
        ch.ensure_dict_user().await;
        let dbs = ch.databases(&[
            "analytics",
            "dim",
            "revenue_raw",
            "revenue_dict",
            "revenue_api",
            "experiments",
        ]);
        let handle = ch.handle(dbs.clone());
        let overrides = wrapt_app::Overrides {
            db: Some(support::app_pool(&test).await),
            clock: Some(dyn_clock),
            clickhouse: Some(handle.clone()),
            ..wrapt_app::Overrides::default()
        };
        let app = Box::pin(wrapt_app::build_with(cfg, ProcessRole::Server, overrides))
            .await
            .unwrap();
        for spec in &app.clickhouse_schemas {
            wrapt_clickhouse::migrate::run(&handle, spec, handle.databases(), &ch.lock())
                .await
                .unwrap();
        }
        let t = TestApp { test, app, clock };
        let sync_cx = Ctx::system("web-companies-test", t.clock.clone());
        t.app
            .jobs
            .sync(&t.app.platform.db, &sync_cx, wrapt_jobs::Generation(1))
            .await
            .unwrap();
        t.app
            .platform
            .graph
            .sync_registry(t.test.db(), &sync_cx)
            .await
            .unwrap();
        load_fixture_people(&t).await;
        let guest = wrapt_core::id::UserId::new();
        t.app
            .platform
            .identity
            .seed_users(&[wrapt_identity::SeedUser {
                id: guest,
                email: "gia@wrapt.example",
                handle: "@gia",
                display_name: "Gia Stone",
                role: wrapt_core::principal::Role::Guest,
            }])
            .await
            .unwrap();
        let http = http_app(&t);
        let maya = browser(&t, MAYA).await;
        let tom = browser(&t, TOM).await;
        let gia = browser(&t, guest).await;
        let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
        Some(Self {
            t,
            app: http,
            spec,
            maya,
            tom,
            gia,
            db: dbs.get("analytics").unwrap().to_owned(),
            dim: dbs.get("dim").unwrap().to_owned(),
            handle,
            _ch: ch,
        })
    }

    async fn call_with(
        &self,
        who: Option<&Browser>,
        bearer: Option<&str>,
        method: &str,
        template: &str,
        uri: &str,
        body: Option<Value>,
    ) -> Reply {
        let mut b = Request::builder().method(method).uri(uri);
        if let Some(br) = who {
            b = b.header(header::COOKIE, &br.cookie);
            if method != "GET" {
                b = b
                    .header(header::ORIGIN, APP_ORIGIN)
                    .header("x-csrf-token", &br.csrf);
            }
        }
        if let Some(token) = bearer {
            b = b.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        if method != "GET" {
            b = b.header("idempotency-key", Uuid::now_v7().to_string());
        }
        let request = match body {
            Some(value) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&value).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        let response = send(&self.app, request, None).await;
        let status = response.status().as_u16();
        let kind = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let text = body_text(response).await;
        let body = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap()
        };
        if !body.is_null() {
            self.spec.check(method, template, status, &kind, &body);
        }
        Reply { status, body }
    }

    async fn get(&self, who: &Browser, template: &str, uri: &str) -> Reply {
        self.call_with(Some(who), None, "GET", template, uri, None)
            .await
    }

    async fn token(&self, who: &Browser, scopes: &[&str]) -> String {
        let r = self
            .call_with(
                Some(who),
                None,
                "POST",
                "/api/v1/me/tokens",
                "/api/v1/me/tokens",
                Some(json!({"name": "companies-test", "scopes": scopes})),
            )
            .await;
        assert_eq!(r.status, 201, "{}", r.body);
        r.body["token"].as_str().unwrap().to_owned()
    }

    async fn exec(&self, sql: &str) {
        self.handle
            .execute(&sql.replace("{a}", &self.db).replace("{d}", &self.dim))
            .await
            .unwrap();
    }

    async fn crm_company(&self, name: &str, website: &str, deal: bool) -> (Uuid, String) {
        let mut body = json!({"name": name, "website": website});
        if deal {
            body["deal"] = json!({});
        }
        let r = self
            .call_with(
                Some(&self.maya),
                None,
                "POST",
                "/api/v1/companies",
                "/api/v1/companies",
                Some(body),
            )
            .await;
        assert_eq!(r.status, 201, "{}", r.body);
        let id = r.body["id"].as_str().unwrap().parse().unwrap();
        let key = r.body["key"].as_str().unwrap().to_owned();
        (id, key)
    }

    /// The company's mirror in ClickHouse, as the CRM publishes it.
    async fn dim_company(&self, id: Uuid, key: &str, name: &str, domain: &str) {
        self.exec(&format!(
            "INSERT INTO {{d}}.company_domains (domain, company_id, company_key, version, is_deleted) \
             VALUES ('{domain}', '{id}', '{key}', 1, 0)"
        ))
        .await;
        self.exec(&format!(
            "INSERT INTO {{d}}.crm_companies (company_id, company_key, name, status, relationship, version, is_deleted) \
             VALUES ('{id}', '{key}', '{name}', 'active', 'prospect', 1, 0)"
        ))
        .await;
    }

    /// A person of the identity graph: Postgres holds the contact details, ClickHouse the
    /// domain and the touches.
    async fn person(&self, n: u128, email: Option<&str>, name: Option<&str>, touches: bool) {
        let domain = email.and_then(|e| e.split_once('@')).map_or("", |(_, d)| d);
        sqlx::query(
            "INSERT INTO analytics.person (person_id, namespace, user_id, email, name, email_domain, \
             first_seen, seq, created_at, updated_at) VALUES ($1, $2, $3, $4, $5, NULLIF($6, ''), \
             '2026-10-01T00:00:00Z', nextval('analytics.identity_seq'), now(), now())",
        )
        .bind(uuid(n))
        .bind(NS)
        .bind(format!("user-{n}"))
        .bind(email)
        .bind(name)
        .bind(domain)
        .execute(self.t.test.admin())
        .await
        .unwrap();
        self.exec(&format!(
            "INSERT INTO {{a}}.persons (namespace, person_id, user_id, properties, email_domain, \
             email_sha256, email_hmac, first_seen, version, is_deleted) VALUES ('{NS}', '{}', \
             'user-{n}', '{{}}', '{domain}', repeat('0', 64), repeat('0', 64), \
             fromUnixTimestamp64Milli({}), 1, 0)",
            uuid(n),
            ms("2026-10-01T00:00:00Z")
        ))
        .await;
        if touches {
            self.exec(&format!(
                "INSERT INTO {{a}}.persons (namespace, person_id, user_id, properties, email_domain, \
                 email_sha256, email_hmac, first_seen, first_touch_channel, first_touch_source, \
                 first_touch_medium, first_touch_campaign, first_touch_landing, \
                 first_touch_click_id_type, first_touch_at, last_touch_channel, last_touch_source, \
                 last_touch_medium, last_touch_campaign, last_touch_landing, \
                 last_touch_click_id_type, last_touch_at, version, is_deleted) VALUES ('{NS}', '{}', \
                 'user-{n}', '{{}}', '{domain}', repeat('0', 64), repeat('0', 64), \
                 fromUnixTimestamp64Milli({t}), 'Paid Search', 'google', 'cpc', 'spring', '/pricing', \
                 'gclid', fromUnixTimestamp64Milli({t}), 'Paid Search', 'google', 'cpc', 'spring', \
                 '/pricing', 'gclid', fromUnixTimestamp64Milli({t}), 2, 0)",
                uuid(n),
                t = ms("2026-10-20T09:00:00Z")
            ))
            .await;
        }
    }

    fn ev(
        &self,
        n: u128,
        person: u128,
        when: &str,
        path: &str,
        session: &str,
        property: u16,
    ) -> EventRow {
        let mut e = base_event(n, property, person, when, 1);
        e.namespace = NS.into();
        e.path = path.into();
        e.session_id = session.into();
        e
    }

    async fn insert(&self, rows: &[EventRow]) {
        let client = self.handle.insert_client().with_database(&self.db);
        let mut insert = client.insert::<EventRow>("events").await.unwrap();
        for e in rows {
            insert.write(e).await.unwrap();
        }
        insert.end().await.unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    async fn session(
        &self,
        property: u16,
        key: &str,
        person: u128,
        start: &str,
        channel: &str,
        source: &str,
        company: Option<Uuid>,
    ) {
        // The sessions job stores the company that the person resolved to (D1).
        let (cid, csrc) = company.map_or_else(
            || ("NULL".to_owned(), String::new()),
            |c| (format!("'{c}'"), "identified".to_owned()),
        );
        self.exec(&format!(
            "INSERT INTO {{a}}.sessions (property_id, namespace, session_key, key_date, person_id, \
             anonymous_id, id_mode, start, `end`, pageviews, entry_path, utm_source, utm_medium, \
             utm_campaign, channel, goals, consent_analytics, company_id, company_source, version, \
             is_deleted) \
             SELECT {property}, '{NS}', '{key}', toDate(fromUnixTimestamp64Milli({s}, 'UTC')), '{}', \
             'anon', 'cookie', fromUnixTimestamp64Milli({s}, 'UTC'), \
             fromUnixTimestamp64Milli({e}, 'UTC'), 2, '/landing', '{source}', '', '', '{channel}', \
             ['signup'], 'granted', {cid}, '{csrc}', 1, 0",
            uuid(person),
            s = ms(start),
            e = ms(start) + 600_000,
        ))
        .await;
    }

    async fn grant_pii(&self) -> Browser {
        sqlx::query(
            "INSERT INTO identity.\"grant\" (id, principal_kind, principal_id, data_class, reason, \
             granted_by, granted_at) VALUES ($1, 'user', $2, 'analytics.pii', 'because', $2, now())",
        )
        .bind(Uuid::now_v7())
        .bind(TOM.as_uuid())
        .execute(self.t.test.admin())
        .await
        .unwrap();
        browser(&self.t, TOM).await
    }
}

struct Seed {
    property: u16,
    kestrel: String,
    larkspur: String,
    northwind: String,
}

/// The fixture: Kestrel Robotics (open, with a deal), Northwind Logistics (open, found by
/// email and by a product account), Larkspur Bank (restricted to Maya) and an unknown business
/// domain, all visiting on 2026-10-20 to 2026-10-26.
async fn seed(w: &World) -> Seed {
    let r = w
        .call_with(
            Some(&w.maya),
            None,
            "POST",
            "/api/v1/analytics/properties",
            "/api/v1/analytics/properties",
            Some(
                json!({"slug": "acme-web", "name": "Fictional site", "kind": "web",
                        "namespace": NS, "hosts": [{"host": "www.acme.example"}]}),
            ),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let property: i16 =
        sqlx::query_scalar("SELECT id FROM analytics.property WHERE slug = 'acme-web'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    let property = u16::try_from(property).unwrap();
    let (kestrel, kestrel_key) = w
        .crm_company("Kestrel Robotics", "kestrel-robotics.example", true)
        .await;
    let (northwind, northwind_key) = w
        .crm_company("Northwind Logistics", "northwind-logistics.example", false)
        .await;
    let (larkspur, larkspur_key) = w
        .crm_company("Larkspur Bank", "larkspur-bank.example", true)
        .await;
    // Larkspur is restricted to Maya: Tom and tokens of others cannot read it.
    sqlx::query(
        "UPDATE crm.company SET visibility = 'restricted', acl_principals = ARRAY[$1::uuid] WHERE id = $2",
    )
    .bind(MAYA.as_uuid())
    .bind(larkspur)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    w.dim_company(
        kestrel,
        &kestrel_key,
        "Kestrel Robotics",
        "kestrel-robotics.example",
    )
    .await;
    w.dim_company(
        northwind,
        &northwind_key,
        "Northwind Logistics",
        "northwind-logistics.example",
    )
    .await;
    w.dim_company(
        larkspur,
        &larkspur_key,
        "Larkspur Bank",
        "larkspur-bank.example",
    )
    .await;
    w.exec(&format!(
        "INSERT INTO {{d}}.account_company (property_id, namespace, account_id, company_id, company_key, \
         version, is_deleted) VALUES ({property}, '{NS}', 'acct-northwind', '{northwind}', \
         '{northwind_key}', 1, 0)"
    ))
    .await;

    w.person(
        ANA,
        Some("ana@kestrel-robotics.example"),
        Some("Ana Reyes"),
        true,
    )
    .await;
    w.person(
        BEN,
        Some("ben@kestrel-robotics.example"),
        Some("Ben Okafor"),
        false,
    )
    .await;
    w.person(
        LEE,
        Some("lee@larkspur-bank.example"),
        Some("Lee Mbeki"),
        false,
    )
    .await;
    w.person(
        OLA,
        Some("ola@northwind-logistics.example"),
        Some("Ola Brandt"),
        false,
    )
    .await;
    w.person(
        ZED,
        Some("zed@unknown-biz.example"),
        Some("Zed Quill"),
        false,
    )
    .await;
    w.person(ACCT, None, None, false).await;
    // Ana's earlier anonymous visit is merged into her.
    w.exec(&format!(
        "INSERT INTO {{a}}.person_overrides (old_person_id, person_id, version, is_deleted) \
         VALUES ('{}', '{}', 1, 0)",
        uuid(ANA_ANON),
        uuid(ANA)
    ))
    .await;
    for dict in [
        "{a}.person_overrides_dict",
        "{a}.person_domain_dict",
        "{a}.person_account_dict",
        "{d}.account_company_dict",
        "{d}.company_domains_dict",
        "{d}.company_redirects_dict",
    ] {
        w.exec(&format!("SYSTEM RELOAD DICTIONARY {dict}")).await;
    }
    let p = property;
    let mut rows = vec![
        w.ev(1, ANA, "2026-10-20T10:00:00Z", "/pricing", "sa", p),
        w.ev(2, ANA, "2026-10-20T10:05:00Z", "/docs/intro", "sa", p),
        w.ev(3, BEN, "2026-10-21T11:00:00Z", "/pricing", "sb", p),
        w.ev(4, LEE, "2026-10-21T12:00:00Z", "/pricing", "sl", p),
        w.ev(5, OLA, "2026-10-22T12:00:00Z", "/pricing", "so", p),
        w.ev(6, ZED, "2026-10-22T13:00:00Z", "/blog", "sz", p),
        w.ev(7, ANA_ANON, "2026-10-10T09:00:00Z", "/pricing", "sx", p),
    ];
    let mut by_account = w.ev(8, ACCT, "2026-10-23T14:00:00Z", "/pricing", "sc", p);
    by_account.account_id = "acct-northwind".into();
    rows.push(by_account);
    w.insert(&rows).await;
    w.session(
        p,
        "sa",
        ANA,
        "2026-10-20T10:00:00Z",
        "Paid Search",
        "google",
        Some(kestrel),
    )
    .await;
    w.session(
        p,
        "sx",
        ANA_ANON,
        "2026-10-10T09:00:00Z",
        "Organic Search",
        "bing",
        None,
    )
    .await;
    w.session(
        p,
        "sl",
        LEE,
        "2026-10-21T12:00:00Z",
        "Referral",
        "partner",
        Some(larkspur),
    )
    .await;
    Seed {
        property,
        kestrel: kestrel_key,
        larkspur: larkspur_key,
        northwind: northwind_key,
    }
}

fn keys(rows: &Value) -> Vec<String> {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|r| {
            r["company"]["key"]
                .as_str()
                .map_or_else(|| r["domain"].as_str().unwrap().to_owned(), str::to_owned)
        })
        .collect()
}

fn list(query: &str) -> String {
    format!("/api/v1/web/properties/acme-web/companies{query}")
}

#[tokio::test]
async fn the_list_names_readable_companies_counts_hidden_ones_and_filters() {
    let Some(w) = World::new("web_companies_list").await else {
        return;
    };
    let s = seed(&w).await;
    assert!(s.property > 0);
    let r = w.get(&w.tom, COMPANIES, &list("?range=30d")).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["property"], "acme-web");
    assert_eq!(r.body["has_data"], true);
    // Larkspur is restricted: dropped from the rows, only counted. Kestrel (2 people) first.
    assert_eq!(r.body["hidden_count"], 1, "{}", r.body);
    assert_eq!(
        keys(&r.body["rows"]),
        [
            s.kestrel.clone(),
            s.northwind.clone(),
            "unknown-biz.example".into()
        ],
        "{}",
        r.body
    );
    let rows = r.body["rows"].as_array().unwrap();
    assert_eq!(rows[0]["company"]["name"], "Kestrel Robotics");
    assert!(
        rows[0]["company"]["stage"]["label"].is_string(),
        "{}",
        rows[0]
    );
    assert_eq!(rows[0]["people"], 2);
    assert_eq!(
        rows[0]["pageviews"], 4,
        "Ana, her anonymous history and Ben"
    );
    assert_eq!(rows[0]["identified_by"], json!(["identified"]));
    assert_eq!(
        rows[0]["top_pages"][0],
        json!({"path": "/pricing", "views": 3})
    );
    assert!(rows[0]["buying_signal"].is_null());
    assert_eq!(rows[1]["company"]["name"], "Northwind Logistics");
    assert!(rows[1]["company"]["stage"].is_null());
    assert_eq!(
        rows[1]["people"], 2,
        "the email visitor and the account visitor"
    );
    assert!(rows[2]["company"].is_null());
    assert_eq!(rows[2]["domain"], "unknown-biz.example");
    // The restricted company's name and key leak nowhere.
    let text = r.body.to_string();
    assert!(
        !text.contains("Larkspur") && !text.contains(&s.larkspur),
        "{text}"
    );
    // The restricted company's owner sees it, with nothing hidden.
    let maya = w.get(&w.maya, COMPANIES, &list("?range=30d")).await;
    assert_eq!(maya.body["hidden_count"], 0, "{}", maya.body);
    assert!(keys(&maya.body["rows"]).contains(&s.larkspur));

    // Filters.
    let out = w.get(&w.tom, COMPANIES, &list("?range=30d&crm=out")).await;
    assert_eq!(keys(&out.body["rows"]), ["unknown-biz.example"]);
    assert_eq!(out.body["hidden_count"], 0);
    let inn = w.get(&w.tom, COMPANIES, &list("?range=30d&crm=in")).await;
    assert_eq!(
        keys(&inn.body["rows"]),
        [s.kestrel.clone(), s.northwind.clone()]
    );
    assert_eq!(inn.body["hidden_count"], 1);
    let account = w
        .get(&w.tom, COMPANIES, &list("?range=30d&identified_by=account"))
        .await;
    assert_eq!(
        keys(&account.body["rows"]),
        std::slice::from_ref(&s.northwind),
        "{}",
        account.body
    );
    assert_eq!(account.body["rows"][0]["people"], 1);
    assert_eq!(account.body["rows"][0]["identified_by"], json!(["account"]));
    let one = w.get(&w.tom, COMPANIES, &list("?range=30d&limit=1")).await;
    assert_eq!(keys(&one.body["rows"]), std::slice::from_ref(&s.kestrel));
    // A narrow range holds only what happened in it.
    let narrow = w
        .get(&w.tom, COMPANIES, &list("?from=2026-10-22&to=2026-10-22"))
        .await;
    assert_eq!(
        keys(&narrow.body["rows"]),
        [s.northwind.clone(), "unknown-biz.example".into()],
        "{}",
        narrow.body
    );
    // Bad requests.
    for query in [
        "?crm=maybe",
        "?identified_by=guess",
        "?limit=0",
        "?limit=501",
        "?nope=1",
        "?range=1y",
    ] {
        let bad = w.get(&w.tom, COMPANIES, &list(query)).await;
        assert_eq!(bad.status, 422, "{query}: {}", bad.body);
    }
    // A property that never received an event keeps its empty state.
    let r = w
        .call_with(
            Some(&w.maya),
            None,
            "POST",
            "/api/v1/analytics/properties",
            "/api/v1/analytics/properties",
            Some(json!({"slug": "quiet-web", "name": "Quiet", "kind": "web",
                        "namespace": "quiet", "hosts": [{"host": "www.quiet.example"}]})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let quiet = w
        .get(
            &w.tom,
            COMPANIES,
            "/api/v1/web/properties/quiet-web/companies?range=7d",
        )
        .await;
    assert_eq!(quiet.status, 200, "{}", quiet.body);
    assert_eq!(quiet.body["rows"], json!([]));
    assert_eq!(quiet.body["has_data"], false);
    assert_eq!(quiet.body["hidden_count"], 0);
    assert_eq!(
        w.get(
            &w.tom,
            COMPANIES,
            "/api/v1/web/properties/missing/companies"
        )
        .await
        .status,
        404
    );
}

#[tokio::test]
async fn a_web_read_token_without_crm_read_sees_no_crm_companies_but_unknown_domains() {
    let Some(w) = World::new("web_companies_token").await else {
        return;
    };
    let s = seed(&w).await;
    let token = w.token(&w.tom, &["web:read"]).await;
    let r = w
        .call_with(
            None,
            Some(&token),
            "GET",
            COMPANIES,
            &list("?range=30d"),
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(keys(&r.body["rows"]), ["unknown-biz.example"], "{}", r.body);
    assert_eq!(r.body["hidden_count"], 3, "{}", r.body);
    let with_crm = w.token(&w.tom, &["web:read", "crm:read"]).await;
    let r = w
        .call_with(
            None,
            Some(&with_crm),
            "GET",
            COMPANIES,
            &list("?range=30d"),
            None,
        )
        .await;
    assert_eq!(keys(&r.body["rows"]).len(), 3, "{}", r.body);
    assert_eq!(r.body["hidden_count"], 1);
    // The detail of a CRM company is a 404 without crm:read, an unknown domain is readable.
    let uri = format!(
        "/api/v1/web/properties/acme-web/companies/{}?range=30d",
        s.kestrel
    );
    let r = w
        .call_with(None, Some(&token), "GET", COMPANY, &uri, None)
        .await;
    assert_eq!(r.status, 404, "{}", r.body);
    let uri = "/api/v1/web/properties/acme-web/companies/unknown-biz.example?range=30d";
    let r = w
        .call_with(None, Some(&token), "GET", COMPANY, uri, None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
}

#[tokio::test]
async fn a_company_has_people_for_pii_holders_and_is_404_when_restricted() {
    let Some(w) = World::new("web_companies_detail").await else {
        return;
    };
    let s = seed(&w).await;
    let uri = |key: &str| format!("/api/v1/web/properties/acme-web/companies/{key}?range=30d");
    let r = w.get(&w.tom, COMPANY, &uri(&s.kestrel)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["people_hidden"], true);
    assert_eq!(r.body["people"], json!([]));
    assert_eq!(r.body["row"]["company"]["name"], "Kestrel Robotics");
    assert_eq!(r.body["row"]["people"], 2);
    assert_eq!(r.body["row"]["pageviews"], 4);
    assert_eq!(r.body["row"]["sessions"], 3);
    let series = r.body["series"].as_array().unwrap();
    assert_eq!(series.len(), 30);
    let day = |d: &str| series.iter().find(|x| x["day"] == d).unwrap().clone();
    assert_eq!(day("2026-10-20")["pageviews"], 2);
    assert_eq!(day("2026-10-21")["people"], 1);
    assert_eq!(day("2026-10-25")["pageviews"], 0);
    // The restricted company is not there for Tom, nor is a key nobody has.
    assert_eq!(w.get(&w.tom, COMPANY, &uri(&s.larkspur)).await.status, 404);
    assert_eq!(w.get(&w.tom, COMPANY, &uri("C-999")).await.status, 404);
    assert_eq!(w.get(&w.maya, COMPANY, &uri(&s.larkspur)).await.status, 200);
    // An unknown business domain.
    let r = w.get(&w.tom, COMPANY, &uri("unknown-biz.example")).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body["row"]["company"].is_null());
    assert_eq!(r.body["row"]["domain"], "unknown-biz.example");
    // Guests get 404.
    assert_eq!(w.get(&w.gia, COMPANY, &uri(&s.kestrel)).await.status, 404);

    // With analytics.pii: the people, their CRM keys and session numbers.
    let pii = w.grant_pii().await;
    let r = w.get(&pii, COMPANY, &uri(&s.kestrel)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["people_hidden"], false);
    let people = r.body["people"].as_array().unwrap();
    assert_eq!(people.len(), 2, "{}", r.body);
    let ana = people
        .iter()
        .find(|p| p["email"] == "ana@kestrel-robotics.example")
        .unwrap();
    assert_eq!(ana["name"], "Ana Reyes");
    assert_eq!(
        ana["sessions"], 2,
        "her own and the anonymous history merged: {ana}"
    );
    assert!(ana["person_id"].is_string());
    // Even a PII holder gets 404 for the restricted company.
    assert_eq!(w.get(&pii, COMPANY, &uri(&s.larkspur)).await.status, 404);
    // The unknown domain has no CRM record: people without session numbers.
    let r = w.get(&pii, COMPANY, &uri("unknown-biz.example")).await;
    let zed = &r.body["people"][0];
    assert_eq!(zed["name"], "Zed Quill");
    assert!(zed["sessions"].is_null());
}

#[tokio::test]
async fn a_visitor_needs_pii_shows_the_journey_with_touches_and_hides_a_restricted_company() {
    let Some(w) = World::new("web_companies_visitor").await else {
        return;
    };
    let s = seed(&w).await;
    let uri = |p: u128| format!("/api/v1/web/properties/acme-web/visitors/{}", uuid(p));
    let r = w.get(&w.tom, VISITOR, &uri(ANA)).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.body["reason"], "pii_required", "{}", r.body);
    assert_eq!(w.get(&w.gia, VISITOR, &uri(ANA)).await.status, 404);

    let pii = w.grant_pii().await;
    let r = w.get(&pii, VISITOR, &uri(ANA)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["person"]["name"], "Ana Reyes");
    assert_eq!(r.body["person"]["email"], "ana@kestrel-robotics.example");
    assert_eq!(r.body["person"]["first_touch"]["channel"], "Paid Search");
    assert_eq!(r.body["person"]["first_touch"]["source"], "google");
    assert_eq!(r.body["person"]["last_touch"]["landing_path"], "/pricing");
    assert_eq!(r.body["company"]["key"], s.kestrel, "{}", r.body);
    let sessions = r.body["sessions"].as_array().unwrap();
    let session_keys: Vec<&str> = sessions
        .iter()
        .map(|x| x["session_key"].as_str().unwrap())
        .collect();
    assert_eq!(
        session_keys,
        ["sa", "sx"],
        "newest first, the anonymous visit merged"
    );
    assert_eq!(sessions[0]["company"]["name"], "Kestrel Robotics");
    assert_eq!(sessions[0]["company_hidden"], false);
    assert_eq!(sessions[0]["pages"].as_array().unwrap().len(), 2);
    assert_eq!(sessions[0]["goals"], json!(["signup"]));

    // A session of the restricted company is shown without its id, key or name.
    let r = w.get(&pii, VISITOR, &uri(LEE)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["person"]["email"], "lee@larkspur-bank.example");
    assert!(r.body["company"].is_null(), "{}", r.body);
    let session = &r.body["sessions"][0];
    assert_eq!(session["company_hidden"], true, "{session}");
    assert!(session["company"].is_null());
    let text = r.body["sessions"].to_string();
    assert!(
        !text.contains("Larkspur") && !text.contains(&s.larkspur),
        "{text}"
    );
    // The owner sees the company.
    let maya_pii = {
        sqlx::query(
            "INSERT INTO identity.\"grant\" (id, principal_kind, principal_id, data_class, reason, \
             granted_by, granted_at) VALUES ($1, 'user', $2, 'analytics.pii', 'because', $2, now())",
        )
        .bind(Uuid::now_v7())
        .bind(MAYA.as_uuid())
        .execute(w.t.test.admin())
        .await
        .unwrap();
        browser(&w.t, MAYA).await
    };
    let r = w.get(&maya_pii, VISITOR, &uri(LEE)).await;
    assert_eq!(
        r.body["sessions"][0]["company"]["key"], s.larkspur,
        "{}",
        r.body
    );
    assert_eq!(r.body["sessions"][0]["company_hidden"], false);
    // A person nobody knows.
    assert_eq!(w.get(&pii, VISITOR, &uri(0x99)).await.status, 404);
}
