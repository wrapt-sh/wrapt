//! The golden fixture (plan DT4 D18): deterministic rows for the metric, funnel, retention and
//! experiment tests. About 50 persons, 5 accounts in 2 namespaces, 2 properties and about ten
//! weeks of events, the edge cases listed in `build`, the 2 experiments' exposure events, and a
//! tiny hand-written dataset in its own namespace (`pin`) whose numbers can be checked by hand.
//!
//! `build()` returns plain structs; the reference evaluator reads them, `load` inserts them into
//! a real ClickHouse. Fictional data only.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_arguments,
    clippy::needless_pass_by_value
)]

use std::collections::BTreeMap;

use clickhouse::Client;
use uuid::Uuid;
use wrapt_analytics_clickhouse::SCHEMA;
use wrapt_analytics_ingest::rows::{EventRow, enums::*};
use wrapt_clickhouse::migrate::{Migration, SchemaSpec, run};
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_clickhouse::{ClickHouse, Databases};

pub const NS_TOUCAN: &str = "toucan";
pub const NS_QUINCE: &str = "quince";
pub const NS_PIN: &str = "pin";
/// The funnel dataset (see `funnels`).
pub const NS_FUN: &str = "fun";
/// The retention dataset (see `retention`).
pub const NS_RET: &str = "ret";
pub const PROP_TOUCAN: u16 = 1;
pub const PROP_QUINCE: u16 = 2;
pub const PROP_PIN: u16 = 3;
pub const PROP_FUN: u16 = 4;
pub const PROP_RET: u16 = 5;
/// A property of the `toucan` namespace that metrics do not read (the scope excludes it).
pub const PROP_OTHER: u16 = 99;

/// 2026-08-03T00:00:00Z, a Monday.
pub const BASE_MS: i64 = 1_785_715_200_000;
pub const DAY_MS: i64 = 86_400_000;
/// 2026-09-07T00:00:00Z, a Monday: the pinned dataset's first day.
pub const PIN_MONDAY_MS: i64 = BASE_MS + 35 * DAY_MS;
/// Ten weeks after the base: everything is received by then.
pub const DATA_THROUGH_MS: i64 = BASE_MS + 70 * DAY_MS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Consent {
    Unknown,
    Granted,
    Denied,
    NotRequired,
    Exempt,
}

impl Consent {
    fn code(self) -> i8 {
        match self {
            Self::Unknown => CONSENT_UNKNOWN,
            Self::Granted => CONSENT_GRANTED,
            Self::Denied => CONSENT_DENIED,
            Self::NotRequired => CONSENT_NOT_REQUIRED,
            Self::Exempt => CONSENT_EXEMPT,
        }
    }
}

/// An event row as the reference evaluator sees it.
#[derive(Debug, Clone)]
pub struct Ev {
    pub uuid: Uuid,
    pub property_id: u16,
    pub namespace: String,
    pub event: String,
    pub ts: i64,
    pub received_at: i64,
    pub environment: String,
    pub anonymous_id: String,
    pub user_id: String,
    pub person_id: Uuid,
    pub account_id: String,
    pub session_id: String,
    pub visitor_hash: u64,
    pub cookieless: bool,
    pub consent: Consent,
    pub is_bot: bool,
    pub is_internal: bool,
    pub source_web: bool,
    pub country: String,
    pub device_type: String,
    pub path: String,
    /// `(utm_source, utm_medium, utm_campaign)`; empty for the golden events.
    pub utm: (String, String, String),
    /// `properties.amount`.
    pub amount: Option<f64>,
    /// `properties.source`.
    pub prop_source: Option<String>,
    /// A full JSON document that replaces the generated one (exposure events).
    pub raw_props: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Person {
    pub namespace: String,
    pub id: Uuid,
    pub user_id: String,
    pub first_touch_channel: String,
    pub email_domain: String,
    pub deleted: bool,
}

#[derive(Debug, Clone)]
pub struct Account {
    pub namespace: String,
    pub id: String,
    pub name: String,
    pub plan: String,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct CompanyLink {
    pub property_id: u16,
    pub namespace: String,
    pub account_id: String,
    pub company_id: Uuid,
    pub company_key: String,
}

#[derive(Debug, Clone)]
pub struct Company {
    pub id: Uuid,
    pub industry: String,
    pub org_size: String,
}

#[derive(Debug, Clone)]
pub struct Link {
    pub namespace: String,
    pub anonymous_id: String,
    pub anon_person_id: Uuid,
    pub person_id: Uuid,
}

#[derive(Debug, Clone)]
pub struct Fixture {
    pub events: Vec<Ev>,
    pub persons: Vec<Person>,
    pub accounts: Vec<Account>,
    /// `(namespace, account_id, person_id)`.
    pub members: Vec<(String, String, Uuid)>,
    pub links: Vec<Link>,
    /// `(old, new)`.
    pub overrides: Vec<(Uuid, Uuid)>,
    pub company_links: Vec<CompanyLink>,
    pub companies: Vec<Company>,
    /// The `data_through` the tests use.
    pub data_through_ms: i64,
}

impl Fixture {
    /// The properties of `namespace` (the scope of its metrics).
    pub fn property_ids(&self, namespace: &str) -> Vec<u16> {
        match namespace {
            NS_TOUCAN => vec![PROP_TOUCAN],
            NS_QUINCE => vec![PROP_QUINCE],
            NS_FUN => vec![PROP_FUN],
            NS_RET => vec![PROP_RET],
            _ => vec![PROP_PIN],
        }
    }

    pub fn property_slugs(&self) -> BTreeMap<String, u16> {
        [
            ("web", PROP_TOUCAN),
            ("quince-app", PROP_QUINCE),
            ("pinned", PROP_PIN),
            ("funnels", PROP_FUN),
            ("retention", PROP_RET),
        ]
        .into_iter()
        .map(|(s, id)| (s.to_owned(), id))
        .collect()
    }
}

pub fn pid(n: u128) -> Uuid {
    Uuid::from_u128(0x0190_a5c0_0000_7000_8000_0000_0000_0000 + n)
}

/// A person id for an anonymous visitor.
pub fn anon_pid(n: u128) -> Uuid {
    Uuid::from_u128(0x0190_a5c0_0000_7000_8000_00a0_0000_0000 + n)
}

fn eid(n: u128) -> Uuid {
    Uuid::from_u128(0x0191_0000_0000_7000_8000_0000_0000_0000 + n)
}

/// A tiny deterministic generator (a linear congruential sequence).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

struct Builder {
    events: Vec<Ev>,
    next_id: u128,
}

impl Builder {
    fn ev(&mut self, namespace: &str, property_id: u16, event: &str, ts: i64) -> Ev {
        self.next_id += 1;
        Ev {
            uuid: eid(self.next_id),
            property_id,
            namespace: namespace.to_owned(),
            event: event.to_owned(),
            ts,
            received_at: ts + 5_000,
            environment: "production".to_owned(),
            anonymous_id: String::new(),
            user_id: String::new(),
            person_id: Uuid::nil(),
            account_id: String::new(),
            session_id: String::new(),
            visitor_hash: 0,
            cookieless: false,
            consent: Consent::Granted,
            is_bot: false,
            is_internal: false,
            source_web: false,
            country: "DE".to_owned(),
            device_type: "desktop".to_owned(),
            utm: (String::new(), String::new(), String::new()),
            path: String::new(),
            amount: None,
            prop_source: None,
            raw_props: None,
        }
    }

