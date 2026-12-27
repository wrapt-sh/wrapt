//! `DirectoryWrites::ensure_person` and `DirectoryReads::changed_since` against a real database
//! (DR5b design D6): people are found or created under the CRM's rules without the CRM, written
//! with the caller as their only source and reverse-written as the legacy rows the previous
//! release reads (unadopted).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::sync::Arc;

use sqlx::Row;
use support::Fx;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_directory::{DirectoryWriter, ResolverConfig};
use wrapt_directory_api::{
    AssertionMethod, Changed, CreationPolicy, DirectoryError, DirectoryReads, DirectoryWrites,
    EnsurePerson, ErasedLedger, ErasedProbe, IdentifierKind, OrganizationLink, ResolveRule,
    Watermark,
};
use wrapt_events::Events;
use wrapt_graph::{Graph, GraphRegistry};

struct Ledger(Vec<String>);

#[async_trait::async_trait]
impl ErasedLedger for Ledger {
    async fn is_erased(&self, _cx: &Ctx, probe: &ErasedProbe<'_>) -> Result<bool, DirectoryError> {
        Ok(self.0.iter().any(|k| k == probe.match_key))
    }
}

struct Wired {
    fx: Fx,
    graph: Graph,
    events: Events,
    erased: Vec<String>,
}

async fn wired(erased: &[&str]) -> Wired {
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
    Wired {
        fx,
        graph,
        events,
        erased: erased.iter().map(|s| (*s).to_owned()).collect(),
    }
}

impl Wired {
    fn writer(&self, plugin: &str) -> DirectoryWriter {
        Fx::writer(plugin)
            .with_graph(self.graph.clone())
            .with_events(self.events.clone())
            .with_resolver(ResolverConfig {
                access_module: "crm".to_owned(),
                instance_project: Uuid::nil(),
                workspace_domains: vec!["ours.example".to_owned()],
                erased: vec![Arc::new(Ledger(self.erased.clone()))],
                creation_erased: Vec::new(),
            })
    }

