//! Fictional development data through the same service as real callers (CC4 H2, D20): the
//! mockup's twelve companies with `.example` domains, their stages, owners, profile values and
//! contacts, and next actions for four open deals. Every step looks before it writes, so a
//! second run, or a run after a partial one, changes nothing.

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::{Ctx, Version, principal::DataClass};
use wrapt_crm_api::{CompanyFact, CreatePolicy, CrmError, FeedOutcome, SignalFeed};

use wrapt_db::Tx;

use crate::{CrmDeps, SCHEMA, service, service::unavailable};

/// Who owns a seeded account.
#[derive(Clone, Copy)]
enum Owner {
    Maya,
    Tom,
    Nobody,
}

struct Seed {
    name: &'static str,
    site: &'static str,
    /// `inbound`, `contacted`, `demo`, `pilot`, `won` or `lost`.
    stage: &'static str,
    owner: Owner,
    org_size: i64,
    seats: i64,
    use_cases: &'static [&'static str],
    industry: &'static [&'static str],
    regions: &'static [&'static str],
    languages: &'static [&'static str],
    source: &'static str,
    pilot_start: Option<&'static str>,
    lost_reason: Option<&'static str>,
    /// A next action (`follow_up` or `meeting`, due date) for an open deal.
    next: Option<(&'static str, &'static str)>,
    contacts: &'static [(&'static str, &'static str, &'static str)],
}

