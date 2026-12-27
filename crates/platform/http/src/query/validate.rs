//! Validation of a [`QueryRequest`] against a [`FieldRegistry`] (ADR-0004 D14).
//!
//! [`FieldRegistry::validate`] checks every field, operator and value and returns a
//! [`ValidatedQuery`]: the request with typed values, so the SQL compiler never re-validates.
//!
//! * `@me` is resolved to the given user id at validation time.
//! * Dates and instants are parsed (instants normalised to UTC). A relative value stays a
//!   [`Relative`], because resolving it needs the clock; the compiler calls
//!   [`Relative::resolve_date_in`] or [`Relative::resolve_instant_in`] with the request's clock
//!   and zone, depending on the field type.
//! * Refs are parsed and checked against the field's prefixes; every ref that must be resolved
//!   for the viewer (ref fields and `linked`) is listed in [`ValidatedQuery::refs`].
//! * A request failure is a `400 invalid_query` problem whose field error carries a JSON pointer;
//!   an unknown field also gets the `valid_fields` extension. The module's optional base filter
//!   has its own structural budget; a broken base filter is a `500 internal` programming error.

use std::str::FromStr;

use uuid::Uuid;
use wrapt_core::error::{ErrorCode, FieldError, Problem};
use wrapt_core::id::UserId;
use wrapt_core::page::{Cursor, Limit};
use wrapt_core::query::{Condition, Filter, GroupKey, Op, QueryRequest, Scalar, SortDir, Value};
use wrapt_core::refs::{Prefix, Ref};
use wrapt_core::time::{Date, Timestamp};

use super::registry::{Field, FieldRegistry, FieldType, LINKED};
use super::relative::Relative;
use crate::ApiError;

/// Most sort keys a query may give (the implicit `id` tie-breaker comes on top).
pub const MAX_SORT_KEYS: usize = 4;

/// A typed scalar operand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Typed {
    /// A boolean.
    Bool(bool),
    /// A string: text values, enum values and array items.
    Text(String),
    /// An integer.
    Int(i64),
    /// A JSON number's canonical text, bound as PostgreSQL numeric.
    Decimal(String),
    /// A calendar date.
    Date(Date),
    /// A point in time, in UTC.
    Instant(Timestamp),
    /// A relative value, to be resolved against the clock (a date or instant by field type).
    Relative(Relative),
    /// A user; `@me` is already resolved.
    User(UserId),
    /// A reference that the compiler resolves for the viewer (ref fields).
    Ref(Ref),
    /// An opaque entity id (id fields).
    Id(Uuid),
}

/// The operand of a condition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operand {
    /// No value (`is_null`, `is_empty`).
    None,
    /// One value (`eq`, `neq`, comparisons, `contains`, `starts_with`).
    One(Typed),
    /// A non-empty list (`in`, `not_in`, `contains_any`, `contains_all`, `contains_none`).
    Many(Vec<Typed>),
    /// The inclusive bounds of `between`.
    Range(Typed, Typed),
    /// The target of `linked has`; the kind is not checked here (the link registry knows kinds).
    Link {
        /// The link kind.
        kind: String,
        /// The target, listed in [`ValidatedQuery::refs`].
        reference: Ref,
    },
}

/// What a condition applies to.
// `Field` is a small `Copy` value that grew by the jsonb hint; the other variant carries nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// A registry field.
    Field(Field),
    /// The reserved `linked` pseudo-field.
    Linked,
}

/// A validated condition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidCondition {
    /// The field, or `linked`.
    pub target: Target,
    /// The operator, allowed for the target's type.
    pub op: Op,
    /// The typed operand, shaped as the operator needs.
    pub operand: Operand,
}

/// A validated filter tree; groups are never empty.
// Keep the public typed AST inline; the query budget bounds its size, including group sources.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidFilter {
    /// All children.
    And(Vec<ValidFilter>),
    /// Any child.
    Or(Vec<ValidFilter>),
    /// A leaf.
    Condition(ValidCondition),
}

/// One sort key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidSort {
    /// The field (type and nullability tell the compiler how to order and page).
    pub field: Field,
    /// The direction.
    pub dir: SortDir,
}

