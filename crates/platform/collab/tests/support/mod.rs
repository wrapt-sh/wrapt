//! A scratch schema with the canonical tables over a small document table, a fake authority
//! over it and the contract [`Wrapt`](wrapt_collab::contract::Wrapt) on top.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use sqlx::{AssertSqlSafe, PgConnection, PgPool, raw_sql};
use uuid::Uuid;
use wrapt_collab::{
    AuthzError, ClosedReason, CollabAuthority, CollabError, DocAccess, DocId, DocMeta, Need,
    PgCollabStore, Verdict, Watermark, ddl,
};
use wrapt_core::actor::Actor;
use wrapt_core::auth::{
    AuthError, AuthFuture, Authenticated, Authenticator, Authorization, Credentials,
};
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::{Clock, SystemClock};
use wrapt_db::{Db, Schema, Tx};
use wrapt_testkit::TestDb;

/// The scratch schema; its role is `harness_collabtest`.
pub const SCHEMA: Schema = Schema::new("collabtest");

pub const WRITER: u128 = 101;
pub const READER: u128 = 102;
pub const STRANGER: u128 = 103;

fn user(n: u128) -> Uuid {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0000 + n)
}

/// The tables a module has besides the canonical ones: its documents.
pub struct Docs {
    projected: bool,
}

#[async_trait]
impl DocMeta for Docs {
    async fn doc_live(&self, conn: &mut PgConnection, doc: DocId) -> Result<bool, CollabError> {
        let live: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM collabtest.doc WHERE id = $1 AND trashed_at IS NULL")
                .bind(doc)
                .fetch_optional(&mut *conn)
                .await?;
        Ok(live.is_some())
    }

    async fn compaction_watermark(
        &self,
        tx: &mut Tx,
        doc: DocId,
    ) -> Result<Watermark, CollabError> {
        if !self.projected {
            return Ok(Watermark::Latest);
        }
        let projected: Option<Option<i64>> =
            sqlx::query_scalar("SELECT projected_seq FROM collabtest.doc WHERE id = $1")
                .bind(doc)
                .fetch_optional(&mut **tx)
                .await?;
        Ok(projected
            .flatten()
            .map_or(Watermark::Nothing, Watermark::Upto))
    }
}

/// Access over `collabtest.doc`: [`WRITER`] writes, [`READER`] reads, [`STRANGER`] sees nothing.
pub struct FakeAuthority {
    db: Db,
    /// Rights changed by a test: `Some(may_write)` or `None` for no access.
    overrides: Mutex<HashMap<Uuid, Option<bool>>>,
}

impl FakeAuthority {
    fn rights(&self, user_id: UserId) -> Option<bool> {
        let id = user_id.as_uuid();
        if let Some(changed) = self.overrides.lock().unwrap().get(&id) {
            return *changed;
        }
        if id == user(WRITER) {
            Some(true)
        } else if id == user(READER) {
            Some(false)
        } else {
            None
        }
    }
}

#[async_trait]
impl CollabAuthority for FakeAuthority {
    fn enabled(&self, _: &Principal) -> bool {
        true
    }

    async fn verdicts(
        &self,
        principal: &Principal,
        docs: &[DocId],
    ) -> Result<HashMap<DocId, Verdict>, CollabError> {
        let live: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM collabtest.doc WHERE id = ANY($1) AND trashed_at IS NULL",
        )
        .bind(docs)
        .fetch_all(self.db.pool())
        .await?;
        let Some(may_write) = self.rights(principal.user_id) else {
            // Access removed on a live document: the session ends with `removed` (ADR-0032);
            // joins collapse every closed verdict to `not_found`.
            return Ok(live
                .into_iter()
                .map(|id| (id, Verdict::Closed(ClosedReason::Removed)))
                .collect());
        };
        Ok(live
            .into_iter()
            .map(|id| {
                (
                    id,
                    Verdict::Open(DocAccess {
                        role: if may_write { "editor" } else { "viewer" }.to_owned(),
                        may_write,
                        scope: None,
                    }),
                )
            })
            .collect())
    }

    async fn authorize_in_tx(
        &self,
        tx: &mut Tx,
        caller: &Principal,
        doc: DocId,
        need: Need,
    ) -> Result<(), AuthzError> {
        let locked: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM collabtest.doc WHERE id = $1 AND trashed_at IS NULL FOR UPDATE",
        )
        .bind(doc)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|_| AuthzError::Unavailable)?;
        let (Some(_), Some(may_write)) = (locked, self.rights(caller.user_id)) else {
            return Err(AuthzError::NotFound);
        };
        if need == Need::Write && !may_write {
            return Err(AuthzError::Forbidden);
        }
        Ok(())
    }

    fn access_channel(&self) -> &str {
        "collabtest_access"
    }
}

