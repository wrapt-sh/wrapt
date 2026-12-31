//! The query service (plan D9 to D11): `Search` implements `SearchService`.
//!
//! One query is two transactions: a search transaction (repeatable read, read only, one
//! snapshot for every statement) and a graph transaction for the reference lookup and the
//! post-filter. Hits are admitted by three retrievers, post-filtered against the link graph,
//! scored in one statement, collapsed per entity, ordered, grouped and paged in Rust, and only
//! then are the page's titles, snippets and highlights read.

mod cursor;
mod facets;
mod highlight;
mod parse;
mod retrieve;
mod score;

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_authz::module_readable;
use wrapt_core::principal::Principal;
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{Db, DbError, Tx, TxOptions};
use wrapt_graph::{Graph, GraphError, ResolveState};
use wrapt_projects_api::{ProjectChoice, ProjectDirectory, ProjectsError, resolve_project_or_all};
use wrapt_search_api::{
    Chip, Group, Highlights, SearchError, SearchGroup, SearchHit, SearchRequest, SearchResults,
    SearchService, ValidatedRequest,
};

pub use cursor::{Cursor, request_hash};

use retrieve::Plan;
use score::EntityHit;

use crate::SCHEMA;

/// The statement timeout of a query's transactions.
const STATEMENT_TIMEOUT: Duration = Duration::from_secs(2);

/// Longest `chip.status`, in characters.
const CHIP_STATUS_MAX_CHARS: usize = 100;

/// An async hook: called with the entity ids of the page, awaited by the query.
#[doc(hidden)]
pub type QueryHook =
    Arc<dyn Fn(Vec<Uuid>) -> futures_core::future::BoxFuture<'static, ()> + Send + Sync>;

/// Hooks that let a test act between the steps of a query. They are `None` in production:
/// nothing but tests calls [`Search::with_hooks`].
#[doc(hidden)]
#[derive(Clone, Default)]
pub struct QueryHooks {
    /// Runs after the post-filter and scoring, right before the content statement, with the
    /// entities of the page.
    pub before_content: Option<QueryHook>,
}

/// What [`Search`] needs.
#[derive(Clone)]
pub struct SearchDeps {
    /// The database handle (the search and graph transactions).
    pub db: Db,
    /// The link graph: reference resolution and the visibility post-filter.
    pub graph: Graph,
    /// The projects registry's directory, to resolve the `project` parameter (ADR-0112). `None`
    /// in a build without it: a request that names a project is then `unavailable`.
    pub projects: Option<Arc<dyn ProjectDirectory>>,
}

/// The modules whose documents a query leaves out, asked at each query (a plugin that is not
/// enabled hides its module's documents; they stay indexed).
pub type HiddenModules = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// Runs searches as the caller. Cheap to clone.
#[derive(Clone)]
pub struct Search {
    deps: SearchDeps,
    hooks: QueryHooks,
    hidden: Option<HiddenModules>,
}

impl std::fmt::Debug for Search {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Search").finish_non_exhaustive()
    }
}

/// The sort key of one returned hit, for building cursors.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ItemKey {
    /// `0` for the pinned exact-reference entity, else `1`.
    pub tier: u8,
    /// The hit's score.
    pub score: f64,
    /// The entity id.
    pub entity_id: Uuid,
}

/// A query's answer with what is needed to continue it from any hit.
///
/// The REST layer returns [`Page::results`]; the MCP tool, which may cut a page to fit its
/// budget, rebuilds continuation cursors with [`Page::cursor_after`].
#[derive(Debug, Clone)]
pub struct Page {
    /// The response.
    pub results: SearchResults,
    keys: Vec<Vec<ItemKey>>,
    request: ValidatedRequest,
    t0: Timestamp,
}

impl Page {
    /// Whether the request asked for one flat list (`group=none`) rather than groups by kind.
    #[must_use]
    pub fn is_flat(&self) -> bool {
        self.request.group == Group::None
    }

    /// The sort key of an item.
    #[must_use]
    pub fn key(&self, group: usize, item: usize) -> Option<ItemKey> {
        self.keys.get(group)?.get(item).copied()
    }

