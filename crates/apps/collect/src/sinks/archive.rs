//! The S3 archive sink: `aws-sdk-s3` over rustls with the `ring` provider. Credentials are static
//! keys when both are set (Garage in development) and the AWS default chain when neither is (EKS
//! Pod Identity in production, ADR-0093).

use std::time::Duration;

use async_trait::async_trait;
use aws_config::default_provider::credentials::DefaultCredentialsChain;
use aws_config::provider_config::ProviderConfig;
use aws_credential_types::provider::{self, ProvideCredentials};
use aws_sdk_s3::config::{
    BehaviorVersion, Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation,
    SharedCredentialsProvider, SharedHttpClient, timeout::TimeoutConfig,
};
use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::{Client, Config};
use aws_smithy_http_client::tls;
use tokio::sync::OnceCell;

use super::{ArchiveBucket, ArchiveStore, SinkError};
use crate::config::ArchiveConfig;

/// The archive over S3.
#[derive(Debug, Clone)]
pub struct S3ArchiveStore {
    client: Client,
    events_bucket: String,
    pii_bucket: String,
}

/// Where the archive's credentials come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveCredentials {
    /// `access_key_id` and `secret_access_key`.
    Static,
    /// The AWS default credential chain.
    DefaultChain,
}

impl ArchiveCredentials {
    /// Static keys when both are set, the default chain when both are empty.
    ///
    /// # Errors
    /// A message when only one of the two keys is set.
    pub fn of(cfg: &ArchiveConfig) -> Result<Self, String> {
        match (
            cfg.access_key_id.expose().is_empty(),
            cfg.secret_access_key.expose().is_empty(),
        ) {
            (false, false) => Ok(Self::Static),
            (true, true) => Ok(Self::DefaultChain),
            _ => Err(
                "[collect.archive] access_key_id and secret_access_key are set together \
                 or not at all"
                    .to_owned(),
            ),
        }
    }
}

/// Builds the S3 client of `cfg`. Makes no network call. A half-set key pair uses the default
/// chain; `main` rejects it with [`ArchiveCredentials::of`] before this runs.
#[must_use]
pub fn build_client(cfg: &ArchiveConfig, timeout: Duration) -> Client {
    let http = aws_smithy_http_client::Builder::new()
        .tls_provider(tls::Provider::Rustls(
            tls::rustls_provider::CryptoMode::Ring,
        ))
        .build_https();
    let region = Region::new(cfg.region.clone());
    let credentials = credentials_provider(cfg, &region, &http);
    let config = Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .endpoint_url(&cfg.endpoint)
        .region(region)
        .credentials_provider(credentials)
        .force_path_style(cfg.force_path_style)
        .http_client(http)
        // Garage does not take trailing checksums.
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
        .timeout_config(TimeoutConfig::builder().operation_timeout(timeout).build())
        .build();
    Client::from_conf(config)
}

fn credentials_provider(
    cfg: &ArchiveConfig,
    region: &Region,
    http: &SharedHttpClient,
) -> SharedCredentialsProvider {
    if ArchiveCredentials::of(cfg) == Ok(ArchiveCredentials::Static) {
        SharedCredentialsProvider::new(Credentials::new(
            cfg.access_key_id.expose(),
            cfg.secret_access_key.expose(),
            None,
            None,
            "wrapt-collect",
        ))
    } else {
        SharedCredentialsProvider::new(LazyDefaultChain {
            chain: OnceCell::new(),
            region: region.clone(),
            http: http.clone(),
        })
    }
}

/// The default chain, built on first use because its constructor is async. The client's identity
/// cache sits in front of it.
#[derive(Debug)]
struct LazyDefaultChain {
    chain: OnceCell<DefaultCredentialsChain>,
    region: Region,
    http: SharedHttpClient,
}

impl ProvideCredentials for LazyDefaultChain {
    fn provide_credentials<'a>(&'a self) -> provider::future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        provider::future::ProvideCredentials::new(async move {
            let chain = self
                .chain
                .get_or_init(|| {
                    DefaultCredentialsChain::builder()
                        .region(self.region.clone())
                        .configure(
                            ProviderConfig::without_region().with_http_client(self.http.clone()),
                        )
                        .build()
                })
                .await;
            chain.provide_credentials().await
        })
    }
}

impl S3ArchiveStore {
    /// The store for `cfg`.
    #[must_use]
    pub fn new(cfg: &ArchiveConfig, timeout: Duration) -> Self {
        Self {
            client: build_client(cfg, timeout),
            events_bucket: cfg.events_bucket.clone(),
            pii_bucket: cfg.pii_bucket.clone(),
        }
    }
}

#[async_trait]
impl ArchiveStore for S3ArchiveStore {
    async fn put(&self, bucket: ArchiveBucket, key: &str, body: Vec<u8>) -> Result<(), SinkError> {
        let bucket = match bucket {
            ArchiveBucket::Events => &self.events_bucket,
            ArchiveBucket::Pii => &self.pii_bucket,
        };
        self.client
            .put_object()
            .bucket(bucket)
            .key(key)
            .body(ByteStream::from(body))
            .send()
            .await
            .map(|_| ())
            .map_err(|e| {
                // Keep to the error kind: the SDK's debug text can name the URL.
                SinkError::Unavailable(match &e {
                    SdkError::TimeoutError(_) => "timeout".to_owned(),
                    SdkError::DispatchFailure(_) => "connection failed".to_owned(),
                    SdkError::ServiceError(s) => format!("HTTP {}", s.raw().status().as_u16()),
                    _ => "request failed".to_owned(),
                })
            })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use wrapt_config::Secret;

    use super::*;

    fn keys(access: &str, secret: &str) -> ArchiveConfig {
        ArchiveConfig {
            access_key_id: Secret::new(access),
            secret_access_key: Secret::new(secret),
            ..ArchiveConfig::default()
        }
    }

    #[test]
    fn both_keys_are_static_and_neither_is_the_default_chain() {
        assert_eq!(
            ArchiveCredentials::of(&keys("GK0example", "fictional")),
            Ok(ArchiveCredentials::Static)
        );
        assert_eq!(
            ArchiveCredentials::of(&ArchiveConfig::default()),
            Ok(ArchiveCredentials::DefaultChain)
        );
    }

    #[test]
    fn one_key_without_the_other_is_refused() {
        assert!(ArchiveCredentials::of(&keys("GK0example", "")).is_err());
        assert!(ArchiveCredentials::of(&keys("", "fictional")).is_err());
    }

    #[tokio::test]
    async fn static_keys_reach_the_client_unchanged() {
        let http = aws_smithy_http_client::Builder::new()
            .tls_provider(tls::Provider::Rustls(
                tls::rustls_provider::CryptoMode::Ring,
            ))
            .build_https();
        let provider = credentials_provider(
            &keys("GK0example", "fictional"),
            &Region::new("garage"),
            &http,
        );
        let credentials = provider.provide_credentials().await.unwrap();
        assert_eq!(credentials.access_key_id(), "GK0example");
        assert_eq!(credentials.secret_access_key(), "fictional");
    }
}
