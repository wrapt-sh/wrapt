//! Old environment names that still work for one release (ADR-0113, ADR-0124, "Shims for one
//! release").
//!
//! A variable has three spellings, one per product name: `WRAPT_X`, `WORKPLACE_X` and `HARNESS_X`
//! (and the same with double underscores, `WRAPT__X`). Every reader asks for them by priority,
//! newest first, and an older spelling is used only when every newer one is unset (an empty value
//! counts as set). Each old name used prints one deprecation warning for the life of the process,
//! except `WORKPLACE` names, which are read silently until WR2 flips [`WARN_WORKPLACE`].
//! The workspace forbids `unsafe_code`, so nothing here writes the process environment.
//!
//! The readers do not care which generation their caller names: [`spellings`] splits any of the
//! prefixes off. The prefix literals live only in [`PREFIXES`], which a rename sweep must keep.
//! Removed by WR3.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::sync::{Mutex, OnceLock, PoisonError};

/// The variable prefixes, highest priority first. A rename sweep must keep these literals.
pub const PREFIXES: [&str; 3] = ["WRAPT", "WORKPLACE", "HARNESS"];

/// Splits a name `PREFIX_rest` or `PREFIX__rest` into the prefix index and the part from the
/// separator on (`_rest` or `__rest`). `None` for any other name.
fn split(name: &str) -> Option<(usize, &str)> {
    PREFIXES.iter().enumerate().find_map(|(i, prefix)| {
        let rest = name.strip_prefix(prefix)?;
        let body = rest.strip_prefix('_')?;
        (!body.trim_start_matches('_').is_empty()).then_some((i, rest))
    })
}

/// Every spelling of `name`, highest priority first: `HARNESS__X` gives `WRAPT__X`,
/// `WORKPLACE__X`, `HARNESS__X`. A name without one of the prefixes is returned alone.
#[must_use]
pub fn spellings(name: &str) -> Vec<String> {
    match split(name) {
        Some((_, rest)) => PREFIXES.iter().map(|p| format!("{p}{rest}")).collect(),
        None => vec![name.to_owned()],
    }
}

/// Whether a `WORKPLACE_` name warns when it is used.
pub const WARN_WORKPLACE: bool = true;

/// Whether `old` is a second-generation (`WORKPLACE`) name, which is silent while the switch is off.
fn silent(old: &str, warn_wrapt: bool) -> bool {
    !warn_wrapt && split(old).is_some_and(|(i, _)| i == 1)
}

/// The deprecation line for `old`. It names the spelling to use now: the Wrapt one when the
/// `WORKPLACE` switch is on, else the `WORKPLACE` one (the documented name until WR2).
fn deprecation_with(old: &str, warn_wrapt: bool) -> String {
    let target = usize::from(!warn_wrapt);
    let new = spellings(old).swap_remove(target);
    format!("warning: the variable {old} is deprecated, use {new}; the old name is removed in WR3")
}

/// Prints the deprecation line for `old` on stderr the first time it is used in this process.
/// Returns whether it printed. A `WORKPLACE` name prints nothing while [`WARN_WORKPLACE`] is off.
pub fn warn_deprecated(old: &str) -> bool {
    warn_with(old, WARN_WORKPLACE)
}

/// [`warn_deprecated`] with the switch given (for tests).
#[doc(hidden)]
#[allow(clippy::print_stderr)]
pub fn warn_with(old: &str, warn_wrapt: bool) -> bool {
    if silent(old, warn_wrapt) {
        return false;
    }
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    let first = seen
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(old.to_owned());
    if first {
        eprintln!("{}", deprecation_with(old, warn_wrapt));
    }
    first
}

/// Reads `name` through `get`: the newest spelling that is set wins, and an older one warns once.
pub fn lookup<T>(name: &str, get: impl Fn(&str) -> Option<T>) -> Option<T> {
    lookup_with(name, get, WARN_WORKPLACE)
}

/// [`lookup`] with the switch given (for tests).
#[doc(hidden)]
pub fn lookup_with<T>(name: &str, get: impl Fn(&str) -> Option<T>, warn_wrapt: bool) -> Option<T> {
    for (i, spelling) in spellings(name).iter().enumerate() {
        if let Some(value) = get(spelling) {
            if i > 0 {
                warn_with(spelling, warn_wrapt);
            }
            return Some(value);
        }
    }
    None
}

/// [`std::env::var`] with the older-spelling fallback; unset or not UTF-8 is `None`.
#[must_use]
pub fn var(name: &str) -> Option<String> {
    lookup(name, |n| std::env::var(n).ok())
}

/// [`std::env::var_os`] with the older-spelling fallback.
#[must_use]
pub fn var_os(name: &str) -> Option<OsString> {
    lookup(name, |n| std::env::var_os(n))
}

