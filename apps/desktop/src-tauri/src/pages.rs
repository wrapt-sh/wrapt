//! The local pages of `shell-ui` and the fixed notices they can show. No Tauri types.
//!
//! A page is addressed by a relative URL (`error.html?code=...`). The pages show text from a fixed
//! table keyed by `code`; they never put a value from a remote page into the DOM as markup.

use url::form_urlencoded::Serializer;

use crate::origin::Origin;

/// A short, fixed reason shown on `error.html`. Never carries a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    InvalidLink,
    UnknownSignIn,
    ExpiredSignIn,
    SignInFailed,
    SignInIncomplete,
    Keychain,
    Unreachable,
    BadVersionAnswer,
    NoWindow,
    OpenFailed,
    SignOutFailed,
}

impl Notice {
    /// The code `shell.js` maps to a message.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidLink => "invalid_link",
            Self::UnknownSignIn => "unknown_sign_in",
            Self::ExpiredSignIn => "expired_sign_in",
            Self::SignInFailed => "sign_in_failed",
            Self::SignInIncomplete => "sign_in_incomplete",
            Self::Keychain => "keychain",
            Self::Unreachable => "unreachable",
            Self::BadVersionAnswer => "bad_version_answer",
            Self::NoWindow => "no_window",
            Self::OpenFailed => "open_failed",
            Self::SignOutFailed => "sign_out_failed",
        }
    }
}

/// A page the shell shows in the local `main` window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Page {
    /// The instance picker.
    Picker,
    /// "Welcome to Wrapt": the setup screens of the web app, bundled into this one (ADR-0130
    /// section 3). Shown at launch with no instance; a setup that runs goes on there.
    Start,
    /// The join form; `origin` prefilled from a `wrapt://` link to an unknown host.
    Join { origin: Option<Origin> },
    /// The instance could not be reached.
    Offline { name: String },
    /// A notice.
    Notice(Notice),
    /// The shell is older than the instance's `min_desktop_version`; nothing is loaded.
    UpdateRequired { required: String, current: String },
    /// The local server is starting; the page follows its state.
    Starting,
    /// The local server could not start; the page says why from its state.
    ServerFailed,
}

/// The bundled setup screens (`pnpm --filter web build:app`).
pub const SETUP_FILE: &str = "setup/index.html";

impl Page {
    /// The path of the page file inside `shell-ui`.
    #[must_use]
    pub const fn file(&self) -> &'static str {
        match self {
            Self::Picker => "index.html",
            // One bundle, built from `apps/web/src/shell/setup/app`; the query says what it shows.
            Self::Start | Self::Join { .. } | Self::Starting | Self::ServerFailed => SETUP_FILE,
            Self::Offline { .. } => "offline.html",
            Self::Notice(_) | Self::UpdateRequired { .. } => "error.html",
        }
    }

    /// `file` plus the query the page reads.
    #[must_use]
    pub fn relative_url(&self) -> String {
        let mut query = Serializer::new(String::new());
        match self {
            Self::Picker | Self::Start => {}
            Self::Starting => {
                query.append_pair("at", "starting");
            }
            Self::ServerFailed => {
                query.append_pair("at", "failed");
            }
            Self::Join { origin } => {
                query.append_pair("at", "join");
                if let Some(origin) = origin {
                    query.append_pair("origin", origin.as_str());
                }
            }
            Self::Offline { name } => {
                query.append_pair("name", name);
            }
            Self::Notice(notice) => {
                query.append_pair("code", notice.code());
            }
            Self::UpdateRequired { required, current } => {
                query
                    .append_pair("code", "update_required")
                    .append_pair("required", required)
                    .append_pair("current", current);
            }
        }
        let query = query.finish();
        if query.is_empty() {
            self.file().to_owned()
        } else {
            format!("{}?{query}", self.file())
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn picker_has_no_query() {
        assert_eq!(Page::Picker.relative_url(), "index.html");
    }

    #[test]
    fn the_local_server_pages_are_the_setup_bundle_with_what_it_shows() {
        assert_eq!(
            Page::Starting.relative_url(),
            "setup/index.html?at=starting"
        );
        assert_eq!(
            Page::ServerFailed.relative_url(),
            "setup/index.html?at=failed"
        );
    }

    #[test]
    fn notice_uses_a_fixed_code() {
        assert_eq!(
            Page::Notice(Notice::InvalidLink).relative_url(),
            "error.html?code=invalid_link"
        );
    }

    #[test]
    fn update_required_carries_both_versions_encoded() {
        let page = Page::UpdateRequired {
            required: "1.2.0".into(),
            current: "0.1.0".into(),
        };
        assert_eq!(
            page.relative_url(),
            "error.html?code=update_required&required=1.2.0&current=0.1.0"
        );
    }

    #[test]
    fn start_has_no_query_and_join_prefills_the_origin() {
        assert_eq!(Page::Start.relative_url(), "setup/index.html");
        assert_eq!(
            Page::Join { origin: None }.relative_url(),
            "setup/index.html?at=join"
        );
        let origin = Origin::parse("https://work.example").expect("origin");
        let page = Page::Join {
            origin: Some(origin),
        };
        assert_eq!(
            page.relative_url(),
            "setup/index.html?at=join&origin=https%3A%2F%2Fwork.example"
        );
    }

    #[test]
    fn offline_page_encodes_the_name() {
        let page = Page::Offline {
            name: "A&B <x>".into(),
        };
        assert_eq!(page.relative_url(), "offline.html?name=A%26B+%3Cx%3E");
    }

    #[test]
    fn every_notice_code_is_lower_snake_case_and_unique() {
        let all = [
            Notice::InvalidLink,
            Notice::UnknownSignIn,
            Notice::ExpiredSignIn,
            Notice::SignInFailed,
            Notice::SignInIncomplete,
            Notice::Keychain,
            Notice::Unreachable,
            Notice::BadVersionAnswer,
            Notice::NoWindow,
            Notice::OpenFailed,
            Notice::SignOutFailed,
        ];
        let mut codes: Vec<&str> = all.iter().map(|n| n.code()).collect();
        assert!(
            codes
                .iter()
                .all(|c| c.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
        );
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), all.len());
    }
}
