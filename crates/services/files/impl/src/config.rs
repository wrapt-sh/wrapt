//! Configuration of the store: the `[files.s3]` section (plan D5).

use garde::Validate;
use serde::{Deserialize, Serialize};
use wrapt_config::Secret;
use wrapt_files_api::{
    ATTACHMENT_LIMIT_BYTES, DOWNLOAD_TTL_S, LARGE_PART_SIZE_BYTES, LARGE_UPLOAD_THRESHOLD_BYTES,
    MAX_PARTS, MIN_PART_SIZE_BYTES, PART_SIZE_BYTES, SINGLE_UPLOAD_LIMIT_BYTES, UPLOAD_TTL_S,
    UPLOAD_URL_TTL_S,
};

const fn default_true() -> bool {
    true
}

const fn default_operation_timeout_s() -> u64 {
    120
}

/// The `[files.s3]` section. Files are enabled only when it resolves. With both static keys the
/// store signs with them (Garage in development); with neither it uses the AWS default credential
/// chain (EKS Pod Identity in production, ADR-0093). Keys come from the environment, never a file.
#[derive(Debug, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct S3Config {
    /// The store's API endpoint as the server reaches it, e.g. `http://127.0.0.1:3900`.
    #[garde(custom(valid_endpoint))]
    pub endpoint: String,
    /// The endpoint browsers reach, which presigned URLs name; defaults to `endpoint`.
    #[serde(default)]
    #[garde(inner(custom(valid_endpoint)))]
    pub public_endpoint: Option<String>,
    /// The signing region (`garage` locally).
    #[garde(length(min = 1, max = 64))]
    pub region: String,
    /// Path-style addressing (`endpoint/bucket/key`); required by Garage.
    #[serde(default = "default_true")]
    #[garde(skip)]
    pub force_path_style: bool,
    /// Timeout of every store call, including copy and complete, in seconds.
    #[serde(default = "default_operation_timeout_s")]
    #[garde(range(min = 1, max = 3600))]
    pub operation_timeout_s: u64,
    /// The static access key id; absent to use the default credential chain.
    #[serde(default)]
    #[garde(dive)]
    pub access_key_id: Option<Secret>,
    /// The static secret access key; set together with `access_key_id`.
    #[serde(default)]
    #[garde(dive)]
    pub secret_access_key: Option<Secret>,
}

/// Where the store's credentials come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialsMode {
    /// `access_key_id` and `secret_access_key`.
    Static,
    /// The AWS default credential chain (environment, profile, web identity, container
    /// credentials such as EKS Pod Identity, instance metadata).
    DefaultChain,
}

impl S3Config {
    /// The endpoint presigned URLs name.
    #[must_use]
    pub fn public_endpoint(&self) -> &str {
        self.public_endpoint.as_deref().unwrap_or(&self.endpoint)
    }

    /// Static keys when both are set, the default chain when neither is. An empty value counts
    /// as absent, so an unset environment variable does not select static keys.
    ///
    /// # Errors
    /// A field message when only one of the two keys is set.
    pub fn credentials_mode(&self) -> Result<CredentialsMode, String> {
        let set = |s: &Option<Secret>| s.as_ref().is_some_and(|s| !s.expose().is_empty());
        match (set(&self.access_key_id), set(&self.secret_access_key)) {
            (true, true) => Ok(CredentialsMode::Static),
            (false, false) => Ok(CredentialsMode::DefaultChain),
            _ => Err(
                "files.s3: access_key_id and secret_access_key are set together or not at \
                 all"
                .to_owned(),
            ),
        }
    }
}

fn valid_endpoint(value: &str, _ctx: &()) -> garde::Result {
    let ok = (value.starts_with("http://") || value.starts_with("https://"))
        && value.len() > "https://".len()
        && !value.ends_with('/');
    if ok {
        Ok(())
    } else {
        Err(garde::Error::new(
            "must be an http(s) URL without a trailing slash",
        ))
    }
}

const fn default_upload_ttl_s() -> u64 {
    UPLOAD_TTL_S
}

