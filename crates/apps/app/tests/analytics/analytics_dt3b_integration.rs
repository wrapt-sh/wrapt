//! DT3b integration of DT4 (plan DT4 B9; dependency-map rule 5).
//!
//! The golden fixture (`crates/modules/analytics/impl/tests/golden/fixture.rs`) inserts the
//! identity tables (`persons`, `identity_links`, `person_overrides`, `accounts`,
//! `account_members`) straight into ClickHouse. This test checks that DT4's metric, funnel,
//! retention and `compile_unit_values` results do not depend on that shortcut: the same events go
//! through DT3b's real identity job (`run_identity`) and session job (`run_sessions`), and the
//! results on the derived tables must equal the results on the directly inserted ones.
//!
//! Two worlds are built from one derived fixture:
//!
//! * **direct** (`Env::load`): the events, plus identity rows inserted directly;
//! * **derived** (`analytics_world`): the same events, the raw `$identify`, `$alias` and
//!   `$groupidentify` calls and the `identify_pii_queue` rows, with the identity rows written by
//!   `run_identity`.
//!
//! `derive` rewrites the golden fixture the way the ingestion edge and DT3b would have produced
//! it (see its documentation for the differences); the direct world is loaded from the rewritten
//! fixture, so any remaining difference is a difference between DT3b's output and what DT4 reads.
//!
//! Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*` (each test skips without
//! them and fails under `CI`); no object store is needed.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_lines,
    clippy::too_many_arguments,
    clippy::needless_pass_by_value,
    clippy::similar_names
)]

use crate::support;

#[path = "../../../../modules/analytics/impl/tests/golden/fixture.rs"]
mod fixture;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::{Value, json};
use support::analytics_world::{World, world_in_memory};
use uuid::Uuid;
use wrapt_analytics::compile::funnel::{FunnelInput, FunnelRow, compile_funnel, shape_funnel};
use wrapt_analytics::compile::metric::{MetricInput, MetricRow, compile_metric};
use wrapt_analytics::compile::retention::{
    RetentionInput, RetentionRow, ReturnSelector, compile_retention, shape_retention,
};
use wrapt_analytics::compile::unit_values::{
    UnitValueRow, UnitValuesInput, compile_unit_values, raw_exposure_source,
};
use wrapt_analytics::compile::{Compiled, Dbs, exec_rows};
use wrapt_analytics::{IdentityDeps, run_identity, run_sessions};
use wrapt_analytics_api::{
    EventSelector, Filter, FilterOp, FunnelQuery, Grain, MetricSpec, RetentionQuery, SpecDuration,
    TimeRange, UnitType, Window, WindowFrom,
};
use wrapt_analytics_ingest::ids::{
    person_id_for_anonymous, person_id_for_cookieless, person_id_for_user,
};
use wrapt_analytics_ingest::rows::{EventRow, IdentifyPiiRow};
use wrapt_clickhouse::ClickHouse;
use wrapt_core::{Ctx, Timestamp};

use fixture::{
    BASE_MS, DATA_THROUGH_MS, DAY_MS, Env, Ev, Fixture, Link, NS_FUN, NS_PIN, NS_QUINCE, NS_RET,
    NS_TOUCAN, PROP_TOUCAN, Person, build, load_company_dims, pid, to_row,
};

// ---------------------------------------------------------------------------------------------
// The derived fixture.

/// The golden fixture as the edge and DT3b would have produced it, and the raw inputs of DT3b.
struct Derived {
    /// The events (edge-stamped person ids, plus the identity calls) and the identity rows the
    /// direct world inserts.
    fx: Fixture,
    /// The traits DT3b reads from `identify_pii_queue`.
    pii: Vec<IdentifyPiiRow>,
}

impl Derived {
    /// Readable names of the person ids in the fixture (for failure messages).
    fn names(&self) -> BTreeMap<Uuid, String> {
        let mut names = BTreeMap::new();
        for p in &self.fx.persons {
            names.insert(p.id, format!("user {}", p.user_id));
        }
        for l in &self.fx.links {
            names.insert(l.anon_person_id, format!("anon {}", l.anonymous_id));
        }
        names
    }
}

fn date_of(ms: i64) -> jiff::civil::Date {
    jiff::Timestamp::from_millisecond(ms)
        .unwrap()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date()
}

/// The experiment of the extra user-unit exposures this test adds (the golden fixture has none).
const AB5: &str = "AB-5";
const AB5_ID: &str = "0190a5c0-0000-7000-8000-0000000000a5";

/// Adds the user-unit exposures of `AB-5`: the unit id is the user id, which DT4 maps to a
/// person through `persons`, so the derived `persons` table matters here. User 39 and the merged
/// user 40 are exposed to different arms: one person, a crossover.
fn add_user_exposures(fx: &mut Fixture) {
    for (n, user, variation, day) in [
        (1_u128, "user-1", ("control", 0_u8), 14_i64),
        (2, "user-2", ("treatment", 1), 14),
        (3, "user-3", ("treatment", 1), 15),
        (9, "user-9", ("control", 0), 15),
        (10, "user-10", ("treatment", 1), 16),
        (39, "user-39", ("control", 0), 17),
        (40, "user-40", ("treatment", 1), 17),
    ] {
        let ts = BASE_MS + day * DAY_MS + 9 * 3_600_000 + 41;
        let mut e = Env::bare_event(900 + n, NS_TOUCAN, PROP_TOUCAN, "experiment_exposure", ts);
        e.user_id = user.to_owned();
        e.person_id = pid(n);
        e.raw_props = Some(fixture::exposure_props(
            AB5,
            AB5_ID,
            variation,
            ("user", user),
            "server",
        ));
        fx.events.push(e);
    }
}

