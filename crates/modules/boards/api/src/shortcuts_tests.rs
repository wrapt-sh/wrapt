//! The chord grammar and the shape limits of a person's shortcut overrides.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use crate::{BoardShortcuts, MAX_SHORTCUTS, check_shortcuts, is_chord};

fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn chords_follow_the_grammar() {
    for ok in [
        "v",
        "1",
        "=",
        "+",
        "mod+z",
        "shift+mod+z",
        "mod+}",
        "mod++",
        "ctrl+alt+shift+f12",
        "enter",
        "esc",
        "left",
        "shift+left",
        "mod+[",
        "alt+meta+pagedown",
    ] {
        assert!(is_chord(ok), "{ok} should be a chord");
    }
    for bad in [
        "",
        "mod+",
        "mod+mod+z",
        "mod+shift",
        "mod+zz",
        "Mod+Z",
        "mod + z",
        "mod+z+",
        "+z",
        "f13",
        "mod+ ",
        "ab",
        "mod+enter+x",
        "meta+meta+a",
        "nonsense+a",
        "a very long chord that is far over the limit of thirty two chars",
    ] {
        assert!(!is_chord(bad), "{bad:?} should not be a chord");
    }
}

#[test]
fn an_empty_map_and_a_valid_map_pass() {
    assert!(check_shortcuts(&BoardShortcuts::default()).is_ok());
    let ok = BoardShortcuts {
        bindings: map(&[("select", "w"), ("undo", "mod+u"), ("zoom-in-plus", "+")]),
    };
    assert!(check_shortcuts(&ok).is_ok());
}

#[test]
fn bad_chords_ids_and_sizes_are_reported_with_pointers() {
    let bad_chord = BoardShortcuts {
        bindings: map(&[("select", "mod+")]),
    };
    let errors = check_shortcuts(&bad_chord).unwrap_err();
    assert_eq!(errors[0].pointer, "/bindings/select");
    assert_eq!(errors[0].code, "invalid_chord");

    let bad_id = BoardShortcuts {
        bindings: map(&[("Select Tool", "v")]),
    };
    let errors = check_shortcuts(&bad_id).unwrap_err();
    assert_eq!(errors[0].code, "invalid_binding");

    let many = BoardShortcuts {
        bindings: (0..=MAX_SHORTCUTS)
            .map(|n| (format!("b{n}"), "v".to_owned()))
            .collect(),
    };
    let errors = check_shortcuts(&many).unwrap_err();
    assert_eq!(errors[0].pointer, "/bindings");
    assert_eq!(errors[0].code, "too_many");
}
