//! The seed pack format v1 and its parser. Everything is checked here, before the first write:
//! file names and sizes, every file's shape and every reference between the pack's own files
//! (a dashboard card names a metric or an insight of the pack).

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use wrapt_analytics_api::MetricSpec;
use wrapt_core::FieldError;
use wrapt_crm_api::{
    CountedField, CrmSeed, FieldEntity, SeedField, SeedPipeline, SeedStage, StageKind,
};
use wrapt_product_api::{InsightKind, MAX_CARDS};

/// The only format version.
pub const FORMAT: u32 = 1;
/// At most this many files in one request.
pub const MAX_FILES: usize = 64;
/// At most this many bytes in one file.
pub const MAX_FILE_BYTES: usize = 256 * 1024;

/// The pack's description file.
pub const PACK_FILE: &str = "pack.yaml";
/// The metric catalog: several YAML documents, each a `MetricSpec`.
pub const METRICS_FILE: &str = "analytics/metrics.yaml";
/// The saved insights: a list.
pub const INSIGHTS_FILE: &str = "product/insights.yaml";
/// The dashboards: a list.
pub const DASHBOARDS_FILE: &str = "product/dashboards.yaml";
/// The CRM pipelines: a list.
pub const PIPELINES_FILE: &str = "crm/pipelines.yaml";
/// The CRM custom field definitions: a list.
pub const FIELDS_FILE: &str = "crm/fields.yaml";
/// Every file name a pack may hold.
pub const ALLOWED: [&str; 6] = [
    PACK_FILE,
    METRICS_FILE,
    INSIGHTS_FILE,
    DASHBOARDS_FILE,
    PIPELINES_FILE,
    FIELDS_FILE,
];

/// How a pack was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// A malformed pack or request (422).
    Invalid,
    /// Too many files or a file over the size limit (413).
    TooLarge,
}

/// A refused pack: the kind and the field-level problems.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackError {
    /// The kind of refusal.
    pub refusal: Refusal,
    /// What is wrong, each with a JSON pointer.
    pub errors: Vec<FieldError>,
}

/// A parsed, internally consistent pack. A section is `None` when its file is absent.
#[derive(Debug, Clone, PartialEq)]
pub struct Pack {
    /// The pack's name.
    pub name: String,
    /// The pack's description.
    pub description: String,
    /// The metric drafts.
    pub metrics: Option<Vec<MetricItem>>,
    /// The saved insights.
    pub insights: Option<Vec<InsightItem>>,
    /// The dashboards.
    pub dashboards: Option<Vec<DashboardItem>>,
    /// The CRM pipelines and field definitions; each list is empty when its file is absent, and
    /// `crm_present` says whether either file was given.
    pub crm: CrmItems,
}

/// The CRM files of a pack, checked.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CrmItems {
    /// Whether `crm/pipelines.yaml` was given.
    pub has_pipelines: bool,
    /// Whether `crm/fields.yaml` was given.
    pub has_fields: bool,
    /// The seed handed to the CRM.
    pub seed: CrmSeed,
    /// Where each pipeline came from, by index.
    pub pipeline_pointers: Vec<String>,
    /// Where each field came from, by index.
    pub field_pointers: Vec<String>,
}

impl CrmItems {
    /// Whether the pack holds a CRM file.
    #[must_use]
    pub fn any(&self) -> bool {
        self.has_pipelines || self.has_fields
    }
}

/// One metric of a pack.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricItem {
    /// Where it came from, a JSON pointer such as `/files/analytics~1metrics.yaml/0`.
    pub pointer: String,
    /// The definition.
    pub spec: MetricSpec,
}

/// One saved insight of a pack.
#[derive(Debug, Clone, PartialEq)]
pub struct InsightItem {
    /// Where it came from.
    pub pointer: String,
    /// Its name.
    pub name: String,
    /// Its kind.
    pub kind: InsightKind,
    /// Its namespace.
    pub namespace: String,
    /// The ad-hoc query of that kind.
    pub query: serde_json::Value,
}

