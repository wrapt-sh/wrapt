//! Helpers shared by the privacy end-to-end tests (SV7 G8): signed-in fictional people, JSON
//! calls, the Notes collaboration leader and the scan of every text column for a subject.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_http::HttpApp;
use wrapt_identity::{SeedUser, SignInMethod, StartSession};

use super::privacy::PrivacyApi;
use super::{APP_ORIGIN, authenticate, send};

/// A fictional member with a session.
pub struct Person {
    pub id: UserId,
    pub cookie: String,
    pub csrf: String,
}

pub async fn person(p: &PrivacyApi, id: UserId, email: &str, handle: &str, name: &str) -> Person {
    let t = p.t();
    t.app
        .platform
        .identity
        .seed_users(&[SeedUser {
            id,
            email,
            handle,
            display_name: name,
            role: Role::Member,
        }])
        .await
        .unwrap();
    login(p, id).await
}

/// A session for a user that exists.
pub async fn login(p: &PrivacyApi, id: UserId) -> Person {
    let t = p.t();
    let session = t
        .app
        .platform
        .identity
        .start_session(StartSession {
            // A fresh sign-in: the admin routes ask for a step-up.
            auth_time: Some(wrapt_core::time::Clock::now(&*t.clock)),
            ..StartSession::new(id, SignInMethod::Dev)
        })
        .await
        .unwrap();
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Person { id, cookie, csrf }
}

pub fn request(
    cookie: &str,
    csrf: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Request<Body> {
    let builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, APP_ORIGIN)
        .header("x-csrf-token", csrf);
    match body {
        Some(body) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(body).unwrap()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    }
}

/// One request as `who`; the answer is the status and the JSON body (null when empty).
pub async fn call(
    app: &HttpApp,
    who: &Person,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let response = send(
        app,
        request(&who.cookie, &who.csrf, method, path, body.as_ref()),
        None,
    )
    .await;
    let status = response.status().as_u16();
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

pub async fn ok(
    app: &HttpApp,
    who: &Person,
    method: &str,
    path: &str,
    body: Value,
    want: u16,
) -> Value {
    let (status, value) = call(app, who, method, path, Some(body)).await;
    assert_eq!(status, want, "{method} {path}: {value}");
    value
}

/// Starts the Notes collaboration leader of the app, as a server process does.
pub fn start_leader(p: &PrivacyApi) -> (HttpApp, CancellationToken) {
    let (http, tasks) = super::http_app_with_extensions(p.t());
    let stop = CancellationToken::new();
    tokio::spawn(wrapt_app::supervise::supervise(
        stop.clone(),
        Duration::from_secs(5),
        tasks,
    ));
    (http, stop)
}

/// Every column of every base table that can hold text, as `(schema, table, column, type)`.
pub async fn text_columns(p: &PrivacyApi) -> Vec<(String, String, String, String)> {
    sqlx::query_as(
        "SELECT c.table_schema::text, c.table_name::text, c.column_name::text, c.udt_name::text \
         FROM information_schema.columns c \
         JOIN information_schema.tables t \
           ON t.table_schema = c.table_schema AND t.table_name = c.table_name \
         WHERE t.table_type = 'BASE TABLE' \
           AND c.table_schema NOT IN ('pg_catalog', 'information_schema', 'public') \
           AND c.table_schema NOT LIKE 'pg\\_%' \
           AND c.table_name <> '_sqlx_migrations' \
           AND c.udt_name IN ('text', 'varchar', 'bpchar', 'citext', 'json', 'jsonb', 'bytea', \
                              '_text', '_varchar', 'tsvector') \
         ORDER BY 1, 2, c.ordinal_position",
    )
    .fetch_all(p.t().test.admin())
    .await
    .unwrap()
}

/// The case-insensitive regular expression of the subject's identifiers. The handle matches as
/// a whole token: `@rowan` is a leak, `@rowanberry` and the pseudonym `@erased-<hex>` are not.
pub fn needle(email: &str, name: &str, handle: &str) -> String {
    let quote = |s: &str| s.replace('.', "\\.").replace('@', "\\@");
    format!(
        "{}|{}|(^|[^[:alnum:]_-]){}($|[^[:alnum:]_-])",
        quote(email),
        name,
        quote(handle)
    )
}

/// Every `schema.table.column` holding a match of the subject's identifiers, with the number of
/// rows.
/// A table (`schema`, `name`) and its scanned columns (`name`, `udt`).
type TableColumns = ((String, String), Vec<(String, String)>);

pub async fn leaks(p: &PrivacyApi, pattern: &str) -> Vec<String> {
    // One query per table, one `count(*) FILTER` per column: the same scan as a query per
    // column, with far fewer round trips.
    let mut tables: Vec<TableColumns> = Vec::new();
    for (schema, table, column, udt) in text_columns(p).await {
        match tables.last_mut() {
            Some((key, cols)) if key.0 == schema && key.1 == table => cols.push((column, udt)),
            _ => tables.push(((schema, table), vec![(column, udt)])),
        }
    }
    let mut out = Vec::new();
    for ((schema, table), cols) in tables {
        let counts: Vec<String> = cols
            .iter()
            .map(|(column, udt)| {
                // A bytea is scanned as text only when it is uncompressed; others never match.
                let expr = match udt.as_str() {
                    "bytea" => format!("encode(\"{column}\", 'escape')"),
                    _ => format!("\"{column}\"::text"),
                };
                format!("count(*) FILTER (WHERE {expr} ~* $1)")
            })
            .collect();
        let sql = format!(
            "SELECT ARRAY[{}]::bigint[] FROM \"{schema}\".\"{table}\"",
            counts.join(", ")
        );
        let ns: Vec<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(pattern)
            .fetch_one(p.t().test.admin())
            .await
            .unwrap_or_else(|e| panic!("{schema}.{table}: {e}"));
        for ((column, udt), n) in cols.iter().zip(ns) {
            if n > 0 {
                out.push(format!("{schema}.{table}.{column} ({udt}): {n} row(s)"));
            }
        }
    }
    out
}

pub async fn fetch(p: &PrivacyApi, who: &Person, path: &str) -> Value {
    let (status, value) = call(&p.api.app, who, "GET", path, None).await;
    assert_eq!(status, 200, "{path}: {value}");
    value
}

/// Cancels the token when dropped.
pub struct Guard(CancellationToken);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

pub fn scopeguard(token: CancellationToken) -> Guard {
    Guard(token)
}
