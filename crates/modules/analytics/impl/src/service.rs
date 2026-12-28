//! The analytics service: properties, hosts, keys, internal networks and consent policies
//! (WEB-FR-01 to 03, plan DT3 D9). Every method checks the kill switch first and then that the
//! caller is an administrator; every write records an audit row in its own transaction.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::json;
use sqlx::postgres::PgConnection;
use sqlx::{Row, types::Json};
use uuid::Uuid;
use wrapt_analytics_api::{
    AnalyticsError, BrowserKeyInfo, ConsentMode, ConsentPolicy, CreateProperty, CreateWriteKey,
    CreatedProperty, HostEntry, NewWriteKey, Property, PropertyKind, PropertyList,
    SetConsentPolicy, UpdateProperty, WriteKeyInfo,
};
use wrapt_authz::{Action, AuthzError, require_admin};
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, Timestamp, Version};
use wrapt_db::{Db, Tx};
use wrapt_events::audit::{self, AuditCategory, AuditDraft, AuditOutcome};
use wrapt_settings::Settings;

use crate::exec::Executor;
use crate::project::{WEB, lock_namespace};
use crate::{ENABLED, SCHEMA, keys, regions, validate};

macro_rules! select_property {
    ($tail:literal) => {
        concat!(
            "SELECT id, slug, name, kind, namespace, timezone, cookie_domain, version, ",
            "created_at, updated_at, project_id FROM analytics.property ",
            $tail
        )
    };
}

/// How long a rotated browser key keeps working.
pub(crate) const KEY_OVERLAP_HOURS: i64 = 7 * 24;

/// What the analytics module needs from the platform.
#[derive(Clone)]
pub struct AnalyticsDeps {
    /// The application pool.
    pub db: Db,
    /// The runtime settings (`analytics.enabled`).
    pub settings: Settings,
    /// The clock every time comes from.
    pub clock: Arc<dyn Clock>,
    /// The graph registry: `MET-n` keys (plan DT4 D1).
    pub graph: wrapt_graph::Graph,
    /// The outbox the catalog events go through.
    pub events: wrapt_events::Events,
    /// The identity service: resolves `@handle` owners of metrics.
    pub identity: wrapt_identity::Identity,
    /// The analytics store, when configured.
    pub clickhouse: Option<wrapt_clickhouse::ClickHouse>,
    /// The archive reader the reconciler uses, when object storage is configured.
    pub archive: Option<Arc<dyn crate::ArchiveReader>>,
    /// The jobs registry, bound after composition: certifying a metric enqueues its backfill
    /// (plan DT4 D19). Unbound, nothing is enqueued.
    pub jobs: wrapt_jobs::LateJobs,
}

