//! For tests: makes values of any type that serde can read, and checks that they survive a trip
//! as JSON. The test that [`contract`](crate::contract) writes for a trait uses it, so nobody
//! writes samples by hand.
//!
//! A sample is made by reading the type from a [`Maker`], a deserializer that makes up what it is
//! asked for. Where it cannot know what is right (a text with a grammar, the fields of an enum
//! that serde buffers first), it tries, and learns from the error.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Serialize;
use serde::de::{
    self, DeserializeOwned, DeserializeSeed, Deserializer, EnumAccess, IntoDeserializer, MapAccess,
    SeqAccess, VariantAccess, Visitor,
};
use serde_json::{Map, Value, json};

use crate::wire::object;

/// Texts to try where a text is wanted: a plain one, then one for each grammar of the contracts.
const TEXTS: &[&str] = &[
    "a",
    "01980000-0000-7000-8000-000000000001",
    "2026-12-31T10:00:00Z",
    "2026-12-31",
    "T-1",
    "C-1",
    "L-1/run-1",
    "1.5",
    "7",
    "tasks",
    "tasks:read",
    "tasks.task.created",
    "restricted",
    "maya@wrapt.example",
    "@maya",
    "https://wrapt.example/a",
    "wrapt.example",
    "192.0.2.1",
    "crm.pii",
    "block:a",
    "Europe/Berlin",
    "USD",
    "usd",
    "en",
    "1d",
    "10:00",
    "2026-12",
    "#aabbcc",
    "YQ==",
    "0000000000000000000000000000000000000000000000000000000000000000",
    "",
];

/// The kinds of values that a buffer may start with: a text, a number, a boolean, a list, an
/// object.
const KINDS: usize = 5;

/// How deep a value may be. Below that, what may be left out is left out.
const DEPTH: usize = 12;

/// How many values the maker makes at most, and how many without anything new in them.
const ROUNDS: usize = 500;
const STALE: usize = 2 * KINDS;

/// How often the maker starts with a possibility that never leads to a value.
const TRIES: usize = 2;

/// How often one sample may fail before the maker gives up.
const ATTEMPTS: usize = 3_000;

/// Checks that values of `T` read back from JSON as they were written, and that a reader of an
/// older version still reads them ([`crate::wire`]). `place` names the type's use in the message.
///
/// # Panics
/// When a value does not survive, or when no value of `T` can be made.
pub fn check<T: Serialize + DeserializeOwned>(place: &str) {
    let name = std::any::type_name::<T>();
    let made = samples::<T>().unwrap_or_else(|e| panic!("{place}: no value of {name}: {e}"));
    check_all(place, made);
}

/// The same as [`check`] for values written by hand.
///
/// # Panics
/// When a value does not survive.
pub fn check_all<T: Serialize + DeserializeOwned>(place: &str, made: Vec<T>) {
    let name = std::any::type_name::<T>();
    for sample in made {
        let sent = match serde_json::to_value(&sample) {
            Ok(sent) => sent,
            Err(e) => panic!("{place}: {name} cannot be written: {e}"),
        };
        same::<T>(&sent, serde_json::from_value(sent.clone()), place);
        for number in 0.. {
            let mut newer = sent.clone();
            let Some(object) = object(&mut newer, &mut { number }) else {
                break;
            };
            object.insert(NEW.to_owned(), json!({"a": 1}));
            match crate::wire::from_value::<T>(newer.clone()) {
                Ok(read) => {
                    // A map, or a field that is any JSON, keeps it; everything else is as it was.
                    let mut again = serde_json::to_value(&read).unwrap_or_default();
                    remove_new(&mut again);
                    assert!(
                        again == sent,
                        "{place}: {name} changes when a newer version adds a field:\n{newer}\n{again}"
                    );
                }
                Err(e) => assert!(
                    has_names::<T>(&sent, number),
                    "{place}: {name} refuses a field of a newer version: {e}\n{newer}"
                ),
            }
        }
    }
}

/// The field that a newer version adds.
const NEW: &str = "field_of_a_newer_version";

fn same<T: Serialize>(sent: &Value, read: Result<T, serde_json::Error>, place: &str) {
    let name = std::any::type_name::<T>();
    let read = read.unwrap_or_else(|e| panic!("{place}: {name} does not read back: {e}\n{sent}"));
    let again = serde_json::to_value(&read).unwrap_or_default();
    assert!(
        again == *sent,
        "{place}: {name} changes on the way:\n{sent}\n{again}"
    );
}

fn remove_new(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(remove_new),
        Value::Object(map) => {
            map.remove(NEW);
            map.values_mut().for_each(remove_new);
        }
        _ => {}
    }
}

/// Whether the object of this number has names where a struct has fields, so that a newer version
/// does not add a field to it: a map whose keys or values have a form, or a variant with its
/// content. The proof: its name is refused as a variant's, or it takes one more entry.
fn has_names<T: Serialize + DeserializeOwned>(sent: &Value, number: usize) -> bool {
    let with = |change: &dyn Fn(&mut Map<String, Value>)| {
        let mut value = sent.clone();
        if let Some(object) = object(&mut value, &mut { number }) {
            change(object);
        }
        value
    };
    let first = object(&mut sent.clone(), &mut { number })
        .and_then(|object| object.iter().next().map(|(k, v)| (k.clone(), v.clone())));
    // An empty map does not tell what fits in it, and has nothing to lose.
    let Some((name, content)) = first else {
        return true;
    };
    let renamed = with(&|object| {
        object.remove(&name);
        object.insert(NEW.to_owned(), content.clone());
    });
    if crate::wire::is_refused_variant::<T>(&renamed, NEW, &name) {
        return true;
    }
    // Its own name with another end has the same form.
    let start: String = name.chars().take(name.chars().count().max(1) - 1).collect();
    let near = ["0", "2", "b"].map(|end| format!("{start}{end}"));
    let keys = near
        .into_iter()
        .chain(TEXTS.iter().map(ToString::to_string));
    keys.into_iter().any(|key| {
        let more = with(&|object| {
            object.insert(key.clone(), content.clone());
        });
        more != *sent
            && crate::wire::from_value::<T>(more.clone())
                .is_ok_and(|read| serde_json::to_value(&read).is_ok_and(|again| again == more))
    })
}

