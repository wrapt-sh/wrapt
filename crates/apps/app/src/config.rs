//! [`AppConfig`]: the one configuration struct both binaries load (plan D2).
//!
//! ADR-0002 asks for a configuration per binary; the sections are the same for the server and the
//! worker and each reads what it needs, so there is one struct. Every section denies unknown keys
//! and is validated with `garde`. Secrets are [`Secret`]s, so `Debug` and the effective
//! configuration never show them.
//!
//! Layers, lowest to highest precedence: `config/default.toml` (production-safe values only),
//! `config/<WRAPT_ENV>.toml`, then `WRAPT__SECTION__KEY` variables, which
//! [`environment`](crate::env::environment) builds from the process environment, `.env` and the
//! Compose variables.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;

use garde::Validate;
use serde::{Deserialize, Serialize};
use wrapt_config::{ConfigError, Loader, Secret};
pub use wrapt_console::ConsoleConfig;
use wrapt_db::DbConfig;
use wrapt_files::FilesConfig;
use wrapt_http::HttpConfig;
use wrapt_identity::IdentityConfig;
use wrapt_telemetry::TelemetryConfig;

/// The environment name in which the development conveniences are allowed.
pub const DEVELOPMENT: &str = "development";

/// The environment name of a self-hosted server (ADR-0116).
pub const SELFHOST: &str = "selfhost";

/// Whether `[files] create_buckets` applies in the named environment: `development` and
/// `selfhost` (buckets elsewhere come from the infrastructure). Every caller of
/// `FilesConfig::provisions_buckets` passes this, so the rule lives in one place.
#[must_use]
pub fn provisions_buckets_in(env_name: &str) -> bool {
    env_name == DEVELOPMENT || env_name == SELFHOST
}

