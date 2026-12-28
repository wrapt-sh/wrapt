//! The JSON shapes of the peek and the candidates (ADR-0126 section 13): exactly what the peek
//! screen shows, snake_case. A value the reader may not see is `null` with `hidden.needs`.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::time::Timestamp;

/// What a reader would need to hold to see a value or a name: the data classes of its current
/// assertions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectoryHidden {
    /// Data class ids (`crm.pii`, `analytics.pii`, `revenue`, `<plugin>:<class>`).
    pub(crate) needs: Vec<String>,
}

/// A plugin that holds the record, with its display name and state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectoryKnownTo {
    /// The plugin id.
    pub(crate) plugin: String,
    /// The display name (the id for a plugin that is not installed).
    pub(crate) name: String,
    /// `enabled`, `disabled`, `maintenance` or `purged` (also for a plugin that is not
    /// installed any more). An off plugin is shown as off: its data is still held.
    pub(crate) state: String,
}

/// A plugin's name only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectoryPluginName {
    /// The plugin id.
    pub(crate) plugin: String,
    /// The display name.
    pub(crate) name: String,
}

/// One plugin's current assertion of an identifier or a relation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectorySource {
    /// The plugin id.
    pub(crate) plugin: String,
    /// The display name.
    pub(crate) name: String,
    /// The plugin's state.
    pub(crate) state: String,
    /// How it was asserted (`manual`, `form`, `meeting`, ...).
    pub(crate) method: String,
    /// Since when the assertion has held.
    pub(crate) since: Timestamp,
}

/// An identifier of the record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectoryIdentifier {
    /// `email`, `domain`, or the kind a plugin registered.
    pub(crate) kind: String,
    /// What people read for a kind a plugin registered; `null` for `email` and `domain`.
    pub(crate) label: Option<String>,
    /// The value; `null` when the reader holds no data class of its assertions.
    pub(crate) value: Option<String>,
    /// Whether it is the record's primary identifier of its kind.
    pub(crate) primary: bool,
    /// What opens a hidden value.
    pub(crate) hidden: Option<DirectoryHidden>,
    /// The plugins that assert it.
    pub(crate) sources: Vec<DirectorySource>,
}

/// A field a plugin added.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub(crate) struct DirectoryAttribute {
    /// `<plugin>.<field>`.
    pub(crate) key: String,
    /// What people read (the key, when the plugin no longer declares the field).
    pub(crate) label: String,
    /// `text`, `number`, `date`, `select`, `multi_select`, `user`, `ref`, `url` or `checkbox`;
    /// `null` when the plugin no longer declares the field.
    #[serde(rename = "type")]
    pub(crate) field_type: Option<String>,
    /// The value; `null` when the reader does not hold its data class.
    pub(crate) value: Option<serde_json::Value>,
    /// What opens a hidden value.
    pub(crate) hidden: Option<DirectoryHidden>,
    /// The plugin that set it.
    pub(crate) source: DirectorySource,
}

/// A value of a section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum DirectorySectionValue {
    /// Text.
    Text {
        /// The text.
        value: String,
    },
    /// A whole number.
    Number {
        /// The number.
        value: i64,
    },
    /// An amount of money.
    Money {
        /// The amount in the currency's minor unit.
        minor: i64,
        /// The currency (ISO 4217, lower case).
        currency: String,
    },
    /// A calendar date.
    Date {
        /// The date.
        value: wrapt_core::Date,
    },
}

impl From<wrapt_directory_api::SectionValue> for DirectorySectionValue {
    fn from(value: wrapt_directory_api::SectionValue) -> Self {
        use wrapt_directory_api::SectionValue;
        match value {
            SectionValue::Text(value) => Self::Text { value },
            SectionValue::Number(value) => Self::Number { value },
            SectionValue::Money { minor, currency } => Self::Money { minor, currency },
            SectionValue::Date(value) => Self::Date { value },
        }
    }
}

/// One line of a section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectorySectionField {
    /// A stable name.
    pub(crate) id: String,
    /// What people read.
    pub(crate) label: String,
    /// The value.
    pub(crate) value: DirectorySectionValue,
}

/// A section an enabled plugin shows on the record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectorySection {
    /// `<plugin>.<section>`.
    pub(crate) id: String,
    /// The plugin id.
    pub(crate) plugin: String,
    /// The plugin's display name.
    pub(crate) name: String,
    /// The heading.
    pub(crate) title: String,
    /// `false` when the plugin did not answer; `fields` is empty then.
    pub(crate) available: bool,
    /// The lines the reader may see.
    pub(crate) fields: Vec<DirectorySectionField>,
}