const COMPANIES: [Seed; 12] = [
    Seed {
        name: "Kestrel Robotics",
        site: "kestrel-robotics.example",
        stage: "inbound",
        owner: Owner::Tom,
        org_size: 220,
        seats: 60,
        use_cases: &["Sales"],
        industry: &["Software"],
        regions: &["Europe"],
        languages: &["English"],
        source: "Signup from /pricing",
        pilot_start: None,
        lost_reason: None,
        next: Some(("meeting", "2026-10-21")),
        contacts: &[(
            "Jonas Weber",
            "Head of Engineering",
            "jonas@kestrel-robotics.example",
        )],
    },
    Seed {
        name: "Tessellate AI",
        site: "tessellate.example",
        stage: "inbound",
        owner: Owner::Nobody,
        org_size: 45,
        seats: 30,
        use_cases: &["Operations", "Support"],
        industry: &["Software"],
        regions: &["North America"],
        languages: &["English"],
        source: "Product signup",
        pilot_start: None,
        lost_reason: None,
        next: None,
        contacts: &[("Lea Moreau", "CTO", "lea@tessellate.example")],
    },
    Seed {
        name: "Driftwood CMS",
        site: "driftwood.example",
        stage: "inbound",
        owner: Owner::Maya,
        org_size: 120,
        seats: 25,
        use_cases: &["Marketing"],
        industry: &["Software"],
        regions: &["Europe"],
        languages: &["German"],
        source: "Webinar registration",
        pilot_start: None,
        lost_reason: None,
        next: None,
        contacts: &[("Sam Okafor", "Engineering Manager", "sam@driftwood.example")],
    },
    Seed {
        name: "Brightline Health",
        site: "brightline.example",
        stage: "contacted",
        owner: Owner::Tom,
        org_size: 2400,
        seats: 400,
        use_cases: &["Marketing"],
        industry: &["Healthcare"],
        regions: &["North America"],
        languages: &["English"],
        source: "Outbound",
        pilot_start: None,
        lost_reason: None,
        next: Some(("follow_up", "2026-10-19")),
        contacts: &[
            (
                "Grace Lin",
                "Director of Platform",
                "grace.lin@brightline.example",
            ),
            (
                "Omar Haddad",
                "Security Architect",
                "omar@brightline.example",
            ),
        ],
    },
    Seed {
        name: "Mosaic Retail",
        site: "mosaic.example",
        stage: "contacted",
        owner: Owner::Maya,
        org_size: 900,
        seats: 70,
        use_cases: &["Sales", "Support"],
        industry: &["Retail"],
        regions: &["Europe"],
        languages: &["French"],
        source: "LinkedIn campaign",
        pilot_start: None,
        lost_reason: None,
        next: None,
        contacts: &[("Ines Duarte", "VP Engineering", "ines@mosaic.example")],
    },
    Seed {
        name: "Halcyon Pay",
        site: "halcyonpay.example",
        stage: "demo",
        owner: Owner::Tom,
        org_size: 300,
        seats: 85,
        use_cases: &["Operations"],
        industry: &["Finance"],
        regions: &["North America"],
        languages: &["English"],
        source: "Referral (Fernhill)",
        pilot_start: None,
        lost_reason: None,
        next: Some(("follow_up", "2026-10-21")),
        contacts: &[
            ("Rahul Mehta", "CTO", "rahul@halcyonpay.example"),
            (
                "Jo Lindqvist",
                "Engineering Manager",
                "jo@halcyonpay.example",
            ),
        ],
    },
    Seed {
        name: "Larkspur Bank",
        site: "larkspur.example",
        stage: "demo",
        owner: Owner::Maya,
        org_size: 5200,
        seats: 600,
        use_cases: &["Sales"],
        industry: &["Finance"],
        regions: &["Asia-Pacific"],
        languages: &["English"],
        source: "Conference",
        pilot_start: None,
        lost_reason: None,
        next: None,
        contacts: &[
            ("Hana Kimura", "CISO", "hana.kimura@larkspur.example"),
            (
                "Victor Hale",
                "Head of Developer Experience",
                "victor.hale@larkspur.example",
            ),
        ],
    },
    Seed {
        name: "Northwind Logistics",
        site: "northwind-logistics.example",
        stage: "pilot",
        owner: Owner::Tom,
        org_size: 1800,
        seats: 240,
        use_cases: &["Sales", "Marketing"],
        industry: &["Logistics"],
        regions: &["Europe"],
        languages: &["English"],
        source: "Webinar (August)",
        pilot_start: Some("2026-09-28"),
        lost_reason: None,
        next: Some(("meeting", "2026-10-23")),
        contacts: &[
            (
                "Elena Varga",
                "VP Engineering",
                "elena.varga@northwind-logistics.example",
            ),
            (
                "Marcus Dale",
                "Staff Engineer",
                "marcus.dale@northwind-logistics.example",
            ),
            (
                "Ines Kowal",
                "QA Lead",
                "ines.kowal@northwind-logistics.example",
            ),
        ],
    },
    Seed {
        name: "Quillstack",
        site: "quillstack.example",
        stage: "pilot",
        owner: Owner::Maya,
        org_size: 400,
        seats: 120,
        use_cases: &["Sales", "Operations"],
        industry: &["Software"],
        regions: &["North America"],
        languages: &["English"],
        source: "Hacker News",
        pilot_start: Some("2026-10-08"),
        lost_reason: None,
        next: None,
        contacts: &[("Ana Petrov", "Head of Platform", "ana@quillstack.example")],
    },
    Seed {
        name: "Fernhill Studio",
        site: "fernhill.example",
        stage: "won",
        owner: Owner::Maya,
        org_size: 60,
        seats: 30,
        use_cases: &["Sales"],
        industry: &["Software"],
        regions: &["North America"],
        languages: &["English"],
        source: "Hacker News",
        pilot_start: None,
        lost_reason: None,
        next: None,
        contacts: &[("Mila Novak", "Founder", "mila@fernhill.example")],
    },
    Seed {
        name: "Pinecrest Games",
        site: "pinecrest.example",
        stage: "won",
        owner: Owner::Tom,
        org_size: 700,
        seats: 150,
        use_cases: &["Sales", "Operations"],
        industry: &["Software"],
        regions: &["Asia-Pacific"],
        languages: &["Japanese"],
        source: "Partner referral",
        pilot_start: None,
        lost_reason: None,
        next: None,
        contacts: &[("Erik Sato", "CTO", "erik@pinecrest.example")],
    },
    Seed {
        name: "Orbital Freight",
        site: "orbital.example",
        stage: "lost",
        owner: Owner::Tom,
        org_size: 1100,
        seats: 140,
        use_cases: &["Marketing"],
        industry: &["Logistics"],
        regions: &["Europe"],
        languages: &["English"],
        source: "Outbound",
        pilot_start: None,
        lost_reason: Some("Building in-house"),
        next: None,
        contacts: &[("Petra Lind", "VP Engineering", "petra@orbital.example")],
    },
];

