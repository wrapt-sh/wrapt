//! [`S3Store`]: the [`ObjectStore`] over `aws-sdk-s3` (Garage locally, path style).
//!
//! Two clients: `client` talks to `endpoint` for the server's own calls, `presign_client` signs
//! for `public_endpoint`, the host the browser will use (SigV4 signs the host). TLS is rustls
//! with the `ring` provider (no `aws-lc`, no OpenSSL). Credentials are static keys or the AWS
//! default chain ([`credentials`](super::credentials)); a presigned URL never outlives them.

use std::collections::BTreeSet;
use std::ops::Range;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use aws_sdk_s3::config::SharedHttpClient;
use aws_sdk_s3::config::http::HttpResponse;
use aws_sdk_s3::config::{
    BehaviorVersion, IdentityCache, Region, RequestChecksumCalculation, ResponseChecksumValidation,
    timeout::TimeoutConfig,
};
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::presigning::PresigningConfig;
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{
    AbortIncompleteMultipartUpload, BucketLifecycleConfiguration, CompletedMultipartUpload,
    CompletedPart as S3CompletedPart, CorsConfiguration, CorsRule, ExpirationStatus,
    LifecycleExpiration, LifecycleRule, LifecycleRuleFilter,
};
use aws_sdk_s3::{Client, Config};
use aws_smithy_http_client::tls;
use bytes::Bytes;
use sha2::{Digest, Sha256};
use wrapt_core::Timestamp;
use wrapt_files_api::CompletedPart;

use super::credentials::{StoreCredentials, cap_ttl, wall_clock};
use super::{
    BucketSetup, ObjectEntry, ObjectHead, ObjectStore, ObjectStream, StoreError, StoreResult,
    StoredPart,
};
use crate::config::S3Config;

/// The S3 store.
#[derive(Clone)]
pub struct S3Store {
    client: Client,
    presign_client: Client,
    credentials: StoreCredentials,
    timeout: Duration,
}

impl std::fmt::Debug for S3Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Store")
            .field("credentials", &self.credentials)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl S3Store {
    /// Builds the store from its configuration. Makes no network call.
    #[must_use]
    pub fn new(cfg: &S3Config) -> Self {
        let http = https_client();
        Self::with_credentials(cfg, StoreCredentials::new(cfg, http.clone()), &http)
    }

    fn with_credentials(
        cfg: &S3Config,
        credentials: StoreCredentials,
        http: &SharedHttpClient,
    ) -> Self {
        let timeout = Duration::from_secs(cfg.operation_timeout_s);
        let build = |endpoint: &str| {
            let config = Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .endpoint_url(endpoint)
                .region(Region::new(cfg.region.clone()))
                .credentials_provider(credentials.clone())
                .identity_cache(IdentityCache::no_cache())
                .force_path_style(cfg.force_path_style)
                .http_client(http.clone())
                // Presigned URLs must not carry checksum parameters a browser cannot satisfy,
                // and Garage does not take trailing checksums.
                .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
                .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
                .timeout_config(TimeoutConfig::builder().operation_timeout(timeout).build())
                .build();
            Client::from_conf(config)
        };
        Self {
            client: build(&cfg.endpoint),
            presign_client: build(cfg.public_endpoint()),
            credentials,
            timeout,
        }
    }

    /// A PUT of `bucket/key`, signed for the endpoint of `client`.
    async fn put_url(
        &self,
        client: &Client,
        bucket: &str,
        key: &str,
        ttl: Duration,
        start: Timestamp,
    ) -> StoreResult<String> {
        let req = client
            .put_object()
            .bucket(bucket)
            .key(key)
            .presigned(self.presigning(ttl, start).await?)
            .await
            .map_err(|e| map_err(&e))?;
        Ok(req.uri().to_owned())
    }

    /// The presigning of a URL that starts at `start`, its `ttl` capped at the remaining lifetime
    /// of the credentials the presign client will sign with.
    async fn presigning(&self, ttl: Duration, start: Timestamp) -> StoreResult<PresigningConfig> {
        let start = SystemTime::from(start.as_jiff());
        let expiry = self.signing_expiry().await?;
        let ttl = cap_ttl(ttl, start, expiry).ok_or_else(credentials_expired)?;
        PresigningConfig::builder()
            .start_time(start)
            .expires_in(ttl)
            .build()
            .map_err(|_| StoreError::Other("invalid presigning configuration".to_owned()))
    }

    async fn signing_expiry(&self) -> StoreResult<Option<SystemTime>> {
        let credentials = self
            .credentials
            .current(wall_clock())
            .await
            .map_err(|_| StoreError::Unavailable("no credentials for the store".to_owned()))?;
        Ok(credentials.expiry())
    }
}

