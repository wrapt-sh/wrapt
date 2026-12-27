//! Instance mail settings (OS6j, ADR-0120 "Where the settings live"): the typed setting
//! `system.mail_delivery`, the effective-state resolver and the seam that makes the platform mail
//! service follow it with no restart.
//!
//! Source of the effective state, in order: `config` (the server configuration's `[mail]` enables
//! a transport and stays authoritative), else `settings` (a saved, complete SMTP or SES setting),
//! else `off`. The settings hold only non-secret fields; the SMTP password lives in the
//! integrations vault under an opaque `password_ref`. The routes are in
//! [`crate::http::admin`]; this module owns what they and the boot path share.

use std::sync::{Arc, Mutex};

use futures_core::future::BoxFuture;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use wrapt_config::Secret;
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, FieldError};
use wrapt_integrations::WeakIntegrations;
use wrapt_integrations_api::{MailSecrets, valid_mail_secret_reference};
use wrapt_mail::{
    Candidate, ConfigSource, FILE_GENERATION, Mail, MailBuildError, MailConfig, SesConfig,
    SmtpConfig, SourceError, TlsMode, TransportKind,
};
use wrapt_settings::{SettingValue, Settings};

use crate::settings::MAIL_DELIVERY;

/// The environment variable that holds the vault's encryption key, as the status route names it.
pub const VAULT_ENV_VAR: &str = "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY";

/// Which delivery the instance uses.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryTransport {
    /// No mail.
    #[default]
    Off,
    /// An SMTP relay.
    Smtp,
    /// Amazon SES.
    Ses,
}

impl DeliveryTransport {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Smtp => "smtp",
            Self::Ses => "ses",
        }
    }
}

/// How the SMTP connection is encrypted.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryTls {
    /// No encryption (development only, no credentials).
    None,
    /// Upgrade with STARTTLS.
    #[default]
    Starttls,
    /// TLS from the first byte.
    Tls,
}

impl DeliveryTls {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Starttls => "starttls",
            Self::Tls => "tls",
        }
    }
}

impl From<DeliveryTls> for TlsMode {
    fn from(tls: DeliveryTls) -> Self {
        match tls {
            DeliveryTls::None => Self::None,
            DeliveryTls::Starttls => Self::Starttls,
            DeliveryTls::Tls => Self::Tls,
        }
    }
}

impl From<TlsMode> for DeliveryTls {
    fn from(tls: TlsMode) -> Self {
        match tls {
            TlsMode::None => Self::None,
            TlsMode::Starttls => Self::Starttls,
            TlsMode::Tls => Self::Tls,
        }
    }
}

/// The SMTP relay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct SmtpDelivery {
    /// Relay host name.
    pub host: String,
    /// Relay port.
    pub port: u16,
    /// Encryption of the connection.
    pub tls: DeliveryTls,
    /// The authentication identity, if the relay needs one.
    pub username: Option<String>,
    /// The opaque reference of the password in the vault (not a secret itself).
    pub password_ref: Option<String>,
}

impl Default for SmtpDelivery {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: 587,
            tls: DeliveryTls::Starttls,
            username: None,
            password_ref: None,
        }
    }
}

/// Amazon SES. The credentials are the server's own (the default AWS chain), never stored here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct SesDelivery {
    /// The region of the verified sender identity.
    pub region: String,
    /// The sender role to assume, if any (an ARN, not a secret).
    pub role_arn: Option<String>,
}

impl Default for SesDelivery {
    fn default() -> Self {
        Self {
            region: "us-east-2".to_owned(),
            role_arn: None,
        }
    }
}

/// The saved delivery settings of the instance (`system.mail_delivery`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct MailDelivery {
    /// The delivery; `off` keeps mail off.
    pub transport: DeliveryTransport,
    /// The sender's address.
    pub from_address: String,
    /// The sender's display name (may be empty).
    pub from_name: String,
    /// The SMTP relay, used with `smtp`.
    pub smtp: SmtpDelivery,
    /// SES, used with `ses`.
    pub ses: SesDelivery,
}

