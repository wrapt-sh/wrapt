//! Validated integrations settings (D5, D7, D19); environment-dependent rules run in the
//! composition root. Secrets redact themselves in `Debug` and `Serialize`.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use garde::Validate;
use serde::{Deserialize, Serialize};
use wrapt_config::Secret;

/// Which key provider wraps data keys (D5).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyProviderKind {
    /// The development master key from `local_master_key`.
    #[default]
    Local,
    /// AWS KMS. Not built yet (the production track): configuration refuses it.
    Kms,
}

/// The decoded length of the master key.
pub const MASTER_KEY_BYTES: usize = 32;

fn default_github_api() -> String {
    "https://api.github.com".to_owned()
}

fn default_github_oauth_base() -> String {
    "https://github.com".to_owned()
}

/// The `[integrations]` section. An absent section is safe: the service runs unconfigured
/// (catalog and lists work, connecting answers `integrations_key_missing`).
///
/// `[integrations.<provider>]` is the provider-keyed form of a connection section (ADR-0121 P5):
/// any key that is not one of the named sections below is read as `<provider>` with the keys
/// of [`ProviderConfig`]. The environment names follow (`WRAPT__INTEGRATIONS__<PROVIDER>__BASE_URL`).
#[derive(Debug, Default, Serialize, Deserialize, Validate)]
pub struct IntegrationsConfig {
    /// The key provider (default `local`).
    #[serde(default)]
    #[garde(skip)]
    pub key_provider: KeyProviderKind,
    /// The development master key: 32 random bytes as base64 (`openssl rand -base64 32`).
    #[serde(default, deserialize_with = "wrapt_config::empty_is_unset")]
    #[garde(skip)]
    pub local_master_key: Option<Secret>,
    /// The GitHub App and its configured installation.
    #[serde(default)]
    #[garde(dive)]
    pub github: Option<GithubAppConfig>,
    /// The Google OAuth client and endpoints (per-user calendar connector, SV3b).
    #[serde(default)]
    #[garde(dive)]
    pub google: Option<GoogleConfig>,
    /// The DigitalOcean OAuth app and endpoints (cloud runners, OV4d). A named field, so the key
    /// is never read as a provider-keyed section.
    #[serde(default)]
    #[garde(dive)]
    // Boxed so `AppConfig` stays small: clippy `large_futures` in test fixtures that hold it.
    pub digitalocean: Option<Box<DigitalOceanConfig>>,
    /// The Granola connection (meeting notes, ADR-0047).
    #[serde(default)]
    #[garde(dive)]
    pub granola: Option<GranolaConfig>,
    /// The Meta Ads connector's server settings (CM6a): only the Graph API's base URL, for tests
    /// and proxies. The access token arrives through Connect.
    #[serde(default)]
    #[garde(dive)]
    pub meta_ads: Option<MetaAdsConfig>,
    /// The Google Ads connector's server settings (CM6b): the OAuth client of the company's
    /// Cloud project and the endpoints. The refresh token arrives through Connect.
    #[serde(default)]
    #[garde(dive)]
    pub google_ads: Option<GoogleAdsConfig>,
    /// The LinkedIn Ads connector's server settings (CM6c): the API and token URLs (for tests
    /// and proxies) and, optionally, the LinkedIn app's client credentials, which enable token
    /// refresh and introspection. The access token arrives through Connect.
    #[serde(default)]
    #[garde(dive)]
    pub linkedin_ads: Option<LinkedinAdsConfig>,
    /// The Zoom Server-to-Server OAuth app (cloud recordings, CC1b).
    #[serde(default)]
    #[garde(dive)]
    pub zoom: Option<Box<ZoomConfig>>,
    /// The Stripe connector's server settings (revenue ingestion, DT7c). Keys are never here:
    /// they arrive through Connect.
    #[serde(default)]
    #[garde(dive)]
    pub stripe: Option<StripeConfig>,
    /// Provider-keyed connections: `[integrations.<provider>]`. Unknown keys
    /// land here and must be a connection section, so a stray key is still refused.
    #[serde(flatten)]
    #[garde(dive)]
    pub providers: std::collections::BTreeMap<String, ProviderConfig>,
}

