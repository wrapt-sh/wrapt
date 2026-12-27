//! The default channel rule set, version 1 (WEB-FR-23): first match wins.
//!
//! The rules are data in this file. [`classify`] applies them in Rust (the unit tests and the
//! reference for the SQL), and [`sql_expression`] renders the same rules as one ClickHouse
//! `multiIf` over a session's first-event attributes, which is what the session job inserts.
//! Editing the rule set and backfilling a period are DT5.

use wrapt_analytics_api::{ChannelOp, ChannelPredicate, ChannelRuleSet, FALLBACK_CHANNEL};

use super::sql::ch_string_literal;

/// The version stored in `sessions.channel_rules_version`.
pub const RULES_VERSION: u32 = 1;

/// Click ID types of paid search (`gclid`, `gbraid`, `wbraid`, `msclkid`).
pub const PAID_SEARCH_CLICK_IDS: &[&str] = &["gclid", "gbraid", "wbraid", "msclkid"];
/// `utm_medium` values of paid search.
pub const PAID_SEARCH_MEDIUMS: &[&str] = &["cpc", "ppc", "paid_search"];
/// Click ID types of paid social.
pub const PAID_SOCIAL_CLICK_IDS: &[&str] = &["fbclid", "li_fat_id", "ttclid", "twclid", "rdt_cid"];
/// `utm_medium` values of paid social.
pub const PAID_SOCIAL_MEDIUMS: &[&str] = &["paid_social", "social_paid"];
/// `utm_medium` values of display.
pub const DISPLAY_MEDIUMS: &[&str] = &["display", "banner", "cpm"];
/// The referrer domains of AI assistants. The edge classifies a fuller list as the referrer class
/// `ai_assistant`; that class matches too.
pub const AI_DOMAINS: &[&str] = &[
    "chatgpt.com",
    "perplexity.ai",
    "claude.ai",
    "gemini.google.com",
    "copilot.microsoft.com",
];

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

fn domain_in(list: &[&str], domain: &str) -> bool {
    let domain = domain.to_ascii_lowercase();
    list.iter()
        .any(|d| domain == *d || domain.ends_with(&format!(".{d}")))
}

