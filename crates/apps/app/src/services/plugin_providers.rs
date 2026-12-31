//! The providers that only our own plugins read (ADR-0015): Granola and Zoom for Meetings, Stripe
//! for Revenue, and the ad networks of the opt-in connector plugins for Campaigns. A build without
//! the plugins has none of them. GitHub and DigitalOcean belong to the core, and so does Google,
//! which such a build does not offer ([`super::integrations`]).

use std::sync::Arc;

use async_trait::async_trait;
use secrecy::SecretString;
use url::Url;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_integrations::{Integrations, IntegrationsConfig};
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::ads::{AdConnectorHandle, AdImportHandle};
use wrapt_integrations_api::domain::{GranolaNotes, StripeApi, ZoomRecordings};
use wrapt_integrations_api::granola::GranolaNoteRead;
use wrapt_integrations_api::meet::ByteStream;
use wrapt_integrations_api::sdk::Connector;
use wrapt_integrations_api::zoom::ZoomRecordingRead;
use wrapt_integrations_google_ads::{GoogleAdsConnector, GoogleAdsSettings};
use wrapt_integrations_granola::GranolaConnector;
use wrapt_integrations_linkedin_ads::{LinkedinAdsConnector, LinkedinSettings};
use wrapt_integrations_meta_ads::MetaAdsConnector;
use wrapt_integrations_stripe::{LateStripeEvents, StripeConnector, StripeSettings};
use wrapt_integrations_zoom::{ZoomConnector, ZoomSettings};

use crate::Platform;

/// Granola's public API, the base URL when `[integrations.granola]` is absent.
const DEFAULT_GRANOLA_API: &str = "https://public-api.granola.ai";

/// The module namespace of the `meta-ads-connector` plugin (`native.legacy_module`).
const META_ADS_MODULE: &str = "meta_ads";
/// The module namespace of the `google-ads-connector` plugin (`native.legacy_module`).
const GOOGLE_ADS_MODULE: &str = "google_ads";

/// The module namespace of the `linkedin-ads-connector` plugin (`native.legacy_module`).
const LINKEDIN_ADS_MODULE: &str = "linkedin_ads";

/// The connectors and the handles the plugins' adapters read.
#[derive(Clone)]
pub(crate) struct PluginProviders {
    /// The Granola connector, for [`granola_notes`](Platform::granola_notes).
    granola: Option<Arc<GranolaConnector>>,
    /// The Zoom connector, for [`zoom_recordings`](Platform::zoom_recordings).
    zoom: Option<Arc<ZoomConnector>>,
    /// The Stripe connector, for [`stripe_api`](Platform::stripe_api) (always present: keys
    /// arrive through Connect).
    stripe: Arc<StripeConnector>,
    /// Where the Revenue adapter binds its `StripeEvents` (the connector forwards to it).
    pub(crate) stripe_events: Arc<LateStripeEvents>,
    /// Where Campaigns binds its `AdImportDirectory` for the ad connectors (CM6a).
    pub(crate) ad_import: AdImportHandle,
    /// The ad connectors of the integrations service, read by Campaigns (CM6d).
    pub(crate) ad_connectors: AdConnectorHandle,
    /// The ad networks' connectors that could be built.
    ads: Vec<Arc<dyn Connector>>,
}

impl PluginProviders {
    /// Builds the connectors. The section of one that cannot be built is cleared, so the catalog
    /// does not report it as configured.
    pub(crate) fn build(config: &mut IntegrationsConfig, clock: &Arc<dyn Clock>) -> Self {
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
        let linkedin_ads = linkedin_settings(config.linkedin_ads.as_ref()).and_then(|settings| {
            LinkedinAdsConnector::new(settings, ad_import.clone(), clock.clone())
        });
        if linkedin_ads.is_none() {
            config.linkedin_ads = None;
        }

        let ads = [
            meta_ads.as_ref().map(MetaAdsConnector::connector),
            google_ads.as_ref().map(GoogleAdsConnector::connector),
            linkedin_ads.as_ref().map(LinkedinAdsConnector::connector),
        ]
        .into_iter()
        .flatten()
        .collect();
        Self {
            granola,
            zoom,
            stripe,
            stripe_events,
            ad_import,
            ad_connectors: AdConnectorHandle::new(),
            ads,
        }
    }

    /// The connectors for the integrations service, in catalog order.
    pub(crate) fn connectors(&self) -> Vec<Arc<dyn Connector>> {
        let mut out: Vec<Arc<dyn Connector>> = Vec::new();
        out.extend(self.granola.as_ref().map(GranolaConnector::connector));
        out.extend(self.ads.iter().cloned());
        out.push(
            self.zoom
                .as_ref()
                .map_or_else(wrapt_integrations_zoom::unconfigured, |z| z.connector()),
        );
        out.push(self.stripe.connector());
        out
    }

    /// Binds the connectors to the service, and the plugins' states to what the service offers.
    pub(crate) fn bind(
        &self,
        integrations: &Integrations,
        plugin_gate: &crate::plugin_gate::PluginGate,
    ) {
        if let Some(granola) = &self.granola {
            granola.bind_host(integrations.host());
        }
        if let Some(zoom) = &self.zoom {
            zoom.bind_host(integrations.host());
        }
        self.stripe.bind_host(integrations.host());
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
        let _ = self.ad_connectors.set(Arc::new(integrations.clone()));
    }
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
    /// Zoom cloud recordings for the Meetings module (CC1b D7): the Zoom connector's recording
    /// read, streamed download and account check, or `NotConfigured` / `ProviderUnavailable` when
    /// this server has no Zoom app configured. System callers only.
    #[must_use]
    pub fn zoom_recordings(&self) -> Arc<dyn ZoomRecordings> {
        self.providers.zoom.as_ref().map_or_else(
            || Arc::new(NoZoom) as Arc<dyn ZoomRecordings>,
            |z| z.recordings(),
        )
    }

    /// Reads of Stripe for the Revenue module (DT7c D4): the Stripe connector's retrieve and list
    /// calls through a connection's key and its limiter. System callers only.
    #[must_use]
    pub fn stripe_api(&self) -> Arc<dyn StripeApi> {
        self.providers.stripe.api()
    }

    /// Full Granola notes for the Meetings module (ADR-0047): the Granola connector's read, or
    /// `NotConfigured` when this server could not start the connector (an unusable base URL).
    /// The same answer comes while no Granola connection is active. System callers only.
    #[must_use]
    pub fn granola_notes(&self) -> Arc<dyn GranolaNotes> {
        self.providers.granola.as_ref().map_or_else(
            || Arc::new(NoGranola) as Arc<dyn GranolaNotes>,
            |g| g.notes(),
        )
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
