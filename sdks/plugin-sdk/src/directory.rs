//! `provides.directory` (ADR-0126 sections 6 and 7): the identifiers, fields and sections a plugin
//! adds to the people, organizations and accounts of the Directory, and the sources from which it
//! can create people and organizations once an administrator switches them on.
//!
//! Every key is `<plugin id>.<name>`, so a plugin can only add its own. A declaration is
//! additive: the type of a key never changes from one version of a plugin to the next
//! ([`changed_keys`]); a field with another type needs a new key.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Number, json};
use sha2::{Digest, Sha256};

use crate::manifest::{Manifest, ManifestError, Tier};

/// The plugin id of the Directory.
pub const DIRECTORY: &str = "directory";
/// The Directory's extension point a section extends.
pub const SECTION_POINT: &str = "directory.entity.section";
/// The version of [`SECTION_POINT`] this SDK describes.
pub const SECTION_POINT_VERSION: &str = "1";

/// What a declaration is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectoryEntity {
    /// A person (`P-n`).
    Person,
    /// An organization (`C-n`).
    Organization,
    /// A product account.
    Account,
}

impl DirectoryEntity {
    /// The stored text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Organization => "organization",
            Self::Account => "account",
        }
    }
}

/// The type of an attribute: the custom-field types of the platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttributeType {
    /// A string.
    Text,
    /// A number.
    Number,
    /// A calendar date, `YYYY-MM-DD`.
    Date,
    /// One of `options.choices`.
    Select,
    /// Any of `options.choices`.
    MultiSelect,
    /// A user of the workspace.
    User,
    /// A `PREFIX-n` key.
    Ref,
    /// An HTTP or HTTPS address.
    Url,
    /// Yes or no.
    Checkbox,
}

impl AttributeType {
    /// The stored text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Number => "number",
            Self::Date => "date",
            Self::Select => "select",
            Self::MultiSelect => "multi_select",
            Self::User => "user",
            Self::Ref => "ref",
            Self::Url => "url",
            Self::Checkbox => "checkbox",
        }
    }
}

/// The rules of an attribute's values. A rule that is left out does not apply.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AttributeOptions {
    /// The choices of a `select` or `multi_select`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    /// Accept a choice that is not in `choices`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub allow_other: bool,
    /// Whole numbers only.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub integer: bool,
    /// The lowest number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<Number>,
    /// The highest number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<Number>,
    /// The longest text, in characters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_len: Option<usize>,
    /// The most lines of a text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_lines: Option<usize>,
    /// The key prefixes a `ref` may have.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub prefixes: Vec<String>,
}

impl AttributeOptions {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// A key the plugin knows an entity by. A value belongs to one entity of its project at a time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentifierKind {
    /// `<plugin id>.<name>`.
    pub kind: String,
    /// What it identifies.
    pub entity: DirectoryEntity,
    /// The name people read.
    pub label: String,
    /// The form of a value, for example `<source>:<customer>` ([`ValueFormat`]).
    pub format: String,
    /// Who may read the values. Left out: everyone who can open the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_class: Option<String>,
}

/// A typed field the plugin adds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attribute {
    /// `<plugin id>.<field>`.
    pub key: String,
    /// What it describes.
    pub entity: DirectoryEntity,
    /// The name people read.
    pub label: String,
    /// The type of its values.
    #[serde(rename = "type")]
    pub field_type: AttributeType,
    /// The rules of its values.
    #[serde(default, skip_serializing_if = "AttributeOptions::is_default")]
    pub options: AttributeOptions,
    /// Who may read the values. Left out: everyone who can open the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_class: Option<String>,
}

/// A section the plugin shows on a record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Section {
    /// `<plugin id>.<name>`.
    pub id: String,
    /// The heading.
    pub title: String,
    /// The records it is shown on: people, organizations or both.
    pub entities: Vec<DirectoryEntity>,
}

/// What a creation source creates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CreatedRecord {
    /// A person.
    Person,
    /// An organization.
    Organization,
}

impl CreatedRecord {
    /// The stored text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Organization => "organization",
        }
    }
}

/// The GDPR Art. 6 basis of keeping the records of a source: the bases of the privacy registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LawfulBasis {
    /// Art. 6(1)(b).
    Contract,
    /// Art. 6(1)(f).
    LegitimateInterest,
    /// Art. 6(1)(c).
    LegalObligation,
    /// Art. 6(1)(a).
    Consent,
}

