//! Shared fixture for the Directory's database tests: a test database, a user and a project for
//! the foreign keys, and writers for the plugins `crm` and `fxdep` (a second dependent, so the
//! tests can show two plugins on one entity). Both write from transactions of the `crm` schema,
//! the way the composition root issues the delegations.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod generated;
pub mod http;
pub mod sources;

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::Timestamp;
use wrapt_db::{Delegation, Schema, Tx};
use wrapt_directory::{DirectoryReader, DirectoryWriter};
use wrapt_directory_api::{
    AssertIdentifier, AssertRelation, AssertionMethod, IdentifierKind, OrganizationStatus,
    OrganizationUpsert, PersonStatus, PersonUpsert, RelationKind, StandardColumns, Visibility,
};
use wrapt_testkit::{TestDb, ctx_for, manual_clock};

pub const CALLER: Schema = Schema::new("crm");

pub struct Fx {
    pub test: TestDb,
    pub user: Uuid,
    /// A second user, for what one administrator may not do with another's request.
    pub other_admin: Uuid,
    pub project: Uuid,
    pub cx: Ctx,
}

impl Fx {
    pub async fn new() -> Self {
        Self::with_ids(Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7()).await
    }

    /// A database whose users and project have the given ids.
    pub async fn with_ids(user: Uuid, other_admin: Uuid, project: Uuid) -> Self {
        let test = TestDb::new().await.unwrap();
        sqlx::query(
            "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at) \
             VALUES ($1, 'fx-admin@fixture.example', '@fxadmin', 'Fx Admin', 'member', 'active', now(), now())",
        )
        .bind(user)
        .execute(test.admin())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at) \
             VALUES ($1, 'fx-other@fixture.example', '@fxother', 'Fx Other', 'admin', 'active', now(), now())",
        )
        .bind(other_admin)
        .execute(test.admin())
        .await
        .unwrap();
        sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, 'fx', 'Fx')")
            .bind(project)
            .execute(test.admin())
            .await
            .unwrap();
        let principal = Principal::new(
            UserId::from_uuid(user),
            Role::Member,
            PrincipalKind::Session,
        );
        let cx = ctx_for(principal, manual_clock());
        Self {
            test,
            user,
            other_admin,
            project,
            cx,
        }
    }

    pub fn writer(plugin: &str) -> DirectoryWriter {
        DirectoryWriter::new(Delegation::issue(plugin, [CALLER], wrapt_directory::SCHEMA))
    }

    pub fn crm() -> DirectoryWriter {
        Self::writer("crm")
    }

    pub fn other() -> DirectoryWriter {
        Self::writer("fxdep")
    }

    pub fn reader(&self) -> DirectoryReader {
        DirectoryReader::new(self.test.db().clone())
    }

    pub async fn begin(&self) -> Tx {
        Tx::begin(self.test.db(), CALLER, &self.cx).await.unwrap()
    }

    pub fn standard(&self) -> StandardColumns {
        let at: Timestamp = "2026-10-20T13:06:11Z".parse().unwrap();
        StandardColumns {
            version: 1,
            visibility: Visibility::Org,
            acl_principals: vec![],
            data_class: Some("crm.pii".to_owned()),
            created_at: at,
            updated_at: at,
            created_by: self.user,
            updated_by: self.user,
            created_via: json!({"kind": "user"}),
            updated_via: json!({"kind": "user"}),
            archived_at: None,
            deleted_at: None,
        }
    }

    pub fn person(&self, number: i64, name: &str) -> PersonUpsert {
        PersonUpsert {
            id: Uuid::now_v7(),
            number,
            project_id: self.project,
            standard: self.standard(),
            display_name: Some(name.to_owned()),
            status: PersonStatus::Active,
            merged_into: None,
        }
    }

    pub fn organization(&self, number: i64, name: &str) -> OrganizationUpsert {
        OrganizationUpsert {
            id: Uuid::now_v7(),
            number,
            project_id: self.project,
            standard: self.standard(),
            name: name.to_owned(),
            website: Some("https://alpha.example".to_owned()),
            status: OrganizationStatus::Active,
            merged_into: None,
        }
    }

    pub fn email(&self, entity: Uuid, value: &str, method: AssertionMethod) -> AssertIdentifier {
        AssertIdentifier {
            project_id: self.project,
            entity_id: entity,
            kind: IdentifierKind::Email,
            value: value.to_owned(),
            match_key: Some(value.to_owned()),
            is_primary: true,
            method,
            confidence: None,
            evidence: json!({}),
            data_class: Some("crm.pii".to_owned()),
        }
    }

    pub fn works_at(&self, from: Uuid, to: Uuid) -> AssertRelation {
        AssertRelation {
            project_id: self.project,
            kind: RelationKind::WorksAt,
            from_id: from,
            to_id: to,
            method: AssertionMethod::Manual,
            confidence: None,
            evidence: json!({}),
            data_class: None,
            valid_from: None,
        }
    }

    pub async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    pub async fn sources(&self, table: &str, id: Uuid) -> Vec<String> {
        let sql = format!("SELECT sources FROM directory.{table} WHERE id = $1");
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .fetch_one(self.test.admin())
            .await
            .unwrap();
        row.get::<Vec<String>, _>(0)
    }
}

impl Fx {
    /// Whether some backend of this database is waiting for a lock of `locktype` (a bounded
    /// poll of `pg_locks`, no sleeps for synchronisation).
    pub async fn lock_waited(&self, locktype: &str) -> bool {
        for _ in 0..200 {
            let n: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
                 WHERE l.locktype = $1 AND NOT l.granted AND a.datname = current_database()",
            )
            .bind(locktype)
            .fetch_one(self.test.admin())
            .await
            .unwrap();
            if n > 0 {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        false
    }
}