/// Some values of `T`: with and without what is optional, and with every variant of its enums.
///
/// One thing is missing: an optional field in a type that serde reads from a buffer (in an enum
/// with the tag inside or without one, or beside a flattened field) is left out, since no error
/// tells its name. Values written by hand can have it ([`check_all`]).
///
/// # Errors
/// The maker cannot make a `T`.
pub fn samples<T: DeserializeOwned>() -> Result<Vec<T>, String> {
    let mut out = Vec::new();
    let mut turns = Turns::default();
    let mut failed = None;
    let mut progress = 0;
    let mut stale = 0;
    for _ in 0..ROUNDS {
        let mut plan = Plan::new(turns);
        match plan.make::<T>() {
            Ok(sample) => {
                out.push(sample);
                let taken = plan.taken();
                plan.turns.made(&taken);
            }
            // A variant that nobody can make must not hide that the others are fine.
            Err(e) => {
                failed = Some(e.to_string());
                plan.turns.failed();
            }
        }
        turns = plan.turns;
        let now = turns.progress();
        stale = if now == progress { stale + 1 } else { 0 };
        progress = now;
        if stale == STALE || (!out.is_empty() && !turns.any_new()) {
            break;
        }
    }
    match failed {
        Some(error) if out.is_empty() => Err(error),
        _ => Ok(out),
    }
}

