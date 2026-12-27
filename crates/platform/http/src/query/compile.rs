//! The SQL compiler (ADR-0004 D14): a [`ValidatedQuery`] and a [`QueryEnv`] become a statement on a
//! `sqlx::QueryBuilder`.
//!
//! The shape of a list statement is
//!
//! ```text
//! SELECT <select list>, <sort expr> AS __k0, …, <id> AS __id
//! FROM <table> <alias>
//! WHERE <visibility predicate> AND <lifecycle predicate> AND <filter> AND <base> AND <text> AND <keyset>
//! ORDER BY <sort keys>, <id> LIMIT <limit + 1>
//! ```
//!
//! Identifiers (table, alias, columns, expressions) come only from the [`FieldRegistry`] and the
//! caller's `&'static str` select list; every value from the request is bound, so two queries of
//! the same shape compile to byte-identical SQL text whatever their values.
//!
//! Null semantics, in a `WHERE` (a null never satisfies a comparison):
//!
//! | Operator | SQL |
//! |---|---|
//! | `eq`, `lt`, `lte`, `gt`, `gte`, `between`, `in` | plain comparison; nulls do not match |
//! | `neq` | `IS DISTINCT FROM`; nulls match, except bools use `<>` and nulls do not match |
//! | `not_in` | `col IS NULL OR NOT (col = ANY(…))`; nulls match |
//! | `contains`, `starts_with` | case-insensitive `ILIKE … ESCAPE '\'` with `%`, `_` and `\` escaped |
//! | `is_null` | `col IS NULL` |
//!
//! Boolean filters use plain `=` / `<>`, following SQL's three-valued logic. Tasks' boolean
//! fields are non-null `EXISTS` expressions; a nullable bool can be tested with `is_null`.

use std::collections::HashMap;

use jiff::tz::TimeZone;
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_authz::{ModuleTerm, ProjectTerm, Visible, visibility_predicate_in_project};
use wrapt_core::principal::Principal;
use wrapt_core::query::{Op, SortDir};
use wrapt_core::refs::Ref;
use wrapt_core::time::Timestamp;
use wrapt_db::fragment;
use wrapt_graph::sql::linked_to;
use wrapt_graph::{GraphRegistry, LinkDirection};

use super::cursor::{self, GroupSel, KeyValue, Position, invalid_query};
use super::registry::{
    ContainsSql, ExpressionPart, Field, FieldRegistry, FieldType, expression_parts,
};
use super::validate::{
    Operand, Target, Typed, ValidCondition, ValidFilter, ValidatedQuery, invalid_base,
};
use crate::ApiError;
use wrapt_core::error::ErrorCode;
use wrapt_core::page::TOTAL_CAP;

/// The refs of a query resolved for the principal: the entity id of a readable target, `None` for a
/// ref that is unknown, unreadable, deleted or restricted (all alike, ADR-0008).
pub type ResolvedRefs = HashMap<Ref, Option<Uuid>>;

static UTC: TimeZone = TimeZone::UTC;

/// What the compiler needs besides the query: who is looking, the link registry, the clock and the
/// resolved refs. It cannot be built without a [`Principal`], so the visibility predicate can never
/// be left out: the compiler pushes `wrapt_authz::visibility_predicate` for it.
#[derive(Debug, Clone, Copy)]
pub struct QueryEnv<'a> {
    principal: &'a Principal,
    graph: &'a GraphRegistry,
    now: Timestamp,
    zone: &'a TimeZone,
    refs: &'a ResolvedRefs,
    /// Where the module keeps the row's project (ADR-0112); [`ProjectTerm::None`] by default, so
    /// the visibility text is the pre-project one.
    project: ProjectTerm<'a>,
    /// One named project: `(id, include rows with no project)`.
    only_project: Option<(Uuid, bool)>,
}

impl<'a> QueryEnv<'a> {
    /// Builds the environment. `now` resolves relative dates; a ref missing from `refs` counts as
    /// unresolvable.
    #[must_use]
    pub const fn new(
        principal: &'a Principal,
        graph: &'a GraphRegistry,
        now: Timestamp,
        refs: &'a ResolvedRefs,
    ) -> Self {
        Self {
            principal,
            graph,
            now,
            zone: &UTC,
            refs,
            project: ProjectTerm::None,
            only_project: None,
        }
    }