/// Validated grouping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidGroupBy {
    /// The groupable field.
    pub field: Field,
    /// Items per group.
    pub per_group_limit: Limit,
    /// `None`: no group selected. `Some(None)`: the null group. `Some(Some(v))`: that group.
    pub group_key: Option<Option<Typed>>,
}

/// A query that passed validation, with typed values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedQuery {
    /// The user `@me` and SQL `{me}` resolve to, supplied by the request runner.
    pub me: UserId,
    /// The request as given (after the DSL step), for the cursor's query hash.
    pub request: QueryRequest,
    /// The request's typed filter.
    pub filter: Option<ValidFilter>,
    /// The module's typed base filter, ANDed with the request's filter.
    pub base: Option<ValidFilter>,
    /// The module's base filter as given, for the cursor's query hash.
    pub base_request: Option<Filter>,
    /// The free text, trimmed; `None` when absent or blank. Only set when the registry has
    /// text-search expressions.
    pub text: Option<String>,
    /// The sort keys: the request's, or the registry's default when the request gives none.
    /// The compiler appends the id as the last tie-breaker.
    pub sort: Vec<ValidSort>,
    /// The grouping.
    pub group_by: Option<ValidGroupBy>,
    /// The page size.
    pub limit: Limit,
    /// The continuation token, still encoded.
    pub cursor: Option<Cursor>,
    /// Whether to report a (capped) total. Never set together with `group_by`.
    pub include_total: bool,
    /// Whether a condition in either filter applies to the lifecycle `archived_at` column.
    /// When set, the compiler
    /// does not add `archived_at IS NULL`.
    pub filters_lifecycle_column: bool,
    /// Every distinct ref to resolve for the viewer, in first-use order across the request and
    /// base: operands of `ref` fields and `linked` targets.
    pub refs: Vec<Ref>,
}

/// A failure with its pointer, before it becomes a problem.
struct Fail {
    pointer: String,
    code: &'static str,
    message: String,
    valid_fields: Option<Vec<&'static str>>,
}

type Checked<T> = Result<T, Box<Fail>>;

pub(super) fn invalid_base(message: &str) -> ApiError {
    ApiError::from_code(ErrorCode::Internal).with_detail(format!("invalid base filter: {message}"))
}

fn fail<T>(pointer: &str, message: impl Into<String>) -> Checked<T> {
    Err(Box::new(Fail {
        pointer: pointer.to_owned(),
        code: "invalid_value",
        message: message.into(),
        valid_fields: None,
    }))
}

impl From<Box<Fail>> for ApiError {
    fn from(f: Box<Fail>) -> Self {
        let Fail {
            pointer,
            code,
            message,
            valid_fields,
        } = *f;
        let problem = Problem::new(ErrorCode::InvalidQuery)
            .detail(message.clone())
            .field_error(FieldError::new(pointer, code, message));
        let error = Self::new(problem);
        match valid_fields {
            Some(valid) => error.with_extension("valid_fields", valid),
            None => error,
        }
    }
}

struct Cx<'a> {
    registry: &'a FieldRegistry,
    me: UserId,
    refs: Vec<Ref>,
    archive: bool,
}

fn unknown_field(name: &str, pointer: &str, valid: Vec<&'static str>) -> Box<Fail> {
    Box::new(Fail {
        pointer: pointer.to_owned(),
        code: "unknown_field",
        message: format!("unknown field `{name}`; valid fields: {}", valid.join(", ")),
        valid_fields: Some(valid),
    })
}

const fn describe(value: &Value) -> &'static str {
    match value {
        Value::Null => "no value",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::List(_) => "a list",
        Value::Relative { .. } => "a relative value",
        Value::Link { .. } => "a link",
    }
}

fn scalar_value(s: &Scalar) -> Value {
    match s {
        Scalar::Bool(b) => Value::Bool(*b),
        Scalar::Number(n) => Value::Number(n.clone()),
        Scalar::String(s) => Value::String(s.clone()),
    }
}

