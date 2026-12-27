//! Root-owned adapter of the integrations service (ADR-0015, SV3 D19): the connectors, the
//! service, its migrations, events, queue, job kinds, schedules and routes, and the server
//! extension that ensures the connections the configuration declares.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use secrecy::SecretString;
use url::Url;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::Db;
use wrapt_events::Events;
use wrapt_identity::Identity;
use wrapt_integrations::{Integrations, IntegrationsConfig, IntegrationsDeps};
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::ads::{AdConnectorHandle, AdImportHandle};
use wrapt_integrations_api::domain::{
    ActionReceipts, CloudServers, GithubApi, GithubRepoAccess, GoogleCalendar, GoogleMail,
    GoogleMeetRecordings, GranolaNotes, MailSecrets, NoCloudServers, NoPersonalCredentials,
    PersonalCredentials, RunnerSecrets, StripeApi, ZoomRecordings,
};
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::events::{GithubPullRequestSyncedV1, GoogleCalendarEvent};
use wrapt_integrations_api::granola::GranolaNoteRead;
use wrapt_integrations_api::mail::{MailSendError, OutboundEmail};
use wrapt_integrations_api::meet::{ByteStream, DriveFileRead};
use wrapt_integrations_api::sdk::ActionReceipt;
use wrapt_integrations_api::sdk::Connector;
use wrapt_integrations_api::zoom::ZoomRecordingRead;
use wrapt_integrations_digitalocean::{DigitalOceanConnector, DigitalOceanSettings};
use wrapt_integrations_github::{
    DbMintAudit, GithubConfig, GithubConnector, GithubUserConnector, GithubUserSettings, no_github,
    user_unconfigured,
};
use wrapt_integrations_google::{GoogleConnector, GoogleSettings};
use wrapt_integrations_google_ads::{GoogleAdsConnector, GoogleAdsSettings};
use wrapt_integrations_granola::GranolaConnector;
use wrapt_integrations_linkedin_ads::{LinkedinAdsConnector, LinkedinSettings};
use wrapt_integrations_meta_ads::MetaAdsConnector;
use wrapt_integrations_stripe::{LateStripeEvents, StripeConnector, StripeSettings};
use wrapt_integrations_zoom::{ZoomConnector, ZoomSettings};

use crate::supervise::Task;
use crate::{AppBuilder, BuildError, Platform, ServerExtension};

/// How long a failed `ensure_configured` waits before it tries again (D7).
const ENSURE_RETRY: Duration = Duration::from_secs(60);

/// Granola's public API, the base URL when `[integrations.granola]` is absent.
const DEFAULT_GRANOLA_API: &str = "https://public-api.granola.ai";

/// The service's migrator, events, queue, job kinds, schedules, routes and startup task.
pub(crate) fn register(app: &mut AppBuilder) {
    app.service(wrapt_integrations_api::MODULE, wrapt_integrations::SCHEMA)
        .migrations(wrapt_integrations::migrator_spec())
        .events(wrapt_integrations::module_events());
    app.queue(wrapt_integrations::queue_spec());
    app.job_kind_with(|p| wrapt_integrations::process_delivery_job(p.integrations.clone()));
    app.job_kind_with(|p| wrapt_integrations::sync_job(p.integrations.clone()));
    app.job_kind_with(|p| wrapt_integrations::reconcile_job(p.integrations.clone()));
    app.job_kind_with(|p| wrapt_integrations::refresh_job(p.integrations.clone()));
    app.job_kind_with(|p| wrapt_integrations::refresh_sweep_job(p.integrations.clone()));
    app.job_kind_with(|p| wrapt_integrations::poll_job(p.integrations.clone()));
    app.job_kind_with(|p| wrapt_integrations::issued_tokens_job(p.integrations.clone()));
    app.schedule(wrapt_integrations::reconcile_schedule())
        .schedule(wrapt_integrations::refresh_sweep_schedule())
        .schedule(wrapt_integrations::poll_schedule())
        .schedule(wrapt_integrations::issued_tokens_schedule());
    app.privacy_with(|p| {
        wrapt_integrations::privacy_entry(std::sync::Arc::new(
            wrapt_integrations::IntegrationsPrivacy::new(p.integrations.clone()),
        ))
    });
    app.routes_with(|p| wrapt_integrations::http::routes(p.integrations.clone()));
    app.server_extension_with(wrapt_integrations_api::MODULE, |p| {
        let integrations = p.integrations.clone();
        ServerExtension {
            router: Router::new(),
            tasks: vec![Task::new("integrations.ensure", move |token| async move {
                ensure_until_done(&integrations, token).await;
                Ok::<(), std::convert::Infallible>(())
            })],
        }
    });
}

