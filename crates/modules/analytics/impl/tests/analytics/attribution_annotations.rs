//! The annotation registry on a real Postgres (plan DT6 A1, A2, D2): the table's checks, keyset
//! listing, namespace matching, creation with its event and graph entity, archiving rules,
//! restricted sources, automatic inserts and refusals. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_analytics::{
    AnalyticsDeps, Service, account_module_events, module_events, module_graph, service,
};
use wrapt_analytics_api::{
    AnalyticsError, AnnotationKind, AnnotationOrder, AnnotationOrigin, AnnotationScope,
    AnnotationService, AutoAnnotation, ListAnnotations, NewAnnotation, RESTRICTED_LABEL,
};
use wrapt_authz::Visibility;
use wrapt_core::actor::{AgentInfo, AgentKind};
use wrapt_core::agent::{Confidence, PolicyKey, PolicyMode, WritePolicies};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{AgentScope, Principal, PrincipalKind, Role, ScopeSet};
use wrapt_core::time::ManualClock;
use wrapt_core::{Actor, Ctx, Timestamp};
use wrapt_events::Events;
use wrapt_graph::{Acl, Graph, GraphRegistry, LinkDirection, LinksQuery, NewEntity, OutboxSink};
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

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

struct Fx {
    test: TestDb,
    clock: Arc<ManualClock>,
    svc: Service,
    graph: Graph,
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
            .module(account_module_events())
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
            graph: graph.clone(),
            events,
            identity,
            clickhouse: None,
            archive: None,
            jobs: wrapt_jobs::LateJobs::new(),
        });
        Self {
            test,
            clock,
            svc,
            graph,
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

    fn system(&self) -> Ctx {
        Ctx::system("analytics.tests", self.clock.clone())
    }

    fn agent_cx(&self) -> Ctx {
        self.agent_with(None, None)
    }

    /// A thread agent whose grant carries exactly `scopes`.
    fn agent_scoped(&self, scopes: &[&str]) -> Ctx {
        self.agent_with(Some(scopes), None)
    }

    /// A thread agent with `product:write` whose `product:write` policy is `mode`.
    fn agent_policy(&self, mode: PolicyMode) -> Ctx {
        self.agent_with(Some(&["product:read", "product:write"]), Some(mode))
    }

    fn agent_with(&self, scopes: Option<&[&str]>, policy: Option<PolicyMode>) -> Ctx {
        let info = AgentInfo {
            kind: AgentKind::Thread,
            reference: "TH-1".parse().unwrap(),
            grant_id: GrantId::new(),
            provider: "codex".to_owned(),
        };
        let mut principal = Principal::new(user(1), Role::Member, PrincipalKind::Agent).with_agent(
            AgentScope::new(
                info.grant_id,
                info.reference.clone(),
                "2030-01-01T00:00:00Z".parse().unwrap(),
            ),
        );
        if let Some(mode) = policy
            && let Some(agent) = principal.agent.as_mut()
        {
            agent.policies = WritePolicies::new().with(PolicyKey::Any, mode);
        }
        if let Some(scopes) = scopes {
            let scopes: ScopeSet = serde_json::from_value(json!(scopes)).unwrap();
            principal = principal.with_scopes(scopes);
        }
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

    async fn create(&self, who: Principal, body: Value) -> wrapt_analytics_api::Annotation {
        let mut base =
            json!({"kind": "release", "at": "2026-10-01T10:00:00Z", "label": "A change"});
        for (k, v) in body.as_object().unwrap() {
            base[k] = v.clone();
        }
        let command: NewAnnotation = serde_json::from_value(base).unwrap();
        AnnotationService::create(&self.svc, &self.cx(who), command)
            .await
            .unwrap()
    }

    /// A graph entity a task would be: a `MET` entity with the given ACL (the module that owns the
    /// transaction's schema may register it).
    async fn source_entity(&self, acl: Acl) -> Uuid {
        let id = Uuid::now_v7();
        let cx = self.system();
        let mut tx = wrapt_db::Tx::begin(self.test.db(), wrapt_analytics::SCHEMA, &cx)
            .await
            .unwrap();
        self.graph
            .register_entity(
                &mut tx,
                NewEntity {
                    id,
                    prefix: wrapt_analytics_api::METRIC,
                    title: "Fictional source".to_owned(),
                    chip_state: None,
                    acl,
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        id
    }

    fn auto(&self, key: &str, source: Option<Uuid>) -> AutoAnnotation {
        AutoAnnotation {
            dedupe_key: key.to_owned(),
            kind: AnnotationKind::Release,
            origin: AnnotationOrigin::Task,
            namespace: None,
            at: at("2026-10-02T00:00:00Z"),
            ends_at: None,
            scope: AnnotationScope::default(),
            reference: Some("T-9".to_owned()),
            label: "Ship the thing".to_owned(),
            source_entity_id: source,
        }
    }

    async fn outbox(&self, kind: &str) -> Vec<sqlx::postgres::PgRow> {
        sqlx::query("SELECT * FROM events.outbox WHERE type = $1 ORDER BY occurred_at, id")
            .bind(kind)
            .fetch_all(self.test.admin())
            .await
            .unwrap()
    }

    async fn task_links(&self, who: &Principal, target: Uuid) -> Vec<String> {
        let mut tx = wrapt_db::Tx::begin(self.test.db(), wrapt_analytics::SCHEMA, &self.system())
            .await
            .unwrap();
        let page = self
            .graph
            .links(
                &mut tx,
                who,
                target,
                &LinksQuery {
                    direction: LinkDirection::Both,
                    kind: None,
                    prefix: None,
                    include_inactive: false,
                    after: None,
                    limit: 50,
                },
            )
            .await
            .unwrap();
        page.items.into_iter().map(|i| i.other.title).collect()
    }
}

async fn list_all(
    fx: &Fx,
    who: Principal,
    filters: ListAnnotations,
) -> Vec<wrapt_analytics_api::Annotation> {
    AnnotationService::list(&fx.svc, &fx.cx(who), filters)
        .await
        .unwrap()
        .items
}

// ---- A1: the table ----

async fn insert_fails(test: &TestDb, columns: &str, values: &str) -> String {
    let sql = format!(
        "INSERT INTO analytics.annotation (id, kind, at, label, source, origin, created_at, project_id, {columns})
         VALUES ($1, 'release', now(), 'x', 'auto', 'task', now(), '01930000-0000-7000-8000-00000000de01', {values})"
    );
    let error = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(Uuid::now_v7())
        .execute(test.admin())
        .await
        .expect_err(columns);
    match error {
        sqlx::Error::Database(db) => db.constraint().unwrap_or_default().to_owned(),
        other => panic!("{other}"),
    }
}

#[tokio::test]
async fn the_table_checks_ends_at_kind_label_scope_and_the_dedupe_key() {
    let test = TestDb::new().await.unwrap();
    assert_eq!(
        insert_fails(&test, "ends_at", "now() - interval '1 day'").await,
        "annotation_ends_at_check"
    );
    assert_eq!(
        insert_fails(&test, "ref", "repeat('x', 301)").await,
        "annotation_ref_check"
    );
    assert_eq!(
        insert_fails(
            &test,
            "scope",
            r#"'{"properties":[],"events":[],"paths":"x"}'"#
        )
        .await,
        "annotation_scope_check"
    );
    let too_many = format!(
        "'{{\"properties\":[{}],\"events\":[],\"paths\":[]}}'",
        (0..21)
            .map(|n| format!("\"p{n}\""))
            .collect::<Vec<_>>()
            .join(",")
    );
    assert_eq!(
        insert_fails(&test, "scope", &too_many).await,
        "annotation_scope_check"
    );
    // kind, label, source and origin come from the base row; override them with a second insert.
    for (assignment, expected) in [
        ("kind = 'deploy'", "annotation_kind_check"),
        ("label = ''", "annotation_label_check"),
        ("origin = 'agent'", "annotation_origin_check"),
        (
            "source = 'manual', origin = 'manual'",
            "annotation_creator_check",
        ),
        (
            "origin = 'task', source = 'manual'",
            "annotation_creator_check",
        ),
    ] {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO analytics.annotation (id, kind, at, label, source, origin, created_at, project_id)
             VALUES ($1, 'release', now(), 'x', 'auto', 'task', now(), '01930000-0000-7000-8000-00000000de01')",
        )
        .bind(id)
        .execute(test.admin())
        .await
        .unwrap();
        let error = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE analytics.annotation SET {assignment} WHERE id = $1"
        )))
        .bind(id)
        .execute(test.admin())
        .await
        .unwrap_err();
        let sqlx::Error::Database(db) = error else {
            panic!("{error}")
        };
        assert_eq!(db.constraint(), Some(expected), "{assignment}");
    }
}

