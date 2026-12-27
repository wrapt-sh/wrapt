//! The deterministic synthetic corpus of plan SV1b (D6): entities of six kinds with their
//! search documents, generated from `(seed, entity index)` alone.
//!
//! * **Counter based.** Entity `i` depends only on `(seed, i)`, so any range of entities is
//!   generated on its own and chunks can be produced in parallel with the same result.
//! * **Integer only.** Zipf weights are integers (`2^40 / rank`), sampling is a binary search over
//!   an integer cumulative table, lengths are integer draws. No `f32` or `f64` is used anywhere in
//!   generation, so the output is bit-identical on every platform (`digest` is pinned in a test).
//! * **Exact size.** [`Corpus::new`] knows how many documents each entity has before it writes
//!   one, so exactly the requested number of documents exists (the last entity is cut short).
//!
//! The vocabulary is fictional: ~40 English function words, ~600 business and software words
//! (a dozen accented), ~20,000 pronounceable pseudo-words. People and companies get syllable
//! generated pseudo-names ([`first_names`], [`last_names`], [`companies`]); emails and URLs only
//! use `.example`.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::many_single_char_names,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::items_after_statements,
    clippy::doc_markdown
)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;

use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_core::principal::DataClass;
use wrapt_search_api::{Anchor, DocAcl, EntityDocs, Lang, Part, SearchDoc, Visibility};

const GOLDEN: u64 = 0x9E37_79B9_7F4A_7C15;

/// The fixed "now" of the corpus and of the benchmark clock: 2026-10-24T12:00:00Z.
pub const T0_SECONDS: i64 = 1_792_843_200;
/// Users in the pool entities draw ACLs and affinity from.
pub const USER_POOL: u64 = 200;
/// Seconds in three years; `updated_at` lies in `[t0 - 3 years, t0]`.
const SPAN_SECONDS: u64 = 94_608_000;

/// The clock of the corpus.
pub fn t0() -> Timestamp {
    at(T0_SECONDS)
}

/// `t0` minus `days`.
pub fn t0_minus_days(days: i64) -> Timestamp {
    at(T0_SECONDS - days * 86_400)
}

fn at(seconds: i64) -> Timestamp {
    Timestamp::from_microsecond(seconds * 1_000_000).unwrap()
}

/// User `k` of the pool (`0..USER_POOL`). User 0 is the benchmark viewer.
pub fn user_id(k: u64) -> Uuid {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_0001_0000_0000 + u128::from(k))
}

/// The benchmark viewer: user 0 of the pool.
pub fn viewer() -> Uuid {
    user_id(0)
}

// ---- random numbers ----------------------------------------------------------------------