/// Ensures the configured connections at startup and keeps retrying while it fails or a
/// provider waits for its plugin to be enabled, then idles until the server stops (a supervised
/// task that returns early counts as a failure).
async fn ensure_until_done(
    integrations: &Integrations,
    token: tokio_util::sync::CancellationToken,
) {
    integrations
        .ensure_until_settled(token.cancelled(), ENSURE_RETRY)
        .await;
    token.cancelled().await;
}

/// What the composition holds of the service.
pub(crate) struct Built {
    pub(crate) integrations: Integrations,
    pub(crate) github: Option<Arc<GithubConnector>>,
    pub(crate) google: Option<Arc<GoogleConnector>>,
    /// The DigitalOcean connector (cloud runners, OV4d), when this server has an OAuth app.
    pub(crate) digitalocean: Option<Arc<DigitalOceanConnector>>,
    pub(crate) granola: Option<Arc<GranolaConnector>>,
    pub(crate) zoom: Option<Arc<ZoomConnector>>,
    /// The Stripe connector (always present: keys arrive through Connect).
    pub(crate) stripe: Arc<StripeConnector>,
    /// Where the Revenue adapter binds its `StripeEvents`.
    pub(crate) stripe_events: Arc<LateStripeEvents>,
    /// Where Campaigns binds its `AdImportDirectory` (the ad connectors read through it).
    pub(crate) ad_import: AdImportHandle,
    /// Where Campaigns reads the ad connectors from (CM6d); bound to the service here.
    pub(crate) ad_connectors: AdConnectorHandle,
}