/// The UTM parameters (medium, source, campaign) that give a golden first-touch name its channel
/// under the default rules; none for `direct`.
fn utm_of(name: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match name {
        "search" => Some(("cpc", "search.example", "camp-search")),
        "email" => Some(("email", "mail.example", "camp-email")),
        "social" => Some(("social", "social.example", "camp-social")),
        _ => None,
    }
}

/// The channel the default rules (version 1) give those UTM parameters.
fn touch_of(name: &str) -> &'static str {
    match name {
        "search" => "Paid Search",
        "email" => "Email",
        "social" => "Organic Social",
        _ => "Direct",
    }
}

/// Rewrites `orig` into what ingestion and DT3b produce, and lists DT3b's raw inputs.
///
/// Differences from the golden fixture, each one a place where its directly inserted rows do not
/// match what the real pipeline writes:
///
/// * **Person ids** are the deterministic ids of ingestion (`person_id_for_user`,
///   `person_id_for_anonymous`, `person_id_for_cookieless` per day), not `pid(n)`: an event with
///   a `user_id` is stamped with that user's person; else one with an anonymous id with the
///   anonymous person; else a cookie-less one with the per-day person of its hash. A server event
///   that carries neither id (golden exposures) gets the `user_id` of its person.
/// * **Anonymous links** produce overrides: DT3b writes `person_overrides` for every
///   `anonymous person -> user` link (`push.rs`), the golden fixture only wrote the links, so an
///   identified visitor's earlier anonymous events stayed a separate person.
/// * **Merges** (`fx.overrides`) are rule 6 merges of an email-only person, the only merge DT3b
///   knows: the old person's events carry the user id `email:<user>@<namespace>.example` and a
///   `$alias` call merges it into the canonical user.
/// * **Identity calls** are raw events: one `$identify` per user and per anonymous id that was
///   seen with a user, the `$alias` of each merge and one `$groupidentify` per account member.
/// * **Traits**: one `identify_pii_queue` row per person with an email domain.
fn derive(orig: &Fixture) -> Derived {
    // The user id of each golden person.
    let mut user_of: BTreeMap<Uuid, String> = BTreeMap::new();
    for e in &orig.events {
        if !e.user_id.is_empty() && !e.person_id.is_nil() {
            user_of
                .entry(e.person_id)
                .or_insert_with(|| e.user_id.clone());
        }
    }
    for p in &orig.persons {
        user_of.entry(p.id).or_insert_with(|| p.user_id.clone());
    }
    let namespace_of: BTreeMap<Uuid, String> = orig
        .persons
        .iter()
        .map(|p| (p.id, p.namespace.clone()))
        .collect();

    // Merged persons become email-only persons.
    let mut rename: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut merges: Vec<(String, String, String)> = Vec::new();
    for (old, new) in &orig.overrides {
        let ns = namespace_of[old].clone();
        let (old_user, new_user) = (user_of[old].clone(), user_of[new].clone());
        let email = format!("email:{old_user}@{ns}.example");
        rename.insert((ns.clone(), old_user), email.clone());
        merges.push((ns, email, new_user));
    }
    let renamed = |ns: &str, user: &str| {
        rename
            .get(&(ns.to_owned(), user.to_owned()))
            .cloned()
            .unwrap_or_else(|| user.to_owned())
    };

    // The golden first-touch channel of each surviving person, and of each merged one through
    // its target. The golden names ("search") are not channel names, so the events of a person
    // carry the UTM parameters that the default channel rules classify as `touch_of(..)`; the
    // direct world's persons carry that classified name, and the sessions job plus the identity
    // push must derive the same values from the events.
    let golden_channel: BTreeMap<Uuid, String> = orig
        .persons
        .iter()
        .map(|p| (p.id, p.first_touch_channel.clone()))
        .collect();
    let touch_person = |id: Uuid| -> Option<&String> {
        // An anonymous person belongs to the person its link names.
        let id = orig
            .links
            .iter()
            .find(|l| l.anon_person_id == id)
            .map_or(id, |l| l.person_id);
        let canonical = orig
            .overrides
            .iter()
            .find(|(old, _)| *old == id)
            .map_or(id, |(_, new)| *new);
        golden_channel.get(&canonical)
    };

    // The events, with edge-stamped ids.
    let mut events = Vec::new();
    // (namespace, property, user) and (namespace, property, anonymous id, user).
    let mut users: BTreeMap<(String, String), u16> = BTreeMap::new();
    let mut pairs: BTreeMap<(String, String, String), u16> = BTreeMap::new();
    for e in &orig.events {
        let mut e = e.clone();
        let ns = e.namespace.clone();
        let touch = touch_person(e.person_id).cloned();
        if let Some(name) = &touch
            && let Some((medium, source, campaign)) = utm_of(name)
        {
            e.utm = (source.to_owned(), medium.to_owned(), campaign.to_owned());
        }
        let user = if !e.user_id.is_empty() {
            Some(e.user_id.clone())
        } else if e.anonymous_id.is_empty() && !e.cookieless {
            user_of.get(&e.person_id).cloned()
        } else {
            None
        };
        let linked_user = user
            .clone()
            .or_else(|| user_of.get(&e.person_id).cloned())
            .map(|u| renamed(&ns, &u));
        let user = user.map(|u| renamed(&ns, &u));
        e.person_id = if let Some(u) = &user {
            person_id_for_user(&ns, u)
        } else if !e.anonymous_id.is_empty() {
            person_id_for_anonymous(&ns, &e.anonymous_id)
        } else if e.cookieless {
            person_id_for_cookieless(e.property_id, date_of(e.ts), e.visitor_hash)
        } else {
            e.person_id
        };
        if let Some(u) = user {
            users
                .entry((ns.clone(), u.clone()))
                .or_insert(e.property_id);
            e.user_id = u;
        }
        if !e.anonymous_id.is_empty()
            && let Some(u) = linked_user
        {
            pairs
                .entry((ns, e.anonymous_id.clone(), u))
                .or_insert(e.property_id);
        }
        events.push(e);
    }

    // The raw identity calls, before everything else.
    let early = BASE_MS - 60 * DAY_MS;
    let mut n = 500_000_u128;
    let mut call = |ns: &str, prop: u16, event: &str, ts: i64| {
        n += 1;
        Env::bare_event(n, ns, prop, event, ts)
    };
    let mut calls = Vec::new();
    for ((ns, user), prop) in &users {
        let mut e = call(ns, *prop, "$identify", early);
        e.user_id.clone_from(user);
        calls.push(e);
    }
    for ((ns, anon, user), prop) in &pairs {
        let mut e = call(ns, *prop, "$identify", early + 1);
        e.anonymous_id.clone_from(anon);
        e.user_id.clone_from(user);
        calls.push(e);
    }
    for (ns, email, new_user) in &merges {
        let prop = users[&(ns.clone(), email.clone())];
        let mut e = call(ns, prop, "$alias", early + 2);
        e.anonymous_id.clone_from(email);
        e.user_id.clone_from(new_user);
        calls.push(e);
    }
    let account_by_key: BTreeMap<(String, String), &fixture::Account> = orig
        .accounts
        .iter()
        .map(|a| ((a.namespace.clone(), a.id.clone()), a))
        .collect();
    for (ns, account, person) in &orig.members {
        let a = account_by_key[&(ns.clone(), account.clone())];
        let prop = orig.property_ids(ns)[0];
        let mut e = call(ns, prop, "$groupidentify", a.created_at);
        e.user_id = renamed(ns, &user_of[person]);
        e.account_id.clone_from(account);
        e.raw_props = Some(
            json!({"traits": {"name": a.name, "plan": a.plan}, "group_id": account}).to_string(),
        );
        calls.push(e);
    }
    events.extend(calls);

    // Traits, and the identity rows the direct world inserts.
    let mut pii = Vec::new();
    let mut persons = Vec::new();
    let golden: BTreeMap<(String, String), &Person> = orig
        .persons
        .iter()
        .filter(|p| !p.deleted)
        .map(|p| ((p.namespace.clone(), user_of[&p.id].clone()), p))
        .collect();
    for (i, ((ns, user), _)) in users.iter().enumerate() {
        let g = golden.get(&(ns.clone(), user.clone()));
        let id = person_id_for_user(ns, user);
        if let Some(g) = g {
            pii.push(IdentifyPiiRow {
                namespace: ns.clone(),
                person_id: id,
                user_id: user.clone(),
                anonymous_id: String::new(),
                traits: json!({"email": format!("{user}@{}", g.email_domain)}).to_string(),
                received_at: early,
                uuid: Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_0000 + i as u128),
                batch_id: Uuid::from_u128(0x99),
            });
        }
        persons.push(Person {
            namespace: ns.clone(),
            id,
            user_id: user.clone(),
            first_touch_channel: g
                .map(|g| touch_of(&g.first_touch_channel).to_owned())
                .unwrap_or_default(),
            email_domain: g.map(|g| g.email_domain.clone()).unwrap_or_default(),
            deleted: false,
        });
    }

    let canonical = |ns: &str, user: &str| {
        merges
            .iter()
            .find(|(n, email, _)| n == ns && email == user)
            .map_or_else(
                || person_id_for_user(ns, user),
                |(_, _, new)| person_id_for_user(ns, new),
            )
    };
    let mut links = Vec::new();
    let mut overrides = Vec::new();
    for (ns, anon, user) in pairs.keys() {
        let anon_person = person_id_for_anonymous(ns, anon);
        let person = canonical(ns, user);
        links.push(Link {
            namespace: ns.clone(),
            anonymous_id: anon.clone(),
            anon_person_id: anon_person,
            person_id: person,
        });
        overrides.push((anon_person, person));
    }
    for (ns, email, new_user) in &merges {
        overrides.push((
            person_id_for_user(ns, email),
            person_id_for_user(ns, new_user),
        ));
    }
    let members = orig
        .members
        .iter()
        .map(|(ns, account, person)| {
            (
                ns.clone(),
                account.clone(),
                person_id_for_user(ns, &renamed(ns, &user_of[person])),
            )
        })
        .collect();

    Derived {
        fx: Fixture {
            events,
            persons,
            accounts: orig.accounts.clone(),
            members,
            links,
            overrides,
            company_links: orig.company_links.clone(),
            companies: orig.companies.clone(),
            data_through_ms: orig.data_through_ms,
        },
        pii,
    }
}

