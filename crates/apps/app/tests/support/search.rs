//! Search test support: an in-memory provider for the widgets fixture (module `widgets`, kind
//! `widget`, prefix `WG`, the `widgets.widget.created` event) and the adapter that registers it
//! through `search_provider_with`, as a module's adapter registers its provider.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_graph::{Acl, NewEntity, Visibility};
use wrapt_search_api::{
    DocAcl, EntityDocs, ProviderError, SearchDoc, SearchProvider, Visibility as DocVisibility,
};

use wrapt_core::refs::Prefix;
use wrapt_db::Schema;
use wrapt_events::{Emitter, EventSpec, ModuleEvents};
use wrapt_graph::{ModuleGraph, PrefixSpec};

use super::{
    Adapter, EmptySource, GADGET_UPDATED, GADGETS, GD, MAYA, TestApp, WG, WIDGET_CREATED, WIDGETS,
    WidgetCreated, session_cx,
};

/// What the provider knows about one widget.
#[derive(Clone)]
struct Entry {
    reference: Ref,
    docs: Vec<SearchDoc>,
}

/// A fixture module's search provider; the test puts entities in. `WidgetsSearch` (module
/// `widgets`, kind `widget`) is the one most tests use. The MCP tests need entities a scoped
/// token can read, and scopes name only the platform's modules, so `FixtureSearch::activity()` and
/// `FixtureSearch::metering()` serve the same fixture schemas under the module names `activity` and `metering`
/// (see [`activity_widgets`] and [`metering_gadgets`]); `FixtureSearch::gadgets()` is the second plain
/// kind.
pub struct FixtureSearch {
    module: &'static str,
    kinds: &'static [&'static str],
    prefixes: &'static [&'static str],
    triggers: &'static [&'static str],
    schema: Schema,
    prefix: Prefix,
    state: Mutex<BTreeMap<Uuid, Entry>>,
}

pub type WidgetsSearch = FixtureSearch;

pub const ACTIVITY_WIDGET_CREATED: &str = "activity.widget.created";
pub const METERING_GADGET_UPDATED: &str = "metering.gadget.updated";

impl FixtureSearch {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::build(
            "widgets",
            &["widget"],
            &["WG"],
            &[WIDGET_CREATED],
            WIDGETS,
            WG,
        ))
    }

    pub fn gadgets() -> Arc<Self> {
        Arc::new(Self::build(
            "gadgets",
            &["gadget"],
            &["GD"],
            &[GADGET_UPDATED],
            GADGETS,
            GD,
        ))
    }

    /// Widgets that belong to the platform module `activity`.
    pub fn activity() -> Arc<Self> {
        Arc::new(Self::build(
            "activity",
            &["widget"],
            &["WG"],
            &[ACTIVITY_WIDGET_CREATED],
            WIDGETS,
            WG,
        ))
    }

    /// Gadgets that belong to the platform module `metering`.
    pub fn metering() -> Arc<Self> {
        Arc::new(Self::build(
            "metering",
            &["gadget"],
            &["GD"],
            &[METERING_GADGET_UPDATED],
            GADGETS,
            GD,
        ))
    }

    fn build(
        module: &'static str,
        kinds: &'static [&'static str],
        prefixes: &'static [&'static str],
        triggers: &'static [&'static str],
        schema: Schema,
        prefix: Prefix,
    ) -> Self {
        Self {
            module,
            kinds,
            prefixes,
            triggers,
            schema,
            prefix,
            state: Mutex::default(),
        }
    }
}

/// An adapter that registers `provider` the way `src/modules/<m>.rs` registers its own.
pub fn search_adapter(provider: Arc<FixtureSearch>) -> Adapter {
    Box::new(move |app: &mut wrapt_app::AppBuilder| {
        app.search_provider_with(move |_db| provider as Arc<dyn SearchProvider>);
    })
}

#[async_trait]
impl SearchProvider for WidgetsSearch {
    fn module(&self) -> &'static str {
        self.module
    }

    fn kinds(&self) -> &'static [&'static str] {
        self.kinds
    }

    fn prefixes(&self) -> &'static [&'static str] {
        self.prefixes
    }

    fn triggers(&self) -> &'static [&'static str] {
        self.triggers
    }

    async fn documents(
        &self,
        _cx: &Ctx,
        entity_id: Uuid,
    ) -> Result<Option<EntityDocs>, ProviderError> {
        let entry = self.state.lock().unwrap().get(&entity_id).cloned();
        Ok(entry.map(|e| EntityDocs {
            reference: e.reference,
            kind: self.kinds[0].to_owned(),
            source_version: 1,
            updated_at: "2026-10-20T10:00:00Z".parse::<Timestamp>().unwrap(),
            docs: e.docs,
        }))
    }

    async fn list_ids(
        &self,
        _cx: &Ctx,
        kind: &str,
        after: Option<Uuid>,
        limit: u32,
    ) -> Result<Vec<Uuid>, ProviderError> {
        if kind != self.kinds[0] {
            return Ok(Vec::new());
        }
        Ok(self
            .state
            .lock()
            .unwrap()
            .keys()
            .filter(|id| after.is_none_or(|a| **id > a))
            .take(limit as usize)
            .copied()
            .collect())
    }
}

fn doc_acl(acl: &Acl) -> DocAcl {
    DocAcl {
        visibility: match acl.visibility {
            Visibility::Org => DocVisibility::Org,
            Visibility::Restricted => DocVisibility::Restricted,
        },
        principals: acl.principals.clone(),
        data_classes: acl.data_class.into_iter().collect(),
    }
}

