//! Ad-platform reports and the request port between Campaigns and the ad connectors (CM6a, ADR-0108).
//!
//! Two item payloads travel on the sync framework: [`AdReportDayV1`] (one object, one day) and
//! [`AdReportRunV1`] (the completion or discovery item of one run). Both hold company data only,
//! never a token. Web Analytics may read the same items (WEB-FR-52).
//!
//! [`AdImportDirectory`] is the domain trait Campaigns implements and an ad connector calls: the
//! connector asks what to read ([`plan`](AdImportDirectory::plan)) and reports failures that
//! produce no completion item ([`report_failure`](AdImportDirectory::report_failure)). The
//! connector never reads Campaigns tables. The app binds the implementation into an
//! [`AdImportHandle`] after both sides exist (the late-handle pattern); until then the handle
//! answers "nothing to do".

use std::fmt;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::{Date, Timestamp};

use crate::dto::ConnectionId;
use crate::error::IntegrationsError;

/// The kind of an object an ad report row is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AdObjectKind {
    /// A campaign of the ad platform.
    Campaign,
    /// An ad set (ad group) of a campaign.
    Adset,
}

/// One day of one ad object: spend, impressions and clicks (`integrations.ad_report_day.synced`,
/// version 1). A daily item alone never zeroes anything; see [`AdReportRunV1`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AdReportDayV1 {
    /// The platform (`meta`).
    pub platform: String,
    /// The platform's ad account id.
    pub ad_account_id: String,
    /// Campaign or ad set.
    pub object_kind: AdObjectKind,
    /// The platform's object id.
    pub object_id: String,
    /// The object's name at read time.
    pub object_name: String,
    /// The parent object id (an ad set's campaign), when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_object_id: Option<String>,
    /// The day, in the ad account's timezone.
    #[schemars(with = "String")]
    pub date: Date,
    /// Spend in minor units of `currency`.
    pub amount_minor: i64,
    /// ISO 4217 currency of the amount (the account's).
    pub currency: String,
    /// Impressions of the day.
    pub impressions: i64,
    /// Clicks of the day.
    pub clicks: i64,
    /// The `utm_campaign` values found in the object's ads (tracking templates, URL tags).
    #[serde(default)]
    pub utm_values: Vec<String>,
    /// The run this row belongs to (the Campaigns `import_run` id).
    #[schemars(with = "String")]
    pub run_id: Uuid,
}

/// Whether an [`AdReportRunV1`] is an account discovery or the completion of a report read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AdRunKind {
    /// Account facts of a connection; no days.
    Discovery,
    /// The completion of a report read for one account and window.
    Report,
}

/// How a run ended, for the account it read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AdRunOutcome {
    /// Read to the end.
    Ok,
    /// The platform says the account is not reachable (removed, no access).
    AccountUnavailable,
    /// The app or account needs setup at the platform (for example development mode).
    NeedsSetup,
    /// Some pages were read, not all; never authoritative.
    Partial,
}

/// Facts about one ad account, carried by a discovery item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AdAccountFactV1 {
    /// The platform's ad account id.
    pub platform_account_id: String,
    /// The account's name.
    pub name: String,
    /// ISO 4217 currency of the account.
    pub currency: String,
    /// IANA timezone of the account.
    pub timezone: String,
    /// The platform's status, normalised: `active`, `disabled` or `unknown`.
    pub status: String,
}

/// Reach of one object over a window. Reach is not additive; it is stored per window, never summed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AdReachWindowV1 {
    /// The platform's object id.
    pub object_id: String,
    /// First day of the window.
    #[schemars(with = "String")]
    pub from: Date,
    /// Last day of the window.
    #[schemars(with = "String")]
    pub to: Date,
    /// Unique people reached.
    pub reach: i64,
    /// Whether the platform marks the figure as approximate.
    pub approximate: bool,
}