    fn push(&mut self, ev: Ev) {
        self.events.push(ev);
    }
}

const COUNTRIES: [&str; 4] = ["DE", "FR", "US", "GB"];
const DEVICES: [&str; 3] = ["desktop", "mobile", "tablet"];
const SOURCES: [&str; 3] = ["web", "cli", "demo"];
const CHANNELS: [&str; 4] = ["search", "direct", "email", "social"];

fn company_id(n: u128) -> Uuid {
    Uuid::from_u128(0x0192_a5c0_0000_7000_8000_0000_0000_0000 + n)
}

/// The fixture. Person numbers: 1 to 40 and visitors in `toucan` (account 4, 8, ... have none),
/// 41 to 50 in `quince`, 101 to 104 in `pin`.
///
/// Edge cases, by event number (`eid(n)`):
/// - same-millisecond events: person 1 buys twice at one instant (10 and 20);
/// - a duplicate `uuid`: person 2's purchase of 40 is inserted twice;
/// - a late event: person 3's session in week 2 is received in week 9;
/// - a merge: person 40 is merged into person 39 through `person_overrides`;
/// - bots, internal traffic, `exempt` and `denied` consent, a staging event, another property;
/// - cookieless visitors on two days; many paths, so a `path` segment folds into `other`;
/// - two experiments' exposure events (see `exposures`).
#[allow(clippy::too_many_lines)]
pub fn build() -> Fixture {
    let mut b = Builder {
        events: Vec::new(),
        next_id: 0,
    };
    let mut rng = Lcg(0x5eed_1234);
    let mut persons = Vec::new();
    let mut accounts = Vec::new();
    let mut members = Vec::new();
    let mut links = Vec::new();
    let mut company_links = Vec::new();

    for (ns, id, name, plan) in [
        (NS_TOUCAN, "acme-1", "Acme One", "team"),
        (NS_TOUCAN, "acme-2", "Acme Two", "pro"),
        (NS_TOUCAN, "acme-3", "Acme Three", "free"),
        (NS_QUINCE, "q-1", "Quokka One", "pro"),
        (NS_QUINCE, "q-2", "Quokka Two", "team"),
        (NS_PIN, "a1", "Pinned One", "team"),
        (NS_PIN, "a2", "Pinned Two", "free"),
    ] {
        accounts.push(Account {
            namespace: ns.to_owned(),
            id: id.to_owned(),
            name: name.to_owned(),
            plan: plan.to_owned(),
            created_at: BASE_MS - 30 * DAY_MS,
        });
    }
    // acme-1 and acme-2 belong to one company (two accounts, one company unit).
    for (prop, ns, account, company, key) in [
        (PROP_TOUCAN, NS_TOUCAN, "acme-1", 1, "C-1"),
        (PROP_TOUCAN, NS_TOUCAN, "acme-2", 1, "C-1"),
        (PROP_TOUCAN, NS_TOUCAN, "acme-3", 2, "C-2"),
        (PROP_QUINCE, NS_QUINCE, "q-1", 3, "C-3"),
    ] {
        company_links.push(CompanyLink {
            property_id: prop,
            namespace: ns.to_owned(),
            account_id: account.to_owned(),
            company_id: company_id(company),
            company_key: key.to_owned(),
        });
    }
    let companies = vec![
        Company {
            id: company_id(1),
            industry: "software".into(),
            org_size: "51-200".into(),
        },
        Company {
            id: company_id(2),
            industry: "retail".into(),
            org_size: "11-50".into(),
        },
        Company {
            id: company_id(3),
            industry: "software".into(),
            org_size: "1-10".into(),
        },
    ];

    // Identified people with a signup funnel.
    for n in 1..=50_u128 {
        let (ns, prop) = if n <= 40 {
            (NS_TOUCAN, PROP_TOUCAN)
        } else {
            (NS_QUINCE, PROP_QUINCE)
        };
        let account = if n.is_multiple_of(4) {
            String::new()
        } else if n <= 40 {
            format!("acme-{}", n % 3 + 1)
        } else {
            format!("q-{}", n % 2 + 1)
        };
        let person = pid(n);
        persons.push(Person {
            namespace: ns.to_owned(),
            id: person,
            user_id: format!("user-{n}"),
            first_touch_channel: CHANNELS[usize::try_from(n % 4).unwrap()].to_owned(),
            email_domain: format!("mail{}.example", n % 5),
            // Person 40 is the old id of a merge into 39.
            deleted: n == 40,
        });
        if !account.is_empty() {
            members.push((ns.to_owned(), account.clone(), person));
        }
        let cookie = !n.is_multiple_of(9);
        let anon = if cookie {
            format!("anon-{n}")
        } else {
            String::new()
        };
        if cookie {
            links.push(Link {
                namespace: ns.to_owned(),
                anonymous_id: anon.clone(),
                anon_person_id: anon_pid(n),
                person_id: person,
            });
        }
        let day = i64::try_from((n * 5) % 50).unwrap();
        let signup_ts = BASE_MS
            + day * DAY_MS
            + i64::try_from((n * 7) % 24).unwrap() * 3_600_000
            + i64::try_from((n * 13) % 60).unwrap() * 60_000
            + i64::try_from((n * 37) % 1_000).unwrap();
        let base = |b: &mut Builder, name: &str, ts: i64| {
            let mut e = b.ev(ns, prop, name, ts);
            e.anonymous_id.clone_from(&anon);
            e.user_id = format!("user-{n}");
            e.person_id = person;
            e.account_id.clone_from(&account);
            e.session_id = format!("s-{n}-{}", ts / DAY_MS);
            e.country = COUNTRIES[usize::try_from(n % 4).unwrap()].to_owned();
            e.device_type = DEVICES[usize::try_from(n % 3).unwrap()].to_owned();
            e.source_web = false;
            e
        };
        // Pageviews before the signup, from the cookie.
        if cookie {
            for k in 0..(1 + rng.below(3)) {
                let mut e = base(
                    &mut b,
                    "$pageview",
                    signup_ts - (i64::try_from(k).unwrap() + 1) * 3_600_000 - 17,
                );
                e.person_id = anon_pid(n);
                e.user_id.clear();
                e.account_id.clear();
                e.path = format!("/pricing/{}", rng.below(40));
                e.source_web = true;
                b.push(e);
            }
        }
        let e = base(&mut b, "signup", signup_ts);
        b.push(e);
        if !account.is_empty() {
            let e = base(
                &mut b,
                "workspace_created",
                signup_ts + (5 + i64::try_from(rng.below(55)).unwrap()) * 60_000,
            );
            b.push(e);
        }
        for _ in 0..rng.below(4) {
            let ts = signup_ts + i64::try_from(rng.below(12 * 24 * 60)).unwrap() * 60_000 + 3;
            let mut e = base(&mut b, "import_started", ts);
            e.prop_source = Some(SOURCES[usize::try_from(rng.below(3)).unwrap()].to_owned());
            b.push(e);
        }
        for _ in 0..rng.below(3) {
            let ts = signup_ts
                + 3 * DAY_MS
                + i64::try_from(rng.below(27 * 24 * 60)).unwrap() * 60_000
                + 11;
            let mut e = base(&mut b, "purchase", ts);
            e.amount = Some(f64::from(u32::try_from(rng.below(90)).unwrap() + 10) / 2.0);
            e.prop_source = Some(SOURCES[usize::try_from(rng.below(3)).unwrap()].to_owned());
            b.push(e);
        }
    }

    // Anonymous cookie visitors with pageviews only.
    for k in 1..=15_u128 {
        let day = i64::try_from(k * 3 % 56).unwrap();
        for j in 0..(1 + rng.below(3)) {
            let mut e = b.ev(
                NS_TOUCAN,
                PROP_TOUCAN,
                "$pageview",
                BASE_MS + day * DAY_MS + i64::try_from(j).unwrap() * 60_000 * 7 + 5,
            );
            e.anonymous_id = format!("v-{k}");
            e.person_id = anon_pid(100 + k);
            e.session_id = format!("sv-{k}-{j}");
            e.path = format!("/docs/{}", rng.below(30));
            e.source_web = true;
            e.country = COUNTRIES[usize::try_from(k % 4).unwrap()].to_owned();
            b.push(e);
        }
    }

    // Cookieless visitors: the same hash on two consecutive days (one visitor per day, two
    // keys in a week), plus a hash seen on one day.
    for (k, (hash, days)) in [
        (7_001_u64, vec![21, 22]),
        (7_002, vec![21]),
        (7_003, vec![40, 41]),
    ]
    .into_iter()
    .enumerate()
    {
        for day in days {
            for j in 0..2 {
                let mut e = b.ev(
                    NS_TOUCAN,
                    PROP_TOUCAN,
                    "$pageview",
                    BASE_MS + day * DAY_MS + 10 * 3_600_000 + j * 90_000 + 9,
                );
                e.cookieless = true;
                e.visitor_hash = hash;
                // One person per hash and day, as the collector derives it from the salt day.
                e.person_id = anon_pid(
                    300 + u128::try_from(k).unwrap() + 1000 * u128::try_from(day).unwrap(),
                );
                e.session_id = format!("sc-{hash}-{day}");
                e.path = "/pricing".to_owned();
                e.source_web = true;
                b.push(e);
            }
        }
    }

    // Edge cases.
    {
        // Same millisecond: person 1 buys 10 and 20 at one instant.
        let ts = BASE_MS + 30 * DAY_MS + 12 * 3_600_000 + 123;
        for amount in [10.0, 20.0] {
            let mut e = b.ev(NS_TOUCAN, PROP_TOUCAN, "purchase", ts);
            e.anonymous_id = "anon-1".into();
            e.user_id = "user-1".into();
            e.person_id = pid(1);
            e.account_id = "acme-2".into();
            e.session_id = "s-1-same".into();
            e.amount = Some(amount);
            e.prop_source = Some("web".into());
            b.push(e);
        }
        // A duplicate uuid: person 2's purchase of 40 arrives twice.
        let mut e = b.ev(
            NS_TOUCAN,
            PROP_TOUCAN,
            "purchase",
            BASE_MS + 31 * DAY_MS + 777,
        );
        e.anonymous_id = "anon-2".into();
        e.user_id = "user-2".into();
        e.person_id = pid(2);
        e.account_id = "acme-3".into();
        e.session_id = "s-2-dup".into();
        e.amount = Some(40.0);
        e.prop_source = Some("cli".into());
        let duplicate = e.clone();
        b.push(e);
        b.push(duplicate);
        // A late event: in week 2, received in week 9.
        let mut e = b.ev(
            NS_TOUCAN,
            PROP_TOUCAN,
            "import_started",
            BASE_MS + 9 * DAY_MS + 4_000,
        );
        e.anonymous_id = "anon-3".into();
        e.user_id = "user-3".into();
        e.person_id = pid(3);
        e.account_id = "acme-1".into();
        e.session_id = "s-3-late".into();
        e.received_at = BASE_MS + 62 * DAY_MS;
        e.prop_source = Some("web".into());
        b.push(e);
        // The merge: person 40 (old) and person 39 (new) both buy.
        for (person, n, amount) in [(pid(39), 39, 15.0), (pid(40), 40, 25.0)] {
            let mut e = b.ev(
                NS_TOUCAN,
                PROP_TOUCAN,
                "purchase",
                BASE_MS + 45 * DAY_MS + i64::from(n),
            );
            e.anonymous_id = format!("anon-{n}");
            e.user_id = format!("user-{n}");
            e.person_id = person;
            e.account_id = "acme-1".into();
            e.session_id = format!("s-{n}-merge");
            e.amount = Some(amount);
            e.prop_source = Some("web".into());
            b.push(e);
        }
        // Rows the defaults drop: bot, internal, denied, exempt, staging, another property.
        for (i, name) in ["signup", "purchase", "import_started", "workspace_created"]
            .into_iter()
            .enumerate()
        {
            let ts = BASE_MS + (20 + i64::try_from(i).unwrap()) * DAY_MS + 3_600_000;
            let make = |b: &mut Builder, tweak: &dyn Fn(&mut Ev)| {
                let mut e = b.ev(NS_TOUCAN, PROP_TOUCAN, name, ts);
                e.anonymous_id = "anon-5".into();
                e.user_id = "user-5".into();
                e.person_id = pid(5);
                e.account_id = "acme-3".into();
                e.session_id = format!("s-5-edge{i}");
                e.amount = Some(1000.0);
                e.prop_source = Some("web".into());
                tweak(&mut e);
                e
            };
            let bot = make(&mut b, &|e| e.is_bot = true);
            let internal = make(&mut b, &|e| e.is_internal = true);
            let denied = make(&mut b, &|e| e.consent = Consent::Denied);
            let exempt = make(&mut b, &|e| {
                e.consent = Consent::Exempt;
            });
            let staging = make(&mut b, &|e| e.environment = "staging".into());
            let other = make(&mut b, &|e| e.property_id = PROP_OTHER);
            for e in [bot, internal, denied, exempt, staging, other] {
                b.push(e);
            }
        }
    }

    exposures(&mut b);
    pinned(&mut b, &mut persons, &mut members, &mut links);
    funnels(&mut b);
    retention(&mut b);

    Fixture {
        events: b.events,
        persons,
        accounts,
        members,
        links,
        overrides: vec![(pid(40), pid(39)), (pid(104), pid(101))],
        company_links,
        companies,
        data_through_ms: DATA_THROUGH_MS,
    }
}

const EXPERIMENT_1: &str = "0190a5c0-0000-7000-8000-0000000000a1";
const EXPERIMENT_2: &str = "0190a5c0-0000-7000-8000-0000000000a2";

pub fn exposure_props(
    key: &str,
    id: &str,
    variation: (&str, u8),
    unit: (&str, &str),
    source: &str,
) -> String {
    format!(
        r#"{{"experiment_key":"{key}","experiment_id":"{id}","phase":"1","variation_key":"{}","variation_index":"{}","unit_type":"{}","unit_id":"{}","flag_key":"{}","hash_version":"1","sdk":"{source}-sdk","sdk_version":"1.0.0","source":"{source}"}}"#,
        variation.0,
        variation.1,
        unit.0,
        unit.1,
        key.to_lowercase().replace('-', "_"),
    )
}

/// The exposure events of the two experiments (kept for the experiment tests).
///
/// - `AB-1`, account unit: acme-1 control, acme-2 treatment, acme-3 treatment and later control
///   (a crossover), plus a staging and an internal exposure that must be dropped;
/// - `AB-2`, visitor unit: person 7 on two devices in two arms (`anon-7` control, `anon-7b`
///   treatment); visitor `anon-8` is exposed on the site (before the signup) and converts in the
///   app later (person 8, no cookie id).
fn exposures(b: &mut Builder) {
    let day = |d: i64, h: i64| BASE_MS + d * DAY_MS + h * 3_600_000 + 41;
    let add = |b: &mut Builder,
               ts: i64,
               props: String,
               anon: &str,
               person: Uuid,
               account: &str,
               tweak: &dyn Fn(&mut Ev)| {
        let mut e = b.ev(NS_TOUCAN, PROP_TOUCAN, "experiment_exposure", ts);
        e.anonymous_id = anon.to_owned();
        e.person_id = person;
        e.account_id = account.to_owned();
        e.raw_props = Some(props);
        tweak(&mut e);
        b.push(e);
    };
    let ab1 = |variation: (&str, u8), unit: &str| {
        exposure_props("AB-1", EXPERIMENT_1, variation, ("account", unit), "server")
    };
    add(
        b,
        day(14, 9),
        ab1(("control", 0), "acme-1"),
        "",
        pid(1),
        "acme-1",
        &|_| {},
    );
    add(
        b,
        day(14, 10),
        ab1(("treatment", 1), "acme-2"),
        "",
        pid(2),
        "acme-2",
        &|_| {},
    );
    add(
        b,
        day(15, 9),
        ab1(("treatment", 1), "acme-3"),
        "",
        pid(3),
        "acme-3",
        &|_| {},
    );
    add(
        b,
        day(25, 9),
        ab1(("control", 0), "acme-3"),
        "",
        pid(3),
        "acme-3",
        &|_| {},
    );
    add(
        b,
        day(14, 11),
        ab1(("treatment", 1), "acme-1"),
        "",
        pid(1),
        "acme-1",
        &|e| {
            e.environment = "staging".into();
        },
    );
    add(
        b,
        day(14, 12),
        ab1(("treatment", 1), "acme-1"),
        "",
        pid(1),
        "acme-1",
        &|e| {
            e.is_internal = true;
        },
    );
    let ab2 = |variation: (&str, u8), unit: &str, source: &str| {
        exposure_props("AB-2", EXPERIMENT_2, variation, ("visitor", unit), source)
    };
    add(
        b,
        day(16, 9),
        ab2(("control", 0), "anon-7", "browser"),
        "anon-7",
        pid(7),
        "",
        &|e| {
            e.source_web = true;
        },
    );
    add(
        b,
        day(16, 10),
        ab2(("treatment", 1), "anon-7b", "browser"),
        "anon-7b",
        pid(7),
        "",
        &|e| {
            e.source_web = true;
            e.device_type = "mobile".into();
        },
    );
    add(
        b,
        day(17, 9),
        ab2(("treatment", 1), "anon-8", "browser"),
        "anon-8",
        anon_pid(8),
        "",
        &|e| e.source_web = true,
    );
    // Visitor anon-8 converts later in the app, as person 8 without a cookie id.
    let mut e = b.ev(NS_TOUCAN, PROP_TOUCAN, "purchase", day(20, 9));
    e.user_id = "user-8".into();
    e.person_id = pid(8);
    e.session_id = "s-8-app".into();
    e.amount = Some(55.0);
    e.prop_source = Some("cli".into());
    b.push(e);
    add(
        b,
        day(17, 11),
        ab2(("control", 0), "v-1", "browser"),
        "v-1",
        anon_pid(101),
        "",
        &|e| e.source_web = true,
    );
}

/// The pinned dataset (namespace `pin`, property 3, week of Monday 2026-09-07). Everything the
/// golden tests pin by hand is here.
///
/// - persons A=101, B=102, C=103 and D=104, with D merged into A; accounts a1 (A, B) and a2 (C);
/// - signups: A Mon 10:00 (a1), B Mon 11:00 (a1), C Tue 09:00 (a2);
/// - purchases: A Tue 10:00:00.000 for 10 and again at the same millisecond for 20 (a1); B Mon of
///   week 2 12:00 for 5 (a1), delivered twice (one `uuid`); C Tue of week 2 09:00 for 30 (a2);
///   D Wed 08:00 for 1 (no account);
/// - dropped: a bot purchase of 7 (C, Wed), an internal purchase of 100 (A, Wed);
/// - pageviews: cookie visitor `pa` Wed, cookieless hash 9001 on Wed (twice) and Thu (once).
fn pinned(
    b: &mut Builder,
    persons: &mut Vec<Person>,
    members: &mut Vec<(String, String, Uuid)>,
    links: &mut Vec<Link>,
) {
    for (n, user, channel) in [
        (101, "pin-a", "search"),
        (102, "pin-b", "direct"),
        (103, "pin-c", "email"),
        (104, "pin-d", "social"),
    ] {
        persons.push(Person {
            namespace: NS_PIN.to_owned(),
            id: pid(n),
            user_id: user.to_owned(),
            first_touch_channel: channel.to_owned(),
            email_domain: "pin.example".to_owned(),
            deleted: n == 104,
        });
    }
    for (account, n) in [("a1", 101), ("a1", 102), ("a2", 103)] {
        members.push((NS_PIN.to_owned(), account.to_owned(), pid(n)));
    }
    for (anon, n) in [("pa", 101), ("pb", 102), ("pc", 103)] {
        links.push(Link {
            namespace: NS_PIN.to_owned(),
            anonymous_id: anon.to_owned(),
            anon_person_id: anon_pid(500 + n),
            person_id: pid(n),
        });
    }
    let at = |day: i64, hour: i64, minute: i64| {
        PIN_MONDAY_MS + day * DAY_MS + hour * 3_600_000 + minute * 60_000
    };
    // (event, person, anon, account, ts, amount)
    type PinRow<'a> = (&'a str, u128, &'a str, &'a str, i64, Option<f64>);
    let rows: Vec<PinRow<'_>> = vec![
        ("signup", 101, "pa", "a1", at(0, 10, 0), None),
        ("signup", 102, "pb", "a1", at(0, 11, 0), None),
        ("signup", 103, "pc", "a2", at(1, 9, 0), None),
        ("purchase", 101, "pa", "a1", at(1, 10, 0), Some(10.0)),
        ("purchase", 101, "pa", "a1", at(1, 10, 0), Some(20.0)),
        ("purchase", 102, "pb", "a1", at(7, 12, 0), Some(5.0)),
        ("purchase", 103, "pc", "a2", at(8, 9, 0), Some(30.0)),
        ("purchase", 104, "", "", at(2, 8, 0), Some(1.0)),
    ];
    let mut duplicate = None;
    for (event, person, anon, account, ts, amount) in rows {
        let mut e = b.ev(NS_PIN, PROP_PIN, event, ts);
        e.anonymous_id = anon.to_owned();
        e.user_id = format!("pin-{person}");
        e.person_id = pid(person);
        e.account_id = account.to_owned();
        e.session_id = format!("ps-{person}-{ts}");
        e.amount = amount;
        if event == "purchase" && person == 102 {
            duplicate = Some(e.clone());
        }
        b.push(e);
    }
    b.push(duplicate.expect("the duplicated purchase"));
    let mut bot = b.ev(NS_PIN, PROP_PIN, "purchase", at(2, 12, 0));
    bot.person_id = pid(103);
    bot.account_id = "a2".into();
    bot.anonymous_id = "pc".into();
    bot.amount = Some(7.0);
    bot.is_bot = true;
    b.push(bot);
    let mut internal = b.ev(NS_PIN, PROP_PIN, "purchase", at(2, 13, 0));
    internal.person_id = pid(101);
    internal.account_id = "a1".into();
    internal.anonymous_id = "pa".into();
    internal.amount = Some(100.0);
    internal.is_internal = true;
    b.push(internal);
    // Visitors.
    let mut view = b.ev(NS_PIN, PROP_PIN, "$pageview", at(2, 9, 0));
    view.anonymous_id = "pa".into();
    view.person_id = anon_pid(601);
    view.session_id = "pv-pa".into();
    b.push(view);
    for (day, hour, minute) in [(2, 10, 0), (2, 10, 5), (3, 10, 0)] {
        let mut view = b.ev(NS_PIN, PROP_PIN, "$pageview", at(day, hour, minute));
        view.cookieless = true;
        view.visitor_hash = 9001;
        view.person_id = anon_pid(602 + 1000 * u128::try_from(day).unwrap());
        view.session_id = format!("pv-h-{day}");
        b.push(view);
    }
}