/// Whether `path` is `above` or something in it.
fn is_in(path: &str, above: &str) -> bool {
    let rest = path.strip_prefix(above);
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// How many steps a path has.
fn depth(path: &str) -> usize {
    path.matches('/').count()
}

/// One decision: which of `of` possibilities is `taken`, and how many of them were tried.
struct Choice {
    taken: usize,
    of: usize,
    tried: usize,
    /// When it was made first. A failure is the fault of the newest decision.
    age: usize,
    /// The last attempt that met it.
    attempt: usize,
    turns: Option<Turning>,
}

impl Choice {
    /// Which possibility that is among those that take turns.
    fn n(&self) -> usize {
        match &self.turns {
            Some(turning) if turning.texts > 0 => (self.taken + 1).saturating_sub(turning.texts),
            _ => self.taken,
        }
    }
}

/// A decision whose possibilities should all be in some value, for example the variants of an
/// enum. The others are guesses, for example which text fits.
#[derive(Clone)]
struct Turning {
    at: At,
    /// The path above everything that depends on it.
    scope: String,
    /// The first possibilities belong together: they are all texts.
    texts: usize,
}

/// The path of a decision, its number there and its possibilities.
type At = (String, usize, usize);

/// What the values made so far have in them. Each decision takes its turns alone: were they to
/// follow the number of the round, every second variant would meet the rounds without a value.
#[derive(Default)]
struct Turns {
    seen: BTreeMap<At, Turn>,
    /// What each decision starts with in this round.
    first: BTreeMap<At, usize>,
}

#[derive(Default)]
struct Turn {
    /// By possibility: how often it was the first, whether it was in a value, and which decisions
    /// were below it there.
    tries: Vec<usize>,
    made: Vec<bool>,
    below: Vec<BTreeSet<At>>,
}

impl Turn {
    fn is_new(&self, n: usize) -> bool {
        !self.made[n] && self.tries[n] < TRIES
    }

    fn any_new(&self) -> bool {
        (0..self.made.len()).any(|n| self.is_new(n)) && self.made.contains(&true)
    }
}

impl Turns {
    /// What the decision starts with: what was never in a value, then what has such decisions
    /// below it, then what had the fewest turns.
    fn first(&mut self, at: &At) -> usize {
        if let Some(first) = self.first.get(at) {
            return *first;
        }
        let first = self.seen.get(at).map_or(0, |turn| {
            let has_new = |below: &At| self.seen.get(below).is_some_and(Turn::any_new);
            let rank = |n: usize| {
                if turn.is_new(n) {
                    0
                } else if turn.below[n].iter().any(has_new) {
                    1
                } else {
                    2 + usize::from(!turn.made[n])
                }
            };
            (0..at.2)
                .min_by_key(|n| (rank(*n), turn.tries[*n]))
                .unwrap_or(0)
        });
        self.first.insert(at.clone(), first);
        first
    }

    fn turn(&mut self, at: &At) -> &mut Turn {
        self.seen.entry(at.clone()).or_insert_with(|| Turn {
            tries: vec![0; at.2],
            made: vec![false; at.2],
            below: vec![BTreeSet::new(); at.2],
        })
    }

    /// Ends a round with a value that has these decisions in it.
    fn made(&mut self, taken: &[(Turning, usize)]) {
        // Also what a failure took out of the value again had its turn.
        self.failed();
        for (turning, n) in taken {
            let below = taken
                .iter()
                .filter(|(other, _)| other.at != turning.at && is_in(&other.at.0, &turning.scope));
            let below: Vec<At> = below.map(|(other, _)| other.at.clone()).collect();
            let turn = self.turn(&turning.at);
            if let Some(made) = turn.made.get_mut(*n) {
                *made = true;
                turn.below[*n].extend(below);
            }
        }
    }

    /// Ends a round without a value.
    fn failed(&mut self) {
        for (at, first) in std::mem::take(&mut self.first) {
            self.turn(&at).tries[first] += 1;
        }
    }

    fn any_new(&self) -> bool {
        self.seen.values().any(Turn::any_new)
    }

    /// How many possibilities were in a value.
    fn progress(&self) -> usize {
        let made = self.seen.values().flat_map(|turn| &turn.made);
        made.filter(|made| **made).count()
    }
}

/// What the maker decided and learned so far. The same decisions make the same value, so after a
/// failure it changes the newest one and starts again.
struct Plan {
    turns: Turns,
    attempt: usize,
    /// The decisions, by the path of the value and their number there.
    choices: BTreeMap<(String, usize), Choice>,
    /// How many decisions this attempt met at a path.
    met: BTreeMap<String, usize>,
    made: usize,
    /// The fields of an object whose names only the errors tell, by the path of the object.
    fields: BTreeMap<String, Vec<String>>,
    /// The fields that an object does not have, as the path of the field.
    refused: BTreeSet<String>,
    /// The object that got a name last, and the names that did not help where they were first.
    given: Option<(String, &'static str)>,
    taken_back: BTreeSet<String>,
    /// Where the value of this attempt has such an object.
    objects: BTreeSet<String>,
    /// Which variant of an enum without a tag it listens to in this round, by the path and the kind
    /// of what is in the buffer.
    listened: BTreeMap<(String, usize), (Turning, usize)>,
    /// The names to choose from at a path, once an error has listed them.
    names: BTreeMap<String, &'static [&'static str]>,
    /// The variants that have content, as the path and the name.
    contents: BTreeSet<String>,
    /// Other names of a field that is there already.
    aliases: BTreeSet<String>,
    /// Where the maker last filled a buffer, and the last path it gave a value for.
    buffer: Option<String>,
    last: String,
}

impl Plan {
    fn new(turns: Turns) -> Self {
        Self {
            turns,
            attempt: 0,
            choices: BTreeMap::new(),
            met: BTreeMap::new(),
            made: 0,
            fields: BTreeMap::new(),
            refused: BTreeSet::new(),
            given: None,
            taken_back: BTreeSet::new(),
            objects: BTreeSet::new(),
            listened: BTreeMap::new(),
            names: BTreeMap::new(),
            contents: BTreeSet::new(),
            aliases: BTreeSet::new(),
            buffer: None,
            last: String::new(),
        }
    }

    fn make<T: DeserializeOwned>(&mut self) -> Result<T, Wrong> {
        loop {
            self.met.clear();
            self.buffer = None;
            self.objects.clear();
            let error = match T::deserialize(Maker {
                plan: self,
                path: String::new(),
                depth: 0,
                types: vec![std::any::type_name::<T>()],
                again: false,
            }) {
                Ok(value) => return Ok(value),
                Err(error) => error,
            };
            // What this attempt did not meet belongs to a value that is no longer there.
            let attempt = self.attempt;
            self.choices.retain(|_, choice| choice.attempt == attempt);
            self.attempt += 1;
            if self.attempt > ATTEMPTS || !(self.learn(&error) || self.change()) {
                return Err(error);
            }
        }
    }

    /// What was decided in this attempt about what should be in some value.
    fn taken(&self) -> Vec<(Turning, usize)> {
        let met = self.choices.values().filter(|c| c.attempt == self.attempt);
        let chosen = met.filter_map(|choice| Some((choice.turns.clone()?, choice.n())));
        let listened = self
            .listened
            .iter()
            .filter(|((buffer, kind), _)| self.kind_of(buffer) == *kind)
            .map(|(_, turn)| turn.clone());
        chosen.chain(listened).collect()
    }

    /// The kind of the value in a buffer; an object where nothing else is possible.
    fn kind_of(&self, buffer: &str) -> usize {
        // An option around it was decided at the same path.
        let here = (buffer.to_owned(), 0)..=(buffer.to_owned(), usize::MAX);
        let mut choices = self.choices.range(here).map(|(_, choice)| choice);
        choices
            .find(|c| c.turns.as_ref().is_some_and(|turning| turning.texts > 0))
            .map_or(KINDS - 1, Choice::n)
    }

    /// An enum without a tag tries its variants one by one, and its error does not say what each
    /// one lacked. The variants reported it. Each round listens to another one.
    fn untagged(&mut self) -> Option<Wrong> {
        let mut heard = REPORTED.with_borrow_mut(std::mem::take);
        // The error of the enum itself is the last one, unless its owner says it in other words.
        let own = heard.iter().rposition(|wrong| {
            matches!(wrong, Wrong::Other(text) if text.contains("did not match any variant of untagged enum"))
        })?;
        heard.truncate(own);
        if heard.is_empty() {
            return None;
        }
        // To a text they say something else than to an object.
        let scope = self.buffer.clone().unwrap_or_default();
        let key = (scope.clone(), self.kind_of(&scope));
        let turns = &mut self.turns;
        let (_, n) = self.listened.entry(key).or_insert_with_key(|(_, kind)| {
            let at = (format!("{scope}/?{kind}"), 0, heard.len());
            let texts = 0;
            let n = turns.first(&at);
            (Turning { at, scope, texts }, n)
        });
        let n = *n % heard.len();
        heard.into_iter().nth(n)
    }

    /// Notes that the visitor reads `path` into a buffer; one inside another belongs to it.
    fn enter(&mut self, path: &str) {
        REPORTED.with_borrow_mut(Vec::clear);
        let inside = |buffer: &String| is_in(path, buffer);
        if !self.buffer.as_ref().is_some_and(inside) {
            self.buffer = Some(path.to_owned());
        }
        path.clone_into(&mut self.last);
    }

    /// Takes the next decision at `path`: a guess, the first possibility at first and others after
    /// failures.
    fn guess(&mut self, path: &str, of: usize) -> usize {
        self.choose(path, of, |_, _| (0, None))
    }

    /// Takes the next decision at `path`, one whose possibilities should all be in some value.
    fn turn(&mut self, path: &str, of: usize, scope: &str) -> usize {
        self.choose(path, of, |turns, number| {
            let turning = Turning {
                at: (path.to_owned(), number, of),
                scope: scope.to_owned(),
                texts: 0,
            };
            (turns.first(&turning.at), Some(turning))
        })
    }

    /// Takes the next decision at `path`: the kind of a value, and which text it is. The texts are
    /// the first possibilities, and the other kinds follow.
    fn kind(&mut self, path: &str) -> usize {
        // Two more than the kinds that take turns: nothing, and a broken number.
        self.choose(path, TEXTS.len() + KINDS + 1, |turns, number| {
            let turning = Turning {
                at: (path.to_owned(), number, KINDS),
                scope: path.to_owned(),
                texts: TEXTS.len(),
            };
            let kind = turns.first(&turning.at);
            let first = if kind == 0 { 0 } else { TEXTS.len() + kind - 1 };
            (first, Some(turning))
        })
    }

    fn choose(
        &mut self,
        path: &str,
        of: usize,
        first: impl FnOnce(&mut Turns, usize) -> (usize, Option<Turning>),
    ) -> usize {
        REPORTED.with_borrow_mut(Vec::clear);
        let met = self.met.entry(path.to_owned()).or_default();
        let key = (path.to_owned(), *met);
        *met += 1;
        self.made += 1;
        let (turns, age) = (&mut self.turns, self.made);
        let choice = self.choices.entry(key).or_insert_with_key(|(_, number)| {
            let (taken, turning) = first(turns, *number);
            Choice {
                taken,
                of,
                tried: 1,
                age,
                attempt: 0,
                turns: turning,
            }
        });
        choice.attempt = self.attempt;
        choice.taken
    }

    /// Changes the newest decision that still has an untried possibility.
    fn change(&mut self) -> bool {
        let mut newest: Vec<_> = self
            .choices
            .iter()
            .map(|(at, c)| (c.age, at.clone()))
            .collect();
        newest.sort_unstable();
        while let Some((_, at)) = newest.pop() {
            if let Some(choice) = self.choices.get_mut(&at)
                && choice.tried < choice.of
            {
                choice.tried += 1;
                choice.taken = (choice.taken + 1) % choice.of;
                return true;
            }
            self.choices.remove(&at);
        }
        false
    }

    /// Learns the name of a field or of the variants from an error in a buffer.
    fn learn(&mut self, error: &Wrong) -> bool {
        match error {
            Wrong::Duplicate => self.aliases.insert(self.last.clone()),
            Wrong::Missing(field) => {
                // The error does not say which object lacks it. Try the outer ones first, and take it
                // back once if that did not help: it would only be one more value to guess.
                if let Some((at, given)) = self.given.take()
                    && given == *field
                    && self.taken_back.insert(format!("{at}/{given}"))
                    && let Some(known) = self.fields.get_mut(&at)
                {
                    known.retain(|known| known != field);
                    self.given = Some((at, given));
                }
                let Some(buffer) = self.buffer.clone() else {
                    return false;
                };
                let mut objects: Vec<&String> = self
                    .objects
                    .iter()
                    .filter(|at| is_in(at, &buffer) && depth(at) < DEPTH)
                    .collect();
                objects.sort_by_key(|at| depth(at));
                let tried = self.given.take().map(|(at, _)| at);
                for at in objects.into_iter().filter(|at| Some(*at) != tried.as_ref()) {
                    let known = self.fields.entry(at.clone()).or_default();
                    if !known.iter().any(|f| f == field)
                        && !self.refused.contains(&format!("{at}/{field}"))
                    {
                        known.push((*field).to_owned());
                        self.given = Some((at.clone(), field));
                        return true;
                    }
                }
                false
            }
            Wrong::Unknown(field) => {
                // The outer object that got it first was the wrong one.
                let mut given: Vec<_> = self.fields.iter_mut().collect();
                given.sort_by_key(|(at, _)| depth(at));
                for (at, known) in given {
                    if self.objects.contains(at)
                        && let Some(found) = known.iter().position(|f| f == field)
                    {
                        known.remove(found);
                        return self.refused.insert(format!("{at}/{field}"));
                    }
                }
                false
            }
            Wrong::Variant(names) => {
                let newest = self.choices.iter().max_by_key(|(_, choice)| choice.age);
                let Some(((at, _), _)) = newest else {
                    return false;
                };
                let at = at.clone();
                // The choice among the texts becomes one among the names.
                self.choices.retain(|(other, _), _| *other != at);
                !names.is_empty() && self.names.insert(at, names).is_none()
            }
            // A name alone is not enough for this variant.
            Wrong::Other(text) if text.starts_with("invalid type: unit variant, expected ") => {
                let named = |at: &(String, usize)| self.names.contains_key(&at.0);
                let newest = self.choices.iter().filter(|(at, _)| named(at));
                let Some(((at, _), choice)) = newest.max_by_key(|(_, choice)| choice.age) else {
                    return false;
                };
                let name = self.names[at].get(choice.taken);
                name.is_some_and(|name| self.contents.insert(format!("{at}/{name}")))
            }
            Wrong::Other(_) => self.untagged().is_some_and(|wrong| self.learn(&wrong)),
        }
    }
}

thread_local! {
    /// The errors since the maker last gave a value, also those that an enum keeps to itself.
    static REPORTED: RefCell<Vec<Wrong>> = const { RefCell::new(Vec::new()) };
}

fn report(wrong: Wrong) -> Wrong {
    REPORTED.with_borrow_mut(|heard| heard.push(wrong.clone()));
    wrong
}

/// Why a made-up value is not a `T`.
#[derive(Debug, Clone)]
enum Wrong {
    Missing(&'static str),
    Unknown(String),
    Duplicate,
    Variant(&'static [&'static str]),
    Other(String),
}

impl fmt::Display for Wrong {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(field) => write!(f, "missing field `{field}`"),
            Self::Unknown(field) => write!(f, "unknown field `{field}`"),
            Self::Duplicate => f.write_str("a field with two names"),
            Self::Variant(names) => write!(f, "none of the variants {names:?} fits"),
            Self::Other(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for Wrong {}

impl de::Error for Wrong {
    fn custom<M: fmt::Display>(text: M) -> Self {
        report(Self::Other(text.to_string()))
    }
    fn missing_field(field: &'static str) -> Self {
        report(Self::Missing(field))
    }
    fn unknown_field(field: &str, _: &'static [&'static str]) -> Self {
        report(Self::Unknown(field.to_owned()))
    }
    fn duplicate_field(_: &'static str) -> Self {
        report(Self::Duplicate)
    }
    fn unknown_variant(_: &str, names: &'static [&'static str]) -> Self {
        report(Self::Variant(names))
    }
}

/// Makes up the value at `path`.
struct Maker<'p> {
    plan: &'p mut Plan,
    path: String,
    depth: usize,
    /// The types around this value.
    types: Vec<&'static str>,
    /// Whether it is inside a value of its own type. The outer one has had every variant.
    again: bool,
}

