//! The web kill switch (module author guide §11, plan DT5 D1): `web.enabled`, checked first by
//! every service method and by the module's jobs; and the buying-signal rules (DT5c D10,
//! WEB-FR-40): `web.buying_signal_rules`, administrators only.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use wrapt_core::FieldError;
use wrapt_settings::{Gate, SettingKey, SettingSpec, SettingValue};

/// Client-visible kill switch, on by default.
pub const ENABLED: SettingKey<Gate> = SettingKey::new("web.enabled", Gate::on);
/// Admin-only thresholds of the buying-signal job (WEB-FR-40: "thresholds live in Web").
pub const BUYING_SIGNAL_RULES: SettingKey<BuyingSignalRules> =
    SettingKey::new("web.buying_signal_rules", BuyingSignalRules::default);

/// The most intent paths a rule set has (the analytics read takes at most 20 patterns).
const MAX_PATHS: usize = 20;
/// The longest path pattern, in characters.
const MAX_PATH_LEN: usize = 200;

/// What makes a company's visit a buying signal (WEB-FR-40).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BuyingSignalRules {
    /// Page patterns that show intent: exact (`/pricing`) or a prefix (`/docs/*`).
    #[serde(default = "default_intent_paths")]
    pub intent_paths: Vec<String>,
    /// People on intent pages that make the `intent_pages` rule match.
    #[serde(default = "default_min_people")]
    pub min_people: u32,
    /// The window, in days.
    #[serde(default = "default_window_days")]
    pub window_days: u32,
    /// The pricing page.
    #[serde(default = "default_pricing_path")]
    pub pricing_path: String,
    /// Views of the pricing page that make the `pricing_views` rule match.
    #[serde(default = "default_min_pricing_views")]
    pub min_pricing_views: u32,
    /// Hours before the same company can signal again on the same property.
    #[serde(default = "default_debounce_hours")]
    pub debounce_hours: u32,
}

fn default_intent_paths() -> Vec<String> {
    ["/pricing", "/security", "/docs/*", "/pilot"]
        .map(str::to_owned)
        .to_vec()
}
const fn default_min_people() -> u32 {
    2
}
const fn default_window_days() -> u32 {
    7
}
fn default_pricing_path() -> String {
    "/pricing".to_owned()
}
const fn default_min_pricing_views() -> u32 {
    3
}
const fn default_debounce_hours() -> u32 {
    24
}

impl Default for BuyingSignalRules {
    fn default() -> Self {
        Self {
            intent_paths: default_intent_paths(),
            min_people: default_min_people(),
            window_days: default_window_days(),
            pricing_path: default_pricing_path(),
            min_pricing_views: default_min_pricing_views(),
            debounce_hours: default_debounce_hours(),
        }
    }
}

fn path_ok(pattern: &str) -> bool {
    let body = pattern.strip_suffix('*').unwrap_or(pattern);
    pattern.starts_with('/')
        && !body.contains('*')
        && pattern.chars().count() <= MAX_PATH_LEN
        && !pattern
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '?' || c == '#')
}

fn out_of_range(pointer: &str, message: &str) -> FieldError {
    FieldError::new(pointer, "out_of_range", message)
}

impl SettingValue for BuyingSignalRules {
    fn normalize(&mut self) {
        let mut seen = Vec::<String>::new();
        for path in self.intent_paths.drain(..) {
            let path = path.trim().to_owned();
            if !path.is_empty() && !seen.contains(&path) {
                seen.push(path);
            }
        }
        self.intent_paths = seen;
        self.pricing_path = self.pricing_path.trim().to_owned();
    }

