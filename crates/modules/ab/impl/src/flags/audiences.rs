//! Saved audiences: a named targeting condition per property (ABT-FR-13).

use serde_json::Value;
use sqlx::Row as _;
use std::collections::BTreeMap;
use wrapt_ab_api::{AbError, Audience, AudienceId, CreateAudience};
use wrapt_authz::Action;
use wrapt_core::Ctx;
use wrapt_core::page::Page;

use super::condition::{self, Policy};
use super::{field, unique_or_unavailable};
use crate::service::{Service, unavailable};

impl Service {
    pub(crate) async fn create_audience_impl(
        &self,
        cx: &Ctx,
        input: CreateAudience,
    ) -> Result<Audience, AbError> {
        self.module_access(cx, Action::Write)?;
        let (property_id, slug) = self.property_ref_write(cx, &input.property).await?;
        let name = input.name.trim().to_owned();
        let mut errors = Vec::new();
        if name.is_empty() || name.chars().count() > 100 {
            errors.push(field(
                "/name",
                "invalid_value",
                "The name must be 1 to 100 characters.",
            ));
        }
        let mut tx = self.begin_write(cx).await?;
        let catalogue = self.catalogue(&mut tx, &[property_id]).await?;
        // Personal data is allowed with `$eq`/`$in` only; whether it may reach a browser is
        // checked where the audience meets a flag (experiment save, flag visibility).
        condition::validate(
            &input.condition,
            "/condition",
            &catalogue,
            Policy {
                browser_visible: false,
            },
            &mut errors,
        );
        if !errors.is_empty() {
            return Err(AbError::Invalid(errors));
        }
        let id = AudienceId::new();
        let created_at = cx.now();
        sqlx::query(
            "INSERT INTO experiments.audience (id, name, property_id, condition, created_by, created_at)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id.as_uuid())
        .bind(&name)
        .bind(property_id)
        .bind(&input.condition)
        .bind(cx.actor().user_id().as_uuid())
        .bind(created_at)
        .execute(&mut *tx)
        .await
        .map_err(|e| unique_or_unavailable(&e))?;
        tx.commit().await.map_err(unavailable)?;
        Ok(Audience {
            id,
            name,
            property: slug,
            condition: input.condition,
            created_at,
        })
    }

    pub(crate) async fn list_audiences_impl(
        &self,
        cx: &Ctx,
        property: Option<&str>,
    ) -> Result<Page<Audience>, AbError> {
        self.module_access(cx, Action::Read)?;
        let property_id = match property {
            Some(p) => Some(self.property_ref(cx, p).await?.0),
            None => None,
        };
        let mut tx = self.begin(cx).await?;
        // With no property filter the list is narrowed to the properties of the caller's
        // projects before it is paged: another project's audience conditions are never shown.
        let reachable = if property_id.is_none() && Self::scoped(cx) {
            let all: Vec<i64> =
                sqlx::query_scalar("SELECT DISTINCT property_id FROM experiments.audience")
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(unavailable)?;
            self.reachable_properties(cx, &all).await?
        } else {
            None
        };
        let rows = sqlx::query(
            "SELECT id, name, property_id, condition, created_at FROM experiments.audience
             WHERE ($1::bigint IS NULL OR property_id = $1)
               AND ($2::bigint[] IS NULL OR property_id = ANY($2))
             ORDER BY property_id, name LIMIT 500",
        )
        .bind(property_id)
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
            items.push(Audience {
                id: AudienceId::from_uuid(r.try_get("id").map_err(unavailable)?),
                name: r.try_get("name").map_err(unavailable)?,
                property: slugs[&pid].clone(),
                condition: r.try_get::<Value, _>("condition").map_err(unavailable)?,
                created_at: r.try_get("created_at").map_err(unavailable)?,
            });
        }
        Ok(Page::new(items, None))
    }
}
