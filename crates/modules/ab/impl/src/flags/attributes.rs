//! The attribute catalogue of a property: built-ins seeded on first use, custom attributes per
//! property (plan D9).

use sqlx::Row as _;
use uuid::Uuid;
use wrapt_ab_api::{AbError, Attribute, AttributeSource, AttributeType, CreateAttribute};
use wrapt_authz::Action;
use wrapt_core::Ctx;
use wrapt_core::page::Page;
use wrapt_db::Tx;

use super::condition::{AttrInfo, BUILTINS, Catalogue};
use super::{field, unique_or_unavailable};
use crate::service::{Service, unavailable};

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    (1..=64).contains(&name.len())
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

impl Service {
    /// The attributes a condition may name: the built-ins plus the custom attributes of the
    /// given properties, or of every property when none is given (a flag no experiment uses
    /// yet).
    pub(crate) async fn catalogue(
        &self,
        tx: &mut Tx,
        properties: &[i64],
    ) -> Result<Catalogue, AbError> {
        let mut catalogue = Catalogue::builtin();
        let rows = sqlx::query(
            "SELECT name, type, pii FROM experiments.attribute
             WHERE source = 'custom' AND (cardinality($1::bigint[]) = 0 OR property_id = ANY($1))
             ORDER BY property_id, name",
        )
        .bind(properties)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        for r in &rows {
            let ty: String = r.try_get("type").map_err(unavailable)?;
            let Ok(ty) = ty.parse::<AttributeType>() else {
                continue;
            };
            catalogue.add_custom(
                r.try_get("name").map_err(unavailable)?,
                AttrInfo {
                    ty,
                    pii: r.try_get("pii").map_err(unavailable)?,
                },
            );
        }
        Ok(catalogue)
    }

    /// The catalogue for a flag: the properties of the experiments bound to it.
    pub(crate) async fn flag_catalogue(
        &self,
        tx: &mut Tx,
        flag: Uuid,
    ) -> Result<Catalogue, AbError> {
        let properties: Vec<i64> = sqlx::query_scalar(
            "SELECT DISTINCT property_id FROM experiments.experiment
             WHERE flag_id = $1 AND property_id IS NOT NULL AND deleted_at IS NULL",
        )
        .bind(flag)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        self.catalogue(tx, &properties).await
    }

    async fn seed_builtins(&self, tx: &mut Tx, property: i64) -> Result<(), AbError> {
        for (name, ty) in BUILTINS {
            sqlx::query(
                "INSERT INTO experiments.attribute (id, property_id, name, type, source, pii)
                 VALUES ($1, $2, $3, $4, 'builtin', false) ON CONFLICT (property_id, name) DO NOTHING",
            )
            .bind(Uuid::now_v7())
            .bind(property)
            .bind(name)
            .bind(ty.as_str())
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        }
        Ok(())
    }

    /// Resolves a property reference to `(id, slug)` or a field error on `/property`.
    pub(crate) async fn property_ref(
        &self,
        cx: &Ctx,
        reference: &str,
    ) -> Result<(i64, String), AbError> {
        let p = self.property_info(cx, reference).await?;
        Ok((p.id, p.slug))
    }

    /// [`property_ref`](Self::property_ref) for a change: the caller must also be allowed to write in
    /// the property's project (decision 13: children are written through their parent).
    pub(crate) async fn property_ref_write(
        &self,
        cx: &Ctx,
        reference: &str,
    ) -> Result<(i64, String), AbError> {
        let p = self.property_info(cx, reference).await?;
        self.authorize_in_project(cx, Action::Write, p.project_id)
            .await?;
        Ok((p.id, p.slug))
    }

    /// The property a reference names, as far as the caller reaches it: a property of a
    /// project the caller does not reach (or where the module is off) does not exist for them
    /// (ADR-0112).
    pub(crate) async fn property_info(
        &self,
        cx: &Ctx,
        reference: &str,
    ) -> Result<crate::PropertyInfo, AbError> {
        match self.deps.properties.get(cx, reference).await? {
            Some(p) if Self::check_visible(cx, p.project_id).is_ok() => Ok(p),
            _ => Err(AbError::Invalid(vec![field(
                "/property",
                "invalid_value",
                "The property does not exist.",
            )])),
        }
    }

