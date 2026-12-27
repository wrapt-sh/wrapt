//! The metric catalog service on a real Postgres (plan DT4 A4, D4 to D6, D15): creation,
//! versions, display patches, optimistic concurrency, agent refusal, the two-person
//! certification rule, deprecation, listing, YAML input, guests, authorization by source and the
//! immutability of stored versions. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_analytics::{AnalyticsDeps, Service, module_events, module_graph, service};
use wrapt_analytics_api::{
    AnalyticsError, CatalogService, CreateMetric, ListMetrics, MetricSource, MetricStatus,
    NewMetricVersion, UpdateMetric,
};
use wrapt_core::actor::{AgentInfo, AgentKind};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, DataClass, DataClassSet, Principal, PrincipalKind, Role, ScopeSet,
};
use wrapt_core::time::ManualClock;
use wrapt_core::{Actor, Ctx, Version};
use wrapt_events::Events;
use wrapt_graph::{Graph, GraphRegistry, OutboxSink};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
use wrapt_testkit::{TestDb, manual_clock};

const CONVERSION: &str = include_str!("../yaml/conversion.yaml");
const NEW_MRR: &str = include_str!("../yaml/new_mrr.yaml");

fn user(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(
        0x0192_0000_0000_7000_8000_0000_0000_0000 + n,
    ))
}
fn member(n: u128) -> Principal {
    Principal::new(user(n), Role::Member, PrincipalKind::Session)
}
fn admin(n: u128) -> Principal {
    Principal::new(user(n), Role::Admin, PrincipalKind::Session)
}
fn guest(n: u128) -> Principal {
    Principal::new(user(n), Role::Guest, PrincipalKind::Session)
}
/// A member who may read revenue data.
fn revenue_member(n: u128) -> Principal {
    member(n).with_data_classes(DataClassSet::from_iter([DataClass::Revenue]))
}
fn token(n: u128, scopes: &[&str]) -> Principal {
    let scopes: ScopeSet = serde_json::from_value(json!(scopes)).unwrap();
    Principal::new(user(n), Role::Member, PrincipalKind::Pat).with_scopes(scopes)
}

struct Fx {
    test: TestDb,
    clock: Arc<ManualClock>,
    svc: Service,
    settings: Settings,
}

impl Fx {
    async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        let clock = manual_clock();
        let mut config = IdentityConfig::new("https://wrapt.example".parse().unwrap());
        config.workspace_domains = vec!["wrapt.example".to_owned()];
        let identity = Identity::new(
            IdentityDeps {
                db: test.db().clone(),
                clock: clock.clone(),
                sink: Arc::new(TracingSink),
                membership: Vec::new(),
            },
            config,
            &RuntimeEnv {
                env_name: "development".into(),
                listen_addrs: vec!["127.0.0.1:0".parse().unwrap()],
                in_container: false,
            },
        )
        .unwrap();
        let emails: Vec<String> = (1..=9).map(|n| format!("user{n}@wrapt.example")).collect();
        let handles: Vec<String> = (1..=9).map(|n| format!("@user{n}")).collect();
        let seeds: Vec<_> = (1..=9)
            .map(|n| SeedUser {
                id: user(n),
                email: &emails[usize::try_from(n - 1).unwrap()],
                handle: &handles[usize::try_from(n - 1).unwrap()],
                display_name: "Fictional person",
                role: if n == 3 { Role::Guest } else { Role::Member },
            })
            .collect();
        identity.seed_users(&seeds).await.unwrap();
        let events = Events::builder()
            .module(wrapt_graph::events::module_events())
            .module(module_events())
            .build()
            .unwrap();
        let graph = Graph::with_sink(
            GraphRegistry::builder()
                .module(module_graph())
                .build()
                .unwrap(),
            Arc::new(OutboxSink::new(events.clone())),
        );
        let cx = Ctx::system("analytics.tests", clock.clone());
        graph.sync_registry(test.db(), &cx).await.unwrap();
        let settings = Settings::new(
            test.db().clone(),
            clock.clone(),
            SettingsRegistry::build(
                wrapt_analytics::settings()
                    .into_iter()
                    .map(|s| ("analytics".into(), s))
                    .collect(),
            )
            .unwrap(),
            SettingsConfig::default(),
        );
        let svc = service(AnalyticsDeps {
            db: test.db().clone(),
            settings: settings.clone(),
            clock: clock.clone(),
            graph,
            events,
            identity: identity.clone(),
            clickhouse: None,
            archive: None,
            jobs: wrapt_jobs::LateJobs::new(),
        });
        Self {
            test,
            clock,
            svc,
            settings,
        }
    }

    fn cx(&self, principal: Principal) -> Ctx {
        Ctx::builder(
            Actor::User {
                user_id: principal.user_id,
            },
            principal,
            self.clock.clone(),
        )
        .build()
        .unwrap()
    }

    fn agent_cx(&self, kind: AgentKind) -> Ctx {
        let info = AgentInfo {
            kind,
            reference: match kind {
                AgentKind::Thread => "TH-1",
                AgentKind::LoopRun => "L-3/run-42",
                AgentKind::Ask => "ask:0192f000-0000-7000-8000-00000000a5c1",
            }
            .parse()
            .unwrap(),
            grant_id: GrantId::new(),
            provider: "codex".to_owned(),
        };
        let principal = Principal::new(user(1), Role::Member, PrincipalKind::Agent).with_agent(
            AgentScope::new(
                info.grant_id,
                info.reference.clone(),
                "2030-01-01T00:00:00Z".parse().unwrap(),
            ),
        );
        Ctx::builder(
            Actor::Agent {
                user_id: user(1),
                agent: info,
            },
            principal,
            self.clock.clone(),
        )
        .build()
        .unwrap()
    }

    /// Sets the certifier group of a namespace.
    async fn certifiers(&self, namespace: &str, users: &[u128]) {
        let ids: Vec<Uuid> = users.iter().map(|n| user(*n).as_uuid()).collect();
        sqlx::query(
            "INSERT INTO settings.value (key, value, version, updated_by, updated_at)
             VALUES ('analytics.metric_certifiers', $1, 1, $2, $3)
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value,
                                             version = settings.value.version + 1",
        )
        .bind(json!({ namespace: ids }))
        .bind(json!({"type": "user", "user_id": user(1)}))
        .bind(self.clock_now())
        .execute(self.test.admin())
        .await
        .unwrap();
        self.settings.load().await.unwrap();
    }

    fn clock_now(&self) -> wrapt_core::Timestamp {
        self.cx(member(1)).now()
    }

    async fn create(&self, who: Principal, spec: Value) -> wrapt_analytics_api::MetricView {
        CatalogService::create(
            &self.svc,
            &self.cx(who),
            CreateMetric {
                spec: Some(serde_json::from_value(spec).unwrap()),
                yaml: None,
            },
        )
        .await
        .unwrap()
    }

    async fn outbox(&self, kind: &str) -> Vec<sqlx::postgres::PgRow> {
        sqlx::query("SELECT * FROM events.outbox WHERE type = $1 ORDER BY occurred_at, id")
            .bind(kind)
            .fetch_all(self.test.admin())
            .await
            .unwrap()
    }
}