fn bad(pointer: &str, message: &str) -> FieldError {
    FieldError::new(format!("/value{pointer}"), "invalid", message)
}

impl SettingValue for MailDelivery {
    fn check(&self) -> Result<(), Vec<FieldError>> {
        let mut errors = Vec::new();
        let printable =
            |s: &str, max: usize| s.chars().count() <= max && !s.chars().any(char::is_control);
        if !printable(&self.from_address, 320) {
            errors.push(bad(
                "/from_address",
                "at most 320 characters, no control characters",
            ));
        }
        if !printable(&self.from_name, 120) {
            errors.push(bad(
                "/from_name",
                "at most 120 characters, no control characters",
            ));
        }
        if !printable(&self.smtp.host, 253) {
            errors.push(bad(
                "/smtp/host",
                "at most 253 characters, no control characters",
            ));
        }
        if self
            .smtp
            .username
            .as_deref()
            .is_some_and(|u| !printable(u, 256))
        {
            errors.push(bad(
                "/smtp/username",
                "at most 256 characters, no control characters",
            ));
        }
        if self
            .smtp
            .password_ref
            .as_deref()
            .is_some_and(|r| !valid_mail_secret_reference(r))
        {
            errors.push(bad("/smtp/password_ref", "not a secret reference"));
        }
        if !printable(&self.ses.region, 64) {
            errors.push(bad(
                "/ses/region",
                "at most 64 characters, no control characters",
            ));
        }
        if self
            .ses
            .role_arn
            .as_deref()
            .is_some_and(|a| !printable(a, 2048))
        {
            errors.push(bad(
                "/ses/role_arn",
                "at most 2048 characters, no control characters",
            ));
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

/// Where the effective mail configuration comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Mail is off.
    Off,
    /// The server configuration's `[mail]`.
    Config,
    /// The saved settings.
    Settings,
}

impl Source {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Config => "config",
            Self::Settings => "settings",
        }
    }
}

/// The `Name <address>` form of a sender; the name is quoted so punctuation cannot end it early.
fn sender(value: &MailDelivery) -> Option<String> {
    let address = value.from_address.trim();
    if address.is_empty() {
        return None;
    }
    let name = value.from_name.trim();
    if name.is_empty() {
        return Some(address.to_owned());
    }
    let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
    Some(format!("\"{escaped}\" <{address}>"))
}

/// The mail configuration a saved setting stands for. `password` is the opened vault value.
#[must_use]
pub fn to_config(value: &MailDelivery, password: Option<&str>) -> MailConfig {
    let mut config = MailConfig::default();
    match value.transport {
        DeliveryTransport::Off => return config,
        DeliveryTransport::Smtp => {
            config.transport = TransportKind::Smtp;
            config.smtp = Some(SmtpConfig {
                host: value.smtp.host.trim().to_owned(),
                port: value.smtp.port,
                tls: value.smtp.tls.into(),
                username: value.smtp.username.clone().filter(|u| !u.is_empty()),
                password: password.map(Secret::new),
                timeout_secs: 20,
            });
        }
        DeliveryTransport::Ses => {
            config.transport = TransportKind::Ses;
            config.ses = Some(SesConfig {
                region: value.ses.region.trim().to_owned(),
                role_arn: value.ses.role_arn.clone().filter(|a| !a.is_empty()),
                session_name: "wrapt-mail".to_owned(),
                session_tags: std::collections::BTreeMap::new(),
                configuration_set: None,
                timeout_secs: 20,
            });
        }
    }
    config.from = sender(value);
    config
}

