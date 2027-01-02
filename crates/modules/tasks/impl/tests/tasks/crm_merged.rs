//! The `tasks.crm_merged` consumer (CC6 D13; ADR-0126 section 8, DR5b): ref-typed custom fields
//! follow the Directory's person and organization merges (`directory.*.merged`), deal `source_ref`s
//! follow the CRM's `crm.company.merged` (`merged_deals`), always to the survivor's current
//! canonical key.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::support::{Fx, create, member};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::ErrorCode;
use wrapt_core::refs::Ref;
use wrapt_core::remote::{Call, Carried, Carrier, Lost};
use wrapt_crm_api::{
    COMPANY, CompanyMergedV1, DEAL, DealRef, MergedCompanyRef, MergedDeal, PERSON,
};
use wrapt_db::{Schema, Tx};
use wrapt_directory_api::{
    DirectoryReads, EntityKind, EntityMergedV1, MergeMirror, RemoteDirectoryReads,
};
use wrapt_events::{AclSnapshot, Emitter, EventDraft, EventSpec, Events, ModuleEvents, Subject};
use wrapt_graph::{Acl, Graph, GraphRegistry, ModuleGraph, NewEntity, OutboxSink, PrefixSpec};
use wrapt_tasks::SCHEMA;
use wrapt_tasks_api::{SourceInput, Task};

const CRM_SCHEMA: Schema = Schema::new("crm");
const DIRECTORY_SCHEMA: Schema = Schema::new("directory");

/// A stand-in for the CRM's graph registration: the three prefixes, owned by the `crm` schema.
fn crm_graph() -> ModuleGraph {
    let spec = |prefix, entity_type, route| PrefixSpec {
        prefix,
        module: "crm",
        entity_type,
        children: &[],
        autodetect: false,
        route,
        previous_owner: None,
    };
    ModuleGraph {
        schema: CRM_SCHEMA,
        module: "crm",
        prefixes: Box::leak(Box::new([
            spec(COMPANY, "company", "/crm/companies/{key}"),
            spec(PERSON, "person", "/crm/people/{key}"),
            spec(DEAL, "deal", "/crm/deals/{key}"),
        ])),
        namespaces: &[],
        link_kinds: &[],
    }
}

struct W {
    fx: Fx,
    events: Events,
}

#[derive(Clone)]
struct E {
    id: Uuid,
    key: String,
}

/// The plugin with the contacts is not there. It counts who asks.
#[derive(Default)]
struct Away(AtomicUsize);

impl Carrier for Away {
    fn carry<'a>(&'a self, call: Call<'a>) -> Carried<'a> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let lost = Lost::NotReached(format!("nobody answers {}", call.method));
        Box::pin(async { Err(lost) })
    }
}

/// What Wrapt lets a plugin ask the plugin with the contacts: the merges and nothing else.
#[derive(Default)]
struct Merges(Mutex<Vec<MergeMirror>>);

impl Carrier for Merges {
    fn carry<'a>(&'a self, call: Call<'a>) -> Carried<'a> {
        let answer = match call.method {
            "merges_since" => Ok(json!({"ok": *self.0.lock().unwrap()})),
            "merge_undone" => Ok(json!({"ok": null})),
            method => Err(Lost::Refused {
                code: ErrorCode::Forbidden,
                message: format!("{method} is not offered"),
            }),
        };
        Box::pin(async { answer.map(|a| a.to_string().into_bytes()) })
    }
}

impl W {
    async fn new() -> Self {
        Self::beside(None).await
    }

