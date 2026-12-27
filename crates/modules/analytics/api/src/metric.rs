//! The metric definition, contract C3 (ADR-0065, plan DT4 D3). A [`MetricSpec`] serialises exactly
//! as the YAML of ADR-0065: JSON on the wire, YAML accepted and rendered. Computation fields
//! define a version; display fields (`name`, `description`, `format`, `owner`, `tags`) do not.

use std::fmt;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use sha2::{Digest, Sha256};
use utoipa::ToSchema;

/// The longest window or duration a definition may use.
pub const MAX_DURATION_DAYS: u64 = 400;

/// A duration written `<n>m|h|d|w` (`7d`, `45d`, `2w`), between one minute and 400 days. The
/// written form is kept so a definition re-renders as authored; [`SpecDuration::as_minutes`] is
/// what compares and hashes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpecDuration {
    count: u64,
    unit: DurationUnit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum DurationUnit {
    Minute,
    Hour,
    Day,
    Week,
}

impl DurationUnit {
    const fn minutes(self) -> u64 {
        match self {
            Self::Minute => 1,
            Self::Hour => 60,
            Self::Day => 24 * 60,
            Self::Week => 7 * 24 * 60,
        }
    }

    const fn letter(self) -> char {
        match self {
            Self::Minute => 'm',
            Self::Hour => 'h',
            Self::Day => 'd',
            Self::Week => 'w',
        }
    }
}

/// A text that is not a valid duration.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DurationError {
    /// Not `<n>m|h|d|w`.
    #[error("a duration is a whole number and one of m, h, d, w, for example 7d")]
    Syntax,
    /// Zero.
    #[error("a duration must be longer than zero")]
    Zero,
    /// Over 400 days.
    #[error("a duration is at most 400 days")]
    TooLong,
}

impl SpecDuration {
    /// The length in minutes.
    #[must_use]
    pub const fn as_minutes(self) -> u64 {
        self.count * self.unit.minutes()
    }

    /// The same duration in its shortest exact form (`7d` and `1w` become `1w`).
    #[must_use]
    pub fn canonical(self) -> Self {
        let minutes = self.as_minutes();
        for unit in [
            DurationUnit::Week,
            DurationUnit::Day,
            DurationUnit::Hour,
            DurationUnit::Minute,
        ] {
            if minutes.is_multiple_of(unit.minutes()) {
                return Self {
                    count: minutes / unit.minutes(),
                    unit,
                };
            }
        }
        self
    }
}

impl FromStr for SpecDuration {
    type Err = DurationError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let unit = match text.chars().last() {
            Some('m') => DurationUnit::Minute,
            Some('h') => DurationUnit::Hour,
            Some('d') => DurationUnit::Day,
            Some('w') => DurationUnit::Week,
            _ => return Err(DurationError::Syntax),
        };
        let digits = &text[..text.len() - 1];
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(DurationError::Syntax);
        }
        let count: u64 = digits.parse().map_err(|_| DurationError::TooLong)?;
        if count == 0 {
            return Err(DurationError::Zero);
        }
        let minutes = count
            .checked_mul(unit.minutes())
            .ok_or(DurationError::TooLong)?;
        if minutes > MAX_DURATION_DAYS * 24 * 60 {
            return Err(DurationError::TooLong);
        }
        Ok(Self { count, unit })
    }
}

impl fmt::Display for SpecDuration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.count, self.unit.letter())
    }
}

impl Serialize for SpecDuration {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for SpecDuration {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

impl utoipa::PartialSchema for SpecDuration {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::{ObjectBuilder, SchemaType, Type};
        ObjectBuilder::new()
            .schema_type(SchemaType::Type(Type::String))
            .pattern(Some("^[1-9][0-9]*[mhdw]$"))
            .description(Some(
                "A duration such as `7d`: minutes, hours, days or weeks, at most 400 days.",
            ))
            .into()
    }
}

impl ToSchema for SpecDuration {}

macro_rules! string_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident = $wire:literal,)+ }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, JsonSchema)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($(#[$vmeta])* $variant,)+
        }

        impl $name {
            /// The wire text.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $wire,)+ }
            }
        }
    };
}