/// The `[integrations.stripe]` section.
#[derive(Debug, Default, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct StripeConfig {
    /// Accept `sk_live_`/`rk_live_` keys (default `false`: test-mode sources only in
    /// development and staging, PRD-09 REV-FR-01).
    #[serde(default)]
    #[garde(skip)]
    pub allow_live: bool,
    /// Stripe's API base URL (default `https://api.stripe.com`; `https`, or `http` on a loopback
    /// host for tests).
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 300)))]
    pub base_url: Option<String>,
}

/// The `[integrations.github]` section.
#[derive(Debug, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct GithubAppConfig {
    /// The GitHub App's id.
    #[garde(length(min = 1, max = 40))]
    pub app_id: String,
    /// The file holding the App's private key (PEM). The key itself is never in configuration.
    #[garde(length(min = 1, max = 1024))]
    pub private_key_path: String,
    /// The installation to connect at startup. Without it the connection is made from the
    /// status API.
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 40)))]
    pub installation_id: Option<String>,
    /// The webhook secret of the App (used to verify deliveries).
    #[serde(default)]
    #[garde(skip)]
    pub webhook_secret: Option<Secret>,
    /// The REST API's base URL (default `https://api.github.com`).
    #[serde(default = "default_github_api")]
    #[garde(length(min = 1, max = 300))]
    pub api_base_url: String,
    /// The App's OAuth client id, for the per-user "Connect GitHub" flow (OB3). Set together with
    /// `client_secret`; without both the flow is not configured.
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 300)))]
    pub client_id: Option<String>,
    /// The App's OAuth client secret.
    #[serde(default)]
    #[garde(skip)]
    pub client_secret: Option<Secret>,
    /// The base URL of GitHub's OAuth endpoints (default `https://github.com`; a mock server in
    /// tests).
    #[serde(default = "default_github_oauth_base")]
    #[garde(length(min = 1, max = 300))]
    pub oauth_base_url: String,
}

impl GithubAppConfig {
    /// Whether the per-user OAuth flow can run: both the client id and the client secret are set.
    #[must_use]
    pub fn user_oauth_configured(&self) -> bool {
        self.client_id.is_some() && self.client_secret.is_some()
    }
}

/// An `[integrations.<provider>]` section: a connection to a provider with a service token.
#[derive(Debug, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    /// The provider API's base URL.
    #[garde(length(min = 1, max = 300))]
    pub base_url: String,
    /// The product (account) at the provider.
    #[garde(length(min = 1, max = 100))]
    pub product_id: String,
    /// The environment the connection is limited to, when set.
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 100)))]
    pub environment_id: Option<String>,
    /// The service token.
    #[serde(default)]
    #[garde(skip)]
    pub token: Option<Secret>,
}

fn default_google_backfill_days() -> u32 {
    90
}

fn default_google_api() -> String {
    "https://www.googleapis.com".to_owned()
}

fn default_google_meet() -> String {
    "https://meet.googleapis.com".to_owned()
}

fn default_google_auth() -> String {
    "https://accounts.google.com/o/oauth2/v2/auth".to_owned()
}

fn default_google_token() -> String {
    "https://oauth2.googleapis.com/token".to_owned()
}

fn default_google_revoke() -> String {
    "https://oauth2.googleapis.com/revoke".to_owned()
}

fn default_google_userinfo() -> String {
    "https://openidconnect.googleapis.com/v1/userinfo".to_owned()
}