/// A fresh event of the hand-written funnel and retention datasets.
#[allow(clippy::too_many_arguments)]
fn hand(
    b: &mut Builder,
    ns: &str,
    prop: u16,
    event: &str,
    ts: i64,
    person: Uuid,
    account: &str,
    anon: &str,
    country: &str,
) -> Ev {
    let mut e = b.ev(ns, prop, event, ts);
    e.person_id = person;
    e.user_id = format!("{ns}-{person}");
    e.account_id = account.to_owned();
    e.anonymous_id = anon.to_owned();
    e.country = country.to_owned();
    e.session_id = format!("{ns}-s-{}", b.next_id);
    e
}

/// Minutes after Monday 2026-09-07 00:00 UTC.
pub fn fun_min(day: i64, hour: i64, minute: i64) -> i64 {
    PIN_MONDAY_MS + day * DAY_MS + hour * 3_600_000 + minute * 60_000
}

/// The funnel dataset (namespace `fun`, property 4): steps `view`, `signup`, `purchase`, a window
/// of 60 minutes and an entry range of Monday and Tuesday (2026-09-07 to 2026-09-09). Every
/// person is `fp(n)`; account `fN` unless said; times are Monday 10:00 plus minutes unless said.
///
/// | person | events | ordered | strict | any order |
/// |---|---|---|---|---|
/// | 1 DE | view 0, signup 10, purchase 50 | 3 | 3 | 3 |
/// | 2 DE | view 0, signup 10, purchase 60 (exactly the window) | 2 | 2 | 2 |
/// | 3 FR | view 0, click 5, signup 10, purchase 20 | 3 | 1 | 3 |
/// | 4 FR | signup 0, purchase 5 (no view) | 0 | 0 | 0 |
/// | 5 FR | view 0 | 1 | 1 | 1 |
/// | 6 DE | view 0, purchase 10, signup 20 (wrong order) | 2 | 1 | 3 |
/// | 7 US | view, signup, purchase in one millisecond | 3 | 3 | 3 |
/// | 8 US | view 0, view 300, signup 310, purchase 320 (second attempt) | 3 | 3 | 1 |
/// | 9 DE | view 0, signup 61 | 1 | 1 | 1 |
/// | 10 DE | signup Monday 09:00; view Sunday 23:00 and Wednesday 12:00 (outside the range) | 0 | 0 | 0 |
/// | 11 FR | view Tuesday 23:30, signup and purchase on Wednesday after midnight | 3 | 3 | 3 |
/// | 12 US | view 0, signup 10 with `exempt` consent, purchase 20 | 1 | 1 | 1 |
/// | 13 US | view `denied`, signup 10, purchase 20 | 0 | 0 | 0 |
/// | 14 DE | bot view, internal signup | 0 | 0 | 0 |
/// | 16 US | view 0, signup 10 delivered twice (one `uuid`), purchase 20 | 3 | 3 | 3 |
/// | 17, 18 DE | account `fx`: person 17 views 0; person 18 signs up 10, buys 20 | 1, 0 | 1, 0 | 1, 0 |
/// | visitor `fw-1` | anonymous view (an anonymous person), then person 19 signs up 10 and buys 20 with the same cookie | | | |
///
/// Users (resolved persons), steps 1 to 3 reached: ordered 13, 8, 6; strict 13, 6, 5; any order
/// 13, 7, 6. Accounts, ordered: 12, 9, 7. Visitors, ordered: 13, 9, 7.
#[allow(clippy::too_many_lines)]
fn funnels(b: &mut Builder) {
    let (ns, prop) = (NS_FUN, PROP_FUN);
    let fp = |n: u128| pid(200 + n);
    let acc = |n: u128| format!("f{n}");
    let add =
        |b: &mut Builder, n: u128, event: &str, ts: i64, country: &str, tweak: &dyn Fn(&mut Ev)| {
            let mut e = hand(b, ns, prop, event, ts, fp(n), &acc(n), "", country);
            tweak(&mut e);
            b.push(e);
        };
    let plain: &dyn Fn(&mut Ev) = &|_| {};
    let m = |minutes: i64| fun_min(0, 10, 0) + minutes * 60_000;
    for (n, country, events) in [
        (1, "DE", vec![("view", 0), ("signup", 10), ("purchase", 50)]),
        (2, "DE", vec![("view", 0), ("signup", 10), ("purchase", 60)]),
        (
            3,
            "FR",
            vec![("view", 0), ("click", 5), ("signup", 10), ("purchase", 20)],
        ),
        (4, "FR", vec![("signup", 0), ("purchase", 5)]),
        (5, "FR", vec![("view", 0)]),
        (6, "DE", vec![("view", 0), ("purchase", 10), ("signup", 20)]),
        (
            8,
            "US",
            vec![
                ("view", 0),
                ("view", 300),
                ("signup", 310),
                ("purchase", 320),
            ],
        ),
        (9, "DE", vec![("view", 0), ("signup", 61)]),
    ] {
        for (event, minutes) in events {
            add(b, n, event, m(minutes), country, plain);
        }
    }
    for event in ["view", "signup", "purchase"] {
        add(b, 7, event, m(0), "US", plain);
    }
    add(b, 10, "signup", fun_min(0, 9, 0), "DE", plain);
    add(b, 10, "view", fun_min(-1, 23, 0), "DE", plain);
    add(b, 10, "view", fun_min(2, 12, 0), "DE", plain);
    add(b, 11, "view", fun_min(1, 23, 30), "FR", plain);
    add(b, 11, "signup", fun_min(2, 0, 0), "FR", plain);
    add(b, 11, "purchase", fun_min(2, 0, 20), "FR", plain);
    add(b, 12, "view", m(0), "US", plain);
    add(b, 12, "signup", m(10), "US", &|e| {
        e.consent = Consent::Exempt;
    });
    add(b, 12, "purchase", m(20), "US", plain);
    add(b, 13, "view", m(0), "US", &|e| e.consent = Consent::Denied);
    add(b, 13, "signup", m(10), "US", plain);
    add(b, 13, "purchase", m(20), "US", plain);
    add(b, 14, "view", m(0), "DE", &|e| e.is_bot = true);
    add(b, 14, "signup", m(10), "DE", &|e| e.is_internal = true);
    add(b, 16, "view", m(0), "US", plain);
    let mut signup = hand(b, ns, prop, "signup", m(10), fp(16), &acc(16), "", "US");
    signup.session_id = "fun-s-16".into();
    let duplicate = signup.clone();
    b.push(signup);
    b.push(duplicate);
    add(b, 16, "purchase", m(20), "US", plain);
    // Two people of one account.
    for (n, event, minutes, country) in [
        (17, "view", 0, "DE"),
        (18, "signup", 10, "DE"),
        (18, "purchase", 20, "DE"),
    ] {
        let mut e = hand(b, ns, prop, event, m(minutes), fp(n), "fx", "", country);
        e.session_id = format!("fun-s-fx-{n}-{minutes}");
        b.push(e);
    }
    // A visitor whose cookie stays the same while the person changes.
    let anonymous = anon_pid(901);
    let mut e = hand(b, ns, prop, "view", m(0), anonymous, "", "fw-1", "FR");
    // An anonymous event carries no user id (`hand` gives every event one): DT3b would otherwise
    // link the cookie to this made-up user first and keep it there (rule 2).
    e.user_id.clear();
    e.source_web = true;
    b.push(e);
    for (event, minutes) in [("signup", 10), ("purchase", 20)] {
        let e = hand(b, ns, prop, event, m(minutes), fp(19), "f19", "fw-1", "FR");
        b.push(e);
    }
}

