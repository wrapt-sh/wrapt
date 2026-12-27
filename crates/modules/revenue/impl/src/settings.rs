//! Runtime settings (plan D2, module author guide section 11). `revenue.enabled` is the kill
//! switch; the rest are admin-only configuration with the plan's defaults.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use wrapt_core::FieldError;
use wrapt_jobs::cron::CronSchedule;
use wrapt_settings::{Gate, SettingKey, SettingSpec, SettingValue};

/// Client-visible kill switch, on by default and enforced first by every service operation. Off:
/// services answer `Disabled` (503), jobs return `Ok(())` and do nothing, the delivery handler
/// answers `Ignored("revenue_disabled")`.
pub const ENABLED: SettingKey<Gate> = SettingKey::new("revenue.enabled", Gate::on);
/// The reporting time zone of every source (PRD-09 O3); an IANA name.
pub const REPORTING_TIMEZONE: SettingKey<String> =
    SettingKey::new("revenue.reporting_timezone", || "Europe/London".to_owned());
/// The hours, in the reporting time zone, when the faster build cadence applies (`HH:MM-HH:MM`).
pub const BUSINESS_HOURS: SettingKey<BusinessHours> =
    SettingKey::new("revenue.business_hours", || {
        BusinessHours("08:00-20:00".to_owned())
    });
/// Minutes between builds inside business hours (PRD-09 O4 a).
pub const BUILD_INTERVAL_BUSINESS_MIN: SettingKey<u32> =
    SettingKey::new("revenue.build_interval_business_min", || 30);
/// Minutes between builds outside business hours.
pub const BUILD_INTERVAL_OTHER_MIN: SettingKey<u32> =
    SettingKey::new("revenue.build_interval_other_min", || 60);
/// The nightly full build, a five-field cron pattern in UTC.
pub const NIGHTLY_CRON: SettingKey<String> =
    SettingKey::new("revenue.nightly_cron", || "0 2 * * *".to_owned());
/// Days within which a new movement is `recorded` (alerting); older ones are `restated`
/// (REV-FR-29).
pub const RECORDED_WINDOW_DAYS: SettingKey<u32> =
    SettingKey::new("revenue.recorded_window_days", || 7);
/// Share of re-fetched objects that differ before the nightly sweep raises `sync.failed`, in
/// basis points (the plan's ratio 0.005 is 50). Integer because settings carry no floats.
pub const DRIFT_ALERT_BP: SettingKey<u32> = SettingKey::new("revenue.drift_alert_bp", || 50);
/// Minutes without a webhook before `sync.failed` is raised for webhook failures.
pub const WEBHOOK_FAILURE_ALERT_MIN: SettingKey<u32> =
    SettingKey::new("revenue.webhook_failure_alert_min", || 15);
/// The contraction, in minor units (negative), carried in `movement.recorded` for the CRM rule
/// L-8.
pub const L8_THRESHOLD_CENTS: SettingKey<i64> =
    SettingKey::new("revenue.l8_threshold_cents", || -20_000);
/// Years the raw archive is kept (PRD-09 O8).
pub const ARCHIVE_RETENTION_YEARS: SettingKey<u32> =
    SettingKey::new("revenue.archive_retention_years", || 10);

/// The Analytics namespace of the revenue metric drafts the after-publish step creates. Empty (the
/// default): the step creates nothing. A company sets its own namespace to get the drafts of
/// `metrics/revenue.yaml` there.
pub const METRICS_NAMESPACE: SettingKey<String> =
    SettingKey::new("revenue.metrics_namespace", String::new);

/// `HH:MM-HH:MM`, start before end, 24-hour clock. The en dash of prose is accepted and stored
/// as a hyphen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct BusinessHours(pub String);

impl BusinessHours {
    /// The start and end as minutes after midnight; `None` for a malformed value.
    #[must_use]
    pub fn minutes(&self) -> Option<(u32, u32)> {
        let (a, b) = self.0.split_once('-')?;
        let (a, b) = (clock(a)?, clock(b)?);
        (a < b).then_some((a, b))
    }
}

