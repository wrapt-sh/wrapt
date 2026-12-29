//! Validation and normalization of a provider's documents (plan D7, step 4): the limits that keep
//! the index bounded, the characters the highlighter reserves, and the canonical hash that tells
//! an unchanged set from a changed one.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_search_api::{Anchor, DocAcl, Lang, Part, SearchDoc};

/// Most documents one entity may have.
pub const MAX_DOCS: usize = 200;
/// Longest title, in characters.
pub const MAX_TITLE_CHARS: usize = 500;
/// Longest subtitle, in characters.
pub const MAX_SUBTITLE_CHARS: usize = 200;
/// Longest body, in bytes (cut at a character boundary).
pub const MAX_BODY_BYTES: usize = 32 * 1024;
/// Most keywords per document.
pub const MAX_KEYWORDS: usize = 50;
/// Longest keyword, in characters.
pub const MAX_KEYWORD_CHARS: usize = 100;
/// Longest facet string, in bytes.
pub const MAX_FACET_BYTES: usize = 1024;

/// The highlight markers `ts_headline` is given (plan D11); they must not occur in stored text.
const MARKERS: [char; 2] = ['\u{e000}', '\u{e001}'];

/// What identifies the entity a set of documents belongs to; part of every document's hash.
#[derive(Debug, Clone)]
pub(crate) struct EntityKey<'a> {
    pub module: &'a str,
    pub kind: &'a str,
    pub reference: &'a str,
    pub updated_at: Timestamp,
}

/// A document ready to store.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NormalizedDoc {
    pub part: Part,
    pub anchor: Option<Value>,
    pub title: String,
    pub subtitle: Option<String>,
    pub body: String,
    pub keywords: Vec<String>,
    pub keyword_text: String,
    pub facets: BTreeMap<String, Value>,
    pub lang: Lang,
    pub visibility: &'static str,
    pub acl_principals: Vec<Uuid>,
    pub data_classes: Vec<String>,
    pub affinity: Vec<Uuid>,
    pub occurred_at: Option<Timestamp>,
    pub openers: Option<Vec<String>>,
    pub plain: bool,
    pub sha256: Vec<u8>,
}

/// The set has more documents than an entity may have.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{count} documents for one entity, at most {MAX_DOCS} allowed")]
pub(crate) struct TooManyDocs {
    pub count: usize,
}

fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| *c != '\0' && !MARKERS.contains(c))
        .collect()
}

fn cut_chars(mut text: String, max: usize) -> String {
    if let Some((index, _)) = text.char_indices().nth(max) {
        text.truncate(index);
    }
    text
}