    /// The ids among `candidates` whose property the caller reaches, or `None` when no project
    /// rules apply to the caller (isolation off, the system principal): a list with no
    /// `property` filter is narrowed to these before it is paged (ADR-0112).
    pub(crate) async fn reachable_properties(
        &self,
        cx: &Ctx,
        candidates: &[i64],
    ) -> Result<Option<Vec<i64>>, AbError> {
        if !Self::scoped(cx) {
            return Ok(None);
        }
        let mut reachable = Vec::new();
        for id in candidates {
            if let Some(p) = self.deps.properties.get(cx, &id.to_string()).await?
                && Self::check_visible(cx, p.project_id).is_ok()
            {
                reachable.push(*id);
            }
        }
        Ok(Some(reachable))
    }

    pub(crate) async fn create_attribute_impl(
        &self,
        cx: &Ctx,
        input: CreateAttribute,
    ) -> Result<Attribute, AbError> {
        self.module_access(cx, Action::Write)?;
        let (property_id, slug) = self.property_ref_write(cx, &input.property).await?;
        if !valid_name(&input.name) {
            return Err(AbError::Invalid(vec![field(
                "/name",
                "invalid_value",
                "Use lower-case letters, digits and underscores, starting with a letter.",
            )]));
        }
        if BUILTINS.iter().any(|(n, _)| *n == input.name) {
            return Err(AbError::Conflict {
                existing: Some(input.name),
            });
        }
        let mut tx = self.begin_write(cx).await?;
        self.seed_builtins(&mut tx, property_id).await?;
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO experiments.attribute (id, property_id, name, type, source, pii)
             VALUES ($1, $2, $3, $4, 'custom', $5)",
        )
        .bind(id)
        .bind(property_id)
        .bind(&input.name)
        .bind(input.attribute_type.as_str())
        .bind(input.pii)
        .execute(&mut *tx)
        .await
        .map_err(|e| unique_or_unavailable(&e))?;
        self.payload_changed(&mut tx, Some(property_id)).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(Attribute {
            id,
            property: slug,
            name: input.name,
            attribute_type: input.attribute_type,
            source: AttributeSource::Custom,
            pii: input.pii,
        })
    }

    pub(crate) async fn list_attributes_impl(
        &self,
        cx: &Ctx,
        property: &str,
    ) -> Result<Page<Attribute>, AbError> {
        self.module_access(cx, Action::Read)?;
        let (property_id, slug) = self.property_ref(cx, property).await?;
        let mut tx = self.begin(cx).await?;
        // Seeding is idempotent, so a read may do it: the catalogue is then complete. The fence
        // row is read `FOR SHARE` here, so a purge waits for a list in flight, and while the
        // fence is set the list writes nothing (it answers the built-ins as they are).
        let fenced = crate::fence::is_set(&mut tx).await.map_err(unavailable)?;
        let result = async {
            if !fenced {
                self.seed_builtins(&mut tx, property_id).await?;
            }
            let rows = sqlx::query(
                "SELECT id, name, type, source, pii FROM experiments.attribute
                 WHERE property_id = $1 ORDER BY source, name",
            )
            .bind(property_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let mut items = Vec::new();
            for r in &rows {
                let ty: String = r.try_get("type").map_err(unavailable)?;
                let source: String = r.try_get("source").map_err(unavailable)?;
                items.push(Attribute {
                    id: r.try_get("id").map_err(unavailable)?,
                    property: slug.clone(),
                    name: r.try_get("name").map_err(unavailable)?,
                    attribute_type: ty.parse().map_err(|_| unavailable("bad type"))?,
                    source: source.parse().map_err(|_| unavailable("bad source"))?,
                    pii: r.try_get("pii").map_err(unavailable)?,
                });
            }
            if fenced {
                // Nothing was seeded: answer the built-ins that no row holds yet.
                for (name, ty) in BUILTINS {
                    if !items.iter().any(|a| a.name == *name) {
                        items.push(Attribute {
                            id: Uuid::nil(),
                            property: slug.clone(),
                            name: (*name).to_owned(),
                            attribute_type: *ty,
                            source: AttributeSource::Builtin,
                            pii: false,
                        });
                    }
                }
            }
            Ok(Page::new(items, None))
        }
        .await;
        match &result {
            Ok(_) => tx.commit().await.map_err(unavailable)?,
            Err(_) => tx.rollback().await.map_err(unavailable)?,
        }
        result
    }
}
