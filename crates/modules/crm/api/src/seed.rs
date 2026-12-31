//! The CRM sections of a seed pack (OS7e, ADR-0121 D3): a company's own pipelines and custom
//! field definitions, applied through [`crate::CrmService::apply_seed`]. The shape check
//! ([`CrmSeed::check`]) is shared by the pack parser (before the first write) and the service
//! (which never trusts its caller).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use wrapt_core::FieldError;
use wrapt_core::fields::FieldDef;

use crate::{CountedField, FieldEntity, StageKind};

/// One stage of a seeded pipeline; its position is its place in the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedStage {
    /// The stable key: a lowercase letter, then lowercase letters, digits and `_`, at most 32.
    pub key: String,
    /// The name, 1 to 40 characters.
    pub name: String,
    /// What the stage means.
    pub kind: StageKind,
    /// The win probability of an open stage in percent; the pricing ladder when absent (won is
    /// 100 and lost 0 always).
    pub win_probability_pct: Option<i32>,
}

/// One pipeline of a seed pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedPipeline {
    /// The slug: lowercase letters, digits and `-`, at most 64.
    pub slug: String,
    /// The name, 1 to 100 characters.
    pub name: String,
    /// The slug of the neutral pipeline this one stands in for: when this pipeline does not exist
    /// yet and the named one is the pristine neutral `sales` pipeline, that row is renamed.
    pub replaces: Option<String>,
    /// Lost reasons offered on closing, at most 50.
    pub lost_reasons: Vec<String>,
    /// The integer field a deal's quantity is counted from; makes the pipeline `stripe` priced.
    pub counted_field: Option<CountedField>,
    /// The unit wording, 1 to 40 characters (`unit` when absent).
    pub unit_label: Option<String>,
    /// The plural unit wording (`units` when absent).
    pub unit_label_plural: Option<String>,
    /// The stages in board order: at least one open stage, exactly one won and one lost.
    pub stages: Vec<SeedStage>,
}

/// One custom field definition of a seed pack.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeedField {
    /// The entity the field belongs to.
    pub entity: FieldEntity,
    /// The key in the entity's `custom` object: a lowercase letter, then lowercase letters,
    /// digits and `_`, at most 64.
    pub key: String,
    /// The display label, 1 to 100 characters.
    pub label: String,
    /// The stored type (`text`, `number`, `date`, `select`, `multi_select`, `user`, `ref`, `url`,
    /// `checkbox`).
    pub field_type: String,
    /// Type-specific options.
    pub options: Value,
    /// Whether a value is required.
    pub required: bool,
    /// The key of the neutral field this one stands in for (same entity): renamed in place when
    /// this key does not exist yet and the named one is the pristine neutral `existing_customer`
    /// flag.
    pub replaces: Option<String>,
}

/// What a seed pack's CRM files hold; an absent file is an empty list.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CrmSeed {
    /// The pipelines.
    pub pipelines: Vec<SeedPipeline>,
    /// The custom field definitions.
    pub fields: Vec<SeedField>,
}

/// What one section of the CRM seed did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedSection {
    /// What this apply created or renamed in place, as `slug` or `entity/key`.
    pub created: Vec<String>,
    /// What was already there and was left alone.
    pub existing: Vec<String>,
}

/// The report of [`crate::CrmService::apply_seed`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrmSeedReport {
    /// The pipelines.
    pub pipelines: SeedSection,
    /// The field definitions.
    pub fields: SeedSection,
}

fn ident(text: &str, max: usize, lead_digit: bool, dash: bool) -> bool {
    let mut chars = text.chars();
    let first_ok = |c: char| c.is_ascii_lowercase() || (lead_digit && c.is_ascii_digit());
    text.len() <= max
        && chars.next().is_some_and(first_ok)
        && chars.all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' && !dash || c == '-' && dash
        })
}

/// Whether `slug` is a pipeline slug.
#[must_use]
pub fn slug_ok(slug: &str) -> bool {
    ident(slug, 64, true, true)
}

/// Whether `key` is a stage key.
#[must_use]
pub fn stage_key_ok(key: &str) -> bool {
    ident(key, 32, false, false)
}

/// Whether `key` is a custom field key.
#[must_use]
pub fn field_key_ok(key: &str) -> bool {
    ident(key, 64, false, false)
}

fn chars_between(text: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&text.trim().chars().count())
}

/// The win probability of each stage of `stages` when none is given: the pricing ladder
/// `round5(10 + 70 i / (n - 1))` over the open stages (50 for one), won 100, lost 0.
#[must_use]
pub fn default_probabilities(stages: &[SeedStage]) -> Vec<i32> {
    let n = i64::try_from(stages.iter().filter(|s| s.kind == StageKind::Open).count()).unwrap_or(1);
    let mut i = 0_i64;
    stages
        .iter()
        .map(|s| match s.kind {
            StageKind::Won => 100,
            StageKind::Lost => 0,
            StageKind::Open => {
                let pct = if n <= 1 {
                    50
                } else {
                    ((2 * (10 * (n - 1) + 70 * i) + 5 * (n - 1)) / (10 * (n - 1))) * 5
                };
                i += 1;
                i32::try_from(pct).unwrap_or(50)
            }
        })
        .collect()
}

fn problem(pointer: String, code: &str, message: &str) -> FieldError {
    FieldError::new(pointer, code, message)
}

