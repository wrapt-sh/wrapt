//! Generated writes by two plugins and by an administrator, through the functions of
//! `directory_api_v1`: merges of merged records and their undo, erased people, records of creation
//! sources, values that two plugins state differently, a plugin that is switched off. After every
//! write the rows are consistent, the events fit their registered schemas, and a caller that
//! rolled back left nothing.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use jsonschema::Validator;
use serde_json::json;
use support::Fx;
use support::generated::{Rng, assert_same, dump};
use support::sources::{self, Installed, Ledger};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::{CorrelationId, UserId};
use wrapt_core::principal::{DataClass, Principal, PrincipalKind, Role};
use wrapt_core::time::{Clock, Timestamp};
use wrapt_directory::{DirectoryMerger, DirectoryWriter, OpenersCheck, ResolverConfig};
use wrapt_directory_api::{
    AccountUpsert, AssertIdentifier, AssertRelation, AssertionMethod, ClaimRecord, CreationPolicy,
    DirectoryError, DirectoryMerges, DirectoryWrites, DomainRule, DomainRuleKind,
    EnsureOrganization, EnsurePerson, EntityKind, IdentifierKind, MatchOverride, MergeChoices,
    MergeEntities, MergeMirror, MergeSide, OrganizationLink, OrganizationStatus,
    OrganizationUpsert, PersonStatus, PersonUpsert, PlaceIdentifier, RegisterEntity, RelationKind,
    RetractIdentifier, RetractRelation, RuleSet, SourceArrival, SourceKind, StandardColumns,
    Visibility,
};
use wrapt_events::Events;
use wrapt_graph::{Graph, GraphRegistry, OutboxSink};
use wrapt_plugin_sdk::directory::{CreationSource, ProvidesDirectory};
use wrapt_testkit::manual_clock;

const PEOPLE: u64 = 7;
const ORGANIZATIONS: u64 = 5;
const USER: &str = "fxdep.user";
const TENANT: &str = "fxdep.tenant";

/// The id number `n` of a kind.
fn id(kind: u64, n: u64) -> Uuid {
    Uuid::from_u128((0x0192_0000_0000_7000_8000_0000_0000_0000_u128) | u128::from(kind * 1000 + n))
}

fn person_id(n: u64) -> Uuid {
    id(1, n)
}

fn organization_id(n: u64) -> Uuid {
    id(2, n)
}

fn at(day: u64) -> Timestamp {
    format!("2025-03-{:02}T10:20:30.0405{day:02}Z", day % 27 + 1)
        .parse()
        .unwrap()
}

/// A database with a writer for each of two plugins.
struct World {
    fx: Fx,
    second_project: Uuid,
    crm: DirectoryWriter,
    other: DirectoryWriter,
    merger: DirectoryMerger,
    admin: Ctx,
    /// The registered schema of each event type.
    schemas: BTreeMap<String, Validator>,
    /// Whether the plugin `fxdep` is on.
    installed: Installed,
}

/// What the plugin `fxdep` adds to the Directory.
fn declared() -> ProvidesDirectory {
    serde_json::from_value(json!({
        "identifier_kinds": [
            {"kind": USER, "entity": "person", "label": "Sample user", "format": "<space>:<user>",
             "data_class": "analytics.pii"},
            {"kind": TENANT, "entity": "account", "label": "Sample account",
             "format": "<space>:<account>"},
        ],
        "attributes": [
            {"key": "fxdep.score", "entity": "person", "label": "Score", "type": "number",
             "options": {"integer": true, "min": 0, "max": 100}},
            {"key": "fxdep.stage", "entity": "person", "label": "Stage", "type": "select",
             "options": {"choices": ["new", "won"]}, "data_class": "revenue"},
            {"key": "fxdep.size", "entity": "organization", "label": "Size", "type": "number"},
            {"key": "fxdep.tier", "entity": "account", "label": "Tier", "type": "text"},
        ],
        "sources": sources::declared().sources,
    }))
    .unwrap()
}

