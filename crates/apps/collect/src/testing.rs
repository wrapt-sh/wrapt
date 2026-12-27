//! Test support: an in-memory MaxMind DB (MMDB v2) writer. Tests never download a geo or ASN
//! database; they generate small ones for the documentation ranges (192.0.2.0/24,
//! 198.51.100.0/24, 203.0.113.0/24, 2001:db8::/32) and documentation ASNs (64496-64511).
//!
//! Compiled for this crate's tests and, behind the `testing` feature, for `wrapt-app`'s
//! fault-injection test.

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    missing_docs
)]

use std::collections::HashMap;
use std::net::IpAddr;

use ipnet::IpNet;

/// A value of the MMDB data section.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Str(String),
    U16(u16),
    U32(u32),
    U64(u64),
    Double(f64),
    Map(Vec<(String, Value)>),
    Array(Vec<Value>),
}

/// Shorthand for a string value.
#[must_use]
pub fn s(text: &str) -> Value {
    Value::Str(text.to_owned())
}

/// Shorthand for a map value.
#[must_use]
pub fn map(entries: Vec<(&str, Value)>) -> Value {
    Value::Map(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

fn put_header(out: &mut Vec<u8>, type_num: u8, size: usize) {
    let (bits, extra): (u8, Vec<u8>) = if size < 29 {
        (size as u8, vec![])
    } else if size < 285 {
        (29, vec![(size - 29) as u8])
    } else if size < 65_821 {
        (30, ((size - 285) as u16).to_be_bytes().to_vec())
    } else {
        let n = (size - 65_821) as u32;
        (31, n.to_be_bytes()[1..].to_vec())
    };
    if type_num <= 7 {
        out.push((type_num << 5) | bits);
    } else {
        out.push(bits);
        out.push(type_num - 7);
    }
    out.extend(extra);
}

fn put_uint(out: &mut Vec<u8>, type_num: u8, value: u64) {
    let bytes = value.to_be_bytes();
    let start = bytes.iter().position(|b| *b != 0).unwrap_or(bytes.len());
    put_header(out, type_num, bytes.len() - start);
    out.extend(&bytes[start..]);
}

/// Encodes a value into the data section format.
pub fn encode(out: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Str(text) => {
            put_header(out, 2, text.len());
            out.extend(text.as_bytes());
        }
        Value::Double(d) => {
            put_header(out, 3, 8);
            out.extend(d.to_be_bytes());
        }
        Value::U16(n) => put_uint(out, 5, u64::from(*n)),
        Value::U32(n) => put_uint(out, 6, u64::from(*n)),
        Value::U64(n) => put_uint(out, 9, *n),
        Value::Map(entries) => {
            put_header(out, 7, entries.len());
            for (key, v) in entries {
                encode(out, &Value::Str(key.clone()));
                encode(out, v);
            }
        }
        Value::Array(items) => {
            put_header(out, 11, items.len());
            for v in items {
                encode(out, v);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Child {
    Empty,
    Node(usize),
    Data(usize),
}

/// Builds a database: `insert` CIDR ranges with a record, then [`Writer::build`].
pub struct Writer {
    database_type: String,
    entries: Vec<(IpNet, Value)>,
}

impl Writer {
    /// A writer for a database of the given type (`GeoIP2-City`, `ASN`, ...).
    #[must_use]
    pub fn new(database_type: &str) -> Self {
        Self {
            database_type: database_type.to_owned(),
            entries: Vec::new(),
        }
    }

    /// Adds a range. Ranges must not overlap.
    #[must_use]
    pub fn insert(mut self, cidr: &str, value: Value) -> Self {
        self.entries
            .push((cidr.parse().expect("a CIDR range"), value));
        self
    }

    /// The database bytes (record size 24, IP version 6; IPv4 ranges live under `::/96`).
    #[must_use]
    pub fn build(&self) -> Vec<u8> {
        // data section, deduplicated
        let mut data = Vec::new();
        let mut offsets: HashMap<Vec<u8>, usize> = HashMap::new();
        let mut entry_offsets = Vec::new();
        for (_, value) in &self.entries {
            let mut encoded = Vec::new();
            encode(&mut encoded, value);
            let offset = *offsets.entry(encoded.clone()).or_insert_with(|| {
                let at = data.len();
                data.extend(&encoded);
                at
            });
            entry_offsets.push(offset);
        }

        // search tree
        let mut nodes: Vec<[Child; 2]> = vec![[Child::Empty; 2]];
        for ((net, _), offset) in self.entries.iter().zip(&entry_offsets) {
            let (bits, len) = match net {
                IpNet::V4(n) => {
                    let mut bits = [0u8; 16];
                    bits[12..].copy_from_slice(&n.addr().octets());
                    (bits, 96 + usize::from(n.prefix_len()))
                }
                IpNet::V6(n) => (n.addr().octets(), usize::from(n.prefix_len())),
            };
            let bit = |i: usize| usize::from((bits[i / 8] >> (7 - i % 8)) & 1);
            let mut at = 0;
            for i in 0..len {
                let side = bit(i);
                if i + 1 == len {
                    nodes[at][side] = Child::Data(*offset);
                } else {
                    at = match nodes[at][side] {
                        Child::Node(next) => next,
                        Child::Empty => {
                            nodes.push([Child::Empty; 2]);
                            let next = nodes.len() - 1;
                            nodes[at][side] = Child::Node(next);
                            next
                        }
                        Child::Data(_) => panic!("overlapping ranges"),
                    };
                }
            }
        }
        let node_count = nodes.len();
        let record = |child: Child| -> u32 {
            let value = match child {
                Child::Empty => node_count,
                Child::Node(n) => n,
                Child::Data(offset) => node_count + 16 + offset,
            };
            u32::try_from(value).expect("a small database")
        };

        let mut out = Vec::new();
        for node in &nodes {
            for child in node {
                out.extend(&record(*child).to_be_bytes()[1..]);
            }
        }
        out.extend([0u8; 16]);
        out.extend(&data);

        out.extend(b"\xAB\xCD\xEFMaxMind.com");
        let meta = map(vec![
            ("node_count", Value::U32(u32::try_from(node_count).unwrap())),
            ("record_size", Value::U16(24)),
            ("ip_version", Value::U16(6)),
            ("database_type", Value::Str(self.database_type.clone())),
            ("languages", Value::Array(vec![s("en")])),
            ("binary_format_major_version", Value::U16(2)),
            ("binary_format_minor_version", Value::U16(0)),
            ("build_epoch", Value::U64(1_700_000_000)),
            ("description", map(vec![("en", s("Wrapt test fixture"))])),
        ]);
        encode(&mut out, &meta);
        out
    }
}

fn place(country: &str, subdivision: &str, city: &str) -> Value {
    map(vec![
        ("country", map(vec![("iso_code", s(country))])),
        (
            "subdivisions",
            Value::Array(vec![map(vec![("iso_code", s(subdivision))])]),
        ),
        ("city", map(vec![("names", map(vec![("en", s(city))]))])),
        (
            "location",
            map(vec![
                ("latitude", Value::Double(52.52)),
                ("longitude", Value::Double(13.405)),
            ]),
        ),
    ])
}

/// A City database for the documentation ranges: 192.0.2.0/24 is DE (BE, Berlin),
/// 198.51.100.0/24 is US (CA, San Francisco), 203.0.113.0/24 is GB (ENG, London) and
/// 2001:db8::/32 is FR (IDF, Paris).
#[must_use]
pub fn fixture_city_db() -> Vec<u8> {
    Writer::new("GeoIP2-City")
        .insert("192.0.2.0/24", place("DE", "BE", "Berlin"))
        .insert("198.51.100.0/24", place("US", "CA", "San Francisco"))
        .insert("203.0.113.0/24", place("GB", "ENG", "London"))
        .insert("2001:db8::/32", place("FR", "IDF", "Paris"))
        .build()
}

/// An ASN database in the IPinfo Lite form (`asn: "AS64496"`, `as_name`) for 192.0.2.0/24, and
/// in the GeoLite2-ASN form (`autonomous_system_number`, `autonomous_system_organization`) for
/// the other ranges: 198.51.100.0/24 is AS64497, 2001:db8::/32 is AS64498 and 203.0.113.0/24
/// is AS64499.
#[must_use]
pub fn fixture_asn_db() -> Vec<u8> {
    let geolite = |n: u32, org: &str| {
        map(vec![
            ("autonomous_system_number", Value::U32(n)),
            ("autonomous_system_organization", s(org)),
        ])
    };
    Writer::new("ASN")
        .insert(
            "192.0.2.0/24",
            map(vec![
                ("asn", s("AS64496")),
                ("as_name", s("Example Hosting")),
                ("as_domain", s("hosting.example")),
            ]),
        )
        .insert("198.51.100.0/24", geolite(64497, "Example Net"))
        .insert("2001:db8::/32", geolite(64498, "Example Six"))
        .insert("203.0.113.0/24", geolite(64499, "Example Cloud"))
        .build()
}

/// Parses an address (test convenience).
#[must_use]
pub fn ip(text: &str) -> IpAddr {
    text.parse().expect("an IP address")
}