/// The operators the D14 table allows for a type (`is_null` comes on top for nullable fields).
const fn allowed_ops(ty: FieldType) -> &'static [Op] {
    match ty {
        FieldType::Bool => &[Op::Eq, Op::Neq],
        FieldType::Text => &[Op::Eq, Op::Neq, Op::Contains, Op::StartsWith],
        FieldType::Enum(_) | FieldType::User | FieldType::Id | FieldType::Ref { .. } => {
            &[Op::Eq, Op::Neq, Op::In, Op::NotIn]
        }
        FieldType::Number | FieldType::Decimal | FieldType::Date | FieldType::Instant => {
            &[Op::Eq, Op::Lt, Op::Lte, Op::Gt, Op::Gte, Op::Between]
        }
        FieldType::TextArray => &[
            Op::ContainsAny,
            Op::ContainsAll,
            Op::ContainsNone,
            Op::IsEmpty,
        ],
    }
}

fn op_name(op: Op) -> String {
    serde_json::to_value(op)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

const fn type_name(ty: FieldType) -> &'static str {
    match ty {
        FieldType::Bool => "boolean",
        FieldType::Text => "text",
        FieldType::Enum(_) => "enum",
        FieldType::Number => "number",
        FieldType::Decimal => "decimal",
        FieldType::Date => "date",
        FieldType::Instant => "instant",
        FieldType::User => "user",
        FieldType::Ref { .. } => "ref",
        FieldType::Id => "id",
        FieldType::TextArray => "text array",
    }
}