impl World {
    async fn new() -> Self {
        let mut fx = Fx::with_ids(id(9, 1), id(9, 2), id(9, 3)).await;
        let context = |principal: Principal| {
            let clock: Arc<dyn Clock> = manual_clock();
            Ctx::builder(fx.cx.actor().clone(), principal, clock)
                .correlation_id(CorrelationId::from_uuid(id(9, 5)))
                .build()
                .unwrap()
        };
        let user = UserId::from_uuid(fx.user);
        let admin = context(Principal::new(user, Role::Admin, PrincipalKind::Session));
        fx.cx = context(fx.cx.principal().clone());
        let second_project = id(9, 4);
        sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, 'fx2', 'Fx 2')")
            .bind(second_project)
            .execute(fx.test.admin())
            .await
            .unwrap();
        let events = Events::builder()
            .module(wrapt_directory::module_events())
            .module(wrapt_graph::events::module_events())
            .build()
            .unwrap();
        let graph = Graph::with_sink(
            GraphRegistry::builder()
                .module(wrapt_directory::module_graph())
                .build()
                .unwrap(),
            Arc::new(OutboxSink::new(events.clone())),
        );
        graph.sync_registry(fx.test.db(), &fx.cx).await.unwrap();
        // An address of the tests that belongs to an erased person.
        let erased = Ledger(Arc::new(Mutex::new(vec!["p7@alpha.example".to_owned()])));
        let config = ResolverConfig {
            access_module: "crm".to_owned(),
            instance_project: Uuid::nil(),
            workspace_domains: vec!["d6.example".to_owned()],
            erased: vec![Arc::new(erased)],
            creation_erased: Vec::new(),
        };
        let installed = Installed(Arc::new(AtomicBool::new(true)));
        let wired = |plugin: &str| {
            Fx::writer(plugin)
                .with_graph(graph.clone())
                .with_events(events.clone())
                .with_resolver(config.clone())
                .with_plugins(Arc::new(installed.clone()))
        };
        let world = Self {
            crm: wired("crm"),
            other: wired("fxdep").with_declared(declared()),
            merger: DirectoryMerger::new(fx.test.db().clone(), None),
            schemas: schemas(&events),
            admin,
            installed,
            second_project,
            fx,
        };
        world.other_records().await;
        for source in sources::declared().sources {
            world.switch(&source, true).await;
        }
        world
    }

    async fn switch(&self, source: &CreationSource, on: bool) {
        self.sql(&format!(
            "INSERT INTO directory.creation_source (id, enabled, statement_version, changed_by, changed_at) \
             VALUES ('{}', {on}, '{}', '{}', '{}') ON CONFLICT (id) DO UPDATE SET enabled = {on}",
            source.id,
            source.statement_version(),
            self.fx.user,
            at(3),
        ))
        .await;
    }

    async fn sql(&self, sql: &str) {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(self.fx.test.admin())
            .await
            .unwrap();
    }

    /// Records of other modules, which link to people and companies.
    async fn other_records(&self) {
        self.sql("INSERT INTO graph.prefix (prefix, module, entity_type, autodetect) VALUES ('T', 'tasks', 'task', false) ON CONFLICT DO NOTHING")
            .await;
        for n in 1..=3 {
            self.sql(&format!(
                "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility, \
                 project_id) VALUES ('{}', 'T', {n}, 'tasks', 'task', 'Task {n}', 'org', '{}')",
                id(3, n),
                self.fx.project,
            ))
            .await;
        }
    }

    fn standard(&self, rng: &mut Rng) -> StandardColumns {
        let restricted = rng.one_in(8);
        StandardColumns {
            version: i64::try_from(rng.below(4)).unwrap() + 1,
            visibility: if restricted {
                Visibility::Restricted
            } else {
                Visibility::Org
            },
            acl_principals: if restricted {
                vec![self.fx.user, self.fx.other_admin]
            } else {
                vec![]
            },
            data_class: rng.one_in(5).then(|| "crm.pii".to_owned()),
            created_at: at(1),
            updated_at: at(rng.below(20)),
            created_by: self.fx.user,
            updated_by: if rng.one_in(3) {
                self.fx.other_admin
            } else {
                self.fx.user
            },
            created_via: json!({"kind": "user"}),
            updated_via: json!({"kind": "user", "n": rng.below(3)}),
            archived_at: rng.one_in(9).then(|| at(2)),
            deleted_at: None,
        }
    }

    fn project(&self, rng: &mut Rng) -> Uuid {
        if rng.one_in(14) {
            self.second_project
        } else {
            self.fx.project
        }
    }

    async fn number(&self, table: &str, id: Uuid) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COALESCE((SELECT number FROM directory.{table} WHERE id = $1), \
             (SELECT number FROM graph.entity WHERE id = $1), 900 + ('x' || right($1::text, 2))::bit(8)::int)"
        )))
        .bind(id)
        .fetch_one(self.fx.test.admin())
        .await
        .unwrap()
    }

    async fn person(&self, rng: &mut Rng, id: Uuid) -> PersonUpsert {
        PersonUpsert {
            id,
            number: self.number("person", id).await,
            project_id: self.project(rng),
            standard: self.standard(rng),
            display_name: (!rng.one_in(9)).then(|| format!("Fixture {}", rng.below(5))),
            status: PersonStatus::Active,
            merged_into: None,
        }
    }

    async fn organization(&self, rng: &mut Rng, id: Uuid) -> OrganizationUpsert {
        OrganizationUpsert {
            id,
            number: self.number("organization", id).await,
            project_id: self.project(rng),
            standard: self.standard(rng),
            name: format!("Fixture Works {}", rng.below(5)),
            website: rng.one_in(2).then(|| "https://alpha.example".to_owned()),
            status: if rng.one_in(8) {
                OrganizationStatus::Hidden
            } else {
                OrganizationStatus::Active
            },
            merged_into: None,
        }
    }

    fn method(rng: &mut Rng) -> AssertionMethod {
        [
            AssertionMethod::Manual,
            AssertionMethod::EmailExact,
            AssertionMethod::Meeting,
        ][rng.index(3)]
    }

    fn class(rng: &mut Rng) -> Option<String> {
        [
            None,
            Some("crm.pii"),
            Some("analytics.pii"),
            Some("revenue"),
        ][rng.index(4)]
        .map(str::to_owned)
    }

    fn identifier(&self, rng: &mut Rng, kind: IdentifierKind, entity: Uuid) -> AssertIdentifier {
        let value = Self::value(rng, kind);
        AssertIdentifier {
            project_id: self.project(rng),
            entity_id: entity,
            kind,
            match_key: (!rng.one_in(4)).then(|| value.replace('+', "")),
            value,
            is_primary: rng.one_in(2),
            method: Self::method(rng),
            confidence: rng.one_in(3).then_some(0.7),
            evidence: Self::evidence(rng),
            data_class: Self::class(rng),
        }
    }

    /// Now and then that of a creation source.
    fn evidence(rng: &mut Rng) -> serde_json::Value {
        if rng.one_in(3) {
            json!({"creation_source": "fxdep.visitors"})
        } else {
            json!({"n": rng.below(3)})
        }
    }

    fn value(rng: &mut Rng, kind: IdentifierKind) -> String {
        match (kind, rng.below(40)) {
            (_, 0) => String::new(),
            (_, 1) => "x".repeat(501),
            (IdentifierKind::Email, n) => format!("p{}@alpha.example", n % 9),
            (IdentifierKind::Domain, n) => format!("d{}.example", n % 7),
        }
    }

    fn relation(&self, rng: &mut Rng, from: Uuid, kind: RelationKind, to: Uuid) -> AssertRelation {
        AssertRelation {
            project_id: self.project(rng),
            kind,
            from_id: from,
            to_id: to,
            method: Self::method(rng),
            confidence: None,
            evidence: Self::evidence(rng),
            data_class: Self::class(rng),
            valid_from: rng.one_in(3).then(|| at(4)),
        }
    }

    fn register(&self, rng: &mut Rng, id: Uuid, kind: EntityKind) -> RegisterEntity {
        RegisterEntity {
            id,
            kind,
            title: if rng.one_in(30) {
                " \u{a0}\n".to_owned()
            } else {
                format!(" Title {} ", rng.below(5))
            },
            chip_state: rng.one_in(2).then(|| "active".to_owned()),
            project_id: Some(self.fx.project),
            visibility: Visibility::Org,
            acl_principals: vec![],
            data_class: rng.one_in(6).then_some(DataClass::CrmPii),
        }
    }

    /// The first records, each registered with the graph.
    async fn begin(&self, rng: &mut Rng) {
        let mut tx = self.fx.begin().await;
        for n in 0..PEOPLE + ORGANIZATIONS {
            let writer = if rng.one_in(3) {
                &self.other
            } else {
                &self.crm
            };
            let (kind, id) = if n < PEOPLE {
                (EntityKind::Person, person_id(n))
            } else {
                (EntityKind::Organization, organization_id(n - PEOPLE))
            };
            let mut register = self.register(rng, id, kind);
            register.title = format!("Title {n}");
            let number = writer
                .register_entity(&mut tx, &register)
                .await
                .unwrap()
                .key
                .number()
                .try_into()
                .unwrap();
            if kind == EntityKind::Person {
                let mut row = self.person(rng, id).await;
                row.number = number;
                writer.upsert_person(&mut tx, &row).await.unwrap();
            } else {
                let mut row = self.organization(rng, id).await;
                row.number = number;
                writer.upsert_organization(&mut tx, &row).await.unwrap();
            }
        }
        tx.commit().await.unwrap();
    }

    /// Something the tables hold that no write of this contract makes: a record a source made, a
    /// link, a mention, an old CRM row, the fence of a purge, a check that found differences.
    async fn surroundings(&self, rng: &mut Rng, step: u64) -> String {
        let person = person_id(rng.below(PEOPLE));
        let organization = organization_id(rng.below(ORGANIZATIONS));
        let either = if rng.one_in(2) { person } else { organization };
        let task = id(3, rng.below(3) + 1);
        let project = self.fx.project;
        let user = self.fx.user;
        let kind = rng.below(12);
        let person = match self.stated("email", rng).await {
            Some((id, _)) if kind < 2 => id,
            _ => person,
        };
        let organization = match self.stated("domain", rng).await {
            Some((id, _)) if kind == 2 => id,
            _ => organization,
        };
        let statement = match kind {
            0 | 1 => format!(
                "UPDATE directory.person SET creation_source = 'fxdep.visitors', data_class = 'analytics.pii', \
                 sources = '{{fxdep}}' WHERE id = '{person}'; \
                 UPDATE graph.entity SET data_class = 'analytics.pii', data_classes = '{{analytics.pii}}' \
                 WHERE id = '{person}' AND state = 'active'"
            ),
            2 => format!(
                "UPDATE directory.organization SET creation_source = 'fxdep.payers', data_class = 'revenue', \
                 sources = '{{fxdep}}' WHERE id = '{organization}'; \
                 UPDATE graph.entity SET data_class = 'revenue', data_classes = '{{revenue}}' \
                 WHERE id = '{organization}' AND state = 'active'"
            ),
            3 | 4 => {
                let (kind, source) = [
                    ("relates_to", "user"),
                    ("mentions", "mention:body"),
                    ("mentions", "fk:task.contact"),
                ][rng.index(3)];
                let (from, to) = if kind == "relates_to" {
                    (task.min(either), task.max(either))
                } else if rng.one_in(3) {
                    (either, task)
                } else {
                    (task, either)
                };
                format!(
                    "INSERT INTO graph.link (id, from_id, to_id, kind, source, anchor, created_by, created_via, \
                     created_at) SELECT '{}', '{from}', '{to}', '{kind}', '{source}', NULL, '{user}', \
                     '{{\"kind\": \"user\"}}', '{}' WHERE (SELECT bool_and(state = 'active') FROM graph.entity \
                     WHERE id IN ('{from}', '{to}')) ON CONFLICT DO NOTHING",
                    id(4, step),
                    at(step),
                )
            }
            5 => format!(
                "INSERT INTO graph.user_mention (entity_id, user_id, field, created_at) \
                 SELECT '{either}', '{user}', 'field{}', '{}' FROM graph.entity \
                 WHERE id = '{either}' AND state = 'active' ON CONFLICT DO NOTHING",
                rng.below(2),
                at(step),
            ),
            6 => format!(
                "INSERT INTO crm.person (id, number, project_id, created_by, updated_by, created_via, updated_via, \
                 full_name, origin) VALUES ('{person}', {}, '{project}', '{user}', '{user}', '{{}}', '{{}}', \
                 'Fixture', '{}') ON CONFLICT DO NOTHING",
                self.number("person", person).await,
                if rng.one_in(4) { "manual" } else { "directory" },
            ),
            7 => "UPDATE directory.purge_fence SET purging_since = now()".to_owned(),
            8 => "UPDATE directory.sync_state SET last_drift_full_at = now(), last_drift_count = 1"
                .to_owned(),
            9 => {
                self.installed.0.store(!rng.one_in(4), Ordering::SeqCst);
                return "surroundings".to_owned();
            }
            _ => {
                let source = sources::declared().sources.remove(rng.index(2));
                self.switch(&source, !rng.one_in(4)).await;
                return "surroundings".to_owned();
            }
        };
        self.sql(&statement).await;
        "surroundings".to_owned()
    }

    /// One write of the contract, chosen by the generator. Returns what the caller got.
    #[allow(clippy::too_many_lines)]
    async fn write(
        &self,
        tx: &mut wrapt_db::Tx,
        rng: &mut Rng,
        step: u64,
    ) -> Result<String, DirectoryError> {
        let writer = if rng.one_in(3) {
            &self.other
        } else {
            &self.crm
        };
        let person = person_id(rng.below(PEOPLE));
        let organization = organization_id(rng.below(ORGANIZATIONS));
        let is_person = rng.one_in(2);
        let either = if is_person { person } else { organization };
        let kind = if is_person {
            EntityKind::Person
        } else {
            EntityKind::Organization
        };
        let identifier_kind = if is_person {
            IdentifierKind::Email
        } else {
            IdentifierKind::Domain
        };
        macro_rules! said {
            ($name:literal, $call:expr) => {
                $call.await.map(|v| format!("{}: {v:?}", $name))
            };
        }
        if rng.one_in(6) {
            return self.write_own(tx, rng).await;
        }
        if rng.one_in(6) {
            return self.ensure(tx, rng).await;
        }
        match rng.below(46) {
            0 => {
                let register = self.register(rng, id(5, step), kind);
                said!("register", writer.register_entity(tx, &register))
            }
            1..=3 => {
                let row = self.person(rng, person).await;
                said!("upsert_person", writer.upsert_person(tx, &row))
            }
            4..=6 => {
                let row = self.organization(rng, organization).await;
                said!("upsert_organization", writer.upsert_organization(tx, &row))
            }
            7 | 8 => {
                let row = AccountUpsert {
                    project_id: rng.one_in(2).then_some(self.fx.project),
                    namespace: ["shop", "Billing", ""][rng.index(3)].to_owned(),
                    account_id: ["1", "two", "with space", ""][rng.index(4)].to_owned(),
                    name: rng.one_in(2).then(|| "Account".to_owned()),
                };
                writer
                    .upsert_account(tx, &row)
                    .await
                    .map(|_| "upsert_account".to_owned())
            }
            9..=14 => {
                let statement = self.identifier(rng, identifier_kind, either);
                said!(
                    "assert_identifier",
                    writer.assert_identifier(tx, &statement)
                )
            }
            15 | 16 => {
                let statement = RetractIdentifier {
                    project_id: self.project(rng),
                    kind: identifier_kind,
                    value: Self::value(rng, identifier_kind),
                };
                said!(
                    "retract_identifier",
                    writer.retract_identifier(tx, &statement)
                )
            }
            17..=19 => {
                let statement = self.relation(rng, person, RelationKind::WorksAt, organization);
                said!("assert_relation", writer.assert_relation(tx, &statement))
            }
            20 => {
                let statement = RetractRelation {
                    project_id: self.fx.project,
                    kind: RelationKind::WorksAt,
                    from_id: person,
                    to_id: organization,
                    valid_to: rng.one_in(2).then(|| at(9)),
                };
                said!("retract_relation", writer.retract_relation(tx, &statement))
            }
            21 => {
                let statement = self.relation(rng, person, RelationKind::WorksAt, organization);
                let ended = at(rng.below(9));
                said!(
                    "record_closed_relation",
                    writer.record_closed_relation(tx, &statement, ended)
                )
            }
            22..=24 => {
                let mut list = Vec::new();
                for _ in 0..rng.below(4) {
                    let one = self.identifier(rng, identifier_kind, either);
                    // Only a list that starts with a value nobody can state: the functions look
                    // at the whole list before they write.
                    let fits = (1..=500).contains(&one.value.len()) || list.is_empty();
                    if fits && !list.iter().any(|a: &AssertIdentifier| a.value == one.value) {
                        list.push(one);
                    }
                }
                if rng.one_in(12)
                    && let Some(one) = list.last_mut()
                {
                    one.entity_id = person_id(99);
                }
                said!(
                    "sync_identifiers",
                    writer.sync_identifiers(tx, either, identifier_kind, &list)
                )
            }
            25 | 26 => {
                let mut list = Vec::new();
                for n in 0..rng.below(3) {
                    list.push(self.relation(
                        rng,
                        person,
                        RelationKind::WorksAt,
                        organization_id(n),
                    ));
                }
                said!(
                    "sync_relations",
                    writer.sync_relations(tx, person, RelationKind::WorksAt, &list)
                )
            }
            27..=31 => {
                let (loser, survivor) = if is_person {
                    (person, person_id(rng.below(PEOPLE)))
                } else {
                    (organization, organization_id(rng.below(ORGANIZATIONS)))
                };
                let merge = MergeEntities {
                    kind,
                    loser,
                    survivor,
                    merge_record: id(6, step),
                    choices: match (rng.below(3), is_person) {
                        (0, true) => {
                            json!({"directory": {"display_name": "from", "primary_email": "from"}})
                        }
                        (0, false) => json!({"directory": {"name": "from"}, "crm": {"a": 1}}),
                        _ => json!({}),
                    },
                };
                said!("merge", writer.merge(tx, &merge))
            }
            32 => {
                let merge = MergeMirror {
                    id: id(6, rng.below(step + 1)),
                    project_id: self.fx.project,
                    entity: kind,
                    from_id: either,
                    into_id: person_id(rng.below(PEOPLE)),
                    snapshot: json!({"from": {"entity": {"sources": ["crm", "fxdep"]}}}),
                    moved: json!({}),
                    choices: json!({}),
                    actor: self.fx.user,
                    at: at(3),
                    undo_until: rng.one_in(2).then(|| at(26)),
                    undone_at: None,
                };
                said!("mirror_merge", writer.mirror_merge(tx, &merge))
            }
            33 => said!("mark_erased", writer.mark_erased(tx, either)),
            34 => said!("purge_entity", writer.purge_entity(tx, either)),
            35 if rng.one_in(3) => said!("purge_source", writer.purge_source(tx)),
            35..=37 => {
                if is_person {
                    let mut row = self.person(rng, person).await;
                    row.status = PersonStatus::Trashed;
                    row.standard.deleted_at = Some(at(8));
                    said!("trash_person", writer.trash_person(tx, &row))
                } else {
                    let mut row = self.organization(rng, organization).await;
                    row.status = OrganizationStatus::Trashed;
                    row.standard.deleted_at = Some(at(8));
                    said!("trash_organization", writer.trash_organization(tx, &row))
                }
            }
            38 => {
                let ids = [person, organization, person_id(77)];
                let mut present = writer.present_entities(tx, &ids).await?;
                present.sort();
                let made = writer.source_made(tx, &ids).await?;
                let made: std::collections::BTreeMap<_, _> = made.into_iter().collect();
                Ok(format!("present: {present:?} made: {made:?}"))
            }
            39 => {
                let kind = [SourceKind::Person, SourceKind::Organization][rng.index(2)];
                let after = rng.one_in(2).then(|| person_id(3));
                let limit = i64::try_from(rng.below(4)).unwrap() + 1;
                said!(
                    "source_entities_after",
                    writer.source_entities_after(tx, kind, after, limit)
                )
            }
            40 => said!("take_over", writer.take_over(tx, either)),
            41 => {
                let value = match self.claimable(kind).await {
                    Some(value) if !rng.one_in(4) => value,
                    _ => Self::value(rng, identifier_kind),
                };
                let claim = ClaimRecord {
                    project: self.fx.project,
                    kind,
                    title: format!("Claimed {}", rng.below(3)),
                    values: vec![value.clone()],
                    match_keys: vec![value.replace('+', ""), "p1@alpha.example".to_owned()],
                };
                said!("claim_source_made", writer.claim_source_made(tx, &claim))
            }
            42 => {
                let mut said = format!(
                    "backfill: {} rules: {}",
                    writer.backfill_needed(tx).await?,
                    writer.rules_copy_needed(tx).await?
                );
                if rng.one_in(2) {
                    writer.mark_backfill_complete(tx).await?;
                    said.push_str(" complete");
                }
                Ok(said)
            }
            43 => {
                let pattern = format!("r{}.example", rng.below(3));
                if rng.one_in(3) {
                    said!(
                        "delete_domain_rule",
                        writer.delete_domain_rule(tx, &pattern)
                    )
                } else {
                    let rule = self.rule(rng, pattern);
                    said!("upsert_domain_rule", writer.upsert_domain_rule(tx, &rule))
                }
            }
            44 => {
                let row = self.over(rng);
                if rng.one_in(3) {
                    said!(
                        "delete_match_override",
                        writer.delete_match_override(tx, row.id)
                    )
                } else {
                    said!(
                        "upsert_match_override",
                        writer.upsert_match_override(tx, &row)
                    )
                }
            }
            _ => {
                let rules = RuleSet {
                    domain_rules: (0..rng.below(3))
                        .map(|n| self.rule(rng, format!("r{n}.example")))
                        .collect(),
                    overrides: (0..rng.below(2)).map(|_| self.over(rng)).collect(),
                };
                said!("copy_rules", writer.copy_rules(tx, &rules))
            }
        }
    }

    /// An identifier of `kind`: the record that has it, and its value.
    async fn stated(&self, kind: &str, rng: &mut Rng) -> Option<(Uuid, String)> {
        let found: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT entity_id, value_norm FROM directory.identifier \
             WHERE kind = $1 AND valid_to IS NULL ORDER BY value_norm, project_id",
        )
        .bind(kind)
        .fetch_all(self.fx.test.admin())
        .await
        .unwrap();
        let place = rng.index(found.len().max(1));
        found.get(place).cloned()
    }

    /// An address or a domain of a record a source made, which the CRM may claim.
    async fn claimable(&self, kind: EntityKind) -> Option<String> {
        let table = kind.as_str();
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT i.value_norm FROM directory.identifier i JOIN directory.{table} t ON t.id = i.entity_id \
             WHERE i.valid_to IS NULL AND i.project_id = $1 AND i.kind IN ('email', 'domain') AND t.status = 'active' \
               AND t.creation_source IS NOT NULL AND NOT 'crm' = ANY(t.sources) ORDER BY 1 LIMIT 1"
        )))
        .bind(self.fx.project)
        .fetch_optional(self.fx.test.admin())
        .await
        .unwrap()
    }

    /// The `n`th account, the same one on both sides; the id is made by the database.
    async fn account(&self, rng: &mut Rng) -> Uuid {
        let ids: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM directory.account ORDER BY external_key")
                .fetch_all(self.fx.test.admin())
                .await
                .unwrap();
        if ids.is_empty() {
            id(8, 1)
        } else {
            ids[rng.index(ids.len())]
        }
    }

    /// A write of what the plugin `fxdep` adds: identifiers of its own kinds and fields, and the
    /// end of what its creation sources said.
    async fn write_own(
        &self,
        tx: &mut wrapt_db::Tx,
        rng: &mut Rng,
    ) -> Result<String, DirectoryError> {
        let writer = &self.other;
        match rng.below(9) {
            0..=2 => {
                let mut items = Vec::new();
                for _ in 0..=rng.below(3) {
                    let on_person = !rng.one_in(3);
                    let record = async |rng: &mut Rng| {
                        if on_person {
                            person_id(rng.below(PEOPLE))
                        } else {
                            self.account(rng).await
                        }
                    };
                    let from = record(rng).await;
                    let to = record(rng).await;
                    items.push(PlaceIdentifier {
                        kind: match (on_person, rng.below(25)) {
                            (_, 0) => "crm.user",
                            (true, _) => USER,
                            (false, _) => TENANT,
                        }
                        .to_owned(),
                        value: if rng.one_in(25) {
                            "no form".to_owned()
                        } else {
                            format!("app:{}", rng.below(6))
                        },
                        from: rng.one_in(4).then_some(from),
                        to: (!rng.one_in(6)).then_some(to),
                        method: Self::method(rng),
                        confidence: rng.one_in(3).then_some(0.4),
                    });
                }
                let moved = writer.place_identifiers(tx, &items).await?;
                Ok(format!("place_identifiers: {moved}"))
            }
            3 => {
                let kind = if rng.one_in(2) { USER } else { TENANT };
                let values: Vec<String> = (0..rng.below(4)).map(|n| format!("app:{n}")).collect();
                writer.forget_identifiers(tx, kind, &values).await?;
                Ok("forget_identifiers".to_owned())
            }
            4 => {
                let after = rng.one_in(2).then(|| person_id(rng.below(PEOPLE)));
                let people = writer.identified_after(tx, USER, after, 3).await?;
                let values = writer
                    .identifier_values_after(tx, USER, Some("app:1"), 2)
                    .await?;
                let accounts = writer.identified_after(tx, TENANT, None, 9).await?;
                let mut accounts: Vec<String> = accounts
                    .into_iter()
                    .map(|a| format!("{:?} {:?} {:?}", a.external_key, a.project, a.values))
                    .collect();
                accounts.sort();
                Ok(format!("identified: {people:?} {values:?} {accounts:?}"))
            }
            5..=7 => {
                let (record, key) = match rng.below(4) {
                    0 | 1 => (
                        person_id(rng.below(PEOPLE)),
                        ["fxdep.score", "fxdep.stage"][rng.index(2)],
                    ),
                    2 => (organization_id(rng.below(ORGANIZATIONS)), "fxdep.size"),
                    _ => (self.account(rng).await, "fxdep.tier"),
                };
                let value = match (key, rng.below(5)) {
                    (_, 0) => json!(null),
                    ("fxdep.stage", n) => {
                        json!(["new", "won", "new", "lost"][usize::try_from(n - 1).unwrap()])
                    }
                    ("fxdep.tier", n) => json!(format!("tier {n}")),
                    (_, n) => json!(n),
                };
                let mut values = std::collections::BTreeMap::from([(key.to_owned(), value)]);
                if rng.one_in(10) {
                    values.insert("fxdep.other".to_owned(), json!(1));
                }
                let changed = writer.write_attributes(tx, record, &values).await?;
                Ok(format!("write_attributes: {changed}"))
            }
            _ => {
                let mut found = writer.source_statements_after(tx, None, 50).await?;
                found.sort_by(|a, b| (a.person, &a.address).cmp(&(b.person, &b.address)));
                let said: Vec<String> = found
                    .iter()
                    .map(|f| format!("{} {}", f.person, f.address))
                    .collect();
                // Equal pairs have no order between them: all of a pair, or none.
                let keep = rng.below(3);
                found.retain(|f| f.address.bytes().map(u64::from).sum::<u64>() % 3 != keep);
                let ids: Vec<Uuid> = found.iter().map(|f| f.id).collect();
                let ended = writer.end_source_statements(tx, &ids).await?;
                Ok(format!("source_statements: {said:?}, ended {ended}"))
            }
        }
    }

    /// A person or an organization that a source or a rule met.
    async fn ensure(&self, tx: &mut wrapt_db::Tx, rng: &mut Rng) -> Result<String, DirectoryError> {
        let arrival = match rng.below(4) {
            0 => SourceArrival::Backfill,
            1 => SourceArrival::At(at(0)),
            _ => SourceArrival::At(at(9)),
        };
        let evidence = json!({"seen": rng.below(3)});
        if rng.one_in(3) {
            let hint = if rng.one_in(3) {
                format!("somebody@d{}.example", rng.below(8))
            } else {
                format!("https://www.d{}.example/x", rng.below(8))
            };
            let request = EnsureOrganization {
                project: self.fx.project,
                hint,
                name: if rng.one_in(3) {
                    String::new()
                } else {
                    "Payer".to_owned()
                },
                source: sources::PAYERS.to_owned(),
                arrival,
                evidence,
            };
            let done = self.other.ensure_organization(tx, &request).await?;
            let number = done.organization.map(|o| (o.number, o.name));
            return Ok(format!(
                "ensure_organization: {} {number:?} {:?}",
                done.created, done.rule
            ));
        }
        let from_source = rng.one_in(2);
        let known = self.stated("email", rng).await;
        let request = EnsurePerson {
            project: self.fx.project,
            email: match rng.below(12) {
                0 => "no address".to_owned(),
                1..=4 if known.is_some() => known.unwrap().1,
                1..=6 => format!("Guest{}@d{}.example", rng.below(6), rng.below(8)),
                n => format!(
                    "p{}{}@Alpha.example",
                    n - 3,
                    if rng.one_in(3) { "+tag" } else { "" }
                ),
            },
            display_name: rng.one_in(2).then(|| " Ada Example ".to_owned()),
            policy: match rng.below(3) {
                _ if from_source => CreationPolicy::IfSourceEnabled {
                    source: sources::VISITORS.to_owned(),
                    arrival,
                    evidence,
                },
                0 => CreationPolicy::Never,
                1 => CreationPolicy::IfOrgKnown,
                _ => CreationPolicy::Always,
            },
            method: Self::method(rng),
            organization: match rng.below(6) {
                0 => OrganizationLink::None,
                1 => match self.stated("domain", rng).await {
                    Some((id, _)) => OrganizationLink::Forced(id),
                    None => OrganizationLink::None,
                },
                _ => OrganizationLink::ByDomain,
            },
        };
        let writer = if from_source || rng.one_in(2) {
            &self.other
        } else {
            &self.crm
        };
        let done = writer.ensure_person(tx, &request).await?;
        let person = done.person.map(|p| (p.number, p.created));
        Ok(format!("ensure_person: {person:?} {:?}", done.rule))
    }

    /// A merge an administrator makes, or the undo of one, in a transaction of its own.
    async fn administer(&self, rng: &mut Rng) -> String {
        let records: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM directory.merge_record ORDER BY at, from_id, into_id, entity",
        )
        .fetch_all(self.fx.test.admin())
        .await
        .unwrap();
        if !records.is_empty() && !rng.one_in(3) {
            let record = records[records.len() - 1 - rng.index(records.len().min(3))];
            let done = self.merger.unmerge(&self.admin, record).await;
            return match done {
                Ok(done) => {
                    let mut kept: Vec<String> = done
                        .kept
                        .iter()
                        .map(|k| format!("{} {:?} {}", k.table, k.field, k.reason))
                        .collect();
                    kept.sort();
                    format!(
                        "unmerge: {} {} {:?} kept {kept:?}",
                        done.from_ref, done.into_ref, done.restored
                    )
                }
                Err(error) => format!("unmerge: {error:?}"),
            };
        }
        let side = if rng.one_in(2) {
            MergeSide::From
        } else {
            MergeSide::Into
        };
        let choices = MergeChoices {
            display_name: rng.one_in(2).then_some(side),
            primary_email: rng.one_in(2).then_some(side),
            name: rng.one_in(2).then_some(side),
        };
        let done = if rng.one_in(2) {
            let (a, b) = (person_id(rng.below(PEOPLE)), person_id(rng.below(PEOPLE)));
            self.merger
                .merge_person_with(&self.admin, a, b, &choices)
                .await
        } else {
            let a = organization_id(rng.below(ORGANIZATIONS));
            let b = organization_id(rng.below(ORGANIZATIONS));
            self.merger
                .merge_organization_with(&self.admin, a, b, &choices)
                .await
        };
        match done {
            Ok(done) => format!("merged: {} into {}", done.loser_ref, done.survivor_ref),
            Err(error) => format!("merged: {error:?}"),
        }
    }

    fn rule(&self, rng: &mut Rng, pattern: String) -> DomainRule {
        DomainRule {
            pattern,
            project_id: rng.one_in(3).then_some(self.fx.project),
            kind: [DomainRuleKind::FreeMail, DomainRuleKind::Ignored][rng.index(2)],
            source: "manual".to_owned(),
            created_at: at(rng.below(5)),
            created_by: rng.one_in(2).then_some(self.fx.user),
        }
    }

    fn over(&self, rng: &mut Rng) -> MatchOverride {
        MatchOverride {
            id: id(7, rng.below(4)),
            project_id: self.fx.project,
            subject_kind: "email".to_owned(),
            subject_key: format!("o{}@alpha.example", rng.below(3)),
            target_ref: Some(format!("P-{}", rng.below(5) + 1)),
            created_by: self.fx.user,
            created_at: at(rng.below(5)),
        }
    }

    /// One step: a few writes in one transaction, which commits unless a write ended it or the
    /// generator lets the caller fail afterwards.
    async fn step(&self, rng: &mut Rng, step: u64) -> String {
        if rng.one_in(6) {
            return self.surroundings(rng, step).await;
        }
        if rng.one_in(6) {
            return self.administer(rng).await;
        }
        let writes = if rng.one_in(4) { 3 } else { 1 };
        let fails_after = rng.one_in(12);
        let mut said = Vec::new();
        let mut tx = self.fx.begin().await;
        for part in 0..writes {
            match self.write(&mut tx, rng, step * 4 + part).await {
                Ok(value) => said.push(value),
                Err(error) => {
                    said.push(format!("{error:?}"));
                    if error.aborts_transaction() {
                        tx.rollback().await.unwrap();
                        return said.join("; ");
                    }
                }
            }
        }
        if fails_after {
            tx.rollback().await.unwrap();
            said.push("rolled back".to_owned());
        } else {
            tx.commit().await.unwrap();
        }
        said.join("; ")
    }
}