/// The whole configuration.
#[derive(Debug, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct AppConfig {
    /// `[server]`: the public listener.
    #[serde(default)]
    #[garde(dive)]
    pub server: ServerConfig,
    /// `[web]`: serving the built web app from this process (OS3b, optional).
    #[serde(default)]
    #[garde(skip)]
    pub web: WebConfig,
    /// `[http]`: the HTTP layer stack (required: `app_origin` has no default).
    #[garde(dive)]
    pub http: HttpConfig,
    /// `[db]`: the application pool.
    #[garde(dive)]
    pub db: DbConfig,
    /// `[migrator]`: the credentials of `migrate` and of the DDL pool.
    #[serde(default)]
    #[garde(skip)]
    pub migrator: MigratorConfig,
    /// `[identity]`.
    #[garde(dive)]
    pub identity: IdentityConfig,
    /// `[mail]`: disabled unless a transport is configured.
    #[serde(default)]
    #[garde(dive)]
    pub mail: wrapt_mail::MailConfig,
    /// `[ai]`: disabled unless a nonblank Anthropic key is configured.
    #[serde(default)]
    #[garde(dive)]
    pub ai: wrapt_ai::AiConfig,
    /// `[telemetry]`.
    #[serde(default)]
    #[garde(skip)]
    pub telemetry: TelemetryConfig,
    /// `[worker]`.
    #[serde(default)]
    #[garde(dive)]
    pub worker: WorkerSection,
    /// `[release]`.
    #[serde(default)]
    #[garde(dive)]
    pub release: ReleaseConfig,
    /// `[environment]`.
    #[serde(default)]
    #[garde(skip)]
    pub environment: EnvironmentConfig,
    /// `[files]`: the platform files service (optional; files are enabled only when
    /// `[files.s3]` resolves).
    #[serde(default)]
    #[garde(dive)]
    pub files: Option<FilesConfig>,
    /// `[clickhouse]`: the analytics store (optional; an absent section or an empty `url` means
    /// not configured and the app runs without it, DT2 plan D3).
    #[serde(default)]
    #[garde(dive)]
    pub clickhouse: Option<wrapt_clickhouse::ClickHouseConfig>,
    /// `[sandbox]`: what the egress tier may inject for sandboxes (optional).
    #[serde(default)]
    #[garde(dive)]
    pub sandbox: SandboxConfig,
    /// `[threads]`: the Threads module's static configuration (the seat key, the control-plane
    /// service accounts, the repositories and the seat probe's base URLs; AG6a plan D19). Boxed,
    /// as `runners` is: test fixtures hold `AppConfig` in their futures, and an inline section
    /// this size pushes them over clippy's `large_futures` limit.
    #[serde(default)]
    #[garde(dive)]
    pub threads: Box<wrapt_config::ThreadsConfig>,
    /// `[runners]`: runner kinds the server operator switches on in the file (OS4d: the host
    /// runner, off by default, never writable through the API).
    #[serde(default)]
    #[garde(dive)]
    pub runners: Box<wrapt_config::RunnersConfig>,
    /// `[loops]`: the Loops module's static configuration (AG6d: sandbox loop runs).
    #[serde(default)]
    #[garde(skip)]
    pub loops: LoopsConfig,
    /// `[analytics]`: the analytics module's static configuration (the collect edge's accounts).
    #[serde(default)]
    #[garde(skip)]
    pub analytics: AnalyticsConfig,
    /// `[console]`: tickets, private previews, SSH and gateway access (ADR-0053).
    #[serde(default)]
    #[garde(skip)]
    pub console: ConsoleConfig,
    /// `[integrations]`: the integrations service (ADR-0015, SV3 D19): the key provider and master
    /// key, the GitHub App and provider connections. Absent is safe: the service runs
    /// unconfigured (the catalog and lists work, connecting answers `409`).
    #[serde(default)]
    #[garde(dive)]
    pub integrations: wrapt_integrations::IntegrationsConfig,
    /// `[revenue]`: the Revenue module's static configuration (the archive's master key).
    #[serde(default)]
    #[garde(skip)]
    pub revenue: RevenueConfig,
    /// `[privacy]`: the privacy service (ADR-0019, SV7 D10): the tombstone pepper. Optional in
    /// `development` and `test` (a public development pepper is used); required elsewhere.
    #[serde(default)]
    #[garde(skip)]
    pub privacy: wrapt_privacy::PrivacyConfig,
    /// `[relocation]`: moving this instance to another server (OV4f, ADR-0125 section 5): the seal
    /// key, the Postgres tools' directory, the bundle part size and the freeze timeout. Absent is
    /// valid; a self-hosted server without the seal key starts, and connecting a move refuses.
    #[serde(default)]
    #[garde(skip)]
    pub relocation: wrapt_relocation::RelocationConfig,
    /// `[retention]`: how many days each growth table keeps its rows, `0` meaning keep (retention
    /// plan D8). Read by each module's housekeeping job.
    #[serde(default)]
    #[garde(skip)]
    pub retention: wrapt_config::RetentionConfig,
    /// The environment name the configuration was loaded for (`WRAPT_ENV`); set by
    /// [`AppConfig::load`].
    #[serde(skip, default = "development_name")]
    #[garde(skip)]
    env_name: String,
    /// Where the configuration was loaded from; set by [`AppConfig::load`].
    #[serde(skip)]
    #[garde(skip)]
    loaded_from: LoadedFrom,
}

/// What the loader resolved, kept so the managed local runner protects and reads exactly what
/// the server did: the configuration directory (`WRAPT_CONFIG_DIR` from the process
/// environment or `.env`) and the pass-through variables of that same environment.
#[derive(Debug, Clone, Default)]
pub struct LoadedFrom {
    /// The configuration directory that was read.
    pub config_dir: Option<std::path::PathBuf>,
    /// The values of [`crate::local_runner::PASS_THROUGH`] in the environment that was read.
    pub vars: std::collections::BTreeMap<String, String>,
}

fn development_name() -> String {
    DEVELOPMENT.to_owned()
}

