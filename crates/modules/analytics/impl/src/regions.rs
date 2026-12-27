//! Region keys of a consent policy (ADR-0068): ISO 3166-1 country codes, `CC-SUB` subdivision
//! codes and the groups `EEA`, `UK` and `CH`, plus the expansion of groups to countries that the
//! ingestion snapshot carries.

use std::collections::BTreeMap;

use wrapt_analytics_api::ConsentMode;
use wrapt_core::FieldError;

/// The ISO 3166-1 alpha-2 codes.
const COUNTRIES: &str = "AD AE AF AG AI AL AM AO AQ AR AS AT AU AW AX AZ BA BB BD BE BF BG BH BI BJ \
BL BM BN BO BQ BR BS BT BV BW BY BZ CA CC CD CF CG CH CI CK CL CM CN CO CR CU CV CW CX CY CZ DE DJ \
DK DM DO DZ EC EE EG EH ER ES ET FI FJ FK FM FO FR GA GB GD GE GF GG GH GI GL GM GN GP GQ GR GS GT \
GU GW GY HK HM HN HR HT HU ID IE IL IM IN IO IQ IR IS IT JE JM JO JP KE KG KH KI KM KN KP KR KW KY \
KZ LA LB LC LI LK LR LS LT LU LV LY MA MC MD ME MF MG MH MK ML MM MN MO MP MQ MR MS MT MU MV MW MX \
MY MZ NA NC NE NF NG NI NL NO NP NR NU NZ OM PA PE PF PG PH PK PL PM PN PR PS PT PW PY QA RE RO RS \
RU RW SA SB SC SD SE SG SH SI SJ SK SL SM SN SO SR SS ST SV SX SY SZ TC TD TF TG TH TJ TK TL TM TN \
TO TR TT TV TW TZ UA UG UM US UY UZ VA VC VE VG VI VN VU WF WS YE YT ZA ZM ZW";

/// The EU-27 plus Iceland, Liechtenstein and Norway.
const EEA: [&str; 30] = [
    "AT", "BE", "BG", "HR", "CY", "CZ", "DK", "EE", "FI", "FR", "DE", "GR", "HU", "IE", "IT", "LV",
    "LT", "LU", "MT", "NL", "PL", "PT", "RO", "SK", "SI", "ES", "SE", "IS", "LI", "NO",
];

fn is_country(code: &str) -> bool {
    COUNTRIES.split(' ').any(|c| c == code)
}

/// How a key of a policy is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Default,
    Group,
    Country,
    Subdivision,
}

fn classify(key: &str) -> Option<Kind> {
    match key {
        "DEFAULT" => return Some(Kind::Default),
        "EEA" | "UK" | "CH" => return Some(Kind::Group),
        _ => {}
    }
    if let Some((country, sub)) = key.split_once('-') {
        let ok = is_country(country)
            && (1..=3).contains(&sub.len())
            && sub
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
        return ok.then_some(Kind::Subdivision);
    }
    is_country(key).then_some(Kind::Country)
}

fn pointer(key: &str) -> String {
    format!("/modes/{}", key.replace('~', "~0").replace('/', "~1"))
}

/// The default mode and the region entries of a policy, with keys upper-cased.
pub(crate) type Normalized = (ConsentMode, BTreeMap<String, ConsentMode>);

/// Validates and normalizes the body of a policy: keys are upper-cased; the `default` entry sets
/// the default mode (and must agree with `default_mode` when both are given).
pub(crate) fn normalize(
    default_mode: Option<ConsentMode>,
    modes: &BTreeMap<String, ConsentMode>,
) -> Result<Normalized, Vec<FieldError>> {
    let mut errors = Vec::new();
    let mut out = BTreeMap::new();
    let mut default = default_mode;
    for (raw, mode) in modes {
        let key = raw.trim().to_ascii_uppercase();
        match classify(&key) {
            None => errors.push(FieldError::new(
                pointer(raw),
                "invalid",
                "Use a country code, a CC-SUB subdivision code, EEA, UK, CH or default.",
            )),
            Some(Kind::Default) => match default {
                Some(existing) if existing != *mode => errors.push(FieldError::new(
                    pointer(raw),
                    "conflict",
                    "The default entry disagrees with default_mode.",
                )),
                _ => default = Some(*mode),
            },
            Some(_) => {
                if out.insert(key, *mode).is_some() {
                    errors.push(FieldError::new(
                        pointer(raw),
                        "duplicate",
                        "The key appears twice.",
                    ));
                }
            }
        }
    }
    if default.is_none() && errors.is_empty() {
        errors.push(FieldError::new(
            "/default_mode",
            "required",
            "Give default_mode or a default entry.",
        ));
    }
    match (default, errors.is_empty()) {
        (Some(default), true) => Ok((default, out)),
        _ => Err(errors),
    }
}

