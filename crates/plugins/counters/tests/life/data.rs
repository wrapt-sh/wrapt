//! What Wrapt asks about a plugin's records: for the search, for files, and for the nightly check
//! of its own list.
//!
//! Some programs here say what a good one never would. They are the test binary itself, running
//! [`a_program_with_records`].

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::refs::Prefix;
use wrapt_db::Schema;
use wrapt_files_api::{AttachmentAction, AttachmentPolicy, Owner, PolicyDenial};
use wrapt_graph::{MismatchField, ModuleConsistency, ModuleGraph, PrefixSpec};
use wrapt_search_api::{DocAcl, EntityDocs, ProviderError, SearchDoc, SearchProvider};

use crate::world::{ID, Version, Who, World};

const PREFIX: Prefix = Prefix::new("CNT");
/// Where a test writes what the program answers.
const FOLDER: &str = "ANSWERS";

// ---------------------------------------------------------------- the program of these tests

/// Answers with what stands in a file of the folder.
#[derive(Clone)]
struct Said(PathBuf);

impl Said {
    fn read<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        let text = std::fs::read(self.0.join(name)).ok()?;
        Some(serde_json::from_slice(&text).expect("what the test wrote"))
    }

    fn write(&self, name: &str, answer: &impl serde::Serialize) {
        std::fs::write(self.0.join(name), serde_json::to_vec(answer).unwrap()).unwrap();
    }
}

#[async_trait]
impl SearchProvider for Said {
    fn module(&self) -> &'static str {
        ID
    }

    fn kinds(&self) -> &'static [&'static str] {
        &["counter"]
    }

    fn prefixes(&self) -> &'static [&'static str] {
        &["CNT"]
    }

    fn triggers(&self) -> &'static [&'static str] {
        &[]
    }

    async fn documents(&self, _: &Ctx, _: Uuid) -> Result<Option<EntityDocs>, ProviderError> {
        Ok(self.read("documents"))
    }

    async fn also_affected(&self, _: &Ctx, _: &str, _: Uuid) -> Result<Vec<Uuid>, ProviderError> {
        Ok(self.read("ids").unwrap_or_default())
    }

    async fn list_ids(
        &self,
        _: &Ctx,
        _: &str,
        _: Option<Uuid>,
        _: u32,
    ) -> Result<Vec<Uuid>, ProviderError> {
        Ok(self.read("ids").unwrap_or_default())
    }
}

#[async_trait]
impl AttachmentPolicy for Said {
    async fn authorize(
        &self,
        cx: &Ctx,
        _: &Owner,
        _: AttachmentAction,
    ) -> Result<(), PolicyDenial> {
        self.write("asked for", &cx.principal().user_id.as_uuid());
        if self.read::<Value>("takes long").is_some() {
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
        self.read("denial").map_or(Ok(()), Err)
    }
}

/// Not a test: the program.
#[test]
#[ignore = "started by the tests below"]
fn a_program_with_records() {
    let said = Said(std::env::var(FOLDER).unwrap().into());
    let _ = wrapt_plugin_runtime::run(|plugin| {
        plugin.graph(ModuleGraph {
            schema: Schema::new(ID),
            module: ID,
            prefixes: &[PrefixSpec {
                prefix: PREFIX,
                module: ID,
                entity_type: "counter",
                children: &[],
                autodetect: true,
                route: "/counters/{key}",
                previous_owner: None,
            }],
            namespaces: &[],
            link_kinds: &[],
        });
        let (search, files) = (said.clone(), said.clone());
        plugin
            .search_provider_with(move |_| Arc::new(search))
            .attachment_policy_with(move |_| Arc::new(files));
    });
}

fn manifest(m: &mut Value) {
    let p = &mut m["permissions"];
    for list in [
        "jobs",
        "events_publish",
        "events_consume",
        "mcp_tools",
        "settings",
    ] {
        p[list] = json!([]);
    }
    m["uses"] = json!({});
}

fn script(folder: &Path) -> String {
    format!(
        "{FOLDER}='{}' exec '{}' --exact data::a_program_with_records --ignored --nocapture",
        folder.display(),
        std::env::current_exe().unwrap().display(),
    )
}

/// The world with that program, and its answers.
async fn answering() -> (World, Said, TempDir) {
    let mut world = World::new().await;
    let shared = tempfile::tempdir().unwrap();
    world
        .publish(&[Version {
            script: Some(&script(shared.path())),
            manifest,
            ..Version::default()
        }])
        .await;
    let (status, body) = world.install("1.0.0").await;
    assert_eq!(status, 200, "{body}\n{}", world.log());
    let said = Said(shared.path().to_owned());
    (world, said, shared)
}

// ---------------------------------------------------------------- what the tests share

impl World {
    /// Whether the search finds `key` for the word `q`.
    async fn finds(&self, q: &str, key: &str) -> bool {
        let found = self.get(&format!("/search?q={q}")).await;
        let groups = found["groups"].as_array().expect("groups");
        groups
            .iter()
            .flat_map(|g| g["items"].as_array().expect("items"))
            .any(|hit| hit["ref"] == key)
    }