/// `[server]`.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    /// The public listener's address.
    #[serde(default = "default_listen")]
    #[garde(skip)]
    pub listen: SocketAddr,
    /// The sandbox listener's address (ADR-0009 "Listener binding"): where agents in sandboxes
    /// reach `POST /mcp` and, later, `/api/internal/*`. Absent by default in every file, so a
    /// run has no second listener unless asked. It must differ from `listen`.
    #[serde(default)]
    #[garde(skip)]
    pub sandbox_listen: Option<SocketAddr>,
    /// The hooks listener's address (ADR-0015, SV3 D11): where providers deliver webhooks
    /// (`POST /v1/{provider}/{token}`, no session, no CSRF). Absent by default in every file, so
    /// a run has no third listener unless asked; expose it to the internet on its own, apart
    /// from `listen`. It must differ from `listen` and `sandbox_listen`.
    #[serde(default)]
    #[garde(skip)]
    pub hooks_listen: Option<SocketAddr>,
    /// Whether `serve` migrates the database itself before it starts (ADR-0003, OS3b D7). Off by
    /// default and refused outside the `selfhost` environment; a shared deployment runs the
    /// migrate job instead.
    #[serde(default)]
    #[garde(skip)]
    pub auto_migrate: bool,
}

/// `[web]`: the built web app served by `wrapt-server` (OS3b). Unset means no static layer:
/// a reverse proxy or the Vite dev server serves the SPA.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WebConfig {
    /// The directory of the built app (`index.html` and `security-headers.json` inside). An empty
    /// string means unset.
    #[serde(default, deserialize_with = "empty_is_none")]
    pub dir: Option<PathBuf>,
    /// Installation-specific origins appended to `connect-src`, `img-src` and `media-src` of the
    /// policy in `security-headers.json` (OS3b D10). Validated when the site loads.
    #[serde(default)]
    pub csp_extra: BTreeMap<String, Vec<String>>,
}

fn empty_is_none<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<PathBuf>, D::Error> {
    let text = Option::<String>::deserialize(d)?;
    Ok(text.filter(|t| !t.trim().is_empty()).map(PathBuf::from))
}

fn default_listen() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 8080))
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            listen: default_listen(),
            sandbox_listen: None,
            hooks_listen: None,
            auto_migrate: false,
        }
    }
}

/// `[sandbox]`: the sandbox control-plane settings.
#[derive(Debug, Default, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct SandboxConfig {
    /// Service-account ids (not token ids) of the egress tier. Each must also hold
    /// `sandbox:admin`. Only these accounts pass `/api/internal/sandbox/egress`, `.../{id}/session`
    /// and `.../egress/records`; a runner's account never does. Empty refuses everyone (fails
    /// closed). A TOML list, or comma-separated ids in `WRAPT__SANDBOX__EGRESS_ACCOUNTS`.
    #[serde(default, deserialize_with = "uuid_list")]
    #[garde(skip)]
    pub egress_accounts: Vec<uuid::Uuid>,
}

/// `[migrator]`: the credentials that may create schemas and partitions.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MigratorConfig {
    /// A connection URL; when absent `[db] url` is used, which only `development` allows.
    #[serde(default)]
    pub url: Option<Secret>,
}

/// `[analytics]`.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AnalyticsConfig {
    /// Service-account ids (not token ids) of the ingestion edge. Each must also hold
    /// `web:admin`. Empty denies the internal snapshot route (fails closed). A TOML list, or
    /// comma-separated ids in an environment variable.
    #[serde(default, deserialize_with = "uuid_list")]
    pub collect_accounts: Vec<uuid::Uuid>,
    /// The pepper of `persons.email_hmac`, the CRM join key (ADR-0082, plan DT3 D20): the
    /// HMAC-SHA256 key shared with CRM, as plain text. Unset leaves `email_hmac` empty and logs
    /// a warning at the first identity run. Environment variable
    /// `WRAPT__ANALYTICS__EMAIL_PEPPER`.
    #[serde(default)]
    pub email_pepper: Option<Secret>,
    /// Free-mail domains that never identify a company (ADR-0066 "maintained in config", plan
    /// DT5c D1). Replaces the built-in list when non-empty; empty or unset keeps it. A TOML
    /// list, or comma-separated domains in an environment variable
    /// (`WRAPT__ANALYTICS__FREE_MAIL_DOMAINS`).
    #[serde(default, deserialize_with = "domain_list")]
    pub free_mail_domains: Vec<String>,
    /// `[analytics.collector]`.
    #[serde(default)]
    pub collector: CollectorConfig,
}