/// The completion (or discovery) item of one run (`integrations.ad_report_run.completed`,
/// version 1). Reconciliation of days missing from a read runs only on an item with
/// `complete && access_confirmed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AdReportRunV1 {
    /// The run (the Campaigns `import_run` id; for a discovery, a fresh id).
    #[schemars(with = "String")]
    pub run_id: Uuid,
    /// Discovery or report.
    pub kind: AdRunKind,
    /// The platform (`meta`).
    pub platform: String,
    /// The connection the run read through.
    #[schemars(with = "String")]
    pub connection_id: Uuid,
    /// The ad account a report run read; `None` for a discovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ad_account_id: Option<String>,
    /// First day of the window read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub window_from: Option<Date>,
    /// Last day of the window read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub window_to: Option<Date>,
    /// How the run ended.
    pub outcome: AdRunOutcome,
    /// Every page was read.
    pub complete: bool,
    /// The platform confirmed access to the account during the run.
    pub access_confirmed: bool,
    /// The object ids the run covered.
    #[serde(default)]
    pub object_ids: Vec<String>,
    /// The object levels the read covered. Days missing from an authoritative read are
    /// restated to zero only for objects of these levels. Empty means "not stated" (items
    /// written before the field existed): both levels.
    #[serde(default)]
    pub levels: Vec<AdObjectKind>,
    /// The account's currency, when read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    /// The account's timezone, when read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Reach windows read separately from the daily rows.
    #[serde(default)]
    pub reach: Vec<AdReachWindowV1>,
    /// Discovery only: the accounts the connection can see.
    #[serde(default)]
    pub accounts: Vec<AdAccountFactV1>,
    /// Discovery only: when the access token expires, when the platform says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub token_expires_at: Option<Timestamp>,
}

/// The kind of a requested run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdRequestKind {
    /// The daily read of the last days.
    Daily,
    /// A step of the history backfill.
    Backfill,
    /// An admin-requested re-read.
    Resync,
    /// A re-read after a mapping change.
    Remap,
}

/// Reach wanted for one object over a window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdReachRequest {
    /// The platform's object id.
    pub object_id: String,
    /// First day.
    pub from: Date,
    /// Last day.
    pub to: Date,
}

/// One run Campaigns wants now, for an `active` account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdRunRequest {
    /// The run identity (the Campaigns `import_run` id).
    pub run_id: Uuid,
    /// The platform's ad account id.
    pub platform_account_id: String,
    /// What kind of run.
    pub kind: AdRequestKind,
    /// First day to read.
    pub window_from: Date,
    /// Last day to read.
    pub window_to: Date,
    /// Reach to read separately.
    pub want_reach: Vec<AdReachRequest>,
    /// The project the account belongs to, when it has one.
    pub project: Option<Uuid>,
}

/// A failure an ad connector reports when it produced no completion item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// The platform refused the token (expired or revoked).
    TokenInvalid,
    /// The platform throttled the app; the run stays requested.
    Throttled,
    /// The response did not have the expected shape.
    SchemaError,
}

/// Implemented by Campaigns, called by ad connectors. System callers only.
#[wrapt_core::contract]
#[async_trait]
pub trait AdImportDirectory: Send + Sync {
    /// The runs wanted now for `connection_id` of `provider`. Only `active` accounts appear;
    /// an unfinished run is returned again until it completes or fails.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`] for non-system callers,
    /// [`Internal`](IntegrationsError::Internal).
    async fn plan(
        &self,
        cx: &Ctx,
        provider: &str,
        connection_id: ConnectionId,
    ) -> Result<Vec<AdRunRequest>, IntegrationsError>;

    /// Reports that run `run_id` failed without a completion item. `detail` carries no token and
    /// no response body.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`] for non-system callers,
    /// [`Internal`](IntegrationsError::Internal).
    async fn report_failure(
        &self,
        cx: &Ctx,
        run_id: Uuid,
        kind: FailureKind,
        detail: &str,
    ) -> Result<(), IntegrationsError>;
}

/// The null directory: nothing is wanted and failures are dropped. Used until Campaigns binds
/// the real one, and when Campaigns is not installed.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoAdImport;

#[async_trait]
impl AdImportDirectory for NoAdImport {
    async fn plan(
        &self,
        _cx: &Ctx,
        _provider: &str,
        _connection_id: ConnectionId,
    ) -> Result<Vec<AdRunRequest>, IntegrationsError> {
        Ok(Vec::new())
    }

    async fn report_failure(
        &self,
        _cx: &Ctx,
        _run_id: Uuid,
        _kind: FailureKind,
        _detail: &str,
    ) -> Result<(), IntegrationsError> {
        Ok(())
    }
}

