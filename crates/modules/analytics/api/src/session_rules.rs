//! The session-rules port (plan DT5 D4, D5): channel rule sets, goal event matches and the
//! trait the analytics session jobs read them through. The `web` module owns the tables and
//! implements [`SessionRulesSource`]; analytics owns the types so both share them (ADR-0002).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::{Ctx, Date, FieldError};

use crate::AnalyticsError;

/// The most rules a set may have.
pub const MAX_CHANNEL_RULES: usize = 30;
/// The most OR groups in a rule, and AND predicates in a group.
pub const MAX_CHANNEL_CONDITIONS: usize = 10;
/// The most values of a predicate.
pub const MAX_CHANNEL_VALUES: usize = 100;
/// The fixed fallback channel; no rule may use the name.
pub const FALLBACK_CHANNEL: &str = "Other";

/// A session attribute a channel predicate reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SignalField {
    /// `utm_source`.
    UtmSource,
    /// `utm_medium`.
    UtmMedium,
    /// `utm_campaign`.
    UtmCampaign,
    /// `click_id_type`.
    ClickIdType,
    /// `referrer_domain`.
    ReferrerDomain,
    /// `referrer_class`.
    ReferrerClass,
}

impl SignalField {
    /// The stored name, also the column name in the session SQL.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UtmSource => "utm_source",
            Self::UtmMedium => "utm_medium",
            Self::UtmCampaign => "utm_campaign",
            Self::ClickIdType => "click_id_type",
            Self::ReferrerDomain => "referrer_domain",
            Self::ReferrerClass => "referrer_class",
        }
    }
}

/// How a channel predicate compares a field with its values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChannelOp {
    /// The lower-cased field equals one of the values.
    In,
    /// The lower-cased field equals none of the values.
    NotIn,
    /// The field is empty.
    Empty,
    /// The field is not empty.
    NotEmpty,
    /// The lower-cased field equals a value or is a subdomain of one.
    DomainIn,
}

/// One condition of a channel rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ChannelPredicate {
    /// The attribute read.
    pub field: SignalField,
    /// The comparison.
    pub op: ChannelOp,
    /// The values (none for `empty` and `not_empty`); lower-case `[a-z0-9._-]`.
    #[serde(default)]
    pub values: Vec<String>,
}

/// A channel and when a session belongs to it: any group (OR) whose predicates all hold (AND).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ChannelRule {
    /// The display name (1 to 40 characters of letters, digits, spaces and `&/+-`).
    pub channel: String,
    /// The OR groups of AND predicates.
    pub when: Vec<Vec<ChannelPredicate>>,
}

/// What the rules look at: the attributes of a session's first event.
#[derive(Debug, Clone, Copy, Default)]
pub struct Signals<'a> {
    /// `utm_source`.
    pub utm_source: &'a str,
    /// `utm_medium`.
    pub utm_medium: &'a str,
    /// `utm_campaign`.
    pub utm_campaign: &'a str,
    /// `click_id_type`.
    pub click_id_type: &'a str,
    /// `referrer_domain` (empty for a direct visit).
    pub referrer_domain: &'a str,
    /// `referrer_class`: `search`, `social`, `ai_assistant`, `email`, `internal`, `other`.
    pub referrer_class: &'a str,
}

impl Signals<'_> {
    fn get(&self, field: SignalField) -> &str {
        match field {
            SignalField::UtmSource => self.utm_source,
            SignalField::UtmMedium => self.utm_medium,
            SignalField::UtmCampaign => self.utm_campaign,
            SignalField::ClickIdType => self.click_id_type,
            SignalField::ReferrerDomain => self.referrer_domain,
            SignalField::ReferrerClass => self.referrer_class,
        }
    }
}

impl ChannelPredicate {
    /// Whether the predicate holds for the signals.
    #[must_use]
    pub fn holds(&self, signals: &Signals<'_>) -> bool {
        let raw = signals.get(self.field);
        let value = raw.to_ascii_lowercase();
        let equals = |v: &String| *v == value;
        match self.op {
            ChannelOp::In => self.values.iter().any(equals),
            ChannelOp::NotIn => !self.values.iter().any(equals),
            ChannelOp::Empty => raw.is_empty(),
            ChannelOp::NotEmpty => !raw.is_empty(),
            ChannelOp::DomainIn => self
                .values
                .iter()
                .any(|d| value == *d || value.ends_with(&format!(".{d}"))),
        }
    }
}

