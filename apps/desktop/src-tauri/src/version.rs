//! `/api/v1/version` body and the semver guard. No Tauri types.

use semver::Version;
use serde::Deserialize;

use crate::login::{LEGACY_REDIRECT_URI, REDIRECT_URI};

/// The JSON field of the version document that lists the desktop callbacks the server accepts
/// (ADR-0124 shim): an array of strings that contains `wrapt://auth` when the server accepts it.
pub const DESKTOP_CALLBACKS_FIELD: &str = "desktop_callbacks";

/// The public version document: these fields and nothing else. `desktop_callbacks` is optional,
/// an old server does not send it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionInfo {
    pub server_version: String,
    pub min_desktop_version: String,
    /// The callbacks the server accepts as `redirect_uri` (`desktop_callbacks`); empty when absent.
    #[serde(default)]
    pub desktop_callbacks: Vec<String>,
}

impl VersionInfo {
    /// The `redirect_uri` to send to this server: `wrapt://auth` when it says it accepts it,
    /// the legacy callback otherwise (an old server refuses `wrapt://auth`).
    #[must_use]
    pub fn redirect_uri(&self) -> &'static str {
        if self.desktop_callbacks.iter().any(|c| c == REDIRECT_URI) {
            REDIRECT_URI
        } else {
            LEGACY_REDIRECT_URI
        }
    }
}

/// The redirect for an instance whose version answer failed or is not known yet: the legacy one.
#[must_use]
pub fn redirect_uri_for<E>(answer: &Result<VersionInfo, E>) -> &'static str {
    answer
        .as_ref()
        .map_or(LEGACY_REDIRECT_URI, VersionInfo::redirect_uri)
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VersionError {
    #[error("the server's version answer is not what Wrapt sends")]
    Malformed,
    #[error(
        "update required: this server needs Wrapt Desktop {required} or newer (this is {current})"
    )]
    UpdateRequired { required: String, current: String },
}

/// Parses the response body.
///
/// # Errors
/// [`VersionError::Malformed`] for any other shape.
pub fn parse_body(body: &[u8]) -> Result<VersionInfo, VersionError> {
    serde_json::from_slice(body).map_err(|_| VersionError::Malformed)
}

/// `1` and `1.2` count as `1.0.0` and `1.2.0`.
fn parse_lenient(text: &str) -> Result<Version, VersionError> {
    let cut = text.find(['-', '+']).unwrap_or(text.len());
    let (core, suffix) = text.split_at(cut);
    let dots = core.matches('.').count();
    let padded = match dots {
        0 | 1 => format!("{core}{}{suffix}", ".0".repeat(2 - dots)),
        _ => text.to_owned(),
    };
    Version::parse(&padded).map_err(|_| VersionError::Malformed)
}

/// Whether version `current` is older than `required`.
///
/// # Errors
/// [`VersionError::Malformed`] when either is not a version.
pub fn is_below(current: &str, required: &str) -> Result<bool, VersionError> {
    Ok(parse_lenient(current)? < parse_lenient(required)?)
}

