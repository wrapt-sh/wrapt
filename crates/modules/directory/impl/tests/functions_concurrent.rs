//! Two writers of the same people at the same moment: one waits for the other, neither runs into
//! a deadlock, and what they leave is whole.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::sync::Arc;

use serde_json::json;
use support::Fx;
use uuid::Uuid;
use wrapt_directory::DirectoryWriter;
use wrapt_directory_api::{
    AssertIdentifier, AssertRelation, AssertionMethod, DirectoryError, DirectoryWrites, EntityKind,
    IdentifierKind, MergeEntities, PersonUpsert, RegisterEntity, RelationKind, Visibility,
};
use wrapt_events::Events;
use wrapt_graph::{Graph, GraphRegistry};

/// How often each pair of writers meets.
const ROUNDS: usize = 25;

struct World {
    fx: Fx,
    crm: DirectoryWriter,
    other: DirectoryWriter,
}

/// Two people with addresses of two plugins, one of which works somewhere.
struct Pair {
    people: [PersonUpsert; 2],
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
        let wired = |plugin| {
            Fx::writer(plugin)
                .with_graph(graph.clone())
                .with_events(events.clone())
        };
        Self {
            crm: wired("crm"),
            other: wired("fxdep"),
            fx,
        }
    }

    async fn run<T>(
        &self,
        call: impl AsyncFnOnce(&mut wrapt_db::Tx) -> Result<T, DirectoryError>,
    ) -> Result<T, DirectoryError> {
        let mut tx = self.fx.begin().await;
        let done = call(&mut tx).await;
        if done.is_ok() {
            tx.commit().await.unwrap();
        } else {
            tx.rollback().await.unwrap();
        }
        done
    }

    fn address(&self, person: Uuid, value: &str) -> AssertIdentifier {
        AssertIdentifier {
            project_id: self.fx.project,
            entity_id: person,
            kind: IdentifierKind::Email,
            value: value.to_owned(),
            match_key: Some(value.to_owned()),
            is_primary: true,
            method: AssertionMethod::Manual,
            confidence: None,
            evidence: json!({}),
            data_class: Some("crm.pii".to_owned()),
        }
    }

    async fn pair(&self, round: usize) -> Pair {
        let mut people = [self.fx.person(0, "Ada"), self.fx.person(0, "Bea")];
        for (n, person) in people.iter_mut().enumerate() {
            self.run(async |tx| {
                let entity = RegisterEntity {
                    id: person.id,
                    kind: EntityKind::Person,
                    title: "Ada Example".to_owned(),
                    chip_state: None,
                    project_id: Some(self.fx.project),
                    visibility: Visibility::Org,
                    acl_principals: vec![],
                    data_class: None,
                };
                let key = self.crm.register_entity(tx, &entity).await?.key;
                person.number = i64::try_from(key.number()).unwrap();
                self.crm.upsert_person(tx, person).await?;
                let mail = format!("p{round}-{n}@alpha.example");
                for writer in [&self.crm, &self.other] {
                    writer
                        .assert_identifier(tx, &self.address(person.id, &mail))
                        .await?;
                }
                Ok(())
            })
            .await
            .unwrap();
        }
        let company = self
            .fx
            .organization(900 + i64::try_from(round).unwrap(), "Alpha");
        self.run(async |tx| {
            self.crm.upsert_organization(tx, &company).await?;
            let works = AssertRelation {
                project_id: self.fx.project,
                kind: RelationKind::WorksAt,
                from_id: people[0].id,
                to_id: company.id,
                method: AssertionMethod::Manual,
                confidence: None,
                evidence: json!({}),
                data_class: None,
                valid_from: None,
            };
            self.other.assert_relation(tx, &works).await
        })
        .await
        .unwrap();
        Pair { people }
    }

    async fn merge(&self, loser: Uuid, survivor: Uuid) -> Result<(), DirectoryError> {
        let merge = MergeEntities {
            kind: EntityKind::Person,
            loser,
            survivor,
            merge_record: Uuid::now_v7(),
            choices: json!({}),
        };
        self.run(async |tx| self.crm.merge(tx, &merge).await)
            .await
            .map(|_| ())
    }

    /// Nothing half-saved, whoever came first.
    async fn whole(&self) {
        for (what, sql) in [
            (
                "a merged or erased person has a current address or relation",
                "SELECT count(*) FROM directory.person p WHERE p.status IN ('merged', 'erased') AND ( \
                   EXISTS (SELECT 1 FROM directory.identifier i WHERE i.entity_id = p.id AND i.valid_to IS NULL) \
                   OR p.status = 'merged' AND EXISTS (SELECT 1 FROM directory.relation r \
                      WHERE r.from_id = p.id AND r.valid_to IS NULL))",
            ),
            (
                "a person is merged into one that is merged",
                "SELECT count(*) FROM directory.person p JOIN directory.person w ON w.id = p.merged_into \
                 WHERE w.status = 'merged'",
            ),
            (
                "the graph and the Directory disagree about a merge",
                "SELECT count(*) FROM directory.person p JOIN graph.entity e ON e.id = p.id \
                 WHERE (p.status = 'merged') <> (e.state = 'merged') AND p.status <> 'erased'",
            ),
            (
                "an address that nobody states is current",
                "SELECT count(*) FROM directory.identifier i WHERE i.valid_to IS NULL AND NOT EXISTS ( \
                   SELECT 1 FROM directory.identifier_assertion a WHERE a.identifier_id = i.id AND a.valid_to IS NULL)",
            ),
            (
                "a merge without its record, or without its event",
                "SELECT abs((SELECT count(*) FROM directory.merge_record WHERE undone_at IS NULL) \
                    - (SELECT count(*) FROM events.outbox WHERE type = 'directory.person.merged')) \
                  + abs((SELECT count(*) FROM graph.entity WHERE state = 'merged') \
                    - (SELECT count(*) FROM directory.merge_record WHERE undone_at IS NULL))",
            ),
        ] {
            assert_eq!(self.fx.count(sql).await, 0, "{what}");
        }
    }
}

