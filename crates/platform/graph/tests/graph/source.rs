//! `RegistrySource` over the widgets fixture (plan T16). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use futures_core::stream::BoxStream;
use futures_util::StreamExt;
use sqlx::{FromRow, PgPool, query};
use support::write::{new_widget, restricted};
use support::{GraphDb, graph_db, widgets_tx};
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_core::refs::{ChildKey, HumanKey, Prefix};
use wrapt_core::time::Timestamp;
use wrapt_graph::{
    Acl, EntityKey, EntityMeta, EntityMetaPatch, EntityState, GraphError, NewChild, NewEntity,
    RegistrySource, Visibility,
};

/// The widgets module's registry source: its own table joined with what the graph holds.
struct Widgets {
    pool: PgPool,
}

#[derive(Debug, FromRow)]
struct Row {
    id: Uuid,
    prefix: String,
    number: Option<i64>,
    parent_number: Option<i64>,
    child_kind: Option<String>,
    child_number: Option<i64>,
    title: String,
    chip_state: Option<String>,
    visibility: String,
    acl_principals: Vec<Uuid>,
    data_class: Option<String>,
    state: String,
    updated_at: Timestamp,
}

fn bad(what: &str) -> GraphError {
    GraphError::Registry(format!("inconsistent {what}"))
}

impl Row {
    fn meta(self) -> Result<EntityMeta, GraphError> {
        let prefix = Prefix::try_new(&self.prefix).map_err(|_| bad("prefix"))?;
        let number = |n: i64| u64::try_from(n).map_err(|_| bad("number"));
        let key = match (self.number, self.parent_number) {
            (Some(n), None) => {
                EntityKey::Key(HumanKey::new(prefix, number(n)?).map_err(|_| bad("key"))?)
            }
            (None, Some(p)) => EntityKey::Child {
                parent: HumanKey::new(prefix, number(p)?).map_err(|_| bad("key"))?,
                child: ChildKey::new(
                    self.child_kind
                        .as_deref()
                        .ok_or_else(|| bad("child kind"))?,
                    number(self.child_number.ok_or_else(|| bad("child number"))?)?,
                )
                .map_err(|_| bad("child key"))?,
            },
            _ => return Err(bad("key")),
        };
        Ok(EntityMeta {
            id: self.id,
            key,
            title: self.title,
            chip_state: self.chip_state,
            acl: Acl {
                visibility: Visibility::parse(&self.visibility).ok_or_else(|| bad("visibility"))?,
                principals: self.acl_principals,
                data_class: self.data_class.map(|c| c.parse().unwrap()),
            },
            state: EntityState::parse(&self.state).ok_or_else(|| bad("state"))?,
            updated_at: self.updated_at,
        })
    }
}

/// Keyed widgets, then the children of widgets, each oldest change first.
const KEYED: &str = "SELECT e.id, e.prefix, e.number, NULL::bigint AS parent_number, \
    e.child_kind, e.child_number, e.title, e.chip_state, e.visibility, e.acl_principals, \
    e.data_class, e.state, e.updated_at \
    FROM fx_widgets.widget w JOIN graph.entity e ON e.id = w.id \
    WHERE ($1::timestamptz IS NULL OR e.updated_at > $1) ORDER BY e.updated_at, e.id";
const CHILDREN: &str = "SELECT e.id, e.prefix, NULL::bigint AS number, p.number AS parent_number, \
    e.child_kind, e.child_number, e.title, e.chip_state, e.visibility, e.acl_principals, \
    e.data_class, e.state, e.updated_at \
    FROM fx_widgets.widget w JOIN graph.entity p ON p.id = w.id \
    JOIN graph.entity e ON e.parent_id = p.id \
    WHERE ($1::timestamptz IS NULL OR e.updated_at > $1) ORDER BY e.updated_at, e.id";

impl RegistrySource for Widgets {
    fn module(&self) -> &str {
        "widgets"
    }

    fn registry_rows(
        &self,
        since: Option<Timestamp>,
    ) -> BoxStream<'_, Result<EntityMeta, GraphError>> {
        let keyed = sqlx::query_as::<_, Row>(KEYED)
            .bind(since)
            .fetch(&self.pool);
        let children = sqlx::query_as::<_, Row>(CHILDREN)
            .bind(since)
            .fetch(&self.pool);
        keyed
            .chain(children)
            .map(|r| r.map_err(GraphError::from).and_then(Row::meta))
            .boxed()
    }
}

