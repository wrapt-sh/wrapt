//! The classification registry (ADR-0019 §1, §2; plan D4, D5): which data each module holds, why,
//! on what legal basis, for how long, and who enforces the retention.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use jiff::{Span, tz::TimeZone};
use serde::{Deserialize, Serialize};
use wrapt_core::Ctx;
use wrapt_core::principal::DataClass;
use wrapt_core::time::Timestamp;

use crate::handler::PrivacyHandler;

/// Which fan-out phase a module's handler runs in (plan D7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Source stores.
    Source,
    /// Derived stores (events, graph, search, jobs, api): they see already-redacted sources.
    Derived,
}

impl Phase {
    /// The stored number (`privacy.request_task.phase`).
    #[must_use]
    pub const fn number(self) -> i32 {
        match self {
            Self::Source => 1,
            Self::Derived => 2,
        }
    }
}

/// The twelve data categories of ADR-0019 §1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub enum Category {
    /// Accounts, activity, audit actor ids.
    #[serde(rename = "staff")]
    Staff,
    /// Tasks, notes, comments, inbox items, proposals.
    #[serde(rename = "work")]
    Work,
    /// Video, audio, per-participant tracks.
    #[serde(rename = "meeting.media")]
    MeetingMedia,
    /// Transcripts, summaries, decisions.
    #[serde(rename = "meeting.text")]
    MeetingText,
    /// External persons.
    #[serde(rename = "contact")]
    Contact,
    /// MRR, invoices, Stripe raw.
    #[serde(rename = "revenue")]
    Revenue,
    /// Visitor and session ids, events, cookieless hashes.
    #[serde(rename = "analytics.pseudonymous")]
    AnalyticsPseudonymous,
    /// User and person joins.
    #[serde(rename = "analytics.identified")]
    AnalyticsIdentified,
    /// Thread and loop messages, tool I/O.
    #[serde(rename = "agent.transcripts")]
    AgentTranscripts,
    /// Prompt and response bodies.
    #[serde(rename = "llm.logs")]
    LlmLogs,
    /// Credentials.
    #[serde(rename = "secrets")]
    Secrets,
    /// Logs, traces, metrics, errors.
    #[serde(rename = "ops.telemetry")]
    OpsTelemetry,
}

impl Category {
    /// Every category.
    pub const ALL: [Self; 12] = [
        Self::Staff,
        Self::Work,
        Self::MeetingMedia,
        Self::MeetingText,
        Self::Contact,
        Self::Revenue,
        Self::AnalyticsPseudonymous,
        Self::AnalyticsIdentified,
        Self::AgentTranscripts,
        Self::LlmLogs,
        Self::Secrets,
        Self::OpsTelemetry,
    ];

    /// The ADR-0019 name, for example `meeting.media`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Staff => "staff",
            Self::Work => "work",
            Self::MeetingMedia => "meeting.media",
            Self::MeetingText => "meeting.text",
            Self::Contact => "contact",
            Self::Revenue => "revenue",
            Self::AnalyticsPseudonymous => "analytics.pseudonymous",
            Self::AnalyticsIdentified => "analytics.identified",
            Self::AgentTranscripts => "agent.transcripts",
            Self::LlmLogs => "llm.logs",
            Self::Secrets => "secrets",
            Self::OpsTelemetry => "ops.telemetry",
        }
    }

    /// The grant class that gates the category (ADR-0019 §1 table). For `meeting.*` the class
    /// applies to private meetings (`recordings.private`, "if private"); `agent.transcripts` and
    /// `llm.logs` inherit from what the run could read, so they carry none.
    #[must_use]
    pub const fn grant_class(self) -> Option<DataClass> {
        match self {
            Self::MeetingMedia | Self::MeetingText => Some(DataClass::RecordingsPrivate),
            Self::Contact => Some(DataClass::CrmPii),
            Self::Revenue => Some(DataClass::Revenue),
            Self::AnalyticsIdentified => Some(DataClass::AnalyticsPii),
            Self::Secrets => Some(DataClass::Secrets),
            Self::Staff
            | Self::Work
            | Self::AnalyticsPseudonymous
            | Self::AgentTranscripts
            | Self::LlmLogs
            | Self::OpsTelemetry => None,
        }
    }
}

