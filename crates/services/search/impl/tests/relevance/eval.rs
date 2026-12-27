//! The relevance evaluation of plan SV1b (the first half of ADR-0011's Phase 1 exit gate): about
//! 200 judged queries over a fictional corpus, run through the real [`Search`] service, scored
//! with nDCG@10, MRR@10, exact-ref@1, keyword-alias@1 and recall@10 (plan D4), and gated by
//! thresholds set from the first measured baseline (plan D5).
//!
//! * The corpus and the queries are JSON files under `tests/data/relevance/`; judgments were
//!   written before the first measurement and are not edited to fit results.
//! * The eval world is `kinds::world`: a background of generated documents (bulk loaded) and the
//!   hand-written entities (indexed through the real `Indexer`).
//! * `WRAPT_SEARCH_EVAL_DUMP=<file>` writes one JSON line per query with the complete canonical
//!   response (plan D12), to prove with `diff` that a query-side change alters no result.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stderr,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::float_cmp,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::doc_markdown,
    clippy::items_after_statements,
    clippy::struct_excessive_bools,
    clippy::manual_range_contains
)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::query;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_core::principal::DataClass;
use wrapt_search_api::{
    Anchor, Group, Lang, Mode, Part, SearchRequest, SearchResults, SearchService, Visibility,
};

use crate::support::bulk::{self, LoadOptions};
use crate::support::kinds::{self, SearchWorld};
use crate::support::synth::{self, Corpus, Entity, GenDoc, Kind};

// ---- thresholds (plan D5) -----------------------------------------------------------------

/// The thresholds in force in CI (plan D5), derived from [`BASELINE`]: exact-ref@1 is the
/// invariant 1.00; keyword-alias@1 is the baseline minus 0.17 (one query of six); overall nDCG@10
/// and MRR@10 are floor2(baseline - 0.02); each category's nDCG@10 is floor2(baseline - 0.05).
pub const THRESHOLDS: Thresholds = Thresholds {
    exact_ref_at_1: 1.0,
    keyword_alias_at_1: 0.83,
    ndcg_at_10: 0.78,
    mrr_at_10: 0.83,
    category_ndcg_at_10: &[
        ("ref", 0.77),
        ("people", 0.80),
        ("typo", 0.69),
        ("topic", 0.64),
        ("phrase", 0.91),
    ],
};

/// The Phase 1 exit targets (ADR-0011): reported as met or missed, never asserted. A miss is an
/// escalation (plan D13), not a CI failure.
pub const TARGETS: Targets = Targets {
    exact_ref_at_1: 1.0,
    keyword_alias_at_1: 0.80,
    mrr_at_10: 0.80,
    ndcg_at_10: 0.75,
};

/// The baseline of 2026-10-27, after the CRM kinds took their CC4 D14 shapes (a person is a main
/// document plus a `crm.pii` email document, a company and a deal carry no body; 203 queries,
/// three of them CRM; a 20,000-document background; run twice, identical): nDCG@10 0.8098,
/// MRR@10 0.8500, exact-ref@1 1.0000, keyword-alias@1 1.0000; per category nDCG@10 ref 0.8230,
/// people 0.8539, typo 0.7496, topic 0.6977, phrase 0.9652. The baseline of 2026-10-24 was
/// nDCG@10 0.8100, MRR@10 0.8506 (ref 0.8157, people 0.8504, typo 0.7522, topic 0.7109, phrase
/// 0.9560); the thresholds were re-derived by the same rules.
pub const BASELINE: &str =
    "2026-10-27: nDCG@10 0.8098, MRR@10 0.8500, exact-ref@1 1.00, keyword-alias@1 1.00";

#[derive(Debug, Clone, Copy)]
pub struct Thresholds {
    /// Over `exact.via = canonical`: equal, an invariant.
    pub exact_ref_at_1: f64,
    /// Over `exact.via = keyword`: baseline minus 0.17 (one query of six).
    pub keyword_alias_at_1: f64,
    /// Overall: floor2(baseline - 0.02).
    pub ndcg_at_10: f64,
    /// Overall: floor2(baseline - 0.02).
    pub mrr_at_10: f64,
    /// Per category: floor2(baseline - 0.05).
    pub category_ndcg_at_10: &'static [(&'static str, f64)],
}

#[derive(Debug, Clone, Copy)]
pub struct Targets {
    pub exact_ref_at_1: f64,
    pub keyword_alias_at_1: f64,
    pub mrr_at_10: f64,
    pub ndcg_at_10: f64,
}

/// Rounds down to two decimals (the threshold rule of plan D5).
pub fn floor2(x: f64) -> f64 {
    ((x + 1e-9) * 100.0).floor() / 100.0
}

