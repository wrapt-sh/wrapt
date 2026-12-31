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
use serde_json::{Value, json};

/// Texts to try where a text is wanted: a plain one, then one for each grammar of the contracts.
const TEXTS: &[&str] = &[
    "a",
    "01980000-0000-7000-8000-000000000001",
    "2026-12-31T10:00:00Z",
    "2026-12-31",
    "T-1",
    "L-1/run-1",
    "1.5",
    "7",
    "tasks",
    "tasks:read",
    "tasks.task.created",
    "maya@wrapt.example",
    "@maya",
    "https://wrapt.example/a",
    "wrapt.example",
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
/// object. Each round starts with another one.
const KINDS: usize = 5;

/// How deep a value may be. Below that, what may be left out is left out.
const DEPTH: usize = 8;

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
        for object in 0.. {
            let mut newer = sent.clone();
            if !with_new_field(&mut newer, &mut { object }) {
                break;
            }
            // In a map the new field is one more entry, which a value may or may not fit.
            match crate::wire::from_value::<T>(newer.clone()) {
                Err(e) if e.to_string().starts_with("unknown field") => {
                    panic!("{place}: {name} refuses a field of a newer version: {e}\n{newer}")
                }
                _ => {}
            }
        }
    }
}

fn same<T: Serialize>(sent: &Value, read: Result<T, serde_json::Error>, place: &str) {
    let name = std::any::type_name::<T>();
    let read = read.unwrap_or_else(|e| panic!("{place}: {name} does not read back: {e}\n{sent}"));
    let again = serde_json::to_value(&read).unwrap_or_default();
    assert!(
        again == *sent,
        "{place}: {name} changes on the way:\n{sent}\n{again}"
    );
}

/// Adds a field to the object number `at`; false when there are fewer objects.
fn with_new_field(value: &mut Value, at: &mut usize) -> bool {
    match value {
        Value::Array(items) => items.iter_mut().any(|v| with_new_field(v, at)),
        Value::Object(map) => {
            if *at == 0 {
                map.insert("field_of_a_newer_version".to_owned(), json!({"a": 1}));
                return true;
            }
            *at -= 1;
            map.values_mut().any(|v| with_new_field(v, at))
        }
        _ => false,
    }
}

/// Some values of `T`: with and without what is optional, and with every variant of its enums.
///
/// # Errors
/// The maker cannot make a `T`.
pub fn samples<T: DeserializeOwned>() -> Result<Vec<T>, String> {
    let mut out = Vec::new();
    let mut round = 0;
    let mut rounds = 4;
    while round < rounds {
        let mut plan = Plan::new(round);
        let made = plan.make::<T>();
        rounds = rounds.max((2 * plan.widest).min(120));
        round += 1;
        match made {
            Ok(sample) => out.push(sample),
            // A variant that nobody can make must not hide that the others are fine.
            Err(e) if out.is_empty() && round == rounds => return Err(e.to_string()),
            Err(_) => {}
        }
    }
    Ok(out)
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
}

/// What the maker decided and learned so far. The same decisions make the same value, so after a
/// failure it changes the newest one and starts again.
struct Plan {
    round: usize,
    attempt: usize,
    /// The decisions, by the path of the value and their number there.
    choices: BTreeMap<(String, usize), Choice>,
    /// How many decisions this attempt met at a path.
    met: BTreeMap<String, usize>,
    made: usize,
    widest: usize,
    /// The fields of an object whose names only the errors tell, by the path of the object.
    fields: BTreeMap<String, Vec<String>>,
    /// The fields that an object does not have, as the path of the field.
    refused: BTreeSet<String>,
    /// Where the value of this attempt has such an object.
    objects: BTreeSet<String>,
    /// The names to choose from at a path, once an error has listed them.
    names: BTreeMap<String, &'static [&'static str]>,
    /// Other names of a field that is there already.
    aliases: BTreeSet<String>,
    /// Where the maker last filled a buffer, and the last path it gave a value for.
    buffer: Option<String>,
    last: String,
}

