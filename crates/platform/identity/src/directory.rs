//! The people directory: minimal profiles, caller visibility and ranked keyset search (ID2).

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use sqlx::{FromRow, Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, Role};
use wrapt_db::Tx;

use crate::users::valid_handle;
use crate::{Identity, IdentityError, SCHEMA};

/// The most people a search page can contain.
pub const DIRECTORY_PAGE_MAX: u32 = 50;
/// The most distinct ids and normalised handles a batch can request.
pub const DIRECTORY_BATCH_MAX: usize = 100;
/// The longest normalised search query, in characters.
pub const DIRECTORY_QUERY_MAX: usize = 64;

/// The fields needed to name a colleague, without account or authorization details.
#[derive(Debug, Clone, PartialEq, Eq, FromRow, Serialize, Deserialize)]
pub struct DirectoryEntry {
    /// The user's id.
    pub id: UserId,
    /// The handle, including its `@`.
    pub handle: String,
    /// The display name.
    pub display_name: String,
    /// The identity provider's avatar, when one is stored.
    pub avatar_url: Option<String>,
    /// Whether the user's status is `active`.
    pub active: bool,
}

/// A person's brief: what is needed to name a colleague (the minimal directory profile).
pub type PersonBrief = DirectoryEntry;

/// The last row of a directory page, in the search's ordering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryKey {
    /// The matching bucket (0 to 3; 0 when browsing).
    pub bucket: u8,
    /// The lowercased, accent-folded display name.
    pub sort_name: String,
    /// The tie-breaker for equal names in the same bucket.
    pub id: UserId,
}

/// A ranked search or browse of the people visible to the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryQuery<'a> {
    /// A name or handle; an absent or empty query browses the directory.
    pub q: Option<&'a str>,
    /// Include suspended and deactivated people as well as active ones.
    pub include_inactive: bool,
    /// Continue strictly after this row of the same search.
    pub after: Option<DirectoryKey>,
    /// The page size (1 to 50).
    pub limit: u32,
}

/// A page of minimal profiles and a continuation only when more rows exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryPage {
    /// The people in search order.
    pub entries: Vec<DirectoryEntry>,
    /// The last returned row, if another page exists.
    pub next: Option<DirectoryKey>,
}

/// An id or a handle with or without its leading `@`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectoryLookupKey<'a> {
    /// A user id; this form can also name the system user.
    Id(UserId),
    /// A case-insensitive handle; this form never names the system user.
    Handle(&'a str),
}

#[derive(FromRow)]
struct SearchRow {
    #[sqlx(flatten)]
    entry: DirectoryEntry,
    bucket: i32,
    sort_name: String,
}