impl Cx<'_> {
    fn filter(&mut self, filter: &Filter, pointer: &str) -> Checked<ValidFilter> {
        match filter {
            Filter::And { and: children } => self
                .group(children, &format!("{pointer}/and"))
                .map(ValidFilter::And),
            Filter::Or { or: children } => self
                .group(children, &format!("{pointer}/or"))
                .map(ValidFilter::Or),
            Filter::Condition(c) => self.condition(c, pointer).map(ValidFilter::Condition),
        }
    }

    fn group(&mut self, children: &[Filter], pointer: &str) -> Checked<Vec<ValidFilter>> {
        if children.is_empty() {
            return fail(pointer, "a group needs at least one condition");
        }
        children
            .iter()
            .enumerate()
            .map(|(i, child)| self.filter(child, &format!("{pointer}/{i}")))
            .collect()
    }

    fn condition(&mut self, c: &Condition, pointer: &str) -> Checked<ValidCondition> {
        let field_pointer = format!("{pointer}/field");
        let op_pointer = format!("{pointer}/op");
        let value_pointer = format!("{pointer}/value");
        if c.field == LINKED && self.registry.allows_linked() {
            if c.op != Op::Has {
                return fail(&op_pointer, "`linked` only supports the `has` operator");
            }
            let Value::Link { kind, reference } = &c.value else {
                return fail(
                    &value_pointer,
                    format!(
                        "`linked has` expects {{\"kind\": ..., \"ref\": ...}}, got {}",
                        describe(&c.value)
                    ),
                );
            };
            if kind.is_empty() {
                return fail(&value_pointer, "the link `kind` must not be empty");
            }
            self.note_ref(reference);
            return Ok(ValidCondition {
                target: Target::Linked,
                op: Op::Has,
                operand: Operand::Link {
                    kind: kind.clone(),
                    reference: reference.clone(),
                },
            });
        }
        let Some(&field) = self.registry.field(&c.field) else {
            return Err(unknown_field(&c.field, &field_pointer, self.filter_names()));
        };
        if self.registry.is_archive_field(&field) {
            self.archive = true;
        }
        let nullable_op = c.op == Op::IsNull;
        if nullable_op && !field.nullable {
            return fail(
                &op_pointer,
                format!(
                    "field `{}` is not nullable, so `is_null` does not apply",
                    field.name
                ),
            );
        }
        if !nullable_op && !allowed_ops(field.ty).contains(&c.op) {
            let allowed: Vec<String> = allowed_ops(field.ty)
                .iter()
                .map(|o| op_name(*o))
                .chain(field.nullable.then(|| "is_null".to_owned()))
                .collect();
            return fail(
                &op_pointer,
                format!(
                    "operator `{}` does not apply to field `{}` ({}); allowed: {}",
                    op_name(c.op),
                    field.name,
                    type_name(field.ty),
                    allowed.join(", ")
                ),
            );
        }
        let operand = self
            .operand(&field, c.op, &c.value, &value_pointer)
            .map_err(|mut error| {
                if matches!(field.ty, FieldType::Bool | FieldType::Decimal) {
                    error.message = format!("field `{}`: {}", field.name, error.message);
                }
                error
            })?;
        Ok(ValidCondition {
            target: Target::Field(field),
            op: c.op,
            operand,
        })
    }

    fn operand(&mut self, field: &Field, op: Op, value: &Value, pointer: &str) -> Checked<Operand> {
        match op {
            Op::IsNull | Op::IsEmpty => {
                if matches!(value, Value::Null) {
                    Ok(Operand::None)
                } else {
                    fail(pointer, format!("`{}` takes no value", op_name(op)))
                }
            }
            Op::In | Op::NotIn | Op::ContainsAny | Op::ContainsAll | Op::ContainsNone => {
                let Value::List(items) = value else {
                    return fail(
                        pointer,
                        format!("`{}` expects a list, got {}", op_name(op), describe(value)),
                    );
                };
                if items.is_empty() {
                    return fail(pointer, "a list needs at least one value");
                }
                let item_type = if field.ty == FieldType::TextArray {
                    FieldType::Text
                } else {
                    field.ty
                };
                items
                    .iter()
                    .enumerate()
                    .map(|(i, s)| {
                        self.typed(item_type, &scalar_value(s), &format!("{pointer}/{i}"))
                    })
                    .collect::<Checked<Vec<_>>>()
                    .map(Operand::Many)
            }
            Op::Between => {
                let Value::List(items) = value else {
                    return fail(
                        pointer,
                        format!(
                            "`between` expects a list of two values, got {}",
                            describe(value)
                        ),
                    );
                };
                let [low, high] = items.as_slice() else {
                    return fail(
                        pointer,
                        format!(
                            "`between` expects a list of two values, got {} item(s)",
                            items.len()
                        ),
                    );
                };
                let low = self.typed(field.ty, &scalar_value(low), &format!("{pointer}/0"))?;
                let high = self.typed(field.ty, &scalar_value(high), &format!("{pointer}/1"))?;
                Ok(Operand::Range(low, high))
            }
            Op::Has => fail(pointer, "`has` only applies to `linked`"),
            _ => self.typed(field.ty, value, pointer).map(Operand::One),
        }
    }

    fn note_ref(&mut self, reference: &Ref) {
        if !self.refs.contains(reference) {
            self.refs.push(reference.clone());
        }
    }

    #[allow(clippy::too_many_lines)]
    fn typed(&mut self, ty: FieldType, value: &Value, pointer: &str) -> Checked<Typed> {
        if let Value::Relative { relative } = value {
            return match ty {
                FieldType::Date | FieldType::Instant => Relative::parse(relative)
                    .map(Typed::Relative)
                    .or_else(|e| fail(pointer, e.message().to_owned())),
                _ => fail(
                    pointer,
                    "a relative value applies only to date and instant fields",
                ),
            };
        }
        match (ty, value) {
            (FieldType::Bool, Value::Bool(b)) => Ok(Typed::Bool(*b)),
            (FieldType::Text, Value::String(s)) => Ok(Typed::Text(s.clone())),
            (FieldType::Enum(values), Value::String(s)) => {
                if values.contains(&s.as_str()) {
                    Ok(Typed::Text(s.clone()))
                } else {
                    fail(
                        pointer,
                        format!(
                            "`{s}` is not a declared value; expected one of: {}",
                            values.join(", ")
                        ),
                    )
                }
            }
            (FieldType::Number, Value::Number(n)) => n
                .as_i64()
                .map(Typed::Int)
                .map_or_else(|| fail(pointer, "expected an integer"), Ok),
            (FieldType::Decimal, Value::Number(n)) => Ok(Typed::Decimal(n.to_string())),
            (FieldType::Date, Value::String(s)) => Date::from_str(s)
                .map(Typed::Date)
                .or_else(|_| fail(pointer, format!("expected a date as YYYY-MM-DD, got {s:?}"))),
            (FieldType::Instant, Value::String(s)) => {
                Timestamp::from_str(s).map(Typed::Instant).or_else(|_| {
                    fail(
                        pointer,
                        format!("expected an RFC 3339 timestamp, got {s:?}"),
                    )
                })
            }
            (FieldType::User, Value::String(s)) => {
                if s == "@me" {
                    Ok(Typed::User(self.me))
                } else if s.starts_with('@') {
                    fail(
                        pointer,
                        format!("user handles ({s}) are not supported yet; use `@me` or a user id"),
                    )
                } else {
                    UserId::from_str(s)
                        .map(Typed::User)
                        .or_else(|_| fail(pointer, "expected a user id (UUID) or `@me`"))
                }
            }
            (FieldType::Id, Value::String(s)) => Uuid::parse_str(s)
                .map(Typed::Id)
                .or_else(|_| fail(pointer, "expected an id (UUID), not a key or `@me`")),
            (FieldType::Ref { prefixes }, Value::String(s)) => {
                let allowed = prefixes.join(", ");
                let parsed = Ref::from_str(s).ok().filter(|r| match r {
                    Ref::Key(k) if k.child.is_none() && k.anchor.is_none() => prefixes
                        .iter()
                        .any(|p| Prefix::try_new(p).is_ok_and(|p| p == k.key.prefix())),
                    _ => false,
                });
                match parsed {
                    Some(r) => {
                        self.note_ref(&r);
                        Ok(Typed::Ref(r))
                    }
                    None => fail(
                        pointer,
                        format!(
                            "expected a reference with prefix {allowed} (such as {}-1), got {s:?}",
                            prefixes.first().copied().unwrap_or("X")
                        ),
                    ),
                }
            }
            (ty, other) => {
                let expected = match ty {
                    FieldType::Bool => "a boolean",
                    FieldType::Text | FieldType::Enum(_) | FieldType::TextArray => "a string",
                    FieldType::Number => "an integer",
                    FieldType::Decimal => "a JSON number (integer or fraction)",
                    FieldType::Date => "a date as YYYY-MM-DD",
                    FieldType::Instant => "an RFC 3339 timestamp",
                    FieldType::User => "a user id (UUID) or `@me`",
                    FieldType::Ref { .. } => "a reference",
                    FieldType::Id => "an id (UUID)",
                };
                fail(
                    pointer,
                    format!("expected {expected}, got {}", describe(other)),
                )
            }
        }
    }

    fn filter_names(&self) -> Vec<&'static str> {
        let mut names = self.registry.field_names();
        if self.registry.allows_linked() {
            names.push(LINKED);
        }
        names
    }
}