/// The `[integrations.google]` section. The OAuth client is the owner's Google Cloud client;
/// the URLs default to Google's and are overridden only to point tests at a stand-in.
#[derive(Debug, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct GoogleConfig {
    /// The OAuth client id. Set together with `client_secret`, or not at all (the provider is
    /// then not configured).
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 300)))]
    pub client_id: Option<String>,
    /// The OAuth client secret.
    #[serde(default)]
    #[garde(skip)]
    pub client_secret: Option<Secret>,
    /// The public `https` origin Google's push notifications reach (default: none, so the
    /// connector polls only).
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 300)))]
    pub push_base_url: Option<String>,
    /// How many days back the first sync reads (1 to 365, default 90).
    #[serde(default = "default_google_backfill_days")]
    #[garde(range(min = 1, max = 365))]
    pub backfill_days: u32,
    /// The Calendar API's base URL.
    #[serde(default = "default_google_api")]
    #[garde(length(min = 1, max = 300))]
    pub api_base_url: String,
    /// The Meet REST API's base URL (recordings, CC1b).
    #[serde(default = "default_google_meet")]
    #[garde(length(min = 1, max = 300))]
    pub meet_base_url: String,
    /// The Drive API's base URL (recording files, CC1b).
    #[serde(default = "default_google_api")]
    #[garde(length(min = 1, max = 300))]
    pub drive_base_url: String,
    /// The authorization endpoint.
    #[serde(default = "default_google_auth")]
    #[garde(length(min = 1, max = 300))]
    pub auth_url: String,
    /// The token endpoint.
    #[serde(default = "default_google_token")]
    #[garde(length(min = 1, max = 300))]
    pub token_url: String,
    /// The token revocation endpoint.
    #[serde(default = "default_google_revoke")]
    #[garde(length(min = 1, max = 300))]
    pub revoke_url: String,
    /// The `userinfo` endpoint that names the account.
    #[serde(default = "default_google_userinfo")]
    #[garde(length(min = 1, max = 300))]
    pub userinfo_url: String,
}

fn default_digitalocean_scopes() -> Vec<String> {
    vec!["read".to_owned(), "write".to_owned()]
}

fn default_digitalocean_auth() -> String {
    "https://cloud.digitalocean.com/v1/oauth/authorize".to_owned()
}

fn default_digitalocean_token() -> String {
    "https://cloud.digitalocean.com/v1/oauth/token".to_owned()
}

fn default_digitalocean_revoke() -> String {
    "https://cloud.digitalocean.com/v1/oauth/revoke".to_owned()
}

fn default_digitalocean_api() -> String {
    "https://api.digitalocean.com/v2".to_owned()
}

/// The `[integrations.digitalocean]` section (OV4d). The OAuth app is the company's DigitalOcean
/// app; the URLs default to DigitalOcean's and are overridden only to point tests at a stand-in.
#[derive(Debug, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct DigitalOceanConfig {
    /// The OAuth app's client id. Set together with `client_secret`, or not at all (the provider
    /// is then not configured).
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 300)))]
    pub client_id: Option<String>,
    /// The OAuth app's client secret.
    #[serde(default)]
    #[garde(skip)]
    pub client_secret: Option<Secret>,
    /// The scopes to ask for (default `read write`; DigitalOcean's custom scopes such as
    /// `droplet:create` where the app allows them).
    #[serde(default = "default_digitalocean_scopes")]
    #[garde(length(min = 1, max = 20), inner(length(min = 1, max = 100)))]
    pub scopes: Vec<String>,
    /// The authorization endpoint.
    #[serde(default = "default_digitalocean_auth")]
    #[garde(length(min = 1, max = 300))]
    pub auth_url: String,
    /// The token endpoint.
    #[serde(default = "default_digitalocean_token")]
    #[garde(length(min = 1, max = 300))]
    pub token_url: String,
    /// The token revocation endpoint.
    #[serde(default = "default_digitalocean_revoke")]
    #[garde(length(min = 1, max = 300))]
    pub revoke_url: String,
    /// The API's base URL.
    #[serde(default = "default_digitalocean_api")]
    #[garde(length(min = 1, max = 300))]
    pub api_base_url: String,
}

fn default_granola_api() -> String {
    "https://public-api.granola.ai".to_owned()
}

/// The `[integrations.granola]` section.
#[derive(Debug, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct GranolaConfig {
    /// The Granola public API's base URL (default `https://public-api.granola.ai`; `https`, or
    /// `http` on a loopback host for tests).
    #[serde(default = "default_granola_api")]
    #[garde(length(min = 1, max = 300))]
    pub base_url: String,
    /// The workspace API key. With it set, the organization connection is declared.
    #[serde(default)]
    #[garde(skip)]
    pub api_key: Option<Secret>,
    /// The Granola folder whose notes are imported (required with `api_key`).
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 100)))]
    pub folder_id: Option<String>,
}