fn https_client() -> SharedHttpClient {
    aws_smithy_http_client::Builder::new()
        .tls_provider(tls::Provider::Rustls(
            tls::rustls_provider::CryptoMode::Ring,
        ))
        .build_https()
}

fn credentials_expired() -> StoreError {
    StoreError::Unavailable("the store's credentials expire too soon to presign".to_owned())
}

/// Maps an SDK error without leaking URLs, keys or credentials.
fn map_err<E>(err: &SdkError<E, HttpResponse>) -> StoreError
where
    E: ProvideErrorMetadata + std::error::Error + Send + Sync + 'static,
{
    let status = err.raw_response().map(|r| r.status().as_u16());
    match err {
        SdkError::ServiceError(service) => {
            let code = service.err().code().unwrap_or("");
            match (code, status) {
                ("NoSuchUpload", _) => StoreError::NoSuchUpload,
                ("PreconditionFailed", _) | (_, Some(412)) => StoreError::PreconditionFailed,
                ("NoSuchKey" | "NotFound", _) | (_, Some(404)) => StoreError::NotFound,
                (_, Some(s)) if s >= 500 && s != 501 => {
                    StoreError::Unavailable(format!("HTTP {s} {code}"))
                }
                _ => StoreError::Other(format!(
                    "{} (HTTP {})",
                    if code.is_empty() {
                        "unknown error"
                    } else {
                        code
                    },
                    status.unwrap_or(0)
                )),
            }
        }
        SdkError::TimeoutError(_) => StoreError::Unavailable("timeout".to_owned()),
        SdkError::DispatchFailure(_) => StoreError::Unavailable("connection failed".to_owned()),
        SdkError::ResponseError(_) => StoreError::Unavailable("bad response".to_owned()),
        _ => StoreError::Other("request could not be built".to_owned()),
    }
}

/// Is this the store saying it does not implement the call (Garage and versioning)?
fn not_implemented<E>(err: &SdkError<E, HttpResponse>) -> bool
where
    E: ProvideErrorMetadata + std::error::Error + Send + Sync + 'static,
{
    err.raw_response()
        .is_some_and(|r| r.status().as_u16() == 501)
        || err.code() == Some("NotImplemented")
}