/// What the visitor says it wants, such as `struct Task` or `any valid JSON value`.
fn wanted<'de, V: Visitor<'de>>(visitor: &V) -> String {
    struct Wanted<'v, V>(&'v V);
    impl<'de, V: Visitor<'de>> fmt::Display for Wanted<'_, V> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            self.0.expecting(f)
        }
    }
    Wanted(visitor).to_string()
}

impl Maker<'_> {
    fn inner<T>(&mut self, name: &str) -> Maker<'_> {
        let ty = std::any::type_name::<T>();
        // Everything in one of serde's buffers has the type of the buffer.
        let again = self.types.contains(&ty) && !ty.contains("private");
        let mut types = self.types.clone();
        types.push(ty);
        Maker {
            path: format!("{}/{name}", self.path),
            depth: self.depth + 1,
            again: self.again || again,
            types,
            plan: self.plan,
        }
    }

    /// One of `of` possibilities that should all be in some value.
    fn turn(&mut self, of: usize) -> usize {
        if self.again {
            self.plan.guess(&self.path, of)
        } else {
            self.plan.turn(&self.path, of, &self.path)
        }
    }

    /// Whether to give what may be left out; never deep inside a type that contains itself.
    fn some(&mut self) -> bool {
        self.depth < DEPTH && self.turn(2) == 1
    }

    fn text<'de, V: Visitor<'de>>(mut self, visitor: V) -> Result<V::Value, Wrong> {
        self.plan.last.clone_from(&self.path);
        match self.name() {
            Some(name) => visitor.visit_str(name),
            None => visitor.visit_str(TEXTS[self.plan.guess(&self.path, TEXTS.len())]),
        }
    }

    /// A name of a variant, where an error has listed them.
    fn name(&mut self) -> Option<&'static str> {
        let names = self.plan.names.get(&self.path).copied()?;
        // The variant decides about the fields beside its name.
        let object = self.path.rsplit_once('/').map_or("", |(object, _)| object);
        Some(names[self.plan.turn(&self.path, names.len(), object)])
    }

    /// An object whose fields the errors tell. What may be left out is left out: no error tells it.
    fn learned<'de, V: Visitor<'de>>(mut self, visitor: V) -> Result<V::Value, Wrong> {
        self.plan.enter(&self.path);
        self.plan.objects.insert(self.path.clone());
        let fields = self
            .plan
            .fields
            .entry(self.path.clone())
            .or_default()
            .clone();
        visitor.visit_map(Entries {
            names: fields.into_iter(),
            maker: &mut self,
            name: None,
        })
    }
}