impl CrmSeed {
    /// Checks the shape of every item and the duplicates among them, with pointers `/pipelines/<i>…`
    /// and `/fields/<i>…`. Checks that need the database (the counted field exists) are the
    /// service's.
    ///
    /// # Errors
    /// Every problem found.
    pub fn check(&self) -> Result<(), Vec<FieldError>> {
        let mut errors = Vec::new();
        let mut slugs = BTreeSet::new();
        for (i, p) in self.pipelines.iter().enumerate() {
            let at = format!("/pipelines/{i}");
            if !slugs.insert(p.slug.as_str()) {
                errors.push(problem(
                    at,
                    "duplicate",
                    &format!("the pipeline `{}` appears twice", p.slug),
                ));
                continue;
            }
            check_pipeline(p, &at, &mut errors);
        }
        let mut keys = BTreeSet::new();
        for (i, f) in self.fields.iter().enumerate() {
            let at = format!("/fields/{i}");
            if !keys.insert((f.entity.as_str(), f.key.as_str())) {
                errors.push(problem(
                    at,
                    "duplicate",
                    &format!("the field `{}/{}` appears twice", f.entity.as_str(), f.key),
                ));
                continue;
            }
            check_field(f, &at, &mut errors);
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

fn check_pipeline(p: &SeedPipeline, at: &str, errors: &mut Vec<FieldError>) {
    let mut bad = |sub: &str, message: &str| {
        errors.push(problem(format!("{at}{sub}"), "invalid_pipeline", message));
    };
    if !slug_ok(&p.slug) {
        bad(
            "/slug",
            "a slug is lowercase letters, digits and `-`, at most 64 characters",
        );
    }
    if !chars_between(&p.name, 1, 100) {
        bad("/name", "a name has 1 to 100 characters");
    }
    if let Some(r) = &p.replaces
        && (!slug_ok(r) || *r == p.slug)
    {
        bad("/replaces", "`replaces` names another pipeline slug");
    }
    if p.lost_reasons.len() > 50 {
        bad("/lost_reasons", "a pipeline has at most 50 lost reasons");
    }
    let mut seen = Vec::new();
    for (j, reason) in p.lost_reasons.iter().enumerate() {
        let reason = reason.trim();
        if !chars_between(reason, 1, 200) {
            bad(
                &format!("/lost_reasons/{j}"),
                "a lost reason has 1 to 200 characters",
            );
        } else if seen.iter().any(|r: &String| r.eq_ignore_ascii_case(reason)) {
            bad(
                &format!("/lost_reasons/{j}"),
                "lost reasons must be different",
            );
        } else {
            seen.push(reason.to_owned());
        }
    }
    if let Some(field) = &p.counted_field
        && (!field_key_ok(&field.key)
            || !matches!(field.entity, FieldEntity::Company | FieldEntity::Deal))
    {
        bad(
            "/counted_field",
            "the counted field is a company or deal field with a valid key",
        );
    }
    for (sub, label) in [
        ("/unit_label", &p.unit_label),
        ("/unit_label_plural", &p.unit_label_plural),
    ] {
        if let Some(label) = label
            && !chars_between(label, 1, 40)
        {
            bad(sub, "a unit label has 1 to 40 characters");
        }
    }
    let count = |kind: StageKind| p.stages.iter().filter(|s| s.kind == kind).count();
    if count(StageKind::Open) == 0 || count(StageKind::Won) != 1 || count(StageKind::Lost) != 1 {
        bad(
            "/stages",
            "a pipeline has at least one open stage and exactly one won and one lost stage",
        );
    }
    if p.stages.len() > 20 {
        bad("/stages", "a pipeline has at most 20 stages");
    }
    let mut keys = BTreeSet::new();
    for (j, s) in p.stages.iter().enumerate() {
        let sub = format!("/stages/{j}");
        if !stage_key_ok(&s.key) {
            bad(
                &format!("{sub}/key"),
                "a stage key is a lowercase letter, then lowercase letters, digits and `_`, at most 32",
            );
        } else if !keys.insert(s.key.as_str()) {
            bad(&format!("{sub}/key"), "stage keys must be different");
        }
        if !chars_between(&s.name, 1, 40) {
            bad(
                &format!("{sub}/name"),
                "a stage name has 1 to 40 characters",
            );
        }
        if let Some(pct) = s.win_probability_pct
            && (!(0..=100).contains(&pct) || s.kind != StageKind::Open)
        {
            bad(
                &format!("{sub}/win_probability_pct"),
                "only an open stage has a win probability, 0 to 100",
            );
        }
    }
}

fn check_field(f: &SeedField, at: &str, errors: &mut Vec<FieldError>) {
    let mut bad = |sub: &str, code: &str, message: &str| {
        errors.push(problem(format!("{at}{sub}"), code, message));
    };
    if !field_key_ok(&f.key) {
        bad(
            "/key",
            "invalid_field",
            "a field key is a lowercase letter, then lowercase letters, digits and `_`, at most 64",
        );
    }
    if !chars_between(&f.label, 1, 100) {
        bad("/label", "invalid_field", "a label has 1 to 100 characters");
    }
    if let Some(r) = &f.replaces
        && (!field_key_ok(r) || *r == f.key)
    {
        bad(
            "/replaces",
            "invalid_field",
            "`replaces` names another field key",
        );
    }
    if !f.options.is_object() {
        bad("/options", "invalid_field", "the options are a mapping");
    } else if FieldDef::parse(
        &f.key,
        &f.label,
        &f.field_type,
        f.options.clone(),
        f.required,
    )
    .is_err()
    {
        // The type and the options are parsed together; name the type when it is the type.
        let type_known = FieldDef::parse(
            &f.key,
            &f.label,
            &f.field_type,
            Value::Object(serde_json::Map::new()),
            false,
        )
        .is_ok();
        if type_known {
            bad(
                "/options",
                "invalid_field",
                "the options do not fit the field type",
            );
        } else {
            bad("/type", "invalid_field", "an unknown field type");
        }
    }
}
