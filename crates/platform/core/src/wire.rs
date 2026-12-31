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

use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Mutex, PoisonError};

use serde::Deserialize;
use serde::de::{
    self, DeserializeOwned, DeserializeSeed, Deserializer, EnumAccess, IgnoredAny,
    IntoDeserializer, MapAccess, SeqAccess, VariantAccess, Visitor,
};
use serde_json::Value;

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
    loop {
        let error = match T::deserialize(Tolerant(&value)) {
            Ok(read) => return Ok(read),
            Err(error) => error,
        };
        // An enum with a tag inside, an untagged one and a flattened field read their JSON into a
        // buffer first, and a strict struct in there meets the buffer, not [`Tolerant`].
        let Some(field) = unknown_field(&error) else {
            return Err(error);
        };
        if !drop_unknown::<T>(&mut value, &field) {
            return Err(error);
        }
    }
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

/// The name in serde's error about an unknown field.
fn unknown_field(error: &serde_json::Error) -> Option<String> {
    let text = error.to_string();
    let rest = text.strip_prefix("unknown field `")?;
    Some(rest.split_once('`')?.0.to_owned())
}

/// Takes the unknown `field` out of the object that it is unknown to. Other objects may have a
/// field of this name that they do know, so each one is asked: with the name changed in that one
/// place, the error names the changed field, and lists the right name if there it is known.
fn drop_unknown<T: DeserializeOwned>(value: &mut Value, field: &str) -> bool {
    let marked = format!("{field}\u{0}");
    for place in 0.. {
        if !rename(value, &mut { place }, field, &marked) {
            return false;
        }
        let known = |text: &str| {
            text.split_once("expected")
                .is_some_and(|(_, names)| names.contains(&format!("`{field}`")))
        };
        let unknown_here = T::deserialize(Tolerant(&*value))
            .err()
            .is_some_and(|error| {
                unknown_field(&error).as_ref() == Some(&marked) && !known(&error.to_string())
            });
        if unknown_here {
            remove(value, &marked);
            return true;
        }
        rename(value, &mut 0, &marked, field);
    }
    false
}

/// Renames the field `from` in the object number `place` of those that have one. Returns whether
/// there is one.
fn rename(value: &mut Value, place: &mut usize, from: &str, to: &str) -> bool {
    match value {
        Value::Array(items) => items.iter_mut().any(|v| rename(v, place, from, to)),
        Value::Object(map) => {
            if map.contains_key(from) {
                if *place == 0 {
                    if let Some(v) = map.remove(from) {
                        map.insert(to.to_owned(), v);
                    }
                    return true;
                }
                *place -= 1;
            }
            map.values_mut().any(|v| rename(v, place, from, to))
        }
        _ => false,
    }
}

fn remove(value: &mut Value, field: &str) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(|v| remove(v, field)),
        Value::Object(map) => {
            map.remove(field);
            map.values_mut().for_each(|v| remove(v, field));
        }
        _ => {}
    }
}

/// Passes everything on to what it wraps, and leaves out the fields a struct does not have.
struct Tolerant<T>(T);

macro_rules! forward {
    ($($method:ident)*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, D::Error> {
            self.0.$method(Tolerant(visitor))
        }
    )*};
}