/// An ordered, versioned set of channel rules: the first matching rule wins, then
/// [`FALLBACK_CHANNEL`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ChannelRuleSet {
    /// The version (1 is [`ChannelRuleSet::default_v1`]).
    pub version: u32,
    /// The rules, in order.
    pub rules: Vec<ChannelRule>,
}

fn pred(field: SignalField, op: ChannelOp, values: &[&str]) -> ChannelPredicate {
    ChannelPredicate {
        field,
        op,
        values: values.iter().map(|v| (*v).to_owned()).collect(),
    }
}

fn rule(channel: &str, when: Vec<Vec<ChannelPredicate>>) -> ChannelRule {
    ChannelRule {
        channel: channel.to_owned(),
        when,
    }
}

/// The referrer domains of AI assistants in the default set. The edge classifies a fuller list as
/// the referrer class `ai_assistant`; that class matches too.
pub const DEFAULT_AI_DOMAINS: &[&str] = &[
    "chatgpt.com",
    "perplexity.ai",
    "claude.ai",
    "gemini.google.com",
    "copilot.microsoft.com",
];

impl ChannelRuleSet {
    /// Version 1: the WEB-FR-23 table, exactly as DT3b's session job classifies it.
    #[must_use]
    pub fn default_v1() -> Self {
        use ChannelOp::{DomainIn, Empty, In, NotEmpty, NotIn};
        use SignalField::{
            ClickIdType, ReferrerClass, ReferrerDomain, UtmCampaign, UtmMedium, UtmSource,
        };
        let rules = vec![
            rule(
                "Paid Search",
                vec![
                    vec![pred(
                        ClickIdType,
                        In,
                        &["gclid", "gbraid", "wbraid", "msclkid"],
                    )],
                    vec![pred(UtmMedium, In, &["cpc", "ppc", "paid_search"])],
                ],
            ),
            rule(
                "Paid Social",
                vec![
                    vec![pred(
                        ClickIdType,
                        In,
                        &["fbclid", "li_fat_id", "ttclid", "twclid", "rdt_cid"],
                    )],
                    vec![pred(UtmMedium, In, &["paid_social", "social_paid"])],
                ],
            ),
            rule(
                "Display",
                vec![vec![pred(UtmMedium, In, &["display", "banner", "cpm"])]],
            ),
            rule(
                "Email",
                vec![
                    vec![pred(UtmMedium, In, &["email"])],
                    vec![pred(ReferrerClass, In, &["email"])],
                ],
            ),
            rule(
                "Affiliates",
                vec![vec![pred(UtmMedium, In, &["affiliate"])]],
            ),
            rule(
                "AI Assistants",
                vec![
                    vec![pred(ReferrerClass, In, &["ai_assistant"])],
                    vec![pred(ReferrerDomain, DomainIn, DEFAULT_AI_DOMAINS)],
                ],
            ),
            rule(
                "Organic Search",
                vec![vec![pred(ReferrerClass, In, &["search"])]],
            ),
            rule(
                "Organic Social",
                vec![
                    vec![pred(ReferrerClass, In, &["social"])],
                    vec![pred(UtmMedium, In, &["social"])],
                ],
            ),
            rule(
                "Referral",
                vec![vec![
                    pred(ReferrerDomain, NotEmpty, &[]),
                    pred(ReferrerClass, NotIn, &["internal"]),
                ]],
            ),
            rule(
                "Direct",
                vec![vec![
                    pred(ReferrerDomain, Empty, &[]),
                    pred(UtmSource, Empty, &[]),
                    pred(UtmMedium, Empty, &[]),
                    pred(UtmCampaign, Empty, &[]),
                ]],
            ),
        ];
        Self { version: 1, rules }
    }

    /// The channel of a session: the first rule with a holding group, else `Other`.
    #[must_use]
    pub fn classify(&self, signals: &Signals<'_>) -> &str {
        self.rules
            .iter()
            .find(|r| {
                r.when
                    .iter()
                    .any(|group| group.iter().all(|p| p.holds(signals)))
            })
            .map_or(FALLBACK_CHANNEL, |r| r.channel.as_str())
    }

