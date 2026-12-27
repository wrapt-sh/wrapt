//! The product module's graph registration (plan DT6 D9): dashboards are ADR-0008 external
//! entities `dashboard:<slug>`, so notes attach to them and chips resolve. The analytics module
//! registers the `MET` prefix under the graph module name `product` too (schema `analytics`);
//! the registry keys on schema, so a second `ModuleGraph` with this schema is accepted.

use uuid::Uuid;
use wrapt_core::refs::ExternalRef;
use wrapt_db::Tx;
use wrapt_graph::{Acl, EntityMetaPatch, Graph, ModuleGraph, NamespaceSpec, NewExternal};
use wrapt_product_api::{DASHBOARD_NAMESPACE, MODULE, ProductError};

use crate::SCHEMA;
use crate::service::unavailable;

/// The module's graph registration: the external namespace `dashboard`.
#[must_use]
pub fn module_graph() -> ModuleGraph {
    ModuleGraph {
        schema: SCHEMA,
        module: MODULE,
        prefixes: &[],
        namespaces: &[NamespaceSpec {
            namespace: DASHBOARD_NAMESPACE,
            entity_type: "dashboard",
            route: "/product?dashboard={id}",
        }],
        link_kinds: &[],
    }
}

/// Registers the entity `dashboard:<slug>` with the dashboard's id and name.
pub(crate) async fn register(
    graph: &Graph,
    tx: &mut Tx,
    id: Uuid,
    slug: &str,
    name: &str,
    project_id: Option<Uuid>,
) -> Result<(), ProductError> {
    let external = ExternalRef::new(DASHBOARD_NAMESPACE, slug).map_err(unavailable)?;
    graph
        .register_external_in_project(
            tx,
            NewExternal {
                id,
                external,
                title: name.to_owned(),
                chip_state: None,
                acl: Acl::org(),
            },
            project_id,
        )
        .await
        .map_err(unavailable)
}

/// Sets the entity's title to the dashboard's new name.
pub(crate) async fn rename(
    graph: &Graph,
    tx: &mut Tx,
    id: Uuid,
    name: &str,
) -> Result<(), ProductError> {
    graph
        .update_entity(
            tx,
            id,
            EntityMetaPatch {
                title: Some(name.to_owned()),
                ..EntityMetaPatch::default()
            },
        )
        .await
        .map_err(unavailable)
}

/// Archives the entity.
pub(crate) async fn archive(graph: &Graph, tx: &mut Tx, id: Uuid) -> Result<(), ProductError> {
    graph.archive(tx, id).await.map_err(unavailable)
}