/// Builds the connectors and the service (D19).
///
/// A connector whose settings cannot be used (an unreadable or malformed App key, an unusable
/// Google URL) is left out *and its section is cleared* from the configuration the service gets, so
/// the catalog and `provider_configured` do not report it as configured and `ensure_configured`
/// does not try to connect it. GitHub stays in the catalog through
/// [`wrapt_integrations_github::unconfigured`].
pub(crate) fn build(
    mut config: IntegrationsConfig,
    db: &Db,
    clock: Arc<dyn wrapt_core::time::Clock>,
    events: Events,
    identity: Identity,
    public_origin: &Url,
    plugin_gate: &crate::plugin_gate::PluginGate,
) -> Result<Built, BuildError> {
    let github = config.github.as_ref().and_then(|g| {
        GithubConnector::from_config(
            &GithubConfig {
                app_id: g.app_id.clone(),
                private_key_path: g.private_key_path.clone(),
                installation_id: g.installation_id.clone(),
                webhook_secret: None,
                api_base_url: g.api_base_url.clone(),
            },
            DbMintAudit::new(db.clone()),
        )
    });
    if github.is_none() {
        config.github = None;
    }
    // The per-person GitHub sign-in needs a usable App and the App's OAuth client. When it cannot
    // be built the client values are cleared, so `provider_configured("github_user")` agrees with
    // the stand-in in the catalog.
    let github_user = config.github.as_ref().and_then(|g| {
        let (Some(id), Some(secret)) = (g.client_id.as_ref(), g.client_secret.as_ref()) else {
            return None;
        };
        GithubUserConnector::new(GithubUserSettings {
            client_id: id.clone(),
            client_secret: SecretString::from(secret.expose().to_owned()),
            oauth_base_url: g.oauth_base_url.clone(),
            api_base_url: g.api_base_url.clone(),
        })
    });
    if github_user.is_none()
        && let Some(g) = config.github.as_mut()
    {
        g.client_id = None;
        g.client_secret = None;
    }
    let google = config.google.as_ref().and_then(google_connector);
    if google.is_none() {
        config.google = None;
    }
    // DigitalOcean (OV4d): built only when the server holds the company's OAuth app
    // (`[integrations.digitalocean]`); without one the provider stays in the catalog as not
    // configured and `cloud_servers()` offers nothing.
    let digitalocean = config
        .digitalocean
        .as_deref()
        .and_then(digitalocean_connector);
    if digitalocean.is_none() {
        config.digitalocean = None;
    }

    // The Granola base URL is the configured one, or the public API's. An unusable one leaves the
    // connector out and clears the section, so Granola reports as not configured.
    let granola_base = config
        .granola
        .as_ref()
        .map_or_else(|| DEFAULT_GRANOLA_API.to_owned(), |g| g.base_url.clone());
    let granola = Url::parse(&granola_base)
        .ok()
        .and_then(GranolaConnector::new);
    if granola.is_none() {
        config.granola = None;
    }

    // Zoom needs the app's three credentials; without them (or with an unusable URL) the catalog
    // lists it as not configured and nothing is declared.
    let zoom = config.zoom.as_deref().and_then(zoom_connector);
    if zoom.is_none() {
        config.zoom = None;
    }

    // Stripe is always built: it holds no key (keys arrive through Connect). Revenue binds its
    // event receiver into `stripe_events` later; until then deliveries are retried.
    let stripe_events = Arc::new(LateStripeEvents::new());
    let stripe = StripeConnector::new(
        stripe_settings(config.stripe.as_ref()),
        clock.clone(),
        stripe_events.clone(),
    );

    // The Meta Ads connector (CM6a): always built, so the catalog lists it; it is available only
    // while the opt-in `meta-ads-connector` plugin is enabled (provider gate below) and its
    // stream only while Campaigns is (stream owner map). It makes no call until a connection
    // exists, and a connection only exists after an admin installed the plugin and connected it.
    let ad_import = AdImportHandle::new();
    let meta_base = config.meta_ads.as_ref().map_or_else(
        || wrapt_integrations_meta_ads::graph::DEFAULT_BASE_URL.to_owned(),
        |m| m.base_url.clone(),
    );
    let meta_ads = Url::parse(&meta_base)
        .ok()
        .and_then(|base| MetaAdsConnector::new(base, ad_import.clone(), clock.clone()));
    if meta_ads.is_none() {
        config.meta_ads = None;
    }

    // The Google Ads connector (CM6b): built only when the server holds the OAuth client of the
    // company's Cloud project (`[integrations.google_ads]`); without one the provider is simply
    // absent from the catalog and an install changes nothing. Gated like Meta below.
    let google_ads = config.google_ads.as_ref().and_then(|g| {
        google_ads_settings(g)
            .and_then(|s| GoogleAdsConnector::new(s, ad_import.clone(), clock.clone()))
    });
    if google_ads.is_none() {
        config.google_ads = None;
    }

    // The LinkedIn Ads connector (CM6c): built like Meta's. Without `[integrations.linkedin_ads]`
    // the defaults apply and no app credentials are held (no introspection, refresh answers
    // `token_expired`); an unusable URL leaves the provider not configured.
    let linkedin_ads = linkedin_settings(config.linkedin_ads.as_ref())
        .and_then(|settings| LinkedinAdsConnector::new(settings, ad_import.clone(), clock.clone()));
    if linkedin_ads.is_none() {
        config.linkedin_ads = None;
    }

    let mut connectors: Vec<Arc<dyn Connector>> = vec![
        github
            .as_ref()
            .map_or_else(wrapt_integrations_github::unconfigured, |g| g.connector()),
    ];
    connectors.push(
        github_user
            .as_ref()
            .map_or_else(user_unconfigured, |g| g.connector()),
    );
    connectors.push(
        google
            .as_ref()
            .map_or_else(wrapt_integrations_google::unconfigured, |g| g.connector()),
    );
    if let Some(granola) = &granola {
        connectors.push(granola.connector());
    }
    if let Some(meta_ads) = &meta_ads {
        connectors.push(meta_ads.connector());
    }
    if let Some(google_ads) = &google_ads {
        connectors.push(google_ads.connector());
    }
    if let Some(linkedin_ads) = &linkedin_ads {
        connectors.push(linkedin_ads.connector());
    }
    connectors.push(
        zoom.as_ref()
            .map_or_else(wrapt_integrations_zoom::unconfigured, |z| z.connector()),
    );
    connectors.push(stripe.connector());
    connectors.push(
        digitalocean
            .as_ref()
            .map_or_else(wrapt_integrations_digitalocean::unconfigured, |d| {
                d.connector()
            }),
    );
    let integrations = Integrations::new(
        IntegrationsDeps {
            db: db.clone(),
            clock,
            events,
            identity,
        },
        config,
        connectors,
    )
    .map_err(|e| BuildError::Registration {
        problems: vec![e.to_string()],
    })?;
    if let Some(github) = &github {
        github.bind_host(integrations.host());
    }
    if let Some(github_user) = &github_user {
        github_user.bind_host(integrations.host());
    }
    if let Some(google) = &google {
        google.bind_host(integrations.host());
    }
    if let Some(digitalocean) = &digitalocean {
        digitalocean.bind_host(integrations.host());
    }
    // The one URL the owner registers with every OAuth provider (D2).
    integrations.bind_oauth_redirect(oauth_redirect(public_origin));
    if let Some(granola) = &granola {
        granola.bind_host(integrations.host());
    }
    if let Some(zoom) = &zoom {
        zoom.bind_host(integrations.host());
    }
    stripe.bind_host(integrations.host());
    // Meetings-only provider streams stop while Meetings is not enabled (PL5 T3b) and the Stripe
    // event gap-fill while Revenue is not enabled (PL7 Revenue); the shared Google calendar
    // stream and the connections keep working.
    let gate = plugin_gate.clone();
    integrations.bind_stream_owners(
        meetings_stream_owners(),
        Arc::new(move |module| gate.module_enabled(module)),
    );
    // A provider that belongs to a connector plugin: while the plugin is not enabled the catalog
    // says not configured and connecting is refused; the connections and their credentials stay.
    // Every other provider is always available.
    let gate = plugin_gate.clone();
    integrations.bind_provider_gate(Arc::new(move |provider| {
        match provider {
            // The Meta Ads provider belongs to the opt-in `meta-ads-connector` plugin (CM6a):
            // with no row (not installed) or any state but enabled it is not configured.
            "meta_ads" => gate.module_enabled(META_ADS_MODULE),
            // The Google Ads provider belongs to the opt-in `google-ads-connector` plugin (CM6b).
            "google_ads" => gate.module_enabled(GOOGLE_ADS_MODULE),
            // The LinkedIn Ads provider belongs to the opt-in `linkedin-ads-connector` plugin
            // (CM6c), gated the same way.
            "linkedin_ads" => gate.module_enabled(LINKEDIN_ADS_MODULE),
            _ => true,
        }
    }));
    // Campaigns lists the ad connectors through this port, never the integrations tables (CM6d).
    let ad_connectors = AdConnectorHandle::new();
    let _ = ad_connectors.set(Arc::new(integrations.clone()));
    Ok(Built {
        integrations,
        github,
        google,
        digitalocean,
        granola,
        zoom,
        stripe,
        stripe_events,
        ad_import,
        ad_connectors,
    })
}