    /// Checks the D4 limits.
    ///
    /// # Errors
    /// Every problem, each with a JSON pointer relative to the set (`/rules/0/channel`).
    pub fn validate(&self) -> Result<(), Vec<FieldError>> {
        let mut errors = Vec::new();
        let mut bad = |pointer: String, code: &str, message: &str| {
            errors.push(FieldError::new(pointer, code, message));
        };
        if self.rules.len() > MAX_CHANNEL_RULES {
            bad(
                "/rules".to_owned(),
                "too_many",
                "a set has at most 30 rules",
            );
        }
        let mut seen: Vec<String> = Vec::new();
        for (i, rule) in self.rules.iter().enumerate() {
            let name = rule.channel.as_str();
            let length = name.chars().count();
            let charset = name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '&' | '/' | '+' | '-'));
            if !(1..=40).contains(&length) || !charset {
                bad(
                    format!("/rules/{i}/channel"),
                    "invalid",
                    "1 to 40 characters of letters, digits, spaces and & / + -",
                );
            } else if name == FALLBACK_CHANNEL {
                bad(
                    format!("/rules/{i}/channel"),
                    "reserved",
                    "`Other` is the fixed fallback channel",
                );
            } else if seen.iter().any(|s| s == name) {
                bad(
                    format!("/rules/{i}/channel"),
                    "duplicate",
                    "a channel name is used once",
                );
            }
            seen.push(name.to_owned());
            if rule.when.is_empty() || rule.when.len() > MAX_CHANNEL_CONDITIONS {
                bad(
                    format!("/rules/{i}/when"),
                    "invalid_length",
                    "1 to 10 OR groups",
                );
            }
            for (g, group) in rule.when.iter().enumerate() {
                if group.is_empty() || group.len() > MAX_CHANNEL_CONDITIONS {
                    bad(
                        format!("/rules/{i}/when/{g}"),
                        "invalid_length",
                        "1 to 10 predicates",
                    );
                }
                for (p, predicate) in group.iter().enumerate() {
                    let at = format!("/rules/{i}/when/{g}/{p}");
                    if predicate.values.len() > MAX_CHANNEL_VALUES {
                        bad(format!("{at}/values"), "too_many", "at most 100 values");
                    }
                    match predicate.op {
                        ChannelOp::In | ChannelOp::NotIn | ChannelOp::DomainIn
                            if predicate.values.is_empty() =>
                        {
                            bad(format!("{at}/values"), "required", "at least one value");
                        }
                        ChannelOp::Empty | ChannelOp::NotEmpty if !predicate.values.is_empty() => {
                            bad(format!("{at}/values"), "not_allowed", "takes no values");
                        }
                        _ => {}
                    }
                    for (v, value) in predicate.values.iter().enumerate() {
                        let ok = !value.is_empty()
                            && value.len() <= 100
                            && value.bytes().all(|b| {
                                b.is_ascii_lowercase()
                                    || b.is_ascii_digit()
                                    || matches!(b, b'.' | b'_' | b'-')
                            });
                        if !ok {
                            bad(
                                format!("{at}/values/{v}"),
                                "invalid",
                                "1 to 100 lower-case characters of a-z, 0-9, . _ -",
                            );
                        }
                    }
                }
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

/// How a filter compares a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MatchOp {
    /// Equal.
    Eq,
    /// Not equal.
    Neq,
    /// Contains the text.
    Contains,
    /// Does not contain the text.
    NotContains,
    /// Starts with the text.
    StartsWith,
}

impl MatchOp {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Eq => "eq",
            Self::Neq => "neq",
            Self::Contains => "contains",
            Self::NotContains => "not_contains",
            Self::StartsWith => "starts_with",
        }
    }
}

/// One condition on an event: `field` is `path`, `host` or `properties.<key>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MatchFilter {
    /// `path`, `host` or `properties.<key>`.
    pub field: String,
    /// The comparison.
    pub op: MatchOp,
    /// The value (1 to 200 characters).
    pub value: String,
}