    /// Adds the project term of the module's table to every visibility predicate the compiler
    /// pushes: the rows, the total and every `{visible:alias}` expansion. For an unscoped
    /// principal (isolation off) it adds nothing.
    #[must_use]
    pub const fn with_project(mut self, project: ProjectTerm<'a>) -> Self {
        self.project = project;
        self
    }

    /// Restricts the rows to one project (`?project=<slug>`): `column = id`, also matching a null
    /// column when `include_unassigned` (the first project, while rows may have none). Needs a
    /// project term to know the column; with [`ProjectTerm::None`] it adds nothing.
    #[must_use]
    pub const fn with_project_only(
        mut self,
        project: ProjectTerm<'a>,
        id: Uuid,
        include_unassigned: bool,
    ) -> Self {
        self.project = project;
        self.only_project = Some((id, include_unassigned));
        self
    }

    /// Uses `zone` to resolve relative values; the default is UTC.
    #[must_use]
    pub const fn with_zone(mut self, zone: &'a TimeZone) -> Self {
        self.zone = zone;
        self
    }

    /// The entity id `reference` resolved to, when the principal can read it.
    fn target(&self, reference: &Ref) -> Option<Uuid> {
        self.refs.get(reference).copied().flatten()
    }
}

/// The prefix of the cursor columns the compiler adds to the select list (`__k0`, `__k1`, …).
pub const KEY_COLUMN_PREFIX: &str = "__k";
/// The column holding a row's id for the cursor.
pub const ID_COLUMN: &str = "__id";

pub(super) fn internal(what: &str) -> ApiError {
    ApiError::from_code(ErrorCode::Internal).with_detail(format!("query compiler: {what}"))
}

/// How a sort key is read in the statement being built: its SQL expression, direction and
/// nullability.
#[derive(Debug, Clone)]
pub(super) struct KeyColumn {
    pub expr: String,
    pub dir: SortDir,
    pub nullable: bool,
}

pub(super) fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The builder state shared by the list, group and total compilers.
pub(super) struct Compiler<'a> {
    pub qb: QueryBuilder<Postgres>,
    pub registry: &'a FieldRegistry,
    pub q: &'a ValidatedQuery,
    pub env: &'a QueryEnv<'a>,
}

impl<'a> Compiler<'a> {
    pub fn new(
        registry: &'a FieldRegistry,
        q: &'a ValidatedQuery,
        env: &'a QueryEnv<'a>,
        head: String,
    ) -> Self {
        Self {
            qb: QueryBuilder::new(head),
            registry,
            q,
            env,
        }
    }

    /// `, <expr> AS __k<i>` for every sort key and `, <id> AS __id`.
    pub fn push_cursor_columns(&mut self) {
        for (i, s) in self.q.sort.iter().enumerate() {
            let expr = if s.field.ty == FieldType::Decimal {
                format!("({})::text", s.field.sql)
            } else {
                s.field.sql.to_owned()
            };
            self.qb.push(format!(", {expr} AS {KEY_COLUMN_PREFIX}{i}"));
        }
        self.qb
            .push(format!(", {} AS {ID_COLUMN}", self.registry.id_column()));
    }

    pub fn push_from(&mut self) {
        self.qb.push(format!(
            " FROM {} {}",
            self.registry.table(),
            self.registry.alias()
        ));
    }

    /// The sort keys read straight from the table.
    pub fn table_keys(&self) -> Vec<KeyColumn> {
        self.q
            .sort
            .iter()
            .map(|s| KeyColumn {
                expr: s.field.sql.to_owned(),
                dir: s.dir,
                nullable: s.field.nullable,
            })
            .collect()
    }

    /// The sort keys as the cursor columns of a subquery.
    pub fn subquery_keys(&self) -> Vec<KeyColumn> {
        self.q
            .sort
            .iter()
            .enumerate()
            .map(|(i, s)| KeyColumn {
                expr: if s.field.ty == FieldType::Decimal {
                    format!("{KEY_COLUMN_PREFIX}{i}::numeric")
                } else {
                    format!("{KEY_COLUMN_PREFIX}{i}")
                },
                dir: s.dir,
                nullable: s.field.nullable,
            })
            .collect()
    }

