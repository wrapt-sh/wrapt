//! The mapping engine (plan D5, ADR-0108 section 4): pure, no database. For an object that has no
//! manual mapping, in this order: (1) a `utm_campaign` value equal to a campaign slug of the
//! project (one slug maps, two different slugs are `ambiguous`); (2) with the naming rule on
//! (`campaigns.import_naming_rule`), an exact campaign key at the start of the name or an exact
//! slug between delimiters; (3) otherwise `unmapped`. Never similarity. Also the campaign
//! remainder: a campaign's day is its total minus the mapped ad sets of the same day, so a day is
//! never counted twice.

use std::collections::{BTreeSet, HashMap, HashSet};

use uuid::Uuid;
use wrapt_core::Date;

/// A campaign the rules may map to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub(crate) id: Uuid,
    /// `MC-12`.
    pub(crate) key: String,
    /// The lowercase slug.
    pub(crate) slug: String,
}

/// Who decided a mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum How {
    Utm,
    Naming,
}

impl How {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Utm => "utm",
            Self::Naming => "naming",
        }
    }
}

/// What the rules decided for an object without a manual mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Resolution {
    Mapped { campaign: Uuid, how: How },
    Ambiguous,
    Unmapped,
}

/// Characters that separate tokens in a name; a hyphen is part of a slug, so it is not one.
fn delimiter(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '|' | '/' | '\\' | ',' | ';' | ':' | '(' | ')' | '[' | ']' | '_' | '+' | '~' | '#'
        )
}

/// Whether `token` occurs in `text` as a whole token (delimiters or the ends around it).
fn has_token(text: &str, token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(at) = text[from..].find(token) {
        let start = from + at;
        let end = start + token.len();
        let before = text[..start].chars().next_back();
        let after = text[end..].chars().next();
        if before.is_none_or(delimiter) && after.is_none_or(delimiter) {
            return true;
        }
        from = start + text[start..].chars().next().map_or(1, char::len_utf8);
        if from >= text.len() {
            break;
        }
    }
    false
}

/// The campaign key at the start of `name` (`MC-12 Spring ...`), exactly.
fn starts_with_key(name: &str, key: &str) -> bool {
    name.strip_prefix(key).is_some_and(|rest| {
        rest.chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric() && c != '-')
    })
}

/// Decides the mapping of one object by the rules. `naming` is the naming-rule setting.
pub(crate) fn resolve(
    utm_values: &[String],
    name: &str,
    campaigns: &[Candidate],
    naming: bool,
) -> Resolution {
    let values: BTreeSet<String> = utm_values
        .iter()
        .map(|v| v.trim().to_lowercase())
        .filter(|v| !v.is_empty())
        .collect();
    let by_utm: BTreeSet<Uuid> = campaigns
        .iter()
        .filter(|c| values.contains(&c.slug))
        .map(|c| c.id)
        .collect();
    match by_utm.len() {
        1 => {
            return Resolution::Mapped {
                campaign: by_utm.into_iter().next().unwrap_or_default(),
                how: How::Utm,
            };
        }
        0 => {}
        _ => return Resolution::Ambiguous,
    }
    if !naming {
        return Resolution::Unmapped;
    }
    let lower = name.trim().to_lowercase();
    let by_name: BTreeSet<Uuid> = campaigns
        .iter()
        .filter(|c| {
            starts_with_key(name.trim(), &c.key)
                || starts_with_key(&lower, &c.key.to_lowercase())
                || has_token(&lower, &c.slug)
        })
        .map(|c| c.id)
        .collect();
    match by_name.len() {
        0 => Resolution::Unmapped,
        1 => Resolution::Mapped {
            campaign: by_name.into_iter().next().unwrap_or_default(),
            how: How::Naming,
        },
        _ => Resolution::Ambiguous,
    }
}

/// The kind of an object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Campaign,
    Adset,
}

impl Kind {
    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "campaign" => Some(Self::Campaign),
            "adset" => Some(Self::Adset),
            _ => None,
        }
    }
}

/// One object's current numbers on one day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Raw {
    pub(crate) object: Uuid,
    pub(crate) kind: Kind,
    pub(crate) parent: Option<Uuid>,
    pub(crate) date: Date,
    pub(crate) amount_minor: i64,
    pub(crate) currency: String,
}

/// What a mapped object-day is worth as spend: its campaign and amount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Effective {
    pub(crate) campaign: Uuid,
    pub(crate) amount_minor: i64,
    pub(crate) currency: String,
}

