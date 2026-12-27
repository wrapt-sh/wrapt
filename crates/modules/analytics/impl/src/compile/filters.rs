//! Filters and segment fields (plan DT4 D9): every operator per value type, `properties.*`
//! casts by operator, and dimension filters as semijoins on the positive predicate.
//!
//! A filter compiles to one boolean expression over an `${analytics}.events` row. Every negative
//! operator is `NOT` of its positive predicate, and a positive predicate is false for a missing
//! value, so rows without the attribute pass `neq`, `not_in`, `not_contains` and `is_not_set`.
//! Dimension attributes (`account.*`, `company.*`, `person.*`) are looked up with
//! `(key) IN (SELECT key FROM <dimension> WHERE <positive predicate>)`, and the negative
//! operators wrap that whole membership test in `NOT`.

use serde_json::Value;
use wrapt_analytics_api::{Filter, FilterOp, SqlValue};
use wrapt_core::FieldError;

use super::sql::{SqlBuilder, json_path};
use super::units::{ZERO_UUID, company_of, resolved_person};
use super::{CompileResult, Scope};
use crate::fields::{FieldKind, FieldResolver, ResolvedField, ValueType};

/// How a column compares.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Text,
    Number,
    Bool,
    Date,
    Json,
}

/// A column (or expression) a predicate is built over.
struct Col {
    shape: Shape,
    /// The raw expression: a column, a typed expression, or the JSON subcolumn.
    expr: String,
}

impl Col {
    /// The text form.
    fn s(&self) -> String {
        match self.shape {
            Shape::Json => format!("ifNull(toString({}), '')", self.expr),
            Shape::Text => self.expr.clone(),
            _ => format!("toString({})", self.expr),
        }
    }

    /// The number form.
    fn n(&self) -> String {
        match self.shape {
            Shape::Json => format!("toFloat64OrNull(toString({}))", self.expr),
            _ => format!("toFloat64({})", self.expr),
        }
    }

    /// Wraps a predicate that may be NULL (JSON casts) so that it is false instead.
    fn guard(&self, predicate: String) -> String {
        if self.shape == Shape::Json {
            format!("ifNull({predicate}, false)")
        } else {
            predicate
        }
    }

    fn is_set(&self) -> String {
        match self.shape {
            Shape::Json => format!("isNotNull({})", self.expr),
            Shape::Text => format!("{} != ''", self.expr),
            Shape::Number => format!("{} != 0", self.expr),
            Shape::Bool => format!("{} != 0", self.expr),
            Shape::Date => "true".to_owned(),
        }
    }
}

fn fail(pointer: &str, code: &str, message: &str) -> FieldError {
    FieldError::new(pointer, code, message)
}

fn value_type_of(shape: Shape) -> ValueType {
    match shape {
        Shape::Text => ValueType::String,
        Shape::Number => ValueType::Number,
        Shape::Bool => ValueType::Bool,
        Shape::Date => ValueType::Date,
        Shape::Json => ValueType::Dynamic,
    }
}

fn shape_of(value_type: ValueType) -> Shape {
    match value_type {
        ValueType::String => Shape::Text,
        ValueType::Number => Shape::Number,
        ValueType::Bool => Shape::Bool,
        ValueType::Date => Shape::Date,
        ValueType::Dynamic => Shape::Json,
    }
}

/// The column of an event field (not a dimension attribute).
fn event_col(field: &ResolvedField) -> CompileResult<Col> {
    if field.kind == FieldKind::EventProperty {
        return Ok(Col {
            shape: Shape::Json,
            expr: json_path("properties", &field.path)?,
        });
    }
    let expr = match field.expr {
        // FixedString(2) and Enum8 columns compare as text without enum-name errors.
        "country" | "source" | "schema_status" => format!("toString({})", field.expr),
        other => other.to_owned(),
    };
    Ok(Col {
        shape: shape_of(field.value_type),
        expr,
    })
}

/// The column of a dimension attribute inside its dimension relation.
fn dimension_col(field: &ResolvedField) -> CompileResult<Col> {
    if field.path.is_empty() {
        Ok(Col {
            shape: shape_of(field.value_type),
            expr: field.expr.to_owned(),
        })
    } else {
        Ok(Col {
            shape: Shape::Json,
            expr: json_path("properties", &field.path)?,
        })
    }
}