/// Closes `map` under the three spellings: for every group of spellings with at least one key,
/// all three keys get the value of the newest one present (an older value is replaced, so a
/// reader that still names an old spelling sees the winner). Warns once for the winning name
/// when it is an old one. For maps built from a process environment or a `.env` file.
pub fn upgrade_map(map: &mut HashMap<String, String>) {
    upgrade_map_with(map, WARN_WORKPLACE);
}

/// [`upgrade_map`] with the switch given (for tests).
#[doc(hidden)]
pub fn upgrade_map_with(map: &mut HashMap<String, String>, warn_wrapt: bool) {
    let mut groups: Vec<(String, usize, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    for key in keys {
        let Some((_, rest)) = split(key) else {
            continue;
        };
        if !seen.insert(rest.to_owned()) {
            continue;
        }
        let winner = PREFIXES
            .iter()
            .enumerate()
            .find_map(|(i, p)| map.get(&format!("{p}{rest}")).map(|v| (i, v.clone())));
        if let Some((i, value)) = winner {
            groups.push((rest.to_owned(), i, value));
        }
    }
    for (rest, winner, value) in groups {
        if winner > 0 {
            warn_with(&format!("{}{rest}", PREFIXES[winner]), warn_wrapt);
        }
        for p in PREFIXES {
            map.insert(format!("{p}{rest}"), value.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |n| m.get(n).cloned()
    }

    fn hash(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn spellings_are_in_priority_order_for_any_generation() {
        let single = ["WRAPT_LE_X", "WORKPLACE_LE_X", "HARNESS_LE_X"];
        let double = ["WRAPT__LE__X", "WORKPLACE__LE__X", "HARNESS__LE__X"];
        for name in single.iter().chain(&single) {
            assert_eq!(spellings(name), single);
        }
        for name in &double {
            assert_eq!(spellings(name), double);
        }
        assert_eq!(spellings("HOME"), ["HOME"]);
        assert_eq!(spellings("WRAPT_"), ["WRAPT_"]);
        assert_eq!(spellings("WORKPLACEX"), ["WORKPLACEX"]);
    }

    #[test]
    fn precedence_table() {
        let w = "WRAPT_LE_P1";
        let k = "WORKPLACE_LE_P1";
        let h = "HARNESS_LE_P1";
        type Case<'a> = (&'a [(&'a str, &'a str)], Option<&'a str>);
        let cases: &[Case] = &[
            (&[(w, "w"), (k, "k"), (h, "h")], Some("w")),
            (&[(k, "k"), (h, "h")], Some("k")),
            (&[(h, "h")], Some("h")),
            (&[(w, ""), (k, "k"), (h, "h")], Some("")),
            (&[(k, ""), (h, "h")], Some("")),
            (&[], None),
        ];
        for (pairs, want) in cases {
            for ask in [w, k, h] {
                assert_eq!(lookup(ask, map(pairs)).as_deref(), *want, "{pairs:?} {ask}");
            }
        }
        let d = [("WRAPT__LE__P2", "w"), ("HARNESS__LE__P2", "h")];
        assert_eq!(lookup("WORKPLACE__LE__P2", map(&d)).as_deref(), Some("w"));
    }

    // `warn_with(name, true)` is the probe: true means nothing recorded a warning for `name` yet.

    #[test]
    fn messages_name_wr3_and_the_name_to_use_now() {
        assert_eq!(
            deprecation_with("HARNESS_LE_W1", false),
            "warning: the variable HARNESS_LE_W1 is deprecated, use WORKPLACE_LE_W1; the old name is removed in WR3"
        );
        assert_eq!(
            deprecation_with("HARNESS__LE__W1", true),
            "warning: the variable HARNESS__LE__W1 is deprecated, use WRAPT__LE__W1; the old name is removed in WR3"
        );
        assert_eq!(
            deprecation_with("WORKPLACE__LE__W1", true),
            "warning: the variable WORKPLACE__LE__W1 is deprecated, use WRAPT__LE__W1; the old name is removed in WR3"
        );
    }

    #[test]
    fn one_warning_per_old_name() {
        assert!(warn_with("HARNESS_LE_ONCE", false));
        assert!(!warn_with("HARNESS_LE_ONCE", false));
        assert!(warn_with("WORKPLACE_LE_ONCE", true));
        assert!(!warn_with("WORKPLACE_LE_ONCE", true));
    }

    #[test]
    fn wrapt_names_are_silent_while_the_switch_is_off() {
        assert!(!warn_with("WORKPLACE_LE_SILENT", false), "printed nothing");
        assert!(
            warn_with("WORKPLACE_LE_SILENT", true),
            "and recorded nothing"
        );
        assert!(!warn_with("WORKPLACE__LE__SILENT2", false));
        assert!(warn_with("WORKPLACE__LE__SILENT2", true));
    }

    #[test]
    fn lookup_reads_wrapt_silently_and_harness_with_a_warning() {
        for (name, value) in [("WORKPLACE_LE_L1", "k"), ("WORKPLACE__LE__L1", "k")] {
            let got = lookup_with(&spellings(name)[0], map(&[(name, value)]), false);
            assert_eq!(got.as_deref(), Some("k"));
            assert!(warn_with(name, true), "{name} warned");
        }
        for name in ["HARNESS_LE_L2", "HARNESS__LE__L2"] {
            let got = lookup_with(&spellings(name)[0], map(&[(name, "h")]), false);
            assert_eq!(got.as_deref(), Some("h"));
            assert!(!warn_with(name, true), "{name} did not warn");
        }
        let both = map(&[
            ("WRAPT__LE__L3", "w"),
            ("WORKPLACE__LE__L3", "k"),
            ("HARNESS__LE__L3", "h"),
        ]);
        assert_eq!(
            lookup_with("WORKPLACE__LE__L3", both, false).as_deref(),
            Some("w")
        );
        assert!(warn_with("WORKPLACE__LE__L3", true));
        assert!(warn_with("HARNESS__LE__L3", true));
    }

    #[test]
    fn with_the_switch_on_wrapt_warns() {
        let got = lookup_with("WRAPT_LE_ON", map(&[("WORKPLACE_LE_ON", "k")]), true);
        assert_eq!(got.as_deref(), Some("k"));
        assert!(!warn_with("WORKPLACE_LE_ON", true), "it warned");
        let got = lookup_with("WRAPT_LE_ON2", map(&[("WRAPT_LE_ON2", "w")]), true);
        assert_eq!(got.as_deref(), Some("w"));
    }

    #[test]
    fn a_lookup_warns_only_for_the_old_name_it_used() {
        let _ = lookup_with(
            "WRAPT_LE_D",
            map(&[("WRAPT_LE_D", "n"), ("WORKPLACE_LE_D", "o")]),
            true,
        );
        assert!(warn_with("WORKPLACE_LE_D", true), "a newer name won");
        let _ = lookup_with(
            "WRAPT_LE_E",
            map(&[("WORKPLACE_LE_E", "o"), ("HARNESS_LE_E", "h")]),
            true,
        );
        assert!(!warn_with("WORKPLACE_LE_E", true), "the fallback warned");
        assert!(
            warn_with("HARNESS_LE_E", true),
            "the shadowed name is silent"
        );
    }

    #[test]
    fn upgrade_map_closes_the_map_by_priority() {
        let mut m = hash(&[
            ("HARNESS__LE__X", "h"),
            ("HARNESS_LE_Y", "h"),
            ("WORKPLACE_LE_Y", "k"),
            ("WRAPT_LE_Z", "w"),
            ("HARNESS_LE_Z", "h"),
            ("WORKPLACE_LE_E", ""),
            ("HARNESS_LE_E", "h"),
            ("OTHER", "keep"),
        ]);
        upgrade_map(&mut m);
        for k in spellings("WRAPT__LE__X") {
            assert_eq!(m[&k], "h");
        }
        for k in spellings("WRAPT_LE_Y") {
            assert_eq!(m[&k], "k");
        }
        for k in spellings("WRAPT_LE_Z") {
            assert_eq!(m[&k], "w");
        }
        for k in spellings("WRAPT_LE_E") {
            assert_eq!(m[&k], "", "an empty newer value wins");
        }
        assert_eq!(m["OTHER"], "keep");
        assert_eq!(m.len(), 3 + 3 + 3 + 3 + 1);
    }

    #[test]
    fn upgrade_map_warns_for_harness_but_not_wrapt_while_the_switch_is_off() {
        let mut m = hash(&[
            ("WORKPLACE_LE_U", "k"),
            ("HARNESS_LE_U", "h"),
            ("HARNESS_LE_V", "h"),
            ("WORKPLACE__LE__T", "k"),
        ]);
        upgrade_map_with(&mut m, false);
        assert!(warn_with("WORKPLACE_LE_U", true), "wrapt won: silent");
        assert!(warn_with("HARNESS_LE_U", true), "shadowed: silent");
        assert!(!warn_with("HARNESS_LE_V", true), "harness won: warned");
        assert!(warn_with("WORKPLACE__LE__T", true), "wrapt alone: silent");
    }

    #[test]
    fn upgrade_map_with_the_switch_on_warns_for_wrapt() {
        let mut m = hash(&[
            ("WORKPLACE_LE_UO", "k"),
            ("WRAPT_LE_UW", "w"),
            ("HARNESS_LE_UW", "h"),
        ]);
        upgrade_map_with(&mut m, true);
        assert!(!warn_with("WORKPLACE_LE_UO", true), "wrapt won: warned");
        assert!(warn_with("HARNESS_LE_UW", true), "a newer name won: silent");
    }
}