    /// ` WHERE <visibility> AND <lifecycle> AND <filter> AND <base> AND <text>`.
    pub fn push_where(&mut self) -> Result<(), ApiError> {
        self.qb.push(" WHERE ");
        let visible = visibility_predicate_in_project(
            self.env.principal,
            self.registry.alias(),
            Visible::Content,
            ModuleTerm::Fixed(self.registry.module()),
            self.env.project,
        )
        .map_err(|_| internal("visibility predicate"))?;
        fragment::push(&mut self.qb, &visible);
        if let (Some(column), Some((id, unassigned))) =
            (self.env.project.column(), self.env.only_project)
        {
            let column = format!("{}.{column}", self.registry.alias());
            self.qb.push(format!(" AND ({column} = "));
            self.qb.push_bind(id);
            if unassigned {
                self.qb.push(format!(" OR {column} IS NULL"));
            }
            self.qb.push(")");
        }
        let lifecycle = self.registry.lifecycle();
        if let Some(deleted) = lifecycle.deleted_at {
            self.qb.push(format!(" AND {deleted} IS NULL"));
        }
        if let Some(archived) = lifecycle.archived_at
            && !self.q.filters_lifecycle_column
        {
            self.qb.push(format!(" AND {archived} IS NULL"));
        }
        if let Some(filter) = &self.q.filter {
            self.qb.push(" AND ");
            self.filter(filter)?;
        }
        if let Some(base) = &self.q.base {
            self.qb.push(" AND ");
            self.filter(base).map_err(|e| {
                invalid_base(
                    e.problem()
                        .detail
                        .as_deref()
                        .unwrap_or("could not compile the base filter"),
                )
            })?;
        }
        if let Some(text) = &self.q.text {
            let pattern = format!("%{}%", escape_like(text));
            self.qb.push(" AND (");
            for (i, expr) in self.registry.text_search().iter().enumerate() {
                if i > 0 {
                    self.qb.push(" OR ");
                }
                // An entry with `{ilike}` places the comparison itself (an `EXISTS` probe);
                // any other entry is an expression and gets `ILIKE <pattern>` appended.
                let (head, tail) = match expr.split_once("{ilike}") {
                    Some((head, tail)) => (head.to_owned(), tail),
                    None => (format!("{expr} "), ""),
                };
                self.qb.push(format!("{head}ILIKE "));
                self.qb.push_bind(pattern.clone());
                self.qb.push(" ESCAPE '\\'");
                self.qb.push(tail);
            }
            self.qb.push(")");
        }
        Ok(())
    }

    fn filter(&mut self, filter: &ValidFilter) -> Result<(), ApiError> {
        match filter {
            ValidFilter::And(children) => self.group(children, " AND "),
            ValidFilter::Or(children) => self.group(children, " OR "),
            ValidFilter::Condition(c) => {
                self.qb.push("(");
                self.condition(c)?;
                self.qb.push(")");
                Ok(())
            }
        }
    }

    fn group(&mut self, children: &[ValidFilter], joiner: &str) -> Result<(), ApiError> {
        self.qb.push("(");
        for (i, child) in children.iter().enumerate() {
            if i > 0 {
                self.qb.push(joiner);
            }
            self.filter(child)?;
        }
        self.qb.push(")");
        Ok(())
    }

    fn bind_scalar(&mut self, ty: FieldType, value: &Typed) -> Result<(), ApiError> {
        match value {
            Typed::Bool(b) => {
                self.qb.push_bind(*b);
            }
            Typed::Text(s) => {
                self.qb.push_bind(s.clone());
            }
            Typed::Int(n) => {
                self.qb.push_bind(*n);
            }
            Typed::Decimal(s) => {
                self.qb.push_bind(s.clone()).push("::numeric");
            }
            Typed::Date(d) => {
                self.qb.push_bind(*d);
            }
            Typed::Instant(t) => {
                self.qb.push_bind(*t);
            }
            Typed::Relative(r) => match ty {
                FieldType::Date => {
                    self.qb
                        .push_bind(r.resolve_date_in(self.env.now, self.env.zone)?);
                }
                FieldType::Instant => {
                    self.qb
                        .push_bind(r.resolve_instant_in(self.env.now, self.env.zone)?);
                }
                _ => return Err(internal("a relative value on a field that is not a date")),
            },
            Typed::User(u) => {
                self.qb.push_bind(u.as_uuid());
            }
            Typed::Id(u) => {
                self.qb.push_bind(*u);
            }
            Typed::Ref(_) => return Err(internal("a ref operand outside a ref field")),
        }
        Ok(())
    }