/// The provider streams only one plugin reads, and the plugin module that owns them: Meetings'
/// four recording and note streams, Revenue's `stripe_event` gap-fill and Campaigns' Meta Ads
/// daily report (the `meta-ads-connector` plugin serves it; Campaigns consumes it).
pub(crate) fn meetings_stream_owners() -> std::collections::BTreeMap<String, String> {
    let meetings = [
        "granola_note",
        "granola_note_changes",
        "zoom_recording",
        "google_meet_recording",
    ]
    .into_iter()
    .map(|stream| (stream.to_owned(), wrapt_meetings_api::MODULE.to_owned()));
    let revenue = std::iter::once((
        wrapt_integrations_stripe::STREAM.to_owned(),
        wrapt_revenue_api::MODULE.to_owned(),
    ));
    let campaigns = std::iter::once((
        wrapt_integrations_meta_ads::sync::STREAM.to_owned(),
        wrapt_campaigns_api::MODULE.to_owned(),
    ));
    let google_ads = std::iter::once((
        wrapt_integrations_google_ads::sync::STREAM.to_owned(),
        wrapt_campaigns_api::MODULE.to_owned(),
    ));
    let linkedin = std::iter::once((
        wrapt_integrations_linkedin_ads::sync::STREAM.to_owned(),
        wrapt_campaigns_api::MODULE.to_owned(),
    ));
    meetings
        .chain(revenue)
        .chain(campaigns)
        .chain(google_ads)
        .chain(linkedin)
        .collect()
}

