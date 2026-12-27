//! The server's settings for the GitHub App (D14, D19).

use secrecy::SecretString;

/// The GitHub API's public base URL.
pub const DEFAULT_API_BASE_URL: &str = "https://api.github.com";

/// What the server holds about its GitHub App. The composition root builds it from
/// `[integrations.github]`, whose environment names are
/// `WRAPT__INTEGRATIONS__GITHUB__{APP_ID,PRIVATE_KEY_PATH,INSTALLATION_ID,WEBHOOK_SECRET,API_BASE_URL}`.
///
/// The private key is never in configuration, only the path of its PEM file.
#[derive(Debug, Clone)]
pub struct GithubConfig {
    /// The App's id (or client id): the JWT's `iss`.
    pub app_id: String,
    /// The PEM file of the App's private key (PKCS#1 or PKCS#8).
    pub private_key_path: String,
    /// The installation to connect at startup. Read by the core's `ensure_configured`, not by
    /// the connector.
    pub installation_id: Option<String>,
    /// The App's webhook secret. Read by the core's `ensure_configured`, not by the connector.
    pub webhook_secret: Option<SecretString>,
    /// The REST API's base URL ([`DEFAULT_API_BASE_URL`]; a mock server in tests).
    pub api_base_url: String,
}

/// GitHub's public OAuth base URL.
pub const DEFAULT_OAUTH_BASE_URL: &str = "https://github.com";

/// What the server holds for the per-user "Connect GitHub" flow (OB3): the App's OAuth client and
/// the two base URLs (a mock server in tests). Built from `[integrations.github]`'s
/// `client_id`, `client_secret`, `oauth_base_url` and `api_base_url`.
#[derive(Clone)]
pub struct GithubUserSettings {
    /// The App's OAuth client id.
    pub client_id: String,
    /// The App's OAuth client secret.
    pub client_secret: SecretString,
    /// The base URL of the OAuth endpoints ([`DEFAULT_OAUTH_BASE_URL`]).
    pub oauth_base_url: String,
    /// The REST API's base URL ([`DEFAULT_API_BASE_URL`]).
    pub api_base_url: String,
}

impl std::fmt::Debug for GithubUserSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GithubUserSettings")
            .field("client_id", &self.client_id)
            .field("client_secret", &"[redacted]")
            .field("oauth_base_url", &self.oauth_base_url)
            .field("api_base_url", &self.api_base_url)
            .finish()
    }
}
