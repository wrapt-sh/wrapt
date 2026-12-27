//! The event registry on a real Postgres (PRD-07 PA-FR-07 to PA-FR-13, plan DT6 I2): creation,
//! naming rules, optimistic concurrency, authorization both ways, plan versions, strict mode,
//! the collect snapshot, the registry check of metric definitions, deprecation warnings and the
//! `product.event_definition.*` events. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_analytics::{AnalyticsDeps, Service, module_events, module_graph, service};
use wrapt_analytics_api::{
    AnalyticsError, CatalogService, CreateMetric, DeprecateEvent, EventPropertyDef, EventStatus,
    ListEventDefinitions, MetricWarning, NewEventDefinition, PiiClass, PiiRule, PropertyType,
    RegistryService, SetStrict, UpdateEventDefinition,
};
use wrapt_core::actor::{AgentInfo, AgentKind};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{AgentScope, Principal, PrincipalKind, Role, ScopeSet};
use wrapt_core::time::ManualClock;
use wrapt_core::{Actor, Ctx, Version};
use wrapt_events::Events;
use wrapt_graph::{Graph, GraphRegistry, OutboxSink};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
use wrapt_testkit::{TestDb, manual_clock};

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
fn token(n: u128, scopes: &[&str]) -> Principal {
    let scopes: ScopeSet = serde_json::from_value(json!(scopes)).unwrap();
    Principal::new(user(n), Role::Member, PrincipalKind::Pat).with_scopes(scopes)
}

struct Fx {
    test: TestDb,
    clock: Arc<ManualClock>,
    svc: Service,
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
            .module(wrapt_analytics::account_module_events())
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
            settings,
            clock: clock.clone(),
            graph,
            events,
            identity: identity.clone(),
            clickhouse: None,
            archive: None,
            jobs: wrapt_jobs::LateJobs::new(),
        });
        Self { test, clock, svc }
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

    fn clock_now(&self) -> wrapt_core::Timestamp {
        self.cx(member(1)).now()
    }
}

const NS: &str = "toucan";

