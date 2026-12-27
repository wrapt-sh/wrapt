//! The Boards side of the collaboration tests: a migrated database, fictional users, boards with
//! known rights and the real store and authority of the module.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;
use wrapt_boards::collab::{BoardsAuthority, collab_store};
use wrapt_collab::contract::{Rights, Wrapt};
use wrapt_collab::{Caller, CollabAuthority, CollabStore, DocId};
use wrapt_core::actor::Actor;
use wrapt_core::auth::{
    AuthError, AuthFuture, Authenticated, Authenticator, Authorization, Credentials,
};
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::{Clock, SystemClock};
use wrapt_db::Db;
use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
use wrapt_testkit::TestDb;

pub const OWNER: u128 = 100;
pub const WRITER: u128 = 101;
pub const READER: u128 = 102;
pub const STRANGER: u128 = 103;

pub fn user(n: u128) -> Uuid {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0000 + n)
}

const VIA: &str = r#"{"type":"user","user_id":"00000000-0000-7000-8000-000000000001"}"#;

pub struct Fixture {
    pub test: TestDb,
    pub settings: Settings,
    store: Arc<dyn CollabStore>,
    authority: Arc<BoardsAuthority>,
    numbers: AtomicI64,
}

impl Fixture {
    pub async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        for (n, role, name) in [
            (OWNER, "admin", "Olga Fictional"),
            (WRITER, "member", "Wanda Fictional"),
            (READER, "member", "Rita Fictional"),
            (STRANGER, "member", "Sam Fictional"),
        ] {
            sqlx::query(
                "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at)
                 VALUES ($1, $2, $3, $4, $5, 'active', now(), now())",
            )
            .bind(user(n))
            .bind(format!("u{n}@wrapt.example"))
            .bind(format!("@u{n}"))
            .bind(name)
            .bind(role)
            .execute(test.admin())
            .await
            .unwrap();
        }
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let settings = Settings::new(
            test.db().clone(),
            clock.clone(),
            SettingsRegistry::build(
                wrapt_boards::settings()
                    .into_iter()
                    .map(|spec| ("boards".into(), spec))
                    .collect(),
            )
            .unwrap(),
            SettingsConfig::default(),
        );
        let authority = Arc::new(BoardsAuthority::new(
            test.db().clone(),
            clock,
            settings.clone(),
        ));
        Self {
            test,
            settings,
            store: collab_store(),
            authority,
            numbers: AtomicI64::new(1),
        }
    }

    /// A board with its row: restricted to the owner, [`WRITER`] (editor) and [`READER`] (viewer).
    pub async fn restricted_board(&self) -> Uuid {
        let id = Uuid::now_v7();
        let number = self.numbers.fetch_add(1, Ordering::SeqCst);
        sqlx::query(
            "INSERT INTO boards.board (id, number, title, owner_id, visibility, acl_principals,
                created_at, created_by, created_via, updated_at, updated_by, updated_via, project_id)
             VALUES ($1, $2, 'Fictional board', $3, 'restricted', $4, now(), $3, $5::jsonb, now(), $3, $5::jsonb, '01930000-0000-7000-8000-00000000de01')",
        )
        .bind(id)
        .bind(number)
        .bind(user(OWNER))
        .bind(vec![user(OWNER), user(WRITER), user(READER)])
        .bind(VIA)
        .execute(self.test.admin())
        .await
        .unwrap();
        for (who, role) in [(OWNER, "owner"), (WRITER, "editor"), (READER, "viewer")] {
            sqlx::query(
                "INSERT INTO boards.board_member (board_id, principal, role, created_at, created_by)
                 VALUES ($1, $2, $3, now(), $4)",
            )
            .bind(id)
            .bind(user(who))
            .bind(role)
            .bind(user(OWNER))
            .execute(self.test.admin())
            .await
            .unwrap();
        }
        id
    }

    /// An organisation-visible board with `org_role`.
    pub async fn org_board(&self, org_role: &str) -> Uuid {
        let id = Uuid::now_v7();
        let number = self.numbers.fetch_add(1, Ordering::SeqCst);
        sqlx::query(
            "INSERT INTO boards.board (id, number, title, owner_id, visibility, org_role, acl_principals,
                created_at, created_by, created_via, updated_at, updated_by, updated_via, project_id)
             VALUES ($1, $2, 'Fictional org board', $3, 'org', $4, ARRAY[$3]::uuid[], now(), $3, $5::jsonb, now(), $3, $5::jsonb, '01930000-0000-7000-8000-00000000de01')",
        )
        .bind(id)
        .bind(number)
        .bind(user(OWNER))
        .bind(org_role)
        .bind(VIA)
        .execute(self.test.admin())
        .await
        .unwrap();
        id
    }

    pub fn authority(&self) -> Arc<BoardsAuthority> {
        self.authority.clone()
    }
}

