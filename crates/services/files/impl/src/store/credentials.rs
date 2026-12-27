//! The S3 store's credentials: static keys (Garage in development) or the AWS default chain
//! (EKS Pod Identity in production, ADR-0093), behind one cache that every call and every
//! presign reads. The clients keep no identity cache of their own, so a presigned URL is always
//! signed with the credentials whose expiry capped its lifetime, or with fresher ones.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use aws_config::default_provider::credentials::DefaultCredentialsChain;
use aws_config::provider_config::ProviderConfig;
use aws_credential_types::provider::error::CredentialsError;
use aws_credential_types::provider::{self, ProvideCredentials, SharedCredentialsProvider};
use aws_sdk_s3::config::{Credentials, Region, SharedHttpClient};
use tokio::sync::{Mutex, OnceCell};
use wrapt_core::time::{Clock as _, SystemClock};

use crate::config::{CredentialsMode, S3Config};

/// Credentials closer than this to their expiry are fetched again.
const REFRESH_BEFORE: Duration = Duration::from_secs(300);

/// The store's credentials provider, cheap to clone.
#[derive(Clone)]
pub(crate) struct StoreCredentials(Arc<Inner>);

struct Inner {
    source: Source,
    cached: Mutex<Option<Credentials>>,
}

enum Source {
    Static(Credentials),
    /// Built on first use: the chain's constructor is async and `S3Store::new` makes no call.
    Chain {
        provider: OnceCell<SharedCredentialsProvider>,
        region: Region,
        http: Option<SharedHttpClient>,
    },
}

impl fmt::Debug for StoreCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoreCredentials")
            .field("mode", &self.mode())
            .finish_non_exhaustive()
    }
}

impl StoreCredentials {
    /// The credentials `cfg` selects. A half-set key pair falls back to the default chain here;
    /// configuration validation (`FilesConfig::check`) rejects it before the store is built.
    pub(crate) fn new(cfg: &S3Config, http: SharedHttpClient) -> Self {
        let source = match (
            cfg.credentials_mode(),
            &cfg.access_key_id,
            &cfg.secret_access_key,
        ) {
            (Ok(CredentialsMode::Static), Some(key), Some(secret)) => Source::Static(
                Credentials::new(key.expose(), secret.expose(), None, None, "wrapt-files"),
            ),
            _ => Source::Chain {
                provider: OnceCell::new(),
                region: Region::new(cfg.region.clone()),
                http: Some(http),
            },
        };
        Self::from_source(source)
    }

    /// Credentials from `provider` instead of the default chain, for tests.
    #[cfg(test)]
    pub(crate) fn from_provider(provider: impl ProvideCredentials + 'static) -> Self {
        Self::from_source(Source::Chain {
            provider: OnceCell::new_with(Some(SharedCredentialsProvider::new(provider))),
            region: Region::new("test"),
            http: None,
        })
    }

    fn from_source(source: Source) -> Self {
        Self(Arc::new(Inner {
            source,
            cached: Mutex::new(None),
        }))
    }

    /// Which source these credentials come from.
    pub(crate) fn mode(&self) -> CredentialsMode {
        match self.0.source {
            Source::Static(_) => CredentialsMode::Static,
            Source::Chain { .. } => CredentialsMode::DefaultChain,
        }
    }

    /// The cached credentials, fetched again when they are within [`REFRESH_BEFORE`] of `now`.
    pub(crate) async fn current(&self, now: SystemTime) -> provider::Result {
        let (provider, region, http) = match &self.0.source {
            Source::Static(credentials) => return Ok(credentials.clone()),
            Source::Chain {
                provider,
                region,
                http,
            } => (provider, region, http),
        };
        let mut cached = self.0.cached.lock().await;
        if let Some(credentials) = cached.as_ref()
            && fresh(credentials, now)
        {
            return Ok(credentials.clone());
        }
        let provider = provider
            .get_or_try_init(|| async {
                let http = http.clone().ok_or_else(|| {
                    CredentialsError::provider_error("no HTTP client for the default chain")
                })?;
                let chain = DefaultCredentialsChain::builder()
                    .region(region.clone())
                    .configure(ProviderConfig::without_region().with_http_client(http))
                    .build()
                    .await;
                Ok::<_, CredentialsError>(SharedCredentialsProvider::new(chain))
            })
            .await?;
        let credentials = provider.provide_credentials().await?;
        *cached = Some(credentials.clone());
        Ok(credentials)
    }
}

impl ProvideCredentials for StoreCredentials {
    fn provide_credentials<'a>(&'a self) -> provider::future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        provider::future::ProvideCredentials::new(self.current(wall_clock()))
    }
}