    async fn until_found(&self, q: &str, key: &str, is: bool) {
        self.until(&format!("{q} finds {key}: {is}"), async || {
            // A person may search only so often.
            tokio::time::sleep(Duration::from_secs(1)).await;
            (self.finds(q, key).await == is).then_some(())
        })
        .await;
    }

    /// Asks to upload a small file to `key`.
    async fn upload(&self, who: Who, key: &str) -> (u16, Value) {
        let file = json!({
            "filename": "cup.txt", "content_type": "text/plain", "size": 3,
            "purpose": "attachment", "owner_ref": key,
        });
        self.call_as(who, Method::POST, "/files/uploads", file)
            .await
    }

    /// The nightly check of Wrapt's list against what the plugin has.
    async fn check(&self) -> Vec<ModuleConsistency> {
        let platform = &self.app().platform;
        let sources = platform
            .plugins
            .process_plugins()
            .unwrap()
            .registry_sources();
        let cx = Ctx::system("test", platform.clock.clone());
        let report = platform
            .graph
            .check_consistency(&platform.db, &cx, &sources);
        report.await.unwrap().modules
    }

    async fn turn(&self, how: &str) {
        self.post(&format!("/plugins/{ID}:{how}"), json!({})).await;
    }

    /// Writes a record into Wrapt's list as the database itself would.
    async fn record(&self, prefix: &str, module: &str, kind: &str) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, \
               visibility, acl_principals) \
             VALUES ($1, $2, 901, $3, $4, 'A quiet title', 'org', '{}')",
        )
        .bind(id)
        .bind(prefix)
        .bind(module)
        .bind(kind)
        .execute(self.test.admin())
        .await
        .unwrap();
        id
    }
}

// ---------------------------------------------------------------- the example

