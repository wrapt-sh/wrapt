//! The Revenue archive adapter over the files store (DT7c D8, task D6): objects written through
//! the `RawArchive` seam land in the bucket `<prefix>-revenue-raw` and come back, in the memory
//! store always and against Garage when the test environment has it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use wrapt_app::StoreRawArchive;
use wrapt_files::ObjectStore;
use wrapt_files::store::memory::MemoryStore;
use wrapt_files::testing::GarageStore;
use wrapt_revenue::{ArchiveError, RawArchive};

async fn round_trip(store: Arc<dyn ObjectStore>, bucket: &str, create: bool) {
    let archive = StoreRawArchive::new(store.clone(), bucket, create);
    let key = "stripe/toucan/2026/10/20/13/customers-0192.ndjson.zst";
    let other = "stripe/toucan/2026/10/20/14/invoices-0193.ndjson.zst";
    let elsewhere = "stripe/other/2026/10/20/13/customers-0194.ndjson.zst";
    assert_eq!(archive.get(key).await.unwrap_err(), ArchiveError::NotFound);
    archive.put(key, b"first".to_vec()).await.unwrap();
    archive.put(other, b"second".to_vec()).await.unwrap();
    archive.put(elsewhere, b"third".to_vec()).await.unwrap();
    assert_eq!(archive.get(key).await.unwrap(), b"first");
    assert_eq!(
        archive.list("stripe/toucan/").await.unwrap(),
        [key.to_owned(), other.to_owned()]
    );
    // A key is overwritten by the same name (an interrupted flush writes it again).
    archive.put(key, b"again".to_vec()).await.unwrap();
    assert_eq!(archive.get(key).await.unwrap(), b"again");
    // The objects are in the named bucket of the store and nowhere else.
    assert_eq!(store.list_keys(bucket, "stripe/").await.unwrap().len(), 3);
}

#[tokio::test]
async fn the_archive_writes_to_its_bucket_in_the_memory_store() {
    round_trip(Arc::new(MemoryStore::new()), "wrapt-revenue-raw", false).await;
}

#[tokio::test]
async fn the_archive_creates_its_bucket_in_garage_when_asked() {
    let Some(garage) = GarageStore::connect().await else {
        return;
    };
    let bucket = format!("{}-revenue-raw", garage.prefix);
    round_trip(garage.store.clone(), &bucket, true).await;
}
