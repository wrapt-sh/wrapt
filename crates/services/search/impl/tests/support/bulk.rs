//! The bulk loader (plan SV1b D7): writes a generated [`Corpus`] into `graph.entity` and
//! `search.document` with `COPY ... FROM STDIN`, in parallel over disjoint entity ranges.
//!
//! It writes exactly what the indexer writes (same `keyword_text`, `lang`, hash and
//! `source_version`); the test `the_loader_writes_what_the_indexer_writes` proves it. The
//! `graph.prefix` rows of the kinds must exist first (`kinds::world` syncs them).
//!
//! Above 100,000 documents (or when forced) the non-primary-key indexes of `search.document` are
//! dropped, rebuilt from their saved `pg_indexes` definitions after the load (in parallel), and
//! both tables get `VACUUM (ANALYZE)`. All connections are admin connections with no statement
//! timeout.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::missing_errors_doc,
    clippy::must_use_candidate,
    clippy::doc_markdown,
    clippy::too_many_lines
)]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection, query_as, raw_sql};
use tokio::task::JoinSet;
use uuid::Uuid;
use wrapt_core::Timestamp;

use super::synth::{Corpus, Entity, GenDoc};

/// Documents above which the indexes are dropped during the load.
pub const DROP_INDEXES_ABOVE: u64 = 100_000;

/// How to load.
#[derive(Debug, Clone)]
pub struct LoadOptions {
    /// Parallel connections.
    pub workers: usize,
    /// Entities per transaction (one chunk is one `COPY` pair).
    pub chunk_entities: u64,
    /// `Some(true)` forces the drop and rebuild of the indexes, `Some(false)` forbids it, `None`
    /// decides by size ([`DROP_INDEXES_ABOVE`]).
    pub drop_indexes: Option<bool>,
    /// `SET maintenance_work_mem` for the index builds, e.g. `"512MB"`.
    pub maintenance_work_mem: Option<String>,
    /// Run `VACUUM (ANALYZE)` afterwards (default true).
    pub vacuum: bool,
}

impl Default for LoadOptions {
    fn default() -> Self {
        Self {
            workers: 4,
            chunk_entities: 2_000,
            drop_indexes: None,
            maintenance_work_mem: None,
            vacuum: true,
        }
    }
}

/// What a load did.
#[derive(Debug, Clone)]
pub struct LoadReport {
    pub entities: u64,
    pub documents: u64,
    pub indexes_dropped: bool,
    /// Generating and copying rows.
    pub rows: Duration,
    /// Rebuilding the indexes.
    pub indexes: Duration,
    /// `VACUUM (ANALYZE)`.
    pub vacuum: Duration,
    pub total: Duration,
}

// ---- COPY text format ----------------------------------------------------------------------

/// Appends `s` escaped for the `COPY` text format (backslash, newline, carriage return, tab and
/// the other C-style escapes), so no field can break a row or read as `\N`.
pub fn copy_field(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\u{b}' => out.push_str("\\v"),
            c => out.push(c),
        }
    }
}

/// Appends the `NULL` marker.
pub fn copy_null(out: &mut String) {
    out.push_str("\\N");
}

/// A Postgres array literal of text elements, every element quoted (`{"a","b c"}`); this is the
/// value of the field, and still goes through [`copy_field`].
pub fn array_literal(items: &[String]) -> String {
    let mut s = String::from("{");
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push('"');
        for c in item.chars() {
            if c == '"' || c == '\\' {
                s.push('\\');
            }
            s.push(c);
        }
        s.push('"');
    }
    s.push('}');
    s
}

fn uuid_array(items: &[Uuid]) -> String {
    array_literal(&items.iter().map(Uuid::to_string).collect::<Vec<_>>())
}

fn field(out: &mut String, s: &str) {
    copy_field(out, s);
    out.push('\t');
}

// ---- rows ----------------------------------------------------------------------------------

/// The canonical form the indexer hashes (`normalize.rs`, `Canon`): the field order is the
/// serialization order.
#[derive(Serialize)]
struct Canon<'a> {
    module: &'a str,
    kind: &'a str,
    reference: &'a str,
    updated_at: Timestamp,
    part: &'static str,
    anchor: &'a Option<Value>,
    title: &'a str,
    subtitle: &'a Option<String>,
    body: &'a str,
    keywords: &'a [String],
    facets: &'a BTreeMap<String, Value>,
    lang: &'static str,
    visibility: &'static str,
    acl_principals: &'a [Uuid],
    data_classes: &'a [String],
    affinity: &'a [Uuid],
    occurred_at: Option<Timestamp>,
}

