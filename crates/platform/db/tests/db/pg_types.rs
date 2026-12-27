//! Round trips of wrapt-core's sqlx impls through real Postgres (plan T11). Needs
//! `WRAPT_TEST_DATABASE_URL`.

// Test helpers outside #[test] functions also unwrap: a failing helper must fail the test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::{PgPool, Row, query, query_scalar, raw_sql};
use wrapt_core::time::{Date, Timestamp};
use wrapt_core::{Version, id};
use wrapt_testkit::TestDb;

id!(
    /// An id type of this test.
    pub ThingId
);

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn date(s: &str) -> Date {
    s.parse().unwrap()
}

fn v(n: i64) -> Version {
    Version::try_from(n).unwrap()
}

async fn pool() -> (TestDb, PgPool) {
    let db = TestDb::empty().await.unwrap();
    let pool = db.admin().clone();
    (db, pool)
}

const TIMESTAMPS: [&str; 6] = [
    "2000-01-01T00:00:00Z",
    "1970-01-01T00:00:00Z",
    "1969-07-20T20:17:40Z",
    "1999-12-31T23:59:59.999999Z",
    "2026-10-20T13:06:11.402123Z",
    "2000-01-01T00:00:00.000001Z",
];

#[tokio::test]
async fn timestamp_binary_round_trip_keeps_microseconds_and_dates_before_2000() {
    let (_db, pool) = pool().await;
    for text in TIMESTAMPS {
        let value = ts(text);
        let back: Timestamp = query_scalar("SELECT $1::timestamptz")
            .bind(value)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(back, value, "{text}");
        // And Postgres read the same instant we sent.
        let micros: i64 =
            query_scalar("SELECT (extract(epoch FROM $1::timestamptz) * 1000000)::int8")
                .bind(value)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(micros, value.as_microsecond(), "{text}");
    }
}

#[tokio::test]
async fn timestamp_text_format_decodes() {
    let (_db, pool) = pool().await;
    // A simple query returns every column in text format.
    let row = raw_sql(
        "SET timezone = 'UTC'; SELECT '2026-10-20 13:06:11.402+00'::timestamptz AS a, \
         '1969-07-20 20:17:40.5+00'::timestamptz AS b",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        row.try_get::<Timestamp, _>("a").unwrap(),
        ts("2026-10-20T13:06:11.402Z")
    );
    assert_eq!(
        row.try_get::<Timestamp, _>("b").unwrap(),
        ts("1969-07-20T20:17:40.5Z")
    );
}