const fn default_settle_s() -> u64 {
    3600
}

const fn default_ingest_ttl_s() -> u64 {
    6 * 3600
}

const MAX_PART_SIZE_BYTES: u64 = 5 * 1024 * 1024 * 1024;

const fn d_single_max() -> u64 {
    SINGLE_UPLOAD_LIMIT_BYTES
}
const fn d_part_size() -> u64 {
    PART_SIZE_BYTES
}
const fn d_large_part_size() -> u64 {
    LARGE_PART_SIZE_BYTES
}
const fn d_large_threshold() -> u64 {
    LARGE_UPLOAD_THRESHOLD_BYTES
}
const fn d_attachment_max() -> u64 {
    ATTACHMENT_LIMIT_BYTES
}
const fn d_url_ttl_s() -> u64 {
    UPLOAD_URL_TTL_S
}
const fn d_download_ttl_s() -> u64 {
    DOWNLOAD_TTL_S
}

/// The `[files.limits]` section: ADR-0014's limits, adjustable so tests can use small sizes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
#[garde(allow_unvalidated)]
pub struct FilesLimits {
    /// Largest size uploaded with one PUT (100 MiB).
    #[serde(default = "d_single_max")]
    #[garde(range(min = 1))]
    pub single_max: u64,
    /// Part size of a multipart upload (16 MiB; 5 MiB to 5 GiB).
    #[serde(default = "d_part_size")]
    #[garde(range(min = MIN_PART_SIZE_BYTES, max = MAX_PART_SIZE_BYTES))]
    pub part_size: u64,
    /// Part size above `large_threshold` (64 MiB; 5 MiB to 5 GiB).
    #[serde(default = "d_large_part_size")]
    #[garde(range(min = MIN_PART_SIZE_BYTES, max = MAX_PART_SIZE_BYTES))]
    pub large_part_size: u64,
    /// Above this size the large part size applies (10 GiB).
    #[serde(default = "d_large_threshold")]
    #[garde(range(min = 1))]
    pub large_threshold: u64,
    /// The attachment size ceiling (5 GiB).
    #[serde(default = "d_attachment_max")]
    #[garde(range(min = 1))]
    pub attachment_max: u64,
    /// Lifetime of an upload URL in seconds (1 hour, capped at the upload's expiry).
    #[serde(default = "d_url_ttl_s")]
    #[garde(range(min = 1, max = 604_800))]
    pub url_ttl_s: u64,
    /// Lifetime of a download URL in seconds (5 minutes).
    #[serde(default = "d_download_ttl_s")]
    #[garde(range(min = 1, max = 604_800))]
    pub download_ttl_s: u64,
}

impl Default for FilesLimits {
    fn default() -> Self {
        Self {
            single_max: d_single_max(),
            part_size: d_part_size(),
            large_part_size: d_large_part_size(),
            large_threshold: d_large_threshold(),
            attachment_max: d_attachment_max(),
            url_ttl_s: d_url_ttl_s(),
            download_ttl_s: d_download_ttl_s(),
        }
    }
}

impl FilesLimits {
    /// Checks the combinations a field-wise range cannot: no size the service accepts needs more
    /// than [`MAX_PARTS`] parts.
    ///
    /// # Errors
    /// A message naming the offending limit.
    pub fn check_part_counts(&self) -> Result<(), String> {
        let ceiling = self.attachment_max;
        let small_top = ceiling.min(self.large_threshold);
        if small_top > self.single_max && small_top.div_ceil(self.part_size) > u64::from(MAX_PARTS)
        {
            return Err(format!(
                "part_size {} needs more than {MAX_PARTS} parts below large_threshold",
                self.part_size
            ));
        }
        if ceiling > self.large_threshold
            && ceiling.div_ceil(self.large_part_size) > u64::from(MAX_PARTS)
        {
            return Err(format!(
                "large_part_size {} needs more than {MAX_PARTS} parts at attachment_max",
                self.large_part_size
            ));
        }
        Ok(())
    }
}

