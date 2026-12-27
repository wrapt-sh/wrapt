//! Window labels, the navigation and new-window rules, and the macOS data store id. No Tauri types.

use url::Url;

use crate::external;
use crate::login::Purpose;
use crate::origin::{Origin, is_safe_path};

const LABEL_PREFIX: &str = "inst-";

/// The label of the window of an instance.
#[must_use]
pub fn window_label(instance_id: &str) -> String {
    format!("{LABEL_PREFIX}{instance_id}")
}

/// The instance id behind a window label, `None` for any other window.
#[must_use]
pub fn instance_id_of(label: &str) -> Option<&str> {
    label.strip_prefix(LABEL_PREFIX)
}

/// The 16 bytes of an instance id: the `WKWebsiteDataStore` identifier on macOS 14 and later.
#[must_use]
pub fn data_store_identifier(instance_id: &str) -> Option<[u8; 16]> {
    uuid::Uuid::parse_str(instance_id)
        .ok()
        .map(|u| *u.as_bytes())
}

/// What an instance window does with a navigation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Navigation {
    /// The window's own origin: let it load.
    Allow,
    /// The instance's `/auth/login`: cancel, and run the system-browser sign-in instead.
    Login {
        purpose: Purpose,
        /// Where to land after a plain sign-in (a validated path, query and fragment).
        destination: Option<String>,
    },
    /// Another site: cancel, and open this (already validated) URL in the system browser.
    External(Url),
    /// Anything else (other schemes, unsafe forms): cancel and do nothing.
    Block,
}

/// Decides a navigation of an instance window.
#[must_use]
pub fn decide_navigation(origin: &Origin, url: &Url) -> Navigation {
    if origin.contains(url) {
        if url.path() != "/auth/login" {
            return Navigation::Allow;
        }
        let mut step_up = false;
        let mut ret = None;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "step_up" => step_up = value == "1",
                "return" => ret = Some(value.into_owned()),
                _ => {}
            }
        }
        let sign_in = |destination| Navigation::Login {
            purpose: Purpose::SignIn,
            destination,
        };
        return match (step_up, ret) {
            // The web app's redirect carries where the person was going; keep it (path, query and
            // fragment) when it is a safe path, so the sign-in lands there.
            (false, ret) => sign_in(ret.filter(|r| is_safe_path(r))),
            (true, Some(return_path)) if is_safe_path(&return_path) => Navigation::Login {
                purpose: Purpose::StepUp { return_path },
                destination: None,
            },
            // A step-up without a usable return path: a plain sign-in is the safe reading.
            (true, _) => sign_in(None),
        };
    }
    match external::validate(url.as_str()) {
        Ok(valid) => Navigation::External(valid),
        Err(_) => Navigation::Block,
    }
}

/// What `window.open` and `target=_blank` do: never a new webview, only the system browser, and
/// only for a URL `external::validate` accepts.
#[must_use]
pub fn new_window_target(url: &Url) -> Option<Url> {
    external::validate(url.as_str()).ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn origin() -> Origin {
        Origin::parse("https://work.example").expect("origin")
    }

    fn sign_in(destination: Option<&str>) -> Navigation {
        Navigation::Login {
            purpose: Purpose::SignIn,
            destination: destination.map(str::to_owned),
        }
    }

    fn nav(url: &str) -> Navigation {
        decide_navigation(&origin(), &Url::parse(url).expect("url"))
    }

    #[test]
    fn labels_round_trip_and_other_windows_have_no_instance() {
        let label = window_label("0190a1b2-0000-7000-8000-000000000001");
        assert_eq!(label, "inst-0190a1b2-0000-7000-8000-000000000001");
        assert_eq!(
            instance_id_of(&label),
            Some("0190a1b2-0000-7000-8000-000000000001")
        );
        assert_eq!(instance_id_of("main"), None);
    }

    #[test]
    fn store_identifier_is_the_id_bytes() {
        let bytes = data_store_identifier("00112233-4455-6677-8899-aabbccddeeff").expect("bytes");
        assert_eq!(bytes[0], 0x00);
        assert_eq!(bytes[15], 0xff);
        assert_eq!(data_store_identifier("not-a-uuid"), None);
    }

    #[test]
    fn own_origin_loads() {
        assert_eq!(nav("https://work.example/t/T-1?x=1#y"), Navigation::Allow);
        assert_eq!(nav("https://work.example/auth/other"), Navigation::Allow);
    }

    #[test]
    fn login_navigation_is_intercepted_as_a_sign_in() {
        assert_eq!(nav("https://work.example/auth/login"), sign_in(None));
        assert_eq!(
            nav("https://work.example/auth/login?return=%2Ft%2FT-1"),
            sign_in(Some("/t/T-1"))
        );
    }

    #[test]
    fn step_up_login_is_intercepted_with_its_return_path() {
        assert_eq!(
            nav("https://work.example/auth/login?step_up=1&return=%2Fsettings%3Fa%3D1"),
            Navigation::Login {
                purpose: Purpose::StepUp {
                    return_path: "/settings?a=1".into()
                },
                destination: None
            }
        );
    }

    #[test]
    fn step_up_with_an_unsafe_return_falls_back_to_sign_in() {
        for bad in [
            "https://work.example/auth/login?step_up=1&return=https%3A%2F%2Fevil.example",
            "https://work.example/auth/login?step_up=1&return=%2F%2Fevil.example",
            "https://work.example/auth/login?step_up=1",
        ] {
            assert_eq!(nav(bad), sign_in(None), "{bad}");
        }
    }

    #[test]
    fn another_origin_goes_to_the_system_browser_when_valid() {
        assert!(matches!(
            nav("https://docs.example/page"),
            Navigation::External(u) if u.as_str() == "https://docs.example/page"
        ));
        // A different port or scheme is a different origin.
        assert!(matches!(
            nav("https://work.example:8443/"),
            Navigation::External(_)
        ));
        assert!(matches!(
            nav("http://localhost:3000/x"),
            Navigation::External(_)
        ));
    }

    #[test]
    fn rejected_schemes_are_blocked() {
        for bad in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,hi",
            "ftp://work.example/x",
            "workplace://auth?code=a&state=b",
            "http://work.example/",
            "https://user:pw@docs.example/",
            "about:blank",
        ] {
            assert_eq!(nav(bad), Navigation::Block, "{bad}");
        }
    }

    #[test]
    fn new_window_never_creates_a_webview_and_filters_the_target() {
        let ok = Url::parse("https://docs.example/a").expect("url");
        assert_eq!(new_window_target(&ok), Some(ok.clone()));
        for bad in ["javascript:alert(1)", "file:///x", "http://docs.example/"] {
            assert_eq!(new_window_target(&Url::parse(bad).expect("url")), None);
        }
    }
}