/// The problems of the **final** state, as field errors under the request's pointers. The same
/// rules as the file configuration (`MailConfig::check` and the field limits), with the password
/// treated as present when `has_password` (in the request or in the vault).
#[must_use]
pub fn problems(value: &MailDelivery, has_password: bool, development: bool) -> Vec<FieldError> {
    use garde::Validate as _;
    let config = to_config(value, has_password.then_some("-"));
    let mut out = Vec::new();
    for line in config.check(development) {
        // "mail.smtp.password: required with username" -> pointer /smtp/password
        let (path, message) = line.split_once(": ").unwrap_or((line.as_str(), "invalid"));
        let mut pointer = path.strip_prefix("mail.").unwrap_or(path).replace('.', "/");
        pointer = match pointer.as_str() {
            "from" => "from_address".to_owned(),
            "smtp" | "ses" => "transport".to_owned(),
            _ => pointer,
        };
        out.push(FieldError::new(format!("/{pointer}"), "invalid", message));
    }
    if let Err(report) = config.validate() {
        for (path, error) in report.iter() {
            let pointer = path.to_string().replace('.', "/");
            let pointer = if pointer == "from" {
                "from_address".to_owned()
            } else {
                pointer
            };
            out.push(FieldError::new(
                format!("/{pointer}"),
                "invalid",
                error.to_string(),
            ));
        }
    }
    if matches!(value.transport, DeliveryTransport::Smtp)
        && value.smtp.host.trim().is_empty()
        && !out.iter().any(|e| e.pointer.starts_with("/smtp/host"))
    {
        out.push(FieldError::new(
            "/smtp/host",
            "required",
            "A host is required",
        ));
    }
    if matches!(
        value.transport,
        DeliveryTransport::Smtp | DeliveryTransport::Ses
    ) && value.from_address.trim().is_empty()
        && !out.iter().any(|e| e.pointer == "/from_address")
    {
        out.push(FieldError::new(
            "/from_address",
            "required",
            "A sender address is required",
        ));
    }
    if config.is_enabled() && out.is_empty() && wrapt_mail::verify_buildable(&config).is_err() {
        out.push(FieldError::new(
            "/transport",
            "invalid",
            "The delivery cannot be built from these settings",
        ));
    }
    out
}

/// The effective source of mail right now.
#[must_use]
pub fn source_of(mail: &Mail, settings: &Settings, development: bool) -> Source {
    if mail.snapshot().generation() == FILE_GENERATION {
        return Source::Config;
    }
    let saved = settings.get(&MAIL_DELIVERY);
    if saved.transport != DeliveryTransport::Off
        && problems(&saved, saved.smtp.password_ref.is_some(), development).is_empty()
    {
        Source::Settings
    } else {
        Source::Off
    }
}

/// What the resolver keeps between fetches, so the vault is opened once per saved version.
struct Cached {
    version: u64,
    config: MailConfig,
}

/// The settings-side state every path shares: the boot refresh, the change hook and the source
/// the mail service polls.
pub(crate) struct Resolver {
    file_enabled: bool,
    development: bool,
    integrations: WeakIntegrations,
    clock: Arc<dyn Clock>,
    cache: Mutex<Option<Cached>>,
}

impl Resolver {
    /// The candidate for the saved setting, or `None` when nothing is saved (or the file
    /// configuration is authoritative).
    pub(crate) async fn candidate(
        &self,
        settings: &Settings,
    ) -> Result<Option<Candidate>, SourceError> {
        if self.file_enabled {
            return Ok(None);
        }
        let Some(entry) = settings.entry(MAIL_DELIVERY.name()) else {
            return Ok(None);
        };
        if entry.updated_at.is_none() {
            return Ok(None);
        }
        let generation = u64::try_from(entry.version.get()).map_err(|_| SourceError)?;
        let saved = settings.get(&MAIL_DELIVERY);
        let complete = saved.transport != DeliveryTransport::Off
            && problems(&saved, saved.smtp.password_ref.is_some(), self.development).is_empty();
        if !complete {
            return Ok(Some(Candidate {
                generation,
                config: MailConfig::default(),
            }));
        }
        if let Some(cached) = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .filter(|c| c.version == generation)
        {
            return Ok(Some(Candidate {
                generation,
                config: cached.config.duplicate(),
            }));
        }
        let password = match (saved.transport, saved.smtp.password_ref.as_deref()) {
            (DeliveryTransport::Smtp, Some(reference)) => {
                let secrets = self.integrations.upgrade().ok_or(SourceError)?;
                let cx = Ctx::system("mail.settings", self.clock.clone());
                let opened = MailSecrets::open(&secrets, &cx, reference)
                    .await
                    .map_err(|_| SourceError)?
                    .ok_or(SourceError)?;
                Some(opened)
            }
            _ => None,
        };
        let config = to_config(
            &saved,
            password
                .as_ref()
                .map(wrapt_integrations_api::MailSecretValue::expose),
        );
        *self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Cached {
            version: generation,
            config: config.duplicate(),
        });
        Ok(Some(Candidate { generation, config }))
    }

    /// Reads the saved state and installs it into `mail` now (not waiting for the poll interval).
    pub(crate) async fn reconfigure(
        &self,
        settings: &Settings,
        mail: &Mail,
    ) -> Result<(), RefreshError> {
        match self.candidate(settings).await {
            Ok(Some(candidate)) => mail
                .reconfigure(candidate)
                .await
                .map(|_| ())
                .map_err(RefreshError::Build),
            Ok(None) => Ok(()),
            Err(_) => Err(RefreshError::Source),
        }
    }
}