/// Registers a widget in the graph, gives `provider` its document and emits its trigger event
/// (`widgets.widget.created` for the plain widgets), all in one transaction of the provider's
/// fixture schema. The index is current after `wrapt_testkit::events::drain`.
pub async fn create_widget(
    t: &TestApp,
    provider: &FixtureSearch,
    title: &str,
    acl: Acl,
) -> (Uuid, Ref) {
    create_widget_docs(t, provider, title, acl, |doc_acl| {
        vec![SearchDoc::main(title, doc_acl)]
    })
    .await
}

/// Like [`create_widget`], with the documents `docs` builds from the entity's access columns.
pub async fn create_widget_docs(
    t: &TestApp,
    provider: &FixtureSearch,
    title: &str,
    acl: Acl,
    docs: impl FnOnce(DocAcl) -> Vec<SearchDoc>,
) -> (Uuid, Ref) {
    let cx = session_cx(t, MAYA, wrapt_core::principal::Role::Admin, 0);
    let id = Uuid::now_v7();
    let mut tx = Tx::begin(t.test.db(), provider.schema.clone(), &cx)
        .await
        .unwrap();
    let key = t
        .app
        .platform
        .graph
        .register_entity(
            &mut tx,
            NewEntity {
                id,
                prefix: provider.prefix,
                title: title.to_owned(),
                chip_state: None,
                acl: acl.clone(),
            },
        )
        .await
        .unwrap();
    let reference = Ref::Key(wrapt_core::refs::KeyRef {
        key,
        child: None,
        anchor: None,
    });
    provider.state.lock().unwrap().insert(
        id,
        Entry {
            reference: reference.clone(),
            docs: docs(doc_acl(&acl)),
        },
    );
    let draft = EventDraft::new(
        provider.triggers[0],
        Subject {
            reference: reference.clone(),
            id,
            version: Some(wrapt_core::Version::try_from(1).unwrap()),
        },
        &WidgetCreated {
            title: title.to_owned(),
        },
        AclSnapshot::org(),
    )
    .unwrap();
    t.app.platform.events.emit(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
    (id, reference)
}

/// The fixture widgets as the platform module `activity`: graph, events (`activity.widget.created`)
/// and the registry source. Register `FixtureSearch::activity()` beside it with [`search_adapter`].
pub fn activity_widgets() -> Adapter {
    Box::new(|app: &mut wrapt_app::AppBuilder| {
        app.module("activity", WIDGETS)
            .migrations(wrapt_fixture_widgets::migrator_spec())
            .graph(ModuleGraph {
                schema: WIDGETS,
                module: "activity",
                prefixes: &[PrefixSpec {
                    prefix: WG,
                    module: "activity",
                    entity_type: "widget",
                    children: &[],
                    autodetect: false,
                    route: "/activity/{key}",
                    previous_owner: None,
                }],
                namespaces: &[],
                link_kinds: &[],
            })
            .events(ModuleEvents {
                schema: WIDGETS,
                module: "activity",
                emitter: Emitter::Module,
                events: vec![EventSpec::new(ACTIVITY_WIDGET_CREATED).version::<WidgetCreated>(1)],
                describer: None,
            })
            .registry_source(Arc::new(EmptySource("activity")));
    })
}

/// The fixture gadgets as the platform module `metering` (`metering.gadget.updated`).
pub fn metering_gadgets() -> Adapter {
    Box::new(|app: &mut wrapt_app::AppBuilder| {
        app.module("metering", GADGETS)
            .migrations(wrapt_fixture_gadgets::migrator_spec())
            .graph(ModuleGraph {
                schema: GADGETS,
                module: "metering",
                prefixes: &[PrefixSpec {
                    prefix: GD,
                    module: "metering",
                    entity_type: "gadget",
                    children: &[],
                    autodetect: false,
                    route: "/metering/{key}",
                    previous_owner: None,
                }],
                namespaces: &[],
                link_kinds: &[],
            })
            .events(ModuleEvents {
                schema: GADGETS,
                module: "metering",
                emitter: Emitter::Module,
                events: vec![EventSpec::new(METERING_GADGET_UPDATED).version::<WidgetCreated>(1)],
                describer: None,
            })
            .registry_source(Arc::new(EmptySource("metering")));
    })
}

/// A provider that only claims a module, kinds and prefixes and indexes nothing: for the
/// collision report of the build.
pub struct Claim {
    pub module: &'static str,
    pub kinds: &'static [&'static str],
    pub prefixes: &'static [&'static str],
}

#[async_trait]
impl SearchProvider for Claim {
    fn module(&self) -> &'static str {
        self.module
    }

    fn kinds(&self) -> &'static [&'static str] {
        self.kinds
    }

    fn prefixes(&self) -> &'static [&'static str] {
        self.prefixes
    }

    fn triggers(&self) -> &'static [&'static str] {
        &[]
    }

    async fn documents(
        &self,
        _cx: &Ctx,
        _entity_id: Uuid,
    ) -> Result<Option<EntityDocs>, ProviderError> {
        Ok(None)
    }

    async fn list_ids(
        &self,
        _cx: &Ctx,
        _kind: &str,
        _after: Option<Uuid>,
        _limit: u32,
    ) -> Result<Vec<Uuid>, ProviderError> {
        Ok(Vec::new())
    }
}