impl fmt::Display for Category {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The GDPR Art. 6 basis of a processing purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LegalBasis {
    /// Art. 6(1)(b).
    Contract,
    /// Art. 6(1)(f).
    LegitimateInterest,
    /// Art. 6(1)(c).
    LegalObligation,
    /// Art. 6(1)(a).
    Consent,
}

impl LegalBasis {
    /// The snake_case name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Contract => "contract",
            Self::LegitimateInterest => "legitimate_interest",
            Self::LegalObligation => "legal_obligation",
            Self::Consent => "consent",
        }
    }
}

/// One category of data a module holds, with its purpose and the stores it lives in.
#[derive(Debug, Clone)]
pub struct CategoryUse {
    /// The category.
    pub category: Category,
    /// Why the module processes it.
    pub purpose: &'static str,
    /// On what legal basis.
    pub legal_basis: LegalBasis,
    /// The stores, `<schema>.<table>` or an object-store prefix.
    pub stores: Vec<&'static str>,
}

impl CategoryUse {
    /// A category use.
    #[must_use]
    pub fn new(
        category: Category,
        purpose: &'static str,
        legal_basis: LegalBasis,
        stores: &[&'static str],
    ) -> Self {
        Self {
            category,
            purpose,
            legal_basis,
            stores: stores.to_vec(),
        }
    }
}

/// How long data is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Retention {
    /// Hours.
    Hours(u32),
    /// Days.
    Days(u32),
    /// Calendar months.
    Months(u32),
    /// Calendar years.
    Years(u32),
    /// Kept until deleted by a person or process.
    Indefinite,
    /// Described in words (for example "life of the processing + 3 years").
    Described(&'static str),
}

impl Retention {
    /// A horizon given in days by a setting where 0 means "keep" (`wrapt_config::RetentionConfig`):
    /// 0 is [`Indefinite`](Self::Indefinite), anything else is [`Days`](Self::Days). `Days(0)`
    /// would cut at `now` and delete everything, so a setting never goes through it.
    #[must_use]
    pub const fn days_or_keep(days: u32) -> Self {
        if days == 0 {
            Self::Indefinite
        } else {
            Self::Days(days)
        }
    }

    /// The instant before which data has expired, `now` minus the retention. Months and years are
    /// calendar arithmetic in UTC (a day past the end of a shorter month is clamped: 31 March
    /// minus one month is 28 or 29 February). `None` for [`Indefinite`](Self::Indefinite) and
    /// [`Described`](Self::Described), which have no computable cutoff.
    #[must_use]
    pub fn cutoff_from(self, now: Timestamp) -> Option<Timestamp> {
        let span = match self {
            Self::Hours(n) => Span::new().hours(i64::from(n)),
            Self::Days(n) => Span::new().days(i64::from(n)),
            Self::Months(n) => Span::new().months(i64::from(n)),
            Self::Years(n) => Span::new().years(i64::from(n)),
            Self::Indefinite | Self::Described(_) => return None,
        };
        let zoned = now.as_jiff().to_zoned(TimeZone::UTC);
        let before = zoned.checked_sub(span).ok()?;
        Some(Timestamp::from_jiff(before.timestamp()))
    }
}

impl fmt::Display for Retention {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (n, unit) = match *self {
            Self::Hours(n) => (n, "hour"),
            Self::Days(n) => (n, "day"),
            Self::Months(n) => (n, "month"),
            Self::Years(n) => (n, "year"),
            Self::Indefinite => return f.write_str("indefinite"),
            Self::Described(text) => return f.write_str(text),
        };
        write!(f, "{n} {unit}{}", if n == 1 { "" } else { "s" })
    }
}

