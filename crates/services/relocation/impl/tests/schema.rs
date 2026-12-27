//! The `relocation` schema (plan D1, D9) against a real server: one instance row, at most one
//! open attempt and receive, the state vocabulary of the Rust enums equal to the CHECK lists, no
//! secret column in clear, and the app role's reach. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::{AssertSqlSafe, PgConnection, query, query_scalar, raw_sql};
use wrapt_relocation_api::{
    AddressKind, AttemptState, Mode, ReceiveState, ServerProvider, ServerState, Step,
    ThreadDecision, Via,
};
use wrapt_testkit::TestDb;

async fn db() -> (TestDb, PgConnection) {
    let db = TestDb::new().await.unwrap();
    let conn = db.connect_admin().await.unwrap();
    (db, conn)
}

fn attempt_sql(id: &str, state: &str, failed_step: &str) -> String {
    format!(
        "INSERT INTO relocation.attempt (id, state, failed_step, created_at, updated_at) \
         VALUES ('{id}', '{state}', {failed_step}, now(), now())"
    )
}

fn receive_sql(id: &str, state: &str, failed_step: &str) -> String {
    format!(
        "INSERT INTO relocation.receive (id, state, source_origin, source_release, \
         session_keys_sealed, session_keys_nonce, transcript_hash, failed_step, claimed_at, updated_at) \
         VALUES ('{id}', '{state}', 'https://old.example', '1.0.0', '\\x00', '\\x00', '\\x00', {failed_step}, now(), now())"
    )
}

async fn run(conn: &mut PgConnection, sql: &str) -> Result<(), sqlx::Error> {
    raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(conn)
        .await
        .map(|_| ())
}

fn is_check_or_unique(e: &sqlx::Error) -> Option<String> {
    e.as_database_error()
        .and_then(|d| d.code().map(|c| c.to_string()))
}

