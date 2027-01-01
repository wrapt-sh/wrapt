//! The provider contract (C12): what a module tells the index about its entities.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;
use wrapt_core::principal::{DataClass, Opener};
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, Timestamp};

use crate::error::ProviderError;

/// Gives the platform indexer the documents of a module's entities.
///
/// Modules never write the index. The indexer calls [`documents`](Self::documents) after an event
/// the provider declared in [`triggers`](Self::triggers), and [`list_ids`](Self::list_ids) while
/// backfilling a kind. Both run with a system [`Ctx`] and read the module's own tables.
#[wrapt_core::contract(remote = "search")]
#[async_trait]
pub trait SearchProvider: Send + Sync {
    /// The owning module, e.g. `tasks`.
    #[in_process = "said once, when the provider is registered"]
    fn module(&self) -> &'static str;

    /// The graph entity types this provider indexes, e.g. `["sample"]`.
    #[in_process = "said once, when the provider is registered"]
    fn kinds(&self) -> &'static [&'static str];

    /// The reference prefixes of those entities, e.g. `["T"]`; events are routed by the prefix
    /// of their subject.
    #[in_process = "said once, when the provider is registered"]
    fn prefixes(&self) -> &'static [&'static str];

    /// The event types that re-index their subject.
    #[in_process = "said once, when the provider is registered"]
    fn triggers(&self) -> &'static [&'static str];

    /// Whether another program has the documents. It may be away, so an event never waits for its
    /// answer: the entity waits in the queue. The default is no.
    #[in_process = "about the provider itself"]
    fn remote(&self) -> bool {
        false
    }

    /// The full, current set of documents of one entity. `None` or an empty set means the entity
    /// is gone: its documents are deleted.
    async fn documents(
        &self,
        cx: &Ctx,
        entity_id: Uuid,
    ) -> Result<Option<EntityDocs>, ProviderError>;

    /// [`documents`](Self::documents) plus an optional hold: something the indexer keeps until
    /// its own transaction has committed (or failed) and then drops. A module that must not
    /// change under an indexing in flight, such as one that purges its data, keeps a lock in the
    /// hold. The default has no hold.
    #[in_process = "the hold is a lock in the program of the provider"]
    async fn documents_held(
        &self,
        cx: &Ctx,
        entity_id: Uuid,
    ) -> Result<(Option<EntityDocs>, Option<IndexHold>), ProviderError> {
        Ok((self.documents(cx, entity_id).await?, None))
    }

    /// Other entities that `event_type` on `entity_id` changed, which the indexer re-indexes
    /// after the subject: a trash batch moves a whole subtree with one event. The default is
    /// none. Also asked of a provider that lists `event_type` among its triggers but does not own
    /// the event's subject (a deal event for the provider of its company): `entity_id` is then the
    /// subject's id, and the ids returned must be entities of the asked provider.
    async fn also_affected(
        &self,
        _cx: &Ctx,
        _event_type: &str,
        _entity_id: Uuid,
    ) -> Result<Vec<Uuid>, ProviderError> {
        Ok(Vec::new())
    }

    /// The ids of the entities of `kind`, ascending, after `after`, at most `limit`.
    async fn list_ids(
        &self,
        cx: &Ctx,
        kind: &str,
        after: Option<Uuid>,
        limit: u32,
    ) -> Result<Vec<Uuid>, ProviderError>;
}

/// What a provider keeps alive while the indexer writes the documents it returned (see
/// [`SearchProvider::documents_held`]); dropped after the indexer's commit.
pub type IndexHold = Box<dyn std::any::Any + Send>;

/// The documents of one entity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityDocs {
    /// The entity's canonical reference, e.g. `T-12`.
    pub reference: Ref,
    /// The entity type.
    pub kind: String,
    /// The entity's version. The indexer ignores a set older than the one it holds.
    pub source_version: i64,
    /// When the entity last changed.
    pub updated_at: Timestamp,
    /// The documents; at most 200.
    pub docs: Vec<SearchDoc>,
}

/// Which part of an entity a document stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    /// The entity itself.
    Main,
    /// A transcript segment.
    Segment,
    /// A block of a note.
    Block,
    /// A message of a thread or conversation.
    Message,
    /// A topic of a meeting.
    Topic,
    /// A decision.
    Decision,
}

impl Part {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Segment => "segment",
            Self::Block => "block",
            Self::Message => "message",
            Self::Topic => "topic",
            Self::Decision => "decision",
        }
    }

    /// Reads the stored value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        [
            Self::Main,
            Self::Segment,
            Self::Block,
            Self::Message,
            Self::Topic,
            Self::Decision,
        ]
        .into_iter()
        .find(|p| p.as_str() == s)
    }
}

