//! SDK clients: the keys browsers and servers fetch their payload with (ADR-0071 section 5).

use rand::RngCore;
use sqlx::Row as _;
use std::collections::BTreeMap;
use wrapt_ab_api::{
    AbError, CreateSdkClient, ListSdkClients, SdkClient, SdkClientId, SdkClientKind,
};
use wrapt_authz::Action;
use wrapt_core::Ctx;
use wrapt_core::page::Page;

use super::unique_or_unavailable;
use crate::service::{Service, unavailable};

fn client_key() -> String {
    let mut bytes = [0_u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("sdk-{hex}")
}

fn row_to_client(r: &sqlx::postgres::PgRow, slug: String) -> Result<SdkClient, AbError> {
    let kind: String = r.try_get("kind").map_err(unavailable)?;
    Ok(SdkClient {
        id: SdkClientId::from_uuid(r.try_get("id").map_err(unavailable)?),
        client_key: r.try_get("client_key").map_err(unavailable)?,
        property: slug,
        environment: r.try_get("environment").map_err(unavailable)?,
        kind: kind.parse().map_err(|_| unavailable("bad kind"))?,
        revoked_at: r.try_get("revoked_at").map_err(unavailable)?,
        created_at: r.try_get("created_at").map_err(unavailable)?,
    })
}

const COLUMNS: &str = "id, client_key, property_id, environment, kind, revoked_at, created_at";

impl Service {
    /// A production key follows the flag-write permission of its property; other environments
    /// are open to members.
    fn client_access(&self, cx: &Ctx, environment: &str, slug: &str) -> Result<(), AbError> {
        if environment == "production" && !self.may_write_production(cx, &[slug.to_owned()]) {
            return Err(AbError::Forbidden);
        }
        Ok(())
    }

    pub(crate) async fn create_client_impl(
        &self,
        cx: &Ctx,
        input: CreateSdkClient,
    ) -> Result<SdkClient, AbError> {
        self.module_access(cx, Action::Write)?;
        self.check_environment("/environment", &input.environment)?;
        let (property_id, slug) = self.property_ref_write(cx, &input.property).await?;
        self.client_access(cx, &input.environment, &slug)?;
        let mut tx = self.begin_write(cx).await?;
        let active: Option<String> = sqlx::query_scalar(
            "SELECT client_key FROM experiments.sdk_client
             WHERE property_id = $1 AND environment = $2 AND kind = $3 AND revoked_at IS NULL",
        )
        .bind(property_id)
        .bind(&input.environment)
        .bind(input.kind.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        if let Some(existing) = active {
            return Err(AbError::Conflict {
                existing: Some(existing),
            });
        }
        let id = SdkClientId::new();
        let key = client_key();
        let created_at = cx.now();
        sqlx::query(
            "INSERT INTO experiments.sdk_client (id, client_key, property_id, environment, kind, created_at)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id.as_uuid())
        .bind(&key)
        .bind(property_id)
        .bind(&input.environment)
        .bind(input.kind.as_str())
        .bind(created_at)
        .execute(&mut *tx)
        .await
        .map_err(|e| unique_or_unavailable(&e))?;
        self.payload_changed(&mut tx, Some(property_id)).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(SdkClient {
            id,
            client_key: key,
            property: slug,
            environment: input.environment,
            kind: input.kind,
            revoked_at: None,
            created_at,
        })
    }

    pub(crate) async fn revoke_client_impl(
        &self,
        cx: &Ctx,
        client_key: &str,
    ) -> Result<SdkClient, AbError> {
        self.module_access(cx, Action::Write)?;
        let mut tx = self.begin_write(cx).await?;
        let sql = format!(
            "SELECT {COLUMNS} FROM experiments.sdk_client WHERE client_key = $1 FOR UPDATE"
        );
        let found = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(client_key)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?;
        let Some(found) = found else {
            tx.rollback().await.map_err(unavailable)?;
            return Err(AbError::NotFound);
        };
        let property_id: i64 = found.try_get("property_id").map_err(unavailable)?;
        let environment: String = found.try_get("environment").map_err(unavailable)?;
        let property = self
            .deps
            .properties
            .get(cx, &property_id.to_string())
            .await?;
        // A client of a property in a project the caller cannot change is not confirmed.
        if let Some(p) = &property {
            if let Err(e) = Self::check_visible(cx, p.project_id) {
                tx.rollback().await.map_err(unavailable)?;
                return Err(e);
            }
            self.authorize_in_project(cx, Action::Write, p.project_id)
                .await?;
        }
        let slug = property.map_or_else(|| property_id.to_string(), |p| p.slug);
        self.client_access(cx, &environment, &slug)?;
        if found
            .try_get::<Option<wrapt_core::Timestamp>, _>("revoked_at")
            .map_err(unavailable)?
            .is_some()
        {
            return Err(AbError::Conflict { existing: None });
        }
        sqlx::query("UPDATE experiments.sdk_client SET revoked_at = $2 WHERE client_key = $1")
            .bind(client_key)
            .bind(cx.now())
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        self.payload_changed(&mut tx, Some(property_id)).await?;
        let sql = format!("SELECT {COLUMNS} FROM experiments.sdk_client WHERE client_key = $1");
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(client_key)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        row_to_client(&row, slug)
    }

    pub(crate) async fn list_clients_impl(
        &self,
        cx: &Ctx,
        filter: ListSdkClients,
    ) -> Result<Page<SdkClient>, AbError> {
        self.module_access(cx, Action::Read)?;
        let property_id = match filter.property.as_deref() {
            Some(p) => Some(self.property_ref(cx, p).await?.0),
            None => None,
        };
        let mut tx = self.begin(cx).await?;
        // With no property filter the list is narrowed to the properties of the caller's
        // projects before it is paged: a server key of another project is never shown.
        let reachable = if property_id.is_none() && Self::scoped(cx) {
            let all: Vec<i64> =
                sqlx::query_scalar("SELECT DISTINCT property_id FROM experiments.sdk_client")
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(unavailable)?;
            self.reachable_properties(cx, &all).await?
        } else {
            None
        };
        let sql = format!(
            "SELECT {COLUMNS} FROM experiments.sdk_client
             WHERE ($1::bigint IS NULL OR property_id = $1)
               AND ($2::text IS NULL OR environment = $2)
               AND ($3 OR revoked_at IS NULL)
               AND ($4::bigint[] IS NULL OR property_id = ANY($4))
             ORDER BY created_at, client_key LIMIT 500"
        );
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(property_id)
            .bind(filter.environment.as_deref())
            .bind(filter.include_revoked)
            .bind(reachable)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let mut slugs: BTreeMap<i64, String> = BTreeMap::new();
        let mut items = Vec::new();
        for r in &rows {
            let pid: i64 = r.try_get("property_id").map_err(unavailable)?;
            if let std::collections::btree_map::Entry::Vacant(v) = slugs.entry(pid) {
                let slug = self
                    .deps
                    .properties
                    .get(cx, &pid.to_string())
                    .await?
                    .map_or_else(|| pid.to_string(), |p| p.slug);
                v.insert(slug);
            }
            items.push(row_to_client(r, slugs[&pid].clone())?);
        }
        Ok(Page::new(items, None))
    }
}

/// Browser clients are public; server clients are secrets. Re-exported for the compiler group.
#[allow(dead_code)]
pub(crate) const fn is_public(kind: SdkClientKind) -> bool {
    matches!(kind, SdkClientKind::Browser)
}