/// `[analytics.collector]`: the collector inside the server, which receives the visits and events
/// of this installation's sites (ADR-0133).
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct CollectorConfig {
    /// Whether `serve` receives visits at `/_hx/` and `/v1/batch`.
    pub enabled: bool,
    /// The Ed25519 seed that signs `/_hx/policy`: 32 random bytes as base64. Unset: that route
    /// answers 503.
    #[serde(deserialize_with = "optional_secret")]
    pub policy_signing_key: Option<Secret>,
    /// The name of that key, which the SDKs look it up by.
    pub policy_key_id: String,
    /// The tracker's built files: `s.js`, `a.js`, `f.js`.
    pub scripts_dir: PathBuf,
    /// The flags SDK's built files: `x.js`, `sx.js`.
    pub flags_dir: PathBuf,
    /// The table that gives the country of an address: a MaxMind-format file, and countries are
    /// enough. The image has one. Without it every visitor's country is unknown, and the
    /// strictest consent mode of the site counts.
    #[serde(deserialize_with = "empty_is_none")]
    pub country_db: Option<PathBuf>,
    /// The most bytes of events that wait to be written. When it is full, events are dropped
    /// and counted.
    pub queue_bytes: u64,
}

impl Default for CollectorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            policy_signing_key: None,
            policy_key_id: "policy-1".to_owned(),
            scripts_dir: PathBuf::from("sdks/analytics-web/dist"),
            flags_dir: PathBuf::from("sdks/flags-web/dist"),
            country_db: None,
            queue_bytes: 32 * 1024 * 1024,
        }
    }
}

impl Clone for CollectorConfig {
    fn clone(&self) -> Self {
        Self {
            enabled: self.enabled,
            policy_signing_key: self
                .policy_signing_key
                .as_ref()
                .map(|s| Secret::new(s.expose().to_owned())),
            policy_key_id: self.policy_key_id.clone(),
            scripts_dir: self.scripts_dir.clone(),
            flags_dir: self.flags_dir.clone(),
            country_db: self.country_db.clone(),
            queue_bytes: self.queue_bytes,
        }
    }
}

/// An empty value is no value: Compose passes `NAME=` for a setting nobody made.
fn optional_secret<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Secret>, D::Error> {
    let text = Option::<String>::deserialize(d)?;
    Ok(text.filter(|t| !t.trim().is_empty()).map(Secret::new))
}

impl Clone for AnalyticsConfig {
    fn clone(&self) -> Self {
        Self {
            collect_accounts: self.collect_accounts.clone(),
            email_pepper: self
                .email_pepper
                .as_ref()
                .map(|s| Secret::new(s.expose().to_owned())),
            free_mail_domains: self.free_mail_domains.clone(),
            collector: self.collector.clone(),
        }
    }
}

fn domain_list<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Domains {
        List(Vec<String>),
        Text(String),
    }
    Ok(match Domains::deserialize(deserializer)? {
        Domains::List(list) => list,
        Domains::Text(text) => text.split(',').map(str::to_owned).collect(),
    })
}

/// `[revenue]`.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RevenueConfig {
    /// `[revenue.archive]`.
    #[serde(default)]
    pub archive: RevenueArchiveConfig,
    /// `[revenue.dbt]`.
    #[serde(default)]
    pub dbt: RevenueDbtConfig,
}

/// Which dbt runner starts revenue builds (plan DT7c D12).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DbtRunnerKind {
    /// No runner: a build cannot start (`runner_unavailable`) and the status says so.
    #[default]
    None,
    /// The `wrapt-dbt` image run through the `docker` CLI (local development; ECS is GO1).
    Docker,
    /// The `wrapt-dbt` image running next to the server as a service (an installation, ADR-0133).
    Service,
}