/// The Google Ads connector's settings from `[integrations.google_ads]`: `None` unless the OAuth
/// client id and secret are both set and both URLs parse.
fn google_ads_settings(g: &wrapt_integrations::GoogleAdsConfig) -> Option<GoogleAdsSettings> {
    let (Some(client_id), Some(secret)) = (g.client_id.as_ref(), g.client_secret.as_ref()) else {
        return None;
    };
    Some(GoogleAdsSettings {
        api_base_url: Url::parse(&g.api_base_url).ok()?,
        token_url: Url::parse(&g.token_url).ok()?,
        client_id: client_id.clone(),
        client_secret: SecretString::from(secret.expose().to_owned()),
    })
}

/// The Stripe connector's settings from `[integrations.stripe]`. An unusable `base_url` falls back
/// to Stripe's API with a warning (the client refuses a non-`https` URL on its own).
fn stripe_settings(config: Option<&wrapt_integrations::StripeConfig>) -> StripeSettings {
    let mut settings = StripeSettings::default();
    let Some(config) = config else {
        return settings;
    };
    settings.allow_live = config.allow_live;
    if let Some(base) = &config.base_url {
        match Url::parse(base) {
            Ok(url) => settings.base_url = url,
            Err(_) => tracing::warn!(
                "integrations: [integrations.stripe] base_url is not a URL; using Stripe's API"
            ),
        }
    }
    settings
}

/// `<public origin>/api/v1/integrations/oauth/callback`, keeping the origin's scheme, host and
/// port.
fn oauth_redirect(public_origin: &Url) -> Url {
    let mut base = public_origin.clone();
    base.set_path("/");
    base.set_query(None);
    base.set_fragment(None);
    #[allow(clippy::expect_used)]
    base.join("api/v1/integrations/oauth/callback")
        .expect("a constant relative path joins any base URL")
}

/// The LinkedIn Ads settings for `[integrations.linkedin_ads]` (the defaults when the section is
/// absent), or `None` (with a warning that names the field, never a secret) when a URL does not
/// parse.
fn linkedin_settings(
    section: Option<&wrapt_integrations::LinkedinAdsConfig>,
) -> Option<LinkedinSettings> {
    let parse = |field: &str, value: &str| match Url::parse(value) {
        Ok(url) => Some(url),
        Err(_) => {
            tracing::warn!(
                field,
                "integrations: LinkedIn Ads setting is not a URL; LinkedIn Ads is not configured"
            );
            None
        }
    };
    let Some(l) = section else {
        return Some(LinkedinSettings {
            base_url: parse(
                "integrations.linkedin_ads.base_url",
                wrapt_integrations_linkedin_ads::config::DEFAULT_BASE_URL,
            )?,
            token_url: parse(
                "integrations.linkedin_ads.token_url",
                wrapt_integrations_linkedin_ads::config::DEFAULT_TOKEN_URL,
            )?,
            client_id: None,
            client_secret: None,
        });
    };
    Some(LinkedinSettings {
        base_url: parse("integrations.linkedin_ads.base_url", &l.base_url)?,
        token_url: parse("integrations.linkedin_ads.token_url", &l.token_url)?,
        client_id: l.client_id.clone(),
        client_secret: l
            .client_secret
            .as_ref()
            .map(|s| SecretString::from(s.expose().to_owned())),
    })
}

/// The Google connector for `[integrations.google]`, or `None` (with a warning that names the
/// field, never a secret) when the client is incomplete or a setting is unusable.
fn google_connector(g: &wrapt_integrations::GoogleConfig) -> Option<Arc<GoogleConnector>> {
    let (Some(id), Some(secret)) = (g.client_id.as_ref(), g.client_secret.as_ref()) else {
        return None;
    };
    let parse = |field: &str, value: &str| match Url::parse(value) {
        Ok(url) => Some(url),
        Err(_) => {
            tracing::warn!(
                field,
                "integrations: Google setting is not a URL; Google is not configured"
            );
            None
        }
    };
    let mut settings =
        GoogleSettings::new(id.clone(), SecretString::from(secret.expose().to_owned()));
    settings.api_base_url = parse("integrations.google.api_base_url", &g.api_base_url)?;
    settings.meet_base_url = parse("integrations.google.meet_base_url", &g.meet_base_url)?;
    settings.drive_base_url = parse("integrations.google.drive_base_url", &g.drive_base_url)?;
    settings.auth_url = parse("integrations.google.auth_url", &g.auth_url)?;
    settings.token_url = parse("integrations.google.token_url", &g.token_url)?;
    settings.revoke_url = parse("integrations.google.revoke_url", &g.revoke_url)?;
    settings.userinfo_url = parse("integrations.google.userinfo_url", &g.userinfo_url)?;
    if let Some(push) = &g.push_base_url {
        settings.push_base_url = Some(parse("integrations.google.push_base_url", push)?);
    }
    settings.backfill_days = g.backfill_days;
    match GoogleConnector::new(settings) {
        Ok(connector) => Some(connector),
        Err(error) => {
            tracing::warn!(%error, "integrations: the Google connector cannot start; Google is not configured");
            None
        }
    }
}