/// The analytics service.
#[derive(Clone)]
pub struct Service {
    pub(crate) deps: AnalyticsDeps,
    /// Runs every compiled query: pools, per-query settings and the response cache (D16).
    pub(crate) exec: Arc<Executor>,
    /// Revenue's published build watermark, when Revenue provides one (DT7c, plan D20).
    pub(crate) revenue: Option<Arc<dyn crate::revenue::RevenueWatermark>>,
    /// The project registry's directory, when projects are wired (ADR-0112).
    pub(crate) projects: Option<Arc<dyn wrapt_projects_api::ProjectDirectory>>,
    /// The plugin gate (PL7, ADR-0115): when set and it answers `false`, every call that checks
    /// [`Service::enabled`] answers `Disabled`. `None` (tests, the privileged privacy path) never
    /// refuses.
    pub(crate) plugin_on: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl Service {
    /// The service gated by the plugin state: `on` answers whether the `analytics` plugin is
    /// enabled; while it does not, every call that needs Analytics answers
    /// [`AnalyticsError::Disabled`].
    #[must_use]
    pub fn with_plugin_gate(self, on: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        Self {
            plugin_on: Some(on),
            ..self
        }
    }

    /// The service with Revenue's watermark provider: revenue-source metrics are answered only
    /// with one (plan D20).
    #[must_use]
    pub fn with_revenue_watermark(
        self,
        provider: Arc<dyn crate::revenue::RevenueWatermark>,
    ) -> Self {
        Self {
            revenue: Some(provider),
            ..self
        }
    }
}

/// The service over the platform handles.
#[must_use]
pub fn service(deps: AnalyticsDeps) -> Service {
    let exec = Arc::new(Executor::new(deps.clickhouse.clone()));
    Service {
        deps,
        exec,
        revenue: None,
        projects: None,
        plugin_on: None,
    }
}

/// The service with a given executor (tests lower its limits; clones of the service share it).
#[must_use]
pub fn service_with_executor(deps: AnalyticsDeps, exec: Arc<Executor>) -> Service {
    Service {
        deps,
        exec,
        revenue: None,
        projects: None,
        plugin_on: None,
    }
}

pub(crate) fn unavailable(error: impl std::fmt::Display) -> AnalyticsError {
    tracing::error!(error = %error, "analytics store error");
    AnalyticsError::Internal
}

fn denied(error: AuthzError) -> AnalyticsError {
    match error {
        AuthzError::NotFound => AnalyticsError::NotFound,
        AuthzError::Forbidden(_) => AnalyticsError::Forbidden,
        other => unavailable(other),
    }
}

/// Maps a unique violation to a conflict; anything else is a store failure.
fn write_error(error: sqlx::Error) -> AnalyticsError {
    if let sqlx::Error::Database(db) = &error
        && db.code().as_deref() == Some("23505")
    {
        let what = match db.constraint() {
            Some("property_slug_key" | "property_project_slug") => "the slug is already used",
            Some("write_key_hash_key") => "the key already exists",
            _ => "the value is already used",
        };
        return AnalyticsError::Conflict(what.to_owned());
    }
    unavailable(error)
}

/// The default consent policy of a new property (ADR-0068, proposed).
pub(crate) fn default_policy() -> (ConsentMode, BTreeMap<String, ConsentMode>) {
    let modes = [
        ("EEA", ConsentMode::ConsentRequired),
        ("CH", ConsentMode::ConsentRequired),
        ("FR", ConsentMode::ExemptMeasurement),
        ("UK", ConsentMode::ConsentRequired),
    ];
    (
        ConsentMode::Full,
        modes.into_iter().map(|(k, v)| (k.to_owned(), v)).collect(),
    )
}

fn id_u16(id: i16) -> Result<u16, AnalyticsError> {
    u16::try_from(id).map_err(unavailable)
}

impl Service {
    pub(crate) fn enabled(&self, cx: &Ctx) -> Result<(), AnalyticsError> {
        if self.plugin_on.as_ref().is_some_and(|on| !on()) {
            return Err(AnalyticsError::Disabled);
        }
        if self.deps.settings.is_on(&ENABLED, cx.principal()) {
            Ok(())
        } else {
            Err(AnalyticsError::Disabled)
        }
    }

    pub(crate) fn admin(&self, cx: &Ctx) -> Result<(), AnalyticsError> {
        self.enabled(cx)?;
        require_admin(cx.principal()).map_err(denied)
    }

    pub(crate) async fn begin(&self, cx: &Ctx) -> Result<Tx, AnalyticsError> {
        Tx::begin(&self.deps.db, SCHEMA, cx)
            .await
            .map_err(unavailable)
    }

    /// A transaction for a write: the purge fence is read in it, and `Disabled` answers while the
    /// fence is set (plan T3). Reads use [`begin`](Self::begin).
    pub(crate) async fn begin_write(&self, cx: &Ctx) -> Result<Tx, AnalyticsError> {
        crate::fence::begin_write(&self.deps.db, cx).await
    }

    async fn audit(
        tx: &mut Tx,
        action: &str,
        details: serde_json::Value,
    ) -> Result<(), AnalyticsError> {
        audit::record(
            tx,
            AuditDraft::new(AuditCategory::Security, action, AuditOutcome::Success)
                .details(details),
        )
        .await
        .map_err(unavailable)?;
        Ok(())
    }

    /// Lists the properties by slug.
    ///
    /// # Errors
    /// Disabled, forbidden or a store failure.
    pub async fn list(&self, cx: &Ctx) -> Result<PropertyList, AnalyticsError> {
        self.list_in(cx, None).await
    }