    /// A cursor that continues group `group` after its item `item`, or from the start of the
    /// group when `item` is `None`. For `group=none` that is the top-level cursor; for
    /// `group=kind` it is the group's own cursor (a `group=none` cursor for that kind). `None`
    /// when the group or the item does not exist.
    #[must_use]
    pub fn cursor_after(&self, group: usize, item: Option<usize>) -> Option<String> {
        let kind = self.results.groups.get(group)?.kind.as_deref();
        let key = match item {
            Some(i) => self.key(group, i)?,
            // sorts before everything: tier 0 with the largest score and the smallest id
            None => ItemKey {
                tier: 0,
                score: f64::MAX,
                entity_id: Uuid::nil(),
            },
        };
        Some(
            Cursor {
                tier: key.tier,
                score: key.score,
                entity_id: key.entity_id,
                t0: self.t0,
                hash: request_hash(&self.request, kind),
            }
            .encode(),
        )
    }
}

/// What the three steps of a query produce before cursors are attached.
struct Answer {
    results: SearchResults,
    keys: Vec<Vec<ItemKey>>,
    /// Per group: more hits follow the returned ones.
    more: Vec<bool>,
}

impl Search {
    /// A search service over `deps`.
    #[must_use]
    pub fn new(deps: SearchDeps) -> Self {
        Self {
            deps,
            hooks: QueryHooks::default(),
            hidden: None,
        }
    }

    /// Leaves out the documents of the modules `hidden` names at each query.
    #[must_use]
    pub fn with_hidden_modules(mut self, hidden: HiddenModules) -> Self {
        self.hidden = Some(hidden);
        self
    }

    fn hidden_modules(&self) -> Vec<String> {
        self.hidden.as_ref().map(|h| h()).unwrap_or_default()
    }

    /// Sets the test hooks.
    #[doc(hidden)]
    #[must_use]
    pub fn with_hooks(mut self, hooks: QueryHooks) -> Self {
        self.hooks = hooks;
        self
    }

