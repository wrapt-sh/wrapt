//! What a creation source creates (ADR-0126 sections 5 and 6): nothing while its switch is off,
//! new arrivals only while it is on, never an erased person; and a record only a source made
//! stays unknown to the rules that always apply until one of them would have created it.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use sqlx::Row;
use support::Fx;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_directory::{DirectoryReader, DirectoryWriter, ResolverConfig};
use wrapt_directory_api::{
    AssertionMethod, ClaimRecord, CreationPolicy, DirectoryError, DirectoryResolver,
    DirectoryWrites, EnsureOrganization, EnsurePerson, Ensured, EnsuredOrganization, EntityKind,
    ErasedLedger, ErasedProbe, ExportPage, IdentifierKind, MERGE_ERASURE_LOCK, OrganizationLink,
    ProjectFilter, ResolveRule, SourceArrival,
};
use wrapt_events::Events;
use wrapt_graph::{Graph, GraphRegistry};
use wrapt_plugin_sdk::directory::ProvidesDirectory;

const VISITORS: &str = "fxdep.visitors";
const PAYERS: &str = "fxdep.payers";

#[derive(Clone, Default)]
struct Ledger(Arc<Mutex<Vec<String>>>);

#[async_trait::async_trait]
impl ErasedLedger for Ledger {
    async fn is_erased(&self, _: &Ctx, probe: &ErasedProbe<'_>) -> Result<bool, DirectoryError> {
        Ok(self.0.lock().unwrap().iter().any(|k| k == probe.match_key))
    }
}

struct World {
    fx: Fx,
    graph: Graph,
    events: Events,
    erased: Ledger,
}

fn declared() -> ProvidesDirectory {
    let source = |id: &str, creates: &str, class: &str| {
        json!({
            "id": id, "creates": creates, "label": "Fictional", "description": "Fictional.",
            "collects": ["Email"], "purpose": "Tests", "lawful_basis": "legitimate_interest",
            "data_class": class, "backfill": true
        })
    };
    serde_json::from_value(json!({"sources": [
        source(VISITORS, "person", "analytics.pii"),
        source(PAYERS, "organization", "revenue"),
    ]}))
    .unwrap()
}

impl World {
    async fn new() -> Self {
        let fx = Fx::new().await;
        let events = Events::builder()
            .module(wrapt_directory::module_events())
            .build()
            .unwrap();
        let graph = Graph::new(
            GraphRegistry::builder()
                .module(wrapt_directory::module_graph())
                .build()
                .unwrap(),
        );
        graph.sync_registry(fx.test.db(), &fx.cx).await.unwrap();
        for (pattern, kind) in [
            ("post.example", "free_mail"),
            ("burner.example", "disposable"),
            ("tool.example", "ignored"),
        ] {
            sqlx::query(
                "INSERT INTO directory.domain_rule (pattern, kind, source) VALUES ($1, $2, 'manual')",
            )
            .bind(pattern)
            .bind(kind)
            .execute(fx.test.admin())
            .await
            .unwrap();
        }
        Self {
            fx,
            graph,
            events,
            erased: Ledger::default(),
        }
    }

    fn config(&self) -> ResolverConfig {
        ResolverConfig {
            access_module: "crm".to_owned(),
            instance_project: Uuid::nil(),
            workspace_domains: vec!["ours.example".to_owned()],
            erased: vec![Arc::new(self.erased.clone())],
            creation_erased: Vec::new(),
        }
    }

    fn writer(&self, plugin: &str) -> DirectoryWriter {
        let writer = Fx::writer(plugin)
            .with_graph(self.graph.clone())
            .with_events(self.events.clone())
            .with_resolver(self.config());
        if plugin == "fxdep" {
            writer.with_declared(declared())
        } else {
            writer
        }
    }

    /// The switch as an administrator sets it (the routes have their own tests).
    async fn switch(&self, id: &str, enabled: bool) {
        let source = declared().sources.into_iter().find(|s| s.id == id).unwrap();
        self.switch_with(id, enabled, &source.statement_version())
            .await;
    }

