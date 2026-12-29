//! The three statements of a query (plan D10, D11): admission, scoring and content. All run in
//! the one repeatable-read snapshot of the search transaction and all AND the caller's
//! visibility predicate, so no row the caller may not read is ever selected.

use std::collections::HashMap;

use serde_json::Value;
use sqlx::{FromRow, Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_authz::{ModuleTerm, ProjectTerm, visibility_predicate_multi_in_project};
use wrapt_core::Timestamp;
use wrapt_core::principal::{Principal, ProjectSet};
use wrapt_db::Tx;
use wrapt_db::fragment;
use wrapt_graph::sql::{HOME_ONLY_FACET_PREFIXES, SHAREABLE_MODULES, WORKSPACE_LEVEL_MODULES};
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_search_api::{Anchor, FacetCondition, Part, SearchError};

use super::db_error;
use super::facets;
use super::highlight::{START, STOP};
use super::score::DocInputs;

/// Entities each retriever admits per kind.
pub(crate) const CANDIDATES: i64 = 100;

/// The text search configurations whose parsings of the query are OR-ed (ADR-0011).
const CONFIGS: [&str; 4] = [
    "search.simple",
    "search.english",
    "search.german",
    "search.russian",
];

/// `ts_headline` options for a snippet: one fragment of 8 to 24 words.
const SNIPPET_OPTIONS: &str =
    "StartSel=\"\u{e000}\", StopSel=\"\u{e001}\", MaxFragments=1, MinWords=8, MaxWords=24";
/// `ts_headline` options for a title: the whole title, matches marked.
const TITLE_OPTIONS: &str = "StartSel=\"\u{e000}\", StopSel=\"\u{e001}\", HighlightAll=true";

/// Starts a retriever statement: the per-entity best score of every matching document, hashed
/// (the search transaction's `work_mem` holds it; no sort of the matches).
const AGG_PREFIX: &str = "WITH agg AS MATERIALIZED (";

/// Ends a retriever statement: the top [`CANDIDATES`] entities of each kind of `agg` by score then
/// id, one bounded top-N heapsort per kind (a LATERAL over the kinds present), so the matches are
/// never fully sorted.
fn push_top_per_kind(qb: &mut QueryBuilder<Postgres>) {
    qb.push(
        ") SELECT t.entity_id FROM (SELECT DISTINCT kind FROM agg) k CROSS JOIN LATERAL \
         (SELECT a.entity_id FROM agg a WHERE a.kind = k.kind ORDER BY a.s DESC, a.entity_id \
         LIMIT ",
    );
    qb.push_bind(CANDIDATES);
    qb.push(") t");
}

/// What a query asks of the index, after parsing.
pub(crate) struct Plan<'a> {
    pub principal: &'a Principal,
    pub kinds: Option<&'a [String]>,
    pub facets: &'a [FacetCondition],
    /// The trimmed query text.
    pub q: &'a str,
    /// The query upper-cased, the form keywords are stored in.
    pub key: &'a str,
    /// The resolved tsquery text (the distinct parsings OR-ed), `None` when the query has no
    /// word.
    pub tsquery: Option<&'a str>,
    /// Whether the trigram retriever runs.
    pub trigram: bool,
    /// The canonical reference of an exact-reference query, when the viewer's graph shows it.
    pub canonical: Option<&'a str>,
    /// The project the `project` parameter named (decision 3): `None` adds no filter. Applied to
    /// the full-text and trigram retrievers only; an exact-reference lookup ignores it.
    pub project: Option<Uuid>,
    /// Modules whose documents are left out (their plugin is not enabled); empty excludes none.
    pub hidden_modules: &'a [String],
}

fn authz_error(error: &wrapt_authz::AuthzError) -> SearchError {
    SearchError::Internal(format!("visibility predicate: {error}"))
}