impl LawfulBasis {
    /// The stored text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Contract => "contract",
            Self::LegitimateInterest => "legitimate_interest",
            Self::LegalObligation => "legal_obligation",
            Self::Consent => "consent",
        }
    }
}

/// A source from which the plugin can create people or organizations beyond the rules that always
/// apply. It starts switched off, and an administrator who switches it on confirms its statement:
/// what it creates and collects, why, and on what basis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreationSource {
    /// `<plugin id>.<name>`.
    pub id: String,
    /// What it creates.
    pub creates: CreatedRecord,
    /// The name of the switch.
    pub label: String,
    /// Which records it creates, in a sentence.
    pub description: String,
    /// The personal and company data the plugin starts to keep with a record it creates.
    pub collects: Vec<String>,
    /// What the data is for.
    pub purpose: String,
    /// The basis it is kept on.
    pub lawful_basis: LawfulBasis,
    /// Who may see a record nobody else added, and the values the source gives it.
    pub data_class: String,
    /// Whether an administrator can also add the records that existed before the switch was
    /// turned on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub backfill: bool,
    /// Never allowed: every source starts switched off. Read only to refuse it by name.
    #[serde(default, deserialize_with = "present", skip_serializing)]
    default: bool,
}

/// `true` for a field that is there, whatever its value.
fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(d).map(|_| true)
}

impl CreationSource {
    /// The version of the statement an administrator confirms: it changes with everything the
    /// confirmation is about, not with the name of the switch or whether earlier records can be
    /// added. 32 hexadecimal digits, a form the audit trail takes for an id and never for a
    /// phone number.
    #[must_use]
    pub fn statement_version(&self) -> String {
        let statement = json!([
            self.creates,
            self.description,
            self.collects,
            self.purpose,
            self.lawful_basis,
            self.data_class,
        ]);
        let mut digest = String::with_capacity(32);
        for byte in &Sha256::digest(statement.to_string().as_bytes())[..16] {
            use fmt::Write as _;
            // Writing to a string does not fail.
            let _ = write!(digest, "{byte:02x}");
        }
        digest
    }
}

/// The `provides.directory` table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProvidesDirectory {
    /// Identifier kinds.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub identifier_kinds: Vec<IdentifierKind>,
    /// Typed fields.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attributes: Vec<Attribute>,
    /// Sections.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<Section>,
    /// Creation sources.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<CreationSource>,
}

impl ProvidesDirectory {
    /// Whether the plugin adds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.identifier_kinds.is_empty()
            && self.attributes.is_empty()
            && self.sections.is_empty()
            && self.sources.is_empty()
    }

    /// The type of every key that holds values, as the lock records it: `identifier/<entity>/
    /// <format>` for a kind, `<type>/<entity>` for an attribute.
    #[must_use]
    pub fn key_types(&self) -> BTreeMap<String, String> {
        self.identifier_kinds
            .iter()
            .map(|k| {
                (
                    k.kind.clone(),
                    format!("identifier/{}/{}", k.entity.as_str(), k.format),
                )
            })
            .chain(self.attributes.iter().map(|a| {
                (
                    a.key.clone(),
                    format!("{}/{}", a.field_type.as_str(), a.entity.as_str()),
                )
            }))
            .collect()
    }
}

