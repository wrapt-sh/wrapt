//! The end of what a creation source wrote (ADR-0126 section 10): its plugin lists the addresses
//! and ends those whose data it no longer has; nothing another rule or another plugin said ends
//! with them, and no record is deleted.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::sync::Arc;

use serde_json::{Value, json};
use support::Fx;
use support::sources::{VISITORS, World};
use uuid::Uuid;
use wrapt_directory_api::{
    AssertionMethod, CreationPolicy, DirectoryError, DirectoryWrites, EnsurePerson, IdentifierKind,
    OrganizationLink, SourceArrival, SourceStatement,
};

fn visitors() -> CreationPolicy {
    CreationPolicy::IfSourceEnabled {
        source: VISITORS.to_owned(),
        arrival: SourceArrival::Backfill,
        evidence: json!({"site": "acme"}),
    }
}

impl World {
    async fn ensure(&self, plugin: &str, email: &str, policy: CreationPolicy) -> Option<Uuid> {
        let mut tx = self.fx.begin().await;
        let request = EnsurePerson {
            project: self.fx.project,
            email: email.to_owned(),
            display_name: Some("Una Fixture".to_owned()),
            policy,
            method: AssertionMethod::EmailExact,
            organization: OrganizationLink::ByDomain,
        };
        let out = self
            .writer(plugin)
            .ensure_person(&mut tx, &request)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        out.person.map(|p| p.id)
    }

    async fn visitor(&self, email: &str) -> Uuid {
        self.ensure("fxdep", email, visitors()).await.unwrap()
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

    async fn listed(&self, plugin: &str) -> Vec<SourceStatement> {
        let mut tx = self.fx.begin().await;
        let mut all = Vec::new();
        loop {
            let after = all.last().map(|s: &SourceStatement| s.id);
            let page = self
                .writer(plugin)
                .source_statements_after(&mut tx, after, 2)
                .await
                .unwrap();
            if page.is_empty() {
                return all;
            }
            all.extend(page);
        }
    }

    async fn end(&self, plugin: &str, ids: &[Uuid]) -> u64 {
        let mut tx = self.fx.begin().await;
        let ended = self
            .writer(plugin)
            .end_source_statements(&mut tx, ids)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        ended
    }

    /// Who says something about the address, with what it keeps.
    async fn said(&self, email: &str) -> Vec<(String, Value)> {
        sqlx::query_as(
            "SELECT a.source_plugin, a.evidence FROM directory.identifier i \
             JOIN directory.identifier_assertion a ON a.identifier_id = i.id \
             WHERE i.value_norm = $1 ORDER BY 1",
        )
        .bind(email)
        .fetch_all(self.fx.test.admin())
        .await
        .unwrap()
    }

    async fn events(&self, kind: &str) -> Vec<Value> {
        sqlx::query_scalar("SELECT payload FROM events.outbox WHERE type = $1 ORDER BY id")
            .bind(kind)
            .fetch_all(self.fx.test.admin())
            .await
            .unwrap()
    }
}

fn addresses(statements: &[SourceStatement]) -> Vec<&str> {
    let mut all: Vec<&str> = statements.iter().map(|s| s.address.as_str()).collect();
    all.sort_unstable();
    all
}

/// The address, its evidence, where the person works and the CRM's copy of them go; the person
/// and the organization stay.
#[tokio::test]
async fn a_plugin_ends_what_its_source_wrote_and_nothing_else() {
    let w = World::new().await;
    w.switch(VISITORS, true).await;
    let org = w.known_org("known.example").await;
    let una = w.visitor("una@known.example").await;
    let ned = w.visitor("ned@stranger.example").await;
    let tia = w.visitor("tia@stranger.example").await;
    w.ensure("fxdep", "lea@reader.example", CreationPolicy::Always)
        .await
        .unwrap();
    // The CRM takes Tia over.
    let mut tx = w.fx.begin().await;
    let crm = w.writer("crm");
    crm.take_over(&mut tx, tia).await.unwrap();
    let address =
        w.fx.email(tia, "tia@stranger.example", AssertionMethod::Manual);
    crm.assert_identifier(&mut tx, &address).await.unwrap();
    tx.commit().await.unwrap();

    let listed = w.listed("fxdep").await;
    assert_eq!(
        addresses(&listed),
        [
            "ned@stranger.example",
            "tia@stranger.example",
            "una@known.example"
        ],
        "also of a record another plugin took over, and nothing a form said"
    );
    assert!(w.listed("fxtwo").await.is_empty());
    let marked = json!({"site": "acme", "creation_source": VISITORS});
    assert_eq!(
        w.said("una@known.example").await,
        [("fxdep".to_owned(), marked)]
    );

    let over: Vec<Uuid> = listed
        .iter()
        .filter(|s| s.person != ned)
        .map(|s| s.id)
        .collect();
    assert_eq!(w.end("fxtwo", &over).await, 0, "another plugin's");
    assert_eq!(w.end("fxdep", &over).await, 2);
    assert_eq!(w.end("fxdep", &over).await, 0);
    assert_eq!(
        addresses(&w.listed("fxdep").await),
        ["ned@stranger.example"]
    );
    assert!(w.said("una@known.example").await.is_empty());
    assert_eq!(
        w.said("tia@stranger.example").await,
        [("crm".to_owned(), json!({}))]
    );
    assert_eq!(w.said("lea@reader.example").await.len(), 1);
    let left = |sql: &'static str| {
        let w = &w;
        async move {
            sqlx::query_scalar::<_, i64>(sql)
                .bind(una)
                .bind(org)
                .fetch_one(w.fx.test.admin())
                .await
                .unwrap()
        }
    };
    for gone in [
        "SELECT count(*) FROM directory.relation WHERE from_id = $1 AND to_id = $2",
        "SELECT count(*) FROM crm.affiliation WHERE person_id = $1 AND company_id = $2",
        "SELECT count(*) FROM crm.person_email WHERE person_id = $1 AND $2::uuid IS NOT NULL",
        "SELECT count(*) FROM directory.identifier WHERE entity_id = $1 AND $2::uuid IS NOT NULL",
    ] {
        assert_eq!(left(gone).await, 0, "{gone}");
    }
    let stays = "SELECT count(*) FROM directory.person p JOIN crm.person c ON c.id = p.id \
                 WHERE p.id = $1 AND $2::uuid IS NOT NULL";
    assert_eq!(left(stays).await, 1);
    assert!(w.fx.sources("person", una).await.is_empty());
    assert_eq!(w.fx.sources("organization", org).await, ["crm"]);
    assert_eq!(w.fx.sources("person", tia).await, ["crm"]);

