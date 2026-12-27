//! The free-mail domain list of company resolution (ADR-0066 "Resolution and precedence", DT5c
//! D1): a person whose email is at one of these domains is never matched to a company by it.
//!
//! [`DEFAULT`] holds the free-mail seed of the CRM's `domain_rule` table plus the common
//! regional providers; `[analytics] free_mail_domains` replaces it ([`normalise`]).

/// The default list, lower case.
pub const DEFAULT: &[&str] = &[
    "gmail.com",
    "googlemail.com",
    "outlook.com",
    "hotmail.com",
    "live.com",
    "msn.com",
    "yahoo.com",
    "icloud.com",
    "me.com",
    "proton.me",
    "protonmail.com",
    "aol.com",
    "gmx.com",
    "mail.com",
    "yandex.com",
    "zoho.com",
    "gmx.de",
    "gmx.net",
    "web.de",
    "yandex.ru",
    "mail.ru",
    "qq.com",
    "163.com",
];

/// `domains` trimmed, lower-cased, without empty entries and duplicates, in first-seen order.
#[must_use]
pub fn normalise<I, S>(domains: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out: Vec<String> = Vec::new();
    for d in domains {
        let d = d.as_ref().trim().trim_start_matches('@').to_lowercase();
        if !d.is_empty() && !out.contains(&d) {
            out.push(d);
        }
    }
    out
}

/// [`DEFAULT`] as owned strings.
#[must_use]
pub fn default_list() -> Vec<String> {
    DEFAULT.iter().map(|d| (*d).to_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_list_is_normal_and_unique() {
        assert_eq!(normalise(DEFAULT.iter()), default_list());
        assert!(DEFAULT.contains(&"gmail.com") && DEFAULT.contains(&"qq.com"));
    }

    #[test]
    fn normalise_trims_lowercases_and_dedupes() {
        assert_eq!(
            normalise([" Gmail.COM ", "", "@web.de", "gmail.com"]),
            ["gmail.com", "web.de"]
        );
    }
}