string_enum! {
    /// Where a metric's data comes from.
    MetricSource {
        /// Product events.
        Product = "product",
        /// Web events and sessions.
        Web = "web",
        /// Revenue facts published by the Revenue module.
        Revenue = "revenue",
    }
}

string_enum! {
    /// What a metric computes (ADR-0065). `quantile` and `time_to_event` parse but are refused by
    /// validation until V1.
    MetricType {
        /// Number of matching events.
        Count = "count",
        /// Units with a matching event.
        Unique = "unique",
        /// Sum of a numeric property.
        Sum = "sum",
        /// Mean of a numeric property per unit.
        Mean = "mean",
        /// Numerator measure over denominator measure.
        Ratio = "ratio",
        /// Share of anchored units with the outcome inside the window.
        Conversion = "conversion",
        /// Share of anchored units with the outcome in a later period.
        Retention = "retention",
        /// V1.
        Quantile = "quantile",
        /// V1.
        TimeToEvent = "time_to_event",
    }
}

impl MetricType {
    /// Whether DT4 computes this type (`quantile` and `time_to_event` wait for V1).
    #[must_use]
    pub const fn is_supported(self) -> bool {
        !matches!(self, Self::Quantile | Self::TimeToEvent)
    }
}

string_enum! {
    /// The unit a metric counts.
    MetricUnit {
        /// An anonymous or identified visitor.
        Visitor = "visitor",
        /// A resolved person.
        User = "user",
        /// An account.
        Account = "account",
        /// A company (CRM).
        Company = "company",
        /// A session.
        Session = "session",
    }
}

string_enum! {
    /// The bucket of a metric series.
    Grain {
        /// Calendar day.
        Day = "day",
        /// Calendar week.
        Week = "week",
        /// Calendar month.
        Month = "month",
    }
}

string_enum! {
    /// How a value is displayed.
    MetricFormat {
        /// A plain number.
        Number = "number",
        /// A share.
        Percent = "percent",
        /// Money.
        Currency = "currency",
        /// A length of time.
        Duration = "duration",
    }
}

string_enum! {
    /// Which direction is good (Home's `good_direction`).
    Direction {
        /// Higher is better.
        Increase = "increase",
        /// Lower is better.
        Decrease = "decrease",
    }
}

string_enum! {
    /// A filter operator (plan D9).
    FilterOp {
        /// Equal.
        Eq = "eq",
        /// Not equal.
        Neq = "neq",
        /// In a list (at most 100 values).
        In = "in",
        /// Not in a list (at most 100 values).
        NotIn = "not_in",
        /// Greater than.
        Gt = "gt",
        /// Greater than or equal.
        Gte = "gte",
        /// Less than.
        Lt = "lt",
        /// Less than or equal.
        Lte = "lte",
        /// Contains a substring.
        Contains = "contains",
        /// Does not contain a substring.
        NotContains = "not_contains",
        /// Starts with a text (case-sensitive; text fields and text properties only).
        StartsWith = "starts_with",
        /// Has a value.
        IsSet = "is_set",
        /// Has no value.
        IsNotSet = "is_not_set",
    }
}

string_enum! {
    /// What a window is measured from.
    WindowFrom {
        /// Calendar buckets.
        Calendar = "calendar",
        /// The unit's anchor event.
        Anchor = "anchor",
        /// The unit's first exposure in an experiment.
        Exposure = "exposure",
    }
}

string_enum! {
    /// The aggregate of a ratio's measure or of an ad hoc series.
    MeasureKind {
        /// Count of events.
        Count = "count",
        /// Distinct units.
        Unique = "unique",
        /// Sum of a property.
        Sum = "sum",
        /// Mean of a property per unit.
        Mean = "mean",
    }
}

string_enum! {
    /// The revenue view a `fact` reads (ADR-0075 section 4).
    FactView {
        /// `revenue_api.account_revenue_facts`.
        Facts = "facts",
        /// `revenue_api.account_revenue_summary`.
        Summary = "summary",
    }
}