fn normalized_keywords(doc: &GenDoc) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    for keyword in &doc.keywords {
        let keyword = keyword.trim().to_uppercase();
        if !keyword.is_empty() && !kept.contains(&keyword) {
            kept.push(keyword);
        }
    }
    kept
}

/// One `graph.entity` row.
pub fn write_graph_row(out: &mut String, e: &Entity) {
    let acl = e.acl();
    field(out, &e.id.to_string());
    field(out, e.kind.prefix());
    field(out, &e.number.to_string());
    field(out, e.kind.module());
    field(out, e.kind.entity_type());
    field(out, &e.title);
    field(out, acl.visibility.as_str());
    field(out, &uuid_array(&e.principals));
    match e.data_class {
        Some(c) => copy_field(out, c.as_str()),
        None => copy_null(out),
    }
    out.push('\n');
}

/// The `search.document` rows of one entity, as the indexer would write them.
pub fn write_doc_rows(out: &mut String, e: &Entity, source_version: i64) {
    let acl = e.acl();
    for d in &e.docs {
        let classes: Vec<String> = acl
            .data_classes
            .iter()
            .copied()
            .chain(d.data_class)
            .map(|c| c.as_str().to_owned())
            .collect();
        let keywords = normalized_keywords(d);
        let anchor: Option<Value> = d.anchor.as_ref().map(|a| serde_json::to_value(a).unwrap());
        let canon = Canon {
            module: e.kind.module(),
            kind: e.kind.entity_type(),
            reference: &e.reference,
            updated_at: e.updated_at,
            part: d.part.as_str(),
            anchor: &anchor,
            title: &d.title,
            subtitle: &d.subtitle,
            body: &d.body,
            keywords: &keywords,
            facets: &d.facets,
            lang: d.lang.config(),
            visibility: acl.visibility.as_str(),
            acl_principals: &e.principals,
            data_classes: &classes,
            affinity: &d.affinity,
            occurred_at: d.occurred_at,
        };
        let sha = Sha256::digest(serde_json::to_vec(&canon).unwrap());

        field(out, &d.doc_id.to_string());
        field(out, &e.id.to_string());
        field(out, &e.reference);
        field(out, e.kind.module());
        field(out, e.kind.entity_type());
        field(out, d.part.as_str());
        match &anchor {
            Some(a) => copy_field(out, &serde_json::to_string(a).unwrap()),
            None => copy_null(out),
        }
        out.push('\t');
        field(out, &d.title);
        match &d.subtitle {
            Some(s) => copy_field(out, s),
            None => copy_null(out),
        }
        out.push('\t');
        field(out, &d.body);
        field(out, &array_literal(&keywords));
        field(out, &keywords.join(" "));
        field(out, &serde_json::to_string(&d.facets).unwrap());
        field(out, d.lang.config());
        field(out, acl.visibility.as_str());
        field(out, &uuid_array(&e.principals));
        field(out, &array_literal(&classes));
        field(out, &uuid_array(&d.affinity));
        match d.occurred_at {
            Some(t) => copy_field(out, &t.to_string()),
            None => copy_null(out),
        }
        out.push('\t');
        field(out, &e.updated_at.to_string());
        field(out, &source_version.to_string());
        // bytea hex, escaped once more by the text format
        out.push_str("\\\\x");
        for b in sha.iter() {
            write!(out, "{b:02x}").unwrap();
        }
        out.push('\n');
    }
}

const GRAPH_COPY: &str = "COPY graph.entity (id, prefix, number, module, entity_type, title, \
     visibility, acl_principals, data_class) FROM STDIN";
const DOC_COPY: &str = "COPY search.document (doc_id, entity_id, ref, module, kind, part, anchor, \
     title, subtitle, body, keywords, keyword_text, facets, lang, visibility, acl_principals, \
     data_classes, affinity, occurred_at, updated_at, source_version, doc_sha256) FROM STDIN";

fn protocol(message: impl Into<String>) -> sqlx::Error {
    sqlx::Error::Protocol(message.into())
}

async fn admin_connection(options: &PgConnectOptions) -> Result<PgConnection, sqlx::Error> {
    let mut conn = PgConnection::connect_with(options).await?;
    raw_sql("SET statement_timeout = 0; SET lock_timeout = 0; SET idle_in_transaction_session_timeout = 0")
        .execute(&mut conn)
        .await?;
    Ok(conn)
}

/// The generated text of entities `from..to`: `(graph rows, document rows, documents)`.
pub fn chunk_rows(corpus: &Corpus, from: u64, to: u64) -> (String, String, u64) {
    let (mut graph, mut docs, mut n) = (String::new(), String::new(), 0u64);
    for e in corpus.range(from, to) {
        write_graph_row(&mut graph, &e);
        write_doc_rows(&mut docs, &e, 1);
        n += e.docs.len() as u64;
    }
    (graph, docs, n)
}