/// Why a refresh did not install anything.
#[derive(Debug)]
pub(crate) enum RefreshError {
    /// The saved state could not be read (the vault, the database).
    Source,
    /// The saved state could not be built into a transport.
    Build(MailBuildError),
}

impl std::fmt::Display for RefreshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Source => f.write_str("the saved state could not be read"),
            Self::Build(error) => write!(f, "{error}"),
        }
    }
}

/// The source the mail service polls (see [`Mail::set_source`]).
struct PollSource {
    resolver: Arc<Resolver>,
    settings: Settings,
}

impl ConfigSource for PollSource {
    fn fetch(&self) -> BoxFuture<'_, Result<Option<Candidate>, SourceError>> {
        Box::pin(async move { self.resolver.candidate(&self.settings).await })
    }
}

impl Resolver {
    /// A resolver over this platform's inputs. It is stateless apart from its cache of the opened
    /// password, so each path (the poll source, a request handler, the boot refresh) has its own.
    pub(crate) fn for_platform(platform: &crate::Platform) -> Arc<Self> {
        Arc::new(Self {
            file_enabled: platform.mail.snapshot().generation() == FILE_GENERATION,
            development: platform.env_name == crate::config::DEVELOPMENT,
            integrations: platform.integrations.downgrade(),
            clock: platform.clock.clone(),
            cache: Mutex::new(None),
        })
    }
}

/// Wires the resolver into the platform's mail service: the poll source (so a worker follows a
/// change within the refresh interval) and the settings change hook (so this process follows at
/// once). Called once per process, after the registry is built.
pub(crate) fn install(platform: &crate::Platform) {
    let resolver = Resolver::for_platform(platform);
    platform.mail.set_source(Arc::new(PollSource {
        resolver: resolver.clone(),
        settings: platform.settings.clone(),
    }));
    let weak = platform.mail.downgrade();
    platform
        .settings
        .on_change(Arc::new(move |settings, changed| {
            if !changed.iter().any(|key| key == MAIL_DELIVERY.name()) {
                return;
            }
            let Ok(runtime) = tokio::runtime::Handle::try_current() else {
                return;
            };
            let (settings, weak, resolver) = (settings.clone(), weak.clone(), resolver.clone());
            runtime.spawn(async move {
                let Some(mail) = weak.upgrade() else { return };
                if let Err(error) = resolver.reconfigure(&settings, &mail).await {
                    tracing::warn!(
                        %error,
                        "the saved mail settings could not be applied; keeping the current delivery"
                    );
                }
            });
        }));
}

/// The boot refresh: after the settings are loaded, installs a saved configuration so it is live
/// before the first request, and after a restart.
pub async fn refresh_now(platform: &crate::Platform) {
    if let Err(error) = Resolver::for_platform(platform)
        .reconfigure(&platform.settings, &platform.mail)
        .await
    {
        tracing::warn!(
            %error,
            "the saved mail settings could not be applied at start; mail keeps its current delivery"
        );
    }
}