/// `[revenue.dbt]`: the dbt runner. The ClickHouse password is never here: the Docker runner reads
/// it from the environment variable that `password_env` names and passes it to the container by
/// name; the service has it as its own setting.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RevenueDbtConfig {
    /// `none` (default), `docker` or `service`.
    #[serde(default)]
    pub runner: DbtRunnerKind,
    /// The `wrapt-dbt` image to run, `wrapt-dbt:<tag>`.
    #[serde(default)]
    pub image: Option<String>,
    /// The Docker network the container joins; it must reach ClickHouse.
    #[serde(default)]
    pub network: Option<String>,
    /// ClickHouse host as the container sees it.
    #[serde(default)]
    pub host: Option<String>,
    /// ClickHouse HTTP port (default 8123).
    #[serde(default)]
    pub port: Option<u16>,
    /// The ClickHouse user dbt connects as (default `default`; `revenue_build` at GO1).
    #[serde(default)]
    pub user: Option<String>,
    /// The name of the environment variable that holds that user's password.
    #[serde(default)]
    pub password_env: Option<String>,
    /// `service`: the address of the service, `http://revenue-dbt:8700`.
    #[serde(default)]
    pub url: Option<String>,
    /// `service`: the token it asks for.
    #[serde(default)]
    pub token: Option<Secret>,
}

impl Clone for RevenueDbtConfig {
    fn clone(&self) -> Self {
        Self {
            runner: self.runner,
            image: self.image.clone(),
            network: self.network.clone(),
            host: self.host.clone(),
            port: self.port,
            user: self.user.clone(),
            password_env: self.password_env.clone(),
            url: self.url.clone(),
            token: self
                .token
                .as_ref()
                .map(|s| Secret::new(s.expose().to_owned())),
        }
    }
}

/// `[revenue.archive]`: how the raw Stripe archive seals customer PII (plan DT7c D8).
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RevenueArchiveConfig {
    /// The master key that wraps the per-customer data keys: 32 random bytes as base64
    /// (`openssl rand -base64 32`). Development uses a public, fictional value; every other
    /// environment sets `WRAPT__REVENUE__ARCHIVE__MASTER_KEY` (a KMS key replaces it on the
    /// production track). Unset or malformed: writes that need a data key are refused.
    #[serde(default)]
    pub master_key: Option<Secret>,
}

impl Clone for RevenueConfig {
    fn clone(&self) -> Self {
        Self {
            archive: RevenueArchiveConfig {
                master_key: self
                    .archive
                    .master_key
                    .as_ref()
                    .map(|s| Secret::new(s.expose().to_owned())),
            },
            dbt: self.dbt.clone(),
        }
    }
}

fn uuid_list<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<uuid::Uuid>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Ids {
        List(Vec<uuid::Uuid>),
        Text(String),
    }
    match Ids::deserialize(deserializer)? {
        Ids::List(ids) => Ok(ids),
        Ids::Text(text) => text
            .split(',')
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(|id| {
                uuid::Uuid::parse_str(id).map_err(|_| {
                    serde::de::Error::custom(
                        "an account list must hold service-account ids (UUIDs)",
                    )
                })
            })
            .collect(),
    }
}

/// `[loops]`.
#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LoopsConfig {
    /// Whether `sandbox` loops may run on Threads (`WRAPT__LOOPS__SANDBOX_RUNS_ENABLED`).
    /// On by default: the thread-machine daemon serves loop runs. Set to `false` to switch it
    /// off: the sandbox class is then reported unavailable and no machine starts.
    #[serde(default = "default_true")]
    pub sandbox_runs_enabled: bool,
}

impl Default for LoopsConfig {
    fn default() -> Self {
        Self {
            sandbox_runs_enabled: true,
        }
    }
}

const fn default_true() -> bool {
    true
}

/// `[worker]`.
#[derive(Debug, Default, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct WorkerSection {
    /// The queues a worker serves; empty means every registered queue. `--queues` overrides it.
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 100)))]
    pub queues: Vec<String>,
}