/// Which ffmpeg toolchain packages media (`[files.media] toolchain`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolchainMode {
    /// Nothing runs; packaging answers `toolchain_unavailable`.
    #[default]
    None,
    /// `ffmpeg` and `ffprobe` binaries, for a server that runs inside a container that has them.
    Process,
    /// Each tool in a throwaway container of the `wrapt-media` image.
    Docker,
}

const fn default_step_timeout_s() -> u64 {
    7200
}

fn default_ffmpeg() -> String {
    "ffmpeg".to_owned()
}

fn default_ffprobe() -> String {
    "ffprobe".to_owned()
}

fn default_docker() -> String {
    "docker".to_owned()
}

/// The `[files.media]` section (CC3 plan D1, D2): the packaging toolchain and the grant key.
#[derive(Debug, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct MediaConfig {
    /// `none` (default), `process` or `docker`.
    #[serde(default)]
    #[garde(skip)]
    pub toolchain: ToolchainMode,
    /// The ffmpeg binary of the `process` mode.
    #[serde(default = "default_ffmpeg")]
    #[garde(length(min = 1, max = 512))]
    pub ffmpeg: String,
    /// The ffprobe binary of the `process` mode.
    #[serde(default = "default_ffprobe")]
    #[garde(length(min = 1, max = 512))]
    pub ffprobe: String,
    /// The Docker CLI of the `docker` mode.
    #[serde(default = "default_docker")]
    #[garde(length(min = 1, max = 512))]
    pub docker: String,
    /// The image of the `docker` mode, e.g. `wrapt-media:dev`. Never pulled.
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 256)))]
    pub image: Option<String>,
    /// Where packaging jobs create their scratch directories; the system temp directory when
    /// unset. With `docker` it must be a directory the Docker daemon can mount.
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 1024)))]
    pub work_dir: Option<String>,
    /// The HMAC key of playback grants, at least 32 characters. Required outside development; in
    /// development a random per-process key is used when it is unset.
    #[serde(default, deserialize_with = "wrapt_config::empty_is_unset")]
    #[garde(dive, custom(check_grant_key))]
    pub grant_key: Option<Secret>,
    /// The time limit of one ffmpeg or ffprobe run, in seconds (2 hours).
    #[serde(default = "default_step_timeout_s")]
    #[garde(range(min = 1, max = 86_400))]
    pub step_timeout_s: u64,
}

fn check_grant_key(key: &Option<Secret>, _ctx: &()) -> garde::Result {
    match key {
        Some(secret) if secret.expose().len() < 32 => {
            Err(garde::Error::new("must be at least 32 characters"))
        }
        _ => Ok(()),
    }
}

impl Default for MediaConfig {
    fn default() -> Self {
        Self {
            toolchain: ToolchainMode::None,
            ffmpeg: default_ffmpeg(),
            ffprobe: default_ffprobe(),
            docker: default_docker(),
            image: None,
            work_dir: None,
            grant_key: None,
            step_timeout_s: default_step_timeout_s(),
        }
    }
}

impl MediaConfig {
    /// The toolchain this section configures.
    #[must_use]
    pub fn toolchain(&self) -> std::sync::Arc<dyn crate::media::MediaToolchain> {
        use crate::media::{DockerToolchain, NoToolchain, ProcessToolchain};
        match self.toolchain {
            ToolchainMode::None => std::sync::Arc::new(NoToolchain),
            ToolchainMode::Process => {
                std::sync::Arc::new(ProcessToolchain::new(&self.ffmpeg, &self.ffprobe))
            }
            ToolchainMode::Docker => {
                std::sync::Arc::new(DockerToolchain::new(&self.docker, self.image.clone()))
            }
        }
    }

    /// Sets a random per-process grant key when none is configured (development only: a restart
    /// invalidates the grants issued before it).
    pub fn ensure_development_grant_key(&mut self) {
        if self.grant_key.is_none() {
            let mut bytes = [0u8; 32];
            if getrandom::fill(&mut bytes).is_ok() {
                let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
                self.grant_key = Some(Secret::new(hex));
            }
        }
    }
}