// ---- data ---------------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct AclSpec {
    pub visibility: String,
    #[serde(default)]
    pub principals: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PartSpec {
    pub part: Part,
    pub anchor: Option<Anchor>,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CorpusEntity {
    #[serde(rename = "ref")]
    pub reference: String,
    pub kind: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub facets: BTreeMap<String, Value>,
    #[serde(default)]
    pub lang: Option<Lang>,
    pub acl: AclSpec,
    #[serde(default)]
    pub data_class: Option<String>,
    #[serde(default)]
    pub affinity: Vec<String>,
    pub updated_at: String,
    #[serde(default)]
    pub occurred_at: Option<String>,
    #[serde(default)]
    pub merged_from: Vec<String>,
    #[serde(default)]
    pub parts: Vec<PartSpec>,
    /// The CRM's second person document (CC4 D14): these emails as keywords, classed `crm.pii`.
    #[serde(default)]
    pub pii_emails: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Via {
    Canonical,
    Keyword,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Exact {
    #[serde(rename = "ref")]
    pub reference: String,
    pub via: Via,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EvalQuery {
    pub id: String,
    pub category: String,
    pub q: String,
    #[serde(default)]
    pub exact: Option<Exact>,
    pub judgments: BTreeMap<String, u32>,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SliceGate {
    pub metric: String,
    pub min: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SliceCategory {
    pub name: String,
    #[serde(default)]
    pub gate: Option<SliceGate>,
}

/// The ADR-0044 meeting slice: declared categories and gates, queries arrive with CC2/CC3.
#[derive(Debug, Clone, Deserialize)]
pub struct Slice {
    pub slice: String,
    pub status: String,
    pub owner: String,
    pub expected_queries: usize,
    pub categories: Vec<SliceCategory>,
    pub queries: Vec<EvalQuery>,
}

fn parse<T: for<'de> Deserialize<'de>>(name: &str, json: &str) -> T {
    serde_json::from_str(json).unwrap_or_else(|e| panic!("{name}: {e}"))
}

macro_rules! data {
    ($path:literal) => {
        include_str!(concat!("../data/relevance/", $path))
    };
}

/// The hand-written corpus without the sentinels.
pub fn load_corpus() -> Vec<CorpusEntity> {
    [
        ("tasks", data!("corpus/tasks.json")),
        ("notes", data!("corpus/notes.json")),
        ("meetings", data!("corpus/meetings.json")),
        ("crm", data!("corpus/crm.json")),
        ("research", data!("corpus/research.json")),
    ]
    .into_iter()
    .flat_map(|(name, json)| parse::<Vec<CorpusEntity>>(name, json))
    .collect()
}

/// The leak sentinels: invisible to the eval viewer.
pub fn load_sentinels() -> Vec<CorpusEntity> {
    parse("sentinels", data!("corpus/sentinels.json"))
}

/// The 200 judged queries.
pub fn load_queries() -> Vec<EvalQuery> {
    [
        ("refs", data!("queries/refs.json")),
        ("people", data!("queries/people.json")),
        ("typos", data!("queries/typos.json")),
        ("topics", data!("queries/topics.json")),
        ("phrases", data!("queries/phrases.json")),
    ]
    .into_iter()
    .flat_map(|(name, json)| parse::<Vec<EvalQuery>>(name, json))
    .collect()
}

pub fn load_slice() -> Slice {
    parse("meetings", data!("queries/meetings.json"))
}

// ---- metrics (plan D4) --------------------------------------------------------------------

/// One result of a ranking, reduced to what judgments refer to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub reference: String,
    pub anchor: Option<String>,
}

impl Hit {
    pub fn new(reference: &str, anchor: Option<&str>) -> Self {
        Self {
            reference: reference.to_owned(),
            anchor: anchor.map(str::to_owned),
        }
    }
}

/// The flat hit list of a `group=none` response.
pub fn hits_of(results: &SearchResults) -> Vec<Hit> {
    results
        .groups
        .iter()
        .flat_map(|g| &g.items)
        .map(|h| Hit {
            reference: h.reference.clone(),
            anchor: h.anchor.clone(),
        })
        .collect()
}

const CUTOFF: usize = 10;

/// The grade of a hit: its anchored key's when the hit's anchor is exactly that key, else the
/// bare ref's, else 0 (unjudged results count as 0).
pub fn grade(judgments: &BTreeMap<String, u32>, hit: &Hit) -> u32 {
    if let Some(anchor) = &hit.anchor
        && let Some(g) = judgments.get(anchor)
    {
        return *g;
    }
    judgments.get(&hit.reference).copied().unwrap_or(0)
}

/// The entity a judgment key stands for: the key up to `@` or `#`.
pub fn key_ref(key: &str) -> &str {
    key.split(['@', '#']).next().unwrap_or(key)
}

fn dcg(grades: &[u32]) -> f64 {
    // `+ 0.0` turns the -0.0 an empty sum gives into 0.0
    0.0 + grades
        .iter()
        .take(CUTOFF)
        .enumerate()
        .map(|(i, g)| (f64::from(2u32.pow(*g)) - 1.0) / ((i + 2) as f64).log2())
        .sum::<f64>()
}

/// The ideal grades: each entity once with its best grade, descending.
fn ideal_grades(judgments: &BTreeMap<String, u32>) -> Vec<u32> {
    let mut best: BTreeMap<&str, u32> = BTreeMap::new();
    for (key, g) in judgments {
        let e = best.entry(key_ref(key)).or_insert(0);
        *e = (*e).max(*g);
    }
    let mut grades: Vec<u32> = best.into_values().collect();
    grades.sort_unstable_by(|a, b| b.cmp(a));
    grades
}

/// nDCG@10 with gain 2^g - 1 and discount log2(i + 1).
pub fn ndcg_at_10(judgments: &BTreeMap<String, u32>, hits: &[Hit]) -> f64 {
    let ideal = dcg(&ideal_grades(judgments));
    if ideal == 0.0 {
        return 0.0;
    }
    let got: Vec<u32> = hits
        .iter()
        .take(CUTOFF)
        .map(|h| grade(judgments, h))
        .collect();
    dcg(&got) / ideal
}

/// 1 / rank of the first hit with grade >= 2 within the top 10, else 0.
pub fn mrr_at_10(judgments: &BTreeMap<String, u32>, hits: &[Hit]) -> f64 {
    hits.iter()
        .take(CUTOFF)
        .position(|h| grade(judgments, h) >= 2)
        .map_or(0.0, |i| 1.0 / (i + 1) as f64)
}

/// The share of judged keys with grade >= 1 found in the top 10 (an anchored key needs its
/// passage, a bare key any hit of the entity).
pub fn recall_at_10(judgments: &BTreeMap<String, u32>, hits: &[Hit]) -> f64 {
    let wanted: Vec<&String> = judgments
        .iter()
        .filter(|(_, g)| **g >= 1)
        .map(|(k, _)| k)
        .collect();
    if wanted.is_empty() {
        return 0.0;
    }
    let top = &hits[..hits.len().min(CUTOFF)];
    let found = wanted
        .iter()
        .filter(|key| {
            top.iter()
                .any(|h| h.reference == key.as_str() || h.anchor.as_deref() == Some(key.as_str()))
        })
        .count();
    found as f64 / wanted.len() as f64
}

/// The scores of one query.
#[derive(Debug, Clone)]
pub struct QueryScore {
    pub id: String,
    pub category: String,
    pub q: String,
    pub ndcg: f64,
    pub mrr: f64,
    pub recall: f64,
    /// `Some(hit)` for `exact.via = canonical`: whether the first result is `exact.ref`.
    pub exact_ref: Option<bool>,
    /// The same for `exact.via = keyword`.
    pub keyword_alias: Option<bool>,
    /// The first three results (with their anchors).
    pub top: Vec<String>,
    /// The grade-3 judgment keys.
    pub wanted: Vec<String>,
}

pub fn score(query: &EvalQuery, hits: &[Hit]) -> QueryScore {
    let first_is = |r: &str| hits.first().is_some_and(|h| h.reference == r);
    let (exact_ref, keyword_alias) = match &query.exact {
        Some(e) if e.via == Via::Canonical => (Some(first_is(&e.reference)), None),
        Some(e) => (None, Some(first_is(&e.reference))),
        None => (None, None),
    };
    QueryScore {
        id: query.id.clone(),
        category: query.category.clone(),
        q: query.q.clone(),
        ndcg: ndcg_at_10(&query.judgments, hits),
        mrr: mrr_at_10(&query.judgments, hits),
        recall: recall_at_10(&query.judgments, hits),
        exact_ref,
        keyword_alias,
        top: hits
            .iter()
            .take(3)
            .map(|h| h.anchor.clone().unwrap_or_else(|| h.reference.clone()))
            .collect(),
        wanted: query
            .judgments
            .iter()
            .filter(|(_, g)| **g == 3)
            .map(|(k, _)| k.clone())
            .collect(),
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Means {
    pub n: usize,
    pub ndcg: f64,
    pub mrr: f64,
    pub recall: f64,
}

fn means<'a>(scores: impl Iterator<Item = &'a QueryScore>) -> Means {
    let (mut n, mut ndcg, mut mrr, mut recall) = (0usize, 0.0, 0.0, 0.0);
    for s in scores {
        n += 1;
        ndcg += s.ndcg;
        mrr += s.mrr;
        recall += s.recall;
    }
    if n == 0 {
        return Means::default();
    }
    let d = n as f64;
    Means {
        n,
        ndcg: ndcg / d,
        mrr: mrr / d,
        recall: recall / d,
    }
}

/// Overall and per-category arithmetic means, and the two exactness shares.
#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub overall: Means,
    pub categories: BTreeMap<String, Means>,
    pub exact_ref_at_1: Option<f64>,
    pub keyword_alias_at_1: Option<f64>,
}

fn share(flags: impl Iterator<Item = bool>) -> Option<f64> {
    let (mut n, mut yes) = (0usize, 0usize);
    for f in flags {
        n += 1;
        yes += usize::from(f);
    }
    (n > 0).then(|| yes as f64 / n as f64)
}

pub fn summarize(scores: &[QueryScore]) -> Summary {
    let mut categories = BTreeMap::new();
    let names: BTreeSet<&str> = scores.iter().map(|s| s.category.as_str()).collect();
    for name in names {
        categories.insert(
            name.to_owned(),
            means(scores.iter().filter(|s| s.category == name)),
        );
    }
    Summary {
        overall: means(scores.iter()),
        categories,
        exact_ref_at_1: share(scores.iter().filter_map(|s| s.exact_ref)),
        keyword_alias_at_1: share(scores.iter().filter_map(|s| s.keyword_alias)),
    }
}

// ---- the gate (plan D5) -------------------------------------------------------------------

/// The failed checks, empty when the gate passes. Each names its metric first.
pub fn gate(summary: &Summary, t: &Thresholds) -> Vec<String> {
    const EPS: f64 = 1e-9;
    let mut failures = Vec::new();
    let mut check = |name: &str, value: Option<f64>, min: f64| match value {
        Some(v) if v + EPS >= min => {}
        Some(v) => failures.push(format!("{name} {v:.4} < {min:.2}")),
        None => failures.push(format!("{name} has no queries")),
    };
    check("exact-ref@1", summary.exact_ref_at_1, t.exact_ref_at_1);
    check(
        "keyword-alias@1",
        summary.keyword_alias_at_1,
        t.keyword_alias_at_1,
    );
    check("nDCG@10", Some(summary.overall.ndcg), t.ndcg_at_10);
    check("MRR@10", Some(summary.overall.mrr), t.mrr_at_10);
    for (category, min) in t.category_ndcg_at_10 {
        check(
            &format!("nDCG@10[{category}]"),
            summary.categories.get(*category).map(|m| m.ndcg),
            *min,
        );
    }
    failures
}

/// The targets that are missed (informational).
pub fn targets_missed(summary: &Summary, t: &Targets) -> Vec<String> {
    let mut missed = Vec::new();
    let mut check = |name: &str, value: Option<f64>, min: f64| {
        if !value.is_some_and(|v| v + 1e-9 >= min) {
            missed.push(name.to_owned());
        }
    };
    check("exact-ref@1", summary.exact_ref_at_1, t.exact_ref_at_1);
    check(
        "keyword-alias@1",
        summary.keyword_alias_at_1,
        t.keyword_alias_at_1,
    );
    check("MRR@10", Some(summary.overall.mrr), t.mrr_at_10);
    check("nDCG@10", Some(summary.overall.ndcg), t.ndcg_at_10);
    missed
}

/// The ADR-0044 slice: gates per declared category that has queries; categories without queries
/// are pending. Returns `(failures, pending categories)`.
pub fn slice_gate(slice: &Slice, scores: &[QueryScore]) -> (Vec<String>, Vec<String>) {
    let (mut failures, mut pending) = (Vec::new(), Vec::new());
    for c in &slice.categories {
        let of: Vec<&QueryScore> = scores.iter().filter(|s| s.category == c.name).collect();
        if of.is_empty() {
            pending.push(c.name.clone());
            continue;
        }
        let m = means(of.iter().copied());
        if let Some(g) = &c.gate {
            let value = match g.metric.as_str() {
                "recall@10" => m.recall,
                "mrr@10" => m.mrr,
                other => panic!("unknown slice metric {other}"),
            };
            if value + 1e-9 < g.min {
                failures.push(format!(
                    "slice {} {} {value:.4} < {:.2}",
                    c.name, g.metric, g.min
                ));
            }
        }
    }
    (failures, pending)
}

// ---- canonical form (plan D12) ------------------------------------------------------------

/// The complete response, serialized in a fixed field order with full-precision scores.
pub fn canonical(results: &SearchResults) -> String {
    serde_json::to_string(results).unwrap()
}

/// One dump line: the query id and its canonical response.
pub fn dump_line(id: &str, results: &SearchResults) -> String {
    format!(
        "{{\"id\":{},\"response\":{}}}",
        serde_json::to_string(id).unwrap(),
        canonical(results)
    )
}

// ---- report -------------------------------------------------------------------------------

pub fn report(
    summary: &Summary,
    scores: &[QueryScore],
    t: &Thresholds,
    targets: &Targets,
    leaks: &[String],
    slice: &Slice,
    slice_scores: &[QueryScore],
) -> String {
    let mut out = String::new();
    let pct = |v: Option<f64>| v.map_or_else(|| "n/a".to_owned(), |v| format!("{v:.4}"));
    let _ = writeln!(out, "\n== relevance eval ({} queries) ==", scores.len());
    let _ = writeln!(
        out,
        "overall            n={:<4} nDCG@10 {:.4}  MRR@10 {:.4}  recall@10 {:.4}",
        summary.overall.n, summary.overall.ndcg, summary.overall.mrr, summary.overall.recall
    );
    for (name, m) in &summary.categories {
        let min = t
            .category_ndcg_at_10
            .iter()
            .find(|(c, _)| c == name)
            .map_or(0.0, |(_, v)| *v);
        let _ = writeln!(
            out,
            "{name:<18} n={:<4} nDCG@10 {:.4}  MRR@10 {:.4}  recall@10 {:.4}   (threshold nDCG {min:.2})",
            m.n, m.ndcg, m.mrr, m.recall
        );
    }
    let _ = writeln!(
        out,
        "exact-ref@1 {}   keyword-alias@1 {}",
        pct(summary.exact_ref_at_1),
        pct(summary.keyword_alias_at_1)
    );
    let _ = writeln!(out, "-- thresholds (CI) --");
    let failures = gate(summary, t);
    let _ = writeln!(
        out,
        "exact-ref@1 >= {:.2}; keyword-alias@1 >= {:.2}; nDCG@10 >= {:.2}; MRR@10 >= {:.2}: {}",
        t.exact_ref_at_1,
        t.keyword_alias_at_1,
        t.ndcg_at_10,
        t.mrr_at_10,
        if failures.is_empty() {
            "PASS".to_owned()
        } else {
            format!("FAIL {failures:?}")
        }
    );
    let _ = writeln!(out, "-- Phase 1 exit targets (reported, not asserted) --");
    let missed = targets_missed(summary, targets);
    let _ = writeln!(
        out,
        "exact-ref@1 = {:.2}; keyword-alias@1 >= {:.2}; MRR@10 >= {:.2}; nDCG@10 >= {:.2}: {}",
        targets.exact_ref_at_1,
        targets.keyword_alias_at_1,
        targets.mrr_at_10,
        targets.ndcg_at_10,
        if missed.is_empty() {
            "all met".to_owned()
        } else {
            format!("MISSED {missed:?}")
        }
    );
    let _ = writeln!(out, "-- leaks --");
    let _ = writeln!(
        out,
        "{}",
        if leaks.is_empty() {
            "none".to_owned()
        } else {
            format!("LEAK {leaks:?}")
        }
    );
    let _ = writeln!(out, "-- ADR-0044 meeting slice --");
    let (slice_failures, pending) = slice_gate(slice, slice_scores);
    if slice_scores.is_empty() {
        let _ = writeln!(
            out,
            "pending ({}), 0 of {}",
            slice.owner, slice.expected_queries
        );
    } else {
        let _ = writeln!(
            out,
            "{} queries; failures {slice_failures:?}; pending categories {pending:?}",
            slice_scores.len()
        );
    }
    let _ = writeln!(out, "-- ten worst queries (lowest nDCG@10) --");
    let mut worst: Vec<&QueryScore> = scores.iter().collect();
    worst.sort_by(|a, b| a.ndcg.total_cmp(&b.ndcg).then_with(|| a.id.cmp(&b.id)));
    for s in worst.into_iter().take(10) {
        let _ = writeln!(
            out,
            "{:<9} nDCG {:.3} {:?} top3 {:?} wanted {:?}",
            s.id, s.ndcg, s.q, s.top, s.wanted
        );
    }
    out
}

// ---- the world ----------------------------------------------------------------------------

/// The eval viewer and "the other user" of the corpus's ACLs. Neither is in synth's pool.
pub fn viewer_id() -> Uuid {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_00ee_0000_0001)
}

pub fn other_id() -> Uuid {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_00ee_0000_0002)
}

fn user_of(name: &str) -> Uuid {
    match name {
        "viewer" => viewer_id(),
        "other" => other_id(),
        other => panic!("unknown user {other}"),
    }
}

/// `Uuid::from_bytes` of the first 16 bytes of SHA-256(`"eval:" + ref`).
pub fn eval_id(reference: &str) -> Uuid {
    let digest = Sha256::digest(format!("eval:{reference}").as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    Uuid::from_bytes(bytes)
}

fn kind_of(name: &str) -> Kind {
    Kind::ALL
        .into_iter()
        .find(|k| k.entity_type() == name)
        .unwrap_or_else(|| panic!("unknown kind {name}"))
}

fn data_class_of(name: &str) -> DataClass {
    [
        DataClass::Revenue,
        DataClass::CrmPii,
        DataClass::RecordingsPrivate,
    ]
    .into_iter()
    .find(|c| c.as_str() == name)
    .unwrap_or_else(|| panic!("unknown data class {name}"))
}

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap_or_else(|e| panic!("timestamp {s}: {e}"))
}

pub fn split_ref(reference: &str) -> (&str, u64) {
    let (prefix, number) = reference.split_once('-').expect("PREFIX-n");
    (prefix, number.parse().expect("number"))
}

/// The fixture entity of a corpus entity: `main` document plus anchored parts, all with the
/// entity's ACL.
pub fn to_entity(e: &CorpusEntity) -> Entity {
    let kind = kind_of(&e.kind);
    let (prefix, number) = split_ref(&e.reference);
    assert_eq!(prefix, kind.prefix(), "{}: prefix of kind", e.reference);
    let visibility = match e.acl.visibility.as_str() {
        "org" => Visibility::Org,
        "restricted" => Visibility::Restricted,
        other => panic!("visibility {other}"),
    };
    let mut principals: Vec<Uuid> = e.acl.principals.iter().map(|p| user_of(p)).collect();
    principals.sort_unstable();
    principals.dedup();
    let mut affinity: Vec<Uuid> = e.affinity.iter().map(|p| user_of(p)).collect();
    affinity.sort_unstable();
    affinity.dedup();
    let lang = e.lang.unwrap_or(Lang::Simple);
    let occurred_at = e.occurred_at.as_deref().map(ts);
    let mut keywords = e.keywords.clone();
    if kind == Kind::Task {
        keywords.push(e.reference.clone());
    }
    let doc_id = |slot: usize| eval_id(&format!("{}/{slot}", e.reference));
    let mut docs = vec![GenDoc {
        doc_id: doc_id(0),
        part: Part::Main,
        anchor: None,
        title: e.title.clone(),
        subtitle: e.subtitle.clone(),
        body: e.body.clone().unwrap_or_default(),
        keywords,
        facets: e.facets.clone(),
        lang,
        affinity: affinity.clone(),
        occurred_at,
        data_class: None,
    }];
    if !e.pii_emails.is_empty() {
        docs.push(GenDoc {
            doc_id: doc_id(1000),
            part: Part::Main,
            anchor: None,
            title: e.title.clone(),
            subtitle: None,
            body: String::new(),
            keywords: e.pii_emails.clone(),
            facets: BTreeMap::new(),
            lang,
            affinity: affinity.clone(),
            occurred_at,
            data_class: Some(DataClass::CrmPii),
        });
    }
    for (i, p) in e.parts.iter().enumerate() {
        docs.push(GenDoc {
            doc_id: doc_id(i + 1),
            part: p.part,
            anchor: p.anchor.clone(),
            title: p.title.clone(),
            subtitle: None,
            body: p.body.clone(),
            keywords: Vec::new(),
            facets: BTreeMap::new(),
            lang,
            affinity: affinity.clone(),
            occurred_at,
            data_class: None,
        });
    }
    Entity {
        index: 0,
        id: eval_id(&e.reference),
        kind,
        number,
        reference: e.reference.clone(),
        title: e.title.clone(),
        visibility,
        principals,
        data_class: e.data_class.as_deref().map(data_class_of),
        updated_at: ts(&e.updated_at),
        docs,
    }
}

/// Writes the `graph.entity` rows (the entity, and a merged row per `merged_from`) and indexes
/// the entities through the real indexer.
pub async fn add_entities(world: &SearchWorld, entities: &[CorpusEntity]) {
    let pool = world.test.admin();
    let fixtures: Vec<Entity> = entities.iter().map(to_entity).collect();
    for f in &fixtures {
        query(
            "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, \
             visibility, acl_principals, data_class) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(f.id)
        .bind(f.kind.prefix())
        .bind(i64::try_from(f.number).unwrap())
        .bind(f.kind.module())
        .bind(f.kind.entity_type())
        .bind(&f.title)
        .bind(f.visibility.as_str())
        .bind(&f.principals)
        .bind(f.data_class.map(DataClass::as_str))
        .execute(pool)
        .await
        .unwrap();
    }
    for (e, f) in entities.iter().zip(&fixtures) {
        for old in &e.merged_from {
            let (prefix, number) = split_ref(old);
            query(
                "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, \
                 visibility, state, merged_into) \
                 VALUES ($1, $2, $3, $4, $5, $6, 'org', 'merged', $7)",
            )
            .bind(eval_id(old))
            .bind(prefix)
            .bind(i64::try_from(number).unwrap())
            .bind(f.kind.module())
            .bind(f.kind.entity_type())
            .bind(&f.title)
            .bind(f.id)
            .execute(pool)
            .await
            .unwrap();
        }
    }
    for f in &fixtures {
        world.index(f).await;
    }
}

/// The seed and size of the generated background.
pub const BACKGROUND_SEED: u64 = 20_261_024;
pub const BACKGROUND_DOCS: u64 = 20_000;
pub const BACKGROUND_FIRST_NUMBER: u64 = 100_000;

/// The eval world: hand-written entities (with the sentinels), then the generated background.
pub async fn eval_world() -> SearchWorld {
    let world = kinds::world(8).await;
    let mut all = load_corpus();
    all.extend(load_sentinels());
    add_entities(&world, &all).await;
    let background =
        Corpus::new(BACKGROUND_SEED, BACKGROUND_DOCS).with_first_number(BACKGROUND_FIRST_NUMBER);
    bulk::load(
        &world.test.connect_options(),
        &background,
        &LoadOptions::default(),
    )
    .await
    .unwrap();
    world
}

/// The eval principal: a member session for "viewer" holding only `crm.pii`.
pub fn eval_cx() -> wrapt_core::Ctx {
    kinds::cx_for(kinds::principal_of(viewer_id(), &[DataClass::CrmPii]))
}

pub fn eval_request(q: &str) -> SearchRequest {
    SearchRequest {
        q: q.to_owned(),
        kinds: None,
        facets: None,
        mode: Mode::Lexical,
        group: Group::None,
        limit: Some(10),
        cursor: None,
        project: None,
    }
}

/// Runs every query through `Search::query`, in order.
pub async fn run_queries(world: &SearchWorld, queries: &[EvalQuery]) -> Vec<SearchResults> {
    let cx = eval_cx();
    let mut out = Vec::with_capacity(queries.len());
    for q in queries {
        out.push(
            world
                .search
                .query(&cx, eval_request(&q.q))
                .await
                .unwrap_or_else(|e| panic!("{}: {e:?}", q.id)),
        );
    }
    out
}

/// Runs the ADR-0044 slice's queries through `Search::query` and scores them, as the main set's;
/// nothing while the slice is pending (CC2/CC3). Returns the responses and the scores.
pub async fn run_slice(
    world: &SearchWorld,
    slice: &Slice,
) -> (Vec<SearchResults>, Vec<QueryScore>) {
    let results = run_queries(world, &slice.queries).await;
    let lists: Vec<Vec<Hit>> = results.iter().map(hits_of).collect();
    let scores = score_all(&slice.queries, &lists);
    (results, scores)
}

/// The ADR-0044 slice's scores.
pub async fn slice_scores(world: &SearchWorld, slice: &Slice) -> Vec<QueryScore> {
    run_slice(world, slice).await.1
}

pub fn score_all(queries: &[EvalQuery], lists: &[Vec<Hit>]) -> Vec<QueryScore> {
    queries
        .iter()
        .zip(lists)
        .map(|(q, h)| score(q, h))
        .collect()
}

/// The sentinel refs found in any result: `(query id, ref)`.
pub fn leaks(queries: &[EvalQuery], results: &[SearchResults]) -> Vec<String> {
    let sentinels: HashSet<String> = load_sentinels().into_iter().map(|e| e.reference).collect();
    let mut found = Vec::new();
    for (q, r) in queries.iter().zip(results) {
        for h in hits_of(r) {
            if sentinels.contains(&h.reference) {
                found.push(format!("{} -> {}", q.id, h.reference));
            }
        }
    }
    found
}

/// Writes the dump when `WRAPT_SEARCH_EVAL_DUMP` names a file: one line per query, by id.
pub fn write_dump(queries: &[EvalQuery], results: &[SearchResults]) {
    let Ok(path) = std::env::var("WRAPT_SEARCH_EVAL_DUMP") else {
        return;
    };
    if path.is_empty() {
        return;
    }
    let mut lines: Vec<(&str, String)> = queries
        .iter()
        .zip(results)
        .map(|(q, r)| (q.id.as_str(), dump_line(&q.id, r)))
        .collect();
    lines.sort_by(|a, b| a.0.cmp(b.0));
    let mut text = lines
        .into_iter()
        .map(|l| l.1)
        .collect::<Vec<_>>()
        .join("\n");
    text.push('\n');
    std::fs::write(&path, text).unwrap_or_else(|e| panic!("dump {path}: {e}"));
}

// ---- tests: pure --------------------------------------------------------------------------

fn judged(pairs: &[(&str, u32)]) -> BTreeMap<String, u32> {
    pairs.iter().map(|(k, g)| ((*k).to_owned(), *g)).collect()
}

fn bare(refs: &[&str]) -> Vec<Hit> {
    refs.iter().map(|r| Hit::new(r, None)).collect()
}

fn approx(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-9, "{a} != {b}");
}

#[test]
fn ndcg_matches_hand_computed_cases() {
    let j = judged(&[("A", 3), ("B", 3), ("C", 2), ("D", 2), ("E", 1)]);
    // perfect order
    approx(ndcg_at_10(&j, &bare(&["A", "B", "C", "D", "E"])), 1.0);

    // Ranked grades [3, 2, 3, 0, 1, 2] against the ideal [3, 3, 2, 2, 1]; gain 2^g - 1,
    // discount log2(i + 1):
    //   DCG  = 7/log2(2) + 3/log2(3) + 7/log2(4) + 0/log2(5) + 1/log2(6) + 3/log2(7)
    //        = 7 + 1.8927893 + 3.5 + 0 + 0.3868528 + 1.0686215 = 13.8482636
    //   IDCG = 7/log2(2) + 7/log2(3) + 3/log2(4) + 3/log2(5) + 1/log2(6)
    //        = 7 + 4.4165078 + 1.5 + 1.2920297 + 0.3868528 = 14.5953903
    //   nDCG = 13.8482636 / 14.5953903 = 0.948813
    let ranked = bare(&["A", "C", "B", "X", "E", "D"]);
    let dcg = 7.0 / 1.0
        + 3.0 / 3f64.log2()
        + 7.0 / 4f64.log2()
        + 0.0 / 5f64.log2()
        + 1.0 / 6f64.log2()
        + 3.0 / 7f64.log2();
    let idcg =
        7.0 / 1.0 + 7.0 / 3f64.log2() + 3.0 / 4f64.log2() + 3.0 / 5f64.log2() + 1.0 / 6f64.log2();
    approx(ndcg_at_10(&j, &ranked), dcg / idcg);
    assert!((ndcg_at_10(&j, &ranked) - 0.948_813).abs() < 1e-5);

    // nothing relevant
    approx(ndcg_at_10(&j, &bare(&["X", "Y"])), 0.0);
    approx(ndcg_at_10(&j, &[]), 0.0);

    // a relevant item at rank 11 does not count
    let mut late = bare(&["X"; 10]);
    late.push(Hit::new("A", None));
    approx(ndcg_at_10(&j, &late), 0.0);
}

#[test]
fn mrr_counts_the_first_grade_two_or_more() {
    let j = judged(&[("A", 3), ("B", 2), ("C", 1)]);
    approx(mrr_at_10(&j, &bare(&["A", "B"])), 1.0);
    approx(mrr_at_10(&j, &bare(&["X", "Y", "B"])), 1.0 / 3.0);
    approx(mrr_at_10(&j, &bare(&["X", "Y", "Z"])), 0.0);
    // a grade 1 before a grade 2 does not count
    approx(mrr_at_10(&j, &bare(&["C", "B", "A"])), 0.5);
    // only the grade 1 present
    approx(mrr_at_10(&j, &bare(&["C"])), 0.0);
    // rank 11 is outside the cutoff
    let mut late = bare(&["X"; 10]);
    late.push(Hit::new("A", None));
    approx(mrr_at_10(&j, &late), 0.0);
}

fn exact_query(id: &str, q: &str, target: &str, via: Via) -> EvalQuery {
    EvalQuery {
        id: id.to_owned(),
        category: "ref".to_owned(),
        q: q.to_owned(),
        exact: Some(Exact {
            reference: target.to_owned(),
            via,
        }),
        judgments: judged(&[(target, 3)]),
        note: None,
    }
}

#[test]
fn exact_ref_at_one_checks_only_the_first_result() {
    let canon = exact_query("c1", "T-1", "T-1", Via::Canonical);
    let keyword = exact_query("k1", "OLD-1", "T-2", Via::Keyword);
    let scores = [
        score(&canon, &bare(&["T-1", "T-9"])),
        score(&canon, &bare(&["T-9", "T-1"])),
        score(&keyword, &bare(&["T-9", "T-2"])),
        score(&keyword, &bare(&["T-2"])),
    ];
    assert_eq!(scores[0].exact_ref, Some(true));
    assert_eq!(scores[1].exact_ref, Some(false));
    // keyword queries feed keyword-alias@1 only
    assert_eq!(scores[2].exact_ref, None);
    assert_eq!(scores[2].keyword_alias, Some(false));
    assert_eq!(scores[3].keyword_alias, Some(true));
    let s = summarize(&scores);
    approx(s.exact_ref_at_1.unwrap(), 0.5);
    approx(s.keyword_alias_at_1.unwrap(), 0.5);
    // no results at all is a miss
    assert_eq!(score(&canon, &[]).exact_ref, Some(false));
    // a query without `exact` feeds neither
    let plain = EvalQuery {
        exact: None,
        ..canon
    };
    let s = score(&plain, &bare(&["T-1"]));
    assert!(s.exact_ref.is_none() && s.keyword_alias.is_none());
}

#[test]
fn anchored_judgments_need_the_passage() {
    let j = judged(&[("M-7@00:02:10", 3), ("M-7", 1), ("N-2#b2", 2)]);
    let right = Hit::new("M-7", Some("M-7@00:02:10"));
    let other_passage = Hit::new("M-7", Some("M-7@00:05:00"));
    let no_anchor = Hit::new("M-7", None);
    assert_eq!(grade(&j, &right), 3);
    // the right entity with another anchor gets the bare ref's grade, not the anchored one
    assert_eq!(grade(&j, &other_passage), 1);
    assert_eq!(grade(&j, &no_anchor), 1);
    assert_eq!(grade(&j, &Hit::new("N-2", Some("N-2#b2"))), 2);
    assert_eq!(grade(&j, &Hit::new("N-2", Some("N-2#b3"))), 0);

    // the ideal DCG takes each entity's best grade once: [3, 2], not [3, 2, 1]
    let ideal = 7.0 / 1.0 + 3.0 / 3f64.log2();
    approx(
        ndcg_at_10(&j, &[right.clone(), Hit::new("N-2", Some("N-2#b2"))]),
        1.0,
    );
    let got = 1.0 / 1.0 + 3.0 / 3f64.log2();
    approx(
        ndcg_at_10(
            &j,
            &[other_passage.clone(), Hit::new("N-2", Some("N-2#b2"))],
        ),
        got / ideal,
    );

    // MRR: the wrong passage is a grade 1, so the first grade >= 2 is the note
    approx(
        mrr_at_10(&j, &[other_passage, Hit::new("N-2", Some("N-2#b2"))]),
        0.5,
    );
}

#[test]
fn recall_at_ten_counts_judged_items() {
    let j = judged(&[("A", 3), ("B", 2), ("C", 1), ("D", 0), ("M-7@00:02:10", 3)]);
    // grade 0 keys are not wanted: four items, A and C found
    let hits = vec![
        Hit::new("A", None),
        Hit::new("X", None),
        Hit::new("C", None),
        Hit::new("M-7", Some("M-7@00:09:00")),
    ];
    approx(recall_at_10(&j, &hits), 0.5);
    // the right passage counts
    let hits = vec![Hit::new("M-7", Some("M-7@00:02:10"))];
    approx(recall_at_10(&j, &hits), 0.25);
    // outside the top 10 does not count
    let mut late = bare(&["X"; 10]);
    late.push(Hit::new("A", None));
    approx(recall_at_10(&j, &late), 0.0);
}

#[test]
fn unjudged_results_count_as_zero() {
    let j = judged(&[("A", 3)]);
    assert_eq!(grade(&j, &Hit::new("Z", None)), 0);
    // unjudged results before the target push it down but add nothing
    let with_noise = bare(&["Z1", "Z2", "A"]);
    approx(ndcg_at_10(&j, &with_noise), 1.0 / 4f64.log2());
    approx(ndcg_at_10(&j, &bare(&["A", "Z1", "Z2"])), 1.0);
}

#[test]
fn categories_aggregate_by_mean() {
    let mk = |id: &str, cat: &str, ndcg: f64, mrr: f64| QueryScore {
        id: id.to_owned(),
        category: cat.to_owned(),
        q: String::new(),
        ndcg,
        mrr,
        recall: 1.0,
        exact_ref: None,
        keyword_alias: None,
        top: Vec::new(),
        wanted: Vec::new(),
    };
    let scores = [
        mk("a", "x", 1.0, 1.0),
        mk("b", "x", 0.5, 0.0),
        mk("c", "y", 0.25, 0.5),
    ];
    let s = summarize(&scores);
    assert_eq!(s.categories["x"].n, 2);
    approx(s.categories["x"].ndcg, 0.75);
    approx(s.categories["x"].mrr, 0.5);
    approx(s.categories["y"].ndcg, 0.25);
    assert_eq!(s.overall.n, 3);
    approx(s.overall.ndcg, 1.75 / 3.0);
    approx(s.overall.mrr, 1.5 / 3.0);
}

/// A summary whose every gated value sits exactly at `t`, minus `drop` on the chosen metric.
fn summary_at(t: &Thresholds, drop: Option<&str>, by: f64) -> Summary {
    let d = |name: &str| if drop == Some(name) { by } else { 0.0 };
    let mut categories = BTreeMap::new();
    for (c, min) in t.category_ndcg_at_10 {
        categories.insert(
            (*c).to_owned(),
            Means {
                n: 10,
                ndcg: min - d(c),
                mrr: 1.0,
                recall: 1.0,
            },
        );
    }
    Summary {
        overall: Means {
            n: 200,
            ndcg: t.ndcg_at_10 - d("ndcg"),
            mrr: t.mrr_at_10 - d("mrr"),
            recall: 1.0,
        },
        categories,
        exact_ref_at_1: Some(t.exact_ref_at_1 - d("exact")),
        keyword_alias_at_1: Some(t.keyword_alias_at_1 - d("keyword")),
    }
}

#[test]
fn the_gate_passes_at_the_thresholds_and_fails_just_below() {
    let t = &THRESHOLDS;
    assert!(gate(&summary_at(t, None, 0.0), t).is_empty());
    let mut metrics = vec!["exact", "keyword", "ndcg", "mrr"];
    metrics.extend(t.category_ndcg_at_10.iter().map(|(c, _)| *c));
    for m in metrics {
        let failures = gate(&summary_at(t, Some(m), 0.005), t);
        // a threshold of 0 cannot be undercut by a ratio, so only those with room are checked
        let value = match m {
            "exact" => t.exact_ref_at_1,
            "keyword" => t.keyword_alias_at_1,
            "ndcg" => t.ndcg_at_10,
            "mrr" => t.mrr_at_10,
            c => {
                t.category_ndcg_at_10
                    .iter()
                    .find(|(n, _)| *n == c)
                    .unwrap()
                    .1
            }
        };
        assert!(
            value > 0.0,
            "{m}: the threshold is still 0 (baseline not set)"
        );
        assert_eq!(failures.len(), 1, "{m}: {failures:?}");
    }
    // the invariant: exact-ref@1 is 1.00 and one miss fails it
    approx(t.exact_ref_at_1, 1.0);
    // a missing sample fails too
    let mut s = summary_at(t, None, 0.0);
    s.keyword_alias_at_1 = None;
    assert_eq!(gate(&s, t).len(), 1);
}

/// Reverses each ranking, and moves the first result to tenth.
fn degrade(lists: &[Vec<Hit>]) -> Vec<Vec<Hit>> {
    lists
        .iter()
        .map(|l| {
            let mut top: Vec<Hit> = l.iter().take(10).cloned().collect();
            top.reverse();
            if !top.is_empty() {
                let first = top.remove(0);
                let at = top.len().min(9);
                top.insert(at, first);
            }
            top
        })
        .collect()
}

/// Synthetic queries with ten results each, the right one first, and the thresholds they need.
fn synthetic_set() -> (Vec<EvalQuery>, Vec<Vec<Hit>>) {
    let mut queries = Vec::new();
    let mut lists = Vec::new();
    for (i, category) in ["ref", "people", "typo", "topic", "phrase"]
        .iter()
        .enumerate()
    {
        for n in 0..4 {
            let target = format!("T-{}", 1000 + i * 10 + n);
            let mut q = exact_query(&format!("s{i}{n}"), &target, &target, Via::Canonical);
            q.category = (*category).to_owned();
            q.judgments.insert(format!("T-{}", 2000 + i * 10 + n), 2);
            let mut hits = vec![
                Hit::new(&target, None),
                Hit::new(&format!("T-{}", 2000 + i * 10 + n), None),
            ];
            hits.extend((0..8).map(|k| Hit::new(&format!("T-{}", 5000 + k), None)));
            queries.push(q);
            lists.push(hits);
        }
    }
    let mut kw = exact_query("kw", "OLD-1", "T-3000", Via::Keyword);
    kw.category = "ref".to_owned();
    let mut hits = vec![Hit::new("T-3000", None)];
    hits.extend((0..9).map(|k| Hit::new(&format!("T-{}", 5000 + k), None)));
    queries.push(kw);
    lists.push(hits);
    (queries, lists)
}

#[test]
fn a_degraded_ranking_fails_the_gate() {
    let (queries, lists) = synthetic_set();
    let t = Thresholds {
        exact_ref_at_1: 1.0,
        keyword_alias_at_1: 0.0,
        ndcg_at_10: 0.98,
        mrr_at_10: 0.98,
        category_ndcg_at_10: &[("ref", 0.95), ("people", 0.95)],
    };
    let good = summarize(&score_all(&queries, &lists));
    assert!(gate(&good, &t).is_empty(), "{:?}", gate(&good, &t));
    let bad = summarize(&score_all(&queries, &degrade(&lists)));
    let failures = gate(&bad, &t);
    for metric in ["exact-ref@1", "nDCG@10", "MRR@10"] {
        assert!(
            failures.iter().any(|f| f.starts_with(metric)),
            "{metric} did not fail: {failures:?}"
        );
    }
}

#[test]
fn the_meeting_slice_gates_apply_once_it_has_queries() {
    let mut slice = load_slice();
    let mk = |id: &str, cat: &str, mrr: f64, recall: f64| QueryScore {
        id: id.to_owned(),
        category: cat.to_owned(),
        q: String::new(),
        ndcg: 1.0,
        mrr,
        recall,
        exact_ref: None,
        keyword_alias: None,
        top: Vec::new(),
        wanted: Vec::new(),
    };
    // no queries: every category is pending, nothing fails
    let (failures, pending) = slice_gate(&slice, &[]);
    assert!(failures.is_empty());
    assert_eq!(pending.len(), 5);

    // moment recall@10: 0.85 fails, 0.95 passes
    let moment = |r: f64| vec![mk("m1", "moment", 1.0, r)];
    assert_eq!(slice_gate(&slice, &moment(0.85)).0.len(), 1);
    assert!(slice_gate(&slice, &moment(0.95)).0.is_empty());
    // meeting MRR@10: 0.65 fails, 0.75 passes
    let meeting = |m: f64| vec![mk("m2", "meeting", m, 1.0)];
    assert_eq!(slice_gate(&slice, &meeting(0.65)).0.len(), 1);
    assert!(slice_gate(&slice, &meeting(0.75)).0.is_empty());
    // the other categories have no gate and are not pending once they have queries
    let theme = vec![mk("m3", "theme", 0.0, 0.0)];
    let (failures, pending) = slice_gate(&slice, &theme);
    assert!(failures.is_empty());
    assert!(!pending.contains(&"theme".to_owned()));
    slice.categories.clear();
    assert!(slice_gate(&slice, &theme).0.is_empty());
}

fn sample_results() -> SearchResults {
    serde_json::from_value(serde_json::json!({
        "groups": [{"kind": null, "total_estimate": 2, "next_cursor": null, "items": [{
            "ref": "M-41", "kind": "meeting", "title": "Pilot", "subtitle": null,
            "snippet": "the pilot", "anchor": "M-41@00:02:10",
            "anchor_detail": {"t_ms": 130000},
            "highlights": {"title": [], "snippet": [[4, 9]]},
            "chip": {"status": null}, "more_anchors": [], "score": 12.4}]}],
        "next_cursor": null, "truncated": false}))
    .unwrap()
}

#[test]
fn canonical_forms_differ_when_any_field_differs() {
    let base = sample_results();
    assert_eq!(canonical(&base), canonical(&sample_results()));
    let variants: Vec<(&str, SearchResults)> = vec![
        ("anchor", {
            let mut r = base.clone();
            r.groups[0].items[0].anchor = Some("M-41@00:03:15".to_owned());
            r
        }),
        ("snippet", {
            let mut r = base.clone();
            r.groups[0].items[0].snippet = Some("the pilot!".to_owned());
            r
        }),
        ("score", {
            let mut r = base.clone();
            r.groups[0].items[0].score = 12.400_000_000_000_002;
            r
        }),
        ("group cursor", {
            let mut r = base.clone();
            r.groups[0].next_cursor = Some("c1".to_owned());
            r
        }),
        ("cursor", {
            let mut r = base.clone();
            r.next_cursor = Some("c1".to_owned());
            r
        }),
        ("highlights", {
            let mut r = base.clone();
            r.groups[0].items[0].highlights.snippet = vec![[4, 10]];
            r
        }),
        ("truncated", {
            let mut r = base.clone();
            r.truncated = true;
            r
        }),
    ];
    let mut seen = HashSet::new();
    seen.insert(canonical(&base));
    for (name, v) in variants {
        assert_eq!(hits_of(&v)[0].reference, "M-41");
        assert!(seen.insert(canonical(&v)), "{name} did not change the form");
    }
    // the dump line carries the id and the canonical response
    let line = dump_line("q1", &base);
    assert!(line.starts_with("{\"id\":\"q1\",\"response\":{\"groups\""));
    let parsed: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(parsed["response"]["groups"][0]["items"][0]["score"], 12.4);
}

#[test]
fn floor2_rounds_down() {
    approx(floor2(0.7349), 0.73);
    approx(floor2(0.73), 0.73);
    approx(floor2(0.999_999), 0.99);
    approx(floor2(0.0), 0.0);
}

// ---- tests: the data ----------------------------------------------------------------------

/// The plan's category sizes (D3).
const CATEGORY_COUNTS: [(&str, usize); 5] = [
    ("ref", 40),
    ("people", 30),
    ("typo", 40),
    ("topic", 50),
    ("phrase", 40),
];

#[test]
fn the_eval_set_is_well_formed() {
    let queries = load_queries();
    let slice = load_slice();
    let corpus = load_corpus();
    let sentinels: HashSet<String> = load_sentinels().into_iter().map(|e| e.reference).collect();
    assert!(
        (190..=210).contains(&queries.len()),
        "{} queries",
        queries.len()
    );
    for (category, target) in CATEGORY_COUNTS {
        let n = queries.iter().filter(|q| q.category == category).count();
        let slack = (target as f64 * 0.10).ceil() as usize;
        assert!(
            n + slack >= target && n <= target + slack,
            "{category}: {n} queries, target {target} +-10%"
        );
    }
    let categories: HashSet<&str> = CATEGORY_COUNTS.iter().map(|c| c.0).collect();
    assert!(
        queries
            .iter()
            .all(|q| categories.contains(q.category.as_str()))
    );

    let mut ids = HashSet::new();
    assert!(
        queries
            .iter()
            .chain(&slice.queries)
            .all(|q| ids.insert(q.id.as_str())),
        "ids are unique, the slice's included"
    );

    // refs, merged refs, anchors and keywords of the corpus
    let mut refs: HashSet<&str> = HashSet::new();
    let mut anchors: HashSet<String> = HashSet::new();
    let mut keywords: HashMap<&str, Vec<String>> = HashMap::new();
    for e in &corpus {
        refs.insert(&e.reference);
        refs.extend(e.merged_from.iter().map(String::as_str));
        for p in &e.parts {
            if let Some(a) = &p.anchor {
                anchors.insert(format!("{}{}", e.reference, a.suffix()));
            }
        }
        let mut k: Vec<String> = e.keywords.iter().map(|k| k.to_lowercase()).collect();
        k.push(e.reference.to_lowercase());
        keywords.insert(&e.reference, k);
    }
    for q in queries.iter().chain(&slice.queries) {
        assert!(!q.q.trim().is_empty(), "{}: empty query", q.id);
        assert!(
            q.judgments.values().any(|g| *g == 3),
            "{}: no grade 3 judgment",
            q.id
        );
        assert!(
            q.judgments.values().all(|g| (1..=3).contains(g)),
            "{}: grades are 1..=3",
            q.id
        );
        for key in q.judgments.keys() {
            let r = key_ref(key);
            assert!(refs.contains(r), "{}: {key} is not in the corpus", q.id);
            assert!(!sentinels.contains(r), "{}: {key} is a sentinel", q.id);
            if key != r {
                assert!(anchors.contains(key), "{}: no passage {key}", q.id);
            }
        }
        if let Some(e) = &q.exact {
            assert!(refs.contains(e.reference.as_str()), "{}: exact.ref", q.id);
            assert!(
                q.judgments.get(&e.reference) == Some(&3),
                "{}: the exact ref is the grade 3 item",
                q.id
            );
            if e.via == Via::Keyword {
                let have = &keywords[e.reference.as_str()];
                assert!(
                    have.contains(&q.q.to_lowercase()),
                    "{}: {} does not carry the keyword {}",
                    q.id,
                    e.reference,
                    q.q
                );
            }
        }
    }

    // the sentinels are not in the corpus, and the slice declares ADR-0044's categories
    assert!(sentinels.len() >= 10);
    assert!(sentinels.iter().all(|s| !refs.contains(s.as_str())));
    let names: Vec<&str> = slice.categories.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["moment", "meeting", "theme", "person", "decision"]);
    assert_eq!(slice.expected_queries, 60);
    // pending (no queries) until CC2/CC3 adds them; then each is in a declared category and is
    // checked above like the main set's
    assert_eq!(
        slice.status == "pending",
        slice.queries.is_empty(),
        "status {:?} with {} queries",
        slice.status,
        slice.queries.len()
    );
    for q in &slice.queries {
        assert!(
            names.contains(&q.category.as_str()),
            "{}: {} is not a slice category",
            q.id,
            q.category
        );
    }
}

fn tokens(s: &str) -> impl Iterator<Item = String> + '_ {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_lowercase)
}

#[test]
fn eval_names_are_not_generator_names() {
    // Person names and the pseudo-word that leads a generated company name are compared. The
    // last word of a generated company (`Labs`, `Logistics`, ...) is a generic suffix that real
    // company names share, so it is left out.
    let mut generator: HashSet<String> = HashSet::new();
    for n in synth::first_names().iter().chain(synth::last_names()) {
        generator.extend(tokens(n));
    }
    for n in synth::companies() {
        let all: Vec<String> = tokens(n).collect();
        generator.extend(all[..all.len().saturating_sub(1)].iter().cloned());
    }
    let corpus = load_corpus();
    for e in corpus
        .iter()
        .filter(|e| matches!(e.kind.as_str(), "person" | "company"))
    {
        for t in tokens(&e.title) {
            assert!(
                !generator.contains(&t),
                "{} ({}): the name token {t:?} is also a generator name",
                e.reference,
                e.title
            );
        }
    }
}

// ---- tests: database ----------------------------------------------------------------------

fn small_entity(
    reference: &str,
    kind: &str,
    title: &str,
    keywords: &[&str],
    affinity: &[&str],
    updated_at: &str,
    status: Option<&str>,
) -> CorpusEntity {
    serde_json::from_value(serde_json::json!({
        "ref": reference,
        "kind": kind,
        "title": title,
        "keywords": keywords,
        "affinity": affinity,
        "facets": status.map_or_else(|| serde_json::json!({}), |s| serde_json::json!({"status": s})),
        "acl": {"visibility": "org"},
        "updated_at": updated_at,
    }))
    .unwrap()
}

async fn refs_for(world: &SearchWorld, q: &str) -> Vec<String> {
    let r = world
        .search
        .query(&eval_cx(), eval_request(q))
        .await
        .unwrap();
    hits_of(&r).into_iter().map(|h| h.reference).collect()
}

#[tokio::test]
async fn a_keyword_alias_can_be_outranked_but_a_canonical_ref_cannot() {
    let world = kinds::world(4).await;
    add_entities(
        &world,
        &[
            // the entity whose keyword is the alias: old, nobody's, and still `suggested` (the
            // scoring halves those). It is also the canonical `T-112`.
            small_entity(
                "T-112",
                "task",
                "Migrate billing exports",
                &["LEGACY-42"],
                &[],
                "2024-01-10T10:00:00Z",
                Some("suggested"),
            ),
            // a fresh note titled with the alias text, in the viewer's affinity
            small_entity(
                "N-901",
                "note",
                "LEGACY-42",
                &[],
                &["viewer"],
                "2026-10-24T11:00:00Z",
                None,
            ),
            // a fresh note titled with the canonical key text, in the viewer's affinity
            small_entity(
                "N-902",
                "note",
                "T-112",
                &[],
                &["viewer"],
                "2026-10-24T11:30:00Z",
                None,
            ),
        ],
    )
    .await;

    // a keyword is a quality signal, not pinned: the title entity can come first
    let alias = refs_for(&world, "LEGACY-42").await;
    assert_eq!(alias.len(), 2, "{alias:?}");
    assert_eq!(
        alias[0], "N-901",
        "the fresh title entity outranks the keyword entity: {alias:?}"
    );
    assert!(alias.contains(&"T-112".to_owned()));

    // the visible canonical reference is pinned first (tier 0), although its own score is the
    // lowest and the fresh note is titled with exactly its text
    for q in ["T-112", "t-112"] {
        let canon = refs_for(&world, q).await;
        assert_eq!(
            canon.first().map(String::as_str),
            Some("T-112"),
            "{q}: {canon:?}"
        );
    }
    world.close().await;
}

/// Once CC2/CC3 adds the meeting queries, they run through the service and their
/// categories' gates apply.
#[tokio::test]
async fn a_populated_slice_is_scored_and_gated() {
    let world = kinds::world(2).await;
    add_entities(
        &world,
        &[small_entity(
            "M-950",
            "meeting",
            "Northwind quarterly roadmap review",
            &[],
            &[],
            "2026-10-20T10:00:00Z",
            None,
        )],
    )
    .await;
    let mut slice = load_slice();
    slice.status = "active".to_owned();
    slice.queries = vec![
        serde_json::from_value(serde_json::json!({
            "id": "mtg-001",
            "category": "meeting",
            "q": "northwind roadmap review",
            "judgments": {"M-950": 3},
        }))
        .unwrap(),
    ];
    let scores = slice_scores(&world, &slice).await;
    assert_eq!(scores.len(), 1, "the slice's queries are run and scored");
    let (failures, pending) = slice_gate(&slice, &scores);
    assert!(failures.is_empty(), "{failures:?}");
    assert!(!pending.iter().any(|c| c == "meeting"), "{pending:?}");

    // judged against a meeting the search does not find: MRR 0 fails the meeting gate (0.7)
    slice.queries[0].judgments = BTreeMap::from([("M-951".to_owned(), 3)]);
    let scores = slice_scores(&world, &slice).await;
    let (failures, _) = slice_gate(&slice, &scores);
    assert_eq!(failures.len(), 1, "{failures:?}");
    world.close().await;
}

#[tokio::test]
async fn the_real_ranking_degraded_fails_the_gate() {
    let world = eval_world().await;
    let queries = load_queries();
    let results = run_queries(&world, &queries).await;
    let lists: Vec<Vec<Hit>> = results.iter().map(hits_of).collect();
    let good = summarize(&score_all(&queries, &lists));
    let reversed: Vec<Vec<Hit>> = lists
        .iter()
        .map(|l| l.iter().rev().cloned().collect())
        .collect();
    let bad = summarize(&score_all(&queries, &reversed));
    world.close().await;

    // thresholds at the real numbers: the real ranking passes, the reversed one fails
    let t = Thresholds {
        exact_ref_at_1: good.exact_ref_at_1.unwrap(),
        keyword_alias_at_1: 0.0,
        ndcg_at_10: floor2(good.overall.ndcg),
        mrr_at_10: floor2(good.overall.mrr),
        category_ndcg_at_10: &[],
    };
    assert!(gate(&good, &t).is_empty(), "{:?}", gate(&good, &t));
    let failures = gate(&bad, &t);
    for metric in ["exact-ref@1", "nDCG@10", "MRR@10"] {
        assert!(
            failures.iter().any(|f| f.starts_with(metric)),
            "{metric} did not fail on the reversed ranking: {failures:?} (good {good:?}, bad {bad:?})"
        );
    }
}

#[tokio::test]
async fn relevance_meets_the_thresholds() {
    let world = eval_world().await;
    let queries = load_queries();
    let results = run_queries(&world, &queries).await;
    let lists: Vec<Vec<Hit>> = results.iter().map(hits_of).collect();
    let scores = score_all(&queries, &lists);
    let summary = summarize(&scores);
    // the ADR-0044 slice runs, is scored and is gated as soon as it has queries (CC2/CC3)
    let slice = load_slice();
    let (slice_results, slice_scores) = run_slice(&world, &slice).await;
    let mut found = leaks(&queries, &results);
    found.extend(leaks(&slice.queries, &slice_results));
    let all_queries: Vec<EvalQuery> = queries.iter().chain(&slice.queries).cloned().collect();
    let all_results: Vec<SearchResults> = results.iter().chain(&slice_results).cloned().collect();
    write_dump(&all_queries, &all_results);
    eprintln!(
        "{}",
        report(
            &summary,
            &scores,
            &THRESHOLDS,
            &TARGETS,
            &found,
            &slice,
            &slice_scores
        )
    );
    eprintln!("baseline: {BASELINE}");
    world.close().await;

    assert!(found.is_empty(), "sentinels leaked: {found:?}");
    let failures = gate(&summary, &THRESHOLDS);
    assert!(failures.is_empty(), "below the thresholds: {failures:?}");
    let (slice_failures, _) = slice_gate(&slice, &slice_scores);
    assert!(
        slice_failures.is_empty(),
        "the ADR-0044 slice is below its gates: {slice_failures:?}"
    );
}