#[tokio::test]
async fn there_is_exactly_one_instance_row_in_normal_mode_and_it_cannot_be_duplicated() {
    let (_db, mut conn) = db().await;
    let (mode, n): (String, i64) = sqlx::query_as(
        "SELECT (SELECT mode FROM relocation.instance), count(*) FROM relocation.instance",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!((mode.as_str(), n), ("normal", 1));
    let dup = run(
        &mut conn,
        "INSERT INTO relocation.instance (singleton) VALUES (true)",
    )
    .await
    .unwrap_err();
    assert_eq!(is_check_or_unique(&dup).as_deref(), Some("23505"));
    let not_singleton = run(
        &mut conn,
        "INSERT INTO relocation.instance (singleton) VALUES (false)",
    )
    .await
    .unwrap_err();
    assert_eq!(is_check_or_unique(&not_singleton).as_deref(), Some("23514"));
    // `moved` needs its marker.
    let bare = run(&mut conn, "UPDATE relocation.instance SET mode = 'moved'")
        .await
        .unwrap_err();
    assert_eq!(is_check_or_unique(&bare).as_deref(), Some("23514"));
    run(
        &mut conn,
        "UPDATE relocation.instance SET mode = 'moved', moved_to = 'https://new.example', cutover_at = now()",
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn at_most_one_attempt_is_open_and_moved_and_cancelled_are_over() {
    let (_db, mut conn) = db().await;
    let ids = [
        "0193f1c2-0000-7000-8000-000000000001",
        "0193f1c2-0000-7000-8000-000000000002",
        "0193f1c2-0000-7000-8000-000000000003",
        "0193f1c2-0000-7000-8000-000000000004",
    ];
    run(&mut conn, &attempt_sql(ids[0], "draft", "NULL"))
        .await
        .unwrap();
    let second = run(&mut conn, &attempt_sql(ids[1], "freezing", "NULL"))
        .await
        .unwrap_err();
    assert_eq!(
        is_check_or_unique(&second).as_deref(),
        Some("23505"),
        "{second}"
    );
    // A cancelled attempt is over; a new one may start, and so on through `moved`.
    run(
        &mut conn,
        "UPDATE relocation.attempt SET state = 'cancelled'",
    )
    .await
    .unwrap();
    run(&mut conn, &attempt_sql(ids[1], "failed", "'exporting'"))
        .await
        .unwrap();
    assert!(
        run(&mut conn, &attempt_sql(ids[2], "draft", "NULL"))
            .await
            .is_err()
    );
    run(&mut conn, "UPDATE relocation.attempt SET state = 'moved' WHERE id = '0193f1c2-0000-7000-8000-000000000002'")
        .await
        .unwrap();
    run(&mut conn, &attempt_sql(ids[3], "draft", "NULL"))
        .await
        .unwrap();
    // A failed attempt must name its step.
    run(
        &mut conn,
        "UPDATE relocation.attempt SET state = 'cancelled'",
    )
    .await
    .unwrap();
    let no_step = run(&mut conn, &attempt_sql(ids[2], "failed", "NULL"))
        .await
        .unwrap_err();
    assert_eq!(is_check_or_unique(&no_step).as_deref(), Some("23514"));
}

#[tokio::test]
async fn at_most_one_receive_is_open() {
    let (_db, mut conn) = db().await;
    let a = "0193f1c2-0000-7000-8000-0000000000a1";
    let b = "0193f1c2-0000-7000-8000-0000000000a2";
    run(&mut conn, &receive_sql(a, "claimed", "NULL"))
        .await
        .unwrap();
    let second = run(&mut conn, &receive_sql(b, "claimed", "NULL"))
        .await
        .unwrap_err();
    assert_eq!(is_check_or_unique(&second).as_deref(), Some("23505"));
    for over in ["committed", "released", "aborted"] {
        run(
            &mut conn,
            &format!("UPDATE relocation.receive SET state = '{over}'"),
        )
        .await
        .unwrap();
        run(&mut conn, &receive_sql(b, "claimed", "NULL"))
            .await
            .unwrap();
        run(
            &mut conn,
            &format!("DELETE FROM relocation.receive WHERE id = '{b}'"),
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn the_rust_vocabulary_is_exactly_what_the_check_constraints_accept() {
    let (_db, mut conn) = db().await;
    let id = "0193f1c2-0000-7000-8000-0000000000b1";
    for state in AttemptState::ALL {
        let step = if *state == AttemptState::Failed {
            "'exporting'"
        } else {
            "NULL"
        };
        run(&mut conn, &attempt_sql(id, state.as_str(), step))
            .await
            .unwrap_or_else(|e| panic!("attempt state {state}: {e}"));
        run(
            &mut conn,
            &format!("DELETE FROM relocation.attempt WHERE id = '{id}'"),
        )
        .await
        .unwrap();
    }
    assert!(
        run(&mut conn, &attempt_sql(id, "paused", "NULL"))
            .await
            .is_err()
    );
    for step in Step::ALL {
        run(&mut conn, &attempt_sql(id, "failed", &format!("'{step}'")))
            .await
            .unwrap_or_else(|e| panic!("step {step}: {e}"));
        run(
            &mut conn,
            &format!("DELETE FROM relocation.attempt WHERE id = '{id}'"),
        )
        .await
        .unwrap();
    }
    assert!(
        run(&mut conn, &attempt_sql(id, "failed", "'cleanup'"))
            .await
            .is_err()
    );
    for state in ReceiveState::ALL {
        let step = if *state == ReceiveState::Failed {
            "'restoring'"
        } else {
            "NULL"
        };
        run(&mut conn, &receive_sql(id, state.as_str(), step))
            .await
            .unwrap_or_else(|e| panic!("receive state {state}: {e}"));
        run(
            &mut conn,
            &format!("DELETE FROM relocation.receive WHERE id = '{id}'"),
        )
        .await
        .unwrap();
    }
    assert!(
        run(&mut conn, &receive_sql(id, "discarded", "NULL"))
            .await
            .is_err()
    );
    for mode in Mode::ALL {
        run(
            &mut conn,
            &format!(
                "UPDATE relocation.instance SET mode = '{mode}', moved_to = 'https://x.example', cutover_at = now()"
            ),
        )
        .await
        .unwrap_or_else(|e| panic!("mode {mode}: {e}"));
    }
    // Threads: the decisions.
    run(&mut conn, &attempt_sql(id, "draft", "NULL"))
        .await
        .unwrap();
    for decision in ThreadDecision::ALL {
        run(
            &mut conn,
            &format!(
                "INSERT INTO relocation.thread_decision (attempt_id, thread_key, decision, decided_at) \
                 VALUES ('{id}', 'TH-{decision}', '{decision}', now())"
            ),
        )
        .await
        .unwrap_or_else(|e| panic!("decision {decision}: {e}"));
    }
    assert!(
        run(
            &mut conn,
            &format!("INSERT INTO relocation.thread_decision (attempt_id, thread_key, decision, decided_at) VALUES ('{id}', 'TH-9', 'ignore', now())"),
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn no_secret_column_is_stored_in_clear() {
    let (_db, mut conn) = db().await;
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT table_name::text, column_name::text, data_type::text \
         FROM information_schema.columns WHERE table_schema = 'relocation' ORDER BY 1, ordinal_position",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();
    assert!(rows.len() > 60, "{}", rows.len());
    let secretish = [
        "secret",
        "password",
        "token",
        "verifier",
        "session_keys",
        "dk",
        "link",
        "value",
        "key_material",
    ];
    for (table, column, data_type) in &rows {
        let sealed = column.ends_with("_sealed");
        let nonce = column.ends_with("_nonce");
        let looks_secret = secretish
            .iter()
            .any(|w| column.split('_').any(|part| part == *w));
        if looks_secret {
            assert!(
                sealed || nonce,
                "{table}.{column} looks secret and is not sealed"
            );
        }
        if sealed || nonce {
            assert_eq!(data_type, "bytea", "{table}.{column}");
        }
        if sealed {
            let partner = column.replace("_sealed", "_nonce");
            assert!(
                rows.iter().any(|(t, c, _)| t == table && *c == partner),
                "{table}.{column} has no nonce column"
            );
        }
    }
    // The sealed columns the plan names exist.
    for (table, column) in [
        ("attempt", "session_keys_sealed"),
        ("attempt", "dk_sealed"),
        ("receive", "session_keys_sealed"),
        ("receive", "wrapped_dk_sealed"),
        ("key", "value_sealed"),
        ("link", "link_sealed"),
        ("provider_test", "verifier_sealed"),
    ] {
        assert!(
            rows.iter().any(|(t, c, _)| t == table && c == column),
            "{table}.{column}"
        );
    }
}

#[tokio::test]
async fn the_app_role_reaches_the_schema_through_its_schema_role_and_nothing_leaves_it() {
    let (_db, mut conn) = db().await;
    run(&mut conn, "SET ROLE harness_app").await.unwrap();
    run(&mut conn, "SET ROLE harness_relocation").await.unwrap();
    let mode: String = query_scalar("SELECT mode FROM relocation.instance")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(mode, "normal");
    query("UPDATE relocation.instance SET updated_at = now()")
        .execute(&mut conn)
        .await
        .unwrap();
    run(
        &mut conn,
        &attempt_sql("0193f1c2-0000-7000-8000-0000000000c1", "draft", "NULL"),
    )
    .await
    .unwrap();
    // The schema has no foreign key out of it: its tables reference only each other.
    run(&mut conn, "RESET ROLE").await.unwrap();
    let outside: i64 = query_scalar(
        "SELECT count(*) FROM pg_constraint c JOIN pg_class t ON t.oid = c.conrelid \
         JOIN pg_namespace n ON n.oid = t.relnamespace JOIN pg_class f ON f.oid = c.confrelid \
         JOIN pg_namespace fn ON fn.oid = f.relnamespace \
         WHERE c.contype = 'f' AND n.nspname = 'relocation' AND fn.nspname <> 'relocation'",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(outside, 0);
}

fn server_sql(id: &str, provider: &str, kind: &str, state: &str) -> String {
    format!(
        "INSERT INTO relocation.server (id, provider, name, address, files_address, address_kind, \
         state, code_expires_at, tag, created_at, updated_at) \
         VALUES ('{id}', '{provider}', 'box-{state}', 'https://a.example', 'https://files.a.example', \
         '{kind}', '{state}', now(), 't', now(), now())"
    )
}

#[tokio::test]
async fn the_server_vocabulary_is_exactly_what_the_check_constraints_accept() {
    let (_db, mut conn) = db().await;
    let id = "0193f1c2-0000-7000-8000-0000000000c1";
    for state in ServerState::ALL {
        run(&mut conn, &server_sql(id, "own", "domain", state.as_str()))
            .await
            .unwrap_or_else(|e| panic!("server state {}: {e}", state.as_str()));
        run(
            &mut conn,
            &format!("DELETE FROM relocation.server WHERE id = '{id}'"),
        )
        .await
        .unwrap();
    }
    for provider in ServerProvider::ALL {
        run(
            &mut conn,
            &server_sql(id, provider.as_str(), "domain", "requested"),
        )
        .await
        .unwrap_or_else(|e| panic!("provider {}: {e}", provider.as_str()));
        run(
            &mut conn,
            &format!("DELETE FROM relocation.server WHERE id = '{id}'"),
        )
        .await
        .unwrap();
    }
    for kind in AddressKind::ALL {
        run(
            &mut conn,
            &server_sql(id, "own", kind.as_str(), "requested"),
        )
        .await
        .unwrap_or_else(|e| panic!("address kind {}: {e}", kind.as_str()));
        run(
            &mut conn,
            &format!("DELETE FROM relocation.server WHERE id = '{id}'"),
        )
        .await
        .unwrap();
    }
    for via in Via::ALL {
        run(
            &mut conn,
            &format!(
                "INSERT INTO relocation.attempt (id, state, via, created_at, updated_at) \
                 VALUES ('{id}', 'draft', '{}', now(), now())",
                via.as_str()
            ),
        )
        .await
        .unwrap_or_else(|e| panic!("via {}: {e}", via.as_str()));
        run(
            &mut conn,
            &format!("DELETE FROM relocation.attempt WHERE id = '{id}'"),
        )
        .await
        .unwrap();
    }
    assert!(
        run(&mut conn, &server_sql(id, "azure", "domain", "requested"))
            .await
            .is_err()
    );
    assert!(
        run(&mut conn, &server_sql(id, "own", "domain", "paused"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn one_live_server_holds_a_name_and_a_settled_one_frees_it() {
    let (_db, mut conn) = db().await;
    let a = "0193f1c2-0000-7000-8000-0000000000c2";
    let b = "0193f1c2-0000-7000-8000-0000000000c3";
    let named = |id: &str, state: &str| {
        server_sql(id, "own", "domain", state).replace(&format!("box-{state}"), "wrapt-home")
    };
    run(&mut conn, &named(a, "waiting_tls")).await.unwrap();
    assert!(
        run(&mut conn, &named(b, "requested")).await.is_err(),
        "a live server holds the name"
    );
    run(
        &mut conn,
        &format!("UPDATE relocation.server SET state = 'failed' WHERE id = '{a}'"),
    )
    .await
    .unwrap();
    run(&mut conn, &named(b, "requested")).await.unwrap();
}