    /// Runs one query and returns the answer with the keys to continue it.
    ///
    /// # Errors
    /// [`SearchError`]: `InvalidQuery` for a request or cursor that breaks a rule,
    /// `CursorMismatch` for another query's cursor, `Forbidden` for a scoped token without
    /// `search:read`, `Unavailable` when a statement times out or the database is unreachable,
    /// `Internal` otherwise.
    #[tracing::instrument(
        skip_all,
        fields(q_len = req.q.chars().count(), kinds = req.kinds.as_ref().map_or(0, Vec::len),
               group = ?req.group, entities, hits)
    )]
    pub async fn query_page(&self, cx: &Ctx, req: SearchRequest) -> Result<Page, SearchError> {
        let v = req.validate()?;
        if !module_readable(cx.principal(), "search") {
            return Err(SearchError::Forbidden(
                "requires scope `search:read`".to_owned(),
            ));
        }
        let cursor = v.cursor.as_deref().map(Cursor::decode).transpose()?;
        if let Some(c) = &cursor {
            c.check(&request_hash(&v, None))?;
        }
        let t0 = cursor.as_ref().map_or_else(|| cx.now(), |c| c.t0);

        let project = self.project_filter(cx.principal(), &v).await?;
        let outcome = self
            .run(cx, cx.principal(), &v, project, cursor.as_ref(), t0)
            .await;
        let Answer {
            mut results,
            keys,
            more,
        } = outcome?;

        let mut page = Page {
            results: SearchResults {
                groups: Vec::new(),
                next_cursor: None,
                truncated: false,
            },
            keys,
            request: v,
            t0,
        };
        // Cursors continue after the last hit actually returned.
        page.results = results.clone();
        for (g, more) in more.iter().enumerate() {
            let returned = results.groups[g].items.len();
            if !more || returned == 0 {
                continue;
            }
            let next = page.cursor_after(g, Some(returned - 1));
            match page.request.group {
                Group::Kind => results.groups[g].next_cursor = next,
                Group::None => results.next_cursor = next,
            }
        }
        tracing::Span::current().record(
            "hits",
            results.groups.iter().map(|g| g.items.len()).sum::<usize>(),
        );
        page.results = results;
        Ok(page)
    }

    /// One graph or search transaction at a time: a query never holds two connections, so
    /// concurrent queries cannot exhaust the pool waiting for their second one. Only the scoring
    /// and content statements share a snapshot (REPEATABLE READ); the admission and the graph
    /// post-filter are separate, earlier steps.
    async fn run(
        &self,
        cx: &Ctx,
        principal: &Principal,
        v: &ValidatedRequest,
        project: Option<Uuid>,
        cursor: Option<&Cursor>,
        t0: Timestamp,
    ) -> Result<Answer, SearchError> {
        let raw = parse::tsquery_text(&parse::words(&v.q));
        let key = parse::exact_key(&v.q);
        let reference = parse::reference_candidate(&v.q);
        let hidden = self.hidden_modules();
        let base = Plan {
            principal,
            kinds: v.kinds.as_deref(),
            facets: &v.facets,
            q: &v.q,
            key: &key,
            tsquery: None,
            trigram: parse::trigram_eligible(&v.q),
            canonical: None,
            project,
            hidden_modules: &hidden,
        };

        // Admission: the retrievers run concurrently, each in its own short transaction that
        // holds one connection and releases it before the future ends; none waits for a second
        // connection while holding one. The exact one first needs the canonical reference of
        // the query, which the graph resolves (and releases its connection) before it starts.
        let exact = async {
            // The query as a reference: the canonical key of the entity it names, when visible.
            let canonical = match &reference {
                Some(reference) => self.canonical(cx, principal, reference).await?,
                None => None,
            };
            let plan = Plan {
                canonical: canonical.as_deref(),
                ..base
            };
            let mut tx = self.begin_search(cx, false).await?;
            let ids = retrieve::admit_exact(&mut tx, &plan).await;
            let _ = tx.rollback().await;
            Ok::<_, SearchError>((canonical, ids?))
        };
        let fulltext = async {
            let Some(raw) = raw.as_deref() else {
                return Ok((None, Vec::new()));
            };
            let mut tx = self.begin_search(cx, false).await?;
            let out = async {
                let text = retrieve::resolve_tsquery(&mut tx, raw).await?;
                let ids = retrieve::admit_fulltext(&mut tx, &base, &text).await?;
                Ok::<_, SearchError>((Some(text), ids))
            }
            .await;
            let _ = tx.rollback().await;
            out
        };
        let trigram = async {
            if !base.trigram {
                return Ok(Vec::new());
            }
            let mut tx = self.begin_search(cx, false).await?;
            let ids = retrieve::admit_trigram(&mut tx, &base).await;
            let _ = tx.rollback().await;
            ids
        };
        let ((canonical, exact_ids), (tsquery, text_ids), trigram_ids) =
            tokio::try_join!(exact, fulltext, trigram)?;
        let plan = Plan {
            tsquery: tsquery.as_deref(),
            canonical: canonical.as_deref(),
            ..base
        };
        let mut seen = HashSet::new();
        let admitted: Vec<Uuid> = exact_ids
            .into_iter()
            .chain(text_ids)
            .chain(trigram_ids)
            .filter(|id| seen.insert(*id))
            .collect();
        // The post-filter against the graph.
        let visible: HashSet<Uuid> = if admitted.is_empty() {
            HashSet::new()
        } else {
            let mut gtx = self.begin_graph(cx).await?;
            let visible = self
                .deps
                .graph
                .filter_visible(&mut gtx, principal, &admitted)
                .await
                .map_err(graph_error);
            let _ = gtx.rollback().await;
            visible?
        };
        let survivors: Vec<Uuid> = admitted
            .into_iter()
            .filter(|id| visible.contains(id))
            .collect();
        tracing::Span::current().record("entities", survivors.len());
        if survivors.is_empty() {
            return Ok(Answer {
                results: empty_results(v),
                keys: vec![Vec::new(); usize::from(v.group == Group::None)],
                more: vec![false; usize::from(v.group == Group::None)],
            });
        }

        // Scoring and content in one snapshot.
        let mut stx = self.begin_search(cx, true).await?;
        let answer = self
            .score_and_content(&mut stx, &plan, v, cursor, t0, &survivors)
            .await;
        let _ = stx.rollback().await;
        answer
    }

    /// The project the request names, resolved with the caller's principal (plan decision 3):
    /// `None` for no `project` and for `all` (no extra filter; the visibility predicate still
    /// applies), the project's id for a named one the caller reaches; unknown and unreachable are
    /// the same `ProjectNotFound`.
    async fn project_filter(
        &self,
        principal: &Principal,
        v: &ValidatedRequest,
    ) -> Result<Option<Uuid>, SearchError> {
        let Some(param) = v.project.as_deref() else {
            return Ok(None);
        };
        if param == wrapt_projects_api::ALL {
            return Ok(None);
        }
        let directory = self
            .deps
            .projects
            .as_deref()
            .ok_or(SearchError::Unavailable)?;
        match resolve_project_or_all(directory, principal, Some(param), "search", false).await {
            Ok(ProjectChoice::All) => Ok(None),
            Ok(ProjectChoice::One(project)) => Ok(Some(project.project.id.as_uuid())),
            Err(ProjectsError::NotFound | ProjectsError::ModuleDisabled) => {
                Err(SearchError::ProjectNotFound)
            }
            Err(ProjectsError::Required | ProjectsError::Invalid(_)) => Err(SearchError::invalid(
                "/project",
                "name a project by slug or id, or `all`",
            )),
            Err(ProjectsError::Unavailable) => Err(SearchError::Unavailable),
            Err(_) => Err(SearchError::Internal("project directory".to_owned())),
        }
    }

    async fn score_and_content(
        &self,
        stx: &mut Tx,
        plan: &Plan<'_>,
        v: &ValidatedRequest,
        cursor: Option<&Cursor>,
        t0: Timestamp,
        survivors: &[Uuid],
    ) -> Result<Answer, SearchError> {
        let canonical = plan.canonical;
        // Scoring, collapse, order; then grouping and paging.
        let inputs = retrieve::score_inputs(stx, plan, survivors).await?;
        let hits = score::collapse(inputs, t0, canonical);
        let layout = layout(v, cursor, hits);

        // The page's content, in the same snapshot.
        if let Some(hook) = &self.hooks.before_content {
            let entities = layout
                .groups
                .iter()
                .flat_map(|g| g.items.iter().map(|h| h.entity_id))
                .collect();
            hook(entities).await;
        }
        let doc_ids: Vec<Uuid> = layout
            .groups
            .iter()
            .flat_map(|g| g.items.iter().map(|h| h.best_doc))
            .collect();
        let mut content = retrieve::content(stx, plan, &doc_ids).await?;

        let mut groups = Vec::with_capacity(layout.groups.len());
        let mut keys = Vec::with_capacity(layout.groups.len());
        for planned in layout.groups {
            let mut items = Vec::with_capacity(planned.items.len());
            let mut group_keys = Vec::with_capacity(planned.items.len());
            for hit in &planned.items {
                // A row that failed the predicate in the content statement is not shown.
                let Some(row) = content.remove(&hit.best_doc) else {
                    continue;
                };
                items.push(build_hit(hit, row));
                group_keys.push(ItemKey {
                    tier: hit.tier,
                    score: hit.score,
                    entity_id: hit.entity_id,
                });
            }
            groups.push(SearchGroup {
                kind: planned.kind,
                total_estimate: planned.total,
                items,
                next_cursor: None,
            });
            keys.push(group_keys);
        }
        Ok(Answer {
            results: SearchResults {
                groups,
                next_cursor: None,
                truncated: false,
            },
            keys,
            more: layout.more,
        })
    }

    /// The full-text retriever for `q` run in a search transaction exactly as a query runs it:
    /// its `EXPLAIN (ANALYZE, BUFFERS)` text and the candidate entity ids it admits. For tests
    /// only.
    #[doc(hidden)]
    pub async fn fulltext_probe(
        &self,
        cx: &Ctx,
        q: &str,
    ) -> Result<(String, Vec<Uuid>), SearchError> {
        let principal = cx.principal();
        let words = parse::words(q);
        let raw = parse::tsquery_text(&words)
            .ok_or_else(|| SearchError::Internal("the query has no word".into()))?;
        let key = parse::exact_key(q);
        let plan = Plan {
            principal,
            kinds: None,
            facets: &[],
            q,
            key: &key,
            tsquery: None,
            trigram: false,
            canonical: None,
            project: None,
            hidden_modules: &[],
        };
        let mut tx = self.begin_search(cx, false).await?;
        let out = async {
            let text = retrieve::resolve_tsquery(&mut tx, &raw).await?;
            let explain = retrieve::explain_fulltext(&mut tx, &plan, &text).await?;
            let ids = retrieve::admit_fulltext(&mut tx, &plan, &text).await?;
            Ok::<_, SearchError>((explain, ids))
        }
        .await;
        let _ = tx.rollback().await;
        out
    }

    /// A search transaction; `snapshot` makes it `REPEATABLE READ, READ ONLY`. `SET TRANSACTION`
    /// is allowed until the first query; the settings the role switch sent are `SET LOCAL`,
    /// which take no snapshot.
    async fn begin_search(&self, cx: &Ctx, snapshot: bool) -> Result<Tx, SearchError> {
        let options = TxOptions {
            statement_timeout: Some(STATEMENT_TIMEOUT),
        };
        let mut tx = Tx::begin_with(&self.deps.db, SCHEMA, cx, options)
            .await
            .map_err(|e| db_error_from(&e))?;
        let sql = if snapshot {
            "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY; \
             SET LOCAL work_mem = '32MB'; \
             SET LOCAL pg_trgm.word_similarity_threshold = 0.4; \
             SET LOCAL pg_trgm.similarity_threshold = 0.3"
        } else {
            "SET LOCAL work_mem = '32MB'; \
             SET LOCAL pg_trgm.word_similarity_threshold = 0.4; \
             SET LOCAL pg_trgm.similarity_threshold = 0.3"
        };
        sqlx::raw_sql(sql)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        Ok(tx)
    }

    async fn begin_graph(&self, cx: &Ctx) -> Result<Tx, SearchError> {
        let options = TxOptions {
            statement_timeout: Some(STATEMENT_TIMEOUT),
        };
        Tx::begin_with(&self.deps.db, wrapt_graph::SCHEMA, cx, options)
            .await
            .map_err(|e| db_error_from(&e))
    }

    /// The canonical reference of `reference` when the graph resolves it to a live entity the
    /// viewer may read.
    async fn canonical(
        &self,
        cx: &Ctx,
        principal: &Principal,
        reference: &Ref,
    ) -> Result<Option<String>, SearchError> {
        let mut gtx = self.begin_graph(cx).await?;
        let resolution = self
            .deps
            .graph
            .resolve_one(&mut gtx, principal, reference)
            .await
            .map_err(graph_error);
        let _ = gtx.rollback().await;
        let resolution = resolution?;
        let live = resolution.id.is_some()
            && matches!(
                resolution.state,
                ResolveState::Active | ResolveState::Archived | ResolveState::Merged
            );
        Ok(live
            .then_some(resolution.canonical_ref)
            .flatten()
            .map(|r| r.to_string()))
    }
}