/// A card of a pack's dashboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Card {
    /// A metric of the pack, by namespace and slug.
    Metric {
        /// The metric's namespace.
        namespace: String,
        /// The metric's slug.
        slug: String,
    },
    /// An insight of the pack, by its index in [`Pack::insights`].
    Insight(usize),
}

/// One dashboard of a pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashboardItem {
    /// Where it came from.
    pub pointer: String,
    /// Its slug.
    pub slug: String,
    /// Its name.
    pub name: String,
    /// Its description.
    pub description: String,
    /// Its namespace.
    pub namespace: String,
    /// Its cards, in order.
    pub cards: Vec<Card>,
}

/// The JSON pointer of the file `name` (`/` becomes `~1`).
fn file_pointer(name: &str) -> String {
    format!("/files/{}", name.replace('~', "~0").replace('/', "~1"))
}

fn invalid(pointer: impl Into<String>, code: &str, message: impl Into<String>) -> FieldError {
    FieldError::new(pointer, code, message)
}

/// Whether `name` is a plain relative path: no empty, `.` or `..` segment, no backslash.
fn plain_path(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('\\')
        && !name.contains('\0')
        && name
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// A file with nothing but blank lines and comments is an empty list.
fn blank(text: &str) -> bool {
    text.lines().all(|l| {
        let l = l.trim();
        l.is_empty() || l.starts_with('#')
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Meta {
    format: u32,
    name: String,
    #[serde(default)]
    description: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InsightRaw {
    name: String,
    kind: InsightKind,
    namespace: String,
    query: serde_json::Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StageRaw {
    key: String,
    name: String,
    kind: StageKind,
    #[serde(default)]
    win_probability_pct: Option<i32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PipelineRaw {
    slug: String,
    name: String,
    #[serde(default)]
    replaces: Option<String>,
    #[serde(default)]
    lost_reasons: Vec<String>,
    #[serde(default)]
    counted_field: Option<CountedField>,
    #[serde(default)]
    unit_label: Option<String>,
    #[serde(default)]
    unit_label_plural: Option<String>,
    stages: Vec<StageRaw>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FieldRaw {
    entity: FieldEntity,
    key: String,
    label: String,
    #[serde(rename = "type")]
    field_type: String,
    #[serde(default = "empty_options")]
    options: serde_json::Value,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    replaces: Option<String>,
}

fn empty_options() -> serde_json::Value {
    serde_json::Value::Object(serde_json::Map::new())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CardRaw {
    metric: Option<String>,
    namespace: Option<String>,
    insight: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DashboardRaw {
    slug: String,
    name: String,
    #[serde(default)]
    description: String,
    namespace: String,
    #[serde(default)]
    cards: Vec<CardRaw>,
}

fn pack_name_ok(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Parses and checks a pack given as `path -> text` files.
///
/// # Errors
/// [`PackError`]: `TooLarge` for more than [`MAX_FILES`] files or a file over
/// [`MAX_FILE_BYTES`]; otherwise `Invalid` with every problem found, each with a pointer
/// (`/files/<path>[/<index>...]`): an unknown file, a path with `..`, a missing `pack.yaml`, an
/// unknown key, a bad definition, a duplicate or a card naming something that is not in the pack.
pub fn parse(files: &BTreeMap<String, String>) -> Result<Pack, PackError> {
    if files.len() > MAX_FILES {
        return Err(PackError {
            refusal: Refusal::TooLarge,
            errors: vec![invalid(
                "/files",
                "too_many_files",
                format!("a pack holds at most {MAX_FILES} files"),
            )],
        });
    }
    let too_large: Vec<FieldError> = files
        .iter()
        .filter(|(_, text)| text.len() > MAX_FILE_BYTES)
        .map(|(name, _)| {
            invalid(
                file_pointer(name),
                "file_too_large",
                format!("a file is at most {MAX_FILE_BYTES} bytes"),
            )
        })
        .collect();
    if !too_large.is_empty() {
        return Err(PackError {
            refusal: Refusal::TooLarge,
            errors: too_large,
        });
    }

    let mut errors = Vec::new();
    for name in files.keys() {
        if !plain_path(name) {
            errors.push(invalid(
                file_pointer(name),
                "invalid_path",
                "a file path is relative and has no empty, `.` or `..` segment",
            ));
        } else if !ALLOWED.contains(&name.as_str()) {
            errors.push(invalid(
                file_pointer(name),
                "unknown_file",
                format!("a pack holds only {}", ALLOWED.join(", ")),
            ));
        }
    }
    if !errors.is_empty() {
        return Err(PackError {
            refusal: Refusal::Invalid,
            errors,
        });
    }

    let (name, description) = match files.get(PACK_FILE) {
        None => {
            errors.push(invalid(
                file_pointer(PACK_FILE),
                "missing_file",
                "a pack needs pack.yaml",
            ));
            (String::new(), String::new())
        }
        Some(text) => match serde_norway::from_str::<Meta>(text) {
            Err(e) => {
                errors.push(invalid(
                    file_pointer(PACK_FILE),
                    "invalid_file",
                    e.to_string(),
                ));
                (String::new(), String::new())
            }
            Ok(meta) => {
                if meta.format != FORMAT {
                    errors.push(invalid(
                        format!("{}/format", file_pointer(PACK_FILE)),
                        "unsupported_format",
                        format!("only format {FORMAT} is supported"),
                    ));
                }
                if !pack_name_ok(&meta.name) {
                    errors.push(invalid(
                        format!("{}/name", file_pointer(PACK_FILE)),
                        "invalid_name",
                        "a pack name is lowercase letters, digits and `-`, starting with a letter, at most 64 characters",
                    ));
                }
                (meta.name, meta.description)
            }
        },
    };

    let metrics = files
        .get(METRICS_FILE)
        .map(|text| parse_metrics(text, &mut errors));
    let insights = files
        .get(INSIGHTS_FILE)
        .map(|text| parse_insights(text, &mut errors));
    let dashboards = files.get(DASHBOARDS_FILE).map(|text| {
        parse_dashboards(
            text,
            metrics.as_deref().unwrap_or(&[]),
            insights.as_deref().unwrap_or(&[]),
            &mut errors,
        )
    });

    let crm = parse_crm(files, &mut errors);

    if errors.is_empty() {
        Ok(Pack {
            name,
            description,
            metrics,
            insights,
            dashboards,
            crm,
        })
    } else {
        Err(PackError {
            refusal: Refusal::Invalid,
            errors,
        })
    }
}

/// Parses `crm/pipelines.yaml` and `crm/fields.yaml` and runs the CRM contract's own shape check,
/// mapping its pointers (`/pipelines/<i>…`, `/fields/<i>…`) into the files.
fn parse_crm(files: &BTreeMap<String, String>, errors: &mut Vec<FieldError>) -> CrmItems {
    let mut items = CrmItems::default();
    let base_p = file_pointer(PIPELINES_FILE);
    let base_f = file_pointer(FIELDS_FILE);
    if let Some(text) = files.get(PIPELINES_FILE) {
        items.has_pipelines = true;
        if !blank(text) {
            match serde_norway::from_str::<Vec<PipelineRaw>>(text) {
                Err(e) => errors.push(invalid(base_p.clone(), "invalid_file", e.to_string())),
                Ok(raw) => {
                    for (i, r) in raw.into_iter().enumerate() {
                        items.pipeline_pointers.push(format!("{base_p}/{i}"));
                        items.seed.pipelines.push(SeedPipeline {
                            slug: r.slug,
                            name: r.name,
                            replaces: r.replaces,
                            lost_reasons: r.lost_reasons,
                            counted_field: r.counted_field,
                            unit_label: r.unit_label,
                            unit_label_plural: r.unit_label_plural,
                            stages: r
                                .stages
                                .into_iter()
                                .map(|s| SeedStage {
                                    key: s.key,
                                    name: s.name,
                                    kind: s.kind,
                                    win_probability_pct: s.win_probability_pct,
                                })
                                .collect(),
                        });
                    }
                }
            }
        }
    }
    if let Some(text) = files.get(FIELDS_FILE) {
        items.has_fields = true;
        if !blank(text) {
            match serde_norway::from_str::<Vec<FieldRaw>>(text) {
                Err(e) => errors.push(invalid(base_f.clone(), "invalid_file", e.to_string())),
                Ok(raw) => {
                    for (i, r) in raw.into_iter().enumerate() {
                        items.field_pointers.push(format!("{base_f}/{i}"));
                        items.seed.fields.push(SeedField {
                            entity: r.entity,
                            key: r.key,
                            label: r.label,
                            field_type: r.field_type,
                            options: r.options,
                            required: r.required,
                            replaces: r.replaces,
                        });
                    }
                }
            }
        }
    }
    if let Err(found) = items.seed.check() {
        for e in found {
            errors.push(FieldError::new(
                crm_pointer(&items, &e.pointer),
                e.code,
                e.message,
            ));
        }
    }
    items
}

/// Rewrites `/pipelines/<i><rest>` or `/fields/<i><rest>` to the pack file's pointer.
pub(super) fn crm_pointer(items: &CrmItems, pointer: &str) -> String {
    for (prefix, pointers) in [
        ("/pipelines/", &items.pipeline_pointers),
        ("/fields/", &items.field_pointers),
    ] {
        if let Some(rest) = pointer.strip_prefix(prefix) {
            let (index, tail) = rest.split_once('/').map_or((rest, ""), |(i, t)| (i, t));
            if let Some(base) = index.parse::<usize>().ok().and_then(|i| pointers.get(i)) {
                return if tail.is_empty() {
                    base.clone()
                } else {
                    format!("{base}/{tail}")
                };
            }
        }
    }
    pointer.to_owned()
}

fn parse_metrics(text: &str, errors: &mut Vec<FieldError>) -> Vec<MetricItem> {
    let base = file_pointer(METRICS_FILE);
    let mut items = Vec::new();
    let mut seen = BTreeSet::new();
    let documents = text
        .split("\n---")
        .map(str::trim)
        .filter(|d| !blank(d) && *d != "---");
    for (index, document) in documents.enumerate() {
        let pointer = format!("{base}/{index}");
        match MetricSpec::from_yaml(document) {
            Err(e) => errors.push(invalid(pointer, "invalid_metric", e)),
            Ok(spec) => {
                if !seen.insert((spec.namespace.clone(), spec.slug.clone())) {
                    errors.push(invalid(
                        pointer,
                        "duplicate",
                        format!("`{}/{}` appears twice", spec.namespace, spec.slug),
                    ));
                } else {
                    items.push(MetricItem { pointer, spec });
                }
            }
        }
    }
    items
}

fn parse_insights(text: &str, errors: &mut Vec<FieldError>) -> Vec<InsightItem> {
    let base = file_pointer(INSIGHTS_FILE);
    if blank(text) {
        return Vec::new();
    }
    let raw: Vec<InsightRaw> = match serde_norway::from_str(text) {
        Ok(raw) => raw,
        Err(e) => {
            errors.push(invalid(base, "invalid_file", e.to_string()));
            return Vec::new();
        }
    };
    let mut seen = BTreeSet::new();
    let mut items = Vec::new();
    for (index, r) in raw.into_iter().enumerate() {
        let pointer = format!("{base}/{index}");
        if r.name.trim().is_empty() || r.namespace.trim().is_empty() {
            errors.push(invalid(
                pointer,
                "invalid_insight",
                "name and namespace are required",
            ));
        } else if !r.query.is_object() {
            errors.push(invalid(
                format!("{pointer}/query"),
                "invalid_insight",
                "the query is a mapping",
            ));
        } else if !seen.insert((r.namespace.clone(), r.kind.as_str(), r.name.clone())) {
            errors.push(invalid(
                pointer,
                "duplicate",
                format!("the insight `{}` appears twice", r.name),
            ));
        } else {
            items.push(InsightItem {
                pointer,
                name: r.name,
                kind: r.kind,
                namespace: r.namespace,
                query: r.query,
            });
        }
    }
    items
}

fn parse_dashboards(
    text: &str,
    metrics: &[MetricItem],
    insights: &[InsightItem],
    errors: &mut Vec<FieldError>,
) -> Vec<DashboardItem> {
    let base = file_pointer(DASHBOARDS_FILE);
    if blank(text) {
        return Vec::new();
    }
    let raw: Vec<DashboardRaw> = match serde_norway::from_str(text) {
        Ok(raw) => raw,
        Err(e) => {
            errors.push(invalid(base, "invalid_file", e.to_string()));
            return Vec::new();
        }
    };
    let known: BTreeSet<(&str, &str)> = metrics
        .iter()
        .map(|m| (m.spec.namespace.as_str(), m.spec.slug.as_str()))
        .collect();
    let mut slugs = BTreeSet::new();
    let mut items = Vec::new();
    for (index, d) in raw.into_iter().enumerate() {
        let pointer = format!("{base}/{index}");
        if d.slug.trim().is_empty() || d.name.trim().is_empty() || d.namespace.trim().is_empty() {
            errors.push(invalid(
                pointer,
                "invalid_dashboard",
                "slug, name and namespace are required",
            ));
            continue;
        }
        if !slugs.insert(d.slug.clone()) {
            errors.push(invalid(
                pointer,
                "duplicate",
                format!("the dashboard `{}` appears twice", d.slug),
            ));
            continue;
        }
        if d.cards.len() > MAX_CARDS {
            errors.push(invalid(
                format!("{pointer}/cards"),
                "too_many_cards",
                format!("a dashboard holds at most {MAX_CARDS} cards"),
            ));
            continue;
        }
        let mut cards = Vec::new();
        let mut ok = true;
        for (n, card) in d.cards.iter().enumerate() {
            let at = format!("{pointer}/cards/{n}");
            match (&card.metric, &card.insight) {
                (Some(slug), None) => {
                    let namespace = card
                        .namespace
                        .clone()
                        .unwrap_or_else(|| d.namespace.clone());
                    if known.contains(&(namespace.as_str(), slug.as_str())) {
                        cards.push(Card::Metric {
                            namespace,
                            slug: slug.clone(),
                        });
                    } else {
                        ok = false;
                        errors.push(invalid(
                            at,
                            "unknown_reference",
                            format!("the pack has no metric `{namespace}/{slug}`"),
                        ));
                    }
                }
                (None, Some(name)) if card.namespace.is_none() => {
                    let hits: Vec<usize> = insights
                        .iter()
                        .enumerate()
                        .filter(|(_, i)| &i.name == name)
                        .map(|(i, _)| i)
                        .collect();
                    match hits.as_slice() {
                        [one] => cards.push(Card::Insight(*one)),
                        [] => {
                            ok = false;
                            errors.push(invalid(
                                at,
                                "unknown_reference",
                                format!("the pack has no insight `{name}`"),
                            ));
                        }
                        _ => {
                            ok = false;
                            errors.push(invalid(
                                at,
                                "ambiguous_reference",
                                format!("the pack has several insights named `{name}`"),
                            ));
                        }
                    }
                }
                _ => {
                    ok = false;
                    errors.push(invalid(
                        at,
                        "invalid_card",
                        "a card is `{metric, namespace}` or `{insight}`",
                    ));
                }
            }
        }
        if ok {
            items.push(DashboardItem {
                pointer,
                slug: d.slug,
                name: d.name,
                description: d.description,
                namespace: d.namespace,
                cards,
            });
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    const META: &str = "format: 1\nname: acme\n";
    const METRIC: &str = "slug: m_one\nname: One\nsource: product\nnamespace: acme\ntype: unique\nunit: account\nevent: a\n";

    fn codes(e: &PackError) -> Vec<(String, String)> {
        e.errors
            .iter()
            .map(|f| (f.pointer.clone(), f.code.clone()))
            .collect()
    }

    #[test]
    fn the_builtin_demo_pack_parses_and_its_cards_resolve() {
        let pack = parse(&crate::seedpack::builtin_files("demo").unwrap()).unwrap();
        assert_eq!(pack.name, "demo");
        assert!(!pack.description.is_empty());
        let dashboards = pack.dashboards.unwrap();
        assert_eq!(dashboards.len(), 1);
        assert_eq!(dashboards[0].cards.len(), 6);
        assert_eq!(pack.insights.unwrap().len(), 2);
        assert!(pack.metrics.unwrap().len() >= 4);
    }

    #[test]
    fn a_minimal_pack_has_no_sections() {
        let pack = parse(&files(&[("pack.yaml", META)])).unwrap();
        assert_eq!(
            (pack.metrics, pack.insights, pack.dashboards),
            (None, None, None)
        );
        assert_eq!(pack.description, "");
    }

    #[test]
    fn empty_and_comment_only_files_are_empty_sections() {
        let pack = parse(&files(&[
            ("pack.yaml", META),
            ("analytics/metrics.yaml", "# nothing yet\n"),
            ("product/insights.yaml", ""),
            ("product/dashboards.yaml", "[]\n"),
        ]))
        .unwrap();
        assert_eq!(pack.metrics.unwrap().len(), 0);
        assert_eq!(pack.insights.unwrap().len(), 0);
        assert_eq!(pack.dashboards.unwrap().len(), 0);
    }

    #[test]
    fn unknown_files_paths_with_dots_and_a_missing_pack_yaml_are_named() {
        let e = parse(&files(&[
            ("pack.yaml", META),
            ("x.yaml", ""),
            ("a/../pack.yaml", ""),
            ("/abs.yaml", ""),
        ]))
        .unwrap_err();
        let got = codes(&e);
        assert!(
            got.contains(&("/files/x.yaml".into(), "unknown_file".into())),
            "{got:?}"
        );
        assert!(
            got.contains(&("/files/a~1..~1pack.yaml".into(), "invalid_path".into())),
            "{got:?}"
        );
        assert!(got.contains(&("/files/~1abs.yaml".into(), "invalid_path".into())));
        let e = parse(&files(&[("analytics/metrics.yaml", METRIC)])).unwrap_err();
        assert_eq!(
            codes(&e),
            [("/files/pack.yaml".into(), "missing_file".into())]
        );
    }

    #[test]
    fn unknown_keys_formats_and_names_are_refused() {
        for (text, pointer) in [
            ("format: 1\nname: acme\nextra: 1\n", "/files/pack.yaml"),
            ("format: 2\nname: acme\n", "/files/pack.yaml/format"),
            ("format: 1\nname: Not Valid\n", "/files/pack.yaml/name"),
            ("name: acme\n", "/files/pack.yaml"),
        ] {
            let e = parse(&files(&[("pack.yaml", text)])).unwrap_err();
            assert_eq!(e.refusal, Refusal::Invalid);
            assert_eq!(e.errors[0].pointer, pointer, "{text}");
        }
    }

    #[test]
    fn limits_are_413_and_checked_before_anything_else() {
        let big = "#".repeat(MAX_FILE_BYTES + 1);
        let e = parse(&files(&[("pack.yaml", &big), ("zzz.yaml", "x")])).unwrap_err();
        assert_eq!(e.refusal, Refusal::TooLarge);
        assert_eq!(
            codes(&e),
            [("/files/pack.yaml".into(), "file_too_large".into())]
        );
        let many: BTreeMap<String, String> = (0..=MAX_FILES)
            .map(|i| (format!("f{i}"), String::new()))
            .collect();
        let e = parse(&many).unwrap_err();
        assert_eq!(e.refusal, Refusal::TooLarge);
        assert_eq!(e.errors[0].code, "too_many_files");
        let exact = "#".repeat(MAX_FILE_BYTES);
        assert!(
            parse(&files(&[
                ("pack.yaml", META),
                ("analytics/metrics.yaml", &exact)
            ]))
            .is_ok()
        );
    }

    #[test]
    fn metrics_are_split_by_document_and_a_bad_one_names_its_index() {
        let two = format!(
            "{METRIC}---\nslug: m_two\nname: Two\nsource: product\nnamespace: acme\ntype: unique\nunit: account\nevent: b\n"
        );
        let pack = parse(&files(&[
            ("pack.yaml", META),
            ("analytics/metrics.yaml", &two),
        ]))
        .unwrap();
        assert_eq!(pack.metrics.as_ref().unwrap().len(), 2);
        assert_eq!(
            pack.metrics.unwrap()[1].pointer,
            "/files/analytics~1metrics.yaml/1"
        );
        let bad = format!("{METRIC}---\nslug: m_two\nunknown: 1\n");
        let e = parse(&files(&[
            ("pack.yaml", META),
            ("analytics/metrics.yaml", &bad),
        ]))
        .unwrap_err();
        assert_eq!(
            codes(&e),
            [(
                "/files/analytics~1metrics.yaml/1".into(),
                "invalid_metric".into()
            )]
        );
        let twice = format!("{METRIC}---\n{METRIC}");
        let e = parse(&files(&[
            ("pack.yaml", META),
            ("analytics/metrics.yaml", &twice),
        ]))
        .unwrap_err();
        assert_eq!(e.errors[0].code, "duplicate");
    }

    #[test]
    fn insights_refuse_unknown_keys_and_a_non_mapping_query() {
        let unknown = "- name: A\n  kind: funnel\n  namespace: acme\n  query: {}\n  color: red\n";
        let e = parse(&files(&[
            ("pack.yaml", META),
            ("product/insights.yaml", unknown),
        ]))
        .unwrap_err();
        assert_eq!(e.errors[0].pointer, "/files/product~1insights.yaml");
        let list = "- name: A\n  kind: funnel\n  namespace: acme\n  query: [1]\n";
        let e = parse(&files(&[
            ("pack.yaml", META),
            ("product/insights.yaml", list),
        ]))
        .unwrap_err();
        assert_eq!(e.errors[0].pointer, "/files/product~1insights.yaml/0/query");
        let kind = "- name: A\n  kind: nonsense\n  namespace: acme\n  query: {}\n";
        assert!(
            parse(&files(&[
                ("pack.yaml", META),
                ("product/insights.yaml", kind)
            ]))
            .is_err()
        );
    }

    #[test]
    fn cards_resolve_inside_the_pack_and_a_missing_name_is_named() {
        let insights = "- name: A\n  kind: funnel\n  namespace: acme\n  query: {}\n";
        let ok = "- slug: d\n  name: D\n  namespace: acme\n  cards:\n    - { metric: m_one }\n    - { insight: A }\n";
        let pack = parse(&files(&[
            ("pack.yaml", META),
            ("analytics/metrics.yaml", METRIC),
            ("product/insights.yaml", insights),
            ("product/dashboards.yaml", ok),
        ]))
        .unwrap();
        assert_eq!(
            pack.dashboards.unwrap()[0].cards,
            [
                Card::Metric {
                    namespace: "acme".into(),
                    slug: "m_one".into()
                },
                Card::Insight(0)
            ]
        );
        let missing = "- slug: d\n  name: D\n  namespace: acme\n  cards:\n    - { metric: m_one }\n    - { metric: nope }\n    - { insight: B }\n    - { metric: m_one, insight: A }\n";
        let e = parse(&files(&[
            ("pack.yaml", META),
            ("analytics/metrics.yaml", METRIC),
            ("product/insights.yaml", insights),
            ("product/dashboards.yaml", missing),
        ]))
        .unwrap_err();
        assert_eq!(
            codes(&e),
            [
                (
                    "/files/product~1dashboards.yaml/0/cards/1".into(),
                    "unknown_reference".into()
                ),
                (
                    "/files/product~1dashboards.yaml/0/cards/2".into(),
                    "unknown_reference".into()
                ),
                (
                    "/files/product~1dashboards.yaml/0/cards/3".into(),
                    "invalid_card".into()
                ),
            ]
        );
    }

    const PIPELINES: &str = "- slug: partners\n  name: Partners\n  stages:\n    - { key: intro, name: Intro, kind: open }\n    - { key: won, name: Won, kind: won }\n    - { key: lost, name: Lost, kind: lost }\n";
    const FIELDS: &str = "- entity: company\n  key: region\n  label: Region\n  type: text\n";

    #[test]
    fn the_crm_files_are_allowed_and_a_valid_pair_parses() {
        let parsed = parse(&files(&[
            ("pack.yaml", META),
            ("crm/pipelines.yaml", PIPELINES),
            ("crm/fields.yaml", FIELDS),
        ]));
        assert!(parsed.is_ok(), "{parsed:?}");
        assert!(ALLOWED.contains(&"crm/pipelines.yaml") && ALLOWED.contains(&"crm/fields.yaml"));
        // Blank files are empty lists.
        let blank = parse(&files(&[
            ("pack.yaml", META),
            ("crm/pipelines.yaml", "# none\n"),
            ("crm/fields.yaml", ""),
        ]));
        assert!(blank.is_ok(), "{blank:?}");
    }

    #[test]
    fn crm_problems_carry_pointers_into_the_file() {
        let bad = |name: &str, text: &str| {
            parse(&files(&[("pack.yaml", META), (name, text)])).unwrap_err()
        };
        let e = bad("crm/pipelines.yaml", &format!("{PIPELINES}{PIPELINES}"));
        assert_eq!(
            codes(&e),
            [(
                "/files/crm~1pipelines.yaml/1".to_owned(),
                "duplicate".to_owned()
            )]
        );
        let e = bad(
            "crm/pipelines.yaml",
            &PIPELINES.replace("kind: won", "kind: draw"),
        );
        assert_eq!(codes(&e)[0].0, "/files/crm~1pipelines.yaml");
        let e = bad(
            "crm/pipelines.yaml",
            &PIPELINES.replace("key: intro", "key: Intro"),
        );
        assert_eq!(codes(&e)[0].0, "/files/crm~1pipelines.yaml/0/stages/0/key");
        let e = bad(
            "crm/fields.yaml",
            &FIELDS.replace("type: text", "type: telepathy"),
        );
        assert_eq!(
            codes(&e),
            [(
                "/files/crm~1fields.yaml/0/type".to_owned(),
                "invalid_field".to_owned()
            )]
        );
        let e = bad("crm/fields.yaml", &format!("{FIELDS}{FIELDS}"));
        assert_eq!(codes(&e)[0].1, "duplicate");
        let e = bad(
            "crm/fields.yaml",
            &FIELDS.replace("key: region", "key: region\n  extra: 1"),
        );
        assert_eq!(codes(&e)[0].1, "invalid_file");
    }
}
