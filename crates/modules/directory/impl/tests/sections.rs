//! The sections plugins show on a person or an organization (ADR-0126 sections 7 and 13), through
//! the Directory's real route: enabled plugins only, one batch per section, and a plugin that
//! fails takes nothing else with it.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::Fx;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::auth::Authenticated;
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClassSet, Principal, PrincipalKind, Role};
use wrapt_directory::{DirectoryHttp, DirectoryHttpDeps, ExtensionCatalog, PluginExtensions};
use wrapt_directory_api::{
    DirectoryError, DirectoryWrites, PersonStatus, PluginLabel, PluginLabels, SectionField,
    SectionProvider, SectionValue,
};
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpConfig, HttpContext, layers};
use wrapt_testkit::manual_clock;

/// The plugins `alpha` and `beta`; `beta` is off.
struct Installed;

#[async_trait::async_trait]
impl ExtensionCatalog for Installed {
    async fn hold(&self, _: &mut wrapt_db::Tx) -> Result<(), DirectoryError> {
        Ok(())
    }

    async fn try_hold(&self, _: &mut wrapt_db::Tx) -> Result<bool, DirectoryError> {
        Ok(true)
    }

    async fn installed(&self, _: &Ctx) -> Result<Vec<PluginExtensions>, DirectoryError> {
        let plugin = |id: &str, enabled: bool, sections: Value| PluginExtensions {
            plugin: id.to_owned(),
            enabled,
            provides: serde_json::from_value(json!({"sections": sections})).unwrap(),
        };
        Ok(vec![
            plugin(
                "alpha",
                true,
                json!([
                    {"id": "alpha.usage", "title": "Usage", "entities": ["person", "organization"]},
                    {"id": "alpha.plan", "title": "Plan", "entities": ["organization"]},
                ]),
            ),
            plugin(
                "beta",
                false,
                json!([{"id": "beta.notes", "title": "Notes", "entities": ["person", "organization"]}]),
            ),
            plugin(
                "gamma",
                true,
                json!([{"id": "gamma.broken", "title": "Broken", "entities": ["organization"]}]),
            ),
        ])
    }
}

#[async_trait::async_trait]
impl PluginLabels for Installed {
    async fn labels(&self, ids: &[String]) -> Vec<PluginLabel> {
        ids.iter()
            .map(|id| PluginLabel {
                id: id.clone(),
                name: format!("Plugin {id}"),
                state: if id == "beta" { "disabled" } else { "enabled" }.to_owned(),
            })
            .collect()
    }
}

/// What the providers were asked: `(section, records)`.
type Asked = Arc<Mutex<Vec<(String, Vec<Uuid>)>>>;

struct Provider {
    plugin: &'static str,
    /// The record it knows; it answers nothing for another.
    knows: Vec<Uuid>,
    asked: Asked,
}

#[async_trait::async_trait]
impl SectionProvider for Provider {
    fn plugin(&self) -> &str {
        self.plugin
    }

    async fn facets_for_many(
        &self,
        _: &Ctx,
        section: &str,
        entities: &[Uuid],
    ) -> Result<BTreeMap<Uuid, Vec<SectionField>>, DirectoryError> {
        self.asked
            .lock()
            .unwrap()
            .push((section.to_owned(), entities.to_vec()));
        if self.plugin == "gamma" {
            return Err(DirectoryError::Internal("fictional".to_owned()));
        }
        Ok(entities
            .iter()
            .filter(|e| self.knows.contains(e))
            .map(|e| {
                let field = SectionField {
                    id: "mrr".to_owned(),
                    label: "MRR".to_owned(),
                    value: SectionValue::Money {
                        minor: 12_300,
                        currency: "usd".to_owned(),
                    },
                };
                (*e, vec![field])
            })
            .collect())
    }
}