    fn bind_list(&mut self, ty: FieldType, items: &[Typed]) -> Result<(), ApiError> {
        if matches!(ty, FieldType::User | FieldType::Id) {
            let ids = items
                .iter()
                .map(|t| match t {
                    Typed::User(u) => Ok(u.as_uuid()),
                    Typed::Id(u) => Ok(*u),
                    _ => Err(internal("a list item that is not a user or id")),
                })
                .collect::<Result<Vec<_>, _>>()?;
            self.qb.push_bind(ids);
            self.qb.push("::uuid[]");
        } else {
            let texts = items
                .iter()
                .map(|t| match t {
                    Typed::Text(s) => Ok(s.clone()),
                    _ => Err(internal("a list item that is not text")),
                })
                .collect::<Result<Vec<_>, _>>()?;
            self.qb.push_bind(texts);
            self.qb.push("::text[]");
        }
        Ok(())
    }

    fn ref_id(&self, value: &Typed) -> Option<Uuid> {
        match value {
            Typed::Ref(r) => self.env.target(r),
            _ => None,
        }
    }

    /// Pushes a field expression, expanding viewer inputs through the ordinary bind stream.
    /// Scoped expressions are parenthesized, so `w.assignee = {me}` is itself one SQL value.
    /// All filter operators use this path, including repeated expressions in null-aware tests.
    fn expression(&mut self, sql: &str) -> Result<&mut QueryBuilder<Postgres>, ApiError> {
        let parts = expression_parts(sql).map_err(|_| internal("invalid field SQL placeholder"))?;
        let scoped = parts
            .iter()
            .any(|part| !matches!(part, ExpressionPart::Sql(_)));
        if scoped {
            self.qb.push("(");
        }
        self.push_expression_parts(parts)?;
        if scoped {
            self.qb.push(")");
        }
        Ok(&mut self.qb)
    }

    /// A lateral source is already parenthesized, so only expand its placeholders.
    pub fn expand_expression(&mut self, sql: &str) -> Result<(), ApiError> {
        let parts = expression_parts(sql).map_err(|_| internal("invalid group SQL placeholder"))?;
        self.push_expression_parts(parts)
    }

    fn push_expression_parts(&mut self, parts: Vec<ExpressionPart<'_>>) -> Result<(), ApiError> {
        for part in parts {
            match part {
                ExpressionPart::Sql(text) => {
                    self.qb.push(text);
                }
                ExpressionPart::Me => {
                    self.qb.push_bind(self.q.me.as_uuid());
                }
                ExpressionPart::Date(relative) => {
                    self.qb
                        .push_bind(relative.resolve_date_in(self.env.now, self.env.zone)?);
                }
                ExpressionPart::Visible(alias) => {
                    let visible = visibility_predicate_in_project(
                        self.env.principal,
                        alias,
                        Visible::Content,
                        ModuleTerm::Fixed(self.registry.module()),
                        self.env.project,
                    )
                    .map_err(|_| internal("field visibility predicate"))?;
                    fragment::push(&mut self.qb, &visible);
                }
            }
        }
        Ok(())
    }