/// Which object store backs files (`[files] backend`, OS3c plan D7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilesBackend {
    /// An S3-compatible store (`[files.s3]`).
    S3,
    /// The local-disk store (`[files.local]`).
    Local,
}

const fn default_blob_listen() -> std::net::SocketAddr {
    std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 8090)
}

fn default_blob_origin() -> String {
    "http://127.0.0.1:8090".to_owned()
}

/// The `[files.local]` section (OS3c plan D1, D4, D5): the local-disk store and its blob origin.
#[derive(Debug, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct LocalConfig {
    /// The directory objects live under.
    #[garde(length(min = 1, max = 4096))]
    pub dir: String,
    /// The address of the blob listener.
    #[serde(default = "default_blob_listen")]
    #[garde(skip)]
    pub blob_listen: std::net::SocketAddr,
    /// The origin browsers reach the blob listener at; signed URLs name it.
    #[serde(default = "default_blob_origin")]
    #[garde(custom(valid_endpoint))]
    pub blob_origin: String,
    /// The HMAC key of signed URLs, at least 32 characters; when unset a random key is persisted
    /// in `<dir>/.signing-key`.
    #[serde(default)]
    #[garde(dive, custom(check_grant_key))]
    pub signing_key: Option<Secret>,
}

/// The `[files]` section (plan D5). `s3` is absent when files are not enabled.
#[derive(Debug, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct FilesConfig {
    /// Buckets are `<prefix>-<purpose>`: `harness-dev-files`.
    #[garde(custom(valid_bucket_prefix))]
    pub bucket_prefix: String,
    /// Create missing buckets at start (development only; the composition refuses otherwise).
    #[serde(default)]
    #[garde(skip)]
    pub create_buckets: bool,
    /// A pending upload expires this many seconds after registration (24 h).
    #[serde(default = "default_upload_ttl_s")]
    #[garde(range(min = 60, max = 2_592_000))]
    pub upload_ttl_s: u64,
    /// How long the service waits for writes it started or authorised before deleting their
    /// keys (D12, 1 h).
    #[serde(default = "default_settle_s")]
    #[garde(range(max = 604_800))]
    pub settle_s: u64,
    /// An ingest attempt still open this many seconds after it started is aborted by the sweep
    /// (6 h, above the 2-hour fetch job timeout).
    #[serde(default = "default_ingest_ttl_s")]
    #[garde(range(min = 60, max = 604_800))]
    pub ingest_ttl_s: u64,
    /// Size and lifetime limits.
    #[serde(default)]
    #[garde(dive, custom(check_limits))]
    pub limits: FilesLimits,
    /// The store; files are enabled only when this section resolves.
    #[serde(default)]
    #[garde(dive)]
    pub s3: Option<S3Config>,
    /// The backend; when unset it is S3 if `[files.s3]` is present, else files are off.
    #[serde(default)]
    #[garde(skip)]
    pub backend: Option<FilesBackend>,
    /// The local-disk store (`backend = "local"`).
    #[serde(default)]
    #[garde(dive)]
    pub local: Option<LocalConfig>,
    /// Media packaging and playback grants. Boxed: `FilesConfig` is moved through large async
    /// builds, and this section is the bulk of it.
    #[serde(default)]
    #[garde(dive)]
    pub media: Box<MediaConfig>,
}

impl FilesConfig {
    /// Cross-field checks, as field messages for the app's config report.
    #[must_use]
    pub fn check(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.backend == Some(FilesBackend::Local) && self.local.is_none() {
            out.push("files.backend = \"local\" needs a [files.local] section".to_owned());
        }
        if self.backend == Some(FilesBackend::S3) && self.s3.is_none() {
            out.push("files.backend = \"s3\" needs a [files.s3] section".to_owned());
        }
        out.extend(self.s3.as_ref().and_then(|s3| s3.credentials_mode().err()));
        out
    }

    /// The backend in use: the explicit `backend`, else S3 when `[files.s3]` is set, else none.
    #[must_use]
    pub fn backend(&self) -> Option<FilesBackend> {
        self.backend
            .or_else(|| self.s3.as_ref().map(|_| FilesBackend::S3))
    }