// ---------------------------------------------------------------------------------------------
// The two worlds.

/// One ClickHouse to query.
struct Side {
    handle: ClickHouse,
    dbs: Dbs,
    analytics: String,
}

struct Worlds {
    d: Derived,
    direct: Side,
    derived: Side,
    /// Keeps the databases and the app alive.
    _env: Env,
    _w: World,
}

fn fixture_with_extras() -> Fixture {
    let mut fx = build();
    add_user_exposures(&mut fx);
    fx
}

async fn worlds(name: &str) -> Option<Worlds> {
    let d = derive(&fixture_with_extras());
    let env = Env::new(&format!("{name}_d")).await?;
    env.load(&d.fx).await;
    let direct = Side {
        handle: env.handle.clone(),
        dbs: env.compile_dbs(),
        analytics: env.analytics(),
    };

    let w = world_in_memory(&format!("{name}_j")).await?;
    let cx = Ctx::system("dt3b-integration", w.t.clock.clone());
    for (id, slug, ns) in [
        (1_i16, "web", NS_TOUCAN),
        (2, "quince-app", NS_QUINCE),
        (3, "pinned", NS_PIN),
        (4, "funnels", NS_FUN),
        (5, "retention", NS_RET),
    ] {
        sqlx::query(
            "INSERT INTO analytics.property (id, slug, name, kind, namespace, timezone, created_at, updated_at, project_id)
             OVERRIDING SYSTEM VALUE VALUES ($1, $2, $2, 'web', $3, 'UTC', now(), now(), '01930000-0000-7000-8000-00000000de01')",
        )
        .bind(id)
        .bind(slug)
        .bind(ns)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    }
    w.handle
        .execute(&format!("SYSTEM STOP MERGES {}.events", w.db))
        .await
        .unwrap();
    // A repeated uuid goes in a second insert, as `Env::load` does.
    let mut seen = BTreeSet::new();
    let (first, repeats): (Vec<Ev>, Vec<Ev>) =
        d.fx.events
            .iter()
            .cloned()
            .partition(|ev| seen.insert(ev.uuid));
    for part in [first, repeats] {
        let rows: Vec<EventRow> = part.iter().map(to_row).collect();
        w.ch_events(&rows).await;
    }
    let client = w.handle.insert_client().with_database(&w.db);
    let mut insert = client
        .insert::<IdentifyPiiRow>("identify_pii_queue")
        .await
        .unwrap();
    for row in &d.pii {
        insert.write(row).await.unwrap();
    }
    insert.end().await.unwrap();

    let p = &w.t.app.platform;
    let deps = IdentityDeps {
        base: w.deps_with(w.handle.clone()),
        events: p.events.clone(),
        privacy: Some(Arc::new(p.privacy.clone())),
        email_pepper: Some(b"fictional-test-pepper".to_vec()),
    };
    let report = run_identity(&deps, &cx).await.unwrap();
    assert!(
        report.persons_created > 50 && report.links_written > 40 && report.merges >= 2,
        "{report:?}"
    );
    run_sessions(&w.deps_with(w.handle.clone()), &cx)
        .await
        .unwrap();

    let dim = w.handle.databases().get("dim").unwrap().to_owned();
    load_company_dims(&w.handle, &dim, &d.fx).await;
    for sql in [
        format!("SYSTEM RELOAD DICTIONARY {}.person_overrides_dict", w.db),
        format!("SYSTEM RELOAD DICTIONARY {dim}.account_company_dict"),
    ] {
        w.handle.execute(&sql).await.unwrap();
    }
    let derived = Side {
        handle: w.handle.clone(),
        dbs: Dbs::from_handle(&w.handle).unwrap(),
        analytics: w.db.clone(),
    };
    Some(Worlds {
        d,
        direct,
        derived,
        _env: env,
        _w: w,
    })
}