/// SplitMix64.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(state: u64) -> Self {
        Self(state)
    }

    /// The stream of entity `index` of a corpus with `seed`.
    pub fn for_entity(seed: u64, index: u64) -> Self {
        let mut first = Self(seed.wrapping_add(index.wrapping_mul(0xD1B5_4A32_D192_ED03)));
        Self(first.next_u64() ^ seed.rotate_left(17))
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(GOLDEN);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n` (`0` for `n <= 1`).
    pub fn below(&mut self, n: u64) -> u64 {
        if n <= 1 {
            return 0;
        }
        ((u128::from(self.next_u64()) * u128::from(n)) >> 64) as u64
    }

    /// Uniform in `lo..=hi`.
    pub fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.below(hi - lo + 1)
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

fn mix(a: u64, b: u64, c: u64) -> u64 {
    let mut r = Rng::new(a ^ b.wrapping_mul(0xD1B5_4A32_D192_ED03) ^ c.wrapping_mul(GOLDEN));
    r.next_u64();
    r.next_u64()
}

fn derive_uuid(seed: u64, index: u64, slot: u64) -> Uuid {
    let hi = mix(seed, index, slot);
    let lo = mix(seed ^ 0x5555, index, slot.wrapping_add(1));
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&hi.to_be_bytes());
    bytes[8..].copy_from_slice(&lo.to_be_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x70;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

// ---- the vocabulary ----------------------------------------------------------------------

const FUNCTION_WORDS: &str = "the of and to a in for is on that with as by it this be are from at or an we our not will can have has was if when about into more all new";

const BUSINESS_WORDS: &str = "\
account action active adjust admin agenda agent alert algorithm alignment allocation analysis analytics annual answer api approval architecture archive area assessment asset assign assignment attribution audit authentication automation availability backlog backup balance bandwidth baseline batch benchmark billing blocker board brand briefing browser budget buffer bug build bundle business cache calendar campaign candidate capacity cart case catalog category certificate change channel charge checkout churn client cloud cluster code cohort collaboration column commit communication company compliance component concern config connection constraint consumer contact container content context contract control conversion copy cost coverage credit criteria cron currency customer cycle dashboard data database deadline deal debt decision default delivery demand demo dependency deploy deployment design desktop detail developer device diagram digest directory discount discovery discussion display document domain draft driver duplicate edge editor effort email endpoint engagement engine enrichment enterprise environment error escalation estimate event example exception execution expansion experiment export extension factor failure feature feedback field file filter finance firewall fix flag flow focus follow forecast form format forum framework funnel gateway goal governance graph group growth guideline handoff hardware header health hiring history hook host hotfix hypothesis identity image impact implementation import incident index indicator infrastructure initiative input insight install integration interface interview invoice issue iteration job journey key kickoff knowledge label landing language latency launch layer lead learning ledger legal level library license lifecycle limit link list load localization lock log login loop mail maintenance manager mapping margin market marketing matrix meeting member memory merge message metric migration milestone mobile model module monitor monthly navigation network node notification objective offer onboarding operation optimization option order organization outage output overview owner package page parameter partner password patch payment performance permission persona pilot pipeline plan platform plugin policy portal position preference preview pricing priority privacy process procurement product profile program progress project promotion proposal protocol provider proxy publish pull purchase quality quarter query queue quota quote rate rating readiness reason recap record recovery redesign reference refund region registry regression release reliability reminder renewal replica report repository request requirement research reserve resolution resource response restart result retention retrospective revenue review revision reward risk roadmap role rollback rollout route rule runbook sales sample scale schedule schema scope score script search section security segment sequence server service session setting setup share signup simulation site sitemap skill snapshot software solution source speed spend sprint stack staging standup status storage strategy stream structure student subscription success summary supplier support survey sync system table tag target task taxonomy team technology template tenant test theme thread threshold ticket timeline timeout token tool topic tracking traffic training transaction transcript trial trigger tuning tutorial update upgrade usage user validation value vendor version video view visibility volume webhook website weekly widget window workflow workshop workspace yearly zone \
accept access achieve adapt address advance align analyze announce apply approve arrange assess attach avoid backport balance bill book boost branch breach bridge broadcast buy calculate cancel capture check choose clarify clean clear close collect combine compare complete compose confirm connect consider contact continue convert coordinate correct create define delay deliver describe detect develop diagnose discuss distribute document draft drop ensure enter escalate evaluate examine expand explain explore extend fetch finalize forward gather generate handle identify implement improve include increase inspect investigate invite keep launch learn maintain manage measure mention merge monitor move negotiate notify observe obtain offer open organize outline owner patch plan prepare present prevent prioritize process propose protect provide publish rebuild recommend reduce refactor refine reject remove rename repair replace report request reproduce resolve restore retire review revise rotate schedule secure select send separate settle simplify solve split standardize start stop submit summarize support suspend switch tackle test track transfer trigger troubleshoot unblock understand unify update upgrade validate verify watch write \
alpha beta gamma delta sigma omega north south east west central global local remote internal external public private shared manual automatic custom standard premium basic advanced primary secondary critical urgent minor major early late fast slow stable flaky legacy modern clean noisy open closed pending ready blocked approved rejected \
";

const ACCENTED: [&str; 12] = [
    "café",
    "München",
    "Zürich",
    "São",
    "résumé",
    "naïve",
    "Málaga",
    "Göteborg",
    "Kraków",
    "Ålesund",
    "Besançon",
    "Curaçao",
];

const ONSETS: [&str; 30] = [
    "b", "br", "c", "ch", "d", "dr", "f", "g", "gl", "gr", "h", "j", "k", "kl", "l", "m", "n", "p",
    "pl", "pr", "r", "s", "sh", "st", "t", "tr", "v", "w", "z", "th",
];
const VOWELS: [&str; 9] = ["a", "e", "i", "o", "u", "ai", "ea", "ou", "io"];
const CODAS: [&str; 12] = ["", "", "", "n", "r", "s", "l", "m", "t", "x", "nd", "rk"];

fn syllable(rng: &mut Rng) -> String {
    format!(
        "{}{}{}",
        rng.pick(&ONSETS),
        rng.pick(&VOWELS),
        rng.pick(&CODAS)
    )
}

/// The ranked vocabulary: rank 1 is the most frequent term.
pub struct Vocab {
    words: Vec<String>,
    /// `cumulative[r]` is the total weight of ranks `0..=r` (0-based).
    cumulative: Vec<u64>,
    rank: HashMap<String, usize>,
    function_words: usize,
    first_names: Vec<String>,
    last_names: Vec<String>,
    companies: Vec<String>,
}

impl Vocab {
    /// Number of terms.
    pub fn len(&self) -> usize {
        self.words.len()
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// The 1-based Zipf rank of a lower-case term, if it is in the vocabulary.
    pub fn rank_of(&self, word: &str) -> Option<usize> {
        self.rank.get(word).map(|r| r + 1)
    }

    /// The term of a 1-based rank.
    pub fn word(&self, rank: usize) -> &str {
        &self.words[rank - 1]
    }

    fn sample(&self, rng: &mut Rng, skip: usize) -> usize {
        let base = if skip == 0 {
            0
        } else {
            self.cumulative[skip - 1]
        };
        let total = *self.cumulative.last().unwrap();
        let x = base + rng.below(total - base);
        self.cumulative.partition_point(|c| *c <= x)
    }
}

fn pseudo_name(rng: &mut Rng, endings: &[&str], min_len: usize) -> String {
    loop {
        let mut s = syllable(rng);
        s.push_str(&format!("{}{}", rng.pick(&ONSETS), rng.pick(&VOWELS)));
        s.push_str(rng.pick(endings));
        if s.chars().count() >= min_len {
            return capitalize(&s);
        }
    }
}

fn unique_names(salt: u64, n: usize, endings: &[&str], min_len: usize) -> Vec<String> {
    let mut rng = Rng::new(salt);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    while out.len() < n {
        let name = pseudo_name(&mut rng, endings, min_len);
        if seen.insert(name.clone()) {
            out.push(name);
        }
    }
    out
}

const COMPANY_SUFFIXES: [&str; 10] = [
    "Labs",
    "Group",
    "Systems",
    "Software",
    "Partners",
    "Analytics",
    "Networks",
    "Works",
    "Logistics",
    "Capital",
];

fn build_vocab() -> Vocab {
    let first_names = unique_names(0xF1257, 150, &["is", "ek", "or", "ax", "in", "us", "ar"], 5);
    let last_names = unique_names(
        0x1A57,
        150,
        &["is", "er", "on", "ov", "ik", "ent", "tel"],
        6,
    );
    let bases = unique_names(
        0xC03BA,
        300,
        &["tel", "ron", "ix", "ora", "um", "ex", "ent"],
        6,
    );
    let companies: Vec<String> = bases
        .iter()
        .enumerate()
        .map(|(i, b)| format!("{b} {}", COMPANY_SUFFIXES[i % COMPANY_SUFFIXES.len()]))
        .collect();

    let mut taken: HashSet<String> = HashSet::new();
    let mut words: Vec<String> = Vec::new();
    for w in FUNCTION_WORDS.split_whitespace() {
        if taken.insert(w.to_owned()) {
            words.push(w.to_owned());
        }
    }
    let function_words = words.len();
    let mut business: Vec<String> = Vec::new();
    for w in BUSINESS_WORDS.split_whitespace() {
        if taken.insert(w.to_owned()) {
            business.push(w.to_owned());
        }
    }
    // the accented words sit among the common words
    for (k, w) in ACCENTED.iter().enumerate() {
        taken.insert(w.to_lowercase());
        business.insert((20 + 40 * k).min(business.len()), (*w).to_owned());
    }
    words.extend(business);
    // names are not tail words
    for n in first_names.iter().chain(&last_names).chain(&bases) {
        taken.insert(n.to_lowercase());
    }
    let mut rng = Rng::new(0x5EED_704D);
    while words.len() < function_words + 20_000 + 600 {
        let mut s = syllable(&mut rng);
        s.push_str(&syllable(&mut rng));
        if rng.below(100) < 55 {
            s.push_str(&syllable(&mut rng));
        }
        if s.chars().count() >= 4 && taken.insert(s.clone()) {
            words.push(s);
        }
    }
    let mut cumulative = Vec::with_capacity(words.len());
    let mut total = 0u64;
    for r in 1..=words.len() as u64 {
        total += (1u64 << 40) / r;
        cumulative.push(total);
    }
    let rank = words
        .iter()
        .enumerate()
        .map(|(i, w)| (w.to_lowercase(), i))
        .collect();
    Vocab {
        words,
        cumulative,
        rank,
        function_words,
        first_names,
        last_names,
        companies,
    }
}

/// The vocabulary (built once; the same on every platform).
pub fn vocabulary() -> &'static Vocab {
    static VOCAB: OnceLock<Vocab> = OnceLock::new();
    VOCAB.get_or_init(build_vocab)
}

/// The 150 generated first names (syllable pseudo-names, not natural names).
pub fn first_names() -> &'static [String] {
    &vocabulary().first_names
}

/// The 150 generated last names.
pub fn last_names() -> &'static [String] {
    &vocabulary().last_names
}

/// The 300 generated company names (`<pseudo-word> <Labs|Group|...>`).
pub fn companies() -> &'static [String] {
    &vocabulary().companies
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

// ---- kinds -------------------------------------------------------------------------------

/// The six fixture kinds (plan D2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Task,
    Note,
    Meeting,
    Person,
    Company,
    Deal,
}

impl Kind {
    pub const ALL: [Kind; 6] = [
        Kind::Task,
        Kind::Note,
        Kind::Meeting,
        Kind::Person,
        Kind::Company,
        Kind::Deal,
    ];

    /// The key prefix.
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Task => "T",
            Self::Note => "N",
            Self::Meeting => "M",
            Self::Person => "P",
            Self::Company => "C",
            Self::Deal => "D",
        }
    }

    /// The owning module.
    pub const fn module(self) -> &'static str {
        match self {
            Self::Task => "tasks",
            Self::Note => "notes",
            Self::Meeting => "meetings",
            Self::Person | Self::Company | Self::Deal => "crm",
        }
    }

    /// The graph entity type, which is also the document kind.
    pub const fn entity_type(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Note => "note",
            Self::Meeting => "meeting",
            Self::Person => "person",
            Self::Company => "company",
            Self::Deal => "deal",
        }
    }

    /// The data class a classed entity of this kind carries.
    pub const fn data_class(self) -> Option<DataClass> {
        match self {
            Self::Person => Some(DataClass::CrmPii),
            Self::Meeting => Some(DataClass::RecordingsPrivate),
            Self::Deal => Some(DataClass::Revenue),
            _ => None,
        }
    }

    pub fn from_prefix(prefix: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.prefix() == prefix)
    }
}

// ---- shapes ------------------------------------------------------------------------------

/// Entity weights, tuned so the shares by documents are: segments 35%, note blocks 20%, tasks
/// 18%, CRM 12%, meeting and note main/topic/decision 13%.
const WEIGHTS: [(Kind, u64); 6] = [
    (Kind::Meeting, 2_333),
    (Kind::Note, 3_636),
    (Kind::Task, 20_000),
    (Kind::Person, 5_000),
    (Kind::Company, 3_500),
    (Kind::Deal, 3_500),
];

#[derive(Debug, Clone, Copy)]
struct Shape {
    kind: Kind,
    segments: u64,
    blocks: u64,
    topics: u64,
    decisions: u64,
}

impl Shape {
    fn draw(rng: &mut Rng) -> Self {
        let total: u64 = WEIGHTS.iter().map(|w| w.1).sum();
        let mut x = rng.below(total);
        let mut kind = Kind::Task;
        for (k, w) in WEIGHTS {
            if x < w {
                kind = k;
                break;
            }
            x -= w;
        }
        let mut s = Self {
            kind,
            segments: 0,
            blocks: 0,
            topics: 0,
            decisions: 0,
        };
        match kind {
            Kind::Meeting => {
                s.segments = rng.range(10, 20);
                s.topics = rng.range(1, 3);
                s.decisions = rng.range(0, 2);
            }
            Kind::Note => s.blocks = rng.range(3, 8),
            _ => {}
        }
        s
    }

    fn documents(&self) -> u64 {
        1 + self.segments + self.blocks + self.topics + self.decisions
    }
}

// ---- generated data ----------------------------------------------------------------------

/// One generated search document.
#[derive(Debug, Clone, PartialEq)]
pub struct GenDoc {
    pub doc_id: Uuid,
    pub part: Part,
    pub anchor: Option<Anchor>,
    pub title: String,
    pub subtitle: Option<String>,
    pub body: String,
    /// As a provider gives them (the indexer upper-cases and joins them).
    pub keywords: Vec<String>,
    pub facets: BTreeMap<String, Value>,
    pub lang: Lang,
    /// Sorted, distinct.
    pub affinity: Vec<Uuid>,
    pub occurred_at: Option<Timestamp>,
    /// A data class this document alone requires, besides the entity's (the CRM's email document).
    pub data_class: Option<DataClass>,
}

/// One generated entity with its documents. Parts carry the entity's ACL.
#[derive(Debug, Clone, PartialEq)]
pub struct Entity {
    /// Position in the corpus, from 0.
    pub index: u64,
    pub id: Uuid,
    pub kind: Kind,
    /// The key number: `PREFIX-number`.
    pub number: u64,
    /// `T-17`.
    pub reference: String,
    /// The graph title.
    pub title: String,
    pub visibility: Visibility,
    /// Sorted, distinct; empty unless restricted.
    pub principals: Vec<Uuid>,
    pub data_class: Option<DataClass>,
    pub updated_at: Timestamp,
    pub docs: Vec<GenDoc>,
}

impl Entity {
    /// The access of the entity and of each of its documents.
    pub fn acl(&self) -> DocAcl {
        DocAcl {
            visibility: self.visibility,
            principals: self.principals.clone(),
            data_classes: self.data_class.into_iter().collect(),
        }
    }

    /// The provider answer (C12) for this entity at source version 1.
    pub fn to_entity_docs(&self) -> EntityDocs {
        EntityDocs {
            reference: self.reference.parse().unwrap(),
            kind: self.kind.entity_type().to_owned(),
            source_version: 1,
            updated_at: self.updated_at,
            docs: self.docs.iter().map(|d| self.search_doc(d)).collect(),
        }
    }

    fn search_doc(&self, d: &GenDoc) -> SearchDoc {
        let mut acl = self.acl();
        if let Some(class) = d.data_class {
            acl = acl.with_data_class(class);
        }
        let mut doc = SearchDoc::main(d.title.clone(), acl)
            .with_part(d.part, d.anchor.clone())
            .with_body(d.body.clone())
            .with_keywords(d.keywords.clone())
            .with_lang(d.lang)
            .with_affinity(d.affinity.clone());
        if let Some(s) = &d.subtitle {
            doc = doc.with_subtitle(s.clone());
        }
        for (k, v) in &d.facets {
            doc = doc.with_facet(k.clone(), v.clone());
        }
        if let Some(t) = d.occurred_at {
            doc = doc.with_occurred_at(t);
        }
        doc
    }
}

// ---- text --------------------------------------------------------------------------------

struct Text<'a> {
    rng: &'a mut Rng,
    vocab: &'static Vocab,
}

impl Text<'_> {
    fn person(&mut self) -> String {
        let f = self.rng.pick(&self.vocab.first_names).clone();
        let l = self.rng.pick(&self.vocab.last_names).clone();
        format!("{f} {l}")
    }

    fn company(&mut self) -> String {
        self.rng.pick(&self.vocab.companies).clone()
    }

    /// A body term (any rank), or a name with about 3% probability.
    fn body_token(&mut self) -> String {
        match self.rng.below(100) {
            0 | 1 => self.person(),
            2 => self.company(),
            _ => {
                let r = self.vocab.sample(self.rng, 0);
                self.vocab.words[r].clone()
            }
        }
    }

    /// A title term: the same ranking without function words.
    fn title_word(&mut self) -> String {
        let r = self.vocab.sample(self.rng, self.vocab.function_words);
        self.vocab.words[r].clone()
    }

    /// Running text of `lo..=hi` characters. With `speakers`, turns start with `Name: ` lines.
    fn text(&mut self, lo: usize, hi: usize, speakers: Option<&[String]>) -> String {
        if hi == 0 {
            return String::new();
        }
        let margin = (hi - lo).min(30);
        let target = lo + self.rng.below((hi - lo - margin + 1) as u64) as usize;
        let mut out = String::new();
        let mut len = 0usize;
        let (mut pos, mut sentence_len, mut turns_left) = (0u64, 6 + self.rng.below(9), 0u64);
        while len < target {
            let mut prefix = String::new();
            if pos == 0 {
                if let Some(sp) = speakers {
                    if turns_left == 0 {
                        if !out.is_empty() {
                            prefix.push('\n');
                        }
                        prefix.push_str(self.rng.pick(sp));
                        prefix.push_str(": ");
                        turns_left = 1 + self.rng.below(3);
                    } else {
                        prefix.push(' ');
                    }
                    turns_left -= 1;
                } else if !out.is_empty() {
                    prefix.push(' ');
                }
            } else {
                prefix.push(' ');
            }
            // a token that fits, with the closing period still possible
            let mut chosen = None;
            for _ in 0..8 {
                let mut token = self.body_token();
                if pos == 0 {
                    token = capitalize(&token);
                }
                if len + prefix.chars().count() + token.chars().count() < hi {
                    chosen = Some(token);
                    break;
                }
            }
            let Some(token) = chosen else { break };
            len += prefix.chars().count() + token.chars().count();
            out.push_str(&prefix);
            out.push_str(&token);
            pos += 1;
            if pos >= sentence_len || len >= target {
                out.push('.');
                len += 1;
                pos = 0;
                sentence_len = 6 + self.rng.below(9);
            }
        }
        out
    }

    /// 2 to 7 title words, 15 to 90 characters, 30% led by a company, 10% by a person.
    fn title(&mut self) -> String {
        let n = 2 + self.rng.below(6) as usize;
        let lead = self.rng.below(100);
        let mut words: Vec<String> = Vec::new();
        if lead < 30 {
            words.push(self.company());
        } else if lead < 40 {
            words.push(self.person());
        }
        while words.len() < n {
            words.push(self.title_word());
        }
        self.fit_title(words)
    }

    fn fit_title(&mut self, mut words: Vec<String>) -> String {
        let join = |w: &[String]| capitalize(&w.join(" "));
        let mut s = join(&words);
        while s.chars().count() < 15 {
            words.push(self.title_word());
            s = join(&words);
        }
        while s.chars().count() > 90 && words.len() > 1 {
            words.pop();
            s = join(&words);
        }
        s
    }
}

fn slug(name: &str) -> String {
    name.split_whitespace()
        .next()
        .unwrap_or("x")
        .to_ascii_lowercase()
}

// ---- the corpus --------------------------------------------------------------------------

/// A deterministic corpus of exactly `documents` documents.
#[derive(Debug, Clone)]
pub struct Corpus {
    seed: u64,
    documents: u64,
    first_number: u64,
    entities: u64,
    /// Documents kept of the last entity.
    last_keep: u64,
}

impl Corpus {
    /// A corpus of `documents` documents; key numbers start at 1.
    pub fn new(seed: u64, documents: u64) -> Self {
        let mut entities = 0u64;
        let mut total = 0u64;
        let mut last_keep = 0;
        while total < documents {
            let shape = Shape::draw(&mut Rng::for_entity(seed, entities));
            let n = shape.documents();
            last_keep = n.min(documents - total);
            total += last_keep;
            entities += 1;
        }
        Self {
            seed,
            documents,
            first_number: 1,
            entities,
            last_keep,
        }
    }

    /// The key number of entity 0 (default 1).
    #[must_use]
    pub fn with_first_number(mut self, first: u64) -> Self {
        self.first_number = first;
        self
    }

    pub fn seed(&self) -> u64 {
        self.seed
    }

    pub fn documents(&self) -> u64 {
        self.documents
    }

    pub fn entities(&self) -> u64 {
        self.entities
    }

    pub fn first_number(&self) -> u64 {
        self.first_number
    }

    /// Entity `index`.
    ///
    /// # Panics
    /// When `index >= self.entities()`.
    pub fn entity(&self, index: u64) -> Entity {
        assert!(index < self.entities, "entity {index} of {}", self.entities);
        let mut rng = Rng::for_entity(self.seed, index);
        let shape = Shape::draw(&mut rng);
        let keep = if index + 1 == self.entities {
            self.last_keep
        } else {
            shape.documents()
        };
        self.build(index, shape, keep, &mut rng)
    }

    /// Entities `from..to`, generated independently of the rest.
    pub fn range(&self, from: u64, to: u64) -> impl Iterator<Item = Entity> + '_ {
        (from..to.min(self.entities)).map(|i| self.entity(i))
    }

    /// Every entity.
    pub fn iter(&self) -> impl Iterator<Item = Entity> + '_ {
        self.range(0, self.entities)
    }

    fn build(&self, index: u64, shape: Shape, keep: u64, rng: &mut Rng) -> Entity {
        let vocab = vocabulary();
        let kind = shape.kind;
        let number = self.first_number + index;
        let reference = format!("{}-{number}", kind.prefix());

        // access
        let roll = rng.below(100);
        let (visibility, principals, data_class) = if roll < 85 {
            (Visibility::Org, Vec::new(), None)
        } else if roll < 95 {
            let n = rng.range(1, 5) as usize;
            let mut set = std::collections::BTreeSet::new();
            if rng.below(100) < 20 {
                set.insert(user_id(0));
            }
            while set.len() < n {
                set.insert(user_id(rng.range(1, USER_POOL - 1)));
            }
            (Visibility::Restricted, set.into_iter().collect(), None)
        } else {
            (Visibility::Org, Vec::new(), kind.data_class())
        };
        let n_aff = if kind == Kind::Task {
            2
        } else {
            rng.range(1, 3) as usize
        };
        let mut aff = std::collections::BTreeSet::new();
        while aff.len() < n_aff {
            aff.insert(user_id(rng.below(USER_POOL)));
        }
        let affinity: Vec<Uuid> = aff.into_iter().collect();
        let lang = if rng.below(100) < 88 {
            Lang::Simple
        } else {
            Lang::English
        };

        // time: squared draw puts more entities near t0
        let x = rng.below(1_000_000);
        let age = u128::from(x * x) * u128::from(SPAN_SECONDS) / 1_000_000_000_000;
        let updated_secs = T0_SECONDS - age as i64;
        let occurred =
            (kind == Kind::Meeting).then(|| at(updated_secs - 3600 * (1 + rng.below(24) as i64)));

        let mut t = Text { rng, vocab };
        let mut docs: Vec<GenDoc> = Vec::new();
        let seed = self.seed;
        let push = |docs: &mut Vec<GenDoc>,
                    part: Part,
                    anchor: Option<Anchor>,
                    title: String,
                    subtitle: Option<String>,
                    body: String,
                    keywords: Vec<String>,
                    facets: BTreeMap<String, Value>| {
            let slot = docs.len() as u64;
            docs.push(GenDoc {
                doc_id: derive_uuid(seed, index, slot),
                part,
                anchor,
                title,
                subtitle,
                body,
                keywords,
                facets,
                lang,
                affinity: affinity.clone(),
                occurred_at: occurred,
                data_class: None,
            });
        };
        let facet = |pairs: &[(&str, &str)]| -> BTreeMap<String, Value> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), Value::String((*v).to_owned())))
                .collect()
        };

        let title;
        match kind {
            Kind::Task => {
                title = t.title();
                let body = t.text(0, 600, None);
                let ty = *t.rng.pick(&["bug", "feature", "chore", "spike", "design"]);
                let status = *t
                    .rng
                    .pick(&["open", "in_progress", "review", "done", "blocked"]);
                let prio = *t.rng.pick(&["low", "medium", "high", "urgent"]);
                push(
                    &mut docs,
                    Part::Main,
                    None,
                    title.clone(),
                    None,
                    body,
                    vec![reference.clone()],
                    facet(&[("type", ty), ("status", status), ("priority", prio)]),
                );
            }
            Kind::Note => {
                title = t.title();
                let body = t.text(0, 200, None);
                push(
                    &mut docs,
                    Part::Main,
                    None,
                    title.clone(),
                    None,
                    body,
                    vec![],
                    BTreeMap::new(),
                );
                for _ in 0..shape.blocks {
                    let block_id = format!("b_{:08x}", t.rng.next_u64() as u32);
                    let body = t.text(50, 800, None);
                    push(
                        &mut docs,
                        Part::Block,
                        Some(Anchor::Block { block_id }),
                        title.clone(),
                        None,
                        body,
                        vec![],
                        BTreeMap::new(),
                    );
                }
            }
            Kind::Meeting => {
                title = t.title();
                let company = t.company();
                let day = occurred
                    .map(|o| o.to_string()[..10].to_owned())
                    .unwrap_or_default();
                let n_sp = t.rng.range(2, 4) as usize;
                let speakers: Vec<String> = (0..n_sp).map(|_| t.person()).collect();
                let refs: Vec<String> = (0..n_sp)
                    .map(|_| format!("P-{}", t.rng.range(1, 5000)))
                    .collect();
                let body = t.text(0, 200, None);
                push(
                    &mut docs,
                    Part::Main,
                    None,
                    title.clone(),
                    Some(format!("{day} \u{b7} {company}")),
                    body,
                    vec![],
                    BTreeMap::new(),
                );
                let mut at_ms = 0u64;
                for _ in 0..shape.segments {
                    let window = t.rng.range(60_000, 90_000);
                    let who = t.rng.below(n_sp as u64) as usize;
                    let body = t.text(600, 2000, Some(&speakers));
                    push(
                        &mut docs,
                        Part::Segment,
                        Some(Anchor::Segment {
                            t_ms: at_ms,
                            end_ms: at_ms + window,
                            speaker: Some(refs[who].clone()),
                        }),
                        title.clone(),
                        None,
                        body,
                        vec![],
                        BTreeMap::new(),
                    );
                    at_ms += window;
                }
                for _ in 0..shape.topics {
                    let t_ms = t.rng.below(at_ms.max(1));
                    let topic_title = t.title();
                    let body = t.text(100, 300, None);
                    push(
                        &mut docs,
                        Part::Topic,
                        Some(Anchor::Topic { t_ms }),
                        topic_title,
                        None,
                        body,
                        vec![],
                        BTreeMap::new(),
                    );
                }
                for _ in 0..shape.decisions {
                    let t_ms = t.rng.below(at_ms.max(1));
                    let decision_title = t.title();
                    let body = t.text(80, 250, None);
                    push(
                        &mut docs,
                        Part::Decision,
                        Some(Anchor::Decision { t_ms }),
                        decision_title,
                        None,
                        body,
                        vec![],
                        BTreeMap::new(),
                    );
                }
            }
            Kind::Person => {
                title = t.person();
                let company = t.company();
                let role = *t.rng.pick(&[
                    "Head of Sales",
                    "Engineer",
                    "Product Manager",
                    "Founder",
                    "Account Executive",
                    "Designer",
                    "Operations Lead",
                ]);
                let mut body = t.text(0, 120, None);
                let (f, l) = title.split_once(' ').unwrap();
                let email = format!(
                    "{}.{}@{}.example",
                    f.to_ascii_lowercase(),
                    l.to_ascii_lowercase(),
                    slug(&company)
                );
                if !body.is_empty() {
                    body.push(' ');
                }
                body.push_str(&format!("Email: {email}"));
                push(
                    &mut docs,
                    Part::Main,
                    None,
                    title.clone(),
                    Some(format!("{role} at {company}")),
                    body,
                    vec![],
                    BTreeMap::new(),
                );
            }
            Kind::Company => {
                title = t.company();
                let mut body = t.text(0, 140, None);
                if !body.is_empty() {
                    body.push(' ');
                }
                let domain = format!("{}.example", slug(&title));
                body.push_str(&format!("Website: https://{domain}"));
                let former = format!("{} Holdings", title.split_whitespace().next().unwrap());
                push(
                    &mut docs,
                    Part::Main,
                    None,
                    title.clone(),
                    None,
                    body,
                    vec![domain, former],
                    BTreeMap::new(),
                );
            }
            Kind::Deal => {
                let company = t.company();
                let extra = 1 + t.rng.below(3);
                let mut words = vec![company];
                for _ in 0..extra {
                    words.push(t.title_word());
                }
                title = t.fit_title(words);
                let body = t.text(0, 200, None);
                let stage = *t.rng.pick(&[
                    "lead",
                    "qualified",
                    "proposal",
                    "negotiation",
                    "won",
                    "lost",
                ]);
                push(
                    &mut docs,
                    Part::Main,
                    None,
                    title.clone(),
                    None,
                    body,
                    vec![],
                    facet(&[("stage", stage)]),
                );
            }
        }
        docs.truncate(keep as usize);
        Entity {
            index,
            id: derive_uuid(self.seed, index, u64::MAX),
            kind,
            number,
            reference,
            title,
            visibility,
            principals,
            data_class,
            updated_at: at(updated_secs),
            docs,
        }
    }
}

// ---- digest ------------------------------------------------------------------------------

fn put(h: &mut Sha256, s: &str) {
    h.update((s.len() as u64).to_be_bytes());
    h.update(s.as_bytes());
}

/// SHA-256 (hex) over a canonical serialization of `entities`: every field, length prefixed.
pub fn digest(entities: &[Entity]) -> String {
    let mut h = Sha256::new();
    for e in entities {
        h.update(e.index.to_be_bytes());
        h.update(e.id.as_bytes());
        put(&mut h, e.kind.prefix());
        h.update(e.number.to_be_bytes());
        put(&mut h, &e.title);
        put(&mut h, e.visibility.as_str());
        for p in &e.principals {
            h.update(p.as_bytes());
        }
        put(&mut h, e.data_class.map_or("", DataClass::as_str));
        h.update(e.updated_at.as_microsecond().to_be_bytes());
        h.update((e.docs.len() as u64).to_be_bytes());
        for d in &e.docs {
            h.update(d.doc_id.as_bytes());
            put(&mut h, d.part.as_str());
            put(&mut h, &serde_json::to_string(&d.anchor).unwrap());
            put(&mut h, &d.title);
            put(&mut h, d.subtitle.as_deref().unwrap_or("\u{0}none"));
            put(&mut h, &d.body);
            for k in &d.keywords {
                put(&mut h, k);
            }
            put(&mut h, &serde_json::to_string(&d.facets).unwrap());
            put(&mut h, d.lang.config());
            for a in &d.affinity {
                h.update(a.as_bytes());
            }
            h.update(
                d.occurred_at
                    .map_or(i64::MIN, Timestamp::as_microsecond)
                    .to_be_bytes(),
            );
        }
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}
