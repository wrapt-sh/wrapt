//! Reads the JSON that another program of Wrapt sent: a plugin, or the server for a plugin.
//!
//! The two programs may have different versions, and a newer one sends fields that an older one
//! does not know. The contract types refuse unknown fields (`serde(deny_unknown_fields)`), because
//! the public API must tell people about a misspelled field, and its OpenAPI document says so.
//! [`from_slice`] and [`from_value`] read the same types and leave out the fields they do not know.
//! There is one set of types, and the strictness belongs to the way of reading.
//!
//! Only names of struct fields are treated this way. An unknown variant of an enum, a missing
//! field or a wrong type is an error, as everywhere.
//!
//! An enum without a tag (`serde(untagged)`) tries its variants one by one. A field is left out only
//! when none of the variants that refuse unknown fields knows it, so that the reader does not take
//! the fields of one variant away to make another one fit. All struct variants of such an enum
//! should refuse unknown fields, or none.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Mutex, PoisonError};

use serde::Deserialize;
use serde::de::{
    self, DeserializeOwned, DeserializeSeed, Deserializer, EnumAccess, IgnoredAny,
    IntoDeserializer, MapAccess, SeqAccess, VariantAccess, Visitor,
};
use serde_json::error::Category;
use serde_json::{Map, Value};

/// Reads one JSON value from `bytes`, leaving out unknown fields.
///
/// # Errors
/// `bytes` is not JSON, or not a `T`.
pub fn from_slice<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, serde_json::Error> {
    // Through `Value`: what a type buffers before it knows its shape is looked at again below.
    from_value(serde_json::from_slice(bytes)?)
}

/// Reads a `T` from `value`, leaving out unknown fields.
///
/// # Errors
/// `value` is not a `T`.
pub fn from_value<T: DeserializeOwned>(mut value: Value) -> Result<T, serde_json::Error> {
    let mut known = BTreeSet::new();
    loop {
        // An enum with a tag inside, an untagged one and a flattened field read their JSON into a
        // buffer first, and a strict struct in there meets the buffer, not [`Tolerant`].
        match read(&value) {
            Ok(read) => return Ok(read),
            Err(_) if drop_unknown::<T>(&mut value, &mut known) => {}
            Err(error) => return Err(de::Error::custom(error)),
        }
    }
}

/// Why a message of another program could not be read, for a log. The error's own text quotes the
/// message, which may name people.
#[must_use]
pub fn why_unread(error: &serde_json::Error) -> String {
    let why = match error.classify() {
        Category::Io => "it did not arrive",
        Category::Syntax => "it is not JSON",
        Category::Data => "it is not of the expected form",
        Category::Eof => "it ends too early",
    };
    match error.line() {
        0 => why.to_owned(),
        line => format!("{why}, line {line}, column {}", error.column()),
    }
}

fn read<T: DeserializeOwned>(value: &Value) -> Result<T, Unread> {
    REFUSED.with_borrow_mut(Vec::clear);
    T::deserialize(Tolerant(value))
}

/// A code in an error, such as `not_enabled`: a constant of the program that made the error.
///
/// `#[serde(deserialize_with = "wrapt_core::wire::code")]` reads it from another program. (The
/// alias has a second use: serde would borrow a field that is spelled `&'static str`.)
pub type Code = &'static str;

/// How many different codes other programs may send, and how long one may be. The codes stay in
/// memory, and a broken program must not fill it.
const CODES: usize = 4096;
const CODE_BYTES: usize = 200;

/// Reads a [`Code`]. Each different one is kept until the program ends.
///
/// # Errors
/// It is not a text, it is longer than 200 bytes, or there are already 4096 others.
pub fn code<'de, D: Deserializer<'de>>(d: D) -> Result<Code, D::Error> {
    static KNOWN: Mutex<BTreeSet<Code>> = Mutex::new(BTreeSet::new());
    let text = String::deserialize(d)?;
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(code) = known.get(text.as_str()) {
        return Ok(code);
    }
    if text.len() > CODE_BYTES || known.len() >= CODES {
        return Err(de::Error::custom("not a code"));
    }
    let code: Code = Box::leak(text.into_boxed_str());
    known.insert(code);
    Ok(code)
}

