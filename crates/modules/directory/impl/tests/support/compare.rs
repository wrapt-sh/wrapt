//! Compares two databases row by row, although each made its own ids and moments.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};

use serde_json::Value;
use sqlx::PgPool;
use wrapt_core::time::Timestamp;

/// A small generator of numbers, so that a seed is a whole test case.
#[derive(Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x5851_f42d_4c95_7f2d)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % n
    }

    pub fn index(&mut self, n: usize) -> usize {
        usize::try_from(self.below(n as u64)).unwrap()
    }

    pub fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
}

/// Every row of the tables, by table.
pub type Dump = BTreeMap<String, Vec<String>>;

/// The rows of every table in `schemas` (of every schema when empty). A moment of today becomes
/// `<now>`. An id that a test did not choose (the test's ids start with `01920000`) becomes a name
/// made of the rows it stands in, so two databases agree when their rows are connected alike.
pub async fn dump(pool: &PgPool, schemas: &[&str]) -> Dump {
    let tables: Vec<(String, String)> = sqlx::query_as(
        "SELECT n.nspname, c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'p') AND NOT c.relispartition AND c.relname <> '_sqlx_migrations' \
           AND n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema' \
           AND (cardinality($1::text[]) = 0 OR n.nspname = ANY($1)) ORDER BY 1, 2",
    )
    .bind(schemas)
    .fetch_all(pool)
    .await
    .unwrap();
    let mut rows: Vec<(String, String)> = Vec::new();
    for (schema, table) in tables {
        let ordered = table == "outbox";
        let sql = format!(
            "SELECT to_jsonb(t) FROM \"{schema}\".\"{table}\" t {}",
            if ordered {
                "ORDER BY occurred_at, id"
            } else {
                ""
            }
        );
        let found: Vec<Value> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_all(pool)
            .await
            .unwrap();
        let (places, orders) = if ordered {
            places(&found)
        } else {
            (vec![String::new(); found.len()], Vec::new())
        };
        rows.extend(
            orders
                .into_iter()
                .map(|o| ("order of events".to_owned(), o)),
        );
        for (place, row) in places.into_iter().zip(found) {
            let row = format!("{place}{}", moments(row));
            rows.push((format!("{schema}.{table}"), row));
        }
    }
    for _ in 0..2 {
        rename(&mut rows);
    }
    let mut out = Dump::new();
    for (table, row) in rows {
        out.entry(table).or_default().push(row);
    }
    for rows in out.values_mut() {
        rows.sort();
    }
    out
}

/// The transaction of each event, and the order of the events in each transaction, by type and
/// subject. Events of one type about one subject had no order between them, and neither had the
/// events of a transaction that purges several entities.
fn places(events: &[Value]) -> (Vec<String>, Vec<String>) {
    let text = |event: &Value, key: &str| event[key].as_str().unwrap_or_default().to_owned();
    let mut transactions: Vec<(String, Vec<String>)> = Vec::new();
    let mut out = Vec::new();
    for event in events {
        let at = text(event, "occurred_at");
        if transactions.last().map(|(last, _)| last) != Some(&at) {
            transactions.push((at, Vec::new()));
        }
        out.push(format!("{}: ", transactions.len()));
        let line = format!("{} {}", text(event, "type"), text(event, "subject_ref"));
        transactions.last_mut().unwrap().1.push(line);
    }
    let orders = transactions
        .into_iter()
        .enumerate()
        .map(|(n, (_, mut lines))| {
            let purged: BTreeSet<&String> = lines
                .iter()
                .filter(|l| l.starts_with("graph.entity.purged"))
                .collect();
            if purged.len() > 1 {
                lines.sort();
            }
            format!("{}: {}", n + 1, lines.join(", "))
        });
    (out, orders.collect())
}

/// `text` without the ids that no test chose.
pub fn without_ids(text: &str) -> String {
    replaced(text, |_| "<id>".to_owned())
}

fn moments(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(moment(text)),
        Value::Array(items) => Value::Array(items.into_iter().map(moments).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| (k.clone(), listed(&k, moments(v))))
                .collect(),
        ),
        other => other,
    }
}

/// The lists of a merge that had no order.
fn listed(key: &str, mut value: Value) -> Value {
    if let ("moved_aliases" | "redirected" | "repointed", Value::Array(items)) = (key, &mut value) {
        items.sort_by_key(ToString::to_string);
    }
    value
}

