//! What other plugins add to people, organizations and accounts (ADR-0126 section 7).
//!
//! A plugin declares its identifier kinds, fields and sections in its manifest
//! (`provides.directory`). It writes the values of a declared kind with
//! [`DirectoryWrites::place_identifiers`](crate::DirectoryWrites::place_identifiers) and of a
//! declared field with
//! [`DirectoryWrites::write_attributes`](crate::DirectoryWrites::write_attributes); a plugin that
//! runs as its own service sets its fields over REST. Rich data stays in the plugin's tables and
//! reaches a record through a [`SectionProvider`].

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::Ctx;

use crate::{AssertionMethod, DirectoryError};

/// Where a value of an identifier kind the writing plugin declared belongs now. The value's
/// project is its record's; its data class and form are the declaration's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaceIdentifier {
    /// The declared kind, `<plugin>.<name>`.
    pub kind: String,
    /// The value.
    pub value: String,
    /// The record the plugin knows it was on, if any: it is taken from there unless `to` is the
    /// same record. An id that was merged away stands for its survivor, here and in `to`.
    pub from: Option<Uuid>,
    /// The record it identifies, or none. A record that does not exist, or was erased or
    /// trashed, takes nothing.
    pub to: Option<Uuid>,
    /// How the plugin knows it.
    pub method: AssertionMethod,
    /// Confidence between 0 and 1, when the method is automatic.
    pub confidence: Option<f32>,
}

/// A live record as a plugin matches its own data to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentifiedEntity {
    /// The record.
    pub id: Uuid,
    /// Its project.
    pub project: Option<Uuid>,
    /// A person's current addresses.
    pub emails: Vec<String>,
    /// An account's key, `<namespace>:<account id>`.
    pub external_key: Option<String>,
    /// The values of the asked kind it has now.
    pub values: Vec<String>,
}

/// A value of a section, typed so that a screen can format it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum SectionValue {
    /// Text.
    Text(String),
    /// A whole number.
    Number(i64),
    /// An amount in the minor unit of a currency (ISO 4217, lower case).
    Money {
        /// The amount.
        minor: i64,
        /// The currency.
        currency: String,
    },
    /// A calendar date.
    Date(wrapt_core::Date),
}

/// One line of a section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SectionField {
    /// A stable name (`mrr`).
    pub id: String,
    /// What people read.
    pub label: String,
    /// The value.
    pub value: SectionValue,
}

/// A plugin's sections. The composition root registers one provider per plugin whose manifest
/// declares sections.
#[wrapt_core::contract]
#[async_trait::async_trait]
pub trait SectionProvider: Send + Sync {
    /// The plugin the sections belong to.
    fn plugin(&self) -> &str;

    /// The lines of the plugin's section `section` for each of `entities`, read in one batch. The
    /// provider applies its own access rules to the caller: a record it knows nothing about, or
    /// that the caller may not see there, is left out.
    async fn facets_for_many(
        &self,
        cx: &Ctx,
        section: &str,
        entities: &[Uuid],
    ) -> Result<BTreeMap<Uuid, Vec<SectionField>>, DirectoryError>;
}
