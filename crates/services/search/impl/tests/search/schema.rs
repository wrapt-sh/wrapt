//! The search schema (plan T2.2): accent-insensitive text search configurations, the weights of
//! `tsv`, and the trigram indexes that serve `<%`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::{PgPool, query, query_scalar};
use uuid::Uuid;
use wrapt_testkit::TestDb;

async fn insert(pool: &PgPool, reference: &str, title: &str, body: &str, keywords: &[&str]) {
    let keywords: Vec<String> = keywords.iter().map(|k| k.to_uppercase()).collect();
    query(
        "INSERT INTO search.document (doc_id, entity_id, ref, module, kind, part, title, body, \
           keywords, keyword_text, visibility, updated_at, source_version, doc_sha256) \
         VALUES ($1, $2, $3, 'widgets', 'widget', 'main', $4, $5, $6, $7, 'org', now(), 1, '\\x00')",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .bind(reference)
    .bind(title)
    .bind(body)
    .bind(&keywords)
    .bind(keywords.join(" "))
    .execute(pool)
    .await
    .unwrap();
}

async fn matches(pool: &PgPool, config: &str, query_text: &str, title: &str) -> bool {
    query_scalar(
        "SELECT EXISTS (SELECT 1 FROM search.document \
         WHERE tsv @@ to_tsquery($1::regconfig, $2) AND title = $3)",
    )
    .bind(config)
    .bind(query_text)
    .bind(title)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn accents_are_ignored_in_both_directions() {
    let db = TestDb::new().await.unwrap();
    let pool = db.admin();
    insert(pool, "WG-1", "Caf\u{e9} Munich", "", &[]).await;
    insert(pool, "WG-2", "Cafe Zurich", "", &[]).await;
    insert(pool, "WG-3", "M\u{fc}nchen", "", &[]).await;
    assert!(matches(pool, "search.simple", "cafe", "Caf\u{e9} Munich").await);
    assert!(matches(pool, "search.simple", "caf\u{e9}", "Cafe Zurich").await);
    assert!(matches(pool, "search.simple", "munchen", "M\u{fc}nchen").await);
    assert!(matches(pool, "search.simple", "m\u{fc}nchen", "M\u{fc}nchen").await);
    assert!(!matches(pool, "search.simple", "cafe", "M\u{fc}nchen").await);
    db.close().await.unwrap();
}

#[tokio::test]
async fn the_language_configurations_stem_and_ignore_accents() {
    let db = TestDb::new().await.unwrap();
    let pool = db.admin();
    for (config, text, probe) in [
        ("search.english", "Running pilots", "pilot"),
        ("search.german", "Die H\u{e4}user", "hauser"),
        (
            "search.russian",
            "\u{41f}\u{438}\u{43b}\u{43e}\u{442}\u{44b}",
            "\u{43f}\u{438}\u{43b}\u{43e}\u{442}",
        ),
    ] {
        let cfg_matches: bool =
            query_scalar("SELECT to_tsvector($1::regconfig, $2) @@ to_tsquery($1::regconfig, $3)")
                .bind(config)
                .bind(text)
                .bind(probe)
                .fetch_one(pool)
                .await
                .unwrap();
        assert!(cfg_matches, "{config}: {text} vs {probe}");
    }
    db.close().await.unwrap();
}

#[tokio::test]
async fn title_weighs_a_and_body_weighs_c() {
    let db = TestDb::new().await.unwrap();
    let pool = db.admin();
    insert(
        pool,
        "WG-1",
        "Northwind pilot",
        "Reviewers want the roadmap",
        &["LEGACY-77"],
    )
    .await;
    let tsv: String = query_scalar("SELECT tsv::text FROM search.document")
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(tsv.contains("'northwind':1A"), "{tsv}");
    assert!(tsv.contains("'pilot':2A"), "{tsv}");
    assert!(tsv.contains("'roadmap':8C"), "{tsv}");
    assert!(tsv.contains("'legacy':"), "{tsv}");
    let keyword_weight: bool =
        query_scalar("SELECT tsv @@ to_tsquery('search.simple', 'legacy:A') FROM search.document")
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(keyword_weight, "keywords weigh A: {tsv}");
    db.close().await.unwrap();
}

#[tokio::test]
async fn the_trigram_indexes_serve_word_similarity() {
    let db = TestDb::new().await.unwrap();
    let pool = db.admin();
    for i in 0..30 {
        insert(
            pool,
            &format!("WG-{i}"),
            &format!("Title number {i}"),
            "",
            &[&format!("alias-{i}")],
        )
        .await;
    }
    query("ANALYZE search.document")
        .execute(pool)
        .await
        .unwrap();
    for (column, index) in [
        ("title", "document_title_trgm_idx"),
        ("keyword_text", "document_keyword_text_trgm_idx"),
        ("ref", "document_ref_trgm_idx"),
    ] {
        let mut conn = pool.acquire().await.unwrap();
        query("SET enable_seqscan = off")
            .execute(&mut *conn)
            .await
            .unwrap();
        let plan: Vec<String> = query_scalar(sqlx::AssertSqlSafe(format!(
            "EXPLAIN SELECT doc_id FROM search.document WHERE 'nortwind' <% {column}"
        )))
        .fetch_all(&mut *conn)
        .await
        .unwrap();
        let plan = plan.join("\n");
        assert!(plan.contains(index), "{column}: {plan}");
    }
    db.close().await.unwrap();
}

#[tokio::test]
async fn the_tables_enforce_their_checks() {
    let db = TestDb::new().await.unwrap();
    let pool = db.admin();
    let bad_part = query(
        "INSERT INTO search.document (doc_id, entity_id, ref, module, kind, part, title, visibility, \
           updated_at, source_version, doc_sha256) \
         VALUES ($1, $1, 'WG-1', 'widgets', 'widget', 'nope', 't', 'org', now(), 1, '\\x00')",
    )
    .bind(Uuid::now_v7())
    .execute(pool)
    .await;
    assert!(bad_part.is_err());
    let bad_visibility = query(
        "INSERT INTO search.document (doc_id, entity_id, ref, module, kind, part, title, visibility, \
           updated_at, source_version, doc_sha256) \
         VALUES ($1, $1, 'WG-1', 'widgets', 'widget', 'main', 't', 'everyone', now(), 1, '\\x00')",
    )
    .bind(Uuid::now_v7())
    .execute(pool)
    .await;
    assert!(bad_visibility.is_err());
    let bad_lang = query(
        "INSERT INTO search.document (doc_id, entity_id, ref, module, kind, part, title, visibility, \
           updated_at, source_version, doc_sha256, lang) \
         VALUES ($1, $1, 'WG-1', 'widgets', 'widget', 'main', 't', 'org', now(), 1, '\\x00', 'pg_catalog.english')",
    )
    .bind(Uuid::now_v7())
    .execute(pool)
    .await;
    assert!(
        bad_lang.is_err(),
        "lang only takes the four search configurations"
    );
    db.close().await.unwrap();
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `search` table.
#[tokio::test]
async fn search_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: [(&str, &[&str]); 2] = [
        (
            "search.entity_state",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
        (
            "search.document",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.02",
            ],
        ),
    ];
    for (table, expected) in cases {
        let mut options: Vec<String> =
            sqlx::query_scalar("SELECT unnest(reloptions) FROM pg_class WHERE oid = $1::regclass")
                .bind(table)
                .fetch_all(test.admin())
                .await
                .unwrap();
        options.sort();
        let mut expected: Vec<&str> = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(options, expected, "{table}");
    }
}
