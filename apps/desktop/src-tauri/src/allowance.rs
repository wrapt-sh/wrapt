//! The one-time allowance for a local sign-in page (OV3, D2): after the shell read the local
//! instance's `/auth/options`, it lets one navigation of one window to one exact URL through.
//! Pure: time is passed in.

use url::Url;

/// How long an allowance lasts.
pub const TTL_SECS: u64 = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    label: String,
    url: String,
    expires_at: u64,
}

/// The allowances granted and not yet used.
#[derive(Debug, Default)]
pub struct Allowances(Vec<Entry>);

impl Allowances {
    #[must_use]
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    /// Lets the window `label` load `url` once, until `now` plus [`TTL_SECS`]. A newer grant for
    /// the same window replaces the older one.
    pub fn grant(&mut self, label: &str, url: &Url, now: u64) {
        self.0.retain(|e| e.label != label && e.expires_at >= now);
        self.0.push(Entry {
            label: label.to_owned(),
            url: url.as_str().to_owned(),
            expires_at: now + TTL_SECS,
        });
    }

    /// Whether `label` may load `url` now. A match is used up; anything else leaves the
    /// allowances as they are (the expired ones are dropped).
    pub fn take(&mut self, label: &str, url: &Url, now: u64) -> bool {
        self.0.retain(|e| e.expires_at >= now);
        let Some(at) = self
            .0
            .iter()
            .position(|e| e.label == label && e.url == url.as_str())
        else {
            return false;
        };
        self.0.remove(at);
        true
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    const LOGIN: &str = "http://127.0.0.1:7300/auth/login";

    #[test]
    fn an_allowance_is_used_once() {
        let mut a = Allowances::new();
        a.grant("inst-a", &url(LOGIN), 100);
        assert!(a.take("inst-a", &url(LOGIN), 101));
        assert!(!a.take("inst-a", &url(LOGIN), 101));
    }

    #[test]
    fn it_is_bound_to_the_window_and_the_exact_url() {
        let mut a = Allowances::new();
        a.grant("inst-a", &url(LOGIN), 100);
        assert!(!a.take("inst-b", &url(LOGIN), 101));
        assert!(!a.take(
            "inst-a",
            &url("http://127.0.0.1:7300/auth/login?step_up=1"),
            101
        ));
        assert!(!a.take("inst-a", &url("http://127.0.0.1:7300/other"), 101));
        // A refusal does not use it up.
        assert!(a.take("inst-a", &url(LOGIN), 101));
    }

    #[test]
    fn it_lasts_ten_seconds() {
        let mut a = Allowances::new();
        a.grant("inst-a", &url(LOGIN), 100);
        assert!(a.take("inst-a", &url(LOGIN), 100 + TTL_SECS));
        a.grant("inst-a", &url(LOGIN), 100);
        assert!(!a.take("inst-a", &url(LOGIN), 100 + TTL_SECS + 1));
        assert_eq!(TTL_SECS, 10);
    }

    #[test]
    fn a_newer_grant_replaces_the_older_one_of_the_same_window() {
        let mut a = Allowances::new();
        a.grant("inst-a", &url(LOGIN), 100);
        let step_up = url("http://127.0.0.1:7300/auth/login?step_up=1&return=%2Fx");
        a.grant("inst-a", &step_up, 102);
        assert!(!a.take("inst-a", &url(LOGIN), 103));
        assert!(a.take("inst-a", &step_up, 103));
        // Another window's allowance is its own.
        a.grant("inst-a", &url(LOGIN), 104);
        a.grant("inst-b", &url(LOGIN), 104);
        assert!(a.take("inst-b", &url(LOGIN), 105));
        assert!(a.take("inst-a", &url(LOGIN), 105));
    }
}