    async fn switch_with(&self, id: &str, enabled: bool, statement: &str) {
        sqlx::query(
            "INSERT INTO directory.creation_source \
                 (id, enabled, statement_version, changed_by, changed_at) \
             VALUES ($1, $2, $3, $4, timestamptz '2026-10-01 00:00:00+00') \
             ON CONFLICT (id) DO UPDATE SET enabled = $2, statement_version = $3",
        )
        .bind(id)
        .bind(enabled)
        .bind(statement)
        .bind(self.fx.user)
        .execute(self.fx.test.admin())
        .await
        .unwrap();
    }

    fn arrival(&self, email: &str, policy: CreationPolicy) -> EnsurePerson {
        EnsurePerson {
            project: self.fx.project,
            email: email.to_owned(),
            display_name: Some("Una Fixture".to_owned()),
            policy,
            method: AssertionMethod::EmailExact,
            organization: OrganizationLink::ByDomain,
        }
    }

    async fn ensure(
        &self,
        plugin: &str,
        request: &EnsurePerson,
    ) -> Result<Ensured, DirectoryError> {
        let mut tx = self.fx.begin().await;
        let out = self.writer(plugin).ensure_person(&mut tx, request).await;
        if out.is_ok() {
            tx.commit().await.unwrap();
        }
        out
    }

    /// An arrival of the visitors source.
    async fn visitor(&self, email: &str) -> Ensured {
        self.ensure("fxdep", &self.arrival(email, visitors()))
            .await
            .unwrap()
    }

    async fn payer_in(
        &self,
        tx: &mut Tx,
        domain: &str,
    ) -> Result<EnsuredOrganization, DirectoryError> {
        self.writer("fxdep")
            .ensure_organization(
                tx,
                &EnsureOrganization {
                    project: self.fx.project,
                    hint: domain.to_owned(),
                    name: "Payer Works".to_owned(),
                    source: PAYERS.to_owned(),
                    arrival: at("2026-10-02T00:00:00Z"),
                    evidence: json!({"source": PAYERS}),
                },
            )
            .await
    }

    async fn payer(&self, domain: &str) -> EnsuredOrganization {
        let mut tx = self.fx.begin().await;
        let out = self.payer_in(&mut tx, domain).await.unwrap();
        tx.commit().await.unwrap();
        out
    }

    /// An organization the CRM knows, with its legacy row.
    async fn known_org(&self, domain: &str) -> Uuid {
        let org = self.fx.organization(900, "Known Works");
        let mut tx = self.fx.begin().await;
        Fx::crm().upsert_organization(&mut tx, &org).await.unwrap();
        let mut d = self.fx.email(org.id, domain, AssertionMethod::Manual);
        d.kind = IdentifierKind::Domain;
        d.match_key = None;
        Fx::crm().assert_identifier(&mut tx, &d).await.unwrap();
        tx.commit().await.unwrap();
        sqlx::query(
            "INSERT INTO crm.company (id, number, project_id, created_by, updated_by, created_via, \
             updated_via, name, origin) VALUES ($1, $2, $3, $4, $4, '{}', '{}', $5, 'manual')",
        )
        .bind(org.id)
        .bind(org.number)
        .bind(self.fx.project)
        .bind(self.fx.user)
        .bind(&org.name)
        .execute(self.fx.test.admin())
        .await
        .unwrap();
        org.id
    }

    /// Every row a creation could leave behind.
    async fn rows(&self) -> i64 {
        self.fx
            .count(
                "SELECT (SELECT count(*) FROM directory.person) \
                 + (SELECT count(*) FROM directory.organization) \
                 + (SELECT count(*) FROM directory.identifier) \
                 + (SELECT count(*) FROM directory.identifier_assertion) \
                 + (SELECT count(*) FROM directory.relation) \
                 + (SELECT count(*) FROM directory.decision) \
                 + (SELECT count(*) FROM graph.entity) \
                 + (SELECT count(*) FROM crm.person) + (SELECT count(*) FROM crm.company) \
                 + (SELECT count(*) FROM crm.company_domain) \
                 + (SELECT count(*) FROM events.outbox)",
            )
            .await
    }