fn default_meta_graph_api() -> String {
    "https://graph.facebook.com".to_owned()
}

/// The `[integrations.meta_ads]` section.
#[derive(Debug, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct MetaAdsConfig {
    /// The Graph API's base URL (default `https://graph.facebook.com`; `https`, or `http` on a
    /// loopback host for tests).
    #[serde(default = "default_meta_graph_api")]
    #[garde(length(min = 1, max = 300))]
    pub base_url: String,
}

fn default_google_ads_api() -> String {
    "https://googleads.googleapis.com".to_owned()
}

fn default_google_ads_token() -> String {
    "https://oauth2.googleapis.com/token".to_owned()
}

/// The `[integrations.google_ads]` section (CM6b, ADR-0108 section 2). The OAuth client id and
/// secret are static app secrets held in server configuration; set together, or not at all (the
/// provider is then not configured). The admin's refresh token arrives through Connect.
#[derive(Debug, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct GoogleAdsConfig {
    /// The OAuth client id of the Cloud project.
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 300)))]
    pub client_id: Option<String>,
    /// The OAuth client secret.
    #[serde(default)]
    #[garde(skip)]
    pub client_secret: Option<Secret>,
    /// The Google Ads API's base URL (default `https://googleads.googleapis.com`; `https`, or
    /// `http` on a loopback host for tests).
    #[serde(default = "default_google_ads_api")]
    #[garde(length(min = 1, max = 300))]
    pub api_base_url: String,
    /// The OAuth token endpoint (default `https://oauth2.googleapis.com/token`; `https`, or `http`
    /// on a loopback host for tests).
    #[serde(default = "default_google_ads_token")]
    #[garde(length(min = 1, max = 300))]
    pub token_url: String,
}

fn default_linkedin_api() -> String {
    "https://api.linkedin.com".to_owned()
}

fn default_linkedin_token() -> String {
    "https://www.linkedin.com/oauth/v2/accessToken".to_owned()
}

/// The `[integrations.linkedin_ads]` section.
#[derive(Debug, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct LinkedinAdsConfig {
    /// The LinkedIn API's base URL (default `https://api.linkedin.com`; `https`, or `http` on a
    /// loopback host for tests).
    #[serde(default = "default_linkedin_api")]
    #[garde(length(min = 1, max = 300))]
    pub base_url: String,
    /// The OAuth token endpoint (refresh grant).
    #[serde(default = "default_linkedin_token")]
    #[garde(length(min = 1, max = 300))]
    pub token_url: String,
    /// The LinkedIn app's client id. Set together with `client_secret`, or not at all (token
    /// refresh and introspection are then off).
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 300)))]
    pub client_id: Option<String>,
    /// The LinkedIn app's client secret.
    #[serde(default)]
    #[garde(skip)]
    pub client_secret: Option<Secret>,
}

fn default_zoom_api() -> String {
    "https://api.zoom.us".to_owned()
}

fn default_zoom_oauth() -> String {
    "https://zoom.us".to_owned()
}

fn default_zoom_backfill_days() -> i64 {
    30
}

/// The `[integrations.zoom]` section (CC1b D7). The three credentials of the Server-to-Server
/// OAuth app are static app secrets held in server configuration like the GitHub App key: the
/// client secret is never stored as a connection credential. With all three set, the
/// organization connection is declared.
#[derive(Debug, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ZoomConfig {
    /// The Zoom account id of the app.
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 100)))]
    pub account_id: Option<String>,
    /// The app's client id.
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 200)))]
    pub client_id: Option<String>,
    /// The app's client secret.
    #[serde(default)]
    #[garde(skip)]
    pub client_secret: Option<Secret>,
    /// The Zoom REST API's base URL (default `https://api.zoom.us`; `https`, or `http` on a
    /// loopback host for tests).
    #[serde(default = "default_zoom_api")]
    #[garde(length(min = 1, max = 300))]
    pub base_url: String,
    /// The Zoom OAuth host that mints tokens (default `https://zoom.us`).
    #[serde(default = "default_zoom_oauth")]
    #[garde(length(min = 1, max = 300))]
    pub oauth_url: String,
    /// How far back a backfill, a reconcile and a catch-up read recordings (1 to 365 days;
    /// default 30).
    #[serde(default = "default_zoom_backfill_days")]
    #[garde(range(min = 1, max = 365))]
    pub backfill_days: i64,
}

