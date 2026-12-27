//! The personal fields of Stripe payloads and their pseudonyms (plan DT7c D8, D9, ADR-0074
//! section 7).
//!
//! Three places need the same list and the same keyed hash: the archive moves the fields out of
//! `payload` into the sealed `pii`; the ingestion paths replace them for an erased customer; the
//! erasure mutation replaces them in ClickHouse. The Rust functions and the SQL expressions here
//! compute the same pseudonym for a string value.
//!
//! A pseudonym is `erased:` and the hex SHA-256 of `salt 00 field 00 value`. The salt is random per
//! erasure request and kept in the customer's tombstone, so nobody can derive a pseudonym from an
//! email address without Postgres, and a row written after the erasure gets the pseudonym the
//! mutated rows have. An empty value stays empty and a pseudonym is never hashed again.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::raw::Table;

/// The start of every pseudonym.
pub const ERASED_PREFIX: &str = "erased:";

/// The personal fields of an object of `table` (ADR-0074 section 7), empty for a table without.
#[must_use]
pub const fn pii_fields(table: Table) -> &'static [&'static str] {
    match table {
        Table::Customers => &["email", "name", "phone", "address", "shipping", "tax_ids"],
        Table::Invoices => &[
            "customer_email",
            "customer_name",
            "customer_address",
            "customer_phone",
            "customer_shipping",
        ],
        Table::Charges => &["billing_details"],
        Table::CheckoutSessions => &[
            "customer_email",
            "customer_details",
            "shipping_details",
            "shipping",
        ],
        _ => &[],
    }
}

/// The table of a Stripe `object` type that carries personal fields.
#[must_use]
pub fn table_of_object(object: &str) -> Option<Table> {
    match object {
        "customer" => Some(Table::Customers),
        "invoice" => Some(Table::Invoices),
        "charge" => Some(Table::Charges),
        "checkout.session" => Some(Table::CheckoutSessions),
        _ => None,
    }
}

/// The mart columns that materialise a personal field: `(table, column, field)`. The field names
/// the pseudonym, so a mart value gets the pseudonym of the raw value it was copied from.
/// `customer_snapshot` holds the customer's email and name; the enrichment marts (disabled in
/// MVP builds, ADR-0073 section 2) copy them and the email's domain. Staging models are views.
pub const PII_MART_COLUMNS: &[(&str, &str, &str)] = &[
    ("customer_snapshot", "email", "email"),
    ("customer_snapshot", "customer_name", "name"),
    ("enriched_customer_snapshot", "email", "email"),
    ("enriched_customer_snapshot", "customer_name", "name"),
    ("enriched_customer_snapshot", "email_domain", "email_domain"),
    ("customer_feature_vectors", "customer_name", "name"),
];

/// Lower-case hex.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// The pseudonym of `value` as the field `field`. An empty value and an existing pseudonym are
/// returned unchanged.
#[must_use]
pub fn pseudonym(salt: &[u8], field: &str, value: &str) -> String {
    if value.is_empty() || value.starts_with(ERASED_PREFIX) {
        return value.to_owned();
    }
    digest(salt, field, value)
}

/// The stand-in for a field whose value is gone (the key was deleted before a replay): the
/// pseudonym of no value.
#[must_use]
pub fn placeholder(salt: &[u8], field: &str) -> String {
    digest(salt, field, "")
}

fn digest(salt: &[u8], field: &str, value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(salt);
    hasher.update([0]);
    hasher.update(field.as_bytes());
    hasher.update([0]);
    hasher.update(value.as_bytes());
    format!("{ERASED_PREFIX}{}", hex(&hasher.finalize()))
}

/// The text a field's value is hashed as: a string as it is, `null` as nothing, anything else as
/// its JSON text.
#[must_use]
pub fn value_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Moves the personal fields of an object out of `payload` and returns them. A field that is
/// absent or `null` stays where it is.
pub fn split(payload: &mut Value, fields: &[&str]) -> Map<String, Value> {
    let mut moved = Map::new();
    if let Some(object) = payload.as_object_mut() {
        for field in fields {
            if object.get(*field).is_some_and(|v| !v.is_null())
                && let Some(value) = object.remove(*field)
            {
                moved.insert((*field).to_owned(), value);
            }
        }
    }
    moved
}

/// Puts fields that [`split`] moved back into `payload`.
pub fn merge(payload: &mut Value, fields: Map<String, Value>) {
    if let Some(object) = payload.as_object_mut() {
        for (field, value) in fields {
            object.insert(field, value);
        }
    }
}

/// Replaces the personal fields that `payload` holds by their pseudonyms.
pub fn scrub(payload: &mut Value, fields: &[&str], salt: &[u8]) {
    if let Some(object) = payload.as_object_mut() {
        for field in fields {
            let Some(value) = object.get_mut(*field) else {
                continue;
            };
            let text = value_text(value);
            if !text.is_empty() {
                *value = Value::String(pseudonym(salt, field, &text));
            }
        }
    }
}