/// Both writers finished, and neither because the database had to stop one of them.
fn no_deadlock(done: &[&Result<(), DirectoryError>]) {
    for result in done {
        assert!(
            !matches!(
                result,
                Err(DirectoryError::Transient(_) | DirectoryError::Internal(_))
            ),
            "{result:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_merges_in_both_directions() {
    let w = Arc::new(World::new().await);
    for round in 0..ROUNDS {
        let [a, b] = w.pair(round).await.people.map(|p| p.id);
        let (x, y) = tokio::join!(
            tokio::spawn({
                let w = w.clone();
                async move { w.merge(a, b).await }
            }),
            tokio::spawn({
                let w = w.clone();
                async move { w.merge(b, a).await }
            }),
        );
        let (x, y) = (x.unwrap(), y.unwrap());
        no_deadlock(&[&x, &y]);
        assert!(x.is_ok() != y.is_ok(), "one of them wins: {x:?} {y:?}");
    }
    w.whole().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_merge_and_the_erasure_of_either_person() {
    let w = Arc::new(World::new().await);
    for round in 0..ROUNDS {
        let [a, b] = w.pair(round).await.people.map(|p| p.id);
        let gone = if round % 2 == 0 { a } else { b };
        let (x, y) = tokio::join!(
            tokio::spawn({
                let w = w.clone();
                async move { w.merge(a, b).await }
            }),
            tokio::spawn({
                let w = w.clone();
                async move { w.run(async |tx| w.crm.mark_erased(tx, gone).await).await }
            }),
        );
        let (x, y) = (x.unwrap(), y.unwrap());
        no_deadlock(&[&x, &y]);
        y.unwrap();
        let status: String =
            sqlx::query_scalar("SELECT status FROM directory.person WHERE id = $1")
                .bind(gone)
                .fetch_one(w.fx.test.admin())
                .await
                .unwrap();
        assert_eq!(status, "erased", "merged: {x:?}");
    }
    let kept = "SELECT count(*) FROM directory.merge_record m JOIN directory.person p \
                ON p.id IN (m.from_id, m.into_id) WHERE p.status = 'erased' AND m.snapshot::text LIKE '%alpha%'";
    assert_eq!(
        w.fx.count(kept).await,
        0,
        "a merge keeps values of an erased person"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_merge_and_a_change_of_either_person() {
    let w = Arc::new(World::new().await);
    for round in 0..ROUNDS {
        let pair = w.pair(round).await.people;
        let [a, b] = [pair[0].id, pair[1].id];
        let mut changed = pair[round % 2].clone();
        changed.display_name = Some("Cleo".to_owned());
        changed.standard.version = 5;
        let (x, y) = tokio::join!(
            tokio::spawn({
                let w = w.clone();
                async move { w.merge(a, b).await }
            }),
            tokio::spawn({
                let w = w.clone();
                async move {
                    w.run(async |tx| w.crm.upsert_person(tx, &changed).await)
                        .await
                }
            }),
        );
        let (x, y) = (x.unwrap(), y.unwrap());
        no_deadlock(&[&x, &y]);
        x.unwrap();
        y.unwrap();
    }
}

/// Another plugin states the address again, and one it is the first to state.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_merge_and_a_statement_about_either_person() {
    let w = Arc::new(World::new().await);
    for round in 0..ROUNDS {
        let [a, b] = w.pair(round).await.people.map(|p| p.id);
        let (about, n) = if round % 2 == 0 { (a, 0) } else { (b, 1) };
        let (x, y) = tokio::join!(
            tokio::spawn({
                let w = w.clone();
                async move { w.merge(a, b).await }
            }),
            tokio::spawn({
                let w = w.clone();
                async move {
                    w.run(async |tx| {
                        let third = Fx::writer("third");
                        let known = w.address(about, &format!("p{round}-{n}@alpha.example"));
                        third.assert_identifier(tx, &known).await?;
                        let fresh = w.address(about, &format!("n{round}@alpha.example"));
                        third.assert_identifier(tx, &fresh).await
                    })
                    .await
                    .map(|_| ())
                }
            }),
        );
        let (x, y) = (x.unwrap(), y.unwrap());
        no_deadlock(&[&x, &y]);
        x.unwrap();
    }
}