fn scalar_text(value: Option<&Value>, pointer: &str) -> CompileResult<String> {
    match value {
        Some(Value::String(text)) => Ok(text.clone()),
        _ => Err(fail(pointer, "invalid_value", "the value must be text")),
    }
}

fn to_millis(text: &str, pointer: &str) -> CompileResult<i64> {
    if let Ok(ts) = text.parse::<jiff::Timestamp>() {
        return Ok(ts.as_millisecond());
    }
    if let Ok(date) = text.parse::<jiff::civil::Date>()
        && let Ok(zoned) = date.to_zoned(jiff::tz::TimeZone::UTC)
    {
        return Ok(zoned.timestamp().as_millisecond());
    }
    Err(fail(pointer, "invalid_value", "the value must be a date"))
}

/// The list of an `in` / `not_in` filter, all text or all numbers.
enum Items {
    Text(Vec<String>),
    Numbers(Vec<f64>),
}

fn items(value: Option<&Value>, pointer: &str) -> CompileResult<Items> {
    let Some(Value::Array(list)) = value else {
        return Err(fail(
            pointer,
            "invalid_value",
            "a list of values is required",
        ));
    };
    if list.is_empty() || list.len() > 100 {
        return Err(fail(pointer, "invalid_value", "1 to 100 values"));
    }
    if list.iter().all(Value::is_string) {
        return Ok(Items::Text(
            list.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
        ));
    }
    if list.iter().all(Value::is_number) {
        return Ok(Items::Numbers(
            list.iter().filter_map(Value::as_f64).collect(),
        ));
    }
    Err(fail(
        pointer,
        "invalid_value",
        "a list holds only text or only numbers",
    ))
}

/// What an operand is checked against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperandTarget {
    /// The `property` field: a property slug (`eq`, `neq`, `in`, `not_in` over text).
    Slug,
    /// A column or path of this value type.
    Typed(ValueType),
}

impl OperandTarget {
    /// The target of a resolved field.
    #[must_use]
    pub fn of(field: &ResolvedField) -> Self {
        if field.kind == FieldKind::EventColumn && field.name == "property" {
            Self::Slug
        } else {
            Self::Typed(field.value_type)
        }
    }
}

/// Whether `value` is a date the compiler reads (an RFC 3339 instant or a calendar date).
fn is_date(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|text| to_millis(text, "").is_ok())
}