/// `[release]`.
#[derive(Debug, Clone, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ReleaseConfig {
    /// The running version, shown to clients.
    #[serde(default = "default_version")]
    #[garde(length(min = 1, max = 100))]
    pub version: String,
    /// The oldest client version the server accepts.
    #[serde(default = "default_min_client_version")]
    #[garde(length(min = 1, max = 100))]
    pub min_client_version: String,
    /// The oldest desktop app version the server accepts (`GET /api/v1/version`).
    #[serde(default = "default_min_client_version")]
    #[garde(length(min = 1, max = 100))]
    pub min_desktop_version: String,
    /// The generation `wrapt-server migrate` passes to `Jobs::sync`; the current Unix time
    /// when absent.
    #[serde(default)]
    #[garde(skip)]
    pub generation: Option<u64>,
}

fn default_version() -> String {
    "dev".to_owned()
}

fn default_min_client_version() -> String {
    "0".to_owned()
}

impl Default for ReleaseConfig {
    fn default() -> Self {
        Self {
            version: default_version(),
            min_client_version: default_min_client_version(),
            min_desktop_version: default_min_client_version(),
            generation: None,
        }
    }
}

/// What kind of data the instance holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DataMode {
    /// Real company data.
    #[default]
    Real,
    /// Sample data (development).
    Sample,
}

/// `[environment]`.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentConfig {
    /// Real or sample data.
    #[serde(default)]
    pub data_mode: DataMode,
}

impl AppConfig {
    /// Loads and validates the configuration with `loader` (which carries the directory and the
    /// environment map), then applies the rules that depend on the environment name.
    ///
    /// # Errors
    /// [`ConfigError`]: a missing or unparsable file, an unknown key, a failed rule, or a
    /// missing `[migrator] url` outside `development`.
    pub fn load(loader: &Loader) -> Result<Self, ConfigError> {
        let env_name = loader.resolved_env_name();
        let mut config: Self = loader.load()?;
        config.env_name = env_name;
        config.loaded_from = LoadedFrom {
            config_dir: Some(loader.resolved_dir()),
            vars: crate::local_runner::PASS_THROUGH
                .iter()
                .filter_map(|name| {
                    loader
                        .env_var(name)
                        .map(|value| ((*name).to_owned(), value))
                })
                .collect(),
        };
        if config.telemetry.version == TelemetryConfig::default().version {
            config.telemetry.version.clone_from(&config.release.version);
        }
        config.check_environment()?;
        Ok(config)
    }

    /// A configuration built in code, for the OpenAPI document alone: the document comes from
    /// the handlers' annotations, so no file, environment variable or database is read, and the
    /// values below are never used to connect anywhere (the pool built from them is lazy and
    /// never asked for a connection). Building the app has no listener to satisfy.
    ///
    /// # Errors
    /// Never in practice: the literal below is a valid configuration (a test builds it).
    pub fn for_document() -> Result<Self, serde_json::Error> {
        let origin = "http://localhost:5173";
        serde_json::from_value(serde_json::json!({
            "http": { "app_origin": origin },
            "db": { "url": "postgres://document:document@127.0.0.1:1/document" },
            "identity": { "public_origin": origin },
        }))
    }

    /// What the loader resolved (empty for a configuration built in code).
    #[must_use]
    pub fn loaded_from(&self) -> &LoadedFrom {
        &self.loaded_from
    }

    /// The environment name (`WRAPT_ENV`, default `development`).
    #[must_use]
    pub fn env_name(&self) -> &str {
        &self.env_name
    }

    /// Whether this is the `development` environment.
    #[must_use]
    pub fn is_development(&self) -> bool {
        self.env_name == DEVELOPMENT
    }

    /// Whether this is the `selfhost` environment (ADR-0116).
    #[must_use]
    pub fn is_selfhost(&self) -> bool {
        self.env_name == SELFHOST
    }

