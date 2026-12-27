//! The compact text DSL of `GET` collections (ADR-0004 D14), compiled to the canonical AST.
//!
//! ```text
//! status:todo,doing assignee:@me -gadget:GD-1 due_on<+7d "pricing page"
//! ```
//!
//! * Tokens are separated by whitespace. `field:v1,v2` is a condition; a comma is OR within the
//!   field: `in` for enum, user and ref fields, `contains_any` for arrays, and an `or` group of
//!   `contains` (text) or `eq` (number, date, instant) conditions.
//! * A single text value means `contains` (case-insensitive); a single enum, user or ref value
//!   means `eq`; a single number, date or instant value means `eq`.
//! * `-field:v` negates and is allowed only where a negative operator exists: `neq` (one value)
//!   or `not_in` (several) on enum, user and ref fields; bools allow one `true`/`false` with `neq`.
//!   Arrays use `contains_none` (one or several values). Anywhere else it is
//!   `invalid_query`. Custom fields use names such as `custom.kind`.
//! * `field<v`, `field<=v`, `field>v`, `field>=v` compare number, date and instant fields; a
//!   date or instant value may be relative (`+7d`, `today`, ...).
//! * A value may be quoted (`"two words"`, escapes `\"` and `\\`). Quoted or bare words that are
//!   not conditions become the free text, joined by single spaces.
//! * `is_null`, `between`, `linked`, OR across fields and nesting need the JSON form.
//!
//! Errors name the character position of the token. Field values are only checked for shape
//! here (a Number must be an integer; a Decimal a finite JSON number);
//! [`FieldRegistry::validate`] does the typed checks.

use std::str::FromStr;

use wrapt_core::query::{Condition, Filter, Op, QueryError, Scalar, Value};

use super::registry::{FieldRegistry, FieldType, LINKED, field_name};
use super::relative::Relative;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sep {
    Colon,
    Lt,
    Lte,
    Gt,
    Gte,
}

struct Scanner<'a> {
    chars: Vec<char>,
    pos: usize,
    registry: &'a FieldRegistry,
}

fn err<T>(message: impl Into<String>, position: usize) -> Result<T, QueryError> {
    Err(QueryError::new(format!(
        "{} at position {position}",
        message.into()
    )))
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_lowercase()
}

fn is_ident(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'
}

