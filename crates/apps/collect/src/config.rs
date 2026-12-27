//! Static configuration of the edge: `config/collect/default.toml`, `<env>.toml` and
//! `WRAPT__SECTION__KEY` variables, loaded by [`wrapt_config::Loader`].

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use garde::Validate;
use serde::Deserialize;
use wrapt_config::{ConfigError, Loader, Secret};
use wrapt_telemetry::TelemetryConfig;

/// The default directory of the edge's configuration files, relative to the working directory.
pub const CONFIG_DIR: &str = "config/collect";

/// The whole configuration. The top level tolerates unknown sections, because Compose and
/// `.env` hand the edge the app's variables too (`WRAPT__DB__URL`, ...); the edge's own
/// sections deny unknown fields.
#[derive(Debug, Deserialize, Validate)]
pub struct EdgeConfig {
    /// The `[collect]` section.
    #[garde(dive)]
    pub collect: CollectConfig,
    /// The `[telemetry]` section.
    #[serde(default)]
    #[garde(skip)]
    pub telemetry: TelemetryConfig,
}

/// The `[collect]` section.
#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct CollectConfig {
    /// The listener address, for example `127.0.0.1:8090`.
    #[garde(custom(valid_listen))]
    pub listen: String,
    /// How many trusted proxies sit in front of the edge: the client address is then the entry
    /// that many places from the right of `X-Forwarded-For`; `0` uses the socket address.
    #[serde(default)]
    #[garde(range(max = 16))]
    pub trusted_proxy_hops: u8,
    /// Trust the CDN's country and region headers instead of the geo database (the edge is only
    /// reachable through that CDN).
    #[serde(default)]
    #[garde(skip)]
    pub trust_country_header: bool,
    /// The header that carries the viewer's country code.
    #[serde(default = "default_country_header")]
    #[garde(length(min = 1))]
    pub country_header: String,
    /// The header that carries the viewer's region (subdivision) code, without the country.
    #[serde(default = "default_region_header")]
    #[garde(length(min = 1))]
    pub region_header: String,
    /// The `[collect.geo]` section.
    #[serde(default)]
    #[garde(skip)]
    pub geo: GeoConfig,
    /// The `[collect.bots]` section.
    #[serde(default)]
    #[garde(skip)]
    pub bots: BotsConfig,
    /// The `[collect.snapshot]` section.
    #[serde(default)]
    #[garde(skip)]
    pub snapshot: SnapshotConfig,
    /// The `[collect.batch]` section.
    #[serde(default)]
    #[garde(dive)]
    pub batch: BatchConfig,
    /// The `[collect.clickhouse]` section.
    #[serde(default)]
    #[garde(skip)]
    pub clickhouse: ClickHouseSinkConfig,
    /// The `[collect.archive]` section.
    #[serde(default)]
    #[garde(skip)]
    pub archive: ArchiveConfig,
    /// The `[collect.policy]` section.
    #[serde(default)]
    #[garde(skip)]
    pub policy: PolicyConfig,
    /// The `[collect.scripts]` section.
    #[serde(default)]
    #[garde(skip)]
    pub scripts: ScriptsConfig,
    /// The pepper that keys the registry's `hash` pii rule (HMAC-SHA256, ADR-0019). The same
    /// secret as the app's `[analytics] email_pepper`; environment variable
    /// `WRAPT__COLLECT__PII_PEPPER`. Empty: a `hash` rule removes the property.
    #[serde(default = "empty_secret")]
    #[garde(skip)]
    pub pii_pepper: Secret,
    /// The pod name; the archive appends a random incarnation id to it.
    #[serde(default = "default_pod_name")]
    #[garde(length(min = 1, max = 64))]
    pub pod_name: String,
}

fn default_pod_name() -> String {
    "collect".to_owned()
}

/// The `[collect.policy]` section: the Ed25519 key that signs `/_hx/policy` (plan DT3 D13).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyConfig {
    /// The 32-byte seed, base64 (`wrapt-collect keygen` prints one); empty = no signing, the
    /// policy route answers 503.
    #[serde(default = "empty_secret")]
    pub signing_key: Secret,
    /// The `kid` of the signing key.
    #[serde(default = "default_key_id")]
    pub key_id: String,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            signing_key: empty_secret(),
            key_id: default_key_id(),
        }
    }
}

fn default_key_id() -> String {
    "policy-1".to_owned()
}