impl Fx {
    /// Two properties: `toucan` (the namespace with a registry in these tests) and `other` (none).
    async fn properties(&self) {
        for (id, slug, namespace) in [(1_i16, "web", NS), (2, "other-app", "other")] {
            sqlx::query(
                "INSERT INTO analytics.property
                     (id, slug, name, kind, namespace, timezone, version, created_at, updated_at,
                      project_id)
                 OVERRIDING SYSTEM VALUE
                 VALUES ($1, $2, 'Fictional property', 'web', $3, 'UTC', 1,
                         '2026-07-01T00:00:00Z', '2026-07-01T00:00:00Z', '01930000-0000-7000-8000-00000000de01')",
            )
            .bind(id)
            .bind(slug)
            .bind(namespace)
            .execute(self.test.admin())
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO analytics.consent_policy
                     (property_id, version, default_mode, modes, created_at)
                 VALUES ($1, 1, 'full', '{}', '2026-07-01T00:00:00Z')",
            )
            .bind(id)
            .execute(self.test.admin())
            .await
            .unwrap();
        }
    }

    async fn event(
        &self,
        who: Principal,
        namespace: &str,
        name: &str,
        status: Option<EventStatus>,
    ) -> wrapt_analytics_api::EventDefinitionView {
        RegistryService::create_definition(
            &self.svc,
            &self.cx(who),
            NewEventDefinition {
                namespace: namespace.to_owned(),
                name: name.to_owned(),
                description: "A fictional event".to_owned(),
                status,
                owner: None,
                source: wrapt_analytics_api::EventSource::Any,
                task: Some("T-42".to_owned()),
                properties: vec![prop("plan", PropertyType::String, true)],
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

fn prop(name: &str, value_type: PropertyType, required: bool) -> EventPropertyDef {
    EventPropertyDef {
        name: name.to_owned(),
        value_type,
        required,
        allowed_values: Vec::new(),
        pii_class: PiiClass::None,
        pii_rule: PiiRule::Remove,
        description: String::new(),
    }
}

fn metric(slug: &str, namespace: &str, event: &str) -> Value {
    json!({
        "slug": slug, "name": "Weekly active workspaces", "source": "product",
        "namespace": namespace, "type": "unique", "unit": "account",
        "event": event, "grain": "week",
    })
}

async fn create_metric(
    fx: &Fx,
    spec: Value,
) -> Result<wrapt_analytics_api::MetricView, AnalyticsError> {
    CatalogService::create(
        &fx.svc,
        &fx.cx(member(1)),
        CreateMetric {
            spec: Some(serde_json::from_value(spec).unwrap()),
            yaml: None,
        },
    )
    .await
}

#[tokio::test]
async fn create_makes_a_draft_a_plan_version_and_an_event() {
    let fx = Fx::new().await;
    fx.properties().await;
    let view = fx.event(member(1), NS, "workspace_created", None).await;
    assert_eq!(view.status, EventStatus::Draft);
    assert_eq!(view.owner_id, Some(user(1).as_uuid()));
    assert_eq!(view.task.as_deref(), Some("T-42"));
    assert_eq!(view.properties.len(), 1);
    assert_eq!((view.plan_version, view.version), (1, Version::INITIAL));
    let events = fx.outbox("product.event_definition.created").await;
    assert_eq!(events.len(), 1);
    let versions = RegistryService::plan_versions(&fx.svc, &fx.cx(member(1)), NS)
        .await
        .unwrap();
    assert_eq!(versions.len(), 1);
    assert_eq!(versions[0].change, "event_created:workspace_created");
    let whole = RegistryService::plan_version(&fx.svc, &fx.cx(member(1)), NS, 1)
        .await
        .unwrap();
    assert_eq!(whole.events.unwrap()[0].name, "workspace_created");
}

#[tokio::test]
async fn names_namespaces_and_duplicates_are_checked() {
    let fx = Fx::new().await;
    fx.properties().await;
    let cx = fx.cx(member(1));
    let create = |namespace: &str, name: &str| {
        RegistryService::create_definition(
            &fx.svc,
            &cx,
            NewEventDefinition {
                namespace: namespace.to_owned(),
                name: name.to_owned(),
                description: String::new(),
                status: None,
                owner: None,
                source: Default::default(),
                task: None,
                properties: Vec::new(),
            },
        )
    };
    for (name, code) in [
        ("Pageview", "invalid_event_name"),
        ("pageview", "invalid_event_name"),
        ("$pageview", "invalid_event_name"),
        ("experiment_exposure", "reserved_event"),
    ] {
        let AnalyticsError::Invalid(errors) = create(NS, name).await.unwrap_err() else {
            panic!("{name}")
        };
        assert_eq!(
            (errors[0].pointer.as_str(), errors[0].code.as_str()),
            ("/name", code),
            "{name}"
        );
    }
    let AnalyticsError::Invalid(errors) = create("nowhere", "repo_connected").await.unwrap_err()
    else {
        panic!()
    };
    assert_eq!(errors[0].code, "unknown_namespace");
    create(NS, "repo_connected").await.unwrap();
    let again = create(NS, "repo_connected").await.unwrap_err();
    assert!(matches!(again, AnalyticsError::Conflict(_)), "{again:?}");
    let bad_status = RegistryService::create_definition(
        &fx.svc,
        &fx.cx(member(1)),
        NewEventDefinition {
            namespace: NS.to_owned(),
            name: "repo_deleted".to_owned(),
            description: String::new(),
            status: Some(EventStatus::Blocked),
            owner: None,
            source: Default::default(),
            task: None,
            properties: vec![
                prop("a", PropertyType::String, false),
                prop("a", PropertyType::Number, false),
            ],
        },
    )
    .await
    .unwrap_err();
    let AnalyticsError::Invalid(errors) = bad_status else {
        panic!()
    };
    let codes: Vec<_> = errors.iter().map(|e| e.code.as_str()).collect();
    assert!(
        codes.contains(&"invalid_status") && codes.contains(&"duplicate_property"),
        "{codes:?}"
    );
}

#[tokio::test]
async fn updates_check_the_version_and_write_plan_versions() {
    let fx = Fx::new().await;
    fx.properties().await;
    let view = fx.event(member(1), NS, "workspace_created", None).await;
    let cx = fx.cx(member(1));
    let active = RegistryService::update_definition(
        &fx.svc,
        &cx,
        NS,
        "workspace_created",
        UpdateEventDefinition {
            status: Some(EventStatus::Active),
            description: Some("Changed".to_owned()),
            ..Default::default()
        },
        view.version,
    )
    .await
    .unwrap();
    assert_eq!(active.status, EventStatus::Active);
    assert_eq!(active.version.get(), 2);
    let stale = RegistryService::update_definition(
        &fx.svc,
        &cx,
        NS,
        "workspace_created",
        UpdateEventDefinition::default(),
        view.version,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(stale, AnalyticsError::VersionConflict { .. }),
        "{stale:?}"
    );
    let with_property = RegistryService::put_property(
        &fx.svc,
        &cx,
        NS,
        "workspace_created",
        prop("seats", PropertyType::Number, false),
        active.version,
    )
    .await
    .unwrap();
    assert_eq!(with_property.properties.len(), 2);
    let without = RegistryService::delete_property(
        &fx.svc,
        &cx,
        NS,
        "workspace_created",
        "plan",
        with_property.version,
    )
    .await
    .unwrap();
    assert_eq!(without.properties.len(), 1);
    let missing = RegistryService::delete_property(
        &fx.svc,
        &cx,
        NS,
        "workspace_created",
        "plan",
        without.version,
    )
    .await
    .unwrap_err();
    assert_eq!(missing, AnalyticsError::NotFound);
    let versions = RegistryService::plan_versions(&fx.svc, &cx, NS)
        .await
        .unwrap();
    assert_eq!(versions.len(), 4);
    assert_eq!(versions[0].version, 4);
    assert_eq!(fx.outbox("product.event_definition.updated").await.len(), 3);
}

#[tokio::test]
async fn authorization_goes_both_ways() {
    let fx = Fx::new().await;
    fx.properties().await;
    fx.event(member(1), NS, "workspace_created", None).await;
    let get = |who: Principal| {
        let cx = fx.cx(who);
        let svc = fx.svc.clone();
        async move { RegistryService::get_definition(&svc, &cx, NS, "workspace_created").await }
    };
    // Members read; guests and tokens without a scope do not.
    assert!(get(member(2)).await.is_ok());
    assert_eq!(get(guest(3)).await.unwrap_err(), AnalyticsError::Forbidden);
    assert_eq!(
        get(token(2, &["tasks:read"])).await.unwrap_err(),
        AnalyticsError::Forbidden
    );
    assert!(get(token(2, &["product:read"])).await.is_ok());
    assert!(get(token(2, &["web:read"])).await.is_ok());
    // Writes need a write scope; a read-only token is refused, a writer token is not.
    let new = |who: Principal, name: &str| {
        let cx = fx.cx(who);
        let svc = fx.svc.clone();
        let name = name.to_owned();
        async move {
            RegistryService::create_definition(
                &svc,
                &cx,
                NewEventDefinition {
                    namespace: NS.to_owned(),
                    name,
                    description: String::new(),
                    status: None,
                    owner: None,
                    source: Default::default(),
                    task: None,
                    properties: Vec::new(),
                },
            )
            .await
        }
    };
    assert_eq!(
        new(token(2, &["product:read"]), "a_b").await.unwrap_err(),
        AnalyticsError::Forbidden
    );
    assert_eq!(
        new(guest(3), "a_b").await.unwrap_err(),
        AnalyticsError::Forbidden
    );
    assert!(new(token(2, &["product:write"]), "a_b").await.is_ok());
    // Agents propose through C8 and are refused here.
    let agent = RegistryService::create_definition(
        &fx.svc,
        &fx.agent_cx(AgentKind::Thread),
        NewEventDefinition {
            namespace: NS.to_owned(),
            name: "agent_made".to_owned(),
            description: String::new(),
            status: None,
            owner: None,
            source: Default::default(),
            task: None,
            properties: Vec::new(),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(agent, AnalyticsError::AgentWriteUnavailable);
    // Deprecating: the owner (user 1) and an administrator may, another member may not.
    let view = get(member(1)).await.unwrap();
    let denied = RegistryService::deprecate_definition(
        &fx.svc,
        &fx.cx(member(2)),
        NS,
        "workspace_created",
        DeprecateEvent::default(),
        view.version,
    )
    .await
    .unwrap_err();
    assert_eq!(denied, AnalyticsError::Forbidden);
    let ok = RegistryService::deprecate_definition(
        &fx.svc,
        &fx.cx(admin(2)),
        NS,
        "workspace_created",
        DeprecateEvent::default(),
        view.version,
    )
    .await
    .unwrap();
    assert_eq!(ok.status, EventStatus::Deprecated);
    assert_eq!(
        fx.outbox("product.event_definition.deprecated").await.len(),
        1
    );
    // Strict mode: administrators only.
    let member_strict =
        RegistryService::set_strict(&fx.svc, &fx.cx(member(1)), NS, SetStrict { strict: true })
            .await
            .unwrap_err();
    assert_eq!(member_strict, AnalyticsError::Forbidden);
    let plan =
        RegistryService::set_strict(&fx.svc, &fx.cx(admin(2)), NS, SetStrict { strict: true })
            .await
            .unwrap();
    assert!(plan.strict);
    let empty = RegistryService::set_strict(
        &fx.svc,
        &fx.cx(admin(2)),
        "other",
        SetStrict { strict: true },
    )
    .await
    .unwrap_err();
    assert!(matches!(empty, AnalyticsError::Conflict(_)), "{empty:?}");
}

#[tokio::test]
async fn the_blocking_date_must_be_in_the_future() {
    let fx = Fx::new().await;
    fx.properties().await;
    let view = fx
        .event(
            member(1),
            NS,
            "workspace_created",
            Some(EventStatus::Active),
        )
        .await;
    let past = RegistryService::deprecate_definition(
        &fx.svc,
        &fx.cx(member(1)),
        NS,
        "workspace_created",
        DeprecateEvent {
            block_after: Some("2020-01-01T00:00:00Z".parse().unwrap()),
        },
        view.version,
    )
    .await
    .unwrap_err();
    let AnalyticsError::Invalid(errors) = past else {
        panic!()
    };
    assert_eq!(errors[0].code, "block_after_in_the_past");
    let later = wrapt_core::Timestamp::from_jiff(
        fx.clock_now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_hours(24 * 30))
            .unwrap(),
    );
    let ok = RegistryService::deprecate_definition(
        &fx.svc,
        &fx.cx(member(1)),
        NS,
        "workspace_created",
        DeprecateEvent {
            block_after: Some(later),
        },
        view.version,
    )
    .await
    .unwrap();
    assert_eq!(ok.block_after, Some(later));
}

#[tokio::test]
async fn the_snapshot_carries_the_registry_and_strict_mode() {
    let fx = Fx::new().await;
    fx.properties().await;
    let before = fx.svc.collect_snapshot(&fx.cx(admin(2))).await.unwrap();
    assert!(before.registry.is_empty());
    fx.event(
        member(1),
        NS,
        "workspace_created",
        Some(EventStatus::Active),
    )
    .await;
    RegistryService::set_strict(&fx.svc, &fx.cx(admin(2)), NS, SetStrict { strict: true })
        .await
        .unwrap();
    let after = fx.svc.collect_snapshot(&fx.cx(admin(2))).await.unwrap();
    assert_eq!(
        after.schema_version,
        wrapt_analytics_api::SNAPSHOT_SCHEMA_VERSION
    );
    assert_eq!(after.registry.len(), 1);
    let registry = &after.registry[0];
    assert_eq!(
        (
            registry.namespace.as_str(),
            registry.strict,
            registry.version
        ),
        (NS, true, 2)
    );
    assert_eq!(registry.events[0].name, "workspace_created");
    assert_eq!(registry.events[0].status, EventStatus::Active);
    assert!(registry.events[0].properties[0].required);
    // The ETag changes with the registry.
    assert_ne!(
        wrapt_analytics::snapshot_etag(&before).unwrap(),
        wrapt_analytics::snapshot_etag(&after).unwrap()
    );
}

#[tokio::test]
async fn a_namespace_with_a_registry_refuses_unknown_events_in_metrics() {
    let fx = Fx::new().await;
    fx.properties().await;
    fx.event(
        member(1),
        NS,
        "workspace_created",
        Some(EventStatus::Active),
    )
    .await;
    // Known event: accepted. Unknown event: refused with a pointer. System events: accepted.
    create_metric(&fx, metric("known_one", NS, "workspace_created"))
        .await
        .unwrap();
    let AnalyticsError::Invalid(errors) =
        create_metric(&fx, metric("unknown_one", NS, "workspace_deleted"))
            .await
            .unwrap_err()
    else {
        panic!()
    };
    assert_eq!(
        (errors[0].pointer.as_str(), errors[0].code.as_str()),
        ("/event", "unknown_event")
    );
    create_metric(&fx, metric("system_one", NS, "$pageview"))
        .await
        .unwrap();
    // A list names every unknown member.
    let mut list = metric("list_one", NS, "x_y");
    list["event"] = json!(["workspace_created", "nope_never"]);
    let AnalyticsError::Invalid(errors) = create_metric(&fx, list).await.unwrap_err() else {
        panic!()
    };
    assert_eq!(errors[0].pointer, "/event/1");
    // A namespace without a registry accepts any event name.
    create_metric(&fx, metric("free_one", "other", "whatever_happened"))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_new_version_is_checked_too() {
    let fx = Fx::new().await;
    fx.properties().await;
    fx.event(
        member(1),
        NS,
        "workspace_created",
        Some(EventStatus::Active),
    )
    .await;
    let view = create_metric(&fx, metric("known_one", NS, "workspace_created"))
        .await
        .unwrap();
    let mut next = metric("known_one", NS, "workspace_deleted");
    next["event"] = json!("workspace_deleted");
    let error = CatalogService::new_version(
        &fx.svc,
        &fx.cx(member(1)),
        &view.key,
        wrapt_analytics_api::NewMetricVersion {
            spec: Some(serde_json::from_value(next).unwrap()),
            yaml: None,
        },
        view.version,
    )
    .await
    .unwrap_err();
    let AnalyticsError::Invalid(errors) = error else {
        panic!("{error:?}")
    };
    assert_eq!(errors[0].code, "unknown_event");
}

#[tokio::test]
async fn deprecating_an_event_warns_on_its_metrics() {
    let fx = Fx::new().await;
    fx.properties().await;
    let event = fx
        .event(
            member(1),
            NS,
            "workspace_created",
            Some(EventStatus::Active),
        )
        .await;
    let metric_view = create_metric(&fx, metric("known_one", NS, "workspace_created"))
        .await
        .unwrap();
    assert!(metric_view.warnings.is_empty());
    let detail =
        RegistryService::get_definition(&fx.svc, &fx.cx(member(1)), NS, "workspace_created")
            .await
            .unwrap();
    assert_eq!(detail.dependent_metrics.len(), 1);
    assert_eq!(detail.dependent_metrics[0].key, metric_view.key);
    RegistryService::deprecate_definition(
        &fx.svc,
        &fx.cx(member(1)),
        NS,
        "workspace_created",
        DeprecateEvent::default(),
        event.version,
    )
    .await
    .unwrap();
    let again = CatalogService::get(&fx.svc, &fx.cx(member(1)), &metric_view.key)
        .await
        .unwrap();
    assert_eq!(again.warnings.len(), 1);
    let MetricWarning { code, event, .. } = &again.warnings[0];
    assert_eq!(
        (code.as_str(), event.as_str()),
        ("event_deprecated", "workspace_created")
    );
    // The deprecated event is still accepted by new metrics (it stays queryable).
    create_metric(&fx, metric("still_ok", NS, "workspace_created"))
        .await
        .unwrap();
    // The listing filters by status.
    let list = RegistryService::list_definitions(
        &fx.svc,
        &fx.cx(member(1)),
        ListEventDefinitions {
            namespace: Some(NS.to_owned()),
            status: Some(EventStatus::Deprecated),
        },
    )
    .await
    .unwrap();
    assert_eq!(list.len(), 1);
}

/// Projects FU2: an event-definition proposal lands in the project that owns its namespace,
/// authorized like a direct create; a namespace no property owns leaves the choice to the shell.
#[tokio::test]
async fn an_event_definition_proposal_declares_its_namespaces_project() {
    use wrapt_shell_api::{ProposalClass, ProposalId, ProposalState, ProposalView};
    let fx = Fx::new().await;
    fx.properties().await;
    let halcyon = Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, 'halcyon', 'Halcyon')")
        .bind(halcyon)
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE analytics.property SET project_id = $1 WHERE namespace = $2")
        .bind(halcyon)
        .bind(NS)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let late = wrapt_analytics::LateProductTools::new();
    assert!(late.set(fx.svc.clone()));
    let cx = fx.cx(member(1).with_projects(wrapt_core::principal::ProjectSet::All));
    let view = |kind: &str, namespace: &str| ProposalView {
        id: ProposalId::new(),
        key: "PC-1".parse().unwrap(),
        kind: kind.into(),
        class: ProposalClass::EntityCreate,
        state: ProposalState::Pending,
        target: None,
        base_version: None,
        payload: json!({"namespace": namespace, "name": "invoice_paid"}),
        edits: None,
        validated: None,
        applied: None,
        proposer: cx.actor().clone(),
        created_by: cx.actor().user_id(),
    };
    for kind in ["product.event_definition", "web.event_definition"] {
        let h = wrapt_analytics::apply_handlers(&late)
            .into_iter()
            .find(|h| h.kind() == kind)
            .unwrap();
        assert_eq!(
            h.destination_project(&cx, &view(kind, NS)).await.unwrap(),
            Some(halcyon)
        );
        // a proposer who does not reach the project is refused
        let outsider = fx.cx(
            member(1).with_projects(wrapt_core::principal::ProjectSet::List(
                vec![Uuid::now_v7()],
            )),
        );
        assert!(
            h.destination_project(&outsider, &view(kind, NS))
                .await
                .is_err()
        );
        // a namespace of no project: the shell decides
        assert_eq!(
            h.destination_project(&cx, &view(kind, "nobody"))
                .await
                .unwrap(),
            None
        );
    }
}