/// A late handle to the [`AdImportDirectory`]: cloned into the ad connectors at composition,
/// filled once Campaigns exists (a later task binds it). Reads before then see [`NoAdImport`].
#[derive(Clone, Default)]
pub struct AdImportHandle(Arc<OnceLock<Arc<dyn AdImportDirectory>>>);

impl AdImportHandle {
    /// An unfilled handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs the directory once; true when this value was installed.
    pub fn set(&self, directory: Arc<dyn AdImportDirectory>) -> bool {
        self.0.set(directory).is_ok()
    }

    /// The directory, or the null directory while unbound.
    #[must_use]
    pub fn get(&self) -> Arc<dyn AdImportDirectory> {
        self.0
            .get()
            .cloned()
            .unwrap_or_else(|| Arc::new(NoAdImport))
    }

    /// Whether a directory is bound.
    #[must_use]
    pub fn is_bound(&self) -> bool {
        self.0.get().is_some()
    }
}

impl fmt::Debug for AdImportHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdImportHandle")
            .field("bound", &self.is_bound())
            .finish()
    }
}

/// The suffix of the sync stream an ad connector declares: `<platform>_ad_report_day`
/// (`meta_ad_report_day`). A provider is an ad connector when its descriptor lists such a stream.
pub const AD_REPORT_DAY_STREAM_SUFFIX: &str = "_ad_report_day";

/// The platform an ad-report stream belongs to: `meta` for `meta_ad_report_day`; `None` for any
/// other stream name (including the bare suffix).
#[must_use]
pub fn ad_stream_platform(stream: &str) -> Option<&str> {
    stream
        .strip_suffix(AD_REPORT_DAY_STREAM_SUFFIX)
        .filter(|platform| !platform.is_empty())
}

/// One ad connector of the integrations catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdConnector {
    /// The provider id (`meta_ads`).
    pub provider: String,
    /// The display name.
    pub name: String,
    /// The platform of its accounts (`meta`).
    pub platform: String,
    /// Whether the provider is usable now: false unless its plugin is active.
    pub installed: bool,
    /// Whether an organization connection exists for the provider.
    pub connected: bool,
}

/// Implemented by the integrations service, read by Campaigns: which ad connectors exist, are
/// installed and are connected. Campaigns never reads integrations tables.
#[wrapt_core::contract]
#[async_trait]
pub trait AdConnectorCatalog: Send + Sync {
    /// The ad connectors, in catalog order.
    ///
    /// # Errors
    /// [`IntegrationsError::Internal`].
    async fn ad_connectors(&self, cx: &Ctx) -> Result<Vec<AdConnector>, IntegrationsError>;
}

/// The null catalog: no ad connector. Used until the integrations service binds the real one.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoAdConnectors;

#[async_trait]
impl AdConnectorCatalog for NoAdConnectors {
    async fn ad_connectors(&self, _cx: &Ctx) -> Result<Vec<AdConnector>, IntegrationsError> {
        Ok(Vec::new())
    }
}

/// A late handle to the [`AdConnectorCatalog`], cloned into Campaigns at composition and filled
/// once the integrations service exists. Reads before then see [`NoAdConnectors`].
#[derive(Clone, Default)]
pub struct AdConnectorHandle(Arc<OnceLock<Arc<dyn AdConnectorCatalog>>>);

impl AdConnectorHandle {
    /// An unfilled handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs the catalog once; true when this value was installed.
    pub fn set(&self, catalog: Arc<dyn AdConnectorCatalog>) -> bool {
        self.0.set(catalog).is_ok()
    }

    /// The catalog, or the null catalog while unbound.
    #[must_use]
    pub fn get(&self) -> Arc<dyn AdConnectorCatalog> {
        self.0
            .get()
            .cloned()
            .unwrap_or_else(|| Arc::new(NoAdConnectors))
    }

    /// Whether a catalog is bound.
    #[must_use]
    pub fn is_bound(&self) -> bool {
        self.0.get().is_some()
    }
}

impl fmt::Debug for AdConnectorHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdConnectorHandle")
            .field("bound", &self.is_bound())
            .finish()
    }
}