#[tokio::test]
async fn timestamp_text_format_reads_a_non_utc_session() {
    let (_db, pool) = pool().await;
    let mut conn = pool.acquire().await.unwrap();
    let row = raw_sql(
        "SET timezone = 'Europe/Berlin'; SELECT '2026-10-20 13:06:11+00'::timestamptz AS a",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    // Postgres prints `2026-10-20 15:06:11+02`; the instant is the same.
    assert_eq!(
        row.try_get::<Timestamp, _>("a").unwrap(),
        ts("2026-10-20T13:06:11Z")
    );
}

#[tokio::test]
async fn infinite_timestamps_and_dates_are_decode_errors() {
    let (_db, pool) = pool().await;
    for sql in [
        "SELECT 'infinity'::timestamptz",
        "SELECT '-infinity'::timestamptz",
    ] {
        query_scalar::<_, Timestamp>(sql)
            .fetch_one(&pool)
            .await
            .unwrap_err();
        let row = raw_sql(sql).fetch_one(&pool).await.unwrap();
        row.try_get::<Timestamp, _>(0).unwrap_err();
    }
    query_scalar::<_, Date>("SELECT 'infinity'::date")
        .fetch_one(&pool)
        .await
        .unwrap_err();
}

#[tokio::test]
async fn date_round_trips_in_both_formats() {
    let (_db, pool) = pool().await;
    for text in [
        "2000-01-01",
        "1999-12-31",
        "1970-01-01",
        "2026-10-20",
        "1900-02-28",
    ] {
        let value = date(text);
        let back: Date = query_scalar("SELECT $1::date")
            .bind(value)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(back, value, "{text}");
        let shown: String = query_scalar("SELECT $1::date::text")
            .bind(value)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(shown, text);
        let row = raw_sql(sqlx::AssertSqlSafe(format!("SELECT '{text}'::date")))
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(row.try_get::<Date, _>(0).unwrap(), value, "text {text}");
    }
}

#[tokio::test]
async fn version_round_trips_and_rejects_values_below_one() {
    let (_db, pool) = pool().await;
    for n in [1, 2, 41, i64::MAX] {
        let back: Version = query_scalar("SELECT $1::int8")
            .bind(v(n))
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(back, v(n));
    }
    for bad in ["SELECT 0::int8", "SELECT (-5)::int8"] {
        query_scalar::<_, Version>(bad)
            .fetch_one(&pool)
            .await
            .unwrap_err();
        let row = raw_sql(bad).fetch_one(&pool).await.unwrap();
        row.try_get::<Version, _>(0).unwrap_err();
    }
}

#[tokio::test]
async fn an_id_type_round_trips_as_uuid_in_both_formats() {
    let (_db, pool) = pool().await;
    let id = ThingId::new();
    let back: ThingId = query_scalar("SELECT $1::uuid")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(back, id);
    let row = raw_sql(sqlx::AssertSqlSafe(format!("SELECT '{id}'::uuid")))
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(row.try_get::<ThingId, _>(0).unwrap(), id);
}

#[tokio::test]
async fn columns_round_trip_through_a_table() {
    let (_db, pool) = pool().await;
    raw_sql(
        "CREATE TABLE t (id uuid PRIMARY KEY, version bigint NOT NULL, at timestamptz NOT NULL, \
         due date NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let id = ThingId::new();
    query("INSERT INTO t VALUES ($1, $2, $3, $4)")
        .bind(id)
        .bind(v(3))
        .bind(ts("1999-12-31T23:59:59.999999Z"))
        .bind(None::<Date>)
        .execute(&pool)
        .await
        .unwrap();
    let row = query("SELECT id, version, at, due FROM t WHERE id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(row.get::<ThingId, _>("id"), id);
    assert_eq!(row.get::<Version, _>("version"), v(3));
    assert_eq!(
        row.get::<Timestamp, _>("at"),
        ts("1999-12-31T23:59:59.999999Z")
    );
    assert_eq!(row.get::<Option<Date>, _>("due"), None);
}

#[tokio::test]
async fn arrays_round_trip_and_work_with_any() {
    let (_db, pool) = pool().await;

    let stamps: Vec<Timestamp> = TIMESTAMPS.iter().map(|t| ts(t)).collect();
    let back: Vec<Timestamp> = query_scalar("SELECT $1::timestamptz[]")
        .bind(&stamps)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(back, stamps);
    let hits: i64 = query_scalar(
        "SELECT count(*) FROM (VALUES ('1969-07-20T20:17:40Z'::timestamptz), \
         ('2026-10-20T13:06:11.402123Z'), ('2030-01-01T00:00:00Z')) t(v) WHERE v = ANY($1)",
    )
    .bind(&stamps)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(hits, 2);

    let dates = vec![date("1999-12-31"), date("2000-01-01"), date("2026-10-20")];
    let back: Vec<Date> = query_scalar("SELECT $1::date[]")
        .bind(&dates)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(back, dates);
    let hits: i64 = query_scalar(
        "SELECT count(*) FROM (VALUES ('1999-12-31'::date), ('2001-01-01')) t(v) WHERE v = ANY($1)",
    )
    .bind(&dates)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(hits, 1);

    let versions = vec![v(1), v(2), v(9)];
    let back: Vec<Version> = query_scalar("SELECT $1::int8[]")
        .bind(&versions)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(back, versions);
    let hits: i64 = query_scalar("SELECT count(*) FROM generate_series(1, 10) g WHERE g = ANY($1)")
        .bind(&versions)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(hits, 3);

    let ids = vec![ThingId::new(), ThingId::new()];
    let back: Vec<ThingId> = query_scalar("SELECT $1::uuid[]")
        .bind(&ids)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(back, ids);
    let hits: i64 = query_scalar(
        "SELECT count(*) FROM (VALUES ($2::uuid), (gen_random_uuid())) t(v) WHERE v = ANY($1)",
    )
    .bind(&ids)
    .bind(ids[1])
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(hits, 1);

    // Text format arrays decode too.
    let row = raw_sql(
        "SELECT ARRAY['2026-10-20 13:06:11.402+00'::timestamptz, '1969-07-20 20:17:40+00'] AS a",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let got: Vec<Timestamp> = row.try_get("a").unwrap();
    assert_eq!(
        got,
        vec![ts("2026-10-20T13:06:11.402Z"), ts("1969-07-20T20:17:40Z")]
    );
}