    fn condition(&mut self, c: &ValidCondition) -> Result<(), ApiError> {
        let field = match c.target {
            Target::Linked => return self.linked(&c.operand),
            Target::Field(f) => f,
        };
        let col = field.sql;
        let ty = field.ty;
        if matches!(ty, FieldType::Ref { .. }) && c.op != Op::IsNull {
            return self.ref_condition(col, field.nullable, c);
        }
        if self.containment(field, c)? {
            return Ok(());
        }
        match (c.op, &c.operand) {
            (Op::IsNull, _) => self.expression(col)?.push(" IS NULL"),
            (Op::IsEmpty, _) => {
                self.qb.push("coalesce(cardinality(");
                self.expression(col)?.push("), 0) = 0")
            }
            (Op::Eq, Operand::One(v)) => self.compare(ty, col, " = ", v)?,
            (Op::Neq, Operand::One(v)) => self.compare(
                ty,
                col,
                if ty == FieldType::Bool {
                    " <> "
                } else {
                    " IS DISTINCT FROM "
                },
                v,
            )?,
            (Op::Lt, Operand::One(v)) => self.compare(ty, col, " < ", v)?,
            (Op::Lte, Operand::One(v)) => self.compare(ty, col, " <= ", v)?,
            (Op::Gt, Operand::One(v)) => self.compare(ty, col, " > ", v)?,
            (Op::Gte, Operand::One(v)) => self.compare(ty, col, " >= ", v)?,
            (Op::Between, Operand::Range(low, high)) => {
                self.expression(col)?.push(" BETWEEN ");
                self.bind_scalar(ty, low)?;
                self.qb.push(" AND ");
                self.bind_scalar(ty, high)?;
                &mut self.qb
            }
            (Op::In, Operand::Many(items)) => {
                self.expression(col)?.push(" = ANY(");
                self.bind_list(ty, items)?;
                self.qb.push(")")
            }
            (Op::NotIn, Operand::Many(items)) => {
                let nullable = field.nullable;
                self.qb.push("(");
                if nullable {
                    self.expression(col)?.push(" IS NULL OR ");
                }
                self.qb.push("NOT (");
                self.expression(col)?.push(" = ANY(");
                self.bind_list(ty, items)?;
                self.qb.push("))");
                self.qb.push(")")
            }
            (Op::Contains, Operand::One(Typed::Text(s))) => {
                self.like(col, &format!("%{}%", escape_like(s)))?
            }
            (Op::StartsWith, Operand::One(Typed::Text(s))) => {
                self.like(col, &format!("{}%", escape_like(s)))?
            }
            (Op::ContainsAny, Operand::Many(items)) if field.contains_sql.is_some() => {
                self.exists_any(field.contains_sql, items, false)?
            }
            (Op::ContainsNone, Operand::Many(items)) if field.contains_sql.is_some() => {
                self.exists_any(field.contains_sql, items, true)?
            }
            (Op::ContainsAll, Operand::Many(items)) if field.contains_sql.is_some() => {
                self.exists_all(field.contains_sql, items)?
            }
            (Op::ContainsAny, Operand::Many(items)) => {
                self.expression(col)?.push(" && ");
                self.bind_list(ty, items)?;
                &mut self.qb
            }
            (Op::ContainsNone, Operand::Many(items)) => {
                self.qb.push("NOT (coalesce(");
                self.expression(col)?.push(", '{}') && ");
                self.bind_list(ty, items)?;
                self.qb.push(")")
            }
            (Op::ContainsAll, Operand::Many(items)) => {
                self.expression(col)?.push(" @> ");
                self.bind_list(ty, items)?;
                &mut self.qb
            }
            _ => return Err(internal("an operator the validator should have refused")),
        };
        Ok(())
    }

