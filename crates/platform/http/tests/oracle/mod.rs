//! The oracle and pagination properties (plan T16): random filters and sorts over seeded widgets,
//! checked against an in-memory evaluation of the same filter, sort and null rules.
//!
//! The Rust side is written from the rules in ADR-0004 D14 and shares no code with the compiler:
//! `neq` and `not_in` include nulls, comparisons never match a null, text matching ignores case,
//! null is the largest value (last ascending, first descending) and the id breaks ties.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::cmp::Ordering;

use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::time::{Date, Timestamp};

use super::{QueryDb, Seed, alice, page, run_at};
use crate::support::graph::{now, user};

// --- a tiny deterministic generator for the data -------------------------------------------------

pub struct Rng(u64);

impl Rng {
    pub const fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap()
    }

    pub fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

const SYLLABLES: [&str; 8] = ["ba", "ko", "mi", "ra", "te", "zu", "lo", "ny"];
const LABELS: [&str; 4] = ["a", "b", "c", "d"];
const NOTE_WORDS: [&str; 6] = ["Alpha", "beta", "GAMMA", "delta", "pricing", "50%"];
pub const STATUSES: [&str; 3] = ["todo", "doing", "done"];

fn word(rng: &mut Rng, n: usize) -> String {
    (0..n)
        .map(|_| SYLLABLES[rng.below(SYLLABLES.len())])
        .collect()
}

/// One random widget; nullable columns are null about a third of the time, ten percent are
/// archived and five percent trashed.
pub fn random_seed(rng: &mut Rng, users: &[Uuid], gadgets: &[Uuid]) -> Seed {
    let syllables = 1 + rng.below(3);
    let mut s = Seed::new(&word(rng, syllables));
    s.note = rng.chance(60).then(|| {
        (0..1 + rng.below(3))
            .map(|_| NOTE_WORDS[rng.below(NOTE_WORDS.len())])
            .collect::<Vec<_>>()
            .join(" ")
    });
    s.status = STATUSES[rng.below(3)];
    s.priority = rng.chance(70).then(|| i64::try_from(rng.below(6)).unwrap());
    s.due_on = rng.chance(70).then(|| {
        format!("2026-{:02}-{:02}", 1 + rng.below(3), 1 + rng.below(28))
            .parse()
            .unwrap()
    });
    // few distinct instants, so sorts have ties
    s.created_at = format!(
        "2026-03-{:02}T{:02}:00:00Z",
        1 + rng.below(5),
        rng.below(24)
    )
    .parse()
    .unwrap();
    s.assignee = (!users.is_empty() && rng.chance(60)).then(|| users[rng.below(users.len())]);
    s.gadget = (!gadgets.is_empty() && rng.chance(50)).then(|| gadgets[rng.below(gadgets.len())]);
    s.labels = LABELS
        .iter()
        .filter(|_| rng.chance(30))
        .map(|l| (*l).to_owned())
        .collect();
    if rng.chance(10) {
        s.archived_at = Some("2026-04-01T00:00:00Z".parse().unwrap());
    }
    if rng.chance(5) {
        s.deleted_at = Some("2026-04-02T00:00:00Z".parse().unwrap());
    }
    s
}

// --- the world: seeded rows and what the refs resolve to --------------------------------------------

pub struct Mem {
    pub id: Uuid,
    pub seed: Seed,
}

pub struct World {
    pub users: Vec<Uuid>,
    /// `GD-1` to `GD-3` exist; `GD-4` does not.
    pub gadgets: Vec<Uuid>,
    pub rows: Vec<Mem>,
}

impl World {
    pub async fn seed(db: &QueryDb, n: usize) -> Self {
        let users: Vec<Uuid> = (1..=4).map(|i| user(i).as_uuid()).collect();
        let mut gadgets = Vec::new();
        for i in 1..=3 {
            gadgets.push(db.gadget(&format!("gadget {i}")).await.0);
        }
        let mut rng = Rng::new(20_261_022);
        let seeds: Vec<Seed> = (0..n)
            .map(|_| random_seed(&mut rng, &users, &gadgets))
            .collect();
        let ids = db.bulk_widgets(&seeds).await;
        let rows = ids
            .into_iter()
            .zip(seeds)
            .map(|(id, seed)| Mem { id, seed })
            .collect();
        Self {
            users,
            gadgets,
            rows,
        }
    }