/// A name that a struct or an enum refused.
#[derive(Debug)]
struct Refused {
    name: String,
    /// The names it knows. A struct with a flattened field does not tell them.
    known: &'static [&'static str],
    /// Whether it is an enum that refused the name of a variant.
    variant: bool,
}

thread_local! {
    /// What was refused since the reader last filled a buffer. An untagged enum keeps the errors of
    /// its variants to itself, so they are noted when they are made.
    static REFUSED: RefCell<Vec<Refused>> = const { RefCell::new(Vec::new()) };
}

/// Why a value cannot be read.
#[derive(Debug)]
struct Unread(String);

impl Unread {
    fn refused(name: &str, known: &'static [&'static str], variant: bool) {
        let name = name.to_owned();
        REFUSED.with_borrow_mut(|refused| {
            refused.push(Refused {
                name,
                known,
                variant,
            });
        });
    }
}

impl fmt::Display for Unread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unread {}

impl de::Error for Unread {
    fn custom<M: fmt::Display>(text: M) -> Self {
        let text = text.to_string();
        // The words of a struct with a flattened field.
        if let Some((name, _)) = text
            .strip_prefix("unknown field `")
            .and_then(|rest| rest.split_once('`'))
        {
            Self::refused(name, &[], false);
        }
        Self(text)
    }

    fn unknown_field(field: &str, expected: &'static [&'static str]) -> Self {
        Self::refused(field, expected, false);
        Self(format!("unknown field `{field}`"))
    }

    fn unknown_variant(variant: &str, expected: &'static [&'static str]) -> Self {
        Self::refused(variant, expected, true);
        Self(format!(
            "unknown variant `{variant}`, expected one of {expected:?}"
        ))
    }
}

/// The error of what is wrapped as one of ours. (The other way it is `de::Error::custom`.)
fn unread(error: impl fmt::Display) -> Unread {
    Unread(error.to_string())
}

/// Takes a field out of `value` that nobody who read it knows, after [`read`] has failed. Returns
/// whether there was one.
///
/// Which structs read an object only the errors tell. Each one refuses the first field it does not
/// know, and names those it knows. So a refused name is asked about in every object that has it,
/// with a mark that no struct knows and as the first field of the object: all structs that read
/// the object report the mark. The objects are asked in the order in which they are read. A
/// variant that did not come as far as an object was stopped by a field further up, and that one
/// is asked about first.
///
/// `known` has the answers that a field is known in the object of this number.
fn drop_unknown<T: DeserializeOwned>(
    value: &mut Value,
    known: &mut BTreeSet<(usize, String)>,
) -> bool {
    let refused: BTreeSet<String> = REFUSED.with_borrow_mut(|refused| {
        let fields = refused.drain(..).filter(|r| !r.variant);
        fields.map(|r| r.name).collect()
    });
    if refused.is_empty() {
        return false;
    }
    for place in 0.. {
        let Some(object) = object(value, &mut { place }) else {
            return false;
        };
        let here: Vec<&String> = refused
            .iter()
            .filter(|name| object.contains_key(*name))
            .collect();
        for name in here {
            if known.contains(&(place, name.clone())) {
                continue;
            }
            if is_unknown::<T>(value, place, name) {
                if let Some(object) = self::object(value, &mut { place }) {
                    object.retain(|field, _| field != name);
                }
                // The objects after this one may have other numbers now.
                known.retain(|(at, _)| *at <= place);
                return true;
            }
            known.insert((place, name.clone()));
        }
    }
    false
}

