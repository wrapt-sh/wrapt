//! Validated mail settings; environment-dependent rules run in the composition root.

use std::collections::BTreeMap;
use std::time::Duration;

use garde::Validate;
use serde::{Deserialize, Serialize};
use wrapt_config::Secret;
use wrapt_mail_api::{EmailError, Mailbox};

/// Mail is disabled unless a transport is explicitly selected.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportKind {
    /// Refuse sends without storing messages.
    #[default]
    Disabled,
    /// Deliver through the configured SMTP relay.
    Smtp,
    /// Deliver through the Amazon SES v2 API with AWS credentials, no SMTP password (ADR-0093).
    Ses,
}

/// Encryption of the SMTP connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TlsMode {
    /// Development only, without credentials.
    None,
    /// Require a STARTTLS upgrade before sending anything sensitive.
    #[default]
    Starttls,
    /// TLS from the start of the connection.
    Tls,
}

const fn default_retention_days() -> u32 {
    90
}
const fn default_port() -> u16 {
    587
}
const fn default_timeout_secs() -> u64 {
    20
}
fn default_ses_region() -> String {
    "us-east-2".to_owned()
}
fn default_session_name() -> String {
    "wrapt-mail".to_owned()
}

/// The `[mail]` section. An absent section is safe and disabled.
#[derive(Debug, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct MailConfig {
    /// Delivery backend (disabled by default).
    #[serde(default)]
    #[garde(skip)]
    pub transport: TransportKind,
    /// A bare address or `Display Name <address>`, required with a transport.
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 360)))]
    pub from: Option<String>,
    /// Days to keep finished records, from 1 to 3650 (default 90).
    #[serde(default = "default_retention_days")]
    #[garde(range(min = 1, max = 3650))]
    pub retention_days: u32,
    /// SMTP settings, required when the SMTP transport is enabled.
    #[serde(default)]
    #[garde(dive)]
    pub smtp: Option<SmtpConfig>,
    /// SES settings, required when the SES transport is enabled.
    #[serde(default)]
    #[garde(dive)]
    pub ses: Option<SesConfig>,
}

impl Default for MailConfig {
    fn default() -> Self {
        Self {
            transport: TransportKind::Disabled,
            from: None,
            retention_days: default_retention_days(),
            smtp: None,
            ses: None,
        }
    }
}

/// The `[mail.smtp]` section. Secrets redact themselves in `Debug` and `Serialize`.
#[derive(Debug, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct SmtpConfig {
    /// Relay hostname or IP address.
    #[garde(length(min = 1, max = 253))]
    pub host: String,
    /// Relay port (default 587).
    #[serde(default = "default_port")]
    #[garde(range(min = 1))]
    pub port: u16,
    /// Encryption mode (default STARTTLS).
    #[serde(default)]
    #[garde(skip)]
    pub tls: TlsMode,
    /// Optional authentication identity; requires a password and encrypted transport.
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 256)))]
    pub username: Option<String>,
    /// Optional password; requires a username and encrypted transport.
    #[serde(default)]
    #[garde(skip)]
    pub password: Option<Secret>,
    /// Whole-attempt and per-command timeout, 1–30 seconds (default 20).
    #[serde(default = "default_timeout_secs")]
    #[garde(range(min = 1, max = 30))]
    pub timeout_secs: u64,
}

/// The `[mail.ses]` section. The platform's shared sender lives in another account: the pod's
/// own credentials (EKS Pod Identity) assume `role_arn`, and that session sends. The values come
/// from the deployment.
#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct SesConfig {
    /// The region of the verified sender identities (default `us-east-2`), not the cluster's.
    #[serde(default = "default_ses_region")]
    #[garde(length(min = 1, max = 64))]
    pub region: String,
    /// The sender role to assume; absent, the pod's own credentials send.
    #[serde(default)]
    #[garde(inner(length(min = 20, max = 2048)))]
    pub role_arn: Option<String>,
    /// The role session name (default `wrapt-mail`).
    #[serde(default = "default_session_name")]
    #[garde(length(min = 2, max = 64))]
    pub session_name: String,
    /// Session tags passed with the role assumption; the role's trust policy must allow
    /// `sts:TagSession`.
    #[serde(default)]
    #[garde(skip)]
    pub session_tags: BTreeMap<String, String>,
    /// The SES configuration set every message is sent with, if any.
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 64)))]
    pub configuration_set: Option<String>,
    /// Timeout of one send, including the role assumption, 1–30 seconds (default 20).
    #[serde(default = "default_timeout_secs")]
    #[garde(range(min = 1, max = 30))]
    pub timeout_secs: u64,
}