    let retracted = w.events("directory.identifier.retracted").await;
    let mut ends: Vec<(Uuid, bool)> = retracted
        .iter()
        .map(|e| {
            let person = e["entity_id"].as_str().unwrap().parse().unwrap();
            (person, e["closed"].as_bool().unwrap())
        })
        .collect();
    ends.sort_unstable();
    let mut expected = [(una, true), (tia, false)];
    expected.sort_unstable();
    assert_eq!(ends, expected);
    assert!(!json!(retracted).to_string().contains('@'));
    let relations = w.events("directory.relation.retracted").await;
    assert_eq!(relations.len(), 1);
    assert_eq!(relations[0]["to_id"], json!(org));
}

/// A rule that only finds people says nothing of its own about somebody a source made, so the
/// statement still ends with the source's data. A rule that would have created the person does.
#[tokio::test]
async fn only_a_rule_that_creates_people_takes_a_statement_from_the_source() {
    let w = World::new().await;
    w.switch(VISITORS, true).await;
    w.known_org("known.example").await;
    let una = w.visitor("una@known.example").await;
    let mut tx = w.fx.begin().await;
    w.writer("crm").take_over(&mut tx, una).await.unwrap();
    tx.commit().await.unwrap();
    let found = w
        .ensure("fxdep", "una@known.example", CreationPolicy::Never)
        .await;
    assert_eq!(found, Some(una));
    let listed = w.listed("fxdep").await;
    assert_eq!(addresses(&listed), ["una@known.example"]);
    let marks = "SELECT count(*) FROM directory.relation_assertion \
                 WHERE evidence ->> 'creation_source' = 'fxdep.visitors'";
    assert_eq!(w.fx.count(marks).await, 1, "and where the person works");

    w.ensure("fxdep", "una@known.example", CreationPolicy::Always)
        .await
        .unwrap();
    assert!(w.listed("fxdep").await.is_empty());
    assert_eq!(w.fx.count(marks).await, 0);
    assert_eq!(w.end("fxdep", &[listed[0].id]).await, 0);
    assert_eq!(w.said("una@known.example").await.len(), 1);
}

/// Somebody who arrives again while the plugin compares its statements waits for it, and is not
/// lost with the statement that ends.
#[tokio::test]
async fn an_arrival_during_the_end_keeps_the_address() {
    let w = Arc::new(World::new().await);
    w.switch(VISITORS, true).await;
    let una = w.visitor("una@stranger.example").await;
    let mut tx = w.fx.begin().await;
    let writer = w.writer("fxdep");
    let page = writer
        .source_statements_after(&mut tx, None, 10)
        .await
        .unwrap();
    let again = Arc::clone(&w);
    let arrival = tokio::spawn(async move { again.visitor("una@stranger.example").await });
    assert!(w.fx.lock_waited("transactionid").await, "it waits");
    writer
        .end_source_statements(&mut tx, &[page[0].id])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(arrival.await.unwrap(), una);
    assert_eq!(
        addresses(&w.listed("fxdep").await),
        ["una@stranger.example"]
    );
    assert_eq!(w.fx.sources("person", una).await, ["fxdep"]);
    let copies = "SELECT count(*) FROM crm.person_email WHERE email = 'una@stranger.example'";
    assert_eq!(w.fx.count(copies).await, 1);
}

/// A purge of the Directory needs nothing ended.
#[tokio::test]
async fn nothing_ends_during_a_purge() {
    let w = World::new().await;
    sqlx::query("UPDATE directory.purge_fence SET purging_since = now()")
        .execute(w.fx.test.admin())
        .await
        .unwrap();
    let mut tx = w.fx.begin().await;
    let out = w
        .writer("fxdep")
        .source_statements_after(&mut tx, None, 10)
        .await;
    assert!(matches!(out, Err(DirectoryError::Fenced)), "{out:?}");
}