    fn gadget(&self, n: usize) -> Option<Uuid> {
        self.gadgets.get(n).copied()
    }
}

// --- conditions ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Cmp {
    Eq,
    Lt,
    Lte,
    Gt,
    Gte,
}

impl Cmp {
    const fn name(self) -> &'static str {
        match self {
            Self::Eq => "eq",
            Self::Lt => "lt",
            Self::Lte => "lte",
            Self::Gt => "gt",
            Self::Gte => "gte",
        }
    }

    fn holds(self, column: Ordering) -> bool {
        match self {
            Self::Eq => column == Ordering::Equal,
            Self::Lt => column == Ordering::Less,
            Self::Lte => column != Ordering::Greater,
            Self::Gt => column == Ordering::Greater,
            Self::Gte => column != Ordering::Less,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Cond {
    TitleEq(String),
    TitleNeq(String),
    TitleContains(String),
    TitleStarts(String),
    NoteContains(String),
    NoteEq(String),
    NoteNeq(String),
    NoteIsNull,
    StatusEq(usize),
    StatusNeq(usize),
    StatusIn(Vec<usize>),
    StatusNotIn(Vec<usize>),
    Priority(Cmp, i64),
    PriorityBetween(i64, i64),
    PriorityIsNull,
    Due(Cmp, String),
    DueBetween(String, String),
    DueIsNull,
    Created(Cmp, String),
    AssigneeEq(usize),
    AssigneeNeq(usize),
    AssigneeIn(Vec<usize>),
    AssigneeNotIn(Vec<usize>),
    AssigneeIsNull,
    AssigneeMe,
    LabelsAny(Vec<usize>),
    LabelsAll(Vec<usize>),
    LabelsEmpty,
    GadgetEq(usize),
    GadgetNeq(usize),
    GadgetIn(Vec<usize>),
    GadgetNotIn(Vec<usize>),
    GadgetIsNull,
    ArchivedIsNull,
    ArchivedGt(String),
}

fn lower_has(haystack: &str, needle: &str) -> bool {
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

fn ord_of<T: Ord>(column: Option<T>, v: &T) -> Option<Ordering> {
    column.map(|c| c.cmp(v))
}

impl Cond {
    pub fn json(&self, w: &World) -> Value {
        let c =
            |field: &str, op: &str, value: Value| json!({"field": field, "op": op, "value": value});
        let null = |field: &str| json!({"field": field, "op": "is_null"});
        let status = |i: usize| json!(STATUSES[i]);
        let user = |i: usize| json!(w.users[i].to_string());
        let gadget = |i: usize| json!(format!("GD-{}", i + 1));
        let many = |f: &dyn Fn(usize) -> Value, v: &[usize]| {
            Value::Array(v.iter().map(|i| f(*i)).collect())
        };
        match self {
            Self::TitleEq(s) => c("title", "eq", json!(s)),
            Self::TitleNeq(s) => c("title", "neq", json!(s)),
            Self::TitleContains(s) => c("title", "contains", json!(s)),
            Self::TitleStarts(s) => c("title", "starts_with", json!(s)),
            Self::NoteContains(s) => c("note", "contains", json!(s)),
            Self::NoteEq(s) => c("note", "eq", json!(s)),
            Self::NoteNeq(s) => c("note", "neq", json!(s)),
            Self::NoteIsNull => null("note"),
            Self::StatusEq(i) => c("status", "eq", status(*i)),
            Self::StatusNeq(i) => c("status", "neq", status(*i)),
            Self::StatusIn(v) => c("status", "in", many(&status, v)),
            Self::StatusNotIn(v) => c("status", "not_in", many(&status, v)),
            Self::Priority(cmp, n) => c("priority", cmp.name(), json!(n)),
            Self::PriorityBetween(a, b) => c("priority", "between", json!([a, b])),
            Self::PriorityIsNull => null("priority"),
            Self::Due(cmp, d) => c("due_on", cmp.name(), json!(d)),
            Self::DueBetween(a, b) => c("due_on", "between", json!([a, b])),
            Self::DueIsNull => null("due_on"),
            Self::Created(cmp, t) => c("created_at", cmp.name(), json!(t)),
            Self::AssigneeEq(i) => c("assignee", "eq", user(*i)),
            Self::AssigneeNeq(i) => c("assignee", "neq", user(*i)),
            Self::AssigneeIn(v) => c("assignee", "in", many(&user, v)),
            Self::AssigneeNotIn(v) => c("assignee", "not_in", many(&user, v)),
            Self::AssigneeIsNull => null("assignee"),
            Self::AssigneeMe => c("assignee", "eq", json!("@me")),
            Self::LabelsAny(v) => c(
                "labels",
                "contains_any",
                many(&|i| json!(super::oracle::LABELS[i]), v),
            ),
            Self::LabelsAll(v) => c(
                "labels",
                "contains_all",
                many(&|i| json!(super::oracle::LABELS[i]), v),
            ),
            Self::LabelsEmpty => json!({"field": "labels", "op": "is_empty"}),
            Self::GadgetEq(i) => c("gadget", "eq", gadget(*i)),
            Self::GadgetNeq(i) => c("gadget", "neq", gadget(*i)),
            Self::GadgetIn(v) => c("gadget", "in", many(&gadget, v)),
            Self::GadgetNotIn(v) => c("gadget", "not_in", many(&gadget, v)),
            Self::GadgetIsNull => null("gadget"),
            Self::ArchivedIsNull => null("archived_at"),
            Self::ArchivedGt(t) => c("archived_at", "gt", json!(t)),
        }
    }

    pub fn touches_archive(&self) -> bool {
        matches!(self, Self::ArchivedIsNull | Self::ArchivedGt(_))
    }

    fn eval(&self, r: &Seed, w: &World) -> bool {
        let date = |s: &str| s.parse::<Date>().unwrap();
        let instant = |s: &str| s.parse::<Timestamp>().unwrap();
        let cmp_holds = |cmp: Cmp, ord: Option<Ordering>| ord.is_some_and(|o| cmp.holds(o));
        let user_in = |v: &[usize]| {
            r.assignee
                .is_some_and(|a| v.iter().any(|i| w.users[*i] == a))
        };
        let gadget_in = |v: &[usize]| {
            r.gadget
                .is_some_and(|g| v.iter().any(|i| w.gadget(*i) == Some(g)))
        };
        let has = |l: usize| r.labels.iter().any(|x| x == LABELS[l]);
        match self {
            Self::TitleEq(s) => &r.title == s,
            Self::TitleNeq(s) => &r.title != s,
            Self::TitleContains(s) => lower_has(&r.title, s),
            Self::TitleStarts(s) => r.title.to_lowercase().starts_with(&s.to_lowercase()),
            Self::NoteContains(s) => r.note.as_deref().is_some_and(|n| lower_has(n, s)),
            Self::NoteEq(s) => r.note.as_deref() == Some(s.as_str()),
            Self::NoteNeq(s) => r.note.as_deref() != Some(s.as_str()),
            Self::NoteIsNull => r.note.is_none(),
            Self::StatusEq(i) => r.status == STATUSES[*i],
            Self::StatusNeq(i) => r.status != STATUSES[*i],
            Self::StatusIn(v) => v.iter().any(|i| r.status == STATUSES[*i]),
            Self::StatusNotIn(v) => !v.iter().any(|i| r.status == STATUSES[*i]),
            Self::Priority(cmp, n) => cmp_holds(*cmp, ord_of(r.priority, n)),
            Self::PriorityBetween(a, b) => r.priority.is_some_and(|p| *a <= p && p <= *b),
            Self::PriorityIsNull => r.priority.is_none(),
            Self::Due(cmp, d) => cmp_holds(*cmp, ord_of(r.due_on, &date(d))),
            Self::DueBetween(a, b) => r.due_on.is_some_and(|d| date(a) <= d && d <= date(b)),
            Self::DueIsNull => r.due_on.is_none(),
            Self::Created(cmp, t) => cmp.holds(r.created_at.cmp(&instant(t))),
            Self::AssigneeEq(i) => r.assignee == Some(w.users[*i]),
            // not equal includes the nulls
            Self::AssigneeNeq(i) => r.assignee != Some(w.users[*i]),
            Self::AssigneeIn(v) => user_in(v),
            Self::AssigneeNotIn(v) => !user_in(v),
            Self::AssigneeIsNull => r.assignee.is_none(),
            Self::AssigneeMe => r.assignee == Some(w.users[0]),
            Self::LabelsAny(v) => v.iter().any(|l| has(*l)),
            Self::LabelsAll(v) => v.iter().all(|l| has(*l)),
            Self::LabelsEmpty => r.labels.is_empty(),
            // a gadget that does not exist matches nothing, and excludes nothing in a negation
            Self::GadgetEq(i) => r.gadget.is_some() && r.gadget == w.gadget(*i),
            Self::GadgetNeq(i) => w.gadget(*i).is_none() || r.gadget != w.gadget(*i),
            Self::GadgetIn(v) => gadget_in(v),
            Self::GadgetNotIn(v) => !gadget_in(v),
            Self::GadgetIsNull => r.gadget.is_none(),
            Self::ArchivedIsNull => r.archived_at.is_none(),
            Self::ArchivedGt(t) => r.archived_at.is_some_and(|a| a > instant(t)),
        }
    }
}

#[derive(Debug, Clone)]
pub enum Node {
    And(Vec<Node>),
    Or(Vec<Node>),
    Cond(Cond),
}

impl Node {
    pub fn json(&self, w: &World) -> Value {
        match self {
            Self::And(v) => json!({"and": v.iter().map(|n| n.json(w)).collect::<Vec<_>>()}),
            Self::Or(v) => json!({"or": v.iter().map(|n| n.json(w)).collect::<Vec<_>>()}),
            Self::Cond(c) => c.json(w),
        }
    }

    fn eval(&self, r: &Seed, w: &World) -> bool {
        match self {
            Self::And(v) => v.iter().all(|n| n.eval(r, w)),
            Self::Or(v) => v.iter().any(|n| n.eval(r, w)),
            Self::Cond(c) => c.eval(r, w),
        }
    }

    pub fn conditions(&self) -> usize {
        match self {
            Self::And(v) | Self::Or(v) => v.iter().map(Self::conditions).sum(),
            Self::Cond(_) => 1,
        }
    }

    fn touches_archive(&self) -> bool {
        match self {
            Self::And(v) | Self::Or(v) => v.iter().any(Self::touches_archive),
            Self::Cond(c) => c.touches_archive(),
        }
    }
}

// --- sorting ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortField {
    Title,
    Status,
    Priority,
    DueOn,
    CreatedAt,
    Assignee,
    ArchivedAt,
}

impl SortField {
    const ALL: [Self; 7] = [
        Self::Title,
        Self::Status,
        Self::Priority,
        Self::DueOn,
        Self::CreatedAt,
        Self::Assignee,
        Self::ArchivedAt,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Status => "status",
            Self::Priority => "priority",
            Self::DueOn => "due_on",
            Self::CreatedAt => "created_at",
            Self::Assignee => "assignee",
            Self::ArchivedAt => "archived_at",
        }
    }

    /// Ascending order, null the largest.
    fn cmp(self, a: &Seed, b: &Seed) -> Ordering {
        fn opt<T: Ord>(a: &Option<T>, b: &Option<T>) -> Ordering {
            match (a, b) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(x), Some(y)) => x.cmp(y),
            }
        }
        match self {
            Self::Title => a.title.cmp(&b.title),
            Self::Status => a.status.cmp(b.status),
            Self::Priority => opt(&a.priority, &b.priority),
            Self::DueOn => opt(&a.due_on, &b.due_on),
            Self::CreatedAt => a.created_at.cmp(&b.created_at),
            Self::Assignee => opt(&a.assignee, &b.assignee),
            Self::ArchivedAt => opt(&a.archived_at, &b.archived_at),
        }
    }
}