/// Runs `sql` as the superuser, retrying the cluster-wide role statements that race with other
/// test processes ("tuple concurrently updated").
async fn exec_retrying(pool: &PgPool, sql: &str) {
    for attempt in 0..20 {
        match raw_sql(AssertSqlSafe(sql.to_owned())).execute(pool).await {
            Ok(_) => return,
            Err(error) if attempt < 19 => {
                tracing_ignore(&error);
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => panic!("{sql}: {error}"),
        }
    }
}

fn tracing_ignore(_: &sqlx::Error) {}

/// An empty database with the scratch schema: roles, the document table and `ddl`'s tables.
pub async fn scratch() -> TestDb {
    let test = TestDb::empty().await.expect("a test database");
    // Roles are cluster-wide: create them once, tolerate the race and the earlier run.
    exec_retrying(
        test.admin(),
        "DO $$ BEGIN
           CREATE ROLE harness_app NOLOGIN;
         EXCEPTION WHEN duplicate_object OR unique_violation THEN NULL; END $$;
         DO $$ BEGIN
           CREATE ROLE harness_collabtest NOLOGIN;
         EXCEPTION WHEN duplicate_object OR unique_violation THEN NULL; END $$;
         GRANT harness_collabtest TO harness_app;",
    )
    .await;
    let sql = format!(
        "CREATE SCHEMA collabtest;
         CREATE TABLE collabtest.doc (
             id uuid PRIMARY KEY,
             trashed_at timestamptz,
             projected_seq bigint
         );
         {}
         GRANT USAGE ON SCHEMA collabtest TO harness_collabtest;
         GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA collabtest TO harness_collabtest;
         GRANT USAGE ON ALL SEQUENCES IN SCHEMA collabtest TO harness_collabtest;",
        ddl(&SCHEMA, "collabtest.doc")
    );
    raw_sql(AssertSqlSafe(sql))
        .execute(test.admin())
        .await
        .expect("the scratch schema");
    test
}

/// The contract wrapt over the scratch schema.
pub struct Fixture {
    test: TestDb,
    projected: bool,
    store: Arc<PgCollabStore>,
    authority: Arc<FakeAuthority>,
}

impl Fixture {
    /// `projected`: the watermark follows `collabtest.doc.projected_seq`; otherwise it is the
    /// latest `seq`.
    pub async fn new(projected: bool) -> Self {
        let test = scratch().await;
        let store = Arc::new(PgCollabStore::new(SCHEMA, Arc::new(Docs { projected })));
        let authority = Arc::new(FakeAuthority {
            db: test.db().clone(),
            overrides: Mutex::new(HashMap::new()),
        });
        Self {
            test,
            projected,
            store,
            authority,
        }
    }
}

pub async fn projected() -> Fixture {
    Fixture::new(true).await
}

pub async fn latest() -> Fixture {
    Fixture::new(false).await
}

#[async_trait]
impl wrapt_collab::contract::Wrapt for Fixture {
    fn db(&self) -> &Db {
        self.test.db()
    }

    fn admin(&self) -> &PgPool {
        self.test.admin()
    }

    fn clock(&self) -> Arc<dyn Clock> {
        Arc::new(SystemClock)
    }

    fn store(&self) -> Arc<dyn wrapt_collab::CollabStore> {
        self.store.clone()
    }

    fn authority(&self) -> Arc<dyn CollabAuthority> {
        self.authority.clone()
    }

    fn doc_table(&self) -> &str {
        "collabtest.doc"
    }

    async fn create_doc(&self) -> DocId {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO collabtest.doc (id) VALUES ($1)")
            .bind(id)
            .execute(self.test.admin())
            .await
            .unwrap();
        id
    }

    async fn trash_doc(&self, doc: DocId) {
        sqlx::query("UPDATE collabtest.doc SET trashed_at = now() WHERE id = $1")
            .bind(doc)
            .execute(self.test.admin())
            .await
            .unwrap();
    }

    fn caller(&self, rights: wrapt_collab::contract::Rights) -> wrapt_collab::Caller {
        use wrapt_collab::contract::Rights;
        let n = match rights {
            Rights::Writer => WRITER,
            Rights::Reader => READER,
            Rights::Stranger => STRANGER,
        };
        let user_id = UserId::from_uuid(user(n));
        wrapt_collab::Caller::new(
            Actor::User { user_id },
            Principal::new(user_id, Role::Member, PrincipalKind::Session),
        )
    }

    fn has_projection(&self) -> bool {
        self.projected
    }

    async fn project(&self, doc: DocId, seq: i64) -> bool {
        if !self.projected {
            return false;
        }
        sqlx::query("UPDATE collabtest.doc SET projected_seq = $2 WHERE id = $1")
            .bind(doc)
            .bind(seq)
            .execute(self.test.admin())
            .await
            .unwrap();
        true
    }
}

/// Maps the bearer tokens `writer`, `reader` and `stranger` to their users.
pub struct Tokens;

impl Authenticator for Tokens {
    fn authenticate<'a>(&'a self, credentials: &'a Credentials) -> AuthFuture<'a> {
        Box::pin(async move {
            let n = match &credentials.authorization {
                Some(Authorization::Bearer(token)) => match token.as_str() {
                    "writer" => WRITER,
                    "reader" => READER,
                    "stranger" => STRANGER,
                    _ => return Err(AuthError::Unauthenticated),
                },
                _ => return Err(AuthError::Unauthenticated),
            };
            let user_id = UserId::from_uuid(user(n));
            Ok(Authenticated {
                principal: Arc::new(Principal::new(
                    user_id,
                    Role::Member,
                    PrincipalKind::Session,
                )),
                credential_id: user(n),
                access_fingerprint: "fixed".to_owned(),
                csrf_token: None,
            })
        })
    }
}

#[async_trait]
impl wrapt_collab::contract::socket::SocketWrapt for Fixture {
    fn socket_deps(&self) -> wrapt_collab::SocketDeps {
        wrapt_collab::SocketDeps {
            authenticator: Arc::new(Tokens),
            realtime: wrapt_realtime::RealtimeConfig::default(),
            recheck: wrapt_realtime::handshake::RecheckBus::new(),
            evict_cached_user: Arc::new(|_| {}),
        }
    }

    fn token(&self, rights: wrapt_collab::contract::Rights) -> String {
        use wrapt_collab::contract::Rights;
        match rights {
            Rights::Writer => "writer",
            Rights::Reader => "reader",
            Rights::Stranger => "stranger",
        }
        .to_owned()
    }

    async fn change_access(
        &self,
        user_rights: wrapt_collab::contract::Rights,
        to: wrapt_collab::contract::Rights,
    ) {
        use wrapt_collab::contract::Rights;
        let n = match user_rights {
            Rights::Writer => WRITER,
            Rights::Reader => READER,
            Rights::Stranger => STRANGER,
        };
        let new = match to {
            Rights::Writer => Some(true),
            Rights::Reader => Some(false),
            Rights::Stranger => None,
        };
        self.authority
            .overrides
            .lock()
            .unwrap()
            .insert(user(n), new);
        sqlx::query("SELECT pg_notify('collabtest_access', 'all')")
            .execute(self.test.admin())
            .await
            .unwrap();
    }
}
