//! Keyboard shortcut overrides (plan BD7c1, PRD-11 section 4): a person's own map from a
//! board binding id to a chord. The web client keeps the defaults; the server stores only the
//! overrides and checks their shape, never conflicts (those depend on the client's registry).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::FieldError;

/// The most overrides one person stores.
pub const MAX_SHORTCUTS: usize = 64;

/// The longest binding id, in characters.
pub const MAX_BINDING_ID: usize = 40;

/// The longest chord, in characters.
pub const MAX_CHORD: usize = 32;

/// A person's shortcut overrides: binding id to chord. An empty map means the defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BoardShortcuts {
    /// Binding id (`select`, `zoom-in-plus`) to chord (`w`, `mod+shift+z`, `mod++`). At most 64
    /// entries; `PATCH` replaces the whole map.
    pub bindings: BTreeMap<String, String>,
}

const MODIFIERS: [&str; 5] = ["mod", "ctrl", "alt", "shift", "meta"];

const NAMED_KEYS: [&str; 15] = [
    "esc",
    "enter",
    "tab",
    "space",
    "backspace",
    "delete",
    "left",
    "right",
    "up",
    "down",
    "home",
    "end",
    "pageup",
    "pagedown",
    "insert",
];

fn is_key(key: &str) -> bool {
    if NAMED_KEYS.contains(&key) {
        return true;
    }
    if let Some(n) = key.strip_prefix('f')
        && !n.starts_with('0')
        && n.chars().all(|c| c.is_ascii_digit())
        && n.parse::<u8>().is_ok_and(|n| (1..=12).contains(&n))
    {
        return true;
    }
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => c.is_ascii_graphic() && !c.is_ascii_uppercase(),
        _ => false,
    }
}

/// Whether `text` is a chord: zero or more modifiers (`mod`, `ctrl`, `alt`, `shift`, `meta`,
/// each at most once, joined by `+`) and one key (a single lowercase or symbol character, a
/// named key such as `enter` or `left`, or `f1` to `f12`). `+` itself is a key (`mod++`).
#[must_use]
pub fn is_chord(text: &str) -> bool {
    if text.is_empty() || text.chars().count() > MAX_CHORD {
        return false;
    }
    let (prefix, key) = if text == "+" {
        (None, "+")
    } else if let Some(rest) = text.strip_suffix("++") {
        (Some(rest), "+")
    } else if let Some((prefix, key)) = text.rsplit_once('+') {
        (Some(prefix), key)
    } else {
        (None, text)
    };
    if !is_key(key) {
        return false;
    }
    let Some(prefix) = prefix else {
        return true;
    };
    let mut seen: Vec<&str> = Vec::new();
    for part in prefix.split('+') {
        if !MODIFIERS.contains(&part) || seen.contains(&part) {
            return false;
        }
        seen.push(part);
    }
    true
}

fn binding_id_ok(id: &str) -> bool {
    let mut chars = id.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    first_ok
        && id.chars().count() <= MAX_BINDING_ID
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Checks the shape of a shortcut map: at most 64 entries, binding ids of lowercase letters,
/// digits and hyphens, and chords of the grammar of [`is_chord`].
///
/// # Errors
/// One [`FieldError`] per problem, pointing at `/bindings` or `/bindings/<id>`.
pub fn check_shortcuts(input: &BoardShortcuts) -> Result<(), Vec<FieldError>> {
    let mut errors = Vec::new();
    if input.bindings.len() > MAX_SHORTCUTS {
        errors.push(FieldError::new(
            "/bindings",
            "too_many",
            "At most 64 shortcuts can be changed.",
        ));
        return Err(errors);
    }
    for (id, chord) in &input.bindings {
        if !binding_id_ok(id) {
            errors.push(FieldError::new(
                "/bindings",
                "invalid_binding",
                "A binding id is 1 to 40 lowercase letters, digits or hyphens.",
            ));
        } else if !is_chord(chord) {
            errors.push(FieldError::new(
                format!("/bindings/{id}"),
                "invalid_chord",
                "The chord is not valid, for example `w` or `mod+shift+z`.",
            ));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}