/// Where in the entity a document points (ADR-0008's anchors).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Anchor {
    /// A transcript segment.
    Segment {
        /// Start, in milliseconds.
        t_ms: u64,
        /// End, in milliseconds.
        end_ms: u64,
        /// The speaker's reference, e.g. `P-12`.
        speaker: Option<String>,
    },
    /// A block of a note.
    Block {
        /// The block's stable id.
        block_id: String,
    },
    /// A message.
    Message {
        /// The message's id.
        msg_id: String,
    },
    /// A topic.
    Topic {
        /// Start, in milliseconds.
        t_ms: u64,
    },
    /// A decision.
    Decision {
        /// Start, in milliseconds.
        t_ms: u64,
    },
}

impl Anchor {
    /// The anchor as a reference suffix: `@HH:MM:SS` for time anchors, `#<id>` for blocks and
    /// messages.
    #[must_use]
    pub fn suffix(&self) -> String {
        match self {
            Self::Segment { t_ms, .. } | Self::Topic { t_ms } | Self::Decision { t_ms } => {
                let total = t_ms / 1000;
                format!(
                    "@{:02}:{:02}:{:02}",
                    total / 3600,
                    total / 60 % 60,
                    total % 60
                )
            }
            Self::Block { block_id } => format!("#{block_id}"),
            Self::Message { msg_id } => format!("#{msg_id}"),
        }
    }
}

/// The language of a document's text, which selects its text search configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lang {
    /// No stemming.
    Simple,
    /// English.
    English,
    /// German.
    German,
    /// Russian.
    Russian,
}

impl Lang {
    /// The text search configuration, qualified (`search.english`).
    #[must_use]
    pub const fn config(self) -> &'static str {
        match self {
            Self::Simple => "search.simple",
            Self::English => "search.english",
            Self::German => "search.german",
            Self::Russian => "search.russian",
        }
    }
}

/// Who may see an entity's documents (a snapshot of `graph.entity.visibility`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    /// Every member of the organisation.
    Org,
    /// Only the listed principals.
    Restricted,
}

impl Visibility {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Org => "org",
            Self::Restricted => "restricted",
        }
    }
}

/// The access columns of a document (ADR-0009).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DocAcl {
    /// `org` or `restricted`.
    pub visibility: Visibility,
    /// Users, groups and membership sets that may read a restricted document.
    pub principals: Vec<Uuid>,
    /// Data classes a reader must hold; an empty list needs none.
    pub data_classes: Vec<DataClass>,
}

impl DocAcl {
    /// Visible to the whole organisation, no data class.
    #[must_use]
    pub const fn org() -> Self {
        Self {
            visibility: Visibility::Org,
            principals: Vec::new(),
            data_classes: Vec::new(),
        }
    }

    /// Visible to `principals` only.
    #[must_use]
    pub const fn restricted(principals: Vec<Uuid>) -> Self {
        Self {
            visibility: Visibility::Restricted,
            principals,
            data_classes: Vec::new(),
        }
    }

    /// Requires `class` of every reader.
    #[must_use]
    pub fn with_data_class(mut self, class: DataClass) -> Self {
        self.data_classes.push(class);
        self
    }
}

/// One searchable document of an entity. Build it with [`SearchDoc::main`] and the setters; the
/// struct is `#[non_exhaustive]` so fields (Phase 3's embedding mode) can be added.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SearchDoc {
    /// Which part of the entity this is.
    pub part: Part,
    /// Where in the entity it points.
    pub anchor: Option<Anchor>,
    /// The title (cut to 500 characters by the indexer).
    pub title: String,
    /// The second line shown in the palette (cut to 200 characters).
    pub subtitle: Option<String>,
    /// The text (cut to 32 KiB).
    pub body: String,
    /// Other keys and aliases of the entity (at most 50, 100 characters each); matched exactly,
    /// case-insensitively, and by trigram.
    pub keywords: Vec<String>,
    /// Facets: flat strings, numbers or booleans of at most 1 KiB each.
    pub facets: Map<String, Value>,
    /// The language of the text; `None` means `simple`.
    pub lang_hint: Option<Lang>,
    /// Who may see it.
    pub acl: DocAcl,
    /// The users the entity is "theirs" for (owner, assignee, participants).
    pub affinity: Vec<Uuid>,
    /// When the thing happened (meetings, messages), for recency.
    pub occurred_at: Option<Timestamp>,
    /// Who opens this document of a person or a company (ADR-0126 section 9); a reader needs one
    /// of them besides `acl`. `None` for every other entity.
    pub openers: Option<Vec<Opener>>,
    /// The document only repeats what the entity's other documents say to a reader of those: a
    /// result shows it when none of them was found.
    pub plain: bool,
}

impl SearchDoc {
    /// The `main` document of an entity: just a title and an ACL.
    #[must_use]
    pub fn main(title: impl Into<String>, acl: DocAcl) -> Self {
        Self {
            part: Part::Main,
            anchor: None,
            title: title.into(),
            subtitle: None,
            body: String::new(),
            keywords: Vec::new(),
            facets: Map::new(),
            lang_hint: None,
            acl,
            affinity: Vec::new(),
            occurred_at: None,
            openers: None,
            plain: false,
        }
    }

