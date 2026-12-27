//! The document model: ProseMirror JSON, serde-identical.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The Yjs identity of a block element: the `ID` (client, clock) of its `XmlElement`.
///
/// It is unique and stable across edits, loads and compaction, unlike the public block id, which
/// is only a hint (ADR-0033 Decision 6). It is never part of the JSON form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct YId {
    /// The client id of the item that created the element.
    pub client: u64,
    /// The clock of that item.
    pub clock: u32,
}

/// A mark on a text node or an inline atom, e.g. `bold` or `link` with an `href`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Mark {
    /// The mark name. Unknown names are kept.
    pub r#type: String,
    /// The mark attributes; omitted from JSON when empty.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub attrs: Map<String, Value>,
}

impl Mark {
    /// A mark without attributes.
    #[must_use]
    pub fn new(r#type: &str) -> Self {
        Self {
            r#type: r#type.to_owned(),
            attrs: Map::new(),
        }
    }

    /// A `link` mark.
    #[must_use]
    pub fn link(href: &str) -> Self {
        let mut mark = Self::new("link");
        mark.attrs.insert("href".to_owned(), Value::from(href));
        mark
    }
}

/// A ProseMirror node in JSON form. Fields that are empty or absent are not serialized, exactly
/// as in the golden fixtures; unknown node types, attributes and marks survive a round trip.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Node {
    /// The node type name (`paragraph`, `text`, ...). Unknown names are kept.
    pub r#type: String,
    /// The attributes; omitted from JSON when empty.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub attrs: Map<String, Value>,
    /// The children; omitted from JSON when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content: Vec<Node>,
    /// The marks of a text node or inline atom, in schema rank order; omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<Mark>,
    /// The text of a `text` node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The Yjs identity of the block, when the node was read from a Yjs document. Never
    /// serialized and ignored by `PartialEq`-based JSON comparisons only through [`Node::json_eq`].
    #[serde(skip)]
    pub yid: Option<YId>,
}

impl Node {
    /// A node of this type with no attributes, content or marks.
    #[must_use]
    pub fn new(r#type: &str) -> Self {
        Self {
            r#type: r#type.to_owned(),
            ..Self::default()
        }
    }

    /// A node with children.
    #[must_use]
    pub fn with_content(r#type: &str, content: Vec<Node>) -> Self {
        Self {
            content,
            ..Self::new(r#type)
        }
    }

    /// A text node without marks.
    #[must_use]
    pub fn text(text: &str) -> Self {
        Self {
            text: Some(text.to_owned()),
            ..Self::new("text")
        }
    }

    /// This node with an attribute set (builder style).
    #[must_use]
    pub fn attr(mut self, name: &str, value: impl Into<Value>) -> Self {
        self.attrs.insert(name.to_owned(), value.into());
        self
    }

    /// This node with the marks given by name, in the order given (builder style).
    #[must_use]
    pub fn marked(mut self, marks: Vec<Mark>) -> Self {
        self.marks = marks;
        self
    }

    /// The string attribute `name`, if present and a string.
    #[must_use]
    pub fn str_attr(&self, name: &str) -> Option<&str> {
        self.attrs.get(name).and_then(Value::as_str)
    }

    /// The public block id (`id` attribute), if any.
    #[must_use]
    pub fn id(&self) -> Option<&str> {
        self.str_attr("id").filter(|id| !id.is_empty())
    }

    /// Equality of the JSON forms: like `==` but ignoring the Yjs identities.
    #[must_use]
    pub fn json_eq(&self, other: &Node) -> bool {
        self.r#type == other.r#type
            && self.attrs == other.attrs
            && self.marks == other.marks
            && self.text == other.text
            && self.content.len() == other.content.len()
            && self
                .content
                .iter()
                .zip(&other.content)
                .all(|(a, b)| a.json_eq(b))
    }

    /// Parses ProseMirror JSON text.
    ///
    /// # Errors
    /// Returns the `serde_json` error when the text is not a node.
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// The ProseMirror JSON text of this node.
    ///
    /// # Errors
    /// Serialization of a node cannot fail in practice; the error is passed through.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}