/// The keys both `before` and `after` ([`ProvidesDirectory::key_types`]) declare with different
/// types, as `(key, before, after)`: values of the old type are stored under them.
#[must_use]
pub fn changed_keys(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> Vec<(String, String, String)> {
    before
        .iter()
        .filter_map(|(key, old)| {
            let new = after.get(key)?;
            (new != old).then(|| (key.clone(), old.clone(), new.clone()))
        })
        .collect()
}

/// The keys of `before` that `after` does not declare any more ([`ProvidesDirectory::key_types`]).
/// Their values are still stored, so dropping one would let it come back with another type.
#[must_use]
pub fn removed_keys(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> Vec<String> {
    before
        .keys()
        .filter(|key| !after.contains_key(*key))
        .cloned()
        .collect()
}

/// The form of an identifier's values: literal text and `<part>`s, each at least one character.
/// A part ends at the first occurrence of the text after it; the last part takes the rest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueFormat {
    /// The text before the first part.
    lead: String,
    /// The text after each part.
    tails: Vec<String>,
}

impl ValueFormat {
    /// Reads a format; `None` when it has no part, a part without a lower-case name, or two
    /// parts with nothing between them.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut pieces = text.split('<');
        let lead = pieces.next()?.to_owned();
        let mut tails = Vec::new();
        for piece in pieces {
            let (name, tail) = piece.split_once('>')?;
            let named = !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
            if !named || tail.contains('>') {
                return None;
            }
            tails.push(tail.to_owned());
        }
        let last = tails.len().checked_sub(1)?;
        if lead.contains('>') || tails[..last].iter().any(String::is_empty) {
            return None;
        }
        Some(Self { lead, tails })
    }

    /// Whether the whole of `value` has this form.
    #[must_use]
    pub fn matches(&self, value: &str) -> bool {
        let Some(mut rest) = value.strip_prefix(&self.lead) else {
            return false;
        };
        let last = self.tails.len() - 1;
        for (i, tail) in self.tails.iter().enumerate() {
            if i == last {
                return rest
                    .strip_suffix(tail.as_str())
                    .is_some_and(|part| !part.is_empty());
            }
            let Some(at) = rest.find(tail.as_str()).filter(|at| *at > 0) else {
                return false;
            };
            rest = &rest[at + tail.len()..];
        }
        false
    }
}

/// The rule a `provides.directory` table breaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectoryRule {
    /// A key does not start with the plugin's id.
    Namespace,
    /// The plugin does not depend on the Directory, or a section does not extend its point.
    Edge,
    /// The plugin's tier cannot provide it.
    Tier,
    /// A data class the plugin does not ask for.
    DataClass,
    /// A creation source names a default: every source starts switched off.
    SourceDefault,
    /// A declaration is malformed.
    Shape,
}

impl fmt::Display for DirectoryRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Namespace => "namespace",
            Self::Edge => "dependency",
            Self::Tier => "tier",
            Self::DataClass => "data class",
            Self::SourceDefault => "source default",
            Self::Shape => "shape",
        })
    }
}

fn broken(rule: DirectoryRule, detail: impl Into<String>) -> ManifestError {
    ManifestError::DirectoryInvalid {
        rule,
        detail: detail.into(),
    }
}

/// `<plugin id>.<name>` with a lower-case name; at most 100 characters.
fn check_key(plugin: &str, key: &str) -> Result<(), ManifestError> {
    let name = key
        .strip_prefix(plugin)
        .and_then(|rest| rest.strip_prefix('.'));
    let Some(name) = name else {
        return Err(broken(
            DirectoryRule::Namespace,
            format!("{key:?} must start with the plugin's id: \"{plugin}.<name>\""),
        ));
    };
    let ok = name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && key.len() <= 100;
    if ok {
        Ok(())
    } else {
        Err(broken(
            DirectoryRule::Shape,
            format!(
                "{key:?}: the name after the plugin's id is lower-case letters, digits and '_', \
                 starting with a letter, and the key is at most 100 characters"
            ),
        ))
    }
}

fn check_label(what: &str, text: &str) -> Result<(), ManifestError> {
    if text.trim().is_empty() || text.chars().count() > 80 {
        return Err(broken(
            DirectoryRule::Shape,
            format!("{what} needs a name of 1 to 80 characters"),
        ));
    }
    Ok(())
}

/// A sentence of a source's statement: 1 to 300 characters.
fn check_sentence(id: &str, what: &str, text: &str) -> Result<(), ManifestError> {
    if text.trim().is_empty() || text.chars().count() > 300 {
        return Err(broken(
            DirectoryRule::Shape,
            format!("{id:?} needs {what} of 1 to 300 characters"),
        ));
    }
    Ok(())
}

fn check_source(s: &CreationSource) -> Result<(), ManifestError> {
    if s.default {
        return Err(broken(
            DirectoryRule::SourceDefault,
            format!(
                "{:?} names a default: every source starts switched off, and an administrator \
                 switches it on",
                s.id
            ),
        ));
    }
    check_sentence(&s.id, "a description", &s.description)?;
    check_sentence(&s.id, "a purpose", &s.purpose)?;
    if s.collects.is_empty() || s.collects.len() > 20 {
        return Err(broken(
            DirectoryRule::Shape,
            format!("{:?} must say what it collects, in 1 to 20 entries", s.id),
        ));
    }
    for what in &s.collects {
        check_sentence(&s.id, "entries of collects", what)?;
    }
    Ok(())
}