/// The retention dataset (namespace `ret`, property 5): cohort event `account_created`, return
/// event `login`, Monday weeks. W0 is Monday 2026-08-31, W1 2026-09-07, W2 09-14, W3 09-21.
///
/// | person | cohort event | logins |
/// |---|---|---|
/// | 1 DE | W0 Tue | W0 Thu, W1 Mon, W3 Wed |
/// | 2 FR | W0 Wed | W1 Tue, W2 Wed |
/// | 3 DE | W0 Fri | none |
/// | 4 DE | W1 Mon | W1 Tue, W2 Tue |
/// | 5 FR | W1 Thu | W3 Mon |
/// | 6 FR | W1 Fri 23:30 | W2 Mon 00:30 |
/// | 7 | W-1 (08-26) and again W1 | W1 Wed (not a cohort member: the first event is before the range) |
/// | 8 | W0 with `denied` consent | W1 |
/// | 9 DE | W0 Mon 10:00 | W0 Mon 00:00 (before the cohort event), W2 Thu |
/// | 10 DE | W1 Wed | W2 Mon with `exempt` consent |
///
/// Cohort W0 = persons 1, 2, 3, 9 (size 4); cohort W1 = 4, 5, 6, 10 (size 4).
fn retention(b: &mut Builder) {
    let (ns, prop) = (NS_RET, PROP_RET);
    let rp = |n: u128| pid(300 + n);
    let acc = |n: u128| format!("r{n}");
    let w = |week: i64, day: i64, hour: i64, minute: i64| {
        PIN_MONDAY_MS + (week - 1) * 7 * DAY_MS + day * DAY_MS + hour * 3_600_000 + minute * 60_000
    };
    let rows: Vec<(u128, &str, i64, &str, Consent)> = vec![
        (1, "account_created", w(0, 1, 9, 0), "DE", Consent::Granted),
        (1, "login", w(0, 3, 9, 0), "DE", Consent::Granted),
        (1, "login", w(1, 0, 9, 0), "DE", Consent::Granted),
        (1, "login", w(3, 2, 9, 0), "DE", Consent::Granted),
        (2, "account_created", w(0, 2, 9, 0), "FR", Consent::Granted),
        (2, "login", w(1, 1, 9, 0), "FR", Consent::Granted),
        (2, "login", w(2, 2, 9, 0), "FR", Consent::Granted),
        (3, "account_created", w(0, 4, 9, 0), "DE", Consent::Granted),
        (4, "account_created", w(1, 0, 9, 0), "DE", Consent::Granted),
        (4, "login", w(1, 1, 9, 0), "DE", Consent::Granted),
        (4, "login", w(2, 1, 9, 0), "DE", Consent::Granted),
        (5, "account_created", w(1, 3, 9, 0), "FR", Consent::Granted),
        (5, "login", w(3, 0, 9, 0), "FR", Consent::Granted),
        (
            6,
            "account_created",
            w(1, 4, 23, 30),
            "FR",
            Consent::Granted,
        ),
        (6, "login", w(2, 0, 0, 30), "FR", Consent::Granted),
        (7, "account_created", w(0, -5, 9, 0), "DE", Consent::Granted),
        (7, "account_created", w(1, 0, 9, 0), "DE", Consent::Granted),
        (7, "login", w(1, 2, 9, 0), "DE", Consent::Granted),
        (8, "account_created", w(0, 2, 9, 0), "DE", Consent::Denied),
        (8, "login", w(1, 0, 9, 0), "DE", Consent::Granted),
        (9, "account_created", w(0, 0, 10, 0), "DE", Consent::Granted),
        (9, "login", w(0, 0, 0, 0), "DE", Consent::Granted),
        (9, "login", w(2, 3, 9, 0), "DE", Consent::Granted),
        (10, "account_created", w(1, 2, 9, 0), "DE", Consent::Granted),
        (10, "login", w(2, 0, 9, 0), "DE", Consent::Exempt),
    ];
    for (n, event, ts, country, consent) in rows {
        let mut e = hand(b, ns, prop, event, ts, rp(n), &acc(n), "", country);
        e.consent = consent;
        b.push(e);
    }
}