/// AWS states expiry in wall-clock time, so freshness and presign caps compare against it, not a
/// test clock from `Ctx`.
pub(crate) fn wall_clock() -> SystemTime {
    SystemTime::from(SystemClock.now().as_jiff())
}

fn fresh(credentials: &Credentials, now: SystemTime) -> bool {
    credentials
        .expiry()
        .is_none_or(|expiry| expiry > now + REFRESH_BEFORE)
}

/// `ttl`, shortened so a URL signed at `start` expires no later than the credentials that sign
/// it, in whole seconds as `X-Amz-Expires` counts. `None` when less than a second is left.
pub(crate) fn cap_ttl(
    ttl: Duration,
    start: SystemTime,
    expiry: Option<SystemTime>,
) -> Option<Duration> {
    let Some(expiry) = expiry else {
        return Some(ttl);
    };
    let left = expiry.duration_since(start).ok()?.as_secs();
    (left > 0).then(|| ttl.min(Duration::from_secs(left)))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::sync::atomic::{AtomicU32, Ordering};

    use wrapt_config::Secret;

    use super::*;

    fn s3(keys: Option<(&str, &str)>) -> S3Config {
        S3Config {
            endpoint: "http://127.0.0.1:3900".to_owned(),
            public_endpoint: None,
            region: "garage".to_owned(),
            force_path_style: true,
            operation_timeout_s: 30,
            access_key_id: keys.map(|(k, _)| Secret::new(k)),
            secret_access_key: keys.map(|(_, s)| Secret::new(s)),
        }
    }

    fn http() -> SharedHttpClient {
        aws_smithy_http_client::Builder::new()
            .tls_provider(aws_smithy_http_client::tls::Provider::Rustls(
                aws_smithy_http_client::tls::rustls_provider::CryptoMode::Ring,
            ))
            .build_https()
    }

    /// Hands out numbered credentials that expire `lifetime` after the fixed clock below.
    #[derive(Debug)]
    struct Expiring {
        lifetime: Duration,
        calls: Arc<AtomicU32>,
    }

    impl ProvideCredentials for Expiring {
        fn provide_credentials<'a>(&'a self) -> provider::future::ProvideCredentials<'a>
        where
            Self: 'a,
        {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            provider::future::ProvideCredentials::ready(Ok(Credentials::new(
                format!("ASIATEST{n}"),
                "secret",
                Some("session".to_owned()),
                Some(T0 + self.lifetime),
                "test",
            )))
        }
    }

    const T0: SystemTime = SystemTime::UNIX_EPOCH;

    #[tokio::test]
    async fn static_keys_are_used_as_given_without_expiry() {
        let credentials = StoreCredentials::new(&s3(Some(("GK0example", "fictional"))), http());
        assert_eq!(credentials.mode(), CredentialsMode::Static);
        let c = credentials.current(T0).await.unwrap();
        assert_eq!(c.access_key_id(), "GK0example");
        assert!(c.session_token().is_none() && c.expiry().is_none());
    }

    #[test]
    fn no_keys_select_the_default_chain() {
        let credentials = StoreCredentials::new(&s3(None), http());
        assert_eq!(credentials.mode(), CredentialsMode::DefaultChain);
        let credentials = StoreCredentials::new(&s3(Some(("", ""))), http());
        assert_eq!(credentials.mode(), CredentialsMode::DefaultChain);
    }

    #[tokio::test]
    async fn temporary_credentials_are_cached_until_close_to_expiry() {
        let calls = Arc::new(AtomicU32::new(0));
        let credentials = StoreCredentials::from_provider(Expiring {
            lifetime: Duration::from_secs(3600),
            calls: calls.clone(),
        });
        let first = credentials.current(T0).await.unwrap();
        let again = credentials
            .current(T0 + Duration::from_secs(3000))
            .await
            .unwrap();
        assert_eq!(first.access_key_id(), again.access_key_id());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let refreshed = credentials
            .current(T0 + Duration::from_secs(3400))
            .await
            .unwrap();
        assert_ne!(first.access_key_id(), refreshed.access_key_id());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn the_ttl_is_capped_at_the_remaining_credential_lifetime() {
        let hour = Duration::from_secs(3600);
        assert_eq!(cap_ttl(hour, T0, None), Some(hour));
        assert_eq!(cap_ttl(hour, T0, Some(T0 + 2 * hour)), Some(hour));
        assert_eq!(
            cap_ttl(hour, T0, Some(T0 + Duration::from_millis(600_900))),
            Some(Duration::from_secs(600))
        );
        assert_eq!(
            cap_ttl(hour, T0, Some(T0 + Duration::from_millis(900))),
            None
        );
        assert_eq!(cap_ttl(hour, T0 + hour, Some(T0)), None);
    }
}