/// Registers a widget in the registry and in the module's own table.
async fn module_widget(g: &GraphDb, title: &str, acl: Acl) -> Uuid {
    let mut tx = widgets_tx(g, "alice").await;
    let id = Uuid::now_v7();
    g.graph
        .register_entity(
            &mut tx,
            NewEntity {
                id,
                acl,
                ..new_widget(title)
            },
        )
        .await
        .unwrap();
    query("INSERT INTO fx_widgets.widget (id, title) VALUES ($1, $2)")
        .bind(id)
        .bind(title)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    id
}

async fn collect(source: &dyn RegistrySource, since: Option<Timestamp>) -> Vec<EntityMeta> {
    source
        .registry_rows(since)
        .map(|r| r.unwrap())
        .collect()
        .await
}

#[tokio::test]
async fn the_source_streams_the_module_entities_with_their_registry_columns() {
    let g = graph_db().await;
    let owner = Uuid::from_u128(3);
    let a = module_widget(&g, "First widget", Acl::org()).await;
    let b = module_widget(
        &g,
        "Second widget",
        restricted(&[owner], Some(DataClass::CrmPii)),
    )
    .await;
    // a child and an archived widget; a graph entity that is not a widget row stays out
    {
        let mut tx = widgets_tx(&g, "alice").await;
        g.graph
            .register_child(
                &mut tx,
                NewChild {
                    id: Uuid::now_v7(),
                    parent: a,
                    kind: "part".into(),
                    title: "Bolt".into(),
                    chip_state: Some("new".into()),
                    acl: Acl::org(),
                },
            )
            .await
            .unwrap();
        g.graph.archive(&mut tx, b).await.unwrap();
        g.graph
            .update_entity(
                &mut tx,
                a,
                EntityMetaPatch {
                    chip_state: Some(Some("open".into())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    support::write::gadget(&g, "Not a widget").await;

    let source = Widgets {
        pool: g.test.admin().clone(),
    };
    assert_eq!(source.module(), "widgets");
    let rows = collect(&source, None).await;
    assert_eq!(rows.len(), 3, "{rows:#?}");

    let by_id = |id: Uuid| rows.iter().find(|m| m.id == id).unwrap();
    let first = by_id(a);
    assert_eq!(first.key, EntityKey::Key("WG-1".parse().unwrap()));
    assert_eq!(first.title, "First widget");
    assert_eq!(first.chip_state.as_deref(), Some("open"));
    assert_eq!(first.acl, Acl::org());
    assert_eq!(first.state, EntityState::Active);

    let second = by_id(b);
    assert_eq!(second.key, EntityKey::Key("WG-2".parse().unwrap()));
    assert_eq!(second.state, EntityState::Archived);
    assert_eq!(second.acl, restricted(&[owner], Some(DataClass::CrmPii)));

    let child = rows
        .iter()
        .find(|m| matches!(m.key, EntityKey::Child { .. }))
        .unwrap();
    assert_eq!(
        child.key,
        EntityKey::Child {
            parent: "WG-1".parse().unwrap(),
            child: ChildKey::new("part", 1).unwrap()
        }
    );
    assert_eq!(child.chip_state.as_deref(), Some("new"));
}

#[tokio::test]
async fn since_limits_the_stream_to_later_changes() {
    let g = graph_db().await;
    let old = module_widget(&g, "Old", Acl::org()).await;
    let cutoff: Timestamp = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(g.test.admin())
        .await
        .unwrap();
    let new = module_widget(&g, "New", Acl::org()).await;
    let source = Widgets {
        pool: g.test.admin().clone(),
    };
    let all = collect(&source, None).await;
    assert_eq!(all.len(), 2);
    let later: Vec<Uuid> = collect(&source, Some(cutoff))
        .await
        .iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(later, vec![new]);
    assert!(!later.contains(&old));
    // oldest change first, so a consumer can resume from the last `updated_at` it saw
    assert!(all[0].updated_at <= all[1].updated_at);
}