macro_rules! numbers {
    ($($method:ident $visit:ident [$($n:expr),+];)*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Wrong> {
            self.plan.last.clone_from(&self.path);
            let numbers = [$($n),+];
            visitor.$visit(numbers[self.plan.guess(&self.path, numbers.len())])
        }
    )*};
}

impl<'de> Deserializer<'de> for Maker<'_> {
    type Error = Wrong;

    numbers! {
        deserialize_i8 visit_i8 [1, 0];
        deserialize_i16 visit_i16 [1, 0];
        deserialize_i32 visit_i32 [1, 0, 2026];
        deserialize_i64 visit_i64 [1, 0, 2026];
        deserialize_i128 visit_i128 [1, 0];
        deserialize_u8 visit_u8 [1, 0, 50];
        deserialize_u16 visit_u16 [1, 0, 443];
        deserialize_u32 visit_u32 [1, 0, 2026];
        deserialize_u64 visit_u64 [1, 0, 2026];
        deserialize_u128 visit_u128 [1, 0];
        deserialize_f32 visit_f32 [0.5, 1.0];
        deserialize_f64 visit_f64 [0.5, 1.0];
    }

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Wrong> {
        let wanted = wanted(&visitor);
        if wanted.starts_with("internally tagged enum") {
            return self.learned(visitor);
        }
        if wanted == "any valid JSON value" {
            let json = [json!({"a": 1}), json!("a"), json!(null), json!([true])];
            let taken = self.plan.guess(&self.path, json.len());
            return json[taken]
                .clone()
                .deserialize_any(visitor)
                .map_err(|e| Wrong::Other(e.to_string()));
        }
        self.plan.enter(&self.path);
        let mut maker = self;
        if let Some(name) = maker.name() {
            maker.plan.last.clone_from(&maker.path);
            if !maker
                .plan
                .contents
                .contains(&format!("{}/{name}", maker.path))
            {
                return visitor.visit_str(name);
            }
            return visitor.visit_map(Entries {
                names: std::iter::once(name.to_owned()),
                maker: &mut maker,
                name: None,
            });
        }
        let taken = maker.plan.kind(&maker.path);
        match taken.checked_sub(TEXTS.len()) {
            None => visitor.visit_str(TEXTS[taken]),
            Some(0) => visitor.visit_u64(1),
            Some(1) => visitor.visit_bool(true),
            Some(2) => {
                // Not a list in a list in a list: the maker would try them all.
                let left = usize::from(!maker.path.ends_with("/0") && maker.some());
                visitor.visit_seq(Items {
                    left,
                    maker: &mut maker,
                })
            }
            Some(3) => maker.learned(visitor),
            Some(4) => visitor.visit_unit(),
            Some(_) => visitor.visit_f64(0.5),
        }
    }

    fn deserialize_bool<V: Visitor<'de>>(mut self, visitor: V) -> Result<V::Value, Wrong> {
        visitor.visit_bool(self.turn(2) == 1)
    }

    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Wrong> {
        visitor.visit_char('a')
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Wrong> {
        self.text(visitor)
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Wrong> {
        self.text(visitor)
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Wrong> {
        self.text(visitor)
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Wrong> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Wrong> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(mut self, visitor: V) -> Result<V::Value, Wrong> {
        if self.some() {
            visitor.visit_some(self)
        } else {
            visitor.visit_none()
        }
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Wrong> {
        visitor.visit_unit()
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Wrong> {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, Wrong> {
        visitor.visit_unit()
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, Wrong> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(mut self, visitor: V) -> Result<V::Value, Wrong> {
        let left = usize::from(self.some());
        visitor.visit_seq(Items {
            left,
            maker: &mut self,
        })
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        mut self,
        left: usize,
        visitor: V,
    ) -> Result<V::Value, Wrong> {
        visitor.visit_seq(Items {
            left,
            maker: &mut self,
        })
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Wrong> {
        self.deserialize_tuple(len, visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(mut self, visitor: V) -> Result<V::Value, Wrong> {
        // A struct with a flattened field reads itself as a map.
        if wanted(&visitor).starts_with("struct ") {
            return self.learned(visitor);
        }
        let key = self.some().then(String::new);
        visitor.visit_map(Entries {
            names: key.into_iter(),
            maker: &mut self,
            name: None,
        })
    }

    fn deserialize_struct<V: Visitor<'de>>(
        mut self,
        _: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Wrong> {
        visitor.visit_map(Entries {
            names: fields.iter().map(|f| (*f).to_owned()),
            maker: &mut self,
            name: None,
        })
    }

    fn deserialize_enum<V: Visitor<'de>>(
        mut self,
        _: &'static str,
        names: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Wrong> {
        if names.is_empty() {
            return Err(Wrong::Other("an enum without variants".to_owned()));
        }
        if self.depth > 2 * DEPTH {
            return Err(Wrong::Other("a value without an end".to_owned()));
        }
        let name = names[self.turn(names.len())];
        visitor.visit_enum(Variant { name, maker: self })
    }
}

struct Items<'m, 'p> {
    left: usize,
    maker: &'m mut Maker<'p>,
}

impl<'de> SeqAccess<'de> for Items<'_, '_> {
    type Error = Wrong;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Wrong> {
        if self.left == 0 {
            return Ok(None);
        }
        self.left -= 1;
        let name = self.left.to_string();
        seed.deserialize(self.maker.inner::<T::Value>(&name))
            .map(Some)
    }
}

/// The entries of an object. A name that is empty is made up (the key of a map).
struct Entries<'m, 'p, I> {
    names: I,
    maker: &'m mut Maker<'p>,
    name: Option<String>,
}

impl<'de, I: Iterator<Item = String>> MapAccess<'de> for Entries<'_, '_, I> {
    type Error = Wrong;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Wrong> {
        for name in self.names.by_ref() {
            let path = format!("{}/{name}", self.maker.path);
            if self.maker.plan.aliases.contains(&path) {
                continue;
            }
            self.maker.plan.last = path;
            self.name = Some(name.clone());
            return if name.is_empty() {
                seed.deserialize(self.maker.inner::<K::Value>("key"))
            } else {
                seed.deserialize(name.into_deserializer())
            }
            .map(Some);
        }
        Ok(None)
    }

    fn next_value_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<T::Value, Wrong> {
        let name = self.name.take().unwrap_or_default();
        seed.deserialize(self.maker.inner::<T::Value>(&name))
    }
}

struct Variant<'p> {
    name: &'static str,
    maker: Maker<'p>,
}

impl<'de, 'p> EnumAccess<'de> for Variant<'p> {
    type Error = Wrong;
    type Variant = Maker<'p>;

    fn variant_seed<S: DeserializeSeed<'de>>(
        mut self,
        seed: S,
    ) -> Result<(S::Value, Maker<'p>), Wrong> {
        let name = seed.deserialize(self.name.into_deserializer())?;
        self.maker.path = format!("{}/{}", self.maker.path, self.name);
        self.maker.depth += 1;
        Ok((name, self.maker))
    }
}

impl<'de> VariantAccess<'de> for Maker<'_> {
    type Error = Wrong;

    fn unit_variant(self) -> Result<(), Wrong> {
        Ok(())
    }

    fn newtype_variant_seed<S: DeserializeSeed<'de>>(self, seed: S) -> Result<S::Value, Wrong> {
        seed.deserialize(self)
    }

    fn tuple_variant<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, Wrong> {
        self.deserialize_tuple(len, visitor)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Wrong> {
        self.deserialize_struct("", fields, visitor)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Serialize};
    use serde_json::Value;

    use super::{check, samples};
    use crate::refs::{HumanKey, Ref};
    use crate::{Ctx, Date, ErrorCode, FieldError, Timestamp};

    #[derive(Debug, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Task {
        id: uuid::Uuid,
        key: HumanKey,
        source: Option<Ref>,
        due: Option<Date>,
        updated_at: Timestamp,
        status: Status,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        labels: Vec<String>,
        custom: Value,
        parts: Vec<Task>,
    }

    #[derive(Debug, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Status {
        Open,
        Blocked { by: HumanKey },
        Done(Timestamp),
    }

    #[derive(Debug, Serialize, Deserialize)]
    #[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
    enum Edit {
        Rename { title: String, at: Timestamp },
        Move { to: Place, before: Option<Place> },
        Clear,
    }

    #[derive(Debug, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Place {
        page: u32,
        status: Status,
    }

    #[derive(Debug, Serialize, Deserialize)]
    #[serde(untagged)]
    enum Range {
        Between { from: Timestamp, to: Timestamp },
        Days(Vec<Date>),
        Last { last: Status },
    }

    #[derive(Debug, Serialize, Deserialize)]
    struct Named<'a> {
        name: std::borrow::Cow<'a, str>,
    }

    #[derive(Debug, Serialize, Deserialize)]
    struct Page {
        #[serde(flatten)]
        place: Place,
        counts: BTreeMap<String, u64>,
    }

    #[derive(Debug, Clone, PartialEq, thiserror::Error, Serialize, Deserialize)]
    #[serde(tag = "error", content = "of", rename_all = "snake_case")]
    enum TaskError {
        #[error("not found")]
        NotFound,
        #[error("invalid")]
        Invalid(Vec<FieldError>),
        #[error("refused")]
        Refused(ErrorCode),
    }

    /// The test that this writes runs with the others here.
    #[crate::contract]
    #[allow(dead_code)]
    trait Tasks: Send + Sync {
        fn list(&self, cx: &Ctx, labels: &[&str], page: Option<&Place>) -> Result<Page, TaskError>;
        fn edit(&self, cx: &Ctx, task: &str, edits: Vec<Edit>) -> Result<Task, TaskError>;
        fn touch(&self, cx: &Ctx);
        fn find(&self, #[sent_as(String)] place: &std::path::Path) -> Option<Place>;
        #[in_process = "works in the caller's transaction"]
        fn sort(&self, tx: &mut (dyn std::any::Any + Send), tasks: &mut Vec<Task>);
        fn at(&self, range: &Range) -> Range;
        fn each(&self, place: Named<'_>, #[in_process = "a function"] show: &dyn Fn()) -> Status;
        #[in_process = "a function"]
        fn watch(&self, on_change: &dyn Fn());
    }

    #[test]
    fn every_variant_gets_a_value() {
        let edits = samples::<Edit>().unwrap();
        assert!(edits.iter().any(|e| matches!(e, Edit::Rename { .. })));
        assert!(edits.iter().any(|e| matches!(e, Edit::Move { .. })));
        assert!(edits.iter().any(|e| matches!(e, Edit::Clear)));
        let ranges = samples::<Range>().unwrap();
        assert!(ranges.iter().any(|r| matches!(r, Range::Between { .. })));
        assert!(
            ranges
                .iter()
                .any(|r| matches!(r, Range::Days(days) if !days.is_empty()))
        );
        assert!(ranges.iter().any(|r| matches!(r, Range::Last { .. })));
        let tasks = samples::<Task>().unwrap();
        assert!(
            tasks
                .iter()
                .any(|t| matches!(t.status, Status::Blocked { .. }))
        );
        assert!(tasks.iter().any(|t| t.due.is_some() && !t.parts.is_empty()));
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Level {
        Low,
        Middle,
        High,
        Top,
    }

    // As many as two divides: it takes turns with the option around it.
    const LEVELS: [Level; 4] = [Level::Low, Level::Middle, Level::High, Level::Top];

    #[test]
    fn every_variant_gets_a_value_behind_an_option_and_in_a_list() {
        let made = samples::<Option<Level>>().unwrap();
        assert!(made.contains(&None));
        for level in LEVELS {
            assert!(made.contains(&Some(level)), "{level:?}: {made:?}");
        }

        let made = samples::<Vec<Level>>().unwrap();
        assert!(made.contains(&Vec::new()));
        for level in LEVELS {
            assert!(made.contains(&vec![level]), "{level:?}: {made:?}");
        }

        /// The same deeper, next to others that take the same turns.
        #[derive(Debug, Deserialize)]
        struct Filter {
            levels: Option<Vec<Option<Level>>>,
            by_level: Option<BTreeMap<Level, Option<bool>>>,
            edit: Option<Edit>,
            range: Option<Range>,
        }
        let made = samples::<Filter>().unwrap();
        for level in LEVELS {
            let listed = Some(vec![Some(level)]);
            assert!(made.iter().any(|f| f.levels == listed), "{level:?}");
            for on in [None, Some(false), Some(true)] {
                let mapped = |f: &Filter| f.by_level.as_ref()?.values().next().copied();
                assert!(made.iter().any(|f| mapped(f) == Some(on)), "{on:?}");
            }
            let key = |f: &Filter| f.by_level.as_ref()?.keys().next().copied();
            assert!(made.iter().any(|f| key(f) == Some(level)), "{level:?}");
        }
        for (name, is) in [
            ("no list", |f| f.levels.is_none()),
            ("an empty list", |f| f.levels == Some(Vec::new())),
            ("a list of nothing", |f| f.levels == Some(vec![None])),
            ("no edit", |f| f.edit.is_none()),
            ("rename", |f| matches!(f.edit, Some(Edit::Rename { .. }))),
            ("move", |f| {
                matches!(f.edit, Some(Edit::Move { before: None, .. }))
            }),
            (
                "move to a blocked place",
                |f| matches!(&f.edit, Some(Edit::Move { to, .. }) if matches!(to.status, Status::Blocked { .. })),
            ),
            ("clear", |f| matches!(f.edit, Some(Edit::Clear))),
            ("between", |f| {
                matches!(f.range, Some(Range::Between { .. }))
            }),
            ("days", |f| matches!(f.range, Some(Range::Days(_)))),
            ("last", |f| matches!(f.range, Some(Range::Last { .. }))),
        ] as [(&str, fn(&Filter) -> bool); 11]
        {
            assert!(made.iter().any(is), "{name}: {made:#?}");
        }
    }

    fn refused<T: Serialize + serde::de::DeserializeOwned>() -> String {
        failure(|| check::<T>("Tasks::list"))
    }

    fn failure(checks: impl FnOnce() + std::panic::UnwindSafe) -> String {
        let failed = std::panic::catch_unwind(checks).unwrap_err();
        failed.downcast_ref::<String>().cloned().unwrap_or_default()
    }

    #[test]
    fn a_type_that_cannot_take_a_field_of_a_newer_version_is_found() {
        /// Refuses it in its own words.
        #[derive(Clone, Serialize, Deserialize)]
        #[serde(try_from = "BTreeMap<String, Value>", into = "BTreeMap<String, u32>")]
        struct Point {
            x: u32,
        }
        impl TryFrom<BTreeMap<String, Value>> for Point {
            type Error = String;
            fn try_from(fields: BTreeMap<String, Value>) -> Result<Self, String> {
                let x = fields.get("x").and_then(Value::as_u64);
                match x.and_then(|x| u32::try_from(x).ok()) {
                    Some(x) if fields.len() == 1 => Ok(Self { x }),
                    _ => Err("a point has x and nothing else".to_owned()),
                }
            }
        }
        impl From<Point> for BTreeMap<String, u32> {
            fn from(point: Point) -> Self {
                Self::from([("x".to_owned(), point.x)])
            }
        }
        /// Takes it for something else.
        #[derive(Clone, Serialize, Deserialize)]
        #[serde(from = "BTreeMap<String, Value>", into = "BTreeMap<String, Value>")]
        struct Last(Option<(String, Value)>);
        impl From<BTreeMap<String, Value>> for Last {
            fn from(mut fields: BTreeMap<String, Value>) -> Self {
                Self(fields.pop_last())
            }
        }
        impl From<Last> for BTreeMap<String, Value> {
            fn from(last: Last) -> Self {
                last.0.into_iter().collect()
            }
        }
        let text = failure(|| super::check_all("Tasks::list", vec![Point { x: 1 }]));
        assert!(
            text.contains("Point refuses a field of a newer version")
                && text.contains("nothing else"),
            "{text}"
        );
        let text = refused::<Last>();
        assert!(text.contains("Last changes when a newer version"), "{text}");
    }

    #[test]
    fn a_map_and_a_variant_have_names_and_no_fields() {
        #[derive(Serialize, Deserialize)]
        #[serde(untagged)]
        enum Named {
            Text(String),
            Places(BTreeMap<uuid::Uuid, Place>),
        }
        check::<BTreeMap<uuid::Uuid, Place>>("a map with keys of a form");
        check::<BTreeMap<Level, Vec<Status>>>("a map with the names of an enum");
        check::<Vec<Named>>("a map in a buffer");
        check::<Option<Status>>("a variant with fields");
        check::<BTreeMap<String, BTreeMap<String, Status>>>("a map of maps");
    }

    #[test]
    fn a_type_that_loses_something_on_the_way_is_found() {
        /// Left out when it is empty, but wanted by the reader.
        #[derive(Serialize, Deserialize)]
        struct Holey {
            #[serde(skip_serializing_if = "Vec::is_empty")]
            labels: Vec<String>,
        }
        /// Written with one name and read with another one.
        #[derive(Serialize, Deserialize)]
        struct Renamed {
            #[serde(rename(serialize = "title"))]
            name: Option<String>,
        }
        let text = refused::<Holey>();
        assert!(text.contains("Holey does not read back"), "{text}");
        assert!(text.starts_with("Tasks::list: "), "{text}");
        let text = refused::<Renamed>();
        assert!(text.contains("Renamed changes on the way"), "{text}");
    }

    #[test]
    fn a_type_without_a_value_is_an_error_too() {
        #[derive(Serialize)]
        struct Never;
        impl<'de> Deserialize<'de> for Never {
            fn deserialize<D: serde::Deserializer<'de>>(_: D) -> Result<Self, D::Error> {
                Err(serde::de::Error::custom("never"))
            }
        }
        let text = refused::<Never>();
        assert!(
            text.contains("no value of") && text.contains("never"),
            "{text}"
        );
    }
}