    async fn made_by(&self, table: &str, id: Uuid) -> (Option<String>, Option<String>) {
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT creation_source, data_class FROM directory.{table} WHERE id = $1"
        )))
        .bind(id)
        .fetch_one(self.fx.test.admin())
        .await
        .unwrap()
    }

    async fn graph_class(&self, id: Uuid) -> Option<String> {
        sqlx::query_scalar("SELECT data_class FROM graph.entity WHERE id = $1")
            .bind(id)
            .fetch_one(self.fx.test.admin())
            .await
            .unwrap()
    }

    fn resolver(&self) -> DirectoryReader {
        self.fx.reader().with_resolver(self.config())
    }
}

fn at(time: &str) -> SourceArrival {
    SourceArrival::At(time.parse().unwrap())
}

/// The policy of somebody who arrives the day after the sources were switched on.
fn visitors() -> CreationPolicy {
    visitors_of(at("2026-10-02T00:00:00Z"))
}

fn visitors_of(arrival: SourceArrival) -> CreationPolicy {
    CreationPolicy::IfSourceEnabled {
        source: VISITORS.to_owned(),
        arrival,
        evidence: json!({"source": VISITORS, "site": "acme"}),
    }
}

/// Off is the start, and off leaves no trace: not for somebody new, and not on somebody known.
#[tokio::test]
async fn source_off_creates_nothing_new() {
    let w = World::new().await;
    let known = w
        .ensure(
            "fxdep",
            &w.arrival("known@stranger.example", CreationPolicy::Always),
        )
        .await
        .unwrap()
        .person
        .unwrap();
    let before = w.rows().await;
    for state in ["never touched", "switched off", "another statement"] {
        match state {
            "switched off" => {
                w.switch(VISITORS, false).await;
                w.switch(PAYERS, false).await;
            }
            "another statement" => {
                w.switch_with(VISITORS, true, "0000000000000000").await;
                w.switch_with(PAYERS, true, "0000000000000000").await;
            }
            _ => {}
        }
        for email in ["una@stranger.example", "known@stranger.example"] {
            let out = w.visitor(email).await;
            assert!(out.person.is_none(), "{state}: {out:?}");
            assert_eq!(out.rule, ResolveRule::SourceOff, "{state}");
        }
        let out = w.payer("payer.example").await;
        assert!(out.organization.is_none(), "{state}: {out:?}");
        assert_eq!(out.rule, ResolveRule::SourceOff, "{state}");
        assert_eq!(w.rows().await, before, "{state}");
    }
    assert_eq!(w.made_by("person", known.id).await, (None, None));
}

