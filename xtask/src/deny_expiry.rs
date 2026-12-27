//! `xtask deny-expiry`: every `advisories.ignore` entry of the repository's `deny.toml` files must end its reason with
//! `expires YYYY-MM-DD` and that date must not be past (ADR-0010, ADR-0018).

use jiff::civil::Date;

/// Findings of one check.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Entries that fail the check.
    pub errors: Vec<String>,
    /// Entries that expire soon.
    pub warnings: Vec<String>,
}

/// Days before expiry from which an entry is reported as a warning.
const WARN_DAYS: i64 = 14;

const MARKER: &str = "expires ";

/// Check the ignore list of `deny_toml` as of `today`.
///
/// # Errors
/// Fails when the text is not valid TOML.
pub fn check(deny_toml: &str, today: Date) -> anyhow::Result<Report> {
    let doc: toml::Table = deny_toml.parse()?;
    let mut report = Report::default();
    let ignores = doc
        .get("advisories")
        .and_then(|a| a.get("ignore"))
        .and_then(toml::Value::as_array);
    for entry in ignores.into_iter().flatten() {
        let id = entry
            .as_str()
            .or_else(|| entry.get("id").and_then(toml::Value::as_str))
            .unwrap_or("<no id>");
        let reason = entry.get("reason").and_then(toml::Value::as_str);
        let Some(reason) = reason else {
            report
                .errors
                .push(format!("{id}: no reason; end it with `{MARKER}YYYY-MM-DD`"));
            continue;
        };
        let Some(at) = reason.trim_end().rfind(MARKER) else {
            report.errors.push(format!(
                "{id}: the reason must end with `{MARKER}YYYY-MM-DD`"
            ));
            continue;
        };
        let text = &reason.trim_end()[at + MARKER.len()..];
        let date = (text.len() == 10)
            .then(|| text.parse::<Date>().ok())
            .flatten();
        let Some(date) = date else {
            report.errors.push(format!(
                "{id}: `{MARKER}{text}` is not a valid `{MARKER}YYYY-MM-DD` at the end of the reason"
            ));
            continue;
        };
        let days = (date - today).get_days();
        if days < 0 {
            report.errors.push(format!(
                "{id}: expired on {date}; fix the dependency or renew the exception with a review"
            ));
        } else if i64::from(days) <= WARN_DAYS {
            report
                .warnings
                .push(format!("{id}: expires on {date} (in {days} days)"));
        }
    }
    Ok(report)
}

/// The `deny.toml` files checked from the repository root.
pub const FILES: [&str; 2] = ["deny.toml", "apps/desktop/src-tauri/deny.toml"];

/// Check every file of `paths` as of `today`; messages carry the file path. A file that cannot be
/// read or parsed is an error.
#[must_use]
pub fn check_files(paths: &[std::path::PathBuf], today: Date) -> Report {
    let mut all = Report::default();
    for path in paths {
        let shown = path.display();
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => {
                all.errors.push(format!("{shown}: cannot read: {e}"));
                continue;
            }
        };
        match check(&text, today) {
            Ok(r) => {
                all.errors
                    .extend(r.errors.into_iter().map(|m| format!("{shown}: {m}")));
                all.warnings
                    .extend(r.warnings.into_iter().map(|m| format!("{shown}: {m}")));
            }
            Err(e) => all.errors.push(format!("{shown}: not valid TOML: {e}")),
        }
    }
    all
}

/// Check the files of [`FILES`] in the current directory (the repository root) as of today (UTC).
///
/// # Errors
/// Fails when the wall clock cannot be read.
pub fn run() -> anyhow::Result<i32> {
    // A repository lint reads the wall clock directly; the Clock rule (ADR-0001) is for services.
    #[allow(clippy::disallowed_methods)]
    let now = jiff::Timestamp::try_from(std::time::SystemTime::now())?;
    let today = now.to_zoned(jiff::tz::TimeZone::UTC).date();
    let paths: Vec<_> = FILES.iter().map(std::path::PathBuf::from).collect();
    let report = check_files(&paths, today);
    for w in &report.warnings {
        eprintln!("warning: advisory ignore {w}");
    }
    for e in &report.errors {
        eprintln!("error: advisory ignore {e}");
    }
    Ok(i32::from(!report.errors.is_empty()))
}
