//! Workspaces and the C5 provider (DT6b I3): the list with CRM company chips from the real CRM,
//! `dc:revenue` gating of MRR and plan, weekly active users and account metrics through the C3
//! query port, the daily usage job, the signal source and the facts the CRM's feed accepts. The
//! analytics ports are fakes holding fictional numbers; the CRM, the settings and the database
//! are the composed app's. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use support::{MAYA, TOM, TestApp, build_on, config, grant_platform_roles, load_fixture_people};
use uuid::Uuid;
use wrapt_analytics_api::{
    AccountCard, AccountDirectory, AccountRevenue, AccountUsage, AdHocQuery, AdHocResult,
    AnalyticsError, BreakdownRow, CompiledUnitValues, DataThrough, EvaluateRequest, EvaluateResult,
    ExposureSource, ExposureWindow, MetricQueryRequest, MetricQueryResponse, MetricRef, Point,
    QueryMeta, QueryService, Series, SpecDuration, UnitType, UsagePublished, UsagePublisher,
};
use wrapt_app::ProcessRole;
use wrapt_core::principal::{DataClass, DataClassSet, Principal, PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_core::{Actor, Ctx, Date};
use wrapt_crm_api::{AccountRange, AccountRef, CompanyFact, SignalSource};
use wrapt_product::{ProductDeps, product_signal_source, run_account_usage, service};
use wrapt_product_api::{ListWorkspaces, ProductError, ProductWorkspaces};
use wrapt_testkit::TestDb;

const NS: &str = "toucan";

fn meta() -> QueryMeta {
    QueryMeta {
        version: None,
        freshness: "2026-10-28T09:58:00Z".parse().unwrap(),
        sampled: false,
        query_id: String::new(),
        direction: None,
        format: None,
        unit: None,
        data_class: None,
        deprecated: false,
        definition_changes: Vec::new(),
        estimate: false,
        cookieless_share: None,
        duplicate_rate: None,
        description: String::new(),
        notes: Vec::new(),
        sql: None,
    }
}

/// Numbers per event name and account, fictional.
struct Numbers {
    queries: Mutex<Vec<Value>>,
    available: bool,
}

#[async_trait]
impl QueryService for Numbers {
    async fn data_through(&self, _: &Ctx, _: &str) -> Result<DataThrough, AnalyticsError> {
        Err(AnalyticsError::Internal)
    }
    async fn query_metric(
        &self,
        _: &Ctx,
        _: &str,
        _: MetricQueryRequest,
    ) -> Result<MetricQueryResponse, AnalyticsError> {
        Err(AnalyticsError::Internal)
    }
    async fn query(&self, _: &Ctx, query: AdHocQuery) -> Result<AdHocResult, AnalyticsError> {
        if !self.available {
            return Err(AnalyticsError::Unavailable);
        }
        self.queries
            .lock()
            .unwrap()
            .push(serde_json::to_value(&query).unwrap());
        Ok(match query {
            AdHocQuery::Breakdown(q) => {
                let events = serde_json::to_value(&q.measure.event).unwrap().to_string();
                let by_account: &[(&str, f64)] = if events.contains("import_started")
                    && !events.contains("quality_check_run")
                {
                    &[("northwind", 212.0), ("pinecrest", 388.0)]
                } else if events.contains("quality_check_run") && !events.contains("import_started")
                {
                    &[("northwind", 41.0), ("pinecrest", 77.0)]
                } else {
                    // Weekly active users over the core actions.
                    &[
                        ("northwind", 31.0),
                        ("pinecrest", 96.0),
                        ("quillstack", 22.0),
                    ]
                };
                let wanted: Vec<String> = q
                    .filters
                    .iter()
                    .filter(|f| f.field == "account_id")
                    .flat_map(|f| {
                        f.value
                            .as_ref()
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default()
                    })
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                AdHocResult::Breakdown {
                    rows: by_account
                        .iter()
                        .filter(|(a, _)| wanted.is_empty() || wanted.iter().any(|w| w == a))
                        .map(|(a, v)| BreakdownRow {
                            values: BTreeMap::from([("account_id".to_owned(), (*a).to_owned())]),
                            value: Some(*v),
                            units: None,
                        })
                        .collect(),
                    meta: meta(),
                }
            }
            AdHocQuery::Trend(_) => AdHocResult::Trend {
                series: vec![Series {
                    id: Some("A".into()),
                    segment: BTreeMap::new(),
                    points: (0..28)
                        .map(|d| Point {
                            t: format!("2026-10-{:02}T00:00:00Z", 1 + d).parse().unwrap(),
                            value: Some(f64::from(d)),
                            numerator: None,
                            denominator: None,
                            units: None,
                            complete: true,
                        })
                        .collect(),
                }],
                compare: None,
                meta: meta(),
            },
            _ => return Err(AnalyticsError::Internal),
        })
    }
    async fn evaluate(
        &self,
        _: &Ctx,
        _: &str,
        _: EvaluateRequest,
    ) -> Result<EvaluateResult, AnalyticsError> {
        Err(AnalyticsError::Internal)
    }
    async fn compile_unit_values(
        &self,
        _: &Ctx,
        _: MetricRef,
        _: UnitType,
        _: ExposureSource,
        _: ExposureWindow,
        _: Option<SpecDuration>,
    ) -> Result<CompiledUnitValues, AnalyticsError> {
        Err(AnalyticsError::Internal)
    }
}

/// The accounts of the fixture namespace, one linked to a CRM company.
struct Accounts {
    company: Uuid,
    revenue_calls: Mutex<u32>,
}

fn card(id: &str, name: Option<&str>, company: Option<Uuid>) -> AccountCard {
    AccountCard {
        namespace: NS.to_owned(),
        account_id: id.to_owned(),
        name: name.map(str::to_owned),
        created_at: "2026-09-01T00:00:00Z".parse().unwrap(),
        company_id: company,
    }
}

#[async_trait]
impl AccountDirectory for Accounts {
    async fn accounts(
        &self,
        _: &Ctx,
        namespace: Option<&str>,
        search: Option<&str>,
        _: u32,
    ) -> Result<Vec<AccountCard>, AnalyticsError> {
        let all = vec![
            card("quillstack", Some("Quillstack"), None),
            card("northwind", Some("Northwind"), Some(self.company)),
            card("pinecrest", Some("Pinecrest"), None),
            card("kestrel", None, None),
        ];
        Ok(all
            .into_iter()
            .filter(|a| namespace.is_none_or(|n| a.namespace == n))
            .filter(|a| {
                search.is_none_or(|s| {
                    a.name
                        .as_deref()
                        .unwrap_or(&a.account_id)
                        .to_lowercase()
                        .contains(&s.to_lowercase())
                })
            })
            .collect())
    }
    async fn account(
        &self,
        cx: &Ctx,
        namespace: &str,
        account_id: &str,
    ) -> Result<Option<AccountCard>, AnalyticsError> {
        Ok(self
            .accounts(cx, Some(namespace), None, 1000)
            .await?
            .into_iter()
            .find(|a| a.account_id == account_id))
    }
    async fn account_revenue(
        &self,
        _: &Ctx,
        accounts: &[(String, String)],
    ) -> Result<Vec<AccountRevenue>, AnalyticsError> {
        *self.revenue_calls.lock().unwrap() += 1;
        Ok(accounts
            .iter()
            .filter(|(_, a)| a == "northwind")
            .map(|(n, a)| AccountRevenue {
                namespace: n.clone(),
                account_id: a.clone(),
                mrr_cents: 45_000,
                currency: "usd".into(),
                plan: Some("team".into()),
                status: "paying".into(),
            })
            .collect())
    }
}

#[derive(Default)]
struct Usage {
    published: Mutex<Vec<(String, Vec<AccountUsage>)>>,
}

#[async_trait]
impl UsagePublisher for Usage {
    async fn publish_usage(
        &self,
        _: &Ctx,
        day: Date,
        rows: Vec<AccountUsage>,
    ) -> Result<UsagePublished, AnalyticsError> {
        let emitted = rows.len();
        self.published.lock().unwrap().push((day.to_string(), rows));
        Ok(UsagePublished {
            emitted,
            skipped: false,
        })
    }
}

struct World {
    t: TestApp,
    deps: ProductDeps,
    numbers: Arc<Numbers>,
    accounts: Arc<Accounts>,
    usage: Arc<Usage>,
}

async fn world(available: bool) -> World {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, &[]);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    let p = &t.app.platform;
    p.graph
        .sync_registry(&p.db, &Ctx::system("product.tests", t.clock.clone()))
        .await
        .unwrap();
    // A real CRM company with an open deal: the chip's name and stage come from it.
    let crm = wrapt_app::modules::crm::service(p);
    let company = crm
        .create_company(
            &support::session_cx(&t, MAYA, Role::Admin, 60),
            serde_json::from_value(json!({
                "name": "Northwind Traders", "website": "northwind-traders.example", "deal": {}
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let numbers = Arc::new(Numbers {
        queries: Mutex::new(Vec::new()),
        available,
    });
    let accounts = Arc::new(Accounts {
        company: company.id.as_uuid(),
        revenue_calls: Mutex::new(0),
    });
    let usage = Arc::new(Usage::default());
    let mut deps = wrapt_app::modules::product::deps(p);
    deps.query = numbers.clone();
    deps.accounts = accounts.clone();
    deps.usage = usage.clone();
    World {
        t,
        deps,
        numbers,
        accounts,
        usage,
    }
}

impl World {
    fn cx(&self, user: wrapt_core::id::UserId, classes: &[DataClass]) -> Ctx {
        let principal = Principal::new(user, Role::Member, PrincipalKind::Session)
            .with_data_classes(DataClassSet::from_iter(classes.iter().copied()));
        let clock: Arc<dyn Clock> = self.t.clock.clone();
        Ctx::builder(Actor::User { user_id: user }, principal, clock)
            .build()
            .unwrap()
    }
}

#[tokio::test]
async fn the_list_is_ordered_by_active_users_with_company_chips_metrics_and_no_revenue() {
    let w = world(true).await;
    let s = service(w.deps.clone());
    let list = s
        .workspaces(&w.cx(TOM, &[]), ListWorkspaces::default())
        .await
        .unwrap();
    // Most active first, then by name: the account without a name shows its key.
    let names: Vec<_> = list.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, ["Pinecrest", "Northwind", "Quillstack", "kestrel"]);
    assert_eq!(
        list.items
            .iter()
            .map(|i| i.weekly_active_users)
            .collect::<Vec<_>>(),
        [96, 31, 22, 0]
    );
    assert_eq!(list.total, 4);
    assert_eq!(list.next_cursor, None);
    // The account metric columns are the mockup's two; values per account, zero where unlisted.
    assert_eq!(
        list.columns
            .iter()
            .map(|c| c.label.as_str())
            .collect::<Vec<_>>(),
        ["Imports, 7d", "Quality Check runs, 7d"]
    );
    let northwind = &list.items[1];
    assert_eq!(
        northwind
            .metrics
            .iter()
            .map(|m| m.value)
            .collect::<Vec<_>>(),
        [212.0, 41.0]
    );
    assert_eq!(
        list.items[3]
            .metrics
            .iter()
            .map(|m| m.value)
            .collect::<Vec<_>>(),
        [0.0, 0.0]
    );
    // The CRM chip: key, name and the stage of the open deal, from the real CRM.
    let chip = northwind.company.as_ref().expect("a company chip");
    assert_eq!(chip.key, "C-1");
    assert_eq!(chip.name, "Northwind Traders");
    assert_eq!(chip.stage.as_ref().unwrap().key, "inbound");
    assert!(!chip.stage.as_ref().unwrap().label.is_empty());
    assert!(list.items[0].company.is_none());
    // Without dc:revenue: no MRR, no plan, and Revenue is never asked.
    assert!(!list.revenue);
    assert!(list.items.iter().all(|i| i.revenue.is_none()));
    assert_eq!(*w.accounts.revenue_calls.lock().unwrap(), 0);
}

#[tokio::test]
async fn mrr_and_plan_appear_only_for_callers_with_the_revenue_class() {
    let w = world(true).await;
    let s = service(w.deps.clone());
    let list = s
        .workspaces(&w.cx(TOM, &[DataClass::Revenue]), ListWorkspaces::default())
        .await
        .unwrap();
    assert!(list.revenue);
    let northwind = list.items.iter().find(|i| i.name == "Northwind").unwrap();
    let revenue = northwind.revenue.as_ref().unwrap();
    assert_eq!(
        (revenue.mrr_cents, revenue.plan.as_deref()),
        (45_000, Some("team"))
    );
    assert_eq!(revenue.status, "paying");
    assert!(
        list.items
            .iter()
            .filter(|i| i.name != "Northwind")
            .all(|i| i.revenue.is_none())
    );
    // The same account through the detail.
    let detail = s
        .workspace(&w.cx(TOM, &[DataClass::Revenue]), NS, "northwind")
        .await
        .unwrap();
    assert_eq!(detail.workspace.revenue.as_ref().unwrap().mrr_cents, 45_000);
    let plain = s.workspace(&w.cx(TOM, &[]), NS, "northwind").await.unwrap();
    assert!(plain.workspace.revenue.is_none());
}

#[tokio::test]
async fn paging_search_and_bad_input() {
    let w = world(true).await;
    let s = service(w.deps.clone());
    let cx = w.cx(TOM, &[]);
    let first = s
        .workspaces(
            &cx,
            ListWorkspaces {
                limit: Some(3),
                ..ListWorkspaces::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(first.items.len(), 3);
    assert_eq!(first.next_cursor.as_deref(), Some("o:3"));
    let rest = s
        .workspaces(
            &cx,
            ListWorkspaces {
                limit: Some(3),
                cursor: first.next_cursor,
                ..ListWorkspaces::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        rest.items
            .iter()
            .map(|i| i.name.as_str())
            .collect::<Vec<_>>(),
        ["kestrel"]
    );
    assert_eq!(rest.next_cursor, None);
    let found = s
        .workspaces(
            &cx,
            ListWorkspaces {
                q: Some("north".into()),
                ..ListWorkspaces::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(found.items.len(), 1);
    for bad in [
        ListWorkspaces {
            limit: Some(0),
            ..ListWorkspaces::default()
        },
        ListWorkspaces {
            limit: Some(201),
            ..ListWorkspaces::default()
        },
        ListWorkspaces {
            cursor: Some("nope".into()),
            ..ListWorkspaces::default()
        },
    ] {
        assert!(matches!(
            s.workspaces(&cx, bad).await,
            Err(ProductError::Validation(_))
        ));
    }
    assert_eq!(
        s.workspace(&cx, NS, "missing").await.unwrap_err(),
        ProductError::NotFound
    );
}

#[tokio::test]
async fn the_detail_carries_28_days_and_no_analytics_store_is_unavailable() {
    let w = world(true).await;
    let s = service(w.deps.clone());
    let detail = s.workspace(&w.cx(TOM, &[]), NS, "pinecrest").await.unwrap();
    assert_eq!(detail.workspace.weekly_active_users, 96);
    assert_eq!(detail.activity.len(), 28);
    assert_eq!(detail.columns.len(), 2);

    let off = world(false).await;
    let s = service(off.deps.clone());
    assert_eq!(
        s.workspaces(&off.cx(TOM, &[]), ListWorkspaces::default())
            .await
            .unwrap_err(),
        ProductError::Unavailable
    );
}

#[tokio::test]
async fn the_daily_job_publishes_the_previous_utc_day_for_every_account() {
    let w = world(true).await;
    let published = run_account_usage(&w.deps, w.t.clock.clone()).await.unwrap();
    assert_eq!(published.emitted, 4);
    let calls = w.usage.published.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    let (day, rows) = &calls[0];
    let today =
        w.t.clock
            .now()
            .as_jiff()
            .to_zoned(jiff::tz::TimeZone::UTC)
            .date();
    assert_eq!(day, &today.yesterday().unwrap().to_string());
    let of = |a: &str| {
        rows.iter()
            .find(|r| r.account_id == a)
            .unwrap()
            .active_users_7d
    };
    assert_eq!(
        (
            of("pinecrest"),
            of("northwind"),
            of("quillstack"),
            of("kestrel")
        ),
        (96, 31, 22, 0)
    );
    // The read covers the seven UTC days ending on that day.
    let range = w.numbers.queries.lock().unwrap()[0]["range"].clone();
    assert_eq!(range["to"].as_str().unwrap()[..10], today.to_string());

    // Without an analytics store the day is skipped, never published as zeros.
    let off = world(false).await;
    let report = run_account_usage(&off.deps, off.t.clock.clone())
        .await
        .unwrap();
    assert!(report.skipped);
    assert!(off.usage.published.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_signal_source_answers_one_usage_fact_per_account_and_day_and_the_crm_accepts_them() {
    let w = world(true).await;
    let source = product_signal_source(w.numbers.clone(), w.deps.settings.clone(), true);
    let sys = Ctx::system("product.tests", w.t.clock.clone());
    let account = |id: &str| AccountRef::parse(&format!("{NS}:{id}")).unwrap();
    let range = |id: &str| AccountRange {
        account: account(id),
        from: "2026-10-26".parse().unwrap(),
        to: "2026-10-27".parse().unwrap(),
    };
    let facts = source
        .product_usage(&sys, &[range("northwind"), range("ghost")])
        .await
        .unwrap();
    assert_eq!(
        facts.len(),
        4,
        "two accounts, two days: zero-valued where there was no activity"
    );
    let usage: Vec<_> = facts
        .iter()
        .map(|f| match f {
            CompanyFact::ProductUsage(u) => (
                u.account.account_id.clone(),
                u.date.to_string(),
                u.active_users_7d,
            ),
            other => panic!("{other:?}"),
        })
        .collect();
    assert!(usage.contains(&("northwind".into(), "2026-10-26".into(), 31)));
    assert!(usage.contains(&("ghost".into(), "2026-10-27".into(), 0)));
    // Without a store the source says nothing (zeros would retract real days).
    let none = product_signal_source(w.numbers.clone(), w.deps.settings.clone(), false);
    assert!(
        none.product_usage(&sys, &[range("northwind")])
            .await
            .unwrap()
            .is_empty()
    );
    // The CRM's own feed takes the facts (the account is not linked yet: nothing to attach to).
    let feed = wrapt_app::modules::crm::signal_feed(&w.t.app.platform);
    for fact in facts {
        feed.apply(&sys, fact).await.unwrap();
    }
}