// ----------------------------------------------------------------------------------------------
// Loading into ClickHouse.

pub struct Env {
    pub ch: TestClickHouse,
    pub handle: ClickHouse,
    pub dbs: Databases,
}

impl Env {
    /// A bare event for tests that build their own rows.
    pub fn bare_event(n: u128, namespace: &str, property_id: u16, event: &str, ts: i64) -> Ev {
        Builder {
            events: Vec::new(),
            next_id: 0x1000 + n,
        }
        .ev(namespace, property_id, event, ts)
    }

    /// The migrated, prefixed databases, or `None` when ClickHouse is not configured (the test
    /// skips locally and fails under `CI`).
    pub async fn new(name: &str) -> Option<Self> {
        let ch = TestClickHouse::require(name)?;
        ch.ensure_dict_user().await;
        let dbs = ch.databases(&["analytics", "dim", "revenue_api"]);
        let handle = ch.handle(dbs.clone());
        let migrations: Vec<Migration> = SCHEMA
            .migrations
            .iter()
            .map(|m| Migration {
                version: m.version,
                name: m.name,
                sql: m.sql,
            })
            .collect();
        let migrations: &'static [Migration] = Box::leak(migrations.into_boxed_slice());
        let spec = SchemaSpec {
            owner: SCHEMA.owner,
            databases: SCHEMA.databases,
            ledger_database: SCHEMA.ledger_database,
            migrations,
        };
        run(&handle, &spec, handle.databases(), &ch.lock())
            .await
            .unwrap();
        Some(Self { ch, handle, dbs })
    }