impl Scanner<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.pos += 1;
        }
    }

    /// Recognises `[-]field<sep>` at the current position without consuming anything.
    fn header(&self) -> Option<(bool, String, Sep, usize)> {
        let mut i = self.pos;
        let negated = self.chars.get(i) == Some(&'-');
        if negated {
            i += 1;
        }
        if !self.chars.get(i).copied().is_some_and(is_ident_start) {
            return None;
        }
        let name_start = i;
        while self
            .chars
            .get(i)
            .copied()
            .is_some_and(|c| is_ident(c) || c == '.')
        {
            i += 1;
        }
        let name: String = self.chars[name_start..i].iter().collect();
        let (sep, len) = match (self.chars.get(i), self.chars.get(i + 1)) {
            (Some(':'), _) => (Sep::Colon, 1),
            (Some('<'), Some('=')) => (Sep::Lte, 2),
            (Some('<'), _) => (Sep::Lt, 1),
            (Some('>'), Some('=')) => (Sep::Gte, 2),
            (Some('>'), _) => (Sep::Gt, 1),
            _ => return None,
        };
        Some((negated, name, sep, i + len))
    }

    /// Reads a quoted string starting at the opening quote.
    fn quoted(&mut self) -> Result<String, QueryError> {
        let open = self.pos;
        self.pos += 1;
        let mut out = String::new();
        loop {
            match self.peek() {
                None => return err("unterminated quote", open),
                Some('"') => {
                    self.pos += 1;
                    return Ok(out);
                }
                Some('\\') => match self.chars.get(self.pos + 1) {
                    Some(&c @ ('"' | '\\')) => {
                        out.push(c);
                        self.pos += 2;
                    }
                    _ => return err("invalid escape (only \\\" and \\\\ are allowed)", self.pos),
                },
                Some(c) => {
                    out.push(c);
                    self.pos += 1;
                }
            }
        }
    }

    /// Reads one value: quoted, or bare up to whitespace or a comma.
    fn value(&mut self) -> Result<String, QueryError> {
        let start = self.pos;
        match self.peek() {
            Some('"') => {
                let v = self.quoted()?;
                match self.peek() {
                    None | Some(',') => Ok(v),
                    Some(c) if c.is_whitespace() => Ok(v),
                    Some(c) => err(
                        format!("unexpected `{c}` after the closing quote"),
                        self.pos,
                    ),
                }
            }
            _ => {
                while self.peek().is_some_and(|c| !c.is_whitespace() && c != ',') {
                    self.pos += 1;
                }
                if self.pos == start {
                    err("empty value", start)
                } else {
                    Ok(self.chars[start..self.pos].iter().collect())
                }
            }
        }
    }

    fn values(&mut self, sep: Sep) -> Result<Vec<String>, QueryError> {
        let mut out = vec![self.value()?];
        while self.peek() == Some(',') {
            if sep != Sep::Colon {
                return err("a comparison takes one value", self.pos);
            }
            self.pos += 1;
            out.push(self.value()?);
        }
        Ok(out)
    }

    fn bare_word(&mut self) -> String {
        let start = self.pos;
        while self.peek().is_some_and(|c| !c.is_whitespace()) {
            self.pos += 1;
        }
        self.chars[start..self.pos].iter().collect()
    }

    fn run(&mut self) -> Result<(Option<Filter>, Option<String>), QueryError> {
        let mut terms: Vec<Filter> = Vec::new();
        let mut words: Vec<String> = Vec::new();
        loop {
            self.skip_ws();
            let Some(c) = self.peek() else { break };
            let start = self.pos;
            if c == '"' {
                words.push(self.quoted()?);
                if let Some(next) = self.peek().filter(|n| !n.is_whitespace()) {
                    return err(
                        format!("unexpected `{next}` after the closing quote"),
                        self.pos,
                    );
                }
            } else if let Some((negated, name, sep, value_start)) = self.header() {
                self.pos = value_start;
                let values = self.values(sep).map_err(|error| {
                    if self.registry.field(&name).is_some_and(|field| {
                        matches!(field.ty, FieldType::Bool | FieldType::Decimal)
                    }) {
                        QueryError::new(format!("field `{name}`: {}", error.message()))
                    } else {
                        error
                    }
                })?;
                terms.push(self.term(negated, &name, sep, &values, start)?);
            } else {
                words.push(self.bare_word());
            }
        }
        let filter = match terms.len() {
            0 => None,
            1 => terms.pop(),
            _ => Some(Filter::And { and: terms }),
        };
        let text = (!words.is_empty()).then(|| words.join(" "));
        Ok((filter, text))
    }

    fn term(
        &self,
        negated: bool,
        name: &str,
        sep: Sep,
        values: &[String],
        start: usize,
    ) -> Result<Filter, QueryError> {
        if name == LINKED {
            return err(
                "`linked` conditions need the JSON form (POST …:query)",
                start,
            );
        }
        let Some(field) = self.registry.field(name) else {
            return err(
                format!(
                    "unknown field `{name}`; valid fields: {}",
                    self.registry.field_names().join(", ")
                ),
                start,
            );
        };
        let ty = field.ty;
        let condition = |op: Op, value: Value| {
            Filter::Condition(Condition {
                field: name.to_owned(),
                op,
                value,
            })
        };
        let strings = |values: &[String]| {
            Value::List(values.iter().map(|v| Scalar::String(v.clone())).collect())
        };
        if sep != Sep::Colon {
            if !matches!(
                ty,
                FieldType::Number | FieldType::Decimal | FieldType::Date | FieldType::Instant
            ) {
                return err(
                    format!("field `{name}` does not support comparisons (<, <=, >, >=)"),
                    start,
                );
            }
            if negated {
                return err(
                    format!(
                        "a comparison on `{name}` cannot be negated; use the opposite comparison"
                    ),
                    start,
                );
            }
            let op = match sep {
                Sep::Lt => Op::Lt,
                Sep::Lte => Op::Lte,
                Sep::Gt => Op::Gt,
                _ => Op::Gte,
            };
            return Ok(condition(op, scalar_value(ty, name, &values[0], start)?));
        }
        let single = values.len() == 1;
        match ty {
            FieldType::Bool => {
                if !single {
                    return err(format!("field `{name}` expects one boolean value"), start);
                }
                let value = match values[0].as_str() {
                    "true" => true,
                    "false" => false,
                    _ => return err(format!("field `{name}` expects true or false"), start),
                };
                Ok(condition(
                    if negated { Op::Neq } else { Op::Eq },
                    Value::Bool(value),
                ))
            }
            FieldType::Enum(_) | FieldType::User | FieldType::Id | FieldType::Ref { .. } => {
                let (op, value) = match (negated, single) {
                    (false, true) => (Op::Eq, Value::String(values[0].clone())),
                    (false, false) => (Op::In, strings(values)),
                    (true, true) => (Op::Neq, Value::String(values[0].clone())),
                    (true, false) => (Op::NotIn, strings(values)),
                };
                Ok(condition(op, value))
            }
            FieldType::TextArray => Ok(condition(
                if negated {
                    Op::ContainsNone
                } else {
                    Op::ContainsAny
                },
                strings(values),
            )),
            _ if negated => err(
                format!(
                    "field `{name}` cannot be negated: it has no negative operator \
                     (only enum, user, ref, bool and array fields do); use the JSON form"
                ),
                start,
            ),
            FieldType::Text => {
                let mut conds: Vec<Filter> = values
                    .iter()
                    .map(|v| condition(Op::Contains, Value::String(v.clone())))
                    .collect();
                Ok(if single {
                    conds.remove(0)
                } else {
                    Filter::Or { or: conds }
                })
            }
            FieldType::Number | FieldType::Decimal | FieldType::Date | FieldType::Instant => {
                let mut conds = Vec::new();
                for v in values {
                    conds.push(condition(Op::Eq, scalar_value(ty, name, v, start)?));
                }
                Ok(if single {
                    conds.remove(0)
                } else {
                    Filter::Or { or: conds }
                })
            }
        }
    }
}