fn cut_bytes(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

fn facet_name_ok(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 32
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn facet_value_ok(value: &Value) -> bool {
    match value {
        Value::String(s) => s.len() <= MAX_FACET_BYTES,
        Value::Number(_) | Value::Bool(_) => true,
        _ => false,
    }
}

/// Canonical form of a document for hashing. The field order is the serialization order.
#[derive(Serialize)]
struct Canon<'a> {
    module: &'a str,
    kind: &'a str,
    reference: &'a str,
    updated_at: Timestamp,
    part: &'static str,
    anchor: &'a Option<Value>,
    title: &'a str,
    subtitle: &'a Option<String>,
    body: &'a str,
    keywords: &'a [String],
    facets: &'a BTreeMap<String, Value>,
    lang: &'static str,
    visibility: &'static str,
    acl_principals: &'a [Uuid],
    data_classes: &'a [String],
    affinity: &'a [Uuid],
    occurred_at: Option<Timestamp>,
    // Left out where they say nothing, so the hash of every other document stays as it was.
    #[serde(skip_serializing_if = "Option::is_none")]
    openers: &'a Option<Vec<String>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    plain: bool,
}

fn sorted<T: Ord>(mut items: Vec<T>) -> Vec<T> {
    items.sort_unstable();
    items.dedup();
    items
}

fn normalize_one(doc: SearchDoc, entity: &EntityKey<'_>) -> NormalizedDoc {
    let SearchDoc {
        part,
        anchor,
        title,
        subtitle,
        body,
        keywords,
        facets,
        lang_hint,
        acl,
        affinity,
        occurred_at,
        openers,
        plain,
        ..
    } = doc;
    let title = cut_chars(clean(&title), MAX_TITLE_CHARS);
    let subtitle = subtitle.map(|s| cut_chars(clean(&s), MAX_SUBTITLE_CHARS));
    let body = cut_bytes(clean(&body), MAX_BODY_BYTES);

    let mut kept: Vec<String> = Vec::new();
    for keyword in keywords {
        let keyword = cut_chars(clean(keyword.trim()), MAX_KEYWORD_CHARS).to_uppercase();
        if !keyword.is_empty() && !kept.contains(&keyword) {
            kept.push(keyword);
        }
        if kept.len() == MAX_KEYWORDS {
            break;
        }
    }
    let keyword_text = kept.join(" ");

    let mut flat = BTreeMap::new();
    for (name, value) in facets {
        if facet_name_ok(&name) && facet_value_ok(&value) {
            flat.insert(name, value);
        } else {
            // Names the entity and the facet, never the value (ADR-0019).
            tracing::warn!(
                reference = entity.reference,
                facet = %name,
                "facet dropped: not a flat string, number or boolean within its limits"
            );
        }
    }

    let DocAcl {
        visibility,
        principals,
        data_classes,
    } = acl;
    let visibility = visibility.as_str();
    let acl_principals = sorted(principals);
    let data_classes = sorted(
        data_classes
            .into_iter()
            .map(|c| c.as_str().to_owned())
            .collect(),
    );
    let affinity = sorted(affinity);
    let openers = openers.map(|list| sorted(list.iter().map(ToString::to_string).collect()));
    let anchor = anchor.as_ref().map(anchor_json);
    let lang = lang_hint.unwrap_or(Lang::Simple);

    let canon = Canon {
        module: entity.module,
        kind: entity.kind,
        reference: entity.reference,
        updated_at: entity.updated_at,
        part: part.as_str(),
        anchor: &anchor,
        title: &title,
        subtitle: &subtitle,
        body: &body,
        keywords: &kept,
        facets: &flat,
        lang: lang.config(),
        visibility,
        acl_principals: &acl_principals,
        data_classes: &data_classes,
        affinity: &affinity,
        occurred_at,
        openers: &openers,
        plain,
    };
    // Serializing plain strings, numbers and options cannot fail.
    let json = serde_json::to_vec(&canon).unwrap_or_default();
    let sha256 = Sha256::digest(&json).to_vec();

    NormalizedDoc {
        part,
        anchor,
        title,
        subtitle,
        body,
        keywords: kept,
        keyword_text,
        facets: flat,
        lang,
        visibility,
        acl_principals,
        data_classes,
        affinity,
        occurred_at,
        openers,
        plain,
        sha256,
    }
}

fn anchor_json(anchor: &Anchor) -> Value {
    serde_json::to_value(anchor).unwrap_or(Value::Null)
}

/// Validates and normalizes one entity's documents.
///
/// # Errors
/// [`TooManyDocs`] when the set is larger than [`MAX_DOCS`].
pub(crate) fn normalize(
    docs: Vec<SearchDoc>,
    entity: &EntityKey<'_>,
) -> Result<Vec<NormalizedDoc>, TooManyDocs> {
    if docs.len() > MAX_DOCS {
        return Err(TooManyDocs { count: docs.len() });
    }
    Ok(docs
        .into_iter()
        .map(|doc| normalize_one(doc, entity))
        .collect())
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wrapt_core::principal::DataClass;

    use super::*;

    fn entity() -> EntityKey<'static> {
        EntityKey {
            module: "widgets",
            kind: "widget",
            reference: "WG-1",
            updated_at: "2026-10-20T10:00:00Z".parse().expect("timestamp"),
        }
    }

    fn one(doc: SearchDoc) -> NormalizedDoc {
        normalize(vec![doc], &entity())
            .expect("normalizes")
            .remove(0)
    }

    fn doc() -> SearchDoc {
        SearchDoc::main("Northwind pilot", DocAcl::org())
    }

    #[test]
    fn long_text_is_cut_at_character_boundaries() {
        let d = one(doc()
            .with_subtitle("\u{e9}".repeat(300))
            .with_body("\u{e9}".repeat(40_000)));
        assert_eq!(d.subtitle.as_deref().map(|s| s.chars().count()), Some(200));
        assert!(d.body.len() <= MAX_BODY_BYTES);
        assert_eq!(
            d.body.len(),
            MAX_BODY_BYTES,
            "two-byte characters fill 32 KiB exactly"
        );
        let d =
            one(SearchDoc::main("t".repeat(900), DocAcl::org())
                .with_body("\u{1f600}".repeat(10_000)));
        assert_eq!(d.title.chars().count(), 500);
        assert!(d.body.len() <= MAX_BODY_BYTES && d.body.len().is_multiple_of(4));
    }

    #[test]
    fn reserved_characters_are_stripped() {
        let d =
            one(SearchDoc::main("a\u{e000}b\u{e001}c\0d", DocAcl::org()).with_body("x\u{e000}y"));
        assert_eq!(d.title, "abcd");
        assert_eq!(d.body, "xy");
    }

    #[test]
    fn keywords_are_uppercased_bounded_and_joined() {
        let many: Vec<String> = (0..80).map(|i| format!("alias-{i}")).collect();
        let d = one(doc().with_keywords(many));
        assert_eq!(d.keywords.len(), MAX_KEYWORDS);
        assert_eq!(d.keywords[0], "ALIAS-0");
        let d = one(doc().with_keywords(["legacy-77", " Legacy-77 ", "", &"k".repeat(150)]));
        assert_eq!(d.keywords.len(), 2, "duplicates and empties are dropped");
        assert_eq!(d.keywords[1].chars().count(), MAX_KEYWORD_CHARS);
        assert_eq!(d.keyword_text, format!("LEGACY-77 {}", "K".repeat(100)));
    }

    #[test]
    fn only_flat_bounded_facets_survive() {
        let d = one(doc()
            .with_facet("status", "open")
            .with_facet("points", 3)
            .with_facet("done", false)
            .with_facet("nested", json!({"a": 1}))
            .with_facet("list", json!([1, 2]))
            .with_facet("nothing", Value::Null)
            .with_facet("huge", "x".repeat(MAX_FACET_BYTES + 1))
            .with_facet("exactly", "x".repeat(MAX_FACET_BYTES))
            .with_facet("Bad-Name", "x"));
        let names: Vec<&str> = d.facets.keys().map(String::as_str).collect();
        assert_eq!(names, ["done", "exactly", "points", "status"]);
        assert_eq!(d.facets["points"], json!(3));
    }

    #[test]
    fn a_dropped_facet_is_logged_without_its_value() {
        // The warning carries the reference and the facet name; the value is never an argument.
        let d = one(doc().with_facet("nested", json!({"secret": "do-not-log"})));
        assert!(d.facets.is_empty());
    }

    #[test]
    fn the_hash_ignores_order_and_duplicates_but_not_content() {
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let first = one(SearchDoc::main("T", DocAcl::restricted(vec![a, b, a]))
            .with_facet("s", "x")
            .with_facet("a", 1));
        let second = one(SearchDoc::main("T", DocAcl::restricted(vec![b, a]))
            .with_facet("a", 1)
            .with_facet("s", "x"));
        assert_eq!(first.sha256, second.sha256);
        assert_eq!(first.sha256.len(), 32);
        let other_acl = one(SearchDoc::main("T", DocAcl::restricted(vec![a]))
            .with_facet("a", 1)
            .with_facet("s", "x"));
        assert_ne!(first.sha256, other_acl.sha256);
        let class = one(SearchDoc::main(
            "T",
            DocAcl::restricted(vec![a, b]).with_data_class(DataClass::CrmPii),
        )
        .with_facet("a", 1)
        .with_facet("s", "x"));
        assert_ne!(first.sha256, class.sha256);
        let other_title = one(SearchDoc::main("U", DocAcl::restricted(vec![a, b]))
            .with_facet("a", 1)
            .with_facet("s", "x"));
        assert_ne!(first.sha256, other_title.sha256);
    }

    #[test]
    fn the_hash_covers_the_entity_and_the_anchor() {
        let plain = one(doc());
        let moved = normalize(
            vec![doc()],
            &EntityKey {
                reference: "WG-2",
                ..entity()
            },
        )
        .expect("ok")
        .remove(0);
        assert_ne!(plain.sha256, moved.sha256);
        let later = normalize(
            vec![doc()],
            &EntityKey {
                updated_at: "2026-10-21T10:00:00Z".parse().expect("ts"),
                ..entity()
            },
        )
        .expect("ok")
        .remove(0);
        assert_ne!(plain.sha256, later.sha256);
        let anchored = one(doc().with_part(Part::Topic, Some(Anchor::Topic { t_ms: 5 })));
        assert_ne!(plain.sha256, anchored.sha256);
        assert_eq!(anchored.anchor, Some(json!({"type": "topic", "t_ms": 5})));
    }

    #[test]
    fn language_defaults_to_simple() {
        assert_eq!(one(doc()).lang, Lang::Simple);
        assert_eq!(one(doc().with_lang(Lang::German)).lang, Lang::German);
    }

    #[test]
    fn at_most_two_hundred_documents() {
        let docs = |n: usize| (0..n).map(|_| doc()).collect::<Vec<_>>();
        assert_eq!(normalize(docs(200), &entity()).expect("ok").len(), 200);
        assert_eq!(
            normalize(docs(201), &entity()).unwrap_err(),
            TooManyDocs { count: 201 }
        );
    }
}