    /// Positive predicates of a field with a [`JsonbKey`] hint, as containment on the bare jsonb
    /// column (`t.custom @> $n::jsonb`), which a GIN index serves. Returns whether it wrote one;
    /// any other operator, operand or an empty list keeps the field's own expression.
    fn containment(&mut self, field: Field, c: &ValidCondition) -> Result<bool, ApiError> {
        let Some(hint) = field.jsonb_key else {
            return Ok(false);
        };
        let key = hint.key;
        let texts = |items: &[Typed]| -> Option<Vec<String>> {
            let texts: Option<Vec<String>> = items
                .iter()
                .map(|t| match t {
                    Typed::Text(s) => Some(s.clone()),
                    _ => None,
                })
                .collect();
            texts.filter(|t| !t.is_empty())
        };
        let terms: Vec<serde_json::Value> = match (field.ty, c.op, &c.operand) {
            (FieldType::Enum(_) | FieldType::Text, Op::Eq, Operand::One(Typed::Text(s))) => {
                vec![serde_json::json!({ key: s })]
            }
            (FieldType::Bool, Op::Eq, Operand::One(Typed::Bool(true))) => {
                // `->>'k' = 'true'` also matched a legacy string "true": keep both terms.
                vec![
                    serde_json::json!({ key: true }),
                    serde_json::json!({ key: "true" }),
                ]
            }
            (FieldType::Enum(_) | FieldType::Text, Op::In, Operand::Many(items)) => {
                match texts(items) {
                    Some(t) => t
                        .into_iter()
                        .map(|s| serde_json::json!({ key: s }))
                        .collect(),
                    None => return Ok(false),
                }
            }
            (FieldType::TextArray, Op::ContainsAny, Operand::Many(items)) => match texts(items) {
                Some(t) => t
                    .into_iter()
                    .map(|s| serde_json::json!({ key: [s] }))
                    .collect(),
                None => return Ok(false),
            },
            (FieldType::TextArray, Op::ContainsAll, Operand::Many(items)) => match texts(items) {
                Some(t) => vec![serde_json::json!({ key: t })],
                None => return Ok(false),
            },
            _ => return Ok(false),
        };
        let grouped = terms.len() > 1;
        if grouped {
            self.qb.push("(");
        }
        for (i, term) in terms.into_iter().enumerate() {
            if i > 0 {
                self.qb.push(" OR ");
            }
            self.qb.push(hint.column).push(" @> ");
            self.qb.push_bind(term).push("::jsonb");
        }
        if grouped {
            self.qb.push(")");
        }
        Ok(true)
    }

    /// `EXISTS` with the exact `value = ANY(..)` and the index-driving lowercased predicate, or
    /// its `NOT` (PF-03).
    fn exists_any(
        &mut self,
        template: Option<ContainsSql>,
        items: &[Typed],
        negate: bool,
    ) -> Result<&mut QueryBuilder<Postgres>, ApiError> {
        let t = template.ok_or_else(|| internal("a contains template the caller checked"))?;
        if negate {
            self.qb.push("NOT ");
        }
        self.qb.push(t.prefix).push(t.value).push(" = ANY(");
        self.bind_list(FieldType::TextArray, items)?;
        self.qb.push(") AND ").push(t.lowered);
        self.qb.push(" = ANY(ARRAY(SELECT lower(v) FROM unnest(");
        self.bind_list(FieldType::TextArray, items)?;
        self.qb.push(") v))").push(t.suffix);
        Ok(&mut self.qb)
    }