    /// An organization that holds `domain`, written by the `crm` plugin.
    async fn known_org(&self, domain: &str) -> Uuid {
        let org = self.fx.organization(900, "Known Works");
        let mut tx = self.fx.begin().await;
        let w = Fx::crm();
        w.upsert_organization(&mut tx, &org).await.unwrap();
        let mut d = self.fx.email(org.id, domain, AssertionMethod::Manual);
        d.kind = IdentifierKind::Domain;
        d.match_key = None;
        w.assert_identifier(&mut tx, &d).await.unwrap();
        tx.commit().await.unwrap();
        // The legacy company row the CRM keeps for the same organization (the affiliation's FK).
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

    fn request(&self, email: &str, policy: CreationPolicy) -> EnsurePerson {
        EnsurePerson {
            project: self.fx.project,
            email: email.to_owned(),
            display_name: Some("Una Fixture".to_owned()),
            policy,
            method: AssertionMethod::Form,
            organization: OrganizationLink::ByDomain,
        }
    }

    async fn ensure(
        &self,
        plugin: &str,
        request: &EnsurePerson,
    ) -> Result<wrapt_directory_api::Ensured, DirectoryError> {
        let mut tx = self.fx.begin().await;
        let out = self.writer(plugin).ensure_person(&mut tx, request).await;
        if out.is_ok() {
            tx.commit().await.unwrap();
        }
        out
    }

    async fn people(&self) -> i64 {
        self.fx.count("SELECT count(*) FROM directory.person").await
    }
}

#[tokio::test]
async fn ensure_person_never_creates_nothing() {
    let w = wired(&[]).await;
    let out = w
        .ensure(
            "fxdep",
            &w.request("una@nowhere-known.example", CreationPolicy::Never),
        )
        .await
        .unwrap();
    assert!(out.person.is_none());
    assert_eq!(out.rule, ResolveRule::UnknownBusinessDomain);
    assert_eq!(w.people().await, 0);
    assert_eq!(w.fx.count("SELECT count(*) FROM crm.person").await, 0);
}

#[tokio::test]
async fn ensure_person_if_org_known_creates_only_at_a_known_organization() {
    let w = wired(&[]).await;
    let org = w.known_org("known-works.example").await;
    let unknown = w
        .ensure(
            "fxdep",
            &w.request("una@stranger.example", CreationPolicy::IfOrgKnown),
        )
        .await
        .unwrap();
    assert!(unknown.person.is_none());
    assert_eq!(w.people().await, 0);

    let known = w
        .ensure(
            "fxdep",
            &w.request("una@known-works.example", CreationPolicy::IfOrgKnown),
        )
        .await
        .unwrap();
    let person = known.person.expect("a person at a known organization");
    assert!(person.created);
    assert_eq!(known.organization.as_ref().map(|o| o.id), Some(org));
    assert_eq!(w.people().await, 1);
    // The caller asserted the works_at relation to the known organization.
    let relation: Vec<(String, String)> = sqlx::query(
        "SELECT a.source_plugin, a.method FROM directory.relation r \
         JOIN directory.relation_assertion a ON a.relation_id = r.id \
         WHERE r.from_id = $1 AND r.to_id = $2 AND r.kind = 'works_at'",
    )
    .bind(person.id)
    .bind(org)
    .fetch_all(w.fx.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect();
    assert_eq!(relation, vec![("fxdep".to_owned(), "form".to_owned())]);
}

#[tokio::test]
async fn ensure_person_always_creates_with_the_caller_as_only_source() {
    let w = wired(&[]).await;
    let out = w
        .ensure(
            "fxdep",
            &w.request("Una.Fixture@stranger.example", CreationPolicy::Always),
        )
        .await
        .unwrap();
    let person = out.person.expect("created");
    assert!(person.created);
    assert!(out.organization.is_none());
    assert_eq!(w.fx.sources("person", person.id).await, vec!["fxdep"]);
    let asserted: Vec<String> = sqlx::query_scalar(
        "SELECT a.source_plugin FROM directory.identifier i \
         JOIN directory.identifier_assertion a ON a.identifier_id = i.id WHERE i.entity_id = $1",
    )
    .bind(person.id)
    .fetch_all(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(asserted, vec!["fxdep"]);
    // The graph row is the Directory's, with the key the person got.
    let (module, number): (String, i64) =
        sqlx::query_as("SELECT module, number FROM graph.entity WHERE id = $1")
            .bind(person.id)
            .fetch_one(w.fx.test.admin())
            .await
            .unwrap();
    assert_eq!((module.as_str(), number), ("directory", person.number));
    // `directory.person.created` was emitted once, naming the caller and no value.
    let events: Vec<(String, serde_json::Value)> = sqlx::query(
        "SELECT type, payload FROM events.outbox WHERE type = 'directory.person.created'",
    )
    .fetch_all(w.fx.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].1["source_plugin"], "fxdep");
    assert!(!events[0].1.to_string().contains("stranger.example"));
}

#[tokio::test]
async fn ensure_person_reverse_writes_the_unadopted_legacy_rows() {
    let w = wired(&[]).await;
    let org = w.known_org("known-works.example").await;
    let out = w
        .ensure(
            "fxdep",
            &w.request("Una.Fixture@known-works.example", CreationPolicy::Always),
        )
        .await
        .unwrap();
    let id = out.person.unwrap().id;
    let row = sqlx::query("SELECT full_name, origin, number FROM crm.person WHERE id = $1")
        .bind(id)
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("origin"), "directory");
    assert_eq!(row.get::<String, _>("full_name"), "Una Fixture");
    let email = sqlx::query(
        "SELECT email, match_key, is_primary, source FROM crm.person_email WHERE person_id = $1",
    )
    .bind(id)
    .fetch_one(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        email.get::<String, _>("email"),
        "una.fixture@known-works.example"
    );
    assert_eq!(email.get::<String, _>("source"), "directory");
    assert!(email.get::<bool, _>("is_primary"));
    let affiliation = sqlx::query(
        "SELECT company_id, is_current, source FROM crm.affiliation WHERE person_id = $1",
    )
    .bind(id)
    .fetch_one(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(affiliation.get::<Uuid, _>("company_id"), org);
    assert!(affiliation.get::<bool, _>("is_current"));
    assert_eq!(affiliation.get::<String, _>("source"), "directory");
}

#[tokio::test]
async fn ensure_person_never_creates_an_erased_address() {
    let w = wired(&["una@stranger.example"]).await;
    for policy in [CreationPolicy::Always, CreationPolicy::IfOrgKnown] {
        let out = w
            .ensure("fxdep", &w.request("una@stranger.example", policy))
            .await
            .unwrap();
        assert!(out.person.is_none());
        assert_eq!(out.rule, ResolveRule::Erased);
    }
    assert_eq!(w.people().await, 0);
    assert_eq!(w.fx.count("SELECT count(*) FROM crm.person").await, 0);
}

#[tokio::test]
async fn ensure_person_gives_an_existing_person_the_callers_assertion_and_no_second_record() {
    let w = wired(&[]).await;
    let first = w
        .ensure(
            "fxdep",
            &w.request("una@stranger.example", CreationPolicy::Always),
        )
        .await
        .unwrap()
        .person
        .unwrap();
    // A second plugin asks for the same address (written differently): it finds the person.
    let mut request = w.request("UNA@Stranger.example", CreationPolicy::Never);
    request.method = AssertionMethod::DomainExact;
    let second = w.ensure("fxtwo", &request).await.unwrap().person.unwrap();
    assert_eq!(second.id, first.id);
    assert!(!second.created);
    assert_eq!(w.people().await, 1);
    assert_eq!(w.fx.count("SELECT count(*) FROM crm.person").await, 1);
    assert_eq!(
        w.fx.sources("person", first.id).await,
        vec!["fxdep", "fxtwo"]
    );
    let by: Vec<String> = sqlx::query_scalar(
        "SELECT a.source_plugin FROM directory.identifier i \
         JOIN directory.identifier_assertion a ON a.identifier_id = i.id \
         WHERE i.entity_id = $1 ORDER BY 1",
    )
    .bind(first.id)
    .fetch_all(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(by, vec!["fxdep", "fxtwo"]);
    // One `created` event only.
    assert_eq!(
        w.fx.count("SELECT count(*) FROM events.outbox WHERE type = 'directory.person.created'")
            .await,
        1
    );
}

#[tokio::test]
async fn ensure_person_asserts_only_as_its_own_plugin() {
    let w = wired(&[]).await;
    w.ensure(
        "fxdep",
        &w.request("una@stranger.example", CreationPolicy::Always),
    )
    .await
    .unwrap();
    let foreign = w
        .fx
        .count("SELECT count(*) FROM directory.identifier_assertion WHERE source_plugin <> 'fxdep'")
        .await;
    assert_eq!(foreign, 0);
}

#[tokio::test]
async fn ensure_person_without_the_resolver_or_a_graph_is_unavailable() {
    let w = wired(&[]).await;
    let mut tx = w.fx.begin().await;
    let bare = Fx::writer("fxdep");
    let out = bare
        .ensure_person(
            &mut tx,
            &w.request("una@stranger.example", CreationPolicy::Always),
        )
        .await;
    assert_eq!(out, Err(DirectoryError::Unavailable));
}

#[tokio::test]
async fn changed_since_pages_in_order_and_batch_equals_singles() {
    let w = wired(&[]).await;
    for n in 0..5 {
        w.ensure(
            "fxdep",
            &w.request(&format!("p{n}@stranger.example"), CreationPolicy::Always),
        )
        .await
        .unwrap();
    }
    let org = w.fx.organization(901, "Paged Works");
    let mut tx = w.fx.begin().await;
    Fx::crm().upsert_organization(&mut tx, &org).await.unwrap();
    tx.commit().await.unwrap();

    let reader = w.fx.reader();
    let all = reader.changed_since(&w.fx.cx, None, 100).await.unwrap();
    assert_eq!(all.len(), 6);
    let marks: Vec<Watermark> = all.iter().map(Changed::watermark).collect();
    let mut sorted = marks.clone();
    sorted.sort_by_key(|m| (m.updated_at, m.id));
    assert_eq!(marks, sorted);

    // Pages of two, each after the last row of the previous one, equal the single read.
    let mut paged = Vec::new();
    let mut after = None;
    loop {
        let page = reader.changed_since(&w.fx.cx, after, 2).await.unwrap();
        if page.is_empty() {
            break;
        }
        assert!(page.len() <= 2);
        after = page.last().map(Changed::watermark);
        paged.extend(page);
    }
    assert_eq!(paged, all);
    // After the last row nothing is left.
    let last = all.last().map(Changed::watermark);
    assert!(
        reader
            .changed_since(&w.fx.cx, last, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

/// Campaigns' `ensure_person` (the CRM's `ensure_person_in`) applies no domain rule and links no
/// organization: an address at a workspace domain, which the web intake never turns into a
/// person, becomes one, with no `works_at` relation and no affiliation.
#[tokio::test]
async fn ensure_person_without_an_organization_applies_no_domain_rule_and_links_nothing() {
    let w = wired(&[]).await;
    let org = w.known_org("known-works.example").await;
    let mut internal = w.request("una@ours.example", CreationPolicy::Always);
    let by_rules = w.ensure("fxdep", &internal).await.unwrap();
    assert!(
        by_rules.person.is_none(),
        "the rules refuse an internal domain"
    );
    internal.organization = OrganizationLink::None;
    let out = w.ensure("fxdep", &internal).await.unwrap();
    let person = out.person.expect("created without the domain rules");
    assert!(person.created);
    assert!(out.organization.is_none());
    // Even at a domain a known organization holds, no organization is linked.
    let mut at_org = w.request("una@known-works.example", CreationPolicy::Always);
    at_org.organization = OrganizationLink::None;
    let out = w.ensure("fxdep", &at_org).await.unwrap();
    assert!(out.person.unwrap().created);
    assert_eq!(
        w.fx.count("SELECT count(*) FROM directory.relation WHERE kind = 'works_at'")
            .await,
        0
    );
    assert_eq!(w.fx.count("SELECT count(*) FROM crm.affiliation").await, 0);
    let _ = org;
}

/// A meeting's own override names the organization: the new person is linked to it whatever the
/// domain of the address says (the CRM's `person_core` with the forced company).
#[tokio::test]
async fn ensure_person_with_a_forced_organization_links_that_one() {
    let w = wired(&[]).await;
    let org = w.known_org("known-works.example").await;
    let mut request = w.request("una@stranger.example", CreationPolicy::IfOrgKnown);
    let none = w.ensure("fxdep", &request).await.unwrap();
    assert!(none.person.is_none(), "an unknown domain creates nothing");
    request.organization = OrganizationLink::Forced(org);
    let out = w.ensure("fxdep", &request).await.unwrap();
    let person = out.person.expect("created at the forced organization");
    assert!(person.created);
    assert_eq!(
        w.fx.count(&format!(
            "SELECT count(*) FROM crm.affiliation WHERE person_id = '{}' AND company_id = '{org}'",
            person.id
        ))
        .await,
        1
    );
}
