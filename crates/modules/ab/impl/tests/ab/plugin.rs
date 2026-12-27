//! The A/B Tests plugin purge and fence (PL7): the delete order names every table, a set fence
//! refuses writes, and the purge handler empties the schema and is idempotent.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use wrapt_ab::{AbExternalPurge, AbPluginPurge};
use wrapt_ab_api::{AbError, CreateSdkClient, SdkClientKind};
use wrapt_core::Ctx;
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};
use wrapt_search_api::{SearchError, SearchRequest, SearchResults, SearchService};

use crate::support::{Fx, admin};

#[derive(Default)]
pub(crate) struct FakeSearch {
    purged: Mutex<Vec<String>>,
}

#[async_trait]
impl SearchService for FakeSearch {
    async fn query(&self, _: &Ctx, _: SearchRequest) -> Result<SearchResults, SearchError> {
        Err(SearchError::Internal(String::new()))
    }

    async fn purge_module(&self, _: &Ctx, module: &str) -> Result<u64, SearchError> {
        self.purged.lock().unwrap().push(module.to_owned());
        Ok(1)
    }
}

pub(crate) struct FakeExternal {
    configured: bool,
    pub(crate) calls: Mutex<Vec<&'static str>>,
}

#[async_trait]
impl AbExternalPurge for FakeExternal {
    fn clickhouse_configured(&self) -> bool {
        self.configured
    }
    async fn purge_clickhouse(&self) -> Result<(), PurgeFailure> {
        self.calls.lock().unwrap().push("clickhouse");
        Ok(())
    }
    async fn purge_payload_objects(&self) -> Result<(), PurgeFailure> {
        self.calls.lock().unwrap().push("objects");
        Ok(())
    }
}

pub(crate) fn external(configured: bool) -> Arc<FakeExternal> {
    Arc::new(FakeExternal {
        configured,
        calls: Mutex::new(Vec::new()),
    })
}

pub(crate) async fn purge(
    fx: &Fx,
    ext: &Arc<FakeExternal>,
    search: &Arc<FakeSearch>,
) -> Result<(), PurgeFailure> {
    let handler = AbPluginPurge::new(fx.deps.clone(), search.clone(), ext.clone());
    handler
        .purge(PurgeCtx {
            plugin: "ab-tests",
            cx: &fx.cx(admin(4)),
        })
        .await
}

async fn count(fx: &Fx, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM experiments.{table}"
    )))
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn set_fence(fx: &Fx, on: bool) {
    sqlx::query(if on {
        "UPDATE experiments.purge_fence SET purging_since = now()"
    } else {
        "UPDATE experiments.purge_fence SET purging_since = NULL"
    })
    .execute(fx.test.admin())
    .await
    .unwrap();
}

fn new_client() -> CreateSdkClient {
    CreateSdkClient {
        property: "web-app".into(),
        environment: "production".into(),
        kind: SdkClientKind::Server,
    }
}

#[tokio::test]
async fn the_delete_order_names_every_data_table_of_the_schema() {
    let fx = Fx::new().await;
    let mut tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'experiments' AND table_type = 'BASE TABLE' \
           AND table_name NOT IN ('purge_fence', '_sqlx_migrations')",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let mut ordered: Vec<String> = wrapt_ab::DELETE_ORDER
        .iter()
        .map(|t| (*t).to_owned())
        .collect();
    tables.sort();
    ordered.sort();
    assert_eq!(ordered, tables);
    assert_eq!(ordered.len(), 24);
}

#[tokio::test]
async fn a_set_fence_refuses_writes_and_clearing_it_lets_them_through() {
    let fx = Fx::new().await;
    set_fence(&fx, true).await;
    let refused = fx
        .flags
        .create_sdk_client(&fx.cx(admin(4)), new_client())
        .await;
    assert_eq!(refused.unwrap_err(), AbError::Disabled);
    assert_eq!(count(&fx, "sdk_client").await, 0);
    set_fence(&fx, false).await;
    fx.flags
        .create_sdk_client(&fx.cx(admin(4)), new_client())
        .await
        .unwrap();
    assert_eq!(count(&fx, "sdk_client").await, 1);
}

#[tokio::test]
async fn the_purge_empties_the_schema_keeps_the_fence_and_is_idempotent() {
    let fx = Fx::new().await;
    fx.experiment(1).await;
    fx.flag(1, "new-checkout").await.unwrap();
    fx.flags
        .create_sdk_client(&fx.cx(admin(4)), new_client())
        .await
        .unwrap();
    assert!(count(&fx, "payload").await > 0);
    let (ext, search) = (external(true), Arc::new(FakeSearch::default()));
    purge(&fx, &ext, &search).await.unwrap();
    for table in wrapt_ab::DELETE_ORDER {
        assert_eq!(count(&fx, table).await, 0, "{table}");
    }
    let set: bool =
        sqlx::query_scalar("SELECT purging_since IS NOT NULL FROM experiments.purge_fence")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(set, "the fence stays set until an enable");
    assert_eq!(*ext.calls.lock().unwrap(), ["clickhouse", "objects"]);
    assert_eq!(*search.purged.lock().unwrap(), ["ab"]);
    purge(&fx, &ext, &search).await.unwrap();
}

#[tokio::test]
async fn without_clickhouse_the_purge_always_fails_even_with_no_experiment_row() {
    // The exposure view aggregates Analytics events independently of the Postgres rows, so an
    // empty experiment table proves nothing about ClickHouse.
    let fx = Fx::new().await;
    let (ext, search) = (external(false), Arc::new(FakeSearch::default()));
    let failure = purge(&fx, &ext, &search).await.unwrap_err();
    assert!(failure.0.contains("ClickHouse"), "{failure:?}");
    assert!(ext.calls.lock().unwrap().iter().all(|c| *c != "clickhouse"));
    fx.experiment(1).await;
    let failure = purge(&fx, &ext, &search).await.unwrap_err();
    assert!(failure.0.contains("ClickHouse"), "{failure:?}");
    assert_eq!(count(&fx, "experiment").await, 1, "nothing was deleted");
}

#[tokio::test]
async fn a_fenced_attribute_list_writes_nothing_and_still_answers_the_built_ins() {
    let fx = Fx::new().await;
    set_fence(&fx, true).await;
    let page = fx
        .flags
        .list_attributes(&fx.cx(admin(4)), "web-app")
        .await
        .unwrap();
    assert!(
        !page.items.is_empty(),
        "the built-in list is still answered"
    );
    assert_eq!(count(&fx, "attribute").await, 0, "a fenced list wrote rows");
    set_fence(&fx, false).await;
    fx.flags
        .list_attributes(&fx.cx(admin(4)), "web-app")
        .await
        .unwrap();
    assert!(count(&fx, "attribute").await > 0, "an open list seeds");
}