impl Plan<'_> {
    /// `<predicate> [AND kind filter] [AND facet filters]`, aliased `d`.
    fn push_filters(&self, qb: &mut QueryBuilder<Postgres>) -> Result<(), SearchError> {
        let predicate = visibility_predicate_multi_in_project(
            self.principal,
            "d",
            "entity_id",
            ModuleTerm::Sourced {
                module: "module",
                openers: "openers",
            },
            ProjectTerm::mixed("project_id", WORKSPACE_LEVEL_MODULES)
                .shared("shared_project_ids", SHAREABLE_MODULES),
        )
        .map_err(|e| authz_error(&e))?;
        fragment::push(qb, &predicate);
        if !self.hidden_modules.is_empty() {
            qb.push(" AND d.module <> ALL(");
            qb.push_bind(self.hidden_modules.to_vec());
            qb.push("::text[])");
        }
        if let Some(kinds) = self.kinds {
            qb.push(" AND d.kind = ANY(");
            qb.push_bind(kinds.to_vec());
            qb.push("::text[])");
        }
        facets::push_conditions(qb, "d", self.facets);
        self.push_home_only_facets(qb);
        Ok(())
    }

    /// When a facet condition names the home project's CRM data (`company_*`), a project-scoped
    /// reader who reaches a shareable module's document only through a share (its home project is
    /// not theirs, or the module is off there for them) gets no such document: for each shareable
    /// module `m`, `(d.module <> 'm' OR d.project_id IS NULL OR <home reachable and m on>)`. It
    /// sits in `push_filters`, so every retriever, the count, the cursors and the content
    /// statement apply it; the same rule as `via_share_only` in the Meetings module. Unscoped
    /// readers are unchanged.
    fn push_home_only_facets(&self, qb: &mut QueryBuilder<Postgres>) {
        let home_only = self.facets.iter().any(|c| {
            HOME_ONLY_FACET_PREFIXES
                .iter()
                .any(|prefix| c.field.starts_with(prefix))
        });
        if !home_only || !self.principal.projects.is_scoped() {
            return;
        }
        for module in SHAREABLE_MODULES {
            let off: Vec<Uuid> = self
                .principal
                .modules_off
                .iter()
                .filter(|o| o.module == *module)
                .map(|o| o.project)
                .collect();
            qb.push(" AND (d.module <> ");
            qb.push_bind((*module).to_owned());
            qb.push(" OR d.project_id IS NULL OR ");
            match &self.principal.projects {
                ProjectSet::List(ids) => {
                    let reach: Vec<Uuid> =
                        ids.iter().copied().filter(|id| !off.contains(id)).collect();
                    qb.push("d.project_id = ANY(");
                    qb.push_bind(reach);
                    qb.push("::uuid[])");
                }
                _ if off.is_empty() => {
                    qb.push("true");
                }
                _ => {
                    qb.push("d.project_id <> ALL(");
                    qb.push_bind(off);
                    qb.push("::uuid[])");
                }
            }
            qb.push(")");
        }
    }

    /// `AND d.project_id = $p` when the query names a project, plus (PJ4S) the documents of a
    /// shareable module shared with it: `(d.project_id = $p OR (d.module = ANY($shareable) AND
    /// $p = ANY(d.shared_project_ids)))`. A shareable module the caller has switched off in `$p` is
    /// left out of both arms, and the shared arm goes while isolation is off. While isolation is off
    /// (`Unscoped`) a null project counts as the Default project (the null-as-first-project
    /// rule), so naming Default also admits the rows with no project.
    fn push_project(&self, qb: &mut QueryBuilder<Postgres>) {
        let Some(project) = self.project else {
            return;
        };
        if matches!(self.principal.projects, ProjectSet::Unscoped) && project == DEFAULT_PROJECT_ID
        {
            qb.push(" AND (d.project_id = ");
            qb.push_bind(project);
            qb.push(" OR d.project_id IS NULL)");
        } else if matches!(self.principal.projects, ProjectSet::Unscoped) {
            qb.push(" AND d.project_id = ");
            qb.push_bind(project);
        } else {
            // The shareable modules switched off in the named project are out of both the home
            // match and the shared match: a person who reaches the meeting through another
            // project does not see it in a search scoped to this one.
            let off: Vec<String> = self
                .principal
                .modules_off
                .iter()
                .filter(|o| o.project == project && SHAREABLE_MODULES.contains(&o.module.as_str()))
                .map(|o| o.module.clone())
                .collect();
            let on: Vec<String> = SHAREABLE_MODULES
                .iter()
                .filter(|m| !off.iter().any(|o| o == *m))
                .map(|m| (*m).to_owned())
                .collect();
            qb.push(" AND (d.project_id = ");
            qb.push_bind(project);
            if !off.is_empty() {
                qb.push(" AND d.module <> ALL(");
                qb.push_bind(off);
                qb.push("::text[])");
            }
            qb.push(" OR (d.module = ANY(");
            qb.push_bind(on);
            qb.push("::text[]) AND ");
            qb.push_bind(project);
            qb.push(" = ANY(d.shared_project_ids)))");
        }
    }

    /// The resolved tsquery (see [`resolve_tsquery`]) as a constant of the statement.
    fn push_tsquery(&self, qb: &mut QueryBuilder<Postgres>, text: &str) {
        qb.push_bind(text.to_owned());
        qb.push("::tsquery");
    }

    /// The exact condition: the canonical reference or a keyword equal to the query.
    fn push_exact(&self, qb: &mut QueryBuilder<Postgres>) {
        qb.push("(");
        if let Some(canonical) = self.canonical {
            qb.push("d.ref = ");
            qb.push_bind(canonical.to_owned());
            qb.push(" OR ");
        }
        qb.push("d.keywords @> ARRAY[");
        qb.push_bind(self.key.to_owned());
        qb.push("]::text[])");
    }

    /// The trigram condition. Titles and keywords use `word_similarity` (a typo of a word inside
    /// a longer text); a reference is a whole token, so it uses `similarity` with its own
    /// threshold: `word_similarity` would match every reference that shares the prefix
    /// (`WG12` against all `WG-n`).
    fn push_trigram_condition(&self, qb: &mut QueryBuilder<Postgres>) {
        qb.push_bind(self.q.to_owned());
        qb.push(" <% d.title OR ");
        qb.push_bind(self.q.to_owned());
        qb.push(" <% d.keyword_text OR ");
        qb.push_bind(self.q.to_owned());
        qb.push(" % d.ref");
    }

    fn push_trigram_score(&self, qb: &mut QueryBuilder<Postgres>) {
        qb.push("greatest(word_similarity(");
        qb.push_bind(self.q.to_owned());
        qb.push(", d.title), word_similarity(");
        qb.push_bind(self.q.to_owned());
        qb.push(", d.keyword_text), similarity(");
        qb.push_bind(self.q.to_owned());
        qb.push(", d.ref))");
    }

    /// One retriever: the top [`CANDIDATES`] entities per kind by `score`, over documents
    /// matching `condition`.
    fn push_retriever(
        &self,
        qb: &mut QueryBuilder<Postgres>,
        in_project: bool,
        score: impl FnOnce(&Self, &mut QueryBuilder<Postgres>),
        condition: impl FnOnce(&Self, &mut QueryBuilder<Postgres>),
    ) -> Result<(), SearchError> {
        qb.push(AGG_PREFIX);
        qb.push("SELECT d.entity_id, d.kind, max(");
        score(self, qb);
        qb.push(") AS s FROM search.document d WHERE (");
        condition(self, qb);
        qb.push(") AND ");
        self.push_filters(qb)?;
        if in_project {
            self.push_project(qb);
        }
        qb.push(" GROUP BY d.entity_id, d.kind");
        push_top_per_kind(qb);
        Ok(())
    }
}