    async fn beside(contacts: Option<Arc<dyn DirectoryReads>>) -> Self {
        let mut fx = Fx::new().await;
        fx.deps.directory_reads = contacts;
        let late = wrapt_tasks::LateTasks::new();
        let events = Events::builder()
            .module(wrapt_graph::events::module_events())
            .module(wrapt_tasks::module_events())
            .module(ModuleEvents {
                schema: CRM_SCHEMA,
                module: "crm",
                emitter: Emitter::Platform,
                events: vec![EventSpec::new("crm.company.merged").version::<CompanyMergedV1>(1)],
                describer: None,
            })
            .module(ModuleEvents {
                schema: DIRECTORY_SCHEMA,
                module: "directory",
                emitter: Emitter::Platform,
                events: vec![
                    EventSpec::new("directory.organization.merged").version::<EntityMergedV1>(1),
                    EventSpec::new("directory.person.merged").version::<EntityMergedV1>(1),
                ],
                describer: None,
            })
            .consumer(wrapt_tasks::crm_merged_consumer(late.clone()))
            .build()
            .unwrap();
        let graph = Graph::with_sink(
            GraphRegistry::builder()
                .module(wrapt_tasks::module_graph())
                .module(crm_graph())
                .build()
                .unwrap(),
            Arc::new(OutboxSink::new(events.clone())),
        );
        let cx = wrapt_core::Ctx::system("tasks.tests", fx.clock.clone());
        graph.sync_registry(fx.test.db(), &cx).await.unwrap();
        fx.graph = graph.clone();
        fx.deps.graph = graph;
        fx.deps.events = events.clone();
        fx.service = wrapt_tasks::service(fx.deps.clone());
        // the consumer reads the dependencies once they are final
        late.set(fx.deps.clone());
        Self { fx, events }
    }