    /// [`list`](Self::list) in the project the `project` parameter names (`all` for every
    /// project the caller reaches). While isolation is off the parameter is ignored and the
    /// legacy query runs.
    ///
    /// # Errors
    /// Disabled, forbidden, `ProjectRequired`, `NotFound`, `ProjectModuleDisabled` or a store
    /// failure.
    pub async fn list_in(
        &self,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<PropertyList, AnalyticsError> {
        self.admin(cx)?;
        let term = self.resolve_properties(cx, project).await?;
        let mut tx = self.begin(cx).await?;
        let mut items = load_filtered(&mut tx, term.clause(), term.ids()).await?;
        self.attach_projects(cx, &mut items).await?;
        Ok(PropertyList { items })
    }

    /// Reads one property by slug.
    ///
    /// # Errors
    /// Disabled, forbidden, not found or a store failure.
    pub async fn get(&self, cx: &Ctx, slug: &str) -> Result<Property, AnalyticsError> {
        self.admin(cx)?;
        let mut tx = self.begin(cx).await?;
        let mut property = load(&mut tx, slug).await?;
        if !Self::sees_property(cx, property.kind, property.project_id) {
            return Err(AnalyticsError::NotFound);
        }
        self.attach_projects(cx, std::slice::from_mut(&mut property))
            .await?;
        Ok(property)
    }

    /// Fails `NotFound` when the caller does not reach the property's project (or Web is off
    /// there): a property of another project is never confirmed. For other modules, whose reports
    /// are Web's; the administrators' routes ask by kind.
    pub(crate) fn check_visible(
        &self,
        cx: &Ctx,
        property: &Property,
    ) -> Result<(), AnalyticsError> {
        if Self::read_term(cx, WEB).allows(property.project_id) {
            Ok(())
        } else {
            Err(AnalyticsError::NotFound)
        }
    }

    /// Fills `project` on the properties for a caller with isolation on.
    pub(crate) async fn attach_projects(
        &self,
        cx: &Ctx,
        properties: &mut [Property],
    ) -> Result<(), AnalyticsError> {
        let ids: Vec<Uuid> = properties.iter().filter_map(|p| p.project_id).collect();
        let refs = self.project_refs(cx, &ids).await?;
        if refs.is_empty() {
            return Ok(());
        }
        for property in properties {
            property.project = property.project_id.and_then(|id| refs.get(&id).cloned());
        }
        Ok(())
    }

    /// Creates a property with a browser key, its first write key and the default consent policy.
    ///
    /// # Errors
    /// Validation failures, a slug or host already used (conflict), or a store failure.
    pub async fn create(
        &self,
        cx: &Ctx,
        body: CreateProperty,
    ) -> Result<CreatedProperty, AnalyticsError> {
        self.create_in(cx, body, None).await
    }

    /// [`create`](Self::create) in the project the `project` parameter names (the caller's only
    /// project, or the first one while isolation is off, when absent). The namespace must be new
    /// or already belong to that project (`409 analytics.namespace_other_project`).
    ///
    /// # Errors
    /// As [`create`](Self::create), plus `ProjectRequired`, `NotFound`, `ProjectModuleDisabled`,
    /// `ProjectArchived` and `NamespaceOtherProject`.
    pub async fn create_in(
        &self,
        cx: &Ctx,
        body: CreateProperty,
        project: Option<&str>,
    ) -> Result<CreatedProperty, AnalyticsError> {
        self.admin(cx)?;
        validate::slug(&body.slug)?;
        let name = validate::text("/name", &body.name, 200)?;
        let namespace = match &body.namespace {
            Some(ns) => validate::text("/namespace", ns, 100)?,
            None => body.slug.clone(),
        };
        let timezone = body.timezone.clone().unwrap_or_else(|| "UTC".to_owned());
        validate::timezone(&timezone)?;
        if let Some(domain) = &body.cookie_domain {
            validate::cookie_domain(domain)?;
        }
        validate::hosts(&body.hosts)?;
        let networks = validate::networks(&body.internal_networks)?;
        let label = match &body.write_key_label {
            Some(l) => validate::text("/write_key_label", l, 200)?,
            None => "default".to_owned(),
        };
        let resolved = self.resolve_new_property(cx, body.kind, project).await?;
        // With no project directory the first project owns the row (the column is contracted in PJ8b).
        let project_id = Some(
            resolved.map_or(wrapt_projects_api::DEFAULT_PROJECT_ID, |r| {
                r.project.id.as_uuid()
            }),
        );
        self.authorize_property(cx, Action::Write, body.kind, project_id)
            .await?;
        let now = cx.now();
        let browser_key = keys::browser_key()?;
        let secret = keys::write_key()?;
        let write_id = Uuid::now_v7();
        let (default_mode, modes) = default_policy();

        let mut tx = self.begin_write(cx).await?;
        if let Some(project_id) = project_id {
            lock_namespace(&mut tx, &namespace, project_id).await?;
        }
        let id: i16 = sqlx::query_scalar(
            "INSERT INTO analytics.property
                 (slug, name, kind, namespace, timezone, cookie_domain, version, created_at,
                  updated_at, created_by, project_id)
             VALUES ($1, $2, $3, $4, $5, $6, 1, $7, $7, $8, $9) RETURNING id",
        )
        .bind(&body.slug)
        .bind(&name)
        .bind(body.kind.as_str())
        .bind(&namespace)
        .bind(&timezone)
        .bind(&body.cookie_domain)
        .bind(now)
        .bind(cx.actor().user_id().as_uuid())
        .bind(project_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(write_error)?;
        put_hosts(&mut tx, id, &body.hosts, now).await?;
        put_networks(&mut tx, id, &networks).await?;
        sqlx::query(
            "INSERT INTO analytics.browser_key (key, property_id, created_at) VALUES ($1, $2, $3)",
        )
        .bind(&browser_key)
        .bind(id)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(write_error)?;
        sqlx::query(
            "INSERT INTO analytics.write_key (id, property_id, hash, label, created_at)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(write_id)
        .bind(id)
        .bind(keys::hash(&secret).as_slice())
        .bind(&label)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(write_error)?;
        insert_policy(&mut tx, id, 1, default_mode, &modes, now, cx).await?;
        // The collector drops cookieless events without a salt: create them with the property
        // rather than waiting for the hourly job.
        let tz = jiff::tz::TimeZone::get(&timezone).map_err(unavailable)?;
        crate::jobs::insert_salts(&mut tx, id, &tz, now).await?;
        let mut details =
            json!({"property_id": id, "kind": body.kind.as_str(), "write_key_id": write_id});
        if Self::scoped(cx)
            && let Some(object) = details.as_object_mut()
        {
            object.insert("project_id".to_owned(), json!(project_id));
        }
        Self::audit(&mut tx, "analytics.property.created", details).await?;
        let mut property = load(&mut tx, &body.slug).await?;
        tx.commit().await.map_err(unavailable)?;
        self.attach_projects(cx, std::slice::from_mut(&mut property))
            .await?;
        Ok(CreatedProperty {
            property,
            write_key: NewWriteKey {
                id: write_id,
                label,
                secret,
                created_at: now,
            },
        })
    }

    /// Changes name, time zone, cookie domain, hosts or internal networks.
    ///
    /// # Errors
    /// Validation failures, a host used by another property (conflict), a stale version or a
    /// store failure.
    pub async fn update(
        &self,
        cx: &Ctx,
        slug: &str,
        patch: UpdateProperty,
        expected: Option<Version>,
    ) -> Result<Property, AnalyticsError> {
        self.admin(cx)?;
        let name = patch
            .name
            .as_deref()
            .map(|n| validate::text("/name", n, 200))
            .transpose()?;
        if let Some(tz) = &patch.timezone {
            validate::timezone(tz)?;
        }
        if let Some(Some(domain)) = &patch.cookie_domain {
            validate::cookie_domain(domain)?;
        }
        if let Some(hosts) = &patch.hosts {
            validate::hosts(hosts)?;
        }
        let networks = patch
            .internal_networks
            .as_deref()
            .map(validate::networks)
            .transpose()?;
        let now = cx.now();
        let mut tx = self.begin_write(cx).await?;
        let (id, version, kind, project) = lock(&mut tx, slug, None).await?;
        self.authorize_property(cx, Action::Write, kind, project)
            .await?;
        if let Some(expected) = expected.filter(|e| *e != version) {
            let _ = expected;
            return Err(AnalyticsError::VersionConflict { current: version });
        }
        let mut fields = Vec::new();
        if let Some(name) = &name {
            sqlx::query("UPDATE analytics.property SET name = $2 WHERE id = $1")
                .bind(id)
                .bind(name)
                .execute(&mut *tx)
                .await
                .map_err(write_error)?;
            fields.push("name");
        }
        if let Some(tz) = &patch.timezone {
            sqlx::query("UPDATE analytics.property SET timezone = $2 WHERE id = $1")
                .bind(id)
                .bind(tz)
                .execute(&mut *tx)
                .await
                .map_err(write_error)?;
            fields.push("timezone");
        }
        if let Some(domain) = &patch.cookie_domain {
            sqlx::query("UPDATE analytics.property SET cookie_domain = $2 WHERE id = $1")
                .bind(id)
                .bind(domain)
                .execute(&mut *tx)
                .await
                .map_err(write_error)?;
            fields.push("cookie_domain");
        }
        if let Some(hosts) = &patch.hosts {
            put_hosts(&mut tx, id, hosts, now).await?;
            fields.push("hosts");
        }
        if let Some(networks) = &networks {
            put_networks(&mut tx, id, networks).await?;
            fields.push("internal_networks");
        }
        bump(&mut tx, id, version, now).await?;
        Self::audit(
            &mut tx,
            "analytics.property.updated",
            json!({"property_id": id, "fields": fields}),
        )
        .await?;
        let mut property = load(&mut tx, slug).await?;
        tx.commit().await.map_err(unavailable)?;
        self.attach_projects(cx, std::slice::from_mut(&mut property))
            .await?;
        Ok(property)
    }

    /// Issues a new browser key; the previous current key keeps working for 7 days.
    ///
    /// # Errors
    /// Not found or a store failure.
    pub async fn rotate_browser_key(
        &self,
        cx: &Ctx,
        slug: &str,
    ) -> Result<Property, AnalyticsError> {
        self.admin(cx)?;
        let now = cx.now();
        let until = Timestamp::from_jiff(
            now.as_jiff()
                .checked_add(jiff::SignedDuration::from_hours(KEY_OVERLAP_HOURS))
                .map_err(unavailable)?,
        );
        let new_key = keys::browser_key()?;
        let mut tx = self.begin_write(cx).await?;
        let (id, version, kind, project) = lock(&mut tx, slug, None).await?;
        self.authorize_property(cx, Action::Write, kind, project)
            .await?;
        sqlx::query(
            "DELETE FROM analytics.browser_key WHERE property_id = $1 AND expires_at <= $2",
        )
        .bind(id)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        sqlx::query(
            "UPDATE analytics.browser_key SET expires_at = $2
             WHERE property_id = $1 AND expires_at IS NULL",
        )
        .bind(id)
        .bind(until)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        sqlx::query(
            "INSERT INTO analytics.browser_key (key, property_id, created_at) VALUES ($1, $2, $3)",
        )
        .bind(&new_key)
        .bind(id)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(write_error)?;
        bump(&mut tx, id, version, now).await?;
        Self::audit(
            &mut tx,
            "analytics.browser_key.rotated",
            json!({"property_id": id}),
        )
        .await?;
        let mut property = load(&mut tx, slug).await?;
        tx.commit().await.map_err(unavailable)?;
        self.attach_projects(cx, std::slice::from_mut(&mut property))
            .await?;
        Ok(property)
    }

    /// Creates a server write key; its secret is returned here and never again.
    ///
    /// # Errors
    /// Validation failures, not found or a store failure.
    pub async fn create_write_key(
        &self,
        cx: &Ctx,
        slug: &str,
        body: CreateWriteKey,
    ) -> Result<NewWriteKey, AnalyticsError> {
        self.admin(cx)?;
        let label = validate::text("/label", &body.label, 200)?;
        let now = cx.now();
        let secret = keys::write_key()?;
        let key_id = Uuid::now_v7();
        let mut tx = self.begin_write(cx).await?;
        let (id, version, kind, project) = lock(&mut tx, slug, None).await?;
        self.authorize_property(cx, Action::Write, kind, project)
            .await?;
        sqlx::query(
            "INSERT INTO analytics.write_key (id, property_id, hash, label, created_at)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(key_id)
        .bind(id)
        .bind(keys::hash(&secret).as_slice())
        .bind(&label)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(write_error)?;
        bump(&mut tx, id, version, now).await?;
        Self::audit(
            &mut tx,
            "analytics.write_key.created",
            json!({"property_id": id, "write_key_id": key_id}),
        )
        .await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(NewWriteKey {
            id: key_id,
            label,
            secret,
            created_at: now,
        })
    }

    /// Revokes a write key. Revoking a revoked key keeps its first revocation time.
    ///
    /// # Errors
    /// Not found or a store failure.
    pub async fn revoke_write_key(
        &self,
        cx: &Ctx,
        slug: &str,
        key_id: Uuid,
    ) -> Result<Property, AnalyticsError> {
        self.admin(cx)?;
        let now = cx.now();
        let mut tx = self.begin_write(cx).await?;
        let (id, version, kind, project) = lock(&mut tx, slug, None).await?;
        self.authorize_property(cx, Action::Write, kind, project)
            .await?;
        let exists: Option<Option<Timestamp>> = sqlx::query_scalar(
            "SELECT revoked_at FROM analytics.write_key WHERE id = $1 AND property_id = $2",
        )
        .bind(key_id)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        match exists {
            None => return Err(AnalyticsError::NotFound),
            Some(None) => {
                sqlx::query("UPDATE analytics.write_key SET revoked_at = $2 WHERE id = $1")
                    .bind(key_id)
                    .bind(now)
                    .execute(&mut *tx)
                    .await
                    .map_err(unavailable)?;
                bump(&mut tx, id, version, now).await?;
                Self::audit(
                    &mut tx,
                    "analytics.write_key.revoked",
                    json!({"property_id": id, "write_key_id": key_id}),
                )
                .await?;
            }
            Some(Some(_)) => {}
        }
        let mut property = load(&mut tx, slug).await?;
        tx.commit().await.map_err(unavailable)?;
        self.attach_projects(cx, std::slice::from_mut(&mut property))
            .await?;
        Ok(property)
    }

    /// Sets the next version of the consent policy.
    ///
    /// # Errors
    /// Validation failures (mode values and region keys), not found or a store failure.
    pub async fn set_consent_policy(
        &self,
        cx: &Ctx,
        slug: &str,
        body: SetConsentPolicy,
    ) -> Result<ConsentPolicy, AnalyticsError> {
        self.admin(cx)?;
        let (default_mode, modes) =
            regions::normalize(body.default_mode, &body.modes).map_err(AnalyticsError::Invalid)?;
        let now = cx.now();
        let mut tx = self.begin_write(cx).await?;
        let (id, version, kind, project) = lock(&mut tx, slug, None).await?;
        self.authorize_property(cx, Action::Write, kind, project)
            .await?;
        let latest: i32 = sqlx::query_scalar(
            "SELECT coalesce(max(version), 0) FROM analytics.consent_policy WHERE property_id = $1",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let next = latest + 1;
        insert_policy(&mut tx, id, next, default_mode, &modes, now, cx).await?;
        bump(&mut tx, id, version, now).await?;
        Self::audit(
            &mut tx,
            "analytics.consent_policy.set",
            json!({"property_id": id, "policy_version": next}),
        )
        .await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(ConsentPolicy {
            version: u32::try_from(next).map_err(unavailable)?,
            default_mode,
            modes,
            created_at: now,
        })
    }
}

/// Locks the property row and checks the caller's version.
async fn lock(
    conn: &mut PgConnection,
    slug: &str,
    expected: Option<Version>,
) -> Result<(i16, Version, PropertyKind, Option<Uuid>), AnalyticsError> {
    let row = sqlx::query(
        "SELECT id, version, kind, project_id FROM analytics.property WHERE slug = $1 FOR UPDATE",
    )
    .bind(slug)
    .fetch_optional(&mut *conn)
    .await
    .map_err(unavailable)?
    .ok_or(AnalyticsError::NotFound)?;
    let id: i16 = row.try_get("id").map_err(unavailable)?;
    let version: Version = row.try_get("version").map_err(unavailable)?;
    let kind: String = row.try_get("kind").map_err(unavailable)?;
    let kind = PropertyKind::parse(&kind).ok_or(AnalyticsError::Internal)?;
    let project: Option<Uuid> = row.try_get("project_id").map_err(unavailable)?;
    if let Some(expected) = expected.filter(|e| *e != version) {
        let _ = expected;
        return Err(AnalyticsError::VersionConflict { current: version });
    }
    Ok((id, version, kind, project))
}

async fn bump(
    conn: &mut PgConnection,
    id: i16,
    version: Version,
    now: Timestamp,
) -> Result<(), AnalyticsError> {
    let next = version.next().ok_or(AnalyticsError::Internal)?;
    sqlx::query("UPDATE analytics.property SET version = $2, updated_at = $3 WHERE id = $1")
        .bind(id)
        .bind(next)
        .bind(now)
        .execute(conn)
        .await
        .map_err(unavailable)?;
    Ok(())
}

/// Replaces a property's host list; a host of another property is a conflict.
async fn put_hosts(
    conn: &mut PgConnection,
    id: i16,
    hosts: &[HostEntry],
    now: Timestamp,
) -> Result<(), AnalyticsError> {
    let names: Vec<&str> = hosts.iter().map(|h| h.host.as_str()).collect();
    sqlx::query(
        "DELETE FROM analytics.property_host WHERE property_id = $1 AND NOT (host = ANY($2))",
    )
    .bind(id)
    .bind(&names)
    .execute(&mut *conn)
    .await
    .map_err(unavailable)?;
    for entry in hosts {
        let done = sqlx::query(
            "INSERT INTO analytics.property_host (host, property_id, environment, created_at)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (host) DO UPDATE SET environment = EXCLUDED.environment
             WHERE analytics.property_host.property_id = EXCLUDED.property_id",
        )
        .bind(&entry.host)
        .bind(id)
        .bind(&entry.environment)
        .bind(now)
        .execute(&mut *conn)
        .await
        .map_err(write_error)?;
        if done.rows_affected() == 0 {
            return Err(AnalyticsError::Conflict(
                "a host is already used by another property".to_owned(),
            ));
        }
    }
    Ok(())
}

async fn put_networks(
    conn: &mut PgConnection,
    id: i16,
    networks: &[String],
) -> Result<(), AnalyticsError> {
    sqlx::query("DELETE FROM analytics.internal_network WHERE property_id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await
        .map_err(unavailable)?;
    for cidr in networks {
        sqlx::query(
            "INSERT INTO analytics.internal_network (property_id, cidr) VALUES ($1, $2::text::cidr)",
        )
        .bind(id)
        .bind(cidr)
        .execute(&mut *conn)
        .await
        .map_err(unavailable)?;
    }
    Ok(())
}

async fn insert_policy(
    conn: &mut PgConnection,
    id: i16,
    version: i32,
    default_mode: ConsentMode,
    modes: &BTreeMap<String, ConsentMode>,
    now: Timestamp,
    cx: &Ctx,
) -> Result<(), AnalyticsError> {
    sqlx::query(
        "INSERT INTO analytics.consent_policy
             (property_id, version, default_mode, modes, created_at, created_by)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(version)
    .bind(default_mode.as_str())
    .bind(Json(modes))
    .bind(now)
    .bind(cx.actor().user_id().as_uuid())
    .execute(conn)
    .await
    .map_err(write_error)?;
    Ok(())
}

pub(crate) async fn load(conn: &mut PgConnection, slug: &str) -> Result<Property, AnalyticsError> {
    let rows = sqlx::query(select_property!("WHERE slug = $1"))
        .bind(slug)
        .fetch_all(&mut *conn)
        .await
        .map_err(unavailable)?;
    assemble(conn, rows)
        .await?
        .into_iter()
        .next()
        .ok_or(AnalyticsError::NotFound)
}

/// The properties by slug that pass the project condition `clause` over the id lists `ids` (every
/// property without one).
pub(crate) async fn load_filtered(
    conn: &mut PgConnection,
    clause: Option<String>,
    ids: impl IntoIterator<Item = Vec<Uuid>>,
) -> Result<Vec<Property>, AnalyticsError> {
    let ids = clause.is_some().then_some(ids).into_iter().flatten();
    let mut query = sqlx::query(sqlx::AssertSqlSafe(list_sql(clause)));
    for ids in ids {
        query = query.bind(ids);
    }
    let rows = query.fetch_all(&mut *conn).await.map_err(unavailable)?;
    assemble(conn, rows).await
}

/// The SQL of the property list: without a condition exactly the text of the list before projects
/// (golden test).
fn list_sql(clause: Option<String>) -> String {
    match clause {
        None => select_property!("ORDER BY slug").to_owned(),
        Some(clause) => format!("{}WHERE {clause} ORDER BY slug", select_property!("")),
    }
}

/// Builds the DTOs of the property rows with their hosts, keys, networks and current policy.
async fn assemble(
    conn: &mut PgConnection,
    rows: Vec<sqlx::postgres::PgRow>,
) -> Result<Vec<Property>, AnalyticsError> {
    let ids: Vec<i16> = rows
        .iter()
        .map(|r| r.try_get("id").map_err(unavailable))
        .collect::<Result<_, _>>()?;
    let mut hosts: BTreeMap<i16, Vec<HostEntry>> = BTreeMap::new();
    for r in sqlx::query(
        "SELECT property_id, host, environment FROM analytics.property_host
         WHERE property_id = ANY($1) ORDER BY host",
    )
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await
    .map_err(unavailable)?
    {
        hosts
            .entry(r.try_get("property_id").map_err(unavailable)?)
            .or_default()
            .push(HostEntry {
                host: r.try_get("host").map_err(unavailable)?,
                environment: r.try_get("environment").map_err(unavailable)?,
            });
    }
    let mut browser: BTreeMap<i16, Vec<BrowserKeyInfo>> = BTreeMap::new();
    for r in sqlx::query(
        "SELECT property_id, key, created_at, expires_at FROM analytics.browser_key
         WHERE property_id = ANY($1) ORDER BY created_at, key",
    )
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await
    .map_err(unavailable)?
    {
        browser
            .entry(r.try_get("property_id").map_err(unavailable)?)
            .or_default()
            .push(BrowserKeyInfo {
                key: r.try_get("key").map_err(unavailable)?,
                created_at: r.try_get("created_at").map_err(unavailable)?,
                expires_at: r.try_get("expires_at").map_err(unavailable)?,
            });
    }
    let mut writes: BTreeMap<i16, Vec<WriteKeyInfo>> = BTreeMap::new();
    for r in sqlx::query(
        "SELECT property_id, id, label, created_at, revoked_at FROM analytics.write_key
         WHERE property_id = ANY($1) ORDER BY created_at, id",
    )
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await
    .map_err(unavailable)?
    {
        writes
            .entry(r.try_get("property_id").map_err(unavailable)?)
            .or_default()
            .push(WriteKeyInfo {
                id: r.try_get("id").map_err(unavailable)?,
                label: r.try_get("label").map_err(unavailable)?,
                created_at: r.try_get("created_at").map_err(unavailable)?,
                revoked_at: r.try_get("revoked_at").map_err(unavailable)?,
            });
    }
    let mut networks: BTreeMap<i16, Vec<String>> = BTreeMap::new();
    for r in sqlx::query(
        "SELECT property_id, cidr::text AS cidr FROM analytics.internal_network
         WHERE property_id = ANY($1) ORDER BY cidr",
    )
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await
    .map_err(unavailable)?
    {
        networks
            .entry(r.try_get("property_id").map_err(unavailable)?)
            .or_default()
            .push(r.try_get("cidr").map_err(unavailable)?);
    }
    let mut policies: BTreeMap<i16, ConsentPolicy> = BTreeMap::new();
    for r in sqlx::query(
        "SELECT DISTINCT ON (property_id) property_id, version, default_mode, modes, created_at
         FROM analytics.consent_policy WHERE property_id = ANY($1)
         ORDER BY property_id, version DESC",
    )
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await
    .map_err(unavailable)?
    {
        let mode: String = r.try_get("default_mode").map_err(unavailable)?;
        let modes: Json<BTreeMap<String, ConsentMode>> = r.try_get("modes").map_err(unavailable)?;
        let version: i32 = r.try_get("version").map_err(unavailable)?;
        policies.insert(
            r.try_get("property_id").map_err(unavailable)?,
            ConsentPolicy {
                version: u32::try_from(version).map_err(unavailable)?,
                default_mode: ConsentMode::parse(&mode).ok_or(AnalyticsError::Internal)?,
                modes: modes.0,
                created_at: r.try_get("created_at").map_err(unavailable)?,
            },
        );
    }
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let id: i16 = r.try_get("id").map_err(unavailable)?;
        let kind: String = r.try_get("kind").map_err(unavailable)?;
        out.push(Property {
            id: id_u16(id)?,
            slug: r.try_get("slug").map_err(unavailable)?,
            name: r.try_get("name").map_err(unavailable)?,
            kind: PropertyKind::parse(&kind).ok_or(AnalyticsError::Internal)?,
            namespace: r.try_get("namespace").map_err(unavailable)?,
            project: None,
            project_id: r.try_get("project_id").map_err(unavailable)?,
            timezone: r.try_get("timezone").map_err(unavailable)?,
            cookie_domain: r.try_get("cookie_domain").map_err(unavailable)?,
            hosts: hosts.remove(&id).unwrap_or_default(),
            browser_keys: browser.remove(&id).unwrap_or_default(),
            write_keys: writes.remove(&id).unwrap_or_default(),
            internal_networks: networks.remove(&id).unwrap_or_default(),
            consent_policy: policies.remove(&id).ok_or(AnalyticsError::Internal)?,
            version: r.try_get("version").map_err(unavailable)?,
            created_at: r.try_get("created_at").map_err(unavailable)?,
            updated_at: r.try_get("updated_at").map_err(unavailable)?,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::Term;

    /// Golden: with isolation off (no project term) the property list is the legacy statement.
    #[test]
    fn the_legacy_list_sql_is_unchanged() {
        assert_eq!(
            list_sql(Term::Legacy.clause("project_id", 1)),
            "SELECT id, slug, name, kind, namespace, timezone, cookie_domain, version, \
             created_at, updated_at, project_id FROM analytics.property ORDER BY slug"
        );
    }

    #[test]
    fn a_scoped_list_adds_the_project_term_before_the_order() {
        let sql = list_sql(Term::In(vec![Uuid::nil()]).clause("project_id", 1));
        assert!(sql.ends_with("FROM analytics.property WHERE project_id = ANY($1) ORDER BY slug"));
        let sql = list_sql(Term::NotIn(Vec::new()).clause("project_id", 1));
        assert!(
            sql.contains("WHERE (project_id IS NOT NULL AND project_id <> ALL($1)) ORDER BY slug")
        );
    }
}