impl FieldRegistry {
    /// Validates `request` against this registry and returns the typed query.
    ///
    /// `me` is what `@me` resolves to.
    ///
    /// # Errors
    /// `400 invalid_query` for any broken rule: the structural limits, an unknown field (with
    /// the `valid_fields` extension), an operator the field's type does not allow, a value of
    /// the wrong type, unsortable or ungroupable fields, more than four sort keys,
    /// `include_total` with `group_by`, or `text` where the registry has no text search.
    pub fn validate(&self, request: &QueryRequest, me: UserId) -> Result<ValidatedQuery, ApiError> {
        self.validate_with(request, None, me)
    }

    /// Validates the request and the module's optional base filter with separate structural
    /// budgets, type-checking both against this registry. `me` resolves `@me` in either filter.
    ///
    /// # Errors
    /// As [`FieldRegistry::validate`] for the request; `500 internal` for an invalid base filter,
    /// which is a programming error and never blamed on the request's `/filter`.
    pub fn validate_with(
        &self,
        request: &QueryRequest,
        base_filter: Option<&Filter>,
        me: UserId,
    ) -> Result<ValidatedQuery, ApiError> {
        request.validate()?;
        let mut q = self.check(request, me).map_err(ApiError::from)?;
        if let Some(base) = base_filter {
            let base_request = QueryRequest {
                filter: Some(base.clone()),
                ..QueryRequest::default()
            };
            base_request
                .validate()
                .map_err(|e| invalid_base(e.message()))?;
            let mut cx = Cx {
                registry: self,
                me,
                refs: std::mem::take(&mut q.refs),
                archive: q.filters_lifecycle_column,
            };
            q.base = Some(
                cx.filter(base, "/base")
                    .map_err(|e| invalid_base(&e.message))?,
            );
            q.base_request = base_request.filter;
            q.filters_lifecycle_column = cx.archive;
            q.refs = cx.refs;
        }
        Ok(q)
    }