/// The AST value of a DSL token for a number, date or instant field.
fn scalar_value(ty: FieldType, name: &str, text: &str, start: usize) -> Result<Value, QueryError> {
    match ty {
        FieldType::Number => text.parse::<i64>().map_or_else(
            |_| {
                err(
                    format!("field `{name}` expects an integer, got `{text}`"),
                    start,
                )
            },
            |n| Ok(Value::Number(n.into())),
        ),
        FieldType::Decimal => serde_json::Number::from_str(text)
            .ok()
            .filter(|n| n.as_f64().is_some_and(f64::is_finite))
            .map(Value::Number)
            .map_or_else(
                || {
                    err(
                        format!("field `{name}` expects a finite JSON number, got `{text}`"),
                        start,
                    )
                },
                Ok,
            ),
        _ if Relative::is_valid(text) => Ok(Value::Relative {
            relative: text.to_owned(),
        }),
        _ => Ok(Value::String(text.to_owned())),
    }
}

/// Parses a `q=` expression into a filter and free text.
///
/// # Errors
/// `invalid_query` naming the problem and the character position: an unknown field, a negation
/// the field has no operator for, an unterminated quote, an empty value, a bad number.
pub fn parse(
    q: &str,
    registry: &FieldRegistry,
) -> Result<(Option<Filter>, Option<String>), QueryError> {
    Scanner {
        chars: q.chars().collect(),
        pos: 0,
        registry,
    }
    .run()
}