    pub fn analytics(&self) -> String {
        self.dbs.get("analytics").unwrap().to_owned()
    }

    pub fn dim(&self) -> String {
        self.dbs.get("dim").unwrap().to_owned()
    }

    /// The prefixed `revenue_api` database (created by the revenue tests only).
    pub fn revenue_api(&self) -> String {
        self.dbs.get("revenue_api").unwrap().to_owned()
    }

    pub fn compile_dbs(&self) -> wrapt_analytics::compile::Dbs {
        wrapt_analytics::compile::Dbs::from_handle(&self.handle).unwrap()
    }

    async fn run(&self, sql: &str) {
        self.handle.execute(sql).await.unwrap();
    }

    /// Inserts event rows (JSON travels as text).
    pub async fn insert_events(&self, events: &[Ev]) {
        let client: Client = self.handle.insert_client().with_database(self.analytics());
        let mut insert = client.insert::<EventRow>("events").await.unwrap();
        for ev in events {
            insert.write(&to_row(ev)).await.unwrap();
        }
        insert.end().await.unwrap();
    }

    /// Inserts every table of the fixture and reloads the dictionaries.
    pub async fn load(&self, fx: &Fixture) {
        let a = self.analytics();
        let d = self.dim();
        // A second row with a known `uuid` goes in a second insert (a second part) and merges
        // are stopped, so both rows stay visible to the query: within one insert block, or after
        // a merge, ReplacingMergeTree would already have collapsed them.
        self.run(&format!("SYSTEM STOP MERGES {a}.events")).await;
        let mut seen = std::collections::BTreeSet::new();
        let (first, repeats): (Vec<Ev>, Vec<Ev>) = fx
            .events
            .iter()
            .cloned()
            .partition(|ev| seen.insert(ev.uuid));
        self.insert_events(&first).await;
        self.insert_events(&repeats).await;

        insert_values(
            &self.handle,
            &format!(
                "{a}.persons (namespace, person_id, user_id, properties, email_domain, \
                 email_sha256, email_hmac, first_seen, first_touch_channel, first_touch_source, \
                 first_touch_campaign, version, is_deleted)"
            ),
            fx.persons.iter().map(|p| {
                format!(
                    "('{}', '{}', '{}', '{{}}', '{}', repeat('0', 64), repeat('0', 64), \
                     fromUnixTimestamp64Milli({}), '{}', 'src', 'camp', 1, {})",
                    p.namespace,
                    p.id,
                    p.user_id,
                    p.email_domain,
                    BASE_MS,
                    p.first_touch_channel,
                    u8::from(p.deleted)
                )
            }),
        )
        .await;
        insert_values(
            &self.handle,
            &format!(
                "{a}.accounts (namespace, account_id, name, properties, created_at, version, is_deleted)"
            ),
            fx.accounts.iter().map(|acc| {
                format!(
                    "('{}', '{}', '{}', '{{\"plan\":\"{}\"}}', fromUnixTimestamp64Milli({}), 1, 0)",
                    acc.namespace, acc.id, acc.name, acc.plan, acc.created_at
                )
            }),
        )
        .await;
        insert_values(
            &self.handle,
            &format!(
                "{a}.account_members (namespace, account_id, person_id, first_seen, last_seen, version, is_deleted)"
            ),
            fx.members.iter().map(|(ns, account, person)| {
                format!(
                    "('{ns}', '{account}', '{person}', fromUnixTimestamp64Milli({BASE_MS}), \
                     fromUnixTimestamp64Milli({BASE_MS}), 1, 0)"
                )
            }),
        )
        .await;
        insert_values(
            &self.handle,
            &format!(
                "{a}.identity_links (namespace, anonymous_id, anon_person_id, person_id, first_seen, version, is_deleted)"
            ),
            fx.links.iter().map(|l| {
                format!(
                    "('{}', '{}', '{}', '{}', fromUnixTimestamp64Milli({BASE_MS}), 1, 0)",
                    l.namespace, l.anonymous_id, l.anon_person_id, l.person_id
                )
            }),
        )
        .await;
        insert_values(
            &self.handle,
            &format!("{a}.person_overrides (old_person_id, person_id, version, is_deleted)"),
            fx.overrides
                .iter()
                .map(|(old, new)| format!("('{old}', '{new}', 1, 0)")),
        )
        .await;
        load_company_dims(&self.handle, &d, fx).await;
        self.run(&format!(
            "SYSTEM RELOAD DICTIONARY {a}.person_overrides_dict"
        ))
        .await;
        self.run(&format!(
            "SYSTEM RELOAD DICTIONARY {d}.account_company_dict"
        ))
        .await;
    }
}

