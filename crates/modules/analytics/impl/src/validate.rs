//! Field validation of property bodies. Failures carry JSON pointers (ADR-0004).

use std::net::IpAddr;

use wrapt_analytics_api::{AnalyticsError, HostEntry};
use wrapt_core::FieldError;

fn invalid(pointer: impl Into<String>, code: &str, message: &str) -> AnalyticsError {
    AnalyticsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

/// A slug is lower-case letters, digits and hyphens, starting with a letter or digit.
pub(crate) fn slug(value: &str) -> Result<(), AnalyticsError> {
    let ok = !value.is_empty()
        && value.len() <= 63
        && value.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if ok {
        Ok(())
    } else {
        Err(invalid(
            "/slug",
            "invalid",
            "Use lower-case letters, digits and hyphens, starting with a letter or digit.",
        ))
    }
}

/// A non-blank trimmed text of at most `max` characters.
pub(crate) fn text(pointer: &str, value: &str, max: usize) -> Result<String, AnalyticsError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(invalid(pointer, "too_short", "Must not be blank."));
    }
    if trimmed.chars().count() > max {
        return Err(invalid(pointer, "too_long", "Too long."));
    }
    Ok(trimmed.to_owned())
}

/// An IANA time zone name known to the bundled database.
pub(crate) fn timezone(value: &str) -> Result<(), AnalyticsError> {
    if jiff::tz::TimeZone::get(value).is_ok() {
        Ok(())
    } else {
        Err(invalid(
            "/timezone",
            "invalid",
            "Use an IANA time zone name such as Europe/Berlin.",
        ))
    }
}

fn is_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// A lower-case host name, optionally with a leading `*.` and a `:port`.
fn is_host(host: &str) -> bool {
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (host, None),
    };
    if let Some(port) = port
        && (port.is_empty() || port.len() > 5 || !port.chars().all(|c| c.is_ascii_digit()))
    {
        return false;
    }
    let name = name.strip_prefix("*.").unwrap_or(name);
    !name.is_empty() && name.len() <= 253 && name.split('.').all(is_label)
}

/// The cookie domain: a host with an optional leading dot.
pub(crate) fn cookie_domain(value: &str) -> Result<(), AnalyticsError> {
    let name = value.strip_prefix('.').unwrap_or(value);
    if !name.contains(':') && !name.contains('*') && is_host(name) {
        Ok(())
    } else {
        Err(invalid(
            "/cookie_domain",
            "invalid",
            "Use a domain such as .shop.example.",
        ))
    }
}

/// Hosts: each lower-case and well formed, no host twice, environments short tokens.
pub(crate) fn hosts(list: &[HostEntry]) -> Result<(), AnalyticsError> {
    let mut errors = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (i, entry) in list.iter().enumerate() {
        if !is_host(&entry.host) {
            errors.push(FieldError::new(
                format!("/hosts/{i}/host"),
                "invalid",
                "Use a lower-case host name such as www.shop.example or *.shop.example.",
            ));
        } else if !seen.insert(entry.host.clone()) {
            errors.push(FieldError::new(
                format!("/hosts/{i}/host"),
                "duplicate",
                "The host appears twice.",
            ));
        }
        let env = &entry.environment;
        let ok = !env.is_empty()
            && env.len() <= 50
            && env
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
        if !ok {
            errors.push(FieldError::new(
                format!("/hosts/{i}/environment"),
                "invalid",
                "Use lower-case letters, digits, hyphens and underscores.",
            ));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(AnalyticsError::Invalid(errors))
    }
}

/// CIDR ranges with no host bits set; returns them in their canonical text form.
pub(crate) fn networks(list: &[String]) -> Result<Vec<String>, AnalyticsError> {
    let mut errors = Vec::new();
    let mut out: Vec<String> = Vec::new();
    for (i, text) in list.iter().enumerate() {
        match canonical_cidr(text) {
            Some(canonical) if out.contains(&canonical) => errors.push(FieldError::new(
                format!("/internal_networks/{i}"),
                "duplicate",
                "The range appears twice.",
            )),
            Some(canonical) => out.push(canonical),
            None => errors.push(FieldError::new(
                format!("/internal_networks/{i}"),
                "invalid",
                "Use a CIDR range such as 192.0.2.0/24 with no host bits set.",
            )),
        }
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(AnalyticsError::Invalid(errors))
    }
}

fn canonical_cidr(text: &str) -> Option<String> {
    let (addr, prefix) = text.trim().split_once('/')?;
    let prefix: u32 = prefix.parse().ok()?;
    let addr: IpAddr = addr.parse().ok()?;
    let host_bits_clear = match addr {
        IpAddr::V4(a) => {
            if prefix > 32 {
                return None;
            }
            let mask = u32::MAX.checked_shl(32 - prefix).unwrap_or(0);
            u32::from(a) & !mask == 0
        }
        IpAddr::V6(a) => {
            if prefix > 128 {
                return None;
            }
            let mask = u128::MAX.checked_shl(128 - prefix).unwrap_or(0);
            u128::from(a) & !mask == 0
        }
    };
    host_bits_clear.then(|| format!("{addr}/{prefix}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(host: &str) -> HostEntry {
        HostEntry {
            host: host.to_owned(),
            environment: "production".to_owned(),
        }
    }

    #[test]
    fn slugs_hosts_networks_and_zones() {
        assert!(slug("shop-2").is_ok());
        assert!(slug("Shop").is_err() && slug("-a").is_err() && slug("").is_err());
        assert!(
            hosts(&[
                entry("www.shop.example"),
                entry("*.blog.shop.example"),
                entry("localhost:5173")
            ])
            .is_ok()
        );
        for bad in [
            "Not A Host",
            "UPPER.example",
            "a..b",
            "-a.example",
            "a.example:",
            "*",
        ] {
            assert!(hosts(&[entry(bad)]).is_err(), "{bad}");
        }
        assert_eq!(
            networks(&["192.0.2.0/24".into(), "2001:db8::/32".into()])
                .unwrap()
                .len(),
            2
        );
        for bad in [
            "10.0.0.0/99",
            "192.0.2.1/24",
            "nope",
            "192.0.2.0",
            "2001:db8::1/32",
        ] {
            assert!(networks(&[bad.to_owned()]).is_err(), "{bad}");
        }
        assert!(networks(&["0.0.0.0/0".into()]).is_ok());
        assert!(timezone("Europe/Berlin").is_ok() && timezone("Mars/Olympus").is_err());
        assert!(cookie_domain(".shop.example").is_ok() && cookie_domain("a b").is_err());
    }
}