/// The ADR conversion example, owned by user 4 (the fixture's owner id is not a seeded user).
fn conversion_yaml() -> String {
    CONVERSION.replace(
        "00000000-0000-7000-8000-0000000000a1",
        &user(4).as_uuid().to_string(),
    )
}

fn unique(slug: &str) -> Value {
    json!({
        "slug": slug, "name": "Weekly active workspaces", "source": "product",
        "namespace": "toucan", "type": "unique", "unit": "account",
        "event": "workspace_created", "grain": "week",
    })
}

fn reason(error: &AnalyticsError) -> &'static str {
    error.reason()
}

#[tokio::test]
async fn create_makes_version_one_a_draft_with_event_and_graph_entity() {
    let fx = Fx::new().await;
    let view = fx.create(member(1), unique("weekly_active")).await;
    assert_eq!(view.key, "MET-1");
    assert_eq!(view.status, MetricStatus::Draft);
    assert_eq!((view.current_version, view.certified_version), (1, None));
    assert!(!view.pending_version);
    assert_eq!(view.owner_id, Some(user(1).as_uuid()));
    assert!(view.yaml.contains("slug: weekly_active"));
    assert_eq!(
        view.sentence,
        "Unique accounts with workspace_created, weekly"
    );
    let events = fx.outbox("analytics.metric.created").await;
    assert_eq!(events.len(), 1);
    let (title, chip): (String, Option<String>) =
        sqlx::query_as("SELECT title, chip_state FROM graph.entity WHERE id = $1")
            .bind(view.id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(title, "Weekly active workspaces");
    assert_eq!(chip.as_deref(), Some("draft"));
    let second = fx.create(member(1), unique("another_one")).await;
    assert_eq!(second.key, "MET-2");
}

#[tokio::test]
async fn the_same_slug_in_a_namespace_conflicts_and_invalid_specs_are_422() {
    let fx = Fx::new().await;
    fx.create(member(1), unique("weekly_active")).await;
    let again = CatalogService::create(
        &fx.svc,
        &fx.cx(member(1)),
        CreateMetric {
            spec: Some(serde_json::from_value(unique("weekly_active")).unwrap()),
            yaml: None,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(again, AnalyticsError::Conflict(_)), "{again:?}");
    let mut bad = unique("bad_one");
    bad["event"] = json!("Not An Event");
    let error = CatalogService::create(
        &fx.svc,
        &fx.cx(member(1)),
        CreateMetric {
            spec: Some(serde_json::from_value(bad).unwrap()),
            yaml: None,
        },
    )
    .await
    .unwrap_err();
    let AnalyticsError::Invalid(errors) = error else {
        panic!("{error:?}")
    };
    assert_eq!(errors[0].pointer, "/event");
    let mut quantile = unique("quantile_one");
    quantile["type"] = json!("quantile");
    let error = CatalogService::create(
        &fx.svc,
        &fx.cx(member(1)),
        CreateMetric {
            spec: Some(serde_json::from_value(quantile).unwrap()),
            yaml: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(reason(&error), "unsupported_metric_type");
    // An unknown owner is a 422 at /owner.
    let mut owned = unique("owned_one");
    owned["owner"] = json!(Uuid::from_u128(77).to_string());
    let error = CatalogService::create(
        &fx.svc,
        &fx.cx(member(1)),
        CreateMetric {
            spec: Some(serde_json::from_value(owned).unwrap()),
            yaml: None,
        },
    )
    .await
    .unwrap_err();
    let AnalyticsError::Invalid(errors) = error else {
        panic!("{error:?}")
    };
    assert_eq!(errors[0].pointer, "/owner");
}

#[tokio::test]
async fn an_owner_handle_resolves_to_the_user_id() {
    let fx = Fx::new().await;
    let mut spec = unique("handle_owned");
    spec["owner"] = json!("@user4");
    let view = CatalogService::create(
        &fx.svc,
        &fx.cx(member(1)),
        CreateMetric {
            spec: Some(serde_json::from_value(spec).unwrap()),
            yaml: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(view.owner_id, Some(user(4).as_uuid()));
    assert_eq!(
        view.spec.owner.as_deref(),
        Some(user(4).as_uuid().to_string().as_str())
    );
    let mut spec = unique("nobody_owned");
    spec["owner"] = json!("@nobody");
    let error = CatalogService::create(
        &fx.svc,
        &fx.cx(member(1)),
        CreateMetric {
            spec: Some(serde_json::from_value(spec).unwrap()),
            yaml: None,
        },
    )
    .await
    .unwrap_err();
    let AnalyticsError::Invalid(errors) = error else {
        panic!("{error:?}")
    };
    assert_eq!(errors[0].pointer, "/owner");
}

#[tokio::test]
async fn yaml_input_creates_and_renders_the_metric() {
    let fx = Fx::new().await;
    let view = CatalogService::create(
        &fx.svc,
        &fx.cx(member(1)),
        CreateMetric {
            spec: None,
            yaml: Some(conversion_yaml()),
        },
    )
    .await
    .unwrap();
    assert_eq!(view.slug, "activation_7d");
    assert_eq!(view.owner_id, Some(user(4).as_uuid()));
    assert!(view.sentence.starts_with("Share of accounts with"));
    let error = CatalogService::create(
        &fx.svc,
        &fx.cx(member(1)),
        CreateMetric {
            spec: None,
            yaml: Some("slug: [".to_owned()),
        },
    )
    .await
    .unwrap_err();
    let AnalyticsError::Invalid(errors) = error else {
        panic!("{error:?}")
    };
    assert_eq!(errors[0].pointer, "/yaml");
    let both = CatalogService::create(
        &fx.svc,
        &fx.cx(member(1)),
        CreateMetric {
            spec: Some(serde_json::from_value(unique("both_one")).unwrap()),
            yaml: Some(conversion_yaml()),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(reason(&both), "validation_failed");
}

async fn new_version(
    fx: &Fx,
    who: Principal,
    key: &str,
    spec: Value,
    expected: Version,
) -> Result<wrapt_analytics_api::MetricView, AnalyticsError> {
    CatalogService::new_version(
        &fx.svc,
        &fx.cx(who),
        key,
        NewMetricVersion {
            spec: Some(serde_json::from_value(spec).unwrap()),
            yaml: None,
        },
        expected,
    )
    .await
}

#[tokio::test]
async fn an_unchanged_computation_is_refused_and_a_changed_one_makes_version_two() {
    let fx = Fx::new().await;
    let v1 = fx.create(member(1), unique("weekly_active")).await;
    // Display fields alone do not make a version.
    let mut renamed = unique("weekly_active");
    renamed["name"] = json!("Renamed");
    renamed["tags"] = json!(["growth"]);
    let error = new_version(&fx, member(1), "MET-1", renamed, v1.version)
        .await
        .unwrap_err();
    assert_eq!(error, AnalyticsError::NoComputationChange);
    assert!(fx.outbox("analytics.metric.versioned").await.is_empty());

    let mut changed = unique("weekly_active");
    changed["event"] = json!(["workspace_created", "workspace_joined"]);
    changed["name"] = json!("Weekly active, two events");
    let v2 = new_version(&fx, member(2), "MET-1", changed, v1.version)
        .await
        .unwrap();
    assert_eq!(v2.current_version, 2);
    assert_eq!(v2.name, "Weekly active, two events");
    assert!(v2.version > v1.version);
    let events = fx.outbox("analytics.metric.versioned").await;
    assert_eq!(events.len(), 1);
    let (title,): (String,) = sqlx::query_as("SELECT title FROM graph.entity WHERE id = $1")
        .bind(v2.id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(title, "Weekly active, two events");
    let versions = CatalogService::versions(&fx.svc, &fx.cx(member(1)), "MET-1")
        .await
        .unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0].version, 1);
    assert_ne!(versions[0].computation_hash, versions[1].computation_hash);
    assert_eq!(versions[0].created_by, Some(user(1).as_uuid()));
    assert_eq!(versions[1].created_by, Some(user(2).as_uuid()));
    // Slug, namespace and source cannot change between versions.
    let mut moved = unique("renamed_slug");
    moved["event"] = json!("something_else");
    let error = new_version(&fx, member(1), "MET-1", moved, v2.version)
        .await
        .unwrap_err();
    let AnalyticsError::Invalid(errors) = error else {
        panic!("{error:?}")
    };
    assert_eq!(errors[0].pointer, "/slug");
}

#[tokio::test]
async fn a_display_patch_keeps_the_version_and_checks_if_match() {
    let fx = Fx::new().await;
    let v1 = fx.create(member(1), unique("weekly_active")).await;
    let patched = CatalogService::update(
        &fx.svc,
        &fx.cx(member(2)),
        "MET-1",
        UpdateMetric {
            name: Some("Renamed".into()),
            tags: Some(vec!["growth".into(), "weekly".into()]),
            precompute_segments: Some(vec!["country".into()]),
            ..UpdateMetric::default()
        },
        v1.version,
    )
    .await
    .unwrap();
    assert_eq!(patched.current_version, 1);
    assert_eq!(patched.name, "Renamed");
    assert_eq!(patched.spec.name, "Renamed");
    assert_eq!(patched.tags, ["growth", "weekly"]);
    assert_eq!(patched.precompute_segments, ["country"]);
    assert!(patched.version > v1.version);
    assert!(fx.outbox("analytics.metric.versioned").await.is_empty());
    let (title,): (String,) = sqlx::query_as("SELECT title FROM graph.entity WHERE id = $1")
        .bind(v1.id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(title, "Renamed");
    // The stale version is a conflict that names the current one.
    let stale = CatalogService::update(
        &fx.svc,
        &fx.cx(member(2)),
        "MET-1",
        UpdateMetric {
            name: Some("Again".into()),
            ..UpdateMetric::default()
        },
        v1.version,
    )
    .await
    .unwrap_err();
    assert_eq!(
        stale,
        AnalyticsError::VersionConflict {
            current: patched.version
        }
    );
    let bad = CatalogService::update(
        &fx.svc,
        &fx.cx(member(2)),
        "MET-1",
        UpdateMetric {
            precompute_segments: Some(vec!["not_a_field".into()]),
            ..UpdateMetric::default()
        },
        patched.version,
    )
    .await
    .unwrap_err();
    let AnalyticsError::Invalid(errors) = bad else {
        panic!("{bad:?}")
    };
    assert_eq!(errors[0].pointer, "/precompute_segments/0");
    let missing = CatalogService::update(
        &fx.svc,
        &fx.cx(member(2)),
        "MET-99",
        UpdateMetric::default(),
        Version::INITIAL,
    )
    .await
    .unwrap_err();
    assert_eq!(missing, AnalyticsError::NotFound);
}

#[tokio::test]
async fn agents_cannot_change_the_catalog() {
    let fx = Fx::new().await;
    let v1 = fx.create(member(1), unique("weekly_active")).await;
    fx.certifiers("toucan", &[2]).await;
    for kind in [AgentKind::Thread, AgentKind::LoopRun] {
        let cx = fx.agent_cx(kind);
        let results = [
            CatalogService::create(
                &fx.svc,
                &cx,
                CreateMetric {
                    spec: Some(serde_json::from_value(unique("by_agent")).unwrap()),
                    yaml: None,
                },
            )
            .await
            .err(),
            CatalogService::new_version(
                &fx.svc,
                &cx,
                "MET-1",
                NewMetricVersion {
                    spec: Some(serde_json::from_value(unique("weekly_active")).unwrap()),
                    yaml: None,
                },
                v1.version,
            )
            .await
            .err(),
            CatalogService::update(&fx.svc, &cx, "MET-1", UpdateMetric::default(), v1.version)
                .await
                .err(),
            CatalogService::certify(&fx.svc, &cx, "MET-1", v1.version)
                .await
                .err(),
            CatalogService::deprecate(&fx.svc, &cx, "MET-1", v1.version)
                .await
                .err(),
        ];
        for error in results {
            assert_eq!(error, Some(AnalyticsError::AgentWriteUnavailable));
            assert_eq!(
                reason(&AnalyticsError::AgentWriteUnavailable),
                "agent_write_unavailable"
            );
        }
        // Reading stays open to an agent that holds the scope (a session-like agent here).
        let _ = CatalogService::get(&fx.svc, &cx, "MET-1").await;
    }
    let now = CatalogService::get(&fx.svc, &fx.cx(member(1)), "MET-1")
        .await
        .unwrap();
    assert_eq!(now.version, v1.version);
}

#[tokio::test]
async fn certification_needs_a_configured_group_even_for_admins() {
    let fx = Fx::new().await;
    let v1 = fx.create(member(1), unique("weekly_active")).await;
    for who in [admin(9), member(1)] {
        let error = CatalogService::certify(&fx.svc, &fx.cx(who), "MET-1", v1.version)
            .await
            .unwrap_err();
        assert_eq!(error, AnalyticsError::CertifiersNotConfigured);
        assert_eq!(reason(&error), "certifiers_not_configured");
        assert_eq!(error.http_status(), 409);
    }
    // A group for another namespace does not help.
    fx.certifiers("other", &[2]).await;
    let error = CatalogService::certify(&fx.svc, &fx.cx(member(2)), "MET-1", v1.version)
        .await
        .unwrap_err();
    assert_eq!(error, AnalyticsError::CertifiersNotConfigured);
    let still = CatalogService::get(&fx.svc, &fx.cx(member(1)), "MET-1")
        .await
        .unwrap();
    assert_eq!(still.status, MetricStatus::Draft);
}

#[tokio::test]
async fn two_people_certify_a_version() {
    let fx = Fx::new().await;
    let v1 = fx.create(member(1), unique("weekly_active")).await;
    fx.certifiers("toucan", &[2, 4]).await;
    // The owner alone approves: still a draft, one record, no event.
    let owner_only = CatalogService::certify(&fx.svc, &fx.cx(member(1)), "MET-1", v1.version)
        .await
        .unwrap();
    assert_eq!(owner_only.status, MetricStatus::Draft);
    assert_eq!(owner_only.certified_version, None);
    assert_eq!(owner_only.certifications.len(), 1);
    assert_eq!(owner_only.certifications[0].role, "owner");
    assert!(fx.outbox("analytics.metric.certified").await.is_empty());
    // Approving twice changes nothing.
    let twice = CatalogService::certify(&fx.svc, &fx.cx(member(1)), "MET-1", owner_only.version)
        .await
        .unwrap();
    assert_eq!(twice.version, owner_only.version);
    assert_eq!(twice.certifications.len(), 1);
    // An admin who is not in the group is refused, and so is a plain member.
    for who in [admin(9), member(5)] {
        let error = CatalogService::certify(&fx.svc, &fx.cx(who), "MET-1", twice.version)
            .await
            .unwrap_err();
        assert_eq!(error, AnalyticsError::Forbidden);
    }
    // A group member completes it.
    let done = CatalogService::certify(&fx.svc, &fx.cx(member(2)), "MET-1", twice.version)
        .await
        .unwrap();
    assert_eq!(done.status, MetricStatus::Certified);
    assert_eq!(done.certified_version, Some(1));
    assert!(!done.pending_version);
    assert_eq!(done.certifications.len(), 2);
    let events = fx.outbox("analytics.metric.certified").await;
    assert_eq!(events.len(), 1);
    let (chip,): (Option<String>,) =
        sqlx::query_as("SELECT chip_state FROM graph.entity WHERE id = $1")
            .bind(done.id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(chip.as_deref(), Some("certified"));
    // A second certifier changes nothing and emits nothing more.
    let again = CatalogService::certify(&fx.svc, &fx.cx(member(4)), "MET-1", done.version)
        .await
        .unwrap();
    assert_eq!(again.certified_version, Some(1));
    assert_eq!(fx.outbox("analytics.metric.certified").await.len(), 1);
}

#[tokio::test]
async fn the_owner_cannot_also_be_the_certifier() {
    let fx = Fx::new().await;
    let v1 = fx.create(member(1), unique("weekly_active")).await;
    // The owner is in the group too: their one approval counts as the owner's.
    fx.certifiers("toucan", &[1]).await;
    let first = CatalogService::certify(&fx.svc, &fx.cx(member(1)), "MET-1", v1.version)
        .await
        .unwrap();
    let second = CatalogService::certify(&fx.svc, &fx.cx(member(1)), "MET-1", first.version)
        .await
        .unwrap();
    assert_eq!(second.status, MetricStatus::Draft);
    assert_eq!(second.certifications.len(), 1);
    assert_eq!(second.certifications[0].role, "owner");
    assert!(fx.outbox("analytics.metric.certified").await.is_empty());
}

#[tokio::test]
async fn a_new_version_of_a_certified_metric_keeps_serving_the_certified_one() {
    let fx = Fx::new().await;
    let v1 = fx.create(member(1), unique("weekly_active")).await;
    fx.certifiers("toucan", &[2]).await;
    let a = CatalogService::certify(&fx.svc, &fx.cx(member(1)), "MET-1", v1.version)
        .await
        .unwrap();
    let certified = CatalogService::certify(&fx.svc, &fx.cx(member(2)), "MET-1", a.version)
        .await
        .unwrap();
    let mut changed = unique("weekly_active");
    changed["event"] = json!("workspace_joined");
    let v2 = new_version(&fx, member(1), "MET-1", changed, certified.version)
        .await
        .unwrap();
    assert_eq!(v2.current_version, 2);
    assert_eq!(v2.certified_version, Some(1));
    assert!(v2.pending_version);
    assert_eq!(v2.status, MetricStatus::Certified);
    // Approvals belong to a version: version 2 starts without any.
    assert!(v2.certifications.is_empty());
    let a2 = CatalogService::certify(&fx.svc, &fx.cx(member(1)), "MET-1", v2.version)
        .await
        .unwrap();
    let c2 = CatalogService::certify(&fx.svc, &fx.cx(member(2)), "MET-1", a2.version)
        .await
        .unwrap();
    assert_eq!(c2.certified_version, Some(2));
    assert!(!c2.pending_version);
    assert_eq!(fx.outbox("analytics.metric.certified").await.len(), 2);
}

#[tokio::test]
async fn deprecation_is_for_the_owner_or_an_admin() {
    let fx = Fx::new().await;
    let v1 = fx.create(member(1), unique("weekly_active")).await;
    let error = CatalogService::deprecate(&fx.svc, &fx.cx(member(5)), "MET-1", v1.version)
        .await
        .unwrap_err();
    assert_eq!(error, AnalyticsError::Forbidden);
    let by_admin = CatalogService::deprecate(&fx.svc, &fx.cx(admin(9)), "MET-1", v1.version)
        .await
        .unwrap();
    assert_eq!(by_admin.status, MetricStatus::Deprecated);
    assert!(by_admin.deprecated_at.is_some());
    assert_eq!(fx.outbox("analytics.metric.deprecated").await.len(), 1);
    // Again: no second event.
    let again = CatalogService::deprecate(&fx.svc, &fx.cx(member(1)), "MET-1", by_admin.version)
        .await
        .unwrap();
    assert_eq!(again.version, by_admin.version);
    assert_eq!(fx.outbox("analytics.metric.deprecated").await.len(), 1);
    // The definition is still readable; new versions and certification are not allowed.
    let got = CatalogService::get(&fx.svc, &fx.cx(member(5)), "MET-1")
        .await
        .unwrap();
    assert_eq!(got.status, MetricStatus::Deprecated);
    let mut changed = unique("weekly_active");
    changed["event"] = json!("workspace_joined");
    let error = new_version(&fx, member(1), "MET-1", changed, again.version)
        .await
        .unwrap_err();
    assert!(matches!(error, AnalyticsError::Conflict(_)), "{error:?}");
    let (chip,): (Option<String>,) =
        sqlx::query_as("SELECT chip_state FROM graph.entity WHERE id = $1")
            .bind(v1.id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(chip.as_deref(), Some("deprecated"));
}

#[tokio::test]
async fn the_list_filters_and_pages_by_cursor() {
    let fx = Fx::new().await;
    for (i, namespace) in ["toucan", "toucan", "quince", "toucan", "quince"]
        .iter()
        .enumerate()
    {
        let mut spec = unique(&format!("metric_{i}"));
        spec["namespace"] = json!(namespace);
        spec["name"] = json!(format!("Metric number {i}"));
        if i % 2 == 0 {
            spec["tags"] = json!(["even"]);
        }
        fx.create(member(1), spec).await;
    }
    let mut web = unique("web_one");
    web["source"] = json!("web");
    web["name"] = json!("Web one");
    fx.create(member(1), web).await;
    let cx = fx.cx(member(1));
    let all = |filters: ListMetrics| {
        let cx = cx.clone();
        let svc = fx.svc.clone();
        async move { CatalogService::list(&svc, &cx, filters).await.unwrap() }
    };
    let page = all(ListMetrics::default()).await;
    assert_eq!(page.items.len(), 6);
    assert!(page.next_cursor.is_none());
    assert_eq!(page.items[0].key, "MET-1");
    let toucan = all(ListMetrics {
        namespace: Some("toucan".into()),
        ..ListMetrics::default()
    })
    .await;
    assert_eq!(toucan.items.len(), 4);
    let web_only = all(ListMetrics {
        source: Some(MetricSource::Web),
        ..ListMetrics::default()
    })
    .await;
    assert_eq!(web_only.items.len(), 1);
    assert_eq!(web_only.items[0].slug, "web_one");
    let tagged = all(ListMetrics {
        tag: Some("even".into()),
        ..ListMetrics::default()
    })
    .await;
    assert_eq!(tagged.items.len(), 3);
    let drafts = all(ListMetrics {
        status: Some(MetricStatus::Draft),
        ..ListMetrics::default()
    })
    .await;
    assert_eq!(drafts.items.len(), 6);
    let certified = all(ListMetrics {
        status: Some(MetricStatus::Certified),
        ..ListMetrics::default()
    })
    .await;
    assert!(certified.items.is_empty());
    let search = all(ListMetrics {
        q: Some("number 3".into()),
        ..ListMetrics::default()
    })
    .await;
    assert_eq!(search.items.len(), 1);
    assert_eq!(search.items[0].slug, "metric_3");
    // LIKE wildcards in the search are text.
    let wild = all(ListMetrics {
        q: Some("%".into()),
        ..ListMetrics::default()
    })
    .await;
    assert!(wild.items.is_empty());
    // Pages of two, following the cursor.
    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let page = all(ListMetrics {
            limit: Some(2),
            cursor: cursor.clone(),
            ..ListMetrics::default()
        })
        .await;
        assert!(page.items.len() <= 2);
        seen.extend(page.items.iter().map(|m| m.key.clone()));
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(seen, ["MET-1", "MET-2", "MET-3", "MET-4", "MET-5", "MET-6"]);
    for limit in [0, 101] {
        let error = CatalogService::list(
            &fx.svc,
            &cx,
            ListMetrics {
                limit: Some(limit),
                ..ListMetrics::default()
            },
        )
        .await
        .unwrap_err();
        assert_eq!(reason(&error), "validation_failed");
    }
    let error = CatalogService::list(
        &fx.svc,
        &cx,
        ListMetrics {
            cursor: Some("not a cursor".into()),
            ..ListMetrics::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(reason(&error), "validation_failed");
}

#[tokio::test]
async fn guests_cannot_read_or_write_the_catalog() {
    let fx = Fx::new().await;
    let v1 = fx.create(member(1), unique("weekly_active")).await;
    let cx = fx.cx(guest(3));
    let get = CatalogService::get(&fx.svc, &cx, "MET-1")
        .await
        .unwrap_err();
    assert_eq!(get, AnalyticsError::Forbidden);
    assert_eq!(get.http_status(), 403);
    assert_eq!(
        CatalogService::list(&fx.svc, &cx, ListMetrics::default())
            .await
            .unwrap_err(),
        AnalyticsError::Forbidden
    );
    assert_eq!(
        CatalogService::versions(&fx.svc, &cx, "MET-1")
            .await
            .unwrap_err(),
        AnalyticsError::Forbidden
    );
    assert_eq!(
        CatalogService::create(
            &fx.svc,
            &cx,
            CreateMetric {
                spec: Some(serde_json::from_value(unique("by_guest")).unwrap()),
                yaml: None,
            },
        )
        .await
        .unwrap_err(),
        AnalyticsError::Forbidden
    );
    assert_eq!(
        CatalogService::update(&fx.svc, &cx, "MET-1", UpdateMetric::default(), v1.version)
            .await
            .unwrap_err(),
        AnalyticsError::Forbidden
    );
    assert_eq!(
        CatalogService::certify(&fx.svc, &cx, "MET-1", v1.version)
            .await
            .unwrap_err(),
        AnalyticsError::Forbidden
    );
    assert_eq!(
        fx.svc.dimensions(&cx).unwrap_err(),
        AnalyticsError::Forbidden
    );
}

#[tokio::test]
async fn scopes_and_data_classes_decide_by_source() {
    let fx = Fx::new().await;
    let product = fx.create(member(1), unique("weekly_active")).await;
    let mut web = unique("web_visits");
    web["source"] = json!("web");
    let web = fx.create(member(1), web).await;
    let revenue_spec: Value =
        serde_json::to_value(wrapt_analytics_api::MetricSpec::from_yaml(NEW_MRR).unwrap()).unwrap();
    // A member without the revenue class can create a revenue metric (revenue:write is a scope,
    // sessions hold every scope) but cannot read it back.
    let revenue = fx.create(member(1), revenue_spec).await;
    let read = |who: Principal, key: &'static str| {
        let cx = fx.cx(who);
        let svc = fx.svc.clone();
        async move { CatalogService::get(&svc, &cx, key).await }
    };
    assert_eq!(
        read(member(5), "MET-3").await.unwrap_err(),
        AnalyticsError::Forbidden
    );
    assert!(read(revenue_member(5), "MET-3").await.is_ok());
    // A token with only product:read reads product and web metrics, not revenue ones.
    let product_reader = || token(6, &["product:read"]);
    assert!(read(product_reader(), "MET-1").await.is_ok());
    assert!(read(product_reader(), "MET-2").await.is_ok());
    assert_eq!(
        read(product_reader(), "MET-3").await.unwrap_err(),
        AnalyticsError::Forbidden
    );
    // A web:read token reads web metrics only.
    let web_reader = || token(6, &["web:read"]);
    assert!(read(web_reader(), "MET-2").await.is_ok());
    assert_eq!(
        read(web_reader(), "MET-1").await.unwrap_err(),
        AnalyticsError::Forbidden
    );
    // The list shows only what the caller may read.
    let page = CatalogService::list(&fx.svc, &fx.cx(web_reader()), ListMetrics::default())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].key, "MET-2");
    let page = CatalogService::list(&fx.svc, &fx.cx(revenue_member(5)), ListMetrics::default())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 3);
    // Writes need the source's write scope.
    let writer = token(6, &["product:read", "product:write"]);
    let patch = |who: Principal, key: &'static str, version: Version| {
        let cx = fx.cx(who);
        let svc = fx.svc.clone();
        async move {
            CatalogService::update(
                &svc,
                &cx,
                key,
                UpdateMetric {
                    description: Some("Described".into()),
                    ..UpdateMetric::default()
                },
                version,
            )
            .await
        }
    };
    assert!(
        patch(writer.clone(), "MET-1", product.version)
            .await
            .is_ok()
    );
    assert_eq!(
        patch(writer, "MET-2", web.version).await.unwrap_err(),
        AnalyticsError::Forbidden
    );
    assert_eq!(
        patch(token(6, &["product:read"]), "MET-1", product.version)
            .await
            .unwrap_err(),
        AnalyticsError::Forbidden
    );
    let _ = revenue;
}

#[tokio::test]
async fn revenue_fact_shapes_validate_and_bad_columns_are_422() {
    let fx = Fx::new().await;
    let mrr = fx
        .create(
            member(1),
            serde_json::to_value(wrapt_analytics_api::MetricSpec::from_yaml(NEW_MRR).unwrap())
                .unwrap(),
        )
        .await;
    assert_eq!(mrr.spec.source, MetricSource::Revenue);
    assert!(mrr.sentence.contains("where kind is new"));
    let mut bad =
        serde_json::to_value(wrapt_analytics_api::MetricSpec::from_yaml(NEW_MRR).unwrap()).unwrap();
    bad["slug"] = json!("bad_mrr");
    bad["fact"]["column"] = json!("customer_email");
    let error = CatalogService::create(
        &fx.svc,
        &fx.cx(member(1)),
        CreateMetric {
            spec: Some(serde_json::from_value(bad).unwrap()),
            yaml: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.http_status(), 422);
    let AnalyticsError::Invalid(errors) = error else {
        panic!("{error:?}")
    };
    assert_eq!(errors[0].pointer, "/fact/column");
}

#[tokio::test]
async fn stored_versions_never_change() {
    let fx = Fx::new().await;
    let v1 = fx.create(member(1), unique("weekly_active")).await;
    let snapshot = |fx: &Fx| {
        let svc = fx.svc.clone();
        let cx = fx.cx(member(1));
        async move {
            CatalogService::versions(&svc, &cx, "MET-1")
                .await
                .unwrap()
                .into_iter()
                .map(|v| {
                    (
                        v.version,
                        serde_json::to_value(&v.spec).unwrap(),
                        v.computation_hash,
                    )
                })
                .collect::<Vec<_>>()
        }
    };
    let first = snapshot(&fx).await;
    fx.certifiers("toucan", &[2]).await;
    // Display patch, certification, a new version, deprecation: none rewrites version 1.
    let patched = CatalogService::update(
        &fx.svc,
        &fx.cx(member(1)),
        "MET-1",
        UpdateMetric {
            name: Some("Renamed".into()),
            description: Some("Now described".into()),
            tags: Some(vec!["x".into()]),
            ..UpdateMetric::default()
        },
        v1.version,
    )
    .await
    .unwrap();
    let a = CatalogService::certify(&fx.svc, &fx.cx(member(1)), "MET-1", patched.version)
        .await
        .unwrap();
    let c = CatalogService::certify(&fx.svc, &fx.cx(member(2)), "MET-1", a.version)
        .await
        .unwrap();
    let mut changed = unique("weekly_active");
    changed["event"] = json!("other_event");
    let v2 = new_version(&fx, member(1), "MET-1", changed, c.version)
        .await
        .unwrap();
    CatalogService::deprecate(&fx.svc, &fx.cx(admin(9)), "MET-1", v2.version)
        .await
        .unwrap();
    let after = snapshot(&fx).await;
    assert_eq!(after.len(), 2);
    assert_eq!(after[0], first[0]);
    let one = CatalogService::version(&fx.svc, &fx.cx(member(1)), "MET-1", 1)
        .await
        .unwrap();
    assert_eq!(one.spec.name, "Weekly active workspaces");
    assert_eq!(
        CatalogService::version(&fx.svc, &fx.cx(member(1)), "MET-1", 3)
            .await
            .unwrap_err(),
        AnalyticsError::NotFound
    );
    // A new version carries its own display fields (D5), which the view lays over its definition.
    let view = CatalogService::get(&fx.svc, &fx.cx(member(1)), "MET-1")
        .await
        .unwrap();
    assert_eq!(view.spec.name, "Weekly active workspaces");
    assert_eq!(view.name, view.spec.name);
    assert_eq!(view.current_version, 2);
}

#[tokio::test]
async fn the_dimension_catalog_lists_fields_and_property_paths() {
    let fx = Fx::new().await;
    let list = fx.svc.dimensions(&fx.cx(member(1))).unwrap();
    for name in [
        "country",
        "account.name",
        "company.industry",
        "person.email_domain",
        "properties.*",
    ] {
        assert!(list.items.iter().any(|d| d.name == name), "{name}");
    }
}

// DT4a review M6: a definition the compiler cannot execute is refused at create.
#[tokio::test]
async fn operands_the_compiler_refuses_are_422_at_create() {
    let fx = Fx::new().await;
    for (n, (filter, pointer)) in [
        (
            json!({"field": "properties.plan", "op": "in", "value": ["a", 1]}),
            "/filters/0/value/1",
        ),
        (
            json!({"field": "is_internal", "op": "in", "value": [true, false]}),
            "/filters/0/value",
        ),
        (
            json!({"field": "properties.plan", "op": "gt", "value": "a"}),
            "/filters/0/value",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut spec = unique(&format!("refused_{n}"));
        spec["filters"] = json!([filter]);
        let error = CatalogService::create(
            &fx.svc,
            &fx.cx(member(1)),
            CreateMetric {
                spec: Some(serde_json::from_value(spec).unwrap()),
                yaml: None,
            },
        )
        .await
        .unwrap_err();
        let AnalyticsError::Invalid(errors) = error else {
            panic!("{error:?}")
        };
        assert_eq!(
            (errors[0].pointer.as_str(), errors[0].code.as_str()),
            (pointer, "invalid_value")
        );
    }
}

/// Counts the spans a thread opens, by name, so a test can tell one batched graph read from a
/// loop of single-target reads (the graph's read methods are `tracing::instrument`ed).
#[derive(Clone, Default)]
struct SpanCounter(Arc<std::sync::Mutex<std::collections::HashMap<&'static str, usize>>>);

impl tracing::Subscriber for SpanCounter {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, attrs: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        let mut counts = self.0.lock().unwrap();
        *counts.entry(attrs.metadata().name()).or_default() += 1;
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, _: &tracing::Event<'_>) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn list_counts_each_metrics_backlinks_with_one_batched_graph_read() {
    let fx = Fx::new().await;
    let mut ids = Vec::new();
    for i in 1..=4 {
        let mut spec = unique(&format!("linked_{i}"));
        spec["name"] = json!(format!("Metric number {i}"));
        ids.push(fx.create(member(1), spec).await.id);
    }
    // Metric 1 has three backlinks, metric 2 has one, metrics 3 and 4 have none: the links run
    // from other metrics, so the entities exist and are readable.
    sqlx::query(
        "INSERT INTO graph.link_kind (kind, label, inverse_label, \"symmetric\", owner_module)
         VALUES ('fx_mentions', 'mentions', 'mentioned by', false, 'analytics')",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    for (from, to) in [(2, 1), (3, 1), (4, 1), (4, 2)] {
        sqlx::query(
            "INSERT INTO graph.link (id, from_id, to_id, kind, source, created_by, created_via)
             VALUES ($1, $2, $3, 'fx_mentions', 'user', $4, '{\"type\":\"user\"}')",
        )
        .bind(Uuid::now_v7())
        .bind(ids[from - 1])
        .bind(ids[to - 1])
        .bind(user(1).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    let counter = SpanCounter::default();
    let page = {
        let _guard = tracing::subscriber::set_default(counter.clone());
        CatalogService::list(&fx.svc, &fx.cx(member(1)), ListMetrics::default())
            .await
            .unwrap()
    };
    let counts: Vec<(String, u32)> = page
        .items
        .iter()
        .map(|m| (m.key.clone(), m.usage_count))
        .collect();
    assert_eq!(
        counts,
        vec![
            ("MET-1".to_owned(), 3),
            ("MET-2".to_owned(), 1),
            ("MET-3".to_owned(), 0),
            ("MET-4".to_owned(), 0),
        ]
    );
    let spans = counter.0.lock().unwrap().clone();
    assert_eq!(spans.get("links").copied().unwrap_or(0), 0, "{spans:?}");
    assert_eq!(spans.get("links_for_many"), Some(&1), "{spans:?}");
}
