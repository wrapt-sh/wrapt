//! The response of a query (ADR-0011's example, plan section D9).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// The marked ranges of a hit, `[start, end)` in UTF-16 code units (what the SPA indexes).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct Highlights {
    /// Ranges in the title.
    #[serde(default)]
    pub title: Vec<[u32; 2]>,
    /// Ranges in the snippet.
    #[serde(default)]
    pub snippet: Vec<[u32; 2]>,
}

/// The facets the palette renders next to a hit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct Chip {
    /// The `status` facet as text, or null.
    pub status: Option<String>,
}

/// One entity in the results.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct SearchHit {
    /// The entity's reference, e.g. `M-41`.
    #[serde(rename = "ref")]
    #[schema(rename = "ref")]
    #[schemars(rename = "ref")]
    pub reference: String,
    /// The entity type, e.g. `meeting`.
    pub kind: String,
    /// The title (at most 500 characters).
    pub title: String,
    /// The second line (at most 200 characters).
    pub subtitle: Option<String>,
    /// A fragment of the body around the match (at most 400 characters), or null.
    pub snippet: Option<String>,
    /// The best matching part as a reference with an anchor, e.g. `M-41@00:02:10`.
    pub anchor: Option<String>,
    /// The anchor's fields, e.g. `{"t_ms": 130000}`.
    #[schema(value_type = Option<Object>)]
    pub anchor_detail: Option<serde_json::Value>,
    /// Marked ranges.
    pub highlights: Highlights,
    /// Facets for display.
    pub chip: Chip,
    /// Up to two more anchors from the entity's other parts.
    #[serde(default)]
    pub more_anchors: Vec<String>,
    /// The relevance score; it changes only when the entity's own documents change.
    pub score: f64,
}

/// The hits of one kind (`group=kind`) or the whole flat list (`group=none`, `kind` null).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct SearchGroup {
    /// The kind, or null for the flat list.
    pub kind: Option<String>,
    /// A lower bound of the visible matches among the candidates.
    pub total_estimate: u32,
    /// The hits, best first.
    pub items: Vec<SearchHit>,
    /// Continues this group, or null.
    pub next_cursor: Option<String>,
}

/// The answer to a query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct SearchResults {
    /// The groups, ordered by their best item.
    pub groups: Vec<SearchGroup>,
    /// Continues a `group=none` list, or null.
    pub next_cursor: Option<String>,
    /// True when a size budget cut the page (set by the MCP tool; the service sends false).
    #[serde(default)]
    pub truncated: bool,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// The example response of ADR-0011 (API section), plus `truncated`.
    fn adr_example() -> serde_json::Value {
        json!({
          "groups": [{"kind": "meeting", "total_estimate": 7, "next_cursor": null, "items": [{
            "ref": "M-41", "kind": "meeting", "title": "Northwind: pilot week 3",
            "subtitle": "Oct 16 \u{b7} Zoom",
            "snippet": "\u{2026}reviewers want the list, with links\u{2026}",
            "anchor": "M-41@00:02:10", "anchor_detail": {"t_ms": 130000, "speaker": "P-12"},
            "highlights": {"title": [], "snippet": [[3, 12]]},
            "chip": {"status": null}, "more_anchors": ["M-41@00:03:15"], "score": 12.4}]}],
          "next_cursor": null, "truncated": false})
    }

    #[test]
    fn the_adr_example_round_trips() {
        let results: SearchResults = serde_json::from_value(adr_example()).expect("parses");
        let hit = &results.groups[0].items[0];
        assert_eq!(hit.reference, "M-41");
        assert_eq!(hit.highlights.snippet, vec![[3, 12]]);
        assert_eq!(hit.more_anchors, vec!["M-41@00:03:15"]);
        assert_eq!(
            serde_json::to_value(&results).expect("serializes"),
            adr_example()
        );
    }

    #[test]
    fn truncated_defaults_to_false() {
        let mut v = adr_example();
        v.as_object_mut().expect("object").remove("truncated");
        let results: SearchResults = serde_json::from_value(v).expect("parses");
        assert!(!results.truncated);
    }

    #[test]
    fn the_schemas_name_the_ref_field() {
        let schema = serde_json::to_value(schemars::schema_for!(SearchHit)).expect("schema");
        assert!(schema["properties"]["ref"].is_object(), "{schema}");
        let oapi =
            serde_json::to_value(<SearchHit as utoipa::PartialSchema>::schema()).expect("schema");
        assert!(oapi["properties"]["ref"].is_object(), "{oapi}");
    }
}