fn token(s: &str) -> String {
    let bare = !s.is_empty()
        && !s.starts_with('=')
        && !s
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '"' | '\\' | ','));
    if bare {
        s.to_owned()
    } else {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        for c in s.chars() {
            if matches!(c, '"' | '\\') {
                out.push('\\');
            }
            out.push(c);
        }
        out.push('"');
        out
    }
}

fn valid_name(s: &str) -> bool {
    field_name(s) && s != LINKED
}

/// A value as a DSL token: strings, JSON numbers and valid relative expressions.
fn value_token(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(token(s)),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Relative { relative } if Relative::is_valid(relative) => Some(relative.clone()),
        _ => None,
    }
}

fn strings(items: &[Scalar]) -> Option<Vec<String>> {
    items
        .iter()
        .map(|i| match i {
            Scalar::String(s) => Some(token(s)),
            _ => None,
        })
        .collect()
}

fn print_condition(c: &Condition) -> Option<String> {
    if !valid_name(&c.field) {
        return None;
    }
    let f = &c.field;
    match (c.op, &c.value) {
        (
            Op::Eq | Op::Contains,
            v @ (Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Relative { .. }),
        ) if c.op == Op::Eq || matches!(v, Value::String(_)) => {
            Some(format!("{f}:{}", value_token(v)?))
        }
        (Op::Neq, v @ (Value::String(_) | Value::Bool(_))) => {
            Some(format!("-{f}:{}", value_token(v)?))
        }
        (Op::In | Op::NotIn, Value::List(items)) if items.len() >= 2 => {
            let minus = if c.op == Op::NotIn { "-" } else { "" };
            Some(format!("{minus}{f}:{}", strings(items)?.join(",")))
        }
        (Op::ContainsAny | Op::ContainsNone, Value::List(items)) if !items.is_empty() => {
            let minus = if c.op == Op::ContainsNone { "-" } else { "" };
            Some(format!("{minus}{f}:{}", strings(items)?.join(",")))
        }
        (
            Op::Lt | Op::Lte | Op::Gt | Op::Gte,
            v @ (Value::String(_) | Value::Number(_) | Value::Relative { .. }),
        ) => {
            let sign = match c.op {
                Op::Lt => "<",
                Op::Lte => "<=",
                Op::Gt => ">",
                _ => ">=",
            };
            Some(format!("{f}{sign}{}", value_token(v)?))
        }
        _ => None,
    }
}

/// An `or` of `contains`/`eq` conditions on one field, as `field:a,b`.
fn print_or(children: &[Filter]) -> Option<String> {
    if children.len() < 2 {
        return None;
    }
    let mut field: Option<&str> = None;
    let mut op: Option<Op> = None;
    let mut values = Vec::new();
    for child in children {
        let Filter::Condition(c) = child else {
            return None;
        };
        if !matches!(c.op, Op::Eq | Op::Contains)
            || !valid_name(&c.field)
            || matches!(c.value, Value::Bool(_))
        {
            return None;
        }
        if *field.get_or_insert(&c.field) != c.field || *op.get_or_insert(c.op) != c.op {
            return None;
        }
        values.push(value_token(&c.value)?);
    }
    Some(format!("{}:{}", field?, values.join(",")))
}

/// Prints a filter as DSL text, or `None` when the DSL cannot represent it.
///
/// Representable: one condition or `or` group of one field, or an `and` of two or more of those,
/// using the operators the DSL maps to (see the module docs). Printing does not know field types,
/// so a string `neq`, `in` or `not_in` is printed as the enum, user or ref form. For a filter
/// [`parse`] produced,
/// `parse(print(f))` gives `f` back.
#[must_use]
pub fn print(filter: &Filter) -> Option<String> {
    match filter {
        Filter::Condition(c) => print_condition(c),
        Filter::Or { or } => print_or(or),
        Filter::And { and } if and.len() >= 2 => and
            .iter()
            .map(|f| match f {
                Filter::Condition(c) => print_condition(c),
                Filter::Or { or } => print_or(or),
                Filter::And { .. } => None,
            })
            .collect::<Option<Vec<_>>>()
            .map(|parts| parts.join(" ")),
        Filter::And { .. } => None,
    }
}
