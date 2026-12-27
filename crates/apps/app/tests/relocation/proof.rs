//! Shared helpers of the proof tests (OV4f Group E2): the digest of a source database, the scan of
//! every text-like column for secrets, a capture of the tracing output, and fake Postgres tool
//! directories (a dump that fails midway, a restore that fails, tools that log their argv).

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use sqlx::PgPool;

// ------------------------------------------------------------------ the digest

/// Columns whose change is the move's own, by design (plan D2, failure matrix): the queues the
/// freeze paused, the pause cause of loops, the suspension of threads, and the freshness stamps
/// of the sessions the administrator's own calls refresh.
const MOVE_COLUMNS: &[(&str, &str, &str)] = &[
    ("jobs", "queue", "paused"),
    ("jobs", "queue", "updated_at"),
    ("identity", "session", "last_seen_at"),
];

/// Tables the move's own requests touch by design: the administrator's calls are recorded with
/// their idempotency keys, and the sign-in check seeds the registry row of the configuration-
/// managed password provider exactly as the admin's provider list does (plan D5).
const MOVE_TABLES: &[(&str, &str)] = &[("api", "idempotency"), ("identity", "auth_provider")];

fn skipped(schema: &str, table: &str, column: &str) -> bool {
    MOVE_COLUMNS
        .iter()
        .any(|(s, t, c)| *s == schema && *t == table && *c == column)
        || (schema == "loops" && column.starts_with("paused"))
        || (schema == "threads" && (column == "suspended_at" || column == "status"))
}

/// A digest of every table of every schema but `relocation`, by `schema.table`. The audit log is
/// compared without the move's own rows (`move.*`), which are the record of the move.
pub async fn digest(pool: &PgPool) -> BTreeMap<String, String> {
    let tables: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_schema::text, table_name::text FROM information_schema.tables \
         WHERE table_type = 'BASE TABLE' \
           AND table_schema NOT IN ('pg_catalog', 'information_schema', 'relocation') \
         ORDER BY 1, 2",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let mut out = BTreeMap::new();
    for (schema, table) in tables {
        let columns: Vec<String> = sqlx::query_scalar(
            "SELECT column_name::text FROM information_schema.columns \
             WHERE table_schema = $1 AND table_name = $2 ORDER BY ordinal_position",
        )
        .bind(&schema)
        .bind(&table)
        .fetch_all(pool)
        .await
        .unwrap();
        if MOVE_TABLES.contains(&(schema.as_str(), table.as_str())) {
            continue;
        }
        let list: Vec<String> = columns
            .iter()
            .filter(|c| !skipped(&schema, &table, c))
            .map(|c| format!("t.\"{c}\""))
            .collect();
        if list.is_empty() {
            continue;
        }
        let filter = if schema == "audit" && table.starts_with("entry") {
            "WHERE t.action NOT LIKE 'move.%' AND t.action NOT LIKE '%\\_for\\_move'"
        } else {
            ""
        };
        let sql = format!(
            "SELECT md5(coalesce(string_agg(r, '|' ORDER BY r), '')) FROM \
             (SELECT row({})::text AS r FROM \"{schema}\".\"{table}\" t {filter}) x",
            list.join(", ")
        );
        let value: String = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_one(pool)
            .await
            .unwrap_or_else(|e| panic!("digest of {schema}.{table}: {e}"));
        out.insert(format!("{schema}.{table}"), value);
    }
    out
}

/// The tables whose digests differ.
pub fn differing(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut out = Vec::new();
    for (table, value) in before {
        match after.get(table) {
            Some(other) if other == value => {}
            _ => out.push(table.clone()),
        }
    }
    for table in after.keys() {
        if !before.contains_key(table) {
            out.push(table.clone());
        }
    }
    out
}

// ------------------------------------------------------------------ the secrets scan

/// Everything one secret can look like in a log, an argument list or a column.
#[derive(Default, Clone)]
pub struct Needles {
    /// Text forms.
    pub text: Vec<String>,
    /// Raw bytes (checked in `bytea` columns and in binary data).
    pub raw: Vec<Vec<u8>>,
}

impl Needles {
    /// A secret given as text (a configured value, a code, a link). When the text is base64 of
    /// some bytes, those bytes and their other encodings are included too.
    pub fn text(mut self, value: &str) -> Self {
        let value = value.trim();
        if value.len() >= 8 {
            self.text.push(value.to_owned());
            for engine in [&STANDARD, &URL_SAFE_NO_PAD] {
                if let Ok(bytes) = engine.decode(value.trim_end_matches('='))
                    && bytes.len() >= 16
                {
                    self = self.bytes(&bytes);
                }
            }
        }
        self
    }

    /// A secret given as bytes (a data key, a session key).
    pub fn bytes(mut self, value: &[u8]) -> Self {
        if value.len() >= 16 {
            self.raw.push(value.to_vec());
            self.text.push(STANDARD.encode(value));
            self.text.push(URL_SAFE_NO_PAD.encode(value));
            self.text.push(hex(value));
        }
        self
    }

    /// The pieces of a link: the whole link and every long token in it.
    pub fn link(mut self, url: &str) -> Self {
        self.text.push(url.to_owned());
        for piece in url.split(['/', '=', '#', '?', '&']) {
            if piece.len() >= 20 && !piece.contains('.') {
                self.text.push(piece.to_owned());
            }
        }
        self
    }