/// Puts the stand-in of each of `fields` into `payload`.
pub fn stand_in(payload: &mut Value, fields: &[String], salt: &[u8]) {
    if let Some(object) = payload.as_object_mut() {
        for field in fields {
            object.insert(field.clone(), Value::String(placeholder(salt, field)));
        }
    }
}

// ---- the same in ClickHouse SQL ---------------------------------------------------------------

/// A ClickHouse expression for the pseudonym of the string expression `value`, field `field`,
/// under the hex salt. Constants only: the salt appears in the mutation's text, which is why it
/// is a per-erasure salt and not a long-lived secret.
#[must_use]
pub fn sql_pseudonym(salt_hex: &str, field: &str, value: &str) -> String {
    format!(
        "if(({value}) = '' OR startsWith(({value}), '{ERASED_PREFIX}'), ({value}), \
         concat('{ERASED_PREFIX}', lower(hex(SHA256(concat(unhex('{salt_hex}'), char(0), '{field}', char(0), ({value})))))))"
    )
}

/// The text of a field of the JSON column `payload` as [`value_text`] reads it.
fn sql_field_text(field: &str) -> String {
    format!(
        "multiIf(JSONType(payload, '{field}') = 'String', JSONExtractString(payload, '{field}'), \
         JSONType(payload, '{field}') = 'Null', '', JSONExtractRaw(payload, '{field}'))"
    )
}

/// The new value of the `payload` column of `table` with its personal fields replaced, or `None`
/// for a table without personal fields.
#[must_use]
pub fn sql_payload(table: Table, salt_hex: &str) -> Option<String> {
    let fields = pii_fields(table);
    if fields.is_empty() {
        return None;
    }
    let pieces: Vec<String> = fields
        .iter()
        .map(|field| {
            let text = sql_field_text(field);
            let new = sql_pseudonym(salt_hex, field, &text);
            format!(
                "if(({text}) = '' OR startsWith(({text}), '{ERASED_PREFIX}'), '', \
                 concat('\"{field}\":', toJSONString({new})))"
            )
        })
        .collect();
    Some(format!(
        "JSONMergePatch(payload, concat('{{', arrayStringConcat(arrayFilter(x -> x != '', [{}]), ','), '}}'))",
        pieces.join(", ")
    ))
}

/// A string literal for ClickHouse.
#[must_use]
pub fn literal(value: &str) -> String {
    format!(
        "'{}'",
        value
            .replace('\\', "\\\\")
            .replace('\'', "\\'")
            .replace('\0', "\\0")
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const SALT: &[u8] = &[1, 2, 3, 4];

    #[test]
    fn a_pseudonym_is_stable_per_field_and_never_hashed_twice() {
        let a = pseudonym(SALT, "email", "ana@acme.example");
        assert!(a.starts_with(ERASED_PREFIX));
        assert_eq!(a, pseudonym(SALT, "email", "ana@acme.example"));
        assert_ne!(a, pseudonym(SALT, "name", "ana@acme.example"));
        assert_ne!(a, pseudonym(&[9], "email", "ana@acme.example"));
        assert_eq!(a, pseudonym(SALT, "email", &a));
        assert_eq!(pseudonym(SALT, "email", ""), "");
    }

    #[test]
    fn split_and_merge_round_trip_and_leave_null_fields() {
        let original = json!({"id": "cus_DT7c", "email": "ana@acme.example", "phone": null,
            "address": {"city": "Leeds"}, "balance": 0});
        let mut payload = original.clone();
        let moved = split(&mut payload, pii_fields(Table::Customers));
        assert_eq!(moved.len(), 2);
        assert!(payload.get("email").is_none() && payload.get("address").is_none());
        assert!(payload.get("phone").is_some_and(Value::is_null));
        merge(&mut payload, moved);
        assert_eq!(payload, original);
    }

    #[test]
    fn scrub_replaces_strings_and_objects_by_pseudonyms() {
        let mut payload = json!({"email": "ana@acme.example", "address": {"city": "Leeds"},
            "name": "", "id": "cus_DT7c"});
        scrub(&mut payload, pii_fields(Table::Customers), SALT);
        assert_eq!(
            payload["email"],
            pseudonym(SALT, "email", "ana@acme.example")
        );
        assert!(payload["address"].as_str().unwrap().starts_with("erased:"));
        assert_eq!(payload["name"], "");
        assert_eq!(payload["id"], "cus_DT7c");
        let once = payload.clone();
        scrub(&mut payload, pii_fields(Table::Customers), SALT);
        assert_eq!(payload, once);
    }
}