/// Checks the operand of a filter: the one place that says which operator and value shapes a
/// target accepts. The compiler runs it before building SQL and the catalog validator runs it on
/// a definition, so a saved metric never fails to compile because of an operand.
///
/// `pointer` is the filter's JSON pointer; problems are at `{pointer}/value`, or at
/// `{pointer}/value/{i}` for one item of a list.
///
/// # Errors
/// The first operand that does not suit the target and operator.
pub fn check_operand(
    target: OperandTarget,
    op: FilterOp,
    value: Option<&Value>,
    pointer: &str,
) -> Result<(), FieldError> {
    let at = format!("{pointer}/value");
    let bad = |message: &str| Err(fail(&at, "invalid_value", message));
    let shape = match target {
        OperandTarget::Slug => {
            if !matches!(
                op,
                FilterOp::Eq | FilterOp::Neq | FilterOp::In | FilterOp::NotIn
            ) {
                return bad("`property` supports eq, neq, in and not_in");
            }
            Shape::Text
        }
        OperandTarget::Typed(value_type) => shape_of(value_type),
    };
    match op {
        FilterOp::IsSet | FilterOp::IsNotSet => {
            if value.is_some() {
                return Err(fail(
                    &at,
                    "unexpected_value",
                    "`is_set` and `is_not_set` take no value",
                ));
            }
            Ok(())
        }
        FilterOp::Eq | FilterOp::Neq => match (shape, value) {
            (Shape::Text | Shape::Json, Some(Value::String(_)))
            | (Shape::Number | Shape::Json, Some(Value::Number(_)))
            | (Shape::Bool, Some(Value::Bool(_))) => Ok(()),
            (Shape::Date, Some(date)) if is_date(date) => Ok(()),
            _ => bad("the value does not suit the field"),
        },
        FilterOp::In | FilterOp::NotIn => {
            let Some(Value::Array(list)) = value else {
                return bad("`in` and `not_in` take a list of values");
            };
            if list.is_empty() || list.len() > 100 {
                return bad("`in` and `not_in` take 1 to 100 values");
            }
            if matches!(shape, Shape::Bool | Shape::Date) {
                return bad("lists are not supported for boolean and date fields");
            }
            // A dynamic property takes a list of text or a list of numbers; the first item
            // says which.
            let wants_text = match shape {
                Shape::Text => true,
                Shape::Number => false,
                _ => list.first().is_some_and(Value::is_string),
            };
            for (i, item) in list.iter().enumerate() {
                let fits = if wants_text {
                    item.is_string()
                } else {
                    item.is_number()
                };
                if !fits {
                    return Err(fail(
                        &format!("{at}/{i}"),
                        "invalid_value",
                        "the value does not suit the field",
                    ));
                }
            }
            Ok(())
        }
        FilterOp::Gt | FilterOp::Gte | FilterOp::Lt | FilterOp::Lte => match (shape, value) {
            (Shape::Number | Shape::Json, Some(Value::Number(_))) => Ok(()),
            (Shape::Date, Some(date)) if is_date(date) => Ok(()),
            _ => bad("comparisons take a number or a date for a numeric or date field"),
        },
        FilterOp::Contains | FilterOp::NotContains => match (shape, value) {
            (Shape::Text | Shape::Json, Some(Value::String(text))) if !text.is_empty() => Ok(()),
            _ => bad("`contains` takes a non-empty text for a text field"),
        },
        FilterOp::StartsWith => match (shape, value) {
            (Shape::Text | Shape::Json, Some(Value::String(text))) if !text.is_empty() => Ok(()),
            _ => bad("`starts_with` takes a non-empty text for a text field"),
        },
    }
}