/// Expands the groups of a stored policy to countries: `EEA` to its 30 countries, `UK` to `GB`
/// and `CH` to `CH`. An explicit country entry wins over a group; subdivisions are kept.
pub(crate) fn expand(modes: &BTreeMap<String, ConsentMode>) -> BTreeMap<String, ConsentMode> {
    let mut out = BTreeMap::new();
    for (key, mode) in modes {
        match key.as_str() {
            "EEA" => {
                for country in EEA {
                    out.insert(country.to_owned(), *mode);
                }
            }
            "UK" => {
                out.insert("GB".to_owned(), *mode);
            }
            _ => {}
        }
    }
    // `CH` is both a country and a group; as a country entry it wins below like any other.
    for (key, mode) in modes {
        if !matches!(key.as_str(), "EEA" | "UK") {
            out.insert(key.clone(), *mode);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ConsentMode::{ConsentRequired, ExemptMeasurement, Full};

    fn map(entries: &[(&str, ConsentMode)]) -> BTreeMap<String, ConsentMode> {
        entries.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect()
    }

    #[test]
    fn keys_are_classified() {
        for key in ["DE", "GB", "EEA", "UK", "CH", "US-CA", "GB-ENG", "DEFAULT"] {
            assert!(classify(key).is_some(), "{key}");
        }
        for key in ["XX", "EU", "US-", "US-ABCD", "de", "", "1A", "ZZ-AB"] {
            assert!(classify(key).is_none(), "{key}");
        }
    }

    #[test]
    fn normalize_uppercases_and_takes_the_default_entry() {
        let (default, modes) = normalize(
            None,
            &map(&[("default", Full), ("de", ConsentRequired), ("US-ca", Full)]),
        )
        .unwrap();
        assert_eq!(default, Full);
        assert_eq!(modes, map(&[("DE", ConsentRequired), ("US-CA", Full)]));
        let errors = normalize(Some(Full), &map(&[("default", ConsentRequired)])).unwrap_err();
        assert_eq!(errors[0].pointer, "/modes/default");
        let errors = normalize(None, &map(&[("DE", Full)])).unwrap_err();
        assert_eq!(errors[0].pointer, "/default_mode");
        let errors = normalize(Some(Full), &map(&[("de", Full), ("DE", Full)])).unwrap_err();
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn groups_expand_and_explicit_countries_win() {
        let out = expand(&map(&[
            ("EEA", ConsentRequired),
            ("UK", ConsentRequired),
            ("CH", ConsentRequired),
            ("FR", ExemptMeasurement),
            ("US-CA", ConsentRequired),
        ]));
        assert_eq!(out["DE"], ConsentRequired);
        assert_eq!(out["NO"], ConsentRequired);
        assert_eq!(out["FR"], ExemptMeasurement);
        assert_eq!(out["GB"], ConsentRequired);
        assert_eq!(out["CH"], ConsentRequired);
        assert_eq!(out["US-CA"], ConsentRequired);
        assert!(!out.contains_key("EEA") && !out.contains_key("UK"));
        assert_eq!(out.len(), 30 + 1 + 1 + 1);
        let out = expand(&map(&[
            ("EEA", ConsentRequired),
            ("GB", Full),
            ("UK", ConsentRequired),
        ]));
        assert_eq!(out["GB"], Full, "an explicit GB entry beats the UK group");
    }
}