    /// The blob origin of the local backend; `None` for any other.
    #[must_use]
    pub fn blob_origin(&self) -> Option<&str> {
        match (self.backend(), &self.local) {
            (Some(FilesBackend::Local), Some(local)) => Some(local.blob_origin.as_str()),
            _ => None,
        }
    }

    /// Whether this process creates its buckets and their expiry rules: `create_buckets` in
    /// development for S3 (or no backend), always for the local backend.
    #[must_use]
    pub fn provisions_buckets(&self, development: bool) -> bool {
        match self.backend() {
            Some(FilesBackend::Local) => true,
            _ => self.create_buckets && development,
        }
    }

    /// A configuration with the defaults and no store.
    #[must_use]
    pub fn new(bucket_prefix: impl Into<String>) -> Self {
        Self {
            bucket_prefix: bucket_prefix.into(),
            create_buckets: false,
            upload_ttl_s: default_upload_ttl_s(),
            settle_s: default_settle_s(),
            ingest_ttl_s: default_ingest_ttl_s(),
            limits: FilesLimits::default(),
            s3: None,
            backend: None,
            local: None,
            media: Box::default(),
        }
    }

    /// The bucket for the attachment and image purposes: `<bucket_prefix>-files`.
    #[must_use]
    pub fn bucket(&self) -> String {
        format!("{}-files", self.bucket_prefix)
    }

    /// The bucket for the `media` purpose: `<bucket_prefix>-media`.
    #[must_use]
    pub fn media_bucket(&self) -> String {
        format!("{}-media", self.bucket_prefix)
    }
}

fn check_limits(limits: &FilesLimits, _ctx: &()) -> garde::Result {
    limits.check_part_counts().map_err(garde::Error::new)
}

