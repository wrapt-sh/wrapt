//! The revenue module's dbt project (ADR-0073, plan `2026-10-28-dt7b-revenue-dbt`, D0).
//!
//! This directory holds the dbt project that turns Stripe raw data into MRR, movements, churn and
//! cohorts: `dbt_project.yml`, `models/`, `macros/` and `tests/`. The crate has almost no code; it exists
//! so the project is a module library of the revenue module (ADR-0002) and the workspace loads. Its
//! only code exports the project file and the list of critical tests (plan DT7c F5).
//!
//! Real customer identifiers are never committed; `images/dbt/scan-identifiers.sh` guards this
//! directory.
//!
//! The image `images/dbt` bakes `dbt_project.yml`, `models/`, `macros/` and `tests/` into the
//! dbt image the build job runs.

/// The text of `dbt_project.yml`: the build's variables and the tags of its tests. The methodology
/// view of the revenue module reads the vars from it (plan DT7c D12).
pub const DBT_PROJECT_YML: &str = include_str!("../dbt_project.yml");

/// The 18 invariant tests tagged `critical` in `dbt_project.yml` (plan DT7c D12). An incremental
/// build runs `dbt test --select tag:critical` before it publishes. Each name is a file in `tests/`.
pub const CRITICAL_TESTS: &[&str] = &[
    "mrr_events_sum_matches_current",
    "mrr_events_running_non_negative",
    "mrr_events_churned_sum_zero",
    "churn_at_period_end_month",
    "no_double_churn",
    "first_event_per_customer_is_new",
    "first_paid_event_is_new_or_reactivation",
    "reactivation_requires_prior_churn",
    "customer_mrr_monthly_non_negative",
    "mrr_daily_latest_matches_subscription_mrr",
    "subscription_mrr_no_null_currency",
    "subscription_mrr_arr_consistency",
    "cohort_m0_is_100pct",
    "metered_revenue_non_negative",
    "cashflow_daily_signs",
    "invoice_lines_sum_equals_invoice_total",
    "event_ts_is_monotonic_per_sub",
    "subscription_update_events_sign_match",
];

/// Name guard for the dbt project: a file that names `tenant_id` or `_inserted_at` would build
/// against another layout than ours (`source_id`, `_fetched_at`). It also pins the project and
/// profile name to `harness_revenue`.
#[cfg(test)]
mod legacy_names {
    use std::fs;
    use std::path::{Path, PathBuf};

    const LEGACY: [&str; 2] = ["tenant_id", "_inserted_at"];

    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("sql" | "yml")
            ) {
                out.push(path);
            }
        }
    }

    #[test]
    fn no_legacy_names_in_models_macros_tests() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        for dir in ["models", "macros", "tests"] {
            walk(&root.join(dir), &mut files);
        }
        assert!(!files.is_empty(), "no dbt files found under {root:?}");
        files.sort();
        let mut hits = Vec::new();
        for file in &files {
            let text = fs::read_to_string(file).expect("read dbt file");
            for (n, line) in text.lines().enumerate() {
                for name in LEGACY {
                    if line.contains(name) {
                        let rel = file.strip_prefix(root).unwrap_or(file);
                        hits.push(format!("{}:{}: {name}", rel.display(), n + 1));
                    }
                }
            }
        }
        assert!(
            hits.is_empty(),
            "{} legacy names:\n{}",
            hits.len(),
            hits.join("\n")
        );
    }

    #[test]
    fn project_and_profile_are_harness_revenue() {
        let text =
            fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("dbt_project.yml"))
                .expect("read dbt_project.yml");
        let has = |line: &str| text.lines().any(|l| l.trim_end() == line);
        assert!(
            has("name: harness_revenue"),
            "dbt_project.yml: name must be harness_revenue"
        );
        assert!(
            has("profile: harness_revenue"),
            "dbt_project.yml: profile must be harness_revenue"
        );
    }
}

/// The critical tests (plan DT7c F5): the list is pinned, every name is a test file and every name is
/// tagged `critical` in the project file, and nothing else is.
#[cfg(test)]
mod critical_tests {
    use super::{CRITICAL_TESTS, DBT_PROJECT_YML};
    use std::path::Path;

    #[test]
    fn the_list_is_pinned_at_18_names() {
        assert_eq!(CRITICAL_TESTS.len(), 18);
        let mut sorted = CRITICAL_TESTS.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), 18, "duplicate name in CRITICAL_TESTS");
        assert_eq!(
            CRITICAL_TESTS,
            [
                "mrr_events_sum_matches_current",
                "mrr_events_running_non_negative",
                "mrr_events_churned_sum_zero",
                "churn_at_period_end_month",
                "no_double_churn",
                "first_event_per_customer_is_new",
                "first_paid_event_is_new_or_reactivation",
                "reactivation_requires_prior_churn",
                "customer_mrr_monthly_non_negative",
                "mrr_daily_latest_matches_subscription_mrr",
                "subscription_mrr_no_null_currency",
                "subscription_mrr_arr_consistency",
                "cohort_m0_is_100pct",
                "metered_revenue_non_negative",
                "cashflow_daily_signs",
                "invoice_lines_sum_equals_invoice_total",
                "event_ts_is_monotonic_per_sub",
                "subscription_update_events_sign_match",
            ]
        );
    }

    #[test]
    fn every_critical_test_is_a_file_tagged_critical_in_the_project() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let lines: Vec<&str> = DBT_PROJECT_YML.lines().collect();
        for name in CRITICAL_TESTS {
            assert!(
                root.join("tests").join(format!("{name}.sql")).is_file(),
                "{name}: no tests/{name}.sql"
            );
            let at = lines
                .iter()
                .position(|l| l.trim_end() == format!("    {name}:"))
                .unwrap_or_else(|| panic!("{name}: not configured in dbt_project.yml"));
            assert_eq!(
                lines.get(at + 1).map(|l| l.trim()),
                Some("+tags: [\"critical\"]"),
                "{name}: not tagged critical in dbt_project.yml"
            );
        }
        let tagged = lines
            .iter()
            .filter(|l| l.contains("[\"critical\"]"))
            .count();
        assert_eq!(
            tagged,
            CRITICAL_TESTS.len(),
            "dbt_project.yml tags a different number of tests critical"
        );
    }
}