    /// The credentials of `migrate` and the DDL pool: `[migrator] url`, else `[db] url`
    /// (accepted by [`AppConfig::load`] in `development` only).
    #[must_use]
    pub fn migrator_url(&self) -> &Secret {
        self.migrator.url.as_ref().unwrap_or(&self.db.url)
    }

    fn check_environment(&self) -> Result<(), ConfigError> {
        let mut fields = Vec::new();
        if self.migrator.url.is_none() && !self.is_development() {
            fields.push(
                "migrator.url: required outside the development environment (the application role \
                 cannot create schemas)"
                    .to_owned(),
            );
        }
        if self.server.auto_migrate && !self.is_selfhost() {
            fields.push(
                "server.auto_migrate: allowed in the selfhost environment only (a shared \
                 deployment runs the migrate job)"
                    .to_owned(),
            );
        }
        if self.files.as_ref().is_some_and(|f| f.create_buckets)
            && !provisions_buckets_in(&self.env_name)
        {
            fields.push(
                "files.create_buckets: allowed in the development and selfhost environments only \
                 (buckets outside them come from the infrastructure)"
                    .to_owned(),
            );
        }
        if let Some(sandbox) = self.server.sandbox_listen
            && sandbox == self.server.listen
        {
            fields.push(
                "server.sandbox_listen: must differ from server.listen (the sandbox listener \
                 is a separate socket)"
                    .to_owned(),
            );
        }
        if let Some(hooks) = self.server.hooks_listen
            && (hooks == self.server.listen || Some(hooks) == self.server.sandbox_listen)
        {
            fields.push(
                "server.hooks_listen: must differ from server.listen and server.sandbox_listen \
                 (the hooks listener is a separate socket)"
                    .to_owned(),
            );
        }
        if let Some(local) = self
            .files
            .as_ref()
            .filter(|f| f.backend() == Some(wrapt_files::FilesBackend::Local))
            .and_then(|f| f.local.as_ref())
        {
            if same_origin(&local.blob_origin, &self.http.app_origin) {
                fields.push(
                    "files.local.blob_origin: must differ from http.app_origin (the browser's \
                     same-origin policy separates uploaded content from the app)"
                        .to_owned(),
                );
            }
            let blob = local.blob_listen;
            if blob == self.server.listen
                || Some(blob) == self.server.sandbox_listen
                || Some(blob) == self.server.hooks_listen
            {
                fields.push(
                    "files.local.blob_listen: must differ from server.listen, \
                     server.sandbox_listen and server.hooks_listen (the blob listener is a \
                     separate socket)"
                        .to_owned(),
                );
            }
        }
        fields.extend(self.integrations.check());
        fields.extend(self.privacy.check(&self.env_name));
        fields.extend(self.relocation.check());
        fields.extend(self.retention.out_of_range().into_iter().map(|key| {
            format!(
                "retention.{key}: must be at most {} days (0 keeps the rows)",
                wrapt_config::RetentionConfig::MAX_DAYS
            )
        }));
        if !same_origin(&self.http.app_origin, self.identity.public_origin.as_str()) {
            fields.push(
                "http.app_origin: must equal identity.public_origin (the browser's origin for the \
                 SPA, /api and /auth)"
                    .to_owned(),
            );
        }
        fields.extend(self.files.iter().flat_map(FilesConfig::check));
        fields.extend(self.mail.check(self.is_development()));
        if let Err(error) = self.console.check(self.is_development()) {
            fields.push(error.to_string());
        }
        if fields.is_empty() {
            Ok(())
        } else {
            Err(ConfigError::Validation { fields })
        }
    }
}

/// Whether two origins are the same: scheme, host (case-insensitive) and port, ignoring a
/// trailing slash. Falls back to a plain comparison when one does not parse.
fn same_origin(a: &str, b: &str) -> bool {
    match (url::Url::parse(a), url::Url::parse(b)) {
        (Ok(a), Ok(b)) => a.origin() == b.origin(),
        _ => a
            .trim_end_matches('/')
            .eq_ignore_ascii_case(b.trim_end_matches('/')),
    }
}
