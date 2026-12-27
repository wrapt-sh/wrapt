//! Runtime gate and import rules (plan D6; module author guide §11). Retention windows are the
//! privacy sweeper's (ADR-0019): admins change them through the retention overrides (CC3 D9).

use wrapt_core::FieldError;
use wrapt_core::principal::{Principal, ProjectSet};
use wrapt_meetings_api::MeetingsError;

use crate::rules::{KeywordAction, KeywordRule};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use wrapt_settings::{Gate, SettingKey, SettingSpec, SettingValue, Settings};

/// Client-visible kill switch, on by default and enforced first by every service operation.
pub const ENABLED: SettingKey<Gate> = SettingKey::new("meetings.enabled", Gate::on);
/// Words in a meeting title or description that mark it as not to be recorded.
pub const OPT_OUT_MARKERS: SettingKey<Markers> =
    SettingKey::new("meetings.rules.opt_out_markers", Markers::default_markers);
/// What a marker does: import the meeting as `private`, or `skip` it.
pub const OPT_OUT_ACTION: SettingKey<String> =
    SettingKey::new("meetings.rules.opt_out_action", || "private".to_owned());
/// Keywords in a meeting title or description that make it private or stop its import (MTG-FR-13
/// step 5; ADR-0045 section 3).
pub const KEYWORDS: SettingKey<Keywords> =
    SettingKey::new("meetings.rules.keywords", Keywords::default_keywords);
/// Whether notes of meetings organised outside the company are imported.
pub const IMPORT_HOSTED_BY_OTHERS: SettingKey<bool> =
    SettingKey::new("meetings.rules.import_hosted_by_others", || true);
/// The largest native video recording that is fetched, in bytes (CC1b D9).
pub const RECORDINGS_MAX_BYTES: SettingKey<i64> =
    SettingKey::new("meetings.recordings.max_bytes", || 20 * 1024 * 1024 * 1024);
/// Days an unmatched recording's metadata is kept before it is deleted (CC1b D3, D8).
pub const RECORDINGS_UNMATCHED_DAYS: SettingKey<u32> =
    SettingKey::new("meetings.recordings.unmatched_days", || 7);

/// The most markers a list may hold.
const MAX_MARKERS: usize = 20;
/// The longest marker, in characters.
const MAX_MARKER_LEN: usize = 80;

/// A list of opt-out markers, trimmed and de-duplicated on save. Matching ignores case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct Markers(pub Vec<String>);

impl Markers {
    fn default_markers() -> Self {
        Self(vec!["[no-record]".to_owned(), "#norecord".to_owned()])
    }
}

impl SettingValue for Markers {
    fn normalize(&mut self) {
        let mut seen = Vec::<String>::new();
        for marker in self.0.drain(..) {
            let marker = marker.trim().to_owned();
            if !marker.is_empty() && !seen.iter().any(|m| m.eq_ignore_ascii_case(&marker)) {
                seen.push(marker);
            }
        }
        self.0 = seen;
    }

    fn check(&self) -> Result<(), Vec<FieldError>> {
        if self.0.len() > MAX_MARKERS {
            return Err(vec![FieldError::new(
                "/value",
                "too_many",
                format!("At most {MAX_MARKERS} markers."),
            )]);
        }
        if self.0.iter().any(|m| m.chars().count() > MAX_MARKER_LEN) {
            return Err(vec![FieldError::new(
                "/value",
                "too_long",
                format!("A marker has at most {MAX_MARKER_LEN} characters."),
            )]);
        }
        Ok(())
    }
}

/// The most keyword rules a list may hold.
const MAX_KEYWORDS: usize = 50;

/// The keyword rules of step 5: `[{keyword, action}]`, trimmed and de-duplicated on save (the
/// first entry for a word wins). Matching is whole-word and ignores case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct Keywords(pub Vec<KeywordRule>);

impl Keywords {
    fn default_keywords() -> Self {
        Self(
            ["HR", "Interview", "Performance", "Salary"]
                .into_iter()
                .map(|k| KeywordRule {
                    keyword: k.to_owned(),
                    action: KeywordAction::Private,
                })
                .collect(),
        )
    }
}

