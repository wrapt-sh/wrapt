//! The `harness-doc` v1 schema (ADR-0033, WK0 plan 4.2): nodes, groups, content expressions,
//! attributes with defaults and the ordered marks. `tests/registry.rs` (Group B) compares this
//! table with WK0's registry file.

use serde_json::Value;

/// The default of an attribute.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Default {
    /// No default: the attribute must be given.
    Required,
    /// `null`.
    Null,
    /// A number.
    Num(i64),
    /// A boolean.
    Bool(bool),
    /// A string.
    Str(&'static str),
}

impl Default {
    /// The default as JSON, or `None` for a required attribute.
    #[must_use]
    pub fn value(self) -> Option<Value> {
        match self {
            Default::Required => None,
            Default::Null => Some(Value::Null),
            Default::Num(n) => Some(Value::from(n)),
            Default::Bool(b) => Some(Value::Bool(b)),
            Default::Str(s) => Some(Value::from(s)),
        }
    }
}

/// An attribute of a node or mark.
#[derive(Debug, Clone, Copy)]
pub struct AttrSpec {
    /// The attribute name.
    pub name: &'static str,
    /// The registry type: `string`, `number`, `boolean`, `array` joined by `|` (`null` allowed
    /// when listed).
    pub ty: &'static str,
    /// The default.
    pub default: Default,
    /// Allowed values (`None` entries stand for `null`), when restricted.
    pub values: Option<&'static [Option<&'static str>]>,
}

/// A node type.
#[derive(Debug, Clone, Copy)]
pub struct NodeSpec {
    /// The node name.
    pub name: &'static str,
    /// Space-separated groups (`block`, `inline`, `list`), empty for none.
    pub group: &'static str,
    /// The content expression (`block+`, `inline*`, `paragraph block*`, ...), empty for a leaf.
    pub content: &'static str,
    /// Whether the node is inline.
    pub inline: bool,
    /// Whether the node is an atom.
    pub atom: bool,
    /// Whether marks are allowed on it: false only for `codeBlock` (`marks: ""`).
    pub allows_marks: bool,
    /// The attributes.
    pub attrs: &'static [AttrSpec],
}

/// A mark type.
#[derive(Debug, Clone, Copy)]
pub struct MarkSpec {
    /// The mark name.
    pub name: &'static str,
    /// The attributes.
    pub attrs: &'static [AttrSpec],
}

const fn attr(name: &'static str, ty: &'static str, default: Default) -> AttrSpec {
    AttrSpec {
        name,
        ty,
        default,
        values: None,
    }
}

const ID: AttrSpec = attr("id", "string|null", Default::Null);
const ID_ONLY: &[AttrSpec] = &[ID];
const NONE: &[AttrSpec] = &[];

const ALIGN: AttrSpec = AttrSpec {
    name: "align",
    ty: "string|null",
    default: Default::Null,
    values: Some(&[Some("left"), Some("center"), Some("right"), None]),
};
const CELL_ATTRS: &[AttrSpec] = &[
    attr("colspan", "number", Default::Num(1)),
    attr("rowspan", "number", Default::Num(1)),
    attr("colwidth", "array|null", Default::Null),
    ALIGN,
];

const fn node(
    name: &'static str,
    group: &'static str,
    content: &'static str,
    attrs: &'static [AttrSpec],
) -> NodeSpec {
    NodeSpec {
        name,
        group,
        content,
        inline: false,
        atom: content.is_empty(),
        allows_marks: true,
        attrs,
    }
}

const fn inline_atom(
    name: &'static str,
    group: &'static str,
    attrs: &'static [AttrSpec],
) -> NodeSpec {
    NodeSpec {
        name,
        group,
        content: "",
        inline: true,
        atom: true,
        allows_marks: true,
        attrs,
    }
}

/// The nodes of `harness-doc` v1, in registry order.
pub const NODES: &[NodeSpec] = &[
    node("doc", "", "block+", NONE),
    inline_atom("text", "inline", NONE),
    node("paragraph", "block", "inline*", ID_ONLY),
    node(
        "heading",
        "block",
        "inline*",
        &[ID, attr("level", "number", Default::Num(1))],
    ),
    node("blockquote", "block", "block+", ID_ONLY),
    node("bulletList", "block list", "listItem+", ID_ONLY),
    node(
        "orderedList",
        "block list",
        "listItem+",
        &[ID, attr("start", "number", Default::Num(1))],
    ),
    node("listItem", "", "paragraph block*", ID_ONLY),
    node("taskList", "block list", "taskItem+", ID_ONLY),
    node(
        "taskItem",
        "",
        "paragraph block*",
        &[ID, attr("checked", "boolean", Default::Bool(false))],
    ),
    NodeSpec {
        allows_marks: false,
        ..node(
            "codeBlock",
            "block",
            "text*",
            &[ID, attr("language", "string|null", Default::Null)],
        )
    },
    node("horizontalRule", "block", "", ID_ONLY),
    inline_atom("hardBreak", "inline", NONE),
    node("table", "block", "tableRow+", ID_ONLY),
    node("tableRow", "", "(tableCell | tableHeader)*", NONE),
    node("tableHeader", "", "paragraph", CELL_ATTRS),
    node("tableCell", "", "paragraph", CELL_ATTRS),
    node("details", "block", "detailsSummary detailsContent", ID_ONLY),
    node("detailsSummary", "", "text*", NONE),
    node("detailsContent", "", "block+", NONE),
    node(
        "callout",
        "block",
        "block+",
        &[
            ID,
            AttrSpec {
                name: "variant",
                ty: "string",
                default: Default::Str("info"),
                values: Some(&[
                    Some("info"),
                    Some("success"),
                    Some("warning"),
                    Some("danger"),
                ]),
            },
        ],
    ),
    inline_atom(
        "entityRef",
        "inline",
        &[
            attr("ref", "string", Default::Required),
            attr("label", "string|null", Default::Null),
        ],
    ),
    inline_atom(
        "mention",
        "inline",
        &[
            attr("user_id", "string|null", Default::Null),
            attr("handle", "string", Default::Required),
        ],
    ),
    atom_block(
        "entityCard",
        &[
            ID,
            attr("ref", "string", Default::Required),
            attr("display", "string", Default::Str("card")),
        ],
    ),
    atom_block(
        "childPage",
        &[ID, attr("note_id", "string", Default::Required)],
    ),
    atom_block(
        "harnessImage",
        &[
            ID,
            attr("file_id", "string", Default::Required),
            attr("alt", "string|null", Default::Null),
            attr("caption", "string|null", Default::Null),
            attr("width", "number|null", Default::Null),
        ],
    ),
    atom_block(
        "harnessFile",
        &[
            ID,
            attr("file_id", "string", Default::Required),
            attr("name", "string", Default::Required),
            attr("size", "number|null", Default::Null),
        ],
    ),
];