/// The schema of the newest version of each type.
fn schemas(events: &Events) -> BTreeMap<String, Validator> {
    let catalog = events.catalog();
    let newest = catalog.iter().map(|t| {
        let schema = serde_json::to_value(&t.versions.last().unwrap().schema).unwrap();
        (
            t.event_type.to_owned(),
            jsonschema::validator_for(&schema).unwrap(),
        )
    });
    newest.collect()
}

impl World {
    /// What holds after every write, whoever wrote.
    async fn sound(&self, seen: &mut i64, context: &dyn Fn() -> String) {
        let events: Vec<(i64, String, serde_json::Value)> = sqlx::query_as(
            "SELECT row_number() OVER (ORDER BY occurred_at, id), type, payload FROM events.outbox \
             ORDER BY 1 OFFSET $1",
        )
        .bind(*seen)
        .fetch_all(self.fx.test.admin())
        .await
        .unwrap();
        for (n, event_type, payload) in events {
            let errors: Vec<String> = self.schemas[&event_type]
                .iter_errors(&payload)
                .map(|e| e.to_string())
                .collect();
            assert!(errors.is_empty(), "{event_type} {errors:?}\n{}", context());
            *seen = n;
        }
        for (what, sql) in RULES {
            let broken = self.fx.count(sql).await;
            assert_eq!(broken, 0, "{what}\n{}", context());
        }
    }
}