/// The DigitalOcean connector for `[integrations.digitalocean]`, or `None` (with a warning that
/// names the field, never a secret) when the client is incomplete or a setting is unusable.
fn digitalocean_connector(
    d: &wrapt_integrations::DigitalOceanConfig,
) -> Option<Arc<DigitalOceanConnector>> {
    let (Some(id), Some(secret)) = (d.client_id.as_ref(), d.client_secret.as_ref()) else {
        return None;
    };
    let parse = |field: &str, value: &str| match Url::parse(value) {
        Ok(url) => Some(url),
        Err(_) => {
            tracing::warn!(
                field,
                "integrations: DigitalOcean setting is not a URL; DigitalOcean is not configured"
            );
            None
        }
    };
    let mut settings =
        DigitalOceanSettings::new(id.clone(), SecretString::from(secret.expose().to_owned()));
    settings.scopes.clone_from(&d.scopes);
    settings.auth_url = parse("integrations.digitalocean.auth_url", &d.auth_url)?;
    settings.token_url = parse("integrations.digitalocean.token_url", &d.token_url)?;
    settings.revoke_url = parse("integrations.digitalocean.revoke_url", &d.revoke_url)?;
    settings.api_base_url = parse("integrations.digitalocean.api_base_url", &d.api_base_url)?;
    match DigitalOceanConnector::new(settings) {
        Ok(connector) => Some(connector),
        Err(error) => {
            tracing::warn!(%error, "integrations: the DigitalOcean connector cannot start; DigitalOcean is not configured");
            None
        }
    }
}

/// The Zoom connector for `[integrations.zoom]`, or `None` (with a warning that names the field,
/// never a secret) when the app's credentials are incomplete or a URL is unusable.
fn zoom_connector(z: &wrapt_integrations::ZoomConfig) -> Option<Arc<ZoomConnector>> {
    let (Some(account), Some(id), Some(secret)) = (
        z.account_id.as_ref(),
        z.client_id.as_ref(),
        z.client_secret.as_ref(),
    ) else {
        return None;
    };
    let parse = |field: &str, value: &str| match Url::parse(value) {
        Ok(url) => Some(url),
        Err(_) => {
            tracing::warn!(
                field,
                "integrations: Zoom setting is not a URL; Zoom is not configured"
            );
            None
        }
    };
    let mut settings = ZoomSettings::new(
        account.clone(),
        id.clone(),
        SecretString::from(secret.expose().to_owned()),
    );
    settings.base_url = parse("integrations.zoom.base_url", &z.base_url)?;
    settings.oauth_url = parse("integrations.zoom.oauth_url", &z.oauth_url)?;
    settings.backfill_days = z.backfill_days;
    ZoomConnector::new(settings)
}

impl Platform {
    /// Per-thread GitHub tokens (ADR-0055): the GitHub App connector, or `NotConfigured` when
    /// this server has no usable App. Threads takes it as `ThreadsDeps.github`.
    #[must_use]
    pub fn github_repo_access(&self) -> Arc<dyn GithubRepoAccess> {
        self.github
            .as_ref()
            .map_or_else(no_github, |g| g.repo_access())
    }

    /// Reads of GitHub for other modules (manual pull request links, ADR-0035): answers `None`
    /// when GitHub is not configured.
    #[must_use]
    pub fn github_api(&self) -> Arc<dyn GithubApi> {
        self.github
            .as_ref()
            .map_or_else(|| Arc::new(NoGithubApi) as Arc<dyn GithubApi>, |g| g.api())
    }