const fn atom_block(name: &'static str, attrs: &'static [AttrSpec]) -> NodeSpec {
    node(name, "block", "", attrs)
}

impl NodeSpec {
    /// Whether the node belongs to the group `group` (or is named so).
    #[must_use]
    pub fn in_group(&self, group: &str) -> bool {
        self.group.split(' ').any(|g| g == group)
    }

    /// Whether the node has an `id` attribute: the block nodes and list items.
    #[must_use]
    pub fn has_id(&self) -> bool {
        self.attrs.iter().any(|a| a.name == "id")
    }
}

const NO_ATTRS: &[AttrSpec] = &[];

/// The marks of `harness-doc` v1 in rank order: `link` outermost in the schema, `code` innermost.
pub const MARKS: &[MarkSpec] = &[
    MarkSpec {
        name: "link",
        attrs: &[attr("href", "string", Default::Required)],
    },
    MarkSpec {
        name: "bold",
        attrs: NO_ATTRS,
    },
    MarkSpec {
        name: "italic",
        attrs: NO_ATTRS,
    },
    MarkSpec {
        name: "underline",
        attrs: NO_ATTRS,
    },
    MarkSpec {
        name: "strike",
        attrs: NO_ATTRS,
    },
    MarkSpec {
        name: "highlight",
        attrs: NO_ATTRS,
    },
    MarkSpec {
        name: "code",
        attrs: NO_ATTRS,
    },
];

/// The node type `name`, if the schema has it.
#[must_use]
pub fn node_spec(name: &str) -> Option<&'static NodeSpec> {
    NODES.iter().find(|n| n.name == name)
}

/// The mark type `name`, if the schema has it.
#[must_use]
pub fn mark_spec(name: &str) -> Option<&'static MarkSpec> {
    MARKS.iter().find(|m| m.name == name)
}

/// The rank of a mark (its index in [`MARKS`]); unknown marks rank after all known ones.
#[must_use]
pub fn mark_rank(name: &str) -> usize {
    MARKS
        .iter()
        .position(|m| m.name == name)
        .unwrap_or(MARKS.len())
}

/// One item of a content expression: alternatives (node names or groups) with a repeat range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentItem {
    /// Node names or group names that may fill the item.
    pub alternatives: Vec<String>,
    /// Minimum repeat count.
    pub min: usize,
    /// Maximum repeat count (`usize::MAX` for unbounded).
    pub max: usize,
}

/// Parses a content expression such as `paragraph block*` or `(tableCell | tableHeader)*`.
#[must_use]
pub fn parse_content(expr: &str) -> Vec<ContentItem> {
    let mut items = Vec::new();
    let chars: Vec<char> = expr.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let mut alternatives = Vec::new();
        if chars[i] == '(' {
            let close = chars[i..]
                .iter()
                .position(|c| *c == ')')
                .map_or(chars.len(), |p| i + p);
            let inner: String = chars[i + 1..close].iter().collect();
            alternatives.extend(inner.split('|').map(|s| s.trim().to_owned()));
            i = close + 1;
        } else {
            let start = i;
            while i < chars.len() && !chars[i].is_whitespace() && !matches!(chars[i], '+' | '*') {
                i += 1;
            }
            alternatives.push(chars[start..i].iter().collect());
        }
        let (min, max) = match chars.get(i) {
            Some('+') => {
                i += 1;
                (1, usize::MAX)
            }
            Some('*') => {
                i += 1;
                (0, usize::MAX)
            }
            _ => (1, 1),
        };
        items.push(ContentItem {
            alternatives,
            min,
            max,
        });
    }
    items
}

/// Whether a child of type `child` may fill an item of a content expression.
fn fills(item: &ContentItem, child: &NodeSpec) -> bool {
    item.alternatives
        .iter()
        .any(|a| a == child.name || child.in_group(a))
}

/// Matches the child types `children` (known types only) against the content expression of
/// `parent`. Returns the index of the first child that does not fit (or `children.len()` when
/// content is missing at the end).
pub(crate) fn match_content(
    parent: &NodeSpec,
    children: &[&'static NodeSpec],
) -> Result<(), usize> {
    let items = parse_content(parent.content);
    let mut at = 0;
    for item in &items {
        let mut count = 0;
        while at < children.len() && count < item.max && fills(item, children[at]) {
            at += 1;
            count += 1;
        }
        if count < item.min {
            return Err(at);
        }
    }
    if at < children.len() { Err(at) } else { Ok(()) }
}