#[tokio::test(flavor = "multi_thread")]
async fn a_record_is_found_as_long_as_its_plugin_is_there() {
    let world = World::with_plugin().await;
    let key = world.create("Porcelain cups").await;
    world.until_found("porcelain", &key, true).await;
    world.add(&key, 7).await;
    world
        .until("the line below the name", async || {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let found = world.get("/search?q=porcelain").await.to_string();
            found.contains("Stands at 7").then_some(())
        })
        .await;

    // Off: nobody finds it, and nothing is lost.
    world.turn("disable").await;
    world.until_found("porcelain", &key, false).await;
    world.turn("enable").await;
    world.until_found("porcelain", &key, true).await;

    // Counters that are not in the index come back with a backfill.
    sqlx::query("DELETE FROM search.document WHERE module = 'counters'")
        .execute(world.test.admin())
        .await
        .unwrap();
    assert!(!world.finds("porcelain", &key).await);
    let started = world
        .call(
            Method::POST,
            "/admin/search:reindex",
            json!({"kinds": ["counters.counter"], "mode": "full"}),
        )
        .await;
    assert!((200..300).contains(&started.0), "{started:?}");
    world.until_found("porcelain", &key, true).await;

    world.turn("remove").await;
    world.until_found("porcelain", &key, false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_record_takes_files_while_its_plugin_is_on() {
    let world = World::with_plugin().await;
    let key = world.create("Cups").await;
    for who in [Who::Maya, Who::Tom] {
        let (status, ticket) = world.upload(who, &key).await;
        assert_eq!(status, 201, "{ticket}\n{}", world.log());
    }
    world.turn("disable").await;
    world
        .until("no files any more", async || {
            let (status, _) = world.upload(Who::Maya, &key).await;
            (status == 403).then_some(())
        })
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_night_wrapt_compares_its_list_with_the_plugin() {
    let world = World::with_plugin().await;
    world.create("Cups").await;
    world.create("Plates").await;
    let clean = world.check().await;
    assert_eq!(clean.len(), 1, "{clean:?}\n{}", world.log());
    assert!(
        clean[0].is_consistent() && clean[0].checked == 2,
        "{clean:?}"
    );

    sqlx::query("UPDATE graph.entity SET title = 'Forks' WHERE title = 'Plates'")
        .execute(world.test.admin())
        .await
        .unwrap();
    sqlx::query("DELETE FROM counters.counter WHERE name = 'Cups'")
        .execute(world.test.admin())
        .await
        .unwrap();
    let found = world.check().await;
    assert_eq!(found[0].mismatched[0].fields, [MismatchField::Title]);
    assert_eq!(found[0].orphaned.len(), 1, "{found:?}");

    // A plugin that is off is not asked: its records are not lost.
    world.turn("disable").await;
    world
        .until("nothing to check", async || {
            world.check().await.is_empty().then_some(())
        })
        .await;
}

// ---------------------------------------------------------------- what a program may not say

#[tokio::test(flavor = "multi_thread")]
async fn a_program_speaks_only_for_its_own_records_in_the_search() {
    let (world, said, _shared) = answering().await;
    let strange = world.record("TH", "threads", "thread").await;
    let own = world.record("CNT", ID, "counter").await;
    let platform = &world.app().platform;
    let cx = Ctx::system("test", platform.clock.clone());
    let provider = platform.search_providers.by_prefix("CNT").unwrap();

    let docs = |reference: &str, kind: &str| {
        json!({
            "reference": reference, "kind": kind, "source_version": 1,
            "updated_at": "2026-12-31T12:00:00Z",
            "docs": [SearchDoc::main("Read this", DocAcl::org())],
        })
    };
    said.write("documents", &docs("CNT-901", "counter"));
    let found = provider.documents(&cx, own).await;
    assert!(found.unwrap().is_some(), "{}", world.log());
    // No documents would delete those the record has.
    for answer in [docs("CNT-901", "counter"), Value::Null] {
        said.write("documents", &answer);
        let refused = provider.documents(&cx, strange).await;
        assert!(
            matches!(&refused, Err(ProviderError::Permanent(_))),
            "{refused:?}"
        );
    }
    for answer in [docs("TH-901", "counter"), docs("CNT-901", "thread")] {
        said.write("documents", &answer);
        let refused = provider.documents(&cx, own).await;
        assert!(
            matches!(&refused, Err(ProviderError::Permanent(_))),
            "{answer}: {refused:?}"
        );
    }

    said.write("ids", &[strange, own]);
    let listed = provider.list_ids(&cx, "counter", None, 10).await;
    assert_eq!(listed.unwrap(), [own]);
    let touched = provider
        .also_affected(&cx, "threads.thread.created", strange)
        .await;
    assert_eq!(touched.unwrap(), [own]);
    // A list that goes back would never end.
    for (ids, after, limit) in [
        (vec![own, strange], None, 10),
        (vec![own], Some(own), 10),
        (vec![strange, own], None, 1),
    ] {
        said.write("ids", &ids);
        let refused = provider.list_ids(&cx, "counter", after, limit).await;
        assert!(
            matches!(&refused, Err(ProviderError::Permanent(_))),
            "{ids:?}: {refused:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_narrows_who_may_attach_a_file() {
    let (world, said, _shared) = answering().await;
    world.record("CNT", ID, "counter").await;
    let (status, ticket) = world.upload(Who::Tom, "CNT-901").await;
    assert_eq!(status, 201, "{ticket}\n{}", world.log());
    let asked: Uuid = said.read("asked for").expect("the program was asked");
    assert_eq!(asked, wrapt_identity::FIXTURE_PEOPLE[1].id.as_uuid());

    let denial = PolicyDenial::Invalid {
        pointer: "/size".to_owned(),
        message: "a counter takes no small files".to_owned(),
    };
    said.write("denial", &denial);
    let (status, refused) = world.upload(Who::Tom, "CNT-901").await;
    assert_eq!(status, 422, "{refused}");
    assert!(refused.to_string().contains("no small files"), "{refused}");

    // It cannot say: not now, instead of yes or no.
    said.write("takes long", &true);
    let (status, refused) = world.upload(Who::Tom, "CNT-901").await;
    assert_eq!(status, 503, "{refused}");
    // What the plugin has no say in: a record of somebody else has the rules of its own module.
    std::fs::remove_file(said.0.join("takes long")).unwrap();
    std::fs::remove_file(said.0.join("denial")).unwrap();
    std::fs::remove_file(said.0.join("asked for")).unwrap();
    world.record("TH", "threads", "thread").await;
    let (status, _) = world.upload(Who::Tom, "TH-901").await;
    assert_ne!(status, 201);
    assert_eq!(said.read::<Uuid>("asked for"), None);
}
