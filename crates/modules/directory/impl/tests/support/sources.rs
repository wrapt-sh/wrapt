//! A plugin `fxdep` with two creation sources, their switches and a list of erased addresses.

use std::sync::{Arc, Mutex};

use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_directory::{DirectoryWriter, ResolverConfig};
use wrapt_directory_api::{DirectoryError, ErasedLedger, ErasedProbe};
use wrapt_events::Events;
use wrapt_graph::{Graph, GraphRegistry};
use wrapt_plugin_sdk::directory::ProvidesDirectory;

use super::Fx;

/// The source of people.
pub const VISITORS: &str = "fxdep.visitors";
/// The source of organizations.
pub const PAYERS: &str = "fxdep.payers";

#[derive(Clone, Default)]
pub struct Ledger(pub Arc<Mutex<Vec<String>>>);

#[async_trait::async_trait]
impl ErasedLedger for Ledger {
    async fn is_erased(&self, _: &Ctx, probe: &ErasedProbe<'_>) -> Result<bool, DirectoryError> {
        Ok(self.0.lock().unwrap().iter().any(|k| k == probe.match_key))
    }
}

pub struct World {
    pub fx: Fx,
    pub graph: Graph,
    pub events: Events,
    pub erased: Ledger,
}

pub fn declared() -> ProvidesDirectory {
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
    pub async fn new() -> Self {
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

    pub fn config(&self) -> ResolverConfig {
        ResolverConfig {
            access_module: "crm".to_owned(),
            instance_project: Uuid::nil(),
            workspace_domains: vec!["ours.example".to_owned()],
            erased: vec![Arc::new(self.erased.clone())],
            creation_erased: Vec::new(),
        }
    }

    pub fn writer(&self, plugin: &str) -> DirectoryWriter {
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
    pub async fn switch(&self, id: &str, enabled: bool) {
        let source = declared().sources.into_iter().find(|s| s.id == id).unwrap();
        self.switch_with(id, enabled, &source.statement_version())
            .await;
    }

    pub async fn switch_with(&self, id: &str, enabled: bool, statement: &str) {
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
}