    fn check(&self, request: &QueryRequest, me: UserId) -> Checked<ValidatedQuery> {
        let mut cx = Cx {
            registry: self,
            me,
            refs: Vec::new(),
            archive: false,
        };
        let filter = match &request.filter {
            Some(f) => Some(cx.filter(f, "/filter")?),
            None => None,
        };
        let text = request
            .text
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        if text.is_some() && self.text_search().is_empty() {
            return fail(
                "/text",
                "free-text search is not available on this collection",
            );
        }
        let sort = self.sort_keys(request)?;
        let group_by = match &request.group_by {
            Some(g) => {
                let Some(&field) = self.field(&g.field) else {
                    let valid = self
                        .fields()
                        .iter()
                        .filter(|f| f.groupable)
                        .map(|f| f.name)
                        .collect();
                    return Err(unknown_field(&g.field, "/group_by/field", valid));
                };
                if !field.groupable {
                    return fail(
                        "/group_by/field",
                        format!("field `{}` is not groupable", field.name),
                    );
                }
                let group_key = match &g.group_key {
                    None => None,
                    Some(GroupKey::Null) => {
                        if !field.nullable && field.group_source.is_none() {
                            return fail(
                                "/group_by/group_key",
                                format!(
                                    "field `{}` is never null, so there is no null group",
                                    field.name
                                ),
                            );
                        }
                        Some(None)
                    }
                    Some(GroupKey::Scalar(s)) => Some(Some(cx.typed(
                        field.group_key_type(),
                        &scalar_value(s),
                        "/group_by/group_key",
                    )?)),
                };
                Some(ValidGroupBy {
                    field,
                    per_group_limit: g.per_group_limit,
                    group_key,
                })
            }
            None => None,
        };
        if group_by.is_some() && request.include_total {
            return fail(
                "/include_total",
                "include_total cannot be combined with group_by; groups carry their own counts",
            );
        }
        Ok(ValidatedQuery {
            me,
            request: request.clone(),
            filter,
            base: None,
            base_request: None,
            text,
            sort,
            group_by,
            limit: request.limit,
            cursor: request.cursor.clone(),
            include_total: request.include_total,
            filters_lifecycle_column: cx.archive,
            refs: cx.refs,
        })
    }

    fn sort_keys(&self, request: &QueryRequest) -> Checked<Vec<ValidSort>> {
        if request.sort.len() > MAX_SORT_KEYS {
            return fail(
                "/sort",
                format!(
                    "a query sorts by at most {MAX_SORT_KEYS} fields, got {}",
                    request.sort.len()
                ),
            );
        }
        let mut out: Vec<ValidSort> = Vec::new();
        for (i, key) in request.sort.iter().enumerate() {
            let pointer = format!("/sort/{i}/field");
            let Some(&field) = self.field(&key.field) else {
                let valid = self
                    .fields()
                    .iter()
                    .filter(|f| f.sortable)
                    .map(|f| f.name)
                    .collect();
                return Err(unknown_field(&key.field, &pointer, valid));
            };
            if !field.sortable {
                return fail(&pointer, format!("field `{}` is not sortable", field.name));
            }
            if out.iter().any(|s| s.field.name == field.name) {
                return fail(
                    &pointer,
                    format!("field `{}` appears more than once in the sort", field.name),
                );
            }
            out.push(ValidSort {
                field,
                dir: key.dir,
            });
        }
        if out.is_empty() {
            for d in self.default_sort() {
                if let Some(&field) = self.field(d.field) {
                    out.push(ValidSort { field, dir: d.dir });
                }
            }
        }
        Ok(out)
    }
}