fn check_options(a: &Attribute) -> Result<(), ManifestError> {
    let choice = matches!(
        a.field_type,
        AttributeType::Select | AttributeType::MultiSelect
    );
    if choice && a.options.choices.is_empty() && !a.options.allow_other {
        return Err(broken(
            DirectoryRule::Shape,
            format!("{:?} has no options.choices", a.key),
        ));
    }
    Ok(())
}

/// The rules of the table that need the rest of the manifest.
pub(crate) fn validate(m: &Manifest) -> Result<(), ManifestError> {
    let d = &m.provides.directory;
    if d.is_empty() {
        return Ok(());
    }
    let id = &m.plugin.id;
    match m.plugin.tier {
        Tier::Native | Tier::Process => {}
        Tier::Service
            if d.identifier_kinds.is_empty() && d.sections.is_empty() && d.sources.is_empty() => {}
        Tier::Service => {
            return Err(broken(
                DirectoryRule::Tier,
                "a service plugin can add attributes only: identifiers, sections and creation \
                 sources need a native plugin",
            ));
        }
        Tier::Content => {
            return Err(broken(
                DirectoryRule::Tier,
                "a content plugin has no code to fill it",
            ));
        }
    }
    let deps = &m.dependencies;
    if !deps.requires.contains_key(DIRECTORY) && !deps.optional.contains_key(DIRECTORY) {
        return Err(broken(
            DirectoryRule::Edge,
            "the plugin must name `directory` in dependencies.requires or dependencies.optional",
        ));
    }
    if !d.sections.is_empty()
        && !m
            .extends
            .get(DIRECTORY)
            .is_some_and(|e| e.point == SECTION_POINT && e.version == SECTION_POINT_VERSION)
    {
        return Err(broken(
            DirectoryRule::Edge,
            format!(
                "a plugin with sections must extend {SECTION_POINT:?} version \
                 {SECTION_POINT_VERSION:?} of `directory`"
            ),
        ));
    }
    let mut keys: BTreeSet<&str> = BTreeSet::new();
    let ids = d
        .identifier_kinds
        .iter()
        .map(|k| (k.kind.as_str(), k.label.as_str(), k.data_class.as_deref()))
        .chain(
            d.attributes
                .iter()
                .map(|a| (a.key.as_str(), a.label.as_str(), a.data_class.as_deref())),
        )
        .chain(
            d.sections
                .iter()
                .map(|s| (s.id.as_str(), s.title.as_str(), None)),
        )
        .chain(
            d.sources
                .iter()
                .map(|s| (s.id.as_str(), s.label.as_str(), Some(s.data_class.as_str()))),
        );
    for (key, label, class) in ids {
        check_key(id, key)?;
        check_label(&format!("{key:?}"), label)?;
        if !keys.insert(key) {
            return Err(broken(
                DirectoryRule::Shape,
                format!("{key:?} is declared twice"),
            ));
        }
        if let Some(class) = class
            && (class == "secrets" || !m.permissions.data_classes.iter().any(|c| c == class))
        {
            return Err(broken(
                DirectoryRule::DataClass,
                format!("{key:?}: the data class {class:?} is not in permissions.data_classes"),
            ));
        }
    }
    for k in &d.identifier_kinds {
        if ValueFormat::parse(&k.format).is_none() || k.format.len() > 200 {
            return Err(broken(
                DirectoryRule::Shape,
                format!(
                    "{:?}: the format {:?} needs a part such as \"<source>:<customer>\"",
                    k.kind, k.format
                ),
            ));
        }
    }
    for a in &d.attributes {
        check_options(a)?;
    }
    for s in &d.sources {
        check_source(s)?;
    }
    for s in &d.sections {
        let unique: BTreeSet<_> = s.entities.iter().collect();
        if s.entities.contains(&DirectoryEntity::Account) {
            return Err(broken(
                DirectoryRule::Shape,
                format!(
                    "{:?} cannot be shown on accounts: they have no record of their own, their \
                     organization shows their fields",
                    s.id
                ),
            ));
        }
        if s.entities.is_empty() || unique.len() != s.entities.len() {
            return Err(broken(
                DirectoryRule::Shape,
                format!(
                    "{:?} must name each kind of record it is shown on once",
                    s.id
                ),
            ));
        }
    }
    Ok(())
}