/// Percent-encodes a copy source (`bucket/key`), keeping `/`.
fn encode_path(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn body_error<E>(_: E) -> StoreError {
    StoreError::Unavailable("body read failed".to_owned())
}

#[async_trait]
impl ObjectStore for S3Store {
    async fn put_object(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> StoreResult<()> {
        self.client
            .put_object()
            .bucket(bucket)
            .key(key)
            .content_type(content_type)
            .body(bytes.into())
            .send()
            .await
            .map_err(|e| map_err(&e))?;
        Ok(())
    }

    async fn put_object_with_cache_control(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
        cache_control: &str,
        bytes: Vec<u8>,
    ) -> StoreResult<()> {
        self.client
            .put_object()
            .bucket(bucket)
            .key(key)
            .content_type(content_type)
            .cache_control(cache_control)
            .body(bytes.into())
            .send()
            .await
            .map_err(|e| map_err(&e))?;
        Ok(())
    }

    async fn presign_ttl_cap(&self, start: Timestamp) -> StoreResult<Option<Duration>> {
        let start = SystemTime::from(start.as_jiff());
        match self.signing_expiry().await? {
            None => Ok(None),
            Some(expiry) => cap_ttl(Duration::MAX, start, Some(expiry))
                .map(Some)
                .ok_or_else(credentials_expired),
        }
    }

    async fn presign_put(
        &self,
        bucket: &str,
        key: &str,
        ttl: Duration,
        start: Timestamp,
    ) -> StoreResult<String> {
        self.put_url(&self.presign_client, bucket, key, ttl, start)
            .await
    }

    async fn presign_put_beside(
        &self,
        bucket: &str,
        key: &str,
        ttl: Duration,
        start: Timestamp,
    ) -> StoreResult<String> {
        self.put_url(&self.client, bucket, key, ttl, start).await
    }

    async fn create_multipart(&self, bucket: &str, key: &str) -> StoreResult<String> {
        self.create_multipart_typed(bucket, key, "").await
    }

    async fn create_multipart_typed(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
    ) -> StoreResult<String> {
        let mut request = self
            .client
            .create_multipart_upload()
            .bucket(bucket)
            .key(key);
        if !content_type.is_empty() {
            request = request.content_type(content_type);
        }
        let out = request.send().await.map_err(|e| map_err(&e))?;
        out.upload_id
            .ok_or_else(|| StoreError::Other("no upload id in the answer".to_owned()))
    }

    async fn upload_part(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        n: u32,
        bytes: Bytes,
    ) -> StoreResult<String> {
        let number = i32::try_from(n)
            .map_err(|_| StoreError::Other("part number out of range".to_owned()))?;
        let out = self
            .client
            .upload_part()
            .bucket(bucket)
            .key(key)
            .upload_id(upload_id)
            .part_number(number)
            .body(ByteStream::from(bytes))
            .send()
            .await
            .map_err(|e| map_err(&e))?;
        out.e_tag
            .ok_or_else(|| StoreError::Other("no ETag in the answer".to_owned()))
    }

    async fn presign_part(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        n: u32,
        ttl: Duration,
        start: Timestamp,
    ) -> StoreResult<String> {
        let number = i32::try_from(n)
            .map_err(|_| StoreError::Other("part number out of range".to_owned()))?;
        let req = self
            .presign_client
            .upload_part()
            .bucket(bucket)
            .key(key)
            .upload_id(upload_id)
            .part_number(number)
            .presigned(self.presigning(ttl, start).await?)
            .await
            .map_err(|e| map_err(&e))?;
        Ok(req.uri().to_owned())
    }

    async fn list_parts(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
    ) -> StoreResult<Vec<StoredPart>> {
        let mut parts = Vec::new();
        let mut marker: Option<String> = None;
        loop {
            let out = self
                .client
                .list_parts()
                .bucket(bucket)
                .key(key)
                .upload_id(upload_id)
                .set_part_number_marker(marker.take())
                .send()
                .await
                .map_err(|e| map_err(&e))?;
            for part in out.parts() {
                parts.push(StoredPart {
                    n: u32::try_from(part.part_number().unwrap_or(0)).unwrap_or(0),
                    etag: part.e_tag().unwrap_or_default().to_owned(),
                    size: u64::try_from(part.size().unwrap_or(0)).unwrap_or(0),
                });
            }
            match (out.is_truncated(), out.next_part_number_marker()) {
                (Some(true), Some(next)) => marker = Some(next.to_owned()),
                _ => break,
            }
        }
        parts.sort_by_key(|p| p.n);
        Ok(parts)
    }

    async fn complete_multipart(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        parts: &[CompletedPart],
    ) -> StoreResult<()> {
        let mut completed = CompletedMultipartUpload::builder();
        for part in parts {
            let number = i32::try_from(part.n)
                .map_err(|_| StoreError::Other("part number out of range".to_owned()))?;
            completed = completed.parts(
                S3CompletedPart::builder()
                    .part_number(number)
                    .e_tag(&part.etag)
                    .build(),
            );
        }
        self.client
            .complete_multipart_upload()
            .bucket(bucket)
            .key(key)
            .upload_id(upload_id)
            .multipart_upload(completed.build())
            .send()
            .await
            .map_err(|e| map_err(&e))?;
        Ok(())
    }

    async fn abort_multipart(&self, bucket: &str, key: &str, upload_id: &str) -> StoreResult<()> {
        match self
            .client
            .abort_multipart_upload()
            .bucket(bucket)
            .key(key)
            .upload_id(upload_id)
            .send()
            .await
        {
            Ok(_) => Ok(()),
            Err(e) => match map_err(&e) {
                StoreError::NoSuchUpload | StoreError::NotFound => Ok(()),
                other => Err(other),
            },
        }
    }

    async fn head(&self, bucket: &str, key: &str) -> StoreResult<Option<ObjectHead>> {
        match self
            .client
            .head_object()
            .bucket(bucket)
            .key(key)
            .send()
            .await
        {
            Ok(out) => Ok(Some(ObjectHead {
                size: u64::try_from(out.content_length().unwrap_or(0)).unwrap_or(0),
                etag: out.e_tag().unwrap_or_default().to_owned(),
                content_type: out.content_type().map(str::to_owned),
            })),
            Err(e) => match map_err(&e) {
                StoreError::NotFound => Ok(None),
                other => Err(other),
            },
        }
    }

    async fn copy(
        &self,
        bucket: &str,
        from: &str,
        to: &str,
        if_match_etag: &str,
    ) -> StoreResult<()> {
        self.client
            .copy_object()
            .bucket(bucket)
            .key(to)
            .copy_source(encode_path(&format!("{bucket}/{from}")))
            .copy_source_if_match(if_match_etag)
            .send()
            .await
            .map_err(|e| map_err(&e))?;
        Ok(())
    }

    async fn read_range(&self, bucket: &str, key: &str, range: Range<u64>) -> StoreResult<Vec<u8>> {
        if range.start >= range.end {
            return Ok(Vec::new());
        }
        let out = match self
            .client
            .get_object()
            .bucket(bucket)
            .key(key)
            .range(format!("bytes={}-{}", range.start, range.end - 1))
            .send()
            .await
        {
            Ok(out) => out,
            // An empty object (or a start past the end) answers 416.
            Err(e) if e.raw_response().is_some_and(|r| r.status().as_u16() == 416) => {
                return Ok(Vec::new());
            }
            Err(e) => return Err(map_err(&e)),
        };
        let bytes = out.body.collect().await.map_err(body_error)?;
        Ok(bytes.into_bytes().to_vec())
    }

    async fn sha256(&self, bucket: &str, key: &str) -> StoreResult<[u8; 32]> {
        let out = self
            .client
            .get_object()
            .bucket(bucket)
            .key(key)
            .send()
            .await
            .map_err(|e| map_err(&e))?;
        let mut body = out.body;
        let hash = async {
            let mut hasher = Sha256::new();
            while let Some(chunk) = body.try_next().await.map_err(body_error)? {
                hasher.update(&chunk);
            }
            Ok::<[u8; 32], StoreError>(hasher.finalize().into())
        };
        tokio::time::timeout(self.timeout, hash)
            .await
            .map_err(|_| StoreError::Unavailable("timeout".to_owned()))?
    }

    async fn get_stream(
        &self,
        bucket: &str,
        key: &str,
        range: Option<Range<u64>>,
    ) -> StoreResult<ObjectStream> {
        let mut request = self.client.get_object().bucket(bucket).key(key);
        if let Some(range) = &range {
            if range.start >= range.end {
                return Err(StoreError::Other("empty range".to_owned()));
            }
            request = request.range(format!("bytes={}-{}", range.start, range.end - 1));
        }
        let out = request.send().await.map_err(|e| map_err(&e))?;
        let from_range = out
            .content_range()
            .and_then(|r| r.rsplit('/').next())
            .and_then(|total| total.parse::<u64>().ok());
        let total = match (from_range, range.is_some()) {
            (Some(total), _) => total,
            (None, false) => u64::try_from(out.content_length().unwrap_or(0)).unwrap_or(0),
            (None, true) => {
                return Err(StoreError::Other(
                    "the store sent no content range".to_owned(),
                ));
            }
        };
        let body = futures_util::stream::unfold(out.body, |mut body| async move {
            match body.try_next().await {
                Ok(Some(chunk)) => Some((Ok(chunk), body)),
                Ok(None) => None,
                Err(e) => Some((Err(body_error(e)), body)),
            }
        });
        Ok(ObjectStream {
            total,
            body: Box::pin(body),
        })
    }

    async fn presign_get(
        &self,
        bucket: &str,
        key: &str,
        ttl: Duration,
        start: Timestamp,
        response_content_type: &str,
        response_content_disposition: &str,
    ) -> StoreResult<String> {
        let req = self
            .presign_client
            .get_object()
            .bucket(bucket)
            .key(key)
            .response_content_type(response_content_type)
            .response_content_disposition(response_content_disposition)
            .presigned(self.presigning(ttl, start).await?)
            .await
            .map_err(|e| map_err(&e))?;
        Ok(req.uri().to_owned())
    }

    async fn delete_all_versions(&self, bucket: &str, key: &str) -> StoreResult<u64> {
        let mut deleted = 0u64;
        let mut key_marker: Option<String> = None;
        let mut version_marker: Option<String> = None;
        loop {
            let out = match self
                .client
                .list_object_versions()
                .bucket(bucket)
                .prefix(key)
                .set_key_marker(key_marker.take())
                .set_version_id_marker(version_marker.take())
                .send()
                .await
            {
                Ok(out) => out,
                Err(e) if not_implemented(&e) => return self.delete_unversioned(bucket, key).await,
                Err(e) => return Err(map_err(&e)),
            };
            let ids: Vec<Option<String>> = out
                .versions()
                .iter()
                .filter(|v| v.key() == Some(key))
                .map(|v| v.version_id().map(ToOwned::to_owned))
                .chain(
                    out.delete_markers()
                        .iter()
                        .filter(|m| m.key() == Some(key))
                        .map(|m| m.version_id().map(ToOwned::to_owned)),
                )
                .collect();
            for version_id in ids {
                self.client
                    .delete_object()
                    .bucket(bucket)
                    .key(key)
                    .set_version_id(version_id)
                    .send()
                    .await
                    .map_err(|e| map_err(&e))?;
                deleted += 1;
            }
            match (out.is_truncated(), out.next_key_marker()) {
                (Some(true), Some(next)) => {
                    key_marker = Some(next.to_owned());
                    version_marker = out.next_version_id_marker().map(ToOwned::to_owned);
                }
                _ => break,
            }
        }
        Ok(deleted)
    }

    async fn list_keys(&self, bucket: &str, prefix: &str) -> StoreResult<Vec<String>> {
        let mut keys = BTreeSet::new();
        let mut key_marker: Option<String> = None;
        let mut version_marker: Option<String> = None;
        loop {
            let out = match self
                .client
                .list_object_versions()
                .bucket(bucket)
                .prefix(prefix)
                .set_key_marker(key_marker.take())
                .set_version_id_marker(version_marker.take())
                .send()
                .await
            {
                Ok(out) => out,
                Err(e) if not_implemented(&e) => return self.list_keys_v2(bucket, prefix).await,
                Err(e) => return Err(map_err(&e)),
            };
            keys.extend(
                out.versions()
                    .iter()
                    .filter_map(|v| v.key().map(ToOwned::to_owned)),
            );
            keys.extend(
                out.delete_markers()
                    .iter()
                    .filter_map(|m| m.key().map(ToOwned::to_owned)),
            );
            match (out.is_truncated(), out.next_key_marker()) {
                (Some(true), Some(next)) => {
                    key_marker = Some(next.to_owned());
                    version_marker = out.next_version_id_marker().map(ToOwned::to_owned);
                }
                _ => break,
            }
        }
        Ok(keys.into_iter().collect())
    }

    async fn list_objects(&self, bucket: &str, prefix: &str) -> StoreResult<Vec<ObjectEntry>> {
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let page = self
                .client
                .list_objects_v2()
                .bucket(bucket)
                .prefix(prefix)
                .set_continuation_token(token.take())
                .send()
                .await
                .map_err(|e| map_err(&e))?;
            out.extend(page.contents().iter().filter_map(|o| {
                Some(ObjectEntry {
                    key: o.key()?.to_owned(),
                    size: u64::try_from(o.size().unwrap_or(0)).unwrap_or(0),
                })
            }));
            match (page.is_truncated(), page.next_continuation_token()) {
                (Some(true), Some(next)) => token = Some(next.to_owned()),
                _ => break,
            }
        }
        out.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(out)
    }

    async fn ensure_bucket(&self, bucket: &str, setup: &BucketSetup) -> StoreResult<()> {
        let exists = match self.client.head_bucket().bucket(bucket).send().await {
            Ok(_) => true,
            Err(e) => match map_err(&e) {
                StoreError::NotFound => false,
                other => return Err(other),
            },
        };
        if !exists {
            match self.client.create_bucket().bucket(bucket).send().await {
                Ok(_) => {}
                Err(e) if e.code() == Some("BucketAlreadyOwnedByYou") => {}
                Err(e) => return Err(map_err(&e)),
            }
        }
        let invalid = |what: &'static str| move |_| StoreError::Other(format!("invalid {what}"));
        let cors = CorsConfiguration::builder()
            .cors_rules(
                CorsRule::builder()
                    .allowed_origins(&setup.cors_origin)
                    .allowed_methods("PUT")
                    .allowed_methods("GET")
                    .allowed_methods("HEAD")
                    .allowed_headers("*")
                    .expose_headers("ETag")
                    .max_age_seconds(3600)
                    .build()
                    .map_err(invalid("CORS rule"))?,
            )
            .build()
            .map_err(invalid("CORS configuration"))?;
        self.client
            .put_bucket_cors()
            .bucket(bucket)
            .cors_configuration(cors)
            .send()
            .await
            .map_err(|e| map_err(&e))?;

        let days = |n: u32| {
            i32::try_from(n).map_err(|_| StoreError::Other("lifecycle days out of range".into()))
        };
        let lifecycle = BucketLifecycleConfiguration::builder()
            .rules(
                LifecycleRule::builder()
                    .id("abort-incomplete-multipart")
                    .status(ExpirationStatus::Enabled)
                    .filter(LifecycleRuleFilter::builder().prefix("").build())
                    .abort_incomplete_multipart_upload(
                        AbortIncompleteMultipartUpload::builder()
                            .days_after_initiation(days(setup.abort_incomplete_after_days)?)
                            .build(),
                    )
                    .build()
                    .map_err(invalid("lifecycle rule"))?,
            )
            .rules(
                LifecycleRule::builder()
                    .id("expire-staging")
                    .status(ExpirationStatus::Enabled)
                    .filter(LifecycleRuleFilter::builder().prefix("incoming/").build())
                    .expiration(
                        LifecycleExpiration::builder()
                            .days(days(setup.staging_expire_after_days)?)
                            .build(),
                    )
                    .build()
                    .map_err(invalid("lifecycle rule"))?,
            )
            .build()
            .map_err(invalid("lifecycle configuration"))?;
        self.client
            .put_bucket_lifecycle_configuration()
            .bucket(bucket)
            .lifecycle_configuration(lifecycle)
            .send()
            .await
            .map_err(|e| map_err(&e))?;
        Ok(())
    }
    async fn ensure_expiring_bucket(
        &self,
        bucket: &str,
        expire_after_days: u32,
    ) -> StoreResult<()> {
        let days = super::expiry_days(expire_after_days)?;
        match self.client.head_bucket().bucket(bucket).send().await {
            Ok(_) => {}
            Err(e) => match map_err(&e) {
                StoreError::NotFound => {
                    match self.client.create_bucket().bucket(bucket).send().await {
                        Ok(_) => {}
                        Err(e) if e.code() == Some("BucketAlreadyOwnedByYou") => {}
                        Err(e) => return Err(map_err(&e)),
                    }
                }
                other => return Err(other),
            },
        }
        // Log buckets never accept browser uploads, including when reapplying their setup.
        self.client
            .delete_bucket_cors()
            .bucket(bucket)
            .send()
            .await
            .map_err(|e| map_err(&e))?;
        let rule = LifecycleRule::builder()
            .id("expire-all-objects")
            .status(ExpirationStatus::Enabled)
            .filter(LifecycleRuleFilter::builder().prefix("").build())
            .expiration(LifecycleExpiration::builder().days(days).build())
            .build()
            .map_err(|_| StoreError::Other("invalid lifecycle rule".into()))?;
        let lifecycle = BucketLifecycleConfiguration::builder()
            .rules(rule)
            .build()
            .map_err(|_| StoreError::Other("invalid lifecycle configuration".into()))?;
        self.client
            .put_bucket_lifecycle_configuration()
            .bucket(bucket)
            .lifecycle_configuration(lifecycle)
            .send()
            .await
            .map_err(|e| map_err(&e))?;
        Ok(())
    }
}

impl S3Store {
    /// `delete_all_versions` for a store without versioning: one `DeleteObject`.
    async fn delete_unversioned(&self, bucket: &str, key: &str) -> StoreResult<u64> {
        let existed = self.head(bucket, key).await?.is_some();
        self.client
            .delete_object()
            .bucket(bucket)
            .key(key)
            .send()
            .await
            .map_err(|e| map_err(&e))?;
        Ok(u64::from(existed))
    }

    /// `list_keys` for a store without `ListObjectVersions`.
    async fn list_keys_v2(&self, bucket: &str, prefix: &str) -> StoreResult<Vec<String>> {
        let mut keys = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let out = self
                .client
                .list_objects_v2()
                .bucket(bucket)
                .prefix(prefix)
                .set_continuation_token(token.take())
                .send()
                .await
                .map_err(|e| map_err(&e))?;
            keys.extend(
                out.contents()
                    .iter()
                    .filter_map(|o| o.key().map(ToOwned::to_owned)),
            );
            match (out.is_truncated(), out.next_continuation_token()) {
                (Some(true), Some(next)) => token = Some(next.to_owned()),
                _ => break,
            }
        }
        keys.sort();
        Ok(keys)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use aws_credential_types::provider::{self, ProvideCredentials};
    use aws_sdk_s3::config::Credentials;
    use wrapt_core::time::{Clock as _, SystemClock};

    use super::*;

    #[derive(Debug)]
    struct ExpiresIn(Duration);

    impl ProvideCredentials for ExpiresIn {
        fn provide_credentials<'a>(&'a self) -> provider::future::ProvideCredentials<'a>
        where
            Self: 'a,
        {
            provider::future::ProvideCredentials::ready(Ok(Credentials::new(
                "ASIAEXAMPLE",
                "fictional-secret",
                Some("fictional-session".to_owned()),
                Some(wall_clock() + self.0),
                "test",
            )))
        }
    }

    fn store(lifetime: Duration) -> S3Store {
        let cfg = S3Config {
            endpoint: "https://s3.eu-west-1.amazonaws.com".to_owned(),
            public_endpoint: None,
            region: "eu-west-1".to_owned(),
            force_path_style: false,
            operation_timeout_s: 30,
            access_key_id: None,
            secret_access_key: None,
        };
        S3Store::with_credentials(
            &cfg,
            StoreCredentials::from_provider(ExpiresIn(lifetime)),
            &https_client(),
        )
    }

    fn expires(url: &str) -> u64 {
        let query = url.split_once('?').unwrap().1;
        let value = query
            .split('&')
            .find_map(|pair| pair.strip_prefix("X-Amz-Expires="))
            .unwrap();
        value.parse().unwrap()
    }

    #[tokio::test]
    async fn presigned_urls_never_outlive_temporary_credentials() {
        let store = store(Duration::from_secs(600));
        let now = SystemClock.now();
        let hour = Duration::from_secs(3600);
        let put = store
            .presign_put("wrapt-files", "k", hour, now)
            .await
            .unwrap();
        assert!(expires(&put) <= 600, "{put}");
        assert!(expires(&put) >= 590, "{put}");
        assert!(
            put.contains("X-Amz-Security-Token=fictional-session"),
            "{put}"
        );
        let part = store
            .presign_part("wrapt-files", "k", "upload", 1, hour, now)
            .await
            .unwrap();
        assert!(expires(&part) <= 600, "{part}");
        let get = store
            .presign_get("wrapt-files", "k", hour, now, "text/plain", "inline")
            .await
            .unwrap();
        assert!(expires(&get) <= 600, "{get}");
        let cap = store.presign_ttl_cap(now).await.unwrap().unwrap();
        assert!(cap <= Duration::from_secs(600) && cap >= Duration::from_secs(590));
    }

    #[tokio::test]
    async fn a_short_ttl_is_kept_when_the_credentials_last_longer() {
        let store = store(Duration::from_secs(6 * 3600));
        let url = store
            .presign_get(
                "wrapt-files",
                "k",
                Duration::from_secs(300),
                SystemClock.now(),
                "text/plain",
                "inline",
            )
            .await
            .unwrap();
        assert_eq!(expires(&url), 300);
    }

    /// A program beside the server uses the endpoint the server uses, not the one of browsers.
    #[tokio::test]
    async fn a_program_beside_the_server_uploads_to_the_servers_endpoint() {
        let cfg = S3Config {
            endpoint: "http://garage:3900".to_owned(),
            public_endpoint: Some("https://files.wrapt.example".to_owned()),
            region: "garage".to_owned(),
            force_path_style: true,
            operation_timeout_s: 30,
            access_key_id: None,
            secret_access_key: None,
        };
        let store = S3Store::with_credentials(
            &cfg,
            StoreCredentials::from_provider(ExpiresIn(Duration::from_secs(3600))),
            &https_client(),
        );
        let (ttl, now) = (Duration::from_secs(300), SystemClock.now());
        let beside = store.presign_put_beside("wrapt-recordings", "k", ttl, now);
        let beside = beside.await.unwrap();
        assert!(
            beside.starts_with("http://garage:3900/wrapt-recordings/k?"),
            "{beside}"
        );
        let public = store.presign_put("wrapt-recordings", "k", ttl, now);
        let public = public.await.unwrap();
        assert!(
            public.starts_with("https://files.wrapt.example/"),
            "{public}"
        );
    }

    #[tokio::test]
    async fn presigning_fails_once_the_credentials_have_expired() {
        let store = store(Duration::ZERO);
        let later = SystemClock.now().as_jiff() + jiff::SignedDuration::from_secs(60);
        let later = Timestamp::from_jiff(later);
        let err = store
            .presign_put("wrapt-files", "k", Duration::from_secs(300), later)
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::Unavailable(_)), "{err:?}");
    }
}