/// `GET /api/v1/directory/{reference}` as a member, with what the providers were asked.
async fn get(fx: &Fx, knows: &[Uuid], reference: &str) -> (Value, Vec<(String, Vec<Uuid>)>) {
    let asked = Asked::default();
    let provider = |plugin: &'static str| -> Arc<dyn SectionProvider> {
        Arc::new(Provider {
            plugin,
            knows: knows.to_vec(),
            asked: asked.clone(),
        })
    };
    let db = fx.test.db().clone();
    let events = wrapt_events::Events::builder().build().unwrap();
    let graph = wrapt_graph::Graph::new(wrapt_graph::GraphRegistry::builder().build().unwrap());
    let routes = wrapt_directory::routes(DirectoryHttp::new(DirectoryHttpDeps {
        db: db.clone(),
        access_module: "crm".to_owned(),
        plugins: Arc::new(Installed),
        extensions: Arc::new(Installed),
        sections: vec![provider("alpha"), provider("beta"), provider("gamma")],
        merges: Arc::new(wrapt_directory::DirectoryMerger::new(
            db,
            graph,
            events.clone(),
            "crm".to_owned(),
            None,
        )),
        events,
        graph: None,
        projects: None,
        backfills: Arc::default(),
        jobs: wrapt_jobs::LateJobs::new(),
    }));
    let parts = routes.split().unwrap();
    let member = Principal::new(
        UserId::from_uuid(fx.user),
        Role::Member,
        PrincipalKind::ServiceAccount,
    )
    .with_data_classes(DataClassSet::ALL);
    let auth = StaticAuthenticator::new().with_token(
        "member",
        Authenticated {
            principal: Arc::new(member),
            credential_id: Uuid::now_v7(),
            access_fingerprint: "fp-fictional".to_owned(),
            csrf_token: None,
        },
    );
    let cx = HttpContext::new(
        HttpConfig::new("https://wrapt.example"),
        Arc::new(auth),
        manual_clock(),
    );
    let app = layers::apply(parts.router, &parts.routes, Arc::new(cx));
    let request = Request::builder()
        .uri(format!("/api/v1/directory/{reference}"))
        .header(header::AUTHORIZATION, "Bearer member")
        .body(Body::empty())
        .unwrap();
    let response = tower::ServiceExt::oneshot(app, request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, 200, "{body}");
    let mut asked = asked.lock().unwrap().clone();
    asked.sort();
    (body, asked)
}

#[tokio::test]
async fn a_record_shows_the_sections_of_enabled_plugins_only() {
    let fx = Fx::new().await;
    let (p, o) = (fx.person(1, "Ada"), fx.organization(1, "Alpha"));
    let mut tx = fx.begin().await;
    Fx::crm().upsert_person(&mut tx, &p).await.unwrap();
    Fx::crm().upsert_organization(&mut tx, &o).await.unwrap();
    tx.commit().await.unwrap();

    let (seen, asked) = get(&fx, &[p.id, o.id], "C-1").await;
    let money = json!([{"id": "mrr", "label": "MRR",
                        "value": {"type": "money", "minor": 12300, "currency": "usd"}}]);
    assert_eq!(
        seen["sections"],
        json!([
            {"id": "alpha.usage", "plugin": "alpha", "name": "Plugin alpha", "title": "Usage",
             "available": true, "fields": money},
            {"id": "alpha.plan", "plugin": "alpha", "name": "Plugin alpha", "title": "Plan",
             "available": true, "fields": money},
            {"id": "gamma.broken", "plugin": "gamma", "name": "Plugin gamma", "title": "Broken",
             "available": false, "fields": []},
        ]),
        "a plugin that fails says so and takes nothing else with it"
    );
    assert_eq!(
        asked,
        [
            ("alpha.plan".to_owned(), vec![o.id]),
            ("alpha.usage".to_owned(), vec![o.id]),
            ("gamma.broken".to_owned(), vec![o.id]),
        ],
        "one read per section, and the plugin that is off is not asked"
    );

    // A person has the sections declared for people only.
    let (seen, asked) = get(&fx, &[p.id], "P-1").await;
    assert_eq!(seen["sections"].as_array().unwrap().len(), 1, "{seen}");
    assert_eq!(seen["sections"][0]["id"], "alpha.usage");
    assert_eq!(asked, [("alpha.usage".to_owned(), vec![p.id])]);
}

#[tokio::test]
async fn a_section_with_nothing_to_show_is_left_out() {
    let fx = Fx::new().await;
    let p = fx.person(1, "Ada");
    let mut merged = fx.person(2, "Ada L.");
    merged.status = PersonStatus::Merged;
    merged.merged_into = Some(p.id);
    let mut tx = fx.begin().await;
    Fx::crm().upsert_person(&mut tx, &p).await.unwrap();
    Fx::crm().upsert_person(&mut tx, &merged).await.unwrap();
    tx.commit().await.unwrap();
    let (seen, asked) = get(&fx, &[], "P-1").await;
    assert_eq!((&seen["sections"], asked.len()), (&json!([]), 1));
    // A merged-away record is shown as it was; the plugins' data is on its survivor.
    let (seen, asked) = get(&fx, &[merged.id], "P-2").await;
    assert_eq!((&seen["sections"], asked.len()), (&json!([]), 0));
}