    pub fn extend(&mut self, other: Needles) {
        self.text.extend(other.text);
        self.raw.extend(other.raw);
    }

    fn all_bytes(&self) -> Vec<Vec<u8>> {
        let mut out: Vec<Vec<u8>> = self.text.iter().map(|t| t.as_bytes().to_vec()).collect();
        out.extend(self.raw.iter().cloned());
        out.sort();
        out.dedup();
        out
    }

    /// The names of the needles found in `haystack` (as a short label, never the value).
    pub fn found_in(&self, haystack: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        for (i, needle) in self.all_bytes().iter().enumerate() {
            if !needle.is_empty()
                && haystack
                    .windows(needle.len())
                    .any(|w| w == needle.as_slice())
            {
                out.push(format!("needle #{i} ({} bytes)", needle.len()));
            }
        }
        out
    }
}

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Every text, varchar, jsonb, json, bytea and text-array column of every schema of `pool`'s
/// database that holds any of `needles`: `schema.table.column`.
pub async fn leaks(pool: &PgPool, needles: &Needles) -> Vec<String> {
    let columns: Vec<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT c.table_schema::text, c.table_name::text, c.column_name::text, \
                c.data_type::text, c.udt_name::text \
         FROM information_schema.columns c \
         JOIN information_schema.tables t \
           ON t.table_schema = c.table_schema AND t.table_name = c.table_name \
         WHERE t.table_type = 'BASE TABLE' \
           AND c.table_schema NOT IN ('pg_catalog', 'information_schema') \
         ORDER BY 1, 2, 3",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let all = needles.all_bytes();
    let mut found = Vec::new();
    let mut has_rows: Option<((String, String), bool)> = None;
    for (schema, table, column, data_type, udt) in columns {
        // A table with no rows holds nothing (and most tables of a test database are empty).
        let this = (schema.clone(), table.clone());
        let filled = match &has_rows {
            Some((key, filled)) if *key == this => *filled,
            _ => {
                let sql = format!("SELECT EXISTS (SELECT 1 FROM \"{schema}\".\"{table}\")");
                let filled: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .fetch_one(pool)
                    .await
                    .unwrap();
                has_rows = Some((this, filled));
                filled
            }
        };
        if !filled {
            continue;
        }
        let expr = match (data_type.as_str(), udt.as_str()) {
            ("bytea", _) => format!("t.\"{column}\""),
            ("text" | "character varying" | "character" | "jsonb" | "json", _)
            | ("USER-DEFINED", "citext") => format!("convert_to(t.\"{column}\"::text, 'UTF8')"),
            ("ARRAY", "_text" | "_varchar") => {
                format!("convert_to(array_to_string(t.\"{column}\", E'\\n'), 'UTF8')")
            }
            _ => continue,
        };
        let sql = format!(
            "SELECT count(*) FROM \"{schema}\".\"{table}\" t, unnest($1::bytea[]) AS needles_x(needle_x) \
             WHERE position(needles_x.needle_x in {expr}) > 0"
        );
        let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(&all)
            .fetch_one(pool)
            .await
            .unwrap_or_else(|e| panic!("scan of {schema}.{table}.{column}: {e}"));
        if count > 0 {
            found.push(format!("{schema}.{table}.{column} ({count} rows)"));
        }
    }
    found
}

// ------------------------------------------------------------------ tracing capture

/// A buffer the tracing output of the whole process goes to.
#[derive(Clone, Default)]
pub struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl LogBuffer {
    pub fn text(&self) -> Vec<u8> {
        self.0.lock().unwrap().clone()
    }

    /// Installs a global subscriber that writes every event (debug and above, all crates) into
    /// the buffer. Each test is its own process under nextest, so the subscriber is the test's.
    pub fn install() -> Self {
        let buffer = Self::default();
        let sink = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .with_writer(move || sink.clone())
            .finish();
        let _ = tracing::subscriber::set_global_default(subscriber);
        buffer
    }
}

impl Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// ------------------------------------------------------------------ fake Postgres tools

fn script(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// What a fake tool does.
pub enum Tool {
    /// Runs the real tool.
    Real,
    /// Runs the real tool, writes its arguments to the log file first.
    Logged,
    /// `pg_dump` that prints the first bytes of a real dump, then dies with an error.
    DiesMidway,
    /// A tool that reads its input and exits non-zero with a message.
    Fails,
}

/// A directory with `pg_dump` and `pg_restore` of the given kinds, taken from `real`. Returns it
/// with the path of the argument log the `Logged` kind writes.
pub fn tools(real: &str, dump: &Tool, restore: &Tool) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    for (name, kind) in [("pg_dump", dump), ("pg_restore", restore)] {
        let log = log.display();
        let body = match kind {
            Tool::Real => format!("exec '{real}/{name}' \"$@\""),
            Tool::Logged => {
                format!("echo \"{name} $*\" >> '{log}'\nexec '{real}/{name}' \"$@\"")
            }
            Tool::DiesMidway => format!(
                "echo \"{name} $*\" >> '{log}'\n'{real}/{name}' \"$@\" | head -c 30000\n\
                 echo \"{name}: error: connection to the server was lost\" >&2\nexit 1"
            ),
            Tool::Fails => format!(
                "echo \"{name} $*\" >> '{log}'\ncat > /dev/null\n\
                 echo \"{name}: error: could not execute query\" >&2\nexit 1"
            ),
        };
        script(dir.path(), name, &body);
    }
    (dir, log)
}