/// Inserts the CRM-owned company rows (`dim` database `d`): not derived by any DT3b job, so the
/// DT3b integration test loads them the same way into both worlds.
pub async fn load_company_dims(handle: &ClickHouse, d: &str, fx: &Fixture) {
    insert_values(
        handle,
        &format!(
            "{d}.account_company (property_id, namespace, account_id, company_id, company_key, version, is_deleted)"
        ),
        fx.company_links.iter().map(|l| {
            format!(
                "({}, '{}', '{}', '{}', '{}', 1, 0)",
                l.property_id, l.namespace, l.account_id, l.company_id, l.company_key
            )
        }),
    )
    .await;
    insert_values(
        handle,
        &format!(
            "{d}.crm_company_firmographics (company_id, org_size, employee_range, industry, hq_country, \
             source_kind, observed_at, updated_at, is_deleted)"
        ),
        fx.companies.iter().map(|c| {
            format!(
                "('{}', '{}', '11-50', '{}', 'DE', 'fixture', fromUnixTimestamp64Milli({BASE_MS}), \
                 fromUnixTimestamp64Milli({BASE_MS}), 0)",
                c.id, c.org_size, c.industry
            )
        }),
    )
    .await;
}

/// Inserts all rows of one empty table in one statement: ClickHouse writes a part per `INSERT`,
/// so a statement per row took 36 ms a row, 13 of a test's 15 seconds. The rows must have
/// different sorting keys, because a `ReplacingMergeTree` keeps one row a key within a statement.
pub async fn insert_values(handle: &ClickHouse, into: &str, rows: impl Iterator<Item = String>) {
    let rows: Vec<String> = rows.collect();
    if rows.is_empty() {
        return;
    }
    handle
        .execute(&format!("INSERT INTO {into} VALUES {}", rows.join(", ")))
        .await
        .unwrap();
    let table = into.split_whitespace().next().unwrap();
    let kept: u64 = handle
        .client()
        .query_raw(&format!("SELECT count() FROM {table}"))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(kept, rows.len() as u64, "two rows of {table} share a key");
}