    fn check(&self) -> Result<(), Vec<FieldError>> {
        let mut errors = Vec::new();
        if self.intent_paths.is_empty() || self.intent_paths.len() > MAX_PATHS {
            errors.push(FieldError::new(
                "/value/intent_paths",
                "invalid_length",
                format!("Give 1 to {MAX_PATHS} intent paths."),
            ));
        }
        for (i, p) in self.intent_paths.iter().enumerate() {
            if !path_ok(p) {
                errors.push(FieldError::new(
                    format!("/value/intent_paths/{i}"),
                    "invalid_path",
                    "A path starts with `/` and may end with one `*` (a prefix).",
                ));
            }
        }
        if !path_ok(&self.pricing_path) || self.pricing_path.ends_with('*') {
            errors.push(FieldError::new(
                "/value/pricing_path",
                "invalid_path",
                "The pricing path is one exact path that starts with `/`.",
            ));
        }
        if !(1..=1000).contains(&self.min_people) {
            errors.push(out_of_range("/value/min_people", "Use 1 to 1000 people."));
        }
        if !(1..=90).contains(&self.window_days) {
            errors.push(out_of_range("/value/window_days", "Use 1 to 90 days."));
        }
        if !(1..=10_000).contains(&self.min_pricing_views) {
            errors.push(out_of_range(
                "/value/min_pricing_views",
                "Use 1 to 10000 views.",
            ));
        }
        if !(1..=720).contains(&self.debounce_hours) {
            errors.push(out_of_range("/value/debounce_hours", "Use 1 to 720 hours."));
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

/// Runtime settings registered by the root-owned web adapter.
#[must_use]
pub fn settings() -> Vec<SettingSpec> {
    vec![
        ENABLED
            .spec()
            .admin_only(false)
            .description("Kill switch for the web analytics module")
            .build(),
        BUYING_SIGNAL_RULES
            .spec()
            .description(
                "Which company visits are buying signals: intent pages, the pricing page, the \
                 window and the debounce",
            )
            .build(),
    ]
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_web_fr_40_and_valid() {
        let d = BuyingSignalRules::default();
        assert_eq!(
            d.intent_paths,
            ["/pricing", "/security", "/docs/*", "/pilot"]
        );
        assert_eq!(
            (
                d.min_people,
                d.window_days,
                d.min_pricing_views,
                d.debounce_hours
            ),
            (2, 7, 3, 24)
        );
        assert_eq!(d.pricing_path, "/pricing");
        assert!(d.check().is_ok());
    }

    fn pointers(r: &BuyingSignalRules) -> Vec<String> {
        r.check()
            .unwrap_err()
            .into_iter()
            .map(|e| e.pointer.clone())
            .collect()
    }

    #[test]
    fn bad_values_name_their_field() {
        let r = BuyingSignalRules {
            intent_paths: vec!["pricing".into(), "/a*b".into(), "/ok/*".into()],
            min_people: 0,
            window_days: 91,
            min_pricing_views: 0,
            debounce_hours: 721,
            pricing_path: "/docs/*".into(),
        };
        assert_eq!(
            pointers(&r),
            [
                "/value/intent_paths/0",
                "/value/intent_paths/1",
                "/value/pricing_path",
                "/value/min_people",
                "/value/window_days",
                "/value/min_pricing_views",
                "/value/debounce_hours",
            ]
        );
        let mut none = BuyingSignalRules::default();
        none.intent_paths.clear();
        assert_eq!(pointers(&none), ["/value/intent_paths"]);
        let many = BuyingSignalRules {
            intent_paths: (0..21).map(|i| format!("/p{i}")).collect(),
            ..BuyingSignalRules::default()
        };
        assert_eq!(pointers(&many), ["/value/intent_paths"]);
    }

    #[test]
    fn normalize_trims_and_removes_duplicates_and_missing_fields_default() {
        let mut r: BuyingSignalRules = serde_json::from_value(serde_json::json!({
            "intent_paths": [" /pricing ", "/pricing", "", "/docs/*"],
            "min_people": 3
        }))
        .unwrap();
        r.normalize();
        assert_eq!(r.intent_paths, ["/pricing", "/docs/*"]);
        assert_eq!((r.min_people, r.window_days), (3, 7));
        assert!(
            serde_json::from_value::<BuyingSignalRules>(serde_json::json!({"nope": 1})).is_err()
        );
    }
}
