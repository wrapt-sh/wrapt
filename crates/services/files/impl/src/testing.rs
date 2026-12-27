//! Test helpers (feature `testing`): a Garage-backed [`S3Store`] from the `WRAPT_TEST_S3_*`
//! variables with a random bucket prefix, and the in-memory store.
//!
//! When the variables are unset the Garage tests skip with a message, unless the `CI`
//! environment variable is set, where they panic (a CI job without Garage must not pass green).

#![allow(clippy::print_stderr, clippy::expect_used, clippy::unwrap_used)]

use std::sync::Arc;

use wrapt_config::Secret;

pub use crate::store::memory::{HookPoint, MemoryStore};
use crate::{BucketSetup, LocalConfig, LocalDiskStore, ObjectStore, S3Config, S3Store};

/// The Garage endpoint and key of this machine's test store.
#[derive(Debug, Clone)]
pub struct GarageEnv {
    /// `WRAPT_TEST_S3_ENDPOINT`.
    pub endpoint: String,
    /// `WRAPT_TEST_S3_REGION`, `garage` when unset.
    pub region: String,
    /// `WRAPT_TEST_S3_ACCESS_KEY`.
    pub access_key: String,
    /// `WRAPT_TEST_S3_SECRET_KEY`.
    pub secret_key: String,
}

impl GarageEnv {
    /// Reads the variables; `None` when any of endpoint or keys is unset.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let get = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        Some(Self {
            endpoint: get("WRAPT_TEST_S3_ENDPOINT")?,
            region: get("WRAPT_TEST_S3_REGION").unwrap_or_else(|| "garage".to_owned()),
            access_key: get("WRAPT_TEST_S3_ACCESS_KEY")?,
            secret_key: get("WRAPT_TEST_S3_SECRET_KEY")?,
        })
    }

    /// The store configuration for these variables; `public_endpoint` overrides the endpoint
    /// presigned URLs name.
    #[must_use]
    pub fn config(&self, public_endpoint: Option<&str>) -> S3Config {
        S3Config {
            endpoint: self.endpoint.clone(),
            public_endpoint: public_endpoint.map(ToOwned::to_owned),
            region: self.region.clone(),
            force_path_style: true,
            operation_timeout_s: 30,
            access_key_id: Some(Secret::new(self.access_key.clone())),
            secret_access_key: Some(Secret::new(self.secret_key.clone())),
        }
    }
}

/// A Garage store for one test: its buckets all start with `prefix` (`t<12 hex>`).
#[derive(Debug, Clone)]
pub struct GarageStore {
    /// The store.
    pub store: Arc<S3Store>,
    /// The endpoint the store calls.
    pub env: GarageEnv,
    /// The random bucket prefix.
    pub prefix: String,
}

impl GarageStore {
    /// Connects to Garage, or returns `None` after printing why the test is skipped. Panics
    /// when the variables are unset and `CI` is set.
    pub async fn connect() -> Option<Self> {
        Self::connect_with(None).await
    }

    /// As [`GarageStore::connect`], with a different endpoint for presigned URLs.
    pub async fn connect_with(public_endpoint: Option<&str>) -> Option<Self> {
        let Some(env) = GarageEnv::from_env() else {
            assert!(
                std::env::var_os("CI").is_none(),
                "WRAPT_TEST_S3_* is not set but CI is: the Garage tests must run in CI"
            );
            eprintln!("skipping: WRAPT_TEST_S3_ENDPOINT/_ACCESS_KEY/_SECRET_KEY are not set");
            return None;
        };
        let store = Arc::new(S3Store::new(&env.config(public_endpoint)));
        // The tail of a UUIDv7 is random; its head is the clock.
        let random = uuid::Uuid::now_v7().simple().to_string();
        let prefix = format!("t{}", &random[random.len() - 12..]);
        Some(Self { store, env, prefix })
    }

    /// Creates the bucket `<prefix>-<name>` (with CORS and lifecycle for `http://app.example`)
    /// and returns its name.
    pub async fn bucket(&self, name: &str) -> String {
        let bucket = format!("{}-{name}", self.prefix);
        self.store
            .ensure_bucket(&bucket, &Self::default_setup())
            .await
            .expect("create the test bucket");
        bucket
    }

    /// The bucket setup the tests use.
    #[must_use]
    pub fn default_setup() -> BucketSetup {
        BucketSetup {
            cors_origin: "http://app.example".to_owned(),
            abort_incomplete_after_days: 7,
            staging_expire_after_days: 1,
        }
    }
}

/// The blob origin and app origin the local fixtures use.
pub const LOCAL_BLOB_ORIGIN: &str = "http://127.0.0.1:8090";
/// The app origin the local fixtures answer CORS for.
pub const LOCAL_APP_ORIGIN: &str = "http://app.example";

/// A [`LocalDiskStore`] over a temporary directory, with one unique bucket.
#[derive(Debug)]
pub struct LocalStoreFixture {
    /// The directory; removed when the fixture drops.
    pub dir: tempfile::TempDir,
    /// The store.
    pub store: Arc<LocalDiskStore>,
    /// A unique bucket name (not yet created: writes create it lazily).
    pub bucket: String,
}

impl LocalStoreFixture {
    /// A fresh store in a fresh directory.
    #[must_use]
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("create a temp dir");
        let store = Arc::new(Self::open_at(dir.path()));
        let random = uuid::Uuid::now_v7().simple().to_string();
        let bucket = format!("t{}-files", &random[random.len() - 12..]);
        Self { dir, store, bucket }
    }

    /// The configuration for a store at `dir`.
    #[must_use]
    pub fn config_at(dir: &std::path::Path) -> LocalConfig {
        LocalConfig {
            dir: dir.to_string_lossy().into_owned(),
            blob_listen: "127.0.0.1:8090".parse().expect("address"),
            blob_origin: LOCAL_BLOB_ORIGIN.to_owned(),
            signing_key: None,
        }
    }

    /// Opens a store over `dir` (a second instance over the same directory shares its key).
    #[must_use]
    pub fn open_at(dir: &std::path::Path) -> LocalDiskStore {
        LocalDiskStore::open(&Self::config_at(dir), LOCAL_APP_ORIGIN).expect("open the store")
    }

    /// Opens another store over this fixture's directory (a restart).
    #[must_use]
    pub fn reopen(&self) -> LocalDiskStore {
        Self::open_at(self.dir.path())
    }
}

impl Default for LocalStoreFixture {
    fn default() -> Self {
        Self::new()
    }
}