impl Plan {
    fn new(round: usize) -> Self {
        Self {
            round,
            attempt: 0,
            choices: BTreeMap::new(),
            met: BTreeMap::new(),
            made: 0,
            widest: 0,
            fields: BTreeMap::new(),
            refused: BTreeSet::new(),
            objects: BTreeSet::new(),
            names: BTreeMap::new(),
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

    /// An enum without a tag tries its variants one by one, and its error does not say what each
    /// one lacked. The variants reported it. Of the rounds that start with an object, each listens
    /// to another variant.
    fn untagged(&mut self) -> Option<Wrong> {
        let mut heard = REPORTED.with_borrow_mut(std::mem::take);
        // The last one is the error of the enum itself.
        heard.pop();
        self.widest = self.widest.max((KINDS * heard.len()).div_ceil(2));
        let turn = (self.round / KINDS).checked_rem(heard.len())?;
        heard.into_iter().nth(turn)
    }

    /// Notes that the visitor reads `path` into a buffer; one inside another belongs to it.
    fn enter(&mut self, path: &str) {
        REPORTED.with_borrow_mut(Vec::clear);
        let inside = |buffer: &String| path.starts_with(buffer.as_str());
        if !self.buffer.as_ref().is_some_and(inside) {
            self.buffer = Some(path.to_owned());
        }
        path.clone_into(&mut self.last);
    }

    /// Takes the next decision at `path`: `first` at first, others after failures.
    fn choose(&mut self, path: &str, of: usize, first: usize) -> usize {
        REPORTED.with_borrow_mut(Vec::clear);
        let met = self.met.entry(path.to_owned()).or_default();
        let key = (path.to_owned(), *met);
        *met += 1;
        self.made += 1;
        let new = Choice {
            taken: first % of,
            of,
            tried: 1,
            age: self.made,
            attempt: 0,
        };
        let choice = self.choices.entry(key).or_insert(new);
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
                // The error does not say which object lacks it. Try the outer ones first.
                let Some(buffer) = self.buffer.clone() else {
                    return false;
                };
                let mut objects: Vec<&String> = self
                    .objects
                    .iter()
                    .filter(|at| at.starts_with(&buffer) && depth(at) < DEPTH)
                    .collect();
                objects.sort_by_key(|at| depth(at));
                for at in objects {
                    let known = self.fields.entry(at.clone()).or_default();
                    if !known.iter().any(|f| f == field)
                        && !self.refused.contains(&format!("{at}/{field}"))
                    {
                        known.push((*field).to_owned());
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
                self.widest = self.widest.max(names.len());
                let newest = self.choices.iter().max_by_key(|(_, choice)| choice.age);
                let Some(((at, _), _)) = newest else {
                    return false;
                };
                let at = at.clone();
                // The choice among the texts becomes one among the names.
                self.choices.retain(|(other, _), _| *other != at);
                !names.is_empty() && self.names.insert(at, names).is_none()
            }
            Wrong::Other(text) if text.contains("did not match any variant of untagged enum") => {
                self.untagged().is_some_and(|wrong| self.learn(&wrong))
            }
            Wrong::Other(_) => false,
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
    fn inner(&mut self, name: &str) -> Maker<'_> {
        Maker {
            path: format!("{}/{name}", self.path),
            depth: self.depth + 1,
            plan: self.plan,
        }
    }

    /// Whether to give what may be left out; never deep inside a type that contains itself.
    fn some(&mut self) -> bool {
        let round = self.plan.round;
        self.depth < DEPTH && self.plan.choose(&self.path, 2, round) == 1
    }

    fn text<'de, V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Wrong> {
        self.plan.last.clone_from(&self.path);
        if let Some(names) = self.plan.names.get(&self.path).copied() {
            let round = self.plan.round;
            return visitor.visit_str(names[self.plan.choose(&self.path, names.len(), round)]);
        }
        visitor.visit_str(TEXTS[self.plan.choose(&self.path, TEXTS.len(), 0)])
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
            visitor.$visit(numbers[self.plan.choose(&self.path, numbers.len(), 0)])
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
            let taken = self.plan.choose(&self.path, json.len(), 0);
            return json[taken]
                .clone()
                .deserialize_any(visitor)
                .map_err(|e| Wrong::Other(e.to_string()));
        }
        self.plan.enter(&self.path);
        if self.plan.names.contains_key(&self.path) {
            return self.text(visitor);
        }
        self.plan.widest = self.plan.widest.max(KINDS);
        let round = self.plan.round;
        match self.plan.choose(&self.path, TEXTS.len() + 6, round % KINDS) {
            0 => visitor.visit_str(TEXTS[0]),
            1 => visitor.visit_u64(1),
            2 => visitor.visit_bool(true),
            3 => {
                let mut maker = self;
                // Not a list in a list in a list: the maker would try them all.
                let left = usize::from(!maker.path.ends_with("/0") && maker.some());
                visitor.visit_seq(Items {
                    left,
                    maker: &mut maker,
                })
            }
            4 => self.learned(visitor),
            5 => visitor.visit_unit(),
            6 => visitor.visit_f64(0.5),
            n => visitor.visit_str(TEXTS[n - 6]),
        }
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Wrong> {
        let round = self.plan.round;
        visitor.visit_bool(self.plan.choose(&self.path, 2, round) == 1)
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
        self,
        _: &'static str,
        names: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Wrong> {
        if names.is_empty() {
            return Err(Wrong::Other("an enum without variants".to_owned()));
        }
        self.plan.widest = self.plan.widest.max(names.len());
        let round = self.plan.round;
        let name = names[self.plan.choose(&self.path, names.len(), round)];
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
        seed.deserialize(self.maker.inner(&name)).map(Some)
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
                seed.deserialize(self.maker.inner("key"))
            } else {
                seed.deserialize(name.into_deserializer())
            }
            .map(Some);
        }
        Ok(None)
    }

    fn next_value_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<T::Value, Wrong> {
        let name = self.name.take().unwrap_or_default();
        seed.deserialize(self.maker.inner(&name))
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

    fn refused<T: Serialize + serde::de::DeserializeOwned>() -> String {
        let failed = std::panic::catch_unwind(|| check::<T>("Tasks::list")).unwrap_err();
        failed.downcast_ref::<String>().cloned().unwrap_or_default()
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