/// One filter: a field from the dimension catalog, an operator and a value. `value` is a scalar,
/// or a list for `in` and `not_in`, and absent for `is_set` and `is_not_set`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = AnalyticsFilter)]
pub struct Filter {
    /// The field, for example `properties.source` or `account.plan`.
    pub field: String,
    /// The operator.
    pub op: FilterOp,
    /// The operand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

/// An event name, or several: `name`, `[a, b]` or `{any_of: [a, b]}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum EventSelector {
    /// One event.
    Name(String),
    /// A list of events (any of them).
    List(Vec<String>),
    /// The explicit form.
    AnyOf {
        /// The events.
        any_of: Vec<String>,
    },
}

impl EventSelector {
    /// The event names the selector matches.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        match self {
            Self::Name(name) => vec![name.as_str()],
            Self::List(names) | Self::AnyOf { any_of: names } => {
                names.iter().map(String::as_str).collect()
            }
        }
    }
}

/// An event selector with its own filters (a population anchor or an outcome).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EventRef {
    /// The events.
    pub event: EventSelector,
    /// Filters on those events only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<Filter>,
}

/// Who enters the denominator of a conversion or retention metric.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Population {
    /// The event that anchors a unit.
    pub anchor: EventRef,
}

/// What counts as success: an event, or a Revenue fact column (`source: revenue`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum Outcome {
    /// A Revenue time column, for example `first_paid_at`.
    RevenueFact {
        /// The column.
        revenue_fact: String,
    },
    /// An event.
    Event(EventRef),
}

/// A time window: `{from, offset?, length}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Window {
    /// What the window starts from.
    pub from: WindowFrom,
    /// Shifts the start (retention's offset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<SpecDuration>,
    /// How long the window is.
    pub length: SpecDuration,
}

/// How a metric behaves inside experiments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ExperimentSpec {
    /// The exposure-anchored window (`from: exposure`).
    pub window: Window,
    /// Units exposed less than a window ago are not counted yet.
    #[serde(default)]
    pub require_full_window: bool,
}

/// One measure of a ratio metric.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Measure {
    /// `count`, `unique` or `sum`.
    #[serde(rename = "type")]
    pub kind: MeasureKind,
    /// The events measured.
    pub event: EventSelector,
    /// The numeric property, for `sum`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub property: Option<String>,
    /// Filters on those events only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<Filter>,
}

/// A Revenue fact selector (plan D3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RevenueFact {
    /// The published view.
    pub view: FactView,
    /// The numeric column to sum (ignored by `count`).
    pub column: String,
    /// The time column that buckets and windows the facts.
    pub time: String,
    /// Filters on the view's filterable columns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<Filter>,
}

fn default_grain() -> Grain {
    Grain::Day
}
fn default_format() -> MetricFormat {
    MetricFormat::Number
}
fn default_direction() -> Direction {
    Direction::Increase
}

/// The metric definition (contract C3). Which fields apply depends on `type`; validation
/// (plan A3) checks the shapes, this type only carries them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MetricSpec {
    /// `^[a-z][a-z0-9_]{1,63}$`, unique per namespace.
    pub slug: String,
    /// Display name, 1 to 200 characters.
    pub name: String,
    /// Display description, at most 4000 characters.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Where the data comes from.
    pub source: MetricSource,
    /// The identity namespace the metric reads.
    pub namespace: String,
    /// What it computes.
    #[serde(rename = "type")]
    pub metric_type: MetricType,
    /// What it counts.
    pub unit: MetricUnit,
    /// The event of a `count`, `unique`, `sum` or `mean` metric.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<EventSelector>,
    /// The numeric property of `sum` and `mean`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub property: Option<String>,
    /// The Revenue fact of a `source: revenue` metric, instead of `event` and `property`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fact: Option<RevenueFact>,
    /// The numerator of a `ratio`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub numerator: Option<Measure>,
    /// The denominator of a `ratio`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denominator: Option<Measure>,
    /// Who enters a `conversion` or `retention` metric.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub population: Option<Population>,
    /// What counts as success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    /// The window of a `conversion` or `retention` metric.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<Window>,
    /// Applied to every event the metric reads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<Filter>,
    /// The bucket of the series.
    #[serde(default = "default_grain")]
    pub grain: Grain,
    /// How values are displayed.
    #[serde(default = "default_format")]
    pub format: MetricFormat,
    /// Which direction is good.
    #[serde(default = "default_direction")]
    pub direction: Direction,
    /// How it behaves in experiments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experiment: Option<ExperimentSpec>,
    /// A user id, or `@handle` on input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// At most 20 tags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