/// The positive predicate of `op` over `col`, and whether the filter is the negation of it.
fn positive(
    b: &mut SqlBuilder,
    col: &Col,
    op: FilterOp,
    value: Option<&Value>,
    pointer: &str,
) -> CompileResult<(String, bool)> {
    check_operand(
        OperandTarget::Typed(value_type_of(col.shape)),
        op,
        value,
        pointer,
    )?;
    let value_pointer = format!("{pointer}/value");
    let bad = |message: &str| fail(&value_pointer, "invalid_value", message);
    let negate = matches!(
        op,
        FilterOp::Neq | FilterOp::NotIn | FilterOp::NotContains | FilterOp::IsNotSet
    );
    let sql = match op {
        FilterOp::IsSet | FilterOp::IsNotSet => {
            if value.is_some() {
                return Err(bad("`is_set` and `is_not_set` take no value"));
            }
            col.is_set()
        }
        FilterOp::Eq | FilterOp::Neq => match (col.shape, value) {
            (Shape::Text | Shape::Json, Some(Value::String(text))) => {
                let p = b.param(SqlValue::String(text.clone()));
                format!("{} = {p}", col.s())
            }
            (Shape::Number | Shape::Json, Some(Value::Number(n))) => {
                let p = b.param(SqlValue::Float64(n.as_f64().unwrap_or(f64::NAN)));
                col.guard(format!("{} = {p}", col.n()))
            }
            (Shape::Bool, Some(Value::Bool(flag))) => {
                let p = b.param(SqlValue::UInt64(u64::from(*flag)));
                format!("{} = {p}", col.expr)
            }
            (Shape::Date, Some(Value::String(text))) => {
                let p = b.param(SqlValue::DateTime64(to_millis(text, &value_pointer)?));
                format!("{} = {p}", col.expr)
            }
            _ => return Err(bad("the value does not suit the field")),
        },
        FilterOp::In | FilterOp::NotIn => match (col.shape, items(value, &value_pointer)?) {
            (Shape::Text | Shape::Json, Items::Text(list)) => {
                let p = b.param(SqlValue::StringArray(list));
                format!("{} IN {p}", col.s())
            }
            (Shape::Number | Shape::Json, Items::Numbers(list)) => {
                let p = b.param(SqlValue::Float64Array(list));
                col.guard(format!("{} IN {p}", col.n()))
            }
            _ => return Err(bad("the values do not suit the field")),
        },
        FilterOp::Gt | FilterOp::Gte | FilterOp::Lt | FilterOp::Lte => {
            let symbol = match op {
                FilterOp::Gt => ">",
                FilterOp::Gte => ">=",
                FilterOp::Lt => "<",
                _ => "<=",
            };
            match (col.shape, value) {
                (Shape::Number | Shape::Json, Some(Value::Number(n))) => {
                    let p = b.param(SqlValue::Float64(n.as_f64().unwrap_or(f64::NAN)));
                    col.guard(format!("{} {symbol} {p}", col.n()))
                }
                (Shape::Date, Some(Value::String(text))) => {
                    let p = b.param(SqlValue::DateTime64(to_millis(text, &value_pointer)?));
                    format!("{} {symbol} {p}", col.expr)
                }
                _ => {
                    return Err(bad(
                        "comparisons take a number or a date for a numeric or date field",
                    ));
                }
            }
        }
        FilterOp::Contains | FilterOp::NotContains => match col.shape {
            Shape::Text | Shape::Json => {
                let text = scalar_text(value, &value_pointer)?;
                if text.is_empty() {
                    return Err(bad("`contains` takes a non-empty text"));
                }
                let p = b.param(SqlValue::String(text));
                format!("positionCaseInsensitive({}, {p}) > 0", col.s())
            }
            _ => return Err(bad("`contains` takes a text field")),
        },
        FilterOp::StartsWith => match col.shape {
            Shape::Text | Shape::Json => {
                let text = scalar_text(value, &value_pointer)?;
                if text.is_empty() {
                    return Err(bad("`starts_with` takes a non-empty text"));
                }
                // Case-sensitive, unlike `contains`: paths and prefixes are exact.
                let p = b.param(SqlValue::String(text));
                format!("startsWith({}, {p})", col.s())
            }
            _ => return Err(bad("`starts_with` takes a text field")),
        },
    };
    Ok((sql, negate))
}

fn wrap(positive: &str, negate: bool) -> String {
    if negate {
        format!("NOT ({positive})")
    } else {
        format!("({positive})")
    }
}

/// The filter as a boolean expression over an event row.
///
/// # Errors
/// An unknown field (`{pointer}/field`) or an operand that does not suit the field
/// (`{pointer}/value`).
pub fn predicate(
    b: &mut SqlBuilder,
    scope: &Scope,
    filter: &Filter,
    pointer: &str,
) -> CompileResult<String> {
    let field = FieldResolver::resolve(&filter.field)
        .map_err(|issue| fail(&format!("{pointer}/field"), issue.code, &issue.message))?;
    let value = filter.value.as_ref();
    match field.kind {
        FieldKind::EventColumn if field.name == "property" => {
            property_slug(b, scope, filter, pointer)
        }
        FieldKind::EventColumn | FieldKind::EventProperty => {
            let col = event_col(&field)?;
            let (pos, negate) = positive(b, &col, filter.op, value, pointer)?;
            Ok(wrap(&pos, negate))
        }
        FieldKind::Account => {
            let col = dimension_col(&field)?;
            let (pos, negate) = positive(b, &col, filter.op, value, pointer)?;
            let membership = format!(
                "(namespace, account_id) IN (SELECT namespace, account_id FROM {}.accounts FINAL \
                 WHERE is_deleted = 0 AND {pos})",
                scope.dbs.analytics
            );
            Ok(wrap(&membership, negate))
        }
        FieldKind::Person => {
            let col = dimension_col(&field)?;
            let (pos, negate) = positive(b, &col, filter.op, value, pointer)?;
            let membership = format!(
                "(namespace, {}) IN (SELECT namespace, person_id FROM {}.persons FINAL \
                 WHERE is_deleted = 0 AND {pos})",
                resolved_person(&scope.dbs, "person_id"),
                scope.dbs.analytics
            );
            Ok(wrap(&membership, negate))
        }
        FieldKind::Company => company(b, scope, &field, filter, pointer),
    }
}

