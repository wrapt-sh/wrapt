//! Keys `AB-n` and `FF-n` allocate through the graph under the module's role, and the
//! registry source reads the rows back.

use futures_util::TryStreamExt;
use sqlx::Row;
use wrapt_graph::EntityKey;

use crate::support::{AB, FF, Fx};

#[tokio::test]
async fn experiment_and_flag_keys_allocate_sequentially_under_the_module_role() {
    let fx = Fx::new().await;
    let (_, one) = fx.register(AB, "Annual plan first").await;
    let (_, two) = fx.register(AB, "Requirements first").await;
    let (flag_id, flag_one) = fx.register(FF, "pricing-annual-default").await;
    assert_eq!((one, two, flag_one), (1, 2, 1));
    let row = sqlx::query(
        "SELECT module, entity_type, prefix, number, title FROM graph.entity WHERE id = $1",
    )
    .bind(flag_id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("module"), "ab");
    assert_eq!(row.get::<String, _>("entity_type"), "flag");
    assert_eq!(row.get::<String, _>("prefix"), "FF");
    assert_eq!(row.get::<i64, _>("number"), 1);
}

#[tokio::test]
async fn the_registry_source_lists_experiments_and_flags_with_title_and_chip() {
    let fx = Fx::new().await;
    let id = fx.experiment(1).await;
    fx.flag(1, "pricing-annual-default").await.unwrap();
    let source = wrapt_ab::registry_source(fx.test.db().clone());
    assert_eq!(source.module(), "ab");
    let rows: Vec<_> = source.registry_rows(None).try_collect().await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, id);
    assert_eq!(rows[0].title, "Annual plan first");
    assert_eq!(rows[0].chip_state.as_deref(), Some("draft"));
    assert!(matches!(&rows[0].key, EntityKey::Key(k) if k.to_string() == "AB-1"));
    assert_eq!(rows[1].title, "pricing-annual-default");
    assert_eq!(rows[1].chip_state.as_deref(), Some("active"));
    assert!(matches!(&rows[1].key, EntityKey::Key(k) if k.to_string() == "FF-1"));
}