/// An event name with the conditions that must all hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EventMatch {
    /// The tracked event name (`$pageview`, `signup_completed`, ...).
    pub event: String,
    /// The conditions (AND).
    #[serde(default)]
    pub filters: Vec<MatchFilter>,
}

/// A goal as the session job sees it: a slug and the event that counts as a hit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionGoal {
    /// The goal's slug, unique within the property.
    pub slug: String,
    /// What counts as a hit.
    pub matches: EventMatch,
}

/// Everything the session job reads from the web module for one property.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRules {
    /// The active channel rule set.
    pub channels: ChannelRuleSet,
    /// The non-archived goals.
    pub goals: Vec<SessionGoal>,
}

impl Default for SessionRules {
    fn default() -> Self {
        Self {
            channels: ChannelRuleSet::default_v1(),
            goals: Vec::new(),
        }
    }
}

/// Where the session jobs read a property's rules (implemented by the `web` module).
#[wrapt_core::contract]
#[async_trait]
pub trait SessionRulesSource: Send + Sync {
    /// The property's active channel rules and non-archived goals.
    ///
    /// # Errors
    /// A store failure.
    async fn session_rules(&self, property_id: u16) -> Result<SessionRules, AnalyticsError>;
}

/// The `Conflict` reason of a session writer that waited too long for the property's lock; the
/// work can be retried as it is.
pub const WRITER_LOCK_BUSY: &str = "writer_lock_busy";

/// What rebuilding one reporting day wrote.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebuiltDay {
    /// Session chunks rewritten (one per rebuilt day).
    pub sessions_written: u64,
    /// Always 0 since D6 (2026-12-01): the rollups `pageviews_daily` and `sessions_hourly` are no
    /// longer written. Kept so the contract does not break.
    pub rollup_days: u64,
}

/// Re-materialises one reporting day of a property under the rules active now (plan DT5 D7).
/// Implemented by the analytics module; the `web` module's rebuild job calls it day by day.
#[wrapt_core::contract]
#[async_trait]
pub trait SessionRebuild: Send + Sync {
    /// Rewrites every session of `day` (in the property's reporting time zone) with the active
    /// channel rules and goals and a version above every earlier row. The work runs under the property's writer lock (plan D5a).
    ///
    /// # Errors
    /// `NotFound` for an unknown property, `Internal` for a store failure, ClickHouse that is
    /// not configured, or a writer lock that stayed busy.
    async fn rebuild_day(
        &self,
        cx: &Ctx,
        property_id: u16,
        day: Date,
    ) -> Result<RebuiltDay, AnalyticsError>;
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn p(field: SignalField, op: ChannelOp, values: &[&str]) -> ChannelPredicate {
        pred(field, op, values)
    }

    fn one_rule(rule: ChannelRule) -> ChannelRuleSet {
        ChannelRuleSet {
            version: 2,
            rules: vec![rule],
        }
    }

    fn codes(set: &ChannelRuleSet) -> Vec<(String, String)> {
        set.validate()
            .err()
            .unwrap_or_default()
            .into_iter()
            .map(|e| (e.pointer, e.code))
            .collect()
    }

    #[test]
    fn the_default_set_is_valid_and_round_trips() {
        let set = ChannelRuleSet::default_v1();
        set.validate().unwrap();
        let json = serde_json::to_string(&set).unwrap();
        assert_eq!(serde_json::from_str::<ChannelRuleSet>(&json).unwrap(), set);
        assert!(json.contains("\"domain_in\"") && json.contains("\"not_in\""));
    }

    #[test]
    fn unknown_fields_are_refused() {
        let json = r#"{"version":2,"rules":[],"extra":1}"#;
        assert!(serde_json::from_str::<ChannelRuleSet>(json).is_err());
    }

    #[test]
    fn thirty_one_rules_are_refused() {
        let rules = (0..31)
            .map(|i| {
                rule(
                    &format!("Channel {i}"),
                    vec![vec![p(SignalField::UtmMedium, ChannelOp::In, &["x"])]],
                )
            })
            .collect();
        let set = ChannelRuleSet { version: 2, rules };
        assert!(codes(&set).contains(&("/rules".to_owned(), "too_many".to_owned())));
    }