impl Identity {
    /// Searches visible, non-system people by handle and name, or browses by name. Exact
    /// handles precede handle prefixes, name word prefixes and trigram matches, in that order.
    /// Continuation is strictly after `(bucket, sort_name, id)`; a changed sort key can move a
    /// person across the cursor between pages.
    ///
    /// # Errors
    /// [`IdentityError::Invalid`] for a limit outside 1 to 50 or a normalised query over 64
    /// characters, or a database failure.
    #[tracing::instrument(skip_all, fields(
        limit = query.limit, has_q = query.q.is_some(),
        include_inactive = query.include_inactive, has_after = query.after.is_some()
    ))]
    pub async fn directory_search(
        &self,
        cx: &Ctx,
        query: DirectoryQuery<'_>,
    ) -> Result<DirectoryPage, IdentityError> {
        if !(1..=DIRECTORY_PAGE_MAX).contains(&query.limit) {
            return Err(IdentityError::Invalid("directory limit must be 1 to 50"));
        }
        let trimmed = query.q.unwrap_or_default().trim();
        let normalised = trimmed.strip_prefix('@').unwrap_or(trimmed).to_lowercase();
        let query_len = normalised.chars().count();
        if query_len > DIRECTORY_QUERY_MAX {
            return Err(IdentityError::Invalid("directory query is too long"));
        }

        let mut sql = QueryBuilder::<Postgres>::new(
            "WITH needle AS (SELECT lower(public.unaccent('public.unaccent'::regdictionary, ",
        );
        sql.push_bind(normalised).push(
            r#"::text)) AS q),
               pattern AS (
                   SELECT q, replace(replace(replace(q, '\', '\\'), '%', '\%'), '_', '\_') AS escaped
                   FROM needle
               ),
               visible AS (
                   SELECT u.id, u.handle, u.display_name, u.avatar_url, u.status = 'active' AS active,
                          lower(public.unaccent('public.unaccent'::regdictionary, u.display_name)) AS sort_name,
                          lower(public.unaccent('public.unaccent'::regdictionary, substring(u.handle from 2))) AS bare_handle
                   FROM identity."user" u WHERE "#,
        );
        push_visibility(&mut sql, cx.principal());
        if !query.include_inactive {
            sql.push(" AND u.status = 'active'");
        }
        sql.push(
            r#"), ranked AS (
                   SELECT visible.*,
                          CASE WHEN q = '' OR bare_handle = q THEN 0
                               WHEN bare_handle LIKE escaped || '%' ESCAPE '\' THEN 1
                               WHEN sort_name LIKE escaped || '%' ESCAPE '\'
                                 OR sort_name LIKE '% ' || escaped || '%' ESCAPE '\' THEN 2
                               WHEN "#,
        );
        sql.push_bind(query_len >= 3).push(
            " AND public.word_similarity(q, sort_name) >= 0.4 THEN 3 ELSE 4 END AS bucket \
             FROM visible CROSS JOIN pattern) \
             SELECT id, handle, display_name, avatar_url, active, bucket, sort_name \
             FROM ranked WHERE bucket < 4",
        );
        if let Some(after) = query.after {
            sql.push(" AND (bucket, sort_name, id) > (")
                .push_bind(i32::from(after.bucket))
                .push(", ")
                .push_bind(after.sort_name)
                .push(", ")
                .push_bind(after.id.as_uuid())
                .push(")");
        }
        sql.push(" ORDER BY bucket, sort_name, id LIMIT ")
            .push_bind(i64::from(query.limit) + 1);
        let mut tx = Tx::begin(self.lookup_db(), SCHEMA, cx).await?;
        let mut rows = sql
            .build_query_as::<SearchRow>()
            .fetch_all(&mut *tx)
            .await?;
        tx.rollback().await?;

        let next = if rows.len() > query.limit as usize {
            rows.truncate(query.limit as usize);
            rows.last()
                .map(|row| {
                    Ok::<_, IdentityError>(DirectoryKey {
                        bucket: u8::try_from(row.bucket)
                            .map_err(|_| IdentityError::Internal("unknown directory bucket"))?,
                        sort_name: row.sort_name.clone(),
                        id: row.entry.id,
                    })
                })
                .transpose()?
        } else {
            None
        };
        Ok(DirectoryPage {
            entries: rows.into_iter().map(|row| row.entry).collect(),
            next,
        })
    }

    /// The visible person of any status named by `key`. The system user is returned by id
    /// to every caller, but never by handle.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] for an unknown or invisible user,
    /// [`IdentityError::Invalid`] for a malformed handle, or a database failure.
    #[tracing::instrument(skip_all, fields(by_id = matches!(key, DirectoryLookupKey::Id(_))))]
    pub async fn directory_get(
        &self,
        cx: &Ctx,
        key: DirectoryLookupKey<'_>,
    ) -> Result<DirectoryEntry, IdentityError> {
        let mut sql = QueryBuilder::<Postgres>::new(
            "SELECT u.id, u.handle, u.display_name, u.avatar_url, u.status = 'active' AS active \
             FROM identity.\"user\" u WHERE ",
        );
        match key {
            DirectoryLookupKey::Id(id) => {
                sql.push("u.id = ")
                    .push_bind(id.as_uuid())
                    .push(" AND (u.is_system OR ");
                push_visibility(&mut sql, cx.principal());
                sql.push(")");
            }
            DirectoryLookupKey::Handle(handle) => {
                sql.push("u.handle = ")
                    .push_bind(normalise_handle(handle)?)
                    .push(" AND ");
                push_visibility(&mut sql, cx.principal());
            }
        }
        let mut tx = Tx::begin(self.lookup_db(), SCHEMA, cx).await?;
        let entry = sql
            .build_query_as::<DirectoryEntry>()
            .fetch_optional(&mut *tx)
            .await?;
        tx.rollback().await?;
        entry.ok_or(IdentityError::NotFound)
    }

    /// The visible people of any status named by `keys`, once each: ids in order of first
    /// appearance, then handles in order of first appearance. Unknown and invisible keys are
    /// omitted. An empty input returns an empty vector.
    ///
    /// # Errors
    /// [`IdentityError::Invalid`] for a malformed handle or more than 100 distinct keys,
    /// or a database failure.
    #[tracing::instrument(skip_all, fields(keys = keys.len()))]
    pub async fn directory_lookup(
        &self,
        cx: &Ctx,
        keys: &[DirectoryLookupKey<'_>],
    ) -> Result<Vec<DirectoryEntry>, IdentityError> {
        let mut ids = Vec::new();
        let mut handles = Vec::new();
        let mut seen_ids = HashSet::new();
        let mut seen_handles = HashSet::new();
        for key in keys {
            match key {
                DirectoryLookupKey::Id(id) => {
                    if seen_ids.insert(id.as_uuid()) {
                        ids.push(id.as_uuid());
                    }
                }
                DirectoryLookupKey::Handle(handle) => {
                    let handle = normalise_handle(handle)?;
                    if seen_handles.insert(handle.clone()) {
                        handles.push(handle);
                    }
                }
            }
            if ids.len() + handles.len() > DIRECTORY_BATCH_MAX {
                return Err(IdentityError::Invalid("directory batch has too many keys"));
            }
        }
        if ids.is_empty() && handles.is_empty() {
            return Ok(Vec::new());
        }

        let mut sql = lookup_sql(cx.principal(), &ids, &handles);
        let mut tx = Tx::begin(self.lookup_db(), SCHEMA, cx).await?;
        let rows = sql
            .build_query_as::<DirectoryEntry>()
            .fetch_all(&mut *tx)
            .await?;
        tx.rollback().await?;

        let by_handle: HashMap<String, Uuid> = rows
            .iter()
            .map(|entry| (entry.handle.clone(), entry.id.as_uuid()))
            .collect();
        let mut by_id: HashMap<Uuid, DirectoryEntry> = rows
            .into_iter()
            .map(|entry| (entry.id.as_uuid(), entry))
            .collect();
        let mut entries = Vec::with_capacity(by_id.len());
        for id in ids {
            if let Some(entry) = by_id.remove(&id) {
                entries.push(entry);
            }
        }
        for handle in handles {
            if let Some(entry) = by_handle.get(&handle).and_then(|id| by_id.remove(id)) {
                entries.push(entry);
            }
        }
        Ok(entries)
    }

    /// [`directory_lookup`](Self::directory_lookup) by id for many people, as a map: the visible
    /// people of any status named by `ids` (the system user included, as by id), keyed by id.
    /// Unknown and invisible ids are omitted. The ids are looked up in chunks of
    /// [`DIRECTORY_BATCH_MAX`] inside one transaction, so the statement count does not depend on
    /// how many people are asked for below that size. An empty input costs no statement.
    ///
    /// # Errors
    /// A database failure.
    #[tracing::instrument(skip_all, fields(ids = ids.len()))]
    pub async fn display_names(
        &self,
        cx: &Ctx,
        ids: &[UserId],
    ) -> Result<HashMap<UserId, PersonBrief>, IdentityError> {
        let mut seen = HashSet::new();
        let distinct: Vec<Uuid> = ids
            .iter()
            .map(UserId::as_uuid)
            .filter(|id| seen.insert(*id))
            .collect();
        if distinct.is_empty() {
            return Ok(HashMap::new());
        }
        let mut tx = Tx::begin(self.lookup_db(), SCHEMA, cx).await?;
        let mut out = HashMap::with_capacity(distinct.len());
        for chunk in distinct.chunks(DIRECTORY_BATCH_MAX) {
            let rows = lookup_sql(cx.principal(), chunk, &[])
                .build_query_as::<DirectoryEntry>()
                .fetch_all(&mut *tx)
                .await?;
            out.extend(rows.into_iter().map(|entry| (entry.id, entry)));
        }
        tx.rollback().await?;
        Ok(out)
    }
}

/// The lookup statement of [`Identity::directory_lookup`]: people by id or handle under the
/// caller's visibility; the system user only by id.
fn lookup_sql(principal: &Principal, ids: &[Uuid], handles: &[String]) -> QueryBuilder<Postgres> {
    let mut sql = QueryBuilder::<Postgres>::new(
        "SELECT u.id, u.handle, u.display_name, u.avatar_url, u.status = 'active' AS active \
         FROM identity.\"user\" u WHERE (u.id = ANY(",
    );
    sql.push_bind(ids)
        .push(") OR u.handle = ANY(")
        .push_bind(handles)
        .push(")) AND ((u.is_system AND u.id = ANY(")
        .push_bind(ids)
        .push(")) OR ");
    push_visibility(&mut sql, principal);
    sql.push(")");
    sql
}

/// The identity metadata rule, independent of module scopes and data-class grants. The
/// caller handles the system user's id exception separately; this predicate always excludes it.
fn push_visibility(sql: &mut QueryBuilder<Postgres>, principal: &Principal) {
    sql.push("(NOT u.is_system AND ");
    if principal.is_system() || matches!(principal.role, Role::Admin | Role::Member) {
        sql.push("true");
    } else {
        sql.push("(u.id = ANY(")
            .push_bind(&principal.principal_ids)
            .push(") OR EXISTS (SELECT 1 FROM identity.group_member gm WHERE gm.user_id = u.id AND gm.group_id = ANY(")
            .push_bind(&principal.principal_ids)
            .push(")))");
    }
    sql.push(")");
}

fn normalise_handle(handle: &str) -> Result<String, IdentityError> {
    let trimmed = handle.trim();
    let normalised = format!(
        "@{}",
        trimmed.strip_prefix('@').unwrap_or(trimmed).to_lowercase()
    );
    if !valid_handle(&normalised) {
        return Err(IdentityError::Invalid("a directory handle is not valid"));
    }
    Ok(normalised)
}