pub type Sorts = Vec<(SortField, bool)>;

pub fn sorts_json(sorts: &Sorts) -> Value {
    Value::Array(
        sorts
            .iter()
            .map(|(f, desc)| json!({"field": f.name(), "dir": if *desc { "desc" } else { "asc" }}))
            .collect(),
    )
}

impl World {
    /// The ids the query should return, in order.
    pub fn expected(&self, node: Option<&Node>, sorts: &Sorts) -> Vec<Uuid> {
        let archive_filtered = node.is_some_and(Node::touches_archive);
        let mut rows: Vec<&Mem> = self
            .rows
            .iter()
            .filter(|m| m.seed.deleted_at.is_none())
            .filter(|m| archive_filtered || m.seed.archived_at.is_none())
            .filter(|m| node.is_none_or(|n| n.eval(&m.seed, self)))
            .collect();
        // the default order is the newest first
        let default = [(SortField::CreatedAt, true)];
        let sorts: &[(SortField, bool)] = if sorts.is_empty() { &default } else { sorts };
        rows.sort_by(|a, b| {
            for (field, desc) in sorts {
                let ord = field.cmp(&a.seed, &b.seed);
                let ord = if *desc { ord.reverse() } else { ord };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            a.id.cmp(&b.id)
        });
        rows.into_iter().map(|m| m.id).collect()
    }
}

// --- strategies ---------------------------------------------------------------------------------------

fn text() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::sample::select(SYLLABLES.to_vec()).prop_map(str::to_owned),
        (0..8usize, 0..8usize).prop_map(|(a, b)| format!("{}{}", SYLLABLES[a], SYLLABLES[b])),
        prop::sample::select(vec![
            "BA", "Ko", "a", "", "alpha", "GAMMA", "pricing", "50%", "5", "z"
        ])
        .prop_map(str::to_owned),
    ]
}