/// Counts of what must not be.
const RULES: &[(&str, &str)] = &[
    (
        "a fact stands that nobody states",
        "SELECT (SELECT count(*) FROM directory.identifier i WHERE i.valid_to IS NULL AND NOT EXISTS ( \
           SELECT 1 FROM directory.identifier_assertion a WHERE a.identifier_id = i.id AND a.valid_to IS NULL)) \
         + (SELECT count(*) FROM directory.relation r WHERE r.valid_to IS NULL AND NOT EXISTS ( \
           SELECT 1 FROM directory.relation_assertion a WHERE a.relation_id = r.id AND a.valid_to IS NULL))",
    ),
    (
        "a plugin states a fact that ended",
        "SELECT (SELECT count(*) FROM directory.identifier i JOIN directory.identifier_assertion a \
           ON a.identifier_id = i.id WHERE i.valid_to IS NOT NULL AND a.valid_to IS NULL) \
         + (SELECT count(*) FROM directory.relation r JOIN directory.relation_assertion a \
           ON a.relation_id = r.id WHERE r.valid_to IS NOT NULL AND a.valid_to IS NULL)",
    ),
    (
        // An erased contact keeps its openers until the graph erases its own copy.
        "the graph has other openers than the Directory",
        "SELECT count(*) FROM graph.entity e JOIN directory_api_v1._openers(ARRAY( \
           SELECT id FROM directory.person WHERE status <> 'erased' UNION ALL \
           SELECT id FROM directory.organization WHERE status <> 'erased')) o ON o.id = e.id \
         WHERE e.state IN ('active', 'archived', 'deleted') AND e.openers IS DISTINCT FROM o.openers",
    ),
];

