//! Input rules of goals and virtual events (plan DT5 D2, D3, A2). Every problem is a
//! [`FieldError`] with a JSON pointer; checks never stop at the first problem.

use wrapt_analytics_api::{EventMatch, MatchFilter};
use wrapt_core::FieldError;
use wrapt_web_api::{
    CreateGoal, CreateVirtualEvent, EventDefinition, GoalDefinition, GoalKind, PathDefinition,
    RuleField, VirtualEventRule,
};

/// The most filters of an event definition and rules of a virtual event.
pub(crate) const MAX_RULES: usize = 10;
const MAX_VALUE: usize = 200;

/// Collects field errors.
#[derive(Debug, Default)]
pub(crate) struct Errors(Vec<FieldError>);

impl Errors {
    pub(crate) fn add(&mut self, pointer: &str, code: &str, message: &str) {
        self.0.push(FieldError::new(pointer, code, message));
    }

    pub(crate) fn finish(self) -> Result<(), Vec<FieldError>> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(self.0)
        }
    }
}

fn ident(value: &str, allow_dollar_first: bool, max_after_first: usize) -> bool {
    let mut bytes = value.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    let first_ok = first.is_ascii_lowercase() || (allow_dollar_first && first == b'$');
    first_ok
        && value.len() <= max_after_first + 1
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// `^[a-z][a-z0-9_]{0,63}$`.
pub(crate) fn is_slug(value: &str) -> bool {
    ident(value, false, 63)
}

/// `^[$a-z][a-z0-9_]{0,63}$`.
pub(crate) fn is_event_name(value: &str) -> bool {
    ident(value, true, 63)
}

/// `^[a-z_$][a-z0-9_]{0,63}$`.
pub(crate) fn is_property_key(value: &str) -> bool {
    let mut bytes = value.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_lowercase() || first == b'_' || first == b'$')
        && value.len() <= 64
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// A filter or rule value: 1 to 200 characters, no control characters.
pub(crate) fn is_value(value: &str) -> bool {
    let n = value.chars().count();
    (1..=MAX_VALUE).contains(&n) && !value.chars().any(char::is_control)
}

/// An exact path (`/pricing`) or a prefix with one trailing `*` (`/docs/*`).
pub(crate) fn is_path_pattern(pattern: &str) -> bool {
    if !pattern.starts_with('/') || !is_value(pattern) {
        return false;
    }
    let body = pattern.strip_suffix('*').unwrap_or(pattern);
    !body.contains('*')
}

fn slug(e: &mut Errors, pointer: &str, value: &str, allow_dollar_prefix_message: bool) {
    if !is_slug(value) {
        let message = if allow_dollar_prefix_message {
            "lower-case letters, digits and _, starting with a letter, at most 64 characters; never starting with $"
        } else {
            "lower-case letters, digits and _, starting with a letter, at most 64 characters"
        };
        e.add(pointer, "invalid", message);
    }
}

fn name(e: &mut Errors, pointer: &str, value: &str) {
    let n = value.chars().count();
    if !(1..=120).contains(&n) || value.chars().any(char::is_control) {
        e.add(pointer, "invalid_length", "1 to 120 characters");
    }
}

fn description(e: &mut Errors, pointer: &str, value: &str) {
    if value.chars().count() > 500 || value.chars().any(|c| c.is_control() && c != '\n') {
        e.add(pointer, "too_long", "at most 500 characters");
    }
}

fn value(e: &mut Errors, pointer: &str, v: &str) {
    if !is_value(v) {
        e.add(
            pointer,
            "invalid",
            "1 to 200 characters without control characters",
        );
    }
}

fn filter(e: &mut Errors, at: &str, f: &MatchFilter) {
    let field_ok = match f.field.as_str() {
        "path" | "host" => true,
        other => other
            .strip_prefix("properties.")
            .is_some_and(is_property_key),
    };
    if !field_ok {
        e.add(
            &format!("{at}/field"),
            "invalid",
            "`path`, `host` or `properties.<key>`",
        );
    }
    value(e, &format!("{at}/value"), &f.value);
}

fn event_definition(e: &mut Errors, at: &str, d: &EventDefinition) {
    if !is_event_name(&d.event) {
        e.add(
            &format!("{at}/event"),
            "invalid",
            "lower-case letters, digits and _, optionally starting with $",
        );
    }
    if d.filters.len() > MAX_RULES {
        e.add(&format!("{at}/filters"), "too_many", "at most 10 filters");
    }
    for (i, f) in d.filters.iter().enumerate() {
        filter(e, &format!("{at}/filters/{i}"), f);
    }
}

fn path_definition(e: &mut Errors, at: &str, d: &PathDefinition) {
    if !is_path_pattern(&d.pattern) {
        e.add(
            &format!("{at}/pattern"),
            "invalid",
            "an exact path starting with / or a prefix ending in one trailing *",
        );
    }
}

/// Checks a definition against the kind it is stored under.
pub(crate) fn definition(e: &mut Errors, kind: GoalKind, d: &GoalDefinition) {
    let at = "/definition";
    if d.kind() != kind {
        e.add(
            at,
            "kind_mismatch",
            "the definition does not match the goal's kind",
        );
        return;
    }
    match d {
        GoalDefinition::Event(d) => event_definition(e, at, d),
        GoalDefinition::Path(d) => path_definition(e, at, d),
        GoalDefinition::VirtualEvent(d) => {
            if !is_slug(&d.virtual_event) {
                e.add(
                    &format!("{at}/virtual_event"),
                    "invalid",
                    "the slug of a virtual event",
                );
            }
        }
    }
}

/// Checks a goal to create.
pub(crate) fn create_goal(body: &CreateGoal) -> Result<(), Vec<FieldError>> {
    let mut e = Errors::default();
    slug(&mut e, "/slug", &body.slug, false);
    name(&mut e, "/name", &body.name);
    description(&mut e, "/description", &body.description);
    definition(&mut e, body.kind, &body.definition);
    e.finish()
}

/// Checks a virtual event's rules.
pub(crate) fn rules(e: &mut Errors, rules: &[VirtualEventRule]) {
    if rules.is_empty() || rules.len() > MAX_RULES {
        e.add("/rules", "invalid_length", "1 to 10 rules");
    }
    for (i, r) in rules.iter().enumerate() {
        value(e, &format!("/rules/{i}/value"), &r.value);
    }
}

/// Checks a virtual event to create.
pub(crate) fn create_virtual_event(body: &CreateVirtualEvent) -> Result<(), Vec<FieldError>> {
    let mut e = Errors::default();
    slug(&mut e, "/slug", &body.slug, true);
    name(&mut e, "/name", &body.name);
    description(&mut e, "/description", &body.description);
    rules(&mut e, &body.rules);
    e.finish()
}

/// Checks the changed text fields of a patch.
pub(crate) fn patch_text(
    e: &mut Errors,
    name_value: Option<&str>,
    description_value: Option<&str>,
) {
    if let Some(n) = name_value {
        name(e, "/name", n);
    }
    if let Some(d) = description_value {
        description(e, "/description", d);
    }
}

/// The slug of a patch is refused whatever its value.
pub(crate) fn immutable_slug(e: &mut Errors, named: bool) {
    if named {
        e.add("/slug", "immutable", "the slug cannot be changed");
    }
}

/// The event match of a goal definition (D2): an event goal as written, a path goal as
/// `$pageview` with a `path` filter. `None` for a virtual-event goal (its match is the virtual
/// event's).
pub(crate) fn definition_match(d: &GoalDefinition) -> Option<EventMatch> {
    use wrapt_analytics_api::MatchOp;
    match d {
        GoalDefinition::Event(d) => Some(EventMatch {
            event: d.event.clone(),
            filters: d.filters.clone(),
        }),
        GoalDefinition::Path(d) => {
            let (op, value) = d.pattern.strip_suffix('*').map_or_else(
                || (MatchOp::Eq, d.pattern.clone()),
                |prefix| (MatchOp::StartsWith, prefix.to_owned()),
            );
            Some(EventMatch {
                event: "$pageview".to_owned(),
                filters: vec![MatchFilter {
                    field: "path".to_owned(),
                    op,
                    value,
                }],
            })
        }
        GoalDefinition::VirtualEvent(_) => None,
    }
}

/// The event match of a virtual event (D3): rule fields become `properties.<name>`, except
/// `path`.
pub(crate) fn virtual_event_match(event: &str, rules: &[VirtualEventRule]) -> EventMatch {
    EventMatch {
        event: event.to_owned(),
        filters: rules
            .iter()
            .map(|r: &VirtualEventRule| MatchFilter {
                field: RuleField::match_field(r.field),
                op: r.op,
                value: r.value.clone(),
            })
            .collect(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use proptest::prelude::*;
    use wrapt_analytics_api::MatchOp;
    use wrapt_web_api::{VirtualEventBase, VirtualEventDefinition};

    use super::*;

    /// The round-trip oracle for the value rules. Group 4 owns the real function in the
    /// analytics crate; this one only proves that no accepted value can break out of a literal.
    fn ch_string_literal(s: &str) -> String {
        let mut out = String::from("'");
        for c in s.chars() {
            if matches!(c, '\\' | '\'') {
                out.push('\\');
            }
            out.push(c);
        }
        out.push('\'');
        out
    }

    /// Reads one ClickHouse string literal back; `None` if it is not exactly one literal.
    fn ch_unquote(literal: &str) -> Option<String> {
        let inner = literal.strip_prefix('\'')?.strip_suffix('\'')?;
        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => out.push(chars.next()?),
                '\'' => return None,
                other => out.push(other),
            }
        }
        Some(out)
    }

    fn pointers(r: Result<(), Vec<FieldError>>) -> Vec<String> {
        r.err()
            .unwrap_or_default()
            .into_iter()
            .map(|e| e.pointer)
            .collect()
    }

    fn event_goal(slug: &str, event: &str, filters: Vec<MatchFilter>) -> CreateGoal {
        CreateGoal {
            slug: slug.to_owned(),
            name: "Signup".to_owned(),
            description: String::new(),
            kind: GoalKind::Event,
            definition: GoalDefinition::Event(EventDefinition {
                event: event.to_owned(),
                filters,
            }),
        }
    }

    fn path_goal(pattern: &str) -> CreateGoal {
        CreateGoal {
            slug: "docs_visit".to_owned(),
            name: "Docs".to_owned(),
            description: String::new(),
            kind: GoalKind::Path,
            definition: GoalDefinition::Path(PathDefinition {
                pattern: pattern.to_owned(),
            }),
        }
    }

    fn f(field: &str, value: &str) -> MatchFilter {
        MatchFilter {
            field: field.to_owned(),
            op: MatchOp::Eq,
            value: value.to_owned(),
        }
    }

    #[test]
    fn slugs() {
        for ok in ["a", "docs_visit", "a1_b2", &"a".repeat(64)] {
            assert!(is_slug(ok), "{ok}");
        }
        for bad in ["", "A", "1a", "_a", "$a", "a-b", "a b", &"a".repeat(65)] {
            assert!(!is_slug(bad), "{bad}");
        }
        let long = event_goal(&"a".repeat(65), "signup", vec![]);
        assert_eq!(pointers(create_goal(&long)), ["/slug"]);
        assert!(create_goal(&event_goal("signup", "signup", vec![])).is_ok());
    }

    #[test]
    fn names_and_descriptions() {
        let mut g = event_goal("g", "signup", vec![]);
        g.name = String::new();
        assert_eq!(pointers(create_goal(&g)), ["/name"]);
        g.name = "x".repeat(121);
        assert_eq!(pointers(create_goal(&g)), ["/name"]);
        g.name = "x".repeat(120);
        assert!(create_goal(&g).is_ok());
        g.description = "y".repeat(501);
        assert_eq!(pointers(create_goal(&g)), ["/description"]);
        g.description = "y".repeat(500);
        assert!(create_goal(&g).is_ok());
    }

    #[test]
    fn event_names() {
        for ok in ["signup", "$pageview", "$click", "a_1"] {
            assert!(is_event_name(ok), "{ok}");
        }
        for bad in ["", "Signup", "1a", "a-b", "a$", "$$a", &"a".repeat(65)] {
            assert!(!is_event_name(bad), "{bad}");
        }
        let g = event_goal("g", "Bad Name", vec![]);
        assert_eq!(pointers(create_goal(&g)), ["/definition/event"]);
    }

    #[test]
    fn filter_fields_and_values() {
        for ok in [
            "path",
            "host",
            "properties.plan",
            "properties.$x",
            "properties._k",
        ] {
            let g = event_goal("g", "e", vec![f(ok, "v")]);
            assert!(create_goal(&g).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "url",
            "properties.",
            "properties.Plan",
            "properties.a-b",
            "Path",
        ] {
            let g = event_goal("g", "e", vec![f(bad, "v")]);
            assert_eq!(
                pointers(create_goal(&g)),
                ["/definition/filters/0/field"],
                "{bad}"
            );
        }
        for bad in ["", &"v".repeat(201), "a\nb", "a\u{0}b", "a\u{7f}"] {
            let g = event_goal("g", "e", vec![f("path", bad)]);
            assert_eq!(
                pointers(create_goal(&g)),
                ["/definition/filters/0/value"],
                "{bad:?}"
            );
        }
        let g = event_goal("g", "e", vec![f("path", &"v".repeat(200))]);
        assert!(create_goal(&g).is_ok());
    }

    #[test]
    fn filter_counts() {
        let ten: Vec<_> = (0..10).map(|_| f("path", "/")).collect();
        assert!(create_goal(&event_goal("g", "e", ten.clone())).is_ok());
        let mut eleven = ten;
        eleven.push(f("path", "/"));
        assert_eq!(
            pointers(create_goal(&event_goal("g", "e", eleven))),
            ["/definition/filters"]
        );
    }

    #[test]
    fn operators_deserialize_only_the_known_five() {
        for ok in ["eq", "neq", "contains", "not_contains", "starts_with"] {
            let json = format!(r#"{{"field":"path","op":"{ok}","value":"x"}}"#);
            assert!(serde_json::from_str::<MatchFilter>(&json).is_ok(), "{ok}");
        }
        for bad in ["regex", "gt", "EQ", ""] {
            let json = format!(r#"{{"field":"path","op":"{bad}","value":"x"}}"#);
            assert!(serde_json::from_str::<MatchFilter>(&json).is_err(), "{bad}");
        }
    }

    #[test]
    fn path_patterns() {
        for ok in ["/", "/pricing", "/docs/*", "/*", "/a/b/c", "/docs/a*"] {
            assert!(is_path_pattern(ok), "{ok}");
            assert!(create_goal(&path_goal(ok)).is_ok(), "{ok}");
        }
        for bad in [
            "", "*", "pricing", "/a/*/b", "/a*b", "/**", "/a/*/", "/a\n", "/*/*",
        ] {
            assert!(!is_path_pattern(bad), "{bad}");
            assert_eq!(
                pointers(create_goal(&path_goal(bad))),
                ["/definition/pattern"],
                "{bad}"
            );
        }
    }

    #[test]
    fn a_definition_must_match_the_kind() {
        let mut g = path_goal("/x");
        g.kind = GoalKind::Event;
        assert_eq!(pointers(create_goal(&g)), ["/definition"]);
        let v = CreateGoal {
            kind: GoalKind::VirtualEvent,
            definition: GoalDefinition::VirtualEvent(VirtualEventDefinition {
                virtual_event: "Bad".to_owned(),
            }),
            ..path_goal("/x")
        };
        assert_eq!(pointers(create_goal(&v)), ["/definition/virtual_event"]);
    }

    #[test]
    fn goal_definitions_parse_by_shape_and_refuse_extras() {
        let d: GoalDefinition = serde_json::from_str(r#"{"pattern":"/x"}"#).unwrap();
        assert!(matches!(d, GoalDefinition::Path(_)));
        let d: GoalDefinition = serde_json::from_str(r#"{"virtual_event":"v"}"#).unwrap();
        assert!(matches!(d, GoalDefinition::VirtualEvent(_)));
        let d: GoalDefinition = serde_json::from_str(r#"{"event":"e"}"#).unwrap();
        assert!(matches!(d, GoalDefinition::Event(_)));
        assert!(serde_json::from_str::<GoalDefinition>(r#"{"pattern":"/x","event":"e"}"#).is_err());
    }

    fn rule(field: RuleField, value: &str) -> VirtualEventRule {
        VirtualEventRule {
            field,
            op: MatchOp::Eq,
            value: value.to_owned(),
        }
    }

    fn ve(slug: &str, rules: Vec<VirtualEventRule>) -> CreateVirtualEvent {
        CreateVirtualEvent {
            slug: slug.to_owned(),
            name: "Billing toggle".to_owned(),
            description: String::new(),
            event: VirtualEventBase::Click,
            rules,
        }
    }

    #[test]
    fn virtual_events() {
        let ok = ve(
            "pricing_billing_toggle",
            vec![rule(RuleField::DataTrack, "billing-toggle")],
        );
        assert!(create_virtual_event(&ok).is_ok());
        assert_eq!(
            pointers(create_virtual_event(&ve(
                "$x",
                vec![rule(RuleField::Path, "/")]
            ))),
            ["/slug"]
        );
        assert_eq!(pointers(create_virtual_event(&ve("v", vec![]))), ["/rules"]);
        let eleven = vec![rule(RuleField::Path, "/"); 11];
        assert_eq!(pointers(create_virtual_event(&ve("v", eleven))), ["/rules"]);
        let ten = vec![rule(RuleField::Path, "/"); 10];
        assert!(create_virtual_event(&ve("v", ten)).is_ok());
        assert_eq!(
            pointers(create_virtual_event(&ve(
                "v",
                vec![rule(RuleField::Text, "")]
            ))),
            ["/rules/0/value"]
        );
    }

    #[test]
    fn virtual_event_fields_and_events_are_a_closed_set() {
        for ok in [
            "data_track",
            "el_id",
            "text",
            "form_id",
            "link_host",
            "link_path",
            "path",
        ] {
            let json = format!(r#"{{"field":"{ok}","op":"eq","value":"x"}}"#);
            assert!(
                serde_json::from_str::<VirtualEventRule>(&json).is_ok(),
                "{ok}"
            );
        }
        for bad in ["class", "href", "properties.x"] {
            let json = format!(r#"{{"field":"{bad}","op":"eq","value":"x"}}"#);
            assert!(
                serde_json::from_str::<VirtualEventRule>(&json).is_err(),
                "{bad}"
            );
        }
        assert!(serde_json::from_str::<VirtualEventBase>(r#""$click""#).is_ok());
        assert!(serde_json::from_str::<VirtualEventBase>(r#""$form_submit""#).is_ok());
        assert!(serde_json::from_str::<VirtualEventBase>(r#""$pageview""#).is_err());
    }

    #[test]
    fn matches_resolve_per_kind() {
        let m = definition_match(&GoalDefinition::Path(PathDefinition {
            pattern: "/docs/*".to_owned(),
        }))
        .unwrap();
        assert_eq!(m.event, "$pageview");
        assert_eq!(m.filters[0].op, MatchOp::StartsWith);
        assert_eq!(m.filters[0].value, "/docs/");
        let m = definition_match(&GoalDefinition::Path(PathDefinition {
            pattern: "/pricing".to_owned(),
        }))
        .unwrap();
        assert_eq!(m.filters[0].op, MatchOp::Eq);
        assert_eq!(m.filters[0].value, "/pricing");
        let m = virtual_event_match(
            "$click",
            &[
                rule(RuleField::DataTrack, "billing-toggle"),
                rule(RuleField::Path, "/pricing"),
            ],
        );
        assert_eq!(m.filters[0].field, "properties.data_track");
        assert_eq!(m.filters[1].field, "path");
    }

    #[test]
    fn immutable_slug_is_refused() {
        let mut e = Errors::default();
        immutable_slug(&mut e, true);
        assert_eq!(pointers(e.finish()), ["/slug"]);
    }

    proptest! {
        /// Any string either fails value validation or survives the literal round trip, whatever
        /// quote or backslash it holds.
        #[test]
        fn accepted_values_round_trip_through_a_string_literal(s in "\\PC{0,40}|[\\\\'\"a-z ]{0,20}") {
            if is_value(&s) {
                let literal = ch_string_literal(&s);
                prop_assert_eq!(ch_unquote(&literal), Some(s));
            }
        }

        #[test]
        fn control_characters_never_pass(s in "[a-z]{0,5}[\\x00-\\x1f\\x7f][a-z]{0,5}") {
            prop_assert!(!is_value(&s));
        }
    }
}