/// The fields that do not define a version.
const DISPLAY_FIELDS: [&str; 5] = ["name", "description", "format", "owner", "tags"];

/// One event name a metric definition reads, with the JSON pointer of the place that names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventReference {
    /// The JSON pointer into the definition (`/event`, `/numerator/event/any_of/1`).
    pub pointer: String,
    /// The event name.
    pub name: String,
}

fn selector_references(selector: &EventSelector, pointer: &str, out: &mut Vec<EventReference>) {
    let names = selector.names();
    for (i, name) in names.into_iter().enumerate() {
        let pointer = match selector {
            EventSelector::Name(_) => pointer.to_owned(),
            EventSelector::List(_) => format!("{pointer}/{i}"),
            EventSelector::AnyOf { .. } => format!("{pointer}/any_of/{i}"),
        };
        out.push(EventReference {
            pointer,
            name: name.to_owned(),
        });
    }
}

impl MetricSpec {
    /// Every event name the definition reads, with the pointer of the place that names it: the
    /// event of a count, unique, sum or mean, both sides of a ratio, the anchor and the outcome.
    #[must_use]
    pub fn event_references(&self) -> Vec<EventReference> {
        let mut out = Vec::new();
        if let Some(event) = &self.event {
            selector_references(event, "/event", &mut out);
        }
        if let Some(measure) = &self.numerator {
            selector_references(&measure.event, "/numerator/event", &mut out);
        }
        if let Some(measure) = &self.denominator {
            selector_references(&measure.event, "/denominator/event", &mut out);
        }
        if let Some(population) = &self.population {
            selector_references(
                &population.anchor.event,
                "/population/anchor/event",
                &mut out,
            );
        }
        if let Some(Outcome::Event(event)) = &self.outcome {
            selector_references(&event.event, "/outcome/event", &mut out);
        }
        out
    }

    /// Parses a YAML document.
    ///
    /// # Errors
    /// The text is not YAML or not a metric definition.
    pub fn from_yaml(yaml: &str) -> Result<Self, String> {
        serde_norway::from_str(yaml).map_err(|e| e.to_string())
    }

    /// Renders the definition as YAML.
    ///
    /// # Errors
    /// Never in practice; the serialiser failed.
    pub fn to_yaml(&self) -> Result<String, String> {
        serde_norway::to_string(self).map_err(|e| e.to_string())
    }

    /// The canonical JSON of the computation fields: object keys sorted, durations in their
    /// canonical form, display fields left out.
    #[must_use]
    pub fn computation_json(&self) -> String {
        let mut spec = self.clone();
        spec.normalise_durations();
        let mut value = serde_json::to_value(&spec).unwrap_or(Value::Null);
        if let Value::Object(map) = &mut value {
            for field in DISPLAY_FIELDS {
                map.remove(field);
            }
        }
        let mut out = String::new();
        write_canonical(&value, &mut out);
        out
    }

    /// SHA-256 of [`MetricSpec::computation_json`]: equal exactly when two definitions compute
    /// the same thing (ADR-0065's version rule).
    #[must_use]
    pub fn computation_hash(&self) -> [u8; 32] {
        Sha256::digest(self.computation_json().as_bytes()).into()
    }

    fn normalise_durations(&mut self) {
        let fix = |window: &mut Window| {
            window.length = window.length.canonical();
            window.offset = window.offset.map(SpecDuration::canonical);
        };
        if let Some(window) = &mut self.window {
            fix(window);
        }
        if let Some(experiment) = &mut self.experiment {
            fix(&mut experiment.window);
        }
    }
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                write_canonical(&map[key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}
