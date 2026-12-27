//! `xtask deny-expiry`: ignore entries must carry a valid, unexpired `expires YYYY-MM-DD`.

#![allow(clippy::expect_used)]

use jiff::civil::date;
use xtask::deny_expiry::check;

fn doc(entries: &[(&str, &str)]) -> String {
    let mut s = String::from("[advisories]\nignore = [\n");
    for (id, reason) in entries {
        s.push_str(&format!(
            "    {{ id = \"{id}\", reason = \"{reason}\" }},\n"
        ));
    }
    s.push_str("]\n");
    s
}

#[test]
fn missing_marker_is_an_error() {
    let r = check(&doc(&[("RUSTSEC-1", "no marker here")]), date(2026, 10, 24)).expect("parses");
    assert_eq!(r.errors.len(), 1);
    assert!(r.errors[0].contains("RUSTSEC-1"));
}

#[test]
fn malformed_date_is_an_error() {
    for bad in ["expires 2027-13-40", "expires 2027-1-2", "expires soon"] {
        let r = check(
            &doc(&[("RUSTSEC-2", &format!("why; {bad}"))]),
            date(2026, 10, 24),
        )
        .expect("parses");
        assert_eq!(r.errors.len(), 1, "{bad}");
        assert!(r.errors[0].contains("RUSTSEC-2"));
    }
}

#[test]
fn marker_must_end_the_reason() {
    let r = check(
        &doc(&[("RUSTSEC-3", "expires 2027-01-22 and more")]),
        date(2026, 10, 24),
    )
    .expect("parses");
    assert_eq!(r.errors.len(), 1);
}

#[test]
fn past_date_is_an_error() {
    let r = check(
        &doc(&[("RUSTSEC-4", "why; expires 2026-10-23")]),
        date(2026, 10, 24),
    )
    .expect("parses");
    assert_eq!(r.errors.len(), 1);
    assert!(r.errors[0].contains("RUSTSEC-4"));
}

#[test]
fn today_or_future_is_ok() {
    let r = check(
        &doc(&[
            ("RUSTSEC-5", "why; expires 2026-10-24"),
            ("RUSTSEC-6", "why; expires 2027-01-22"),
        ]),
        date(2026, 10, 24),
    )
    .expect("parses");
    assert!(r.errors.is_empty());
}

#[test]
fn one_valid_and_one_expired_names_the_expired() {
    let r = check(
        &doc(&[
            ("RUSTSEC-OK", "why; expires 2027-01-22"),
            ("RUSTSEC-OLD", "why; expires 2026-01-01"),
        ]),
        date(2026, 10, 24),
    )
    .expect("parses");
    assert_eq!(r.errors.len(), 1);
    assert!(r.errors[0].contains("RUSTSEC-OLD"));
    assert!(!r.errors[0].contains("RUSTSEC-OK"));
}

#[test]
fn expiry_within_14_days_warns() {
    let r = check(
        &doc(&[
            ("RUSTSEC-7", "why; expires 2026-11-07"),
            ("RUSTSEC-8", "why; expires 2026-11-08"),
        ]),
        date(2026, 10, 24),
    )
    .expect("parses");
    assert!(r.errors.is_empty());
    assert_eq!(r.warnings.len(), 1);
    assert!(r.warnings[0].contains("RUSTSEC-7"));
}

#[test]
fn no_ignore_list_is_ok() {
    let r = check("[advisories]\nyanked = \"deny\"\n", date(2026, 10, 24)).expect("parses");
    assert!(r.errors.is_empty() && r.warnings.is_empty());
}

mod over_files {
    use super::{date, doc};
    use xtask::deny_expiry::check_files;

    fn write(dir: &std::path::Path, name: &str, text: &str) -> std::path::PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, text).expect("write");
        p
    }

    #[test]
    fn expired_entry_of_the_second_file_is_reported_with_its_path() {
        let dir = tempfile::tempdir().expect("tmp");
        let a = write(
            dir.path(),
            "a.toml",
            &doc(&[("RUSTSEC-A", "ok; expires 2027-01-22")]),
        );
        let b = write(
            dir.path(),
            "b.toml",
            &doc(&[("RUSTSEC-B", "old; expires 2026-01-01")]),
        );
        let r = check_files(&[a, b.clone()], date(2026, 10, 24));
        assert_eq!(r.errors.len(), 1, "{:?}", r.errors);
        assert!(r.errors[0].contains("RUSTSEC-B"));
        assert!(r.errors[0].contains(&b.display().to_string()));
    }

    #[test]
    fn passes_when_both_are_valid() {
        let dir = tempfile::tempdir().expect("tmp");
        let a = write(
            dir.path(),
            "a.toml",
            &doc(&[("RUSTSEC-A", "ok; expires 2027-01-22")]),
        );
        let b = write(
            dir.path(),
            "b.toml",
            &doc(&[("RUSTSEC-B", "ok; expires 2027-02-22")]),
        );
        let r = check_files(&[a, b], date(2026, 10, 24));
        assert!(r.errors.is_empty(), "{:?}", r.errors);
    }

    #[test]
    fn missing_file_fails() {
        let dir = tempfile::tempdir().expect("tmp");
        let a = write(dir.path(), "a.toml", &doc(&[]));
        let r = check_files(&[a, dir.path().join("absent.toml")], date(2026, 10, 24));
        assert_eq!(r.errors.len(), 1, "{:?}", r.errors);
        assert!(r.errors[0].contains("absent.toml"));
    }
}