    async fn entity(&self, prefix: wrapt_core::refs::Prefix, title: &str) -> E {
        let cx = self.fx.cx(member(1));
        let mut tx = Tx::begin(self.fx.test.db(), CRM_SCHEMA, &cx).await.unwrap();
        let id = Uuid::now_v7();
        let key = self
            .fx
            .graph
            .register_entity(
                &mut tx,
                NewEntity {
                    id,
                    prefix,
                    title: title.into(),
                    chip_state: None,
                    acl: Acl::org(),
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        E {
            id,
            key: key.to_string(),
        }
    }

    async fn merge(&self, loser: &E, winner: &E) {
        let cx = self.fx.cx(member(1));
        let mut tx = Tx::begin(self.fx.test.db(), CRM_SCHEMA, &cx).await.unwrap();
        self.fx
            .graph
            .merge(&mut tx, loser.id, winner.id)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    async fn emit(&self, subject: &E, payload: &Value, event_type: &str) {
        let cx = self.fx.cx(member(1));
        let mut tx = Tx::begin(self.fx.test.db(), SCHEMA, &cx).await.unwrap();
        let draft = EventDraft::new(
            event_type,
            Subject {
                reference: subject.key.parse::<Ref>().unwrap(),
                id: subject.id,
                version: None,
            },
            payload,
            AclSnapshot::org(),
        )
        .unwrap();
        self.events.emit_platform(&mut tx, draft).await.unwrap();
        tx.commit().await.unwrap();
    }

    /// The Directory's merge event (`directory.organization.merged`, or `.person.merged`) with the
    /// merge record `record`.
    async fn directory_merged(&self, from: &E, into: &E, record: Uuid) {
        let kind = if from.key.starts_with("P-") {
            "person"
        } else {
            "organization"
        };
        let payload = EntityMergedV1 {
            from_id: from.id,
            from_ref: from.key.clone(),
            into_id: into.id,
            into_ref: into.key.clone(),
            merge_record_id: record,
            source_plugin: "crm".into(),
        };
        self.emit(
            into,
            &serde_json::to_value(payload).unwrap(),
            &format!("directory.{kind}.merged"),
        )
        .await;
    }

    async fn company_merged(&self, from: &E, into: &E, deals: Vec<(&E, &E)>) {
        self.company_merged_as(from, into, deals, Uuid::now_v7())
            .await;
    }

    async fn company_merged_as(&self, from: &E, into: &E, deals: Vec<(&E, &E)>, record: Uuid) {
        let payload = CompanyMergedV1 {
            from: MergedCompanyRef {
                id: from.id,
                reference: from.key.clone(),
                name: "Kestrel Robotics".into(),
            },
            into: MergedCompanyRef {
                id: into.id,
                reference: into.key.clone(),
                name: "Kestrel Robotics Ltd".into(),
            },
            moved_deals: vec![],
            merged_deals: deals
                .into_iter()
                .map(|(f, i)| MergedDeal {
                    from: DealRef {
                        id: f.id,
                        reference: f.key.clone(),
                    },
                    into: DealRef {
                        id: i.id,
                        reference: i.key.clone(),
                    },
                })
                .collect(),
            merge_record: record,
        };
        self.emit(
            into,
            &serde_json::to_value(payload).unwrap(),
            "crm.company.merged",
        )
        .await;
    }

    async fn drain(&self) {
        let report = wrapt_testkit::events::drain(&self.events, self.fx.test.db())
            .await
            .unwrap();
        assert_eq!(report.parked.values().sum::<u32>(), 0, "{report:?}");
    }

    async fn sales(&self, company: Option<&str>, contact: Option<&str>) -> Task {
        let mut input = create("Follow-up: Kestrel Robotics");
        input.type_key = "sales".into();
        let mut custom = serde_json::Map::new();
        if let Some(c) = company {
            custom.insert("company".into(), json!(c));
        }
        if let Some(c) = contact {
            custom.insert("contact".into(), json!(c));
        }
        input.custom = serde_json::from_value(Value::Object(custom)).unwrap();
        self.fx
            .service
            .create(&self.fx.cx(member(1)), input)
            .await
            .unwrap()
    }

    async fn deal_task(&self, deal: &E) -> Task {
        let mut input = create("Deal follow-up");
        input.source = Some(SourceInput {
            reference: deal.key.clone(),
            anchor: None,
            meta: None,
            excerpt: None,
            owner: None,
        });
        self.fx
            .service
            .create(&self.fx.cx(member(1)), input)
            .await
            .unwrap()
    }

    async fn custom(&self, key: &str) -> Value {
        self.fx.task_json(key).await["custom"].clone()
    }

    async fn source_ref(&self, key: &str) -> Option<String> {
        sqlx::query("SELECT source_ref FROM tasks.task WHERE id = (SELECT id FROM graph.entity WHERE prefix='T' AND number = $1)")
            .bind(key.trim_start_matches("T-").parse::<i64>().unwrap())
            .fetch_one(self.fx.test.admin())
            .await
            .unwrap()
            .get("source_ref")
    }

    async fn updated(&self) -> Vec<Value> {
        sqlx::query("SELECT payload, actor, subject_ref FROM events.outbox WHERE type='tasks.task.updated' ORDER BY occurred_at, id")
            .fetch_all(self.fx.test.admin())
            .await
            .unwrap()
            .iter()
            .map(|r| {
                json!({"payload": r.get::<Value,_>("payload"), "actor": r.get::<Value,_>("actor"), "subject": {"ref": r.get::<String,_>("subject_ref")}})
            })
            .collect()
    }
}

#[tokio::test]
async fn company_and_contact_follow_the_survivors() {
    let w = W::new().await;
    let (loser, winner) = (
        w.entity(COMPANY, "Kestrel Robotics").await,
        w.entity(COMPANY, "Kestrel Robotics Ltd").await,
    );
    let (p_loser, p_winner) = (
        w.entity(PERSON, "Fictional Person").await,
        w.entity(PERSON, "Fictional Person B").await,
    );
    let moved = w.sales(Some(&loser.key), Some(&p_loser.key)).await;
    let other = w.sales(Some(&winner.key), Some(&p_winner.key)).await;
    let plain =
        w.fx.service
            .create(&w.fx.cx(member(1)), create("Plain"))
            .await
            .unwrap();
    w.merge(&loser, &winner).await;
    w.merge(&p_loser, &p_winner).await;
    w.directory_merged(&loser, &winner, Uuid::now_v7()).await;
    w.directory_merged(&p_loser, &p_winner, Uuid::now_v7())
        .await;
    w.drain().await;
    let custom = w.custom(&moved.key).await;
    assert_eq!(custom["company"], winner.key.as_str());
    assert_eq!(custom["contact"], p_winner.key.as_str());
    assert_eq!(w.custom(&other.key).await["company"], winner.key.as_str());
    assert!(w.custom(&plain.key).await.as_object().unwrap().is_empty());
    // one update per changed task and per event, by the system actor
    let updates = w.updated().await;
    assert_eq!(updates.len(), 2, "{updates:?}");
    for u in &updates {
        assert_eq!(u["subject"]["ref"], moved.key.as_str());
        assert_eq!(u["actor"]["type"], "system");
    }
    assert_eq!(
        updates[0]["payload"]["changes"]["custom.company"]["to"],
        winner.key.as_str()
    );
    assert_eq!(
        updates[1]["payload"]["changes"]["custom.contact"]["to"],
        p_winner.key.as_str()
    );
}

#[tokio::test]
async fn a_deal_source_follows_merged_deals() {
    let w = W::new().await;
    let (loser, winner) = (
        w.entity(COMPANY, "Kestrel Robotics").await,
        w.entity(COMPANY, "Kestrel Robotics Ltd").await,
    );
    let (d41, d38) = (
        w.entity(DEAL, "Renewal").await,
        w.entity(DEAL, "Renewal 2").await,
    );
    let task = w.deal_task(&d41).await;
    let kept = w.deal_task(&d38).await;
    w.merge(&d41, &d38).await;
    w.merge(&loser, &winner).await;
    w.company_merged(&loser, &winner, vec![(&d41, &d38)]).await;
    w.drain().await;
    assert_eq!(
        w.source_ref(&task.key).await.as_deref(),
        Some(d38.key.as_str())
    );
    assert_eq!(
        w.source_ref(&kept.key).await.as_deref(),
        Some(d38.key.as_str())
    );
    let updates = w.updated().await;
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert_eq!(updates[0]["subject"]["ref"], task.key.as_str());
    assert_eq!(
        updates[0]["payload"]["changes"]["source"]["to"],
        d38.key.as_str()
    );
}

#[tokio::test]
async fn redelivery_is_a_no_op() {
    let w = W::new().await;
    let (loser, winner) = (
        w.entity(COMPANY, "Kestrel Robotics").await,
        w.entity(COMPANY, "Kestrel Robotics Ltd").await,
    );
    let task = w.sales(Some(&loser.key), None).await;
    w.merge(&loser, &winner).await;
    w.directory_merged(&loser, &winner, Uuid::now_v7()).await;
    w.drain().await;
    let before = w.fx.task_json(&task.key).await;
    wrapt_testkit::events::replay(&w.events, w.fx.test.db(), "tasks.crm_merged")
        .await
        .unwrap();
    assert_eq!(w.fx.task_json(&task.key).await, before);
    assert_eq!(w.updated().await.len(), 1);
    let processed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks.processed_event WHERE consumer='tasks.crm_merged'",
    )
    .fetch_one(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(processed, 1);
}

#[tokio::test]
async fn a_parked_older_merge_replayed_after_a_newer_one_lands_on_the_final_survivor() {
    let w = W::new().await;
    let a = w.entity(COMPANY, "Kestrel A").await;
    let b = w.entity(COMPANY, "Kestrel B").await;
    let c = w.entity(COMPANY, "Kestrel C").await;
    let (da, db_, dc) = (
        w.entity(DEAL, "Deal A").await,
        w.entity(DEAL, "Deal B").await,
        w.entity(DEAL, "Deal C").await,
    );
    let task = w.sales(Some(&a.key), None).await;
    let deal_task = w.deal_task(&da).await;
    // the graph holds both merges; the events arrive newest first
    w.merge(&a, &b).await;
    w.merge(&da, &db_).await;
    w.merge(&b, &c).await;
    w.merge(&db_, &dc).await;
    w.directory_merged(&b, &c, Uuid::now_v7()).await;
    w.company_merged(&b, &c, vec![(&db_, &dc)]).await;
    w.directory_merged(&a, &b, Uuid::now_v7()).await;
    w.company_merged(&a, &b, vec![(&da, &db_)]).await;
    w.drain().await;
    assert_eq!(w.custom(&task.key).await["company"], c.key.as_str());
    assert_eq!(
        w.source_ref(&deal_task.key).await.as_deref(),
        Some(dc.key.as_str())
    );
}

#[tokio::test]
async fn an_unresolvable_ref_falls_back_to_the_payload() {
    let w = W::new().await;
    let loser = w.entity(COMPANY, "Kestrel Robotics").await;
    let ghost = E {
        id: Uuid::now_v7(),
        key: "C-9999".into(),
    };
    let task = w.sales(Some(&loser.key), None).await;
    // no graph merge: the survivor is unknown to the graph
    w.directory_merged(&loser, &ghost, Uuid::now_v7()).await;
    w.drain().await;
    assert_eq!(w.custom(&task.key).await["company"], "C-9999");
}

/// A user edit that commits while the consumer waits for the task's row lock survives: the
/// consumer re-reads the row after the lock and no longer finds the merged company in it.
#[tokio::test]
async fn an_edit_committed_while_the_consumer_waits_survives() {
    let w = W::new().await;
    let (loser, winner, other) = (
        w.entity(COMPANY, "Kestrel Robotics").await,
        w.entity(COMPANY, "Kestrel Robotics Ltd").await,
        w.entity(COMPANY, "Unrelated Fictional Co").await,
    );
    let task = w.sales(Some(&loser.key), None).await;
    w.merge(&loser, &winner).await;
    w.directory_merged(&loser, &winner, Uuid::now_v7()).await;
    // The user's edit holds the row lock; it is not committed yet.
    let mut user_tx = w.fx.test.admin().begin().await.unwrap();
    sqlx::query(
        "UPDATE tasks.task SET custom = jsonb_set(custom, '{company}', to_jsonb($2::text)), \
         version = version + 1 WHERE id = (SELECT id FROM graph.entity \
         WHERE prefix = 'T' AND number = $1)",
    )
    .bind(task.key.trim_start_matches("T-").parse::<i64>().unwrap())
    .bind(&other.key)
    .execute(&mut *user_tx)
    .await
    .unwrap();
    let release = async {
        let mut waiting = false;
        for _ in 0..200 {
            let n: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .fetch_one(w.fx.test.admin())
            .await
            .unwrap();
            if n > 0 {
                waiting = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(waiting, "the consumer never waited for the row lock");
        user_tx.commit().await.unwrap();
    };
    tokio::join!(w.drain(), release);
    assert_eq!(
        w.custom(&task.key).await["company"],
        other.key.as_str(),
        "the consumer overwrote the user's newer edit"
    );
}

/// PJ8c (drop): each task is rewritten with the field definitions of its own project. In the
/// post-release-2 world (committed in this test's own database) the second project has its own
/// `sales` type whose `company` field is plain text while its `contact` stays a ref: the merge
/// re-points the first project's `company` and both `contact`s, and leaves beta's text alone.
#[tokio::test]
async fn a_same_named_field_is_resolved_per_task_in_its_own_project() {
    use wrapt_core::principal::ProjectSet;
    let w = W::new().await;
    let beta = w.fx.add_project("beta", "Beta").await;
    let pool = w.fx.test.admin();
    sqlx::query("INSERT INTO tasks.task_type (key,label,color,icon,position,project_id) VALUES ('sales','Beta sales','#111111','handshake',2,$1)")
        .bind(beta).execute(pool).await.unwrap();
    for (key, kind, options, position) in [
        ("company", "text", json!({}), 0),
        ("contact", "ref", json!({"prefixes": ["P"]}), 1),
    ] {
        sqlx::query("INSERT INTO tasks.custom_field_def (id,entity_type,key,label,type,options,required,position,project_id) VALUES ($1,'task',$2,$2,$3,$4,false,$5,$6)")
            .bind(Uuid::now_v7()).bind(key).bind(kind).bind(options).bind(position).bind(beta)
            .execute(pool).await.unwrap();
        sqlx::query("INSERT INTO tasks.type_field (type_key,field_key,position,rule,project_id) VALUES ('sales',$1,$2,'{}',$3)")
            .bind(key).bind(position).bind(beta).execute(pool).await.unwrap();
    }
    let (loser, winner) = (
        w.entity(COMPANY, "Kestrel Robotics").await,
        w.entity(COMPANY, "Kestrel Robotics Ltd").await,
    );
    let (p_loser, p_winner) = (
        w.entity(PERSON, "Fictional Person").await,
        w.entity(PERSON, "Fictional Person B").await,
    );
    let first = w.sales(Some(&loser.key), Some(&p_loser.key)).await;
    let mut input = create("Beta follow-up");
    input.type_key = "sales".into();
    input.custom =
        serde_json::from_value(json!({"company": loser.key, "contact": p_loser.key})).unwrap();
    let scoped = member(1).with_projects(ProjectSet::list([beta]));
    let second = w.fx.service.create(&w.fx.cx(scoped), input).await.unwrap();
    w.merge(&loser, &winner).await;
    w.merge(&p_loser, &p_winner).await;
    w.directory_merged(&loser, &winner, Uuid::now_v7()).await;
    w.directory_merged(&p_loser, &p_winner, Uuid::now_v7())
        .await;
    w.drain().await;
    let a = w.custom(&first.key).await;
    assert_eq!(
        a["company"],
        winner.key.as_str(),
        "a ref in the first project"
    );
    assert_eq!(a["contact"], p_winner.key.as_str());
    let b = w.custom(&second.key).await;
    assert_eq!(
        b["company"],
        loser.key.as_str(),
        "beta's company is text: untouched"
    );
    assert_eq!(
        b["contact"],
        p_winner.key.as_str(),
        "beta's contact is a ref"
    );
}

type Moved = (String, String, String, String, Option<i64>);

async fn moved(w: &W, record: Uuid) -> Vec<Moved> {
    sqlx::query_as(
        "SELECT task_key, field, before_value, after_value, task_version FROM tasks.merge_move \
         WHERE merge_record_id = $1 ORDER BY task_key, field",
    )
    .bind(record)
    .fetch_all(w.fx.test.admin())
    .await
    .unwrap()
}

async fn move_count(w: &W) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM tasks.merge_move")
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap()
}

async fn version_of(w: &W, key: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT version FROM tasks.task WHERE id = \
         (SELECT id FROM graph.entity WHERE prefix = 'T' AND number = $1)",
    )
    .bind(key.trim_start_matches("T-").parse::<i64>().unwrap())
    .fetch_one(w.fx.test.admin())
    .await
    .unwrap()
}

/// Each task field a merge re-points is logged with the value before and after and the task's
/// version after the move: the company and contact fields under the Directory's merge record, the
/// deal-backed source under the CRM's.
#[tokio::test]
async fn merge_move_logs_before_images() {
    let w = W::new().await;
    let (loser, winner) = (
        w.entity(COMPANY, "Kestrel Robotics").await,
        w.entity(COMPANY, "Kestrel Robotics Ltd").await,
    );
    let (p_loser, p_winner) = (
        w.entity(PERSON, "Fictional Person").await,
        w.entity(PERSON, "Fictional Person B").await,
    );
    let (d41, d38) = (
        w.entity(DEAL, "Renewal").await,
        w.entity(DEAL, "Renewal 2").await,
    );
    let sales = w.sales(Some(&loser.key), Some(&p_loser.key)).await;
    let deal = w.deal_task(&d41).await;
    let untouched = w.sales(Some(&winner.key), None).await;
    for (from, into) in [(&loser, &winner), (&p_loser, &p_winner), (&d41, &d38)] {
        w.merge(from, into).await;
    }
    let (company_record, person_record, deal_record) =
        (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    w.directory_merged(&loser, &winner, company_record).await;
    w.directory_merged(&p_loser, &p_winner, person_record).await;
    w.company_merged_as(&loser, &winner, vec![(&d41, &d38)], deal_record)
        .await;
    w.drain().await;

    assert_eq!(
        moved(&w, company_record).await,
        vec![(
            sales.key.clone(),
            "custom.company".to_owned(),
            loser.key.clone(),
            winner.key.clone(),
            Some(version_of(&w, &sales.key).await - 1),
        )],
        "the company field moved first, the contact second"
    );
    assert_eq!(
        moved(&w, person_record).await,
        vec![(
            sales.key.clone(),
            "custom.contact".to_owned(),
            p_loser.key.clone(),
            p_winner.key.clone(),
            Some(version_of(&w, &sales.key).await),
        )]
    );
    assert_eq!(
        moved(&w, deal_record).await,
        vec![(
            deal.key.clone(),
            "source_ref".to_owned(),
            d41.key.clone(),
            d38.key.clone(),
            Some(version_of(&w, &deal.key).await),
        )]
    );
    assert_eq!(move_count(&w).await, 3, "no row for {}", untouched.key);
}

/// A company merge with deals: the Directory's event moves the company field once, the CRM's
/// event moves the deal `source_ref` once. Neither event does the other's part, and delivering
/// both again (and a second record for the same pair) moves and logs nothing more.
#[tokio::test]
async fn a_company_merge_with_deals_applies_each_part_once() {
    let w = W::new().await;
    let (loser, winner) = (
        w.entity(COMPANY, "Kestrel Robotics").await,
        w.entity(COMPANY, "Kestrel Robotics Ltd").await,
    );
    let (d41, d38) = (
        w.entity(DEAL, "Renewal").await,
        w.entity(DEAL, "Renewal 2").await,
    );
    let sales = w.sales(Some(&loser.key), None).await;
    let deal = w.deal_task(&d41).await;
    w.merge(&d41, &d38).await;
    w.merge(&loser, &winner).await;
    let (directory_record, crm_record) = (Uuid::now_v7(), Uuid::now_v7());

    // The CRM's event alone: the deal moves, the company field does not.
    w.company_merged_as(&loser, &winner, vec![(&d41, &d38)], crm_record)
        .await;
    w.drain().await;
    assert_eq!(
        w.custom(&sales.key).await["company"],
        loser.key.as_str(),
        "the company field waits for the Directory's event"
    );
    assert_eq!(
        w.source_ref(&deal.key).await.as_deref(),
        Some(d38.key.as_str())
    );
    // The Directory's event: the company field moves, the deal is left alone.
    w.directory_merged(&loser, &winner, directory_record).await;
    w.drain().await;
    assert_eq!(w.custom(&sales.key).await["company"], winner.key.as_str());
    assert_eq!(
        w.source_ref(&deal.key).await.as_deref(),
        Some(d38.key.as_str())
    );
    let updates = w.updated().await;
    assert_eq!(updates.len(), 2, "one per task: {updates:?}");
    assert_eq!(move_count(&w).await, 2);

    // Both again, under new event ids and a new CRM record.
    let (versions, state) = (
        (
            version_of(&w, &sales.key).await,
            version_of(&w, &deal.key).await,
        ),
        move_count(&w).await,
    );
    w.directory_merged(&loser, &winner, directory_record).await;
    w.company_merged_as(&loser, &winner, vec![(&d41, &d38)], Uuid::now_v7())
        .await;
    wrapt_testkit::events::replay(&w.events, w.fx.test.db(), "tasks.crm_merged")
        .await
        .unwrap();
    w.drain().await;
    assert_eq!(
        (
            version_of(&w, &sales.key).await,
            version_of(&w, &deal.key).await
        ),
        versions
    );
    assert_eq!(move_count(&w).await, state);
    assert_eq!(w.updated().await.len(), 2);
}

/// Erasing a person deletes the log rows that name their key (as the value before or after), except
/// for a task under a legal hold; the rows about other people and organizations stay.
#[tokio::test]
async fn erasing_a_person_deletes_the_merge_log_rows_that_name_their_key() {
    use wrapt_privacy_api::{
        EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
    };
    let w = W::new().await;
    let held = Uuid::now_v7();
    for (task, before, after) in [
        (Uuid::now_v7(), "P-7", "P-8"),
        (Uuid::now_v7(), "P-6", "P-7"),
        (held, "P-7", "P-8"),
        (Uuid::now_v7(), "C-1", "C-2"),
        (Uuid::now_v7(), "P-1", "P-2"),
    ] {
        sqlx::query(
            "INSERT INTO tasks.merge_move \
               (merge_record_id, task_id, field, task_key, before_value, after_value) \
             VALUES ($1, $2, 'custom.contact', 'T-1', $3, $4)",
        )
        .bind(Uuid::now_v7())
        .bind(task)
        .bind(before)
        .bind(after)
        .execute(w.fx.test.admin())
        .await
        .unwrap();
    }
    let mut subject = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    subject.person_refs = vec!["P-7".to_owned()];
    let handler = wrapt_tasks::TasksPrivacy::new(w.fx.deps.clone());
    let cx = PrivacyCtx::system("tasks", w.fx.clock.clone(), LegalHolds::new([held]), None);
    let report = handler
        .erase(&cx, &subject, EraseMode::Delete)
        .await
        .unwrap();
    let gone = report
        .entries
        .iter()
        .find(|e| e.store == "tasks.merge_move")
        .expect("the deletion is reported");
    assert_eq!(gone.count, 2);
    let mut left: Vec<(String, String)> = sqlx::query_as(
        "SELECT before_value, after_value FROM tasks.merge_move ORDER BY before_value",
    )
    .fetch_all(w.fx.test.admin())
    .await
    .unwrap();
    left.sort();
    assert_eq!(
        left,
        vec![
            ("C-1".to_owned(), "C-2".to_owned()),
            ("P-1".to_owned(), "P-2".to_owned()),
            ("P-7".to_owned(), "P-8".to_owned()),
        ],
        "the held task's row and the other people's rows stay"
    );
}

/// Tasks without the plugin that has the contacts: nobody merges any, and nothing waits for it.
#[tokio::test]
async fn without_contacts_there_is_nothing_to_follow() {
    let away = Arc::new(Away::default());
    let reads: Arc<dyn DirectoryReads> = Arc::new(RemoteDirectoryReads::new(away.clone()));
    let w = W::beside(Some(reads.clone())).await;
    let asked = || away.0.load(Ordering::SeqCst);

    // The jobs that ask it every five minutes end, and the next one begins where this one did.
    let system = wrapt_core::Ctx::system("tasks.tests", w.fx.clock.clone());
    let merges = wrapt_tasks::DirectoryMergedReconciler::new(w.fx.deps.clone(), reads.clone());
    assert_eq!(merges.run(&system, 0).await.unwrap().seen, 0);
    let undone = wrapt_tasks::DirectoryUnmergedReconciler::new(w.fx.deps.clone(), reads);
    assert_eq!(undone.run(&system, 0).await.unwrap().seen, 0);
    assert_eq!(asked(), 2);
    let marks: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.directory_merged_state")
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(marks, 0);

    // A merge that is still in the feed and names no task needs no answer.
    let (loser, winner) = (
        w.entity(COMPANY, "Kestrel Robotics").await,
        w.entity(COMPANY, "Kestrel Robotics Ltd").await,
    );
    w.directory_merged(&loser, &winner, Uuid::now_v7()).await;
    w.drain().await;
    assert_eq!(asked(), 2);
}

/// Tasks as a program hears of each merge only what Wrapt tells a plugin, and of one in a project
/// that it does not reach only that it happened.
#[tokio::test]
async fn a_merge_is_followed_with_what_a_plugin_may_ask() {
    let contacts = Arc::new(Merges::default());
    let reads: Arc<dyn DirectoryReads> = Arc::new(RemoteDirectoryReads::new(contacts.clone()));
    let w = W::beside(Some(reads.clone())).await;
    let (loser, winner) = (
        w.entity(COMPANY, "Kestrel Robotics").await,
        w.entity(COMPANY, "Kestrel Robotics Ltd").await,
    );
    let task = w.sales(Some(&loser.key), None).await;
    w.merge(&loser, &winner).await;
    let system = wrapt_core::Ctx::system("tasks.tests", w.fx.clock.clone());
    let merged = MergeMirror {
        id: Uuid::now_v7(),
        project_id: Uuid::now_v7(),
        entity: EntityKind::Organization,
        from_id: loser.id,
        from_ref: Some(loser.key.clone()),
        into_id: winner.id,
        into_ref: Some(winner.key.clone()),
        snapshot: Value::Null,
        moved: Value::Null,
        choices: Value::Null,
        actor: Uuid::nil(),
        at: system.now(),
        undo_until: None,
        undone_at: None,
    };
    let hidden = MergeMirror {
        id: Uuid::now_v7(),
        project_id: Uuid::nil(),
        entity: EntityKind::Person,
        from_id: Uuid::nil(),
        from_ref: None,
        into_id: Uuid::nil(),
        into_ref: None,
        ..merged.clone()
    };
    *contacts.0.lock().unwrap() = vec![hidden, merged];

    let merges = wrapt_tasks::DirectoryMergedReconciler::new(w.fx.deps.clone(), reads);
    let done = merges.run(&system, 0).await.unwrap();
    assert_eq!((done.seen, done.applied), (2, 1));
    let company = &w.custom(&task.key).await["company"];
    assert_eq!(*company, json!(winner.key));
}