/// Refuses an instance whose minimum desktop version is above `shell_version`.
///
/// # Errors
/// [`VersionError::UpdateRequired`] or [`VersionError::Malformed`].
pub fn check(info: &VersionInfo, shell_version: &str) -> Result<(), VersionError> {
    if is_below(shell_version, &info.min_desktop_version)? {
        return Err(VersionError::UpdateRequired {
            required: info.min_desktop_version.clone(),
            current: shell_version.to_owned(),
        });
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_exactly_two_fields() {
        let v = parse_body(br#"{"server_version":"1.4.0","min_desktop_version":"0"}"#).unwrap();
        assert_eq!(v.server_version, "1.4.0");
        assert_eq!(v.min_desktop_version, "0");
    }

    #[test]
    fn refuses_other_shapes() {
        for bad in [
            &br#"{"server_version":"1","min_desktop_version":"0","extra":1}"#[..],
            br#"{"server_version":"1"}"#,
            br#"{"min_desktop_version":"0"}"#,
            br#"{"server_version":1,"min_desktop_version":"0"}"#,
            br#"[]"#,
            br#"null"#,
            b"",
            b"not json",
        ] {
            assert_eq!(parse_body(bad), Err(VersionError::Malformed));
        }
    }

    #[test]
    fn semver_compare_is_numeric() {
        assert!(is_below("0.3.0", "0.10.0").unwrap());
        assert!(!is_below("0.10.0", "0.3.0").unwrap());
        assert!(!is_below("1.2.3", "1.2.3").unwrap());
        assert!(is_below("1.2.3-beta.1", "1.2.3").unwrap());
    }

    #[test]
    fn short_versions_are_padded() {
        assert!(!is_below("0.1.0", "0").unwrap());
        assert!(is_below("1.1.0", "1.2").unwrap());
        assert!(!is_below("1.2.0", "1.2").unwrap());
        assert!(is_below("0.9.0", "1").unwrap());
    }

    #[test]
    fn garbage_versions_are_errors() {
        assert_eq!(is_below("x", "0"), Err(VersionError::Malformed));
        assert_eq!(is_below("1.0.0", ""), Err(VersionError::Malformed));
        assert_eq!(is_below("1.0.0", "1.x"), Err(VersionError::Malformed));
    }

    #[test]
    fn check_passes_with_the_default_minimum() {
        let v = VersionInfo {
            server_version: "1.0.0".into(),
            min_desktop_version: "0".into(),
            desktop_callbacks: Vec::new(),
        };
        assert_eq!(check(&v, "0.1.0"), Ok(()));
    }

    #[test]
    fn check_requires_update_when_below_minimum() {
        let v = VersionInfo {
            server_version: "1.0.0".into(),
            min_desktop_version: "0.10.0".into(),
            desktop_callbacks: Vec::new(),
        };
        assert_eq!(
            check(&v, "0.3.0"),
            Err(VersionError::UpdateRequired {
                required: "0.10.0".into(),
                current: "0.3.0".into()
            })
        );
        assert_eq!(check(&v, "0.10.0"), Ok(()));
    }

    #[test]
    fn new_server_accepts_the_wrapt_callback() {
        let v = parse_body(
            br#"{"server_version":"1.5.0","min_desktop_version":"0","desktop_callbacks":["wrapt://auth","workplace://auth"]}"#,
        )
        .unwrap();
        assert_eq!(v.redirect_uri(), "wrapt://auth");
        assert_eq!(redirect_uri_for::<VersionError>(&Ok(v)), "wrapt://auth");
    }

    #[test]
    fn old_server_has_no_field_and_gets_the_legacy_callback() {
        let v = parse_body(br#"{"server_version":"1.4.0","min_desktop_version":"0"}"#).unwrap();
        assert!(v.desktop_callbacks.is_empty());
        assert_eq!(v.redirect_uri(), "workplace://auth"); // legacy (ADR-0124): removed in WR3
    }

    #[test]
    fn a_list_without_the_wrapt_callback_gets_the_legacy_callback() {
        let v = parse_body(
            br#"{"server_version":"1","min_desktop_version":"0","desktop_callbacks":["workplace://auth"]}"#,
        )
        .unwrap();
        assert_eq!(v.redirect_uri(), "workplace://auth"); // legacy (ADR-0124): removed in WR3
    }

    #[test]
    fn a_failed_request_gets_the_legacy_callback() {
        let failed: Result<VersionInfo, VersionError> = Err(VersionError::Malformed);
        assert_eq!(redirect_uri_for(&failed), "workplace://auth"); // legacy (ADR-0124): removed in WR3
    }

    #[test]
    fn the_callbacks_field_must_be_an_array_of_strings() {
        assert_eq!(
            parse_body(
                br#"{"server_version":"1","min_desktop_version":"0","desktop_callbacks":"wrapt://auth"}"#
            ),
            Err(VersionError::Malformed)
        );
        assert_eq!(DESKTOP_CALLBACKS_FIELD, "desktop_callbacks");
    }
}