fn cmp() -> impl Strategy<Value = Cmp> {
    prop::sample::select(vec![Cmp::Eq, Cmp::Lt, Cmp::Lte, Cmp::Gt, Cmp::Gte])
}

fn date() -> impl Strategy<Value = String> {
    (1..=3usize, 1..=28usize).prop_map(|(m, d)| format!("2026-{m:02}-{d:02}"))
}

fn instant() -> impl Strategy<Value = String> {
    (1..=5usize, 0..24usize).prop_map(|(d, h)| format!("2026-03-{d:02}T{h:02}:00:00Z"))
}

fn picks(max: usize, of: usize) -> impl Strategy<Value = Vec<usize>> {
    prop::collection::vec(0..of, 1..=max)
}

fn cond() -> impl Strategy<Value = Cond> {
    let one = |of: usize| 0..of;
    prop_oneof![
        text().prop_map(Cond::TitleEq),
        text().prop_map(Cond::TitleNeq),
        text().prop_map(Cond::TitleContains),
        text().prop_map(Cond::TitleStarts),
        text().prop_map(Cond::NoteContains),
        text().prop_map(Cond::NoteEq),
        text().prop_map(Cond::NoteNeq),
        Just(Cond::NoteIsNull),
        one(3).prop_map(Cond::StatusEq),
        one(3).prop_map(Cond::StatusNeq),
        picks(3, 3).prop_map(Cond::StatusIn),
        picks(3, 3).prop_map(Cond::StatusNotIn),
        (cmp(), -1..7i64).prop_map(|(c, n)| Cond::Priority(c, n)),
        (-1..7i64, -1..7i64).prop_map(|(a, b)| Cond::PriorityBetween(a, b)),
        Just(Cond::PriorityIsNull),
        (cmp(), date()).prop_map(|(c, d)| Cond::Due(c, d)),
        (date(), date()).prop_map(|(a, b)| Cond::DueBetween(a, b)),
        Just(Cond::DueIsNull),
        (cmp(), instant()).prop_map(|(c, t)| Cond::Created(c, t)),
        one(4).prop_map(Cond::AssigneeEq),
        one(4).prop_map(Cond::AssigneeNeq),
        picks(3, 4).prop_map(Cond::AssigneeIn),
        picks(3, 4).prop_map(Cond::AssigneeNotIn),
        Just(Cond::AssigneeIsNull),
        Just(Cond::AssigneeMe),
        picks(3, 4).prop_map(Cond::LabelsAny),
        picks(3, 4).prop_map(Cond::LabelsAll),
        Just(Cond::LabelsEmpty),
        one(4).prop_map(Cond::GadgetEq),
        one(4).prop_map(Cond::GadgetNeq),
        picks(3, 4).prop_map(Cond::GadgetIn),
        picks(3, 4).prop_map(Cond::GadgetNotIn),
        Just(Cond::GadgetIsNull),
        Just(Cond::ArchivedIsNull),
        Just(Cond::ArchivedGt("2026-03-15T00:00:00Z".to_owned())),
        Just(Cond::ArchivedGt("2026-05-01T00:00:00Z".to_owned())),
    ]
}