/// The `[collect.scripts]` section: the built tracker files the edge serves (plan DT3 D13).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptsConfig {
    /// The tracker's `dist/` folder: `s.js`, `a.js`, `f.js`.
    #[serde(default = "default_scripts_dir")]
    pub dir: PathBuf,
    /// The flags SDK's `dist/` folder: `x.js`, `sx.js`.
    #[serde(default = "default_flags_dir")]
    pub flags_dir: PathBuf,
}

impl Default for ScriptsConfig {
    fn default() -> Self {
        Self {
            dir: default_scripts_dir(),
            flags_dir: default_flags_dir(),
        }
    }
}

fn default_scripts_dir() -> PathBuf {
    PathBuf::from("sdks/analytics-web/dist")
}

fn default_flags_dir() -> PathBuf {
    PathBuf::from("sdks/flags-web/dist")
}

/// The `[collect.snapshot]` section: where the edge pulls its configuration snapshot from
/// (the monolith's internal listener, plan DT3 D2).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotConfig {
    /// The snapshot URL; empty = the edge never becomes ready.
    #[serde(default)]
    pub url: String,
    /// The service-account token (`hrn_sat_...`).
    #[serde(default = "empty_secret")]
    pub token: Secret,
    /// Seconds between refreshes.
    #[serde(default = "default_refresh_secs")]
    pub refresh_secs: u64,
    /// Timeout of one request, in seconds.
    #[serde(default = "default_snapshot_timeout_secs")]
    pub timeout_secs: u64,
}

impl Default for SnapshotConfig {
    fn default() -> Self {
        Self {
            url: String::new(),
            token: empty_secret(),
            refresh_secs: default_refresh_secs(),
            timeout_secs: default_snapshot_timeout_secs(),
        }
    }
}

fn empty_secret() -> Secret {
    Secret::new("")
}

const fn default_refresh_secs() -> u64 {
    30
}

const fn default_snapshot_timeout_secs() -> u64 {
    10
}

/// The `[collect.batch]` section: sealing, queue and retry limits (plan DT3 D5, D6).
#[derive(Debug, Clone, Deserialize, Validate)]
#[serde(deny_unknown_fields, default)]
pub struct BatchConfig {
    /// A batch seals this many milliseconds after its first row.
    #[garde(range(min = 1, max = 60_000))]
    pub max_age_ms: u64,
    /// A batch seals at this many rows.
    #[garde(range(min = 1, max = 1_000_000))]
    pub max_rows: usize,
    /// A batch seals at this many bytes (estimated).
    #[garde(range(min = 1024))]
    pub max_bytes: u64,
    /// The queue bound over open, sealed and retrying batches.
    #[garde(range(min = 1024))]
    pub queue_bytes: u64,
    /// A batch that is not durable is retried this long, then dropped.
    #[garde(range(min = 1, max = 86_400))]
    pub retry_window_secs: u64,
    /// First retry delay, milliseconds; doubles up to `retry_max_ms`.
    #[garde(range(min = 1))]
    pub retry_initial_ms: u64,
    /// Longest retry delay, milliseconds.
    #[garde(range(min = 1))]
    pub retry_max_ms: u64,
    /// One sink call (a ClickHouse insert or an S3 put) is abandoned after this many seconds.
    #[garde(range(min = 1, max = 600))]
    pub sink_timeout_secs: u64,
    /// Graceful shutdown waits this long for batches in flight.
    #[garde(range(min = 0, max = 600))]
    pub shutdown_grace_secs: u64,
}

impl Default for BatchConfig {
    fn default() -> Self {
        Self {
            max_age_ms: 500,
            max_rows: 5_000,
            max_bytes: 4 * 1024 * 1024,
            queue_bytes: 256 * 1024 * 1024,
            retry_window_secs: 600,
            retry_initial_ms: 200,
            retry_max_ms: 5_000,
            sink_timeout_secs: 30,
            shutdown_grace_secs: 30,
        }
    }
}

/// The `[collect.clickhouse]` section.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClickHouseSinkConfig {
    /// The HTTP endpoint, for example `http://127.0.0.1:8123`.
    #[serde(default)]
    pub url: String,
    /// The user.
    #[serde(default = "default_ch_user")]
    pub user: String,
    /// The password.
    #[serde(default = "empty_secret")]
    pub password: Secret,
    /// The analytics database.
    #[serde(default = "default_ch_database")]
    pub database: String,
}