/// The non-primary-key index definitions of `search.document`: `(name, definition)`.
pub async fn index_definitions(
    conn: &mut PgConnection,
) -> Result<Vec<(String, String)>, sqlx::Error> {
    query_as(
        "SELECT indexname, indexdef FROM pg_indexes \
         WHERE schemaname = 'search' AND tablename = 'document' \
           AND indexname NOT IN (SELECT c.relname FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid \
                                 WHERE i.indrelid = 'search.document'::regclass AND i.indisprimary) \
         ORDER BY indexname",
    )
    .fetch_all(conn)
    .await
}

/// Loads `corpus` into the database `options` points at (superuser).
pub async fn load(
    options: &PgConnectOptions,
    corpus: &Corpus,
    opts: &LoadOptions,
) -> Result<LoadReport, sqlx::Error> {
    let started = Instant::now();
    let drop = opts
        .drop_indexes
        .unwrap_or(corpus.documents() > DROP_INDEXES_ABOVE);
    let mut control = admin_connection(options).await?;
    let saved = if drop {
        let defs = index_definitions(&mut control).await?;
        for (name, _) in &defs {
            raw_sql(sqlx::AssertSqlSafe(format!("DROP INDEX search.\"{name}\"")))
                .execute(&mut control)
                .await?;
        }
        defs
    } else {
        Vec::new()
    };

    // rows
    let chunk = opts.chunk_entities.max(1);
    let chunks = corpus.entities().div_ceil(chunk);
    let next = Arc::new(AtomicU64::new(0));
    let mut set: JoinSet<Result<(), sqlx::Error>> = JoinSet::new();
    for _ in 0..opts.workers.max(1) {
        let (options, corpus, next) = (options.clone(), corpus.clone(), next.clone());
        set.spawn(async move {
            let mut conn = admin_connection(&options).await?;
            loop {
                let c = next.fetch_add(1, Ordering::SeqCst);
                if c >= chunks {
                    break;
                }
                let (from, to) = (c * chunk, ((c + 1) * chunk).min(corpus.entities()));
                let gen_corpus = corpus.clone();
                let (graph, docs, _) =
                    tokio::task::spawn_blocking(move || chunk_rows(&gen_corpus, from, to))
                        .await
                        .map_err(|e| protocol(format!("generator task: {e}")))?;
                let mut tx = conn.begin().await?;
                for (statement, data) in [(GRAPH_COPY, &graph), (DOC_COPY, &docs)] {
                    let mut copy = tx.copy_in_raw(statement).await?;
                    copy.send(data.as_bytes()).await?;
                    copy.finish().await?;
                }
                tx.commit().await?;
            }
            conn.close().await
        });
    }
    drain(&mut set).await?;
    let rows = started.elapsed();

    // indexes
    let index_started = Instant::now();
    let mut set: JoinSet<Result<(), sqlx::Error>> = JoinSet::new();
    for (_, definition) in saved.iter().cloned() {
        let (options, mem) = (options.clone(), opts.maintenance_work_mem.clone());
        set.spawn(async move {
            let mut conn = admin_connection(&options).await?;
            if let Some(mem) = mem {
                raw_sql(sqlx::AssertSqlSafe(format!(
                    "SET maintenance_work_mem = '{mem}'"
                )))
                .execute(&mut conn)
                .await?;
            }
            raw_sql(sqlx::AssertSqlSafe(definition))
                .execute(&mut conn)
                .await?;
            conn.close().await
        });
    }
    drain(&mut set).await?;
    let indexes = index_started.elapsed();

    // statistics
    let vacuum_started = Instant::now();
    if opts.vacuum {
        raw_sql("VACUUM (ANALYZE) graph.entity")
            .execute(&mut control)
            .await?;
        raw_sql("VACUUM (ANALYZE) search.document")
            .execute(&mut control)
            .await?;
    }
    let vacuum = vacuum_started.elapsed();
    control.close().await?;

    Ok(LoadReport {
        entities: corpus.entities(),
        documents: corpus.documents(),
        indexes_dropped: drop,
        rows,
        indexes,
        vacuum,
        total: started.elapsed(),
    })
}

async fn drain(set: &mut JoinSet<Result<(), sqlx::Error>>) -> Result<(), sqlx::Error> {
    let mut first = None;
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                first.get_or_insert(e);
            }
            Err(e) => {
                first.get_or_insert(protocol(format!("worker task: {e}")));
            }
        }
    }
    first.map_or(Ok(()), Err)
}