impl SesConfig {
    fn check(&self) -> Vec<String> {
        let mut fields = Vec::new();
        if self
            .role_arn
            .as_ref()
            .is_some_and(|arn| !arn.starts_with("arn:"))
        {
            fields.push("mail.ses.role_arn: must be an IAM role ARN".to_owned());
        }
        let sts_chars = |s: &str| {
            s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "_+=,.@-".contains(c))
        };
        if !sts_chars(&self.session_name) {
            fields.push("mail.ses.session_name: letters, digits and _+=,.@- only".to_owned());
        }
        if self.session_tags.len() > 50 {
            fields.push("mail.ses.session_tags: at most 50 tags".to_owned());
        }
        if self
            .session_tags
            .iter()
            .any(|(k, v)| !(1..=128).contains(&k.len()) || v.len() > 256)
        {
            fields.push(
                "mail.ses.session_tags: keys of 1–128 and values of at most 256 characters"
                    .to_owned(),
            );
        }
        if !self.session_tags.is_empty() && self.role_arn.is_none() {
            fields.push("mail.ses.session_tags: require role_arn".to_owned());
        }
        fields
    }
}

impl MailConfig {
    /// A field-by-field copy. `MailConfig` and `Secret` deliberately have no `Clone`, and a serde
    /// round trip would replace the password with its redaction.
    #[must_use]
    pub fn duplicate(&self) -> Self {
        Self {
            transport: self.transport,
            from: self.from.clone(),
            retention_days: self.retention_days,
            smtp: self.smtp.as_ref().map(|smtp| SmtpConfig {
                host: smtp.host.clone(),
                port: smtp.port,
                tls: smtp.tls,
                username: smtp.username.clone(),
                password: smtp.password.as_ref().map(|p| Secret::new(p.expose())),
                timeout_secs: smtp.timeout_secs,
            }),
            ses: self.ses.clone(),
        }
    }

    /// Whether calls may deliver mail.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.transport != TransportKind::Disabled
    }

    /// The maximum network time of one attempt, including connect and TLS.
    #[must_use]
    pub fn attempt_budget(&self) -> Duration {
        let secs = match self.transport {
            TransportKind::Ses => self.ses.as_ref().map(|s| s.timeout_secs),
            TransportKind::Smtp | TransportKind::Disabled => {
                self.smtp.as_ref().map(|s| s.timeout_secs)
            }
        };
        Duration::from_secs(secs.unwrap_or(default_timeout_secs()))
    }

    /// Parse the configured sender through lettre, then validate its public mailbox shape.
    ///
    /// # Errors
    /// A content-free validation error for `from`; absence returns `Ok(None)`.
    pub fn from_mailbox(&self) -> Result<Option<Mailbox>, EmailError> {
        let Some(value) = &self.from else {
            return Ok(None);
        };
        let invalid = || EmailError::Invalid {
            field: "from",
            rule: "valid_mailbox",
        };
        if value.chars().any(char::is_control) {
            return Err(invalid());
        }
        let parsed: lettre::message::Mailbox = value.parse().map_err(|_| invalid())?;
        Mailbox::new(parsed.email.as_ref(), parsed.name.as_deref())
            .map(Some)
            .map_err(|_| invalid())
    }

    /// Environment and cross-field checks, using field messages for the app's config report.
    #[must_use]
    pub fn check(&self, is_development: bool) -> Vec<String> {
        let mut fields = Vec::new();
        match self.transport {
            TransportKind::Disabled => {}
            TransportKind::Smtp => {
                if self.smtp.is_none() {
                    fields.push("mail.smtp: required with the smtp transport".to_owned());
                }
                if self.from.is_none() {
                    fields.push("mail.from: required with the smtp transport".to_owned());
                }
            }
            TransportKind::Ses => {
                if self.ses.is_none() {
                    fields.push("mail.ses: required with the ses transport".to_owned());
                }
                if self.from.is_none() {
                    fields.push("mail.from: required with the ses transport".to_owned());
                }
            }
        }
        if let Some(ses) = &self.ses {
            fields.extend(ses.check());
        }
        if self.from_mailbox().is_err() {
            fields.push(
                "mail.from: must be a valid mailbox (a bare address or Name <address>)".to_owned(),
            );
        }
        if let Some(smtp) = &self.smtp {
            match (&smtp.username, &smtp.password) {
                (Some(_), None) => {
                    fields.push("mail.smtp.password: required with username".to_owned());
                }
                (None, Some(_)) => {
                    fields.push("mail.smtp.username: required with password".to_owned());
                }
                _ => {}
            }
            if smtp.tls == TlsMode::None {
                // Only the relay in use must be encrypted: an unused [mail.smtp] stays harmless.
                if !is_development && self.transport == TransportKind::Smtp {
                    fields.push(
                        "mail.smtp.tls: \"none\" is allowed only in the development environment"
                            .to_owned(),
                    );
                }
                if smtp.username.is_some() || smtp.password.is_some() {
                    fields.push("mail.smtp.tls: credentials require starttls or tls".to_owned());
                }
            }
        }
        fields
    }
}