impl Default for ClickHouseSinkConfig {
    fn default() -> Self {
        Self {
            url: String::new(),
            user: default_ch_user(),
            password: empty_secret(),
            database: default_ch_database(),
        }
    }
}

fn default_ch_user() -> String {
    "harness".to_owned()
}

fn default_ch_database() -> String {
    "analytics".to_owned()
}

/// The `[collect.archive]` section: the S3-compatible store of the batch archive (plan DT3 D3).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveConfig {
    /// The endpoint, for example `http://127.0.0.1:3900`.
    #[serde(default)]
    pub endpoint: String,
    /// The region.
    #[serde(default = "default_region")]
    pub region: String,
    /// Static access key id; empty, with an empty secret, to use the AWS default credential chain.
    #[serde(default = "empty_secret")]
    pub access_key_id: Secret,
    /// Static secret access key; set together with `access_key_id`.
    #[serde(default = "empty_secret")]
    pub secret_access_key: Secret,
    /// The 30-day bucket of events, consent records and manifests.
    #[serde(default = "default_events_bucket")]
    pub events_bucket: String,
    /// The 7-day bucket of identify traits.
    #[serde(default = "default_pii_bucket")]
    pub pii_bucket: String,
    /// Path-style addressing (Garage, MinIO).
    #[serde(default = "default_true")]
    pub force_path_style: bool,
}

impl Default for ArchiveConfig {
    fn default() -> Self {
        Self {
            endpoint: String::new(),
            region: default_region(),
            access_key_id: empty_secret(),
            secret_access_key: empty_secret(),
            events_bucket: default_events_bucket(),
            pii_bucket: default_pii_bucket(),
            force_path_style: true,
        }
    }
}

fn default_region() -> String {
    "us-east-1".to_owned()
}

fn default_events_bucket() -> String {
    "harness-dev-analytics-raw".to_owned()
}

fn default_pii_bucket() -> String {
    "harness-dev-analytics-pii".to_owned()
}

const fn default_true() -> bool {
    true
}

fn default_country_header() -> String {
    "CloudFront-Viewer-Country".to_owned()
}

fn default_region_header() -> String {
    "CloudFront-Viewer-Country-Region".to_owned()
}

/// The `[collect.geo]` section: optional MaxMind-format databases (never downloaded by the
/// edge or by tests). A missing path leaves the fields empty.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GeoConfig {
    /// A GeoIP2-City-compatible file (DB-IP Lite City or similar).
    #[serde(default)]
    pub city_db: Option<PathBuf>,
    /// An IPinfo Lite or GeoLite2-ASN-compatible file.
    #[serde(default)]
    pub asn_db: Option<PathBuf>,
}

/// The `[collect.bots]` section.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotsConfig {
    /// An optional file of published crawler CIDR ranges, one per line (`#` comments).
    #[serde(default)]
    pub crawler_ranges: Option<PathBuf>,
}

fn valid_listen(value: &str, _ctx: &()) -> garde::Result {
    value
        .parse::<SocketAddr>()
        .map(|_| ())
        .map_err(|e| garde::Error::new(format!("not a socket address: {e}")))
}

impl CollectConfig {
    /// The listener address (validated at load).
    ///
    /// # Errors
    /// The value is not a socket address.
    pub fn listen_addr(&self) -> Result<SocketAddr, std::net::AddrParseError> {
        self.listen.parse()
    }
}

impl EdgeConfig {
    /// Loads the configuration from `dir` with the given loader environment.
    ///
    /// # Errors
    /// A missing `default.toml`, a parse error or a failed validation.
    pub fn load(loader: &Loader) -> Result<Self, ConfigError> {
        loader.load()
    }

    /// Loads from the process environment and `config/collect` (or `WRAPT_CONFIG_DIR`).
    ///
    /// # Errors
    /// As [`EdgeConfig::load`].
    pub fn from_process() -> Result<Self, ConfigError> {
        let environment =
            crate::env::environment().map_err(|e| ConfigError::Parse(e.to_string()))?;
        let loader = Loader::new().environment(environment);
        let loader = if wrapt_core::legacy_env::var_os("WRAPT_CONFIG_DIR").is_some() {
            loader
        } else {
            loader.dir(Path::new(CONFIG_DIR))
        };
        Self::load(&loader)
    }
}