#[async_trait]
impl SearchService for Search {
    async fn query(&self, cx: &Ctx, req: SearchRequest) -> Result<SearchResults, SearchError> {
        self.query_page(cx, req).await.map(|page| page.results)
    }

    async fn purge_module(&self, cx: &Ctx, module: &str) -> Result<u64, SearchError> {
        let internal = |e: &dyn std::fmt::Display| SearchError::Internal(e.to_string());
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx)
            .await
            .map_err(|e| internal(&e))?;
        // The module's index lock, exclusive: waits for every indexer of the module in flight
        // (they hold it shared to their commit) and holds the next ones back until this commit.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(crate::indexer::module_lock_key(module))
            .execute(&mut *tx)
            .await
            .map_err(|e| internal(&e))?;
        // The state rows first: they are found through the documents.
        sqlx::query(
            "DELETE FROM search.entity_state WHERE entity_id IN \
               (SELECT entity_id FROM search.document WHERE module = $1)",
        )
        .bind(module)
        .execute(&mut *tx)
        .await
        .map_err(|e| internal(&e))?;
        sqlx::query("DELETE FROM search.queue WHERE module = $1")
            .bind(module)
            .execute(&mut *tx)
            .await
            .map_err(|e| internal(&e))?;
        // What the module's provider still has (a contact another plugin knows) comes back with
        // the next `search.backfill.missing` run; a module that is gone lists nothing.
        sqlx::query(
            "UPDATE search.backfill SET completed_at = NULL, updated_at = clock_timestamp() \
             WHERE run_id IS NULL AND kind IN \
               (SELECT DISTINCT kind FROM search.document WHERE module = $1)",
        )
        .bind(module)
        .execute(&mut *tx)
        .await
        .map_err(|e| internal(&e))?;
        let n = sqlx::query("DELETE FROM search.document WHERE module = $1")
            .bind(module)
            .execute(&mut *tx)
            .await
            .map_err(|e| internal(&e))?
            .rows_affected();
        tx.commit().await.map_err(|e| internal(&e))?;
        Ok(n)
    }
}