    /// Each person's own credential by provider, for the credentials a harness declares: never an
    /// organization connection or another person's. No connector of the core serves one, so it
    /// answers `None` for everyone (a thread then runs without the credential).
    #[must_use]
    pub fn personal_credentials(&self) -> Arc<dyn PersonalCredentials> {
        Arc::new(NoPersonalCredentials)
    }

    /// Reads of Google Calendar for other modules (ADR-0046: Meetings expands a recurring
    /// series): fails with `ProviderUnavailable` when this server has no Google client.
    #[must_use]
    pub fn google_calendar(&self) -> Arc<dyn GoogleCalendar> {
        self.google.as_ref().map_or_else(
            || Arc::new(NoGoogleCalendar) as Arc<dyn GoogleCalendar>,
            |g| g.calendar(),
        )
    }

    /// Sending mail from a person's own Gmail (ML1a, ADR-0110): the Google connector's send
    /// behind the execute-and-persist boundary (receipt and `integrations.action.*` event in one
    /// transaction). Answers `mail_not_enabled` when this server has no Google client.
    #[must_use]
    pub fn google_mail(&self) -> Arc<dyn GoogleMail> {
        self.google.as_ref().map_or_else(
            || Arc::new(NoGoogleMail) as Arc<dyn GoogleMail>,
            |g| self.integrations.persisting_mail(g.mail()),
        )
    }

    /// The read-only lookup of stored action receipts (system callers only).
    #[must_use]
    pub fn action_receipts(&self) -> Arc<dyn ActionReceipts> {
        Arc::new(self.integrations.clone())
    }

    /// The secrets runner profiles name with `store:NAME` (OS4b-4, ADR-0117): administrators set
    /// them, the delivery route opens them (service-account or system contexts only).
    #[must_use]
    pub fn runner_secrets(&self) -> Arc<dyn RunnerSecrets> {
        Arc::new(self.integrations.clone())
    }

    /// Creating and destroying servers at a cloud provider (OV4d, ADR-0125): DigitalOcean while
    /// this server has its OAuth app, and nothing (every call `Unconfigured`) otherwise. Threads
    /// is the only caller; the ownership check of every call runs in the integrations service.
    #[must_use]
    pub fn cloud_servers(&self) -> Arc<dyn CloudServers> {
        self.digitalocean.as_ref().map_or_else(
            || Arc::new(NoCloudServers) as Arc<dyn CloudServers>,
            |d| d.cloud_servers(),
        )
    }

    /// The SMTP password of the instance mail settings (OS6j, D2): administrators set it, the
    /// mail resolver opens it (system or service-account contexts only).
    #[must_use]
    pub fn mail_secrets(&self) -> Arc<dyn MailSecrets> {
        Arc::new(self.integrations.clone())
    }

    /// Meet recordings in a person's Drive for the Meetings module (CC1b D6): the Google
    /// connector's file metadata and streamed download, or `NotConfigured` / `ProviderUnavailable`
    /// when this server has no Google client. System callers only.
    #[must_use]
    pub fn google_meet_recordings(&self) -> Arc<dyn GoogleMeetRecordings> {
        self.google.as_ref().map_or_else(
            || Arc::new(NoGoogleMeet) as Arc<dyn GoogleMeetRecordings>,
            |g| g.meet_recordings(),
        )
    }

    /// Zoom cloud recordings for the Meetings module (CC1b D7): the Zoom connector's recording
    /// read, streamed download and account check, or `NotConfigured` / `ProviderUnavailable` when
    /// this server has no Zoom app configured. System callers only.
    #[must_use]
    pub fn zoom_recordings(&self) -> Arc<dyn ZoomRecordings> {
        self.zoom.as_ref().map_or_else(
            || Arc::new(NoZoom) as Arc<dyn ZoomRecordings>,
            |z| z.recordings(),
        )
    }

    /// Reads of Stripe for the Revenue module (DT7c D4): the Stripe connector's retrieve and list
    /// calls through a connection's key and its limiter. System callers only.
    #[must_use]
    pub fn stripe_api(&self) -> Arc<dyn StripeApi> {
        self.stripe.api()
    }

    /// Full Granola notes for the Meetings module (ADR-0047): the Granola connector's read, or
    /// `NotConfigured` when this server could not start the connector (an unusable base URL).
    /// The same answer comes while no Granola connection is active. System callers only.
    #[must_use]
    pub fn granola_notes(&self) -> Arc<dyn GranolaNotes> {
        self.granola.as_ref().map_or_else(
            || Arc::new(NoGranola) as Arc<dyn GranolaNotes>,
            |g| g.notes(),
        )
    }
}