#[tokio::test]
async fn source_on_creates_new_arrivals_only() {
    let w = World::new().await;
    let known = w
        .ensure(
            "fxtwo",
            &w.arrival("known@stranger.example", CreationPolicy::Always),
        )
        .await
        .unwrap()
        .person
        .unwrap();
    w.switch(VISITORS, true).await;
    assert_eq!(
        w.fx.count("SELECT count(*) FROM directory.person").await,
        1,
        "switching on creates nobody by itself"
    );

    let made = w.visitor("Una.Fixture@Stranger.example").await;
    let person = made.person.unwrap();
    assert!(person.created);
    assert_eq!(
        w.made_by("person", person.id).await,
        (Some(VISITORS.to_owned()), Some("analytics.pii".to_owned()))
    );
    assert_eq!(
        w.graph_class(person.id).await.as_deref(),
        Some("analytics.pii")
    );
    assert_eq!(w.fx.sources("person", person.id).await, ["fxdep"]);
    let asserted: Vec<(String, String, Option<String>, Value)> = sqlx::query_as(
        "SELECT i.value_norm, a.source_plugin, a.data_class, a.evidence \
         FROM directory.identifier i \
         JOIN directory.identifier_assertion a ON a.identifier_id = i.id WHERE i.entity_id = $1",
    )
    .bind(person.id)
    .fetch_all(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        asserted,
        [(
            "una.fixture@stranger.example".to_owned(),
            "fxdep".to_owned(),
            Some("analytics.pii".to_owned()),
            json!({"source": VISITORS, "site": "acme"}),
        )]
    );
    // The previous release's rows: unadopted, so the CRM does not show the person.
    let origin: String = sqlx::query_scalar(
        "SELECT p.origin FROM crm.person p JOIN crm.person_email e ON e.person_id = p.id \
         WHERE p.id = $1 AND e.email = 'una.fixture@stranger.example'",
    )
    .bind(person.id)
    .fetch_one(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(origin, "directory");

    // Who came before the switch was turned on is not a new arrival: that takes the back-fill.
    let before = w.rows().await;
    let early = || visitors_of(at("2026-09-30T23:59:59Z"));
    let request = w.arrival("early@stranger.example", early());
    let out = w.ensure("fxdep", &request).await.unwrap();
    assert_eq!((out.person, out.rule), (None, ResolveRule::SourceOff));
    assert_eq!(w.rows().await, before);
    let request = w.arrival(
        "early@stranger.example",
        visitors_of(SourceArrival::Backfill),
    );
    let out = w.ensure("fxdep", &request).await.unwrap();
    assert!(out.person.unwrap().created);

    // The same visitor again is the same person, and somebody known gains nothing.
    let again = w.visitor("una.fixture+news@stranger.example").await;
    assert_eq!(
        again.person.map(|p| (p.id, p.created)),
        Some((person.id, false))
    );
    let before = w.rows().await;
    let seen = w.visitor("known@stranger.example").await;
    assert_eq!(
        seen.person.map(|p| (p.id, p.created)),
        Some((known.id, false))
    );
    assert_eq!(w.rows().await, before);
    assert_eq!(w.fx.sources("person", known.id).await, ["fxtwo"]);
}

/// A person at an organization the CRM knows is linked to it; one at an organization only a
/// source made is not: the source for people says nothing about organizations.
#[tokio::test]
async fn a_source_links_a_person_to_a_known_organization_only() {
    let w = World::new().await;
    let known = w.known_org("known-works.example").await;
    w.switch(VISITORS, true).await;
    w.switch(PAYERS, true).await;
    let payer = w.payer("payer.example").await.organization.unwrap();
    let a = w.visitor("una@known-works.example").await.person.unwrap();
    let b = w.visitor("una@payer.example").await.person.unwrap();
    let works_at: Vec<(Uuid, Uuid)> =
        sqlx::query_as("SELECT from_id, to_id FROM directory.relation WHERE kind = 'works_at'")
            .fetch_all(w.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(works_at, [(a.id, known)]);
    assert_ne!(b.id, payer.id);
}

#[tokio::test]
async fn a_source_creates_nobody_at_our_own_and_service_domains() {
    let w = World::new().await;
    w.switch(VISITORS, true).await;
    for (email, rule) in [
        ("una@ours.example", ResolveRule::Internal),
        ("una@tool.example", ResolveRule::Ignored),
        ("una@burner.example", ResolveRule::Disposable),
    ] {
        let out = w.visitor(email).await;
        assert!(out.person.is_none(), "{email}");
        assert_eq!(out.rule, rule, "{email}");
    }
    assert!(w.visitor("una@post.example").await.person.is_some());
}

#[tokio::test]
async fn source_off_keeps_created_records() {
    let w = World::new().await;
    w.switch(VISITORS, true).await;
    w.switch(PAYERS, true).await;
    let person = w.visitor("una@stranger.example").await.person.unwrap();
    let org = w.payer("payer.example").await.organization.unwrap();
    let before = w.rows().await;
    w.switch(VISITORS, false).await;
    w.switch(PAYERS, false).await;
    assert_eq!(w.rows().await, before);
    let states: Vec<String> = sqlx::query_scalar(
        "SELECT status FROM directory.person WHERE id = $1 \
         UNION ALL SELECT status FROM directory.organization WHERE id = $2",
    )
    .bind(person.id)
    .bind(org.id)
    .fetch_all(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(states, ["active", "active"]);
}

#[tokio::test]
async fn erased_person_never_recreated_by_any_source() {
    let w = World::new().await;
    w.switch(VISITORS, true).await;
    let person = w.visitor("una@stranger.example").await.person.unwrap();
    // The erasure of the platform: the ledger first, then every plugin's rows.
    w.erased
        .0
        .lock()
        .unwrap()
        .push("una@stranger.example".to_owned());
    let mut tx = w.fx.begin().await;
    w.writer("crm")
        .mark_erased(&mut tx, person.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    for email in ["una@stranger.example", "Una+again@stranger.example"] {
        let out = w.visitor(email).await;
        assert!(out.person.is_none(), "{email}: {out:?}");
        assert_eq!(out.rule, ResolveRule::Erased, "{email}");
    }
    assert_eq!(
        w.fx.count("SELECT count(*) FROM directory.person WHERE status <> 'erased'")
            .await,
        0
    );
}

/// An erasure under way is waited for, and what it erased is not created after it.
#[tokio::test]
async fn a_creation_waits_for_a_running_erasure() {
    let w = Arc::new(World::new().await);
    w.switch(VISITORS, true).await;
    let mut erasure = w.fx.begin().await;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(MERGE_ERASURE_LOCK)
        .execute(&mut *erasure)
        .await
        .unwrap();
    let creator = Arc::clone(&w);
    let creation = tokio::spawn(async move { creator.visitor("una@stranger.example").await });
    assert!(w.fx.lock_waited("advisory").await, "the creation waits");
    w.erased
        .0
        .lock()
        .unwrap()
        .push("una@stranger.example".to_owned());
    erasure.commit().await.unwrap();
    let out = creation.await.unwrap();
    assert!(out.person.is_none());
    assert_eq!(out.rule, ResolveRule::Erased);
}

/// The switch is read in the caller's transaction: a switch-off waits for the creation that saw
/// the source on, and one that starts after it creates nothing.
#[tokio::test]
async fn a_switch_off_waits_for_a_creation_under_way() {
    let w = Arc::new(World::new().await);
    w.switch(VISITORS, true).await;
    let mut tx = w.fx.begin().await;
    let made = w
        .writer("fxdep")
        .ensure_person(&mut tx, &w.arrival("una@stranger.example", visitors()))
        .await
        .unwrap();
    assert!(made.person.is_some());
    let admin = Arc::clone(&w);
    let off = tokio::spawn(async move { admin.switch(VISITORS, false).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!off.is_finished(), "the switch waits for the creation");
    tx.commit().await.unwrap();
    off.await.unwrap();
    assert_eq!(
        w.visitor("next@stranger.example").await.rule,
        ResolveRule::SourceOff
    );
}

/// A handle uses the sources of its own plugin, for what they create.
#[tokio::test]
async fn a_caller_uses_only_its_own_declared_sources() {
    let w = World::new().await;
    w.switch(VISITORS, true).await;
    w.switch(PAYERS, true).await;
    let foreign = w
        .ensure("fxtwo", &w.arrival("una@stranger.example", visitors()))
        .await;
    assert!(
        matches!(foreign, Err(DirectoryError::Invalid(_))),
        "{foreign:?}"
    );
    let wrong = CreationPolicy::IfSourceEnabled {
        source: PAYERS.to_owned(),
        arrival: SourceArrival::Backfill,
        evidence: json!({}),
    };
    let wrong = w
        .ensure("fxdep", &w.arrival("una@stranger.example", wrong))
        .await;
    assert!(
        matches!(wrong, Err(DirectoryError::Invalid(_))),
        "{wrong:?}"
    );
    assert_eq!(w.fx.count("SELECT count(*) FROM directory.person").await, 0);
}

#[tokio::test]
async fn a_source_creates_one_organization_for_a_business_domain() {
    let w = World::new().await;
    let known = w.known_org("known-works.example").await;
    w.switch(PAYERS, true).await;
    for (domain, rule) in [
        ("post.example", ResolveRule::FreeMail),
        ("burner.example", ResolveRule::Disposable),
        ("tool.example", ResolveRule::Ignored),
        ("ours.example", ResolveRule::Internal),
    ] {
        let out = w.payer(domain).await;
        assert!(out.organization.is_none(), "{domain}: {out:?}");
        assert_eq!(out.rule, rule, "{domain}");
    }
    let before = w.rows().await;
    let out = w.payer("known-works.example").await;
    assert_eq!(
        out.organization.map(|o| (o.id, out.created)),
        Some((known, false))
    );
    assert_eq!(w.rows().await, before, "a known organization gains nothing");

    let made = w.payer("www.Payer.example").await;
    assert!(made.created);
    let org = made.organization.unwrap();
    assert_eq!(org.name, "Payer Works");
    assert_eq!(
        w.made_by("organization", org.id).await,
        (Some(PAYERS.to_owned()), Some("revenue".to_owned()))
    );
    assert_eq!(w.graph_class(org.id).await.as_deref(), Some("revenue"));
    let again = w.payer("payer.example").await;
    assert_eq!(
        again.organization.map(|o| (o.id, again.created)),
        Some((org.id, false))
    );
    // The previous release's rows hold the domain, unadopted.
    let row = sqlx::query(
        "SELECT c.origin, c.name, c.number, d.source, d.is_primary FROM crm.company c \
         JOIN crm.company_domain d ON d.company_id = c.id WHERE d.domain = 'payer.example'",
    )
    .fetch_one(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("origin"), "directory");
    assert_eq!(row.get::<String, _>("name"), "Payer Works");
    assert_eq!(row.get::<i64, _>("number"), org.number);
    assert_eq!(row.get::<String, _>("source"), "directory");
    assert!(row.get::<bool, _>("is_primary"));
    let created =
        "SELECT count(*) FROM events.outbox WHERE type = 'directory.organization.created'";
    assert_eq!(w.fx.count(created).await, 1);
}

/// Two customers of one domain at the same time are one organization.
#[tokio::test]
async fn two_arrivals_of_one_domain_make_one_organization() {
    let w = Arc::new(World::new().await);
    w.switch(PAYERS, true).await;
    let mut first = w.fx.begin().await;
    let made = w.payer_in(&mut first, "payer.example").await.unwrap();
    let other = Arc::clone(&w);
    let second = tokio::spawn(async move {
        let mut tx = other.fx.begin().await;
        let out = other.payer_in(&mut tx, "payer.example").await;
        if out.is_ok() {
            tx.commit().await.unwrap();
        }
        out
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!second.is_finished(), "the second arrival waits");
    first.commit().await.unwrap();
    let second = second.await.unwrap().unwrap();
    assert_eq!(second.organization, made.organization);
    assert!(!second.created);
}

/// The rules that always apply do not take a record a source made for one that is known: with the
/// source on they create and link nobody they did not before. A rule that would have created the
/// record makes it an ordinary one.
#[tokio::test]
async fn a_source_made_record_is_unknown_to_the_rules_that_always_apply() {
    let w = World::new().await;
    w.switch(VISITORS, true).await;
    w.switch(PAYERS, true).await;
    let org = w.payer("payer.example").await.organization.unwrap();
    let person = w.visitor("una@payer.example").await.person.unwrap();
    let before = w.rows().await;

    // A meeting with somebody at the paying organization creates nobody, as before.
    let guest = w.arrival("guest@payer.example", CreationPolicy::IfOrgKnown);
    let out = w.ensure("fxtwo", &guest).await.unwrap();
    assert!(out.person.is_none(), "{out:?}");
    assert!(out.organization.is_none());
    assert_eq!(out.rule, ResolveRule::UnknownBusinessDomain);
    // Nor is the visitor somebody a read or a meeting knows.
    for policy in [CreationPolicy::Never, CreationPolicy::IfOrgKnown] {
        let out = w
            .ensure("fxtwo", &w.arrival("una@payer.example", policy))
            .await
            .unwrap();
        assert!(out.person.is_none(), "{out:?}");
    }
    assert_eq!(w.rows().await, before);
    let resolver = w.resolver();
    let cx = Ctx::system("tests", wrapt_testkit::manual_clock());
    let read = resolver
        .resolve_person(&cx, w.fx.project, "una@payer.example")
        .await
        .unwrap();
    assert!(read.person.is_none() && read.organization.is_none());
    // The plugin of the source finds its organization by the domain.
    let answer = |plugin: Option<&'static str>| {
        let (resolver, cx) = (&resolver, &cx);
        async move {
            let hint = "billing@payer.example";
            match plugin {
                None => resolver.resolve_organization(cx, w.fx.project, hint).await,
                Some(p) => {
                    resolver
                        .resolve_organization_for(cx, w.fx.project, hint, p)
                        .await
                }
            }
            .unwrap()
            .organization
            .map(|o| o.id)
        }
    };
    assert_eq!(answer(None).await, None);
    assert_eq!(answer(Some("fxtwo")).await, None);
    assert_eq!(answer(Some("fxdep")).await, Some(org.id));

    // A form does create a person: the visitor becomes an ordinary lead.
    let form = w.arrival("una@payer.example", CreationPolicy::Always);
    let lead = w.ensure("fxdep", &form).await.unwrap().person.unwrap();
    assert_eq!((lead.id, lead.created), (person.id, false));
    assert_eq!(w.made_by("person", person.id).await, (None, None));
    assert_eq!(w.graph_class(person.id).await, None);
}

/// The analytics reports and the lists of companies name the records the CRM would show.
#[tokio::test]
async fn a_source_made_record_is_in_no_export_and_no_list() {
    let w = World::new().await;
    w.switch(VISITORS, true).await;
    w.switch(PAYERS, true).await;
    let person = w.visitor("una@stranger.example").await.person.unwrap();
    let org = w.payer("payer.example").await.organization.unwrap();
    let clock: Arc<dyn wrapt_core::time::Clock> = wrapt_testkit::manual_clock();
    let exports = wrapt_directory::DirectoryExporter::build(
        w.fx.test.db().clone(),
        clock.clone(),
        Some(b"a-fictional-pepper".to_vec()),
    );
    let page = || ExportPage {
        cursor: None,
        limit: 10,
    };
    let resolver = w.resolver();
    let cx = Ctx::system("tests", clock);
    let counts = async || {
        (
            exports.companies(None, page()).await.unwrap().rows.len(),
            exports
                .company_domains(None, page())
                .await
                .unwrap()
                .rows
                .len(),
            exports
                .person_email_keys(None, page())
                .await
                .unwrap()
                .rows
                .len(),
            resolver
                .organization_page(&cx, &ProjectFilter::Any, None, 10)
                .await
                .unwrap()
                .len(),
        )
    };
    assert_eq!(counts().await, (0, 0, 0, 0));
    // Their creation by a rule brings them in.
    let crm = w.writer("crm");
    let mut tx = w.fx.begin().await;
    crm.take_over(&mut tx, person.id).await.unwrap();
    crm.take_over(&mut tx, org.id).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(counts().await, (1, 1, 1, 1));
}

/// The CRM asks which of its unadopted records only a source made, and makes one its own.
#[tokio::test]
async fn a_plugin_takes_over_a_record_a_source_made() {
    let w = World::new().await;
    w.switch(VISITORS, true).await;
    w.switch(PAYERS, true).await;
    let person = w.visitor("una@stranger.example").await.person.unwrap();
    let org = w.payer("payer.example").await.organization.unwrap();
    let lead = w
        .ensure(
            "fxdep",
            &w.arrival("lead@stranger.example", CreationPolicy::Always),
        )
        .await
        .unwrap()
        .person
        .unwrap();
    let crm = w.writer("crm");
    let all = [person.id, org.id, lead.id];
    let mut tx = w.fx.begin().await;
    let made = crm.source_made(&mut tx, &all).await.unwrap();
    let mut expected = vec![
        (person.id, VISITORS.to_owned()),
        (org.id, PAYERS.to_owned()),
    ];
    expected.sort();
    assert_eq!(made.into_iter().collect::<Vec<_>>(), expected);
    for id in all {
        crm.take_over(&mut tx, id).await.unwrap();
    }
    assert!(crm.source_made(&mut tx, &all).await.unwrap().is_empty());
    tx.commit().await.unwrap();
    assert_eq!(w.made_by("organization", org.id).await, (None, None));
    assert_eq!(w.graph_class(org.id).await, None);
}

/// The CRM creates a record by its own rules: the one a source made becomes that record, with its
/// key, and the CRM writes its own rows. An ordinary record is never claimed.
#[tokio::test]
async fn a_created_record_is_the_one_a_source_made() {
    let w = World::new().await;
    w.switch(VISITORS, true).await;
    w.switch(PAYERS, true).await;
    let person = w.visitor("una+news@stranger.example").await.person.unwrap();
    let org = w.payer("payer.example").await.organization.unwrap();
    w.ensure(
        "fxdep",
        &w.arrival("lead@stranger.example", CreationPolicy::Always),
    )
    .await
    .unwrap();
    let crm = w.writer("crm");
    let mut tx = w.fx.begin().await;
    let claim = |kind, value: &str| ClaimRecord {
        project: w.fx.project,
        kind,
        title: "Una Chosen".to_owned(),
        values: vec![value.to_owned()],
        match_keys: if kind == EntityKind::Person {
            vec![value.to_owned()]
        } else {
            Vec::new()
        },
    };
    for (kind, value) in [
        (EntityKind::Person, "lead@stranger.example"),
        (EntityKind::Person, "nobody@stranger.example"),
        (EntityKind::Organization, "stranger.example"),
    ] {
        assert_eq!(
            crm.claim_source_made(&mut tx, &claim(kind, value))
                .await
                .unwrap(),
            None
        );
    }
    // Another spelling of the address is the same person.
    let claimed = crm
        .claim_source_made(&mut tx, &claim(EntityKind::Person, "una@stranger.example"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!((claimed.id, claimed.number), (person.id, person.number));
    let claimed = crm
        .claim_source_made(&mut tx, &claim(EntityKind::Organization, "payer.example"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!((claimed.id, claimed.number), (org.id, org.number));
    tx.commit().await.unwrap();
    for (table, id) in [("person", person.id), ("organization", org.id)] {
        assert_eq!(w.made_by(table, id).await, (None, None), "{table}");
        assert_eq!(w.graph_class(id).await, None, "{table}");
    }
    assert_eq!(
        w.fx.count("SELECT count(*) FROM graph.entity WHERE title = 'Una Chosen'")
            .await,
        2
    );
    assert_eq!(
        w.fx.count(
            "SELECT (SELECT count(*) FROM crm.company) + (SELECT count(*) FROM crm.person \
             WHERE full_name <> 'Una Fixture') + (SELECT count(*) FROM crm.company_domain) \
             + (SELECT count(*) FROM crm.person_email WHERE email LIKE 'una%')"
        )
        .await,
        0,
        "the CRM writes its own rows"
    );
}

/// The purge of the plugin takes what only its sources made, the previous release's rows
/// included; a record another plugin asserts by now stays.
#[tokio::test]
async fn a_purge_takes_what_only_a_source_made() {
    let w = World::new().await;
    w.switch(VISITORS, true).await;
    w.switch(PAYERS, true).await;
    w.visitor("una@stranger.example").await;
    let org = w.payer("payer.example").await.organization.unwrap();
    let kept = w.visitor("kept@stranger.example").await.person.unwrap();
    w.ensure(
        "fxtwo",
        &w.arrival("kept@stranger.example", CreationPolicy::Always),
    )
    .await
    .unwrap();
    let mut tx = w.fx.begin().await;
    w.writer("fxdep").purge_source(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    let left: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM directory.person UNION ALL SELECT id FROM directory.organization \
         UNION ALL SELECT id FROM crm.person UNION ALL SELECT id FROM crm.company",
    )
    .fetch_all(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(left, [kept.id, kept.id]);
    assert_eq!(
        w.fx.count("SELECT count(*) FROM crm.company_domain").await,
        0,
        "{org:?}"
    );
}

/// Nothing is created while the Directory is purged.
#[tokio::test]
async fn a_source_creates_nothing_during_a_purge() {
    let w = World::new().await;
    w.switch(VISITORS, true).await;
    sqlx::query("UPDATE directory.purge_fence SET purging_since = now()")
        .execute(w.fx.test.admin())
        .await
        .unwrap();
    let out = w
        .ensure("fxdep", &w.arrival("una@stranger.example", visitors()))
        .await;
    assert!(matches!(out, Err(DirectoryError::Fenced)), "{out:?}");
}

/// The purge of the plugin waits for a creation under way and takes what it made; a creation that
/// starts after it finds the source off.
#[tokio::test]
async fn a_purge_of_the_plugin_waits_for_a_creation_under_way() {
    let w = Arc::new(World::new().await);
    w.switch(PAYERS, true).await;
    let mut tx = w.fx.begin().await;
    w.payer_in(&mut tx, "payer.example").await.unwrap();
    let purger = Arc::clone(&w);
    let purge = tokio::spawn(async move {
        let mut tx = purger.fx.begin().await;
        purger.writer("fxdep").purge_source(&mut tx).await.unwrap();
        tx.commit().await.unwrap();
    });
    assert!(w.fx.lock_waited("transactionid").await, "the purge waits");
    tx.commit().await.unwrap();
    purge.await.unwrap();
    assert_eq!(
        w.fx.count("SELECT count(*) FROM directory.organization")
            .await,
        0
    );
    assert_eq!(w.payer("payer.example").await.rule, ResolveRule::SourceOff);
}