impl ZoomConfig {
    /// Whether the account id, client id and client secret are all set: the connection is then
    /// declared and the connector is built.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.account_id.is_some() && self.client_id.is_some() && self.client_secret.is_some()
    }
}

/// Whether `url` is absolute and `https`, or `http` on a loopback host (a local stand-in).
fn https_or_loopback(url: &str) -> bool {
    use url::{Host, Url};
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    match parsed.scheme() {
        "https" => parsed.host().is_some(),
        "http" => match parsed.host() {
            Some(Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        },
        _ => false,
    }
}

impl IntegrationsConfig {
    /// The connection section of `provider`: `[integrations.<provider>]`.
    #[must_use]
    pub fn provider_config(&self, provider: &str) -> Option<&ProviderConfig> {
        self.providers.get(provider)
    }

    /// Every provider-keyed connection section, in id order.
    pub fn provider_configs(&self) -> impl Iterator<Item = (&str, &ProviderConfig)> {
        self.providers.iter().map(|(id, c)| (id.as_str(), c))
    }

    /// The decoded master key, when `local_master_key` is set and valid.
    #[must_use]
    pub fn master_key(&self) -> Option<[u8; MASTER_KEY_BYTES]> {
        decode_master_key(self.local_master_key.as_ref()?.expose())
    }

    /// Cross-field checks, as field messages for the app's configuration report.
    #[must_use]
    pub fn check(&self) -> Vec<String> {
        let mut fields = Vec::new();
        if self.key_provider == KeyProviderKind::Kms {
            fields.push(
                "integrations.key_provider: the KMS key provider is not built yet (production track)"
                    .to_owned(),
            );
        }
        if let Some(key) = &self.local_master_key
            && decode_master_key(key.expose()).is_none()
        {
            fields.push(
                "integrations.local_master_key: must be the base64 of exactly 32 bytes (openssl rand -base64 32)"
                    .to_owned(),
            );
        }
        for (provider, section) in self.provider_configs() {
            if url::Url::parse(&section.base_url).is_err() {
                fields.push(format!(
                    "integrations.{provider}.base_url: must be an absolute URL"
                ));
            }
        }
        if let Some(github) = &self.github
            && url::Url::parse(&github.api_base_url).is_err()
        {
            fields.push("integrations.github.api_base_url: must be an absolute URL".to_owned());
        }
        if let Some(github) = &self.github
            && url::Url::parse(&github.oauth_base_url).is_err()
        {
            fields.push("integrations.github.oauth_base_url: must be an absolute URL".to_owned());
        }
        if let Some(google) = &self.google {
            if google.client_id.is_some() != google.client_secret.is_some() {
                fields.push(
                    "integrations.google: client_id and client_secret must be set together"
                        .to_owned(),
                );
            }
            for (name, value) in [
                ("api_base_url", &google.api_base_url),
                ("meet_base_url", &google.meet_base_url),
                ("drive_base_url", &google.drive_base_url),
                ("auth_url", &google.auth_url),
                ("token_url", &google.token_url),
                ("revoke_url", &google.revoke_url),
                ("userinfo_url", &google.userinfo_url),
            ] {
                if !https_or_loopback(value) {
                    fields.push(format!(
                        "integrations.google.{name}: must be an https URL (http only for localhost)"
                    ));
                }
            }
            if let Some(push) = &google.push_base_url
                && !(url::Url::parse(push)
                    .is_ok_and(|u| u.scheme() == "https" && u.host().is_some()))
            {
                fields.push("integrations.google.push_base_url: must be an https URL".to_owned());
            }
        }
        if let Some(digitalocean) = &self.digitalocean {
            if digitalocean.client_id.is_some() != digitalocean.client_secret.is_some() {
                fields.push(
                    "integrations.digitalocean: client_id and client_secret must be set together"
                        .to_owned(),
                );
            }
            for (name, value) in [
                ("auth_url", &digitalocean.auth_url),
                ("token_url", &digitalocean.token_url),
                ("revoke_url", &digitalocean.revoke_url),
                ("api_base_url", &digitalocean.api_base_url),
            ] {
                if !https_or_loopback(value) {
                    fields.push(format!(
                        "integrations.digitalocean.{name}: must be an https URL (http only for localhost)"
                    ));
                }
            }
        }
        if let Some(granola) = &self.granola {
            if !https_or_loopback(&granola.base_url) {
                fields.push(
                    "integrations.granola.base_url: must be an absolute https URL (http only on a loopback host)"
                        .to_owned(),
                );
            }
            if granola.api_key.is_some() && granola.folder_id.is_none() {
                fields.push(
                    "integrations.granola.folder_id: required when api_key is set".to_owned(),
                );
            }
        }
        if let Some(meta) = &self.meta_ads
            && !https_or_loopback(&meta.base_url)
        {
            fields.push(
                "integrations.meta_ads.base_url: must be an absolute https URL (http only on a loopback host)"
                    .to_owned(),
            );
        }
        if let Some(ads) = &self.google_ads {
            if ads.client_id.is_some() != ads.client_secret.is_some() {
                fields.push(
                    "integrations.google_ads: client_id and client_secret must be set together"
                        .to_owned(),
                );
            }
            for (name, value) in [
                ("api_base_url", &ads.api_base_url),
                ("token_url", &ads.token_url),
            ] {
                if !https_or_loopback(value) {
                    fields.push(format!(
                        "integrations.google_ads.{name}: must be an absolute https URL (http only on a loopback host)"
                    ));
                }
            }
        }
        if let Some(linkedin) = &self.linkedin_ads {
            if linkedin.client_id.is_some() != linkedin.client_secret.is_some() {
                fields.push(
                    "integrations.linkedin_ads: client_id and client_secret must be set together"
                        .to_owned(),
                );
            }
            for (name, value) in [
                ("base_url", &linkedin.base_url),
                ("token_url", &linkedin.token_url),
            ] {
                if !https_or_loopback(value) {
                    fields.push(format!(
                        "integrations.linkedin_ads.{name}: must be an absolute https URL (http only on a loopback host)"
                    ));
                }
            }
        }
        if let Some(zoom) = &self.zoom {
            let set = [
                zoom.account_id.is_some(),
                zoom.client_id.is_some(),
                zoom.client_secret.is_some(),
            ];
            if set.iter().any(|s| *s) && !set.iter().all(|s| *s) {
                fields.push(
                    "integrations.zoom: account_id, client_id and client_secret must be set together"
                        .to_owned(),
                );
            }
            for (name, value) in [("base_url", &zoom.base_url), ("oauth_url", &zoom.oauth_url)] {
                if !https_or_loopback(value) {
                    fields.push(format!(
                        "integrations.zoom.{name}: must be an absolute https URL (http only on a loopback host)"
                    ));
                }
            }
        }
        fields
    }
}

pub(crate) fn decode_master_key(text: &str) -> Option<[u8; MASTER_KEY_BYTES]> {
    let bytes = STANDARD.decode(text.trim()).ok()?;
    bytes.try_into().ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod empty_key_tests {
    use super::*;

    #[test]
    fn an_empty_master_key_is_the_same_as_an_absent_one() {
        let cfg: IntegrationsConfig = serde_json::from_str(r#"{"local_master_key":""}"#).unwrap();
        assert!(cfg.local_master_key.is_none());
        assert!(cfg.master_key().is_none());
        assert!(cfg.check().is_empty(), "{:?}", cfg.check());
    }
}