/// A filter tree of depth at most 3 with at most 20 conditions.
pub fn node() -> impl Strategy<Value = Node> {
    let inner = cond()
        .prop_map(Node::Cond)
        .prop_recursive(2, 24, 3, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 1..4).prop_map(Node::And),
                prop::collection::vec(inner, 1..4).prop_map(Node::Or),
            ]
        });
    (any::<bool>(), prop::collection::vec(inner, 1..4))
        .prop_map(|(and, kids)| if and { Node::And(kids) } else { Node::Or(kids) })
        .prop_filter("at most 20 conditions", |n| n.conditions() <= 20)
}

/// Zero to three distinct sort keys.
pub fn sorts() -> impl Strategy<Value = Sorts> {
    prop::sample::subsequence(SortField::ALL.to_vec(), 0..=3)
        .prop_shuffle()
        .prop_flat_map(|fields| {
            let n = fields.len();
            (Just(fields), prop::collection::vec(any::<bool>(), n))
        })
        .prop_map(|(fields, dirs)| fields.into_iter().zip(dirs).collect())
}

// --- the properties ---------------------------------------------------------------------------------------

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

fn fail(e: impl std::fmt::Debug) -> TestCaseError {
    TestCaseError::fail(format!("{e:?}"))
}

#[test]
fn compiled_queries_equal_the_in_memory_evaluation() {
    let rt = runtime();
    let (db, world) = rt.block_on(async {
        let db = QueryDb::new().await;
        let world = World::seed(&db, 300).await;
        (db, world)
    });
    let mut runner = TestRunner::new(Config {
        cases: 64,
        ..Config::default()
    });
    runner
        .run(&(node(), sorts()), |(node, sorts)| {
            let expected = world.expected(Some(&node), &sorts);
            let body = json!({
                "filter": node.json(&world),
                "sort": sorts_json(&sorts),
                "limit": 200,
                "include_total": true,
            });
            let result = rt
                .block_on(run_at(&db, &alice(), user(1), now(), &body))
                .map_err(|e| fail((e.problem().code, e.problem().detail.clone(), &body)))?;
            let p = page(result);
            let got: Vec<Uuid> = p.items.iter().map(|i| i.id).collect();
            let want: Vec<Uuid> = expected.iter().copied().take(200).collect();
            prop_assert!(
                got == want,
                "got {} ids, wanted {}; first difference at {:?}; body: {}",
                got.len(),
                want.len(),
                got.iter().zip(&want).position(|(a, b)| a != b),
                body
            );
            prop_assert_eq!(p.total, Some(expected.len() as u64));
            prop_assert_eq!(p.next_cursor.is_some(), expected.len() > 200);
            Ok(())
        })
        .unwrap();
}