/// Whether the field `name` of the object number `place` is refused, and nobody knows it there.
fn is_unknown<T: DeserializeOwned>(value: &mut Value, place: usize, name: &str) -> bool {
    let marked = format!("\u{0}{name}");
    let Some(asked) = object(value, &mut { place }) else {
        return false;
    };
    let before = asked.clone();
    let field = before.get(name).cloned().unwrap_or_default();
    let others = before
        .clone()
        .into_iter()
        .filter(|(other, _)| other != name);
    *asked = std::iter::once((marked.clone(), field))
        .chain(others)
        .collect();
    let _ = read::<T>(value);
    if let Some(asked) = object(value, &mut { place }) {
        *asked = before;
    }
    REFUSED.with_borrow(|refused| {
        let mut reports = refused.iter().filter(|r| !r.variant && r.name == marked);
        let mut unknown = false;
        reports.all(|report| {
            unknown = true;
            !report.known.contains(&name)
        }) && unknown
    })
}

/// Whether `value` is not a `T` because `name` is no variant of an enum that has `other`.
#[cfg(any(test, feature = "samples"))]
pub(crate) fn is_refused_variant<T: DeserializeOwned>(
    value: &Value,
    name: &str,
    other: &str,
) -> bool {
    read::<T>(value).is_err()
        && REFUSED.with_borrow(|refused| {
            let mut variants = refused.iter().filter(|r| r.variant && r.name == name);
            variants.any(|r| r.known.contains(&other))
        })
}

/// The object number `place` in `value`, counted in the order in which they are read.
pub(crate) fn object<'v>(
    value: &'v mut Value,
    place: &mut usize,
) -> Option<&'v mut Map<String, Value>> {
    match value {
        Value::Array(items) => items.iter_mut().find_map(|v| object(v, place)),
        Value::Object(map) => {
            if *place == 0 {
                return Some(map);
            }
            *place -= 1;
            map.values_mut().find_map(|v| object(v, place))
        }
        _ => None,
    }
}

/// Passes everything on to what it wraps, leaves out the fields a struct does not have, and notes
/// what is refused ([`Unread`]).
struct Tolerant<T>(T);

macro_rules! forward {
    ($($method:ident)*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Unread> {
            self.0.$method(Tolerant(visitor)).map_err(unread)
        }
    )*};
}

