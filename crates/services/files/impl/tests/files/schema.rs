//! The `files` schema (plan D2): its CHECKs, uniqueness and cross-schema foreign keys.
//! Needs `WRAPT_TEST_DATABASE_URL`. Everything here is fictional.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::PgPool;
use uuid::Uuid;
use wrapt_testkit::TestDb;

/// The values a test varies when it inserts a `files.object`.
struct Obj<'a> {
    owner: Uuid,
    user: Uuid,
    key: &'a str,
    status: &'a str,
    purpose: &'a str,
    size: Option<i64>,
    sha256: Option<Vec<u8>>,
}

struct Fx {
    test: TestDb,
    user: Uuid,
    owner: Uuid,
}

impl Fx {
    async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        let user = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, \
             created_at, updated_at) VALUES ($1, 'files@wrapt.example', '@files', \
             'Files Tester', 'member', 'active', now(), now())",
        )
        .bind(user)
        .execute(test.admin())
        .await
        .unwrap();
        let owner = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility) \
             VALUES ($1, 'fx:owner-1', 'fx_widgets', 'widget', 'Owner', 'org')",
        )
        .bind(owner)
        .execute(test.admin())
        .await
        .unwrap();
        Self { test, user, owner }
    }

    fn pool(&self) -> &PgPool {
        self.test.admin()
    }

    async fn insert(&self, o: Obj<'_>) -> Result<Uuid, sqlx::Error> {
        let Obj {
            owner,
            user,
            key,
            status,
            purpose,
            size,
            sha256,
        } = o;
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO files.object (id, bucket, key, owner_ref, owner_id, owner_prefix, purpose, \
             filename, content_type, size_bytes, sha256, status, created_by, created_at, \
             updated_at) \
             VALUES ($1, 'b', $2, 'WID-1', $3, 'widgets/widget/x/', $4, 'report.pdf', 'application/pdf', $5, $6, $7, \
             $8, now(), now())",
        )
        .bind(id)
        .bind(key)
        .bind(owner)
        .bind(purpose)
        .bind(size)
        .bind(sha256)
        .bind(status)
        .bind(user)
        .execute(self.pool())
        .await
        .map(|_| id)
    }

    /// A valid pending attachment of the fixture's owner and user at `key`.
    fn obj<'a>(&self, key: &'a str) -> Obj<'a> {
        Obj {
            owner: self.owner,
            user: self.user,
            key,
            status: "pending",
            purpose: "attachment",
            size: Some(1),
            sha256: None,
        }
    }

    async fn good(&self, key: &str) -> Result<Uuid, sqlx::Error> {
        self.insert(self.obj(key)).await
    }
}

fn violation(err: &sqlx::Error) -> (Option<String>, Option<String>) {
    let db = err.as_database_error().expect("a database error");
    (
        db.code().map(|c| c.to_string()),
        db.constraint().map(ToOwned::to_owned),
    )
}