impl<'de, D: Deserializer<'de>> Deserializer<'de> for Tolerant<D> {
    type Error = D::Error;

    forward! {
        deserialize_any deserialize_bool deserialize_i8 deserialize_i16 deserialize_i32
        deserialize_i64 deserialize_i128 deserialize_u8 deserialize_u16 deserialize_u32
        deserialize_u64 deserialize_u128 deserialize_f32 deserialize_f64 deserialize_char
        deserialize_str deserialize_string deserialize_bytes deserialize_byte_buf
        deserialize_option deserialize_unit deserialize_seq deserialize_map
        deserialize_identifier deserialize_ignored_any
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, D::Error> {
        self.0.deserialize_unit_struct(name, Tolerant(visitor))
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, D::Error> {
        self.0.deserialize_newtype_struct(name, Tolerant(visitor))
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, D::Error> {
        self.0.deserialize_tuple(len, Tolerant(visitor))
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, D::Error> {
        self.0
            .deserialize_tuple_struct(name, len, Tolerant(visitor))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, D::Error> {
        self.0
            .deserialize_struct(name, fields, Fields { fields, visitor })
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, D::Error> {
        self.0.deserialize_enum(name, variants, Tolerant(visitor))
    }

    fn is_human_readable(&self) -> bool {
        self.0.is_human_readable()
    }
}

macro_rules! visit {
    ($($method:ident($t:ty))*) => {$(
        fn $method<E: de::Error>(self, v: $t) -> Result<V::Value, E> {
            self.0.$method(v)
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
        self.0.visit_none()
    }

    fn visit_unit<E: de::Error>(self) -> Result<V::Value, E> {
        self.0.visit_unit()
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<V::Value, D::Error> {
        self.0.visit_some(Tolerant(d))
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(self, d: D) -> Result<V::Value, D::Error> {
        self.0.visit_newtype_struct(Tolerant(d))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<V::Value, A::Error> {
        self.0.visit_seq(Tolerant(seq))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<V::Value, A::Error> {
        self.0.visit_map(Tolerant(map))
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<V::Value, A::Error> {
        self.0.visit_enum(Tolerant(data))
    }
}

impl<'de, S: DeserializeSeed<'de>> DeserializeSeed<'de> for Tolerant<S> {
    type Value = S::Value;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<S::Value, D::Error> {
        self.0.deserialize(Tolerant(d))
    }
}

impl<'de, A: SeqAccess<'de>> SeqAccess<'de> for Tolerant<A> {
    type Error = A::Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, A::Error> {
        self.0.next_element_seed(Tolerant(seed))
    }

    fn size_hint(&self) -> Option<usize> {
        self.0.size_hint()
    }
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for Tolerant<A> {
    type Error = A::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, A::Error> {
        self.0.next_key_seed(seed)
    }

    fn next_value_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<T::Value, A::Error> {
        self.0.next_value_seed(Tolerant(seed))
    }

    fn size_hint(&self) -> Option<usize> {
        self.0.size_hint()
    }
}

impl<'de, A: EnumAccess<'de>> EnumAccess<'de> for Tolerant<A> {
    type Error = A::Error;
    type Variant = Tolerant<A::Variant>;

    fn variant_seed<S: DeserializeSeed<'de>>(
        self,
        seed: S,
    ) -> Result<(S::Value, Self::Variant), A::Error> {
        let (name, variant) = self.0.variant_seed(seed)?;
        Ok((name, Tolerant(variant)))
    }
}

impl<'de, A: VariantAccess<'de>> VariantAccess<'de> for Tolerant<A> {
    type Error = A::Error;

    fn unit_variant(self) -> Result<(), A::Error> {
        self.0.unit_variant()
    }

    fn newtype_variant_seed<S: DeserializeSeed<'de>>(self, seed: S) -> Result<S::Value, A::Error> {
        self.0.newtype_variant_seed(Tolerant(seed))
    }

    fn tuple_variant<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, A::Error> {
        self.0.tuple_variant(len, Tolerant(visitor))
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, A::Error> {
        self.0.struct_variant(fields, Fields { fields, visitor })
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
        self.visitor.visit_seq(Tolerant(seq))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<V::Value, A::Error> {
        self.visitor.visit_map(KnownFields {
            fields: self.fields,
            map,
        })
    }
}

struct KnownFields<A> {
    fields: &'static [&'static str],
    map: A,
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for KnownFields<A> {
    type Error = A::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, A::Error> {
        while let Some(name) = self.map.next_key::<String>()? {
            if self.fields.contains(&name.as_str()) {
                return seed.deserialize(name.into_deserializer()).map(Some);
            }
            self.map.next_value::<IgnoredAny>()?;
        }
        Ok(None)
    }

    fn next_value_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<T::Value, A::Error> {
        self.map.next_value_seed(Tolerant(seed))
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