    /// One `EXISTS` per value, joined with `AND` (PF-03).
    fn exists_all(
        &mut self,
        template: Option<ContainsSql>,
        items: &[Typed],
    ) -> Result<&mut QueryBuilder<Postgres>, ApiError> {
        let t = template.ok_or_else(|| internal("a contains template the caller checked"))?;
        self.qb.push("(");
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                self.qb.push(" AND ");
            }
            self.qb.push(t.prefix).push(t.value).push(" = ");
            self.bind_scalar(FieldType::Text, item)?;
            self.qb.push(" AND ").push(t.lowered).push(" = lower(");
            self.bind_scalar(FieldType::Text, item)?;
            self.qb.push(")").push(t.suffix);
        }
        Ok(self.qb.push(")"))
    }

    fn compare(
        &mut self,
        ty: FieldType,
        col: &str,
        op: &str,
        value: &Typed,
    ) -> Result<&mut QueryBuilder<Postgres>, ApiError> {
        self.expression(col)?.push(op);
        self.bind_scalar(ty, value)?;
        Ok(&mut self.qb)
    }

    fn like(&mut self, col: &str, pattern: &str) -> Result<&mut QueryBuilder<Postgres>, ApiError> {
        self.expression(col)?.push(" ILIKE ");
        self.qb.push_bind(pattern.to_owned());
        Ok(self.qb.push(" ESCAPE '\\'"))
    }

    /// Conditions on a ref field: refs map to the entity ids the viewer can read; an unresolvable
    /// ref matches nothing in `eq`/`in` and excludes nothing in `neq`/`not_in`.
    fn ref_condition(
        &mut self,
        col: &str,
        nullable: bool,
        c: &ValidCondition,
    ) -> Result<(), ApiError> {
        match (c.op, &c.operand) {
            (Op::Eq, Operand::One(v)) => match self.ref_id(v) {
                Some(id) => {
                    self.expression(col)?.push(" = ");
                    self.qb.push_bind(id);
                }
                None => {
                    self.qb.push("FALSE");
                }
            },
            (Op::Neq, Operand::One(v)) => match self.ref_id(v) {
                Some(id) => {
                    self.expression(col)?.push(" IS DISTINCT FROM ");
                    self.qb.push_bind(id);
                }
                None => {
                    self.qb.push("TRUE");
                }
            },
            (Op::In | Op::NotIn, Operand::Many(items)) => {
                let ids: Vec<Uuid> = items.iter().filter_map(|t| self.ref_id(t)).collect();
                let negated = c.op == Op::NotIn;
                if ids.is_empty() {
                    self.qb.push(if negated { "TRUE" } else { "FALSE" });
                } else if negated {
                    self.qb.push("(");
                    if nullable {
                        self.expression(col)?.push(" IS NULL OR ");
                    }
                    self.qb.push("NOT (");
                    self.expression(col)?.push(" = ANY(");
                    self.qb.push_bind(ids);
                    self.qb.push("::uuid[]))");
                    self.qb.push(")");
                } else {
                    self.expression(col)?.push(" = ANY(");
                    self.qb.push_bind(ids);
                    self.qb.push("::uuid[])");
                }
            }
            _ => return Err(internal("an operator the validator should have refused")),
        }
        Ok(())
    }

    /// `linked has {kind, ref}` through `wrapt_graph::sql::linked_to`; an unresolvable target
    /// makes the condition false, an unknown kind is `invalid_query`.
    fn linked(&mut self, operand: &Operand) -> Result<(), ApiError> {
        let Operand::Link { kind, reference } = operand else {
            return Err(internal("a linked condition without a link operand"));
        };
        if self.env.graph.link_kind(kind).is_none() {
            return Err(invalid_query(
                "/filter",
                format!("unknown link kind `{kind}`"),
            ));
        }
        match self.env.target(reference) {
            Some(target) => linked_to(
                &mut self.qb,
                self.env.graph,
                self.registry.id_column(),
                kind,
                target,
                LinkDirection::Both,
            )?,
            None => {
                self.qb.push("FALSE");
            }
        }
        Ok(())
    }

    /// ` AND (<keyset>)`: the rows after `position` in the sort order of `keys` and `id_expr`.
    ///
    /// The lexicographic OR-chain over the keys and the id, with null-aware comparisons (null is
    /// the largest value: last ascending, first descending).
    pub fn push_keyset(&mut self, keys: &[KeyColumn], id_expr: &str, position: &Position) {
        self.qb.push(" AND (");
        for i in 0..=keys.len() {
            if i > 0 {
                self.qb.push(" OR ");
            }
            self.qb.push("(");
            for (j, key) in keys.iter().enumerate().take(i) {
                self.equal(key, &position.values[j]);
                self.qb.push(" AND ");
            }
            match keys.get(i) {
                Some(key) => self.after(key, &position.values[i]),
                None => {
                    self.qb.push(format!("{id_expr} > "));
                    self.qb.push_bind(position.id);
                }
            }
            self.qb.push(")");
        }
        self.qb.push(")");
    }

    fn equal(&mut self, key: &KeyColumn, value: &KeyValue) {
        if *value == KeyValue::Null {
            self.qb.push(format!("{} IS NULL", key.expr));
        } else {
            self.qb.push(format!("{} = ", key.expr));
            self.bind_key(value);
        }
    }

    fn after(&mut self, key: &KeyColumn, value: &KeyValue) {
        let col = &key.expr;
        match (key.dir, value) {
            (SortDir::Asc, KeyValue::Null) => {
                self.qb.push("FALSE");
            }
            (SortDir::Desc, KeyValue::Null) => {
                self.qb.push(format!("{col} IS NOT NULL"));
            }
            (SortDir::Asc, v) => {
                if key.nullable {
                    self.qb.push(format!("({col} > "));
                    self.bind_key(v);
                    self.qb.push(format!(" OR {col} IS NULL)"));
                } else {
                    self.qb.push(format!("{col} > "));
                    self.bind_key(v);
                }
            }
            (SortDir::Desc, v) => {
                self.qb.push(format!("{col} < "));
                self.bind_key(v);
            }
        }
    }

    pub fn bind_key(&mut self, value: &KeyValue) {
        match value {
            KeyValue::Null => {}
            KeyValue::Text(s) => {
                self.qb.push_bind(s.clone());
            }
            KeyValue::Int(n) => {
                self.qb.push_bind(*n);
            }
            KeyValue::Decimal(s) => {
                self.qb.push_bind(s.clone()).push("::numeric");
            }
            KeyValue::Date(d) => {
                self.qb.push_bind(*d);
            }
            KeyValue::Instant(t) => {
                self.qb.push_bind(*t);
            }
            KeyValue::Uuid(u) => {
                self.qb.push_bind(*u);
            }
        }
    }

    /// `<key> ASC|DESC [NULLS …], …, <id> ASC`: the sort terms, also used inside window functions.
    pub fn push_sort_terms(&mut self, keys: &[KeyColumn], id_expr: &str) {
        for key in keys {
            self.qb.push(format!("{} ", key.expr));
            self.qb.push(match (key.dir, key.nullable) {
                (SortDir::Asc, false) => "ASC, ",
                (SortDir::Asc, true) => "ASC NULLS LAST, ",
                (SortDir::Desc, false) => "DESC, ",
                (SortDir::Desc, true) => "DESC NULLS FIRST, ",
            });
        }
        self.qb.push(format!("{id_expr} ASC"));
    }

    /// ` ORDER BY <keys>, <id>`.
    pub fn push_order(&mut self, keys: &[KeyColumn], id_expr: &str) {
        self.qb.push(" ORDER BY ");
        self.push_sort_terms(keys, id_expr);
    }

    pub fn push_limit(&mut self, rows: u16) {
        self.qb.push(" LIMIT ");
        self.qb.push_bind(i64::from(rows) + 1);
    }
}