fn clock(text: &str) -> Option<u32> {
    let (h, m) = text.split_once(':')?;
    if h.len() != 2 || m.len() != 2 {
        return None;
    }
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

impl SettingValue for BusinessHours {
    fn check(&self) -> Result<(), Vec<FieldError>> {
        if self.minutes().is_some() {
            Ok(())
        } else {
            Err(vec![FieldError::new(
                "",
                "invalid_business_hours",
                "Business hours are two 24-hour times in order, such as 08:00-20:00.",
            )])
        }
    }

    fn normalize(&mut self) {
        self.0 = self
            .0
            .trim()
            .replace(['\u{2013}', '\u{2014}'], "-")
            .replace(' ', "");
    }
}

fn out_of_range(min: u32, max: u32) -> Vec<FieldError> {
    vec![FieldError::new(
        "/value",
        "out_of_range",
        format!("The value must be between {min} and {max}."),
    )]
}

fn minutes(value: &u32) -> Result<(), Vec<FieldError>> {
    if (1..=1440).contains(value) {
        Ok(())
    } else {
        Err(out_of_range(1, 1440))
    }
}

fn window_days(value: &u32) -> Result<(), Vec<FieldError>> {
    if (1..=90).contains(value) {
        Ok(())
    } else {
        Err(out_of_range(1, 90))
    }
}

fn basis_points(value: &u32) -> Result<(), Vec<FieldError>> {
    if (1..=10_000).contains(value) {
        Ok(())
    } else {
        Err(out_of_range(1, 10_000))
    }
}

fn metrics_namespace(value: &String) -> Result<(), Vec<FieldError>> {
    if value.trim() == value && value.chars().count() <= 100 && !value.chars().any(char::is_control)
    {
        Ok(())
    } else {
        Err(vec![FieldError::new(
            "/value",
            "invalid_namespace",
            "A namespace is empty or up to 100 characters without spaces at the ends.",
        )])
    }
}

fn years(value: &u32) -> Result<(), Vec<FieldError>> {
    if (1..=50).contains(value) {
        Ok(())
    } else {
        Err(out_of_range(1, 50))
    }
}

fn negative(value: &i64) -> Result<(), Vec<FieldError>> {
    if *value < 0 {
        Ok(())
    } else {
        Err(vec![FieldError::new(
            "/value",
            "must_be_negative",
            "A contraction threshold is a negative amount in minor units.",
        )])
    }
}

fn timezone(value: &str) -> Result<(), Vec<FieldError>> {
    jiff::tz::TimeZone::get(value).map(|_| ()).map_err(|_| {
        vec![FieldError::new(
            "/value",
            "unknown_timezone",
            "The value must be an IANA time zone name such as Europe/London.",
        )]
    })
}

fn cron(value: &str) -> Result<(), Vec<FieldError>> {
    CronSchedule::parse(value, "UTC").map(|_| ()).map_err(|e| {
        vec![FieldError::new(
            "/value",
            "invalid_cron",
            format!("The value must be a five-field cron pattern: {e}"),
        )]
    })
}

/// Runtime settings registered by the root-owned Revenue adapter.
#[must_use]
pub fn settings() -> Vec<SettingSpec> {
    vec![
        ENABLED
            .spec()
            .admin_only(false)
            .description("Kill switch for the Revenue module")
            .build(),
        REPORTING_TIMEZONE
            .spec()
            .description("Time zone in which revenue days, weeks and months are cut")
            .validate(|v| timezone(v))
            .build(),
        BUSINESS_HOURS
            .spec()
            .description("Hours (reporting time zone) of the faster build cadence, HH:MM-HH:MM")
            .build(),
        BUILD_INTERVAL_BUSINESS_MIN
            .spec()
            .description("Minutes between builds inside business hours")
            .validate(minutes)
            .build(),
        BUILD_INTERVAL_OTHER_MIN
            .spec()
            .description("Minutes between builds outside business hours")
            .validate(minutes)
            .build(),
        NIGHTLY_CRON
            .spec()
            .description("Five-field cron pattern (UTC) of the nightly full build with every test")
            .validate(|v| cron(v))
            .build(),
        RECORDED_WINDOW_DAYS
            .spec()
            .description("Days within which a new movement is announced as recorded, not restated")
            .validate(window_days)
            .build(),
        DRIFT_ALERT_BP
            .spec()
            .description("Basis points of re-fetched Stripe objects that may differ before the nightly sweep alerts")
            .validate(basis_points)
            .build(),
        WEBHOOK_FAILURE_ALERT_MIN
            .spec()
            .description("Minutes of failing webhooks before an admin is alerted")
            .validate(minutes)
            .build(),
        L8_THRESHOLD_CENTS
            .spec()
            .description("Contraction (negative, minor units) that the CRM rule L-8 follows up")
            .validate(negative)
            .build(),
        METRICS_NAMESPACE
            .spec()
            .description("Analytics namespace of the revenue metric drafts created after a publish; empty creates none")
            .validate(metrics_namespace)
            .build(),
        ARCHIVE_RETENTION_YEARS
            .spec()
            .description("Years the raw Stripe archive is kept")
            .validate(years)
            .build(),
    ]
}