fn empty_results(v: &ValidatedRequest) -> SearchResults {
    let groups = match v.group {
        Group::Kind => Vec::new(),
        Group::None => vec![SearchGroup {
            kind: None,
            total_estimate: 0,
            items: Vec::new(),
            next_cursor: None,
        }],
    };
    SearchResults {
        groups,
        next_cursor: None,
        truncated: false,
    }
}

/// One group before its content is read.
struct PlannedGroup {
    kind: Option<String>,
    total: u32,
    items: Vec<EntityHit>,
}

struct Layout {
    groups: Vec<PlannedGroup>,
    /// Per group: more hits follow the returned ones.
    more: Vec<bool>,
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Groups, pages and orders the sorted entity hits (plan D9, D11).
fn layout(v: &ValidatedRequest, cursor: Option<&Cursor>, hits: Vec<EntityHit>) -> Layout {
    let limit = v.limit as usize;
    match v.group {
        Group::None => {
            let total = count(hits.len());
            let mut rest: Vec<EntityHit> = match cursor {
                Some(c) => hits
                    .into_iter()
                    .filter(|h| score::is_after(h, c.tier, c.score, c.entity_id))
                    .collect(),
                None => hits,
            };
            let more = rest.len() > limit;
            rest.truncate(limit);
            Layout {
                groups: vec![PlannedGroup {
                    kind: None,
                    total,
                    items: rest,
                }],
                more: vec![more],
            }
        }
        Group::Kind => {
            let mut by_kind: BTreeMap<String, Vec<EntityHit>> = BTreeMap::new();
            for hit in hits {
                by_kind.entry(hit.kind.clone()).or_default().push(hit);
            }
            let mut groups: Vec<(PlannedGroup, bool)> = by_kind
                .into_iter()
                .map(|(kind, mut items)| {
                    let total = count(items.len());
                    let more = items.len() > limit;
                    items.truncate(limit);
                    (
                        PlannedGroup {
                            kind: Some(kind),
                            total,
                            items,
                        },
                        more,
                    )
                })
                .collect();
            // Groups are ordered by their best item.
            groups.sort_by(|(a, _), (b, _)| match (a.items.first(), b.items.first()) {
                (Some(x), Some(y)) => score::order(x, y),
                _ => std::cmp::Ordering::Equal,
            });
            let more = groups.iter().map(|(_, m)| *m).collect();
            Layout {
                groups: groups.into_iter().map(|(g, _)| g).collect(),
                more,
            }
        }
    }
}

fn build_hit(hit: &EntityHit, row: retrieve::Content) -> SearchHit {
    let (title_clean, title_ranges) = highlight::split_markers(&row.title_marked);
    // The highlighter returns the whole title; if it ever differs, show no marks, not wrong ones.
    let title_ranges = if title_clean == row.title {
        title_ranges
    } else {
        Vec::new()
    };
    let (snippet, snippet_ranges) = if row.body_empty {
        (None, Vec::new())
    } else {
        let (text, ranges) = highlight::snippet(&row.body_marked);
        if text.is_empty() {
            (None, Vec::new())
        } else {
            (Some(text), ranges)
        }
    };
    let status = match row.status {
        Some(serde_json::Value::String(s)) if s.chars().count() <= CHIP_STATUS_MAX_CHARS => Some(s),
        _ => None,
    };
    let anchor_detail = hit.anchor.as_ref().and_then(|a| {
        let mut value = serde_json::to_value(a).ok()?;
        if let Some(object) = value.as_object_mut() {
            object.remove("type");
        }
        Some(value)
    });
    SearchHit {
        reference: hit.reference.clone(),
        kind: hit.kind.clone(),
        title: row.title,
        subtitle: row.subtitle,
        snippet,
        anchor: hit
            .anchor
            .as_ref()
            .map(|a| format!("{}{}", hit.reference, a.suffix())),
        anchor_detail,
        highlights: Highlights {
            title: title_ranges,
            snippet: snippet_ranges,
        },
        chip: Chip { status },
        more_anchors: hit.more_anchors.clone(),
        score: hit.score,
    }
}

/// Maps a database error to the caller's error: timeouts and an unreachable database are
/// `Unavailable`; nothing else is described (the message could echo content).
pub(super) fn db_error(error: sqlx::Error) -> SearchError {
    db_error_from(&DbError::from_sqlx(error))
}

fn db_error_from(error: &DbError) -> SearchError {
    match error {
        DbError::Unavailable { .. } => SearchError::Unavailable,
        other => SearchError::Internal(format!(
            "database error{}",
            other
                .sqlstate()
                .map(|s| format!(" (sqlstate {s})"))
                .unwrap_or_default()
        )),
    }
}

fn graph_error(error: GraphError) -> SearchError {
    match error {
        GraphError::Db(e) => db_error_from(&e),
        _ => SearchError::Internal("graph lookup failed".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use wrapt_search_api::Anchor;

    use super::*;

    // `layout` and `build_hit` are pure: grouping, paging, group order and the hit's shape are
    // tested here; the SQL is tested against a database in tests/.

    fn hit(n: u128, kind: &str, score: f64) -> EntityHit {
        EntityHit {
            entity_id: Uuid::from_u128(n),
            reference: format!("X-{n}"),
            kind: kind.to_owned(),
            tier: 1,
            score,
            best_doc: Uuid::from_u128(n * 10),
            anchor: None,
            more_anchors: vec![],
        }
    }

    fn req(group: Group, limit: u32) -> ValidatedRequest {
        ValidatedRequest {
            q: "x".into(),
            kinds: None,
            facets: vec![],
            group,
            limit,
            cursor: None,
            project: None,
        }
    }

    fn sorted(mut hits: Vec<EntityHit>) -> Vec<EntityHit> {
        hits.sort_by(score::order);
        hits
    }

    fn cursor_after(h: &EntityHit) -> Cursor {
        Cursor {
            tier: h.tier,
            score: h.score,
            entity_id: h.entity_id,
            t0: "2026-10-24T00:00:00Z".parse().unwrap(),
            hash: String::new(),
        }
    }

    fn ids(l: &Layout, group: usize) -> Vec<u128> {
        l.groups[group]
            .items
            .iter()
            .map(|h| h.entity_id.as_u128())
            .collect()
    }

    #[test]
    fn group_none_pages_with_the_keyset() {
        let hits = sorted((1..=5).map(|n| hit(n, "a", 10.0 - n as f64)).collect());
        let first = layout(&req(Group::None, 2), None, hits.clone());
        assert_eq!(first.groups[0].total, 5);
        assert_eq!(ids(&first, 0), [1, 2]);
        assert_eq!(first.more, vec![true]);
        let c = cursor_after(first.groups[0].items.last().unwrap());
        let next = layout(&req(Group::None, 2), Some(&c), hits.clone());
        assert_eq!(ids(&next, 0), [3, 4]);
        assert_eq!(next.groups[0].total, 5);
        assert_eq!(next.more, vec![true]);
        let c = cursor_after(&next.groups[0].items[1]);
        let last = layout(&req(Group::None, 2), Some(&c), hits);
        assert_eq!(ids(&last, 0), [5]);
        assert_eq!(last.more, vec![false]);
    }

    #[test]
    fn group_kind_limits_each_group_and_orders_groups_by_their_best_item() {
        let hits = sorted(vec![
            hit(1, "note", 5.0),
            hit(2, "meeting", 9.0),
            hit(3, "note", 4.0),
            hit(4, "note", 3.0),
            hit(5, "meeting", 1.0),
        ]);
        let l = layout(&req(Group::Kind, 2), None, hits);
        let kinds: Vec<_> = l.groups.iter().map(|g| g.kind.clone().unwrap()).collect();
        assert_eq!(kinds, ["meeting", "note"]);
        assert_eq!(l.groups[0].total, 2);
        assert_eq!(l.groups[1].total, 3);
        assert_eq!(ids(&l, 1), [1, 3]);
        assert_eq!(l.more, vec![false, true]);
    }

    #[test]
    fn the_pinned_entity_puts_its_group_first() {
        let mut pinned = hit(9, "note", 0.1);
        pinned.tier = 0;
        let hits = sorted(vec![hit(1, "meeting", 50.0), pinned]);
        let l = layout(&req(Group::Kind, 5), None, hits);
        assert_eq!(l.groups[0].kind.as_deref(), Some("note"));
    }

    fn content(
        title_marked: &str,
        body_marked: &str,
        body_empty: bool,
        status: Option<serde_json::Value>,
    ) -> retrieve::Content {
        retrieve::Content {
            doc_id: Uuid::nil(),
            title: title_marked.replace(['\u{e000}', '\u{e001}'], ""),
            subtitle: Some("Oct 16".into()),
            title_marked: title_marked.into(),
            body_marked: body_marked.into(),
            body_empty,
            status,
        }
    }

    #[test]
    fn a_hit_carries_chip_snippet_anchor_and_highlights() {
        let mut h = hit(1, "meeting", 12.4);
        h.reference = "M-41".into();
        h.anchor = Some(Anchor::Segment {
            t_ms: 130_000,
            end_ms: 140_000,
            speaker: Some("P-12".into()),
        });
        h.more_anchors = vec!["M-41@00:03:15".into()];
        let row = content(
            "\u{e000}Northwind\u{e001} pilot",
            "the \u{e000}list\u{e001} with links",
            false,
            Some(serde_json::json!("open")),
        );
        let out = build_hit(&h, row);
        assert_eq!(out.title, "Northwind pilot");
        assert_eq!(out.highlights.title, vec![[0, 9]]);
        assert_eq!(out.highlights.snippet, vec![[4, 8]]);
        assert_eq!(out.snippet.as_deref(), Some("the list with links"));
        assert_eq!(out.chip.status.as_deref(), Some("open"));
        assert_eq!(out.anchor.as_deref(), Some("M-41@00:02:10"));
        assert_eq!(
            out.anchor_detail,
            Some(serde_json::json!({"t_ms": 130_000, "end_ms": 140_000, "speaker": "P-12"}))
        );
        assert_eq!(out.more_anchors, vec!["M-41@00:03:15"]);
        assert!((out.score - 12.4).abs() < f64::EPSILON);
    }

    #[test]
    fn snippet_and_status_edge_cases() {
        let h = hit(1, "a", 1.0);
        let none = build_hit(&h, content("T", "ignored", true, None));
        assert_eq!((none.snippet, none.chip.status), (None, None));
        let long = serde_json::json!("s".repeat(101));
        assert_eq!(
            build_hit(&h, content("T", "x", false, Some(long)))
                .chip
                .status,
            None
        );
        let ok = serde_json::json!("s".repeat(100));
        assert!(
            build_hit(&h, content("T", "x", false, Some(ok)))
                .chip
                .status
                .is_some()
        );
        let number = serde_json::json!(3);
        assert_eq!(
            build_hit(&h, content("T", "x", false, Some(number)))
                .chip
                .status,
            None
        );
    }

    #[test]
    fn a_title_the_highlighter_changed_gets_no_marks() {
        let mut row = content("\u{e000}Norbwind\u{e001}", "", true, None);
        row.title = "Northwind".into();
        assert!(
            build_hit(&hit(1, "a", 1.0), row)
                .highlights
                .title
                .is_empty()
        );
    }
}