    /// Makes this a document of another part, optionally anchored.
    #[must_use]
    pub fn with_part(mut self, part: Part, anchor: Option<Anchor>) -> Self {
        self.part = part;
        self.anchor = anchor;
        self
    }

    /// Sets the second line.
    #[must_use]
    pub fn with_subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    /// Sets the text.
    #[must_use]
    pub fn with_body(mut self, body: impl Into<String>) -> Self {
        self.body = body.into();
        self
    }

    /// Sets the keywords.
    #[must_use]
    pub fn with_keywords<I, S>(mut self, keywords: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.keywords = keywords.into_iter().map(Into::into).collect();
        self
    }

    /// Sets one facet.
    #[must_use]
    pub fn with_facet(mut self, name: impl Into<String>, value: impl Into<Value>) -> Self {
        self.facets.insert(name.into(), value.into());
        self
    }

    /// Sets the language.
    #[must_use]
    pub const fn with_lang(mut self, lang: Lang) -> Self {
        self.lang_hint = Some(lang);
        self
    }

    /// Sets the users the entity is "theirs" for.
    #[must_use]
    pub fn with_affinity(mut self, users: Vec<Uuid>) -> Self {
        self.affinity = users;
        self
    }

    /// Sets who opens the document.
    #[must_use]
    pub fn with_openers(mut self, openers: Vec<Opener>) -> Self {
        self.openers = Some(openers);
        self
    }

    /// Makes this a document that gives way to the entity's others.
    #[must_use]
    pub const fn plain(mut self) -> Self {
        self.plain = true;
        self
    }

    /// Sets when the thing happened.
    #[must_use]
    pub const fn with_occurred_at(mut self, at: Timestamp) -> Self {
        self.occurred_at = Some(at);
        self
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    #[rstest]
    #[case(Anchor::Segment { t_ms: 130_000, end_ms: 140_000, speaker: None }, "@00:02:10")]
    #[case(Anchor::Topic { t_ms: 3_725_000 }, "@01:02:05")]
    #[case(Anchor::Decision { t_ms: 0 }, "@00:00:00")]
    #[case(Anchor::Segment { t_ms: 360_000_000, end_ms: 0, speaker: None }, "@100:00:00")]
    #[case(Anchor::Block { block_id: "b_7Kx".into() }, "#b_7Kx")]
    #[case(Anchor::Message { msg_id: "m12".into() }, "#m12")]
    fn anchors_render_the_ref_grammar(#[case] anchor: Anchor, #[case] suffix: &str) {
        assert_eq!(anchor.suffix(), suffix);
    }

    #[test]
    fn a_main_doc_has_safe_defaults() {
        let doc = SearchDoc::main("Northwind pilot", DocAcl::org());
        assert_eq!(doc.part, Part::Main);
        assert!(doc.anchor.is_none() && doc.body.is_empty() && doc.keywords.is_empty());
        assert!(doc.facets.is_empty() && doc.lang_hint.is_none() && doc.affinity.is_empty());
    }

    #[test]
    fn setters_compose() {
        let user = Uuid::now_v7();
        let doc = SearchDoc::main(
            "Pilot",
            DocAcl::restricted(vec![user]).with_data_class(DataClass::CrmPii),
        )
        .with_part(
            Part::Block,
            Some(Anchor::Block {
                block_id: "b1".into(),
            }),
        )
        .with_subtitle("Oct 16")
        .with_body("text")
        .with_keywords(["WG-9", "legacy-77"])
        .with_facet("status", "open")
        .with_facet("points", 3)
        .with_lang(Lang::German)
        .with_affinity(vec![user]);
        assert_eq!(doc.part, Part::Block);
        assert_eq!(doc.keywords, vec!["WG-9", "legacy-77"]);
        assert_eq!(doc.facets["status"], json!("open"));
        assert_eq!(doc.facets["points"], json!(3));
        assert_eq!(doc.lang_hint.map(Lang::config), Some("search.german"));
        assert_eq!(doc.acl.visibility, Visibility::Restricted);
        assert_eq!(doc.acl.data_classes, vec![DataClass::CrmPii]);
    }

    #[test]
    fn parts_round_trip_through_their_stored_names() {
        for p in [
            Part::Main,
            Part::Segment,
            Part::Block,
            Part::Message,
            Part::Topic,
            Part::Decision,
        ] {
            assert_eq!(Part::parse(p.as_str()), Some(p));
        }
        assert_eq!(Part::parse("nope"), None);
    }

    #[test]
    fn an_anchor_serializes_with_a_type_tag() {
        let v = serde_json::to_value(Anchor::Topic { t_ms: 5 }).expect("json");
        assert_eq!(v, json!({"type": "topic", "t_ms": 5}));
    }
}