/// The query's parsings under the four configurations, normalised by Postgres and reduced to
/// the distinct non-empty ones, OR-ed into one `tsquery` text. Identical parsings (a name has
/// the same stem in every language) collapse, so the ranking work is not multiplied. An empty
/// string (only stop words) is a query that matches nothing.
pub(crate) async fn resolve_tsquery(tx: &mut Tx, raw: &str) -> Result<String, SearchError> {
    let mut qb = QueryBuilder::<Postgres>::new("SELECT ");
    for (i, config) in CONFIGS.iter().enumerate() {
        if i > 0 {
            qb.push(", ");
        }
        qb.push(format!("to_tsquery('{config}', "));
        qb.push_bind(raw.to_owned());
        qb.push(")::text");
    }
    let parsed: (String, String, String, String) = qb
        .build_query_as()
        .fetch_one(&mut **tx)
        .await
        .map_err(db_error)?;
    Ok(join_parsings([parsed.0, parsed.1, parsed.2, parsed.3]))
}

/// The distinct non-empty parsings OR-ed (in the order of [`CONFIGS`]).
pub(crate) fn join_parsings(parsings: impl IntoIterator<Item = String>) -> String {
    let mut distinct: Vec<String> = Vec::new();
    for p in parsings {
        if !p.is_empty() && !distinct.contains(&p) {
            distinct.push(p);
        }
    }
    if distinct.len() == 1 {
        return distinct.remove(0);
    }
    distinct
        .iter()
        .map(|p| format!("({p})"))
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Exact retriever: the canonical reference or a keyword equal to the query.
pub(crate) async fn admit_exact(tx: &mut Tx, plan: &Plan<'_>) -> Result<Vec<Uuid>, SearchError> {
    let mut qb = QueryBuilder::<Postgres>::new("");
    plan.push_retriever(
        &mut qb,
        false,
        |p, qb| {
            if let Some(canonical) = p.canonical {
                qb.push("(CASE WHEN d.ref = ");
                qb.push_bind(canonical.to_owned());
                qb.push(" THEN 2.0 ELSE 1.0 END)::float8");
            } else {
                qb.push("1.0::float8");
            }
        },
        Plan::push_exact,
    )?;
    fetch_ids(tx, qb).await
}

/// Full-text retriever statement over the resolved tsquery `text`, after `prefix`.
fn fulltext_builder(
    plan: &Plan<'_>,
    text: &str,
    prefix: &str,
) -> Result<QueryBuilder<Postgres>, SearchError> {
    let mut qb = QueryBuilder::<Postgres>::new(prefix);
    plan.push_retriever(
        &mut qb,
        true,
        |p, qb| {
            qb.push("ts_rank_cd(d.tsv, ");
            p.push_tsquery(qb, text);
            qb.push(", 32)::float8");
        },
        |p, qb| {
            qb.push("d.tsv @@ ");
            p.push_tsquery(qb, text);
        },
    )?;
    Ok(qb)
}

/// Full-text retriever over the resolved tsquery `text`.
pub(crate) async fn admit_fulltext(
    tx: &mut Tx,
    plan: &Plan<'_>,
    text: &str,
) -> Result<Vec<Uuid>, SearchError> {
    fetch_ids(tx, fulltext_builder(plan, text, "")?).await
}

/// The `EXPLAIN (ANALYZE, BUFFERS)` text of the full-text retriever statement (plan tests).
pub(crate) async fn explain_fulltext(
    tx: &mut Tx,
    plan: &Plan<'_>,
    text: &str,
) -> Result<String, SearchError> {
    let mut qb = fulltext_builder(plan, text, "EXPLAIN (ANALYZE, BUFFERS) ")?;
    let rows: Vec<(String,)> = qb
        .build_query_as()
        .fetch_all(&mut **tx)
        .await
        .map_err(db_error)?;
    Ok(rows
        .into_iter()
        .map(|(l,)| l)
        .collect::<Vec<_>>()
        .join("\n"))
}

/// Trigram retriever: one scan per column, each on its own index (an OR over the three columns
/// makes the planner fall back to a sequential scan).
pub(crate) async fn admit_trigram(tx: &mut Tx, plan: &Plan<'_>) -> Result<Vec<Uuid>, SearchError> {
    let mut qb = QueryBuilder::<Postgres>::new(AGG_PREFIX);
    qb.push("SELECT u.entity_id, u.kind, max(u.s) AS s FROM (");
    for (i, (condition, score)) in [
        (" <% d.title", "word_similarity(%Q, d.title)"),
        (" <% d.keyword_text", "word_similarity(%Q, d.keyword_text)"),
        (" % d.ref", "similarity(%Q, d.ref)"),
    ]
    .iter()
    .enumerate()
    {
        if i > 0 {
            qb.push(" UNION ALL ");
        }
        let (before, after) = score.split_once("%Q").unwrap_or((score, ""));
        qb.push(format!("SELECT d.entity_id, d.kind, {before}"));
        qb.push_bind(plan.q.to_owned());
        qb.push(format!(
            "{after}::float8 AS s FROM search.document d WHERE "
        ));
        qb.push_bind(plan.q.to_owned());
        qb.push(format!("{condition} AND "));
        plan.push_filters(&mut qb)?;
        plan.push_project(&mut qb);
    }
    qb.push(") u GROUP BY u.entity_id, u.kind");
    push_top_per_kind(&mut qb);
    fetch_ids(tx, qb).await
}

async fn fetch_ids(tx: &mut Tx, mut qb: QueryBuilder<Postgres>) -> Result<Vec<Uuid>, SearchError> {
    let rows: Vec<(Uuid,)> = qb
        .build_query_as()
        .fetch_all(&mut **tx)
        .await
        .map_err(db_error)?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

#[derive(FromRow)]
struct ScoreRow {
    doc_id: Uuid,
    entity_id: Uuid,
    #[sqlx(rename = "ref")]
    reference: String,
    kind: String,
    part: String,
    anchor: Option<Value>,
    exact: bool,
    title_exact: bool,
    fulltext: f32,
    trigram: f32,
    affinity: bool,
    plain: bool,
    status: Option<Value>,
    at: Timestamp,
}

/// Every component for every matching document of the surviving entities.
pub(crate) async fn score_inputs(
    tx: &mut Tx,
    plan: &Plan<'_>,
    entities: &[Uuid],
) -> Result<Vec<DocInputs>, SearchError> {
    let mut qb = QueryBuilder::<Postgres>::new(
        "SELECT d.doc_id, d.entity_id, d.ref, d.kind, d.part, d.anchor, ",
    );
    plan.push_exact(&mut qb);
    qb.push(" AS exact, lower(public.unaccent(d.title)) = lower(public.unaccent(");
    qb.push_bind(plan.q.to_owned());
    qb.push(")) AS title_exact, ");
    match plan.tsquery {
        Some(text) => {
            qb.push("CASE WHEN d.tsv @@ ");
            plan.push_tsquery(&mut qb, text);
            qb.push(" THEN ts_rank_cd(d.tsv, ");
            plan.push_tsquery(&mut qb, text);
            qb.push(", 32) ELSE 0 END::float4");
        }
        None => {
            qb.push("0::float4");
        }
    }
    qb.push(" AS fulltext, ");
    if plan.trigram {
        plan.push_trigram_score(&mut qb);
        qb.push("::float4");
    } else {
        qb.push("0::float4");
    }
    qb.push(" AS trigram, d.affinity @> ARRAY[");
    qb.push_bind(plan.principal.user_id.as_uuid());
    qb.push("]::uuid[] AS affinity, d.plain, d.facets -> 'status' AS status, coalesce(d.occurred_at, d.updated_at) AS at \
             FROM search.document d WHERE d.entity_id = ANY(");
    qb.push_bind(entities.to_vec());
    qb.push(") AND (");
    plan.push_exact(&mut qb);
    if let Some(text) = plan.tsquery {
        qb.push(" OR d.tsv @@ ");
        plan.push_tsquery(&mut qb, text);
    }
    if plan.trigram {
        qb.push(" OR ");
        plan.push_trigram_condition(&mut qb);
    }
    qb.push(") AND ");
    plan.push_filters(&mut qb)?;
    let rows: Vec<ScoreRow> = qb
        .build_query_as()
        .fetch_all(&mut **tx)
        .await
        .map_err(db_error)?;
    rows.into_iter()
        .map(|row| {
            let part = Part::parse(&row.part)
                .ok_or_else(|| SearchError::Internal("a document has an unknown part".into()))?;
            Ok(DocInputs {
                doc_id: row.doc_id,
                entity_id: row.entity_id,
                reference: row.reference,
                kind: row.kind,
                part,
                anchor: row
                    .anchor
                    .and_then(|v| serde_json::from_value::<Anchor>(v).ok()),
                exact: row.exact,
                title_exact: row.title_exact,
                fulltext: f64::from(row.fulltext),
                trigram: f64::from(row.trigram),
                affinity: row.affinity,
                plain: row.plain,
                suggested: matches!(&row.status, Some(Value::String(s)) if s == "suggested"),
                at: row.at,
            })
        })
        .collect()
}

/// The displayed content of one document, markers still in the texts.
#[derive(Debug, FromRow)]
pub(crate) struct Content {
    pub doc_id: Uuid,
    pub title: String,
    pub subtitle: Option<String>,
    pub title_marked: String,
    pub body_marked: String,
    pub body_empty: bool,
    pub status: Option<Value>,
}

/// Titles, snippets and highlights of the page's documents: selected by `doc_id` and the same
/// predicate (module author guide section 2), so nothing leaves a row that failed a check.
pub(crate) async fn content(
    tx: &mut Tx,
    plan: &Plan<'_>,
    doc_ids: &[Uuid],
) -> Result<HashMap<Uuid, Content>, SearchError> {
    let mut qb = QueryBuilder::<Postgres>::new("SELECT d.doc_id, d.title, d.subtitle, ");
    match plan.tsquery {
        Some(text) => {
            qb.push("ts_headline(d.lang, d.title, ");
            plan.push_tsquery(&mut qb, text);
            qb.push(", ");
            qb.push_bind(TITLE_OPTIONS);
            qb.push(") AS title_marked, ts_headline(d.lang, d.body, ");
            plan.push_tsquery(&mut qb, text);
            qb.push(", ");
            qb.push_bind(SNIPPET_OPTIONS);
            qb.push(") AS body_marked, ");
        }
        None => {
            qb.push("d.title AS title_marked, left(d.body, 800) AS body_marked, ");
        }
    }
    qb.push("d.body = '' AS body_empty, d.facets -> 'status' AS status FROM search.document d WHERE d.doc_id = ANY(");
    qb.push_bind(doc_ids.to_vec());
    qb.push(") AND ");
    plan.push_filters(&mut qb)?;
    let rows: Vec<Content> = qb
        .build_query_as()
        .fetch_all(&mut **tx)
        .await
        .map_err(db_error)?;
    Ok(rows.into_iter().map(|c| (c.doc_id, c)).collect())
}

// The markers are part of the contract with `highlight`.
const _: () = assert!(START == '\u{e000}' && STOP == '\u{e001}');

#[cfg(test)]
mod tests {
    use wrapt_core::id::UserId;
    use wrapt_core::principal::{PrincipalKind, Role};

    use super::*;

    fn plan(principal: &Principal, project: Option<Uuid>) -> Plan<'_> {
        Plan {
            principal,
            kinds: None,
            facets: &[],
            q: "x",
            key: "X",
            tsquery: None,
            trigram: false,
            canonical: None,
            project,
            hidden_modules: &[],
        }
    }

    fn member(projects: ProjectSet) -> Principal {
        Principal::new(
            UserId::from_uuid(Uuid::from_u128(7)),
            Role::Member,
            PrincipalKind::Session,
        )
        .with_projects(projects)
    }

    fn filters(plan: &Plan<'_>) -> String {
        let mut qb = QueryBuilder::<Postgres>::new("");
        plan.push_filters(&mut qb).unwrap();
        plan.push_project(&mut qb);
        qb.sql().as_str().to_owned()
    }

    /// The legacy statement text: the predicate with no project term, as before projects.
    fn legacy(principal: &Principal) -> String {
        let predicate = wrapt_authz::visibility_predicate_multi(
            principal,
            "d",
            "entity_id",
            ModuleTerm::Column("module"),
        )
        .unwrap();
        let mut qb = QueryBuilder::<Postgres>::new("");
        fragment::push(&mut qb, &predicate);
        qb.sql().as_str().to_owned()
    }

    #[test]
    fn unscoped_without_a_project_is_the_legacy_sql() {
        let p = member(ProjectSet::Unscoped);
        assert_eq!(filters(&plan(&p, None)), legacy(&p));
    }

    #[test]
    fn unscoped_with_a_named_project_only_appends_its_equality() {
        let p = member(ProjectSet::Unscoped);
        let named = Uuid::from_u128(0x0a01);
        let sql = filters(&plan(&p, Some(named)));
        let legacy = legacy(&p);
        assert!(sql.starts_with(&legacy), "{sql}");
        assert_eq!(&sql[legacy.len()..], " AND d.project_id = $4");
        // Default also admits the rows with no project while isolation is off
        let default = filters(&plan(&p, Some(DEFAULT_PROJECT_ID)));
        assert!(default.ends_with(" OR d.project_id IS NULL)"), "{default}");
    }

    #[test]
    fn with_isolation_on_the_predicate_gains_the_project_term() {
        let p = member(ProjectSet::List(vec![Uuid::from_u128(0x0a01)]));
        let sql = filters(&plan(&p, None));
        assert_ne!(sql, legacy(&p));
        assert!(sql.contains("d.project_id"), "{sql}");
        // naming a project never adds a null arm once isolation is on
        let named = filters(&plan(&p, Some(Uuid::from_u128(0x0a01))));
        assert!(!named.ends_with("IS NULL)"), "{named}");
    }

    use super::join_parsings;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn identical_parsings_collapse_to_one() {
        assert_eq!(
            join_parsings(s(&["'acme':*", "'acme':*", "'acme':*", "'acme':*"])),
            "'acme':*"
        );
    }

    #[test]
    fn differing_stems_stay_in_order() {
        assert_eq!(
            join_parsings(s(&["'plan':*", "'planning':*", "'plan':*", "'planning':*"])),
            "('plan':*) | ('planning':*)"
        );
    }

    #[test]
    fn empty_parsings_are_dropped_and_all_empty_matches_nothing() {
        assert_eq!(join_parsings(s(&["", "'x':*", "", "'x':*"])), "'x':*");
        assert_eq!(join_parsings(s(&["", "", "", ""])), "");
    }
}