pub fn to_row(ev: &Ev) -> EventRow {
    let properties = ev.raw_props.clone().unwrap_or_else(|| {
        let mut parts = Vec::new();
        if let Some(amount) = ev.amount {
            parts.push(format!("\"amount\":{amount}"));
        }
        if let Some(source) = &ev.prop_source {
            parts.push(format!("\"source\":\"{source}\""));
        }
        format!("{{{}}}", parts.join(","))
    });
    let country = ev.country.as_bytes();
    EventRow {
        uuid: ev.uuid,
        property_id: ev.property_id,
        namespace: ev.namespace.clone(),
        event: ev.event.clone(),
        timestamp: ev.ts,
        received_at: ev.received_at,
        batch_id: Uuid::from_u128(0x99),
        source: if ev.source_web {
            SOURCE_WEB
        } else {
            SOURCE_APP
        },
        environment: ev.environment.clone(),
        anonymous_id: ev.anonymous_id.clone(),
        user_id: ev.user_id.clone(),
        person_id: ev.person_id,
        account_id: ev.account_id.clone(),
        session_id: ev.session_id.clone(),
        visitor_hash: ev.visitor_hash,
        id_mode: if ev.cookieless {
            ID_MODE_COOKIELESS
        } else if ev.anonymous_id.is_empty() {
            ID_MODE_SERVER
        } else {
            ID_MODE_COOKIE
        },
        consent_analytics: ev.consent.code(),
        consent_ad_storage: CONSENT_DENIED,
        consent_ad_user_data: CONSENT_DENIED,
        consent_ad_personalization: CONSENT_UNKNOWN,
        host: "app.example".into(),
        path: ev.path.clone(),
        url_query: String::new(),
        referrer: String::new(),
        referrer_domain: String::new(),
        referrer_class: String::new(),
        utm_source: ev.utm.0.clone(),
        utm_medium: ev.utm.1.clone(),
        utm_campaign: ev.utm.2.clone(),
        utm_term: String::new(),
        utm_content: String::new(),
        click_id_type: String::new(),
        click_id: String::new(),
        country: [country[0], country[1]],
        region: String::new(),
        city: String::new(),
        asn: 0,
        browser: "Firefox".into(),
        browser_version: "140".into(),
        os: "Linux".into(),
        device_type: ev.device_type.clone(),
        screen_width: 1440,
        locale: "en".into(),
        app_version: "1.0.0".into(),
        lib: "fixture".into(),
        lib_version: "1".into(),
        is_bot: u8::from(ev.is_bot),
        bot_reason: String::new(),
        is_internal: u8::from(ev.is_internal),
        schema_status: SCHEMA_PLANNED,
        schema_reason: String::new(),
        properties,
    }
}