#[tokio::test]
async fn the_dedupe_key_is_unique() {
    let test = TestDb::new().await.unwrap();
    let insert = |id: Uuid| {
        sqlx::query(
            "INSERT INTO analytics.annotation
                 (id, kind, at, label, source, origin, dedupe_key, created_at, project_id)
             VALUES ($1, 'release', now(), 'x', 'auto', 'task', 'task:1', now(), '01930000-0000-7000-8000-00000000de01')",
        )
        .bind(id)
        .execute(test.admin())
    };
    insert(Uuid::now_v7()).await.unwrap();
    let error = insert(Uuid::now_v7()).await.unwrap_err();
    let sqlx::Error::Database(db) = error else {
        panic!("{error}")
    };
    assert_eq!(db.constraint(), Some("annotation_dedupe_key_key"));
}

// ---- A2: listing ----

#[tokio::test]
async fn the_list_is_ordered_by_at_then_id_and_the_cursor_walks_equal_times() {
    let fx = Fx::new().await;
    let mut made = Vec::new();
    for (label, when) in [
        ("c", "2026-10-03T10:00:00Z"),
        ("a", "2026-10-01T10:00:00Z"),
        ("b1", "2026-10-02T10:00:00Z"),
        ("b2", "2026-10-02T10:00:00Z"),
        ("b3", "2026-10-02T10:00:00Z"),
    ] {
        made.push(
            fx.create(member(1), json!({"label": label, "at": when}))
                .await,
        );
    }
    let mut expected: Vec<(String, Uuid)> = made.iter().map(|a| (a.at.to_string(), a.id)).collect();
    expected.sort();
    let mut seen = Vec::new();
    let mut cursor = None;
    let mut pages = 0;
    loop {
        let page = AnnotationService::list(
            &fx.svc,
            &fx.cx(member(2)),
            ListAnnotations {
                limit: Some(2),
                cursor: cursor.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        pages += 1;
        seen.extend(page.items.iter().map(|a| (a.at.to_string(), a.id)));
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(pages, 3);
    assert_eq!(seen, expected);
    let error = AnnotationService::list(
        &fx.svc,
        &fx.cx(member(2)),
        ListAnnotations {
            limit: Some(201),
            ..Default::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.reason(), "validation_failed");
    let error = AnnotationService::list(
        &fx.svc,
        &fx.cx(member(2)),
        ListAnnotations {
            cursor: Some("not a cursor".to_owned()),
            ..Default::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.reason(), "validation_failed");
}

#[tokio::test]
async fn the_list_can_run_newest_first_and_a_cursor_refuses_the_other_order() {
    let fx = Fx::new().await;
    let mut made = Vec::new();
    for (label, when) in [
        ("c", "2026-10-03T10:00:00Z"),
        ("a", "2026-10-01T10:00:00Z"),
        ("b1", "2026-10-02T10:00:00Z"),
        ("b2", "2026-10-02T10:00:00Z"),
        ("b3", "2026-10-02T10:00:00Z"),
    ] {
        made.push(
            fx.create(member(1), json!({"label": label, "at": when}))
                .await,
        );
    }
    let mut expected: Vec<(String, Uuid)> = made.iter().map(|a| (a.at.to_string(), a.id)).collect();
    expected.sort();
    expected.reverse();
    let page = |order, cursor: Option<String>| {
        let svc = &fx.svc;
        let cx = fx.cx(member(2));
        async move {
            AnnotationService::list(
                svc,
                &cx,
                ListAnnotations {
                    order: Some(order),
                    limit: Some(2),
                    cursor,
                    ..Default::default()
                },
            )
            .await
        }
    };
    let mut seen = Vec::new();
    let mut cursor = None;
    let mut first_cursor = None;
    let mut pages = 0;
    loop {
        let got = page(AnnotationOrder::Desc, cursor.clone()).await.unwrap();
        pages += 1;
        seen.extend(got.items.iter().map(|a| (a.at.to_string(), a.id)));
        cursor = got.next_cursor;
        if first_cursor.is_none() {
            first_cursor.clone_from(&cursor);
        }
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(pages, 3);
    assert_eq!(seen, expected);
    let error = page(AnnotationOrder::Asc, first_cursor.clone())
        .await
        .unwrap_err();
    assert_eq!(error.reason(), "validation_failed");
    let error = AnnotationService::list(
        &fx.svc,
        &fx.cx(member(2)),
        ListAnnotations {
            cursor: first_cursor,
            ..Default::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.reason(), "validation_failed");
    let asc = page(AnnotationOrder::Asc, None).await.unwrap();
    let error = page(AnnotationOrder::Desc, asc.next_cursor)
        .await
        .unwrap_err();
    assert_eq!(error.reason(), "validation_failed");
}

#[tokio::test]
async fn filters_match_namespace_including_null_rows_from_to_kind_and_ref() {
    let fx = Fx::new().await;
    fx.create(
        member(1),
        json!({"label": "toucan", "namespace": "toucan", "at": "2026-10-01T00:00:00Z"}),
    )
    .await;
    fx.create(
        member(1),
        json!({"label": "other", "namespace": "other.example", "at": "2026-10-02T00:00:00Z"}),
    )
    .await;
    fx.create(
        member(1),
        json!({"label": "all", "at": "2026-10-03T00:00:00Z", "kind": "incident", "ref": "T-5"}),
    )
    .await;
    let labels = |items: Vec<wrapt_analytics_api::Annotation>| -> Vec<String> {
        items.into_iter().map(|a| a.label).collect()
    };
    let by = |f: ListAnnotations| list_all(&fx, member(2), f);
    assert_eq!(
        labels(
            by(ListAnnotations {
                namespace: Some("toucan".into()),
                ..Default::default()
            })
            .await
        ),
        ["toucan", "all"]
    );
    assert_eq!(
        labels(
            by(ListAnnotations {
                from: Some(at("2026-10-02T00:00:00Z")),
                ..Default::default()
            })
            .await
        ),
        ["other", "all"]
    );
    assert_eq!(
        labels(
            by(ListAnnotations {
                to: Some(at("2026-10-02T00:00:00Z")),
                ..Default::default()
            })
            .await
        ),
        ["toucan"]
    );
    assert_eq!(
        labels(
            by(ListAnnotations {
                kind: Some(AnnotationKind::Incident),
                ..Default::default()
            })
            .await
        ),
        ["all"]
    );
    assert_eq!(
        labels(
            by(ListAnnotations {
                reference: Some("T-5".into()),
                ..Default::default()
            })
            .await
        ),
        ["all"]
    );
}

// ---- A2: create, event, graph ----

#[tokio::test]
async fn create_stores_a_manual_annotation_emits_the_event_once_and_registers_the_entity() {
    let fx = Fx::new().await;
    let made = fx
        .create(
            member(1),
            json!({"label": "  Pricing page test  ", "ref": "AB-4", "kind": "experiment",
                   "namespace": "toucan", "scope": {"paths": ["/pricing*"]}}),
        )
        .await;
    assert_eq!(made.label, "Pricing page test");
    assert_eq!(made.created_by, Some(user(1).as_uuid()));
    assert!(!made.restricted);
    let events = fx.outbox("product.annotation.created").await;
    assert_eq!(events.len(), 1);
    let payload: Value = events[0].get("payload");
    assert_eq!(payload["id"], made.id.to_string());
    assert_eq!(payload["kind"], "experiment");
    assert_eq!(payload["ref"], "AB-4");
    assert_eq!(payload["restricted"], false);
    assert_eq!(
        events[0].get::<String, _>("subject_ref"),
        format!("annotation:{}", made.id)
    );
    let (title, key): (String, String) =
        sqlx::query_as("SELECT title, external_key FROM graph.entity WHERE id = $1")
            .bind(made.id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(title, "Pricing page test");
    assert_eq!(key, format!("annotation:{}", made.id));
    let got = AnnotationService::get(&fx.svc, &fx.cx(member(2)), made.id)
        .await
        .unwrap();
    assert_eq!(got, made);
}

#[tokio::test]
async fn create_validates_and_refuses_guests_agents_and_read_only_tokens() {
    let fx = Fx::new().await;
    let body = |label: &str| NewAnnotation {
        kind: AnnotationKind::Flag,
        namespace: None,
        at: at("2026-10-01T00:00:00Z"),
        ends_at: None,
        scope: AnnotationScope::default(),
        reference: None,
        label: label.to_owned(),
    };
    let error = AnnotationService::create(&fx.svc, &fx.cx(member(1)), body(""))
        .await
        .unwrap_err();
    let AnalyticsError::Invalid(errors) = error else {
        panic!("{error:?}")
    };
    assert_eq!(errors[0].pointer, "/label");
    let error = AnnotationService::create(&fx.svc, &fx.cx(member(1)), body("   "))
        .await
        .unwrap_err();
    assert_eq!(error.reason(), "validation_failed");
    let error = AnnotationService::create(&fx.svc, &fx.cx(guest(3)), body("x"))
        .await
        .unwrap_err();
    assert_eq!(error, AnalyticsError::Forbidden);
    let error = AnnotationService::create(&fx.svc, &fx.agent_cx(), body("x"))
        .await
        .unwrap_err();
    assert_eq!(error, AnalyticsError::AgentWriteUnavailable);
    let error = AnnotationService::create(&fx.svc, &fx.cx(token(1, &["product:read"])), body("x"))
        .await
        .unwrap_err();
    assert_eq!(error, AnalyticsError::Forbidden);
    AnnotationService::create(
        &fx.svc,
        &fx.cx(token(1, &["product:read", "product:write"])),
        body("x"),
    )
    .await
    .unwrap();
    // Reads: guests refused; product:read and web:read tokens allowed; other scopes refused.
    for (who, ok) in [
        (guest(3), false),
        (token(1, &["product:read"]), true),
        (token(1, &["web:read"]), true),
        (token(1, &["tasks:read"]), false),
    ] {
        let result =
            AnnotationService::list(&fx.svc, &fx.cx(who), ListAnnotations::default()).await;
        assert_eq!(result.is_ok(), ok, "{result:?}");
    }
    assert!(fx.outbox("product.annotation.created").await.len() == 1);
}

// ---- A2: archive ----

#[tokio::test]
async fn archive_is_for_manual_annotations_by_their_creator_or_an_admin() {
    let fx = Fx::new().await;
    let mine = fx.create(member(1), json!({"label": "mine"})).await;
    let other = fx.create(member(1), json!({"label": "other"})).await;
    let auto = AnnotationService::insert_if_absent(&fx.svc, &fx.system(), fx.auto("task:1", None))
        .await
        .unwrap()
        .unwrap();
    // Another member may not; an automatic annotation never.
    let error = AnnotationService::archive(&fx.svc, &fx.cx(member(2)), mine.id)
        .await
        .unwrap_err();
    assert_eq!(error, AnalyticsError::Forbidden);
    let error = AnnotationService::archive(&fx.svc, &fx.cx(admin(5)), auto.id)
        .await
        .unwrap_err();
    assert!(matches!(error, AnalyticsError::Conflict(_)), "{error:?}");
    let error = AnnotationService::archive(&fx.svc, &fx.cx(member(1)), auto.id)
        .await
        .unwrap_err();
    assert!(matches!(error, AnalyticsError::Conflict(_)), "{error:?}");
    // The creator and an admin may.
    let done = AnnotationService::archive(&fx.svc, &fx.cx(member(1)), mine.id)
        .await
        .unwrap();
    assert!(done.archived_at.is_some());
    // Archiving twice keeps the first time.
    fx.clock.advance(jiff::SignedDuration::from_secs(60));
    let again = AnnotationService::archive(&fx.svc, &fx.cx(member(1)), mine.id)
        .await
        .unwrap();
    assert_eq!(again.archived_at, done.archived_at);
    AnnotationService::archive(&fx.svc, &fx.cx(admin(5)), other.id)
        .await
        .unwrap();
    // Archived rows leave the list, stay readable, and their graph entity is archived.
    let labels: Vec<_> = list_all(&fx, member(2), ListAnnotations::default())
        .await
        .into_iter()
        .map(|a| a.label)
        .collect();
    assert_eq!(labels, ["Ship the thing"]);
    let got = AnnotationService::get(&fx.svc, &fx.cx(member(2)), mine.id)
        .await
        .unwrap();
    assert!(got.archived_at.is_some());
    let state: String = sqlx::query_scalar("SELECT state FROM graph.entity WHERE id = $1")
        .bind(mine.id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "archived");
    let error = AnnotationService::archive(&fx.svc, &fx.cx(member(1)), Uuid::now_v7())
        .await
        .unwrap_err();
    assert_eq!(error, AnalyticsError::NotFound);
}

// ---- A2: automatic inserts, restricted sources, links ----

#[tokio::test]
async fn insert_if_absent_is_idempotent_by_dedupe_key_and_for_the_system_only() {
    let fx = Fx::new().await;
    let first = AnnotationService::insert_if_absent(&fx.svc, &fx.system(), fx.auto("task:7", None))
        .await
        .unwrap();
    assert!(first.is_some());
    let second =
        AnnotationService::insert_if_absent(&fx.svc, &fx.system(), fx.auto("task:7", None))
            .await
            .unwrap();
    assert!(second.is_none());
    assert_eq!(
        list_all(&fx, member(1), ListAnnotations::default())
            .await
            .len(),
        1
    );
    assert_eq!(fx.outbox("product.annotation.created").await.len(), 1);
    let error =
        AnnotationService::insert_if_absent(&fx.svc, &fx.cx(admin(1)), fx.auto("task:8", None))
            .await
            .unwrap_err();
    assert_eq!(error, AnalyticsError::Forbidden);
    let first = first.unwrap();
    assert_eq!(first.source, wrapt_analytics_api::AnnotationSource::Auto);
    assert_eq!(first.created_by, None);
}

#[tokio::test]
async fn a_restricted_source_reads_as_a_restricted_change_unless_the_caller_sees_it() {
    let fx = Fx::new().await;
    let task = fx
        .source_entity(Acl {
            visibility: Visibility::Restricted,
            principals: vec![user(1).as_uuid()],
            data_class: None,
        })
        .await;
    let made = AnnotationService::insert_if_absent(
        &fx.svc,
        &fx.system(),
        fx.auto("task:secret", Some(task)),
    )
    .await
    .unwrap()
    .unwrap();
    // The one who can see the task reads it in full.
    let full = AnnotationService::get(&fx.svc, &fx.cx(member(1)), made.id)
        .await
        .unwrap();
    assert!(!full.restricted);
    assert_eq!(full.label, "Ship the thing");
    assert_eq!(full.reference.as_deref(), Some("T-9"));
    assert_eq!(full.source_entity_id, Some(task));
    // Another member gets the placeholder, in get and in list.
    let hidden = AnnotationService::get(&fx.svc, &fx.cx(member(2)), made.id)
        .await
        .unwrap();
    assert!(hidden.restricted);
    assert_eq!(hidden.label, RESTRICTED_LABEL);
    assert_eq!((hidden.reference, hidden.source_entity_id), (None, None));
    assert_eq!(hidden.kind, AnnotationKind::Release);
    assert_eq!(hidden.at, made.at);
    let listed = list_all(&fx, member(2), ListAnnotations::default()).await;
    assert!(listed[0].restricted);
    let listed = list_all(&fx, member(1), ListAnnotations::default()).await;
    assert!(!listed[0].restricted);
    // The event payload and the graph entity are placeholders.
    let events = fx.outbox("product.annotation.created").await;
    let payload: Value = events[0].get("payload");
    assert_eq!(payload["restricted"], true);
    assert_eq!(payload["label"], RESTRICTED_LABEL);
    assert_eq!(payload["ref"], Value::Null);
    let title: String = sqlx::query_scalar("SELECT title FROM graph.entity WHERE id = $1")
        .bind(made.id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(title, RESTRICTED_LABEL);
}

#[tokio::test]
async fn an_annotation_is_linked_relates_to_its_source_task() {
    let fx = Fx::new().await;
    let task = fx.source_entity(Acl::org()).await;
    let made = AnnotationService::insert_if_absent(
        &fx.svc,
        &fx.system(),
        fx.auto("task:visible", Some(task)),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!made.restricted);
    let links = fx.task_links(&member(2), task).await;
    assert_eq!(links, ["Ship the thing"]);
    let (kind, source): (String, String) =
        sqlx::query_as("SELECT kind, source FROM graph.link WHERE from_id = $1 OR to_id = $1")
            .bind(made.id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!((kind.as_str(), source.as_str()), ("relates_to", "system"));
    let payload: Value = fx.outbox("product.annotation.created").await[0].get("payload");
    assert_eq!(payload["restricted"], false);
    assert_eq!(payload["ref"], "T-9");
}

#[tokio::test]
async fn an_agent_with_product_write_creates_an_annotation_in_its_users_name() {
    let fx = Fx::new().await;
    let body = || NewAnnotation {
        kind: AnnotationKind::Flag,
        namespace: None,
        at: at("2026-10-01T00:00:00Z"),
        ends_at: None,
        scope: AnnotationScope::default(),
        reference: None,
        label: "Agent made".to_owned(),
    };
    // Read-only, other-module and unscoped agents stay refused.
    for cx in [
        fx.agent_scoped(&["product:read"]),
        fx.agent_scoped(&["tasks:write"]),
        fx.agent_cx(),
    ] {
        let error = AnnotationService::create(&fx.svc, &cx, body())
            .await
            .unwrap_err();
        assert_eq!(error, AnalyticsError::AgentWriteUnavailable);
    }
    let made = AnnotationService::create(&fx.svc, &fx.agent_policy(PolicyMode::Direct), body())
        .await
        .unwrap();
    // Recorded against the accountable user, not left blank.
    assert_eq!(made.created_by, Some(user(1).as_uuid()));
    // Archiving stays human-only.
    let error = AnnotationService::archive(
        &fx.svc,
        &fx.agent_scoped(&["product:read", "product:write"]),
        made.id,
    )
    .await
    .unwrap_err();
    assert_eq!(error, AnalyticsError::AgentWriteUnavailable);
}

/// Finding 2: an agent's `product:write` policy decides (ADR-0012, ADR-0090 "Comments under
/// policy": annotations have no proposal kind). `direct` writes; `review` and `direct_above`
/// refuse (even above the bound); `record_only` writes nothing; `deny` refuses.
#[tokio::test]
async fn an_agents_write_policy_decides_whether_an_annotation_is_written() {
    let fx = Fx::new().await;
    let body = |label: &str| NewAnnotation {
        kind: AnnotationKind::Flag,
        namespace: None,
        at: at("2026-10-01T00:00:00Z"),
        ends_at: None,
        scope: AnnotationScope::default(),
        reference: None,
        label: label.to_owned(),
    };
    let above = PolicyMode::DirectAbove {
        min_confidence: Confidence::from_thousandths(800).unwrap(),
    };
    for (mode, expected) in [
        (PolicyMode::Review, AnalyticsError::ReviewRequired),
        (above, AnalyticsError::ReviewRequired),
        (PolicyMode::RecordOnly, AnalyticsError::Recorded),
        (PolicyMode::Deny, AnalyticsError::Forbidden),
    ] {
        let error = AnnotationService::create(&fx.svc, &fx.agent_policy(mode), body("held"))
            .await
            .unwrap_err();
        assert_eq!(error, expected, "{mode:?}");
    }
    let listed = AnnotationService::list(&fx.svc, &fx.cx(member(1)), ListAnnotations::default())
        .await
        .unwrap();
    assert!(listed.items.is_empty(), "nothing was written");
    assert!(fx.outbox("product.annotation.created").await.is_empty());
    AnnotationService::create(
        &fx.svc,
        &fx.agent_policy(PolicyMode::Direct),
        body("direct"),
    )
    .await
    .unwrap();
}

/// Finding 4: a keyed create stores actor, key, request hash and result with the annotation. The
/// same request again returns the first annotation with no second row and no second event; the
/// same key with another request is a conflict; another actor's key is its own.
#[tokio::test]
async fn a_keyed_create_replays_and_refuses_a_conflicting_reuse() {
    let fx = Fx::new().await;
    let body = |label: &str| NewAnnotation {
        kind: AnnotationKind::Flag,
        namespace: None,
        at: at("2026-10-01T00:00:00Z"),
        ends_at: None,
        scope: AnnotationScope::default(),
        reference: None,
        label: label.to_owned(),
    };
    let agent = fx.agent_policy(PolicyMode::Direct);
    let first = AnnotationService::create_idempotent(&fx.svc, &agent, body("Rollout"), "key-1")
        .await
        .unwrap();
    let again = AnnotationService::create_idempotent(&fx.svc, &agent, body("Rollout"), "key-1")
        .await
        .unwrap();
    assert_eq!(first, again);
    assert_eq!(fx.outbox("product.annotation.created").await.len(), 1);
    let listed = AnnotationService::list(&fx.svc, &fx.cx(member(1)), ListAnnotations::default())
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 1);
    let error = AnnotationService::create_idempotent(&fx.svc, &agent, body("Other"), "key-1")
        .await
        .unwrap_err();
    assert!(matches!(error, AnalyticsError::Conflict(_)), "{error:?}");
    assert_eq!(fx.outbox("product.annotation.created").await.len(), 1);
    // A new key writes a new annotation.
    let second = AnnotationService::create_idempotent(&fx.svc, &agent, body("Rollout"), "key-2")
        .await
        .unwrap();
    assert_ne!(first.id, second.id);
    assert_eq!(fx.outbox("product.annotation.created").await.len(), 2);
}

// ---- PJ8a: writers with no project directory stamp the first project ----

#[tokio::test]
async fn a_manual_and_an_automatic_annotation_carry_the_first_project_when_projects_are_unwired() {
    let fx = Fx::new().await;
    let manual = fx.create(member(1), json!({"label": "Manual"})).await;
    AnnotationService::insert_if_absent(&fx.svc, &fx.system(), fx.auto("task:11", None))
        .await
        .unwrap()
        .unwrap();
    let stored: Vec<Option<Uuid>> =
        sqlx::query_scalar("SELECT project_id FROM analytics.annotation ORDER BY created_at, id")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(stored.len(), 2, "{manual:?}");
    assert!(
        stored
            .iter()
            .all(|p| *p == Some(wrapt_projects_api::DEFAULT_PROJECT_ID)),
        "{stored:?}"
    );
}

#[tokio::test]
async fn a_property_carries_the_first_project_when_projects_are_unwired() {
    let fx = Fx::new().await;
    let body: wrapt_analytics_api::CreateProperty = serde_json::from_value(json!({
        "slug": "shop", "name": "Shop", "kind": "web",
        "hosts": [{"host": "www.shop.example", "environment": "production"}],
    }))
    .unwrap();
    fx.svc.create(&fx.cx(admin(1)), body).await.unwrap();
    let stored: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM analytics.property WHERE slug = 'shop'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(stored, Some(wrapt_projects_api::DEFAULT_PROJECT_ID));
}