async fn strings(side: &Side, sql: &str) -> Vec<String> {
    side.handle
        .client()
        .query_raw(&sql.replace("{a}", &side.analytics))
        .fetch_all::<String>()
        .await
        .unwrap()
}

// ---------------------------------------------------------------------------------------------
// Queries.

fn ts(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn ts_ms(ms: i64) -> Timestamp {
    Timestamp::from(jiff::Timestamp::from_millisecond(ms).unwrap())
}

const FROM: &str = "2026-08-03T00:00:00Z";
const TO: &str = "2026-10-12T00:00:00Z";

fn base(namespace: &str, metric_type: &str, unit: &str) -> Value {
    json!({
        "slug": "m_test", "name": "Test", "source": "product", "namespace": namespace,
        "type": metric_type, "unit": unit, "grain": "week",
    })
}

fn with(mut spec: Value, extra: Value) -> Value {
    let Value::Object(map) = extra else {
        panic!("an object")
    };
    for (key, value) in map {
        spec[key] = value;
    }
    spec
}

/// The metrics of one unit: the event types and the cohort types.
fn metric_specs(namespace: &str, unit: &str) -> Vec<(String, Value)> {
    let b = |t: &str| base(namespace, t, unit);
    let amount = json!({"event": "purchase", "property": "properties.amount"});
    vec![
        (
            "count".into(),
            with(b("count"), json!({"event": "purchase"})),
        ),
        ("sum".into(), with(b("sum"), amount.clone())),
        ("mean".into(), with(b("mean"), amount)),
        (
            "unique".into(),
            with(b("unique"), json!({"event": "purchase"})),
        ),
        (
            "unique_any_of".into(),
            with(
                b("unique"),
                json!({"event": {"any_of": ["purchase", "signup", "$pageview"]}}),
            ),
        ),
        (
            "ratio".into(),
            with(
                b("ratio"),
                json!({
                    "numerator": {"type": "count", "event": "purchase"},
                    "denominator": {"type": "unique", "event": ["signup", "workspace_created"]},
                }),
            ),
        ),
        (
            "conversion".into(),
            with(
                b("conversion"),
                json!({
                    "population": {"anchor": {"event": "signup"}},
                    "outcome": {"event": "purchase"},
                    "window": {"from": "anchor", "length": "14d"},
                }),
            ),
        ),
        (
            "retention".into(),
            with(
                b("retention"),
                json!({
                    "population": {"anchor": {"event": "signup"}},
                    "outcome": {"event": ["import_started", "purchase"]},
                    "window": {"from": "anchor", "offset": "7d", "length": "7d"},
                }),
            ),
        ),
    ]
}

struct Case {
    label: String,
    spec: Value,
    segments: Vec<&'static str>,
    filters: Vec<Filter>,
}

impl Case {
    fn new(label: impl Into<String>, spec: Value) -> Self {
        Self {
            label: label.into(),
            spec,
            segments: Vec::new(),
            filters: Vec::new(),
        }
    }

    fn segments(mut self, segments: &[&'static str]) -> Self {
        self.segments = segments.to_vec();
        self
    }

    fn filters(mut self, filters: Vec<Filter>) -> Self {
        self.filters = filters;
        self
    }
}

type MetricOut = Vec<(u32, String, String, String, String, u64, u64)>;

async fn metric(side: &Side, fx: &Fixture, c: &Case) -> MetricOut {
    let spec: MetricSpec = serde_json::from_value(c.spec.clone()).unwrap();
    let segments: Vec<String> = c.segments.iter().map(|s| (*s).to_owned()).collect();
    let compiled = compile_metric(&MetricInput {
        spec: &spec,
        dbs: &side.dbs,
        property_ids: fx.property_ids(&spec.namespace),
        property_slugs: fx.property_slugs(),
        segments: &segments,
        filters: &c.filters,
        grain: Grain::Week,
        timezone: "UTC",
        from: ts(FROM),
        to: ts(TO),
    })
    .unwrap_or_else(|e| panic!("{}: compile: {e:?}", c.label));
    let mut rows: Vec<MetricRow> = exec_rows(&side.handle, &compiled.compiled, &[])
        .await
        .unwrap_or_else(|e| panic!("{}: {e}\n{}", c.label, compiled.compiled.sql));
    rows.sort_by(|a, b| (a.bucket, &a.sa, &a.sb).cmp(&(b.bucket, &b.sa, &b.sb)));
    rows.into_iter()
        .map(|r| {
            (
                r.bucket,
                r.sa,
                r.sb,
                format!("{:.6}", r.numerator),
                format!("{:.6}", r.denominator),
                r.units,
                r.cookieless_units,
            )
        })
        .collect()
}

/// Runs the case on both sides and asserts equal rows; returns the number of rows.
async fn same_metric(w: &Worlds, c: &Case) -> usize {
    let direct = metric(&w.direct, &w.d.fx, c).await;
    let derived = metric(&w.derived, &w.d.fx, c).await;
    assert_eq!(
        derived, direct,
        "{}: the derived identity rows give other numbers than the direct ones",
        c.label
    );
    direct.len()
}

fn funnel_query(
    steps: &[&str],
    window: &str,
    unit: &str,
    order: &str,
    from: &str,
    to: &str,
    extra: Value,
) -> Value {
    with(
        json!({
            "steps": steps.iter().map(|s| json!({"event": s})).collect::<Vec<_>>(),
            "window": window, "unit": unit, "order": order,
            "range": {"from": from, "to": to},
        }),
        extra,
    )
}

async fn funnel(side: &Side, fx: &Fixture, label: &str, q: &Value, ns: &str) -> String {
    let query: FunnelQuery = serde_json::from_value(q.clone()).unwrap();
    let TimeRange::Between { from, to } = &query.range else {
        panic!("an absolute range")
    };
    let compiled = compile_funnel(&FunnelInput {
        query: &query,
        dbs: &side.dbs,
        namespace: ns,
        property_ids: fx.property_ids(ns),
        property_slugs: fx.property_slugs(),
        from: *from,
        to: *to,
    })
    .unwrap_or_else(|e| panic!("{label}: compile: {e:?}"));
    let rows: Vec<FunnelRow> = exec_rows(&side.handle, &compiled.compiled, &[])
        .await
        .unwrap_or_else(|e| panic!("{label}: {e}\n{}", compiled.compiled.sql));
    let shaped = shape_funnel(&compiled.shape, &rows);
    let counts: BTreeMap<String, Vec<u64>> = shaped
        .iter()
        .map(|r| {
            (
                r.segment.clone().unwrap_or_default(),
                r.steps.iter().map(|s| s.count).collect(),
            )
        })
        .collect();
    format!("{counts:?}")
}

async fn same_funnel(w: &Worlds, label: &str, q: &Value, ns: &str) -> String {
    let direct = funnel(&w.direct, &w.d.fx, label, q, ns).await;
    let derived = funnel(&w.derived, &w.d.fx, label, q, ns).await;
    assert_eq!(
        derived, direct,
        "{label}: the derived identity rows give other counts than the direct ones"
    );
    direct
}

async fn retention(
    side: &Side,
    fx: &Fixture,
    label: &str,
    q: &Value,
    ret: ReturnSelector,
    ns: &str,
) -> String {
    let query: RetentionQuery = serde_json::from_value(q.clone()).unwrap();
    let TimeRange::Between { from, to } = &query.range else {
        panic!("an absolute range")
    };
    let through = ts_ms(DATA_THROUGH_MS);
    let compiled = compile_retention(&RetentionInput {
        query: &query,
        ret,
        dbs: &side.dbs,
        namespace: ns,
        property_ids: fx.property_ids(ns),
        property_slugs: fx.property_slugs(),
        timezone: "UTC",
        from: *from,
        to: *to,
        data_through: through,
    })
    .unwrap_or_else(|e| panic!("{label}: compile: {e:?}"));
    let rows: Vec<RetentionRow> = exec_rows(&side.handle, &compiled.compiled, &[])
        .await
        .unwrap_or_else(|e| panic!("{label}: {e}\n{}", compiled.compiled.sql));
    format!("{:?}", shape_retention(&compiled.shape, &rows, through))
}

async fn same_retention(
    w: &Worlds,
    label: &str,
    q: &Value,
    ret: impl Fn() -> ReturnSelector,
    ns: &str,
) -> String {
    let direct = retention(&w.direct, &w.d.fx, label, q, ret(), ns).await;
    let derived = retention(&w.derived, &w.d.fx, label, q, ret(), ns).await;
    assert_eq!(
        derived, direct,
        "{label}: the derived identity rows give other cohorts than the direct ones"
    );
    direct
}

fn retention_query(
    cohort: Value,
    ret: Value,
    period: &str,
    periods: u8,
    mode: &str,
    unit: &str,
    from: &str,
    to: &str,
    extra: Value,
) -> Value {
    with(
        json!({
            "cohort": cohort, "return": ret, "period": period, "periods": periods,
            "mode": mode, "unit": unit, "range": {"from": from, "to": to},
        }),
        extra,
    )
}

fn events(names: &[&str]) -> ReturnSelector {
    ReturnSelector::Events {
        event: if names.len() == 1 {
            EventSelector::Name(names[0].to_owned())
        } else {
            EventSelector::List(names.iter().map(|n| (*n).to_owned()).collect())
        },
        filters: Vec::new(),
    }
}

// ---------------------------------------------------------------------------------------------
// The identity tables themselves.

const PERSONS: &str = "SELECT concat(namespace, '|', toString(person_id), '|', user_id, '|', email_domain) AS s \
     FROM {a}.persons FINAL WHERE is_deleted = 0 ORDER BY s";
const OVERRIDES: &str = "SELECT concat(toString(old_person_id), '>', toString(person_id)) AS s \
     FROM {a}.person_overrides FINAL WHERE is_deleted = 0 ORDER BY s";
const LINKS: &str = "SELECT concat(namespace, '|', anonymous_id, '|', toString(anon_person_id), '|', toString(person_id)) AS s \
     FROM {a}.identity_links FINAL WHERE is_deleted = 0 ORDER BY s";
// `created_at` is not compared: DT3b stamps an account with the job's clock, the fixture with an
// arbitrary date, and no DT4 query reads it.
const ACCOUNTS: &str = "SELECT concat(namespace, '|', account_id, '|', name, '|', toString(properties.plan)) AS s \
     FROM {a}.accounts FINAL WHERE is_deleted = 0 ORDER BY s";
const MEMBERS: &str = "SELECT concat(namespace, '|', account_id, '|', toString(person_id)) AS s \
     FROM {a}.account_members FINAL WHERE is_deleted = 0 ORDER BY s";

async fn check_identity_tables(w: &Worlds) {
    for (name, sql) in [
        ("persons", PERSONS),
        ("person_overrides", OVERRIDES),
        ("identity_links", LINKS),
        ("accounts", ACCOUNTS),
        ("account_members", MEMBERS),
    ] {
        let direct = strings(&w.direct, sql).await;
        let derived = strings(&w.derived, sql).await;
        assert!(!direct.is_empty(), "{name}: the fixture has rows");
        let names = w.d.names();
        let label = |row: &String| {
            row.split(['|', '>'])
                .map(|part| {
                    part.parse::<Uuid>()
                        .ok()
                        .and_then(|id| names.get(&id).cloned())
                        .unwrap_or_else(|| part.to_owned())
                })
                .collect::<Vec<_>>()
                .join(" | ")
        };
        let missing: Vec<_> = direct
            .iter()
            .filter(|r| !derived.contains(r))
            .map(label)
            .collect();
        let extra: Vec<_> = derived
            .iter()
            .filter(|r| !direct.contains(r))
            .map(label)
            .collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "{name}: DT3b did not write what the direct rows hold\nmissing: {missing:#?}\nextra: {extra:#?}"
        );
    }
}

async fn check_sessions(w: &Worlds) {
    // The session job keys a cookie session by the edge's session id, which is also what the
    // `session` unit of DT4 counts: every cookie session id of a pageview is a live session key.
    let a = &w.derived;
    let sessions = strings(
        a,
        "SELECT session_key FROM {a}.sessions FINAL WHERE is_deleted = 0 AND property_id = 1 \
         AND id_mode = 'cookie' ORDER BY session_key",
    )
    .await;
    assert!(
        !sessions.is_empty(),
        "the session job wrote cookie sessions"
    );
    let pageview_sessions = strings(
        a,
        "SELECT DISTINCT session_id AS s FROM (SELECT * FROM {a}.events LIMIT 1 BY uuid) \
         WHERE property_id = 1 AND event = '$pageview' AND session_id != '' AND is_bot = 0 \
         AND consent_analytics NOT IN ('denied') AND environment = 'production' \
         AND anonymous_id != '' ORDER BY s",
    )
    .await;
    let keys: BTreeSet<_> = sessions.iter().collect();
    let missing: Vec<_> = pageview_sessions
        .iter()
        .filter(|s| !keys.contains(s))
        .collect();
    assert!(
        missing.is_empty(),
        "cookie pageview sessions without a session row: {missing:?}"
    );
    // DT4's session unit sees the same sessions on both sides.
    let c = Case::new(
        "unique $pageview/session",
        with(
            base(NS_TOUCAN, "unique", "session"),
            json!({"event": "$pageview"}),
        ),
    );
    same_metric(w, &c).await;
}

// ---------------------------------------------------------------------------------------------
// Metrics.

async fn check_metrics(w: &Worlds) {
    let mut rows = 0;
    for unit in ["visitor", "user", "account", "session"] {
        for (name, spec) in metric_specs(NS_TOUCAN, unit) {
            rows += same_metric(w, &Case::new(format!("{name}/{unit}"), spec)).await;
        }
    }
    assert!(rows > 100, "the fixture produces data: {rows}");
    for unit in ["account", "user"] {
        for (name, spec) in metric_specs(NS_QUINCE, unit) {
            same_metric(w, &Case::new(format!("quince {name}/{unit}"), spec)).await;
        }
    }
    // The pinned namespace, one number checked by hand: A (with D merged in) buys in week 1, B and
    // C in week 2, so three (week, user) units over the weeks; unmerged it would be four.
    let pin = Case::new(
        "pin unique user",
        with(base(NS_PIN, "unique", "user"), json!({"event": "purchase"})),
    );
    let rows = metric(&w.derived, &w.d.fx, &pin).await;
    let units: u64 = rows.iter().map(|r| r.5).sum();
    assert_eq!(
        units, 3,
        "the merged person is counted once on the derived rows: {rows:?}"
    );
}

async fn check_segments(w: &Worlds) {
    let count = |unit: &str| with(base(NS_TOUCAN, "count", unit), json!({"event": "purchase"}));
    let unique = |unit: &str| {
        with(
            base(NS_TOUCAN, "unique", unit),
            json!({"event": ["purchase", "signup", "$pageview"]}),
        )
    };
    let conversion = |unit: &str| {
        metric_specs(NS_TOUCAN, unit)
            .into_iter()
            .find(|(n, _)| n == "conversion")
            .unwrap()
            .1
    };
    let filter = |field: &str, op: FilterOp, value: Option<Value>| Filter {
        field: field.to_owned(),
        op,
        value,
    };
    let cases = vec![
        Case::new("account.plan segment", count("account")).segments(&["account.plan"]),
        Case::new("account.properties.plan and country", count("account"))
            .segments(&["account.properties.plan", "country"]),
        Case::new("person.email_domain segment", unique("user")).segments(&["person.email_domain"]),
        Case::new("person.first_touch_channel segment", unique("user"))
            .segments(&["person.first_touch_channel"]),
        Case::new("cohort fold on email_domain", conversion("user"))
            .segments(&["person.email_domain"]),
        Case::new("cohort account.plan", conversion("account")).segments(&["account.plan"]),
        Case::new("company.industry segment", count("company")).segments(&["company.industry"]),
        Case::new("account.plan filter", count("account")).filters(vec![filter(
            "account.plan",
            FilterOp::Neq,
            Some(json!("free")),
        )]),
        Case::new("email_domain filter on users", unique("user")).filters(vec![filter(
            "person.email_domain",
            FilterOp::Eq,
            Some(json!("mail1.example")),
        )]),
    ];
    let mut rows = 0;
    for c in &cases {
        rows += same_metric(w, c).await;
    }
    assert!(rows > 20, "{rows}");
}

// ---------------------------------------------------------------------------------------------
// Funnels and retention.

async fn check_funnels(w: &Worlds) {
    // The hand-written funnel dataset.
    let (from, to) = ("2026-09-07T00:00:00Z", "2026-09-09T00:00:00Z");
    for unit in ["user", "account", "visitor"] {
        for order in ["ordered", "strict", "any_order"] {
            let q = funnel_query(
                &["view", "signup", "purchase"],
                "60m",
                unit,
                order,
                from,
                to,
                json!({}),
            );
            same_funnel(w, &format!("fun {unit}/{order}"), &q, NS_FUN).await;
        }
    }
    // The big fixture: the signup path, with a breakdown by a derived person attribute.
    let mut entered = 0_u64;
    for unit in ["user", "account", "visitor"] {
        for order in ["ordered", "strict", "any_order"] {
            let q = funnel_query(
                &["$pageview", "signup", "workspace_created", "purchase"],
                "90d",
                unit,
                order,
                FROM,
                TO,
                json!({}),
            );
            let counts = same_funnel(w, &format!("toucan {unit}/{order}"), &q, NS_TOUCAN).await;
            entered += u64::from(counts.contains(|c: char| c.is_ascii_digit() && c != '0'));
        }
    }
    assert!(entered > 0);
    let q = funnel_query(
        &["signup", "purchase"],
        "14d",
        "user",
        "ordered",
        FROM,
        TO,
        json!({"breakdown": "person.email_domain"}),
    );
    same_funnel(w, "toucan email_domain breakdown", &q, NS_TOUCAN).await;
    let q = funnel_query(
        &["signup", "purchase"],
        "14d",
        "account",
        "ordered",
        FROM,
        TO,
        json!({"breakdown": "account.plan"}),
    );
    same_funnel(w, "toucan account.plan breakdown", &q, NS_TOUCAN).await;
}

async fn check_retention(w: &Worlds) {
    let (w0, w2) = ("2026-08-31T00:00:00Z", "2026-09-14T00:00:00Z");
    for unit in ["user", "account"] {
        for mode in ["bounded", "unbounded"] {
            let q = retention_query(
                json!("account_created"),
                json!({"event": "login"}),
                "week",
                3,
                mode,
                unit,
                w0,
                w2,
                json!({}),
            );
            same_retention(
                w,
                &format!("ret {unit}/{mode}"),
                &q,
                || events(&["login"]),
                NS_RET,
            )
            .await;
        }
    }
    for unit in ["user", "account"] {
        let q = retention_query(
            json!("signup"),
            json!({"event": ["import_started", "purchase"]}),
            "week",
            4,
            "bounded",
            unit,
            FROM,
            TO,
            json!({"breakdown": "person.email_domain"}),
        );
        let got = same_retention(
            w,
            &format!("toucan {unit} email_domain"),
            &q,
            || events(&["import_started", "purchase"]),
            NS_TOUCAN,
        )
        .await;
        assert!(got.contains("size"), "{got}");
    }
}

// ---------------------------------------------------------------------------------------------
// `compile_unit_values`.

fn duration(minutes: u64) -> SpecDuration {
    format!("{minutes}m").parse().unwrap()
}

async fn unit_values(
    side: &Side,
    fx: &Fixture,
    key: &str,
    unit: UnitType,
    spec: &MetricSpec,
    pre: bool,
) -> Vec<UnitValueRow> {
    let source = raw_exposure_source(&side.dbs, key, 1, unit, ts_ms(fx.data_through_ms));
    let day = 24 * 60;
    let input = UnitValuesInput {
        spec,
        dbs: &side.dbs,
        unit_type: unit,
        exposures: &source,
        window: wrapt_analytics_api::ExposureWindow {
            window: Window {
                from: WindowFrom::Exposure,
                offset: None,
                length: duration(14 * day),
            },
            require_full_window: false,
        },
        pre_window: pre.then(|| duration(14 * day)),
        data_through: ts_ms(fx.data_through_ms),
        property_ids: fx.property_ids(&spec.namespace),
        property_slugs: fx.property_slugs(),
    };
    let c = compile_unit_values(&input).unwrap();
    let compiled = Compiled {
        sql: c.sql,
        params: c.params,
    };
    let mut rows: Vec<UnitValueRow> = exec_rows(&side.handle, &compiled, &[]).await.unwrap();
    rows.sort_by(|a, b| (&a.namespace, &a.unit_id).cmp(&(&b.namespace, &b.unit_id)));
    rows
}

async fn check_unit_values(w: &Worlds) {
    let metric_for = |t: &str, unit: &str, extra: Value| -> MetricSpec {
        serde_json::from_value(with(base(NS_TOUCAN, t, unit), extra)).unwrap()
    };
    let amount = json!({"event": "purchase", "property": "properties.amount"});
    let metrics = [
        metric_for("count", "account", json!({"event": "purchase"})),
        metric_for("sum", "account", amount.clone()),
        metric_for(
            "ratio",
            "account",
            json!({
                "numerator": {"type": "sum", "event": "purchase", "property": "properties.amount"},
                "denominator": {"type": "count", "event": "signup"},
            }),
        ),
        metric_for(
            "conversion",
            "account",
            json!({
                "population": {"anchor": {"event": "signup"}},
                "outcome": {"event": "purchase"},
                "window": {"from": "anchor", "length": "7d"},
            }),
        ),
    ];
    let mut nonzero = 0;
    // AB-1 randomises accounts, AB-2 visitors and AB-5 users.
    for (key, unit) in [
        ("AB-1", UnitType::Account),
        ("AB-2", UnitType::Visitor),
        (AB5, UnitType::User),
    ] {
        for (i, spec) in metrics.iter().enumerate() {
            for pre in [false, true] {
                let direct = unit_values(&w.direct, &w.d.fx, key, unit, spec, pre).await;
                let derived = unit_values(&w.derived, &w.d.fx, key, unit, spec, pre).await;
                assert_eq!(
                    derived, direct,
                    "{key} metric {i} pre={pre}: the derived identity rows give other unit values"
                );
                nonzero += direct.iter().filter(|r| r.value > 0.0).count();
            }
        }
    }
    assert!(nonzero > 10, "the fixture exercises real values: {nonzero}");
    // The merged user: user-39 and user-40 are one person exposed to both arms, so AB-5 has no
    // unit row for either (a crossover), on the derived persons as on the direct ones.
    let spec = &metrics[1];
    let rows = unit_values(&w.derived, &w.d.fx, AB5, UnitType::User, spec, false).await;
    assert!(
        rows.iter()
            .all(|r| r.unit_id != "user-39" && r.unit_id != "user-40"),
        "{rows:?}"
    );
    assert!(rows.iter().any(|r| r.unit_id == "user-1"), "{rows:?}");
}

/// One test for everything that needs the two worlds: building them (two ClickHouse schemas, the
/// events, the jobs) dominates the cost, so the checks share them.
#[tokio::test]
async fn dt4_results_equal_on_identity_written_by_dt3b() {
    let Some(w) = worlds("dt3b_integration").await else {
        return;
    };
    check_identity_tables(&w).await;
    check_sessions(&w).await;
    check_metrics(&w).await;
    check_segments(&w).await;
    check_funnels(&w).await;
    check_retention(&w).await;
    check_unit_values(&w).await;
}
