//! Referrer classes (plan DT3 D8, WEB-FR-20) from the vendored domain lists: `search`, `social`,
//! `ai_assistant`, `email`, `internal` (the property's own hosts) and `other`.

use wrapt_analytics_api::HostEntry;

use super::url::{bare_host, host_matches};

const SEARCH: &str = include_str!("../../data/referrers/search.txt");
const SOCIAL: &str = include_str!("../../data/referrers/social.txt");
const AI: &str = include_str!("../../data/referrers/ai_assistant.txt");
const EMAIL: &str = include_str!("../../data/referrers/email.txt");

fn list(text: &'static str) -> Vec<&'static str> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect()
}

fn in_list(list: &[&str], host: &str) -> bool {
    list.iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

/// The classifier.
pub struct Referrers {
    search: Vec<&'static str>,
    social: Vec<&'static str>,
    ai: Vec<&'static str>,
    email: Vec<&'static str>,
}

impl Default for Referrers {
    fn default() -> Self {
        Self {
            search: list(SEARCH),
            social: list(SOCIAL),
            ai: list(AI),
            email: list(EMAIL),
        }
    }
}

/// A classified referrer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Referrer {
    /// The host without `www.`; empty for a direct visit.
    pub domain: String,
    /// The class; empty for a direct visit.
    pub class: &'static str,
}

impl Referrers {
    /// Classifies a referrer URL for a page on one of `hosts`.
    #[must_use]
    pub fn classify(&self, referrer: &str, hosts: &[HostEntry]) -> Referrer {
        let domain = bare_host(referrer);
        if domain.is_empty() {
            return Referrer::default();
        }
        let full = url::Url::parse(referrer)
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
            .unwrap_or_default();
        let class = if hosts
            .iter()
            .any(|h| host_matches(&h.host, &full) || host_matches(&h.host, &domain))
        {
            "internal"
        } else if in_list(&self.ai, &domain) {
            "ai_assistant"
        } else if in_list(&self.email, &domain) {
            "email"
        } else if in_list(&self.search, &domain) {
            "search"
        } else if in_list(&self.social, &domain) {
            "social"
        } else {
            "other"
        };
        Referrer { domain, class }
    }
}