fn moment(text: String) -> String {
    if text.len() < 20 || !text.starts_with("20") {
        return text;
    }
    let Ok(at) = text.parse::<Timestamp>() else {
        return text;
    };
    let days = (at.as_jiff().as_second() - jiff::Timestamp::now().as_second()).div_euclid(86_400);
    match days {
        -2..=2 => "<now>".to_owned(),
        85..=95 => "<in 90 days>".to_owned(),
        _ => text,
    }
}

/// The ids in `text` that no test chose, with their places.
fn ids(text: &str) -> Vec<(usize, &str)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 36 <= bytes.len() {
        let is_id = bytes[i..i + 36].iter().enumerate().all(|(n, b)| {
            if matches!(n, 8 | 13 | 18 | 23) {
                *b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        });
        if is_id {
            if !text[i..].starts_with("01920000") {
                out.push((i, &text[i..i + 36]));
            }
            i += 36;
        } else {
            i += 1;
        }
    }
    out
}

fn replaced(text: &str, name: impl Fn(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (at, id) in ids(text) {
        out.push_str(&text[last..at]);
        out.push_str(&name(id));
        last = at + 36;
    }
    out.push_str(&text[last..]);
    out
}

/// Gives every id a name made of the rows it stands in. The second round tells apart what stands
/// in equal rows that are connected differently. The names look like ids, so a round can follow.
fn rename(rows: &mut [(String, String)]) {
    let mut found: HashMap<String, BTreeSet<usize>> = HashMap::new();
    for (n, (_, row)) in rows.iter().enumerate() {
        for (_, id) in ids(row) {
            found.entry(id.to_owned()).or_default().insert(n);
        }
    }
    let mut names = HashMap::new();
    for (id, places) in &found {
        let mut seen: Vec<String> = places
            .iter()
            .map(|&n| {
                let (table, row) = &rows[n];
                let row = replaced(row, |other| {
                    if other == id { "<self>" } else { "<id>" }.to_owned()
                });
                format!("{table} {row}")
            })
            .collect();
        seen.sort();
        let mut hasher = DefaultHasher::new();
        seen.hash(&mut hasher);
        names.insert(id.clone(), hasher.finish());
    }
    for (_, row) in rows.iter_mut() {
        *row = replaced(row, |id| {
            let name = names[id];
            format!(
                "ffffffff-0000-0000-{:04x}-{:012x}",
                name >> 48,
                name & 0xffff_ffff_ffff
            )
        });
    }
}

/// The values in which two rows differ, by path.
fn differences(a: &Value, b: &Value, path: &str, out: &mut Vec<String>) {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for key in x.keys().chain(y.keys()).collect::<BTreeSet<_>>() {
                let none = Value::Null;
                differences(
                    x.get(key).unwrap_or(&none),
                    y.get(key).unwrap_or(&none),
                    &format!("{path}.{key}"),
                    out,
                );
            }
        }
        _ if a == b => {}
        _ => out.push(format!("    {path}: {a} -> {b}")),
    }
}

/// Fails with the rows that only one of the two has, a few of each table.
pub fn assert_same(before: &Dump, now: &Dump, context: &dyn Fn() -> String) {
    if before == now {
        return;
    }
    let mut out = Vec::new();
    let tables: BTreeSet<&String> = before.keys().chain(now.keys()).collect();
    for table in tables {
        let empty = Vec::new();
        let a = before.get(table).unwrap_or(&empty);
        let b = now.get(table).unwrap_or(&empty);
        let only = |rows: &[String], others: &[String]| -> Vec<String> {
            let mut rows: Vec<String> = rows
                .iter()
                .filter(|r| !others.contains(r))
                .cloned()
                .collect();
            // First the rows that differ in more than what their ids are connected to.
            let plain = |row: &str| replaced(row, |_| "<id>".to_owned());
            let others: Vec<String> = others.iter().map(|r| plain(r)).collect();
            rows.sort_by_key(|r| others.contains(&plain(r)));
            rows.truncate(3);
            rows
        };
        let (gone, come) = (only(a, b), only(b, a));
        if gone.is_empty() && come.is_empty() && a.len() == b.len() {
            continue;
        }
        out.push(format!("{table}: {} rows and {} rows", a.len(), b.len()));
        for row in &gone {
            out.push(format!("- {row}"));
        }
        for row in &come {
            out.push(format!("+ {row}"));
        }
        for (x, y) in gone.iter().zip(&come) {
            let json = |row: &str| -> Value {
                let start = row.find('{').unwrap_or(0);
                serde_json::from_str(&row[start..]).unwrap_or_default()
            };
            out.push("  first against first:".to_owned());
            differences(&json(x), &json(y), "", &mut out);
        }
    }
    panic!("the databases differ\n{}\n{}", out.join("\n"), context());
}