/// The GitHub read API of a server without GitHub.
struct NoGithubApi;

#[async_trait]
impl GithubApi for NoGithubApi {
    async fn pull_request(
        &self,
        _cx: &Ctx,
        _repository: &str,
        _number: u64,
    ) -> Result<Option<GithubPullRequestSyncedV1>, IntegrationsError> {
        Ok(None)
    }

    async fn users_by_login(
        &self,
        _cx: &Ctx,
        _logins: &[String],
    ) -> Result<std::collections::BTreeMap<String, uuid::Uuid>, IntegrationsError> {
        Ok(std::collections::BTreeMap::new())
    }

    async fn logins_of(
        &self,
        _cx: &Ctx,
        _users: &[uuid::Uuid],
    ) -> Result<Vec<String>, IntegrationsError> {
        Ok(Vec::new())
    }
}

/// The module namespace of the `meta-ads-connector` plugin (`native.legacy_module`).
const META_ADS_MODULE: &str = "meta_ads";
/// The module namespace of the `google-ads-connector` plugin (`native.legacy_module`).
const GOOGLE_ADS_MODULE: &str = "google_ads";

/// The module namespace of the `linkedin-ads-connector` plugin (`native.legacy_module`).
const LINKEDIN_ADS_MODULE: &str = "linkedin_ads";

/// The Google Calendar read API of a server without a Google client.
struct NoGoogleCalendar;

#[async_trait]
impl GoogleCalendar for NoGoogleCalendar {
    async fn instances(
        &self,
        _cx: &Ctx,
        _connection_id: ConnectionId,
        _event_id: &str,
        _time_min: Timestamp,
        _time_max: Timestamp,
    ) -> Result<Vec<GoogleCalendarEvent>, IntegrationsError> {
        Err(IntegrationsError::ProviderUnavailable)
    }
}

/// The mail send of a server without a Google client: nobody has email enabled.
struct NoGoogleMail;

#[async_trait]
impl GoogleMail for NoGoogleMail {
    async fn send(
        &self,
        _cx: &Ctx,
        _user_id: uuid::Uuid,
        _email: OutboundEmail,
        _idempotency_key: &str,
    ) -> Result<ActionReceipt, MailSendError> {
        Err(MailSendError::NotEnabled)
    }
}

/// The Meet recordings read of a server without a Google client.
struct NoGoogleMeet;

#[async_trait]
impl GoogleMeetRecordings for NoGoogleMeet {
    async fn drive_file(
        &self,
        _cx: &Ctx,
        _connection_id: ConnectionId,
        _file_id: &str,
    ) -> Result<DriveFileRead, IntegrationsError> {
        Ok(DriveFileRead::NotConfigured)
    }

    async fn download(
        &self,
        _cx: &Ctx,
        _connection_id: ConnectionId,
        _file_id: &str,
    ) -> Result<ByteStream, IntegrationsError> {
        Err(IntegrationsError::ProviderUnavailable)
    }
}

/// The Granola notes read of a server whose Granola connector could not start.
struct NoGranola;

#[async_trait]
impl GranolaNotes for NoGranola {
    async fn note(&self, _cx: &Ctx, _id: &str) -> Result<GranolaNoteRead, IntegrationsError> {
        Ok(GranolaNoteRead::NotConfigured)
    }
}

/// The Zoom recordings read of a server without a Zoom app.
struct NoZoom;

#[async_trait]
impl ZoomRecordings for NoZoom {
    async fn recording(
        &self,
        _cx: &Ctx,
        _meeting_uuid: &str,
    ) -> Result<ZoomRecordingRead, IntegrationsError> {
        Ok(ZoomRecordingRead::NotConfigured)
    }

    async fn download(
        &self,
        _cx: &Ctx,
        _meeting_uuid: &str,
        _file_id: &str,
    ) -> Result<ByteStream, IntegrationsError> {
        Err(IntegrationsError::ProviderUnavailable)
    }

    async fn meeting_in_account(
        &self,
        _cx: &Ctx,
        _meeting_id: i64,
    ) -> Result<Option<bool>, IntegrationsError> {
        Ok(None)
    }
}