/// An account-level filter (`account.*`, `account.properties.*`) as a boolean expression over an
/// `<namespace>:<account_id>` key expression, looked up on the analytics account dimension the way
/// event filters are (plan DT4 D20: revenue experiments restrict the attributed accounts).
///
/// # Errors
/// An unknown field, a field that is not an account attribute (`not_applicable` at
/// `{pointer}/field`), or an operand that does not suit the field (`{pointer}/value`).
pub(crate) fn account_key_predicate(
    b: &mut SqlBuilder,
    dbs: &super::sql::Dbs,
    filter: &Filter,
    pointer: &str,
    key: &str,
) -> CompileResult<String> {
    let field = FieldResolver::resolve(&filter.field)
        .map_err(|issue| fail(&format!("{pointer}/field"), issue.code, &issue.message))?;
    if field.kind != FieldKind::Account {
        return Err(fail(
            &format!("{pointer}/field"),
            "not_applicable",
            "revenue conversions filter accounts only (`account.*` fields) in an evaluation",
        ));
    }
    let col = dimension_col(&field)?;
    let (pos, negate) = positive(b, &col, filter.op, filter.value.as_ref(), pointer)?;
    let membership = format!(
        "{key} IN (SELECT concat(namespace, ':', account_id) FROM {}.accounts FINAL \
         WHERE is_deleted = 0 AND {pos})",
        dbs.analytics
    );
    Ok(wrap(&membership, negate))
}

/// The filter as a boolean expression over a plain column of a Revenue view (plan D20). `column`
/// is a name from the view's allow-list (`fields.rs`), never a user string; text columns,
/// including `Enum` ones, compare as text.
///
/// # Errors
/// An operand that does not suit the column's type (`{pointer}/value`).
pub(crate) fn column_predicate(
    b: &mut SqlBuilder,
    column: &str,
    value_type: ValueType,
    filter: &Filter,
    pointer: &str,
) -> CompileResult<String> {
    let shape = shape_of(value_type);
    let expr = if shape == Shape::Text {
        format!("toString({column})")
    } else {
        column.to_owned()
    };
    let col = Col { shape, expr };
    let (pos, negate) = positive(b, &col, filter.op, filter.value.as_ref(), pointer)?;
    Ok(wrap(&pos, negate))
}

fn company(
    b: &mut SqlBuilder,
    scope: &Scope,
    field: &ResolvedField,
    filter: &Filter,
    pointer: &str,
) -> CompileResult<String> {
    let value = filter.value.as_ref();
    let id = company_of(&scope.dbs, "property_id", "account_id", "company_id");
    match field.name.as_str() {
        "company.id" | "company.key" => {
            let expr = if field.name == "company.id" {
                format!("if({id} = {ZERO_UUID}, '', toString({id}))")
            } else {
                company_of(&scope.dbs, "property_id", "account_id", "company_key")
            };
            let col = Col {
                shape: Shape::Text,
                expr,
            };
            let (pos, negate) = positive(b, &col, filter.op, value, pointer)?;
            Ok(wrap(&pos, negate))
        }
        _ => {
            let col = dimension_col(field)?;
            let (pos, negate) = positive(b, &col, filter.op, value, pointer)?;
            let membership = format!(
                "{id} IN (SELECT company_id FROM {}.crm_company_firmographics FINAL \
                 WHERE is_deleted = 0 AND {pos})",
                scope.dbs.dim
            );
            Ok(wrap(&membership, negate))
        }
    }
}