/// The typed monthly value, in cents, of a company's demo deal.
fn demo_value_cents(company: &str) -> Option<i64> {
    Some(match company {
        "Kestrel Robotics" => 120_000,
        "Tessellate AI" => 90_000,
        "Driftwood CMS" => 75_000,
        "Brightline Health" => 480_000,
        "Mosaic Retail" => 210_000,
        "Halcyon Pay" => 150_000,
        "Larkspur Bank" => 360_000,
        "Northwind Logistics" => 240_000,
        "Quillstack" => 60_000,
        "Fernhill Studio" => 45_000,
        "Pinecrest Games" => 80_000,
        "Orbital Freight" => 300_000,
        _ => return None,
    })
}

fn parse<T: DeserializeOwned>(value: Value) -> Result<T, CrmError> {
    serde_json::from_value(value).map_err(unavailable)
}

/// Whether the deal already carries a next-action task (read from the CRM's own row, whoever may
/// see the task).
async fn has_next_action(deps: &CrmDeps, cx: &Ctx, deal: &str) -> Result<bool, CrmError> {
    let number: i64 = deal
        .strip_prefix("D-")
        .and_then(|n| n.parse().ok())
        .ok_or(CrmError::Unavailable)?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let set: bool = sqlx::query_scalar(
        "SELECT next_action_task_id IS NOT NULL FROM crm.deal WHERE number = $1",
    )
    .bind(number)
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;
    Ok(set)
}

/// The choice of the demo company: typed values, with deals counted in seats. A fresh pipeline
/// counts nothing; one that somebody has already changed keeps its rule.
async fn count_seats(crm: &dyn wrapt_crm_api::CrmService, cx: &Ctx) -> Result<(), CrmError> {
    let sales = crm.pipeline(cx, "sales").await?;
    if sales.version != Version::INITIAL {
        return Ok(());
    }
    crm.update_pipeline(
        cx,
        "sales",
        parse(json!({"pricing": {
            "mode": "manual",
            "counted_field": {"entity": "company", "key": "seats"},
            "unit_label": "seat",
            "unit_label_plural": "seats",
        }}))?,
        Some(sales.version),
    )
    .await?;
    Ok(())
}