impl SettingValue for Keywords {
    fn normalize(&mut self) {
        let mut seen = Vec::<KeywordRule>::new();
        for mut rule in self.0.drain(..) {
            rule.keyword = rule.keyword.trim().to_owned();
            if !rule.keyword.is_empty()
                && !seen
                    .iter()
                    .any(|r| r.keyword.eq_ignore_ascii_case(&rule.keyword))
            {
                seen.push(rule);
            }
        }
        self.0 = seen;
    }

    fn check(&self) -> Result<(), Vec<FieldError>> {
        if self.0.len() > MAX_KEYWORDS {
            return Err(vec![FieldError::new(
                "/value",
                "too_many",
                format!("At most {MAX_KEYWORDS} keywords."),
            )]);
        }
        if self
            .0
            .iter()
            .any(|r| r.keyword.chars().count() > MAX_MARKER_LEN)
        {
            return Err(vec![FieldError::new(
                "/value",
                "too_long",
                format!("A keyword has at most {MAX_MARKER_LEN} characters."),
            )]);
        }
        Ok(())
    }
}

#[allow(clippy::ptr_arg)] // the validator type is `fn(&String)`
fn opt_out_action(value: &String) -> Result<(), Vec<FieldError>> {
    if matches!(value.as_str(), "private" | "skip") {
        Ok(())
    } else {
        Err(vec![FieldError::new(
            "/value",
            "invalid_value",
            "The opt-out action must be private or skip.",
        )])
    }
}

fn recording_bytes(value: &i64) -> Result<(), Vec<FieldError>> {
    if (1..=1024 * 1024 * 1024 * 1024).contains(value) {
        Ok(())
    } else {
        Err(vec![FieldError::new(
            "/value",
            "out_of_range",
            "The limit must be between 1 byte and 1 TiB.",
        )])
    }
}

fn unmatched_days(value: &u32) -> Result<(), Vec<FieldError>> {
    if (1..=90).contains(value) {
        Ok(())
    } else {
        Err(vec![FieldError::new(
            "/value",
            "out_of_range",
            "Keep unmatched recordings between 1 and 90 days.",
        )])
    }
}

/// Runtime settings registered by the root-owned Meetings adapter.
#[must_use]
pub fn settings() -> Vec<SettingSpec> {
    vec![
        ENABLED
            .spec()
            .admin_only(false)
            .description("Kill switch for the Meetings module")
            .build(),
        OPT_OUT_MARKERS
            .spec()
            .description(
                "Words in a meeting title or description that stop it being recorded in the open",
            )
            .build(),
        OPT_OUT_ACTION
            .spec()
            .description(
                "What an opt-out marker does: private (import as a private meeting) or skip",
            )
            .validate(opt_out_action)
            .build(),
        KEYWORDS
            .spec()
            .description(
                "Words in a meeting title or description that make it private or stop it being \
                 imported, matched as whole words (keyword and private or skip)",
            )
            .build(),
        IMPORT_HOSTED_BY_OTHERS
            .spec()
            .description("Import notes of meetings organised outside the company")
            .build(),
        RECORDINGS_MAX_BYTES
            .spec()
            .description("The largest native video recording that is fetched, in bytes")
            .validate(recording_bytes)
            .build(),
        RECORDINGS_UNMATCHED_DAYS
            .spec()
            .description("Days the metadata of a recording with no meeting is kept")
            .validate(unmatched_days)
            .build(),
    ]
}

/// The kill switch check every service operation and job runs first, then the project gate
/// (ADR-0112): a caller whose every project has Meetings switched off (a `prj:` token or a bound
/// agent has exactly one) gets `404 project.module_disabled`. A caller with other projects goes on:
/// the predicate hides the disabled project's meetings and a `project` parameter naming it fails.
///
/// # Errors
/// [`MeetingsError::Disabled`] when `meetings.enabled` is off for the principal,
/// [`MeetingsError::ProjectModuleDisabled`] when Meetings is off in all their projects.
pub fn ensure_enabled(settings: &Settings, principal: &Principal) -> Result<(), MeetingsError> {
    if !settings.is_on(&ENABLED, principal) {
        return Err(MeetingsError::Disabled);
    }
    if let ProjectSet::List(ids) = &principal.projects
        && !ids.is_empty()
        && ids.iter().all(|id| {
            principal
                .modules_off
                .iter()
                .any(|o| o.project == *id && o.module == wrapt_meetings_api::MODULE)
        })
    {
        return Err(MeetingsError::ProjectModuleDisabled);
    }
    Ok(())
}