pub fn principal(n: u128) -> Principal {
    Principal::new(
        UserId::from_uuid(user(n)),
        Role::Member,
        PrincipalKind::Session,
    )
}

#[async_trait]
impl Wrapt for Fixture {
    fn db(&self) -> &Db {
        self.test.db()
    }

    fn admin(&self) -> &PgPool {
        self.test.admin()
    }

    fn clock(&self) -> Arc<dyn Clock> {
        Arc::new(SystemClock)
    }

    fn store(&self) -> Arc<dyn CollabStore> {
        self.store.clone()
    }

    fn authority(&self) -> Arc<dyn CollabAuthority> {
        self.authority.clone()
    }

    fn doc_table(&self) -> &str {
        "boards.board"
    }

    async fn create_doc(&self) -> DocId {
        self.restricted_board().await
    }

    async fn trash_doc(&self, doc: DocId) {
        sqlx::query(
            "UPDATE boards.board SET deleted_at = now(), deleted_by = owner_id WHERE id = $1",
        )
        .bind(doc)
        .execute(self.test.admin())
        .await
        .unwrap();
    }

    /// The watermark follows `boards.board.projected_seq`, which the projection job moves.
    fn has_projection(&self) -> bool {
        true
    }

    async fn project(&self, doc: DocId, seq: i64) -> bool {
        sqlx::query("UPDATE boards.board SET projected_seq = $2 WHERE id = $1")
            .bind(doc)
            .bind(seq)
            .execute(self.test.admin())
            .await
            .unwrap();
        true
    }

    fn caller(&self, rights: Rights) -> Caller {
        let n = match rights {
            Rights::Writer => WRITER,
            Rights::Reader => READER,
            Rights::Stranger => STRANGER,
        };
        let user_id = UserId::from_uuid(user(n));
        Caller::new(Actor::User { user_id }, principal(n))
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
            Ok(Authenticated {
                principal: Arc::new(principal(n)),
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

    fn token(&self, rights: Rights) -> String {
        match rights {
            Rights::Writer => "writer",
            Rights::Reader => "reader",
            Rights::Stranger => "stranger",
        }
        .to_owned()
    }

    async fn change_access(&self, user_rights: Rights, to: Rights) {
        let who = match user_rights {
            Rights::Writer => WRITER,
            Rights::Reader => READER,
            Rights::Stranger => STRANGER,
        };
        let admin = self.test.admin();
        // The access change a service write makes: member row and ACL mirror, then the notice.
        sqlx::query("DELETE FROM boards.board_member WHERE principal = $1")
            .bind(user(who))
            .execute(admin)
            .await
            .unwrap();
        sqlx::query("UPDATE boards.board SET acl_principals = array_remove(acl_principals, $1)")
            .bind(user(who))
            .execute(admin)
            .await
            .unwrap();
        let role = match to {
            Rights::Writer => Some("editor"),
            Rights::Reader => Some("viewer"),
            Rights::Stranger => None,
        };
        if let Some(role) = role {
            sqlx::query(
                "INSERT INTO boards.board_member (board_id, principal, role, created_at, created_by)
                 SELECT id, $1, $2, now(), owner_id FROM boards.board",
            )
            .bind(user(who))
            .bind(role)
            .execute(admin)
            .await
            .unwrap();
            sqlx::query(
                "UPDATE boards.board SET acl_principals = array_append(acl_principals, $1)",
            )
            .bind(user(who))
            .execute(admin)
            .await
            .unwrap();
        }
        sqlx::query("SELECT pg_notify('boards_access', 'all')")
            .execute(admin)
            .await
            .unwrap();
    }
}