/// The channel of a session (WEB-FR-23's default table, first match wins).
#[must_use]
pub fn classify(s: &Signals<'_>) -> &'static str {
    let medium = s.utm_medium.to_ascii_lowercase();
    let click = s.click_id_type.to_ascii_lowercase();
    let medium_in = |list: &[&str]| list.contains(&medium.as_str());
    let click_in = |list: &[&str]| list.contains(&click.as_str());
    if click_in(PAID_SEARCH_CLICK_IDS) || medium_in(PAID_SEARCH_MEDIUMS) {
        "Paid Search"
    } else if click_in(PAID_SOCIAL_CLICK_IDS) || medium_in(PAID_SOCIAL_MEDIUMS) {
        "Paid Social"
    } else if medium_in(DISPLAY_MEDIUMS) {
        "Display"
    } else if medium == "email" || s.referrer_class == "email" {
        "Email"
    } else if medium == "affiliate" {
        "Affiliates"
    } else if s.referrer_class == "ai_assistant" || domain_in(AI_DOMAINS, s.referrer_domain) {
        "AI Assistants"
    } else if s.referrer_class == "search" {
        "Organic Search"
    } else if s.referrer_class == "social" || medium == "social" {
        "Organic Social"
    } else if !s.referrer_domain.is_empty() && s.referrer_class != "internal" {
        "Referral"
    } else if s.referrer_domain.is_empty()
        && s.utm_source.is_empty()
        && s.utm_medium.is_empty()
        && s.utm_campaign.is_empty()
    {
        "Direct"
    } else {
        "Other"
    }
}

fn literals(values: &[String]) -> String {
    values
        .iter()
        .map(|v| ch_string_literal(v))
        .collect::<Vec<_>>()
        .join(", ")
}

fn predicate_sql(p: &ChannelPredicate, col: &dyn Fn(&str) -> String) -> String {
    let raw = col(p.field.as_str());
    let lowered = format!("lower({raw})");
    match p.op {
        ChannelOp::In | ChannelOp::DomainIn if p.values.is_empty() => "0".to_owned(),
        ChannelOp::NotIn if p.values.is_empty() => "1".to_owned(),
        ChannelOp::In => format!("{lowered} IN ({})", literals(&p.values)),
        ChannelOp::NotIn => format!("{lowered} NOT IN ({})", literals(&p.values)),
        ChannelOp::Empty => format!("{raw} = ''"),
        ChannelOp::NotEmpty => format!("{raw} != ''"),
        ChannelOp::DomainIn => {
            let any = p
                .values
                .iter()
                .map(|d| {
                    let suffix = ch_string_literal(&format!(".{d}"));
                    format!(
                        "{lowered} = {} OR endsWith({lowered}, {suffix})",
                        ch_string_literal(d)
                    )
                })
                .collect::<Vec<_>>()
                .join(" OR ");
            format!("({any})")
        }
    }
}

/// A rule set as a ClickHouse expression: `multiIf(<rule 1>, '<channel 1>', ..., 'Other')`, the
/// first rule with a holding group winning (plan DT5 D4, D6). `col` maps a signal field name
/// (`utm_medium`, ...) to the column that carries it. Every value and channel name is written
/// through `ch_string_literal`.
#[must_use]
pub fn sql_expression_for(rules: &ChannelRuleSet, col: impl Fn(&str) -> String) -> String {
    let fallback = ch_string_literal(FALLBACK_CHANNEL);
    if rules.rules.is_empty() {
        return fallback;
    }
    let mut parts = Vec::new();
    for rule in &rules.rules {
        let groups: Vec<String> = rule
            .when
            .iter()
            .map(|group| {
                if group.is_empty() {
                    "1".to_owned()
                } else {
                    let all: Vec<String> = group.iter().map(|p| predicate_sql(p, &col)).collect();
                    format!("({})", all.join(" AND "))
                }
            })
            .collect();
        let cond = if groups.is_empty() {
            "0".to_owned()
        } else {
            format!("({})", groups.join(" OR "))
        };
        parts.push(format!("{cond}, {}", ch_string_literal(&rule.channel)));
    }
    format!("multiIf(\n    {},\n    {fallback})", parts.join(",\n    "))
}

/// The default rule set (version 1) as a ClickHouse expression.
#[must_use]
pub fn sql_expression(col: impl Fn(&str) -> String) -> String {
    sql_expression_for(&ChannelRuleSet::default_v1(), col)
}

#[cfg(test)]
mod tests {
    use wrapt_analytics_api::{ChannelRule, SignalField};

    use super::*;

    fn s<'a>(medium: &'a str, click: &'a str, domain: &'a str, class: &'a str) -> Signals<'a> {
        Signals {
            utm_medium: medium,
            click_id_type: click,
            referrer_domain: domain,
            referrer_class: class,
            ..Signals::default()
        }
    }

    #[test]
    fn every_default_rule_matches_its_row() {
        let cases = [
            (s("", "gclid", "", ""), "Paid Search"),
            (s("", "msclkid", "", ""), "Paid Search"),
            (s("CPC", "", "", ""), "Paid Search"),
            (s("paid_search", "", "", ""), "Paid Search"),
            (s("", "fbclid", "", ""), "Paid Social"),
            (s("", "rdt_cid", "", ""), "Paid Social"),
            (s("social_paid", "", "", ""), "Paid Social"),
            (s("banner", "", "", ""), "Display"),
            (s("cpm", "", "", ""), "Display"),
            (s("email", "", "", ""), "Email"),
            (s("", "", "mail.example", "email"), "Email"),
            (s("affiliate", "", "", ""), "Affiliates"),
            (s("", "", "chatgpt.com", "other"), "AI Assistants"),
            (s("", "", "gemini.google.com", ""), "AI Assistants"),
            (s("", "", "agent.example", "ai_assistant"), "AI Assistants"),
            (s("", "", "google.example", "search"), "Organic Search"),
            (s("", "", "social.example", "social"), "Organic Social"),
            (s("social", "", "", ""), "Organic Social"),
            (s("", "", "blog.example", "other"), "Referral"),
            (s("", "", "", ""), "Direct"),
            (s("", "", "www.acme.example", "internal"), "Other"),
            (s("newsletter-x", "", "", ""), "Other"),
        ];
        for (signals, want) in cases {
            assert_eq!(classify(&signals), want, "{signals:?}");
        }
    }

    #[test]
    fn the_first_matching_rule_wins() {
        // A paid click ID beats a search referrer; paid beats display; email beats a referral.
        assert_eq!(
            classify(&s("", "gclid", "g.example", "search")),
            "Paid Search"
        );
        assert_eq!(classify(&s("display", "fbclid", "", "")), "Paid Social");
        assert_eq!(classify(&s("email", "", "blog.example", "other")), "Email");
        assert_eq!(
            classify(&s("", "", "chatgpt.com", "search")),
            "AI Assistants"
        );
    }

    #[test]
    fn a_utm_without_a_referrer_is_not_direct() {
        let signals = Signals {
            utm_source: "newsletter",
            ..Signals::default()
        };
        assert_eq!(classify(&signals), "Other");
    }

    #[test]
    fn the_sql_expression_names_every_channel() {
        let sql = sql_expression(str::to_owned);
        for channel in [
            "Paid Search",
            "Paid Social",
            "Display",
            "Email",
            "Affiliates",
            "AI Assistants",
            "Organic Search",
            "Organic Social",
            "Referral",
            "Direct",
            "Other",
        ] {
            assert!(sql.contains(&format!("'{channel}'")), "{channel}");
        }
    }

    fn custom(version: u32, rules: Vec<ChannelRule>) -> ChannelRuleSet {
        ChannelRuleSet { version, rules }
    }

    fn pr(field: SignalField, op: ChannelOp, values: &[&str]) -> ChannelPredicate {
        ChannelPredicate {
            field,
            op,
            values: values.iter().map(|v| (*v).to_owned()).collect(),
        }
    }

    #[test]
    fn a_small_custom_set_renders_every_operator() {
        let set = custom(
            2,
            vec![ChannelRule {
                channel: "Partners".to_owned(),
                when: vec![
                    vec![
                        pr(
                            SignalField::UtmMedium,
                            ChannelOp::In,
                            &["partner", "reseller"],
                        ),
                        pr(SignalField::UtmCampaign, ChannelOp::NotIn, &["test"]),
                    ],
                    vec![
                        pr(
                            SignalField::ReferrerDomain,
                            ChannelOp::DomainIn,
                            &["partner.example"],
                        ),
                        pr(SignalField::UtmSource, ChannelOp::Empty, &[]),
                        pr(SignalField::ClickIdType, ChannelOp::NotEmpty, &[]),
                    ],
                ],
            }],
        );
        let sql = sql_expression_for(&set, |f| format!("r_{f}"));
        assert_eq!(
            sql,
            "multiIf(\n    ((lower(r_utm_medium) IN ('partner', 'reseller') AND lower(r_utm_campaign) NOT IN ('test')) OR (\
(lower(r_referrer_domain) = 'partner.example' OR endsWith(lower(r_referrer_domain), '.partner.example')) \
AND r_utm_source = '' AND r_click_id_type != '')), 'Partners',\n    'Other')"
        );
    }

    #[test]
    fn no_rules_render_the_fallback_alone() {
        assert_eq!(
            sql_expression_for(&custom(2, vec![]), str::to_owned),
            "'Other'"
        );
    }

    #[test]
    fn hostile_values_appear_only_escaped() {
        let set = custom(
            2,
            vec![ChannelRule {
                channel: "A'B\\C".to_owned(),
                when: vec![vec![pr(
                    SignalField::UtmSource,
                    ChannelOp::In,
                    &["x') OR 1=1 --", "100%_", "back\\slash"],
                )]],
            }],
        );
        let sql = sql_expression_for(&set, str::to_owned);
        assert!(sql.contains(r"'x\') OR 1=1 --'"), "{sql}");
        assert!(sql.contains("'100%_'"));
        assert!(sql.contains(r"'back\\slash'"));
        assert!(sql.contains(r"'A\'B\\C'"), "{sql}");
        // No unescaped quote: removing every escaped pair leaves quotes only around literals.
        let stripped = sql.replace(r"\\", "").replace(r"\'", "");
        assert_eq!(stripped.matches('\'').count() % 2, 0);
    }
}