impl<'de, D: Deserializer<'de>> Deserializer<'de> for Tolerant<D> {
    type Error = Unread;

    forward! {
        deserialize_bool deserialize_i8 deserialize_i16 deserialize_i32
        deserialize_i64 deserialize_i128 deserialize_u8 deserialize_u16 deserialize_u32
        deserialize_u64 deserialize_u128 deserialize_f32 deserialize_f64 deserialize_char
        deserialize_str deserialize_string deserialize_bytes deserialize_byte_buf
        deserialize_option deserialize_unit deserialize_seq deserialize_map
        deserialize_identifier deserialize_ignored_any
    }

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Unread> {
        // A buffer is filled. What the one before it refused does not matter any more.
        REFUSED.with_borrow_mut(Vec::clear);
        self.0.deserialize_any(Tolerant(visitor)).map_err(unread)
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Unread> {
        self.0
            .deserialize_unit_struct(name, Tolerant(visitor))
            .map_err(unread)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Unread> {
        self.0
            .deserialize_newtype_struct(name, Tolerant(visitor))
            .map_err(unread)
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Unread> {
        self.0
            .deserialize_tuple(len, Tolerant(visitor))
            .map_err(unread)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Unread> {
        self.0
            .deserialize_tuple_struct(name, len, Tolerant(visitor))
            .map_err(unread)
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Unread> {
        self.0
            .deserialize_struct(name, fields, Fields { fields, visitor })
            .map_err(unread)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Unread> {
        self.0
            .deserialize_enum(name, variants, Tolerant(visitor))
            .map_err(unread)
    }

    fn is_human_readable(&self) -> bool {
        self.0.is_human_readable()
    }
}

macro_rules! visit {
    ($($method:ident($t:ty))*) => {$(
        fn $method<E: de::Error>(self, v: $t) -> Result<V::Value, E> {
            self.0.$method(v).map_err(|e: Unread| E::custom(e))
        }
    )*};
}

impl<'de, V: Visitor<'de>> Visitor<'de> for Tolerant<V> {
    type Value = V::Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.expecting(f)
    }

    visit! {
        visit_bool(bool) visit_i8(i8) visit_i16(i16) visit_i32(i32) visit_i64(i64)
        visit_i128(i128) visit_u8(u8) visit_u16(u16) visit_u32(u32) visit_u64(u64)
        visit_u128(u128) visit_f32(f32) visit_f64(f64) visit_char(char) visit_str(&str)
        visit_borrowed_str(&'de str) visit_string(String) visit_bytes(&[u8])
        visit_borrowed_bytes(&'de [u8]) visit_byte_buf(Vec<u8>)
    }

    fn visit_none<E: de::Error>(self) -> Result<V::Value, E> {
        self.0.visit_none().map_err(|e: Unread| E::custom(e))
    }

    fn visit_unit<E: de::Error>(self) -> Result<V::Value, E> {
        self.0.visit_unit().map_err(|e: Unread| E::custom(e))
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<V::Value, D::Error> {
        self.0.visit_some(Tolerant(d)).map_err(de::Error::custom)
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(self, d: D) -> Result<V::Value, D::Error> {
        self.0
            .visit_newtype_struct(Tolerant(d))
            .map_err(de::Error::custom)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<V::Value, A::Error> {
        self.0.visit_seq(Tolerant(seq)).map_err(de::Error::custom)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<V::Value, A::Error> {
        self.0.visit_map(Tolerant(map)).map_err(de::Error::custom)
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<V::Value, A::Error> {
        self.0.visit_enum(Tolerant(data)).map_err(de::Error::custom)
    }
}

impl<'de, S: DeserializeSeed<'de>> DeserializeSeed<'de> for Tolerant<S> {
    type Value = S::Value;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<S::Value, D::Error> {
        self.0.deserialize(Tolerant(d)).map_err(de::Error::custom)
    }
}

impl<'de, A: SeqAccess<'de>> SeqAccess<'de> for Tolerant<A> {
    type Error = Unread;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Unread> {
        self.0.next_element_seed(Tolerant(seed)).map_err(unread)
    }

    fn size_hint(&self) -> Option<usize> {
        self.0.size_hint()
    }
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for Tolerant<A> {
    type Error = Unread;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Unread> {
        self.0.next_key_seed(Tolerant(seed)).map_err(unread)
    }

    fn next_value_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<T::Value, Unread> {
        self.0.next_value_seed(Tolerant(seed)).map_err(unread)
    }

    fn size_hint(&self) -> Option<usize> {
        self.0.size_hint()
    }
}

impl<'de, A: EnumAccess<'de>> EnumAccess<'de> for Tolerant<A> {
    type Error = Unread;
    type Variant = Tolerant<A::Variant>;

    fn variant_seed<S: DeserializeSeed<'de>>(
        self,
        seed: S,
    ) -> Result<(S::Value, Self::Variant), Unread> {
        let (name, variant) = self.0.variant_seed(Tolerant(seed)).map_err(unread)?;
        Ok((name, Tolerant(variant)))
    }
}

impl<'de, A: VariantAccess<'de>> VariantAccess<'de> for Tolerant<A> {
    type Error = Unread;

    fn unit_variant(self) -> Result<(), Unread> {
        self.0.unit_variant().map_err(unread)
    }

    fn newtype_variant_seed<S: DeserializeSeed<'de>>(self, seed: S) -> Result<S::Value, Unread> {
        self.0.newtype_variant_seed(Tolerant(seed)).map_err(unread)
    }

    fn tuple_variant<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, Unread> {
        self.0.tuple_variant(len, Tolerant(visitor)).map_err(unread)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Unread> {
        self.0
            .struct_variant(fields, Fields { fields, visitor })
            .map_err(unread)
    }
}

/// The visitor of a struct: sees only the fields that the struct has.
struct Fields<V> {
    fields: &'static [&'static str],
    visitor: V,
}

impl<'de, V: Visitor<'de>> Visitor<'de> for Fields<V> {
    type Value = V::Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.visitor.expecting(f)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<V::Value, A::Error> {
        self.visitor
            .visit_seq(Tolerant(seq))
            .map_err(de::Error::custom)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<V::Value, A::Error> {
        let known = KnownFields {
            fields: self.fields,
            map,
        };
        self.visitor.visit_map(known).map_err(de::Error::custom)
    }
}

struct KnownFields<A> {
    fields: &'static [&'static str],
    map: A,
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for KnownFields<A> {
    type Error = Unread;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Unread> {
        while let Some(name) = self.map.next_key::<String>().map_err(unread)? {
            if self.fields.contains(&name.as_str()) {
                return seed.deserialize(name.into_deserializer()).map(Some);
            }
            self.map.next_value::<IgnoredAny>().map_err(unread)?;
        }
        Ok(None)
    }

    fn next_value_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<T::Value, Unread> {
        self.map.next_value_seed(Tolerant(seed)).map_err(unread)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde::Serialize;
    use serde_json::json;

    use super::*;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Card {
        title: String,
        #[serde(default, alias = "sub")]
        parts: Vec<Card>,
        #[serde(default)]
        labels: BTreeMap<String, u32>,
        #[serde(default)]
        shape: Option<Shape>,
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "snake_case")]
    enum Shape {
        Point,
        Circle { radius: u32 },
        Card(Box<Card>),
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
    enum Edit {
        Rename { title: String },
        Move { to: Place, title: Option<String> },
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Place {
        page: u32,
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Batch {
        edits: Vec<Edit>,
        #[serde(flatten)]
        rest: BTreeMap<String, u32>,
    }

    #[test]
    fn unknown_fields_are_left_out_at_every_depth() {
        let sent = json!({
            "title": "A", "since": 7, "sub": [{"title": "B", "since": {"title": 1}}],
            "labels": {"since": 3},
            "shape": {"circle": {"radius": 2, "since": null}}
        });
        assert!(serde_json::from_value::<Card>(sent.clone()).is_err());
        let read: Card = from_slice(sent.to_string().as_bytes()).unwrap();
        let expected = json!({
            "title": "A",
            "parts": [{"title": "B", "parts": [], "labels": {}, "shape": null}],
            "labels": {"since": 3},
            "shape": {"circle": {"radius": 2}}
        });
        assert_eq!(serde_json::to_value(read).unwrap(), expected);

        let sent = json!({"title": "A", "shape": {"card": {"title": "B", "since": 1}}});
        let read: Card = from_value(sent).unwrap();
        assert!(matches!(read.shape, Some(Shape::Card(card)) if card.title == "B"));
    }

    #[test]
    fn also_in_what_a_type_reads_twice() {
        // `title` is a field of one edit and unknown to the place of the other.
        let sent = json!({
            "edits": [
                {"kind": "rename", "title": "A", "to": 1},
                {"kind": "move", "title": "B", "to": {"page": 2, "title": 3, "since": 4}},
                {"kind": "move", "to": {"page": 5, "title": 6}, "since": 7}
            ],
            "count": 8
        });
        let read: Batch = from_value(sent).unwrap();
        assert_eq!(
            read,
            Batch {
                edits: vec![
                    Edit::Rename {
                        title: "A".to_owned()
                    },
                    Edit::Move {
                        to: Place { page: 2 },
                        title: Some("B".to_owned())
                    },
                    Edit::Move {
                        to: Place { page: 5 },
                        title: None
                    },
                ],
                rest: BTreeMap::from([("count".to_owned(), 8)]),
            }
        );
    }

    /// `serde(untagged)`: tries its variants one by one and says only that none of them fits.
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(untagged)]
    enum Owner {
        Key(String),
        New(Person),
        Team(Team),
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Person {
        name: String,
        #[serde(default)]
        home: Option<Place>,
        #[serde(default)]
        shape: Option<Shape>,
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Team {
        #[serde(default)]
        page: Option<u32>,
        #[serde(default)]
        home: Option<Box<Team>>,
    }

    #[test]
    fn also_in_an_enum_that_tries_its_variants() {
        let place = |page| Place { page };
        let new = |name: &str, home| {
            Owner::New(Person {
                name: name.to_owned(),
                home,
                shape: None,
            })
        };
        let team = |page, home| Owner::Team(Team { page, home });
        for (sent, want) in [
            (json!("maya"), Owner::Key("maya".to_owned())),
            (json!({"name": "Maya", "since": 7}), new("Maya", None)),
            // `page` is a field of the team, and `name` is not: neither is new.
            (
                json!({"page": 3, "since": 7, "until": 8}),
                team(Some(3), None),
            ),
            // New ones inside and outside, before and after what is known.
            (
                json!({"a": 1, "home": {"b": 2, "page": 4, "z": 3}, "name": "Maya", "z": {"name": 5}}),
                new("Maya", Some(place(4))),
            ),
            // Unknown to the place of a person, but not to the team of a team.
            (
                json!({"home": {"home": {"page": 5, "since": 1}, "since": 2}, "since": 3}),
                team(
                    None,
                    Some(Box::new(Team {
                        page: None,
                        home: Some(Box::new(Team {
                            page: Some(5),
                            home: None,
                        })),
                    })),
                ),
            ),
        ] {
            let read: Owner = from_value(sent.clone()).unwrap_or_else(|e| panic!("{sent}: {e}"));
            assert_eq!(read, want, "{sent}");
            // In a list too, where the others were read already.
            let list = json!([sent, "tom", sent]);
            let read: Vec<Owner> = from_value(list).unwrap();
            assert_eq!(read.len(), 3);
            assert_eq!(read[2], want, "{sent}");
        }
        assert!(serde_json::from_value::<Owner>(json!({"name": "Maya", "since": 7})).is_err());
        for wrong in [
            json!({"name": 1}),
            json!({"home": {"page": "x"}}),
            json!({"name": "Maya", "home": {"since": 1}, "since": 2}),
            json!({"name": "Maya", "shape": {"square": {}}}),
        ] {
            let error = from_value::<Owner>(wrong.clone()).unwrap_err().to_string();
            assert!(
                error.contains("did not match any variant"),
                "{wrong}: {error}"
            );
        }
    }

    #[test]
    fn a_code_is_kept_once() {
        #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
        enum Refused {
            State(#[serde(deserialize_with = "code")] Code),
        }
        let sent = serde_json::to_value(Refused::State("not_enabled")).unwrap();
        let Refused::State(first) = from_value(sent.clone()).unwrap();
        let Refused::State(second) = from_value(sent).unwrap();
        assert_eq!(first, "not_enabled");
        assert!(std::ptr::eq(first, second));
        assert!(from_value::<Refused>(json!({"State": "x".repeat(201)})).is_err());
    }

    #[test]
    fn everything_else_is_still_an_error() {
        for (wrong, text) in [
            (json!({"since": 1}), "missing field `title`"),
            (json!({"title": 1}), "invalid type"),
            (json!({"title": "A", "shape": "square"}), "unknown variant"),
            (
                json!({"title": "A", "shape": {"circle": {}}}),
                "missing field `radius`",
            ),
        ] {
            let error = from_value::<Card>(wrong).unwrap_err().to_string();
            assert!(error.contains(text), "{error}");
        }
        assert!(from_slice::<Card>(b"{\"title\": \"A\"} x").is_err());
    }
}