/// `property` names a property by slug; the events carry its id.
fn property_slug(
    b: &mut SqlBuilder,
    scope: &Scope,
    filter: &Filter,
    pointer: &str,
) -> CompileResult<String> {
    check_operand(
        OperandTarget::Slug,
        filter.op,
        filter.value.as_ref(),
        pointer,
    )?;
    let value_pointer = format!("{pointer}/value");
    let ids = |names: &[String]| -> Vec<u16> {
        names
            .iter()
            .filter_map(|n| scope.property_slugs.get(n).copied())
            .collect()
    };
    let (names, negate) = match filter.op {
        FilterOp::Eq | FilterOp::Neq => (
            vec![scalar_text(filter.value.as_ref(), &value_pointer)?],
            filter.op == FilterOp::Neq,
        ),
        FilterOp::In | FilterOp::NotIn => match items(filter.value.as_ref(), &value_pointer)? {
            Items::Text(list) => (list, filter.op == FilterOp::NotIn),
            Items::Numbers(_) => {
                return Err(fail(
                    &value_pointer,
                    "invalid_value",
                    "property slugs are text",
                ));
            }
        },
        _ => {
            return Err(fail(
                &value_pointer,
                "invalid_value",
                "`property` supports eq, neq, in and not_in",
            ));
        }
    };
    let p = b.param(SqlValue::UInt16Array(ids(&names)));
    Ok(wrap(&format!("property_id IN {p}"), negate))
}

/// A field used to split a series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// A text expression over the event row (or over the joined column).
    pub expr: String,
    /// The `LEFT JOIN` the expression needs, if any.
    pub join: Option<String>,
}

fn none_label(text: &str) -> String {
    format!("if({text} = '', '(none)', {text})")
}

/// The expression for splitting by `field`; `index` numbers the join alias. Values that are
/// empty read `(none)`.
///
/// # Errors
/// An unknown field (`{pointer}`).
pub fn segment(
    scope: &Scope,
    field_name: &str,
    index: usize,
    pointer: &str,
) -> CompileResult<Segment> {
    let field = FieldResolver::resolve(field_name)
        .map_err(|issue| fail(pointer, issue.code, &issue.message))?;
    let alias = format!("d{index}");
    match field.kind {
        FieldKind::EventColumn | FieldKind::EventProperty => {
            let col = event_col(&field)?;
            Ok(Segment {
                expr: none_label(&col.s()),
                join: None,
            })
        }
        FieldKind::Account => {
            let col = dimension_col(&field)?;
            Ok(Segment {
                expr: none_label(&format!("{alias}_v")),
                join: Some(format!(
                    "LEFT JOIN (SELECT namespace AS {alias}_ns, account_id AS {alias}_k, {} AS {alias}_v \
                     FROM {}.accounts FINAL WHERE is_deleted = 0) AS {alias} \
                     ON e.namespace = {alias}.{alias}_ns AND e.account_id = {alias}.{alias}_k",
                    col.s(),
                    scope.dbs.analytics
                )),
            })
        }
        FieldKind::Person => {
            let col = dimension_col(&field)?;
            Ok(Segment {
                expr: none_label(&format!("{alias}_v")),
                join: Some(format!(
                    "LEFT JOIN (SELECT namespace AS {alias}_ns, person_id AS {alias}_k, {} AS {alias}_v \
                     FROM {}.persons FINAL WHERE is_deleted = 0) AS {alias} \
                     ON e.namespace = {alias}.{alias}_ns AND {} = {alias}.{alias}_k",
                    col.s(),
                    scope.dbs.analytics,
                    resolved_person(&scope.dbs, "e.person_id")
                )),
            })
        }
        FieldKind::Company => {
            if field.name == "company.id" {
                let id = company_of(&scope.dbs, "property_id", "account_id", "company_id");
                return Ok(Segment {
                    expr: none_label(&format!("if({id} = {ZERO_UUID}, '', toString({id}))")),
                    join: None,
                });
            }
            if field.name == "company.key" {
                return Ok(Segment {
                    expr: none_label(&company_of(
                        &scope.dbs,
                        "property_id",
                        "account_id",
                        "company_key",
                    )),
                    join: None,
                });
            }
            let col = dimension_col(&field)?;
            Ok(Segment {
                expr: none_label(&format!("{alias}_v")),
                join: Some(format!(
                    "LEFT JOIN (SELECT company_id AS {alias}_k, {} AS {alias}_v \
                     FROM {}.crm_company_firmographics FINAL WHERE is_deleted = 0) AS {alias} \
                     ON {} = {alias}.{alias}_k",
                    col.s(),
                    scope.dbs.dim,
                    company_of(&scope.dbs, "e.property_id", "e.account_id", "company_id")
                )),
            })
        }
    }
}