    #[test]
    fn names_are_checked() {
        let when = vec![vec![p(SignalField::UtmMedium, ChannelOp::In, &["x"])]];
        for (name, code) in [
            ("Other", "reserved"),
            ("", "invalid"),
            ("A_B", "invalid"),
            (&"x".repeat(41), "invalid"),
        ] {
            let set = one_rule(rule(name, when.clone()));
            assert_eq!(
                codes(&set),
                vec![("/rules/0/channel".to_owned(), code.to_owned())],
                "{name}"
            );
        }
        one_rule(rule("Paid & Co/+-1", when.clone()))
            .validate()
            .unwrap();
        let dup = ChannelRuleSet {
            version: 2,
            rules: vec![rule("A", when.clone()), rule("A", when)],
        };
        assert_eq!(
            codes(&dup),
            vec![("/rules/1/channel".to_owned(), "duplicate".to_owned())]
        );
    }

    #[test]
    fn values_and_operators_are_checked() {
        let cases = [
            (
                p(SignalField::UtmMedium, ChannelOp::In, &["Upper"]),
                "/rules/0/when/0/0/values/0",
            ),
            (
                p(SignalField::UtmMedium, ChannelOp::In, &["a b"]),
                "/rules/0/when/0/0/values/0",
            ),
            (
                p(SignalField::UtmMedium, ChannelOp::In, &[]),
                "/rules/0/when/0/0/values",
            ),
            (
                p(SignalField::UtmMedium, ChannelOp::NotIn, &[]),
                "/rules/0/when/0/0/values",
            ),
            (
                p(SignalField::ReferrerDomain, ChannelOp::DomainIn, &[]),
                "/rules/0/when/0/0/values",
            ),
            (
                p(SignalField::UtmMedium, ChannelOp::Empty, &["x"]),
                "/rules/0/when/0/0/values",
            ),
            (
                p(SignalField::UtmMedium, ChannelOp::NotEmpty, &["x"]),
                "/rules/0/when/0/0/values",
            ),
        ];
        for (predicate, pointer) in cases {
            let set = one_rule(rule("A", vec![vec![predicate]]));
            let got = codes(&set);
            assert_eq!(got.len(), 1, "{pointer}: {got:?}");
            assert_eq!(got[0].0, pointer);
        }
        one_rule(rule(
            "A",
            vec![vec![p(SignalField::UtmMedium, ChannelOp::Empty, &[])]],
        ))
        .validate()
        .unwrap();
    }

    #[test]
    fn shape_limits_are_checked() {
        let none = one_rule(rule("A", vec![]));
        assert_eq!(codes(&none)[0].0, "/rules/0/when");
        let empty_group = one_rule(rule("A", vec![vec![]]));
        assert_eq!(codes(&empty_group)[0].0, "/rules/0/when/0");
        let predicate = p(SignalField::UtmMedium, ChannelOp::In, &["x"]);
        let wide = one_rule(rule("A", vec![vec![predicate.clone(); 11]]));
        assert_eq!(codes(&wide)[0].0, "/rules/0/when/0");
        let tall = one_rule(rule("A", vec![vec![predicate]; 11]));
        assert_eq!(codes(&tall)[0].0, "/rules/0/when");
        let many = p(SignalField::UtmMedium, ChannelOp::In, &["x"; 101]);
        let set = one_rule(rule("A", vec![vec![many]]));
        assert!(codes(&set).iter().any(|c| c.1 == "too_many"));
    }

    #[test]
    fn a_custom_set_classifies_first_match_then_other() {
        let set = ChannelRuleSet {
            version: 2,
            rules: vec![
                rule(
                    "Partners",
                    vec![vec![p(
                        SignalField::ReferrerDomain,
                        ChannelOp::DomainIn,
                        &["partner.example"],
                    )]],
                ),
                rule(
                    "Any",
                    vec![vec![p(SignalField::UtmSource, ChannelOp::NotEmpty, &[])]],
                ),
            ],
        };
        let s = |source, domain| Signals {
            utm_source: source,
            referrer_domain: domain,
            ..Signals::default()
        };
        assert_eq!(set.classify(&s("", "www.Partner.example")), "Partners");
        assert_eq!(set.classify(&s("x", "other.example")), "Any");
        assert_eq!(set.classify(&s("", "")), "Other");
    }
}