/// The body of `PATCH /directory/{ref}/attributes`.
#[derive(Debug, Clone, PartialEq, Deserialize, garde::Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DirectoryFieldsBody {
    /// The plugin's own fields by key, `<plugin>.<field>`; `null` removes one, and a field left
    /// out stays as it is.
    #[garde(skip)]
    pub(crate) attributes: std::collections::BTreeMap<String, serde_json::Value>,
}

/// A plugin's own fields on a record.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub(crate) struct DirectoryFields {
    /// The record.
    #[serde(rename = "ref")]
    pub(crate) reference: String,
    /// The fields the plugin set there.
    pub(crate) attributes: Vec<DirectoryAttribute>,
}

/// A related person or organization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectoryRelated {
    /// Its key, `P-n` or `C-n`.
    #[serde(rename = "ref")]
    pub(crate) reference: String,
    /// Its name; `null` when the reader may not see it.
    pub(crate) name: Option<String>,
}

/// A relation from the record (a person works at an organization).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectoryRelation {
    /// `works_at`, `belongs_to` or `billed_as`.
    pub(crate) kind: String,
    /// What it points at.
    pub(crate) target: DirectoryRelated,
    /// The plugins that assert it.
    pub(crate) sources: Vec<DirectorySource>,
}

/// A product account of an organization.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub(crate) struct DirectoryAccount {
    /// The account key (`toucan:ws_88`); `null` when hidden.
    pub(crate) value: Option<String>,
    /// What opens a hidden value.
    pub(crate) hidden: Option<DirectoryHidden>,
    /// The plugins that assert the link.
    pub(crate) sources: Vec<DirectorySource>,
    /// The fields plugins added to the account.
    pub(crate) attributes: Vec<DirectoryAttribute>,
}

/// Where a merged-away record went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectoryMergedInto {
    /// The merge record.
    pub(crate) merge_id: Uuid,
    /// The survivor's key.
    #[serde(rename = "ref")]
    pub(crate) reference: String,
    /// The survivor's name; `null` when the reader may not see it.
    pub(crate) name: Option<String>,
    /// When it was merged.
    pub(crate) at: Timestamp,
    /// The user who merged (the web shows their name).
    pub(crate) by: Uuid,
    /// Until when an administrator can undo it; `null` for everyone else and once it cannot be
    /// undone.
    pub(crate) undo_until: Option<Timestamp>,
}

/// A merge into the record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectoryMerge {
    /// The merge record.
    pub(crate) merge_id: Uuid,
    /// The record that was merged in.
    pub(crate) from: DirectoryRelated,
    /// When it was merged.
    pub(crate) at: Timestamp,
    /// The user who merged.
    pub(crate) by: Uuid,
    /// Until when an administrator can undo it; `null` for everyone else and once it cannot be
    /// undone.
    pub(crate) undo_until: Option<Timestamp>,
    /// Plugins that move facets on a merge and were purged since: they have nothing to restore.
    pub(crate) nothing_to_restore: Vec<DirectoryPluginName>,
}

/// A possible duplicate (administrators only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectoryCandidate {
    /// Its key.
    #[serde(rename = "ref")]
    pub(crate) reference: String,
    /// Its name; `null` when the reader may not see it.
    pub(crate) name: Option<String>,
    /// Why it is a candidate: `same_organization_and_name`, `same_email_match_key`, `same_name`.
    pub(crate) evidence: Vec<String>,
}

/// The candidates of a record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectoryCandidates {
    /// At most 20.
    pub(crate) candidates: Vec<DirectoryCandidate>,
}