const WRITTEN: &[&str] = &["directory", "graph", "events"];

async fn generated(seed: u64, steps: u64) {
    let world = World::new().await;
    let mut rng = Rng::new(seed);
    world.begin(&mut rng).await;
    let mut trace = Vec::new();
    let mut seen = 0;
    for step in 1..=steps {
        if rng.one_in(3) {
            let open = "UPDATE directory.purge_fence SET purging_since = NULL";
            world.sql(open).await;
        }
        let last = dump(world.fx.test.admin(), WRITTEN).await;
        let said = world.step(&mut rng, step).await;
        trace.push(format!("{step}: {said}"));
        let context = || format!("seed {seed}\n{}", trace.join("\n"));
        // The graph does not merge a record that a plugin wrote again after it was merged.
        let known = said.replace("Internal(\"conflict\")", "");
        assert!(!known.contains("Internal("), "{}", context());
        if said.ends_with("rolled back") {
            let now = dump(world.fx.test.admin(), WRITTEN).await;
            assert_same(&last, &now, &context);
        }
        if said == "surroundings" {
            // The test changed the rows behind the back of the functions.
            let openers = OpenersCheck::new(world.fx.test.db().clone());
            openers.run(&world.fx.cx).await.unwrap();
        }
        world.sound(&mut seen, &context).await;
    }
    if std::env::var_os("DIRECTORY_TRACE").is_some() {
        println!("seed {seed}\n{}", trace.join("\n"));
    }
}

/// `DIRECTORY_SEEDS=<n>` runs that many seeds in each of the four tests, `DIRECTORY_SEED=<n>`
/// that one.
fn seeds(first: u64) -> impl Iterator<Item = u64> {
    let one = std::env::var("DIRECTORY_SEED").ok();
    let one = one.and_then(|n| n.parse::<u64>().ok());
    let asked = std::env::var("DIRECTORY_SEEDS")
        .ok()
        .and_then(|n| n.parse::<u64>().ok());
    (0..asked.unwrap_or(3))
        .map(move |n| first + n * 4)
        .chain(one)
        .filter(move |seed| one.is_none_or(|one| one == *seed))
}

macro_rules! tests {
    ($($name:ident: $first:literal),+) => {$(
        #[tokio::test]
        async fn $name() {
            for seed in seeds($first) {
                generated(seed, 60).await;
            }
        }
    )+};
}

tests!(
    generated_writes_a: 0,
    generated_writes_b: 1,
    generated_writes_c: 2,
    generated_writes_d: 3
);
