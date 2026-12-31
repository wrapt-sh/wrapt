//! The version a program prints.

/// The release a program was built for (`option_env!("WRAPT_RELEASE")`, set by the release
/// workflow), else `own`, the version of its crate.
#[must_use]
pub const fn program_version(release: Option<&'static str>, own: &'static str) -> &'static str {
    match release {
        Some(release) if !release.is_empty() => release,
        _ => own,
    }
}

#[cfg(test)]
mod tests {
    use super::program_version;

    #[test]
    fn a_release_build_carries_the_release_version_and_any_other_build_the_crate_version() {
        assert_eq!(program_version(Some("0.2.0-rc.1"), "0.1.0"), "0.2.0-rc.1");
        assert_eq!(program_version(None, "0.1.0"), "0.1.0");
        assert_eq!(program_version(Some(""), "0.1.0"), "0.1.0");
    }
}