/// The spend each mapped object-day is worth, for the object-days in `wanted`. An ad set is
/// worth its own amount; a campaign is worth its total minus its mapped ad sets of the same day
/// (never below zero). An object that is not in `mapping` is worth nothing and is left out.
pub(crate) fn effective(
    raws: &[Raw],
    mapping: &HashMap<Uuid, Uuid>,
    wanted: &HashSet<(Uuid, Date)>,
) -> HashMap<(Uuid, Date), Effective> {
    let mut mapped_children: HashMap<(Uuid, Date), i64> = HashMap::new();
    for r in raws {
        if let (Kind::Adset, Some(parent), true) =
            (r.kind, r.parent, mapping.contains_key(&r.object))
        {
            let e = mapped_children.entry((parent, r.date)).or_default();
            *e = e.saturating_add(r.amount_minor);
        }
    }
    let mut out = HashMap::new();
    for r in raws {
        let key = (r.object, r.date);
        if !wanted.contains(&key) {
            continue;
        }
        let Some(campaign) = mapping.get(&r.object) else {
            continue;
        };
        let amount_minor = match r.kind {
            Kind::Adset => r.amount_minor,
            Kind::Campaign => r
                .amount_minor
                .saturating_sub(mapped_children.get(&key).copied().unwrap_or(0))
                .max(0),
        };
        out.insert(
            key,
            Effective {
                campaign: *campaign,
                amount_minor,
                currency: r.currency.clone(),
            },
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(n: u128, key: &str, slug: &str) -> Candidate {
        Candidate {
            id: Uuid::from_u128(n),
            key: key.to_owned(),
            slug: slug.to_owned(),
        }
    }

    fn campaigns() -> Vec<Candidate> {
        vec![
            c(1, "MC-1", "spring-launch"),
            c(2, "MC-12", "summer-sale"),
            c(3, "MC-2", "webinar-q4"),
        ]
    }

    fn utm(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn a_utm_value_equal_to_a_slug_maps_without_case() {
        assert_eq!(
            resolve(&utm(&["Spring-Launch"]), "anything", &campaigns(), false),
            Resolution::Mapped {
                campaign: Uuid::from_u128(1),
                how: How::Utm
            }
        );
    }

    #[test]
    fn two_different_matching_slugs_are_ambiguous_and_one_slug_twice_is_not() {
        assert_eq!(
            resolve(
                &utm(&["spring-launch", "summer-sale"]),
                "x",
                &campaigns(),
                true
            ),
            Resolution::Ambiguous
        );
        assert_eq!(
            resolve(
                &utm(&["spring-launch", "SPRING-LAUNCH"]),
                "x",
                &campaigns(),
                false
            ),
            Resolution::Mapped {
                campaign: Uuid::from_u128(1),
                how: How::Utm
            }
        );
    }

    #[test]
    fn similarity_never_maps() {
        for near in [
            "spring-launc",
            "springlaunch",
            "spring_launch",
            "spring-launches",
            "spring",
        ] {
            assert_eq!(
                resolve(&utm(&[near]), near, &campaigns(), true),
                Resolution::Unmapped,
                "{near}"
            );
        }
    }

    #[test]
    fn the_naming_rule_is_off_by_default_and_matches_exact_tokens_only() {
        let name = "MC-12 Summer push";
        assert_eq!(
            resolve(&[], name, &campaigns(), false),
            Resolution::Unmapped
        );
        assert_eq!(
            resolve(&[], name, &campaigns(), true),
            Resolution::Mapped {
                campaign: Uuid::from_u128(2),
                how: How::Naming
            }
        );
        // `MC-1` is not a prefix match of `MC-12`.
        assert_eq!(
            resolve(&[], "MC-123 other", &campaigns(), true),
            Resolution::Unmapped
        );
        assert_eq!(
            resolve(&[], "Meta | webinar-q4 | US", &campaigns(), true),
            Resolution::Mapped {
                campaign: Uuid::from_u128(3),
                how: How::Naming
            }
        );
        assert_eq!(
            resolve(&[], "Meta webinar-q45 US", &campaigns(), true),
            Resolution::Unmapped
        );
    }

    #[test]
    fn utm_beats_the_naming_rule() {
        assert_eq!(
            resolve(&utm(&["webinar-q4"]), "MC-12 Summer", &campaigns(), true),
            Resolution::Mapped {
                campaign: Uuid::from_u128(3),
                how: How::Utm
            }
        );
    }

    fn raw(object: u128, kind: Kind, parent: Option<u128>, amount: i64) -> Raw {
        Raw {
            object: Uuid::from_u128(object),
            kind,
            parent: parent.map(Uuid::from_u128),
            date: "2026-11-01".parse().unwrap(),
            amount_minor: amount,
            currency: "USD".to_owned(),
        }
    }

    #[test]
    fn a_campaign_is_its_total_minus_its_mapped_ad_sets_and_never_counted_twice() {
        let raws = vec![
            raw(10, Kind::Campaign, None, 1000),
            raw(11, Kind::Adset, Some(10), 300),
            raw(12, Kind::Adset, Some(10), 200),
        ];
        let day: Date = "2026-11-01".parse().unwrap();
        let mut mapping = HashMap::new();
        mapping.insert(Uuid::from_u128(10), Uuid::from_u128(1));
        mapping.insert(Uuid::from_u128(11), Uuid::from_u128(2));
        let wanted: HashSet<_> = [10, 11, 12]
            .iter()
            .map(|o| (Uuid::from_u128(*o), day))
            .collect();
        let e = effective(&raws, &mapping, &wanted);
        // Ad set 11 is mapped elsewhere; ad set 12 is not mapped, so it stays in the campaign.
        assert_eq!(e[&(Uuid::from_u128(11), day)].amount_minor, 300);
        assert_eq!(e[&(Uuid::from_u128(10), day)].amount_minor, 700);
        assert!(!e.contains_key(&(Uuid::from_u128(12), day)));
        // The unmapped ad set's 200 stays in its campaign: the whole 1000 is counted once.
        let total: i64 = e.values().map(|v| v.amount_minor).sum();
        assert_eq!(total, 1000);
    }
}