/// Seeds the pipeline as the seeded administrator.
///
/// # Errors
/// A service validation, authorization or store failure; a partial seed can be rerun safely.
pub async fn seed(deps: &CrmDeps, cx: &Ctx) -> Result<(), CrmError> {
    let crm = service(deps.clone());
    // Fictional contact details are written as Maya with the data class they need.
    let mut principal = cx.principal().clone();
    principal.data_classes.insert(DataClass::CrmPii);
    let producer = Ctx::builder(cx.actor().clone(), principal, deps.clock.clone())
        .correlation_id(cx.correlation_id())
        .build()
        .map_err(unavailable)?;
    let cx = &producer;
    let maya = cx.principal().user_id;
    let tom = deps
        .identity
        .users_by_handle(&["tom"])
        .await
        .map_err(unavailable)?
        .get("tom")
        .copied()
        .unwrap_or(maya);
    count_seats(crm.as_ref(), cx).await?;
    for (index, c) in COMPANIES.iter().enumerate() {
        let n = index + 1;
        let owner = match c.owner {
            Owner::Maya => Some(maya),
            Owner::Tom => Some(tom),
            Owner::Nobody => None,
        };
        let open = !matches!(c.stage, "won" | "lost");
        let stage = if open { c.stage } else { "pilot" };
        let custom = json!({
            "org_size": c.org_size,
            "seats": c.seats,
            "use_cases": c.use_cases,
            "industry": c.industry,
            "regions": c.regions,
            "languages": c.languages,
        });
        // The company: found by its domain, else created with its deal.
        let found = crm.resolve_company(cx, c.site).await?.company;
        let key = match found {
            Some(entity) => entity.key,
            None => {
                crm.create_company(
                    cx,
                    parse(json!({
                        "name": c.name, "website": c.site, "owner_id": owner,
                        "source": c.source, "origin": "manual", "custom": custom,
                        "deal": {"stage": stage, "owner_id": owner},
                    }))?,
                )
                .await?
                .key
            }
        };
        let company = crm.company(cx, &key).await?;
        // The deal, when a partial run left the company without one.
        let mut deal = company.deal.as_ref().map(|d| d.key.clone());
        if deal.is_none() && company.deals.is_empty() {
            let made = crm
                .create_deal(
                    cx,
                    parse(json!({
                        "company": key, "stage": stage, "owner_id": owner, "source": c.source,
                    }))?,
                )
                .await?;
            deal = Some(made.key);
        }
        // The contacts, the first of them primary.
        for (position, (name, title, email)) in c.contacts.iter().enumerate() {
            let known = crm
                .resolve_person(cx, email, None, CreatePolicy::Never)
                .await?
                .person;
            if let Some(person) = &known
                && company.contacts.iter().any(|c| c.person.key == person.key)
            {
                continue;
            }
            // A person a partial run created but never attached is attached, not duplicated.
            let who = match &known {
                Some(person) => json!(person.key),
                None => {
                    json!({"full_name": name, "emails": [{"email": email, "primary": true}], "origin": "manual"})
                }
            };
            crm.add_contact(
                cx,
                &key,
                parse(json!({
                    "person": who,
                    "title": title,
                    "is_primary_contact": position == 0,
                }))?,
            )
            .await?;
        }
        let Some(deal) = deal else { continue };
        if let Some(start) = c.pilot_start {
            let current = crm.deal(cx, &deal).await?;
            if current.custom.get("pilot_start") != Some(&json!(start)) {
                crm.update_deal(
                    cx,
                    &deal,
                    parse(json!({"custom": {"pilot_start": start}}))?,
                    None,
                )
                .await?;
            }
        }
        // A demo deal has no Stripe price, so it carries a typed monthly value (ADR-0111 CP3c: no
        // price and no typed value means no value); set once, before a deal closes.
        if let Some(cents) = demo_value_cents(c.name) {
            let current = crm.deal(cx, &deal).await?;
            if current.value_cents.is_none() {
                crm.update_deal(cx, &deal, parse(json!({"value_cents": cents}))?, None)
                    .await?;
            }
        }
        if !open {
            let outcome = if c.stage == "won" { "won" } else { "lost" };
            crm.close_deal(
                cx,
                &deal,
                parse(json!({"outcome": outcome, "reason": c.lost_reason}))?,
                None,
            )
            .await?;
        }
        if let Some((kind, due)) = c.next
            && !has_next_action(deps, cx, &deal).await?
        {
            // The request id also makes Tasks return the same task if a rerun races a partial one.
            crm.set_next_action(
                cx,
                &deal,
                parse(json!({"kind": kind, "due": due, "request_id": format!("seed:crm:{n}")}))?,
            )
            .await?;
        }
    }
    seed_signals(deps).await
}

// ------------------------------------------------------------------------------------ signals

/// A fixed event id: a seeded fact applies once however often the seed runs (CC5 D14).
fn seed_event(n: u128) -> Uuid {
    Uuid::from_u128(0x0192_5eed_cc50_7000_8000_0000_0000_0000 + n)
}

/// The civil date `days` before `from`, as `YYYY-MM-DD`.
fn days_before(from: jiff::civil::Date, days: i64) -> Result<String, CrmError> {
    Ok(from
        .checked_sub(jiff::Span::new().days(days))
        .map_err(unavailable)?
        .to_string())
}