/// Compiles a flat list: `SELECT <select>, <cursor columns> FROM … WHERE … ORDER BY … LIMIT
/// <limit + 1>`. `select` is the caller's static select list, written with the registry's alias;
/// its columns need distinct names. Read a row's cursor values with the `__k<i>` and `__id`
/// columns.
///
/// # Errors
/// `400 invalid_query` for an unknown link kind or a bad cursor, `400 cursor_mismatch` for a cursor
/// of another query; an internal error for a grouped query (use [`super::compile_groups`]).
pub fn compile_list(
    registry: &FieldRegistry,
    q: &ValidatedQuery,
    env: &QueryEnv<'_>,
    select: &'static str,
) -> Result<QueryBuilder<Postgres>, ApiError> {
    if q.group_by.is_some() {
        return Err(internal("compile_list on a grouped query"));
    }
    let position = cursor::decode(q, None)?;
    let mut c = Compiler::new(registry, q, env, format!("SELECT {select}"));
    c.push_cursor_columns();
    c.push_from();
    c.push_where()?;
    let keys = c.table_keys();
    if let Some(position) = &position {
        c.push_keyset(&keys, registry.id_column(), position);
    }
    c.push_order(&keys, registry.id_column());
    c.push_limit(q.limit.get());
    Ok(c.qb)
}

/// Compiles the capped total: `SELECT count(*) FROM (SELECT 1 FROM … WHERE … LIMIT 10001)`, with
/// the same predicates as the list (visibility, lifecycle, filter, text) and no keyset.
///
/// # Errors
/// As [`compile_list`] for the filter.
pub fn compile_total(
    registry: &FieldRegistry,
    q: &ValidatedQuery,
    env: &QueryEnv<'_>,
) -> Result<QueryBuilder<Postgres>, ApiError> {
    let mut c = Compiler::new(
        registry,
        q,
        env,
        "SELECT count(*) FROM (SELECT 1".to_owned(),
    );
    c.push_from();
    c.push_where()?;
    c.qb.push(format!(" LIMIT {}) __total", TOTAL_CAP + 1));
    Ok(c.qb)
}

/// The group selection a grouped query carries, as the cursor module wants it.
pub(super) fn group_sel<'a>(name: &'a str, key: &'a KeyValue) -> GroupSel<'a> {
    GroupSel { field: name, key }
}