#[test]
fn paging_returns_every_matching_row_once_in_order_across_nulls() {
    let rt = runtime();
    let (db, world) = rt.block_on(async {
        let db = QueryDb::new().await;
        let world = World::seed(&db, 300).await;
        (db, world)
    });
    let mut runner = TestRunner::new(Config {
        cases: 32,
        ..Config::default()
    });
    runner
        .run(
            &(prop::option::of(node()), sorts(), 1..=60u16),
            |(node, sorts, limit)| {
                let expected = world.expected(node.as_ref(), &sorts);
                let mut got: Vec<Uuid> = Vec::new();
                let mut cursor: Option<String> = None;
                let mut pages = 0;
                loop {
                    let mut body = json!({"sort": sorts_json(&sorts), "limit": limit});
                    if let Some(n) = &node {
                        body["filter"] = n.json(&world);
                    }
                    if let Some(c) = &cursor {
                        body["cursor"] = json!(c);
                    }
                    let result = rt
                        .block_on(run_at(&db, &alice(), user(1), now(), &body))
                        .map_err(|e| fail((e.problem().code, e.problem().detail.clone(), &body)))?;
                    let p = page(result);
                    pages += 1;
                    prop_assert!(p.items.len() <= usize::from(limit));
                    got.extend(p.items.iter().map(|i| i.id));
                    match p.next_cursor {
                        Some(c) => {
                            prop_assert_eq!(
                                p.items.len(),
                                usize::from(limit),
                                "a full page precedes a cursor"
                            );
                            cursor = Some(c.as_str().to_owned());
                        }
                        None => break,
                    }
                    prop_assert!(pages <= 400, "paging does not end");
                }
                prop_assert!(
                    got == expected,
                    "got {} ids, wanted {}; first difference at {:?}; limit {}",
                    got.len(),
                    expected.len(),
                    got.iter().zip(&expected).position(|(a, b)| a != b),
                    limit
                );
                Ok(())
            },
        )
        .unwrap();
}