/// Applies a fictional fact set through the signals feed (CC5 D14), for three of the seeded
/// companies: Kestrel Robotics (web days and a buying signal), Northwind Logistics (a linked
/// product account whose usage drops, so the daily rule fires) and Fernhill Studio (a paying
/// customer with MRR movements, in US dollars). Facts carry fixed event ids, so a rerun applies
/// nothing; the daily rule runs only when this run stored new usage.
async fn seed_signals(deps: &CrmDeps) -> Result<(), CrmError> {
    let feed = service::Service::new(deps.clone());
    let cx = Ctx::system("crm.seed", deps.clock.clone());
    let now = deps.clock.now();
    let today = now.as_jiff().to_zoned(jiff::tz::TimeZone::UTC).date();
    let ago = |days: i64| -> Result<String, CrmError> { days_before(today, days) };
    let mut facts: Vec<Value> = Vec::new();
    let mut id = 0_u128;
    let mut next = || {
        id += 1;
        json!({"event_id": seed_event(id)})
    };

    // Kestrel Robotics: a week of web visits and a buying signal.
    let kestrel = json!({"domain": "kestrel-robotics.example"});
    for (offset, (people, views)) in [(2, 9), (3, 14), (2, 11), (4, 21), (3, 17)]
        .into_iter()
        .enumerate()
    {
        facts.push(json!({
            "kind": "web_day", "fact_id": next(), "company": kestrel,
            "date": ago(i64::try_from(offset).map_err(unavailable)? + 1)?,
            "people": people, "pageviews": views,
            "key_pages": ["/pricing", "/docs/api", "/blog/agents-in-ci"],
            "sources": ["identified", "reverse_ip"], "as_of": now,
        }));
    }
    facts.push(json!({
        "kind": "web_buying_signal", "fact_id": next(), "company": kestrel,
        "detected_at": now, "pages": ["/pricing", "/docs/api", "/security"], "people": 3,
        "views": 11, "period_days": 7, "source": "identified",
        "evidence": {"module": "web", "target": "/web/companies/kestrel-robotics.example",
                     "label": "Web visits"},
    }));

    // Northwind Logistics: a created account whose admins sit on the company's domain links on
    // its own; ten weekly active users last week, five yesterday.
    let account = json!({"namespace": "acme", "account_id": "northwind-1"});
    facts.push(json!({
        "kind": "product_account", "fact_id": next(), "account": account,
        "name": "Northwind QA", "created": true,
        "admin_domains": [{"domain": "northwind-logistics.example", "admins": 3},
                          {"domain": "gmail.com", "admins": 1}],
        "members": 14, "occurred_at": now,
    }));
    let usage_from = facts.len();
    for (back, users) in [
        (8, 10),
        (7, 9),
        (6, 9),
        (5, 8),
        (4, 8),
        (3, 7),
        (2, 6),
        (1, 5),
    ] {
        facts.push(json!({
            "kind": "product_usage", "fact_id": next(), "account": account, "date": ago(back)?,
            "active_users_7d": users, "as_of": now,
        }));
    }
    let usage_to = facts.len();
    facts.push(json!({
        "kind": "product_health", "fact_id": next(), "account": account, "to": "healthy",
        "occurred_at": now, "as_of": now,
    }));

    // Fernhill Studio: a paying customer and its movements.
    let fernhill = json!({"domain": "fernhill.example"});
    let source = json!({"id": "acme", "label": "Acme Cloud"});
    facts.push(json!({
        "kind": "revenue_customer", "fact_id": next(), "source": source,
        "customer_ref": "cus_fernhill", "company": fernhill, "currency": "USD", "mrr_cents": 18000,
        "plan": "Business", "billing_interval": "month", "seats": 60, "status": "paying",
        "paying_since": "2025-11-03", "as_of": now,
    }));
    for (movement, kind, delta, before, effective, detail) in [
        (
            "mv-fernhill-1",
            "new",
            12000,
            0,
            "2025-11-03T09:00:00Z",
            "40 seats",
        ),
        (
            "mv-fernhill-2",
            "expansion",
            6000,
            12000,
            "2026-09-14T09:00:00Z",
            "40 \u{2192} 60 seats",
        ),
    ] {
        facts.push(json!({
            "kind": "revenue_movement", "fact_id": next(), "movement_id": movement,
            "source": source, "customer_ref": "cus_fernhill", "company": fernhill,
            "movement_type": kind, "mrr_delta_cents": delta, "mrr_before_cents": before,
            "mrr_after_cents": before + delta, "currency": "USD", "effective_at": effective,
            "inferred": false, "restated": false, "detail": detail, "as_of": now,
        }));
    }

    let mut new_usage = false;
    for (index, fact) in facts.into_iter().enumerate() {
        let fact: CompanyFact = parse(fact)?;
        let outcome = feed.apply(&cx, fact).await?;
        new_usage |= (usage_from..usage_to).contains(&index) && outcome == FeedOutcome::Applied;
    }
    if new_usage {
        // The pilot rule looks at complete days, so the seed runs the day's evaluation itself.
        feed.run_signals_daily(&cx).await?;
    }
    Ok(())
}