/// The peek of a person or an organization.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub(crate) struct DirectoryPeek {
    /// The key, `P-n` or `C-n`.
    #[serde(rename = "ref")]
    pub(crate) reference: String,
    /// The entity id.
    pub(crate) id: Uuid,
    /// `person` or `organization`.
    pub(crate) kind: String,
    /// `active`, `merged` or `trashed`.
    pub(crate) status: String,
    /// The name; `null` when hidden.
    pub(crate) name: Option<String>,
    /// What opens a hidden name.
    pub(crate) name_hidden: Option<DirectoryHidden>,
    /// The plugins that hold the record, with their state.
    pub(crate) known_to: Vec<DirectoryKnownTo>,
    /// Current identifiers, each with the plugins that assert it.
    pub(crate) identifiers: Vec<DirectoryIdentifier>,
    /// The fields plugins added, in key order.
    pub(crate) attributes: Vec<DirectoryAttribute>,
    /// The sections of the enabled plugins that know something about the record the reader may
    /// see; empty for a merged-away or trashed record.
    pub(crate) sections: Vec<DirectorySection>,
    /// Relations from the record to people and organizations the reader may read.
    pub(crate) relations: Vec<DirectoryRelation>,
    /// An organization's people the reader may read (at most 50); empty for a person.
    pub(crate) people: Vec<DirectoryRelated>,
    /// An organization's product accounts; empty for a person.
    pub(crate) accounts: Vec<DirectoryAccount>,
    /// For a merged-away record, where it went; the record is shown as it was.
    pub(crate) merged_into: Option<DirectoryMergedInto>,
    /// Merges into this record that are not undone, newest first.
    pub(crate) merges: Vec<DirectoryMerge>,
    /// Possible duplicates; `null` unless the caller is an administrator.
    pub(crate) candidates: Option<Vec<DirectoryCandidate>>,
    /// Whether the caller may merge this record into another.
    pub(crate) can_merge: bool,
}

/// Which side of a merge a field is taken from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DirectorySide {
    /// The record that goes (`from`).
    From,
    /// The record that stays (the one addressed): what a merge does without a choice.
    Into,
}

impl From<DirectorySide> for wrapt_directory_api::MergeSide {
    fn from(side: DirectorySide) -> Self {
        match side {
            DirectorySide::From => Self::From,
            DirectorySide::Into => Self::Into,
        }
    }
}

/// The field choices of a merge (the survivor's value stays for a field left out).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DirectoryMergeChoices {
    /// A person's display name.
    pub(crate) display_name: Option<DirectorySide>,
    /// A person's primary email.
    pub(crate) primary_email: Option<DirectorySide>,
    /// An organization's name.
    pub(crate) name: Option<DirectorySide>,
}

/// The body of `POST /directory/{ref}:merge`: the record to merge into the addressed one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, garde::Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DirectoryMergeBody {
    /// The record that goes, `P-n` or `C-n`, of the same kind as the addressed one.
    #[garde(skip)]
    pub(crate) from: String,
    /// What to keep from each side; the survivor's values by default.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) choices: Option<DirectoryMergeChoices>,
}

/// What a merge did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectoryMergeDone {
    /// The merge record (the id an undo takes).
    pub(crate) merge_id: Uuid,
    /// The record that went.
    pub(crate) from_ref: String,
    /// The record that stays.
    pub(crate) into_ref: String,
    /// Until when an administrator can undo it.
    pub(crate) undo_until: Timestamp,
}

/// The body of `POST /directory/{ref}:unmerge`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, garde::Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DirectoryUnmergeBody {
    /// The merge record to undo; the addressed record is its survivor or the record that went.
    #[garde(skip)]
    pub(crate) merge_id: Uuid,
}

/// A row an undo left as it is now, because it changed after the merge (ids and the reason only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectoryKept {
    /// `identifier`, `identifier_assertion`, `relation`, `relation_assertion`, `graph_link`,
    /// `attribute` (a field a plugin added) or `field`.
    pub(crate) table: String,
    /// The row, for every table but `attribute` and `field`.
    pub(crate) id: Option<Uuid>,
    /// The field, for `field`; its key, for `attribute`.
    pub(crate) field: Option<String>,
    /// `changed_after_merge` or `deleted_after_merge`.
    pub(crate) reason: String,
}

/// How many rows an undo brought back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectoryRestored {
    /// Identifiers reopened on the record that came back.
    pub(crate) identifiers: i64,
    /// Identifier and relation assertions reopened.
    pub(crate) assertions: i64,
    /// Relations reopened.
    pub(crate) relations: i64,
    /// Links moved back or re-inserted.
    pub(crate) graph_links: i64,
    /// Aliases moved back.
    pub(crate) aliases: i64,
    /// Fields that plugins added, given back to the record that came back.
    pub(crate) attributes: i64,
}

/// What an undo did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectoryUnmergeDone {
    /// The merge record that was undone.
    pub(crate) merge_id: Uuid,
    /// The record that came back.
    pub(crate) from_ref: String,
    /// The survivor.
    pub(crate) into_ref: String,
    /// What was left as it is now.
    pub(crate) kept: Vec<DirectoryKept>,
    /// What was restored.
    pub(crate) restored: DirectoryRestored,
}