#[tokio::test]
async fn a_valid_object_inserts_for_every_status() {
    let fx = Fx::new().await;
    for (i, status) in ["pending", "ready", "quarantined", "deleted"]
        .iter()
        .enumerate()
    {
        let key = format!("k{i}");
        fx.insert(Obj {
            status,
            purpose: "image",
            size: Some(0),
            sha256: Some(vec![0u8; 32]),
            ..fx.obj(&key)
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn checks_refuse_bad_values() {
    let fx = Fx::new().await;
    let bad = [
        (
            "bad status",
            Obj {
                status: "archived",
                ..fx.obj("a")
            },
        ),
        (
            "bad purpose",
            Obj {
                purpose: "export",
                ..fx.obj("b")
            },
        ),
        (
            "negative size",
            Obj {
                size: Some(-1),
                ..fx.obj("c")
            },
        ),
        (
            "short sha256",
            Obj {
                sha256: Some(vec![0u8; 31]),
                ..fx.obj("d")
            },
        ),
        (
            "long sha256",
            Obj {
                sha256: Some(vec![0u8; 33]),
                ..fx.obj("e")
            },
        ),
    ];
    for (what, obj) in bad {
        let err = fx.insert(obj).await.expect_err(what);
        assert_eq!(violation(&err).0.as_deref(), Some("23514"), "{what}: {err}");
    }
}

#[tokio::test]
async fn filename_length_is_checked() {
    let fx = Fx::new().await;
    for name in [String::new(), "x".repeat(256)] {
        let err = sqlx::query(
            "INSERT INTO files.object (id, bucket, key, owner_ref, owner_id, owner_prefix, purpose, \
             filename, content_type, status, created_by, created_at, updated_at) VALUES ($1, \
             'b', $2, 'WID-1', $3, 'widgets/widget/x/', 'attachment', $4, 'text/plain', 'pending', $5, now(), now())",
        )
        .bind(Uuid::now_v7())
        .bind(format!("f{}", name.len()))
        .bind(fx.owner)
        .bind(&name)
        .bind(fx.user)
        .execute(fx.pool())
        .await
        .expect_err("filename length");
        assert_eq!(violation(&err).0.as_deref(), Some("23514"));
    }
}

#[tokio::test]
async fn bucket_and_key_are_unique_together() {
    let fx = Fx::new().await;
    fx.good("same").await.unwrap();
    let err = fx.good("same").await.unwrap_err();
    assert_eq!(violation(&err).0.as_deref(), Some("23505"));
    // the same key in another bucket is fine
    sqlx::query("UPDATE files.object SET bucket = 'other'")
        .execute(fx.pool())
        .await
        .unwrap();
    fx.good("same").await.unwrap();
}

#[tokio::test]
async fn owner_must_exist_in_the_graph() {
    let fx = Fx::new().await;
    let err = fx
        .insert(Obj {
            owner: Uuid::now_v7(),
            ..fx.obj("k")
        })
        .await
        .unwrap_err();
    assert_eq!(violation(&err).0.as_deref(), Some("23503"));
    assert!(violation(&err).1.unwrap().contains("owner_id"));
}

#[tokio::test]
async fn created_by_must_be_a_user() {
    let fx = Fx::new().await;
    let err = fx
        .insert(Obj {
            user: Uuid::now_v7(),
            ..fx.obj("k")
        })
        .await
        .unwrap_err();
    assert_eq!(violation(&err).0.as_deref(), Some("23503"));
    assert!(violation(&err).1.unwrap().contains("created_by"));
}

#[tokio::test]
async fn upload_attempt_and_cleanup_rows_follow_the_plan() {
    let fx = Fx::new().await;
    let id = fx.good("incoming/1").await.unwrap();
    let upload = |mode: &'static str, parts: i32| {
        sqlx::query(
            "INSERT INTO files.upload (object_id, mode, declared_size, declared_content_type, \
             part_size, part_count, expires_at, url_expires_at) \
             VALUES ($1, $2, 10, 'text/plain', 10, $3, now(), now())",
        )
        .bind(id)
        .bind(mode)
        .bind(parts)
        .execute(fx.pool())
    };
    let err = upload("chunked", 1).await.unwrap_err();
    assert_eq!(violation(&err).0.as_deref(), Some("23514"));
    upload("single", 1).await.unwrap();
    // one upload row per object
    let err = upload("multipart", 2).await.unwrap_err();
    assert_eq!(violation(&err).0.as_deref(), Some("23505"));
    // an upload row needs its object
    let err = sqlx::query(
        "INSERT INTO files.upload (object_id, mode, declared_size, declared_content_type, \
         part_size, part_count, expires_at, url_expires_at) \
         VALUES ($1, 'single', 10, 'text/plain', 10, 1, now(), now())",
    )
    .bind(Uuid::now_v7())
    .execute(fx.pool())
    .await
    .unwrap_err();
    assert_eq!(violation(&err).0.as_deref(), Some("23503"));

    sqlx::query(
        "INSERT INTO files.attempt (id, object_id, bucket, key, started_at) \
         VALUES ($1, $2, 'b', 'a/1', now())",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .execute(fx.pool())
    .await
    .unwrap();

    let cleanup = |bucket: &'static str, key: &'static str, reason: &'static str| {
        sqlx::query(
            "INSERT INTO files.cleanup (bucket, key, object_id, multipart_id, not_before, reason) \
             VALUES ($1, $2, $3, 'mp-1', now(), $4)",
        )
        .bind(bucket)
        .bind(key)
        .bind(id)
        .bind(reason)
        .execute(fx.pool())
    };
    let err = cleanup("b", "c/1", "because").await.unwrap_err();
    assert_eq!(violation(&err).0.as_deref(), Some("23514"));
    for (i, reason) in ["expired", "superseded", "staging", "deleted", "erased"]
        .iter()
        .enumerate()
    {
        let key: &'static str = ["c/0", "c/1", "c/2", "c/3", "c/4"][i];
        cleanup("b", key, reason).await.unwrap();
    }
    // the ledger's key is (bucket, key)
    let err = cleanup("b", "c/0", "erased").await.unwrap_err();
    assert_eq!(violation(&err).0.as_deref(), Some("23505"));
    cleanup("other", "c/0", "erased").await.unwrap();
}

#[tokio::test]
async fn the_ready_index_serves_list_for_owner() {
    let fx = Fx::new().await;
    let def: String = sqlx::query_scalar(
        "SELECT indexdef FROM pg_indexes WHERE schemaname = 'files' AND tablename = 'object' \
         AND indexname = 'object_owner_ready_idx'",
    )
    .fetch_one(fx.pool())
    .await
    .unwrap();
    assert!(def.contains("(owner_id, created_at)"), "{def}");
    assert!(def.contains("status = 'ready'"), "{def}");
}