/// Pages once, inserts rows that sort before the cursor, then pages on: the rest is unchanged.
async fn rows_inserted_before_the_cursor_change_nothing(
    db: &QueryDb,
    sort: Value,
    before: impl Fn(usize) -> Seed,
) {
    let mut rng = Rng::new(99);
    let seeds: Vec<Seed> = (0..60).map(|_| random_seed(&mut rng, &[], &[])).collect();
    // no archived or trashed rows here: only the order is under test
    let seeds: Vec<Seed> = seeds
        .into_iter()
        .map(|mut s| {
            s.archived_at = None;
            s.deleted_at = None;
            s
        })
        .collect();
    db.bulk_widgets(&seeds).await;
    let body = |cursor: Option<&str>| {
        let mut b = json!({"sort": sort, "limit": 10});
        if let Some(c) = cursor {
            b["cursor"] = json!(c);
        }
        b
    };
    let drain = |mut cursor: Option<String>| async move {
        let mut ids: Vec<Uuid> = Vec::new();
        loop {
            let p = page(
                run_at(db, &alice(), user(1), now(), &body(cursor.as_deref()))
                    .await
                    .unwrap(),
            );
            ids.extend(p.items.iter().map(|i| i.id));
            match p.next_cursor {
                Some(c) => cursor = Some(c.as_str().to_owned()),
                None => return ids,
            }
        }
    };
    let untouched = drain(None).await;
    assert_eq!(untouched.len(), 60);

    // page 1, then rows that sort first appear
    let first = page(
        run_at(db, &alice(), user(1), now(), &body(None))
            .await
            .unwrap(),
    );
    assert_eq!(
        first.items.iter().map(|i| i.id).collect::<Vec<_>>(),
        untouched[..10]
    );
    let cursor = first.next_cursor.unwrap().as_str().to_owned();
    let inserted = db
        .bulk_widgets(&(0..5).map(before).collect::<Vec<_>>())
        .await;
    let rest = drain(Some(cursor)).await;
    assert_eq!(rest, untouched[10..], "later pages are the same");
    assert!(
        inserted.iter().all(|id| !rest.contains(id)),
        "the new rows do not appear"
    );
    // a fresh listing starts with the new rows
    let again = drain(None).await;
    assert_eq!(again.len(), 65);
}

#[tokio::test]
async fn rows_inserted_before_the_cursor_neither_appear_nor_shift_later_pages() {
    // newest first: new rows are newer
    let db = QueryDb::new().await;
    rows_inserted_before_the_cursor_change_nothing(
        &db,
        json!([{"field": "created_at", "dir": "desc"}]),
        |i| Seed::new(&format!("new {i}")).created("2030-01-01T00:00:00Z"),
    )
    .await;
    // priority ascending, nulls last: new rows have the smallest priority
    let db = QueryDb::new().await;
    rows_inserted_before_the_cursor_change_nothing(
        &db,
        json!([{"field": "priority"}, {"field": "title"}]),
        |i| Seed::new(&format!("new {i}")).priority(-5 - i64::try_from(i).unwrap()),
    )
    .await;
    // priority descending, nulls first, then the oldest: the first page is inside the null rows
    // and the new null rows are older than all of them
    let db = QueryDb::new().await;
    rows_inserted_before_the_cursor_change_nothing(
        &db,
        json!([{"field": "priority", "dir": "desc"}, {"field": "created_at"}]),
        |i| Seed::new(&format!("new {i}")).created(&format!("2020-01-0{}T00:00:00Z", 1 + i)),
    )
    .await;
}