fn valid_bucket_prefix(value: &str, _ctx: &()) -> garde::Result {
    let ok = (1..=48).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !value.starts_with('-');
    if ok {
        Ok(())
    } else {
        Err(garde::Error::new(
            "must be 1-48 characters of a-z, 0-9 and '-', not starting with '-'",
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::ops::Not as _;

    use super::*;

    fn parse(json: &str) -> S3Config {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn an_empty_grant_key_is_the_same_as_an_absent_one() {
        let media: MediaConfig = serde_json::from_str(r#"{"grant_key":""}"#).unwrap();
        assert!(media.grant_key.is_none());
        media.validate().unwrap();
        let short: MediaConfig = serde_json::from_str(r#"{"grant_key":"short"}"#).unwrap();
        assert!(short.validate().is_err(), "a short key is still refused");
    }

    #[test]
    fn defaults_and_validation() {
        let cfg = parse(
            r#"{"endpoint":"http://127.0.0.1:3900","region":"garage",
                "access_key_id":"GK0","secret_access_key":"s"}"#,
        );
        cfg.validate().unwrap();
        assert!(cfg.force_path_style);
        assert_eq!(cfg.operation_timeout_s, 120);
        assert_eq!(cfg.public_endpoint(), "http://127.0.0.1:3900");
        let public = parse(
            r#"{"endpoint":"http://garage:3900","public_endpoint":"http://127.0.0.1:3900",
                "region":"garage","access_key_id":"a","secret_access_key":"b"}"#,
        );
        public.validate().unwrap();
        assert_eq!(public.public_endpoint(), "http://127.0.0.1:3900");
    }

    #[test]
    fn rejects_bad_values() {
        for bad in [
            r#"{"endpoint":"garage:3900","region":"g","access_key_id":"a","secret_access_key":"b"}"#,
            r#"{"endpoint":"http://x/","region":"g","access_key_id":"a","secret_access_key":"b"}"#,
            r#"{"endpoint":"http://x","region":"","access_key_id":"a","secret_access_key":"b"}"#,
            r#"{"endpoint":"http://x","region":"g","operation_timeout_s":0,"access_key_id":"a","secret_access_key":"b"}"#,
            r#"{"endpoint":"http://x","public_endpoint":"nope","region":"g","access_key_id":"a","secret_access_key":"b"}"#,
        ] {
            assert!(parse(bad).validate().is_err(), "{bad}");
        }
    }

    #[test]
    fn both_keys_select_static_credentials_and_neither_the_default_chain() {
        let keys = parse(
            r#"{"endpoint":"http://x","region":"g","access_key_id":"a","secret_access_key":"b"}"#,
        );
        assert_eq!(keys.credentials_mode(), Ok(CredentialsMode::Static));
        for none in [
            r#"{"endpoint":"https://s3.eu-west-1.amazonaws.com","region":"eu-west-1"}"#,
            r#"{"endpoint":"http://s3.example","region":"g","access_key_id":"","secret_access_key":""}"#,
        ] {
            let cfg = parse(none);
            cfg.validate().unwrap();
            assert_eq!(
                cfg.credentials_mode(),
                Ok(CredentialsMode::DefaultChain),
                "{none}"
            );
        }
    }

    #[test]
    fn one_key_without_the_other_is_a_config_error() {
        for half in [
            r#"{"endpoint":"http://x","region":"g","access_key_id":"a"}"#,
            r#"{"endpoint":"http://x","region":"g","secret_access_key":"b"}"#,
            r#"{"endpoint":"http://x","region":"g","access_key_id":"a","secret_access_key":""}"#,
        ] {
            assert!(parse(half).credentials_mode().is_err(), "{half}");
            let mut files = FilesConfig::new("harness-dev");
            files.s3 = Some(parse(half));
            assert_eq!(files.check().len(), 1, "{half}");
        }
        assert!(FilesConfig::new("harness-dev").check().is_empty());
    }

    #[test]
    fn the_secrets_are_redacted() {
        let cfg = parse(
            r#"{"endpoint":"http://x","region":"g","access_key_id":"AKIDEXAMPLE","secret_access_key":"hunter2"}"#,
        );
        let shown = format!("{cfg:?}");
        assert!(
            !shown.contains("hunter2") && !shown.contains("AKIDEXAMPLE"),
            "{shown}"
        );
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(
            !json.contains("hunter2") && !json.contains("AKIDEXAMPLE"),
            "{json}"
        );
    }

    fn files(json: &str) -> FilesConfig {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn files_defaults_follow_the_adr() {
        let cfg = files(r#"{"bucket_prefix":"harness-dev"}"#);
        cfg.validate().unwrap();
        assert!(!cfg.create_buckets);
        assert_eq!(cfg.upload_ttl_s, 86_400);
        assert_eq!(cfg.settle_s, 3600);
        assert!(cfg.s3.is_none());
        assert_eq!(cfg.limits, FilesLimits::default());
        assert_eq!(cfg.limits.single_max, 100 * 1024 * 1024);
        assert_eq!(cfg.limits.part_size, 16 * 1024 * 1024);
        assert_eq!(cfg.limits.large_part_size, 64 * 1024 * 1024);
        assert_eq!(cfg.limits.large_threshold, 10 * 1024 * 1024 * 1024);
        assert_eq!(cfg.limits.attachment_max, 5 * 1024 * 1024 * 1024);
        assert_eq!(cfg.limits.url_ttl_s, 3600);
        assert_eq!(cfg.limits.download_ttl_s, 300);
        assert_eq!(cfg.bucket(), "harness-dev-files");
        assert_eq!(cfg.media_bucket(), "harness-dev-media");
        assert_eq!(cfg.ingest_ttl_s, 6 * 3600);
        assert_eq!(FilesConfig::new("x").bucket(), "x-files");
        FilesConfig::new("x").validate().unwrap();
    }

    #[test]
    fn files_rejects_bad_values() {
        for bad in [
            r#"{"bucket_prefix":""}"#,
            r#"{"bucket_prefix":"Upper"}"#,
            r#"{"bucket_prefix":"-x"}"#,
            r#"{"bucket_prefix":"x","upload_ttl_s":1}"#,
            r#"{"bucket_prefix":"x","limits":{"part_size":1048576}}"#,
            r#"{"bucket_prefix":"x","limits":{"part_size":5497558138881}}"#,
            r#"{"bucket_prefix":"x","limits":{"large_part_size":1}}"#,
            // 5 GiB in 5 MiB parts is 1,024 parts, but 5 TiB would not be.
            r#"{"bucket_prefix":"x","limits":{"part_size":5242880,"attachment_max":1099511627776,"large_threshold":1099511627776}}"#,
            r#"{"bucket_prefix":"x","limits":{"large_part_size":5242880,"attachment_max":1099511627776}}"#,
        ] {
            assert!(files(bad).validate().is_err(), "{bad}");
        }
        assert!(serde_json::from_str::<FilesConfig>(r#"{"bucket_prefix":"x","nope":1}"#).is_err());
        assert!(
            serde_json::from_str::<FilesConfig>(r#"{"bucket_prefix":"x","limits":{"nope":1}}"#)
                .is_err()
        );
    }

    #[test]
    fn files_accepts_small_test_sizes_and_validates_the_store_section() {
        let cfg = files(
            r#"{"bucket_prefix":"t1","limits":{"single_max":1000,"part_size":5242880,
                "attachment_max":104857600,"large_threshold":104857600},
                "s3":{"endpoint":"http://s3.example","region":"g","access_key_id":"a","secret_access_key":"b"}}"#,
        );
        cfg.validate().unwrap();
        let bad = files(
            r#"{"bucket_prefix":"t1","s3":{"endpoint":"nope","region":"g",
                "access_key_id":"a","secret_access_key":"b"}}"#,
        );
        assert!(bad.validate().is_err());
    }

    #[test]
    fn media_defaults_and_validation() {
        let cfg = files(r#"{"bucket_prefix":"x"}"#);
        cfg.validate().unwrap();
        assert_eq!(cfg.media.toolchain, ToolchainMode::None);
        assert!(!cfg.media.toolchain().status().available);
        assert_eq!(cfg.media.ffmpeg, "ffmpeg");
        assert_eq!(cfg.media.docker, "docker");
        assert!(cfg.media.image.is_none() && cfg.media.grant_key.is_none());
        assert_eq!(cfg.media.step_timeout_s, 7200);

        let docker = files(
            r#"{"bucket_prefix":"x","media":{"toolchain":"docker","image":"wrapt-media:dev"}}"#,
        );
        docker.validate().unwrap();
        let status = docker.media.toolchain().status();
        assert_eq!((status.mode.as_str(), status.available), ("docker", true));
        // Docker without an image is configured but not available.
        let no_image = files(r#"{"bucket_prefix":"x","media":{"toolchain":"docker"}}"#);
        no_image.validate().unwrap();
        assert!(!no_image.media.toolchain().status().available);
        let process = files(r#"{"bucket_prefix":"x","media":{"toolchain":"process"}}"#);
        assert_eq!(process.media.toolchain().status().mode, "process");

        for bad in [
            r#"{"bucket_prefix":"x","media":{"toolchain":"podman"}}"#,
            r#"{"bucket_prefix":"x","media":{"nope":1}}"#,
            r#"{"bucket_prefix":"x","media":{"grant_key":"short"}}"#,
            r#"{"bucket_prefix":"x","media":{"step_timeout_s":0}}"#,
            r#"{"bucket_prefix":"x","media":{"image":""}}"#,
        ] {
            assert!(
                serde_json::from_str::<FilesConfig>(bad)
                    .is_ok_and(|c| c.validate().is_ok())
                    .not(),
                "{bad}"
            );
        }
    }

    #[test]
    fn local_backend_parses_with_defaults() {
        let cfg = files(
            r#"{"bucket_prefix":"x","backend":"local","local":{"dir":"/var/lib/wrapt/files"}}"#,
        );
        cfg.validate().unwrap();
        assert!(cfg.check().is_empty());
        assert_eq!(cfg.backend(), Some(FilesBackend::Local));
        let local = cfg.local.as_ref().unwrap();
        assert_eq!(local.blob_listen.to_string(), "127.0.0.1:8090");
        assert_eq!(cfg.blob_origin(), Some("http://127.0.0.1:8090"));
        assert!(local.signing_key.is_none());
    }

    #[test]
    fn local_backend_refusals() {
        for bad in [
            r#"{"bucket_prefix":"x","backend":"disk"}"#,
            r#"{"bucket_prefix":"x","backend":"local","local":{}}"#,
            r#"{"bucket_prefix":"x","backend":"local","local":{"dir":"d","nope":1}}"#,
            r#"{"bucket_prefix":"x","backend":"local","local":{"dir":"d","signing_key":"short"}}"#,
            r#"{"bucket_prefix":"x","backend":"local","local":{"dir":"d","blob_origin":"http://b.example/"}}"#,
            r#"{"bucket_prefix":"x","backend":"local","local":{"dir":"d","blob_origin":"b.example"}}"#,
            r#"{"bucket_prefix":"x","backend":"local","local":{"dir":""}}"#,
        ] {
            assert!(
                serde_json::from_str::<FilesConfig>(bad)
                    .is_ok_and(|c| c.validate().is_ok())
                    .not(),
                "{bad}"
            );
        }
        let long = "k".repeat(32);
        let ok = files(&format!(
            r#"{{"bucket_prefix":"x","backend":"local","local":{{"dir":"d","signing_key":"{long}"}}}}"#
        ));
        ok.validate().unwrap();
    }

    #[test]
    fn backend_must_match_its_section() {
        let local = files(r#"{"bucket_prefix":"x","backend":"local"}"#);
        assert_eq!(local.check().len(), 1);
        assert_eq!(local.blob_origin(), None);
        let s3 = files(r#"{"bucket_prefix":"x","backend":"s3"}"#);
        assert_eq!(s3.check().len(), 1);
        assert!(files(r#"{"bucket_prefix":"x"}"#).check().is_empty());
    }

    #[test]
    fn backend_defaults_to_s3_when_the_section_is_set() {
        let none = files(r#"{"bucket_prefix":"x"}"#);
        assert_eq!(none.backend(), None);
        let s3 =
            files(r#"{"bucket_prefix":"x","s3":{"endpoint":"http://s3.example","region":"g"}}"#);
        assert_eq!(s3.backend(), Some(FilesBackend::S3));
        assert_eq!(s3.blob_origin(), None);
        // `backend` wins over a present `[files.s3]`.
        let both = files(
            r#"{"bucket_prefix":"x","backend":"local","local":{"dir":"d"},
                "s3":{"endpoint":"http://s3.example","region":"g"}}"#,
        );
        assert_eq!(both.backend(), Some(FilesBackend::Local));
    }

    #[test]
    fn provisioning_rule() {
        let mut s3 = files(r#"{"bucket_prefix":"x","create_buckets":true}"#);
        assert!(s3.provisions_buckets(true));
        assert!(!s3.provisions_buckets(false));
        s3.create_buckets = false;
        assert!(!s3.provisions_buckets(true));
        let local = files(r#"{"bucket_prefix":"x","backend":"local","local":{"dir":"d"}}"#);
        assert!(!local.create_buckets);
        assert!(local.provisions_buckets(false) && local.provisions_buckets(true));
    }

    #[test]
    fn the_development_grant_key_is_random_and_redacted() {
        let mut media = MediaConfig::default();
        media.ensure_development_grant_key();
        let first = media.grant_key.as_ref().unwrap().expose().to_owned();
        assert!(first.len() >= 32);
        media.ensure_development_grant_key();
        assert_eq!(
            media.grant_key.as_ref().unwrap().expose(),
            first,
            "kept once set"
        );
        let mut other = MediaConfig::default();
        other.ensure_development_grant_key();
        assert_ne!(other.grant_key.as_ref().unwrap().expose(), first);
        assert!(!format!("{media:?}").contains(&first));
        assert!(!serde_json::to_string(&media).unwrap().contains(&first));
    }
}