/// Who enforces a retention rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Enforcement {
    /// The platform sweeper calls the module's `expire` with the rule's cutoff; overridable.
    Sweeper,
    /// A module job of this kind.
    ModuleJob(&'static str),
    /// A storage lifecycle rule (described).
    StorageLifecycle(&'static str),
    /// A vendor setting (described).
    Vendor(&'static str),
    /// Not built yet (described).
    Pending(&'static str),
}

impl Enforcement {
    /// Only sweeper rules take an audited retention override.
    #[must_use]
    pub const fn overridable(self) -> bool {
        matches!(self, Self::Sweeper)
    }

    /// A short label for the RoPA: `sweeper`, `job: <kind>`, `storage: …`, `vendor: …`,
    /// `pending: …`.
    #[must_use]
    pub fn label(self) -> String {
        match self {
            Self::Sweeper => "sweeper".to_owned(),
            Self::ModuleJob(kind) => format!("job: {kind}"),
            Self::StorageLifecycle(text) => format!("storage: {text}"),
            Self::Vendor(text) => format!("vendor: {text}"),
            Self::Pending(text) => format!("pending: {text}"),
        }
    }
}

/// One retention rule.
#[derive(Debug, Clone)]
pub struct RetentionRule {
    /// The key, `<module>.<name>`.
    pub key: &'static str,
    /// The category the data belongs to.
    pub category: Category,
    /// What data it covers.
    pub data: &'static str,
    /// The default retention (owner and legal confirm).
    pub default: Retention,
    /// Who enforces it.
    pub enforcement: Enforcement,
    /// Why legal holds do not apply to this rule, when it deletes without checking them.
    pub hold_exempt_reason: Option<&'static str>,
}

impl RetentionRule {
    /// A rule with no hold exemption.
    #[must_use]
    pub fn new(
        key: &'static str,
        category: Category,
        data: &'static str,
        default: Retention,
        enforcement: Enforcement,
    ) -> Self {
        Self {
            key,
            category,
            data,
            default,
            enforcement,
            hold_exempt_reason: None,
        }
    }

    /// Records why legal holds do not apply to the rule.
    #[must_use]
    pub fn hold_exempt(mut self, reason: &'static str) -> Self {
        self.hold_exempt_reason = Some(reason);
        self
    }
}

/// What one module or service tells the registry.
#[derive(Clone)]
pub struct PrivacyEntry {
    /// The module name.
    pub module: &'static str,
    /// The fan-out phase of its handler.
    pub phase: Phase,
    /// The data categories it holds.
    pub categories: Vec<CategoryUse>,
    /// Tables that hold no personal data (ledgers of ids, caches, fixtures).
    pub not_personal: Vec<&'static str>,
    /// Its retention rules.
    pub retention: Vec<RetentionRule>,
    /// Job kinds that finish privacy work (an erasure's external deletions, cleanup the
    /// retention rules do not name). They keep running while the module's plugin is disabled or
    /// in maintenance, so an erasure request never stalls on a switched-off plugin (ADR-0115).
    pub maintenance_jobs: Vec<&'static str>,
    /// Its C15 handler, when it has one.
    pub handler: Option<Arc<dyn PrivacyHandler>>,
    /// Why it has none.
    pub no_handler_reason: Option<&'static str>,
}

impl fmt::Debug for PrivacyEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrivacyEntry")
            .field("module", &self.module)
            .field("phase", &self.phase)
            .field("categories", &self.categories)
            .field("not_personal", &self.not_personal)
            .field("retention", &self.retention)
            .field("maintenance_jobs", &self.maintenance_jobs)
            .field("handler", &self.handler.is_some())
            .field("no_handler_reason", &self.no_handler_reason)
            .finish()
    }
}

impl PrivacyEntry {
    /// An empty entry in the source phase.
    #[must_use]
    pub fn new(module: &'static str) -> Self {
        Self {
            module,
            phase: Phase::Source,
            categories: Vec::new(),
            not_personal: Vec::new(),
            retention: Vec::new(),
            maintenance_jobs: Vec::new(),
            handler: None,
            no_handler_reason: None,
        }
    }

    /// Sets the phase.
    #[must_use]
    pub fn phase(mut self, phase: Phase) -> Self {
        self.phase = phase;
        self
    }

    /// Adds a category use.
    #[must_use]
    pub fn category(mut self, c: CategoryUse) -> Self {
        self.categories.push(c);
        self
    }

    /// Lists tables with no personal data.
    #[must_use]
    pub fn not_personal(mut self, stores: &[&'static str]) -> Self {
        self.not_personal.extend_from_slice(stores);
        self
    }

    /// Adds a retention rule.
    #[must_use]
    pub fn rule(mut self, r: RetentionRule) -> Self {
        self.retention.push(r);
        self
    }

    /// Declares job kinds that finish privacy work and so keep running while the module's plugin
    /// is not enabled.
    #[must_use]
    pub fn maintenance_jobs(mut self, kinds: &[&'static str]) -> Self {
        self.maintenance_jobs.extend_from_slice(kinds);
        self
    }

    /// Sets the handler.
    #[must_use]
    pub fn handler(mut self, h: Arc<dyn PrivacyHandler>) -> Self {
        self.handler = Some(h);
        self
    }

    /// Records why the entry has no handler.
    #[must_use]
    pub fn no_handler(mut self, reason: &'static str) -> Self {
        self.no_handler_reason = Some(reason);
        self
    }
}

/// Collects entries and validates them.
#[derive(Default)]
pub struct PrivacyRegistryBuilder {
    entries: Vec<PrivacyEntry>,
}

impl PrivacyRegistryBuilder {
    /// Adds an entry.
    #[must_use]
    pub fn entry(mut self, e: PrivacyEntry) -> Self {
        self.entries.push(e);
        self
    }

    /// Validates the entries and builds the registry.
    ///
    /// # Errors
    /// Every problem found: a duplicate module, a handler whose `module()` differs from its
    /// entry, a `Sweeper` rule in an entry without a handler, an entry with neither a handler nor
    /// a reason, a rule key not prefixed by `<module>.`, a rule key used twice.
    pub fn build(self) -> Result<PrivacyRegistry, Vec<String>> {
        let mut problems = Vec::new();
        let mut modules = BTreeSet::new();
        let mut keys = BTreeSet::new();
        for e in &self.entries {
            if !modules.insert(e.module) {
                problems.push(format!("module `{}` is registered twice", e.module));
            }
            if let Some(h) = &e.handler
                && h.module() != e.module
            {
                problems.push(format!(
                    "the handler of entry `{}` reports module `{}`",
                    e.module,
                    h.module()
                ));
            }
            if e.handler.is_none() && e.no_handler_reason.is_none_or(|r| r.trim().is_empty()) {
                problems.push(format!(
                    "entry `{}` has neither a handler nor a reason for having none",
                    e.module
                ));
            }
            for r in &e.retention {
                if !r.key.starts_with(&format!("{}.", e.module)) {
                    problems.push(format!(
                        "retention rule `{}` is not prefixed by its module `{}.`",
                        r.key, e.module
                    ));
                }
                if !keys.insert(r.key) {
                    problems.push(format!("retention rule `{}` is defined twice", r.key));
                }
                if r.enforcement == Enforcement::Sweeper && e.handler.is_none() {
                    problems.push(format!(
                        "sweeper rule `{}` needs a handler in entry `{}`",
                        r.key, e.module
                    ));
                }
            }
        }
        if !problems.is_empty() {
            return Err(problems);
        }
        let mut entries = self.entries;
        entries.sort_by_key(|e| e.module);
        Ok(PrivacyRegistry { entries })
    }
}

/// All entries of one build of the application, validated and ordered by module.
#[derive(Debug)]
pub struct PrivacyRegistry {
    entries: Vec<PrivacyEntry>,
}

impl PrivacyRegistry {
    /// Starts a registry.
    #[must_use]
    pub fn builder() -> PrivacyRegistryBuilder {
        PrivacyRegistryBuilder::default()
    }

    /// The entries, ordered by module.
    #[must_use]
    pub fn entries(&self) -> &[PrivacyEntry] {
        &self.entries
    }

    /// The handler of `module`.
    #[must_use]
    pub fn handler(&self, module: &str) -> Option<Arc<dyn PrivacyHandler>> {
        self.entries
            .iter()
            .find(|e| e.module == module)
            .and_then(|e| e.handler.clone())
    }

    /// The handlers that run in `phase`, ordered by module.
    #[must_use]
    pub fn handlers_in(&self, phase: Phase) -> Vec<Arc<dyn PrivacyHandler>> {
        self.entries
            .iter()
            .filter(|e| e.phase == phase)
            .filter_map(|e| e.handler.clone())
            .collect()
    }

    /// The retention rule with this key.
    #[must_use]
    pub fn rule(&self, key: &str) -> Option<&RetentionRule> {
        self.rules().find(|r| r.key == key)
    }

    /// Every retention rule, ordered by module and declaration.
    pub fn rules(&self) -> impl Iterator<Item = &RetentionRule> {
        self.entries.iter().flat_map(|e| e.retention.iter())
    }

    /// Every store named by a category use or `not_personal`, with the modules that list it (the
    /// coverage test asserts exactly one).
    #[must_use]
    pub fn stores(&self) -> BTreeMap<&'static str, Vec<&'static str>> {
        let mut map: BTreeMap<&'static str, Vec<&'static str>> = BTreeMap::new();
        for e in &self.entries {
            let listed = e
                .categories
                .iter()
                .flat_map(|c| c.stores.iter())
                .chain(e.not_personal.iter());
            for store in listed {
                map.entry(store).or_default().push(e.module);
            }
        }
        map
    }

    /// The Record of Processing Activities (ADR-0019 §1), with the activities that run only while
    /// an administrator has them on.
    #[must_use]
    pub fn ropa(&self, activities: Vec<RopaActivity>) -> Ropa {
        Ropa {
            activities,
            modules: self
                .entries
                .iter()
                .map(|e| RopaModule {
                    module: e.module.to_owned(),
                    phase: e.phase,
                    has_handler: e.handler.is_some(),
                    no_handler_reason: e.no_handler_reason.map(str::to_owned),
                    categories: e
                        .categories
                        .iter()
                        .map(|c| RopaCategory {
                            category: c.category.as_str().to_owned(),
                            purpose: c.purpose.to_owned(),
                            legal_basis: c.legal_basis.as_str().to_owned(),
                            grant_class: c.category.grant_class().map(|d| d.as_str().to_owned()),
                            stores: c.stores.iter().map(|s| (*s).to_owned()).collect(),
                        })
                        .collect(),
                    not_personal: e.not_personal.iter().map(|s| (*s).to_owned()).collect(),
                    retention: e
                        .retention
                        .iter()
                        .map(|r| RopaRetention {
                            rule: r.key.to_owned(),
                            category: r.category.as_str().to_owned(),
                            data: r.data.to_owned(),
                            default: r.default.to_string(),
                            enforcement: r.enforcement.label(),
                            overridable: r.enforcement.overridable(),
                            hold_exempt_reason: r.hold_exempt_reason.map(str::to_owned),
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}

/// The Record of Processing Activities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct Ropa {
    /// One block per registered module, ordered by name.
    pub modules: Vec<RopaModule>,
    /// The activities an administrator switches on and off, whether they run now or not.
    pub activities: Vec<RopaActivity>,
}

/// An activity that starts to keep personal data only once an administrator switched it on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema, Deserialize)]
pub struct RopaActivity {
    /// The id of its switch.
    pub id: String,
    /// The module it belongs to.
    pub module: String,
    /// Its name.
    pub label: String,
    /// The purpose.
    pub purpose: String,
    /// The legal basis.
    pub legal_basis: String,
    /// The data it starts to keep.
    pub data: Vec<String>,
    /// The grant class that gates it.
    pub grant_class: Option<String>,
    /// Whether it runs now.
    pub state: RopaActivityState,
    /// When its switch was moved last; null for one nobody touched.
    pub since: Option<Timestamp>,
}

/// Whether an activity runs now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RopaActivityState {
    /// Switched off.
    Off,
    /// Switched on.
    On,
    /// Switched on for an earlier statement: it runs again once an administrator confirms the
    /// new one.
    NeedsConfirmation,
    /// Its plugin is not enabled.
    Unavailable,
}

/// Who knows the activities an administrator switches on and off.
#[wrapt_core::contract]
#[async_trait::async_trait]
pub trait ActivitySource: Send + Sync {
    /// Every one, in the order to list them.
    ///
    /// # Errors
    /// A message for the log when they could not be read. The record is then not answered: one
    /// without them would be wrong.
    async fn activities(&self, cx: &Ctx) -> Result<Vec<RopaActivity>, String>;
}

/// A module in the RoPA.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct RopaModule {
    /// The module.
    pub module: String,
    /// `source` or `derived`.
    #[schema(value_type = String)]
    pub phase: Phase,
    /// True when it has a C15 handler.
    pub has_handler: bool,
    /// Why it has none.
    pub no_handler_reason: Option<String>,
    /// Categories, purposes, legal bases, grant classes and stores.
    pub categories: Vec<RopaCategory>,
    /// Tables with no personal data.
    pub not_personal: Vec<String>,
    /// Retention with defaults and enforcement.
    pub retention: Vec<RopaRetention>,
}

/// A category in the RoPA.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct RopaCategory {
    /// The ADR-0019 category name.
    pub category: String,
    /// The purpose.
    pub purpose: String,
    /// The legal basis.
    pub legal_basis: String,
    /// The grant class that gates it, when there is one.
    pub grant_class: Option<String>,
    /// The stores.
    pub stores: Vec<String>,
}

/// A retention rule in the RoPA.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct RopaRetention {
    /// The rule key.
    pub rule: String,
    /// The category.
    pub category: String,
    /// What data it covers.
    pub data: String,
    /// The default retention, as text (for example `30 days`).
    pub default: String,
    /// Who enforces it, as text.
    pub enforcement: String,
    /// True when an admin can override the retention.
    pub overridable: bool,
    /// Why legal holds do not apply.
    pub hold_exempt_reason: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::Retention;

    #[test]
    fn days_or_keep_maps_zero_to_indefinite() {
        assert_eq!(Retention::days_or_keep(0), Retention::Indefinite);
        assert_eq!(Retention::days_or_keep(180), Retention::Days(180));
        assert_eq!(Retention::days_or_keep(1), Retention::Days(1));
    }
}