/// Regression pin (plan OS7e T5): the executable text of the dbt project is frozen. Every SQL file
/// under `models/`, `macros/` and `tests/` and `dbt_project.yml` are hashed with comments stripped
/// and whitespace normalised; the other YAML files also lose their `description:` values. A change
/// to a comment or a documentation value leaves the digest unchanged; any change to logic, column
/// names or variables changes it. Std only (FNV-1a 64): the crate has no dependencies.
#[cfg(test)]
mod frozen_digest {
    use std::fs;
    use std::path::{Path, PathBuf};

    const FROZEN_DIGEST: &str = "67a558bba742f356:91";

    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("sql" | "yml")
            ) {
                out.push(path);
            }
        }
    }

    /// Removes `--` line comments, `/* */` block comments and Jinja `{# #}` comments outside single-quoted strings.
    fn strip_sql(text: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::new();
        let mut i = 0;
        let mut in_str = false;
        while i < chars.len() {
            let c = chars[i];
            let next = chars.get(i + 1).copied();
            if in_str {
                out.push(c);
                if c == '\'' {
                    in_str = false;
                }
                i += 1;
            } else if c == '\'' {
                in_str = true;
                out.push(c);
                i += 1;
            } else if c == '-' && next == Some('-') {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            } else if c == '{' && next == Some('#') {
                i += 2;
                while i < chars.len() && !(chars[i] == '#' && chars.get(i + 1) == Some(&'}')) {
                    i += 1;
                }
                i += 2;
                out.push(' ');
            } else if c == '/' && next == Some('*') {
                i += 2;
                while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                    i += 1;
                }
                i += 2;
                out.push(' ');
            } else {
                out.push(c);
                i += 1;
            }
        }
        out
    }

    /// Removes `#` comments (at line start or after whitespace, outside quotes) from a YAML line.
    fn strip_yaml_line(line: &str) -> String {
        let mut quote: Option<char> = None;
        let mut prev = ' ';
        for (at, c) in line.char_indices() {
            match quote {
                Some(q) if c == q => quote = None,
                Some(_) => {}
                None if c == '\'' || c == '"' => quote = Some(c),
                None if c == '#' && prev.is_whitespace() => {
                    return line[..at].trim_end().to_owned();
                }
                None => {}
            }
            prev = c;
        }
        line.trim_end().to_owned()
    }

    /// Strips YAML comments; with `drop_descriptions` also the values of `description:` keys,
    /// including their continuation lines.
    fn strip_yaml(text: &str, drop_descriptions: bool) -> String {
        let mut out = String::new();
        let mut skip_deeper_than: Option<usize> = None;
        for raw in text.lines() {
            let line = strip_yaml_line(raw);
            if line.trim().is_empty() {
                continue;
            }
            let indent = line.len() - line.trim_start().len();
            if let Some(key_indent) = skip_deeper_than {
                if indent > key_indent {
                    continue;
                }
                skip_deeper_than = None;
            }
            let body = line.trim_start().trim_start_matches("- ");
            if drop_descriptions && body.starts_with("description:") {
                out.push_str(&format!("{}description:\n", &line[..indent]));
                skip_deeper_than = Some(indent);
                continue;
            }
            out.push_str(&line);
            out.push('\n');
        }
        out
    }

    fn normalise(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn fnv1a_64(bytes: &[u8]) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }

    fn digest() -> String {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = vec![root.join("dbt_project.yml")];
        for dir in ["models", "macros", "tests"] {
            walk(&root.join(dir), &mut files);
        }
        files.sort();
        let mut all = Vec::new();
        for file in &files {
            let text = fs::read_to_string(file).expect("read dbt file");
            let is_sql = file.extension().and_then(|e| e.to_str()) == Some("sql");
            let is_project = file.file_name().and_then(|n| n.to_str()) == Some("dbt_project.yml");
            let stripped = if is_sql {
                strip_sql(&text)
            } else {
                strip_yaml(&text, !is_project)
            };
            let rel = file.strip_prefix(root).unwrap_or(file);
            all.extend_from_slice(rel.to_string_lossy().as_bytes());
            all.push(0);
            all.extend_from_slice(normalise(&stripped).as_bytes());
            all.push(0);
        }
        format!("{:016x}:{}", fnv1a_64(&all), files.len())
    }

    #[test]
    fn the_executable_text_of_the_dbt_project_is_frozen() {
        assert_eq!(digest(), FROZEN_DIGEST);
    }

    #[test]
    fn comments_and_descriptions_do_not_count() {
        assert_eq!(
            normalise(&strip_sql("select 1 -- note\n/* block */ , '--x' as a")),
            "select 1 , '--x' as a"
        );
        assert_eq!(
            normalise(&strip_sql("select 1\n, '--x' as a")),
            normalise(&strip_sql("select 1 -- other note\n, '--x' as a"))
        );
        let a = "a:\n  - name: x # c\n    description: one\n      two\n    tests: [y]\n";
        let b = "# top\na:\n  - name: x\n    description: other\n    tests: [y]\n";
        assert_eq!(strip_yaml(a, true), strip_yaml(b, true));
        assert_ne!(strip_yaml(a, false), strip_yaml(b, false));
    }
}
